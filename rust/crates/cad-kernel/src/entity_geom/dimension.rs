//! Canonical single-source geometry extraction and style-override resolution for
//! `DIMENSION` entities.
//!
//! Pure, `acadrust`-only implementation with zero domain or filesystem dependencies.

use crate::transform::Mat4;
use acadrust::entities::Dimension;
use acadrust::tables::DimStyle;
use acadrust::types::{Matrix3, Vector3};
use acadrust::{CadDocument, EntityType};
use serde::Serialize;

/// Per-dimension budget measured in block handles, before visibility filtering.
pub const MAX_DIMENSION_GRAPHICS_CHILDREN: usize = 256;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_vertex: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defpoint3: Option<[f64; 2]>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graphics: Option<DimensionGraphics>,
}

/// Where the text of a dimension sits by default, in WCS: on its dimension line or arc.
fn default_text_point(d: &Dimension) -> Vector3 {
    // Middle of the dimension line: the span `a`-`b` projected onto the line through `on`.
    let on_line = |on: Vector3, a: Vector3, b: Vector3, dir: Vector3| {
        let dir = dir.normalize();
        on + dir * ((a + b) * 0.5 - on).dot(&dir)
    };
    match d {
        Dimension::Linear(dl) => {
            let axis = Vector3::new(dl.rotation.cos(), dl.rotation.sin(), 0.0);
            let dir = Matrix3::arbitrary_axis(dl.base.normal) * axis;
            on_line(dl.definition_point, dl.first_point, dl.second_point, dir)
        }
        Dimension::Aligned(da) => {
            let dir = da.second_point - da.first_point;
            on_line(da.definition_point, da.first_point, da.second_point, dir)
        }
        Dimension::Radius(dr) => (dr.angle_vertex + dr.definition_point) * 0.5,
        Dimension::Diameter(dd) => (dd.angle_vertex + dd.definition_point) * 0.5,
        Dimension::Angular2Ln(da2) => da2.dimension_arc,
        Dimension::Angular3Pt(da3) => da3.definition_point,
        Dimension::Ordinate(do_) => do_.leader_endpoint,
        Dimension::Arc(da) => da.definition_point,
        Dimension::LargeRadial(dlr) => (dlr.jog_point + dlr.chord_point) * 0.5,
    }
}

/// WCS XY of a DIMENSION entity's text middle point (DXF group 11/21/31, stored in OCS).
/// A point that was never stored reads as the origin, at any elevation (DWG keeps that apart);
/// the text is then at its default place.
/// Returns `None` when coordinates or extrusion normal are non-finite.
pub fn dimension_text_middle_wcs(d: &Dimension) -> Option<(f64, f64)> {
    let base = d.base();
    let p = base.text_middle_point;
    if !base.text_user_positioned && p.x == 0.0 && p.y == 0.0 {
        let at = default_text_point(d);
        return (at.x.is_finite() && at.y.is_finite()).then_some((at.x, at.y));
    }
    let n = base.normal;
    if !(p.x.is_finite()
        && p.y.is_finite()
        && p.z.is_finite()
        && n.x.is_finite()
        && n.y.is_finite()
        && n.z.is_finite())
    {
        return None;
    }
    let (wx, wy) = crate::transform::ocs_to_wcs_2d(n, p.x, p.y, p.z);
    (wx.is_finite() && wy.is_finite()).then_some((wx, wy))
}

/// Resolve the effective [`DimStyle`] for a `DIMENSION`: its named style (or the built-in
/// standard style, carrying the header `$DIMLFAC` fallback) with any `ACAD`/`DSTYLE`
/// extended-data overrides (`DIMLFAC` 144, `DIMLUNIT` 277, `DIMSCALE` 40, `DIMDEC` 271,
/// `DIMPOST` code 3, ...) applied via `acadrust::tables::DimStyle::with_overrides()`.
pub fn resolve_dim_style(doc: &CadDocument, d: &Dimension) -> DimStyle {
    let base = d.base();
    let base_style = doc.dim_styles.get(&base.style_name).cloned().unwrap_or_else(|| {
        let mut s = DimStyle::standard();
        if doc.header.dim_linear_scale.is_finite() && doc.header.dim_linear_scale > 0.0 {
            s.dimlfac = doc.header.dim_linear_scale;
        }
        s
    });
    base_style
        .with_overrides(&base.common.extended_data)
        .unwrap_or(base_style)
}

/// Resolve effective `(DIMLFAC, DIMPOST, DIMLUNIT, dimpost_from_header)` for a `DIMENSION`
/// by applying its `DimStyle` and any `ACAD`/`DSTYLE` extended-data overrides.
pub fn resolve_dim_style_overrides_with_source(
    doc: &CadDocument,
    d: &Dimension,
) -> (Option<f64>, String, i16, bool) {
    let base = d.base();
    let style = doc.dim_styles.get(&base.style_name);
    let eff_style = resolve_dim_style(doc, d);

    let normalize_dimpost = |raw: &str| -> String {
        let t = raw.trim();
        if t.is_empty() || t == "." || t == "<>" {
            String::new()
        } else {
            raw.to_string()
        }
    };

    let dimlfac = (eff_style.dimlfac.is_finite() && eff_style.dimlfac > 0.0)
        .then_some(eff_style.dimlfac);
    let (dimpost, dimpost_from_header) = if style.is_some() {
        // Style exists: honor ONLY the style (plus any DSTYLE XData override); never fall back
        // to header `$DIMPOST` (which is merely the active-style default for newly created dims).
        (normalize_dimpost(&eff_style.dimpost), false)
    } else if !eff_style.dimpost.trim().is_empty() {
        // Missing style, but DSTYLE XData explicitly specified/cleared DIMPOST (code 3).
        (normalize_dimpost(&eff_style.dimpost), false)
    } else {
        let hp = normalize_dimpost(&doc.header.dim_post);
        let from_header = !hp.is_empty();
        (hp, from_header)
    };
    let dimlunit = eff_style.dimlunit;
    (dimlfac, dimpost, dimlunit, dimpost_from_header)
}

/// Resolve effective `(DIMLFAC, DIMPOST, DIMLUNIT)` for a `DIMENSION`.
pub fn resolve_dim_style_overrides(
    doc: &CadDocument,
    d: &Dimension,
) -> (Option<f64>, String, i16) {
    let (dimlfac, dimpost, dimlunit, _) = resolve_dim_style_overrides_with_source(doc, d);
    (dimlfac, dimpost, dimlunit)
}

/// Resolve positive finite linear scale factor (`DIMLFAC`) from `DimStyle` + `DSTYLE` overrides.
pub fn resolve_dimlfac(doc: &CadDocument, d: &Dimension) -> Option<f64> {
    let (f_opt, _, _) = resolve_dim_style_overrides(doc, d);
    f_opt.filter(|&f| f.is_finite() && f > 0.0)
}

/// Measured value of a `DIMENSION` in the unit [`Dimension::measurement`] reports (degrees for
/// angular dimensions, drawing units otherwise).
///
/// Identical to [`Dimension::measurement`] except for three-point angular dimensions: their two
/// extension lines are rays from the vertex, so they split the plane into exactly two sectors
/// (minor and reflex, summing to 360°), and the measured sector is the one holding the arc
/// location (DXF group 10). `acadrust`'s shared two-line sector selector also cuts at the rays'
/// backward extensions and clamps to 180°, which reports a reflex 270° as 90° (#1216).
pub fn dimension_measurement(d: &Dimension) -> f64 {
    match d {
        Dimension::Angular3Pt(da3) => angular_3pt_radians(da3)
            .unwrap_or_else(|| da3.measurement_radians())
            .to_degrees(),
        _ => d.measurement(),
    }
}

/// Ray-sector angle (radians, in `(0, 2π)`) of a three-point angular dimension, measured in the
/// dimension's OCS plane. When the arc location coincides with the vertex the sector is chosen by
/// the stored measurement (DXF group 42) instead. `None` for degenerate input (a zero or
/// non-finite ray, or coincident rays), letting the caller keep `acadrust`'s value.
fn angular_3pt_radians(da3: &acadrust::entities::DimensionAngular3Pt) -> Option<f64> {
    use std::f64::consts::TAU;
    let wcs_to_ocs = Matrix3::arbitrary_axis(da3.base.normal).transpose();
    let planar_angle = |p: Vector3| {
        let v = wcs_to_ocs * (p - da3.angle_vertex);
        (v.x.is_finite() && v.y.is_finite() && (v.x != 0.0 || v.y != 0.0))
            .then(|| v.y.atan2(v.x))
    };
    let first = planar_angle(da3.first_point)?;
    // Counter-clockwise sweep from the first ray to the second; the other sector is `TAU - sweep`.
    let sweep = (planar_angle(da3.second_point)? - first).rem_euclid(TAU);
    if sweep == 0.0 || sweep >= TAU {
        return None;
    }
    let other = TAU - sweep;
    Some(match planar_angle(da3.definition_point) {
        Some(arc) if (arc - first).rem_euclid(TAU) > sweep => other,
        Some(_) => sweep,
        // No arc direction: the stored group 42 picks the closer of the minor and major sectors
        // (independent of ray order); an unusable value (NaN, negative sentinel) keeps the minor.
        None => {
            let (minor, major) = (sweep.min(other), sweep.max(other));
            let stored = da3.base.actual_measurement;
            if stored.is_finite() && (stored - major).abs() < (stored - minor).abs() {
                major
            } else {
                minor
            }
        }
    })
}

/// Extract canonical `DimensionGeometry` (definition points, measurement axis, angle,
/// text anchor, and optional typed `*D` block graphics) under caller-provided transforms.
pub fn extract_dimension_geometry(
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

    let (raw_angle_vertex, raw_defpoint3) = match d {
        Dimension::Angular2Ln(da2) => {
            let def_p = if da2.definition_point != acadrust::types::Vector3::ZERO
                || da2.base.definition_point == acadrust::types::Vector3::ZERO
            {
                da2.definition_point
            } else {
                da2.base.definition_point
            };
            (
                Some((da2.angle_vertex.x, da2.angle_vertex.y)),
                Some((def_p.x, def_p.y)),
            )
        }
        Dimension::Angular3Pt(da3) => (Some((da3.angle_vertex.x, da3.angle_vertex.y)), None),
        _ => (None, None),
    };
    let style_name = {
        let trimmed = base.style_name.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let text_middle_point =
        dimension_text_middle_wcs(d).and_then(|(mw_x, mw_y)| xform_pt(mw_x, mw_y));
    let resolved_dimlfac = if is_angular {
        None
    } else {
        resolve_dimlfac(doc, d)
    };
    let graphics = if include_graphics {
        let g = extract_dimension_graphics(doc, d, &xform_pt, &xform_dir);
        (!g.is_empty()).then_some(g)
    } else {
        None
    };

    DimensionGeometry {
        dimension_type,
        defpoint1: raw_p1.and_then(|(vx, vy)| xform_pt(vx, vy)),
        defpoint2: raw_p2.and_then(|(vx, vy)| xform_pt(vx, vy)),
        angle_vertex: raw_angle_vertex.and_then(|(vx, vy)| xform_pt(vx, vy)),
        defpoint3: raw_defpoint3.and_then(|(vx, vy)| xform_pt(vx, vy)),
        dim_line_point: raw_lp.and_then(|(vx, vy)| xform_pt(vx, vy)),
        text_middle_point,
        direction,
        angle_deg: angle_deg.filter(|v| v.is_finite()),
        measured_cad: measured_cad.is_finite().then_some(measured_cad),
        override_text: override_text.filter(|s| !s.is_empty()),
        dimlfac: resolved_dimlfac,
        style_name,
        graphics,
    }
}

fn finite_offset(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Placement of the dimension's graphics in its parent's coordinates. DXF group 12
/// is an OCS offset; the anonymous drawing plane is at the group 11 elevation.
/// Block walkers subtract the block base point themselves.
pub fn dimension_block_placement(d: &Dimension) -> Mat4 {
    let base = d.base();
    let p = base.insertion_point;
    let elevation = finite_offset(base.text_middle_point.z) + finite_offset(p.z);
    Mat4::from_ocs_arbitrary_axis(base.normal)
        .mul(&Mat4::translation(finite_offset(p.x), finite_offset(p.y), finite_offset(elevation)))
}

/// For direct access to the block's children, include the block origin exactly once.
pub fn dimension_block_transform(doc: &CadDocument, d: &Dimension) -> Mat4 {
    let origin = crate::expander::block_base_point(doc, d.base().block_name.trim());
    dimension_block_placement(d).mul(&Mat4::translation(
        -finite_offset(origin.x), -finite_offset(origin.y), -finite_offset(origin.z),
    ))
}

/// Keep circular graphics counterclockwise under a reflected OCS or parent.
/// A full turn must remain distinct from an empty arc after wrapping.
fn graphic_arc_angles(arc: &acadrust::entities::Arc, x: [f64; 2], y: [f64; 2]) -> (f64, f64) {
    let (a, b) = (arc.start_angle, arc.end_angle);
    let rot = x[1].atan2(x[0]);
    let mirrored = x[0] * y[1] < x[1] * y[0];
    if !mirrored && rot == 0.0 {
        return (a.to_degrees(), b.to_degrees());
    }
    if crate::transform::positive_sweep(a, b) == Some(std::f64::consts::TAU) {
        return (0.0, 360.0);
    }
    let (start, end) = if mirrored { (rot - b, rot - a) } else { (rot + a, rot + b) };
    (start.to_degrees().rem_euclid(360.0), end.to_degrees().rem_euclid(360.0))
}

/// Extract typed geometric primitives (`lines`, `solids`, `arcs`) from a dimension's
/// anonymous `*D` block so callers can distinguish extension/dimension lines from arrowheads.
fn extract_dimension_graphics(
    doc: &CadDocument,
    d: &Dimension,
    xform_pt: &impl Fn(f64, f64) -> Option<[f64; 2]>,
    xform_dir: &impl Fn(f64, f64) -> Option<[f64; 2]>,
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
    let placement = dimension_block_transform(doc, d);
    // A tilted dimension can map block Z onto the sheet. Compose each child's
    // coordinate system with the block placement before dropping that axis.
    let project = |plane: &Mat4, p: Vector3| {
        let (x, y) = plane.apply_xyz_xy(p.x, p.y, p.z);
        xform_pt(x, y)
    };

    for &bh in dbr.entity_handles.iter().take(MAX_DIMENSION_GRAPHICS_CHILDREN) {
        let Some(be) = doc.get_entity(bh) else {
            continue;
        };
        if be.common().invisible {
            continue;
        }
        match be {
            EntityType::Line(ln) => {
                if let (Some(a), Some(b)) = (project(&placement, ln.start), project(&placement, ln.end)) {
                    out.lines.push([a, b]);
                }
            }
            EntityType::LwPolyline(pl) => {
                let n = pl.vertices.len();
                if n < 2 {
                    continue;
                }
                let Some(plane) = super::polyline::ocs_plane_matrix(&placement, pl.normal, pl.elevation) else {
                    continue;
                };
                let vertex = |i: usize| {
                    let v = pl.vertices[i].location;
                    project(&plane, Vector3::new(v.x, v.y, 0.0))
                };
                let count = if pl.is_closed { n } else { n - 1 };
                for i in 0..count {
                    if let (Some(a), Some(b)) = (vertex(i), vertex((i + 1) % n)) {
                        out.lines.push([a, b]);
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
                let plane = placement.mul(&Mat4::from_ocs_arbitrary_axis(so.normal));
                for p in raw {
                    if let Some(pt) = project(&plane, p) {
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
                let plane = placement.mul(&Mat4::from_ocs_arbitrary_axis(arc.normal));
                let center = plane.transform_point(arc.center);
                let u = plane.transform_vector(Vector3::UNIT_X);
                let v = plane.transform_vector(Vector3::UNIT_Y);
                if let (Some(c), Some(p), Some(x), Some(y)) = (
                    xform_pt(center.x, center.y),
                    xform_pt(center.x + u.x * arc.radius, center.y + u.y * arc.radius),
                    xform_dir(u.x, u.y),
                    xform_dir(v.x, v.y),
                ) {
                    let r = (p[0] - c[0]).hypot(p[1] - c[1]);
                    if r.is_finite() && r > 0.0 {
                        let (start_deg, end_deg) = graphic_arc_angles(arc, x, y);
                        out.arcs.push(DimensionArcGraphic {
                            center: c,
                            radius: r,
                            start_deg,
                            end_deg,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{
        DimensionAngular2Ln, DimensionAngular3Pt, DimensionLinear, Line, Solid,
    };
    use acadrust::tables::{BlockRecord, DimStyle};
    use acadrust::types::Vector3;
    use acadrust::xdata::{ExtendedDataRecord, XDataValue};

    #[test]
    fn dimension_text_middle_wcs_transforms_ocs_and_rejects_non_finite() {
        let mut dim = Dimension::Linear(DimensionLinear::new(Vector3::ZERO, Vector3::ZERO));
        dim.base_mut().text_middle_point = Vector3::new(12.0, 34.0, 0.0);
        dim.base_mut().normal = Vector3::new(0.0, 0.0, -1.0);
        let (wx, wy) = dimension_text_middle_wcs(&dim).expect("valid wcs");
        assert!((wx - (-12.0)).abs() < 1e-9);
        assert!((wy - 34.0).abs() < 1e-9);

        dim.base_mut().text_middle_point = Vector3::new(f64::NAN, 0.0, 0.0);
        assert!(dimension_text_middle_wcs(&dim).is_none());
    }

    #[test]
    fn unset_text_point_is_on_the_dimension_line_373() {
        let mut dl = DimensionLinear::new(
            Vector3::new(512_300.0, 3_741_000.0, 0.0),
            Vector3::new(512_400.0, 3_741_040.0, 0.0),
        );
        dl.definition_point = Vector3::new(512_400.0, 3_741_100.0, 0.0);
        let mut dim = Dimension::Linear(dl);
        assert_eq!(dimension_text_middle_wcs(&dim), Some((512_350.0, 3_741_100.0)));

        dim.base_mut().text_middle_point = Vector3::new(0.0, 0.0, 5.0);
        assert_eq!(dimension_text_middle_wcs(&dim), Some((512_350.0, 3_741_100.0)));

        // A stored point counts even when the text was not placed by hand.
        dim.base_mut().text_middle_point = Vector3::new(5.0, 0.0, 0.0);
        assert_eq!(dimension_text_middle_wcs(&dim), Some((5.0, 0.0)));

        // So does the origin when it was.
        dim.base_mut().text_middle_point = Vector3::ZERO;
        dim.base_mut().text_user_positioned = true;
        assert_eq!(dimension_text_middle_wcs(&dim), Some((0.0, 0.0)));
    }

    #[test]
    fn resolve_dimlfac_respects_style_and_dstyle_xdata_override() {
        let mut doc = CadDocument::new();
        let mut st = DimStyle::new("SCALE_2X");
        st.dimlfac = 2.0;
        st.dimpost = "<>mm".to_string();
        doc.dim_styles.add(st).expect("add style");

        let mut dl = DimensionLinear::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
        );
        dl.base.style_name = "SCALE_2X".to_string();
        let dim = Dimension::Linear(dl.clone());
        assert_eq!(resolve_dimlfac(&doc, &dim), Some(2.0));
        let (lf, post, _, from_hdr) = resolve_dim_style_overrides_with_source(&doc, &dim);
        assert_eq!(lf, Some(2.0));
        assert_eq!(post, "<>mm");
        assert!(!from_hdr);

        // Apply ACAD/DSTYLE XData override for DIMLFAC (code 144 -> 5.0)
        let mut rec = ExtendedDataRecord::new("ACAD");
        rec.add_value(XDataValue::String("DSTYLE".to_string()));
        rec.add_value(XDataValue::ControlString("{".to_string()));
        rec.add_value(XDataValue::Integer16(144));
        rec.add_value(XDataValue::Real(5.0));
        rec.add_value(XDataValue::ControlString("}".to_string()));
        dl.base.common.extended_data.add_record(rec);
        let dim_ov = Dimension::Linear(dl);
        assert_eq!(resolve_dimlfac(&doc, &dim_ov), Some(5.0));
    }

    #[test]
    fn dimension_graphics_compose_child_planes_before_xy_projection() {
        use acadrust::entities::LwPolyline;
        use acadrust::types::Vector2;

        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("*D1");
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        block.flags.anonymous = true;
        let owner = block.handle;
        doc.block_records.add(block).unwrap();

        let mut line = Line::from_coords(20., 30., 80., 25., 30., 81.);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap();
        let mut poly = LwPolyline::new();
        poly.common.owner_handle = owner;
        poly.normal = Vector3::new(0., 0., -1.);
        poly.elevation = 7.;
        poly.add_point(Vector2::new(100., 20.));
        poly.add_point(Vector2::new(125., 20.));
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let mut solid = Solid::new(
            Vector3::new(1., 4., 0.),
            Vector3::new(2., 6., 0.),
            Vector3::new(3., 4., 0.),
            Vector3::new(3., 4., 0.),
        );
        solid.common.owner_handle = owner;
        solid.normal = Vector3::UNIT_Y;
        doc.add_entity(EntityType::Solid(solid)).unwrap();

        let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::UNIT_X);
        dim.base.block_name = "*D1".into();
        let mut dim = Dimension::Linear(dim);
        let identity = |x, y| Some([x, y]);
        let flat = extract_dimension_graphics(&doc, &dim, &identity, &identity);
        assert_eq!(flat.lines[0], [[20., 30.], [25., 30.]]);
        assert_eq!(flat.lines[1], [[-100., 20.], [-125., 20.]]);

        // The dimension's +X normal maps a block point (x, y, z) to (z, x) on paper.
        dim.base_mut().normal = Vector3::UNIT_X;
        let tilted = extract_dimension_graphics(&doc, &dim, &identity, &identity);
        assert_eq!(tilted.lines[0], [[80., 20.], [81., 25.]]);
        assert_eq!(tilted.lines[1], [[-7., -100.], [-7., -125.]]);
        assert_eq!(tilted.solids[0], [[4., -1.], [6., -2.], [4., -3.]]);
    }

    #[test]
    fn extract_dimension_geometry_handles_linear_graphics_and_angular_no_dimlfac() {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("*D1");
        br.handle = doc.allocate_handle();
        br.block_entity_handle = doc.allocate_handle();
        br.block_end_handle = doc.allocate_handle();
        br.flags.anonymous = true;
        let blk_handle = br.handle;
        doc.block_records.add(br).expect("add *D1");

        let mut l = Line::from_coords(0.0, 0.0, 0.0, 50.0, 0.0, 0.0);
        l.common.owner_handle = blk_handle;
        let mut s = Solid::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(2.0, 1.0, 0.0),
            Vector3::new(2.0, -1.0, 0.0),
            Vector3::new(2.0, -1.0, 0.0),
        );
        s.common.owner_handle = blk_handle;
        doc.add_entity(EntityType::Line(l)).expect("add line");
        doc.add_entity(EntityType::Solid(s)).expect("add solid");

        let mut dl = DimensionLinear::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(50.0, 0.0, 0.0),
        );
        dl.base.block_name = "*D1".to_string();
        dl.base.text_middle_point = Vector3::new(25.0, 5.0, 0.0);
        let geom = extract_dimension_geometry(
            &doc,
            &Dimension::Linear(dl),
            50.0,
            None,
            true,
            |x, y| Some([x, y]),
            |dx, dy| {
                let len = dx.hypot(dy);
                (len > 1e-12).then_some([dx / len, dy / len])
            },
        );
        assert_eq!(geom.dimension_type, "linear");
        assert_eq!(geom.text_middle_point, Some([25.0, 5.0]));
        assert_eq!(geom.dimlfac, Some(1.0));
        let g = geom.graphics.expect("graphics");
        assert_eq!(g.lines.len(), 1);
        assert_eq!(g.solids.len(), 1);

        // A quarter arc in the first quadrant becomes a CCW quarter arc in
        // the second quadrant, just like the extension lines and arrows.
        let mut arc = acadrust::entities::Arc::from_coords(
            10., 0., 0., 2., 0., std::f64::consts::FRAC_PI_2,
        );
        arc.common.owner_handle = blk_handle;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        let mut full = acadrust::entities::Arc::from_coords(
            20., 0., 0., 2., 0., std::f64::consts::TAU,
        );
        full.common.owner_handle = blk_handle;
        doc.add_entity(EntityType::Arc(full)).unwrap();
        let mut mirrored = DimensionLinear::new(Vector3::ZERO, Vector3::new(-50., 0., 0.));
        mirrored.base.block_name = "*D1".into();
        mirrored.base.normal = Vector3::new(0., 0., -1.);
        let dim = Dimension::Linear(mirrored);
        let identity = |x, y| Some([x, y]);
        let geom = extract_dimension_geometry(&doc, &dim, 50., None, true, identity, identity);
        let g = geom.graphics.unwrap();
        assert_eq!(g.lines[0][1], [-50., 0.]);
        assert_eq!(g.solids[0][1], [-2., 1.]);
        assert_eq!(g.arcs[0].center, [-10., 0.]);
        assert_eq!((g.arcs[0].start_deg, g.arcs[0].end_deg), (90., 180.));
        assert_eq!(g.arcs[1].end_deg - g.arcs[1].start_deg, 360.);

        let mut ang2 = DimensionAngular2Ln::new(
            Vector3::new(1.0, 2.0, 0.0),
            Vector3::new(10.0, 2.0, 0.0),
            Vector3::new(1.0, 12.0, 0.0),
        );
        ang2.definition_point = Vector3::new(1.0, 15.0, 0.0);
        ang2.base.style_name = "ISO-25".to_string();
        let ang = Dimension::Angular2Ln(ang2);
        let ang_geom = extract_dimension_geometry(
            &doc,
            &ang,
            90.0,
            None,
            false,
            |x, y| Some([x, y]),
            |_, _| None,
        );
        assert_eq!(ang_geom.dimension_type, "angular_2ln");
        assert_eq!(ang_geom.dimlfac, None);
        assert_eq!(ang_geom.angle_deg, Some(90.0));
        assert_eq!(ang_geom.angle_vertex, Some([1.0, 2.0]));
        assert_eq!(ang_geom.defpoint3, Some([1.0, 15.0]));
        assert_eq!(ang_geom.style_name.as_deref(), Some("ISO-25"));

        let mut ang3 = DimensionAngular3Pt::new(
            Vector3::new(3.0, 4.0, 0.0),
            Vector3::new(13.0, 4.0, 0.0),
            Vector3::new(3.0, 14.0, 0.0),
        );
        ang3.base.style_name = "Standard".to_string();
        let ang3_geom = extract_dimension_geometry(
            &doc,
            &Dimension::Angular3Pt(ang3),
            90.0,
            None,
            false,
            |x, y| Some([x + 10.0, y - 4.0]),
            |_, _| None,
        );
        assert_eq!(ang3_geom.dimension_type, "angular_3pt");
        assert_eq!(ang3_geom.angle_vertex, Some([13.0, 0.0]));
        assert_eq!(ang3_geom.defpoint3, None);
        assert_eq!(ang3_geom.style_name.as_deref(), Some("Standard"));
    }

    fn angular_3pt(vertex: Vector3, first: Vector3, second: Vector3, arc: Vector3) -> Dimension {
        let mut d = DimensionAngular3Pt::new(vertex, first, second);
        d.definition_point = arc;
        Dimension::Angular3Pt(d)
    }

    fn polar(deg: f64, r: f64) -> Vector3 {
        let (s, c) = deg.to_radians().sin_cos();
        Vector3::new(r * c, r * s, 0.0)
    }

    #[test]
    fn angular_3pt_measures_ray_sector_holding_arc_including_reflex_1216() {
        let o = Vector3::ZERO;
        let (up, right) = (Vector3::new(0.0, 10.0, 0.0), Vector3::new(10.0, 0.0, 0.0));
        // Issue reproduction: same rays, arc in the reflex sector must read 270, not 90.
        let reflex = angular_3pt(o, up, right, Vector3::new(-5.0, -5.0, 0.0));
        assert!((dimension_measurement(&reflex) - 270.0).abs() < 1e-9);
        let minor = angular_3pt(o, right, up, Vector3::new(5.0, 5.0, 0.0));
        assert!((dimension_measurement(&minor) - 90.0).abs() < 1e-9);
        // Ray order must not matter: swapping the rays keeps the sector that holds the arc.
        let swapped = angular_3pt(o, right, up, Vector3::new(-5.0, -5.0, 0.0));
        assert!((dimension_measurement(&swapped) - 270.0).abs() < 1e-9);
        // 60° rays: every arc outside the minor sector reads 300 (the old selector: 120/60/120).
        let (p1, p2) = (polar(0.0, 10.0), polar(60.0, 10.0));
        for (arc_deg, expected) in [(30.0, 60.0), (150.0, 300.0), (210.0, 300.0), (270.0, 300.0)] {
            let d = angular_3pt(o, p1, p2, polar(arc_deg, 5.0));
            let got = dimension_measurement(&d);
            assert!((got - expected).abs() < 1e-9, "arc {arc_deg}: {got}");
        }
        // Off-origin vertex across the +X seam (rays at 350° and 20°).
        let v = Vector3::new(100.0, -40.0, 0.0);
        let seam = |deg: f64| v + polar(deg, 7.0);
        let across = angular_3pt(v, seam(350.0), seam(20.0), seam(5.0));
        assert!((dimension_measurement(&across) - 30.0).abs() < 1e-9);
        let around = angular_3pt(v, seam(350.0), seam(20.0), seam(180.0));
        assert!((dimension_measurement(&around) - 330.0).abs() < 1e-9);
    }

    #[test]
    fn angular_3pt_reflex_sector_survives_mirrored_ocs_1216() {
        // A -Z extrusion mirrors the OCS; the sector holding the arc must not change.
        let mut d = DimensionAngular3Pt::new(
            Vector3::ZERO,
            Vector3::new(0.0, 10.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
        );
        d.definition_point = Vector3::new(-5.0, -5.0, 0.0);
        d.base.normal = Vector3::new(0.0, 0.0, -1.0);
        let d = Dimension::Angular3Pt(d);
        assert!((dimension_measurement(&d) - 270.0).abs() < 1e-9);
    }

    #[test]
    fn angular_3pt_arc_at_vertex_uses_stored_group_42_1216() {
        let o = Vector3::ZERO;
        let (up, right) = (Vector3::new(0.0, 10.0, 0.0), Vector3::new(10.0, 0.0, 0.0));
        let mut d = DimensionAngular3Pt::new(o, up, right);
        d.definition_point = o;
        d.base.actual_measurement = 1.5 * std::f64::consts::PI;
        assert!((dimension_measurement(&Dimension::Angular3Pt(d.clone())) - 270.0).abs() < 1e-9);
        d.base.actual_measurement = 0.5 * std::f64::consts::PI;
        assert!((dimension_measurement(&Dimension::Angular3Pt(d.clone())) - 90.0).abs() < 1e-9);
        // Unusable group 42 (unmeasured sentinel / NaN) falls back to the minor sector, whichever
        // way round the rays are stored (up->right sweeps 270 counter-clockwise, right->up 90).
        let mut swapped = DimensionAngular3Pt::new(o, right, up);
        swapped.definition_point = o;
        for stored in [-1.0, f64::NAN, f64::INFINITY] {
            for dim in [&mut d, &mut swapped] {
                dim.base.actual_measurement = stored;
                let got = dimension_measurement(&Dimension::Angular3Pt(dim.clone()));
                assert!((got - 90.0).abs() < 1e-9, "stored {stored}: {got}");
            }
        }
        // A usable group 42 selects the same sector regardless of ray order.
        for (stored, expected) in [
            (1.5 * std::f64::consts::PI, 270.0),
            (0.5 * std::f64::consts::PI, 90.0),
        ] {
            swapped.base.actual_measurement = stored;
            let got = dimension_measurement(&Dimension::Angular3Pt(swapped.clone()));
            assert!((got - expected).abs() < 1e-9, "swapped stored {stored}: {got}");
        }
    }

    #[test]
    fn angular_3pt_degenerate_rays_and_other_types_keep_acadrust_value_1216() {
        let o = Vector3::ZERO;
        let p = Vector3::new(10.0, 0.0, 0.0);
        // Coincident rays and a zero-length ray never invent a 360° sector.
        for (first, second) in [(p, Vector3::new(20.0, 0.0, 0.0)), (o, p)] {
            let d = angular_3pt(o, first, second, Vector3::new(-5.0, -5.0, 0.0));
            assert_eq!(dimension_measurement(&d), d.measurement());
            assert!(dimension_measurement(&d) < 360.0);
        }
        // Opposite rays measure a straight 180° on either side.
        let opposite = Vector3::new(-10.0, 0.0, 0.0);
        let straight = angular_3pt(o, p, opposite, Vector3::new(0.0, -5.0, 0.0));
        assert!((dimension_measurement(&straight) - 180.0).abs() < 1e-9);
        // Two-line angular and linear dimensions are untouched.
        let lin = Dimension::Linear(DimensionLinear::new(o, Vector3::new(3.0, 4.0, 0.0)));
        assert_eq!(dimension_measurement(&lin), lin.measurement());
        let up = Vector3::new(0.0, 10.0, 0.0);
        let ang2 = Dimension::Angular2Ln(DimensionAngular2Ln::new(o, p, up));
        assert_eq!(dimension_measurement(&ang2), ang2.measurement());
    }
}
