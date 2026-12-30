//! Pure-geometry block-less `Dimension` synthesis, 3D ACIS / `MLine` wireframe `explode()`,
//! 3D-to-2D orthographic projection (`OrthoCamera3D`), and request-local [`SurfaceCache`].
//!
//! Stage-3 curved B-rep tessellation via `acadrust::render::compile` is injected from L2b/L5
//! via [`register_acis_render_compile_hook`] so `cad-scene-ir` carries zero `acadrust/render`
//! dependency.

use acadrust::entities::{EntityCommon, Polyline3D, Spline, SurfaceKind, Wire};
use acadrust::types::{Handle, Matrix4, Transform, Vector3};
use acadrust::{CadDocument, EntityType};
use std::f64::consts::{PI, TAU};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

/// Maximum primitives returned by [`explode_blockless_dimension`].
pub const MAX_DIM_EXPLODE_ENTITIES: usize = 512;

/// Maximum wireframe/boundary primitives returned by [`explode_acis_or_mline`] for DoS safety.
pub const MAX_EXPLODE_PRIMITIVES: usize = 10_000;

/// 3D-to-2D orthographic projection camera for non-top-view 3D viewports (re-exported from `cad_kernel`).
pub use cad_kernel::transform::OrthoCamera3D;

/// Hook signature for Stage-3 ACIS curved B-rep tessellation (wired by `rich_ir::explode_bridge`).
pub type AcisRenderCompileHook = fn(&EntityType, usize) -> (Vec<EntityType>, bool);

static ACIS_RENDER_COMPILE_HOOK: OnceLock<AcisRenderCompileHook> = OnceLock::new();

/// Register the process-global Stage-3 ACIS render-compile fallback hook.
pub fn register_acis_render_compile_hook(hook: AcisRenderCompileHook) {
    let _ = ACIS_RENDER_COMPILE_HOOK.set(hook);
}

/// Return an existing dimension block, except local anonymous blocks
/// with no graphics. Visibility must never decide whether to synthesize.
pub fn dimension_graphics_block<'a>(
    doc: &'a CadDocument,
    name: &str,
) -> Option<&'a acadrust::tables::BlockRecord> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    doc.block_records.get(name).filter(|block| {
        !block.entity_handles.is_empty() || !block.is_anonymous()
            || block.flags.is_xref || block.flags.is_xref_overlay
    })
}

/// A constraint without a block can still display its original label.
/// Only ordinary dimensions are eligible for geometry synthesis.
pub fn is_blockless_dimension(doc: &CadDocument, dim_ent: &EntityType) -> bool {
    let EntityType::Dimension(dim) = dim_ent else {
        return false;
    };
    let layer_low = dim.base().common.layer.trim().to_ascii_lowercase();
    if layer_low.starts_with("*layernamefordynamicconstraint")
        || layer_low.starts_with("*adsk_constraints")
    {
        return false;
    }
    dimension_graphics_block(doc, &dim.base().block_name).is_none()
}

/// Rewrite a block-less `Dimension::Angular3Pt`'s `<>` template (or implicit empty text) with
/// the ray-sector measurement from `cad_kernel::entity_geom::dimension::dimension_measurement`
/// before calling `acadrust::CadDocument::explode_entity`. Upstream `format_dimension_value` calls
/// `Dimension::measurement()`, which routes through the two-line selector and clamps reflex arcs
/// to <=180° (#1216); substituting before explode keeps `acadrust`'s arc gap, extents, and `\X`
/// layout aligned with the true label.
fn prepare_angular_3pt_for_explode(
    mini: &CadDocument,
    dim_ent: &EntityType,
) -> Option<EntityType> {
    let EntityType::Dimension(d) = dim_ent else {
        return None;
    };
    if !matches!(d.as_ref(), acadrust::entities::Dimension::Angular3Pt(_)) {
        return None;
    }
    let base = d.base();
    // Preserve single-space suppression (" ") and explicit literal overrides without "<>".
    let template = match base.text_override() {
        None => "<>",
        Some(" ") => return None,
        Some(t) if t.contains("<>") => t,
        Some(_) => return None,
    };
    let measured = cad_kernel::entity_geom::dimension::dimension_measurement(d);
    if !measured.is_finite() || measured == d.measurement() {
        return None;
    }
    let style = mini
        .dim_styles
        .get(&base.style_name)
        .map(|s| mini.dim_style_in_effect(s, &base.common.extended_data));
    let formatted =
        crate::scale_metrics::format_angular_dimension_text(measured, style.as_ref());
    let mut patched = dim_ent.clone();
    if let EntityType::Dimension(pd) = &mut patched {
        pd.base_mut()
            .set_text_override(Some(template.replace("<>", &formatted)));
    }
    Some(patched)
}

/// Synthesize primitive geometry (`Line`, `Solid`, `Arc`, `Text`, `MText`, etc.) for a block-less
/// `Dimension` via `CadDocument::explode_entity()`, capped at `MAX_DIM_EXPLODE_ENTITIES` (512).
pub fn explode_blockless_dimension(doc: &CadDocument, dim_ent: &EntityType) -> Vec<EntityType> {
    if !is_blockless_dimension(doc, dim_ent) {
        return Vec::new();
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let mut mini = CadDocument::new();
        if let EntityType::Dimension(d) = dim_ent {
            if let Some(ds) = doc.dim_styles.get(&d.base().style_name) {
                let _ = mini.dim_styles.add(ds.clone());
            }
        }
        let patched = prepare_angular_3pt_for_explode(&mini, dim_ent);
        mini.explode_entity(patched.as_ref().unwrap_or(dim_ent))
    })) {
        Ok(mut parts) => {
            parts.truncate(MAX_DIM_EXPLODE_ENTITIES);
            parts
        }
        Err(_) => Vec::new(),
    }
}

fn wire_point_transformed(wire: &Wire, p: Vector3) -> Vector3 {
    if !wire.has_transform {
        return p;
    }
    let sx = p.x * wire.scale.x;
    let sy = p.y * wire.scale.y;
    let sz = p.z * wire.scale.z;
    wire.translation + wire.x_axis * sx + wire.y_axis * sy + wire.z_axis * sz
}

fn wire_to_polyline3d(wire: &Wire, common: &EntityCommon) -> Option<EntityType> {
    let pts: Vec<Vector3> = wire
        .points
        .iter()
        .map(|&p| wire_point_transformed(wire, p))
        .filter(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
        .collect();
    if pts.len() < 2 {
        return None;
    }
    let mut pl = Polyline3D::from_points(pts);
    pl.common = common.clone();
    pl.common.handle = Handle::NULL;
    Some(EntityType::Polyline3D(pl))
}

fn push_wires_capped(wires: &[Wire], common: &EntityCommon, out: &mut Vec<EntityType>) {
    for wire in wires {
        if out.len() >= MAX_EXPLODE_PRIMITIVES {
            break;
        }
        if let Some(pl) = wire_to_polyline3d(wire, common) {
            out.push(pl);
        }
    }
}

fn push_capped(items: Vec<EntityType>, out: &mut Vec<EntityType>) {
    let rem = MAX_EXPLODE_PRIMITIVES.saturating_sub(out.len());
    if rem > 0 {
        out.extend(items.into_iter().take(rem));
    }
}

fn parse_entity_acis(ent: &EntityType) -> Option<acadrust::SatDocument> {
    match ent {
        EntityType::Solid3D(s) => s.acis_data.parse(),
        EntityType::Surface(s) => s.acis_data.parse(),
        EntityType::Body(b) => b.acis_data.parse(),
        EntityType::Region(r) => r.acis_data.parse(),
        _ => None,
    }
}

/// Decode one edge into its exact curve over the edge's own range. The flag tells whether the
/// curve runs from the edge's end vertex to its start. `None` for an unsupported or damaged trim.
fn decode_edge(
    sat: &acadrust::SatDocument,
    edge: &acadrust::entities::acis::SatEdge<'_>,
) -> Option<(EntityType, bool)> {
    use acadrust::entities::acis::{
        SatEllipseCurve, SatIntCurve, SatPoint, SatStraightCurve, SatVertex, Sense,
    };
    use acadrust::entities::{Ellipse, Line};
    let point = |ptr| {
        let vertex = SatVertex::from_record(sat.resolve(ptr)?)?;
        let (x, y, z) = SatPoint::from_record(sat.resolve(vertex.point())?)?.position();
        (x.is_finite() && y.is_finite() && z.is_finite()).then(|| Vector3::new(x, y, z))
    };
    let curve = sat.resolve(edge.curve())?;
    let start = point(edge.start_vertex())?;
    let end = point(edge.end_vertex())?;
    if SatStraightCurve::from_record(curve).is_some() {
        return Some((EntityType::Line(Line::from_points(start, end)), false));
    }
    let (lo, hi) = edge.parameters()?;
    if !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return None;
    }
    if let Some(el) = SatEllipseCurve::from_record(curve) {
        let (cx, cy, cz) = el.center();
        let (x, y, z) = el.major_axis();
        let (nx, ny, nz) = el.normal();
        let axis = Vector3::new(x, y, z);
        let normal = Vector3::new(nx, ny, nz);
        if ![cx, cy, cz, axis.length(), normal.length(), el.ratio()]
            .iter()
            .all(|n| n.is_finite())
            || axis.length() == 0.0
            || normal.length() == 0.0
            || el.ratio() <= 0.0
            || hi - lo > TAU + 1e-9
        {
            return None;
        }
        let mut ellipse = Ellipse::from_center_axes(Vector3::new(cx, cy, cz), axis, el.ratio());
        ellipse.normal = normal.normalize();
        let reversed = edge.sense() == Sense::Reversed;
        let (a, b) = if reversed { (-hi, -lo) } else { (lo, hi) };
        if edge.start_vertex() == edge.end_vertex() {
            if (hi - lo - TAU).abs() > 1e-9 {
                return None;
            }
        } else {
            ellipse.start_parameter = a;
            ellipse.end_parameter = b;
        }
        return Some((EntityType::Ellipse(ellipse), reversed));
    }
    let spline = SatIntCurve::from_record(curve)?;
    let (degree, knots, ctrl) = spline.bspline_in(sat)?;
    let reversed = (edge.sense() == Sense::Reversed) != (spline.sense() == Sense::Reversed);
    let (a, b) = if reversed { (-hi, -lo) } else { (lo, hi) };
    if degree == 0
        || ctrl.len() <= degree
        || knots.len() != ctrl.len() + degree + 1
        || (knots[degree] - a).abs() > 1e-9
        || (knots[ctrl.len()] - b).abs() > 1e-9
        || !knots.iter().all(|k| k.is_finite())
        || !knots.is_sorted()
        || ctrl
            .iter()
            .any(|p| p[3] <= 0.0 || !p.iter().all(|v| v.is_finite()))
    {
        return None;
    }
    let mut sp = Spline::from_control_points(
        degree as i32,
        ctrl.iter()
            .map(|p| Vector3::new(p[0], p[1], p[2]) / p[3])
            .collect(),
    );
    sp.knots = knots;
    sp.weights = ctrl.iter().map(|p| p[3]).collect();
    sp.flags.rational = sp.weights.iter().any(|&w| w != 1.0);
    Some((EntityType::Spline(sp), reversed))
}

// acadrust's face expansion visits shared edges twice and connects start vertices
// even when the coedge is reversed. Reject the entire path on unsupported trims.
fn solid_edges(sat: &acadrust::SatDocument) -> Option<(Vec<EntityType>, Vec<usize>)> {
    use acadrust::entities::acis::{SatCoedge, SatEdge};
    if sat.bodies().len() != 1 {
        return None;
    }
    let mut lines = Vec::new();
    let mut records = Vec::new();
    for record in &sat.records {
        let Some(edge) = SatEdge::from_record(record) else {
            continue;
        };
        records.push(usize::try_from(record.index).ok()?);
        let first = SatCoedge::from_record(sat.resolve(edge.coedge())?)?;
        let other = SatCoedge::from_record(sat.resolve(first.partner())?)?;
        if lines.len() >= MAX_EXPLODE_PRIMITIVES
            || first.edge().index()? != usize::try_from(record.index).ok()?
            || other.edge() != first.edge()
            || other.partner() != edge.coedge()
            || first.partner() == edge.coedge()
        {
            return None;
        }
        lines.push(decode_edge(sat, &edge)?.0);
    }
    (!lines.is_empty()).then_some((lines, records))
}

fn acis_placement_transform(sat: &acadrust::SatDocument) -> Option<Transform> {
    let (m, t, s) = sat.placement();
    let is_identity = (s - 1.0).abs() < 1e-12
        && t[0].abs() < 1e-12
        && t[1].abs() < 1e-12
        && t[2].abs() < 1e-12
        && (m[0][0] - 1.0).abs() < 1e-12
        && (m[1][1] - 1.0).abs() < 1e-12
        && (m[2][2] - 1.0).abs() < 1e-12
        && m[0][1].abs() < 1e-12
        && m[0][2].abs() < 1e-12
        && m[1][0].abs() < 1e-12
        && m[1][2].abs() < 1e-12
        && m[2][0].abs() < 1e-12
        && m[2][1].abs() < 1e-12;
    if is_identity {
        return None;
    }
    let mat = Matrix4 {
        m: [
            [s * m[0][0], s * m[1][0], s * m[2][0], t[0]],
            [s * m[0][1], s * m[1][1], s * m[2][1], t[1]],
            [s * m[0][2], s * m[1][2], s * m[2][2], t[2]],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };
    if mat.m.iter().flatten().all(|v| v.is_finite()) {
        Some(Transform::from_matrix(mat))
    } else {
        None
    }
}

fn bridge_binary_acis_to_sat(ent: &EntityType, sat_doc: &acadrust::SatDocument) -> Vec<EntityType> {
    let sat_text = acadrust::SatWriter::write(sat_doc);
    if sat_text.is_empty() {
        return Vec::new();
    }
    let bridged: Option<EntityType> = match ent {
        EntityType::Solid3D(s) if s.acis_data.is_binary => {
            let mut c = s.clone();
            c.acis_data = acadrust::entities::AcisData::from_sat(&sat_text);
            Some(EntityType::Solid3D(c))
        }
        EntityType::Surface(s) if s.acis_data.is_binary => {
            let mut c = s.as_ref().clone();
            c.acis_data = acadrust::entities::AcisData::from_sat(&sat_text);
            Some(EntityType::Surface(Box::new(c)))
        }
        EntityType::Body(b) if b.acis_data.is_binary => {
            let mut c = b.clone();
            c.acis_data = acadrust::entities::AcisData::from_sat(&sat_text);
            Some(EntityType::Body(c))
        }
        _ => None,
    };
    bridged.map(|b_ent| b_ent.explode()).unwrap_or_default()
}

fn push_display_wire_fallbacks(ent: &EntityType, out: &mut Vec<EntityType>) {
    match ent {
        EntityType::Solid3D(s) => {
            push_wires_capped(&s.wires, &s.common, out);
            if out.is_empty() {
                for sil in &s.silhouettes {
                    push_wires_capped(&sil.wires, &s.common, out);
                }
            }
        }
        EntityType::Body(b) => {
            push_wires_capped(&b.wires, &b.common, out);
            if out.is_empty() {
                for sil in &b.silhouettes {
                    push_wires_capped(&sil.wires, &b.common, out);
                }
            }
        }
        EntityType::Surface(s) => {
            push_wires_capped(&s.wires, &s.common, out);
            if out.is_empty() {
                for sil in &s.silhouettes {
                    push_wires_capped(&sil.wires, &s.common, out);
                }
            }
        }
        EntityType::Region(r) => {
            push_wires_capped(&r.wires, &r.common, out);
        }
        _ => {}
    }
}

/// Extract 2D/3D wireframe/boundary primitives from ACIS 3D entities (`Solid3D`, `Region`,
/// `Surface`, `Body`) or `MLine` via `acadrust`, wrapped in `std::panic::catch_unwind` and
/// capped at `MAX_EXPLODE_PRIMITIVES = 10_000` for DoS safety.
pub fn explode_acis_or_mline(ent: &EntityType) -> Vec<EntityType> {
    explode_acis_or_mline_with_doc(None, ent)
}

/// Document-aware variant that calls `CadDocument::explode_entity()` for `MLine`.
pub fn explode_acis_or_mline_with_doc(
    doc: Option<&CadDocument>,
    ent: &EntityType,
) -> Vec<EntityType> {
    expand_checked(doc, ent).items
}

pub fn expand_checked(
    doc: Option<&CadDocument>,
    ent: &EntityType,
) -> Expansion {
    if !matches!(
        ent,
        EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::MLine(_)
    ) {
        return Expansion::default();
    }

    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut complete = true;
        let mut out: Vec<EntityType> = Vec::new();
        let sat = parse_entity_acis(ent);
        let acis_xf = sat.as_ref().and_then(acis_placement_transform);
        let mut records = Vec::new();
        let mut faces = Vec::new();
        let mut top = match (doc, ent) {
            (_, EntityType::Solid3D(_)) => sat
                .as_ref()
                .and_then(solid_edges)
                .map(|(edges, ids)| {
                    records = ids;
                    edges
                })
                .unwrap_or_else(|| ent.explode()),
            (Some(d), EntityType::MLine(ml)) => {
                if let Some(style_obj) = ml.style_handle.and_then(|sh| d.objects.get(&sh)) {
                    let mut mini = CadDocument::new();
                    if let Some(sh) = ml.style_handle {
                        mini.objects.insert(sh, style_obj.clone());
                    }
                    mini.explode_entity(ent)
                } else {
                    ent.explode()
                }
            }
            (_, EntityType::Region(region)) => {
                sat.as_ref().map(|sat| {
                    let (planar, edges) = region::boundary(sat);
                    faces = planar;
                    edges.unwrap_or_else(|| region::unplaced_curves(region, sat))
                }).unwrap_or_default()
            }
            _ => ent.explode(),
        };
        if top.is_empty() {
            if let Some(ref sat_doc) = sat {
                top = bridge_binary_acis_to_sat(ent, sat_doc);
            }
        }

        for sub in top {
            if out.len() >= MAX_EXPLODE_PRIMITIVES {
                break;
            }
            match sub {
                EntityType::Region(ref reg) => {
                    let sub_parts = sub.explode();
                    if !sub_parts.is_empty() {
                        push_capped(sub_parts, &mut out);
                    } else if !reg.wires.is_empty() {
                        push_wires_capped(&reg.wires, &reg.common, &mut out);
                    }
                }
                EntityType::Surface(ref surf) => {
                    if !surf.wires.is_empty() {
                        push_wires_capped(&surf.wires, &surf.common, &mut out);
                    } else if matches!(surf.kind, SurfaceKind::Plane) {
                        let sub_parts = sub.explode();
                        push_capped(sub_parts, &mut out);
                    }
                }
                other => out.push(other),
            }
        }

        if let Some(ref xf) = acis_xf {
            for item in &mut out {
                item.apply_transform(xf);
            }
            for axis in faces.iter_mut().flat_map(|face| &mut face.axes) {
                *axis = xf.apply_rotation(*axis);
            }
        }

        // Stage 3: Fallback to registered `acadrust::render::compile` curved B-rep tessellator.
        if out.is_empty()
            && matches!(
                ent,
                EntityType::Solid3D(_)
                    | EntityType::Region(_)
                    | EntityType::Surface(_)
                    | EntityType::Body(_)
            )
        {
            crate::ensure_domain_hooks_bootstrapped();
            if let Some(hook) = ACIS_RENDER_COMPILE_HOOK.get() {
                let (stage3, stage3_complete) = hook(ent, MAX_EXPLODE_PRIMITIVES);
                out = stage3;
                complete = stage3_complete;
            }
        }

        if out.is_empty() {
            push_display_wire_fallbacks(ent, &mut out);
        }

        complete &= !out.is_empty() && out.len() < MAX_EXPLODE_PRIMITIVES;
        out.truncate(MAX_EXPLODE_PRIMITIVES);
        debug_assert!(records.is_empty() || records.len() == out.len());
        Expansion { items: out, complete, records, faces, ..Default::default() }
    }));

    res.unwrap_or_default()
}

pub(crate) mod region;
mod shared;
mod surface_cache;
pub use region::{RegionEdge, RegionFace};
pub use shared::{expand_shared, with_shared_expansions, Expansion};
pub use surface_cache::{LocalGeometry, SurfaceCache};

#[inline]
pub fn project_vec3(cam: &OrthoCamera3D, v: Vector3) -> Option<[f64; 2]> {
    if !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite() {
        return None;
    }
    let (px, py) = cam.project(v.x, v.y, v.z);
    (px.is_finite() && py.is_finite()).then_some([px, py])
}

fn sample_spline_3d_parts(sp: &Spline) -> Vec<Vec<Vector3>> {
    crate::curves::trace_spline(sp, |p| p)
        .map(|trace| trace.parts.into_iter().map(|p| p.points).collect())
        .unwrap_or_default()
}

fn project_ocs_bulge_poly(
    verts: impl ExactSizeIterator<Item = ([f64; 2], f64)>,
    closed: bool,
    elevation: f64,
    normal: Vector3,
    cam: &OrthoCamera3D,
) -> Vec<(Vec<[f64; 2]>, bool)> {
    let pts = crate::curves::project_bulge_poly(
        verts,
        closed,
        elevation,
        normal,
        crate::curves::display_arc_steps,
        |p| project_vec3(cam, p),
    );
    if pts.len() >= 2 {
        vec![(pts, closed)]
    } else {
        Vec::new()
    }
}

/// Project a 3D wireframe entity (`Line`, `Arc`, `Circle`, `Ellipse`, `Spline`, `Polyline`, `Polyline3D`)
/// through `cam` into 2D polylines (`Vec<(Vec<[f64; 2]>, bool)>` where `bool = closed`).
pub fn project_exploded_entity_2d(
    ent: &EntityType,
    cam: &OrthoCamera3D,
) -> Vec<(Vec<[f64; 2]>, bool)> {
    match ent {
        EntityType::Line(ln) => match (project_vec3(cam, ln.start), project_vec3(cam, ln.end)) {
            (Some(p0), Some(p1)) => vec![(vec![p0, p1], false)],
            _ => Vec::new(),
        },
        EntityType::Arc(ar) => {
            if !ar.radius.is_finite() || ar.radius <= 1e-12 {
                return Vec::new();
            }
            let Some(conic) = cad_kernel::transform::Mat4::IDENTITY.place_circle(
                ar.center,
                ar.radius,
                ar.normal,
                ar.start_angle,
                ar.end_angle,
            ) else {
                return Vec::new();
            };
            let closed = conic.full();
            let policy = cad_kernel::curves::ArcStepPolicy::MaxAngle {
                rad: PI / 24.0,
                min: if closed { 12 } else { 8 },
                max: 72,
            };
            let pts = conic.sample_projected(policy, !closed, |p| project_vec3(cam, p));
            if pts.len() >= if closed { 3 } else { 2 } {
                vec![(pts, closed)]
            } else {
                Vec::new()
            }
        }
        EntityType::Circle(ci) => {
            if !ci.radius.is_finite() || ci.radius <= 1e-12 {
                return Vec::new();
            }
            let Some(conic) = cad_kernel::transform::Mat4::IDENTITY.place_circle(
                ci.center,
                ci.radius,
                ci.normal,
                0.0,
                TAU,
            ) else {
                return Vec::new();
            };
            let pts = conic.sample_projected(
                cad_kernel::curves::ArcStepPolicy::Fixed(48),
                false,
                |p| project_vec3(cam, p),
            );
            if pts.len() >= 3 {
                vec![(pts, true)]
            } else {
                Vec::new()
            }
        }
        EntityType::Ellipse(el) => {
            let a = el.major_axis_length();
            let b = el.minor_axis_length();
            if !a.is_finite() || !b.is_finite() || a <= 1e-12 {
                return Vec::new();
            }
            let end_param = if el.is_full() {
                el.start_parameter + TAU
            } else {
                el.end_parameter
            };
            let Some(conic) = cad_kernel::transform::Mat4::IDENTITY.place_ellipse_axes(
                el.center,
                el.major_axis,
                el.minor_axis_ratio,
                el.normal,
                el.start_parameter,
                end_param,
            ) else {
                return Vec::new();
            };
            let is_full = conic.full();
            let policy = if is_full {
                cad_kernel::curves::ArcStepPolicy::Fixed(48)
            } else {
                cad_kernel::curves::ArcStepPolicy::MaxAngle {
                    rad: PI / 24.0,
                    min: 12,
                    max: 64,
                }
            };
            let pts = conic.sample_projected(policy, !is_full, |p| project_vec3(cam, p));
            if pts.len() >= 2 {
                vec![(pts, is_full)]
            } else {
                Vec::new()
            }
        }
        EntityType::Spline(sp) => {
            let parts = sample_spline_3d_parts(sp);
            let is_closed = sp.flags.closed && parts.len() == 1;
            let mut out = Vec::with_capacity(parts.len());
            for pts3 in parts {
                let pts: Vec<[f64; 2]> = pts3
                    .into_iter()
                    .filter_map(|p| project_vec3(cam, p))
                    .collect();
                if pts.len() >= 2 {
                    out.push((pts, is_closed));
                }
            }
            out
        }
        EntityType::Polyline(pl) => {
            let pts: Vec<[f64; 2]> = pl
                .vertices
                .iter()
                .filter_map(|v| project_vec3(cam, v.location))
                .collect();
            if pts.len() >= 2 {
                vec![(pts, pl.flags.is_closed())]
            } else {
                Vec::new()
            }
        }
        EntityType::Polyline3D(pl) => {
            let pts: Vec<[f64; 2]> = pl
                .vertices
                .iter()
                .filter_map(|v| project_vec3(cam, v.position))
                .collect();
            if pts.len() >= 2 {
                vec![(pts, pl.flags.closed)]
            } else {
                Vec::new()
            }
        }
        EntityType::LwPolyline(lp) => project_ocs_bulge_poly(
            lp.vertices
                .iter()
                .map(|v| ([v.location.x, v.location.y], v.bulge)),
            lp.is_closed,
            lp.elevation,
            lp.normal,
            cam,
        ),
        EntityType::Polyline2D(pl) => project_ocs_bulge_poly(
            pl.vertices
                .iter()
                .map(|v| ([v.location.x, v.location.y], v.bulge)),
            pl.flags.is_closed(),
            pl.elevation,
            pl.normal,
            cam,
        ),
        EntityType::Face3D(face) => {
            cad_kernel::entity_geom::solid_mask::extract_face3d_visible_edges(face)
                .filter(|&(a, b)| (a - b).length() >= 1e-10)
                .filter_map(|(a, b)| {
                    Some((vec![project_vec3(cam, a)?, project_vec3(cam, b)?], false))
                })
                .collect()
        }
        EntityType::Solid(so) => {
            let to_wcs = crate::transform::Mat4::from_ocs_arbitrary_axis(so.normal);
            let corners = so.boundary_corners();
            let pts: Vec<[f64; 2]> = corners
                .into_iter()
                .filter_map(|c| project_vec3(cam, to_wcs.transform_point(c)))
                .collect();
            if pts.len() >= 3 {
                vec![(pts, true)]
            } else {
                Vec::new()
            }
        }
        EntityType::Region(reg) => {
            let mut out = Vec::new();
            for wire in &reg.wires {
                let pts: Vec<[f64; 2]> = wire
                    .points
                    .iter()
                    .filter_map(|&p| project_vec3(cam, wire_point_transformed(wire, p)))
                    .collect();
                if pts.len() >= 2 {
                    out.push((pts, true));
                }
            }
            out
        }
        EntityType::Surface(surf) => {
            let mut out = Vec::new();
            for wire in &surf.wires {
                let pts: Vec<[f64; 2]> = wire
                    .points
                    .iter()
                    .filter_map(|&p| project_vec3(cam, wire_point_transformed(wire, p)))
                    .collect();
                if pts.len() >= 2 {
                    out.push((pts, false));
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{
        acis::primitives::build_box, Dimension, DimensionLinear, Line, MLine, Solid3D, Viewport,
    };
    use acadrust::tables::BlockRecord;

    #[test]
    fn test_explode_blockless_linear_dimension_produces_lines_and_text() {
        let mut doc = CadDocument::new();
        let mut dim = DimensionLinear::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(25.0, 0.0, 0.0),
        );
        dim.definition_point = Vector3::new(25.0, 10.0, 0.0);
        dim.base.block_name = "*D_MISSING".to_string();
        let dim_ent = EntityType::Dimension(Box::new(Dimension::Linear(dim)));

        assert!(is_blockless_dimension(&doc, &dim_ent));
        let parts = explode_blockless_dimension(&doc, &dim_ent);
        assert!(!parts.is_empty());
        assert!(parts.iter().any(|p| matches!(p, EntityType::Line(_))));
        assert!(parts
            .iter()
            .any(|p| matches!(p, EntityType::MText(_) | EntityType::Text(_))));

        doc.block_records.add(BlockRecord::new("*D_MISSING")).unwrap();
        assert!(is_blockless_dimension(&doc, &dim_ent));
        assert_eq!(explode_blockless_dimension(&doc, &dim_ent).len(), parts.len());
        doc.block_records.get_mut("*D_MISSING").unwrap().flags.is_xref = true;
        assert!(!is_blockless_dimension(&doc, &dim_ent));

        let line_h = doc
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
            )))
            .unwrap();
        let mut br = BlockRecord::new("*D_PRESENT");
        br.entity_handles.push(line_h);
        doc.block_records.add(br).unwrap();
        let mut dim_with_blk = DimensionLinear::new(Vector3::ZERO, Vector3::new(10.0, 0.0, 0.0));
        dim_with_blk.base.block_name = "*D_PRESENT".to_string();
        let dim_with_blk_ent = EntityType::Dimension(Box::new(Dimension::Linear(dim_with_blk)));
        assert!(!is_blockless_dimension(&doc, &dim_with_blk_ent));
        assert!(explode_blockless_dimension(&doc, &dim_with_blk_ent).is_empty());
    }

    #[test]
    fn test_ortho_camera_3d_isometric_1_1_1_projection() {
        let mut vp = Viewport::new();
        vp.view_direction = Vector3::new(1.0, 1.0, 1.0);
        let cam = OrthoCamera3D::from_viewport(&vp);
        assert!(!cam.is_top_down);

        let dot_ru =
            cam.right[0] * cam.up[0] + cam.right[1] * cam.up[1] + cam.right[2] * cam.up[2];
        let dot_rv = cam.right[0] * cam.view_dir[0]
            + cam.right[1] * cam.view_dir[1]
            + cam.right[2] * cam.view_dir[2];
        let dot_uv = cam.up[0] * cam.view_dir[0]
            + cam.up[1] * cam.view_dir[1]
            + cam.up[2] * cam.view_dir[2];
        assert!(dot_ru.abs() < 1e-12);
        assert!(dot_rv.abs() < 1e-12);
        assert!(dot_uv.abs() < 1e-12);

        let (px, py) = cam.project(1.0, 1.0, 1.0);
        assert!(px.abs() < 1e-12 && py.abs() < 1e-12);
        let (zx, zy) = cam.project(0.0, 0.0, 1.0);
        assert!(zx.abs() < 1e-12);
        assert!((zy - (2.0f64 / 6.0f64.sqrt())).abs() < 1e-12);

        let top = OrthoCamera3D::top_down();
        assert!(top.is_top_down);
        assert_eq!(top.project(3.0, 4.0, 99.0), (3.0, 4.0));
    }

    /// Review of #1004: a side view projects a spline's vertical risers to
    /// visible edges, so the 3D samples must keep every riser vertex.
    #[test]
    fn side_view_spline_keeps_vertical_riser_vertices() {
        let controls = vec![
            Vector3::new(2.0, 5.0, 0.0),
            Vector3::new(2.0, 5.0, 10.0),
            Vector3::new(12.0, 5.0, 10.0),
            Vector3::new(12.0, 5.0, 0.0),
        ];
        let mut sp = Spline::from_control_points(1, controls.clone());
        sp.knots = vec![0.0, 0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0, 1.0];
        let parts = sample_spline_3d_parts(&sp);
        assert_eq!(parts, [controls.clone()]);

        let mut vp = Viewport::new();
        vp.view_direction = Vector3::new(0.0, -1.0, 0.0);
        let cam = OrthoCamera3D::from_viewport(&vp);
        assert!(!cam.is_top_down);
        let projected: Vec<_> = parts[0].iter().filter_map(|&p| project_vec3(&cam, p)).collect();
        let expected: Vec<_> = controls.iter().filter_map(|&p| project_vec3(&cam, p)).collect();
        assert_eq!(projected, expected);
        // Front view: the risers are vertical edges of the projected outline.
        let height = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        assert!((height(projected[0], projected[1]) - 10.0).abs() < 1e-9);
        assert!((height(projected[2], projected[3]) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn damaged_solid_must_not_emit_a_partial_edge_set() {
        let mut sat = build_box([0.0, 0.0, 0.0], 3.0, 4.0, 5.0);
        let (edges, ids) = solid_edges(&sat).unwrap();
        assert_eq!(edges.len(), 12);
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            12
        );
        assert!(ids.iter().all(
            |&id| acadrust::entities::acis::SatEdge::from_record(&sat.records[id]).is_some()
        ));
        let last = sat.edges().last().unwrap().coedge().index().unwrap();
        sat.record_mut(last).unwrap().tokens.clear();
        assert!(solid_edges(&sat).is_none());
    }

    #[test]
    fn test_explode_acis_or_mline_safe_and_wireframe_projection() {
        let line = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0));
        assert!(explode_acis_or_mline(&line).is_empty());

        let bad_solid = EntityType::Solid3D(Solid3D::from_sat("NOT_VALID_ACIS_GARBAGE\n\0\x01"));
        let _ = explode_acis_or_mline(&bad_solid);

        let sat = build_box([0.0, 0.0, 0.0], 10.0, 10.0, 10.0);
        let solid = EntityType::Solid3D(Solid3D::from_sat(&sat.to_sat_string()));
        let exploded = explode_acis_or_mline(&solid);
        assert!(!exploded.is_empty());
        assert!(exploded.len() <= MAX_EXPLODE_PRIMITIVES);

        let sab_bytes = acadrust::SabWriter::write(&sat);
        let sab_solid = EntityType::Solid3D(Solid3D::from_sab(sab_bytes));
        assert!(
            sab_solid.explode().is_empty(),
            "upstream explode() alone misses binary SAB"
        );
        let sab_exploded = explode_acis_or_mline(&sab_solid);
        assert_eq!(
            sab_exploded.len(),
            exploded.len(),
            "binary SAB Solid3D must explode identically to ASCII SAT"
        );

        let mut vp = Viewport::new();
        vp.view_direction = Vector3::new(1.0, 1.0, 1.0);
        let cam = OrthoCamera3D::from_viewport(&vp);
        let mut total_polys = 0usize;
        for sub in &exploded {
            total_polys += project_exploded_entity_2d(sub, &cam).len();
        }
        assert!(total_polys > 0);

        let mline = EntityType::MLine(MLine::new());
        assert!(explode_acis_or_mline(&mline).is_empty());
    }

    #[test]
    fn test_explode_blockless_dimension_honors_dstyle_overrides_pr_1177() {
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};
        let doc = CadDocument::new();
        let mut dim = DimensionLinear::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(25.0, 0.0, 0.0),
        );
        dim.definition_point = Vector3::new(25.0, 10.0, 0.0);
        dim.base.block_name = "*D_MISSING".to_string();
        let mut rec = ExtendedDataRecord::new("ACAD");
        rec.values = vec![
            XDataValue::String("DSTYLE".to_string()),
            XDataValue::ControlString("{".to_string()),
            XDataValue::Integer16(144),
            XDataValue::Real(1000.0),
            XDataValue::Integer16(271),
            XDataValue::Integer16(0),
            XDataValue::ControlString("}".to_string()),
        ];
        dim.base.common.extended_data.add_record(rec);
        let dim_ent = EntityType::Dimension(Box::new(Dimension::Linear(dim)));
        let parts = explode_blockless_dimension(&doc, &dim_ent);
        let text = parts
            .iter()
            .find_map(|p| match p {
                EntityType::MText(m) => Some(m.value.clone()),
                EntityType::Text(t) => Some(t.value.clone()),
                _ => None,
            })
            .expect("exploded dimension must contain text");
        assert!(
            text.contains("25000"),
            "acadrust #1177 DSTYLE DIMLFAC=1000 & DIMDEC=0 must render 25000, got '{text}'"
        );
    }

    /// #1146: a block-less decimal dimension (`DIMLUNIT` 2 or 6) must show the same text through
    /// `query`/`inspect` (`resolve_dimension_text`) as the renderer draws when it explodes the
    /// entity, honoring DIMRND, DIMDEC, DIMZIN and DIMDSEP instead of a fixed 4-decimal trim.
    #[test]
    fn blockless_decimal_dimension_text_matches_render_issue_1146() {
        use acadrust::tables::DimStyle;

        // (style setup, measured length, text override, expected shown text)
        type Setup = fn(&mut DimStyle);
        let cases: &[(&str, Setup, f64, &str, &str)] = &[
            ("RND5", |s: &mut DimStyle| { s.dimrnd = 5.0; s.dimdec = 0; }, 123.0, "", "125"),
            ("DEC0", |s: &mut DimStyle| { s.dimdec = 0; }, 12.6, "", "13"),
            ("DEC2", |s: &mut DimStyle| { s.dimdec = 2; }, 12.3456789, "", "12.35"),
            ("DEC3_Z0", |s: &mut DimStyle| { s.dimdec = 3; s.dimzin = 0; }, 100.0, "", "100.000"),
            ("DEC4_Z8", |s: &mut DimStyle| { s.dimdec = 4; s.dimzin = 8; }, 12.5, "", "12.5"),
            ("DEC2_Z4", |s: &mut DimStyle| { s.dimdec = 2; s.dimzin = 4; }, 0.5, "", ".50"),
            ("COMMA", |s: &mut DimStyle| { s.dimdec = 2; s.dimdsep = 44; }, 12.3456789, "", "12,35"),
            ("U6", |s: &mut DimStyle| { s.dimlunit = 6; s.dimdec = 1; }, 7.26, "", "7.3"),
            ("POST", |s: &mut DimStyle| { s.dimdec = 2; s.dimpost = "<> mm".to_string(); }, 12.3456789, "", "12.35 mm"),
            ("WRAP", |s: &mut DimStyle| { s.dimdec = 2; }, 12.3456789, "A<>B", "A12.35B"),
        ];
        for &(name, setup, len, text_override, expected) in cases {
            let mut doc = CadDocument::new();
            let mut style = DimStyle::new(name);
            setup(&mut style);
            doc.dim_styles.add(style).unwrap();
            let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(len, 0.0, 0.0));
            dim.definition_point = Vector3::new(len, 10.0, 0.0);
            dim.base.style_name = name.to_string();
            dim.base.text = text_override.to_string();
            let dim = Dimension::Linear(dim);

            let query = crate::resolve_dimension_text(&doc, &dim, 1.0);
            assert_eq!(query, expected, "{name}: query text");

            let dim_ent = EntityType::Dimension(Box::new(dim));
            let rendered = explode_blockless_dimension(&doc, &dim_ent)
                .iter()
                .find_map(|p| match p {
                    EntityType::MText(m) => Some(m.value.clone()),
                    EntityType::Text(t) => Some(t.value.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name}: exploded dimension must contain text"));
            let rendered = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None)
                .strip_mtext(&rendered, "")
                .trim()
                .to_string();
            assert_eq!(query, rendered, "{name}: query must match the rendered text");
        }

        // Negative cases: an explicit override is shown verbatim, and an empty measurement
        // never invents a number from the style.
        let mut doc = CadDocument::new();
        let mut style = DimStyle::new("DEC3_Z0");
        style.dimdec = 3;
        style.dimzin = 0;
        doc.dim_styles.add(style).unwrap();
        let mut over = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100.0, 0.0, 0.0));
        over.base.style_name = "DEC3_Z0".to_string();
        over.base.text = "SEE PLAN".to_string();
        assert_eq!(crate::resolve_dimension_text(&doc, &Dimension::Linear(over), 1.0), "SEE PLAN");
        let mut empty = DimensionLinear::default();
        empty.base.style_name = "DEC3_Z0".to_string();
        empty.base.actual_measurement = -1.0;
        empty.base.text = "A<>B".to_string();
        assert_eq!(crate::resolve_dimension_text(&doc, &Dimension::Linear(empty), 1.0), "AB");
    }

    #[test]
    fn test_explode_blockless_angular_3pt_reflex_label_1216() {
        use acadrust::entities::DimensionAngular3Pt;
        use acadrust::tables::DimStyle;
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        // acadrust stores the exploded label as MTEXT (`\A1;` alignment prefix, `\U+00B0` degree
        // sign, `\X` → `\P`), so compare what the renderer and query show: decode it with the same
        // `DocDecodeCtx::strip_mtext` the #1146 parity test uses instead of pinning one encoding.
        let mtext_of = |doc: &CadDocument, dim: DimensionAngular3Pt| -> Option<String> {
            let ent = EntityType::Dimension(Box::new(Dimension::Angular3Pt(dim)));
            let raw = explode_blockless_dimension(doc, &ent)
                .into_iter()
                .find_map(|p| match p {
                    EntityType::MText(m) => Some(m.value),
                    EntityType::Text(t) => Some(t.value),
                    _ => None,
                })?;
            Some(
                crate::decode_ctx::DocDecodeCtx::from_doc(doc, None)
                    .strip_mtext(&raw, "")
                    .trim()
                    .to_string(),
            )
        };
        let make_reflex = || {
            let mut d = DimensionAngular3Pt::new(
                Vector3::ZERO,
                Vector3::new(0.0, 10.0, 0.0),
                Vector3::new(10.0, 0.0, 0.0),
            );
            d.definition_point = Vector3::new(-5.0, -5.0, 0.0);
            d
        };

        let mut doc = CadDocument::new();
        for (override_text, expected) in [
            ("", Some("270\u{00B0}")),
            ("<>", Some("270\u{00B0}")),
            ("<>\\Xref", Some("270\u{00B0}\nref")),
            ("TYP", Some("TYP")),
            (" ", None),
        ] {
            let mut d = make_reflex();
            d.base.text = override_text.to_string();
            assert_eq!(
                mtext_of(&doc, d).as_deref(),
                expected,
                "override={override_text:?}"
            );
        }

        // Mirrored OCS falls back to explode_dimension_with_style and must still report 270°.
        let mut mirrored = make_reflex();
        mirrored.base.normal = Vector3::new(0.0, 0.0, -1.0);
        assert_eq!(mtext_of(&doc, mirrored).as_deref(), Some("270\u{00B0}"));

        // Minor sector remains 90°.
        let mut minor = make_reflex();
        minor.definition_point = Vector3::new(5.0, 5.0, 0.0);
        assert_eq!(mtext_of(&doc, minor).as_deref(), Some("90\u{00B0}"));

        // Query (`effective_dim`, whose block-less text path #1146 reworked) must measure the same
        // sector the renderer labels, and an angular value never takes DIMLFAC.
        let mut lfac = DimStyle::new("LFAC2");
        lfac.dimlfac = 2.0;
        doc.dim_styles.add(lfac).unwrap();
        for (style_name, arc, expected) in [
            ("Standard", Vector3::new(-5.0, -5.0, 0.0), 270.0),
            ("Standard", Vector3::new(5.0, 5.0, 0.0), 90.0),
            ("LFAC2", Vector3::new(-5.0, -5.0, 0.0), 270.0),
        ] {
            let mut d = make_reflex();
            d.definition_point = arc;
            d.base.style_name = style_name.to_string();
            let eff = crate::effective_dim(&doc, &Dimension::Angular3Pt(d.clone()), 1.0);
            assert!(
                (eff.shown_numeric - expected).abs() < 1e-9,
                "{style_name} {arc:?}: {}",
                eff.shown_numeric
            );
            assert_eq!(eff.dimlfac_eff, 1.0, "{style_name}: angular must ignore DIMLFAC");
            assert_eq!(eff.shown_text, crate::format_dimension_number(expected));
            assert_eq!(
                mtext_of(&doc, d).as_deref(),
                Some(format!("{expected}\u{00B0}").as_str())
            );
        }

        // Missing style falls back to 4 decimal places without a degree sign, matching acadrust.
        let mut no_style = make_reflex();
        no_style.base.style_name = "MISSING_STYLE".to_string();
        assert_eq!(mtext_of(&doc, no_style).as_deref(), Some("270.0000"));

        // Custom style honors DIMADEC / DIMAZIN / DIMDSEP on a fractional reflex angle (270.5°).
        let mut custom = DimStyle::new("ANG_CUSTOM");
        custom.dimadec = 2;
        custom.dimazin = 0;
        custom.dimdsep = 44;
        doc.dim_styles.add(custom).unwrap();
        let (s, c) = 89.5_f64.to_radians().sin_cos();
        let mut frac = DimensionAngular3Pt::new(
            Vector3::ZERO,
            Vector3::new(10.0 * c, 10.0 * s, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
        );
        frac.definition_point = Vector3::new(-5.0, -5.0, 0.0);
        frac.base.style_name = "ANG_CUSTOM".to_string();
        assert_eq!(mtext_of(&doc, frac).as_deref(), Some("270,50\u{00B0}"));

        // Per-entity DSTYLE overrides (DIMADEC=179, DIMAZIN=79) apply before formatting.
        let mut dstyle = make_reflex();
        let mut rec = ExtendedDataRecord::new("ACAD");
        rec.values = vec![
            XDataValue::String("DSTYLE".to_string()),
            XDataValue::ControlString("{".to_string()),
            XDataValue::Integer16(179),
            XDataValue::Integer16(1),
            XDataValue::Integer16(79),
            XDataValue::Integer16(0),
            XDataValue::ControlString("}".to_string()),
        ];
        dstyle.base.common.extended_data.add_record(rec);
        assert_eq!(mtext_of(&doc, dstyle).as_deref(), Some("270.0\u{00B0}"));
    }

    /// `3DFACE` visible-edge extraction has three consumers that share corner order and
    /// visibility flags but deliberately keep different zero-length / validity rules:
    /// - kernel stroke edges: projected 2D length, corners bounded by `MAX_SAFE_COORD`;
    /// - mesh wireframe: projected endpoints quantized for deduplication, Z ignored in plan;
    /// - exploded projection: 3D length, so Z-only edges survive as zero-length 2D segments.
    #[test]
    fn face3d_visible_edge_consumers_keep_their_own_length_rules() {
        use crate::fidelity_ext::collect_mesh_wireframe_edges;
        use crate::transform::Mat4;
        use acadrust::entities::{Face3D, InvisibleEdgeFlags};
        use cad_kernel::entity_geom::solid_mask::extract_face3d_edges;

        let v = Vector3::new;
        let quad = |p1, p2| [v(0.0, 0.0, 0.0), p1, p2, v(0.0, 8.0, 5.0)];
        // (corners, edges kept by: kernel stroke, mesh wireframe, exploded projection)
        let cases = [
            (quad(v(10.0, 0.0, 0.0), v(10.0, 9.0, 0.0)), 0b1111, 0b1111, 0b1111),
            // Edge 1 is Z-only.
            (quad(v(10.0, 0.0, 0.0), v(10.0, 0.0, 5.0)), 0b1101, 0b1101, 0b1111),
            // Edge 0 is far shorter than any drawable length but not exactly zero.
            (quad(v(5e-11, 0.0, 0.0), v(10.0, 9.0, 0.0)), 0b1111, 0b1110, 0b1110),
            // Edges 1 and 2 touch a corner beyond `MAX_SAFE_COORD`.
            (quad(v(10.0, 0.0, 0.0), v(2e15, 9.0, 0.0)), 0b1001, 0b1111, 0b1111),
            // Edges 1 and 2 touch a corner with an undefined Z.
            (quad(v(10.0, 0.0, 0.0), v(10.0, 9.0, f64::NAN)), 0b1001, 0b1111, 0b1001),
        ];
        let cam = OrthoCamera3D::top_down();
        for (corners, stroke, wireframe, exploded) in cases {
            for hidden in 0u8..16 {
                let mut face = Face3D::new(corners[0], corners[1], corners[2], corners[3]);
                face.invisible_edges = InvisibleEdgeFlags::from_bits(hidden);
                let expected = |kept: u8| -> Vec<([f64; 2], [f64; 2])> {
                    let xy = |i: usize| [corners[i % 4].x, corners[i % 4].y];
                    (0..4)
                        .filter(|i| kept & !hidden & (1 << i) != 0)
                        .map(|i| (xy(i), xy(i + 1)))
                        .collect()
                };
                let what = format!("corners {corners:?}, hidden {hidden:#06b}");
                let got = extract_face3d_edges(&face, &Mat4::IDENTITY);
                assert_eq!(got, expected(stroke), "stroke: {what}");

                let ent = EntityType::Face3D(face);
                let got: Vec<_> = collect_mesh_wireframe_edges(&ent)
                    .into_iter()
                    .map(|((ax, ay), (bx, by))| ([ax, ay], [bx, by]))
                    .collect();
                assert_eq!(got, expected(wireframe), "wireframe: {what}");

                let got: Vec<_> = project_exploded_entity_2d(&ent, &cam)
                    .into_iter()
                    .map(|(pts, closed)| {
                        assert!(!closed && pts.len() == 2, "exploded: {what}");
                        (pts[0], pts[1])
                    })
                    .collect();
                assert_eq!(got, expected(exploded), "exploded: {what}");
            }
        }
    }
}
