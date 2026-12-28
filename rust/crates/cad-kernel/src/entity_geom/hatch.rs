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
use serde::Serialize;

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
}

/// Canonical structured geometry for a `HATCH` entity (returned under `query --include-points`).
#[derive(Debug, Clone, Serialize)]
pub struct HatchGeometry {
    pub pattern: HatchPatternMeta,
    pub boundary_loops: Vec<HatchBoundaryLoop>,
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

/// Whether `inner` lies in `outer`, with a tolerance relative to the size of `outer`.
pub fn bbox_contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    let diag = (outer[2] - outer[0]).hypot(outer[3] - outer[1]);
    let eps = (diag * 1e-6).max(1e-9);
    inner[0] >= outer[0] - eps
        && inner[1] >= outer[1] - eps
        && inner[2] <= outer[2] + eps
        && inner[3] <= outer[3] + eps
}

/// A point to test the contour with: its vertex mean when that is inside, else a vertex.
pub fn interior_probe_point(pts: &[[f64; 2]]) -> Option<[f64; 2]> {
    if pts.is_empty() {
        return None;
    }
    let (mut sx, mut sy) = (0.0, 0.0);
    for &[x, y] in pts {
        sx += x;
        sy += y;
    }
    let c = [sx / pts.len() as f64, sy / pts.len() as f64];
    if pts.len() >= 3 && point_in_polygon(c[0], c[1], pts) {
        return Some(c);
    }
    pts.first().copied()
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

    let style_str = match h.style {
        HatchStyleType::Normal => "Normal",
        HatchStyleType::Outer => "Outer",
        HatchStyleType::Ignore => "Ignore",
    };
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
        });
    }
    HatchGeometry {
        pattern,
        boundary_loops,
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
    }
}
