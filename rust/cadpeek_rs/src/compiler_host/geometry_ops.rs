//! Native 2D polygon/polyline offset and Boolean geometry operators for `compiler_host`.
//!
//! - Closed-polygon offsetting and polygon Boolean ops route through `cad-scene-ir`'s
//!   `i_overlay 9.4` `i64` integer-snap engine (`scene_ir::overlay_ops`), eliminating
//!   self-intersection bowties and preserving precision on large coordinates.
//! - Open-polyline parallel offsetting routes through `cavalier_contours 0.9` with
//!   self-intersection trimming and adaptive arc-bulge sampling.

use crate::scene_ir::{
    boolean_polygons_i_overlay, offset_closed_polygon_i_overlay, OffsetJoinStyle, OverlayPolygon,
    PolygonBoolOp, PolygonOffsetOptions,
};
use crate::CadError;
use cavalier_contours::polyline::{PlineOffsetOptions, PlineSource, PlineSourceMut, Polyline};
use serde_json::{json, Value};

const MAX_COORD_ABS: f64 = 1e12;
const DEFAULT_OPEN_ARC_STEP_RAD: f64 = std::f64::consts::PI / 16.0;

/// JS normalizes boxes and rings into polygons. Recheck the aggregate budget
/// before allocating point buffers, including for direct native calls.
fn place_polygon(value: &Value, remaining: &mut usize) -> Result<OverlayPolygon, CadError> {
    let obj = value
        .as_object()
        .ok_or_else(|| CadError::invalid_args("cad.place expected a polygon"))?;
    if obj
        .keys()
        .any(|key| !matches!(key.as_str(), "exterior" | "holes"))
    {
        return Err(CadError::invalid_args("cad.place unknown polygon field"));
    }
    let holes = match obj.get("holes") {
        None => &[][..],
        Some(Value::Array(holes)) => holes.as_slice(),
        _ => return Err(CadError::invalid_args("cad.place holes must be an array")),
    };
    for ring in obj.get("exterior").into_iter().chain(holes) {
        let points = ring.as_array().filter(|r| r.len() >= 3).ok_or_else(|| {
            CadError::invalid_args("cad.place rings require at least three points")
        })?;
        *remaining = remaining
            .checked_sub(points.len())
            .ok_or_else(|| CadError::invalid_args("cad.place vertex limit exceeded"))?;
        if points
            .iter()
            .any(|p| p.as_array().is_none_or(|xy| xy.len() != 2))
        {
            return Err(CadError::invalid_point("cad.place expected an [x, y] pair"));
        }
    }
    parse_polygon_object(obj, "cad.place polygon")
}

pub(super) fn eval_place(args: &[Value]) -> Result<Value, CadError> {
    use crate::scene_ir::placement::{place_points, PlacementMode, PlacementOptions, MAX_VERTICES};

    let [region, Value::Array(obstacles), Value::Object(opts)] = args else {
        return Err(CadError::invalid_args(
            "cad.place requires region, obstacles and options",
        ));
    };
    if opts
        .keys()
        .any(|k| !matches!(k.as_str(), "mode" | "minSpacing" | "margin" | "count"))
    {
        return Err(CadError::invalid_args("cad.place unknown option"));
    }
    let mode = match opts.get("mode").and_then(Value::as_str) {
        Some("grid") => PlacementMode::Grid,
        Some("boundary") => PlacementMode::Boundary,
        _ => {
            return Err(CadError::invalid_args(
                "cad.place mode must be grid or boundary",
            ))
        }
    };
    let number = |key: &str| {
        opts.get(key)
            .and_then(Value::as_f64)
            .ok_or_else(|| CadError::invalid_args(format!("cad.place {key} must be numeric")))
    };
    let count = opts
        .get("count")
        .map(|value| {
            value
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| CadError::invalid_args("cad.place count must be a positive integer"))
        })
        .transpose()?;
    let options = PlacementOptions {
        mode,
        min_spacing: number("minSpacing")?,
        margin: number("margin")?,
        count,
    };
    let mut remaining = MAX_VERTICES;
    let region = place_polygon(region, &mut remaining)?;
    let mut blocked = Vec::new();
    for obstacle in obstacles {
        blocked.push(place_polygon(obstacle, &mut remaining)?);
    }
    let points = place_points(&region, &blocked, options)?;
    Ok(json!({ "points": points }))
}

/// Bound the numeric copy even for calls made without the JS wrapper.
pub(super) fn eval_match(args: &[Value]) -> Result<Value, CadError> {
    use cad_kernel::matching::{minimum_cost_matching, MAX_MATCH_CELLS};

    let [Value::Array(rows)] = args else {
        return Err(CadError::invalid_args("cad.match requires one cost matrix"));
    };
    let width = rows.first().and_then(Value::as_array).map_or(0, Vec::len);
    if rows.len().saturating_mul(width.max(1)) > MAX_MATCH_CELLS {
        return Err(CadError::invalid_args(format!(
            "cad.match accepts up to {MAX_MATCH_CELLS} rows and cells"
        )));
    }
    let mut costs = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let entries = row.as_array().filter(|r| r.len() == width).ok_or_else(|| {
            CadError::invalid_args("cad.match requires a rectangular cost matrix")
        })?;
        let mut values = Vec::with_capacity(width);
        for (j, value) in entries.iter().enumerate() {
            values.push(value.as_f64().ok_or_else(|| {
                CadError::invalid_args(format!("cad.match costMatrix[{i}][{j}] must be a number"))
            })?);
        }
        costs.push(values);
    }
    let result = minimum_cost_matching(&costs)
        .map_err(|e| CadError::invalid_args(format!("cad.match: {e}")))?;
    serde_json::to_value(result).map_err(|e| CadError::runtime(e.to_string()))
}

/// Entry point for `__cad_native.offsetPolygon(points, delta, opts?)`.
pub(super) fn eval_offset_polygon(args: &[Value]) -> Result<Value, CadError> {
    let raw_input = args.first().ok_or_else(|| {
        CadError::invalid_args("offsetPolygon(points, delta, opts?) requires a points array or {points, bulges}")
    })?;
    let (pts, input_bulges) = if let Some(obj) = raw_input.as_object() {
        let p = parse_point_ring(
            obj.get("points").ok_or_else(|| {
                CadError::invalid_args("offsetPolygon bulge object requires 'points'")
            })?,
            "points",
        )?;
        let bs = obj
            .get("bulges")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|v| v.as_f64().filter(|x| x.is_finite()).unwrap_or(0.0))
                    .collect::<Vec<f64>>()
            });
        (p, bs)
    } else {
        (parse_point_ring(raw_input, "points")?, None)
    };
    let delta = args
        .get(1)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && v.abs() <= MAX_COORD_ABS)
        .ok_or_else(|| {
            CadError::invalid_args(
                "offsetPolygon(points, delta, opts?) requires a finite numeric delta",
            )
        })?;
    let opts_obj = args.get(2).and_then(Value::as_object);
    let closed = opts_obj
        .and_then(|o| o.get("closed"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    if closed && input_bulges.is_none() {
        if pts.len() < 3 {
            return Err(CadError::invalid_args(
                "offsetPolygon with closed=true requires at least 3 points",
            ));
        }
        let offset_opts = parse_offset_options(opts_obj)?;
        let out = offset_closed_polygon_i_overlay(&pts, delta, &offset_opts)?;
        let polys: Vec<Value> = out
            .polygons
            .into_iter()
            .map(|p| json!({ "exterior": p.exterior, "holes": p.holes }))
            .collect();
        return Ok(json!({
            "contours": out.contours,
            "polygons": polys,
            "area": out.area,
            "closed": true,
        }));
    }

    let min_pts = if closed { 3 } else { 2 };
    if pts.len() < min_pts {
        return Err(CadError::invalid_args(
            "offsetPolygon requires at least 2 open points or 3 closed points",
        ));
    }
    let (contours, bulge_contours) =
        offset_bulge_polyline(&pts, input_bulges.as_deref(), closed, delta)?;
    Ok(json!({
        "contours": contours,
        "bulge_contours": bulge_contours,
        "polygons": [],
        "area": 0.0,
        "closed": closed,
    }))
}

/// Entry point for `__cad_native.cubicToBulges(spec, maxError)`.
pub(super) fn eval_cubic_to_bulges(args: &[Value]) -> Result<Value, CadError> {
    use cad_kernel::curves::biarc::{arc_sweep_to_bulge, cubic_to_bulge_segments, quad_to_bulge_segments};
    use kurbo::{CubicBez, Point};

    let spec = args.first().and_then(Value::as_object).ok_or_else(|| {
        CadError::invalid_args("cubicToBulges(spec, maxError) requires a path spec object")
    })?;
    let max_error = args
        .get(1)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| {
            CadError::invalid_args("cubicToBulges(spec, maxError) requires finite positive maxError")
        })?;
    let start = parse_xy(spec.get("start"), "start")?;
    let closed = spec.get("closed").and_then(Value::as_bool).unwrap_or(false);
    let segs = spec
        .get("segments")
        .and_then(Value::as_array)
        .ok_or_else(|| CadError::invalid_args("path spec requires segments array"))?;

    let mut points = vec![start];
    let mut bulges: Vec<f64> = Vec::new();
    let mut cur = start;
    for (idx, seg) in segs.iter().enumerate() {
        let obj = seg.as_object().ok_or_else(|| {
            CadError::invalid_args(format!("segments[{idx}] must be an object"))
        })?;
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "line" => {
                let end = parse_xy(obj.get("to"), "to")?;
                bulges.push(0.0);
                points.push(end);
                cur = end;
            }
            "bulge" => {
                let end = parse_xy(obj.get("to"), "to")?;
                let b = obj.get("bulge").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or_else(|| {
                    CadError::invalid_args(format!("segments[{idx}].bulge must be finite"))
                })?;
                bulges.push(b);
                points.push(end);
                cur = end;
            }
            "arc" => {
                let center = parse_xy(obj.get("center"), "center")?;
                let radius = obj.get("radius").and_then(Value::as_f64).filter(|v| v.is_finite() && *v > 0.0).ok_or_else(|| {
                    CadError::invalid_args(format!("segments[{idx}].radius must be positive"))
                })?;
                let start_deg = obj.get("start_deg").and_then(Value::as_f64).ok_or_else(|| {
                    CadError::invalid_args(format!("segments[{idx}].start_deg required"))
                })?;
                let end_deg = obj.get("end_deg").and_then(Value::as_f64).ok_or_else(|| {
                    CadError::invalid_args(format!("segments[{idx}].end_deg required"))
                })?;
                let ccw = obj.get("ccw").and_then(Value::as_bool).unwrap_or(true);
                let mut sweep = (end_deg - start_deg).to_radians();
                if ccw && sweep <= 0.0 {
                    sweep += std::f64::consts::TAU;
                } else if !ccw && sweep >= 0.0 {
                    sweep -= std::f64::consts::TAU;
                }
                let pieces = (sweep.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
                let step = sweep / (pieces as f64);
                let a0 = start_deg.to_radians();
                for p in 1..=pieces {
                    let a = a0 + step * (p as f64);
                    let end = [center[0] + radius * a.cos(), center[1] + radius * a.sin()];
                    bulges.push(arc_sweep_to_bulge(step));
                    points.push(end);
                    cur = end;
                }
            }
            "quad" => {
                let ctrl = parse_xy(obj.get("ctrl"), "ctrl")?;
                let end = parse_xy(obj.get("to"), "to")?;
                let fitted = quad_to_bulge_segments(cur, ctrl, end, max_error)
                    .map_err(CadError::invalid_args)?;
                for f in fitted {
                    bulges.push(f.bulge);
                    points.push(f.end);
                    cur = f.end;
                }
            }
            "cubic" => {
                let c1 = parse_xy(obj.get("c1"), "c1")?;
                let c2 = parse_xy(obj.get("c2"), "c2")?;
                let end = parse_xy(obj.get("to"), "to")?;
                let cubic = CubicBez::new(
                    Point::new(cur[0], cur[1]),
                    Point::new(c1[0], c1[1]),
                    Point::new(c2[0], c2[1]),
                    Point::new(end[0], end[1]),
                );
                let fitted = cubic_to_bulge_segments(cubic, max_error)
                    .map_err(CadError::invalid_args)?;
                for f in fitted {
                    bulges.push(f.bulge);
                    points.push(f.end);
                    cur = f.end;
                }
            }
            other => {
                return Err(CadError::invalid_args(format!(
                    "unsupported path segment type '{other}' for toBulgePolyline"
                )));
            }
        }
    }
    if closed && points.len() >= 2 && (points[points.len() - 1][0] - points[0][0]).hypot(points[points.len() - 1][1] - points[0][1]) <= max_error * 1e-6 {
        points.pop();
    } else {
        bulges.push(0.0);
    }
    Ok(json!({ "points": points, "bulges": bulges, "closed": closed }))
}

fn parse_xy(val: Option<&Value>, label: &str) -> Result<[f64; 2], CadError> {
    let arr = val.and_then(Value::as_array).filter(|a| a.len() >= 2).ok_or_else(|| {
        CadError::invalid_args(format!("{label} must be [x, y]"))
    })?;
    let x = arr[0].as_f64().filter(|v| v.is_finite()).ok_or_else(|| CadError::invalid_args(format!("{label}[0] must be finite")))?;
    let y = arr[1].as_f64().filter(|v| v.is_finite()).ok_or_else(|| CadError::invalid_args(format!("{label}[1] must be finite")))?;
    Ok([x, y])
}

/// Entry point for `__cad_native.booleanPolygons(op, subject, clip)`.
pub(super) fn eval_boolean_polygons(args: &[Value]) -> Result<Value, CadError> {
    let op_str = args
        .first()
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CadError::invalid_args(
                "booleanPolygons(op, subject, clip) requires op in union|difference|intersection|xor",
            )
        })?;
    let op = parse_bool_op(op_str)?;
    let subj_val = args.get(1).ok_or_else(|| {
        CadError::invalid_args("booleanPolygons(op, subject, clip) requires subject rings")
    })?;
    let clip_val = args.get(2).ok_or_else(|| {
        CadError::invalid_args("booleanPolygons(op, subject, clip) requires clip rings")
    })?;
    let subjects = parse_polygon_collection(subj_val, "subject")?;
    let clips = parse_polygon_collection(clip_val, "clip")?;
    let out = boolean_polygons_i_overlay(op, &subjects, &clips)?;
    let polys: Vec<Value> = out
        .polygons
        .into_iter()
        .map(|p| json!({ "exterior": p.exterior, "holes": p.holes }))
        .collect();
    Ok(json!({
        "polygons": polys,
        "area": out.area,
        "perimeter": out.perimeter,
    }))
}

fn parse_bool_op(raw: &str) -> Result<PolygonBoolOp, CadError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "union" => Ok(PolygonBoolOp::Union),
        "difference" | "diff" => Ok(PolygonBoolOp::Difference),
        "intersection" | "intersect" => Ok(PolygonBoolOp::Intersection),
        "xor" => Ok(PolygonBoolOp::Xor),
        other => Err(CadError::invalid_args(format!(
            "unsupported boolean op '{other}'; expected union, difference, intersection, or xor"
        ))),
    }
}

fn parse_offset_options(
    opts: Option<&serde_json::Map<String, Value>>,
) -> Result<PolygonOffsetOptions, CadError> {
    let mut out = PolygonOffsetOptions::default();
    let Some(o) = opts else {
        return Ok(out);
    };
    if let Some(join_str) = o.get("join").and_then(Value::as_str) {
        out.join = match join_str.trim().to_ascii_lowercase().as_str() {
            "miter" => OffsetJoinStyle::Miter,
            "round" => OffsetJoinStyle::Round,
            "bevel" => OffsetJoinStyle::Bevel,
            other => {
                return Err(CadError::invalid_args(format!(
                    "unsupported offset join '{other}'; expected miter, round, or bevel"
                )));
            }
        };
    }
    if let Some(ml) = o
        .get("miter_limit")
        .or_else(|| o.get("miterLimit"))
        .and_then(Value::as_f64)
    {
        if !ml.is_finite() || ml < 1.0 {
            return Err(CadError::invalid_args(
                "offsetPolygon miter_limit must be a finite number >= 1.0",
            ));
        }
        out.miter_limit = ml;
    }
    if let Some(step_deg) = o
        .get("round_step_deg")
        .or_else(|| o.get("roundStepDeg"))
        .and_then(Value::as_f64)
    {
        if !step_deg.is_finite() || step_deg <= 0.0 {
            return Err(CadError::invalid_args(
                "offsetPolygon round_step_deg must be a positive finite number",
            ));
        }
        out.round_step_rad = step_deg.to_radians();
    }
    Ok(out)
}

fn parse_point(val: &Value, label: &str) -> Result<[f64; 2], CadError> {
    let Some(arr) = val.as_array() else {
        return Err(CadError::invalid_point(format!(
            "{label} must be a finite [x, y] pair"
        )));
    };
    if arr.len() < 2 {
        return Err(CadError::invalid_point(format!(
            "{label} must have at least 2 numeric coordinates"
        )));
    }
    let Some(x) = arr[0].as_f64() else {
        return Err(CadError::invalid_point(format!("{label}[0] must be numeric")));
    };
    let Some(y) = arr[1].as_f64() else {
        return Err(CadError::invalid_point(format!("{label}[1] must be numeric")));
    };
    if !x.is_finite() || !y.is_finite() || x.abs() > MAX_COORD_ABS || y.abs() > MAX_COORD_ABS {
        return Err(CadError::invalid_point(format!(
            "{label} coordinates must be finite and within +/-{MAX_COORD_ABS:.0e}"
        )));
    }
    Ok([x, y])
}

fn parse_point_ring(val: &Value, label: &str) -> Result<Vec<[f64; 2]>, CadError> {
    let Some(arr) = val.as_array() else {
        return Err(CadError::invalid_args(format!(
            "{label} must be an array of [x, y] points"
        )));
    };
    let mut pts = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        pts.push(parse_point(item, &format!("{label}[{idx}]"))?);
    }
    Ok(pts)
}

fn parse_polygon_object(
    obj: &serde_json::Map<String, Value>,
    label: &str,
) -> Result<OverlayPolygon, CadError> {
    let ext_val = obj.get("exterior").ok_or_else(|| {
        CadError::invalid_args(format!("{label} object must contain an 'exterior' ring"))
    })?;
    let exterior = parse_point_ring(ext_val, &format!("{label}.exterior"))?;
    let mut holes = Vec::new();
    if let Some(holes_val) = obj.get("holes") {
        let Some(holes_arr) = holes_val.as_array() else {
            return Err(CadError::invalid_args(format!(
                "{label}.holes must be an array of rings"
            )));
        };
        for (i, h) in holes_arr.iter().enumerate() {
            holes.push(parse_point_ring(h, &format!("{label}.holes[{i}]"))?);
        }
    }
    Ok(OverlayPolygon { exterior, holes })
}

/// The style that fills `boundary_loops`. `boundary_style` wins over `pattern.style`: it is
/// set when the loops are already the resolved fill (a viewport clip), whose holes the
/// authored style would read as boundaries again. `None` for a legacy object with neither.
fn hatch_loops_style(
    hatch_obj: &serde_json::Map<String, Value>,
    label: &str,
) -> Result<Option<acadrust::entities::HatchStyleType>, CadError> {
    use acadrust::entities::HatchStyleType;
    let parse = |s: &str| {
        [HatchStyleType::Normal, HatchStyleType::Outer, HatchStyleType::Ignore]
            .into_iter()
            .find(|&style| s.eq_ignore_ascii_case(crate::entity_geom::hatch::hatch_style_name(style)))
    };
    if let Some(v) = hatch_obj.get("boundary_style").filter(|v| !v.is_null()) {
        return v.as_str().and_then(parse).map(Some).ok_or_else(|| {
            CadError::invalid_args(format!(
                "{label}.hatch.boundary_style must be \"Normal\", \"Outer\" or \"Ignore\", got {v}"
            ))
        });
    }
    Ok(hatch_obj
        .get("pattern")
        .and_then(|p| p.get("style"))
        .and_then(Value::as_str)
        .and_then(parse))
}

fn polygons_from_hatch_obj(
    hatch_obj: &serde_json::Map<String, Value>,
    label: &str,
) -> Result<Vec<OverlayPolygon>, CadError> {
    let loops_arr = hatch_obj
        .get("boundary_loops")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CadError::invalid_args(format!("{label}.hatch must contain a 'boundary_loops' array"))
        })?;
    // Roles describe geometric nesting, independent of which loops actually
    // bound the fill. Keep role/parent parsing for legacy objects without a style.
    let style = hatch_loops_style(hatch_obj, label)?;
    // `points` chords arcs for display. A loop with a `curve` is rebuilt from it as finely as
    // the row's `area` was refined, so the union of one row measures that area. As when the
    // area is refined, either every loop of the HATCH is rebuilt or none is.
    let mut budget = crate::scene_ir::MAX_HATCH_CURVE_POINTS;
    let mut refined = true;
    let mut parsed = Vec::with_capacity(loops_arr.len());
    for (i, item) in loops_arr.iter().enumerate() {
        let Some(lp) = item.as_object() else {
            continue;
        };
        let Some(pts_val) = lp.get("points") else {
            continue;
        };
        let ring = parse_point_ring(pts_val, &format!("{label}.boundary_loops[{i}].points"))?;
        let curve = parse_loop_curve(lp, &format!("{label}.boundary_loops[{i}].curve"))?;
        let fine = match curve {
            Some(curve) if refined => {
                let fine = crate::scene_ir::hatch_curve_ring(&curve, &mut budget);
                refined = fine.is_some();
                fine
            }
            _ => None,
        };
        parsed.push((lp, ring, fine));
    }
    let mut rings = Vec::new();
    let mut holes_by_parent: std::collections::HashMap<u64, Vec<Vec<[f64; 2]>>> =
        std::collections::HashMap::new();
    let mut positive: Vec<(Option<u64>, Vec<[f64; 2]>)> = Vec::new();
    for (lp, ring, fine) in parsed {
        let ring = match fine {
            Some(fine) if refined => fine,
            _ => ring,
        };
        if ring.len() < 3 {
            continue;
        }
        if style.is_some() {
            rings.push(std::borrow::Cow::Owned(ring));
            continue;
        }
        let role = lp.get("role").and_then(Value::as_str).unwrap_or("outer");
        if role == "hole" {
            if let Some(pid) = lp.get("parent_index").and_then(Value::as_u64) {
                holes_by_parent.entry(pid).or_default().push(ring);
            }
        } else {
            let idx = lp.get("index").and_then(Value::as_u64);
            positive.push((idx, ring));
        }
    }
    if let Some(style) = style {
        return crate::scene_ir::hatch_fill_polygons(rings, style);
    }
    Ok(positive
        .into_iter()
        .map(|(idx, exterior)| {
            let holes = idx
                .and_then(|k| holes_by_parent.remove(&k))
                .unwrap_or_default();
            OverlayPolygon { exterior, holes }
        })
        .collect())
}

/// The `curve` of a loop, `None` when it has none. Malformed edges are an error, like
/// malformed `points`.
fn parse_loop_curve(
    lp: &serde_json::Map<String, Value>,
    label: &str,
) -> Result<Option<Vec<crate::entity_geom::hatch::HatchLoopEdge>>, CadError> {
    let Some(raw) = lp.get("curve").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let curve: Vec<crate::entity_geom::hatch::HatchLoopEdge> =
        serde_json::from_value(raw.clone()).map_err(|e| {
            CadError::invalid_args(format!("{label} must be a list of lines and arcs: {e}"))
        })?;
    Ok((!curve.is_empty()).then_some(curve))
}

fn polygons_from_object(
    obj: &serde_json::Map<String, Value>,
    label: &str,
) -> Result<Vec<OverlayPolygon>, CadError> {
    if obj.contains_key("exterior") {
        return Ok(vec![parse_polygon_object(obj, label)?]);
    }
    if let Some(hatch_val) = obj.get("hatch").and_then(Value::as_object) {
        return polygons_from_hatch_obj(hatch_val, label);
    }
    if obj.contains_key("boundary_loops") {
        return polygons_from_hatch_obj(obj, label);
    }
    if obj.get("closed").and_then(Value::as_bool) == Some(true) {
        if let Some(verts) = obj.get("vertices") {
            let exterior = parse_point_ring(verts, &format!("{label}.vertices"))?;
            if exterior.len() >= 3 {
                return Ok(vec![OverlayPolygon {
                    exterior,
                    holes: Vec::new(),
                }]);
            }
        }
    }
    Err(CadError::invalid_args(format!(
        "{label} object must contain 'exterior', 'hatch.boundary_loops', or closed 'vertices'"
    )))
}

/// Accepts:
/// - `[[x, y], ...]` (single ring)
/// - `[[[x, y], ...], ...]` (list of rings)
/// - `{ exterior: [[x, y], ...], holes?: [...] }` (single polygon with holes)
/// - `[{ exterior, holes? }, ...]` (list of polygons with holes)
/// - `EntityInfo` objects with `hatch.boundary_loops` or closed `vertices`
/// - `{ polygons: [...] }` (direct chaining from a prior `booleanPolygons` result)
fn parse_polygon_collection(val: &Value, label: &str) -> Result<Vec<OverlayPolygon>, CadError> {
    if let Some(obj) = val.as_object() {
        if let Some(polys_val) = obj.get("polygons") {
            return parse_polygon_collection(polys_val, &format!("{label}.polygons"));
        }
        return polygons_from_object(obj, label);
    }
    let Some(arr) = val.as_array() else {
        return Err(CadError::invalid_args(format!(
            "{label} must be a ring, ring array, or polygon object"
        )));
    };
    if arr.is_empty() {
        return Ok(Vec::new());
    }
    if is_point_pair(&arr[0]) {
        let ring = parse_point_ring(val, label)?;
        return Ok(vec![OverlayPolygon {
            exterior: ring,
            holes: Vec::new(),
        }]);
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let item_label = format!("{label}[{idx}]");
        if let Some(obj) = item.as_object() {
            out.extend(polygons_from_object(obj, &item_label)?);
        } else {
            let ring = parse_point_ring(item, &item_label)?;
            out.push(OverlayPolygon {
                exterior: ring,
                holes: Vec::new(),
            });
        }
    }
    Ok(out)
}

fn is_point_pair(val: &Value) -> bool {
    val.as_array()
        .is_some_and(|a| a.len() >= 2 && a[0].is_number() && a[1].is_number())
}

/// Parallel offset for open polylines via `cavalier_contours 0.9` with local-origin shift
/// and automatic self-intersection trimming.
///
/// Sign convention matches closed CCW outer normals and legacy `Drawing.offsetPolyline`:
/// `delta > 0` offsets to the right of travel direction `(dy, -dx)`; `delta < 0` to the left.
fn offset_bulge_polyline(
    pts: &[[f64; 2]],
    bulges: Option<&[f64]>,
    closed: bool,
    delta: f64,
) -> Result<(Vec<Vec<[f64; 2]>>, Vec<Value>), CadError> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y] in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let ox = 0.5 * (min_x + max_x);
    let oy = 0.5 * (min_y + max_y);
    let diag = (max_x - min_x).hypot(max_y - min_y).max(delta.abs());
    let eps = (diag * 1e-9).max(1e-9);

    let mut raw = Polyline::new();
    raw.set_is_closed(closed);
    for (i, &[x, y]) in pts.iter().enumerate() {
        let b = bulges.and_then(|bs| bs.get(i)).copied().unwrap_or(0.0);
        raw.add(x - ox, y - oy, b);
    }
    let pline = crate::drawing::geometry::sanitize_bulge_polyline(&raw, eps);
    let n_clean = pline.vertex_count();
    if n_clean < if closed { 3 } else { 2 } {
        return Ok((Vec::new(), Vec::new()));
    }
    if delta.abs() <= eps {
        let world: Vec<[f64; 2]> = (0..n_clean)
            .map(|i| [pline.at(i).x + ox, pline.at(i).y + oy])
            .collect();
        let bvals: Vec<f64> = (0..n_clean)
            .map(|i| if closed || i + 1 < n_clean { pline.at(i).bulge } else { 0.0 })
            .collect();
        let bc = json!({ "points": world, "bulges": bvals, "closed": closed });
        return Ok((vec![world], vec![bc]));
    }

    // `cavalier_contours` uses positive = left of tangent; negate so positive = right of tangent.
    let input_area = if closed { pline.area() } else { 0.0 };
    let offsets = pline.parallel_offset_opt(
        -delta,
        &PlineOffsetOptions {
            handle_self_intersects: true,
            pos_equal_eps: eps,
            offset_dist_eps: eps * 16.0,
            ..Default::default()
        },
    );
    let mut contours = Vec::with_capacity(offsets.len());
    let mut bulge_contours = Vec::with_capacity(offsets.len());
    for raw_off in offsets {
        let off = crate::drawing::geometry::sanitize_bulge_polyline(&raw_off, eps);
        if closed && input_area.abs() > eps * eps && off.area().signum() != input_area.signum() {
            continue;
        }
        if off.vertex_count() >= 2 {
            let n = off.vertex_count();
            let mut bpts = Vec::with_capacity(n);
            let mut bvals = Vec::with_capacity(n);
            for i in 0..n {
                let v = off.at(i);
                bpts.push([v.x + ox, v.y + oy]);
                bvals.push(if closed || i + 1 < n { v.bulge } else { 0.0 });
            }
            bulge_contours.push(json!({ "points": bpts, "bulges": bvals, "closed": closed }));
        }
        let sampled = sample_cavalier_polyline(&off, [ox, oy]);
        if sampled.len() >= 2 {
            contours.push(sampled);
        }
    }
    Ok((contours, bulge_contours))
}

fn sample_cavalier_polyline(pline: &Polyline<f64>, origin: [f64; 2]) -> Vec<[f64; 2]> {
    let n = pline.vertex_count();
    if n < 2 {
        return Vec::new();
    }
    let [ox, oy] = origin;
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(n);
    for i in 0..(n - 1) {
        let v0 = pline.at(i);
        let v1 = pline.at(i + 1);
        out.push([v0.x + ox, v0.y + oy]);
        let (a, b) = ([v0.x, v0.y], [v1.x, v1.y]);
        if let Some(arc) = cad_kernel::curves::bulge_arc(a, b, v0.bulge) {
            let policy = cad_kernel::ArcStepPolicy::MaxAngle {
                rad: DEFAULT_OPEN_ARC_STEP_RAD,
                min: 1,
                max: usize::MAX,
            };
            cad_kernel::curves::emit_bulge_arc_interior(a, b, arc, policy, true, |[x, y]| {
                out.push([x + ox, y + oy]);
            });
        }
    }
    let last = pline.at(n - 1);
    out.push([last.x + ox, last.y + oy]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn place_checks_native_input_before_copying_rings() {
        let polygon = json!({"exterior": [[0, 0], [1, 0], [0, 1]]});
        let opts = json!({"minSpacing": 1, "mode": "grid", "margin": 0});
        let mut budget = 5;
        assert!(place_polygon(&polygon, &mut budget).is_ok());
        assert!(place_polygon(&polygon, &mut budget).is_err());
        let bad = json!({"exterior": [[0, 0, 1], [1, 0], [0, 1]]});
        assert!(eval_place(&[bad, json!([]), opts.clone()]).is_err());
        assert!(eval_place(&[polygon.clone(), json!([null]), opts.clone()]).is_err());
        let mut null_count = opts;
        null_count["count"] = Value::Null;
        assert!(eval_place(&[polygon, json!([]), null_count]).is_err());
    }

    #[test]
    fn match_validates_native_arguments_without_the_js_wrapper() {
        assert!(eval_match(&[]).is_err());
        assert!(eval_match(&[json!([]), json!([])]).is_err());
        for bad in [
            json!(null),
            json!([0]),
            json!([[], [0]]),
            json!([[-1]]),
            json!([[true]]),
            json!([["1"]]),
            json!([[null]]),
        ] {
            assert!(eval_match(&[bad]).is_err());
        }
        let oversized = Value::Array(vec![json!([]); cad_kernel::matching::MAX_MATCH_CELLS + 1]);
        assert!(eval_match(&[oversized]).is_err());
    }

    fn concave_l_shape() -> Value {
        json!([
            [0.0, 0.0],
            [100.0, 0.0],
            [100.0, 40.0],
            [40.0, 40.0],
            [40.0, 100.0],
            [0.0, 100.0]
        ])
    }

    fn dumbbell_shape() -> Value {
        // Two 40x40 squares connected by a thin 10-tall bridge (y in [15, 25]).
        json!([
            [0.0, 0.0],
            [40.0, 0.0],
            [40.0, 15.0],
            [70.0, 15.0],
            [70.0, 0.0],
            [110.0, 0.0],
            [110.0, 40.0],
            [70.0, 40.0],
            [70.0, 25.0],
            [40.0, 25.0],
            [40.0, 40.0],
            [0.0, 40.0]
        ])
    }

    #[test]
    fn offset_concave_l_positive_negative_and_vanish() {
        // Base L area = 100*40 + 40*60 = 6400.
        let l = concave_l_shape();

        let expanded = eval_offset_polygon(&[l.clone(), json!(10.0), json!({ "join": "miter" })])
            .expect("expand L");
        let exp_contours = expanded["contours"].as_array().expect("contours");
        assert_eq!(exp_contours.len(), 1);
        let exp_area = expanded["area"].as_f64().expect("area");
        // Exact miter expansion of 100x100 L-shape with 40 legs by +10:
        // outer box becomes [-10,110]x[-10,110] minus cutout [50,110]x[50,110] = 120^2 - 60^2 = 10800?
        // Actually cutout corner shifts from (40,40) to (50,50): [50,110]x[50,110] = 60*60 = 3600; 14400 - 3600 = 10800.
        assert!(
            (exp_area - 10800.0).abs() < 1e-2,
            "expected expanded L area ~10800, got {exp_area}"
        );

        let inset = eval_offset_polygon(&[l.clone(), json!(-10.0), json!({ "join": "miter" })])
            .expect("inset L");
        let in_contours = inset["contours"].as_array().expect("contours");
        assert_eq!(in_contours.len(), 1);
        let in_area = inset["area"].as_f64().expect("area");
        // Inset by 10: [10,90]x[10,90] minus [30,90]x[30,90] = 80^2 - 60^2 = 2800.
        assert!(
            (in_area - 2800.0).abs() < 1e-2,
            "expected inset L area ~2800, got {in_area}"
        );

        // Over-inset by -25 (> half of 40-wide leg): vanishes cleanly to empty contours.
        let vanished =
            eval_offset_polygon(&[l, json!(-25.0), json!({ "join": "miter" })]).expect("vanish L");
        assert_eq!(
            vanished["contours"].as_array().expect("contours").len(),
            0
        );
        assert_eq!(vanished["area"].as_f64().expect("area"), 0.0);
    }

    #[test]
    fn offset_dumbbell_negative_splits_into_two_islands() {
        let shape = dumbbell_shape();
        // Bridge half-thickness is 5; offsetting by -8 cleanly severs the bridge into two 24x24 squares.
        let split = eval_offset_polygon(&[shape, json!(-8.0), json!({ "join": "miter" })])
            .expect("split dumbbell");
        let contours = split["contours"].as_array().expect("contours");
        assert_eq!(contours.len(), 2, "expected 2 split islands, got {contours:?}");
        let area = split["area"].as_f64().expect("area");
        // Two 24x24 squares = 2 * 576 = 1152.
        assert!(
            (area - 1152.0).abs() < 1.0,
            "expected split area ~1152, got {area}"
        );
    }

    #[test]
    fn offset_join_styles_miter_bevel_round() {
        let sq = json!([[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]]);
        let miter =
            eval_offset_polygon(&[sq.clone(), json!(10.0), json!({ "join": "miter" })]).expect("m");
        let bevel =
            eval_offset_polygon(&[sq.clone(), json!(10.0), json!({ "join": "bevel" })]).expect("b");
        let round =
            eval_offset_polygon(&[sq, json!(10.0), json!({ "join": "round" })]).expect("r");

        assert_eq!(miter["contours"][0].as_array().expect("m").len(), 4);
        assert_eq!(bevel["contours"][0].as_array().expect("b").len(), 8);
        assert!(round["contours"][0].as_array().expect("r").len() > 8);

        let a_miter = miter["area"].as_f64().expect("am");
        let a_round = round["area"].as_f64().expect("ar");
        let a_bevel = bevel["area"].as_f64().expect("ab");
        // Miter: 120*120 = 14400; Round: 10000 + 4000 + pi*100 ≈ 14314; Bevel: 14400 - 4*(0.5*10*10) = 14200.
        assert!((a_miter - 14400.0).abs() < 1e-2);
        assert!((a_bevel - 14200.0).abs() < 1e-2);
        assert!(a_round > a_bevel && a_round < a_miter);
    }

    #[test]
    fn boolean_polygons_union_difference_intersection_xor_exact_areas() {
        let a = json!([[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]]);
        let b = json!([[50.0, 0.0], [150.0, 0.0], [150.0, 100.0], [50.0, 100.0]]);

        let u = eval_boolean_polygons(&[json!("union"), a.clone(), b.clone()]).expect("union");
        let d = eval_boolean_polygons(&[json!("difference"), a.clone(), b.clone()]).expect("diff");
        let i =
            eval_boolean_polygons(&[json!("intersection"), a.clone(), b.clone()]).expect("inter");
        let x = eval_boolean_polygons(&[json!("xor"), a.clone(), b]).expect("xor");

        assert!((u["area"].as_f64().expect("u") - 15000.0).abs() < 1e-3);
        assert!((d["area"].as_f64().expect("d") - 5000.0).abs() < 1e-3);
        assert!((i["area"].as_f64().expect("i") - 5000.0).abs() < 1e-3);
        assert!((x["area"].as_f64().expect("x") - 10000.0).abs() < 1e-3);

        // Punch an interior hole and chain the result directly into another difference.
        let hole = json!([[20.0, 20.0], [80.0, 20.0], [80.0, 80.0], [20.0, 80.0]]);
        let punched = eval_boolean_polygons(&[json!("difference"), a, hole]).expect("punch");
        assert!((punched["area"].as_f64().expect("p") - 6400.0).abs() < 1e-3);
        assert_eq!(
            punched["polygons"][0]["holes"].as_array().expect("holes").len(),
            1
        );

        let cut = json!([[0.0, 0.0], [50.0, 0.0], [50.0, 100.0], [0.0, 100.0]]);
        let chained = eval_boolean_polygons(&[json!("difference"), punched, cut]).expect("chain");
        // Right half of punched square: 6400 / 2 = 3200.
        assert!((chained["area"].as_f64().expect("c") - 3200.0).abs() < 1e-2);
    }

    #[test]
    fn open_polyline_offset_right_and_left() {
        let line = json!([[0.0, 0.0], [100.0, 0.0]]);
        let right = eval_offset_polygon(&[line.clone(), json!(10.0), json!({ "closed": false })])
            .expect("open right");
        let pts = right["contours"][0].as_array().expect("pts");
        assert_eq!(pts.len(), 2);
        assert!((pts[0][1].as_f64().expect("y0") + 10.0).abs() < 1e-4);
        assert!((pts[1][1].as_f64().expect("y1") + 10.0).abs() < 1e-4);

        let left = eval_offset_polygon(&[line, json!(-10.0), json!({ "closed": false })])
            .expect("open left");
        let lpts = left["contours"][0].as_array().expect("lpts");
        assert!((lpts[0][1].as_f64().expect("y0") - 10.0).abs() < 1e-4);
    }
}
