//! Canonical single-source geometry & pattern extraction for `HATCH` entities.
//!
//! Produces structured `HatchGeometry` (`pattern` metadata + `boundary_loops` with
//! topological `role`: `"outer"` / `"hole"` / `"disjoint"` / `"island"`, `parent_index`,
//! `edge_types`, optional `bulges`, `area`, and `bbox`) directly from projected rings
//! so downstream consumers can reliably reconstruct hatches without confusing disjoint
//! regions with holes.

use crate::curves::{display_arc_steps, eval_hatch_spline_edge_2d, visit_placed_bulge_poly};
use crate::geom2d::{contour_signed_area, point_in_polygon};
use crate::mat2d::effective_bulge;
use crate::transform::{positive_sweep, Mat4};
use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, HatchPatternType, HatchStyleType};
use serde::{Deserialize, Serialize};

/// Project only after applying the full block placement. Boundary coordinates
/// and pattern origins share the same object plane.
pub fn hatch_plane(h: &Hatch, world: &Mat4) -> Mat4 {
    let axes = Mat4::from_ocs_arbitrary_axis(h.normal);
    let placed = if h.is_mpolygon {
        let offset = h.mpolygon_x_direction;
        world.mul(&Mat4::translation(offset.x, offset.y, 0.0))
    } else {
        *world
    };
    placed.mul(&axes).mul(&Mat4::translation(0.0, 0.0, h.elevation))
}

/// Build an OCS `kurbo::Arc` from a circular or elliptic `HATCH` boundary edge.
///
/// The reader has already converted ellipse angles to parameters in radians.
pub fn hatch_arc(edge: &BoundaryEdge) -> Option<kurbo::Arc> {
    let (center, rx, ry, rotation, start, end, ccw) = match edge {
        BoundaryEdge::CircularArc(e) => (
            e.center,
            e.radius.abs(),
            e.radius.abs(),
            0.0,
            e.start_angle,
            e.end_angle,
            e.counter_clockwise,
        ),
        BoundaryEdge::EllipticArc(e) => {
            let axis = e.major_axis_endpoint;
            let r = axis.x.hypot(axis.y);
            (
                e.center,
                r,
                r * e.minor_axis_ratio.abs(),
                axis.y.atan2(axis.x),
                e.start_angle,
                e.end_angle,
                e.counter_clockwise,
            )
        }
        _ => return None,
    };
    if !rx.is_finite() || rx <= 1e-12 || !ry.is_finite() || !start.is_finite() || !end.is_finite() {
        return None;
    }
    let sweep = positive_sweep(start, end)?;
    let sign = if ccw { 1.0 } else { -1.0 };
    Some(kurbo::Arc::new(
        (center.x, center.y),
        (rx, ry),
        sign * start,
        sign * sweep,
        rotation,
    ))
}

/// Project up to `limit` non-degenerate `HATCH` boundary paths into 2D scene loops.
pub fn hatch_boundary_loops(
    paths: &[BoundaryPath],
    plane: &Mat4,
    limit: usize,
) -> Vec<Vec<[f64; 2]>> {
    project_hatch_loops(paths, plane, limit, |_, n| n, |_| {})
}

/// Project `HATCH` boundary paths into 2D scene loops with customizable arc refinement
/// and accepted-path index callback.
pub fn project_hatch_loops(
    paths: &[BoundaryPath],
    plane: &Mat4,
    limit: usize,
    steps: impl Fn(f64, usize) -> usize,
    mut accepted: impl FnMut(usize),
) -> Vec<Vec<[f64; 2]>> {
    use kurbo::ParamCurve;

    let mut loops = Vec::with_capacity(paths.len().min(limit));
    for (index, path) in paths.iter().enumerate() {
        if loops.len() >= limit {
            break;
        }
        let est_pts: usize = path
            .edges
            .iter()
            .map(|edge| match edge {
                BoundaryEdge::Polyline(hp) => hp.vertices.len().saturating_add(usize::from(hp.is_closed)),
                BoundaryEdge::Line(_) => 2,
                BoundaryEdge::CircularArc(_) | BoundaryEdge::EllipticArc(_) => 16,
                BoundaryEdge::Spline(sp) => sp.control_points.len().saturating_mul(4).max(16),
            })
            .sum();
        let mut path_pts: Vec<[f64; 2]> = Vec::with_capacity(est_pts);
        let mut push_ocs = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                let (wx, wy) = plane.apply_xy(x, y);
                if wx.is_finite() && wy.is_finite() {
                    path_pts.push([wx, wy]);
                }
            }
        };
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Polyline(hp) => {
                    visit_placed_bulge_poly(
                        hp.vertices.iter().map(|v| ([v.x, v.y], v.z)),
                        hp.is_closed,
                        plane,
                        |angle, r| steps(angle, display_arc_steps(angle, r)),
                        |[x, y]| push_ocs(x, y),
                    );
                }
                BoundaryEdge::Line(l) => {
                    push_ocs(l.start.x, l.start.y);
                    push_ocs(l.end.x, l.end.y);
                }
                BoundaryEdge::CircularArc(_) | BoundaryEdge::EllipticArc(_) => {
                    let Some(arc) = hatch_arc(edge) else {
                        continue;
                    };
                    let angle = arc.sweep_angle.abs();
                    let n = steps(angle, ((angle * 8.0).ceil() as usize).clamp(4, 32));
                    for i in 0..=n {
                        let p = arc.eval(i as f64 / n as f64);
                        push_ocs(p.x, p.y);
                    }
                }
                BoundaryEdge::Spline(sp) => {
                    for (sx, sy) in eval_hatch_spline_edge_2d(sp) {
                        push_ocs(sx, sy);
                    }
                }
            }
        }
        if path_pts.is_empty() {
            continue;
        }
        // Skip degenerate zero-extent boundary loops anywhere in coordinate space
        // (translation- and rotation-invariant; avoids ODA DXF zero-extent island artifacts).
        let mut px0 = f64::INFINITY;
        let mut py0 = f64::INFINITY;
        let mut px1 = f64::NEG_INFINITY;
        let mut py1 = f64::NEG_INFINITY;
        for &[x, y] in &path_pts {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        if (px1 - px0).abs() <= 1e-15 && (py1 - py0).abs() <= 1e-15 {
            continue;
        }
        accepted(index);
        loops.push(path_pts);
    }
    loops
}

/// Pattern fill metadata for a `HATCH` entity.
#[derive(Debug, Clone, Serialize)]
pub struct HatchPatternMeta {
    pub name: String,
    pub is_solid: bool,
    pub pattern_type: &'static str,
    pub style: &'static str,
    pub scale: f64,
    pub angle_deg: f64,
    pub is_double: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<[f64; 2]>,
}

/// Structured representation of one projected `HATCH` boundary loop.
#[derive(Debug, Clone, Serialize)]
pub struct HatchBoundaryLoop {
    /// Original index inside `Hatch::paths`.
    pub index: usize,
    /// Geometric containment role: `"outer"`, `"hole"`, `"disjoint"`, or `"island"`.
    pub role: &'static str,
    /// For `"hole"` or `"island"`, the `index` of the immediately enclosing loop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_index: Option<usize>,
    /// Number of loops around this one.
    #[serde(skip)]
    pub depth: usize,
    pub closed: bool,
    pub edge_types: Vec<&'static str>,
    pub points: Vec<[f64; 2]>,
    /// Per-vertex polyline bulge factors (sign-adjusted for mirrored transforms) when the
    /// source boundary path is a single `PolylineEdge` with non-zero bulges.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bulges: Option<Vec<f64>>,
    pub area: f64,
    pub bbox: [f64; 4],
    /// The stored edges of the loop in the plane of `points`, present when one of them is a
    /// circular or elliptic arc or a bulge. `points` samples those arcs with display chords;
    /// Boolean operations sample `curve` as finely as the row's `area`, so they measure it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub curve: Vec<HatchLoopEdge>,
}

/// One stored edge of a `HATCH` loop, or a run of straight ones, in the plane of `points`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HatchLoopEdge {
    /// Straight edges joined end to end: lines, unbulged polyline sides, or spline samples.
    Lines { points: Vec<[f64; 2]> },
    /// The points `center + u·cos(t) + v·sin(t)` for `t` from `start_angle` through
    /// `start_angle + sweep`, an ellipse when `u` and `v` differ in length or are not
    /// perpendicular. `start` and `end` are its exact ends, which the fill joins to the
    /// neighbouring edges.
    Arc {
        center: [f64; 2],
        u: [f64; 2],
        v: [f64; 2],
        start_angle: f64,
        sweep: f64,
        start: [f64; 2],
        end: [f64; 2],
    },
}

impl HatchLoopEdge {
    /// Where the edge starts, `None` for a run without points.
    pub fn start(&self) -> Option<[f64; 2]> {
        match self {
            Self::Lines { points } => points.first().copied(),
            Self::Arc { start, .. } => Some(*start),
        }
    }

    /// Apply `p' = s·p + (tx, ty)`, the similarity that places a model row on a sheet.
    pub fn scale_shift(&mut self, s: f64, tx: f64, ty: f64) {
        let place = |p: &mut [f64; 2]| *p = [p[0] * s + tx, p[1] * s + ty];
        match self {
            Self::Lines { points } => points.iter_mut().for_each(place),
            Self::Arc { center, u, v, start, end, .. } => {
                for p in [center, start, end] {
                    place(p);
                }
                for axis in [u, v] {
                    *axis = [axis[0] * s, axis[1] * s];
                }
            }
        }
    }
}

/// Canonical structured geometry for a `HATCH` entity (returned under `query --include-points`).
#[derive(Debug, Clone, Serialize)]
pub struct HatchGeometry {
    pub pattern: HatchPatternMeta,
    pub boundary_loops: Vec<HatchBoundaryLoop>,
    /// The hatch style (DXF group 75) that fills `boundary_loops`. Absent while the loops
    /// are the stored boundary paths, which `pattern.style` fills. Set when the loops were
    /// replaced by rings that already are the filled surface (see
    /// [`HatchGeometry::replace_with_filled_rings`]): re-solving those with the authored
    /// style would read the holes of the resolved fill as boundaries again (an `Ignore`
    /// hatch would fill them). `pattern.style` keeps describing the source entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boundary_style: Option<&'static str>,
}

/// The name of a hatch style as `pattern.style` and `boundary_style` write it.
pub fn hatch_style_name(style: HatchStyleType) -> &'static str {
    match style {
        HatchStyleType::Normal => "Normal",
        HatchStyleType::Outer => "Outer",
        HatchStyleType::Ignore => "Ignore",
    }
}

impl HatchGeometry {
    /// Replace the loops by `rings`, the resolved filled surface of the row (the pieces a
    /// viewport clip cut the fill into), which `style` fills. The row's packed paths must
    /// be filled with the same `style`, so `loops`, `booleanPolygons()` and the drawn fill
    /// read one surface.
    pub fn replace_with_filled_rings(&mut self, rings: &[Vec<[f64; 2]>], style: HatchStyleType) {
        self.boundary_loops = derived_boundary_loops(rings);
        self.boundary_style = Some(hatch_style_name(style));
    }
}

/// Bounding box of the finite points of a contour.
pub fn loop_bbox(pts: &[[f64; 2]]) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y] in pts {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    (min_x.is_finite() && min_y.is_finite()).then_some([min_x, min_y, max_x, max_y])
}

/// Fraction of a loop's bounding-box diagonal below which loop-nesting decisions treat a
/// length as round-off rather than geometry.
const NESTING_REL_TOL: f64 = 1e-6;

/// Round-off tolerance for nesting decisions about a loop with bounding box `bbox`:
/// [`NESTING_REL_TOL`] of its diagonal, and never below the rounding of coordinates of
/// its magnitude (a few ulps of its farthest corner from the origin).
///
/// It has no absolute CAD-unit floor, so it scales linearly with the drawing: a loop
/// scaled by a power of two gets a tolerance scaled by the same factor, and micro
/// (`1e-12`) and GIS (`1e12`) drawings get the same decisions as millimetre ones.
fn nesting_tolerance(bbox: [f64; 4]) -> f64 {
    let diag = (bbox[2] - bbox[0]).hypot(bbox[3] - bbox[1]);
    let magnitude = bbox.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
    let rounding = magnitude * f64::EPSILON * 16.0;
    let relative = crate::ScaleContext::relative_span_eps(diag, NESTING_REL_TOL);
    if rounding.is_finite() { relative.max(rounding) } else { relative }
}

/// Whether `inner` lies in `outer`, with a [`nesting_tolerance`] relative to `outer`.
pub fn bbox_contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    let eps = nesting_tolerance(outer);
    inner[0] >= outer[0] - eps
        && inner[1] >= outer[1] - eps
        && inner[2] <= outer[2] + eps
        && inner[3] <= outer[3] + eps
}

/// A point strictly inside the contour under the even–odd rule, independent of the
/// vertex the contour starts from; `None` for a contour with no interior.
///
/// [`loop_nesting`] decides "is ring *i* inside ring *j*" by testing one probe of *i*
/// against *j* with the boundary-inclusive [`point_in_polygon`]. For non-crossing rings
/// that answer is only meaningful when the probe is in the open interior of *i*: a
/// vertex or the vertex mean of a concave ring can sit on an edge it shares with an
/// adjacent ring, which then reads as a parent (#911).
///
/// Uses the scan-line construction of JTS / GEOS `InteriorPointArea`: a horizontal line
/// halfway between the two distinct vertex ordinates around the middle of the bounding
/// box (so it passes through no vertex), cut by the edges that straddle it, and the
/// midpoint of the widest inside interval.
///
/// JTS falls back to a vertex when that line meets the ring only in zero-width
/// intervals, which is the very probe #911 rules out. Real fills have such rings: a
/// loop whose region is two lobes joined by an edge it traverses out and back (a
/// zero-width spike through the middle of its bounding box, `canteen.dwg` HATCH
/// `50EC0` loop 6). So a middle line whose widest interval is not wider than the
/// ring's [`nesting_tolerance`] (relative to its size, with no absolute floor, so the
/// choice is the same at every drawing scale) is not trusted; instead every slab between two
/// consecutive distinct vertex ordinates is swept once and the widest inside interval
/// of all their mid-lines is taken (the lowest slab, then the leftmost interval, on a
/// tie). Every ring with area has a slab with a positive-width interval, so only rings
/// without interior get `None`.
///
/// Crossings are computed on edges oriented upwards and only the set of edges matters,
/// so every rotation and both directions of the same ring get the same point.
pub fn interior_probe_point(pts: &[[f64; 2]]) -> Option<[f64; 2]> {
    if pts.len() < 3 || !pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
        return None;
    }
    // Every non-horizontal edge as (lower end, upper end).
    let mut edges: Vec<([f64; 2], [f64; 2])> = Vec::with_capacity(pts.len());
    let mut a = pts[pts.len() - 1];
    for &b in pts {
        if a[1] < b[1] {
            edges.push((a, b));
        } else if b[1] < a[1] {
            edges.push((b, a));
        }
        a = b;
    }
    let mut ys: Vec<f64> = pts.iter().map(|p| p[1]).collect();
    ys.sort_by(f64::total_cmp);
    ys.dedup();
    if ys.len() < 2 {
        return None;
    }
    let bbox = loop_bbox(pts)?;
    let tolerance = nesting_tolerance(bbox);

    // JTS line: between the vertex ordinates at or below and strictly above the middle.
    let (min_y, max_y) = (ys[0], ys[ys.len() - 1]);
    let mid = min_y + 0.5 * (max_y - min_y);
    let above = ys.partition_point(|&y| y <= mid).clamp(1, ys.len() - 1);
    if let Some(scan_y) = slab_mid_line(ys[above - 1], ys[above]) {
        if let Some((width, x)) = widest_inside_interval(&edges, scan_y) {
            if width > tolerance {
                return Some([x, scan_y]);
            }
        }
    }

    // Sweep every slab, keeping the edges that span it active.
    edges.sort_by(|e, f| e.0[1].total_cmp(&f.0[1]));
    let mut next = 0;
    let mut active: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut best: Option<(f64, [f64; 2])> = None;
    for slab in ys.windows(2) {
        while next < edges.len() && edges[next].0[1] <= slab[0] {
            active.push(edges[next]);
            next += 1;
        }
        active.retain(|e| e.1[1] >= slab[1]);
        let Some(scan_y) = slab_mid_line(slab[0], slab[1]) else { continue };
        if let Some((width, x)) = widest_inside_interval(&active, scan_y) {
            if best.is_none_or(|(w, _)| width > w) {
                best = Some((width, [x, scan_y]));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// The horizontal line halfway between two consecutive distinct vertex ordinates, when
/// one exists strictly between them in floating point.
fn slab_mid_line(lo: f64, hi: f64) -> Option<f64> {
    let y = lo + 0.5 * (hi - lo);
    (lo < y && y < hi).then_some(y)
}

/// Width and midpoint of the widest even–odd inside interval on the line `y`, which
/// passes through no vertex; the leftmost one on a tie.
fn widest_inside_interval(edges: &[([f64; 2], [f64; 2])], y: f64) -> Option<(f64, f64)> {
    let mut xs: Vec<f64> = edges
        .iter()
        .filter(|(lo, hi)| lo[1] < y && y < hi[1])
        .map(|(lo, hi)| lo[0] + (y - lo[1]) * (hi[0] - lo[0]) / (hi[1] - lo[1]))
        .collect();
    xs.sort_by(f64::total_cmp);
    xs.chunks_exact(2)
        .map(|pair| (pair[1] - pair[0], pair[0] + 0.5 * (pair[1] - pair[0])))
        .filter(|&(width, x)| width > 0.0 && x.is_finite())
        .reduce(|best, cand| if cand.0 > best.0 { cand } else { best })
}

/// Nesting of a projected fill loop. Parent indices refer to the original input,
/// including any empty rings which have no geometry of their own.
#[derive(Debug, Clone, Copy)]
pub struct LoopNesting {
    pub bbox: [f64; 4],
    pub area: f64,
    pub depth: usize,
    pub parent: Option<usize>,
}

impl LoopNesting {
    pub fn is_external(self) -> bool {
        self.depth % 2 == 0
    }
}

/// Classify non-crossing rings once in world coordinates, before any export rounding.
/// Disjoint loops are pruned with the spatial index. Strict area ordering prevents
/// coincident loops from parenting each other without imposing a drawing-unit cutoff.
pub fn loop_nesting(rings: &[Vec<[f64; 2]>]) -> Vec<Option<LoopNesting>> {
    use rstar::primitives::{GeomWithData, Rectangle};
    use rstar::{RTree, AABB};
    let mut loops: Vec<_> = rings.iter().map(|ring| {
        let bbox = loop_bbox(ring)?;
        let area = contour_signed_area(ring).abs();
        Some(LoopNesting {
            bbox,
            area: if area.is_finite() { area } else { 0.0 },
            depth: 0,
            parent: None,
        })
    }).collect();
    if loops.len() < 2 {
        return loops;
    }
    let boxes = RTree::bulk_load(loops.iter().enumerate().filter_map(|(i, entry)| {
        let ring = entry.as_ref()?;
        let [x0, y0, x1, y1] = ring.bbox;
        (ring.area > 0.0).then(|| GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i))
    }).collect());
    for (i, ring) in rings.iter().enumerate() {
        let Some(mut inner) = loops[i].filter(|m| m.area > 0.0) else { continue };
        let Some(probe) = interior_probe_point(ring) else { continue };
        let mut best_area = f64::INFINITY;
        for node in boxes.locate_in_envelope_intersecting(AABB::from_point(probe)) {
            let j = node.data;
            let Some(outer) = loops[j] else { continue };
            if outer.area > inner.area && bbox_contains(outer.bbox, inner.bbox)
                && point_in_polygon(probe[0], probe[1], &rings[j])
            {
                inner.depth += 1;
                if outer.area < best_area || (outer.area == best_area && Some(j) < inner.parent) {
                    best_area = outer.area;
                    inner.parent = Some(j);
                }
            }
        }
        loops[i] = Some(inner);
    }
    loops
}

/// Role of each loop, `None` where the nesting has none. The largest top-level loop is `"outer"`.
pub fn loop_roles(nesting: &[Option<LoopNesting>]) -> Vec<Option<&'static str>> {
    let primary = nesting.iter().enumerate()
        .filter_map(|(i, m)| m.filter(|n| n.depth == 0).map(|n| (i, n.area)))
        .max_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i);
    nesting.iter().enumerate().map(|(i, info)| info.map(|info| match info.depth {
        0 if Some(i) == primary => "outer",
        0 => "disjoint",
        _ if info.is_external() => "island",
        _ => "hole",
    })).collect()
}

/// Build structured [`HatchGeometry`] from a `Hatch` entity and its already-projected
/// boundary rings (zero redundant curve tessellation).
pub fn extract_hatch_geometry(
    h: &Hatch,
    plane: &Mat4,
    rings: &[Vec<[f64; 2]>],
    path_indices: &[usize],
) -> HatchGeometry {
    let [a, b, c, d, _, _] = plane.to_affine2d();
    let mirrored = (a * d - b * c) < 0.0;

    let style_str = hatch_style_name(h.style);
    let pattern_type = match h.pattern_type {
        HatchPatternType::UserDefined => "user_defined",
        HatchPatternType::Predefined => "predefined",
        HatchPatternType::Custom => "custom",
    };
    // The authored origin can differ from both the first pattern line and a seed.
    let raw_origin = h
        .stored_pattern_origin()
        .or_else(|| h.pattern.lines.first().map(|line| line.base_point))
        .or_else(|| h.seed_points.first().copied());
    let origin = raw_origin.and_then(|o| {
        let (wx, wy) = plane.apply_xy(o.x, o.y);
        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
    });
    let pattern_name = if h.pattern.name.trim().is_empty() {
        if h.is_solid {
            "SOLID".to_string()
        } else {
            String::new()
        }
    } else {
        h.pattern.name.clone()
    };

    let pattern = HatchPatternMeta {
        name: pattern_name,
        is_solid: h.is_solid,
        pattern_type,
        style: style_str,
        scale: if h.pattern_scale.is_finite() {
            h.pattern_scale
        } else {
            1.0
        },
        angle_deg: if h.pattern_angle.is_finite() {
            h.pattern_angle.to_degrees()
        } else {
            0.0
        },
        is_double: h.is_double,
        origin,
    };

    let rings = &rings[..rings.len().min(path_indices.len())];
    let nesting = loop_nesting(rings);
    let roles = loop_roles(&nesting);
    let mut boundary_loops = Vec::with_capacity(rings.len());
    for (i, (ring, entry)) in rings.iter().zip(nesting.into_iter().zip(roles)).enumerate() {
        let (Some(info), Some(role)) = entry else { continue };
        let path_idx = path_indices[i];
        let path_opt = h.paths.get(path_idx);
        let mut edge_types: Vec<&'static str> = Vec::new();
        let mut bulges: Option<Vec<f64>> = None;
        let mut closed = ring.len() >= 3;
        if let Some(bp) = path_opt {
            for edge in &bp.edges {
                let kind = match edge {
                    BoundaryEdge::Line(_) => "line",
                    BoundaryEdge::CircularArc(_) => "circular_arc",
                    BoundaryEdge::EllipticArc(_) => "elliptic_arc",
                    BoundaryEdge::Spline(_) => "spline",
                    BoundaryEdge::Polyline(_) => "polyline",
                };
                if !edge_types.contains(&kind) {
                    edge_types.push(kind);
                }
            }
            if let [BoundaryEdge::Polyline(pe)] = bp.edges.as_slice() {
                closed = pe.is_closed || ring.len() >= 3;
                if pe.has_bulge() {
                    bulges = Some(
                        pe.vertices
                            .iter()
                            .map(|v| effective_bulge(v.z, mirrored))
                            .collect(),
                    );
                }
            }
        }
        boundary_loops.push(HatchBoundaryLoop {
            index: path_idx,
            role,
            parent_index: info.parent.map(|j| path_indices[j]),
            depth: info.depth,
            closed,
            edge_types,
            points: ring.clone(),
            bulges,
            area: info.area,
            bbox: info.bbox,
            curve: Vec::new(),
        });
    }
    HatchGeometry {
        pattern,
        boundary_loops,
        boundary_style: None,
    }
}

/// Loops of rings that no longer come from the stored boundary paths, such as the pieces a
/// viewport clip cut a `HATCH` into. They replace the stored loops, so every consumer of
/// `boundary_loops` (Boolean operations, loop ranges) reads the geometry the row shows.
///
/// `index` is the position of the ring in `rings` and `parent_index` the position of the
/// enclosing ring, since no path of the source entity matches a cut ring. The rings are
/// straight chords, so every loop has the single edge type `"line"` and no bulges.
pub fn derived_boundary_loops(rings: &[Vec<[f64; 2]>]) -> Vec<HatchBoundaryLoop> {
    let nesting = loop_nesting(rings);
    let roles = loop_roles(&nesting);
    rings
        .iter()
        .zip(nesting.into_iter().zip(roles))
        .enumerate()
        .filter_map(|(index, (ring, entry))| {
            let (Some(info), Some(role)) = entry else {
                return None;
            };
            Some(HatchBoundaryLoop {
                index,
                role,
                parent_index: info.parent,
                depth: info.depth,
                closed: ring.len() >= 3,
                edge_types: vec!["line"],
                points: ring.clone(),
                bulges: None,
                area: info.area,
                bbox: info.bbox,
                curve: Vec::new(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_hatch_classifies_outer_hole_island_and_disjoint() {
        let mut h = Hatch::new();
        h.is_solid = true;
        let outer = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let hole = vec![[10.0, 10.0], [90.0, 10.0], [90.0, 90.0], [10.0, 90.0]];
        let island = vec![[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]];
        let disjoint = vec![[200.0, 0.0], [220.0, 0.0], [220.0, 20.0], [200.0, 20.0]];
        let geom = extract_hatch_geometry(
            &h,
            &Mat4::IDENTITY,
            &[outer, hole, island, disjoint],
            &[0, 1, 2, 3],
        );
        assert_eq!(geom.pattern.name, "SOLID");
        assert_eq!(geom.boundary_loops.len(), 4);
        assert_eq!(geom.boundary_loops[0].role, "outer");
        assert_eq!(geom.boundary_loops[0].parent_index, None);
        assert_eq!(geom.boundary_loops[1].role, "hole");
        assert_eq!(geom.boundary_loops[1].parent_index, Some(0));
        assert_eq!(geom.boundary_loops[2].role, "island");
        assert_eq!(geom.boundary_loops[2].parent_index, Some(1));
        assert_eq!(geom.boundary_loops[3].role, "disjoint");
        assert_eq!(geom.boundary_loops[3].parent_index, None);
    }

    #[test]
    fn roles_follow_depth_and_the_largest_top_level_loop() {
        let square = |x: f64, y: f64, s: f64| vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]];
        let rings = [
            square(200.0, 0.0, 20.0),
            square(30.0, 30.0, 40.0),
            square(10.0, 10.0, 80.0),
            Vec::new(),
            square(0.0, 0.0, 100.0),
        ];
        assert_eq!(
            loop_roles(&loop_nesting(&rings)),
            [Some("disjoint"), Some("island"), Some("hole"), None, Some("outer")]
        );
        assert!(loop_roles(&[]).is_empty());
    }

    #[test]
    fn nesting_preserves_sparse_path_ids_and_rejects_partial_overlap() {
        let o = 1_000_000_000.;
        let rect = |l, r| vec![[o+l, o+l], [o+r, o+l], [o+r, o+r], [o+l, o+r]];
        let rings = [rect(2., 5.), vec![], rect(0., 8.), rect(7., 9.)];
        let geom = extract_hatch_geometry(&Hatch::new(), &Mat4::IDENTITY, &rings, &[3, 10, 21, 23]);
        assert_eq!(geom.boundary_loops[0].parent_index, Some(21));
        assert_eq!(geom.boundary_loops[0].area, 9.);
        assert_eq!(geom.boundary_loops[2].role, "disjoint");
        assert!(loop_nesting(&[rect(0., 8.), rect(0., 8.)]).into_iter()
            .all(|info| info.is_some_and(|m| m.parent.is_none())));
    }

    #[test]
    fn extract_hatch_with_nan_ring_does_not_panic_or_hijack_outer() {
        let mut h = Hatch::new();
        h.is_solid = true;
        let bad_nan = vec![
            [f64::NAN, 0.0],
            [10.0, f64::NAN],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        let valid_outer = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let geom = extract_hatch_geometry(
            &h,
            &Mat4::IDENTITY,
            &[bad_nan, valid_outer],
            &[0, 1],
        );
        assert_eq!(geom.boundary_loops.len(), 2);
        assert_eq!(geom.boundary_loops[0].area, 0.0);
        assert_eq!(geom.boundary_loops[1].role, "outer");
        assert!((geom.boundary_loops[1].area - 10_000.0).abs() < 1e-6);
    }

    #[test]
    fn derived_loops_name_ring_positions_and_nest_holes_islands_and_pieces() {
        let square = |x: f64, y: f64, s: f64| vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]];
        // Two pieces of a cut fill: the larger one keeps a hole with an island inside it.
        let rings = vec![
            square(0.0, 0.0, 10.0),
            square(2.0, 2.0, 6.0),
            square(4.0, 4.0, 2.0),
            square(20.0, 0.0, 3.0),
        ];
        let loops = derived_boundary_loops(&rings);
        let got: Vec<_> = loops.iter().map(|l| (l.index, l.role, l.parent_index)).collect();
        assert_eq!(
            got,
            [(0, "outer", None), (1, "hole", Some(0)), (2, "island", Some(1)), (3, "disjoint", None)]
        );
        for (lp, ring) in loops.iter().zip(&rings) {
            assert_eq!(&lp.points, ring);
            assert!(lp.closed && lp.bulges.is_none());
            assert_eq!(lp.edge_types, ["line"]);
            assert_eq!(Some(lp.bbox), loop_bbox(ring));
        }
        assert_eq!(loops.iter().map(|l| l.area).collect::<Vec<_>>(), [100.0, 36.0, 4.0, 9.0]);
        // Negative control: nothing to describe, and a ring without finite points is left out
        // without shifting the position of the rings after it.
        assert!(derived_boundary_loops(&[]).is_empty());
        let sparse = derived_boundary_loops(&[vec![[f64::NAN, 0.0]], square(0.0, 0.0, 1.0)]);
        assert_eq!(sparse.len(), 1);
        assert_eq!((sparse[0].index, sparse[0].role), (1, "outer"));
        // Rings that replace the stored paths name the style that fills them, while the
        // authored style of the entity stays; loops of stored paths name none.
        let mut h = Hatch::new();
        h.style = HatchStyleType::Ignore;
        let mut geom = extract_hatch_geometry(&h, &Mat4::IDENTITY, &rings, &[0, 1, 2, 3]);
        assert_eq!(geom.boundary_style, None);
        geom.replace_with_filled_rings(&rings[..2], HatchStyleType::Normal);
        assert_eq!((geom.boundary_style, geom.pattern.style), (Some("Normal"), "Ignore"));
        let roles: Vec<_> = geom.boundary_loops.iter().map(|l| (l.index, l.role, l.parent_index)).collect();
        assert_eq!(roles, [(0, "outer", None), (1, "hole", Some(0))]);
    }

    /// The rings of #911: a rectangle with a notch in its bottom edge (76 units²) and the
    /// U that fills the notch (14 units²). They share edges and do not overlap.
    fn notched_rect_and_u() -> (Vec<[f64; 2]>, Vec<[f64; 2]>) {
        let c = [[0., 0.], [3., 0.], [3., 6.], [7., 6.], [7., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let u = [[3., 6.], [3., 0.], [4., 0.], [4., 5.], [6., 5.], [6., 0.], [7., 0.], [7., 6.]];
        (c.to_vec(), u.to_vec())
    }

    fn rotations(ring: &[[f64; 2]]) -> impl Iterator<Item = Vec<[f64; 2]>> + '_ {
        (0..ring.len()).flat_map(move |k| {
            let r = [&ring[k..], &ring[..k]].concat();
            let mut rev = r.clone();
            rev.reverse();
            [r, rev]
        })
    }

    /// Distance from `p` to the nearest edge of the closed ring.
    fn boundary_distance(p: [f64; 2], ring: &[[f64; 2]]) -> f64 {
        let mut a = ring[ring.len() - 1];
        let mut best = f64::INFINITY;
        for &b in ring {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 {
                (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            best = best.min((p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy));
            a = b;
        }
        best
    }

    #[test]
    fn probe_point_is_strictly_inside_and_independent_of_the_start_vertex() {
        let (c, u) = notched_rect_and_u();
        let l_shape = vec![[0., 0.], [8., 0.], [8., 2.], [2., 2.], [2., 8.], [0., 8.]];
        let comb = vec![[0., 0.], [9., 0.], [9., 4.], [8., 4.], [8., 1.], [5., 1.], [5., 4.],
            [4., 4.], [4., 1.], [1., 1.], [1., 4.], [0., 4.]];
        for ring in [&c, &u, &l_shape, &comb] {
            let first = interior_probe_point(ring).expect("a ring with area has a probe");
            for rotated in rotations(ring) {
                let probe = interior_probe_point(&rotated).expect("probe");
                assert_eq!(probe, first, "rotation {rotated:?}");
                assert!(point_in_polygon(probe[0], probe[1], &rotated), "{probe:?} in {rotated:?}");
                assert!(boundary_distance(probe, &rotated) > 0.25, "{probe:?} near {rotated:?}");
            }
        }
        // Control: the vertex mean of the U, (5, 2.75), is outside it, and every vertex
        // of the U on the shared edges is on the boundary of the notched rectangle.
        assert!(!point_in_polygon(5.0, 2.75, &u));
        for v in [[3., 6.], [3., 0.], [7., 0.], [7., 6.]] {
            assert_eq!(boundary_distance(v, &c), 0.0);
        }
    }

    #[test]
    fn probe_point_rejects_rings_without_interior() {
        assert_eq!(interior_probe_point(&[]), None);
        assert_eq!(interior_probe_point(&[[0., 0.], [1., 1.]]), None);
        assert_eq!(interior_probe_point(&[[0., 0.], [1., 1.], [2., 2.]]), None);
        assert_eq!(interior_probe_point(&[[0., 0.], [5., 0.], [9., 0.]]), None);
        assert_eq!(interior_probe_point(&[[0., 0.], [1., 0.], [f64::NAN, 1.]]), None);
        assert_eq!(interior_probe_point(&[[0., 0.], [1., 0.], [1., f64::INFINITY]]), None);
    }

    #[test]
    fn loops_that_only_share_edges_are_disjoint_whatever_vertex_starts_them() {
        let (c, u) = notched_rect_and_u();
        for c_ring in rotations(&c) {
            for u_ring in rotations(&u) {
                for rings in [[c_ring.clone(), u_ring.clone()], [u_ring.clone(), c_ring.clone()]] {
                    let nesting = loop_nesting(&rings);
                    assert!(nesting.iter().all(|m| m.is_some_and(|m| m.depth == 0 && m.parent.is_none())),
                        "{rings:?}: {nesting:?}");
                    let roles = loop_roles(&nesting);
                    let (c_at, u_at) = if rings[0] == c_ring { (0, 1) } else { (1, 0) };
                    assert_eq!((roles[c_at], roles[u_at]), (Some("outer"), Some("disjoint")), "{rings:?}");
                }
            }
        }
    }

    #[test]
    fn holes_sharing_edges_with_their_outer_loop_stay_holes() {
        // A square hole in the corner, and a U-shaped hole along the bottom edge whose
        // vertex mean is outside it; both touch the outer square only along edges.
        let outer = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let corner = vec![[0., 0.], [4., 0.], [4., 4.], [0., 4.]];
        let u_hole = vec![[5., 0.], [9., 0.], [9., 6.], [8., 6.], [8., 1.], [6., 1.], [6., 6.], [5., 6.]];
        let island = vec![[1., 1.], [3., 1.], [3., 3.], [1., 3.]];
        for corner in rotations(&corner) {
            for u_hole in rotations(&u_hole) {
                let rings = [outer.clone(), corner.clone(), u_hole, island.clone()];
                let nesting = loop_nesting(&rings);
                assert_eq!(
                    loop_roles(&nesting),
                    [Some("outer"), Some("hole"), Some("hole"), Some("island")],
                    "{rings:?}"
                );
                let parents: Vec<_> = nesting.iter().map(|m| m.and_then(|m| m.parent)).collect();
                assert_eq!(parents, [None, Some(0), Some(0), Some(1)]);
            }
        }
    }

    /// Two lobes joined by an edge the ring traverses up and back down: a zero-width
    /// spike through the middle of the bounding box, as in `canteen.dwg` HATCH `50EC0`
    /// loop 6. `spike_dx` offsets the downward copy of the spike edge, so a non-zero
    /// value leaves a float-noise sliver instead of an exact zero-width interval.
    fn two_lobes_joined_by_a_spike(spike_dx: f64) -> Vec<[f64; 2]> {
        let back = 2.0 + spike_dx;
        vec![[0., 0.], [4., 0.], [4., 2.], [2., 2.], [2., 18.], [10., 18.], [10., 20.],
            [0., 20.], [0., 18.], [back, 18.], [back, 2.], [0., 2.]]
    }

    /// `canteen.dwg` HATCH `50EC0` loop 6 as `query --include-points` reports it.
    fn canteen_50ec0_loop_6() -> Vec<[f64; 2]> {
        vec![
            [33195.37146579975, 31975.871825352486],
            [33195.37146579975, 31977.67182535249],
            [33220.37146579975, 31977.67182535249],
            [33220.37146579975, 32527.671825352445],
            [33215.37146579963, 32527.671825352445],
            [33215.37146579963, 32577.671825352445],
            [33265.37146579963, 32577.671825352445],
            [33265.37146579963, 32572.671825352445],
            [33225.87146579963, 32572.671825352445],
            [33225.011076241906, 32572.604111225715],
            [33224.17187233057, 32572.402636192062],
            [33223.37451805106, 32572.072361235474],
            [33222.63864691202, 32571.621418821494],
            [33221.9823785031, 32571.060912648958],
            [33221.42187233056, 32570.404644240036],
            [33220.97092991659, 32569.66877310099],
            [33220.64065496001, 32568.871418821484],
            [33220.439179926354, 32568.03221491014],
            [33220.37146579963, 32567.171825352416],
            [33220.37146579975, 32529.471825352448],
            [33220.37146579975, 31977.67182535249],
            [33196.5714657997, 31977.071825352454],
            [33196.36308798651, 31977.053594656067],
            [33196.161041627725, 31976.999456497393],
            [33195.971465799725, 31976.911055836994],
            [33195.80012066811, 31976.791078684197],
            [33195.65221246799, 31976.643170484083],
            [33195.5322353152, 31976.471825352462],
            [33195.4438346548, 31976.28224952446],
            [33195.38969649613, 31976.080203165675],
            [33195.37146579975, 31975.871825352486],
        ]
    }

    #[test]
    fn probe_point_skips_a_zero_width_spike_through_the_middle_line() {
        for spike_dx in [0.0, 1e-10, -1e-10] {
            let ring = two_lobes_joined_by_a_spike(spike_dx);
            // Control: the JTS middle line (y = 10) only meets the spike, in an interval
            // that is empty or float noise, so it cannot give the probe.
            let edges: Vec<_> = ring.iter().zip(ring.iter().cycle().skip(1))
                .filter(|(a, b)| a[1] != b[1])
                .map(|(&a, &b)| if a[1] < b[1] { (a, b) } else { (b, a) })
                .collect();
            assert!(widest_inside_interval(&edges, 10.0).is_none_or(|(w, _)| w < 1e-9), "{spike_dx}");
            for rotated in rotations(&ring) {
                let probe = interior_probe_point(&rotated).expect("a ring with area has a probe");
                // The widest slab interval is the top lobe, 10 units wide.
                assert_eq!(probe, [5.0, 19.0], "dx {spike_dx}, rotation {rotated:?}");
                assert!(point_in_polygon(probe[0], probe[1], &rotated));
                assert!(boundary_distance(probe, &rotated) > 0.25, "{probe:?} near {rotated:?}");
            }
        }
    }

    #[test]
    fn probe_point_of_the_canteen_spike_loop_is_inside_a_lobe() {
        let ring = canteen_50ec0_loop_6();
        let first = interior_probe_point(&ring).expect("loop 6 has area");
        // The 50-unit top bar, not the spike at x ≈ 33220.37 through the middle line.
        assert!(first[1] > 32572.67 && first[1] < 32577.68, "{first:?}");
        assert!((first[0] - 33240.37146579963).abs() < 1e-6, "{first:?}");
        for rotated in rotations(&ring) {
            let probe = interior_probe_point(&rotated).expect("probe");
            assert_eq!(probe, first, "rotation {rotated:?}");
            assert!(point_in_polygon(probe[0], probe[1], &rotated));
            assert!(boundary_distance(probe, &rotated) > 2.0, "{probe:?} near {rotated:?}");
        }
    }

    #[test]
    fn a_spike_loop_is_a_hole_only_when_its_lobes_are_inside() {
        // Positive: both lobes inside the outer rectangle.
        let outer = vec![[-1., -1.], [11., -1.], [11., 21.], [-1., 21.]];
        // Control: an outer ring whose bounding box and area dominate the spike loop and
        // which contains the spike, but only touches the lobes along y = 2 and y = 18.
        let band = vec![[-1., -1.], [-0.5, -1.], [-0.5, 2.], [11., 2.], [11., 18.], [-0.5, 18.],
            [-0.5, 21.], [-1., 21.]];
        for spike_dx in [0.0, 1e-10] {
            for ring in rotations(&two_lobes_joined_by_a_spike(spike_dx)) {
                let nesting = loop_nesting(&[outer.clone(), ring.clone()]);
                assert_eq!(loop_roles(&nesting), [Some("outer"), Some("hole")], "{ring:?}");
                assert_eq!(nesting[1].and_then(|m| m.parent), Some(0));
                let nesting = loop_nesting(&[band.clone(), ring.clone()]);
                assert_eq!(loop_roles(&nesting), [Some("outer"), Some("disjoint")], "{ring:?}");
                assert_eq!(nesting[1].and_then(|m| m.parent), None);
            }
        }
    }

    /// Powers of two from micro (`2^-60` ≈ `8.7e-19`) to GIS (`2^60` ≈ `1.2e18`) drawing
    /// scales: multiplying by them is exact in floating point, so a scale-homogeneous
    /// construction must give exactly the scaled answer.
    fn pow2_scales() -> [f64; 7] {
        [-60, -40, -20, 0, 20, 40, 60].map(|k| 2f64.powi(k))
    }

    fn scaled(ring: &[[f64; 2]], s: f64) -> Vec<[f64; 2]> {
        ring.iter().map(|&[x, y]| [x * s, y * s]).collect()
    }

    fn translated(ring: &[[f64; 2]], d: [f64; 2]) -> Vec<[f64; 2]> {
        ring.iter().map(|&[x, y]| [x + d[0], y + d[1]]).collect()
    }

    #[test]
    fn probe_point_is_scale_homogeneous_from_micro_to_gis_drawings() {
        let (c, u) = notched_rect_and_u();
        let l_shape = vec![[0., 0.], [8., 0.], [8., 2.], [2., 2.], [2., 8.], [0., 8.]];
        let rings = [c, u, l_shape, two_lobes_joined_by_a_spike(0.0),
            two_lobes_joined_by_a_spike(1e-10), canteen_50ec0_loop_6()];
        for ring in &rings {
            let unit = interior_probe_point(ring).expect("a ring with area has a probe");
            for s in pow2_scales() {
                let big = scaled(ring, s);
                let probe = interior_probe_point(&big).expect("scaled ring keeps its area");
                // Same construction branch and the same point, scaled exactly: an absolute
                // tolerance floor would switch micro rings from the middle line to the
                // slab sweep and move the probe.
                assert_eq!(probe, [unit[0] * s, unit[1] * s], "scale {s:e}, {ring:?}");
                assert!(point_in_polygon(probe[0], probe[1], &big), "scale {s:e}");
                let span = crate::ScaleContext::points_span(&big);
                assert!(boundary_distance(probe, &big) > span * 1e-3, "scale {s:e}: {probe:?}");
            }
        }
        // Control: the U's middle line gives an interval only 1 unit wide, so at 2^-40
        // (width ≈ 9.1e-13) it is the relative tolerance, not a fixed CAD-unit floor,
        // that keeps the middle-line probe (3.5, 2.5).
        let u = notched_rect_and_u().1;
        let s = pow2_scales()[1];
        assert_eq!(interior_probe_point(&scaled(&u, s)), Some([3.5 * s, 2.5 * s]));
    }

    #[test]
    fn nesting_is_scale_homogeneous_for_shared_edges_holes_and_spikes() {
        let (c, u) = notched_rect_and_u();
        let outer = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let corner = vec![[0., 0.], [4., 0.], [4., 4.], [0., 4.]];
        let u_hole = vec![[5., 0.], [9., 0.], [9., 6.], [8., 6.], [8., 1.], [6., 1.], [6., 6.], [5., 6.]];
        let island = vec![[1., 1.], [3., 1.], [3., 3.], [1., 3.]];
        let spike_outer = vec![[-1., -1.], [11., -1.], [11., 21.], [-1., 21.]];
        let band = vec![[-1., -1.], [-0.5, -1.], [-0.5, 2.], [11., 2.], [11., 18.], [-0.5, 18.],
            [-0.5, 21.], [-1., 21.]];
        let spike = two_lobes_joined_by_a_spike(1e-10);
        for s in pow2_scales() {
            let sc = |r: &Vec<[f64; 2]>| scaled(r, s);
            // Negative: rings that only share edges are not nested at any scale.
            for rings in [[sc(&c), sc(&u)], [sc(&u), sc(&c)]] {
                let nesting = loop_nesting(&rings);
                assert!(nesting.iter().all(|m| m.is_some_and(|m| m.depth == 0)), "scale {s:e}");
            }
            // Positive: holes and an island touching their parents along edges.
            let rings = [sc(&outer), sc(&corner), sc(&u_hole), sc(&island)];
            let nesting = loop_nesting(&rings);
            assert_eq!(loop_roles(&nesting),
                [Some("outer"), Some("hole"), Some("hole"), Some("island")], "scale {s:e}");
            let parents: Vec<_> = nesting.iter().map(|m| m.and_then(|m| m.parent)).collect();
            assert_eq!(parents, [None, Some(0), Some(0), Some(1)], "scale {s:e}");
            // Spike loop: a hole inside the rectangle, disjoint from the band.
            assert_eq!(loop_roles(&loop_nesting(&[sc(&spike_outer), sc(&spike)])),
                [Some("outer"), Some("hole")], "scale {s:e}");
            assert_eq!(loop_roles(&loop_nesting(&[sc(&band), sc(&spike)])),
                [Some("outer"), Some("disjoint")], "scale {s:e}");
        }
    }

    #[test]
    fn nesting_far_from_the_origin_keeps_shared_edge_loops_apart() {
        // Offsets that are exact in floating point for these integer rings, up to 2^40
        // (≈ 1.1e12, GIS / survey coordinates with sub-unit features).
        let (c, u) = notched_rect_and_u();
        let outer = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let u_hole = vec![[5., 0.], [9., 0.], [9., 6.], [8., 6.], [8., 1.], [6., 1.], [6., 6.], [5., 6.]];
        for k in [0u32, 20, 33, 40] {
            let d = [(1u64 << k) as f64, -((1u64 << k) as f64)];
            let (c, u) = (translated(&c, d), translated(&u, d));
            for rings in [[c.clone(), u.clone()], [u.clone(), c.clone()]] {
                let nesting = loop_nesting(&rings);
                assert!(nesting.iter().all(|m| m.is_some_and(|m| m.depth == 0 && m.parent.is_none())),
                    "offset 2^{k}: {nesting:?}");
            }
            let probe = interior_probe_point(&u).expect("probe");
            assert!(point_in_polygon(probe[0], probe[1], &u), "offset 2^{k}");
            assert!(!point_in_polygon(probe[0], probe[1], &c), "offset 2^{k}: {probe:?}");
            let rings = [translated(&outer, d), translated(&u_hole, d)];
            assert_eq!(loop_roles(&loop_nesting(&rings)), [Some("outer"), Some("hole")], "offset 2^{k}");
        }
    }

    #[test]
    fn bbox_containment_tolerance_is_relative_with_no_absolute_floor() {
        for s in pow2_scales() {
            let outer = [0.0, 0.0, 10.0 * s, 10.0 * s];
            // Positive: identical and shared-edge boxes, and round-off far below the
            // relative tolerance, are contained.
            assert!(bbox_contains(outer, outer), "scale {s:e}");
            assert!(bbox_contains(outer, [0.0, 0.0, 4.0 * s, 4.0 * s]), "scale {s:e}");
            assert!(bbox_contains(outer, [0.0, 0.0, 10.0 * s * (1.0 + 1e-9), 4.0 * s]), "scale {s:e}");
            // Negative: a box sticking out by 1% of the size is not, at any scale. A fixed
            // `1e-9` CAD-unit floor accepted it at `2^-40` and below.
            assert!(!bbox_contains(outer, [0.0, 0.0, 10.1 * s, 4.0 * s]), "scale {s:e}");
            assert!(!bbox_contains(outer, [-0.1 * s, 0.0, 4.0 * s, 4.0 * s]), "scale {s:e}");
        }
        // Far from the origin the tolerance never falls below coordinate rounding: at
        // `2^52` one ulp is 1 unit, so an overshoot of a few ulps is round-off while one
        // of many ulps is not.
        let base = 2f64.powi(52);
        let outer = [base, base, base + 4.0, base + 4.0];
        assert!(bbox_contains(outer, outer));
        assert!(bbox_contains(outer, [base, base, base + 8.0, base + 4.0]));
        assert!(!bbox_contains(outer, [base, base, base + 64.0, base + 4.0]));
        // Degenerate and non-finite boxes do not panic and contain nothing larger.
        assert!(bbox_contains([1.0, 1.0, 1.0, 1.0], [1.0, 1.0, 1.0, 1.0]));
        assert!(!bbox_contains([1.0, 1.0, 1.0, 1.0], [1.0, 1.0, 2.0, 1.0]));
        assert!(!bbox_contains([0.0, 0.0, f64::INFINITY, 1.0], [0.0, 0.0, 1.0, 2.0]));
    }
}
