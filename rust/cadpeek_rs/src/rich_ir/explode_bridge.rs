//! Block-less `Dimension` synthesis, 3D ACIS / `MLine` wireframe `explode()` bridge,
//! and 3D-to-2D orthographic camera projection (`OrthoCamera3D`) for non-top-view viewports.

use acadrust::entities::{
    EntityCommon, Polyline3D, Spline, SurfaceKind, Viewport, Wire,
};
use acadrust::types::{Handle, Matrix4, Transform, Vector3};
use acadrust::{CadDocument, EntityType};
use std::f64::consts::{PI, TAU};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Maximum primitives returned by `explode_blockless_dimension`.
pub const MAX_DIM_EXPLODE_ENTITIES: usize = 512;

/// Maximum wireframe/boundary primitives returned by `explode_acis_or_mline` for DoS safety.
pub const MAX_EXPLODE_PRIMITIVES: usize = 10_000;

/// 3D-to-2D orthographic projection camera for non-top-view 3D viewports.
#[derive(Debug, Clone, Copy)]
pub struct OrthoCamera3D {
    pub right: [f64; 3],
    pub up: [f64; 3],
    pub view_dir: [f64; 3],
    pub is_top_down: bool,
}

impl OrthoCamera3D {
    /// Linear rows of the composed block transform. Translation is added after projection.
    pub(crate) fn from_linear_transform(world: &crate::transform::Mat4) -> Self {
        let m = &world.0;
        Self {
            right: [m[0], m[1], m[2]],
            up: [m[4], m[5], m[6]],
            view_dir: [m[8], m[9], m[10]],
            is_top_down: false,
        }
    }
    /// Canonical XY top-down camera (`+Z` view direction).
    pub fn top_down() -> Self {
        Self {
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            view_dir: [0.0, 0.0, 1.0],
            is_top_down: true,
        }
    }

    /// Build an orthographic camera from a PaperSpace `Viewport`'s `view_direction`
    /// using the canonical `cad_kernel::transform::Mat4::from_ocs_arbitrary_axis` DCS basis.
    ///
    /// Note: `vp.twist_angle` is applied in the 2D paper-space transform matrix, so it is
    /// intentionally not baked into `right`/`up` here to avoid double rotation.
    pub fn from_viewport(vp: &Viewport) -> Self {
        let dir = vp.view_direction;
        if !dir.x.is_finite() || !dir.y.is_finite() || !dir.z.is_finite() {
            return Self::top_down();
        }
        let len_sq = dir.length_squared();
        if !len_sq.is_finite() || len_sq <= 1e-18 {
            return Self::top_down();
        }
        let d = cad_kernel::normalize_ocs_normal(dir);
        if d.x.abs() < 1e-6 && d.y.abs() < 1e-6 && d.z > 0.999_999 {
            return Self::top_down();
        }

        let basis = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(d);
        Self {
            right: [basis.0[0], basis.0[4], basis.0[8]],
            up: [basis.0[1], basis.0[5], basis.0[9]],
            view_dir: [d.x, d.y, d.z],
            is_top_down: false,
        }
    }

    /// Orthographically project a 3D world point `(x, y, z)` onto the 2D view plane.
    #[inline]
    pub fn project(&self, x: f64, y: f64, z: f64) -> (f64, f64) {
        if self.is_top_down {
            return (x, y);
        }
        (
            x * self.right[0] + y * self.right[1] + z * self.right[2],
            x * self.up[0] + y * self.up[1] + z * self.up[2],
        )
    }
}

/// Returns true if `dim_ent` is a `Dimension` whose anonymous `*D` block name is empty
/// or absent from `doc.block_records`.
///
/// Explicitly empty block records (authored by AutoCAD for hidden parametric constraint
/// dimensions) are treated as present so hidden constraint formulas are not forced visible.
pub fn is_blockless_dimension(doc: &CadDocument, dim_ent: &EntityType) -> bool {
    let EntityType::Dimension(dim) = dim_ent else {
        return false;
    };
    // AutoCAD internal parametric/dynamic constraint dimensions live on hidden
    // `*LayerNameForDynamicConstraint` / `*ADSK_CONSTRAINTS` layers without a `*D` block
    // and must NOT be force-exploded onto the printed drawing.
    let layer_low = dim.base().common.layer.trim().to_ascii_lowercase();
    if layer_low.starts_with("*layernamefordynamicconstraint")
        || layer_low.starts_with("*adsk_constraints")
    {
        return false;
    }
    let bname = dim.base().block_name.trim();
    if bname.is_empty() {
        return true;
    }
    doc.block_records.get(bname).is_none()
}

/// Synthesize primitive geometry (`Line`, `Solid`, `Arc`, `Text`, `MText`, etc.) for a block-less
/// `Dimension` via `CadDocument::explode_entity()` using a lightweight scratch `CadDocument` seeded
/// with the matching `DimStyle` (preserves both named `DimStyle` AND per-entity `ACAD`/`DSTYLE`
/// XData overrides via `acadrust #1177` without mutating the shared cached `&CadDocument`),
/// capped at `MAX_DIM_EXPLODE_ENTITIES` (512).
pub fn explode_blockless_dimension(
    doc: &CadDocument,
    dim_ent: &EntityType,
) -> Vec<EntityType> {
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
        mini.explode_entity(dim_ent)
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

// acadrust's face expansion visits shared edges twice and connects start vertices
// even when the coedge is reversed. Reject the entire path on unsupported trims.
fn solid_edges(sat: &acadrust::SatDocument) -> Option<(Vec<EntityType>, Vec<usize>)> {
    use acadrust::entities::acis::{
        SatCoedge, SatEdge, SatEllipseCurve, SatIntCurve, SatPoint, SatStraightCurve, SatVertex, Sense,
    };
    use acadrust::entities::{Ellipse, Line};
    if sat.bodies().len() != 1 {
        return None;
    }
    let point = |ptr| {
        let vertex = SatVertex::from_record(sat.resolve(ptr)?)?;
        let (x, y, z) = SatPoint::from_record(sat.resolve(vertex.point())?)?.position();
        (x.is_finite() && y.is_finite() && z.is_finite()).then(|| Vector3::new(x, y, z))
    };
    let mut lines = Vec::new();
    let mut records = Vec::new();
    for record in &sat.records {
        let Some(edge) = SatEdge::from_record(record) else { continue };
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
        let curve = sat.resolve(edge.curve())?;
        let start = point(edge.start_vertex())?;
        let end = point(edge.end_vertex())?;
        if SatStraightCurve::from_record(curve).is_some() {
            lines.push(EntityType::Line(Line::from_points(start, end)));
            continue;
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
            if ![cx, cy, cz, axis.length(), normal.length(), el.ratio()].iter().all(|n| n.is_finite())
                || axis.length() == 0.0 || normal.length() == 0.0 || el.ratio() <= 0.0
                || hi - lo > TAU + 1e-9
            {
                return None;
            }
            let mut ellipse = Ellipse::from_center_axes(Vector3::new(cx, cy, cz), axis, el.ratio());
            ellipse.normal = normal.normalize();
            let (a, b) = if edge.sense() == Sense::Reversed { (-hi, -lo) } else { (lo, hi) };
            if edge.start_vertex() == edge.end_vertex() {
                if (hi - lo - TAU).abs() > 1e-9 {
                    return None;
                }
            } else {
                ellipse.start_parameter = a;
                ellipse.end_parameter = b;
            }
            lines.push(EntityType::Ellipse(ellipse));
        } else {
            let spline = SatIntCurve::from_record(curve)?;
            let (degree, knots, ctrl) = spline.bspline_in(sat)?;
            let (a, b) = if (edge.sense() == Sense::Reversed) != (spline.sense() == Sense::Reversed) {
                (-hi, -lo)
            } else {
                (lo, hi)
            };
            if degree == 0 || ctrl.len() <= degree || knots.len() != ctrl.len() + degree + 1
                || (knots[degree] - a).abs() > 1e-9 || (knots[ctrl.len()] - b).abs() > 1e-9
                || !knots.iter().all(|k| k.is_finite()) || !knots.is_sorted()
                || ctrl.iter().any(|p| p[3] <= 0.0 || !p.iter().all(|v| v.is_finite()))
            {
                return None;
            }
            let mut sp = Spline::from_control_points(degree as i32, ctrl.iter().map(|p| {
                Vector3::new(p[0], p[1], p[2]) / p[3]
            }).collect());
            sp.knots = knots;
            sp.weights = ctrl.iter().map(|p| p[3]).collect();
            sp.flags.rational = sp.weights.iter().any(|&w| w != 1.0);
            lines.push(EntityType::Spline(sp));
        }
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

/// Extract 2D/3D wireframe/boundary primitives from ACIS 3D entities (`Solid3D`, `Region`,
/// `Surface`, `Body`) or `MLine` via `acadrust`, wrapped in `std::panic::catch_unwind` and
/// capped at `MAX_EXPLODE_PRIMITIVES = 10_000` for DoS safety.
pub fn explode_acis_or_mline(ent: &EntityType) -> Vec<EntityType> {
    explode_acis_or_mline_with_doc(None, ent)
}

/// Document-aware variant that calls `CadDocument::explode_entity()` for `MLine` (preserving
/// `MLineStyle` element offsets, per-element colors, fill solids, and square/round end caps).
pub fn explode_acis_or_mline_with_doc(
    doc: Option<&CadDocument>,
    ent: &EntityType,
) -> Vec<EntityType> {
    expand_checked(doc, ent).0
}

fn expand_checked(doc: Option<&CadDocument>, ent: &EntityType) -> (Vec<EntityType>, bool, Vec<usize>) {
    if !matches!(
        ent,
        EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::MLine(_)
    ) {
        return (Vec::new(), false, Vec::new());
    }

    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut complete = true;
        let mut out: Vec<EntityType> = Vec::new();
        let sat = parse_entity_acis(ent);
        let acis_xf = sat.as_ref().and_then(acis_placement_transform);
        // For `MLine`, seed a lightweight scratch `CadDocument` with the referenced `MLineStyle`
        // so `CadDocument::explode_entity()` preserves element offsets, colors, fills, and caps
        // without mutating the shared `&CadDocument`.
        let mut records = Vec::new();
        let mut top = match (doc, ent) {
            (_, EntityType::Solid3D(_)) => sat
                .as_ref()
                .and_then(solid_edges)
                .map(|(edges, ids)| { records = ids; edges })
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
            _ => ent.explode(),
        };
        if top.is_empty() {
            if let Some(sat_doc) = sat {
                let sat_text = acadrust::SatWriter::write(&sat_doc);
                if !sat_text.is_empty() {
                    let bridged: Option<EntityType> = match ent {
                        EntityType::Solid3D(s) if s.acis_data.is_binary => {
                            let mut c = s.clone();
                            c.acis_data = acadrust::entities::AcisData::from_sat(&sat_text);
                            Some(EntityType::Solid3D(c))
                        }
                        EntityType::Region(r) if r.acis_data.is_binary => {
                            let mut c = r.clone();
                            c.acis_data = acadrust::entities::AcisData::from_sat(&sat_text);
                            Some(EntityType::Region(c))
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
                    if let Some(b_ent) = bridged {
                        top = b_ent.explode();
                    }
                }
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
        }

        // Stage 3: Fallback to upstream `acadrust::render::compile` (6,400-line curved B-rep
        // tessellator supporting NURBS/spheres/cylinders/cones/tori) when `explode()` yields no
        // wireframe edges on an ACIS 3D entity.
        if out.is_empty()
            && matches!(
                ent,
                EntityType::Solid3D(_)
                    | EntityType::Region(_)
                    | EntityType::Surface(_)
                    | EntityType::Body(_)
            )
        {
            let mut single = CadDocument::new();
            let mut cloned = ent.clone();
            cloned.common_mut().handle = Handle::NULL;
            if single.add_entity(cloned).is_ok() {
                let mut opts = acadrust::render::CompileOptions::default();
                opts.solid_style = acadrust::render::SolidStyle::Wireframe;
                opts.linetypes = Some(false);
                opts.max_vertices = Some(MAX_EXPLODE_PRIMITIVES * 4);
                let scene = acadrust::render::compile(&single, &opts);
                complete = scene.skipped.is_empty() && scene.fallbacks.is_empty();
                let common = ent.common();
                for stroke in scene.strokes {
                    if out.len() >= MAX_EXPLODE_PRIMITIVES {
                        break;
                    }
                    // Only accept genuine ACIS B-rep tessellation strokes, never extents fallback boxes.
                    if stroke.path != acadrust::render::DrawPath::Dedicated {
                        continue;
                    }
                    if stroke.points.len() >= 2 {
                        let mut pts = stroke.points;
                        if stroke.closed && pts.len() >= 3 {
                            if let Some(&first) = pts.first() {
                                pts.push(first);
                            }
                        }
                        let mut pl = Polyline3D::from_points(pts);
                        pl.common = common.clone();
                        pl.common.handle = Handle::NULL;
                        out.push(EntityType::Polyline3D(pl));
                    }
                }
            }
        }

        // Fallback to cached DWG/DXF display wires or silhouette wires when ACIS SAT/SAB
        // data is absent or yields no primitives.
        if out.is_empty() {
            match ent {
                EntityType::Solid3D(s) => {
                    push_wires_capped(&s.wires, &s.common, &mut out);
                    if out.is_empty() {
                        for sil in &s.silhouettes {
                            push_wires_capped(&sil.wires, &s.common, &mut out);
                        }
                    }
                }
                EntityType::Body(b) => {
                    push_wires_capped(&b.wires, &b.common, &mut out);
                    if out.is_empty() {
                        for sil in &b.silhouettes {
                            push_wires_capped(&sil.wires, &b.common, &mut out);
                        }
                    }
                }
                EntityType::Surface(s) => {
                    push_wires_capped(&s.wires, &s.common, &mut out);
                    if out.is_empty() {
                        for sil in &s.silhouettes {
                            push_wires_capped(&sil.wires, &s.common, &mut out);
                        }
                    }
                }
                EntityType::Region(r) => {
                    push_wires_capped(&r.wires, &r.common, &mut out);
                }
                _ => {}
            }
        }

        complete &= !out.is_empty() && out.len() < MAX_EXPLODE_PRIMITIVES;
        out.truncate(MAX_EXPLODE_PRIMITIVES);
        debug_assert!(records.is_empty() || records.len() == out.len());
        (out, complete, records)
    }));

    res.unwrap_or_default()
}

mod surface_cache;
pub(crate) use surface_cache::SurfaceCache;

/// Compile a `PDF`/`DWF`/`DGN` `Underlay` entity through `acadrust::render::compile` (with
/// host/underlay resource directory discovery) into 2D world strokes `(points, closed)` and
/// filled contours. Falls back to the underlay's `world_clip_boundary()` if external PDF bytes
/// are unavailable on disk so valid underlays are never silently dropped as unsupported.
pub fn compile_underlay_primitives(
    doc: &CadDocument,
    underlay: &acadrust::entities::Underlay,
    host_dir: Option<&std::path::Path>,
) -> (Vec<(Vec<[f64; 2]>, bool)>, Vec<Vec<Vec<[f64; 2]>>>) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut strokes_out: Vec<(Vec<[f64; 2]>, bool)> = Vec::new();
        let mut fills_out: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();

        let mut single = CadDocument::new();
        if let Some(def_obj) = doc.objects.get(&underlay.definition_handle) {
            single
                .objects
                .insert(underlay.definition_handle, def_obj.clone());
        }
        let mut cloned = underlay.clone();
        cloned.common.handle = Handle::NULL;
        if single.add_entity(EntityType::Underlay(cloned)).is_ok() {
            let mut opts = acadrust::render::CompileOptions::default();
            opts.max_vertices = Some(MAX_EXPLODE_PRIMITIVES * 4);
            if let Some(dir) = host_dir {
                opts.resource_dirs.push(dir.to_path_buf());
                for sub in ["underlays", "pdf", "assets", "xrefs"] {
                    let candidate = dir.join(sub);
                    if candidate.is_dir() {
                        opts.resource_dirs.push(candidate);
                    }
                }
            }
            let scene = acadrust::render::compile(&single, &opts);
            for stroke in scene.strokes {
                if strokes_out.len() >= MAX_EXPLODE_PRIMITIVES {
                    break;
                }
                if stroke.points.len() >= 2 {
                    let pts: Vec<[f64; 2]> = stroke
                        .points
                        .into_iter()
                        .filter(|p| p.x.is_finite() && p.y.is_finite())
                        .map(|p| [p.x, p.y])
                        .collect();
                    if pts.len() >= 2 {
                        strokes_out.push((pts, stroke.closed));
                    }
                }
            }
            for fill in scene.fills {
                if fills_out.len() >= MAX_EXPLODE_PRIMITIVES {
                    break;
                }
                let mut contours = Vec::new();
                for tri in fill.triangles.chunks_exact(3) {
                    let ring = vec![
                        [tri[0].x, tri[0].y],
                        [tri[1].x, tri[1].y],
                        [tri[2].x, tri[2].y],
                    ];
                    if ring.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
                        contours.push(ring);
                    }
                }
                if !contours.is_empty() {
                    fills_out.push(contours);
                }
            }
        }

        if strokes_out.is_empty() && fills_out.is_empty() {
            let boundary: Vec<[f64; 2]> = underlay
                .world_clip_boundary()
                .into_iter()
                .filter(|p| p.x.is_finite() && p.y.is_finite())
                .map(|p| [p.x, p.y])
                .collect();
            if boundary.len() >= 3 {
                strokes_out.push((boundary, true));
            }
        }
        (strokes_out, fills_out)
    }));
    res.unwrap_or_default()
}

#[inline]
fn project_vec3(cam: &OrthoCamera3D, v: Vector3) -> Option<[f64; 2]> {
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
        verts, closed, elevation, normal, crate::curves::display_arc_steps,
        |p| project_vec3(cam, p),
    );
    if pts.len() >= 2 { vec![(pts, closed)] } else { Vec::new() }
}

/// Project a 3D wireframe entity (`Line`, `Arc`, `Circle`, `Ellipse`, `Spline`, `Polyline`, `Polyline3D`)
/// through `cam` into 2D polylines (`Vec<(Vec<[f64; 2]>, bool)>` where `bool = closed`).
pub fn project_exploded_entity_2d(
    ent: &EntityType,
    cam: &OrthoCamera3D,
) -> Vec<(Vec<[f64; 2]>, bool)> {
    match ent {
        EntityType::Line(ln) => {
            match (project_vec3(cam, ln.start), project_vec3(cam, ln.end)) {
                (Some(p0), Some(p1)) => vec![(vec![p0, p1], false)],
                _ => Vec::new(),
            }
        }
        EntityType::Arc(ar) => {
            if !ar.radius.is_finite() || ar.radius <= 1e-12 {
                return Vec::new();
            }
            let Some(sweep) = cad_kernel::transform::positive_sweep(ar.start_angle, ar.end_angle) else {
                return Vec::new();
            };
            let closed = sweep >= std::f64::consts::TAU;
            let ocs_m = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(ar.normal);
            let steps = ((sweep / (PI / 24.0)).ceil() as usize).clamp(if closed { 12 } else { 8 }, 72);
            let end_step = if closed { steps } else { steps + 1 };
            let pts: Vec<[f64; 2]> = (0..end_step)
                .filter_map(|i| {
                    let ang = ar.start_angle + sweep * (i as f64) / (steps as f64);
                    let local = acadrust::types::Vector3::new(
                        ar.center.x + ar.radius * ang.cos(),
                        ar.center.y + ar.radius * ang.sin(),
                        ar.center.z,
                    );
                    project_vec3(cam, ocs_m.transform_point(local))
                })
                .collect();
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
            let ocs_m = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(ci.normal);
            let steps = 48usize;
            let pts: Vec<[f64; 2]> = (0..steps)
                .filter_map(|i| {
                    let ang = TAU * (i as f64) / (steps as f64);
                    let local = acadrust::types::Vector3::new(
                        ci.center.x + ci.radius * ang.cos(),
                        ci.center.y + ci.radius * ang.sin(),
                        ci.center.z,
                    );
                    project_vec3(cam, ocs_m.transform_point(local))
                })
                .collect();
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
            let major_dir = el.major_axis.normalize();
            let normal = if el.normal.length_squared() > 1e-20 {
                el.normal.normalize()
            } else {
                Vector3::UNIT_Z
            };
            let minor_dir = normal.cross(&major_dir).normalize();
            let is_full = el.is_full();
            let mut sweep = if is_full {
                TAU
            } else {
                el.end_parameter - el.start_parameter
            };
            if !is_full && sweep <= 1e-9 {
                sweep += TAU;
            }
            if !sweep.is_finite() {
                return Vec::new();
            }
            let steps = if is_full {
                48usize
            } else {
                ((sweep.abs() / (PI / 24.0)).ceil() as usize).clamp(12, 64)
            };
            let limit = if is_full { steps } else { steps + 1 };
            let pts: Vec<[f64; 2]> = (0..limit)
                .filter_map(|i| {
                    let t = el.start_parameter + sweep * (i as f64) / (steps as f64);
                    let pt3 = el.center + major_dir * (a * t.cos()) + minor_dir * (b * t.sin());
                    project_vec3(cam, pt3)
                })
                .collect();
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
        EntityType::LwPolyline(lp) => {
            project_ocs_bulge_poly(
                lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                lp.is_closed, lp.elevation, lp.normal, cam)
        }
        EntityType::Polyline2D(pl) => {
            project_ocs_bulge_poly(
                pl.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                pl.flags.is_closed(), pl.elevation, pl.normal, cam)
        }
        EntityType::Face3D(face) => {
            let corners = [
                face.first_corner,
                face.second_corner,
                face.third_corner,
                face.fourth_corner,
            ];
            let invisible = [
                face.invisible_edges.is_first_invisible(),
                face.invisible_edges.is_second_invisible(),
                face.invisible_edges.is_third_invisible(),
                face.invisible_edges.is_fourth_invisible(),
            ];
            let mut out = Vec::new();
            for i in 0..4 {
                if !invisible[i] && (corners[i] - corners[(i + 1) % 4]).length() >= 1e-10 {
                    if let (Some(p0), Some(p1)) = (
                        project_vec3(cam, corners[i]),
                        project_vec3(cam, corners[(i + 1) % 4]),
                    ) {
                        out.push((vec![p0, p1], false));
                    }
                }
            }
            out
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

#[derive(Debug, Clone, serde::Serialize)]
pub struct GlbExportOutcome {
    pub ok: bool,
    pub out_path: String,
    pub size_kb: f64,
    pub source_unit: String,
    pub insunits: i16,
    pub triangle_count: usize,
    pub vertex_count: usize,
    pub materials_count: usize,
    pub degenerate_triangles: usize,
    pub skipped_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox_mm: Option<([f64; 3], [f64; 3])>,
}

/// Export all 3D solids, meshes, and compiled geometry in `doc` to a binary glTF 2.0 (`.glb`)
/// buffer + `ExportReport` using upstream `acadrust::io::export::gltf::export_document` (`features = ["export"]`).
///
/// Uses an explicit `chord_tolerance` (default `0.05` drawing units) instead of `None` so curved
/// ACIS faces export smoothly (upstream warns `None` is GPU-coarse).
pub fn export_document_glb(
    doc: &CadDocument,
    chord_tolerance: Option<f64>,
    close_gaps: Option<f64>,
) -> acadrust::io::export::gltf::GlbExport {
    let mut opts = acadrust::io::export::gltf::GlbOptions::default();
    opts.chord_tolerance = Some(chord_tolerance.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.05));
    opts.close_gaps = close_gaps.filter(|v| v.is_finite() && *v > 0.0);
    acadrust::io::export::gltf::export_document(doc, &opts)
}

/// Load a CAD file (via cache) and export its 3D geometry to a binary `.glb` file.
pub fn export_document_glb_file(
    path_str: &str,
    out_path_str: &str,
    chord_tolerance: Option<f64>,
    close_gaps: Option<f64>,
) -> Result<GlbExportOutcome, String> {
    let cached = crate::load_cad_doc_cached(path_str)?;
    let exported = export_document_glb(&cached.doc, chord_tolerance, close_gaps);
    if exported.glb.is_empty() {
        return Err("EmptyGlbExport: drawing contains no exportable 3D/filled geometry".to_string());
    }
    let out_p = std::path::Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    std::fs::write(out_p, &exported.glb).map_err(|e| format!("Failed writing GLB: {e}"))?;
    let size_kb = (exported.glb.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    Ok(GlbExportOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        size_kb,
        source_unit: exported.report.source_unit,
        insunits: exported.report.insunits,
        triangle_count: exported.report.triangle_count,
        vertex_count: exported.report.vertex_count,
        materials_count: exported.report.materials.len(),
        degenerate_triangles: exported.report.degenerate_triangles,
        skipped_count: exported.report.skipped.len(),
        bbox_mm: exported.report.bbox_mm,
    })
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DwgPreviewOutcome {
    pub ok: bool,
    pub out_path: String,
    pub format: String,
    pub size_kb: f64,
}

/// Extract the embedded native DWG preview thumbnail (`doc.preview`) with zero rendering cost.
/// Prepends a 14-byte `BITMAPFILEHEADER` when `PreviewFormat::Bmp` is stored as a headerless DIB.
pub fn extract_dwg_preview_file(
    path_str: &str,
    out_path_str: &str,
) -> Result<DwgPreviewOutcome, String> {
    let cached = crate::load_cad_doc_cached(path_str)?;
    let Some(ref preview) = cached.doc.preview else {
        return Err("NoEmbeddedPreview: drawing does not contain an embedded DWG thumbnail".to_string());
    };
    if preview.data.is_empty() {
        return Err("NoEmbeddedPreview: embedded DWG thumbnail payload is empty".to_string());
    }
    let (fmt_name, bytes): (&str, Vec<u8>) = match preview.format {
        acadrust::PreviewFormat::Png => ("png", preview.data.clone()),
        acadrust::PreviewFormat::Wmf => ("wmf", preview.data.clone()),
        acadrust::PreviewFormat::Bmp => {
            if preview.data.starts_with(b"BM") {
                ("bmp", preview.data.clone())
            } else if preview.data.len() >= 40 {
                let hdr_sz = u32::from_le_bytes([
                    preview.data[0],
                    preview.data[1],
                    preview.data[2],
                    preview.data[3],
                ]) as usize;
                let bit_count = u16::from_le_bytes([preview.data[14], preview.data[15]]);
                let clr_used = u32::from_le_bytes([
                    preview.data[32],
                    preview.data[33],
                    preview.data[34],
                    preview.data[35],
                ]) as usize;
                let palette = if clr_used > 0 {
                    clr_used
                } else if bit_count <= 8 {
                    1usize << bit_count
                } else {
                    0
                };
                let pixel_off = 14usize
                    .saturating_add(hdr_sz)
                    .saturating_add(palette.saturating_mul(4));
                let total_sz = 14usize.saturating_add(preview.data.len());
                let mut bmp = Vec::with_capacity(total_sz);
                bmp.extend_from_slice(b"BM");
                bmp.extend_from_slice(&(total_sz as u32).to_le_bytes());
                bmp.extend_from_slice(&0u32.to_le_bytes());
                bmp.extend_from_slice(&(pixel_off as u32).to_le_bytes());
                bmp.extend_from_slice(&preview.data);
                ("bmp", bmp)
            } else {
                ("bmp", preview.data.clone())
            }
        }
    };
    let out_p = std::path::Path::new(out_path_str);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    std::fs::write(out_p, &bytes).map_err(|e| format!("Failed writing preview: {e}"))?;
    let size_kb = (bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    Ok(DwgPreviewOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        format: fmt_name.to_string(),
        size_kb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{
        acis::primitives::build_box, Dimension, DimensionLinear, Line, MLine, Solid3D,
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
        assert!(
            parts
                .iter()
                .any(|p| matches!(p, EntityType::MText(_) | EntityType::Text(_)))
        );

        // When block record exists and is non-empty, it is NOT blockless.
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

        // Unit basis vectors must be orthonormal
        let dot_ru = cam.right[0] * cam.up[0] + cam.right[1] * cam.up[1] + cam.right[2] * cam.up[2];
        let dot_rv =
            cam.right[0] * cam.view_dir[0] + cam.right[1] * cam.view_dir[1] + cam.right[2] * cam.view_dir[2];
        let dot_uv =
            cam.up[0] * cam.view_dir[0] + cam.up[1] * cam.view_dir[1] + cam.up[2] * cam.view_dir[2];
        assert!(dot_ru.abs() < 1e-12);
        assert!(dot_rv.abs() < 1e-12);
        assert!(dot_uv.abs() < 1e-12);

        // Isometric view looks along (1,1,1), so (1,1,1) projects to (0,0) and +Z points straight up.
        let (px, py) = cam.project(1.0, 1.0, 1.0);
        assert!(px.abs() < 1e-12 && py.abs() < 1e-12);
        let (zx, zy) = cam.project(0.0, 0.0, 1.0);
        assert!(zx.abs() < 1e-12);
        assert!((zy - (2.0f64 / 6.0f64.sqrt())).abs() < 1e-12);

        // Top-down camera fast path
        let top = OrthoCamera3D::top_down();
        assert!(top.is_top_down);
        assert_eq!(top.project(3.0, 4.0, 99.0), (3.0, 4.0));
    }

    #[test]
    fn damaged_solid_must_not_emit_a_partial_edge_set() {
        let mut sat = build_box([0.0, 0.0, 0.0], 3.0, 4.0, 5.0);
        let (edges, ids) = solid_edges(&sat).unwrap();
        assert_eq!(edges.len(), 12);
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 12);
        assert!(ids.iter().all(|&id| acadrust::entities::acis::SatEdge::from_record(&sat.records[id]).is_some()));
        let last = sat.edges().last().unwrap().coedge().index().unwrap();
        sat.record_mut(last).unwrap().tokens.clear();
        assert!(solid_edges(&sat).is_none());
    }

    #[test]
    fn test_explode_acis_or_mline_safe_and_wireframe_projection() {
        // Non-ACIS / non-MLine returns empty safely
        let line = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0));
        assert!(explode_acis_or_mline(&line).is_empty());

        // Malformed Solid3D with garbage SAT does not panic
        let bad_solid = EntityType::Solid3D(Solid3D::from_sat("NOT_VALID_ACIS_GARBAGE\n\0\x01"));
        let _ = explode_acis_or_mline(&bad_solid);

        // Valid ACIS box Solid3D explodes to wireframe lines & projects in isometric 3D
        let sat = build_box([0.0, 0.0, 0.0], 10.0, 10.0, 10.0);
        let solid = EntityType::Solid3D(Solid3D::from_sat(&sat.to_sat_string()));
        let exploded = explode_acis_or_mline(&solid);
        assert!(!exploded.is_empty());
        assert!(exploded.len() <= MAX_EXPLODE_PRIMITIVES);

        // Battle 2: Modern binary SAB ACIS Solid3D (R2013+/AC1027+/AC1032) ALSO explodes via SabReader -> SatWriter bridge!
        let sab_bytes = acadrust::SabWriter::write(&sat);
        let sab_solid = EntityType::Solid3D(Solid3D::from_sab(sab_bytes));
        assert!(sab_solid.explode().is_empty(), "upstream explode() alone misses binary SAB");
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

        // MLine also safely explodes
        let mline = EntityType::MLine(MLine::new());
        assert!(explode_acis_or_mline(&mline).is_empty());
    }

    #[test]
    fn test_stage3_acadrust_native_glb_3d_export() {
        let mut doc = CadDocument::new();
        let sat = build_box([0.0, 0.0, 0.0], 10.0, 20.0, 30.0);
        let solid = EntityType::Solid3D(Solid3D::from_sat(&sat.to_sat_string()));
        doc.add_entity(solid).unwrap();
        let exported = export_document_glb(&doc, Some(0.05), None);
        assert!(exported.glb.len() > 64, "GLB buffer should be non-trivial");
        assert_eq!(&exported.glb[0..4], b"glTF", "GLB magic header must be 'glTF'");
        assert!(exported.report.triangle_count >= 12, "box must have >= 12 triangles");
        assert_eq!(exported.report.chord_tolerance, Some(0.05));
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
}
