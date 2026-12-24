//! Extended entity decompilation for PR-2/3/4 drafting primitives:
//! `Point`, `Wipeout`, `Ellipse`, `Spline`, `Hatch`, `Leader`, `MultiLeader`, and `Table`.

use acadrust::entities::hatch::{BoundaryEdge, HatchStyleType};
use acadrust::entities::EntityType;
use serde_json::{json, Value};
use std::fmt::Write as _;

use super::decompiler::{
    apply_json_color, fmt_color_opt, fmt_num, js_str, quantize_for_fmt, sanitize_single_line_text,
};

fn fmt_pt(x: f64, y: f64) -> Option<String> {
    let qx = quantize_for_fmt(x)?;
    let qy = quantize_for_fmt(y)?;
    Some(format!("[{}, {}]", fmt_num(qx), fmt_num(qy)))
}

fn fmt_pts(pts: &[[f64; 2]]) -> Option<String> {
    let mut out = Vec::with_capacity(pts.len());
    for &[x, y] in pts {
        out.push(fmt_pt(x, y)?);
    }
    Some(format!("[{}]", out.join(", ")))
}

fn hatch_edge_json(edge: &BoundaryEdge) -> Option<Value> {
    match edge {
        BoundaryEdge::Line(l) => Some(json!({
            "type": "line",
            "from": [l.start.x, l.start.y],
            "to": [l.end.x, l.end.y],
        })),
        BoundaryEdge::CircularArc(a) => Some(json!({
            "type": "arc",
            "center": [a.center.x, a.center.y],
            "radius": a.radius,
            "start_deg": a.start_angle.to_degrees(),
            "end_deg": a.end_angle.to_degrees(),
            "ccw": a.counter_clockwise,
        })),
        BoundaryEdge::EllipticArc(el) => Some(json!({
            "type": "ellipse",
            "center": [el.center.x, el.center.y],
            "major_axis": [el.major_axis_endpoint.x, el.major_axis_endpoint.y],
            "ratio": el.minor_axis_ratio,
            "start_parameter": el.start_angle,
            "end_parameter": el.end_angle,
            "ccw": el.counter_clockwise,
        })),
        BoundaryEdge::Spline(sp) => {
            if !sp.control_points.is_empty() && sp.knots.len() == sp.control_points.len() + sp.degree as usize + 1 {
                let cps: Vec<[f64; 2]> = sp.control_points.iter().map(|p| [p.x, p.y]).collect();
                let mut v = json!({
                    "type": "spline",
                    "degree": sp.degree,
                    "control_points": cps,
                    "knots": sp.knots,
                    "closed": false,
                });
                if sp.rational {
                    let ws: Vec<f64> = sp.control_points.iter().map(|p| p.z).collect();
                    v["weights"] = json!(ws);
                }
                Some(v)
            } else if sp.fit_points.len() >= 2 {
                let fps: Vec<[f64; 2]> = sp.fit_points.iter().map(|p| [p.x, p.y]).collect();
                Some(json!({
                    "type": "spline",
                    "fit_points": fps,
                    "closed": false,
                }))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn hatch_to_js_and_json(
    h: &acadrust::entities::Hatch,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    color: Option<u8>,
) -> Option<(Value, String)> {
    let first = h.paths.first()?;
    let (boundary, is_poly) = if let Some(BoundaryEdge::Polyline(pe)) = first.edges.first() {
        if first.edges.len() != 1 || pe.vertices.len() < 2 {
            return None;
        }
        let mut pts: Vec<[f64; 2]> = pe.vertices.iter().map(|v| [v.x, v.y]).collect();
        let mut bulges: Vec<f64> = pe.vertices.iter().map(|v| v.z).collect();
        if pts.len() >= 2 && pts.first() == pts.last() {
            pts.pop();
            bulges.pop();
        }
        let mut holes = Vec::new();
        let mut hole_bulges = Vec::new();
        for path in h.paths.iter().skip(1) {
            let Some(BoundaryEdge::Polyline(hp)) = path.edges.first() else {
                return None;
            };
            let mut hpts: Vec<[f64; 2]> = hp.vertices.iter().map(|v| [v.x, v.y]).collect();
            let mut hb: Vec<f64> = hp.vertices.iter().map(|v| v.z).collect();
            if hpts.len() >= 2 && hpts.first() == hpts.last() {
                hpts.pop();
                hb.pop();
            }
            holes.push(hpts);
            hole_bulges.push(hb);
        }
        let mut b = json!({ "points": pts });
        if bulges.iter().any(|x| x.abs() > 1e-12) {
            b["bulges"] = json!(bulges);
        }
        if !holes.is_empty() {
            b["holes"] = json!(holes);
            if hole_bulges.iter().flatten().any(|x| x.abs() > 1e-12) {
                b["hole_bulges"] = json!(hole_bulges);
            }
        }
        (b, true)
    } else {
        let mut outer_edges = Vec::with_capacity(first.edges.len());
        for e in &first.edges {
            outer_edges.push(hatch_edge_json(e)?);
        }
        let mut hole_edges = Vec::new();
        for path in h.paths.iter().skip(1) {
            let mut he = Vec::with_capacity(path.edges.len());
            for e in &path.edges {
                he.push(hatch_edge_json(e)?);
            }
            hole_edges.push(he);
        }
        let mut b = json!({ "edges": outer_edges });
        if !hole_edges.is_empty() {
            b["hole_edges"] = json!(hole_edges);
        }
        (b, false)
    };

    let mut opts = json!({
        "layer": safe_layer,
        "pattern": if h.is_solid { "SOLID".to_owned() } else { h.pattern.name.clone() },
        "style": match h.style {
            HatchStyleType::Outer => "outer",
            HatchStyleType::Ignore => "ignore",
            HatchStyleType::Normal => "normal",
        },
        "double": h.is_double,
    });
    if !h.is_solid {
        if h.pattern_scale.is_finite() && h.pattern_scale > 0.0 {
            opts["scale"] = json!(h.pattern_scale);
        }
        if h.pattern_angle.is_finite() {
            opts["angleDeg"] = json!(h.pattern_angle.to_degrees());
        }
        let is_builtin = cad_kernel::hatch_patterns::builtin_pat_lines(&h.pattern.name, 1.0, 0.0).is_some();
        if !is_builtin && !h.pattern.lines.is_empty() {
            let lines: Vec<Value> = h
                .pattern
                .lines
                .iter()
                .map(|ln| {
                    json!({
                        "angle_deg": ln.angle.to_degrees(),
                        "base": [ln.base_point.x, ln.base_point.y],
                        "offset": [ln.offset.x, ln.offset.y],
                        "dashes": ln.dash_lengths,
                    })
                })
                .collect();
            opts["pattern_lines"] = json!(lines);
        }
    }
    if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
        let colors: Vec<Value> = h
            .gradient_color
            .colors
            .iter()
            .map(|c| json!({ "pos": c.value, "aci": c.color.index() }))
            .collect();
        opts["gradient"] = json!({
            "name": h.gradient_color.name,
            "angle_deg": h.gradient_color.angle.to_degrees(),
            "shift": h.gradient_color.shift,
            "colors": colors,
        });
    }
    let mut rec = json!({
        "handle": handle,
        "type": "hatch",
        "layer": raw_layer,
        "pattern": opts["pattern"],
        "is_solid": h.is_solid,
        "style": opts["style"],
        "double": h.is_double,
    });
    if is_poly {
        rec["points"] = boundary["points"].clone();
        if let Some(bs) = boundary.get("bulges") {
            rec["bulges"] = bs.clone();
        }
        if let Some(hs) = boundary.get("holes") {
            rec["holes"] = hs.clone();
        }
    } else {
        rec["edges"] = boundary["edges"].clone();
        if let Some(he) = boundary.get("hole_edges") {
            rec["hole_edges"] = he.clone();
        }
    }
    if let Some(c) = color {
        opts["color"] = json!(c);
    }
    let line = format!("d.hatch({boundary}, {opts});");
    Some((rec, line))
}

fn emit_ellipse(
    el: &acadrust::entities::Ellipse,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    color: Option<u8>,
) -> Option<(Value, String)> {
    let center = fmt_pt(el.center.x, el.center.y)?;
    let major = fmt_pt(el.major_axis.x, el.major_axis.y)?;
    let ratio = quantize_for_fmt(el.minor_axis_ratio)?;
    if ratio <= 0.0 || ratio > 1.0 {
        return None;
    }
    let sp = quantize_for_fmt(el.start_parameter)?;
    let ep = quantize_for_fmt(el.end_parameter)?;
    let rec = json!({
        "handle": handle,
        "type": "ellipse",
        "layer": raw_layer,
        "center": [el.center.x, el.center.y],
        "axis": [el.major_axis.x, el.major_axis.y],
        "ratio": el.minor_axis_ratio,
        "start_parameter": el.start_parameter,
        "end_parameter": el.end_parameter,
    });
    let line = format!(
        "d.ellipse({center}, {major}, {}, {{ layer: {}, startParamRad: {}, endParamRad: {}{} }});",
        fmt_num(ratio),
        js_str(safe_layer),
        fmt_num(sp),
        fmt_num(ep),
        fmt_color_opt(color)
    );
    Some((rec, line))
}

fn emit_spline(
    sp: &acadrust::entities::Spline,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    color: Option<u8>,
) -> Option<(Value, String)> {
    if !sp.control_points.is_empty()
        && sp.degree >= 1
        && sp.knots.len() == sp.control_points.len() + (sp.degree as usize) + 1
    {
        let cps: Vec<[f64; 2]> = sp.control_points.iter().map(|p| [p.x, p.y]).collect();
        let cps_js = fmt_pts(&cps)?;
        let mut opts = json!({
            "degree": sp.degree,
            "knots": sp.knots,
            "closed": sp.flags.closed,
            "periodic": sp.flags.periodic,
            "layer": safe_layer,
        });
        if let Some(c) = color {
            opts["color"] = json!(c);
        }
        let mut rec = json!({
            "handle": handle,
            "type": "spline",
            "layer": raw_layer,
            "degree": sp.degree,
            "control_points": cps,
            "knots": sp.knots,
            "closed": sp.flags.closed,
            "periodic": sp.flags.periodic,
        });
        if sp.flags.rational && sp.weights.len() == sp.control_points.len() {
            opts["weights"] = json!(sp.weights);
            rec["weights"] = json!(sp.weights);
        }
        let line = format!("d.splineControl({cps_js}, {opts});");
        return Some((rec, line));
    }
    if sp.fit_points.len() >= 2 {
        let fps: Vec<[f64; 2]> = sp.fit_points.iter().map(|p| [p.x, p.y]).collect();
        let fps_js = fmt_pts(&fps)?;
        let rec = json!({
            "handle": handle,
            "type": "spline",
            "layer": raw_layer,
            "fit_points": fps,
            "closed": sp.flags.closed,
        });
        let mut opts = json!({ "closed": sp.flags.closed, "layer": safe_layer });
        if let Some(c) = color {
            opts["color"] = json!(c);
        }
        return Some((rec, format!("d.splineFit({fps_js}, {opts});")));
    }
    None
}

/// Try to decompile extended drafting entities into JS + JSON.
/// Returns `Ok(true)` if emitted, `Ok(false)` if not handled here, or `Err(reason)` to skip.
pub(super) fn try_emit_extended(
    e: &EntityType,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    color: Option<u8>,
    entities_json: &mut Option<Vec<Value>>,
    code: &mut String,
) -> Result<bool, &'static str> {
    let color_opt = fmt_color_opt(color);
    let emitted: Option<(Value, String)> = match e {
        EntityType::Point(p) => {
            let pt = fmt_pt(p.location.x, p.location.y).ok_or("Point(invalid)")?;
            Some((
                json!({ "handle": handle, "type": "point", "layer": raw_layer, "at": [p.location.x, p.location.y] }),
                format!("d.point({pt}, {{ layer: {}{color_opt} }});", js_str(safe_layer)),
            ))
        }
        EntityType::Wipeout(w) => {
            let mut pts: Vec<[f64; 2]> = w
                .world_boundary_vertices()
                .into_iter()
                .map(|v| [v.x, v.y])
                .collect();
            if pts.len() >= 2 && pts.first() == pts.last() {
                pts.pop();
            }
            if pts.len() < 3 {
                return Err("Wipeout(degenerate)");
            }
            let pts_js = fmt_pts(&pts).ok_or("Wipeout(invalid)")?;
            Some((
                json!({ "handle": handle, "type": "wipeout", "layer": raw_layer, "points": pts }),
                format!("d.wipeout({pts_js}, {{ layer: {}{color_opt} }});", js_str(safe_layer)),
            ))
        }
        EntityType::Ellipse(el) => Some(emit_ellipse(el, handle, raw_layer, safe_layer, color).ok_or("Ellipse(invalid)")?),
        EntityType::Spline(sp) => Some(emit_spline(sp, handle, raw_layer, safe_layer, color).ok_or("Spline(unsupported)")?),
        EntityType::Hatch(h) => Some(hatch_to_js_and_json(h, handle, raw_layer, safe_layer, color).ok_or("Hatch(unsupported)")?),
        EntityType::Leader(l) => {
            if l.vertices.len() < 2 {
                return Err("Leader(degenerate)");
            }
            let pts: Vec<[f64; 2]> = l.vertices.iter().map(|v| [v.x, v.y]).collect();
            let pts_js = fmt_pts(&pts).ok_or("Leader(invalid)")?;
            Some((
                json!({ "handle": handle, "type": "leader", "layer": raw_layer, "points": pts, "arrow": l.arrow_enabled }),
                format!(
                    "d.leader({pts_js}, {{ layer: {}, arrow: {}{color_opt} }});",
                    js_str(safe_layer),
                    l.arrow_enabled
                ),
            ))
        }
        EntityType::MultiLeader(ml) => {
            let root = ml.context.leader_roots.first().ok_or("MultiLeader(no_root)")?;
            let tips: Vec<[f64; 2]> = root
                .lines
                .iter()
                .filter_map(|ln| ln.points.first().map(|p| [p.x, p.y]))
                .collect();
            if tips.is_empty() {
                return Err("MultiLeader(no_tips)");
            }
            let text = sanitize_single_line_text(&ml.context.text_string)
                .ok_or("MultiLeader(invalid_text)")?;
            let at = [ml.context.content_base_point.x, ml.context.content_base_point.y];
            let h = quantize_for_fmt(ml.context.text_height).filter(|&v| v > 0.0).ok_or("MultiLeader(invalid_height)")?;
            let tips_js = fmt_pts(&tips).ok_or("MultiLeader(invalid)")?;
            let at_js = fmt_pt(at[0], at[1]).ok_or("MultiLeader(invalid)")?;
            Some((
                json!({
                    "handle": handle,
                    "type": "multileader",
                    "layer": raw_layer,
                    "points": tips,
                    "at": at,
                    "value": text,
                    "height": h,
                }),
                format!(
                    "d.multileader({tips_js}, {at_js}, {}, {{ layer: {}, height: {}{color_opt} }});",
                    js_str(&text),
                    js_str(safe_layer),
                    fmt_num(h)
                ),
            ))
        }
        EntityType::Table(tb) => {
            let nrows = tb.rows.len();
            let ncols = tb.columns.len();
            if nrows == 0 || ncols == 0 {
                return Err("Table(empty)");
            }
            let mut cells = Vec::with_capacity(nrows);
            for r in 0..nrows {
                let mut row = Vec::with_capacity(ncols);
                for c in 0..ncols {
                    row.push(tb.cell_text(r, c).unwrap_or("").to_owned());
                }
                cells.push(row);
            }
            let widths: Vec<f64> = tb.columns.iter().map(|c| c.width.max(1.0)).collect();
            let row_h = tb.rows.first().map(|r| r.height).filter(|&h| h > 0.0).unwrap_or(1.0);
            let at = [tb.insertion_point.x, tb.insertion_point.y];
            let at_js = fmt_pt(at[0], at[1]).ok_or("Table(invalid)")?;
            let cells_json = json!(cells);
            let mut opts = json!({
                "layer": safe_layer,
                "row_height": row_h,
                "column_widths": widths,
            });
            if let Some(c) = color {
                opts["color"] = json!(c);
            }
            Some((
                json!({
                    "handle": handle,
                    "type": "table",
                    "layer": raw_layer,
                    "at": at,
                    "cells": cells_json,
                    "row_height": row_h,
                    "column_widths": widths,
                }),
                format!("d.table({at_js}, {cells_json}, {opts});"),
            ))
        }
        _ => None,
    };
    let Some((mut rec, line)) = emitted else {
        return Ok(false);
    };
    apply_json_color(&mut rec, color);
    if let Some(list) = entities_json.as_mut() {
        list.push(rec);
    }
    let _ = writeln!(code, "{line}");
    Ok(true)
}

pub(super) fn decompile_angular_3pt_dim(
    da: &acadrust::entities::DimensionAngular3Pt,
    handle: &str,
    layer: &str,
    color: Option<u8>,
    entities_json: &mut Vec<Value>,
    code: &mut String,
) -> bool {
    let v = da.angle_vertex;
    let p1 = da.first_point;
    let p2 = da.second_point;
    let arc_pt = da.definition_point;
    let offset = (arc_pt.x - v.x).hypot(arc_pt.y - v.y);
    let mut rec = json!({
        "handle": handle,
        "type": "dimension",
        "subtype": "angular",
        "layer": layer,
        "vertex": [v.x, v.y],
        "from": [p1.x, p1.y],
        "to": [p2.x, p2.y],
        "dim_line_point": [arc_pt.x, arc_pt.y],
        "offset": offset,
    });
    apply_json_color(&mut rec, color);
    entities_json.push(rec);
    if !offset.is_finite() || offset <= 1e-9 {
        return false;
    }
    let _ = writeln!(
        code,
        "d.raw({{ type: \"dimension\", mode: \"angular\", layer: {}, vertex: [{}, {}], from: [{}, {}], to: [{}, {}], offset: {}{} }});",
        js_str(layer),
        fmt_num(v.x),
        fmt_num(v.y),
        fmt_num(p1.x),
        fmt_num(p1.y),
        fmt_num(p2.x),
        fmt_num(p2.y),
        fmt_num(offset),
        fmt_color_opt(color),
    );
    true
}
