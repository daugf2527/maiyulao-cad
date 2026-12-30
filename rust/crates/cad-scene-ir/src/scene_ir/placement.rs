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

fn distance(a: XY, b: XY) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

type Blocker = GeomWithData<Rectangle<XY>, IntervalTreeMultiPolygon<f64>>;

/// Each polygon gets its own interval index so overlapping obstacles never
/// cancel. The exterior allows contact, while even a hole rim is blocked.
struct FreeSpace {
    shell: IntervalTreeMultiPolygon<f64>,
    blocked: RTree<Blocker>,
    edges: RTree<Line<XY>>,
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
        let shell = Polygon::new(region.exterior().clone(), vec![]);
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
            .map(|line| Line::new(line.start.into(), line.end.into()))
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

    fn accepts(&self, xy: &mut XY, opts: PlacementOptions) -> bool {
        if !self.inside(*xy) {
            return false;
        }
        if opts.margin == 0.0 {
            return true;
        }
        // The integer offset adapter can round an inset toward the source
        // edge. Project back to the requested clearance, at most once per
        // side of a corner. Only the strict final distance can admit a point.
        for attempt in 0..=2 {
            let Some(edge) = self.edges.nearest_neighbor(*xy) else {
                return false;
            };
            let q = edge.nearest_point(xy);
            let d = distance(*xy, q);
            if d >= opts.margin {
                return attempt == 0 || self.inside(*xy);
            }
            if opts.mode == PlacementMode::Grid
                || attempt == 2
                || d == 0.0
                || opts.margin - d > self.snap
            {
                return false;
            }
            for (v, base) in xy.iter_mut().zip(q) {
                let delta = *v - base;
                let projected = (delta / d).mul_add(opts.margin, base);
                *v = if delta > 0.0 {
                    projected.next_up()
                } else if delta < 0.0 {
                    projected.next_down()
                } else {
                    base
                };
            }
        }
        false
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

fn boundary(region: &OverlayPolygon, opts: PlacementOptions) -> Result<Vec<XY>, CadError> {
    let mut points = Vec::new();
    let mut sample = |ring: &[XY]| -> Result<(), CadError> {
        // Each nonempty edge owns its start, never its end.
        for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            let len = distance(*a, *b);
            if len == 0.0 {
                continue;
            }
            let n = (len / opts.min_spacing).ceil().max(1.0) as usize;
            if n > MAX_CANDIDATES - points.len() {
                return Err(too_dense());
            }
            for i in 0..n {
                let t = i as f64 * opts.min_spacing / len;
                points.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            }
        }
        Ok(())
    };
    if opts.margin == 0.0 {
        sample(&region.exterior)?;
    } else {
        let inset = offset_closed_polygon_i_overlay(
            &region.exterior,
            -opts.margin,
            &PolygonOffsetOptions::default(),
        )?;
        for polygon in inset.polygons {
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
    let mut candidates = match opts.mode {
        PlacementMode::Grid => grid(&polygon, opts)?,
        PlacementMode::Boundary => boundary(region, opts)?,
    };
    candidates.retain_mut(|p| space.accepts(p, opts));
    Ok(select(candidates, opts))
}

#[cfg(test)]
mod tests;
