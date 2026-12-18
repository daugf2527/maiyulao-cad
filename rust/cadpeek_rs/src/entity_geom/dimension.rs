//! Canonical single-source geometry extraction for `DIMENSION` entities.
//!
//! Shared by:
//! - `dimensions_scale` (`inspect` dimension summaries & anchor binding)
//! - `scene_ir` (`SceneBuilder::visit_dimension` -> `query --include-points` `dimension` payload)

use acadrust::entities::Dimension;
use acadrust::{CadDocument, EntityType};
use serde::Serialize;

/// Circular arc primitive inside a dimension's anonymous `*D` block.
#[derive(Debug, Clone, Serialize)]
pub struct DimensionArcGraphic {
    pub center: [f64; 2],
    pub radius: f64,
    pub start_deg: f64,
    pub end_deg: f64,
}

/// Typed graphic primitives extracted from a dimension's anonymous `*D` block
/// (keeping extension/dimension lines, arrowhead solids, and arcs separate from text boxes).
#[derive(Debug, Clone, Default, Serialize)]
pub struct DimensionGraphics {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<[[f64; 2]; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub solids: Vec<Vec<[f64; 2]>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arcs: Vec<DimensionArcGraphic>,
}

impl DimensionGraphics {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.solids.is_empty() && self.arcs.is_empty()
    }
}

/// Canonical structured geometry for a `DIMENSION` entity in target 2D coordinates.
#[derive(Debug, Clone, Serialize)]
pub struct DimensionGeometry {
    pub dimension_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defpoint1: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defpoint2: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dim_line_point: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_middle_point: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub angle_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_cad: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimlfac: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graphics: Option<DimensionGraphics>,
}

/// Extract canonical `DimensionGeometry` (definition points, measurement axis, angle,
/// text anchor, and optional typed `*D` block graphics) under caller-provided transforms.
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_dimension_geometry(
    doc: &CadDocument,
    d: &Dimension,
    measured_cad: f64,
    override_text: Option<String>,
    include_graphics: bool,
    xform_pt: impl Fn(f64, f64) -> Option<[f64; 2]>,
    xform_dir: impl Fn(f64, f64) -> Option<[f64; 2]>,
) -> DimensionGeometry {
    let base = d.base();
    let is_angular = matches!(d, Dimension::Angular2Ln(_) | Dimension::Angular3Pt(_));

    let (dimension_type, raw_p1, raw_p2, raw_lp, direction, angle_deg) = match d {
        Dimension::Linear(dl) => {
            let (rx, ry) = (dl.rotation.cos(), dl.rotation.sin());
            let dir = xform_dir(rx, ry);
            let deg = dir.map(|[ux, uy]| {
                ((uy.atan2(ux).to_degrees().rem_euclid(360.0)) * 1000.0).round() / 1000.0
            });
            (
                "linear",
                Some((dl.first_point.x, dl.first_point.y)),
                Some((dl.second_point.x, dl.second_point.y)),
                Some((dl.definition_point.x, dl.definition_point.y)),
                dir,
                deg,
            )
        }
        Dimension::Aligned(da) => {
            let dir = xform_dir(
                da.second_point.x - da.first_point.x,
                da.second_point.y - da.first_point.y,
            );
            let deg = dir.map(|[ux, uy]| {
                ((uy.atan2(ux).to_degrees().rem_euclid(360.0)) * 1000.0).round() / 1000.0
            });
            (
                "aligned",
                Some((da.first_point.x, da.first_point.y)),
                Some((da.second_point.x, da.second_point.y)),
                Some((da.definition_point.x, da.definition_point.y)),
                dir,
                deg,
            )
        }
        Dimension::Radius(dr) => (
            "radius",
            Some((dr.angle_vertex.x, dr.angle_vertex.y)),
            Some((dr.definition_point.x, dr.definition_point.y)),
            Some((dr.definition_point.x, dr.definition_point.y)),
            xform_dir(
                dr.definition_point.x - dr.angle_vertex.x,
                dr.definition_point.y - dr.angle_vertex.y,
            ),
            None,
        ),
        Dimension::Diameter(dd) => (
            "diameter",
            Some((dd.angle_vertex.x, dd.angle_vertex.y)),
            Some((dd.definition_point.x, dd.definition_point.y)),
            Some((dd.definition_point.x, dd.definition_point.y)),
            xform_dir(
                dd.definition_point.x - dd.angle_vertex.x,
                dd.definition_point.y - dd.angle_vertex.y,
            ),
            None,
        ),
        Dimension::Angular2Ln(da2) => (
            "angular_2ln",
            Some((da2.first_point.x, da2.first_point.y)),
            Some((da2.second_point.x, da2.second_point.y)),
            Some((da2.dimension_arc.x, da2.dimension_arc.y)),
            None,
            measured_cad
                .is_finite()
                .then(|| (measured_cad * 1000.0).round() / 1000.0),
        ),
        Dimension::Angular3Pt(da3) => (
            "angular_3pt",
            Some((da3.first_point.x, da3.first_point.y)),
            Some((da3.second_point.x, da3.second_point.y)),
            Some((da3.definition_point.x, da3.definition_point.y)),
            None,
            measured_cad
                .is_finite()
                .then(|| (measured_cad * 1000.0).round() / 1000.0),
        ),
        Dimension::Ordinate(do_) => {
            let (x_ax, y_ax) = do_.local_axes();
            let ax = if do_.is_ordinate_type_x { x_ax } else { y_ax };
            (
                if do_.is_ordinate_type_x {
                    "ordinate_x"
                } else {
                    "ordinate_y"
                },
                Some((do_.feature_location.x, do_.feature_location.y)),
                Some((do_.leader_endpoint.x, do_.leader_endpoint.y)),
                Some((do_.leader_endpoint.x, do_.leader_endpoint.y)),
                xform_dir(ax.x, ax.y),
                None,
            )
        }
        Dimension::Arc(da) => (
            "arc",
            Some((da.first_extension_point.x, da.first_extension_point.y)),
            Some((da.second_extension_point.x, da.second_extension_point.y)),
            Some((da.definition_point.x, da.definition_point.y)),
            xform_dir(
                da.second_extension_point.x - da.first_extension_point.x,
                da.second_extension_point.y - da.first_extension_point.y,
            ),
            None,
        ),
        Dimension::LargeRadial(dlr) => (
            "large_radial",
            Some((dlr.override_center.x, dlr.override_center.y)),
            Some((dlr.chord_point.x, dlr.chord_point.y)),
            Some((dlr.definition_point.x, dlr.definition_point.y)),
            xform_dir(
                dlr.chord_point.x - dlr.override_center.x,
                dlr.chord_point.y - dlr.override_center.y,
            ),
            None,
        ),
    };

    let text_middle_point =
        crate::dimension_text_middle_wcs(base).and_then(|(mw_x, mw_y)| xform_pt(mw_x, mw_y));
    let resolved_dimlfac = if is_angular {
        None
    } else {
        crate::dimensions_scale::resolve_dimlfac_rs(doc, d)
    };
    let graphics = if include_graphics {
        let g = extract_dimension_graphics(doc, d, &xform_pt);
        (!g.is_empty()).then_some(g)
    } else {
        None
    };

    DimensionGeometry {
        dimension_type,
        defpoint1: raw_p1.and_then(|(vx, vy)| xform_pt(vx, vy)),
        defpoint2: raw_p2.and_then(|(vx, vy)| xform_pt(vx, vy)),
        dim_line_point: raw_lp.and_then(|(vx, vy)| xform_pt(vx, vy)),
        text_middle_point,
        direction,
        angle_deg: angle_deg.filter(|v| v.is_finite()),
        measured_cad: measured_cad.is_finite().then_some(measured_cad),
        override_text: override_text.filter(|s| !s.is_empty()),
        dimlfac: resolved_dimlfac,
        graphics,
    }
}

/// Extract typed geometric primitives (`lines`, `solids`, `arcs`) from a dimension's
/// anonymous `*D` block so callers can distinguish extension/dimension lines from arrowheads.
fn extract_dimension_graphics(
    doc: &CadDocument,
    d: &Dimension,
    xform_pt: &impl Fn(f64, f64) -> Option<[f64; 2]>,
) -> DimensionGraphics {
    let mut out = DimensionGraphics::default();
    let base = d.base();
    let bname = base.block_name.trim();
    if bname.is_empty() {
        return out;
    }
    let Some(dbr) = doc.block_records.get(bname) else {
        return out;
    };
    let dbp = cad_kernel::block_base_point(doc, bname);
    let ox = base.insertion_point.x - dbp.x;
    let oy = base.insertion_point.y - dbp.y;
    let shift_x = if ox.is_finite() { ox } else { 0.0 };
    let shift_y = if oy.is_finite() { oy } else { 0.0 };

    for &bh in dbr.entity_handles.iter().take(256) {
        let Some(be) = doc.get_entity(bh) else {
            continue;
        };
        if be.common().invisible {
            continue;
        }
        match be {
            EntityType::Line(ln) => {
                if let (Some(a), Some(b)) = (
                    xform_pt(ln.start.x + shift_x, ln.start.y + shift_y),
                    xform_pt(ln.end.x + shift_x, ln.end.y + shift_y),
                ) {
                    out.lines.push([a, b]);
                }
            }
            EntityType::LwPolyline(pl) => {
                let n = pl.vertices.len();
                if n >= 2 {
                    let count = if pl.is_closed { n } else { n - 1 };
                    for i in 0..count {
                        let v0 = &pl.vertices[i];
                        let v1 = &pl.vertices[(i + 1) % n];
                        if let (Some(a), Some(b)) = (
                            xform_pt(v0.location.x + shift_x, v0.location.y + shift_y),
                            xform_pt(v1.location.x + shift_x, v1.location.y + shift_y),
                        ) {
                            out.lines.push([a, b]);
                        }
                    }
                }
            }
            EntityType::Solid(so) => {
                let raw = [
                    so.first_corner,
                    so.second_corner,
                    so.fourth_corner,
                    so.third_corner,
                ];
                let mut poly: Vec<[f64; 2]> = Vec::with_capacity(4);
                for p in raw {
                    let (ox_p, oy_p) = cad_kernel::transform::ocs_to_wcs_2d(so.normal, p.x, p.y, p.z);
                    if let Some(pt) = xform_pt(ox_p + shift_x, oy_p + shift_y) {
                        if poly
                            .last()
                            .is_none_or(|&prev| (prev[0] - pt[0]).hypot(prev[1] - pt[1]) > 1e-9)
                        {
                            poly.push(pt);
                        }
                    }
                }
                if poly.len() >= 3 {
                    out.solids.push(poly);
                }
            }
            EntityType::Arc(arc) => {
                let (cx, cy) = cad_kernel::transform::ocs_to_wcs_2d(
                    arc.normal,
                    arc.center.x,
                    arc.center.y,
                    arc.center.z,
                );
                let (px, py) = cad_kernel::transform::ocs_to_wcs_2d(
                    arc.normal,
                    arc.center.x + arc.radius,
                    arc.center.y,
                    arc.center.z,
                );
                if let (Some(c), Some(p)) = (
                    xform_pt(cx + shift_x, cy + shift_y),
                    xform_pt(px + shift_x, py + shift_y),
                ) {
                    let r = (p[0] - c[0]).hypot(p[1] - c[1]);
                    if r.is_finite() && r > 0.0 {
                        out.arcs.push(DimensionArcGraphic {
                            center: c,
                            radius: r,
                            start_deg: arc.start_angle.to_degrees(),
                            end_deg: arc.end_angle.to_degrees(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}
