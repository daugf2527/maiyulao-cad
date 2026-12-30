//! On-demand inspection of native model and paper entities.
use super::{load_or_build_scene_with_rotate, spatial::Geometry, NormalizedScene, SceneEntity};
use curvo::prelude::{NurbsCurve3D, Split};
use nalgebra::{Point3, Point4};
use serde_json::{json, Value};
use std::path::Path;

/// Pure-geometry highlight descriptor passed to a caller-supplied renderer callback so
/// `scene_ir::source` holds zero `tiny-skia` or `crate::render` dependencies.
pub struct HighlightInput<'a> {
    pub entity: &'a SceneEntity,
    pub out: &'a str,
    pub max_px: u32,
    pub clipped_paths: Option<&'a [Vec<[f64; 2]>]>,
}

pub type HighlightRenderer = fn(&HighlightInput<'_>) -> Result<Value, String>;

pub enum Action<'a> {
    Query { offset: usize, limit: usize },
    Measure,
    Render {
        out: &'a str,
        max_px: u32,
        render: HighlightRenderer,
    },
}

/// Source and cursor failures have the same recovery semantics in CLI and MCP.
pub use cad_runtime::error_classify::reference_error;

fn source_hash(version: &str, scene: &NormalizedScene, row: &SceneEntity) -> xxhash_rust::xxh3::Xxh3 {
    let mut hash = xxhash_rust::xxh3::Xxh3::new();
    let _ = serde_json::to_writer(&mut hash, &(
        "source-v1",
        version,
        &scene.active_layout,
        scene.ucs_deg.to_bits(),
        row.source_document_id,
        &row.space,
        &row.insert_handle_path,
        row.handle,
        &row.etype,
        &row.sub_id,
    ));
    hash
}

pub fn key(version: &str, scene: &NormalizedScene, row: &SceneEntity) -> String {
    let hash = source_hash(version, scene, row).digest128();
    format!("{:X}.{hash:032x}", row.handle)
}

fn viewport(scene: &NormalizedScene, index: usize) -> Option<&super::ViewportRows> {
    let ranges = &scene.viewport_rows;
    let i = ranges.partition_point(|v| v.rows.end <= index);
    ranges.get(i).filter(|v| v.rows.contains(&index))
}

pub(super) fn viewport_key(handle: u64, index: usize, hash: u128) -> String {
    format!("{handle:X}.v{index:x}.{hash:032x}")
}

// The row number is only a lookup hint. Bind it to the drawing, placement,
// viewport and actual path so reordered or re-clipped rows fail closed.
pub(super) fn viewport_ref(scene: &NormalizedScene, index: usize) -> Option<(usize, u128)> {
    let vp = viewport(scene, index)?;
    let e = scene.entities.get(index)?;
    if e.handle == 0 || e.points.len() < 2 || !highlightable(e) {
        return None;
    }
    let mut hash = source_hash(scene.doc_id()?, scene, e);
    hash.update(b"viewport-v1");
    hash.update(&(index as u64).to_le_bytes());
    hash.update(&vp.handle.to_le_bytes());
    hash.update(&vp.scale.to_le_bytes());
    hash.update(&[u8::from(e.closed)]);
    if let Some(paths) = &e.hatch_paths {
        hash.update(b"hatch-rings");
        for &end in &paths.ends {
            hash.update(&(end as u64).to_le_bytes());
        }
    }
    for &[x, y] in &e.points {
        hash.update(&x.to_le_bytes());
        hash.update(&y.to_le_bytes());
    }
    Some((index, hash.digest128()))
}

pub fn identity(e: &SceneEntity) -> Value {
    let mut row = json!({
        "source_document_id":e.source_document_id, "space":e.space,
        "insert_handle_path":e.insert_handle_path, "handle_hex":e.handle_hex,
        "etype":e.etype, "sub_id":e.sub_id,
    });
    if let Some(origin) = &e.pdf_origin {
        row["pdf_origin"] = json!(origin);
    }
    row
}

/// A snapshot row, including the full instance path. Never infer a placement
/// from a handle shared by several INSERTs or by two clipped viewports.
pub fn instance_evidence(scene: &NormalizedScene, index: usize) -> Option<Value> {
    let e = scene.entities.get(index)?;
    let mut row = identity(e);
    row["scene_row"] = json!(index);
    row["layer"] = json!(e.layer);
    row["block_path"] = json!(e.block_path);
    row["inherited_parent_layer"] = json!(e.inherited_parent_layer);
    row["source_ref"] = json!(super::LoopOrigins::source_ref(scene, index));
    row["placement"] = json!(e.spatial.as_ref().map(|s| s.matrix().0));
    if let Some(spatial) = &e.spatial {
        row["native_geometry"] = json!(spatial.geometry);
    }
    if let Some(Geometry::HatchPlane { normal, elevation }) =
        e.spatial.as_ref().map(|s| s.geometry.as_ref())
    {
        row["hatch_plane"] = json!({ "normal": normal, "elevation": elevation });
    }
    if let Some(vp) = viewport(scene, index) {
        row["viewport"] = json!({
            "handle_hex": format!("{:X}", vp.handle),
            "scale": vp.scale,
            "model_to_paper": vp.model_to_paper,
            "masks":vp.masks, "rectangular":vp.rectangular,
            "visible_path":e.points, "closed":e.closed,
        });
    }
    Some(row)
}

/// Use the same polygon and stroke clipping rules as viewport finalization.
pub fn viewport_path_matches(
    input: &[[f64; 2]], closed: bool, rings: &[Vec<[f64; 2]>],
    rectangular: bool, visible: &[[f64; 2]],
) -> bool {
    if rings.is_empty() || rings.iter().any(|r| r.len() < 3) || visible.len() < 2 {
        return false;
    }
    if rectangular {
        let [rect] = rings else { return false };
        let Some([x0, y0, x1, y1]) = super::bbox_from_points(rect) else { return false };
        if rect.as_slice() != [[x0,y0],[x1,y0],[x1,y1],[x0,y1]] {
            return false;
        }
        if input.iter().all(|p| p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1) {
            return input == visible;
        }
    }
    let masks: Vec<_> = rings.iter().map(Vec::as_slice).collect();
    if closed {
        super::clip_polygon_shapes_by_contours(input, &masks)
            .iter().any(|shape| shape.first().is_some_and(|outer| outer == visible))
    } else {
        super::clip_open_polyline_by_contours(input, &masks)
            .iter().any(|path| path == visible)
    }
}

fn unit_evidence(units: &super::DrawingUnits) -> Value {
    let status = match units.units_source.as_str() {
        "missing_plot_settings" => "missing_plot_settings",
        _ if units.to_meters.is_some() => "physical_scale",
        "insunits" if units.insunits_code == 0 => "unitless_or_default",
        _ => "no_physical_scale",
    };
    json!({"authority": units.units_source, "status": status, "explicit_presence": "insufficient_evidence"})
}

fn decoded_fields(
    object: &serde_json::Map<String, Value>,
    fields: &mut serde_json::Map<String, Value>,
    prefix: &str,
) {
    for (key, value) in object {
        if key == "kind" {
            continue;
        }
        let name = format!("{prefix}{key}");
        let status = match value {
            Value::Null => "unavailable",
            Value::Number(n) if n.as_f64() == Some(0.) => "decoded_zero",
            Value::Array(a) if a.is_empty() => "decoded_empty",
            Value::Object(child) => {
                decoded_fields(child, fields, &format!("{name}."));
                "structured"
            }
            _ => "decoded",
        };
        fields.insert(name, json!(status));
    }
}

pub fn evidence(scene: &NormalizedScene, e: &SceneEntity, id: &str) -> Value {
    let mut row = identity(e);
    row["source_ref"] = json!(id);
    row["block_path"] = json!(e.block_path);
    row["layer"] = json!(e.layer);
    row["bbox"] = json!(e.bbox);
    row["occluded"] = json!(e.occluded_by_wipeout);
    row["native"] = json!(e.spatial.as_ref());
    if let Some(paths) = e.hatch_paths.as_deref() {
        row["hatch_paths"] = json!(paths);
        if let Some(m) = &paths.metric {
            row["projection"] = json!({
                "scope":"scene_xy_before_clipping", "point_count":e.points.len(),
                "area_xy":e.area, "method":m.method, "error_bound":null,
                "sampled_area_xy":m.sampled, "area_correction_xy":e.area - m.sampled,
                "source_path_indices":m.indices, "ocs_to_xy_rows":[
                    [m.xy.a,m.xy.b,m.xy.tx], [m.xy.c,m.xy.d,m.xy.ty]],
                "fallback_reason":m.fallback,
            });
        }
    }
    // Use the serialized view so JSON nulls from non-finite values cannot
    // be mistaken for decoded zeros. Never infer storage from a default.
    let geometry = &row["native"]["geometry"];
    let native_fields = geometry.as_object().map(|object| {
        let mut fields = serde_json::Map::new();
        decoded_fields(object, &mut fields, "");
        Value::Object(fields)
    });
    let mut fields = json!({"explicit_presence": "insufficient_evidence"});
    fields["native_fields"] = native_fields.unwrap_or(Value::Null);
    fields["thickness"] = json!(match geometry.get("thickness") {
        None if e.spatial.is_none() => "no_native_record",
        None => "not_exposed",
        Some(v) if v.as_f64() == Some(0.) => "decoded_zero",
        Some(v) if v.is_number() => "decoded",
        _ => "unavailable",
    });
    if matches!(e.spatial.as_ref().map(|s| s.geometry.as_ref()), Some(Geometry::Planar { .. })) {
        fields["vertex_override_defaults"] = json!({"widths":[0.,0.],"vertex_id":0});
    }
    row["field_evidence"] = fields;
    if !e.closed && e.closed_for_area() {
        row["area_closure"] = json!("clamped_spline_simple_xy_ring");
    }
    row["z_bounds"] = json!(e.source_z_bounds());
    use super::spatial::Representation;
    row["native_status"] = json!(match (e.spatial.is_some(), e.representation) {
        (true, _) => "captured",
        (_, Representation::Unspecified) => "insufficient_evidence",
        (_, Representation::InvalidPlacement) => "invalid_placement",
        _ => "scene_only",
    });
    if e.spatial.is_none() {
        row["representation"] = json!(e.representation);
        if let Representation::Exploded { .. } = e.representation {
            row["projection"] = json!({
                "scope": "scene_xy_before_clipping",
                "point_count": e.points.len(), "closed": e.closed, "length_xy": e.length,
                "conic": e.projected_arc.as_ref().map(|a| json!({
                    "center":a.center,"u":a.u,"v":a.v,"start":a.start,"sweep":a.sweep
                })),
            });
        }
    }
    let depth = model_clips(scene, e).count();
    if depth != 0 {
        row["xclip_count"] = json!(depth);
    }
    row
}

// Each accepted positive-weight Bezier piece is bounded by its chord
// and control walk. Count only accepted leaves, never their parents.
#[derive(Default)]
struct SplineBounds {
    xy: [f64; 2],
    xyz: [f64; 2],
}

impl SplineBounds {
    fn add(&mut self, curve: &NurbsCurve3D<f64>) -> Result<(), String> {
        let mut points = curve.control_points_iter().map(|p| {
            if p.w <= 0. || !p.w.is_finite() {
                return Err("CurveError: invalid spline bound weight".to_string());
            }
            Ok(p.xyz() / p.w)
        });
        let first = points.next().ok_or("CurveError: empty spline piece")??;
        let mut prev = first;
        for p in points {
            let p = p?;
            let d = p - prev;
            self.xy[1] += d.x.hypot(d.y);
            self.xyz[1] += d.x.hypot(d.y).hypot(d.z);
            prev = p;
        }
        let d = prev - first;
        self.xy[0] += d.x.hypot(d.y);
        self.xyz[0] += d.x.hypot(d.y).hypot(d.z);
        Ok(())
    }
}

// Curvo uses fixed-order quadrature. Compare its result before and after
// splitting, and retry only inconsistent intervals. The difference is a
// diagnostic, not an error bound.
fn checked_span(curve: NurbsCurve3D<f64>, chord: f64, bounds: &mut SplineBounds)
    -> Result<(f64, f64, usize), String>
{
    let integrate = |c: &NurbsCurve3D<f64>| {
        c.try_length()
            .map_err(|err| format!("CurveError: {err}"))
            .and_then(|length| {
                if length.is_finite() && length >= 0. {
                    Ok(length)
                } else {
                    Err("CurveError: invalid spline integral".into())
                }
            })
    };
    let whole = integrate(&curve)?;
    let tolerance = f64::EPSILON.sqrt() * whole.max(chord);
    let mut pending = vec![(curve, whole)];
    let (mut length, mut delta, mut splits) = (0., 0., 0);
    while let Some((part, estimate)) = pending.pop() {
        crate::cache_version::check_cancelled()?;
        let (lo, hi) = part.knots_domain();
        let mid = lo.midpoint(hi);
        if splits >= 64 || mid <= lo || mid >= hi {
            return Err("CurveError: unresolved spline quadrature".into());
        }
        let (left, right) = part
            .try_split(mid)
            .map_err(|err| format!("CurveError: {err}"))?;
        splits += 1;
        let (a, b) = (integrate(&left)?, integrate(&right)?);
        let residual = (estimate - (a + b)).abs();
        if residual > tolerance * (hi - lo) {
            pending.push((right, b));
            pending.push((left, a));
        } else {
            bounds.add(&left)?;
            bounds.add(&right)?;
            length += a + b;
            delta += residual;
        }
    }
    if !length.is_finite() || length + tolerance < chord {
        return Err("CurveError: invalid spline length relative to chord".into());
    }
    Ok((length, delta, splits))
}

// A fit station is a Bezier endpoint. Check both sides of each join without
// turning a residual at the interpolation sites into a global error bound.
fn fit_evidence(
    data: &super::spatial::PlacedSpline,
    placement: crate::transform::Mat4,
    net: &[[f64; 4]],
    width: usize,
    boundary: [crate::curves::FitBoundary; 2],
) -> Result<Value, String> {
    use acadrust::types::Vector3 as V;
    let raw = &data.definition.fit;
    let mut sites = raw.chunk_by(|a, b| a == b).map(|run| run[0]);
    let first = sites.next().ok_or("MissingSource: no fit points")?;
    let mut a = first;
    let mut count = 1;
    let mut appended = false;
    let mut max_distance = 0_f64;
    for (i, span) in net.chunks_exact(width).enumerate() {
        crate::cache_version::check_cancelled()?;
        let b = if let Some(next) = sites.next() {
            count += 1;
            next
        } else if matches!(boundary[0], crate::curves::FitBoundary::Periodic)
            && i + 1 == net.len() / width && a != first
        {
            appended = true;
            first
        } else {
            return Err("CurveError: missing fit station".into());
        };
        for ([x, y, z], end) in [(a, span[0]), (b, span[width - 1])] {
            let p = placement.transform_point(V::new(x, y, z));
            let residual = (p.x - end[0]).hypot(p.y - end[1]).hypot(p.z - end[2]);
            if !residual.is_finite() {
                return Err("CurveError: invalid fit residual".into());
            }
            max_distance = max_distance.max(residual);
        }
        a = b;
    }
    if sites.next().is_some() {
        return Err("CurveError: extra fit station".into());
    }
    Ok(json!({
        "boundary": boundary, "input_count":raw.len(), "station_count":count,
        "consecutive_duplicates":raw.len()-count, "appended_closure":appended,
        "max_station_residual_3d":max_distance, "scope":"placed_fit_stations",
        "curve_error_bound":null
    }))
}

fn spline_length(
    e: &SceneEntity,
    data: &super::spatial::PlacedSpline,
    result: &mut Value,
) -> Result<(f64, Value), String> {
    use crate::curves::SplineBasis;
    let map = e
        .spline_map
        .as_deref()
        .ok_or("MissingSource: no spline map")?;
    let placed = data
        .placed_parts
        .as_ref()
        .and_then(|p| p.get(map.part_index))
        .ok_or("MissingSource: no placed spline controls")?;
    let net = map.metric_controls.as_deref().unwrap_or(placed);
    let degree = match map.basis {
        SplineBasis::Knots => usize::try_from(data.definition.degree)
            .map_err(|_| "CurveError: invalid spline degree")?,
        SplineBasis::FitLine => 1,
        _ => 3,
    };
    let width = degree + 1;
    if degree == 0 || map.spans.is_empty() || map.spans.len().checked_mul(width) != Some(net.len())
        || placed.len() != net.len()
    {
        return Err("CurveError: inconsistent spline spans".into());
    }
    let point = |p: &[f64; 4]| Point3::new(p[0], p[1], p[2]);
    let mut length = 0.;
    let mut delta = 0.;
    let mut splits = 0;
    let mut bounds = SplineBounds::default();
    for span in net.chunks_exact(width) {
        crate::cache_version::check_cancelled()?;
        let start = point(&span[0]);
        let end = point(&span[degree]);
        if span
            .iter()
            .any(|p| p[3] <= 0. || !p.iter().all(|v| v.is_finite()))
        {
            return Err("CurveError: invalid placed spline control".into());
        }
        // Placed coordinates are Euclidean. Curvo takes homogeneous points.
        // Translate each span before weighting to avoid world-coordinate cancellation.
        let controls = span
            .iter()
            .map(|p| {
                let v = (point(p) - start) * p[3];
                Point4::new(v.x, v.y, v.z, p[3])
            })
            .collect();
        let mut knots = vec![0.; 2 * width];
        knots[width..].fill(1.);
        let curve = NurbsCurve3D::try_new(degree, controls, knots)
            .map_err(|err| format!("CurveError: {err}"))?;
        let (span_length, residual, checks) =
            checked_span(curve, nalgebra::distance(&start, &end), &mut bounds)?;
        length += span_length;
        delta += residual;
        splits += checks;
    }
    // Match the scene's explicit closing chord. Discontinuous parts never close.
    let (closure_xy, closure) = if e.closed {
        let (Some(first), Some(last)) = (net.first(), net.last()) else {
            return Err("CurveError: empty spline control net".into());
        };
        let d = point(first) - point(last);
        (d.x.hypot(d.y), d.norm())
    } else {
        (0., 0.)
    };
    let xy = bounds.xy.map(|v| v + closure_xy);
    let xyz = bounds.xyz.map(|v| v + closure);
    if !xy.iter().chain(&xyz).all(|v| v.is_finite()) {
        return Err("CurveError: non-finite spline length bound".into());
    }
    result["length_bounds"] = json!({
        "method":"bezier_chords_and_control_polygons",
        "scope":"placed_spline_part_before_clipping",
        "includes_roundoff":false, "xy":xy, "3d":xyz,
        "closing_chord_xy":closure_xy, "closing_chord_3d":closure,
    });
    let (Some(first_span), Some(last_span)) = (map.spans.first(), map.spans.last()) else {
        return Err("CurveError: empty spline span map".into());
    };
    let mut detail = json!({
        "part_index":map.part_index, "basis":map.basis, "degree":degree,
        "span_count":map.spans.len(), "domain":[first_span.domain[0],last_span.domain[1]],
        "curve_length_3d":length, "closing_chord_3d":closure,
        "quadrature_delta":delta, "quadrature_splits":splits,
    });
    if map.metric_controls.is_some() {
        detail["metric_frame"] = json!("before_translation");
    } else if let Some(reason) = map.metric_error {
        detail["metric_frame"] = json!("world_fallback");
        detail["metric_error"] = json!(reason);
    }
    if let Some(boundary) = map.fit_boundary {
        let src = e.spatial.as_ref().ok_or("MissingSource: no fit placement")?;
        detail["fit_reconstruction"] = fit_evidence(data, src.matrix(), placed, width, boundary)?;
    }
    Ok((length + closure, detail))
}

fn length_3d(e: &SceneEntity, result: &mut Value) -> Result<(f64, &'static str), String> {
    let src = e
        .spatial
        .as_ref()
        .ok_or("MissingSource: no native geometry")?;
    if let Geometry::Line { ends: [a, b], .. } = src.geometry.as_ref() {
        let delta = src.matrix().transform_vector(acadrust::types::Vector3::new(
            b[0] - a[0], b[1] - a[1], b[2] - a[2],
        ));
        return Ok((delta.x.hypot(delta.y).hypot(delta.z), "line"));
    }
    if let Geometry::Spline { data } = src.geometry.as_ref() {
        let (length, spline) = spline_length(e, data, result)?;
        result["spline"] = spline;
        return Ok((length, "curvo_spline_quadrature"));
    }
    use acadrust::types::Vector3 as V;
    let (vertices, closed, plane) = match src.geometry.as_ref() {
        Geometry::Planar {
            xy_bulge,
            normal,
            closed,
            ..
        } => {
            let [x, y, z] = *normal;
            (
                xy_bulge,
                *closed,
                Some(crate::transform::Mat4::from_ocs_arbitrary_axis(V::new(
                    x, y, z,
                ))),
            )
        }
        Geometry::Polyline { vertices, closed } => (vertices, *closed, None),
        _ => {
            let c = src
                .conic()
                .ok_or("UnsupportedSource: expected native curve or polyline")?;
            let metric = conic_metric(c.u, c.v);
            let xy = e.projected_arc.as_ref().and_then(|a| {
                super::ArcMetric::xy(a.u, a.v).bounds(a.start, a.sweep)
            });
            result["length_bounds"] = json!({
                "method": "chords_and_tangents",
                "scope": "placed_conic_before_clipping",
                "includes_roundoff": false,
                "xy": xy,
                "3d": metric.bounds(c.start, c.sweep),
            });
            return Ok((metric.length(c.start, c.sweep), "affine_arc_gauss_legendre"));
        }
    };
    if vertices.len() < 2 {
        return Err("MissingSource: too few polyline vertices".into());
    }
    let world = plane.map_or(src.matrix(), |ocs| src.matrix().mul(&ocs));
    let count = vertices.len() - usize::from(!closed);
    let mut length = 0.;
    let mut projected = 0.;
    let mut bounds = [[0.; 2]; 2];
    let mut arcs = 0;
    for i in 0..count {
        crate::cache_version::check_cancelled()?;
        let [x, y, z] = vertices[i];
        let [a, b, c] = vertices[(i + 1) % vertices.len()];
        if plane.is_some() && z != 0. {
            // A repeated finite vertex has no chord and adds no length,
            // even if its stored bulge is nonzero. Keep the native segment
            // count, but do not count it as an actual arc.
            if x == a && y == b && x.is_finite() && y.is_finite() && z.is_finite() {
                continue;
            }
            let arc = crate::curves::bulge_arc([x, y], [a, b], z)
                .ok_or("CurveError: degenerate bulge chord")?;
            let (r, start, sweep) = (arc.radii.x, arc.start_angle, arc.sweep_angle);
            let u = world.transform_vector(V::new(r, 0., 0.));
            let v = world.transform_vector(V::new(0., r, 0.));
            let xy = super::ArcMetric::xy((u.x, u.y), (v.x, v.y));
            let xyz = conic_metric(u, v);
            projected += xy.length(start, sweep);
            length += xyz.length(start, sweep);
            for (sum, metric) in bounds.iter_mut().zip([xy, xyz]) {
                let [lo, hi] = metric.bounds(start, sweep)
                    .ok_or("CurveError: invalid polyline arc interval")?;
                sum[0] += lo;
                sum[1] += hi;
            }
            arcs += 1;
        } else {
            let d = world.transform_vector(V::new(
                a - x,
                b - y,
                if plane.is_some() { 0. } else { c - z },
            ));
            let xy = d.x.hypot(d.y);
            let xyz = xy.hypot(d.z);
            projected += xy;
            length += xyz;
            for (sum, distance) in bounds.iter_mut().zip([xy, xyz]) {
                sum[0] += distance;
                sum[1] += distance;
            }
        }
    }
    if !bounds.iter().flatten().all(|v| v.is_finite()) || !projected.is_finite() {
        return Err("CurveError: non-finite polyline interval".into());
    }
    // A near-closed scene may include one extra edge. Bound only the native walk.
    result["length_bounds"] = json!({
        "method": "chords_and_tangents", "scope": "placed_native_polyline_before_clipping",
        "includes_roundoff": false, "xy": bounds[0], "3d": bounds[1],
    });
    let sampled = super::polyline_perimeter(&e.points, e.closed);
    let sampled_area = e.closed.then(|| super::contour_signed_area(&e.points).abs());
    result["polyline"] = json!({"segment_count":count, "bulge_count":arcs,
        "native_closed":closed, "projected_closed":e.closed,
        "native_length_xy":projected, "scene_minus_native_xy":e.length - projected,
        "sampled_length_xy":sampled, "length_correction_xy":e.length - sampled,
        "sampled_area_xy":sampled_area, "scene_area_xy":e.closed.then_some(e.area),
        "area_correction_xy":sampled_area.map(|a| e.area - a)});
    Ok((
        length,
        if arcs == 0 {
            "polyline_chords"
        } else {
            "polyline_gauss_legendre"
        },
    ))
}

fn conic_metric(u: acadrust::types::Vector3, v: acadrust::types::Vector3) -> super::ArcMetric {
    super::ArcMetric::new([u.x, u.y, u.z], [v.x, v.y, v.z])
}

// Large decoded records stay in the document, never on each INSERT instance.
fn with_definition<T>(
    file: &str, version: &str, e: &SceneEntity,
    read: impl FnOnce(&acadrust::CadDocument, &acadrust::EntityType) -> Result<T, String>,
) -> Result<T, String> {
    use crate::fidelity_ext;
    let path = super::scene_host_path(Path::new(file));
    let policy = fidelity_ext::current_xref_sandbox_policy(&path);
    let (cached, _, host_version) = crate::doc_loader::load_versioned_doc(file, None)?;
    let mut deps = fidelity_ext::XrefDependencies::default();
    let refs = fidelity_ext::resolve_xrefs_tracked(&cached.doc, &path,
        fidelity_ext::DEFAULT_XREF_MAX_DEPTH, &policy, Some(&mut deps), None);
    if deps.doc_id(host_version, &policy, &path) != version || !deps.is_current(&policy)
        || !host_version.unchanged(&path) {
        return Err("InputChanged: entity and scene use different snapshots".into());
    }
    let doc = if e.source_document_id == 0 {
        &cached.doc
    } else {
        super::ordered_xref_documents(&refs).into_values().nth(e.source_document_id - 1)
            .ok_or("MissingSource: source document unavailable")?
    };
    read(doc, doc.get_entity(acadrust::Handle::new(e.handle))
        .ok_or("MissingSource: entity definition unavailable")?)
}

fn hatch_paths(source: &[acadrust::entities::BoundaryPath]) -> Result<Vec<Value>, String> {
    use acadrust::entities::BoundaryEdge;
    let xy = |v: acadrust::types::Vector2| [v.x, v.y];
    let xyz = |v: &acadrust::types::Vector3| [v.x, v.y, v.z];
    let mut paths = Vec::with_capacity(source.len());
    for path in source {
        crate::cache_version::check_cancelled()?;
        let edges: Vec<_> = path.edges.iter().map(|edge| match edge {
            BoundaryEdge::Line(l) => json!({"kind":"line","start":xy(l.start),"end":xy(l.end)}),
            BoundaryEdge::CircularArc(a) => json!({"kind":"circle","center":xy(a.center),
                "radius":a.radius,"start_rad":a.start_angle,"end_rad":a.end_angle,
                "ccw":a.counter_clockwise}),
            BoundaryEdge::EllipticArc(a) => json!({"kind":"ellipse","center":xy(a.center),
                "major_axis":xy(a.major_axis_endpoint),"ratio":a.minor_axis_ratio,
                "start_param_rad":a.start_angle,"end_param_rad":a.end_angle,
                "ccw":a.counter_clockwise}),
            BoundaryEdge::Polyline(p) => json!({"kind":"polyline","closed":p.is_closed,
                "vertices_xy_bulge":p.vertices.iter().map(xyz).collect::<Vec<_>>()}),
            BoundaryEdge::Spline(s) => json!({"kind":"spline","degree":s.degree,
                "rational":s.rational,"periodic":s.periodic,"knots":s.knots,
                "control_xy_weight":s.control_points.iter().map(xyz).collect::<Vec<_>>(),
                "fit_points":s.fit_points.iter().copied().map(xy).collect::<Vec<_>>(),
                "start_tangent":xy(s.start_tangent),"end_tangent":xy(s.end_tangent)}),
        }).collect();
        let handles: Vec<_> = path.boundary_handles.iter().map(|v| format!("{:X}",v.value())).collect();
        paths.push(json!({"flags":path.flags.bits(),"boundary_handles_hex":handles,"edges":edges}));
    }
    Ok(paths)
}

pub fn hatch_boundary(entity: &acadrust::EntityType) -> Result<Value, String> {
    let acadrust::EntityType::Hatch(h) = entity else {
        return Err("MissingSource: hatch definition unavailable".into());
    };
    let mut row = json!({"scope":"decoded_ocs","normal":[h.normal.x,h.normal.y,h.normal.z],
        "elevation":h.elevation,"associative":h.is_associative,"is_mpolygon":h.is_mpolygon,
        "mpolygon_offset":[h.mpolygon_x_direction.x,h.mpolygon_x_direction.y],
        "invalid_loop_count":h.mpolygon_invalid_loops.len()});
    row["paths"] = Value::Array(hatch_paths(&h.paths)?);
    if h.is_mpolygon || !h.mpolygon_invalid_loops.is_empty() {
        row["invalid_paths"] = Value::Array(hatch_paths(&h.mpolygon_invalid_loops)?);
        row["invalid_paths_scope"] = json!("decoded_only_excluded_from_fill");
        row["invalid_paths_explicit_presence"] = json!("insufficient_evidence");
    }
    Ok(row)
}

// Resolve once per exact selector, not once per placed instance. The
// projected bbox and formatted text cannot reconstruct these fields.
fn presentation_detail(
    file: &str, version: &str, e: &SceneEntity, result: &mut Value,
) -> Result<(), String> {
    if !matches!(e.etype.as_str(), "TEXT" | "MTEXT" | "DIMENSION" | "HATCH")
        && e.hatch_paths.is_none()
    {
        return Ok(());
    }
    with_definition(file, version, e, |doc, entity| {
        let point = |p: acadrust::Vector3| [p.x, p.y, p.z];
        let Some(style) = crate::presentation::read(entity, |_, v| v) else {
            return Ok(());
        };
        let mut definition = match entity {
            acadrust::EntityType::Text(t) => json!({
                "value":t.value, "normal":point(t.normal), "height":t.height,
                "insertion_ocs":point(t.insertion_point), "alignment_ocs":t.alignment_point.map(point),
                "rotation_rad":t.rotation,
            }),
            acadrust::EntityType::MText(t) => json!({
                "value":t.value, "normal":point(t.normal), "height":t.height,
                "insertion_wcs":point(t.insertion_point),
                "rotation_rad":crate::mtext_layout::mtext_rotation(t),
            }),
            acadrust::EntityType::Dimension(d) => json!({
                "text_override":d.base().text, "normal":point(d.base().normal),
                "definition_point":point(d.definition_point()),
                "geometry":crate::presentation::dimension_geometry(d, std::convert::identity),
                "insertion_point":point(d.base().insertion_point),
                "insertion_scale":point(d.base().insertion_scale),
                "text_middle_point":point(d.base().text_middle_point),
                "measurement":cad_kernel::entity_geom::dimension::dimension_measurement(d),
                "measurement_unit":if d.base().is_angular() { "degrees" } else { "drawing_units" },
            }),
            acadrust::EntityType::Hatch(h) => {
                result["hatch_boundary"] = hatch_boundary(entity)?;
                let lines = crate::presentation::pattern_lines(h);
                // A definition-line base point is not evidence of a stored origin.
                json!({
                    "pattern_origin_ocs":h.stored_pattern_origin().map(|p| [p.x, p.y]),
                    "pattern_lines":lines.iter().map(|line|
                        crate::presentation::pattern_line(line, |_, n| n)).collect::<Vec<_>>(),
                })
            }
            _ => return Ok(()),
        };
        definition["presentation"] = json!(style);
        if let Some(record) = crate::presentation::text_style(doc, entity, |_, v| v) {
            definition["text_style"] = json!(record);
        }
        let mut fields = serde_json::Map::new();
        if let Some(object) = definition.as_object() {
            decoded_fields(object, &mut fields, "");
        }
        definition["field_evidence"] = Value::Object(fields);
        definition["explicit_presence"] = json!("insufficient_evidence");
        definition["scope"] = json!("decoded_entity_before_placement");
        result["definition"] = definition;
        if e.text.is_some() {
            result["display_text"] = json!(e.text);
        }
        Ok(())
    })
}

fn proxy_definition(entity: &acadrust::EntityType) -> Result<Value, String> {
    use acadrust::{EntityType, entities::ExtendedEntityData};
    let bytes = |data: &[u8]| json!({"byte_count":data.len(),
        "xxh3_128":format!("{:032x}",xxhash_rust::xxh3::xxh3_128(data))});
    let stream = |p: &acadrust::objects::ProxyPayload| {
        let mut v = bytes(&crate::fidelity_ext::proxy_bytes(p));
        v["bit_count"] = json!(p.bit_count);
        v["record_count"] = json!(p.records.len());
        v["encoding"] = json!(format!("{:?}",p.encoding));
        v
    };
    let references = |ids: &[acadrust::objects::ProxyObjectReference]| {
        Value::Array(ids.iter().map(|r| json!({
            "handle_hex":format!("{:X}", r.handle.value()),"kind":format!("{:?}",r.kind)
        })).collect())
    };
    let mut row = match entity {
        EntityType::Unknown(u) => json!({"kind":"unknown","dxf_name":u.dxf_name,
            "dwg_type_code":u.dwg_type_code,"dwg_handle_bits":u.dwg_handle_bits,
            "dwg_source_version":u.dwg_source_version.map(|v|format!("{v:?}")),
            "dwg_payload":u.raw_dwg_data.as_deref().map(bytes),
            "dxf_groups":u.raw_dxf_codes}),
        EntityType::Extended(e) => match &e.data {
            ExtendedEntityData::Proxy(p) => json!({"kind":"proxy","proxy_id":p.proxy_id,
                "document_class_id":p.class_id,"dxf_subclass":p.dxf_subclass,"version":p.version,
                "dwg_version":p.dwg_version,"maintenance_version":p.maintenance_version,
                "from_dxf":p.from_dxf,"dxf_groups":p.dxf_data,
                "graphics":stream(&p.graphics),"payload":stream(&p.payload),
                "text_payload":stream(&p.text_payload),"object_ids":references(&p.object_ids)}),
            ExtendedEntityData::RegisteredClass(p) => json!({"kind":"registered_class",
                "dxf_name":p.dxf_name,"cpp_class_name":p.cpp_class_name,
                "property_count":p.properties.len(),"payload":stream(&p.payload),
                "object_ids":references(&p.object_ids)}),
            data => {
                let xyz = |p: acadrust::Vector3| [p.x, p.y, p.z];
                let points = |ps: &[acadrust::Vector3]| {
                    Value::Array(ps.iter().map(|&p| json!(xyz(p))).collect())
                };
                let fields = match data {
                    ExtendedEntityData::SectionObject(s) => json!({
                        "vertices":points(&s.vertices), "back_line_vertices":points(&s.back_line_vertices),
                        "vertical_direction":xyz(s.vertical_direction),
                        "top_height":s.top_height, "bottom_height":s.bottom_height,
                    }),
                    other if other.toolset_record().is_some() => json!({
                        "profiles": Value::Array(
                            other
                                .toolset_record()
                                .map(|(_, a)| a.profiles.iter().map(|p| points(p)).collect())
                                .unwrap_or_default()
                        ),
                    }),
                    ExtendedEntityData::RemoteText(t) => json!({
                        "position":xyz(t.position), "normal":xyz(t.normal), "rotation":t.rotation,
                        "height":t.height, "text":t.text, "style_name":t.style_name,
                    }),
                    ExtendedEntityData::ArcAlignedText(t) => json!({
                        "center":xyz(t.center), "normal":xyz(t.normal), "radius":t.radius,
                        "start_angle":t.start_angle, "end_angle":t.end_angle,
                        "text_size":t.text_size, "text":t.text,
                        "arc_handle_hex":format!("{:X}", t.arc_handle.value()),
                    }),
                    ExtendedEntityData::GeoPositionMarker(m) => json!({
                        "position":xyz(m.position), "radius":m.radius, "notes":m.notes,
                        "mtext_visible":m.mtext_visible,
                        "embedded_mtext":m.embedded_mtext.as_ref().map(|t| json!({
                            "insertion_point":xyz(t.insertion_point), "height":t.height, "value":t.value,
                        })),
                    }),
                    ExtendedEntityData::PointCloud(p) => json!({
                        "extents_min":xyz(p.extents_min), "extents_max":xyz(p.extents_max),
                        "origin":xyz(p.origin), "point_count":p.point_count,
                    }),
                    ExtendedEntityData::PointCloudEx(p) => json!({
                        "extents_min":xyz(p.extents_min), "extents_max":xyz(p.extents_max),
                    }),
                    _ => Value::Null,
                };
                json!({"kind":"structured_extended","class_name":e.class_name(),"decoded_fields":fields})
            }
        },
        _ => return Err("MissingSource: proxy definition unavailable".into()),
    };
    row["common_graphics"] = entity.common().graphic_data.as_deref().map_or(Value::Null,bytes);
    row["scope"] = json!("decoded_entity_before_placement");
    row["private_field_semantics"] = json!("insufficient_evidence");
    Ok(row)
}

fn spline_walk_area(e: &SceneEntity, result: &mut Value) {
    if let Some(map) = e.spline_map.as_deref().filter(|_| e.closed_for_area()) {
        let area = map.signed_chord_area();
        result["area_xy"] = json!(area.map(f64::abs));
        result["area_method"] = json!(if area.is_some() { "absolute_signed_integral" } else { "unavailable" });
        result["area_scope"] = json!("source_walk_before_union_and_clipping");
    }
}

// Viewport geometry lives in paper coordinates. Resolve the native row only
// on demand, never treating projected Z or cut edges as source measurements.
fn viewport_action(
    file: &str, scene: &NormalizedScene, selector: &str, index: usize,
    action: Action<'_>, mut result: Value,
) -> Result<Value, String> {
    let stale = "StaleSource: check drawing, layout and viewport";
    let (_, hash) = viewport_ref(scene, index).ok_or(stale)?;
    let e = &scene.entities[index];
    if viewport_key(e.handle, index, hash) != selector {
        return Err(stale.into());
    }
    let vp = viewport(scene, index).ok_or(stale)?;
    let mut entity = identity(e);
    entity["source_ref"] = json!(selector);
    entity["viewport_handle"] = json!(format!("{:X}", vp.handle));
    entity["paper_scale"] = json!(vp.scale);
    entity["block_path"] = json!(e.block_path);
    entity["layer"] = json!(e.layer);
    entity["bbox"] = json!(e.bbox);
    entity["points"] = json!(e.points);
    entity["closed"] = json!(e.closed);
    entity["occluded"] = json!(e.occluded_by_wipeout);
    if let Some(paths) = &e.hatch_paths {
        entity["hatch_paths"] = json!(paths);
        entity["rings_clipped"] = json!(paths.metric.is_none());
    }
    result["entity"] = entity;
    result["scope"] = json!("viewport_path_paper_units");
    match action {
        Action::Query { .. } => {
            presentation_detail(file, scene.doc_id().ok_or(stale)?, e, &mut result)?;
            let (cached, _, snapshot) = crate::doc_loader::load_versioned_doc(file, None)?;
            let name = crate::model_layout_name(&cached.doc).ok_or(stale)?;
            let model = super::load_scene_snapshot(file, &name, false, Some((&cached, snapshot)))?;
            let version = scene.doc_id().ok_or(stale)?;
            if model.doc_id() != Some(version) {
                return Err("InputChanged: viewport and model use different snapshots".into());
            }
            crate::verify_file_snapshot_version(Path::new(file), Some(version))?;
            let mut matches = model.entities.iter().filter(|m| {
                m.handle == e.handle && m.source_document_id == e.source_document_id
                    && m.insert_handle_path == e.insert_handle_path
                    && m.etype == e.etype && m.sub_id == e.sub_id
            });
            result["model_units"] = json!(model.units);
            result["model_unit_evidence"] = unit_evidence(&model.units);
            result["model_truncated"] = json!(model.truncated);
            result["model_missing_xref_blocks"] = json!(model.missing_xref_blocks);
            if !model.xref_issues.is_empty() {
                result["model_xref_issues"] = json!(model.xref_issues);
            }
            result["model_layout"] = json!(model.active_layout);
            result["model_no_rotate"] = json!(true);
            result["model_entity"] = Value::Null;
            match (matches.next(), matches.next()) {
                (_, _) if model.truncated => result["model_source_status"] = json!("model_truncated"),
                (Some(m), None) => {
                    result["model_entity"] = evidence(&model, m, &key(version, &model, m));
                }
                (None, _) => result["model_source_status"] = json!("not_in_model_view"),
                _ => result["model_source_status"] = json!("ambiguous_source"),
            }
        }
        Action::Measure => {
            // append_viewport_fragments drops all source curve maps. A cut
            // chain must not inherit the whole entity's integral.
            let intact = e.spline_map.is_some() || e.projected_arc.is_some();
            let length = if intact {
                spline_walk_area(e, &mut result);
                if e.projected_arc.is_some() && e.closed {
                    result["area_xy"] = json!(e.area * vp.scale * vp.scale);
                }
                e.length * vp.scale
            } else if e.hatch_paths.is_some() {
                result["area_xy"] = json!(e.area * vp.scale * vp.scale);
                result["length_scope"] = json!("projected_rings_may_include_cut_edges");
                if e.etype == "REGION" {
                    e.length * vp.scale
                } else {
                    e.hatch_rings().map(|r| super::polyline_perimeter(r, true)).sum()
                }
            } else {
                super::polyline_perimeter(&e.points, e.closed)
            };
            if !length.is_finite() {
                return Err("CurveError: non-finite viewport path length".into());
            }
            result["method_xy"] = json!(if intact { "placed_curve" } else { "paper_point_sequence" });
            result["length_xy"] = json!(length);
            result["length_3d"] = Value::Null;
            result["length_3d_unavailable_reason"] = json!("viewport_projection");
            result["error_bound"] = Value::Null;
            if e.hatch_paths.is_none() {
                result["length_scope"] = json!(if intact {
                    "unclipped_projected_curve"
                } else if e.closed {
                    "outer_outline_may_include_cut_edges"
                } else {
                    "open_projected_path"
                });
            }
        }
        Action::Render { out, max_px, render } => {
            result["render"] = render(&HighlightInput {
                entity: e,
                out,
                max_px,
                clipped_paths: None,
            })?;
            result["render"]["scope"] = json!("isolated_viewport_path");
        }
    }
    Ok(result)
}

pub fn run(
    file: &str,
    layout: &str,
    rotate: bool,
    selector: &str,
    action: Action<'_>,
) -> Result<Value, String> {
    let (hex, exact) = selector
        .split_once('.')
        .map_or((selector, false), |(h, _)| (h, true));
    let handle = u64::from_str_radix(hex, 16)
        .ok()
        .filter(|h| *h != 0)
        .ok_or("InvalidArgs: expected nonzero hex handle, source_ref or 32-digit lineage ID")?;
    if !exact && !matches!(action, Action::Query { .. }) {
        return Err("InvalidArgs: use the complete source_ref returned by query or a lineage ID".into());
    }
    let scene = load_or_build_scene_with_rotate(file, layout, rotate)?;
    let target = if exact {
        Target::Reference(selector)
    } else {
        Target::List
    };
    run_in_scene(file, &scene, handle, target, action).map_err(String::from)
}

/// A drawing-local persistent ID addresses a native object. It can only
/// select an instance when exactly one host row represents that object.
pub enum Target<'a> {
    List,
    Reference(&'a str),
    UniqueHost,
}

pub fn run_in_scene(
    file: &str,
    scene: &NormalizedScene,
    handle: u64,
    target: Target<'_>,
    action: Action<'_>,
) -> Result<Value, crate::CadError> {
    let version = scene.doc_id()
        .ok_or("InputChanged: missing drawing snapshot")?;
    crate::verify_file_snapshot_version(Path::new(file), Some(version))?;
    let mut result = json!({"ok":true,"active_layout":scene.active_layout,"ucs_deg":scene.ucs_deg,
        "units":scene.units,"snapshot_version":version,"truncated":scene.truncated,
        "missing_xref_blocks":scene.missing_xref_blocks});
    result["unit_evidence"] = unit_evidence(&scene.units);
    if !scene.xref_issues.is_empty() {
        result["xref_issues"] = json!(scene.xref_issues);
    }
    let hits = scene.entities.iter().filter(|e| {
        e.handle == handle && !scene.space_scales.contains_key(&e.space) && e.etype != "VIEWPORT"
    });
    let e = match target {
        Target::List => {
            let Action::Query { offset, limit } = action else {
                return Err(crate::CadError::invalid_args("a handle only lists instances in query"));
            };
            let mut total = 0usize;
            let mut rows = Vec::new();
            for e in hits {
                if total >= offset && (limit == 0 || rows.len() < limit) {
                    rows.push(evidence(scene, e, &key(version, scene, e)));
                }
                total += 1;
            }
            let next = offset.min(total) + rows.len();
            result["total"] = json!(total);
            result["offset"] = json!(offset.min(total));
            result["returned"] = json!(rows.len());
            result["next_offset"] = json!((next < total).then_some(next));
            result["truncated"] = json!(scene.truncated || next < total);
            result["entities"] = Value::Array(rows);
            return Ok(result);
        }
        Target::Reference(selector) => {
            if let Some((_, suffix)) = selector.split_once(".v") {
                let index = suffix.split_once('.').and_then(|(i, _)| usize::from_str_radix(i, 16).ok())
                    .ok_or("StaleSource: invalid viewport reference")?;
                return viewport_action(file, scene, selector, index, action, result).map_err(Into::into);
            }
            let mut selected = hits.filter(|e| key(version, scene, e) == selector);
            let e = selected.next().ok_or("StaleSource: check drawing, XREF, layout and rotation")?;
            if selected.next().is_some() {
                return Err(crate::CadError::ambiguous_source("multiple rows share this identity"));
            }
            result["entity"] = evidence(scene, e, selector);
            e
        }
        Target::UniqueHost => {
            if scene.truncated {
                return Err(crate::CadError::ambiguous_source("cannot prove uniqueness in a truncated scene"));
            }
            let mut selected = hits.filter(|e| e.source_document_id == 0);
            let e = selected.next().ok_or_else(|| crate::CadError::stale_source(
                "lineage ID has no native row in this layout; check layout or use a viewport source_ref",
            ))?;
            if selected.next().is_some() {
                return Err(crate::CadError::ambiguous_source(format!(
                    "multiple instances or parts; query --source {handle:X} and specify one source_ref"
                )));
            }
            result["entity"] = evidence(scene, e, &key(version, scene, e));
            e
        }
    };
    entity_action(file, scene, e, action, result)
}

fn entity_action(
    file: &str,
    scene: &NormalizedScene,
    e: &SceneEntity,
    action: Action<'_>,
    mut result: Value,
) -> Result<Value, crate::CadError> {
    let version = scene.doc_id().ok_or("InputChanged: missing drawing snapshot")?;
    let model = scene.is_model_space;
    if matches!(action, Action::Query { .. }) {
        use super::spatial::Representation::*;
        if matches!(e.representation, DecodedProxy | ProxyStroke | ProxyText | ProxyExtent) {
            result["proxy_definition"] = with_definition(file, version, e, |_, entity| proxy_definition(entity))?;
        } else if e.etype == "ATTRIB" {
            // Inline attributes already carry their decoded display text in
            // the selected scene row; no separate definition lookup is needed.
            if let Some(text) = &e.text {
                result["display_text"] = json!(text);
            }
        } else {
            presentation_detail(file, version, e, &mut result)?;
        }
    }
    let clips: Vec<_> = model_clips(scene, e).collect();
    let mut projection = None;
    if !clips.is_empty() {
        if matches!(action, Action::Query { .. }) {
            result["xclips"] = json!(clips
                .iter()
                .map(|(depth, clip)| json!({
                    "insert_depth":depth, "inverted":clip.inverted,
                    "boundary_xy":clip.ring.0.iter().map(|c|[c.x,c.y]).collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>());
        } else if e.spatial.is_some() {
            let mut budget = super::MAX_OVERLAY_CONIC_POINTS;
            let mut view = clip_projection(e, &clips, super::overlay_steps(1.), true, &mut budget)?;
            let mut refinement = None;
            if e.projected_arc.is_some() || e.curve_segments.is_some() {
                let refined =
                    clip_projection(e, &clips, 2 * super::overlay_steps(1.), true, &mut budget)?;
                refinement = Some(json!({
                    "length_xy_delta": (refined.length - view.length).abs(),
                    "area_xy_delta": refined.area.zip(view.area).map(|(a, b)| (a - b).abs()),
                }));
                view = refined;
            }
            result["xclip"] = json!({
                "scope":if model {"model_xy_after_xclip"} else {"paper_xy_after_xclip"},
                "length_xy":view.length,
                "enclosed_area_xy":view.area, "method":"i_overlay_i64",
                "sampled":is_sampled(e), "error_bound":null,
                "refinement":refinement,
            });
            projection = Some(view);
        }
    }
    match action {
        Action::Query { .. } => (),
        Action::Measure if matches!(e.representation, super::spatial::Representation::Dimension) => {
            presentation_detail(file, version, e, &mut result)?;
            if !result["definition"]["measurement"].is_number() {
                return Err("MissingSource: dimension measurement unavailable".into());
            }
            // Angles are not lengths. Even a linear definition can be
            // non-uniformly scaled, so do not claim an exact placed length.
            result["scope"] = json!("dimension_definition_before_placement");
            result["length_xy"] = Value::Null;
            result["length_3d"] = Value::Null;
            result["length_3d_unavailable_reason"] = json!("dimension_not_a_curve");
        }
        Action::Measure if e.hatch_paths.is_some() => {
            result["scope"] = json!(if model { "whole_model_entity_drawing_units" }
                else { "whole_paper_entity_paper_units" });
            let (length, scope, reason) = super::region_area::source_length(e).unwrap_or_else(|| (
                e.hatch_rings().map(|r| super::polyline_perimeter(r, true)).sum(),
                "sampled_source_rings_before_clipping", "hatch_boundary_projection",
            ));
            result["area_xy"] = json!(e.area);
            result["length_xy"] = json!(length);
            result["length_scope"] = json!(scope);
            result["length_3d"] = Value::Null;
            result["length_3d_unavailable_reason"] = json!(reason);
            result["error_bound"] = Value::Null;
        }
        Action::Measure => {
            let (length, method) = length_3d(e, &mut result)?;
            if !length.is_finite() || !e.length.is_finite() {
                return Err("CurveError: non-finite length".into());
            }
            result["length_xy"] = json!(e.length);
            spline_walk_area(e, &mut result);
            result["length_3d"] = json!(length);
            result["method_3d"] = json!(method);
            result["error_bound"] = Value::Null;
            let part = e.spline_map.is_some() && e.sub_id.is_some();
            result["scope"] = if !model {
                json!(if part { "continuous_spline_part_paper_units" } else { "whole_paper_entity_paper_units" })
            } else if part {
                json!("continuous_spline_part_drawing_units")
            } else {
                json!("whole_model_entity_drawing_units")
            };
        }
        Action::Render { out, max_px, render } => {
            if e.spatial.is_none() && e.hatch_paths.is_none() {
                return Err("UnsupportedSource: highlight requires native geometry or a hatch boundary".into());
            }
            if e.hatch_paths.is_some() && !clips.is_empty() {
                return Err("UnsupportedSource: XCLIP hatch highlight unavailable".into());
            }
            result["render"] = render(&HighlightInput {
                entity: e,
                out,
                max_px,
                clipped_paths: projection.as_ref().map(|p| p.paths.as_slice()),
            })?;
            if !model {
                result["render"]["scope"] = json!("isolated_paper_geometry");
            }
        }
    }
    Ok(result)
}

// Per-source XY evidence only. XCLIP never changes the reader geometry or 3D length.
struct ClippedProjection {
    paths: Vec<Vec<[f64; 2]>>,
    area: Option<f64>,
    length: f64,
}

fn model_clips<'a>(
    scene: &'a NormalizedScene,
    e: &'a SceneEntity,
) -> impl Iterator<Item = (usize, &'a super::ActiveClip)> {
    let depth = if scene.model_clips.is_empty() {
        0
    } else {
        e.insert_handle_path.len()
    };
    (1..=depth).filter_map(move |i| {
        scene
            .model_clips
            .get(&e.insert_handle_path[..i])
            .map(|c| (i, c))
    })
}

fn is_sampled(e: &SceneEntity) -> bool {
    e.projected_arc.is_some() || e.curve_segments.is_some() || e.etype == "SPLINE"
}

fn clip_projection(
    e: &SceneEntity,
    clips: &[(usize, &super::ActiveClip)],
    steps: usize,
    interior: bool,
    budget: &mut usize,
) -> Result<ClippedProjection, String> {
    use super::{ClipRule, FillRule, FloatClip, OverlayRule, SingleFloatOverlay};
    use std::borrow::Cow;
    const LIMIT: &str = "ResourceLimit: clip point budget";
    let mut path: Cow<'_, Vec<[f64; 2]>> = if let Some(arc) = e.projected_arc.as_deref() {
        *budget = budget.checked_sub(steps + 1).ok_or(LIMIT)?;
        Cow::Owned(arc.samples(steps, !e.closed).map(|(x, y)| [x, y]).collect())
    } else if let Some(segs) = e.curve_segments.as_deref() {
        let plan = super::OverlaySampling {
            uniform: steps,
            weighted: None,
            estimated: 0,
        };
        *budget = budget.checked_sub(1).ok_or(LIMIT)?;
        if segs.len() > *budget {
            return Err(LIMIT.into());
        }
        let mut path = super::overlay_poly_curve_segments(segs, plan, budget).ok_or(LIMIT)?;
        if !e.closed {
            path.push(*e.points.last().ok_or("EmptyProjection: missing endpoint")?);
        }
        Cow::Owned(path)
    } else {
        *budget = budget
            .checked_sub(e.points.len() + usize::from(e.closed))
            .ok_or(LIMIT)?;
        Cow::Borrowed(&e.points)
    };
    if path.len() < 2 {
        return Err("EmptyProjection: source has no XY path".into());
    }
    if e.closed && path.first() != path.last() {
        let start = path[0];
        path.to_mut().push(start);
    }
    // Clip strokes and interiors independently. Closing a clipped path would
    // count the cut along the filter as part of the original entity.
    let with_area = interior && e.closed_for_area();
    let mut shapes = Vec::new();
    let mut paths = Vec::new();
    for (level, (_, clip)) in clips.iter().enumerate() {
        crate::cache_version::check_cancelled()?;
        let boundary: Vec<_> = clip.ring.0.iter().map(|c| [c.x, c.y]).collect();
        if boundary.len() < 4 || !boundary.iter().flatten().all(|v| v.is_finite()) {
            return Err("InvalidGeometry: unusable XCLIP boundary".into());
        }
        let strokes = if level == 0 { std::slice::from_ref(path.as_ref()) } else { paths.as_slice() };
        if with_area {
            let rule = if clip.inverted { OverlayRule::Difference } else { OverlayRule::Intersect };
            if level == 0 {
                shapes = path.as_ref().overlay_as::<i64>(&boundary, rule, FillRule::EvenOdd);
            } else if !shapes.is_empty() {
                shapes = shapes.overlay_as::<i64>(&boundary, rule, FillRule::EvenOdd);
            }
        }
        if !strokes.is_empty() {
            let rule = ClipRule {
                invert: clip.inverted,
                boundary_included: true,
            };
            // The string overlay merges coincident edges in the same direction.
            // Keep individual traversals independent, including at the next clip.
            paths = if e.projected_arc.as_ref().is_some_and(|a| a.det() != 0.) || e.etype == "LINE"
            {
                strokes.clip_by_as::<i64>(&boundary, FillRule::EvenOdd, rule)
            } else {
                let mut pieces = Vec::new();
                for segment in strokes.iter().flat_map(|p| p.windows(2)) {
                    crate::cache_version::check_cancelled()?;
                    if segment[0] != segment[1] {
                        pieces.extend(segment.clip_by_as::<i64>(
                            &boundary,
                            FillRule::EvenOdd,
                            rule,
                        ));
                    }
                }
                pieces
            };
        }
    }
    if clips.is_empty() {
        paths.push(path.into_owned());
    }
    let length: f64 = paths
        .iter()
        .map(|p| super::polyline_perimeter(p, false))
        .sum();
    let area = with_area.then(|| {
        if clips.is_empty() {
            super::shapes_net_area_local(std::slice::from_ref(&paths))
        } else {
            super::shapes_net_area_local(&shapes)
        }
    });
    if !length.is_finite() || area.is_some_and(|a| !a.is_finite()) {
        return Err("CurveError: non-finite XCLIP measurement".into());
    }
    Ok(ClippedProjection {
        paths,
        length,
        area,
    })
}

#[derive(Debug, Clone, Copy)]
pub struct ClipArea {
    net: f64,
    certainty: super::AreaCertainty,
    scopes: usize,
}

/// Borrow the original area inputs before coincident rows are collapsed.
/// A stitched face has a usable mask only when all its edges agree.
pub(super) fn clip_area<'a>(
    scene: &'a NormalizedScene,
    contours: &[super::AreaContour],
    loops: impl Iterator<Item = (std::ops::Range<usize>, &'a super::LoopOrigins)>,
    original: f64,
    budget: &super::OverlayBudget,
) -> Result<ClipArea, &'static str> {
    use super::{AreaCertainty, PreparedModelRegionContours};
    use std::collections::BTreeMap;
    let mut paths = Vec::with_capacity(contours.len());
    for (range, origins) in loops {
        let mut path = None;
        for &idx in origins
            .contours
            .iter()
            .chain(origins.edges.iter().map(|(_, edge)| &edge.chord[0]))
        {
            let e = scene.entities.get(idx).ok_or("missing_contour_source")?;
            let depth = model_clips(scene, e).last().map_or(0, |(depth, _)| depth);
            let key = &e.insert_handle_path[..depth];
            if path.replace(key).is_some_and(|prior| prior != key) {
                return Err("mixed_clip_edges");
            }
        }
        if range.start != paths.len() || range.end > contours.len() {
            return Err("missing_contour_source");
        }
        paths.resize(range.end, path.ok_or("missing_contour_source")?);
    }
    if paths.len() != contours.len() {
        return Err("missing_contour_source");
    }
    let scopes = paths
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let mut certainty = AreaCertainty::Exact;
    if paths.iter().all(|key| key.is_empty()) {
        return Ok(ClipArea {
            net: original,
            certainty,
            scopes,
        });
    }
    let bounds = contours
        .iter()
        .map(super::area_contour_exact_bbox)
        .collect::<Option<Vec<_>>>()
        .ok_or("invalid_contour_bounds")?;
    let chain = |path: &'a [String]| {
        (1..=path.len()).filter_map(move |d| scene.model_clips.get(&path[..d]).map(|c| (d, c)))
    };
    let unchanged = |i: usize| chain(paths[i]).all(|(_, clip)| clip.contains_box(bounds[i]));
    if (0..paths.len()).all(unchanged) {
        return Ok(ClipArea {
            net: original,
            certainty,
            scopes,
        });
    }
    let mut net = 0.;
    for component in super::partition_disjoint_bbox_components(&bounds, 1e-4) {
        if component.iter().copied().all(unchanged) {
            let (area, _, _, partial, curved) = super::partitioned_area_indices(
                contours,
                component.into_iter(),
                None,
                &mut super::OverlayError::default(),
                budget,
                #[cfg(any(test, feature = "test-probes"))]
                None,
            );
            if partial {
                return Err("clip_area_unavailable");
            }
            if curved {
                certainty = certainty.combine(AreaCertainty::Approximate);
            }
            net += area;
            continue;
        }
        let [ox, oy, _, _] = bounds[component[0]];
        let mut groups = BTreeMap::<&[String], Vec<usize>>::new();
        for i in component {
            groups.entry(paths[i]).or_default().push(i);
        }
        let overlap = groups.len() > 1;
        // An unscoped host contour may be a hole of an INSERT or vice versa.
        if overlap && groups.keys().any(|k| k.is_empty()) {
            return Err("no_common_clip_chain");
        }
        let mut rings = Vec::new();
        let mut remaining = super::MAX_OVERLAY_CONIC_POINTS;
        for (path, indices) in groups {
            if crate::cache_version::check_cancelled().is_err() {
                return Err("cancelled");
            }
            let clips: Vec<_> = chain(path).collect();
            let [x, y, u, v] = indices
                .iter()
                .map(|&i| bounds[i])
                .reduce(super::union_box)
                .ok_or("missing_contour_source")?;
            let prepared = PreparedModelRegionContours {
                contours: indices.iter().map(|&j| &contours[j]).collect(),
                bboxes: indices.iter().map(|&j| bounds[j]).collect(),
                source_approx: indices
                    .iter()
                    .map(|&j| contours[j].5.sampled || (contours[j].4 && contours[j].1.is_none()))
                    .collect(),
                omitted_regions: Vec::new(),
                degraded_reasons: Vec::new(),
                empty_scene: false,
            };
            let mask = vec![[x, y], [u, y], [u, v], [x, v]];
            let region = super::evaluate_region_with_clips(&prepared, &[mask], overlap, &clips);
            let area = region.net_area.ok_or("clip_area_unavailable")?;
            certainty = certainty.combine(region.area_certainty);
            if !overlap {
                net += area;
                continue;
            }
            if region.has_curved_world_contours {
                certainty = certainty.combine(AreaCertainty::Approximate);
            }
            for mut ring in region.net_contours_world {
                remaining = remaining
                    .checked_sub(ring.len())
                    .ok_or("clip_union_point_budget")?;
                for p in &mut ring {
                    p[0] -= ox;
                    p[1] -= oy;
                }
                rings.push(ring);
            }
        }
        if !rings.is_empty() {
            net += super::shapes_net_area_local(&super::union_polygons_i64(&rings));
        }
    }
    Ok(ClipArea {
        net,
        certainty,
        scopes,
    })
}

/// Accumulate the visible counterpart of the existing Model selection in its
/// original order. Never subtract a potentially huge hidden length from a total.
pub struct ModelClipTotals<'a> {
    scene: &'a NormalizedScene,
    region: Option<super::ActiveClip>,
    count: usize,
    sampled: usize,
    length: f64,
    issue: Option<&'static str>,
    budget: usize,
}

impl<'a> ModelClipTotals<'a> {
    pub fn new(
        scene: &'a NormalizedScene,
        policy: super::length::LengthPolicy,
    ) -> Option<Self> {
        if scene.model_clips.is_empty() || !scene.is_model_space {
            return None;
        }
        Some(Self {
            scene,
            count: 0,
            sampled: 0,
            length: 0.,
            issue: None,
            budget: super::MAX_OVERLAY_CONIC_POINTS,
            region: policy.bounds.map(|[x, y, u, v]| {
                super::ActiveClip::new(vec![[x, y], [u, y], [u, v], [x, v]], false)
            }),
        })
    }

    pub fn add(
        &mut self,
        e: &'a SceneEntity,
        contribution: super::length::LengthContribution,
    ) -> Result<(), String> {
        use super::length::LengthReason::*;
        match contribution.reason {
            Occluded | Nonplot | ExcludedType => return Ok(()),
            InvalidLength => self.issue = Some("invalid_input_length"),
            _ => {}
        }
        let mut clips: Vec<_> = model_clips(self.scene, e).collect();
        if clips.is_empty() {
            self.length += contribution.length;
            return Ok(());
        }
        self.count += 1;
        if self.issue.is_some() {
            return Ok(());
        }
        if contribution.reason != Linear || e.points.len() < 2 {
            self.issue = Some("unsupported_clip_geometry");
            return Ok(());
        }
        if let Some(rect) = &self.region {
            clips.push((0, rect));
        }
        let steps = 2 * super::overlay_steps(1.);
        self.sampled += usize::from(is_sampled(e));
        match clip_projection(e, &clips, steps, false, &mut self.budget) {
            Ok(view) => self.length += view.length,
            Err(err) if err.starts_with("ResourceLimit:") => self.issue = Some("clip_point_budget"),
            Err(_) => {
                crate::cache_version::check_cancelled()?;
                self.issue = Some("invalid_clip_projection");
            }
        }
        Ok(())
    }

    pub fn finish(
        self,
        area: Option<Result<ClipArea, &'static str>>,
        scale: f64,
        area_certainty: Option<super::AreaCertainty>,
        incomplete: bool,
    ) -> Result<ModelClipReport, String> {
        let length = self.length * scale;
        let issue = if incomplete || self.scene.truncated {
            Some("incomplete_scene")
        } else if !length.is_finite() {
            Some("invalid_scaled_length")
        } else {
            self.issue
        };
        let mut result = ModelClipReport {
            scope: "selected_model_xy_after_xclip",
            method: "i_overlay_i64",
            clipped_entities: self.count,
            sampled_entities: self.sampled,
            total_linear_length: issue.is_none().then(|| cad_kernel::round_sig12(length)),
            length_unavailable_reason: issue,
            total_net_area: None,
            error_bound: None,
            area_certainty: None,
            area_scope_count: None,
            area_policy: None,
            area_unavailable_reason: None,
        };
        crate::cache_version::check_cancelled()?;
        let reason = match (area_certainty, area) {
            _ if incomplete || self.scene.truncated => "incomplete_scene",
            (Some(base), Some(Ok(view))) if base.is_reliable() => {
                let scaled = view.net * scale * scale;
                if scaled.is_finite() {
                    result.total_net_area = Some(cad_kernel::round_sig12(scaled));
                    result.area_certainty = Some(base.combine(view.certainty));
                    result.area_scope_count = Some(view.scopes);
                    result.area_policy = Some("selected_loops_union_after_per_scope_clipping");
                    return Ok(result);
                }
                "invalid_scaled_area"
            }
            (_, Some(Err(reason))) => reason,
            _ => "incomplete_area",
        };
        result.area_unavailable_reason = Some(reason);
        Ok(result)
    }

    pub fn finish_lengths_only(
        self,
        scale: f64,
        incomplete: bool,
    ) -> Result<ModelClipLengthReport, String> {
        let length = self.length * scale;
        let issue = if incomplete || self.scene.truncated {
            Some("incomplete_scene")
        } else if !length.is_finite() {
            Some("invalid_scaled_length")
        } else {
            self.issue
        };
        crate::cache_version::check_cancelled()?;
        Ok(ModelClipLengthReport {
            scope: "selected_model_xy_after_xclip",
            method: "i_overlay_i64",
            clipped_entities: self.count,
            sampled_entities: self.sampled,
            total_linear_length: issue.is_none().then(|| cad_kernel::round_sig12(length)),
            length_unavailable_reason: issue,
            error_bound: None,
        })
    }
}

/// Strongly-typed post-XCLIP measurement report for full `measure`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelClipReport {
    pub scope: &'static str,
    pub method: &'static str,
    pub clipped_entities: usize,
    pub sampled_entities: usize,
    pub total_linear_length: Option<f64>,
    pub length_unavailable_reason: Option<&'static str>,
    pub total_net_area: Option<f64>,
    pub error_bound: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_certainty: Option<super::AreaCertainty>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_scope_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_policy: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_unavailable_reason: Option<&'static str>,
}

/// Strongly-typed post-XCLIP linear-only report for `measure --only lengths`
/// (omits all area fields by construction).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelClipLengthReport {
    pub scope: &'static str,
    pub method: &'static str,
    pub clipped_entities: usize,
    pub sampled_entities: usize,
    pub total_linear_length: Option<f64>,
    pub length_unavailable_reason: Option<&'static str>,
    pub error_bound: Option<f64>,
}

/// Whether `e` is a native curve, polyline, or hatch entity eligible for isolated highlight rendering.
pub fn is_highlightable(e: &SceneEntity) -> bool {
    if e.hatch_paths.is_some() {
        return true;
    }
    matches!(e.etype.as_str(),
        "LINE" | "ARC" | "CIRCLE" | "ELLIPSE" | "SPLINE" |
        "POLYLINE" | "LWPOLYLINE" | "POLYLINE3D" | "POLYLINE2D")
}

fn highlightable(e: &SceneEntity) -> bool {
    is_highlightable(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{entities::Spline, types::Vector3 as V, CadDocument, EntityType};

    #[test]
    fn structured_proxy_distinguishes_decoded_text_from_its_xy_anchor() {
        use acadrust::entities::{ExtendedEntity, ExtendedEntityData, RemoteTextData};
        let e = EntityType::Extended(ExtendedEntity {
            common: Default::default(),
            data: ExtendedEntityData::RemoteText(RemoteTextData {
                position: V::new(21., 34., 55.), normal: V::new(0., 1., 0.),
                rotation: 0.375, height: 0.25, text: "label".into(),
                style_name: "sample".into(), style_handle: Default::default(), flags: 0,
            }),
        }.into());
        let raw = proxy_definition(&e).unwrap();
        assert_eq!(raw["class_name"], "RTEXT");
        let fields = &raw["decoded_fields"];
        assert_eq!(fields["position"], json!([21., 34., 55.]));
        assert_eq!(fields["normal"], json!([0., 1., 0.]));
        assert_eq!(fields["rotation"], 0.375);
        assert_eq!(fields["height"], 0.25);
        let mut doc = CadDocument::new();
        doc.add_entity(e).unwrap();
        let scene = super::super::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        assert_eq!(scene.entities.len(), 1);
        let row = &scene.entities[0];
        assert_eq!(row.points, [[21., 34.]]);
        assert_eq!(row.rotation_deg, 0.);
        assert!(row.spatial.is_none());
        assert!(!row.closed_for_area());
    }

    #[test]
    fn decoded_mpolygon_keeps_invalid_paths_separate() {
        use acadrust::entities::{BoundaryPath, BoundaryEdge, Hatch, LineEdge};
        let mut h = Hatch::solid();
        h.is_mpolygon = true;
        let mut path = BoundaryPath::external();
        path.add_boundary_handle(acadrust::Handle::new(0x123));
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: acadrust::Vector2::new(3.,4.), end: acadrust::Vector2::new(5.,6.),
        }));
        h.mpolygon_invalid_loops.push(path);
        let row = hatch_boundary(&EntityType::Hatch(h.into())).unwrap();
        assert_eq!(row["paths"], json!([]));
        assert_eq!(row["invalid_loop_count"], 1);
        assert_eq!(row["invalid_paths"][0]["boundary_handles_hex"], json!(["123"]));
        assert_eq!(row["invalid_paths"][0]["edges"][0]["end"], json!([5.,6.]));
    }

    #[test]
    fn clip_boundary_inversion_and_disconnected_strokes() {
        use super::super::ActiveClip;
        let ring = vec![[0., 0.], [2., 0.], [2., 2.], [0., 2.]];
        for inverted in [false, true] {
            let clip = ActiveClip::new(ring.clone(), inverted);
            for (y, length) in [(0., 2.), (1., 2.), (3., 0.)] {
                let e = SceneEntity {
                    points: vec![[-1., y], [4., y]],
                    ..Default::default()
                };
                let projected = clip_projection(&e, &[(1, &clip)], 8, true, &mut 32).unwrap();
                assert_eq!(
                    projected.length,
                    if inverted { 5. - length } else { length }
                );
                if inverted && y == 1. {
                    assert_eq!(projected.paths.len(), 2);
                }
            }
        }
    }

    #[test]
    fn polyline_budget_counts_refined_arc_instead_of_coarse_path() {
        let e = SceneEntity {
            points: vec![[1., 0.], [-1., 0.]],
            curve_segments: Some(Box::new(vec![super::super::PolyCurveSeg::Arc(
                crate::transform::ProjectedArc {
                    center: (0., 0.),
                    u: (1., 0.),
                    v: (0., 1.),
                    start: 0.,
                    sweep: std::f64::consts::PI,
                },
            )])),
            ..Default::default()
        };
        let mut budget = 33;
        let view = clip_projection(&e, &[], 64, false, &mut budget).unwrap();
        assert_eq!(view.paths[0].len(), 33);
        assert_eq!(budget, 0);
        assert!(matches!(clip_projection(&e, &[], 64, false, &mut 32),
            Err(s) if s.starts_with("ResourceLimit:")));
    }

    #[test]
    fn repeated_strokes_survive_nested_clips() {
        use super::super::ActiveClip;
        let outer = ActiveClip::new(vec![[-4., -1.], [4., -1.], [4., 1.], [-4., 1.]], false);
        let inner = ActiveClip::new(vec![[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]], true);
        let e = SceneEntity {
            points: vec![[-5., 0.], [5., 0.], [-5., 0.], [5., 0.]],
            ..Default::default()
        };
        let view = clip_projection(&e, &[(1, &outer), (2, &inner)], 8, true, &mut 32).unwrap();
        assert_eq!(view.length, 18.);
        assert_eq!(view.area, None);
    }

    #[test]
    fn clipped_interior_does_not_fabricate_strokes() {
        use super::super::ActiveClip;
        let outer = SceneEntity {
            points: vec![[-3., -3.], [3., -3.], [3., 3.], [-3., 3.]],
            closed: true,
            ..Default::default()
        };
        for inverted in [false, true] {
            let clip = ActiveClip::new(vec![[0., 0.], [2., 0.], [2., 2.], [0., 2.]], inverted);
            let view = clip_projection(&outer, &[(1, &clip)], 8, true, &mut 32).unwrap();
            assert_eq!(view.length, if inverted { 24. } else { 0. });
            assert_eq!(view.area, Some(if inverted { 32. } else { 4. }));
        }
    }

    fn placed(sp: Spline) -> Vec<SceneEntity> {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Spline(sp)).unwrap();
        super::super::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .unwrap()
            .entities
    }

    #[test]
    fn fitted_stations_keep_boundary_conditions_and_report_actual_displacement() {
        let a = V::new(1., 2., 3.);
        let b = V::new(4., -1., 2.);
        let c = V::new(8., 1., 5.);
        for (kind, expected) in [(0, "fit_chord"), (1, "fit_centripetal"), (2, "fit_uniform")] {
            let mut sp = Spline::from_fit_points(vec![V::ZERO, a, a, b, c]);
            sp.knot_parameterization = kind;
            sp.begin_tangent = V::new(1., 0., 0.);
            let rows = placed(sp);
            let mut result = json!({});
            length_3d(&rows[0], &mut result).unwrap();
            let spline = &result["spline"];
            assert_eq!(spline["basis"], expected);
            let fit = &spline["fit_reconstruction"];
            let start = if kind == 2 { "derivative" } else { "unit_tangent" };
            assert_eq!(fit["boundary"], json!([start, "natural"]));
            assert_eq!(fit["consecutive_duplicates"], 1);
            assert_eq!(fit["station_count"], 4);
            assert_eq!(fit["max_station_residual_3d"], 0.);
            let src = rows[0].spatial.as_ref().unwrap();
            let Geometry::Spline { data } = src.geometry.as_ref() else { panic!() };
            let mut net = data.placed_parts.as_ref().unwrap()[0].clone();
            net[4][2] += 0.25;
            let boundary = rows[0].spline_map.as_ref().unwrap().fit_boundary.unwrap();
            let check = fit_evidence(data, src.matrix(), &net, 4, boundary).unwrap();
            assert_eq!(check["max_station_residual_3d"], 0.25);
            assert!(fit_evidence(data, src.matrix(), &net[..8], 4, boundary).is_err());
        }
        let mut periodic = Spline::from_fit_points(vec![V::ZERO, a, b, c]);
        periodic.flags.closed = true;
        let rows = placed(periodic);
        let mut result = json!({});
        length_3d(&rows[0], &mut result).unwrap();
        let fit = &result["spline"]["fit_reconstruction"];
        assert_eq!(fit["boundary"], json!(["periodic", "periodic"]));
        assert_eq!(fit["appended_closure"], true);
        assert_eq!(fit["station_count"], 4);
    }

    #[test]
    fn implicit_spline_area_requires_native_and_projected_closure() {
        let end = V::ZERO;
        let a = V::new(3., 0., 0.);
        let b = V::new(3., 4., 0.);
        let c = V::new(0., 4., 0.);
        let spline = |points| Spline::from_control_points(1, points);
        let mut rows = placed(spline(vec![end, a, b, c, end]));
        let row = &mut rows[0];
        assert!(!row.closed && row.closed_for_area());
        assert_eq!(row.length, 14.);
        let mut evidence = json!({});
        assert_eq!(length_3d(row, &mut evidence).unwrap().0, 14.);
        assert_eq!(evidence["spline"]["closing_chord_3d"], 0.);
        assert_eq!(clip_projection(row, &[], 8, true, &mut 64).unwrap().area, Some(12.));
        row.spatial = None;
        assert!(!row.closed_for_area());
        for points in [
            vec![end, a, b, c, V::new(0., 0., 1.)],
            vec![end, a, b, c, V::new(1e-12, 0., 0.)],
            vec![end, a, V::new(3., 4., 1.), c, end],
            vec![end, b, c, a, end],
            vec![end, a, b, a, end],
            vec![end, a, b, end, c, end],
        ] {
            assert!(!placed(spline(points))[0].closed_for_area());
        }
        let mut split = spline(vec![end, a, b, end, end, c, b, end]);
        split.knots = vec![0., 0., 1., 2., 3., 3., 4., 5., 6., 6.];
        let parts = placed(split);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|e| !e.closed_for_area()));
    }

    #[test]
    fn public_spline_length_coverage() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixtures/public_dwgs");
        let mut count = 0;
        let mut errors = std::collections::BTreeMap::new();
        let mut max_delta = 0_f64;
        let mut retries = 0;
        let mut max_splits = 0;
        for name in [
            "canteen.dwg",
            "xref_office/new-office-layout-with-xref.dwg",
            "sample_AC1014.dwg",
            "sample_AC1015.dwg",
            "sample_AC1018.dwg",
        ] {
            let file = root.join(name);
            let scene =
                load_or_build_scene_with_rotate(file.to_str().unwrap(), "Model", false).unwrap();
            for row in scene.entities.iter().filter(|r| r.etype == "SPLINE") {
                count += 1;
                let mut result = json!({});
                match length_3d(row, &mut result) {
                    Ok((length, _)) => {
                        assert!(length.is_finite() && length >= 0.);
                        for (key, value) in [("xy", row.length), ("3d", length)] {
                            let pair = &result["length_bounds"][key];
                            let lo = pair[0].as_f64().unwrap();
                            let hi = pair[1].as_f64().unwrap();
                            let eps = 1e-10 * hi.max(value);
                            assert!(lo - eps <= value && value <= hi + eps,
                                "{name} {} {key}: {lo} <= {value} <= {hi}", row.handle_hex);
                        }
                        let splits = result["spline"]["quadrature_splits"].as_u64().unwrap();
                        let spans = result["spline"]["span_count"].as_u64().unwrap();
                        retries += usize::from(splits > spans);
                        max_splits = max_splits.max(splits);
                        max_delta =
                            max_delta.max(result["spline"]["quadrature_delta"].as_f64().unwrap());
                    }
                    Err(err) => {
                        *errors
                            .entry((name, row.handle_hex.clone(), err))
                            .or_insert(0) += 1
                    }
                }
            }
        }
        eprintln!("SPLINE count={count} retries={retries} max_splits={max_splits} max_delta={max_delta:e} errors={errors:?}");
        assert_eq!(count, 3337);
        assert!(errors.is_empty());
    }

    #[test]
    fn vertical_rational_quarter_circle_has_independent_3d_length() {
        let mut sp = Spline::from_control_points(
            2,
            vec![V::new(1., 0., 0.), V::new(1., 0., 1.), V::new(0., 0., 1.)],
        );
        sp.weights = vec![1., std::f64::consts::FRAC_1_SQRT_2, 1.];
        sp.flags.rational = true;
        let rows = placed(sp);
        assert_eq!(rows.len(), 1);
        let mut result = json!({});
        let (length, _) = length_3d(&rows[0], &mut result).unwrap();
        assert!((length - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
        assert!((rows[0].length - 1.).abs() < 1e-12);
        assert_eq!(result["spline"]["closing_chord_3d"], 0.);
        let bounds = &result["length_bounds"];
        assert_eq!(bounds["xy"], json!([1., 1.]));
        assert!(bounds["3d"][0].as_f64().unwrap() < std::f64::consts::FRAC_PI_2);
        assert!(bounds["3d"][1].as_f64().unwrap() > std::f64::consts::FRAC_PI_2);
    }

    #[test]
    fn disconnected_spline_never_measures_the_pen_up_move() {
        let mut sp = Spline::from_control_points(
            1,
            vec![
                V::ZERO,
                V::new(3., 0., 4.),
                V::new(90., 0., 0.),
                V::new(90., 5., 12.),
            ],
        );
        sp.knots = vec![0., 0., 1., 1., 2., 2.];
        let rows = placed(sp);
        assert_eq!(rows.len(), 2);
        for (i, row) in rows.iter().enumerate() {
            let mut result = json!({});
            let (length, _) = length_3d(row, &mut result).unwrap();
            assert!((length - [5., 13.][i]).abs() < 1e-12);
            assert!((row.length - [3., 5.][i]).abs() < 1e-12);
            let bounds = &result["length_bounds"];
            assert_eq!(bounds["xy"], json!(([[3., 3.], [5., 5.]][i])));
            assert_eq!(bounds["3d"], json!(([[5., 5.], [13., 13.]][i])));
            assert_eq!(row.sub_id, Some(format!("span{i}")));
            assert_eq!(row.source_z_bounds(), Some([0., [4., 12.][i]]));
            assert_eq!(row.spatial.as_ref().unwrap().z_bounds(), Some([0., 12.]));
            assert_eq!(result["spline"]["part_index"], i);
            assert_eq!(
                result["spline"]["domain"],
                json!([i as f64, (i + 1) as f64])
            );
        }
    }

    #[test]
    fn closed_spline_reports_added_chord_and_rejects_missing_part() {
        let mut sp =
            Spline::from_control_points(1, vec![V::ZERO, V::new(3., 0., 4.), V::new(3., 4., 4.)]);
        sp.flags.closed = true;
        let mut rows = placed(sp);
        assert_eq!(rows.len(), 1);
        let mut result = json!({});
        let (total, _) = length_3d(&rows[0], &mut result).unwrap();
        assert!((rows[0].length - 12.).abs() < 1e-12);
        assert!((total - (9. + 41_f64.sqrt())).abs() < 1e-12);
        assert_eq!(result["spline"]["closing_chord_3d"], 41_f64.sqrt());
        rows[0].spline_map.as_mut().unwrap().part_index = 1;
        assert_eq!(rows[0].source_z_bounds(), None);
        assert!(length_3d(&rows[0], &mut json!({}))
            .unwrap_err()
            .contains("MissingSource"));
    }
}
