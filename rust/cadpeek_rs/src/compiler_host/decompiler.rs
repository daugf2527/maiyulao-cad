//! In-process CAD decompiler: projects a live `CadDocument` into a clean
//! `{ snapshot_version, units, layers, blocks, entities, code }` payload where `code`
//! is an executable `new cad.Drawing(...)` JavaScript skeleton for round-trip editing.

use crate::scene_ir::NormalizedScene;
use acadrust::{CadDocument, EntityType};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let r = (v * 1_000_000.0).round() / 1_000_000.0;
    let r = if r.abs() < 1e-9 { 0.0 } else { r };
    if (r - r.round()).abs() < 1e-9 && r.abs() < 1e15 {
        format!("{}", r.round() as i64)
    } else {
        let s = format!("{r:.6}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" || trimmed.is_empty() {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

fn decompile_curve_entity(
    e: &EntityType,
    handle: &str,
    layer: &str,
    entities_json: &mut Vec<Value>,
    code: &mut String,
) -> bool {
    let layer_opt = format!("{{ layer: {} }}", js_str(layer));
    match e {
        EntityType::Line(l) => {
            entities_json.push(json!({
                "handle": handle,
                "type": "line",
                "layer": layer,
                "from": [l.start.x, l.start.y],
                "to": [l.end.x, l.end.y],
            }));
            let _ = writeln!(
                code,
                "d.line({}, {}, {}, {}, {});",
                fmt_num(l.start.x),
                fmt_num(l.start.y),
                fmt_num(l.end.x),
                fmt_num(l.end.y),
                layer_opt
            );
            true
        }
        EntityType::Circle(ci) => {
            entities_json.push(json!({
                "handle": handle,
                "type": "circle",
                "layer": layer,
                "center": [ci.center.x, ci.center.y],
                "radius": ci.radius,
            }));
            let _ = writeln!(
                code,
                "d.circle({}, {}, {}, {});",
                fmt_num(ci.center.x),
                fmt_num(ci.center.y),
                fmt_num(ci.radius),
                layer_opt
            );
            true
        }
        EntityType::Arc(ar) => {
            let sdeg = ar.start_angle.to_degrees();
            let edeg = ar.end_angle.to_degrees();
            entities_json.push(json!({
                "handle": handle,
                "type": "arc",
                "layer": layer,
                "center": [ar.center.x, ar.center.y],
                "radius": ar.radius,
                "start_deg": sdeg,
                "end_deg": edeg,
            }));
            let _ = writeln!(
                code,
                "d.arc({}, {}, {}, {}, {}, {});",
                fmt_num(ar.center.x),
                fmt_num(ar.center.y),
                fmt_num(ar.radius),
                fmt_num(sdeg),
                fmt_num(edeg),
                layer_opt
            );
            true
        }
        EntityType::LwPolyline(lp) => {
            let pts: Vec<[f64; 2]> = lp
                .vertices
                .iter()
                .map(|v| [v.location.x, v.location.y])
                .collect();
            entities_json.push(json!({
                "handle": handle,
                "type": "polyline",
                "layer": layer,
                "points": pts,
                "closed": lp.is_closed,
            }));
            let pts_js: Vec<String> = pts
                .iter()
                .map(|p| format!("[{}, {}]", fmt_num(p[0]), fmt_num(p[1])))
                .collect();
            let _ = writeln!(
                code,
                "d.polyline([{}], {{ layer: {}, closed: {} }});",
                pts_js.join(", "),
                js_str(layer),
                lp.is_closed
            );
            true
        }
        _ => false,
    }
}

fn decompile_annotation_or_insert(
    e: &EntityType,
    handle: &str,
    layer: &str,
    entities_json: &mut Vec<Value>,
    code: &mut String,
) {
    match e {
        EntityType::Text(t) => {
            let (x, y) = crate::text_anchor_ocs(t);
            let rot = t.rotation.to_degrees();
            entities_json.push(json!({
                "handle": handle,
                "type": "text",
                "layer": layer,
                "at": [x, y],
                "value": t.value,
                "height": t.height,
                "rotation_deg": rot,
            }));
            let _ = writeln!(
                code,
                "d.text({}, {}, {}, {{ layer: {}, height: {}, rotation: {} }});",
                fmt_num(x),
                fmt_num(y),
                js_str(&t.value),
                js_str(layer),
                fmt_num(t.height),
                fmt_num(rot)
            );
        }
        EntityType::MText(m) => {
            let rot = m.rotation.to_degrees();
            entities_json.push(json!({
                "handle": handle,
                "type": "mtext",
                "layer": layer,
                "at": [m.insertion_point.x, m.insertion_point.y],
                "value": m.value,
                "height": m.height,
                "width": m.rectangle_width,
                "rotation_deg": rot,
            }));
            let _ = writeln!(
                code,
                "d.mtext({}, {}, {}, {{ layer: {}, height: {}, width: {} }});",
                fmt_num(m.insertion_point.x),
                fmt_num(m.insertion_point.y),
                js_str(&m.value),
                js_str(layer),
                fmt_num(m.height),
                fmt_num(m.rectangle_width)
            );
        }
        EntityType::Dimension(d) => {
            if let acadrust::entities::Dimension::Linear(dl) = d.as_ref() {
                let axis = if (dl.rotation.to_degrees().rem_euclid(180.0) - 90.0).abs() < 45.0 {
                    "y"
                } else {
                    "x"
                };
                let offset = if axis == "x" {
                    dl.definition_point.y - dl.second_point.y
                } else {
                    dl.definition_point.x - dl.second_point.x
                };
                entities_json.push(json!({
                    "handle": handle,
                    "type": "dimension",
                    "layer": layer,
                    "from": [dl.first_point.x, dl.first_point.y],
                    "to": [dl.second_point.x, dl.second_point.y],
                    "axis": axis,
                    "offset": offset,
                }));
                let _ = writeln!(
                    code,
                    "d.linearDim([{}, {}], [{}, {}], {{ layer: {}, axis: {}, offset: {} }});",
                    fmt_num(dl.first_point.x),
                    fmt_num(dl.first_point.y),
                    fmt_num(dl.second_point.x),
                    fmt_num(dl.second_point.y),
                    js_str(layer),
                    js_str(axis),
                    fmt_num(offset)
                );
            }
        }
        other => {
            if let Some(ins) = cad_kernel::as_insert(other) {
                let mut attrs: BTreeMap<String, String> = BTreeMap::new();
                for a in &ins.attributes {
                    if !a.tag.is_empty() {
                        attrs.insert(a.tag.clone(), a.value.clone());
                    }
                }
                entities_json.push(json!({
                    "handle": handle,
                    "type": "insert",
                    "layer": layer,
                    "block": ins.block_name,
                    "at": [ins.insert_point.x, ins.insert_point.y],
                    "rotation_deg": ins.rotation.to_degrees(),
                    "scale_x": ins.x_scale(),
                    "scale_y": ins.y_scale(),
                    "attributes": attrs,
                }));
                let _ = writeln!(
                    code,
                    "d.insert({}, {}, {}, {{ layer: {}, rotation: {} }});",
                    js_str(&ins.block_name),
                    fmt_num(ins.insert_point.x),
                    fmt_num(ins.insert_point.y),
                    js_str(layer),
                    fmt_num(ins.rotation.to_degrees())
                );
            }
        }
    }
}

pub(super) fn decompile_document(
    doc: &CadDocument,
    scene: &NormalizedScene,
    snapshot_version: &str,
    include_hidden: bool,
) -> Value {
    let units = scene.units.name.clone();
    let mut layers_json = Vec::new();
    let mut code = String::new();
    let _ = writeln!(code, "const d = new cad.Drawing({{ units: {} }});", js_str(&units));

    for ly in doc.layers.iter() {
        let color = ly.color.index().unwrap_or(7).min(255) as u8;
        let is_hidden = scene.is_layer_hidden(&ly.name);
        layers_json.push(json!({
            "name": ly.name,
            "color": color,
            "frozen": ly.is_frozen(),
            "off": ly.is_off(),
            "hidden": is_hidden,
        }));
        if ly.name != "0" {
            let _ = writeln!(
                code,
                "d.layer({}, {{ color: {} }});",
                js_str(&ly.name),
                color
            );
        }
    }

    let mut blocks_json = Vec::new();
    for br in doc.block_records.iter() {
        if br.is_model_space()
            || br.is_paper_space()
            || br.name.starts_with('*')
            || br.entity_handles.is_empty()
        {
            continue;
        }
        blocks_json.push(json!({
            "name": br.name,
            "entity_count": br.entity_handles.len(),
        }));
    }

    let mut entities_json = Vec::new();
    for e in doc.entities() {
        let c = e.common();
        if c.invisible || (!include_hidden && scene.is_layer_hidden(&c.layer)) {
            continue;
        }
        let handle = format!("{:X}", c.handle.value());
        let layer = scene.layers.canonical_name(&c.layer);
        if !decompile_curve_entity(e, &handle, layer, &mut entities_json, &mut code) {
            decompile_annotation_or_insert(e, &handle, layer, &mut entities_json, &mut code);
        }
    }

    json!({
        "snapshot_version": snapshot_version,
        "units": units,
        "layers": layers_json,
        "blocks": blocks_json,
        "entities": entities_json,
        "code": code,
    })
}
