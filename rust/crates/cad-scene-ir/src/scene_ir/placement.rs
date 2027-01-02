//! Deterministic placement on a grid or on inset exterior rings.
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use geo::indexed::IntervalTreeMultiPolygon;
use geo::orient::{Direction, Orient};
use geo::{
    BoundingRect, Intersects, LineString, LinesIter, MultiPolygon, Point, Polygon, Validation,
};
use rstar::{
    primitives::{GeomWithData, Line, Rectangle},
    RTree, AABB,
};

use super::{offset_closed_polygon_i_overlay, OverlayPolygon, PolygonOffsetOptions};
use crate::CadError;

type XY = [f64; 2];

/// Aggregate input budget, including holes and all obstacles.
pub const MAX_VERTICES: usize = 65_536;
/// geo validates interior rings pairwise, so bound those separately.
pub const MAX_HOLES: usize = 256;
/// Limit work before filtering, even if the caller requests just one point.
pub const MAX_CANDIDATES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementMode {
    Grid,
    Boundary,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacementOptions {
    pub mode: PlacementMode,
    pub min_spacing: f64,
    pub margin: f64,
    /// Greedy farthest-first limit. Without a limit, preserve scan order.
    pub count: Option<usize>,
}

fn checked_polygon(input: &OverlayPolygon, budget: &mut usize) -> Result<Polygon, CadError> {
    let mut ring = |points: &[XY]| -> Result<LineString, CadError> {
        *budget = budget
            .checked_sub(points.len())
            .ok_or_else(|| CadError::invalid_args("placement vertex limit exceeded"))?;
        if points.len() < 3
            || points
                .iter()
                .flatten()
                .any(|x| !x.is_finite() || x.abs() > 1e12)
        {
            return Err(CadError::invalid_args(
                "placement requires finite rings with at least three vertices within ±1e12",
            ));
        }
        Ok(LineString::from(points.to_vec()))
    };
    let shell = ring(&input.exterior)?;
    let holes = input
        .holes
        .iter()
        .map(|h| ring(h))
        .collect::<Result<Vec<_>, _>>()?;
    let polygon = Polygon::new(shell, holes);
    if !polygon.is_valid() {
        return Err(CadError::invalid_args("invalid placement polygon or hole"));
    }
    Ok(polygon)
}

fn relative(p: XY, origin: XY) -> XY {
    [p[0] - origin[0], p[1] - origin[1]]
}

fn distance(a: XY, b: XY) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

// Rank in the same point-local frame used to enforce clearance. Computing
// a closest point in world space first can round a diagonal past a nearer edge.
struct Edge(Line<XY>);

impl Edge {
    fn delta(&self, p: XY) -> XY {
        let a = relative(self.0.from, p);
        let b = relative(self.0.to, p);
        // Interpolating a distant foot can add a spurious tangential component,
        // making the distance to an axis-aligned edge look larger than it is.
        if a[0] == b[0] || a[1] == b[1] {
            return std::array::from_fn(|j| 0.0_f64.clamp(a[j].min(b[j]), a[j].max(b[j])));
        }
        Line::new(a, b).nearest_point(&[0.0, 0.0])
    }
}

impl rstar::RTreeObject for Edge {
    type Envelope = AABB<XY>;
    fn envelope(&self) -> Self::Envelope {
        self.0.envelope()
    }
}

impl rstar::PointDistance for Edge {
    fn distance_2(&self, p: &XY) -> f64 {
        let [x, y] = self.delta(*p);
        x * x + y * y
    }
}

type Blocker = GeomWithData<Rectangle<XY>, IntervalTreeMultiPolygon<f64>>;

/// Each polygon gets its own interval index so overlapping obstacles never
/// cancel. The exterior allows contact, while even a hole rim is blocked.
struct FreeSpace {
    shell: IntervalTreeMultiPolygon<f64>,
    blocked: RTree<Blocker>,
    edges: RTree<Edge>,
    snap: f64,
}

fn bounds(polygon: &Polygon) -> Result<geo::Rect, CadError> {
    polygon
        .bounding_rect()
        .ok_or_else(|| CadError::invalid_args("empty polygon"))
}

impl FreeSpace {
    fn new(
        region: &Polygon,
        obstacles: &[OverlayPolygon],
        budget: &mut usize,
    ) -> Result<Self, CadError> {
        // Orient the indexed exterior so its left side is always the interior.
        // Sampling still follows the caller's original vertex order.
        let shell = Polygon::new(region.exterior().clone(), vec![]).orient(Direction::Default);
        let mut blocked = Vec::new();
        for hole in region.interiors() {
            blocked.push(Polygon::new(hole.clone(), vec![]));
        }
        for obstacle in obstacles {
            blocked.push(checked_polygon(obstacle, budget)?.orient(Direction::Default));
        }
        let edges = std::iter::once(&shell)
            .chain(&blocked)
            .flat_map(|poly| poly.lines_iter())
            .filter(|line| line.start != line.end)
            .map(|line| Edge(Line::new(line.start.into(), line.end.into())))
            .collect();
        let mut indexed = Vec::with_capacity(blocked.len());
        for poly in blocked {
            let bbox = bounds(&poly)?;
            indexed.push(GeomWithData::new(
                Rectangle::from_corners(bbox.min().into(), bbox.max().into()),
                IntervalTreeMultiPolygon::new(&MultiPolygon(vec![poly])),
            ));
        }
        let bbox = bounds(region)?;
        let scale = cad_kernel::ScaleContext::new(bbox.width(), bbox.height(), &[], 0, None);
        Ok(Self {
            shell: IntervalTreeMultiPolygon::new(&MultiPolygon(vec![shell])),
            blocked: RTree::bulk_load(indexed),
            edges: RTree::bulk_load(edges),
            snap: scale.geom_eps(),
        })
    }

    fn inside(&self, xy: XY) -> bool {
        let point = Point::from(xy);
        self.shell.intersects(&point)
            && !self
                .blocked
                .locate_in_envelope_intersecting(AABB::from_point(xy))
                .any(|poly| poly.data.intersects(&point))
    }

    fn accepts_grid(&self, p: XY, margin: f64) -> bool {
        self.inside(p)
            && (margin == 0.0
                || self
                    .edges
                    .nearest_neighbor(p)
                    .is_some_and(|edge| distance([0.0, 0.0], edge.delta(p)) >= margin))
    }
}

fn too_dense() -> CadError {
    CadError::invalid_args("placement candidate limit exceeded; increase minSpacing")
}

fn grid(region: &Polygon, opts: PlacementOptions) -> Result<Vec<XY>, CadError> {
    let bounds = bounds(region)?;
    let lo = bounds.min();
    let hi = bounds.max();
    // Round toward the interior if adding the margin lost a fraction of a unit in the last place.
    let start = |v: f64| {
        let first = v + opts.margin;
        if first - v < opts.margin {
            first.next_up()
        } else {
            first
        }
    };
    let x = start(lo.x);
    let y = start(lo.y);
    let width = hi.x - opts.margin - x;
    let height = hi.y - opts.margin - y;
    if width < 0.0 || height < 0.0 {
        return Ok(vec![]);
    }
    let steps = |span: f64| ((span / opts.min_spacing).floor() as usize).saturating_add(1);
    let (cols, rows) = (steps(width), steps(height));
    if rows.saturating_mul(cols) > MAX_CANDIDATES {
        return Err(too_dense());
    }
    // Direct multiplication alone can put adjacent decimal steps a few
    // ulps too close. Correct the coordinate, keeping the spacing test strict.
    let axis = |origin: f64, n: usize| {
        let mut prev = origin;
        (0..n).map(move |i| {
            let nominal = (i as f64).mul_add(opts.min_spacing, origin);
            let mut value = nominal;
            if i > 0 && nominal - prev < opts.min_spacing {
                value = prev + opts.min_spacing;
                if value - prev < opts.min_spacing {
                    value = value.next_up();
                }
            }
            prev = value;
            value
        })
    };
    let xs: Vec<_> = axis(x, cols).collect();
    let mut points = Vec::with_capacity(rows * cols);
    for y in axis(y, rows) {
        points.extend(xs.iter().map(|&x| [x, y]));
    }
    Ok(points)
}

fn advance(v: f64, delta: f64) -> f64 {
    if delta > 0.0 {
        v.next_up()
    } else if delta < 0.0 {
        v.next_down()
    } else {
        v
    }
}

impl FreeSpace {
    // The integer offset can move a miter by a fraction of a grid cell.
    // Recover the intersection of its two supporting offsets when the source
    // edges share a corner. Use the outgoing ray first, regardless of the
    // R-tree tie order. The signed cross flips the bisector at a reflex vertex.
    fn miter(&self, sample: XY, origin: XY, margin: f64) -> Option<XY> {
        let world = std::array::from_fn(|j| origin[j] + sample[j]);
        let mut it = self.edges.nearest_neighbor_iter(world);
        let (a, b) = (&it.next()?.0, &it.next()?.0);
        let (corner, left, right) = if a.from == b.to {
            (a.from, a.to, b.from)
        } else if a.to == b.from {
            (a.to, b.to, a.from)
        } else {
            return None;
        };
        let u = relative(left, corner);
        let v = relative(right, corner);
        let cross = u[0] * v[1] - u[1] * v[0];
        if cross == 0.0 {
            return None;
        }
        let base = relative(corner, origin);
        let (lu, lv) = (distance(left, corner), distance(right, corner));
        let exact = std::array::from_fn(|j| base[j] + (lu * v[j] + lv * u[j]) * margin / cross);
        (distance(exact, sample) <= self.snap).then_some(exact)
    }

    // Advance along the edge far enough that even the coarser coordinate
    // can represent its part of the step. Keep the two components coupled.
    fn next_on_edge(&self, prev: XY, step: XY, end: XY, opts: PlacementOptions) -> Option<XY> {
        let mut scale = 1.0_f64;
        for (p, v) in prev.into_iter().zip(step) {
            if v == 0.0 {
                continue;
            }
            let mut q = p + v;
            if (q - p).abs() < v.abs() {
                q = advance(q, v);
            }
            scale = scale.max((q - p) / v);
        }
        if !scale.is_finite() {
            return None;
        }
        let next: XY = std::array::from_fn(|j| step[j].mul_add(scale, prev[j]));
        let [x, y] = std::array::from_fn(|j| advance(next[j], step[j]));
        // Consider the adjacent roundings at this step. All still have to
        // pass the geometric checks and lie before the end of this edge.
        [next, [x, y], [next[0], y], [x, next[1]]]
            .into_iter()
            .find_map(|target| {
                let p = self.boundary_point(target, [0.0, 0.0], opts.margin)?;
                let remaining = relative(end, p);
                (distance(prev, p) >= opts.min_spacing
                    && remaining[0] * step[0] + remaining[1] * step[1] > 0.0)
                    .then_some(p)
            })
    }

    // Keep the unrounded sample for the offset adapter's snap check. Test the
    // actual returned coordinates in the same frame, including after a repair.
    fn boundary_point(&self, sample: XY, origin: XY, margin: f64) -> Option<XY> {
        let mut p = [origin[0] + sample[0], origin[1] + sample[1]];
        if margin == 0.0 && !self.shell.intersects(&Point::from(p)) {
            // Interpolation can round just outside a sloping exterior.
            // Cover the multiply-add, residual addition and division roundings.
            let [mut lo_x, mut lo_y] = p;
            let [mut hi_x, mut hi_y] = p;
            for _ in 0..3 {
                lo_x = lo_x.next_down();
                lo_y = lo_y.next_down();
                hi_x = hi_x.next_up();
                hi_y = hi_y.next_up();
                for q in [[lo_x, lo_y], [lo_x, hi_y], [hi_x, lo_y], [hi_x, hi_y]] {
                    if self.inside(q) {
                        return Some(q);
                    }
                }
            }
            return None;
        }
        if !self.inside(p) {
            return None;
        }
        if margin == 0.0 {
            return Some(p);
        }
        for attempt in 0..=2 {
            let edge = self.edges.nearest_neighbor(p)?;
            let q = edge.delta(p);
            let d = q[0].hypot(q[1]);
            if d >= margin {
                return (attempt == 0 || self.inside(p)).then_some(p);
            }
            let local = Line::new(relative(edge.0.from, origin), relative(edge.0.to, origin));
            if attempt == 2
                || d == 0.0
                || margin - distance(sample, local.nearest_point(&sample)) > self.snap
            {
                return None;
            }
            // Round away from this edge, then check again at the other side of a corner.
            for j in 0..2 {
                let delta = -q[j];
                let projected = (delta / d).mul_add(margin - d, p[j]);
                p[j] = advance(projected, delta);
            }
        }
        None
    }
}

// Leave room for rounding both endpoints of a step to the world lattice.
// Exact lattice steps (including integral diagonals) need no reserve.
fn boundary_pitch(ring: &[XY], origin: XY, spacing: f64) -> f64 {
    let mut rounding = 0.0_f64;
    let mut exact = true;
    for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        let len = distance(*a, *b);
        if len == 0.0 {
            continue;
        }
        for j in 0..2 {
            let step = (b[j] - a[j]) * spacing / len;
            let start = origin[j] + a[j];
            let end = origin[j] + b[j];
            exact &= start + step - start == step && end - step - end == -step;
            let size = start.abs().max(end.abs()).max(len);
            rounding = rounding.max(size.next_up() - size);
        }
    }
    if exact {
        spacing
    } else {
        spacing + 2.0 * std::f64::consts::SQRT_2 * rounding
    }
}

fn boundary(
    region: &OverlayPolygon,
    origin: XY,
    space: &FreeSpace,
    opts: PlacementOptions,
) -> Result<Vec<XY>, CadError> {
    let mut points = Vec::new();
    let mut budget = MAX_CANDIDATES;
    let mut sample = |ring: &[XY]| -> Result<(), CadError> {
        let pitch = boundary_pitch(ring, origin, opts.min_spacing);
        // Each nonempty edge owns its start, never its end.
        for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            let len = distance(*a, *b);
            if len == 0.0 {
                continue;
            }
            let requested = (len / opts.min_spacing).ceil().max(1.0) as usize;
            budget = budget.checked_sub(requested).ok_or_else(too_dense)?;
            // Unoffset vertices are exact inputs. Reserve a full interval to
            // the next corner. Inset joins can be clipped or unrepresentable,
            // so keep sampling up to them and let selection settle overlaps.
            let (n, step) = if opts.margin == 0.0 {
                let n = (len / pitch).floor().max(1.0) as usize;
                (n, relative(*b, *a).map(|v| v / n as f64))
            } else {
                let n = (len / pitch).ceil().max(1.0) as usize;
                (n, relative(*b, *a).map(|v| v * pitch / len))
            };
            let mut previous = None;
            for i in 0..n {
                let nominal = if i == 0 {
                    *a
                } else if opts.margin == 0.0 {
                    // Retain the residual of the first product when interpolating
                    // across zero. The sum can be much smaller than either term.
                    std::array::from_fn(|j| {
                        let weight = (n - i) as f64;
                        let part = weight * a[j];
                        let residual = weight.mul_add(a[j], -part);
                        ((i as f64).mul_add(b[j], part) + residual) / n as f64
                    })
                } else {
                    std::array::from_fn(|j| (i as f64).mul_add(step[j], a[j]))
                };
                let Some(mut p) = space.boundary_point(nominal, origin, opts.margin) else {
                    previous = None;
                    continue;
                };
                // A rounded sample may fall just short of the previous step.
                // Restart at the previous representable point, staying within
                // this sampling interval even on a nearly axis-aligned edge.
                if let Some(prev) = previous.filter(|&v| distance(v, p) < opts.min_spacing) {
                    let end = std::array::from_fn(|j| origin[j] + b[j]);
                    p = space
                        .next_on_edge(prev, step, end, opts)
                        .filter(|&q| distance(p, q) < opts.min_spacing)
                        .unwrap_or(p);
                }
                previous = Some(p);
                points.push(p);
            }
        }
        Ok(())
    };
    if opts.margin == 0.0 {
        sample(&region.exterior)?;
    } else {
        let local: Vec<_> = region
            .exterior
            .iter()
            .map(|&p| relative(p, origin))
            .collect();
        let inset = offset_closed_polygon_i_overlay(
            &local,
            -opts.margin,
            &PolygonOffsetOptions::default(),
        )?;
        for mut polygon in inset.polygons {
            for p in &mut polygon.exterior {
                if let Some(exact) = space.miter(*p, origin, opts.margin) {
                    *p = exact;
                }
            }
            sample(&polygon.exterior)?;
        }
    }
    Ok(points)
}

fn separation(tree: &RTree<XY>, p: XY) -> f64 {
    tree.nearest_neighbor(p)
        .map_or(f64::INFINITY, |q| distance(*q, p))
}

fn select(points: Vec<XY>, opts: PlacementOptions) -> Vec<XY> {
    let mut tree = RTree::new();
    let mut output = Vec::new();
    let Some(limit) = opts.count else {
        for p in points {
            if separation(&tree, p) >= opts.min_spacing {
                tree.insert(p);
                output.push(p);
            }
        }
        return output;
    };

    // Adding points can only decrease a candidate's nearest distance. Refresh
    // just the largest stale upper bound until it still wins after refresh.
    // Positive IEEE distances sort by bits. Ties favor the earlier candidate.
    let mut queue: BinaryHeap<_> = (0..points.len())
        .map(|i| (f64::INFINITY.to_bits(), Reverse(i)))
        .collect();
    while let Some((bound, index)) = queue.pop() {
        let p = points[index.0];
        let d = separation(&tree, p);
        if d < opts.min_spacing {
            continue;
        }
        if d.to_bits() < bound {
            queue.push((d.to_bits(), index));
            continue;
        }
        output.push(p);
        if output.len() == limit {
            break;
        }
        tree.insert(p);
    }
    output
}

/// Sample feasible points. A fully blocked or collapsed region yields an empty
/// vector. The count is an upper bound, never a reason to relax clearance.
pub fn place_points(
    region: &OverlayPolygon,
    obstacles: &[OverlayPolygon],
    opts: PlacementOptions,
) -> Result<Vec<XY>, CadError> {
    if !opts.min_spacing.is_finite() || opts.min_spacing <= 0.0 {
        return Err(CadError::invalid_args(
            "minSpacing must be finite and positive",
        ));
    }
    if !(0.0..=1e11).contains(&opts.margin) {
        return Err(CadError::invalid_args("margin must be within [0, 1e11]"));
    }
    if opts
        .count
        .is_some_and(|n| !(1..=MAX_CANDIDATES).contains(&n))
    {
        return Err(CadError::invalid_args("placement count out of range"));
    }
    let total_holes = obstacles
        .iter()
        .fold(region.holes.len(), |n, p| n.saturating_add(p.holes.len()));
    if total_holes > MAX_HOLES {
        return Err(CadError::invalid_args("placement hole limit exceeded"));
    }
    let mut budget = MAX_VERTICES;
    let polygon = checked_polygon(region, &mut budget)?;
    let space = FreeSpace::new(&polygon, obstacles, &mut budget)?;
    let candidates = match opts.mode {
        PlacementMode::Grid => {
            let mut candidates = grid(&polygon, opts)?;
            candidates.retain(|&p| space.accepts_grid(p, opts.margin));
            candidates
        }
        PlacementMode::Boundary => boundary(
            region,
            if opts.margin == 0.0 {
                [0.0, 0.0]
            } else {
                bounds(&polygon)?.center().into()
            },
            &space,
            opts,
        )?,
    };
    Ok(select(candidates, opts))
}

#[cfg(test)]
mod tests;
