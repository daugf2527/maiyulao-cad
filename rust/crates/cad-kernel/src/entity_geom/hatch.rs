//! Canonical single-source geometry & pattern extraction for `HATCH` entities.
//!
//! Produces structured `HatchGeometry` (`pattern` metadata + `boundary_loops` with
//! topological `role`: `"outer"` / `"hole"` / `"disjoint"` / `"island"`, `parent_index`,
//! `edge_types`, optional `bulges`, `area`, and `bbox`) directly from projected rings
//! so downstream consumers can reliably reconstruct hatches without confusing disjoint
//! regions with holes.

use crate::geom2d::{contour_signed_area, point_in_polygon};
use crate::mat2d::effective_bulge;
use crate::transform::Mat4;
use acadrust::entities::{BoundaryEdge, Hatch, HatchPatternType, HatchStyleType};
use serde::Serialize;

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

fn loop_bbox(pts: &[[f64; 2]]) -> Option<[f64; 4]> {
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

fn bbox_contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    let diag = (outer[2] - outer[0]).hypot(outer[3] - outer[1]);
    let eps = (diag * 1e-6).max(1e-9);
    inner[0] >= outer[0] - eps
        && inner[1] >= outer[1] - eps
        && inner[2] <= outer[2] + eps
        && inner[3] <= outer[3] + eps
}

fn interior_probe_point(pts: &[[f64; 2]]) -> Option<[f64; 2]> {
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

    // Collect basic per-ring metrics first.
    struct RingMeta {
        path_idx: usize,
        closed: bool,
        edge_types: Vec<&'static str>,
        bulges: Option<Vec<f64>>,
        points: Vec<[f64; 2]>,
        area: f64,
        bbox: [f64; 4],
        probe: Option<[f64; 2]>,
    }

    let mut metas: Vec<RingMeta> = Vec::with_capacity(rings.len());
    for (ring, &path_idx) in rings.iter().zip(path_indices.iter()) {
        let Some(bb) = loop_bbox(ring) else {
            continue;
        };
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
        let area = if ring.len() >= 3 {
            contour_signed_area(ring).abs()
        } else {
            0.0
        };
        metas.push(RingMeta {
            path_idx,
            closed,
            edge_types,
            bulges,
            points: ring.clone(),
            area,
            bbox: bb,
            probe: interior_probe_point(ring),
        });
    }

    // Classify nesting depth and immediate enclosing parent for each loop.
    let n = metas.len();
    let mut depths = vec![0usize; n];
    let mut parents: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        let Some(probe) = metas[i].probe else {
            continue;
        };
        let mut best_parent: Option<(usize, f64)> = None;
        for j in 0..n {
            if i == j || metas[j].points.len() < 3 {
                continue;
            }
            if metas[j].area <= metas[i].area * (1.0 + 1e-6) {
                continue;
            }
            if !bbox_contains(metas[j].bbox, metas[i].bbox) {
                continue;
            }
            if point_in_polygon(probe[0], probe[1], &metas[j].points) {
                depths[i] += 1;
                if best_parent.is_none_or(|(_, best_area)| metas[j].area < best_area) {
                    best_parent = Some((metas[j].path_idx, metas[j].area));
                }
            }
        }
        parents[i] = best_parent.map(|(p_idx, _)| p_idx);
    }

    // Among top-level (depth == 0) loops, mark the primary largest loop as "outer"
    // and any additional non-nested regions as "disjoint".
    let primary_outer = (0..n).filter(|&i| depths[i] == 0).max_by(|&a, &b| {
        metas[a]
            .area
            .partial_cmp(&metas[b].area)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let boundary_loops = metas
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let role = if depths[i] == 0 {
                if Some(i) == primary_outer {
                    "outer"
                } else {
                    "disjoint"
                }
            } else if depths[i] % 2 == 1 {
                "hole"
            } else {
                "island"
            };
            HatchBoundaryLoop {
                index: m.path_idx,
                role,
                parent_index: parents[i],
                closed: m.closed,
                edge_types: m.edge_types,
                points: m.points,
                bulges: m.bulges,
                area: m.area,
                bbox: m.bbox,
            }
        })
        .collect();

    HatchGeometry {
        pattern,
        boundary_loops,
    }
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
}
