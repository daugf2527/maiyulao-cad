//! Native pure-Rust JSON-RPC 2.0 `stdio` MCP server for `maiyulao-cad`.
//!
//! Protocol contract:
//! - Reads newline-delimited JSON-RPC 2.0 requests from `stdin`.
//! - Writes valid JSON-RPC 2.0 responses strictly to `stdout` (one JSON object per line).
//! - Any diagnostics or non-protocol notices go exclusively to `stderr`.

use crate::batch_frames::{
    batch_catalog_rs, detect_frames_rs, search_catalog_rs, split_frames_export_rs,
};
use crate::render::{render_file_ex, render_file_with_revclouds};
use crate::tiles::generate_tiles_rs;
use crate::topology::{audit_impl, diff_impl, frames_impl};
use crate::{inspect_impl, InspectOutput, CORE_VERSION};
use regex::RegexBuilder;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_INSPECT_MAX_TEXTS: usize = 120;
const DEFAULT_TEXT_ROWS_BYTE_BUDGET: usize = 24_000;
const DEFAULT_SEARCH_LIMIT: usize = 100;

/// Encode raw bytes as standard RFC 4648 base64 (zero external dependencies).
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop until EOF.
pub fn run_mcp_stdio_server() -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("MCP stdin read failed: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_mcp_message(trimmed) {
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| format!("MCP stdout write failed: {e}"))?;
            writer
                .write_all(b"\n")
                .map_err(|e| format!("MCP stdout newline failed: {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("MCP stdout flush failed: {e}"))?;
        }
    }
    Ok(())
}

/// Process a single JSON-RPC 2.0 message line and return an optional JSON response string.
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message(raw_line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(raw_line) {
        Ok(v) => v,
        Err(e) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {e}"),
            ));
        }
    };

    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let id_opt = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
        return id_opt.map(|id| jsonrpc_error(id, -32600, "Invalid Request: missing 'method'"));
    };

    if method.starts_with("notifications/") || id_opt.is_none() {
        return None;
    }

    let id = id_opt.unwrap_or(Value::Null);
    let params = obj.get("params");

    match method {
        "initialize" => Some(jsonrpc_ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "maiyulao-cad",
                    "version": CORE_VERSION
                }
            }),
        )),
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(
            id,
            json!({
                "tools": mcp_tool_definitions()
            }),
        )),
        "tools/call" => Some(handle_tools_call(id, params)),
        _ => Some(jsonrpc_error(
            id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }))
    .unwrap_or_else(|e| {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32603,\"message\":\"Serialize error: {e}\"}}}}"
        )
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    }))
    .unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"Internal error\"}}"
            .to_string()
    })
}

fn handle_tools_call(id: Value, params: Option<&Value>) -> String {
    let Some(p) = params.and_then(|v| v.as_object()) else {
        return jsonrpc_error(id, -32602, "Invalid params: expected object");
    };
    let Some(tool_name) = p.get("name").and_then(|v| v.as_str()) else {
        return jsonrpc_error(id, -32602, "Invalid params: missing tool 'name'");
    };
    let empty_args = Value::Object(serde_json::Map::new());
    let args = p.get("arguments").unwrap_or(&empty_args);

    let outcome = catch_unwind(AssertUnwindSafe(|| dispatch_tool(tool_name, args)));
    let res = match outcome {
        Ok(r) => r,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "Unexpected internal panic during tool execution".to_string()
            };
            Err(format!("InternalPanic: {msg}"))
        }
    };

    match res {
        Ok((json_val, image_bytes)) => {
            let text_payload = serde_json::to_string(&json_val).unwrap_or_else(|e| {
                serde_json::to_string(&json!({
                    "ok": false,
                    "error_code": "SERIALIZE_ERROR",
                    "message": format!("Failed serializing tool output: {e}")
                }))
                .unwrap_or_default()
            });
            let mut content = vec![json!({
                "type": "text",
                "text": text_payload
            })];
            if let Some(bytes) = image_bytes {
                content.push(json!({
                    "type": "image",
                    "data": base64_encode(&bytes),
                    "mimeType": "image/jpeg"
                }));
            }
            jsonrpc_ok(
                id,
                json!({
                    "content": content,
                    "isError": false
                }),
            )
        }
        Err(err_msg) => {
            let error_code = classify_mcp_error(&err_msg);
            let err_payload = serde_json::to_string(&json!({
                "ok": false,
                "error_code": error_code,
                "message": err_msg
            }))
            .unwrap_or_else(|_| "{\"ok\":false,\"error_code\":\"RUNTIME_ERROR\"}".to_string());
            jsonrpc_ok(
                id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": err_payload
                    }],
                    "isError": true
                }),
            )
        }
    }
}

fn dispatch_tool(name: &str, args: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    match name {
        "cad_inspect" => tool_cad_inspect(args).map(|v| (v, None)),
        "cad_search" => tool_cad_search(args).map(|v| (v, None)),
        "cad_crop" => tool_cad_crop(args),
        "cad_frames" => tool_cad_frames(args).map(|v| (v, None)),
        "cad_batch" => tool_cad_batch(args).map(|v| (v, None)),
        "cad_audit" => tool_cad_audit(args).map(|v| (v, None)),
        "cad_diff" => tool_cad_diff(args).map(|v| (v, None)),
        "cad_tile" => tool_cad_tile(args).map(|v| (v, None)),
        "cad_health" => tool_cad_health(args).map(|v| (v, None)),
        _ => Err(format!("UnknownTool: '{name}'")),
    }
}

// ---------------------------------------------------------------------------
// Argument extraction helpers
// ---------------------------------------------------------------------------

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("InvalidArgs: missing required string argument '{key}'"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn opt_u32(args: &Value, key: &str, default: u32) -> u32 {
    args.get(key)
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(default)
}

fn opt_usize(args: &Value, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(default)
}

fn opt_f64(args: &Value, key: &str, default: f64) -> f64 {
    args.get(key)
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .unwrap_or(default)
}

fn parse_bbox_value(val: &Value) -> Result<(f64, f64, f64, f64), String> {
    if let Some(s) = val.as_str() {
        let parts: Vec<&str> = s.split(',').map(|x| x.trim()).collect();
        if parts.len() != 4 {
            return Err(format!(
                "InvalidBBox: expected 4 comma-separated numbers, got '{s}'"
            ));
        }
        let x0: f64 = parts[0]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[0]))?;
        let y0: f64 = parts[1]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[1]))?;
        let x1: f64 = parts[2]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[2]))?;
        let y1: f64 = parts[3]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[3]))?;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err("InvalidBBox: coordinates must be finite".to_string());
        }
        return Ok((x0, y0, x1, y1));
    }
    if let Some(arr) = val.as_array() {
        if arr.len() != 4 {
            return Err(format!(
                "InvalidBBox: expected 4-element array, got length {}",
                arr.len()
            ));
        }
        let x0 = arr[0]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 0 must be a number".to_string())?;
        let y0 = arr[1]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 1 must be a number".to_string())?;
        let x1 = arr[2]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 2 must be a number".to_string())?;
        let y1 = arr[3]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 3 must be a number".to_string())?;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err("InvalidBBox: coordinates must be finite".to_string());
        }
        return Ok((x0, y0, x1, y1));
    }
    Err("InvalidBBox: expected 'xmin,ymin,xmax,ymax' string or [xmin,ymin,xmax,ymax] array".to_string())
}

fn classify_mcp_error(msg: &str) -> &'static str {
    let low = msg.to_ascii_lowercase();
    if msg.contains("UnknownTool:") {
        "UNKNOWN_TOOL"
    } else if msg.contains("InvalidArgs:") {
        "INVALID_ARGS"
    } else if msg.contains("FileNotFound")
        || low.contains("does not exist")
        || low.contains("no such file")
        || low.contains("not found:")
    {
        "FILE_NOT_FOUND"
    } else if msg.contains("InvalidBBox") {
        "INVALID_BBOX"
    } else if msg.contains("EmptyFile")
        || low.contains("empty drawing")
        || low.contains("no drawable bounding box")
        || low.contains("no layouts found")
    {
        "EMPTY_DRAWING"
    } else if msg.contains("Unsupported extension")
        || msg.contains("UnsupportedTileFormat")
        || msg.contains("UnsupportedEPSG")
        || low.contains("unsupported")
    {
        "UNSUPPORTED_FORMAT"
    } else if msg.contains("DwgReadError")
        || msg.contains("DxfReadError")
        || msg.contains("Invalid regex")
        || low.contains("parse")
    {
        "PARSE_ERROR"
    } else {
        "RUNTIME_ERROR"
    }
}

// ---------------------------------------------------------------------------
// 9 High-Cohesion MCP Tool Implementations
// ---------------------------------------------------------------------------

fn truncate_json_array(val: Option<&mut Value>, cap: usize) -> (usize, bool) {
    let Some(Value::Array(arr)) = val else {
        return (0, false);
    };
    let total = arr.len();
    if total > cap {
        arr.truncate(cap);
        (total, true)
    } else {
        (total, false)
    }
}

fn cap_text_rows_byte_budget(val: Option<&mut Value>, max_bytes: usize) -> bool {
    let Some(Value::Array(arr)) = val else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    let current_bytes = serde_json::to_string(arr).map(|s| s.len()).unwrap_or(0);
    if current_bytes <= max_bytes {
        return false;
    }
    let mut kept = 0usize;
    let mut acc_bytes = 2usize;
    for item in arr.iter() {
        let item_len = serde_json::to_string(item).map(|s| s.len() + 1).unwrap_or(64);
        if kept > 0 && acc_bytes + item_len > max_bytes {
            break;
        }
        acc_bytes += item_len;
        kept += 1;
    }
    arr.truncate(kept.max(1));
    true
}

fn format_compact_inspect(
    res: &InspectOutput,
    fields: Option<&str>,
    max_texts: usize,
    include_entities: bool,
) -> Value {
    let mut val = serde_json::to_value(res).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        let entity_rows_total = res.entity_rows.len();
        let entity_rows_omitted = !include_entities;
        if entity_rows_omitted {
            obj.remove("entity_rows");
        }

        let (texts_total, texts_truncated) =
            truncate_json_array(obj.get_mut("texts"), max_texts);
        let (dims_total, dims_truncated) = truncate_json_array(obj.get_mut("dims"), max_texts);
        let (text_rows_total, mut text_rows_truncated) =
            truncate_json_array(obj.get_mut("text_rows"), max_texts);
        if max_texts <= 150
            && cap_text_rows_byte_budget(obj.get_mut("text_rows"), DEFAULT_TEXT_ROWS_BYTE_BUDGET)
        {
            text_rows_truncated = true;
        }

        obj.insert("ok".into(), Value::Bool(true));
        obj.insert("summary_mode".into(), Value::Bool(true));
        obj.insert("texts_total".into(), json!(texts_total));
        obj.insert("texts_truncated".into(), json!(texts_truncated));
        obj.insert("dims_total".into(), json!(dims_total));
        obj.insert("dims_truncated".into(), json!(dims_truncated));
        obj.insert("text_rows_total".into(), json!(text_rows_total));
        obj.insert("text_rows_truncated".into(), json!(text_rows_truncated));
        obj.insert("entity_rows_total".into(), json!(entity_rows_total));
        obj.insert("entity_rows_omitted".into(), json!(entity_rows_omitted));

        if let Some(csv) = fields {
            let wanted: HashSet<&str> = csv
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if !wanted.is_empty() {
                obj.retain(|k, _| k == "ok" || wanted.contains(k.as_str()));
            }
        }
    }
    val
}

fn tool_cad_inspect(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let fields = opt_str(args, "fields");
    let max_texts = opt_usize(args, "max_texts", DEFAULT_INSPECT_MAX_TEXTS);
    let include_entities = opt_bool(args, "include_entities", false);

    let res = inspect_impl(file, layout, !no_rotate)?;
    Ok(format_compact_inspect(
        &res,
        fields,
        max_texts,
        include_entities,
    ))
}

#[derive(Serialize)]
struct McpSearchHit {
    source: &'static str,
    text: String,
    x: f64,
    y: f64,
    layer: String,
    suggested_bbox: [f64; 4],
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn tool_cad_search(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let pattern = req_str(args, "pattern")?;
    let is_regex = opt_bool(args, "regex", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let limit = opt_usize(args, "limit", DEFAULT_SEARCH_LIMIT).max(1);

    let res = inspect_impl(file, layout, !no_rotate)?;
    let span = res
        .bbox
        .as_ref()
        .map(|b| (b.width.max(b.height) * 0.08).max(50.0))
        .unwrap_or(500.0);

    let re = if is_regex {
        Some(
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("Invalid regex: {e}"))?,
        )
    } else {
        None
    };
    let needle_l = pattern.to_lowercase();
    let matches = |s: &str| -> bool {
        if let Some(ref r) = re {
            r.is_match(s)
        } else {
            s.to_lowercase().contains(&needle_l)
        }
    };

    let mut hits: Vec<McpSearchHit> = Vec::new();
    for t in &res.texts {
        if matches(&t.text) {
            hits.push(McpSearchHit {
                source: "TEXT",
                text: t.text.clone(),
                x: round2(t.x),
                y: round2(t.y),
                layer: t.layer.clone(),
                suggested_bbox: [
                    round2(t.x - span),
                    round2(t.y - span),
                    round2(t.x + span),
                    round2(t.y + span),
                ],
            });
        }
    }
    for vl in &res.vertical_labels {
        if matches(&vl.text) {
            hits.push(McpSearchHit {
                source: "VERTICAL_LABEL",
                text: vl.text.clone(),
                x: round2(vl.x),
                y: round2(vl.y),
                layer: vl.layer.clone(),
                suggested_bbox: [
                    round2(vl.x - span),
                    round2(vl.y - span),
                    round2(vl.x + span),
                    round2(vl.y + span),
                ],
            });
        }
    }
    for d in &res.dims {
        if matches(&d.shown) {
            hits.push(McpSearchHit {
                source: "DIM",
                text: d.shown.clone(),
                x: round2(d.x),
                y: round2(d.y),
                layer: d.layer.clone(),
                suggested_bbox: [
                    round2(d.x - span),
                    round2(d.y - span),
                    round2(d.x + span),
                    round2(d.y + span),
                ],
            });
        }
    }
    for tbl in &res.native_tables {
        let title = tbl.table_title.as_deref().unwrap_or("");
        let matched_row = tbl.rows.iter().find(|r| matches(r));
        if (!title.is_empty() && matches(title)) || matched_row.is_some() {
            let cx = (tbl.bbox[0] + tbl.bbox[2]) * 0.5;
            let cy = (tbl.bbox[1] + tbl.bbox[3]) * 0.5;
            let snippet = matched_row
                .map(|r| r.as_str())
                .unwrap_or(title)
                .chars()
                .take(160)
                .collect();
            hits.push(McpSearchHit {
                source: "NATIVE_TABLE",
                text: snippet,
                x: round2(cx),
                y: round2(cy),
                layer: tbl.layer.clone(),
                suggested_bbox: [
                    round2(tbl.bbox[0]),
                    round2(tbl.bbox[1]),
                    round2(tbl.bbox[2]),
                    round2(tbl.bbox[3]),
                ],
            });
        }
    }
    for tbl in &res.grid_tables {
        let title = tbl.table_title.as_deref().unwrap_or("");
        let matched_row = tbl.rows.iter().find(|r| matches(r));
        if (!title.is_empty() && matches(title)) || matched_row.is_some() {
            let cx = (tbl.bbox[0] + tbl.bbox[2]) * 0.5;
            let cy = (tbl.bbox[1] + tbl.bbox[3]) * 0.5;
            let snippet = matched_row
                .map(|r| r.as_str())
                .unwrap_or(title)
                .chars()
                .take(160)
                .collect();
            hits.push(McpSearchHit {
                source: "GRID_TABLE",
                text: snippet,
                x: round2(cx),
                y: round2(cy),
                layer: String::new(),
                suggested_bbox: [
                    round2(tbl.bbox[0]),
                    round2(tbl.bbox[1]),
                    round2(tbl.bbox[2]),
                    round2(tbl.bbox[3]),
                ],
            });
        }
    }
    for note in &res.design_notes {
        let matched_line = note.lines.iter().find(|l| matches(l));
        if matches(&note.header) || matched_line.is_some() {
            let cx = (note.bbox[0] + note.bbox[2]) * 0.5;
            let cy = (note.bbox[1] + note.bbox[3]) * 0.5;
            let snippet = matched_line
                .map(|l| l.as_str())
                .unwrap_or(&note.header)
                .chars()
                .take(160)
                .collect();
            hits.push(McpSearchHit {
                source: "DESIGN_NOTE",
                text: snippet,
                x: round2(cx),
                y: round2(cy),
                layer: String::new(),
                suggested_bbox: [
                    round2(note.bbox[0]),
                    round2(note.bbox[1]),
                    round2(note.bbox[2]),
                    round2(note.bbox[3]),
                ],
            });
        }
    }

    let total_hits = hits.len();
    let truncated = total_hits > limit;
    if truncated {
        hits.truncate(limit);
    }

    Ok(json!({
        "ok": true,
        "query": pattern,
        "active_layout": res.active_layout,
        "hit_count": total_hits,
        "returned_hits": hits.len(),
        "truncated": truncated,
        "hits": hits
    }))
}

fn parse_revcloud_boxes_from_json(val: &Value) -> Vec<(f64, f64, f64, f64, [u8; 3])> {
    let mut out = Vec::new();
    let arr = match val.as_array() {
        Some(a) => a,
        None => match val.get("boxes").and_then(|v| v.as_array()) {
            Some(a) => a,
            None => return out,
        },
    };
    for item in arr {
        if let Some(nums) = item.as_array() {
            if nums.len() >= 4 {
                if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                    nums[0].as_f64(),
                    nums[1].as_f64(),
                    nums[2].as_f64(),
                    nums[3].as_f64(),
                ) {
                    if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                        out.push((x0, y0, x1, y1, [220, 40, 40]));
                    }
                }
            }
        } else if let Some(obj) = item.as_object() {
            if let Some(bb) = obj.get("bbox").and_then(|v| v.as_array()) {
                if bb.len() >= 4 {
                    if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                        bb[0].as_f64(),
                        bb[1].as_f64(),
                        bb[2].as_f64(),
                        bb[3].as_f64(),
                    ) {
                        if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                            let color = obj
                                .get("color")
                                .and_then(|c| c.as_array())
                                .filter(|c| c.len() >= 3)
                                .map(|c| {
                                    [
                                        c[0].as_u64().unwrap_or(220).min(255) as u8,
                                        c[1].as_u64().unwrap_or(40).min(255) as u8,
                                        c[2].as_u64().unwrap_or(40).min(255) as u8,
                                    ]
                                })
                                .unwrap_or([220, 40, 40]);
                            out.push((x0, y0, x1, y1, color));
                        }
                    }
                }
            }
        }
    }
    out
}

fn export_crop_labels_json(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    out_img: &str,
    crop_bbox: [f64; 4],
    labels_path: &str,
) -> Result<usize, String> {
    let ins = inspect_impl(file, layout, auto_rotate)?;
    let [xmin, ymin, xmax, ymax] = crop_bbox;
    let w = (xmax - xmin).abs().max(1e-9);
    let h = (ymax - ymin).abs().max(1e-9);
    let mut labels = Vec::new();
    for t in &ins.texts {
        if t.x >= xmin && t.x <= xmax && t.y >= ymin && t.y <= ymax {
            labels.push(json!({
                "id": labels.len() + 1,
                "kind": "TEXT",
                "text": t.text,
                "layer": t.layer,
                "x": round2(t.x),
                "y": round2(t.y),
                "norm": [
                    round2((t.x - xmin) / w),
                    round2((t.y - ymin) / h)
                ]
            }));
        }
    }
    for d in &ins.dims {
        if d.x >= xmin && d.x <= xmax && d.y >= ymin && d.y <= ymax {
            labels.push(json!({
                "id": labels.len() + 1,
                "kind": "DIM",
                "text": d.shown,
                "layer": d.layer,
                "x": round2(d.x),
                "y": round2(d.y),
                "norm": [
                    round2((d.x - xmin) / w),
                    round2((d.y - ymin) / h)
                ]
            }));
        }
    }
    let count = labels.len();
    let payload = json!({
        "ok": true,
        "image_path": out_img,
        "bbox": crop_bbox,
        "count": count,
        "labels": labels
    });
    if let Some(parent) = Path::new(labels_path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed creating labels dir: {e}"))?;
        }
    }
    fs::write(
        labels_path,
        serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("Failed serializing labels JSON: {e}"))?,
    )
    .map_err(|e| format!("Failed writing labels JSON '{labels_path}': {e}"))?;
    Ok(count)
}

fn tool_cad_crop(args: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 1200).clamp(8, 4096);
    let max_kb = opt_usize(args, "max_kb", 100);
    let ctb = opt_str(args, "ctb");
    let font = opt_str(args, "font");
    let grid = opt_bool(args, "grid", false);
    let split_frames = opt_bool(args, "split_frames", false);
    let labels_json = opt_str(args, "labels_json");
    let return_base64 = opt_bool(args, "return_base64", false);

    if let Some(sd) = opt_str(args, "shx_dir") {
        std::env::set_var("CADPEEK_SHX_DIR", sd);
    }

    if split_frames {
        let res = split_frames_export_rs(
            file,
            out,
            layout,
            !no_rotate,
            theme,
            max_px,
            max_kb,
            false,
            ctb,
            font,
            grid,
        )?;
        let val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing split-frames result: {e}"))?;
        return Ok((val, None));
    }

    let resolved_bbox = if let Some(b_val) = args.get("bbox").filter(|v| !v.is_null()) {
        Some(parse_bbox_value(b_val)?)
    } else if let Some(n_val) = args.get("norm").filter(|v| !v.is_null()) {
        let (u0, v0, u1, v1) = parse_bbox_value(n_val)?;
        let ins = inspect_impl(file, layout, !no_rotate)?;
        let bb = ins
            .bbox
            .ok_or_else(|| "EmptyFile: cannot compute normalized bbox on empty drawing".to_string())?;
        Some((
            bb.xmin + bb.width * u0.min(u1),
            bb.ymin + bb.height * v0.min(v1),
            bb.xmin + bb.width * u0.max(u1),
            bb.ymin + bb.height * v0.max(v1),
        ))
    } else {
        None
    };

    let mut revclouds: Vec<(f64, f64, f64, f64, [u8; 3])> = Vec::new();
    let mut labels_out_path: Option<&str> = None;
    if let Some(lj) = labels_json {
        if lj.starts_with('[') || lj.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<Value>(lj) {
                revclouds = parse_revcloud_boxes_from_json(&parsed);
            }
        } else {
            let p = Path::new(lj);
            if p.is_file() {
                if let Ok(raw) = fs::read_to_string(p) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                        revclouds = parse_revcloud_boxes_from_json(&parsed);
                    }
                }
            }
            if revclouds.is_empty() {
                labels_out_path = Some(lj);
            }
        }
    }

    let outcome = if revclouds.is_empty() {
        render_file_ex(
            file,
            out,
            layout,
            !no_rotate,
            theme,
            resolved_bbox,
            max_px,
            max_kb,
            font,
            ctb,
            grid,
        )?
    } else {
        render_file_with_revclouds(
            file,
            out,
            layout,
            !no_rotate,
            theme,
            resolved_bbox,
            max_px,
            max_kb,
            font,
            ctb,
            grid,
            &revclouds,
        )?
    };

    let mut val = serde_json::to_value(&outcome)
        .map_err(|e| format!("Failed serializing render result: {e}"))?;

    if let Some(lp) = labels_out_path {
        let label_count =
            export_crop_labels_json(file, layout, !no_rotate, &outcome.out_path, outcome.bbox, lp)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("labels_json".into(), json!(lp));
            obj.insert("labels_count".into(), json!(label_count));
        }
    }

    let img_bytes = if return_base64 {
        let bytes = fs::read(&outcome.out_path)
            .map_err(|e| format!("Failed reading rendered JPEG '{}': {e}", outcome.out_path))?;
        Some(bytes)
    } else {
        None
    };

    Ok((val, img_bytes))
}

fn tool_cad_frames(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let export_dir = opt_str(args, "export_dir");
    let export_pdf = opt_str(args, "export_pdf");
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 980);
    let max_kb = opt_usize(args, "max_kb", 98);

    if export_dir.is_none() && export_pdf.is_none() {
        let res = detect_frames_rs(file, layout, !no_rotate)?;
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing frames result: {e}"))
    } else {
        let res = frames_impl(
            file,
            layout,
            !no_rotate,
            export_dir,
            export_pdf,
            theme,
            max_px,
            max_kb,
        )?;
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing frames export: {e}"))
    }
}

fn tool_cad_batch(args: &Value) -> Result<Value, String> {
    let input_dir = req_str(args, "input_dir")?;
    let out_dir = req_str(args, "out_dir")?;
    let recursive = opt_bool(args, "recursive", true);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let max_files = args
        .get("max_files")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let query = opt_str(args, "query");
    let is_regex = opt_bool(args, "regex", false);
    let limit = opt_usize(args, "limit", 50).max(1);

    let batch_res = batch_catalog_rs(input_dir, out_dir, recursive, layout, !no_rotate, max_files)?;
    if let Some(q) = query {
        let search_res = search_catalog_rs(out_dir, q, is_regex, limit)?;
        Ok(json!({
            "ok": true,
            "batch": batch_res,
            "search": search_res
        }))
    } else {
        serde_json::to_value(&batch_res)
            .map_err(|e| format!("Failed serializing batch catalog result: {e}"))
    }
}

fn tool_cad_audit(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let res = audit_impl(file, layout, !no_rotate)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing audit result: {e}"))
}

fn tool_cad_diff(args: &Value) -> Result<Value, String> {
    let file_a = req_str(args, "file_a")?;
    let file_b = req_str(args, "file_b")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let tol = opt_f64(args, "tol", 5.0);
    let jpg = opt_str(args, "jpg");
    let pdf = opt_str(args, "pdf");

    let res = diff_impl(file_a, file_b, layout, !no_rotate, tol, pdf, jpg)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing diff result: {e}"))
}

fn tool_cad_tile(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out_dir = req_str(args, "out_dir")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let min_zoom = opt_u32(args, "min_zoom", 0);
    let max_zoom = opt_u32(args, "max_zoom", 4);
    let tile_size = opt_u32(args, "tile_size", 256);
    let format = opt_str(args, "format").unwrap_or("png");
    let epsg = args
        .get("epsg")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    let ctb = opt_str(args, "ctb");
    let font = opt_str(args, "font");

    if let Some(sd) = opt_str(args, "shx_dir") {
        std::env::set_var("CADPEEK_SHX_DIR", sd);
    }

    let res = generate_tiles_rs(
        file,
        out_dir,
        layout,
        !no_rotate,
        theme,
        min_zoom,
        max_zoom,
        tile_size,
        format,
        epsg,
        font,
        ctb,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing tile result: {e}"))
}

fn tool_cad_health(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let res = crate::health_annotate::compute_health_rs(file, layout, !no_rotate)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing health result: {e}"))
}

// ---------------------------------------------------------------------------
// MCP Tool Definitions (9 consolidated high-cohesion tools)
// ---------------------------------------------------------------------------

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "cad_inspect",
            "description": "Compact context-safe CAD (.dwg/.dxf) inspection returning title_block, design_notes, native_tables, grid_tables, dims, geodata, xref_status, bbox, and needs_oda_fallback. Always omits entity_rows by default so LLM context never overflows.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "fields": { "type": "string", "description": "Optional comma-separated top-level fields to retain (e.g. 'title_block,grid_tables,bbox')" },
                    "max_texts": { "type": "integer", "default": 120, "description": "Max items for texts, text_rows, and dims arrays" },
                    "include_entities": { "type": "boolean", "default": false, "description": "Include raw entity_rows (false by default to protect context budget)" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_search",
            "description": "Search CAD texts, vertical labels, dimensions, tables, and design notes via case-insensitive substring or regex. Returns exact CAD world (x, y) and suggested_bbox for immediate cad_crop follow-up.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "pattern": { "type": "string", "description": "Substring or regex pattern to match" },
                    "regex": { "type": "boolean", "default": false, "description": "Treat pattern as case-insensitive regular expression" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "limit": { "type": "integer", "default": 100, "description": "Maximum number of hits to return" }
                },
                "required": ["file", "pattern"]
            }
        },
        {
            "name": "cad_crop",
            "description": "Render full drawing, cropped region (bbox or norm [0..1]), or split multi-frame sheets to VLM-optimized JPEG. Optionally writes/overlays labels_json and returns native MCP image content when return_base64=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output JPEG file path (or output directory when split_frames=true)" },
                    "bbox": { "type": "string", "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' (supports negative coords)" },
                    "norm": { "type": "string", "description": "Optional normalized [0..1] bbox 'u0,v0,u1,v1'" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "grid": { "type": "boolean", "default": false, "description": "Overlay CAD world coordinate ruler grid" },
                    "max_px": { "type": "integer", "default": 1200, "description": "Max output edge in pixels (8..4096)" },
                    "max_kb": { "type": "integer", "default": 100, "description": "Target max JPEG size in KB" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" },
                    "font": { "type": "string", "description": "Optional explicit CJK TTF/TTC/OTF font path" },
                    "shx_dir": { "type": "string", "description": "Optional directory containing AutoCAD .shx fonts" },
                    "split_frames": { "type": "boolean", "default": false, "description": "Auto-detect frames and export one JPEG per sheet into out dir" },
                    "labels_json": { "type": "string", "description": "Optional JSON highlight boxes string or output path to export coordinate labels JSON" },
                    "return_base64": { "type": "boolean", "default": false, "description": "Include native MCP JPEG image content block in tool response" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_frames",
            "description": "Detect multi-frame drawing sheets inside a CAD file and optionally export per-frame JPEGs or a multi-page vector PDF.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "export_dir": { "type": "string", "description": "Optional directory to export per-frame JPEGs" },
                    "export_pdf": { "type": "string", "description": "Optional multi-page vector PDF output path" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "max_px": { "type": "integer", "default": 980 },
                    "max_kb": { "type": "integer", "default": 98 }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_batch",
            "description": "Index a folder of DWG/DXF drawings in parallel (rayon) into catalog.json, catalog_summary.csv, and catalog_search.jsonl, with optional immediate full-text catalog search.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input_dir": { "type": "string", "description": "Input directory containing .dwg/.dxf drawings" },
                    "out_dir": { "type": "string", "description": "Output catalog directory" },
                    "recursive": { "type": "boolean", "default": true, "description": "Recursively scan subdirectories" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "max_files": { "type": "integer", "description": "Optional cap on number of files processed" },
                    "query": { "type": "string", "description": "Optional search query to immediately search the generated catalog" },
                    "regex": { "type": "boolean", "default": false, "description": "Interpret query as regex" },
                    "limit": { "type": "integer", "default": 50, "description": "Max matching drawings when query is provided" }
                },
                "required": ["input_dir", "out_dir"]
            }
        },
        {
            "name": "cad_audit",
            "description": "Engineering QA audit: flags overridden/tampered dimensions vs measured CAD geometry, binds callout leaders to nearby geometry (rstar), and verifies closed-loop polygon areas (i_overlay).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_diff",
            "description": "3-tier spatial and semantic revision comparison between two CAD files with optional redline JPEG and vector PDF output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_a": { "type": "string", "description": "Baseline (old) .dwg or .dxf path" },
                    "file_b": { "type": "string", "description": "Revised (new) .dwg or .dxf path" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "tol": { "type": "number", "default": 5.0, "description": "Spatial matching tolerance in CAD world units" },
                    "jpg": { "type": "string", "description": "Optional redline JPEG output path" },
                    "pdf": { "type": "string", "description": "Optional redline vector PDF output path" }
                },
                "required": ["file_a", "file_b"]
            }
        },
        {
            "name": "cad_tile",
            "description": "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid ({z}/{x}/{y}.{png|jpg}), tilemap.json, and self-contained Leaflet HTML viewer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out_dir": { "type": "string", "description": "Output directory for tile pyramid and Leaflet viewer" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "min_zoom": { "type": "integer", "default": 0 },
                    "max_zoom": { "type": "integer", "default": 4 },
                    "tile_size": { "type": "integer", "default": 256 },
                    "format": { "type": "string", "enum": ["png", "jpg"], "default": "png" },
                    "epsg": { "type": "integer", "description": "Optional EPSG CRS override (e.g. 4490, 4326, 3857, 3301)" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb file path" },
                    "font": { "type": "string", "description": "Optional CJK font path" },
                    "shx_dir": { "type": "string", "description": "Optional .shx font directory" }
                },
                "required": ["file", "out_dir"]
            }
        },
        {
            "name": "cad_health",
            "description": "Compute 0-100 CAD drawing hygiene, structural completeness, and AI-readiness score with actionable diagnostics.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false }
                },
                "required": ["file"]
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base64_encode_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xFF, 0xD8, 0xFF, 0xE0]), "/9j/4A==");
    }

    #[test]
    fn test_mcp_initialize_and_notifications() {
        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#;
        let resp_raw = handle_mcp_message(init_req).expect("initialize must respond");
        let resp: Value = serde_json::from_str(&resp_raw).unwrap();
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(resp["result"]["serverInfo"]["name"], "maiyulao-cad");
        assert_eq!(resp["result"]["serverInfo"]["version"], CORE_VERSION);
        assert!(resp["result"]["capabilities"]["tools"].is_object());

        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","id":99,"method":"notifications/cancelled"}"#).is_none());
    }

    #[test]
    fn test_mcp_ping_and_unknown_method() {
        let ping_raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#).unwrap();
        let ping_v: Value = serde_json::from_str(&ping_raw).unwrap();
        assert_eq!(ping_v["id"], "p1");
        assert_eq!(ping_v["result"], json!({}));

        let unk_raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#).unwrap();
        let unk_v: Value = serde_json::from_str(&unk_raw).unwrap();
        assert_eq!(unk_v["id"], 2);
        assert_eq!(unk_v["error"]["code"], -32601);
    }

    #[test]
    fn test_mcp_tools_list_has_nine_valid_tools() {
        let raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let tools = val["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 9);

        let expected = [
            "cad_inspect",
            "cad_search",
            "cad_crop",
            "cad_frames",
            "cad_batch",
            "cad_audit",
            "cad_diff",
            "cad_tile",
            "cad_health",
        ];
        for (tool, name) in tools.iter().zip(expected.iter()) {
            assert_eq!(tool["name"], *name);
            assert!(tool["description"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
            assert!(tool["inputSchema"]["required"].is_array());
        }
    }

    #[test]
    fn test_mcp_cad_inspect_missing_file_returns_is_error() {
        let req = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cad_inspect","arguments":{"file":"/nonexistent/path/missing_test_drawing.dwg"}}}"#;
        let raw = handle_mcp_message(req).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["id"], 4);
        assert_eq!(val["result"]["isError"], true);
        let text = val["result"]["content"][0]["text"].as_str().unwrap();
        let inner: Value = serde_json::from_str(text).unwrap();
        assert_eq!(inner["ok"], false);
        assert!(inner["error_code"].is_string());
        assert!(inner["message"].is_string());
    }
}
