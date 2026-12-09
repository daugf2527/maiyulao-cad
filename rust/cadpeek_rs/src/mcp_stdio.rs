//! Native pure-Rust JSON-RPC 2.0 `stdio` MCP server for `maiyulao-cad`.
//!
//! Protocol contract:
//! - Supports BOTH newline-delimited JSON-RPC 2.0 AND `Content-Length: N\r\n\r\n` LSP/MCP framing on `stdin`.
//! - Writes valid JSON-RPC 2.0 responses strictly to `stdout` using the matching framing.
//! - Any diagnostics or non-protocol notices go exclusively to `stderr`.

use crate::batch_frames::{
    batch_catalog_rs, detect_frames_rs, export_frames_unified_rs, search_catalog_rs,
    split_frames_export_rs, split_frames_export_with_shx_rs,
};
use crate::health_annotate::{annotate_review_dxf_with_opts, compute_health_rs, ReviewAnnotation};
use crate::pdf_export::export_pdf_impl;
use crate::render::{
    compute_robust_bbox_for_doc, render_file_with_options,
};
use crate::scene_ir::{
    extract_closed_loops_rs_opts, list_block_instances_rs_opts, query_scene_entities_rs_opts,
};
use crate::svg_labels::{export_labels_json_rs, export_svg_rs};
use crate::tiles::generate_tiles_with_shx_rs;
use crate::topology::{audit_impl, diff_impl};
use crate::{
    inspect_impl, load_cad_doc_cached, search_file_rs, stats_impl, InspectOutput, CORE_VERSION,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_INSPECT_MAX_TEXTS: usize = 150;
const DEFAULT_TEXT_ROWS_BYTE_BUDGET: usize = 24_000;
const DEFAULT_SEARCH_LIMIT: usize = 100;
const DEFAULT_AUDIT_MAX_ANOMALIES: usize = 150;
pub const MAX_MCP_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_MCP_HEADER_LINES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFraming {
    Newline,
    ContentLength,
}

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

#[derive(Debug, Clone)]
struct McpFrameError {
    message: String,
    framing: WireFraming,
    code: i64,
    recoverable: bool,
}

fn read_next_mcp_message_ex<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, WireFraming)>, McpFrameError> {
    let mut first_line = String::new();
    loop {
        first_line.clear();
        let n = reader.read_line(&mut first_line).map_err(|e| McpFrameError {
            message: format!("MCP stdin read failed: {e}"),
            framing: WireFraming::Newline,
            code: -32700,
            recoverable: false,
        })?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = first_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if trimmed.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(McpFrameError {
                    message: format!(
                        "Invalid Request: message length {} exceeds maximum allowed {} bytes",
                        trimmed.len(),
                        MAX_MCP_MESSAGE_BYTES
                    ),
                    framing: WireFraming::Newline,
                    code: -32600,
                    recoverable: true,
                });
            }
            return Ok(Some((trimmed.to_string(), WireFraming::Newline)));
        }
        // Check for LSP/MCP Content-Length header framing
        let mut saw_cl_header = false;
        let mut content_length: Option<Result<usize, String>> =
            parse_content_length_header_checked(trimmed, &mut saw_cl_header);
        let mut header_line = String::new();
        let mut header_count = 1usize;
        loop {
            header_line.clear();
            let hn = reader.read_line(&mut header_line).map_err(|e| McpFrameError {
                message: format!("MCP header read failed: {e}"),
                framing: if saw_cl_header || trimmed.contains(':') {
                    WireFraming::ContentLength
                } else {
                    WireFraming::Newline
                },
                code: -32700,
                recoverable: false,
            })?;
            if hn == 0 {
                return Err(McpFrameError {
                    message: "Unexpected EOF while reading MCP headers".to_string(),
                    framing: if saw_cl_header || trimmed.contains(':') {
                        WireFraming::ContentLength
                    } else {
                        WireFraming::Newline
                    },
                    code: -32700,
                    recoverable: false,
                });
            }
            let htrim = header_line.trim();
            if htrim.is_empty() {
                break;
            }
            header_count += 1;
            if header_count > MAX_MCP_HEADER_LINES {
                return Err(McpFrameError {
                    message: format!(
                        "Invalid Request: MCP header count exceeds maximum {MAX_MCP_HEADER_LINES}"
                    ),
                    framing: WireFraming::ContentLength,
                    code: -32600,
                    recoverable: false,
                });
            }
            if content_length.is_none() {
                content_length = parse_content_length_header_checked(htrim, &mut saw_cl_header);
            }
        }
        let len = match content_length {
            None => {
                return Err(McpFrameError {
                    message: format!(
                        "Invalid MCP framing: expected JSON or Content-Length header, got '{trimmed}'"
                    ),
                    framing: WireFraming::Newline,
                    code: -32700,
                    recoverable: false,
                });
            }
            Some(Err(e)) => {
                return Err(McpFrameError {
                    message: format!("Invalid Request: {e}"),
                    framing: WireFraming::ContentLength,
                    code: -32600,
                    recoverable: false,
                });
            }
            Some(Ok(len)) => len,
        };
        if len > MAX_MCP_MESSAGE_BYTES {
            return Err(McpFrameError {
                message: format!(
                    "Invalid Request: Content-Length {len} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
                ),
                framing: WireFraming::ContentLength,
                code: -32600,
                recoverable: false,
            });
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|e| McpFrameError {
            message: format!("MCP body read_exact({len}) failed: {e}"),
            framing: WireFraming::ContentLength,
            code: -32700,
            recoverable: false,
        })?;
        let body = String::from_utf8(buf).map_err(|e| McpFrameError {
            message: format!("MCP body is not valid UTF-8: {e}"),
            framing: WireFraming::ContentLength,
            code: -32700,
            recoverable: false,
        })?;
        return Ok(Some((body, WireFraming::ContentLength)));
    }
}

/// Read the next JSON-RPC 2.0 message from `reader`, auto-detecting either
/// `Content-Length: N\r\n\r\n` framing or newline-delimited JSON lines.
pub fn read_next_mcp_message<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, WireFraming)>, String> {
    read_next_mcp_message_ex(reader).map_err(|e| e.message)
}

fn parse_content_length_header_checked(
    line: &str,
    saw_cl_header: &mut bool,
) -> Option<Result<usize, String>> {
    let (name, val) = line.split_once(':')?;
    if name.trim().eq_ignore_ascii_case("content-length") {
        *saw_cl_header = true;
        let raw = val.trim();
        Some(
            raw.parse::<usize>()
                .map_err(|_| format!("invalid Content-Length value '{raw}'")),
        )
    } else {
        None
    }
}

/// Write a JSON-RPC 2.0 response string using the detected framing.
pub fn write_mcp_response<W: Write>(
    writer: &mut W,
    resp: &str,
    framing: WireFraming,
) -> Result<(), String> {
    match framing {
        WireFraming::Newline => {
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| format!("MCP stdout write failed: {e}"))?;
            writer
                .write_all(b"\n")
                .map_err(|e| format!("MCP stdout newline failed: {e}"))?;
        }
        WireFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", resp.len());
            writer
                .write_all(header.as_bytes())
                .map_err(|e| format!("MCP stdout header write failed: {e}"))?;
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| format!("MCP stdout body write failed: {e}"))?;
        }
    }
    writer
        .flush()
        .map_err(|e| format!("MCP stdout flush failed: {e}"))
}

pub fn run_mcp_stdio_with_rw<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(), String> {
    loop {
        match read_next_mcp_message_ex(reader) {
            Ok(None) => break,
            Ok(Some((msg, framing))) => {
                if let Some(resp) = handle_mcp_message(&msg) {
                    write_mcp_response(writer, &resp, framing)?;
                }
            }
            Err(e) => {
                let err = jsonrpc_error(Value::Null, e.code, &e.message);
                write_mcp_response(writer, &err, e.framing)?;
                if !e.recoverable {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop until EOF.
pub fn run_mcp_stdio_server() -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    run_mcp_stdio_with_rw(&mut reader, &mut writer)
}

/// Process a single JSON-RPC 2.0 message and return an optional JSON response string.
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
        "cad_query" => tool_cad_query(args).map(|v| (v, None)),
        "cad_stats" => tool_cad_stats(args).map(|v| (v, None)),
        "cad_loops" => tool_cad_loops(args).map(|v| (v, None)),
        "cad_crop" => tool_cad_crop(args),
        "cad_svg" => tool_cad_svg(args).map(|v| (v, None)),
        "cad_pdf" => tool_cad_pdf(args).map(|v| (v, None)),
        "cad_frames" => tool_cad_frames(args).map(|v| (v, None)),
        "cad_audit" => tool_cad_audit(args).map(|v| (v, None)),
        "cad_health" => tool_cad_health(args).map(|v| (v, None)),
        "cad_annotate" => tool_cad_annotate(args).map(|v| (v, None)),
        "cad_diff" => tool_cad_diff(args).map(|v| (v, None)),
        "cad_tile" => tool_cad_tile(args).map(|v| (v, None)),
        "cad_batch" => tool_cad_batch(args).map(|v| (v, None)),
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

fn opt_string_list(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .flat_map(|s| s.split(','))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect(),
        _ => Vec::new(),
    }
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

fn opt_bbox4(args: &Value, key: &str) -> Result<Option<(f64, f64, f64, f64)>, String> {
    match args.get(key).filter(|v| !v.is_null()) {
        Some(v) => Ok(Some(parse_bbox_value(v)?)),
        None => Ok(None),
    }
}

fn resolve_bbox_or_norm_cached(
    args: &Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Option<(f64, f64, f64, f64)>, String> {
    if let Some(bb) = opt_bbox4(args, "bbox")? {
        return Ok(Some(bb));
    }
    if let Some(n_val) = args.get("norm").filter(|v| !v.is_null()) {
        let (u0, v0, u1, v1) = parse_bbox_value(n_val)?;
        if !(u0.is_finite() && v0.is_finite() && u1.is_finite() && v1.is_finite())
            || !(0.0..=1.0).contains(&u0)
            || !(0.0..=1.0).contains(&v0)
            || !(0.0..=1.0).contains(&u1)
            || !(0.0..=1.0).contains(&v1)
        {
            return Err(format!(
                "InvalidBBox: --norm expects normalized [0.0..1.0] fractions, got ({u0}, {v0}, {u1}, {v1})"
            ));
        }
        if u0 == u1 || v0 == v1 {
            return Err(format!(
                "InvalidBBox: --norm expects non-degenerate [0.0..1.0] bounds with u0 != u1 and v0 != v1, got ({u0}, {v0}, {u1}, {v1})"
            ));
        }
        let cached = load_cad_doc_cached(file)?;
        let (xmin, ymin, xmax, ymax) =
            compute_robust_bbox_for_doc(&cached.doc, Path::new(file), layout, auto_rotate)?;
        let w = (xmax - xmin).abs();
        let h = (ymax - ymin).abs();
        return Ok(Some((
            xmin + w * u0.min(u1),
            ymax - h * v0.max(v1),
            xmin + w * u0.max(u1),
            ymax - h * v0.min(v1),
        )));
    }
    Ok(None)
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
// 15 Consolidated High-Cohesion MCP Tool Implementations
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
                obj.retain(|k, _| {
                    k == "ok"
                        || k.ends_with("_truncated")
                        || k.ends_with("_total")
                        || wanted.contains(k.as_str())
                });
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

fn tool_cad_search(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let pattern = req_str(args, "pattern")?;
    let is_regex = opt_bool(args, "regex", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let limit = opt_usize(args, "limit", DEFAULT_SEARCH_LIMIT).max(1);

    let out = search_file_rs(file, pattern, is_regex, layout, !no_rotate, limit)?;
    serde_json::to_value(&out).map_err(|e| format!("Failed serializing search result: {e}"))
}

fn tool_cad_query(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let bbox = opt_bbox4(args, "bbox")?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
    let layers = opt_string_list(args, "layers");
    let types = opt_string_list(args, "types");
    let block_name = opt_str(args, "block_name");
    let include_points = opt_bool(args, "include_points", false);
    let limit = opt_usize(args, "limit", 200);

    let res = query_scene_entities_rs_opts(
        file,
        layout,
        !no_rotate,
        bbox,
        &layers,
        &types,
        block_name,
        include_points,
        limit,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing query result: {e}"))
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn tool_cad_stats(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let layer = opt_str(args, "layer");
    let bbox = opt_bbox4(args, "bbox")?;
    let instances = opt_bool(args, "instances", false);
    let block_filter = opt_str(args, "block_filter");
    let limit = opt_usize(args, "limit", 500);
    let csv_dir = opt_str(args, "csv_dir");

    if instances {
        let bb = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let res = list_block_instances_rs_opts(
            file,
            layout,
            !no_rotate,
            block_filter,
            bb,
            layer,
            limit,
        )?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing stats instances: {e}"));
    }

    let res = stats_impl(file, layout, !no_rotate, layer, bbox)?;
    if let Some(dir) = csv_dir {
        let d = Path::new(dir);
        fs::create_dir_all(d).map_err(|e| format!("Failed creating csv_dir: {e}"))?;
        let mut b_csv = String::from("\u{feff}block,count,dynamic_count,layers\n");
        for b in &res.by_block {
            b_csv.push_str(&format!(
                "{},{},{},{}\n",
                csv_escape(&b.block),
                b.count,
                b.dynamic_count,
                csv_escape(&b.layers.join(";"))
            ));
        }
        fs::write(d.join("blocks.csv"), b_csv)
            .map_err(|e| format!("Failed writing blocks.csv: {e}"))?;

        let mut l_csv = String::from("\u{feff}layer,entity_count,total_length,closed_area\n");
        for l in &res.by_layer {
            l_csv.push_str(&format!(
                "{},{},{:.3},{:.3}\n",
                csv_escape(&l.layer),
                l.entity_count,
                l.total_length,
                l.closed_area
            ));
        }
        fs::write(d.join("layers.csv"), l_csv)
            .map_err(|e| format!("Failed writing layers.csv: {e}"))?;
    }

    let mut val = serde_json::to_value(&res)
        .map_err(|e| format!("Failed serializing stats result: {e}"))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), Value::Bool(true));
    }
    Ok(val)
}

fn tool_cad_loops(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let layers = opt_string_list(args, "layers");
    let bbox = opt_bbox4(args, "bbox")?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
    let min_area = opt_f64(args, "min_area", 0.0);
    let include_vertices = opt_bool(args, "include_vertices", true);
    let limit = opt_usize(args, "limit", 200);

    let res = extract_closed_loops_rs_opts(
        file,
        layout,
        !no_rotate,
        &layers,
        bbox,
        min_area,
        include_vertices,
        limit,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing loops result: {e}"))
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
    let shx_dir = opt_str(args, "shx_dir");
    let grid = opt_bool(args, "grid", false);
    let split_frames = opt_bool(args, "split_frames", false);
    let labels_json = opt_str(args, "labels_json");
    let return_base64 = opt_bool(args, "return_base64", false);

    if split_frames {
        let res = split_frames_export_with_shx_rs(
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
            shx_dir,
        )?;
        let val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing split-frames result: {e}"))?;
        return Ok((val, None));
    }

    let resolved_bbox = resolve_bbox_or_norm_cached(args, file, layout, !no_rotate)?;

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

    let outcome = render_file_with_options(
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
        shx_dir,
    )?;

    let mut val = serde_json::to_value(&outcome)
        .map_err(|e| format!("Failed serializing render result: {e}"))?;

    if let Some(lp) = labels_out_path {
        let lo = export_labels_json_rs(
            file,
            lp,
            layout,
            !no_rotate,
            resolved_bbox,
            outcome.width,
            outcome.height,
            outcome.bbox,
        )?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "labels_json".into(),
                json!({
                    "out_json_path": lo.out_json_path,
                    "label_count": lo.label_count,
                    "image_width": lo.image_width,
                    "image_height": lo.image_height,
                }),
            );
            obj.insert("labels_count".into(), json!(lo.label_count));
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

fn tool_cad_svg(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 1600).clamp(8, 4096);
    let ctb = opt_str(args, "ctb");
    let resolved_bbox = resolve_bbox_or_norm_cached(args, file, layout, !no_rotate)?;

    let res = export_svg_rs(file, out, layout, !no_rotate, theme, resolved_bbox, max_px, ctb)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing SVG result: {e}"))
}

fn tool_cad_pdf(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let bbox = opt_bbox4(args, "bbox")?;
    let ctb = opt_str(args, "ctb");
    let grid = opt_bool(args, "grid", false);
    let font = opt_str(args, "font");
    let split_frames = opt_bool(args, "split_frames", false);

    if split_frames {
        let res = split_frames_export_rs(
            file, out, layout, !no_rotate, theme, 1200, 150, true, ctb, font, grid,
        )?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing split-frames PDF result: {e}"));
    }

    let res = export_pdf_impl(file, out, layout, !no_rotate, theme, bbox, font, ctb, grid)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing PDF result: {e}"))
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
        let res = export_frames_unified_rs(
            file,
            layout,
            !no_rotate,
            export_dir,
            export_pdf,
            theme,
            max_px,
            max_kb,
            None,
            None,
            false,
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
    let max_anomalies = opt_usize(args, "max_anomalies", DEFAULT_AUDIT_MAX_ANOMALIES).max(1);

    let res = audit_impl(file, layout, !no_rotate)?;
    let mut val = serde_json::to_value(&res)
        .map_err(|e| format!("Failed serializing audit result: {e}"))?;
    if let Some(obj) = val.as_object_mut() {
        let (dim_anomalies_total, dim_anomalies_truncated) =
            truncate_json_array(obj.get_mut("dim_anomalies"), max_anomalies);
        obj.insert("dim_anomalies_total".into(), json!(dim_anomalies_total));
        obj.insert(
            "dim_anomalies_truncated".into(),
            json!(dim_anomalies_truncated),
        );
    }
    Ok(val)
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
    let shx_dir = opt_str(args, "shx_dir");

    let res = generate_tiles_with_shx_rs(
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
        shx_dir,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing tile result: {e}"))
}

fn tool_cad_health(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let res = compute_health_rs(file, layout, !no_rotate)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing health result: {e}"))
}

fn parse_annotations_value(val: &Value) -> Result<Vec<ReviewAnnotation>, String> {
    let arr_val = if val.is_array() {
        val.clone()
    } else if let Some(n) = val.get("notes").filter(|v| v.is_array()) {
        n.clone()
    } else if let Some(a) = val.get("annotations").filter(|v| v.is_array()) {
        a.clone()
    } else {
        return Err("InvalidArgs: expected JSON array or object with 'notes' array".to_string());
    };
    serde_json::from_value::<Vec<ReviewAnnotation>>(arr_val)
        .map_err(|e| format!("InvalidArgs: invalid review annotation schema: {e}"))
}

fn tool_cad_annotate(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let include_audit = opt_bool(args, "include_audit", false);
    let layer = opt_str(args, "layer");

    let mut all_notes: Vec<ReviewAnnotation> = Vec::new();
    if let Some(notes_val) = args.get("notes").filter(|v| !v.is_null()) {
        all_notes.extend(parse_annotations_value(notes_val)?);
    }
    if let Some(nj) = opt_str(args, "notes_json") {
        let parsed: Value = if nj.starts_with('[') || nj.starts_with('{') {
            serde_json::from_str(nj).map_err(|e| format!("InvalidArgs: invalid notes_json: {e}"))?
        } else {
            if !Path::new(nj).exists() {
                return Err(format!("FileNotFound: notes_json file does not exist: {nj}"));
            }
            let raw = fs::read_to_string(nj)
                .map_err(|e| format!("Failed reading notes_json '{nj}': {e}"))?;
            serde_json::from_str(&raw)
                .map_err(|e| format!("InvalidArgs: invalid notes_json '{nj}': {e}"))?
        };
        all_notes.extend(parse_annotations_value(&parsed)?);
    }

    let res = annotate_review_dxf_with_opts(
        file,
        out,
        &all_notes,
        include_audit,
        layer,
        layout,
        !no_rotate,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing annotate result: {e}"))
}

// ---------------------------------------------------------------------------
// MCP Tool Definitions (15 consolidated high-cohesion tools)
// ---------------------------------------------------------------------------

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "cad_inspect",
            "description": "Compact context-safe CAD (.dwg/.dxf) inspection returning title_block, design_notes, native_tables, grid_tables, dims, geodata, xref_status, bbox, and needs_oda_fallback. Always omits entity_rows by default and preserves ok + *_truncated/*_total safety flags when fields is set.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "fields": { "type": "string", "description": "Optional comma-separated top-level fields to retain (always preserves ok and *_truncated/*_total safety flags)" },
                    "max_texts": { "type": "integer", "default": 150, "description": "Max items for texts, text_rows, and dims arrays" },
                    "include_entities": { "type": "boolean", "default": false, "description": "Include raw entity_rows (false by default to protect context budget)" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_search",
            "description": "Search CAD texts, vertical labels, dimensions, every matching row of native/grid tables, and design notes via case-insensitive substring or regex. Returns handle, exact CAD world (x, y), and suggested_bbox.",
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
            "name": "cad_query",
            "description": "Spatial R*-Tree query over the normalized 2D CAD scene IR with bbox, layer, entity type, and block filters, returning exact lengths, areas, handles, and optional vertex coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax]" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter list or comma-separated string" },
                    "types": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional entity type filter list or comma-separated string (e.g. LINE,ARC,INSERT)" },
                    "block_name": { "type": "string", "description": "Filter entities inside a specific block reference" },
                    "include_points": { "type": "boolean", "default": false, "description": "Include geometry vertex points on each returned entity" },
                    "limit": { "type": "integer", "default": 200, "description": "Maximum entities to return (0 = unlimited)" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_stats",
            "description": "Compute block BOM counts, per-layer lengths & closed areas (with optional CSV export), OR set instances=true to emit full per-INSERT/MINSERT coordinates, rotation, scale, handle & all block attributes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "layer": { "type": "string", "description": "Optional layer filter" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox filter" },
                    "instances": { "type": "boolean", "default": false, "description": "Emit per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes" },
                    "block_filter": { "type": "string", "description": "Filter block instances by name substring when instances=true" },
                    "limit": { "type": "integer", "default": 500, "description": "Max block instances to return when instances=true (0 = unlimited)" },
                    "csv_dir": { "type": "string", "description": "Optional directory to write blocks.csv & layers.csv when instances=false" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_loops",
            "description": "Extract closed planar polygon loops (i_overlay + noded open segments) with exact area, $INSUNITS m2 conversion, contained text labels, and optional vertices.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter list or comma-separated string" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox filter" },
                    "min_area": { "type": "number", "default": 0.0, "description": "Minimum polygon area in CAD squared units" },
                    "include_vertices": { "type": "boolean", "default": true, "description": "Include polygon vertices on each loop" },
                    "limit": { "type": "integer", "default": 200, "description": "Max loops to return (0 = unlimited)" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_crop",
            "description": "Render full drawing, cropped region (bbox or norm [0..1]), or split multi-frame sheets to VLM-optimized JPEG. Exports grounded pixel_bbox/norm_bbox labels_json (or draws revclouds) and returns native MCP image content when return_base64=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output JPEG file path (or output directory when split_frames=true)" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax]" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox 'u0,v0,u1,v1'" },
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
                    "labels_json": { "type": "string", "description": "Optional revcloud JSON string/file OR output path to export grounded pixel_bbox/norm_bbox labels JSON" },
                    "return_base64": { "type": "boolean", "default": false, "description": "Include native MCP JPEG image content block in tool response" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_svg",
            "description": "Export pure-Rust layer-grouped vector SVG (<g data-layer=...>) with optional bbox/norm crop, themes, and .ctb plot styles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output SVG file path" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "max_px": { "type": "integer", "default": 1600 },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_pdf",
            "description": "Export pure-Rust searchable vector PDF (supports layout='all', split_frames=true, CJK font subsetting, and .ctb plot styles).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output PDF path (or directory when split_frames=true)" },
                    "layout": { "type": "string", "default": "auto", "description": "'auto', 'all', 'Model', or PaperSpace name" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" },
                    "grid": { "type": "boolean", "default": false },
                    "font": { "type": "string", "description": "Optional explicit CJK TTF/TTC/OTF font path" },
                    "split_frames": { "type": "boolean", "default": false, "description": "Auto-detect frames and export per-frame PDFs into out dir" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_frames",
            "description": "Detect multi-frame drawing sheets inside a CAD file and optionally export per-frame JPEGs or a multi-page vector PDF via the unified batch_frames engine.",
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
            "name": "cad_audit",
            "description": "Engineering QA audit: flags overridden/tampered dimensions vs measured CAD geometry (capped safely with dim_anomalies_total/truncated), binds callout leaders (rstar), and verifies closed-loop polygon areas (i_overlay).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "max_anomalies": { "type": "integer", "default": 150, "description": "Max dim_anomalies items to include in response" }
                },
                "required": ["file"]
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
        },
        {
            "name": "cad_annotate",
            "description": "Non-destructively draw AI review revision clouds & callouts onto a dedicated DXF layer in a new output .dxf file (never overwrites source file).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to source .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output .dxf file path (must differ from input file)" },
                    "notes": {
                        "type": "array",
                        "description": "Review annotations [{x, y, message, radius?, severity?}]",
                        "items": { "type": "object" }
                    },
                    "notes_json": { "type": "string", "description": "Optional JSON file path or JSON string containing annotations" },
                    "include_audit": { "type": "boolean", "default": false, "description": "Automatically include overridden dimension anomalies from audit" },
                    "layer": { "type": "string", "default": "AI_REVIEW_NOTES", "description": "Target DXF layer for review callouts" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" }
                },
                "required": ["file", "out"]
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
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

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
    fn test_dual_stdin_framing_newline_and_content_length() {
        let nl_msg = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let lsp_body = r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"note":"中文"}}"#;
        let stream = format!(
            "\n{nl_msg}\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
            lsp_body.len(),
            lsp_body
        );
        let mut cursor = Cursor::new(stream.as_bytes());
        let (m1, f1) = read_next_mcp_message(&mut cursor).unwrap().unwrap();
        assert_eq!(f1, WireFraming::Newline);
        assert_eq!(m1, nl_msg);

        let (m2, f2) = read_next_mcp_message(&mut cursor).unwrap().unwrap();
        assert_eq!(f2, WireFraming::ContentLength);
        assert_eq!(m2, lsp_body);

        assert!(read_next_mcp_message(&mut cursor).unwrap().is_none());

        let mut out_nl = Vec::new();
        write_mcp_response(&mut out_nl, "{\"ok\":true}", WireFraming::Newline).unwrap();
        assert_eq!(String::from_utf8(out_nl).unwrap(), "{\"ok\":true}\n");

        let mut out_cl = Vec::new();
        write_mcp_response(&mut out_cl, "{\"ok\":true}", WireFraming::ContentLength).unwrap();
        assert_eq!(
            String::from_utf8(out_cl).unwrap(),
            "Content-Length: 11\r\n\r\n{\"ok\":true}"
        );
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
    fn test_mcp_tools_list_has_fifteen_valid_tools_and_unified_defaults() {
        let raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let tools = val["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 15);

        let expected = [
            "cad_inspect",
            "cad_search",
            "cad_query",
            "cad_stats",
            "cad_loops",
            "cad_crop",
            "cad_svg",
            "cad_pdf",
            "cad_frames",
            "cad_audit",
            "cad_health",
            "cad_annotate",
            "cad_diff",
            "cad_tile",
            "cad_batch",
        ];
        for (tool, name) in tools.iter().zip(expected.iter()) {
            assert_eq!(tool["name"], *name);
            assert!(tool["description"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
            assert!(tool["inputSchema"]["required"].is_array());
        }
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["max_texts"]["default"],
            150
        );
        assert_eq!(
            tools[5]["inputSchema"]["properties"]["max_kb"]["default"],
            100
        );
        assert_eq!(
            tools[14]["inputSchema"]["properties"]["recursive"]["default"],
            true
        );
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

    #[test]
    fn test_mcp_e2e_new_tools_and_fixed_search_crop_on_dxf() {
        use acadrust::entities::{DimensionAligned, Line, LwPolyline, MText, Text};
        use acadrust::{CadDocument, EntityType, Vector2, Vector3};

        let mut doc = CadDocument::new();
        let mut l1 = Line::default();
        l1.common.layer = "A-WALL".to_string();
        l1.start = Vector3::new(0.0, 0.0, 0.0);
        l1.end = Vector3::new(100.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(l1)).unwrap();

        let mut poly = LwPolyline::new();
        poly.common.layer = "A-AREA".to_string();
        poly.is_closed = true;
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)] {
            poly.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();

        let mut t1 = Text::default();
        t1.common.layer = "A-ANNO".to_string();
        t1.value = "ROOM 101".to_string();
        t1.insertion_point = Vector3::new(20.0, 20.0, 0.0);
        t1.height = 5.0;
        doc.add_entity(EntityType::Text(t1)).unwrap();

        let mut m1 = MText::default();
        m1.common.layer = "A-NOTE".to_string();
        m1.value = "NOTES:\\P1. M10 anchor\\P2. M10 washer".to_string();
        m1.insertion_point = Vector3::new(150.0, 50.0, 0.0);
        m1.height = 5.0;
        doc.add_entity(EntityType::MText(Box::new(m1))).unwrap();

        let mut d1 = DimensionAligned::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
        );
        d1.base.common.layer = "A-DIM".to_string();
        d1.base.text_middle_point = Vector3::new(50.0, -10.0, 0.0);
        d1.base.text = "999".to_string();
        doc.add_entity(EntityType::Dimension(Box::new(
            acadrust::entities::Dimension::Aligned(d1),
        )))
        .unwrap();

        let tmp = std::env::temp_dir().join(format!("cadpeek_mcp_test_{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let dxf_path = tmp.join("sample.dxf");
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
        let dxf_str = dxf_path.to_str().unwrap();

        // 1. cad_inspect with fields preserves ok and safety flags
        let ins_req = json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "cad_inspect", "arguments": { "file": dxf_str, "fields": "bbox" } }
        });
        let ins_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ins_req.to_string()).unwrap()).unwrap();
        assert_eq!(ins_resp["result"]["isError"], false);
        let ins_body: Value =
            serde_json::from_str(ins_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(ins_body["ok"], true);
        assert!(ins_body.get("dims_total").is_some());
        assert!(ins_body.get("dims_truncated").is_some());
        assert!(ins_body.get("probe").is_none());

        // 2. cad_query
        let q_req = json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": { "name": "cad_query", "arguments": { "file": dxf_str, "layers": ["A-WALL"], "types": "LINE" } }
        });
        let q_resp: Value =
            serde_json::from_str(&handle_mcp_message(&q_req.to_string()).unwrap()).unwrap();
        let q_body: Value =
            serde_json::from_str(q_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(q_body["ok"], true);
        assert_eq!(q_body["total"], 1);
        assert_eq!(q_body["entities"][0]["etype"], "LINE");

        // 3. cad_loops
        let lp_req = json!({
            "jsonrpc": "2.0", "id": 12, "method": "tools/call",
            "params": { "name": "cad_loops", "arguments": { "file": dxf_str, "min_area": 100.0 } }
        });
        let lp_resp: Value =
            serde_json::from_str(&handle_mcp_message(&lp_req.to_string()).unwrap()).unwrap();
        let lp_body: Value =
            serde_json::from_str(lp_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(lp_body["ok"], true);
        assert!(lp_body["total"].as_u64().unwrap() >= 1);

        // 4. cad_crop with labels_json exports real pixel_bbox & norm_bbox
        let jpg_path = tmp.join("crop.jpg");
        let labels_path = tmp.join("labels.json");
        let cr_req = json!({
            "jsonrpc": "2.0", "id": 13, "method": "tools/call",
            "params": {
                "name": "cad_crop",
                "arguments": {
                    "file": dxf_str,
                    "out": jpg_path.to_str().unwrap(),
                    "labels_json": labels_path.to_str().unwrap()
                }
            }
        });
        let cr_resp: Value =
            serde_json::from_str(&handle_mcp_message(&cr_req.to_string()).unwrap()).unwrap();
        assert_eq!(cr_resp["result"]["isError"], false);
        let lbl_val: Value =
            serde_json::from_str(&fs::read_to_string(&labels_path).unwrap()).unwrap();
        assert!(lbl_val["label_count"].as_u64().unwrap() >= 1);
        assert!(lbl_val["labels"][0]["pixel_bbox"].is_array());
        assert!(lbl_val["labels"][0]["norm_bbox"].is_array());

        // 5. cad_svg, cad_pdf, cad_annotate, cad_stats, cad_audit
        let svg_path = tmp.join("out.svg");
        let svg_req = json!({
            "jsonrpc": "2.0", "id": 14, "method": "tools/call",
            "params": { "name": "cad_svg", "arguments": { "file": dxf_str, "out": svg_path.to_str().unwrap() } }
        });
        let svg_resp: Value =
            serde_json::from_str(&handle_mcp_message(&svg_req.to_string()).unwrap()).unwrap();
        assert_eq!(svg_resp["result"]["isError"], false);
        assert!(svg_path.exists());

        let pdf_path = tmp.join("out.pdf");
        let pdf_req = json!({
            "jsonrpc": "2.0", "id": 15, "method": "tools/call",
            "params": { "name": "cad_pdf", "arguments": { "file": dxf_str, "out": pdf_path.to_str().unwrap() } }
        });
        let pdf_resp: Value =
            serde_json::from_str(&handle_mcp_message(&pdf_req.to_string()).unwrap()).unwrap();
        assert_eq!(pdf_resp["result"]["isError"], false);
        assert!(pdf_path.exists());

        let ann_path = tmp.join("ann.dxf");
        let ann_req = json!({
            "jsonrpc": "2.0", "id": 16, "method": "tools/call",
            "params": {
                "name": "cad_annotate",
                "arguments": {
                    "file": dxf_str,
                    "out": ann_path.to_str().unwrap(),
                    "notes": [{ "x": 10.0, "y": 10.0, "message": "Check corner" }],
                    "include_audit": true
                }
            }
        });
        let ann_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ann_req.to_string()).unwrap()).unwrap();
        assert_eq!(ann_resp["result"]["isError"], false);
        assert!(ann_path.exists());

        // 6. cad_stats csv_dir emits UTF-8-SIG BOM
        let csv_out = tmp.join("stats_csv");
        let st_req = json!({
            "jsonrpc": "2.0", "id": 17, "method": "tools/call",
            "params": {
                "name": "cad_stats",
                "arguments": {
                    "file": dxf_str,
                    "csv_dir": csv_out.to_string_lossy()
                }
            }
        });
        let st_raw = handle_mcp_message(&st_req.to_string()).unwrap_or_default();
        let st_resp: Value = serde_json::from_str(&st_raw).unwrap_or(Value::Null);
        assert_eq!(st_resp["result"]["isError"], false);
        assert!(fs::read_to_string(csv_out.join("blocks.csv"))
            .unwrap_or_default()
            .starts_with('\u{feff}'));
        assert!(fs::read_to_string(csv_out.join("layers.csv"))
            .unwrap_or_default()
            .starts_with('\u{feff}'));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mcp_oversized_content_length_returns_32600_with_content_length_framing() {
        let oversized = MAX_MCP_MESSAGE_BYTES + 1;
        let payload = format!("Content-Length: {oversized}\r\n\r\n");
        let mut cursor = Cursor::new(payload.as_bytes());
        let mut out = Vec::new();
        assert!(run_mcp_stdio_with_rw(&mut cursor, &mut out).is_ok());
        let resp_str = String::from_utf8(out).unwrap_or_default();
        assert!(resp_str.starts_with("Content-Length: "));
        let body = resp_str.split("\r\n\r\n").nth(1).unwrap_or("");
        let val: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        assert_eq!(val["error"]["code"], -32600);
    }

    #[test]
    fn test_mcp_norm_validation_and_schema_no_rotate_fields() {
        let raw_tools = handle_mcp_message(r#"{"jsonrpc":"2.0","id":30,"method":"tools/list"}"#)
            .unwrap_or_default();
        let val: Value = serde_json::from_str(&raw_tools).unwrap_or(Value::Null);
        let tools = val["result"]["tools"].as_array().cloned().unwrap_or_default();
        for name in ["cad_query", "cad_loops", "cad_annotate"] {
            let t = tools.iter().find(|item| item["name"] == name);
            assert!(t.is_some());
            if let Some(tool) = t {
                assert!(tool["inputSchema"]["properties"]["no_rotate"].is_object());
                if name == "cad_annotate" {
                    assert!(tool["inputSchema"]["properties"]["layout"].is_object());
                }
            }
        }

        let bad_norm_args = json!({ "file": "dummy.dwg", "norm": "0.0,0.0,1.5,1.0" });
        let err = resolve_bbox_or_norm_cached(&bad_norm_args, "dummy.dwg", "auto", true).err();
        assert!(err
            .as_deref()
            .is_some_and(|m| m.contains("--norm expects normalized [0.0..1.0] fractions")));
        assert_eq!(
            classify_mcp_error(err.as_deref().unwrap_or("")),
            "INVALID_BBOX"
        );
    }
}
