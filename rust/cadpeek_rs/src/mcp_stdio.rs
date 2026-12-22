//! Native pure-Rust JSON-RPC 2.0 `stdio` MCP server for `maiyulao-cad`.
//!
//! Protocol contract:
//! - Supports BOTH newline-delimited JSON-RPC 2.0 AND `Content-Length: N\r\n\r\n` LSP/MCP framing on `stdin`.
//! - Writes valid JSON-RPC 2.0 responses strictly to `stdout` using the matching framing.
//! - Any diagnostics or non-protocol notices go exclusively to `stderr`.

use crate::batch_frames::{
    batch_catalog_rs, detect_frames_rs, export_frames_unified_with_cad_rs, search_catalog_rs,
    search_dir_or_catalog_rs,
};
use crate::block_defs;
use crate::command_dispatch::{
    self, canonical_measure_only, canonical_query_group, AuditLayoutBuildOpts, ContextOpts,
    InspectRequest, LoopsRequest, MatchSymbolRequest, MeasureFinalizeOpts, MeasureFlagSpec,
    PdfRenderOutput, PdfRenderRequest, QueryFinalizeOpts, QueryFlagSpec, RasterRenderOutput,
    RasterRenderRequest, RenderRequest, RenderRoute, StatsRequest, SvgRenderRequest,
    TileRenderRequest,
};
use crate::domains::{aec, locate_items_with_grid, AxisGridSummary};
use crate::elicitation_eval::{self, ContextEnvelope, EnvelopeFinalizeOpts, SceneSummarySignals};
use crate::error_classify::{CadError, CadErrorCode};
use crate::health_annotate::{audit_with_health, ReviewAnnotation};
use crate::native_enablers_bridge::{AuditComplianceMetrics, AuditNativeOpts};
use crate::project_audit;
use crate::render::resolve_raster_out_path;
use crate::response_envelope::{
    to_wire_value, AuditLayoutBody, AuditLayoutBodyOpts, AuditLayoutItemEnvelope,
    BlockInstancesPageBody, Chain2, Chain3, EmptyExtra, MeasureFacesExtra, MultiLayoutAuditBody,
    QueryPageBody, RenderLabelsExtra, ResponseEnvelope, TypedAgentEnvelope,
};
use crate::rule_pack_ctx;
use crate::scene_ir::{
    query_layouts_paged, QueryPage,
};
use crate::tiles::{parse_gcp_arg, GcpPoint};
use crate::{
    list_target_layouts_for_all_file, load_cad_doc_cached, search_file_rs, CORE_VERSION,
};
use serde_json::{json, Value};
#[cfg(test)]
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_INSPECT_MAX_TEXTS: usize = 80;
const DEFAULT_SEARCH_LIMIT: usize = 100;
const DEFAULT_AUDIT_MAX_ANOMALIES: usize = 150;
pub const MAX_MCP_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_MCP_HEADER_LINES: usize = 64;
const MAX_MCP_HEADER_LINE_BYTES: usize = 16 * 1024;

/// MCP protocol revisions accepted by `initialize`, oldest first; ordering is used for
/// capability gating. Sessions that never initialize use the default (oldest) revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpProtocol {
    #[default]
    V2024_11_05,
    V2025_06_18,
    V2025_11_25,
}

impl McpProtocol {
    /// Every supported revision, oldest first.
    pub const SUPPORTED: [McpProtocol; 3] =
        [Self::V2024_11_05, Self::V2025_06_18, Self::V2025_11_25];

    /// The `protocolVersion` wire string of this revision.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V2024_11_05 => MCP_PROTOCOL_VERSION,
            Self::V2025_06_18 => "2025-06-18",
            Self::V2025_11_25 => "2025-11-25",
        }
    }

    /// The newest supported revision not later than a YYYY-MM-DD request; a missing or
    /// malformed version, or a date before every supported revision, gets the default.
    pub fn negotiate(requested: Option<&str>) -> McpProtocol {
        let Some(date) = requested.filter(|v| is_revision_date(v)) else {
            return Self::default();
        };
        // YYYY-MM-DD strings sort lexicographically in date order.
        Self::SUPPORTED
            .into_iter()
            .rev()
            .find(|p| p.as_str() <= date)
            .unwrap_or_default()
    }

    /// Whether `outputSchema` / `structuredContent` may be sent: revision 2025-06-18 or later
    /// and the `CADPEEK_MCP_STRUCTURED` switch not turned off.
    pub fn structured(self) -> bool {
        self >= McpProtocol::V2025_06_18 && structured_output_enabled()
    }
}

/// Whether `v` is a protocol revision date: exactly `YYYY-MM-DD` in ASCII digits, month
/// 01-12 and day 01-31 (days are not checked against the month).
fn is_revision_date(v: &str) -> bool {
    let b = v.as_bytes();
    // The two ASCII digits at `at` as a number.
    let two = |at: usize| match (b[at], b[at + 1]) {
        (h @ b'0'..=b'9', l @ b'0'..=b'9') => Some(u32::from(h - b'0') * 10 + u32::from(l - b'0')),
        _ => None,
    };
    b.len() == 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[7] == b'-'
        && two(5).is_some_and(|month| (1..=12).contains(&month))
        && two(8).is_some_and(|day| (1..=31).contains(&day))
}

/// `CADPEEK_MCP_STRUCTURED=0` (surrounding whitespace ignored) turns structured output off;
/// unset or any other value keeps it on.
pub fn structured_output_enabled() -> bool {
    cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_structured
}

/// Capacity shared by all MCP response frames in flight: `MAIYULAO_MCP_OUTPUT_MB` / `CADPEEK_MCP_OUTPUT_MB`
/// (whole MiB, default 64).
pub fn mcp_output_capacity_bytes() -> usize {
    cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_output_bytes()
}

/// Size limit of one tool result frame: `MAIYULAO_MCP_RESULT_MB` / `CADPEEK_MCP_RESULT_MB` (whole MiB, default 6; 0 means
/// the default), never above the in-flight capacity or 32 MiB.
pub fn mcp_result_limit_bytes() -> usize {
    let cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
    output::effective_result_limit(cfg.mcp_result_bytes(), cfg.mcp_output_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFraming {
    Newline,
    ContentLength,
}

/// Encode raw bytes as standard RFC 4648 base64 via the `base64` crate (SIMD-accelerated).
pub fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[derive(Debug, Clone)]
struct McpFrameError {
    message: String,
    framing: WireFraming,
    code: i64,
    recoverable: bool,
}

enum BoundedLineResult {
    Eof,
    Line,
    TooLong(usize),
    InvalidUtf8,
}

pub(crate) fn strip_optional_utf8_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn is_lsp_header_start(trimmed: &str) -> bool {
    let Some((name, _)) = trimmed.split_once(':') else {
        return false;
    };
    let field = name.trim();
    field.eq_ignore_ascii_case("content-length") || field.eq_ignore_ascii_case("content-type")
}

fn is_valid_http_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Read at most `max_bytes` bytes of a single line from `reader`, preventing unbounded heap
/// allocation when an untrusted client omits newline terminators and checking byte length
/// before UTF-8 validation so multi-byte codepoints split at `max_bytes` still report `TooLong`.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut String,
    max_bytes: usize,
) -> io::Result<BoundedLineResult> {
    buf.clear();
    let limit = (max_bytes as u64).saturating_add(1);
    let mut raw = Vec::new();
    let n = reader.take(limit).read_until(b'\n', &mut raw)?;
    if n == 0 {
        return Ok(BoundedLineResult::Eof);
    }
    if n > max_bytes && !raw.ends_with(b"\n") {
        return Ok(BoundedLineResult::TooLong(n));
    }
    let mut trimmed_len = raw.len();
    while trimmed_len > 0 && matches!(raw[trimmed_len - 1], b'\r' | b'\n') {
        trimmed_len -= 1;
    }
    if trimmed_len > max_bytes {
        return Ok(BoundedLineResult::TooLong(trimmed_len));
    }
    match String::from_utf8(raw) {
        Ok(s) => {
            *buf = s;
            Ok(BoundedLineResult::Line)
        }
        Err(_) => Ok(BoundedLineResult::InvalidUtf8),
    }
}

fn read_next_mcp_message_ex<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, WireFraming)>, McpFrameError> {
    let mut first_line = String::new();
    loop {
        match read_line_bounded(reader, &mut first_line, MAX_MCP_MESSAGE_BYTES).map_err(|e| {
            McpFrameError {
                message: format!("MCP stdin read failed: {e}"),
                framing: WireFraming::Newline,
                code: -32700,
                recoverable: false,
            }
        })? {
            BoundedLineResult::Eof => return Ok(None),
            BoundedLineResult::TooLong(n) => {
                return Err(McpFrameError {
                    message: format!(
                        "Message too large: line length >= {n} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
                    ),
                    framing: WireFraming::Newline,
                    code: -32600,
                    recoverable: false,
                });
            }
            BoundedLineResult::InvalidUtf8 => {
                return Err(McpFrameError {
                    message: "Parse error: MCP request line is not valid UTF-8".to_string(),
                    framing: WireFraming::Newline,
                    code: -32700,
                    recoverable: true,
                });
            }
            BoundedLineResult::Line => {}
        }
        if first_line.starts_with('\u{feff}') {
            first_line.drain(..'\u{feff}'.len_utf8());
        }
        let trimmed = strip_optional_utf8_bom(first_line.trim());
        if trimmed.is_empty() {
            continue;
        }
        // Only enter LSP/MCP Content-Length header framing when the line explicitly starts
        // with `Content-Length:` or `Content-Type:` (case-insensitive). All other lines
        // (JSON objects, bare `null`/`123`/arrays, or malformed garbage) are handled as
        // single newline-delimited frames so malformed first lines never wedge the session.
        if !is_lsp_header_start(trimmed) {
            if trimmed.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(McpFrameError {
                    message: format!(
                        "Message too large: message length {} exceeds maximum allowed {} bytes",
                        trimmed.len(),
                        MAX_MCP_MESSAGE_BYTES
                    ),
                    framing: WireFraming::Newline,
                    code: -32600,
                    recoverable: false,
                });
            }
            first_line.truncate(first_line.trim_end().len());
            let lead_ws = first_line.len() - first_line.trim_start().len();
            if lead_ws > 0 {
                first_line.drain(..lead_ws);
            }
            if first_line.starts_with('\u{feff}') {
                first_line.drain(..'\u{feff}'.len_utf8());
            }
            let lead_after_bom = first_line.len() - first_line.trim_start().len();
            if lead_after_bom > 0 {
                first_line.drain(..lead_after_bom);
            }
            return Ok(Some((first_line, WireFraming::Newline)));
        }
        if trimmed.len() > MAX_MCP_HEADER_LINE_BYTES {
            return Err(McpFrameError {
                message: format!(
                    "Invalid Request: MCP header line length {} exceeds maximum {MAX_MCP_HEADER_LINE_BYTES} bytes",
                    trimmed.len()
                ),
                framing: WireFraming::ContentLength,
                code: -32600,
                recoverable: false,
            });
        }
        let mut saw_cl_header = false;
        let mut content_length: Option<usize> = match parse_content_length_header_checked(
            trimmed,
            &mut saw_cl_header,
        ) {
            Some(Ok(len)) => Some(len),
            Some(Err((code, recoverable, msg))) => {
                return Err(McpFrameError {
                    message: msg,
                    framing: WireFraming::ContentLength,
                    code,
                    recoverable,
                });
            }
            None => None,
        };
        let mut header_line = String::new();
        let mut header_count = 1usize;
        loop {
            match read_line_bounded(reader, &mut header_line, MAX_MCP_HEADER_LINE_BYTES).map_err(
                |e| McpFrameError {
                    message: format!("MCP header read failed: {e}"),
                    framing: WireFraming::ContentLength,
                    code: -32700,
                    recoverable: false,
                },
            )? {
                BoundedLineResult::Eof => {
                    return Err(McpFrameError {
                        message: "Parse error: unexpected EOF while reading MCP headers".to_string(),
                        framing: WireFraming::ContentLength,
                        code: -32700,
                        recoverable: false,
                    });
                }
                BoundedLineResult::TooLong(n) => {
                    return Err(McpFrameError {
                        message: format!(
                            "Invalid Request: MCP header line length >= {n} exceeds maximum {MAX_MCP_HEADER_LINE_BYTES} bytes"
                        ),
                        framing: WireFraming::ContentLength,
                        code: -32600,
                        recoverable: false,
                    });
                }
                BoundedLineResult::InvalidUtf8 => {
                    return Err(McpFrameError {
                        message: "Parse error: MCP header line is not valid UTF-8".to_string(),
                        framing: WireFraming::ContentLength,
                        code: -32700,
                        recoverable: true,
                    });
                }
                BoundedLineResult::Line => {}
            }
            let htrim = strip_optional_utf8_bom(header_line.trim());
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
            let Some((hname, _)) = htrim.split_once(':') else {
                return Err(McpFrameError {
                    message: format!("Parse error: malformed MCP header line '{htrim}'"),
                    framing: WireFraming::ContentLength,
                    code: -32700,
                    recoverable: true,
                });
            };
            if !is_valid_http_header_name(hname.trim()) {
                return Err(McpFrameError {
                    message: format!("Parse error: invalid MCP header field '{}'", hname.trim()),
                    framing: WireFraming::ContentLength,
                    code: -32700,
                    recoverable: true,
                });
            }
            if let Some(parsed) = parse_content_length_header_checked(htrim, &mut saw_cl_header) {
                match parsed {
                    Ok(len) => {
                        if content_length.is_none() {
                            content_length = Some(len);
                        }
                    }
                    Err((code, recoverable, msg)) => {
                        return Err(McpFrameError {
                            message: msg,
                            framing: WireFraming::ContentLength,
                            code,
                            recoverable,
                        });
                    }
                }
            }
        }
        let Some(len) = content_length else {
            return Err(McpFrameError {
                message: "Parse error: missing Content-Length header".to_string(),
                framing: WireFraming::ContentLength,
                code: -32700,
                recoverable: true,
            });
        };
        if len > MAX_MCP_MESSAGE_BYTES {
            return Err(McpFrameError {
                message: format!(
                    "Message too large: Content-Length {len} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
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
) -> Option<Result<usize, (i64, bool, String)>> {
    let (name, val) = line.split_once(':')?;
    if name.trim().eq_ignore_ascii_case("content-length") {
        *saw_cl_header = true;
        let raw = val.trim();
        if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            match raw.parse::<usize>() {
                Ok(len) => Some(Ok(len)),
                Err(_) => Some(Err((
                    -32600,
                    false,
                    format!(
                        "Message too large: Content-Length '{raw}' exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
                    ),
                ))),
            }
        } else {
            Some(Err((
                -32700,
                true,
                format!("Parse error: invalid Content-Length value '{raw}'"),
            )))
        }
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

pub(crate) use cad_kernel::request_ctx::{
    current_request, request_cancelled, with_request, CancelFlag, RequestContext,
};

mod output;
mod policy;
mod prompts;
mod resources;
mod runtime;

pub use policy::{
    build_mcp_contract_schema, enrich_command_cli_schema, enrich_top_cli_schema,
    validate_workspace_arg, McpServerConfig, OutputTargetKind,
};

fn mcp_worker_count() -> usize {
    if let Some(n) = cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_workers {
        return n.clamp(1, 8);
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    cores.clamp(2, 4)
}

pub fn run_mcp_stdio_with_rw_config<R: BufRead, W: Write + Send>(
    reader: &mut R,
    writer: &mut W,
    config: McpServerConfig,
) -> Result<(), String> {
    crate::ensure_domain_hooks_registered();
    let profile = config.profile.clone();
    runtime::serve(
        reader,
        writer,
        &profile,
        std::sync::Arc::new(runtime::Server::with_config(config)),
    )
}

pub fn run_mcp_stdio_with_rw_profile<R: BufRead, W: Write + Send>(
    reader: &mut R,
    writer: &mut W,
    profile: &str,
) -> Result<(), String> {
    run_mcp_stdio_with_rw_config(reader, writer, McpServerConfig::with_profile(profile))
}

pub fn run_mcp_stdio_with_rw<R: BufRead, W: Write + Send>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(), String> {
    run_mcp_stdio_with_rw_profile(reader, writer, "compiler")
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop with explicit security & profile configuration.
pub fn run_mcp_stdio_with_config(config: McpServerConfig) -> Result<(), String> {
    runtime::stdio_with_config(config)
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop with the given tool profile.
pub fn run_mcp_stdio_with_profile(profile: &str) -> Result<(), String> {
    runtime::stdio(profile)
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop using the default `"compiler"` profile.
pub fn run_mcp_stdio() -> Result<(), String> {
    run_mcp_stdio_with_profile("compiler")
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop until EOF (defaults to `"compiler"` profile).
pub fn run_mcp_stdio_server() -> Result<(), String> {
    run_mcp_stdio_with_profile("compiler")
}

/// Process a single JSON-RPC 2.0 message under the default `"compiler"` profile.
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message(raw_line: &str) -> Option<String> {
    handle_mcp_message_with_profile(raw_line, "compiler")
}

/// Process a single JSON-RPC 2.0 message under the specified `profile` (`"compiler"` | `"core"` | `"full"` | `"aec"` | `"mcad"` | `"extended"`).
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message_with_profile(raw_line: &str, profile: &str) -> Option<String> {
    let config = McpServerConfig::with_profile(profile);
    handle_mcp_message_with_config(raw_line, &config)
}

/// Process a single JSON-RPC 2.0 message under an explicit [`McpServerConfig`].
pub fn handle_mcp_message_with_config(raw_line: &str, config: &McpServerConfig) -> Option<String> {
    let cleaned = strip_optional_utf8_bom(raw_line.trim_start());
    let req: Value = match serde_json::from_str(cleaned) {
        Ok(v) => v,
        Err(e) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {e}"),
            ));
        }
    };

    handle_request_with_config(&req, &config.profile, config, McpProtocol::default())
}

fn handle_request_with_config(
    req: &Value,
    profile: &str,
    config: &McpServerConfig,
    protocol: McpProtocol,
) -> Option<String> {
    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let id_opt = obj.get("id");
    if id_opt.is_some_and(|id| !runtime::valid_id(id)) {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request: invalid id"));
    }
    let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
        return Some(jsonrpc_error(
            id_opt.cloned().unwrap_or(Value::Null),
            -32600,
            "Invalid Request: missing 'method'",
        ));
    };

    if method.starts_with("notifications/") || id_opt.is_none() {
        return None;
    }

    let id = id_opt.cloned().unwrap_or(Value::Null);
    let params = obj.get("params");

    match method {
        "initialize" => {
            let negotiated_ver = McpProtocol::negotiate(
                params
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str()),
            )
            .as_str();
            let result = if cad_plugin_api::McpProfile::parse(profile)
                == cad_plugin_api::McpProfile::Compiler
            {
                json!({
                    "protocolVersion": negotiated_ver,
                    "capabilities": {
                        "tools": {},
                        "resources": {},
                        "prompts": {}
                    },
                    "serverInfo": {
                        "name": "maiyulao-cad",
                        "version": CORE_VERSION
                    },
                    "instructions": "Use `cad_eval` to run JavaScript/TypeScript in-process against the pure-Rust CAD kernel via global `cad`. Prefer `const doc = cad.open(path)` to reuse the in-memory document cache, filter in Rust (`doc.entities/rawEntities/texts/dimensions/inserts/loops/duplicateSegments`), pass `{ include_hidden: true }` when inspecting frozen/off layers, pass a directory path to `cad.audit(dirPath)` for multi-sheet project consistency, use `cad.sketch()` for 2D constraint solving and `cad.ir()` for parametric dependency graphs, return `doc.render('preview.jpg', ...)` to inspect drawings visually, and call `cad.dts()` for the full TypeScript API declaration."
                })
            } else {
                json!({
                    "protocolVersion": negotiated_ver,
                    "capabilities": {
                        "tools": {},
                        "resources": {},
                        "prompts": {}
                    },
                    "serverInfo": {
                        "name": "maiyulao-cad",
                        "version": CORE_VERSION
                    }
                })
            };
            Some(jsonrpc_ok(id, result))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => {
            let tools = if protocol.structured() {
                policy::enrich_mcp_tools_list(
                    cad_plugin_api::command_spec::generate_mcp_tools_list_with_output_schema(
                        cad_plugin_api::McpProfile::parse(profile),
                    ),
                )
            } else {
                mcp_tool_definitions_for_profile(profile)
            };
            Some(jsonrpc_ok(
                id,
                json!({
                    "tools": tools
                }),
            ))
        }
        "tools/call" => {
            let budget = Default::default();
            let body = handle_tools_call(&id, params, &budget, McpProtocol::default(), config)
                .map(|(text, _permit)| text)
                .unwrap_or_else(|| runtime::output_exceeded(&id));
            Some(body)
        }
        "resources/list" => Some(jsonrpc_ok(id, json!({ "resources": [] }))),
        "resources/templates/list" => Some(jsonrpc_ok(id, resources::templates_list())),
        "resources/read" => {
            let budget = Default::default();
            let body = handle_resources_read(&id, params, &budget, McpProtocol::default(), config)
                .map(|(text, _permit)| text)
                .unwrap_or_else(|| runtime::busy(id));
            Some(body)
        }
        // Prompts only render text, so they are answered inline and never queued.
        "prompts/list" => Some(jsonrpc_ok(id, prompts::prompts_list())),
        "prompts/get" => Some(match prompts::prompts_get(params) {
            Ok(result) => jsonrpc_ok(id, result),
            Err(message) => jsonrpc_error(id, -32602, &message),
        }),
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

fn check_call(params: Option<&Value>) -> Result<(&str, Option<&Value>), &'static str> {
    let Some(p) = params.and_then(|v| v.as_object()) else {
        return Err("Invalid params: expected object");
    };
    let Some(tool_name) = p.get("name").and_then(|v| v.as_str()) else {
        return Err("Invalid params: missing tool 'name'");
    };
    if tool_name.trim().is_empty() || p.get("arguments").is_some_and(|v| !v.is_object()) {
        return Err("Invalid params: expected tool name and object arguments");
    }
    Ok((tool_name, p.get("arguments")))
}

/// The `params.uri` string of `resources/read`. Params that are missing or not an object,
/// and a missing or null `uri`, are "missing"; a `uri` of any other type is not a string.
fn resource_uri(params: Option<&Value>) -> Result<&str, &'static str> {
    match params.and_then(Value::as_object).and_then(|p| p.get("uri")) {
        None | Some(Value::Null) => Err("Invalid params: missing resource 'uri'"),
        Some(Value::String(uri)) => Ok(uri),
        Some(_) => Err("Invalid params: resource 'uri' must be a string"),
    }
}

fn is_known_mcp_tool(name: &str) -> bool {
    matches!(
        name,
        "cad_inspect"
            | "cad_query"
            | "cad_match_symbol"
            | "cad_axes"
            | "cad_cross_check"
            | "cad_overlay_check"
            | "cad_pmi"
            | "cad_measure"
            | "cad_render"
            | "cad_audit"
            | "cad_diff"
            | "cad_annotate"
            | "cad_search"
            | "cad_stats"
            | "cad_loops"
            | "cad_crop"
            | "cad_svg"
            | "cad_pdf"
            | "cad_frames"
            | "cad_health"
            | "cad_tile"
            | "cad_batch"
            | "cad_eval"
    )
}

fn handle_tools_call(
    id: &Value,
    params: Option<&Value>,
    budget: &std::sync::Arc<output::Budget>,
    protocol: McpProtocol,
    config: &McpServerConfig,
) -> Option<(String, Option<output::Permit>)> {
    let (tool_name, args) = match check_call(params) {
        Ok(call) => call,
        Err(message) => return Some((jsonrpc_error(id.clone(), -32602, message), None)),
    };
    if !is_known_mcp_tool(tool_name) {
        return Some((
            jsonrpc_error(id.clone(), -32602, &format!("UnknownTool: '{tool_name}'")),
            None,
        ));
    }
    let empty_args = Value::Object(serde_json::Map::new());
    let args = args.unwrap_or(&empty_args);
    let res = run_tool(tool_name, args, config)?;

    let call = output::Call {
        tool: tool_name,
        structured: protocol.structured(),
        args: Some(args),
    };
    output::encode(budget, id, &call, res).map(|(body, permit)| (body, Some(permit)))
}

/// `resources/read`: runs the tool call a template URI names, like `tools/call`, and answers
/// with the same JSON text. A missing or non-string `params.uri` is JSON-RPC -32602; an
/// unknown URI or a target the template does not read is -32002; `None` when the request
/// was cancelled or met in-flight contention.
/// `protocol` is the session's: a suggested narrower `tools/call` is sized for it.
fn handle_resources_read(
    id: &Value,
    params: Option<&Value>,
    budget: &Arc<output::Budget>,
    protocol: McpProtocol,
    config: &McpServerConfig,
) -> Option<(String, Option<output::Permit>)> {
    let uri = match resource_uri(params) {
        Ok(uri) => uri,
        Err(message) => return Some((jsonrpc_error(id.clone(), -32602, message), None)),
    };
    let read = resources::parse_uri(uri).and_then(|(template, args)| {
        resources::target_allowed(template, &args).then_some((template, args))
    });
    let Some((template, args)) = read else {
        let not_found = output::resource_not_found(id, &json!(uri));
        return Some((not_found.to_string(), None));
    };
    let result = run_tool(template.tool, &args, config)?;
    let call = output::Call {
        tool: template.tool,
        structured: protocol.structured(),
        args: Some(&args),
    };
    output::encode_resource(budget, id, uri, &call, result)
}

/// Runs one tool for `tools/call` or `resources/read` inside its identity trace and panic
/// guard; `None` when the request was cancelled.
fn run_tool(
    tool_name: &str,
    args: &Value,
    config: &McpServerConfig,
) -> Option<Result<(Value, Option<Vec<u8>>), output::ToolFailure>> {
    let verb = tool_name.strip_prefix("cad_").unwrap_or(tool_name);
    let trace = crate::cad_trace::IdentityTrace::begin("mcp", verb);
    let outcome = catch_unwind(AssertUnwindSafe(|| dispatch_tool(tool_name, args, config)));
    if crate::cad_trace::is_recording_flow() {
        match &outcome {
            Ok(Ok((val, img))) => {
                let bytes = serde_json::to_string(val).map_or(0, |s| s.len());
                let img_bytes = img.as_ref().map_or(0, Vec::len);
                crate::cad_trace::record_step(
                    "mcp.reply",
                    verb,
                    &format!("ok,bytes={bytes},img={img_bytes}"),
                );
            }
            Ok(Err(f)) => {
                let code = f.code.map_or("TOOL_ERROR", |c| c.as_str());
                crate::cad_trace::mark_outcome(false, code);
                crate::cad_trace::record_step("mcp.reply", verb, &format!("ERR:{code}"));
            }
            Err(_) => {
                crate::cad_trace::mark_outcome(false, "INTERNAL_PANIC");
                crate::cad_trace::record_step("mcp.reply", verb, "ERR:INTERNAL_PANIC");
            }
        }
    }
    drop(trace);
    if request_cancelled() {
        return None;
    }
    Some(match outcome {
        Ok(r) => r,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "Unexpected internal panic during tool execution".to_string()
            };
            // The annotation may already be published, so it must not be blindly retried.
            Err(output::ToolFailure {
                code: Some(CadErrorCode::RuntimeError),
                message: format!("InternalPanic: {msg}"),
                executed: (tool_name == "cad_annotate").then_some(true),
            })
        }
    })
}

impl From<CadError> for output::ToolFailure {
    fn from(err: CadError) -> Self {
        Self::from_cad_error(err, None)
    }
}

fn validate_arg_type(key: &str, val: &Value, arg_type: cad_plugin_api::ArgType) -> Result<(), CadError> {
    use cad_plugin_api::ArgType;
    if val.is_null() {
        return Ok(());
    }
    let ok = match arg_type {
        ArgType::Boolean => val.is_boolean(),
        ArgType::Integer => val.as_u64().is_some(),
        ArgType::Number => val.as_f64().is_some_and(|n| n.is_finite()),
        ArgType::String | ArgType::Path => val.is_string(),
        ArgType::PathArray => {
            val.is_string()
                || val
                    .as_array()
                    .is_some_and(|arr| arr.iter().all(|item| item.is_string()))
        }
        ArgType::Csv | ArgType::StringArray => {
            val.is_string()
                || val
                    .as_array()
                    .is_some_and(|arr| arr.iter().all(|item| item.is_string() || item.is_array()))
        }
        ArgType::Bbox => val.is_string() || val.is_array(),
        ArgType::JsonOrPath => val.is_string() || val.is_object(),
        ArgType::ObjectArray => val.is_array() || val.is_object(),
    };
    if !ok {
        return Err(CadError::invalid_args(format!(
            "argument '{key}' expects {}, got {}",
            arg_type.cli_type_name(),
            val
        )));
    }
    Ok(())
}

fn validate_mcp_enum_and_range_values(tool_name: &str, args: &Value) -> Result<(), CadError> {
    let Some(obj) = args.as_object() else {
        return Ok(());
    };
    if let Some(s) = obj.get("theme").and_then(Value::as_str) {
        crate::error_classify::validate_theme_typed(s)?;
    }
    if let Some(s) = obj.get("domain").and_then(Value::as_str) {
        crate::error_classify::validate_domain_typed(s)?;
    }
    if let Some(s) = obj.get("cad_format").and_then(Value::as_str) {
        crate::error_classify::validate_cad_format_typed(s)?;
    }
    if let Some(s) = obj.get("format").and_then(Value::as_str) {
        let low = s.trim().to_ascii_lowercase();
        let is_tiles = tool_name == "cad_tile" || opt_bool(args, "tiles", false);
        let is_split = opt_bool(args, "split_frames", false);
        let valid = if is_tiles {
            matches!(low.as_str(), "png" | "jpg" | "jpeg" | "geojson")
        } else if is_split {
            matches!(low.as_str(), "jpg" | "jpeg" | "pdf")
        } else {
            matches!(low.as_str(), "png" | "jpg" | "jpeg")
        };
        if !valid {
            return Err(CadError::invalid_format(format!(
                "invalid 'format' '{s}' (expected {})",
                if is_tiles {
                    "'png', 'jpg', 'jpeg', or 'geojson'"
                } else if is_split {
                    "'jpg', 'jpeg', or 'pdf'"
                } else {
                    "'png', 'jpg', or 'jpeg'"
                }
            )));
        }
    }
    if let Some(s) = obj.get("unit").and_then(Value::as_str) {
        crate::error_classify::validate_unit_typed(s)?;
    }
    if let Some(s) = obj.get("only").and_then(Value::as_str) {
        if canonical_measure_only(s).is_none() {
            return Err(CadError::invalid_args(format!(
                "invalid 'only' '{s}' (expected 'blocks' or 'lengths')"
            )));
        }
    }
    if let Some(s) = obj.get("group_by").and_then(Value::as_str) {
        if canonical_query_group(s).is_none() {
            return Err(CadError::invalid_args(format!(
                "invalid 'group_by' '{s}' (expected 'layer', 'type', or 'block_name')"
            )));
        }
    }
    if let Some(v) = obj.get("gap_tol").filter(|v| !v.is_null()) {
        crate::error_classify::validate_gap_tol_typed(v.as_f64())?;
    }
    if let Some(v) = obj.get("min_area").filter(|v| !v.is_null()) {
        crate::error_classify::validate_finite_nonneg_typed("min_area", v.as_f64())?;
    }
    if let Some(v) = obj.get("tol").filter(|v| !v.is_null()) {
        crate::error_classify::validate_finite_nonneg_typed("tol", v.as_f64())?;
    }
    if let Some(v) = obj.get("clash_tol").filter(|v| !v.is_null()) {
        crate::error_classify::validate_finite_nonneg_typed("clash_tol", v.as_f64())?;
    }
    if let Some(v) = obj.get("min_score").filter(|v| !v.is_null()) {
        if let Some(ms) = v.as_f64() {
            crate::error_classify::validate_min_score_typed(ms)?;
        }
    }
    if let Some(v) = obj.get("scale").filter(|v| !v.is_null()) {
        crate::error_classify::validate_scale_typed(v.as_f64())?;
    }
    Ok(())
}

fn validate_mcp_args_against_spec(tool_name: &str, args: &Value) -> Result<(), CadError> {
    use cad_plugin_api::ArgType;
    let Some(obj) = args.as_object() else {
        return Err(CadError::invalid_args(
            "tool arguments must be a JSON object",
        ));
    };
    if let Some(v) = obj.get("allow_external_xrefs") {
        validate_arg_type("allow_external_xrefs", v, ArgType::Boolean)?;
    }
    for (k, ty) in [
        ("overwrite", ArgType::Boolean),
        ("rooms", ArgType::Boolean),
        ("symbols", ArgType::Boolean),
        ("line_faces", ArgType::Boolean),
        ("mixed_faces", ArgType::Boolean),
        ("include_vertices", ArgType::Boolean),
        ("no_vertices", ArgType::Boolean),
        ("max_anomalies", ArgType::Integer),
        ("max_files", ArgType::Integer),
        ("budget_tokens", ArgType::Integer),
        ("chord_tol", ArgType::Number),
        ("close_gaps", ArgType::Number),
        ("export_dir", ArgType::Path),
        ("export_pdf", ArgType::Path),
        ("out_dir", ArgType::Path),
        ("sample_bbox", ArgType::Bbox),
        ("block_name", ArgType::String),
        ("block_filter", ArgType::String),
        ("layers", ArgType::Csv),
        ("layer", ArgType::Csv),
        ("types", ArgType::Csv),
        ("type", ArgType::Csv),
        ("entity_types", ArgType::Csv),
        ("entity_type", ArgType::Csv),
        ("gcps", ArgType::StringArray),
        ("pattern", ArgType::String),
    ] {
        if let Some(v) = obj.get(k) {
            validate_arg_type(k, v, ty)?;
        }
    }
    let spec_lookup = if tool_name == "cad_match_symbol" {
        "match-symbol"
    } else {
        tool_name
    };
    if let Some(spec) = cad_plugin_api::find_command_spec(spec_lookup) {
        for arg in spec.args {
            let key = arg.effective_mcp_name();
            if let Some(v) = obj.get(key) {
                // Some CLI paths have an inline object schema on the MCP transport; null means omitted.
                if arg.mcp_schema_json.is_some()
                    && arg.to_mcp_property_schema()["type"] == "object"
                {
                    if !v.is_null() && !v.is_object() {
                        return Err(CadError::invalid_args(format!(
                            "argument '{key}' expects an object"
                        )));
                    }
                } else {
                    validate_arg_type(key, v, arg.arg_type)?;
                }
            }
            if arg.name != key {
                if let Some(v) = obj.get(arg.name) {
                    validate_arg_type(arg.name, v, arg.arg_type)?;
                }
            }
        }
    }
    validate_mcp_enum_and_range_values(tool_name, args)?;
    Ok(())
}

fn dispatch_tool(
    name: &str,
    args: &Value,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), output::ToolFailure> {
    // Rejected before anything ran, so an annotate call reports that it did not execute.
    let rejected = |err: CadError| {
        output::ToolFailure::from_cad_error(err, (name == "cad_annotate").then_some(false))
    };
    validate_mcp_args_against_spec(name, args).map_err(rejected)?;
    let allow_ext =
        policy::resolve_effective_allow_external_xrefs(args, config.allow_external_xrefs)
            .map_err(|msg| rejected(CadError::from(msg)))?;
    let _xref_guard = crate::fidelity_ext::enter_allow_external_xrefs(allow_ext);
    match name {
        // 7 orthogonal core tools
        "cad_inspect" => tool_cad_inspect(args, config).map(|v| (v, None)),
        "cad_query" => tool_cad_query(args).map(|v| (v, None)),
        "cad_match_symbol" => tool_cad_match_symbol(args, None).map(|v| (v, None)),
        "cad_axes" => tool_cad_axes(args).map(|v| (v, None)),
        "cad_cross_check" => tool_cad_cross_check(args).map(|v| (v, None)),
        "cad_overlay_check" => tool_cad_overlay_check(args).map(|v| (v, None)),
        "cad_pmi" => tool_cad_pmi(args).map(|v| (v, None)),
        "cad_measure" => tool_cad_measure(args, config).map(|v| (v, None)),
        "cad_render" => tool_cad_render(args, config),
        "cad_audit" => tool_cad_audit(args).map(|v| (v, None)),
        "cad_diff" => tool_cad_diff(args, config).map(|v| (v, None)),
        // Its failures already report whether the annotation was published.
        "cad_annotate" => return tool_cad_annotate(args, config).map(|v| (v, None)),
        // Legacy aliases (always supported regardless of profile)
        "cad_search" => tool_cad_search(args).map(|v| (v, None)),
        "cad_stats" => tool_cad_stats(args, config).map(|v| (v, None)),
        "cad_loops" => tool_cad_loops(args).map(|v| (v, None)),
        "cad_crop" => tool_cad_crop(args, config),
        "cad_svg" => tool_cad_svg(args, config).map(|v| (v, None)),
        "cad_pdf" => tool_cad_pdf(args, config).map(|v| (v, None)),
        "cad_frames" => tool_cad_frames(args, config).map(|v| (v, None)),
        "cad_health" => tool_cad_health(args).map(|v| (v, None)),
        "cad_tile" => tool_cad_tile(args, config).map(|v| (v, None)),
        "cad_batch" => tool_cad_batch(args, config).map(|v| (v, None)),
        "cad_eval" => tool_cad_eval(args, config),
        _ => Err(CadError::unknown_tool(format!("'{name}'"))),
    }
    .map_err(output::ToolFailure::from)
}

// ---------------------------------------------------------------------------
// Argument extraction helpers
// ---------------------------------------------------------------------------

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, CadError> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CadError::invalid_args(format!("missing required string argument '{key}'")))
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

/// Extract an array of file paths WITHOUT splitting array elements on commas
/// (so filenames like `"Plan, Rev A.dwg"` remain intact).
fn opt_path_list(args: &Value, key: &str) -> Result<Vec<String>, CadError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| {
                        CadError::invalid_args(format!("'{key}' array elements must be strings"))
                    })?
                    .trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
            Ok(out)
        }
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![t.to_string()])
            }
        }
        Some(other) => Err(CadError::invalid_args(format!(
            "'{key}' must be an array of file paths, got {other}"
        ))),
    }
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

fn parse_bbox_value(val: &Value) -> Result<(f64, f64, f64, f64), CadError> {
    if let Some(s) = val.as_str() {
        let parts: Vec<&str> = s.split(',').map(|x| x.trim()).collect();
        if parts.len() != 4 {
            return Err(CadError::invalid_bbox(format!(
                "expected 4 comma-separated numbers, got '{s}'"
            )));
        }
        let x0: f64 = parts[0]
            .parse()
            .map_err(|_| CadError::invalid_bbox(format!("invalid float '{}'", parts[0])))?;
        let y0: f64 = parts[1]
            .parse()
            .map_err(|_| CadError::invalid_bbox(format!("invalid float '{}'", parts[1])))?;
        let x1: f64 = parts[2]
            .parse()
            .map_err(|_| CadError::invalid_bbox(format!("invalid float '{}'", parts[2])))?;
        let y1: f64 = parts[3]
            .parse()
            .map_err(|_| CadError::invalid_bbox(format!("invalid float '{}'", parts[3])))?;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err(CadError::invalid_bbox("coordinates must be finite"));
        }
        return Ok((x0, y0, x1, y1));
    }
    if let Some(arr) = val.as_array() {
        if arr.len() != 4 {
            return Err(CadError::invalid_bbox(format!(
                "expected 4-element array, got length {}",
                arr.len()
            )));
        }
        let x0 = arr[0]
            .as_f64()
            .ok_or_else(|| CadError::invalid_bbox("element 0 must be a number"))?;
        let y0 = arr[1]
            .as_f64()
            .ok_or_else(|| CadError::invalid_bbox("element 1 must be a number"))?;
        let x1 = arr[2]
            .as_f64()
            .ok_or_else(|| CadError::invalid_bbox("element 2 must be a number"))?;
        let y1 = arr[3]
            .as_f64()
            .ok_or_else(|| CadError::invalid_bbox("element 3 must be a number"))?;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err(CadError::invalid_bbox("coordinates must be finite"));
        }
        return Ok((x0, y0, x1, y1));
    }
    Err(CadError::invalid_bbox(
        "expected 'xmin,ymin,xmax,ymax' string or [xmin,ymin,xmax,ymax] array",
    ))
}

fn opt_bbox4(args: &Value, key: &str) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    match args.get(key).filter(|v| !v.is_null()) {
        Some(v) => Ok(Some(parse_bbox_value(v)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
fn resolve_bbox_or_norm_cached(
    args: &Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    resolve_bbox_or_norm_cached_opts(args, file, layout, auto_rotate, false)
}

fn resolve_bbox_or_norm_cached_opts(
    args: &Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    full_norm_unbounded: bool,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    command_dispatch::resolve_bbox_or_norm_coords(
        file,
        layout,
        auto_rotate,
        opt_bbox4(args, "bbox")?,
        opt_bbox4(args, "norm")?,
        full_norm_unbounded,
    )
}

fn classify_mcp_error(msg: &str) -> &'static str {
    crate::error_classify::classify_error_message(msg).code
}

// ---------------------------------------------------------------------------
// 15 Consolidated High-Cohesion MCP Tool Implementations
// ---------------------------------------------------------------------------

fn tool_cad_inspect(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let req = InspectRequest {
        file,
        layout: opt_str(args, "layout").unwrap_or("auto"),
        auto_rotate: !opt_bool(args, "no_rotate", false),
        fields: opt_str(args, "fields"),
        full: opt_bool(args, "full", false),
        include_entities: opt_bool(args, "include_entities", false),
        include_occluded: opt_bool(args, "include_occluded", false),
        max_texts: opt_usize(args, "max_texts", DEFAULT_INSPECT_MAX_TEXTS),
        budget_tokens: args
            .get("budget_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .filter(|&n| n > 0),
        sheet_set: opt_str(args, "sheet_set"),
        out: opt_str(args, "out").or_else(|| opt_str(args, "out_dir")),
        recursive: opt_bool(args, "recursive", true),
        max_files: args
            .get("max_files")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize),
        preview: None,
        ctx: ContextOpts {
            context: context_arg.as_deref(),
            save_context: opt_bool(args, "save_context", false),
        },
    };
    req.validate()?;
    let (source_file, pack) =
        rule_pack_ctx::resolve_rule_pack_readonly(Path::new(req.file), req.ctx.context)?;

    match req.target_kind() {
        command_dispatch::InspectTarget::SheetSetDst => {
            return command_dispatch::execute_inspect_dst(&req, source_file.as_deref(), &pack);
        }
        command_dispatch::InspectTarget::Directory => {
            let out_dir = req.default_catalog_out_dir();
            policy::validate_mcp_output_path(
                &out_dir,
                OutputTargetKind::Directory,
                &[req.file],
                config,
            )?;
            let (_, val) = command_dispatch::execute_inspect_directory(
                &req,
                &out_dir,
                source_file.as_deref(),
                &pack,
            )?;
            return Ok(val);
        }
        command_dispatch::InspectTarget::FileAllLayouts
        | command_dispatch::InspectTarget::FileSingleLayout => {}
    }

    crate::with_request_layout_snapshot(req.file, req.layout, || -> Result<Value, CadError> {
        let cached = crate::doc_loader::load_cad_doc_cached_typed(req.file)?;
        if req.layout.eq_ignore_ascii_case("all") {
            let (_primary_res, top_val) = command_dispatch::inspect_all_layouts_enriched(
                &req,
                &cached,
                source_file.as_deref(),
                &pack,
                true,
            )?;
            return Ok(top_val);
        }

        command_dispatch::inspect_single_layout_enriched(
            &req,
            &cached,
            req.layout,
            true,
            source_file.as_deref(),
            &pack,
        )
    })
}

fn tool_cad_search(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let pattern = req_str(args, "pattern")?;
    let is_regex = opt_bool(args, "regex", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let limit = opt_usize(args, "limit", DEFAULT_SEARCH_LIMIT).max(1);

    if Path::new(file).is_dir() {
        let out = search_dir_or_catalog_rs(file, pattern, is_regex, layout, !no_rotate, limit)?;
        return serde_json::to_value(&out).map_err(|e| {
            CadError::runtime(format!("Failed serializing catalog search result: {e}"))
        });
    }

    let out = search_file_rs(file, pattern, is_regex, layout, !no_rotate, limit)?;
    serde_json::to_value(&out)
        .map_err(|e| CadError::runtime(format!("Failed serializing search result: {e}")))
}

fn tool_cad_match_symbol(args: &Value, offset: Option<usize>) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let sample_bb = opt_bbox4(args, "like_bbox")?
        .or(opt_bbox4(args, "sample_bbox")?)
        .ok_or_else(|| {
            CadError::invalid_args("missing required bbox 'like_bbox' or 'sample_bbox'")
        })?;
    let min_score = opt_f64(args, "min_score", 0.85);
    let allow_scale = opt_bool(args, "allow_scale", false);
    let allow_mirror = opt_bool(args, "allow_mirror", false);
    let limit = opt_usize(args, "limit", 200);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let page = command_dispatch::execute_match_symbol(&MatchSymbolRequest {
        file,
        sample_bbox: [sample_bb.0, sample_bb.1, sample_bb.2, sample_bb.3],
        layout,
        auto_rotate: !no_rotate,
        min_score,
        allow_scale,
        allow_mirror,
        layers: &layers,
        offset: offset.unwrap_or_default(),
        limit,
    })?;
    let result = if offset.is_some() {
        serde_json::to_value(&page)
    } else {
        serde_json::to_value(&page.outcome)
    };
    result.map_err(|e| CadError::runtime(format!("Failed serializing symbol_match result: {e}")))
}

fn source_action(args: &Value, action: crate::scene_ir::source::Action<'_>) -> Result<Value, CadError> {
    for name in ["bbox","norm","layer","layers","types","type","entity_type","entity_types",
        "instances","include_blocks","loops","rooms","line_faces","mixed_faces","block","block_name","text","pattern",
        "like_bbox","sample_bbox","include_points","with_axes","tiles","preview","split_frames",
        "export_cad_dir","ctb","grid","labels_json","scale","unit","csv_dir"] {
        if args.get(name).is_some_and(|v| !v.is_null() && v != false) {
            return Err(CadError::invalid_args(format!("source conflicts with {name}")));
        }
    }
    crate::scene_ir::source::run(req_str(args,"file")?, opt_str(args,"layout").unwrap_or("auto"),
        !opt_bool(args,"no_rotate",false), req_str(args,"source")?,action)
        .map_err(CadError::from)
}

#[cfg(feature = "agent-compiler")]
fn find_eval_raster_out_path(val: &Value) -> Option<&str> {
    let is_raster = |s: &str| {
        let lower = s.trim().to_ascii_lowercase();
        lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png")
    };
    let obj = val.as_object()?;
    if let Some(p) = obj
        .get("out_path")
        .and_then(Value::as_str)
        .filter(|s| is_raster(s))
    {
        return Some(p);
    }
    for v in obj.values() {
        if let Some(p) = v
            .as_object()
            .and_then(|m| m.get("out_path"))
            .and_then(Value::as_str)
            .filter(|s| is_raster(s))
        {
            return Some(p);
        }
    }
    None
}

#[cfg(feature = "agent-compiler")]
fn extract_eval_inline_image(eval_out: &Value, config: &McpServerConfig) -> Option<Vec<u8>> {
    let result = eval_out.get("result")?;
    let raw_path = find_eval_raster_out_path(result)?;
    let resolved =
        policy::validate_mcp_output_path(raw_path, OutputTargetKind::File, &[], config).ok()?;
    let max_bytes = (mcp_result_limit_bytes() / 2).min(4 * 1024 * 1024);
    let meta = fs::metadata(&resolved).ok()?;
    if !meta.is_file() || meta.len() == 0 || (meta.len() as usize) > max_bytes {
        return None;
    }
    let bytes = fs::read(&resolved).ok()?;
    image::guess_format(&bytes).ok()?;
    Some(bytes)
}

fn tool_cad_eval(
    args: &Value,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), CadError> {
    let code = req_str(args, "code")?;
    let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
    #[cfg(feature = "agent-compiler")]
    {
        let max_instructions = match timeout_ms {
            Some(ms) => ((ms.clamp(100, 120_000) as usize).saturating_mul(500)).max(5_000_000),
            None => 5_000_000,
        };
        let ws = config
            .workspace
            .clone()
            .or_else(|| Some(config.startup_cwd.clone()));
        let opts = crate::compiler_host::CompilerEvalOpts {
            workspace: ws,
            max_instructions,
            filename: "cad_eval.js".to_owned(),
            ..Default::default()
        };
        let eval_out = crate::compiler_host::eval_cad_script(code, &opts).map_err(|err_val| {
            let msg = serde_json::to_string(&err_val).unwrap_or_else(|_| {
                err_val
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("cad_eval execution failed")
                    .to_owned()
            });
            CadError::runtime(msg)
        })?;
        let img = extract_eval_inline_image(&eval_out, config);
        Ok((eval_out, img))
    }
    #[cfg(not(feature = "agent-compiler"))]
    {
        let _ = (code, timeout_ms, config);
        Err(CadError::runtime(
            "cad_eval requires building maiyulao-cad with the `agent-compiler` feature",
        ))
    }
}

fn tool_cad_query(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    crate::with_request_layout_snapshot(file, layout, || query_with_context(args, file))
}

#[derive(serde::Serialize)]
struct QueryMapExtra<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    blocks: Option<&'a [block_defs::BlockDefinitionOut]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dynamic_blocks: Option<&'a [cad_enablers::DynamicBlockInstanceInfo]>,
    #[serde(flatten)]
    context: &'a ContextEnvelope,
}

#[derive(serde::Serialize)]
struct LayoutSelectionReasonExtra<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    layout_selection_reason: Option<&'a str>,
}

fn query_with_context(args: &Value, file: &str) -> Result<Value, CadError> {
    let link_field = if args.get("dependencies").is_some_and(|v| !v.is_null()) {
        "dependencies"
    } else {
        "suggest_links"
    };
    if args.get(link_field).is_some_and(|v| !v.is_null()) {
        let key = req_str(args, link_field)?;
        // Edit-preparation results keep their own file-level snapshot_version and no doc_id,
        // so CLI, MCP and Python return the same JSON.
        crate::cache_version::verify_request_snapshot_version_typed(
            Path::new(file),
            opt_str(args, "snapshot_version"),
        )?;
        let filters = args.as_object().is_none_or(|obj| {
            obj.iter().any(|(k, v)| {
                !v.is_null()
                    && !matches!(
                        k.as_str(),
                        "file" | "layout" | "no_rotate" | "snapshot_version"
                    )
                    && k != link_field
            })
        });
        let query = if link_field == "dependencies" {
            crate::drawing::dependencies
        } else {
            crate::drawing::suggest_links
        };
        return query(file, key, opt_str(args, "layout").unwrap_or("auto"), filters)
            .map_err(CadError::from);
    }
    let with_axes = opt_bool(args, "with_axes", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        rule_pack_ctx::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
    let has_like = args.get("like_bbox").is_some_and(|v| !v.is_null())
        || args.get("sample_bbox").is_some_and(|v| !v.is_null());
    let pattern_opt = opt_str(args, "text").or_else(|| opt_str(args, "pattern"));
    let has_text = pattern_opt.is_some();
    let mut types = ["types", "type", "entity_types", "entity_type"]
        .iter()
        .map(|key| opt_string_list(args, key))
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    let raw_group = opt_str(args, "group_by");
    let group_hint = raw_group.and_then(canonical_query_group);
    let count_only = opt_bool(args, "count_only", false);
    let has_instances =
        crate::scene_ir::instance_mode(&types, opt_bool(args, "instances", false), group_hint)?;
    let block_name = opt_str(args, "block_name").or_else(|| opt_str(args, "block"));
    let include_blocks = opt_bool(args, "include_blocks", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let has_source = args.get("source").is_some_and(|v| !v.is_null());
    let offset = opt_usize(args, "offset", 0);
    let limit = opt_usize(args, "limit", 200);
    let include_points = opt_bool(args, "include_points", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let include_hidden =
        opt_bool(args, "include_hidden", false) || opt_bool(args, "include_hidden_layers", false);
    let group = QueryFlagSpec {
        has_source,
        has_text,
        has_like_bbox: has_like,
        has_instances,
        include_blocks,
        has_block: block_name.is_some(),
        count_only,
        group_by: raw_group,
        offset,
        is_dir: Path::new(file).is_dir(),
        has_spatial_filter: ["bbox", "norm"]
            .iter()
            .any(|key| args.get(*key).is_some_and(|v| !v.is_null())),
        has_layer_filter: !layers.is_empty(),
        has_type_filter: !types.is_empty(),
    }
    .validate()?;
    let aggregate = group.is_some() || count_only;
    let snapshot_version = opt_str(args, "snapshot_version");
    let env_opts = EnvelopeFinalizeOpts {
        target_path: Path::new(file),
        source_file: source_file.as_deref(),
        pack: &pack,
        save_context,
        fields_filter: None,
    };
    let query_finalize_opts = QueryFinalizeOpts {
        file,
        layout,
        auto_rotate: !no_rotate,
        instances: has_instances,
        source_file: source_file.as_deref(),
        pack: &pack,
        save_context,
    };

    if has_source {
        let val = source_action(
            args,
            crate::scene_ir::source::Action::Query { offset, limit },
        )?;
        let doc_id = crate::cache_version::verify_request_snapshot_version_typed(
            Path::new(file),
            snapshot_version,
        )?;
        let envelope = elicitation_eval::finalize_context_only(&env_opts)?;
        return serde_json::to_value(
            &TypedAgentEnvelope::with_doc_id(&val, Some(doc_id.as_str()), &envelope)
                .with_snapshot_version(Some(doc_id.as_str())),
        )
        .map_err(|e| CadError::runtime(format!("Failed serializing query source result: {e}")));
    }

    if has_like {
        let mut val = tool_cad_match_symbol(args, Some(offset))?;
        let doc_id = crate::cache_version::verify_request_snapshot_version_typed(
            Path::new(file),
            snapshot_version,
        )?;
        if with_axes {
            crate::domains::attach_axis_locations_for_layout_or_all_with_pack(
                &mut val,
                file,
                layout,
                !no_rotate,
                Some(&pack),
            );
        }
        let (_, envelope) =
            command_dispatch::finalize_query_context_and_enrich(&[], &query_finalize_opts)?;
        return serde_json::to_value(
            &TypedAgentEnvelope::with_doc_id(&val, Some(doc_id.as_str()), &envelope)
                .with_snapshot_version(Some(doc_id.as_str())),
        )
        .map_err(|e| CadError::runtime(format!("Failed serializing symbol match result: {e}")));
    }

    if has_instances {
        types.clear();
    }

    if aggregate {
        let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?
            .map(|(x, y, u, v)| [x, y, u, v]);
        let filter = crate::scene_ir::SceneQueryFilter {
            bbox, layers: &layers, etypes: &types, block_name,
            text_filter: None, include_occluded, include_hidden_layers: include_hidden,
        };
        let typed = QueryPage::counts_typed(file, layout, &crate::scene_ir::QueryCountsOpts {
            auto_rotate: !no_rotate, filter, instances: has_instances, group_by: group,
        })?;
        let mut val = serde_json::to_value(typed)
            .map_err(|e| CadError::runtime(format!("Failed serializing query counts: {e}")))?;
        let doc_id = crate::cache_version::verify_request_snapshot_version_typed(
            Path::new(file),
            snapshot_version,
        )?;
        if with_axes {
            crate::domains::attach_axis_locations_for_layout_or_all_with_pack(
                &mut val,
                file,
                layout,
                !no_rotate,
                Some(&pack),
            );
        }
        let envelope = elicitation_eval::finalize_context_only(&env_opts)?;
        return serde_json::to_value(
            &TypedAgentEnvelope::with_doc_id(&val, Some(doc_id.as_str()), &envelope)
                .with_snapshot_version(Some(doc_id.as_str())),
        )
        .map_err(|e| CadError::runtime(format!("Failed serializing query counts result: {e}")));
    }

    let is_regex = opt_bool(args, "regex", false);
    let eff_limit = if pattern_opt.is_some() {
        if limit == 0 {
            0
        } else {
            limit.max(1)
        }
    } else {
        limit
    };

    if Path::new(file).is_dir() {
        let pattern = pattern_opt.ok_or_else(|| {
            CadError::invalid_args("directory query requires `text` or `pattern`")
        })?;
        let spatial = ["bbox", "norm"]
            .iter()
            .any(|key| args.get(*key).is_some_and(|v| !v.is_null()));
        if spatial || block_name.is_some() || !layers.is_empty() || !types.is_empty() {
            return Err(CadError::invalid_args(
                "directory catalog text search does not accept `block`, `bbox`, `norm`, `layer`, or `type`",
            ));
        }
        let out = crate::batch_frames::search_dir_or_catalog_paged_rs(
            file,
            pattern,
            is_regex,
            layout,
            !no_rotate,
            offset,
            eff_limit,
        )?;
        let envelope = elicitation_eval::finalize_context_only(&env_opts)?;
        return serde_json::to_value(&TypedAgentEnvelope::with_doc_id(&out, None, &envelope))
            .map_err(|e| {
                CadError::runtime(format!("Failed serializing catalog search result: {e}"))
            });
    }

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        let text_filter = pattern_opt.map(|p| (p, is_regex));
        let filter = crate::scene_ir::SceneQueryFilter {
            bbox: None, layers: &layers, etypes: &types, block_name,
            text_filter, include_occluded, include_hidden_layers: include_hidden,
        };
        let typed = crate::scene_ir::query_layouts_paged_typed(
            file,
            &layout_names,
            &crate::scene_ir::QueryExecOpts {
                auto_rotate: !no_rotate, filter,
                cursor: crate::scene_ir::PageCursor::new(offset, eff_limit),
                include_points, instances: has_instances && pattern_opt.is_none(),
            },
            |lay| Ok(resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1])),
        )?;
        let mut val = serde_json::to_value(typed)
            .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout query: {e}")))?;
        let doc_id = crate::cache_version::verify_request_snapshot_version_typed(
            Path::new(file),
            snapshot_version,
        )?;
        if with_axes {
            crate::domains::attach_axis_locations_for_layout_or_all_with_pack(
                &mut val,
                file,
                "all",
                !no_rotate,
                Some(&pack),
            );
        }
        let blocks = if has_instances && include_blocks {
            let ref_names: Vec<String> = val
                .get("instances")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|row| {
                            row.get("raw_block_name")
                                .or_else(|| row.get("block_name"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            load_cad_doc_cached(file)
                .ok()
                .map(|cached| block_defs::extract_referenced_block_definitions(&cached.doc, &ref_names))
        } else {
            None
        };
        let missing_shx: Vec<String> = val
            .get("missing_shx_fonts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let (dyn_blocks, envelope) =
            command_dispatch::finalize_query_context_and_enrich(&missing_shx, &query_finalize_opts)?;
        return serde_json::to_value(
            &TypedAgentEnvelope::with_doc_id(
                &val,
                Some(doc_id.as_str()),
                QueryMapExtra {
                    blocks: blocks.as_deref(),
                    dynamic_blocks: dyn_blocks.as_deref(),
                    context: &envelope,
                },
            )
            .with_snapshot_version(Some(doc_id.as_str())),
        )
        .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout query: {e}")));
    }

    // Single-layout fast path: zero-DOM strongly-typed ResponseEnvelope<QueryPageBody / BlockInstancesPageBody>.
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    if has_instances && pattern_opt.is_none() {
        let filter = crate::scene_ir::SceneQueryFilter {
            bbox, layers: &layers, etypes: &[], block_name,
            text_filter: None, include_occluded: false, include_hidden_layers: include_hidden,
        };
        let page = QueryPage::load_with_opts(
            file, layout, !no_rotate, &filter, crate::scene_ir::PageCursor::new(offset, limit), true,
        )?;
        let res = page.instances()?;
        let blocks = if include_blocks {
            let ref_names: Vec<String> = res
                .instances
                .iter()
                .map(|r| {
                    if !r.raw_block_name.is_empty() {
                        r.raw_block_name.clone()
                    } else {
                        r.block_name.clone()
                    }
                })
                .collect();
            load_cad_doc_cached(file)
                .ok()
                .map(|cached| block_defs::extract_referenced_block_definitions(&cached.doc, &ref_names))
        } else {
            None
        };
        let doc_id = crate::cache_version::verify_request_snapshot_version_typed(
            Path::new(file),
            snapshot_version,
        )?;
        let (dyn_blocks, envelope) =
            command_dispatch::finalize_query_context_and_enrich(&[], &query_finalize_opts)?;
        if with_axes {
            match aec::extract_axis_grid_rs_with_pack(file, layout, !no_rotate, Some(&pack)) {
                Ok(grid) => {
                    let annotated = locate_items_with_grid(res.instances.as_slice(), &grid);
                    let body = BlockInstancesPageBody::from_instances_result_mapped(
                        &res,
                        annotated.as_slice(),
                        blocks.as_deref(),
                        dyn_blocks.as_deref(),
                    )
                    .with_axis_grid_summary(Some(AxisGridSummary::from_grid(&grid)));
                    let env = ResponseEnvelope::with_snapshot(
                        Some(doc_id.clone()),
                        Some(doc_id),
                        body,
                        envelope,
                    );
                    return serde_json::to_value(&env).map_err(|e| {
                        CadError::runtime(format!("Failed serializing block instances: {e}"))
                    });
                }
                Err(err) => {
                    let mut body = BlockInstancesPageBody::from_instances_result(
                        &res,
                        blocks.as_deref(),
                        dyn_blocks.as_deref(),
                    );
                    body.push_degraded_reason(format!("with_axes_unavailable({err})"));
                    let env = ResponseEnvelope::with_snapshot(
                        Some(doc_id.clone()),
                        Some(doc_id),
                        body,
                        envelope,
                    );
                    return serde_json::to_value(&env).map_err(|e| {
                        CadError::runtime(format!("Failed serializing block instances: {e}"))
                    });
                }
            }
        }
        let body = BlockInstancesPageBody::from_instances_result(
            &res,
            blocks.as_deref(),
            dyn_blocks.as_deref(),
        );
        let env = ResponseEnvelope::with_snapshot(
            Some(doc_id.clone()),
            Some(doc_id),
            body,
            envelope,
        );
        return serde_json::to_value(&env)
            .map_err(|e| CadError::runtime(format!("Failed serializing block instances: {e}")));
    }

    let text_filter = pattern_opt.map(|p| (p, is_regex));
    let filter = crate::scene_ir::SceneQueryFilter {
        bbox, layers: &layers, etypes: &types, block_name,
        text_filter, include_occluded, include_hidden_layers: include_hidden,
    };
    let page = QueryPage::load_with_opts(
        file, layout, !no_rotate, &filter, crate::scene_ir::PageCursor::new(offset, eff_limit), false,
    )?;
    let res = page.entities(include_points, include_occluded)?;
    let doc_id = crate::cache_version::verify_request_snapshot_version_typed(
        Path::new(file),
        snapshot_version,
    )?;
    let (_, envelope) = command_dispatch::finalize_query_context_and_enrich(
        &res.missing_shx_fonts,
        &query_finalize_opts,
    )?;
    if with_axes {
        match aec::extract_axis_grid_rs_with_pack(file, layout, !no_rotate, Some(&pack)) {
            Ok(grid) => {
                let annotated = locate_items_with_grid(res.entities.as_slice(), &grid);
                let body = QueryPageBody::from_query_result_mapped(
                    &res,
                    annotated.as_slice(),
                    pattern_opt,
                )
                .with_axis_grid_summary(Some(AxisGridSummary::from_grid(&grid)));
                let env = ResponseEnvelope::with_snapshot(
                    Some(doc_id.clone()),
                    Some(doc_id),
                    body,
                    envelope,
                );
                return serde_json::to_value(&env)
                    .map_err(|e| CadError::runtime(format!("Failed serializing query result: {e}")));
            }
            Err(err) => {
                let mut body = QueryPageBody::from_query_result(&res, pattern_opt);
                body.push_degraded_reason(format!("with_axes_unavailable({err})"));
                let env = ResponseEnvelope::with_snapshot(
                    Some(doc_id.clone()),
                    Some(doc_id),
                    body,
                    envelope,
                );
                return serde_json::to_value(&env)
                    .map_err(|e| CadError::runtime(format!("Failed serializing query result: {e}")));
            }
        }
    }
    let body = QueryPageBody::from_query_result(&res, pattern_opt);
    let env = ResponseEnvelope::with_snapshot(Some(doc_id.clone()), Some(doc_id), body, envelope);
    serde_json::to_value(&env)
        .map_err(|e| CadError::runtime(format!("Failed serializing query result: {e}")))
}

fn run_stats_or_instances_tool(
    args: &Value,
    default_limit: usize,
    config: &McpServerConfig,
) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
    let instances = opt_bool(args, "instances", false);
    let block_filter = opt_str(args, "block").or_else(|| opt_str(args, "block_filter"));
    let offset = opt_usize(args, "offset", 0);
    let limit = opt_usize(args, "limit", default_limit);
    let unit = opt_str(args, "unit");
    let scale = args.get("scale").and_then(|v| v.as_f64());
    let csv_dir = opt_str(args, "csv_dir");
    if let Some(dir) = csv_dir {
        policy::validate_mcp_output_path(dir, OutputTargetKind::Directory, &[file], config)?;
    }
    let include_nonplot_layers = opt_bool(args, "include_nonplot_layers", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        if instances {
            return query_layouts_paged(
                file, &layout_names, !no_rotate, &layers, &[], block_filter,
                None, true, false, false, offset, limit,
                |lay| Ok(resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1])),
            )
            .map_err(CadError::from);
        }
        let mut layouts_data = Vec::with_capacity(layout_names.len());
        let mut agg = crate::command_dispatch::MultiLayoutMeasureAggregator::new(false);
        for lay in &layout_names {
            let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?;
            let res = crate::stats_impl_with_all_opts(
                file,
                lay,
                !no_rotate,
                layer_csv.as_deref(),
                bbox,
                unit,
                scale,
                include_nonplot_layers,
                gap_tol,
                include_occluded,
            )?;
            agg.push_layout(lay, res.total_net_area, Some(res.total_linear_length));
            layouts_data.push(serde_json::to_value(&res).unwrap_or_else(|_| json!({})));
        }
        return Ok(agg.into_json(layouts_data));
    }

    let (norm_layout, layout_selection_reason) =
        command_dispatch::resolve_measure_norm_layout(file, layout)?;
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?;

    if instances {
        let bb = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let page = QueryPage::load(file, &norm_layout, !no_rotate, bb, &layers, &[], block_filter,
            None, true, offset, limit)?;
        let res = page.instances()?;
        return serde_json::to_value(&TypedAgentEnvelope::append_only(
            &res,
            LayoutSelectionReasonExtra {
                layout_selection_reason: layout_selection_reason.as_deref(),
            },
        ))
        .map_err(|e| CadError::runtime(format!("Failed serializing stats instances: {e}")));
    }

    let res = command_dispatch::execute_stats(&StatsRequest {
        file,
        layout,
        auto_rotate: !no_rotate,
        layer_csv: layer_csv.as_deref(),
        bbox,
        unit,
        scale,
        csv_dir,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    })?;
    let mut value = serde_json::to_value(&res)
        .map_err(|e| CadError::runtime(format!("Failed serializing stats result: {e}")))?;
    crate::agent_hints::attach_degraded_hints(&mut value);
    Ok(value)
}

fn tool_cad_stats(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    crate::command_dispatch::validate_stats_csv_mode(
        opt_str(args, "csv_dir").is_some(),
        opt_str(args, "layout").unwrap_or("auto"),
        !opt_bool(args, "instances", false),
    )?;
    run_stats_or_instances_tool(args, 500, config)
}

fn tool_cad_loops(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let min_area = opt_f64(args, "min_area", 0.0);
    let include_vertices = if args.get("no_vertices").and_then(|v| v.as_bool()).is_some() {
        !opt_bool(args, "no_vertices", false)
    } else {
        opt_bool(args, "include_vertices", true)
    };
    let limit = opt_usize(args, "limit", 200);
    let unit = opt_str(args, "unit");
    let scale = args.get("scale").and_then(|v| v.as_f64());
    let include_nonplot_layers = opt_bool(args, "include_nonplot_layers", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        let mut layouts_data = Vec::with_capacity(layout_names.len());
        let mut agg = crate::command_dispatch::MultiLayoutMeasureAggregator::new(true);
        for lay in &layout_names {
            let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
            let res = crate::scene_ir::extract_closed_loops_rs_with_all_opts(
                file,
                lay,
                !no_rotate,
                &layers,
                bbox,
                min_area,
                include_vertices,
                limit,
                unit,
                scale,
                include_nonplot_layers,
                gap_tol,
                include_occluded,
            )?;
            agg.push_layout(lay, res.total_net_area, None);
            layouts_data.push(serde_json::to_value(&res).unwrap_or_else(|_| json!({})));
        }
        return Ok(agg.into_json(layouts_data));
    }

    let (norm_layout, _) = command_dispatch::resolve_measure_norm_layout(file, layout)?;
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    let res = command_dispatch::execute_loops(&LoopsRequest {
        file,
        layout,
        auto_rotate: !no_rotate,
        layers: &layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        unit,
        scale,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    })?;
    let mut value = serde_json::to_value(&res)
        .map_err(|e| CadError::runtime(format!("Failed serializing loops result: {e}")))?;
    crate::agent_hints::attach_degraded_hints(&mut value);
    Ok(value)
}

fn tool_cad_measure(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    crate::with_request_layout_snapshot(file, layout, || measure_with_context(args, file, config))
}

fn build_measure_faces_extra(
    args: &Value,
    file: &str,
    active_layout: &str,
    layers: &[String],
    line_faces: bool,
    mixed_faces: bool,
) -> Result<MeasureFacesExtra, CadError> {
    if !line_faces && !mixed_faces {
        return Ok(MeasureFacesExtra::default());
    }
    use crate::scene_ir::{
        line_faces as lf, load_or_build_scene_with_rotate, mixed_faces as mf,
    };
    let rotate = !opt_bool(args, "no_rotate", false);
    let scene = load_or_build_scene_with_rotate(file, active_layout, rotate)?;
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, active_layout, rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
    let opts = lf::Options {
        include_nonplot_layers: opt_bool(args, "include_nonplot_layers", false),
        include_occluded: opt_bool(args, "include_occluded", false),
        details: opt_bool(args, "loops", false),
        no_vertices: opt_bool(args, "no_vertices", !opt_bool(args, "include_vertices", true)),
        offset: opt_usize(args, "offset", 0),
        limit: opt_usize(args, "limit", 200),
    };
    let line_faces_val = if line_faces {
        Some(lf::report(&scene, layers, bbox, &opts)?)
    } else {
        None
    };
    let mixed_faces_val = if mixed_faces {
        Some(mf::report(&scene, layers, bbox, &opts)?)
    } else {
        None
    };
    Ok(MeasureFacesExtra {
        line_faces: line_faces_val,
        mixed_faces: mixed_faces_val,
    })
}

fn measure_with_context(
    args: &Value,
    file: &str,
    config: &McpServerConfig,
) -> Result<Value, CadError> {
    let line_faces = opt_bool(args, "line_faces", false);
    let mixed_faces = opt_bool(args, "mixed_faces", false);
    let has_source = args.get("source").is_some_and(|v| !v.is_null());
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let loops = opt_bool(args, "loops", false);
    let rooms = opt_bool(args, "rooms", false);
    let symbols = opt_bool(args, "symbols", false);
    let instances = opt_bool(args, "instances", false);
    let only = MeasureFlagSpec {
        layout,
        only: opt_str(args, "only"),
        loops,
        rooms,
        symbols,
        instances,
        line_faces,
        mixed_faces,
        has_csv_dir: opt_str(args, "csv_dir").is_some(),
        has_gap_tol: args.get("gap_tol").is_some_and(|v| !v.is_null()),
        has_block: opt_str(args, "block")
            .or_else(|| opt_str(args, "block_filter"))
            .is_some(),
        has_source,
        unit: opt_str(args, "unit"),
        scale: args.get("scale").and_then(|v| v.as_f64()),
        gap_tol: args.get("gap_tol").and_then(|v| v.as_f64()),
        min_area: args.get("min_area").and_then(|v| v.as_f64()),
    }
    .validate()?;
    if has_source {
        let val = source_action(args, crate::scene_ir::source::Action::Measure)?;
        let doc_id = crate::request_doc_id_or_derive(file);
        return serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
            &val,
            doc_id.as_deref(),
            EmptyExtra,
        ))
        .map_err(|e| CadError::runtime(format!("Failed serializing measure source result: {e}")));
    }

    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        rule_pack_ctx::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
    let explicit_unit = opt_str(args, "unit");
    let explicit_scale = args.get("scale").and_then(|v| v.as_f64());
    let (eff_unit, eff_scale, unit_from_context) =
        rule_pack_ctx::resolve_measure_priors(explicit_unit, explicit_scale, &pack);

    let no_rotate = opt_bool(args, "no_rotate", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
    let include_nonplot_layers = opt_bool(args, "include_nonplot_layers", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());
    let min_area = opt_f64(args, "min_area", 0.0);
    let include_vertices = if args.get("no_vertices").and_then(|v| v.as_bool()).is_some() {
        !opt_bool(args, "no_vertices", false)
    } else {
        opt_bool(args, "include_vertices", true)
    };
    let offset = opt_usize(args, "offset", 0);
    let limit = opt_usize(args, "limit", 200);
    let block_filter = opt_str(args, "block").or_else(|| opt_str(args, "block_filter"));
    let csv_dir = opt_str(args, "csv_dir");
    if let Some(dir) = csv_dir {
        policy::validate_mcp_output_path(dir, OutputTargetKind::Directory, &[file], config)?;
    }

    if symbols {
        let (active, _) = command_dispatch::resolve_measure_norm_layout(file, layout)?;
        let bounds = resolve_bbox_or_norm_cached_opts(args, file, &active, !no_rotate, true)?;
        let bounds_arr = bounds.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let body = command_dispatch::execute_measure_symbols(
            &command_dispatch::MeasureSymbolsRequest {
                file,
                layout,
                auto_rotate: !no_rotate,
                layers: &layers,
                bbox: bounds,
                limit,
                pack: &pack,
            },
        )?;
        let (_, envelope) = command_dispatch::finalize_measure_enrichments(
            &MeasureFinalizeOpts {
                file,
                active_layout: Some(body.active_layout.as_str()),
                unit_name: None,
                region_bbox: bounds_arr,
                skip_block_enrichments: true,
                unit_from_context,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context,
            },
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
        return serde_json::to_value(&env).map_err(|e| {
            CadError::runtime(format!("Failed serializing measure symbols result: {e}"))
        });
    }

    if rooms {
        let (active, _) = command_dispatch::resolve_measure_norm_layout(file, layout)?;
        let bounds = resolve_bbox_or_norm_cached_opts(args, file, &active, !no_rotate, true)?;
        let bounds_arr = bounds.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let body = command_dispatch::execute_measure_rooms(
            &command_dispatch::MeasureRoomsRequest {
                file,
                layout,
                auto_rotate: !no_rotate,
                layers: &layers,
                bbox: bounds,
                include_vertices,
                limit,
                pack: &pack,
            },
        )?;
        let (_, envelope) = command_dispatch::finalize_measure_enrichments(
            &MeasureFinalizeOpts {
                file,
                active_layout: Some(body.active_layout.as_str()),
                unit_name: None,
                region_bbox: bounds_arr,
                skip_block_enrichments: true,
                unit_from_context,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context,
            },
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
        return serde_json::to_value(&env).map_err(|e| {
            CadError::runtime(format!("Failed serializing measure rooms result: {e}"))
        });
    }

    if let Some(mode) = only {
        let (active, _) = command_dispatch::resolve_measure_norm_layout(file, layout)?;
        let bounds = resolve_bbox_or_norm_cached_opts(args, file, &active, !no_rotate, true)?;
        let bounds_arr = bounds.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let val = crate::measure_only(
            file,
            layout,
            !no_rotate,
            &layers,
            bounds,
            eff_unit,
            eff_scale,
            include_nonplot_layers,
            include_occluded,
            mode,
        )?;
        let active_lay = val
            .get("active_layout")
            .and_then(Value::as_str)
            .map(str::to_string);
        let unit_name = val
            .get("units")
            .and_then(|u| u.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
            &MeasureFinalizeOpts {
                file,
                active_layout: active_lay.as_deref(),
                unit_name: unit_name.as_deref(),
                region_bbox: bounds_arr,
                skip_block_enrichments: mode == "lengths",
                unit_from_context,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context,
            },
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        return serde_json::to_value(
            &TypedAgentEnvelope::with_doc_id(
                &val,
                doc_id.as_deref(),
                Chain2 {
                    a: &native,
                    b: &envelope,
                },
            )
            .with_context_verified(unit_from_context),
        )
        .map_err(|e| CadError::runtime(format!("Failed serializing measure_only result: {e}")));
    }

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        if instances && !loops {
            let val = query_layouts_paged(
                file,
                &layout_names,
                !no_rotate,
                &layers,
                &[],
                block_filter,
                None,
                true,
                false,
                false,
                offset,
                limit,
                |lay| {
                    Ok(
                        resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                            .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]),
                    )
                },
            )?;
            let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                &MeasureFinalizeOpts {
                    file,
                    active_layout: Some("all"),
                    unit_name: None,
                    region_bbox: None,
                    skip_block_enrichments: false,
                    unit_from_context,
                    source_file: source_file.as_deref(),
                    pack: &pack,
                    save_context,
                },
            )?;
            let doc_id = crate::request_doc_id_or_derive(file);
            return serde_json::to_value(
                &TypedAgentEnvelope::with_doc_id(
                    &val,
                    doc_id.as_deref(),
                    Chain2 {
                        a: &native,
                        b: &envelope,
                    },
                )
                .with_context_verified(unit_from_context),
            )
            .map_err(|e| {
                CadError::runtime(format!("Failed serializing multi-layout instances: {e}"))
            });
        }

        let mut layouts_data = Vec::with_capacity(layout_names.len());
        let mut agg = command_dispatch::MultiLayoutMeasureAggregator::new(loops);
        for lay in &layout_names {
            let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?;
            if loops {
                let bb_arr = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let mut res = crate::scene_ir::extract_closed_loops_rs_with_all_opts(
                    file,
                    lay,
                    !no_rotate,
                    &layers,
                    bb_arr,
                    min_area,
                    include_vertices,
                    limit,
                    eff_unit,
                    eff_scale,
                    include_nonplot_layers,
                    gap_tol,
                    include_occluded,
                )?;
                command_dispatch::apply_measure_context_verified_to_loops(
                    &mut res,
                    unit_from_context,
                );
                agg.push_layout(lay, res.total_net_area, None);
                layouts_data.push(
                    serde_json::to_value(&TypedAgentEnvelope::hints_only(&res, EmptyExtra))
                        .map_err(|e| {
                            CadError::runtime(format!("Failed serializing layout loops: {e}"))
                        })?,
                );
            } else {
                let mut res = crate::stats_impl_with_all_opts(
                    file,
                    lay,
                    !no_rotate,
                    layer_csv.as_deref(),
                    bbox,
                    eff_unit,
                    eff_scale,
                    include_nonplot_layers,
                    gap_tol,
                    include_occluded,
                )?;
                command_dispatch::apply_measure_context_verified_to_stats(
                    &mut res,
                    unit_from_context,
                );
                agg.push_layout(lay, res.total_net_area, Some(res.total_linear_length));
                layouts_data.push(
                    serde_json::to_value(&TypedAgentEnvelope::hints_only(&res, EmptyExtra))
                        .map_err(|e| {
                            CadError::runtime(format!("Failed serializing layout stats: {e}"))
                        })?,
                );
            }
        }
        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
            &MeasureFinalizeOpts {
                file,
                active_layout: Some("all"),
                unit_name: None,
                region_bbox: None,
                skip_block_enrichments: false,
                unit_from_context,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context,
            },
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        let body = agg
            .into_body(layouts_data)
            .with_measure_finalize(unit_from_context, Some(native));
        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
        return serde_json::to_value(&env).map_err(|e| {
            CadError::runtime(format!("Failed serializing multi-layout measure: {e}"))
        });
    }

    let (norm_layout, layout_selection_reason) =
        command_dispatch::resolve_measure_norm_layout(file, layout)?;
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?;
    let bb_arr = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    if loops {
        let mut res = command_dispatch::execute_loops(&LoopsRequest {
            file,
            layout,
            auto_rotate: !no_rotate,
            layers: &layers,
            bbox: bb_arr,
            min_area,
            include_vertices,
            limit,
            unit: eff_unit,
            scale: eff_scale,
            include_nonplot_layers,
            gap_tol,
            include_occluded,
        })?;
        command_dispatch::apply_measure_context_verified_to_loops(&mut res, unit_from_context);
        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
            &MeasureFinalizeOpts {
                file,
                active_layout: Some(&res.active_layout),
                unit_name: Some(&res.units.name),
                region_bbox: bb_arr,
                skip_block_enrichments: false,
                unit_from_context,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context,
            },
        )?;
        let faces = build_measure_faces_extra(
            args,
            file,
            &res.active_layout,
            &layers,
            line_faces,
            mixed_faces,
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        return serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
            &res,
            doc_id.as_deref(),
            Chain3 {
                a: &native,
                b: &envelope,
                c: &faces,
            },
        ))
        .map_err(|e| CadError::runtime(format!("Failed serializing loops result: {e}")));
    }

    if instances {
        let page = QueryPage::load(
            file,
            &norm_layout,
            !no_rotate,
            bb_arr,
            &layers,
            &[],
            block_filter,
            None,
            true,
            offset,
            limit,
        )?;
        let res = page.instances()?;
        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
            &MeasureFinalizeOpts {
                file,
                active_layout: Some(&res.active_layout),
                unit_name: Some(&res.units.name),
                region_bbox: bb_arr,
                skip_block_enrichments: false,
                unit_from_context,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context,
            },
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        let body = BlockInstancesPageBody::from_instances_result(&res, None, None)
            .with_measure_meta(
                layout_selection_reason.as_deref(),
                unit_from_context,
                Some(&native),
            );
        let env = ResponseEnvelope::with_snapshot(
            doc_id,
            res.snapshot_version.clone(),
            body,
            envelope,
        );
        return serde_json::to_value(&env).map_err(|e| {
            CadError::runtime(format!("Failed serializing measure instances result: {e}"))
        });
    }

    let mut res = command_dispatch::execute_stats(&StatsRequest {
        file,
        layout,
        auto_rotate: !no_rotate,
        layer_csv: layer_csv.as_deref(),
        bbox,
        unit: eff_unit,
        scale: eff_scale,
        csv_dir,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    })?;
    command_dispatch::apply_measure_context_verified_to_stats(&mut res, unit_from_context);
    let (native, envelope) = command_dispatch::finalize_measure_enrichments(
        &MeasureFinalizeOpts {
            file,
            active_layout: Some(&res.active_layout),
            unit_name: Some(&res.units.name),
            region_bbox: bb_arr,
            skip_block_enrichments: false,
            unit_from_context,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context,
        },
    )?;
    let faces = build_measure_faces_extra(
        args,
        file,
        &res.active_layout,
        &layers,
        line_faces,
        mixed_faces,
    )?;
    let doc_id = crate::request_doc_id_or_derive(file);
    serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
        &res,
        doc_id.as_deref(),
        Chain3 {
            a: &native,
            b: &envelope,
            c: &faces,
        },
    ))
    .map_err(|e| CadError::runtime(format!("Failed serializing stats result: {e}")))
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

fn tool_cad_crop(
    args: &Value,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), CadError> {
    let out = req_str(args, "out")?;
    run_cad_crop_with_out(args, out, config)
}

fn run_cad_crop_with_out(
    args: &Value,
    out: &str,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), CadError> {
    let file = req_str(args, "file")?;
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
    let overwrite = opt_bool(args, "overwrite", false);
    let return_base64 = opt_bool(args, "return_base64", false);

    let out_kind = if split_frames {
        OutputTargetKind::Directory
    } else {
        OutputTargetKind::File
    };
    policy::validate_mcp_output_path(out, out_kind, &[file], config)?;

    let split_frames_pdf = if split_frames {
        match opt_str(args, "format")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("jpg") | Some("jpeg") => false,
            Some("pdf") => true,
            Some(other) => {
                return Err(CadError::invalid_format(format!(
                    "split_frames supports 'format' jpg|jpeg|pdf (got '{other}')"
                )));
            }
        }
    } else {
        false
    };

    let bbox = opt_bbox4(args, "bbox")?;
    let norm = opt_bbox4(args, "norm")?;

    let mut revclouds: Vec<(f64, f64, f64, f64, [u8; 3])> = Vec::new();
    let mut labels_out_path: Option<&str> = None;
    if !split_frames {
        if let Some(lj) = labels_json {
            if lj.starts_with('[') || lj.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<Value>(lj) {
                    revclouds = parse_revcloud_boxes_from_json(&parsed);
                }
            } else {
                let p = Path::new(lj);
                let mut is_explicit_revcloud_input = false;
                if p.is_file() {
                    if let Ok(raw) = fs::read_to_string(p) {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                            revclouds = parse_revcloud_boxes_from_json(&parsed);
                            if !revclouds.is_empty() {
                                is_explicit_revcloud_input = true;
                            }
                        }
                    }
                }
                if !is_explicit_revcloud_input {
                    policy::validate_mcp_output_path(lj, OutputTargetKind::File, &[file], config)?;
                    let trimmed_lj = lj.trim();
                    let resolved_lj = if Path::new(trimmed_lj).is_absolute() {
                        std::path::PathBuf::from(trimmed_lj)
                    } else {
                        config.startup_cwd.join(trimmed_lj)
                    };
                    let allow_idempotent =
                        crate::svg_labels::is_existing_labels_json_export(&resolved_lj);
                    policy::check_labels_json_overwrite(
                        lj,
                        overwrite || allow_idempotent,
                        &config.startup_cwd,
                    )?;
                    labels_out_path = Some(lj);
                }
            }
        }
    }

    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    let renderer = match opt_str(args, "renderer") {
        Some(raw) => raw
            .parse::<crate::render::RenderBackend>()
            .map_err(CadError::invalid_args)?,
        None => crate::render::RenderBackend::TinySkia,
    };

    match command_dispatch::execute_raster_render(&RasterRenderRequest {
        file,
        out,
        layout,
        auto_rotate: !no_rotate,
        theme,
        bbox,
        norm,
        max_px,
        max_kb,
        ctb,
        grid,
        font,
        split_frames,
        split_frames_pdf,
        shx_dir,
        labels_json: labels_out_path,
        allow_labels_overwrite: overwrite,
        revclouds: &revclouds,
        layers: layers_opt,
        renderer,
    })? {
        RasterRenderOutput::SplitFrames(res) => {
            let val = serde_json::to_value(&res)
                .map_err(|e| format!("Failed serializing split-frames result: {e}"))?;
            Ok((val, None))
        }
        RasterRenderOutput::Image(outcome, labels) => {
            let val = serde_json::to_value(&TypedAgentEnvelope::append_only(
                &outcome,
                RenderLabelsExtra::from_outcome(labels.as_ref(), true),
            ))
            .map_err(|e| format!("Failed serializing render result: {e}"))?;

            let img_bytes = if return_base64 {
                let bytes = fs::read(&outcome.out_path).map_err(|e| {
                    format!("Failed reading rendered image '{}': {e}", outcome.out_path)
                })?;
                Some(bytes)
            } else {
                None
            };

            Ok((val, img_bytes))
        }
    }
}

fn tool_cad_svg(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let res = command_dispatch::execute_svg_render(&SvgRenderRequest {
        file,
        out,
        layout: opt_str(args, "layout").unwrap_or("auto"),
        auto_rotate: !opt_bool(args, "no_rotate", false),
        theme: opt_str(args, "theme").unwrap_or("color"),
        bbox: opt_bbox4(args, "bbox")?,
        norm: opt_bbox4(args, "norm")?,
        max_px: opt_u32(args, "max_px", 1600).clamp(8, 4096),
        ctb: opt_str(args, "ctb"),
        font: opt_str(args, "font"),
        layers: (!layers.is_empty()).then_some(layers.as_slice()),
    })?;
    serde_json::to_value(&res)
        .map_err(|e| CadError::runtime(format!("Failed serializing SVG result: {e}")))
}

fn tool_cad_pdf(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let split_frames = opt_bool(args, "split_frames", false);
    let out_kind = if split_frames {
        OutputTargetKind::Directory
    } else {
        OutputTargetKind::File
    };
    policy::validate_mcp_output_path(out, out_kind, &[file], config)?;
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    match command_dispatch::execute_pdf_render(&PdfRenderRequest {
        file,
        out,
        layout: opt_str(args, "layout").unwrap_or("auto"),
        auto_rotate: !opt_bool(args, "no_rotate", false),
        theme: opt_str(args, "theme").unwrap_or("color"),
        bbox: opt_bbox4(args, "bbox")?,
        norm: opt_bbox4(args, "norm")?,
        full_norm_unbounded: true,
        ctb: opt_str(args, "ctb"),
        grid: opt_bool(args, "grid", false),
        font: opt_str(args, "font"),
        split_frames,
        layers: (!layers.is_empty()).then_some(layers.as_slice()),
        plot: opt_bool(args, "plot", false),
        stb_layers: opt_str(args, "stb_layers"),
    })? {
        PdfRenderOutput::SplitFrames(res) => to_wire_value(&res).map_err(|e| {
            CadError::runtime(format!("Failed serializing split-frames PDF result: {e}"))
        }),
        PdfRenderOutput::Document(res) => to_wire_value(&res)
            .map_err(|e| CadError::runtime(format!("Failed serializing PDF result: {e}"))),
    }
}

fn tool_cad_render(
    args: &Value,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), CadError> {
    let file = req_str(args, "file")?;
    let is_tiles = opt_bool(args, "tiles", false);
    let export_cad_dir = opt_str(args, "export_cad_dir");
    let eff_out = opt_str(args, "out")
        .or_else(|| if is_tiles { opt_str(args, "out_dir") } else { None })
        .or(export_cad_dir)
        .ok_or_else(|| CadError::invalid_args("missing required string argument 'out'"))?;
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let renderer = match opt_str(args, "renderer") {
        Some(raw) => raw
            .parse::<crate::render::RenderBackend>()
            .map_err(CadError::invalid_args)?,
        None => crate::render::RenderBackend::TinySkia,
    };
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let render_req = RenderRequest {
        file,
        out: eff_out,
        layout: opt_str(args, "layout").unwrap_or("auto"),
        auto_rotate: !opt_bool(args, "no_rotate", false),
        theme: opt_str(args, "theme").unwrap_or("color"),
        bbox: opt_bbox4(args, "bbox")?,
        norm: opt_bbox4(args, "norm")?,
        layers: &layers,
        max_px: opt_u32(args, "max_px", 1200).clamp(8, 4096),
        max_kb: opt_usize(args, "max_kb", 100),
        ctb: opt_str(args, "ctb"),
        grid: opt_bool(args, "grid", false),
        font: opt_str(args, "font"),
        shx_dir: opt_str(args, "shx_dir"),
        labels_json: opt_str(args, "labels_json"),
        overwrite: opt_bool(args, "overwrite", false),
        plot: opt_bool(args, "plot", false),
        stb_layers: args
            .get("stb_layers")
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_str())
            .or_else(|| args.get("stb_layers").filter(|v| !v.is_null()).map(|_| "")),
        source: args
            .get("source")
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_str())
            .or_else(|| args.get("source").filter(|v| !v.is_null()).map(|_| "")),
        preview: opt_bool(args, "preview", false),
        chord_tol: args.get("chord_tol").and_then(|v| v.as_f64()),
        close_gaps: args.get("close_gaps").and_then(|v| v.as_f64()),
        split_frames: opt_bool(args, "split_frames", false),
        export_cad_dir,
        cad_format: opt_str(args, "cad_format").unwrap_or("dwg"),
        tiles: is_tiles,
        min_zoom: opt_u32(args, "min_zoom", 0),
        max_zoom: opt_u32(args, "max_zoom", 4),
        tile_size: opt_u32(args, "tile_size", 256),
        format: opt_str(args, "format"),
        epsg: args
            .get("epsg")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok()),
        renderer,
        ctx: ContextOpts {
            context: context_arg.as_deref(),
            save_context: opt_bool(args, "save_context", false),
        },
    };
    let route = render_req.validate_and_route()?;
    crate::with_request_layout_snapshot(file, render_req.layout, || -> Result<(Value, Option<Vec<u8>>), CadError> {
        if route == RenderRoute::Source {
            let out = req_str(args, "out")?;
            policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
            let result = source_action(
                args,
                crate::scene_ir::source::Action::Render {
                    out,
                    max_px: opt_u32(args, "max_px", 1200),
                    render: crate::render::render_source_entity_highlight,
                },
            )?;
            let doc_id = crate::request_doc_id_or_derive(file);
            let val = serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
                &result,
                doc_id.as_deref(),
                EmptyExtra,
            ))
            .map_err(|e| CadError::runtime(format!("Failed serializing render source: {e}")))?;
            return Ok((val, None));
        }
        let (source_file, pack) =
            rule_pack_ctx::resolve_rule_pack_readonly(Path::new(file), render_req.ctx.context)?;

        let (val, img_bytes) = match route {
            RenderRoute::Source => unreachable!(),
            RenderRoute::Preview => {
                let out = req_str(args, "out")?;
                policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
                let res = crate::rich_ir::explode_bridge::extract_dwg_preview_file(file, out)?;
                (
                    serde_json::to_value(&res).map_err(|e| format!("SerializeError: {e}"))?,
                    None,
                )
            }
            RenderRoute::Tiles => (run_tile_tool_with_out(args, render_req.out, config)?, None),
            RenderRoute::ExportCad => {
                let export_cad_dir = render_req.export_cad_dir.expect("route ExportCad");
                let out = opt_str(args, "out");
                let out_is_pdf = out
                    .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
                    .map(|e| e.eq_ignore_ascii_case("pdf"))
                    .unwrap_or(false);
                let exp_dir = opt_str(args, "export_dir")
                    .or_else(|| if render_req.split_frames && !out_is_pdf { out } else { None });
                let exp_pdf = opt_str(args, "export_pdf")
                    .or_else(|| if out_is_pdf { out } else { None });
                policy::validate_mcp_output_path(
                    export_cad_dir,
                    OutputTargetKind::Directory,
                    &[file],
                    config,
                )?;
                if let Some(d) = exp_dir {
                    policy::validate_mcp_output_path(
                        d,
                        OutputTargetKind::Directory,
                        &[file],
                        config,
                    )?;
                }
                if let Some(p) = exp_pdf {
                    policy::validate_mcp_output_path(p, OutputTargetKind::File, &[file], config)?;
                }
                let res = export_frames_unified_with_cad_rs(
                    file,
                    render_req.layout,
                    render_req.auto_rotate,
                    exp_dir,
                    exp_pdf,
                    Some(export_cad_dir),
                    render_req.cad_format,
                    render_req.theme,
                    render_req.max_px,
                    render_req.max_kb,
                    render_req.ctb,
                    render_req.font,
                    render_req.grid,
                )?;
                (
                    serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing split-frames CAD: {e}"))?,
                    None,
                )
            }
            RenderRoute::SplitFrames { .. } => tool_cad_crop(args, config)?,
            RenderRoute::Glb => {
                let out = req_str(args, "out")?;
                policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
                let res = crate::rich_ir::explode_bridge::export_document_glb_file(
                    file,
                    out,
                    render_req.chord_tol,
                    render_req.close_gaps,
                )?;
                (
                    serde_json::to_value(&res).map_err(|e| format!("SerializeError: {e}"))?,
                    None,
                )
            }
            RenderRoute::Pdf => (tool_cad_pdf(args, config)?, None),
            RenderRoute::Svg => (tool_cad_svg(args, config)?, None),
            RenderRoute::Raster => {
                let out = req_str(args, "out")?;
                match render_req.format {
                    Some(format) => {
                        policy::validate_mcp_output_path(
                            out,
                            OutputTargetKind::File,
                            &[file],
                            config,
                        )?;
                        let resolved = resolve_raster_out_path(out, Some(format))?;
                        run_cad_crop_with_out(args, &resolved, config)?
                    }
                    None => run_cad_crop_with_out(args, out, config)?,
                }
            }
        };

        let envelope = command_dispatch::finalize_render_envelope(
            file,
            render_req.layout,
            source_file.as_deref(),
            &pack,
            render_req.ctx.save_context,
        )?;
        let doc_id = crate::request_doc_id_or_derive(file);
        let out_val = TypedAgentEnvelope::with_doc_id(&val, doc_id.as_deref(), &envelope)
            .to_wire_value()
            .map_err(|e| CadError::runtime(format!("Failed serializing render envelope: {e}")))?;
        Ok((out_val, img_bytes))
    })
}

fn tool_cad_frames(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let export_dir = opt_str(args, "export_dir");
    let export_pdf = opt_str(args, "export_pdf");
    let export_cad_dir = opt_str(args, "export_cad_dir");
    let cad_format = opt_str(args, "cad_format").unwrap_or("dwg");
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 980);
    let max_kb = opt_usize(args, "max_kb", 98);

    if let Some(d) = export_dir {
        policy::validate_mcp_output_path(d, OutputTargetKind::Directory, &[file], config)?;
    }
    if let Some(p) = export_pdf {
        policy::validate_mcp_output_path(p, OutputTargetKind::File, &[file], config)?;
    }
    if let Some(d) = export_cad_dir {
        policy::validate_mcp_output_path(d, OutputTargetKind::Directory, &[file], config)?;
    }

    if export_dir.is_none() && export_pdf.is_none() && export_cad_dir.is_none() {
        let res = detect_frames_rs(file, layout, !no_rotate)?;
        serde_json::to_value(&res)
            .map_err(|e| CadError::runtime(format!("Failed serializing frames result: {e}")))
    } else {
        let res = export_frames_unified_with_cad_rs(
            file,
            layout,
            !no_rotate,
            export_dir,
            export_pdf,
            export_cad_dir,
            cad_format,
            theme,
            max_px,
            max_kb,
            None,
            None,
            false,
        )?;
        serde_json::to_value(&res)
            .map_err(|e| CadError::runtime(format!("Failed serializing frames export: {e}")))
    }
}

fn tool_cad_batch(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let input_dir = req_str(args, "input_dir")?;
    let out_dir = req_str(args, "out_dir")?;
    policy::validate_mcp_output_path(out_dir, OutputTargetKind::Directory, &[input_dir], config)?;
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

    let t0 = std::time::Instant::now();
    let mut batch_res = batch_catalog_rs(input_dir, out_dir, recursive, layout, !no_rotate, max_files)?;
    batch_res.elapsed_ms = Some(t0.elapsed().as_millis() as u64);
    if let Some(q) = query {
        let search_res = search_catalog_rs(out_dir, q, is_regex, limit)?;
        Ok(json!({
            "ok": true,
            "batch": batch_res,
            "search": search_res
        }))
    } else {
        serde_json::to_value(&batch_res)
            .map_err(|e| CadError::runtime(format!("Failed serializing batch catalog result: {e}")))
    }
}

fn tool_cad_audit(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    command_dispatch::validate_audit_line_faces(file, layout, opt_bool(args, "line_faces", false))?;
    let no_rotate = opt_bool(args, "no_rotate", false);
    let raw_domain = opt_str(args, "domain").unwrap_or("core");
    crate::error_classify::validate_domain_typed(raw_domain)?;
    let with_axes = opt_bool(args, "with_axes", false);
    let max_anomalies = opt_usize(args, "max_anomalies", DEFAULT_AUDIT_MAX_ANOMALIES);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());
    let standards = opt_str(args, "standards");
    let layer_state = opt_str(args, "layer_state");
    let lisp_expr = opt_str(args, "lisp");
    let accore_plugin = opt_str(args, "accore_plugin");
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        rule_pack_ctx::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;

    if Path::new(file).is_dir() || project_audit::is_dst_path(Path::new(file)) {
        project_audit::validate_project_audit_region(
            args.get("bbox").is_some_and(|v| !v.is_null()),
            args.get("norm").is_some_and(|v| !v.is_null()),
        )?;
        let opts = crate::project_audit::ProjectAuditOptions {
            recursive: opt_bool(args, "recursive", true),
            max_files: args.get("max_files").and_then(|v| v.as_u64()).map(|n| n as usize),
        };
        let val = project_audit::audit_project_graph_path(Path::new(file), &opts)?;
        let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
            target_path: Path::new(file),
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context,
            fields_filter: None,
        })?;
        return serde_json::to_value(&TypedAgentEnvelope::with_doc_id(&val, None, &envelope))
            .map_err(|e| {
                CadError::runtime(format!("Failed serializing project audit result: {e}"))
            });
    }

    let audit_layout = opt_str(args, "layout").unwrap_or("auto");
    crate::with_request_layout_snapshot(file, audit_layout, || -> Result<Value, CadError> {
        let domain = rule_pack_ctx::resolve_audit_domain(raw_domain, &pack);
        let mut layers = opt_string_list(args, "layers");
        if layers.is_empty() {
            layers = opt_string_list(args, "layer");
        }
        let native_opts = AuditNativeOpts {
            dwg_path: Some(Path::new(file)),
            standards_path: standards,
            layer_state_path: layer_state,
            lisp_expr,
            accore_plugin_path: accore_plugin,
        };
        let env_opts = EnvelopeFinalizeOpts {
            target_path: Path::new(file),
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context,
            fields_filter: None,
        };

        if layout.eq_ignore_ascii_case("all") {
            let layout_names = list_target_layouts_for_all_file(file)?;
            let mut layouts_data = Vec::with_capacity(layout_names.len());
            let mut total_dims = 0usize;
            let mut total_anomalies = 0usize;
            let mut total_anchor_anomalies = 0usize;
            let mut total_chain_anomalies = 0usize;
            let mut agg_metrics = AuditComplianceMetrics::default();
            let mut primary_signals: Option<SceneSummarySignals> = None;
            for lay in &layout_names {
                let bbox_filter = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let (res, health) =
                    audit_with_health(file, lay, !no_rotate, bbox_filter, &layers, gap_tol)?;
                total_dims += res.total_dims;
                total_anomalies += res.dim_anomalies.len();
                total_anchor_anomalies += res.dim_anchor_anomalies_total;
                total_chain_anomalies += res.dim_chain_anomalies_total;
                let prepared = command_dispatch::prepare_audit_layout(
                    &res,
                    &AuditLayoutBuildOpts {
                        file,
                        layout: lay,
                        auto_rotate: !no_rotate,
                        domain,
                        bbox_filter,
                        layers: &layers,
                        max_anomalies: Some(max_anomalies),
                        pack: &pack,
                    },
                )?;
                let (item_grid, axis_summary) = command_dispatch::resolve_audit_axis_grid(
                    with_axes,
                    &prepared.domain_result,
                    file,
                    lay,
                    !no_rotate,
                    &pack,
                )?;
                let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
                    res: &res,
                    health: &health,
                    domain,
                    domain_payload: &prepared.domain_result.payload,
                    extra_degraded_reasons: &prepared.domain_result.extra_degraded_reasons,
                    max_anomalies: Some(max_anomalies),
                    item_axis_grid: item_grid.as_deref(),
                    axis_grid_summary: axis_summary,
                    native: None,
                    context: None,
                    line_faces: None,
                });
                let layout_val = serde_json::to_value(&AuditLayoutItemEnvelope { ok: true, body })
                    .map_err(|e| {
                        CadError::runtime(format!("Failed serializing layout audit result: {e}"))
                    })?;
                agg_metrics.merge_from(&prepared.metrics);
                if primary_signals.is_none() {
                    primary_signals = Some(prepared.signals);
                }
                layouts_data.push(layout_val);
            }
            let signals = primary_signals.unwrap_or_else(|| SceneSummarySignals::from_file(file));
            let (native, envelope) = command_dispatch::build_audit_enablers_and_envelope(
                file,
                &signals,
                &agg_metrics,
                &native_opts,
                &env_opts,
                true,
            )?;
            let doc_id = crate::request_doc_id_or_derive(file);
            let multi_body = MultiLayoutAuditBody {
                multi_layout: true,
                active_layout: "all",
                layout_count: layouts_data.len(),
                domain,
                total_dims,
                dim_anomalies_total: total_anomalies,
                dim_anchor_anomalies_total: total_anchor_anomalies,
                dim_chain_anomalies_total: total_chain_anomalies,
                layouts_data,
                native: Some(&native),
            };
            let env = ResponseEnvelope::with_context(
                doc_id,
                multi_body,
                envelope.unwrap_or_default(),
            );
            return serde_json::to_value(&env).map_err(|e| {
                CadError::runtime(format!("Failed serializing multi-layout audit result: {e}"))
            });
        }

        let (norm_layout, _) = command_dispatch::resolve_measure_norm_layout(file, layout)?;
        let bbox_filter = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?
            .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

        let (res, health) =
            audit_with_health(file, layout, !no_rotate, bbox_filter, &layers, gap_tol)?;
        let eff_audit_layout = res.active_layout.as_str();
        let prepared = command_dispatch::prepare_audit_layout(
            &res,
            &AuditLayoutBuildOpts {
                file,
                layout: eff_audit_layout,
                auto_rotate: !no_rotate,
                domain,
                bbox_filter,
                layers: &layers,
                max_anomalies: Some(max_anomalies),
                pack: &pack,
            },
        )?;
        let (native, envelope) = command_dispatch::build_audit_enablers_and_envelope(
            file,
            &prepared.signals,
            &prepared.metrics,
            &native_opts,
            &env_opts,
            true,
        )?;
        let (item_grid, axis_summary) = command_dispatch::resolve_audit_axis_grid(
            with_axes,
            &prepared.domain_result,
            file,
            eff_audit_layout,
            !no_rotate,
            &pack,
        )?;
        let line_faces_val = if opt_bool(args, "line_faces", false) {
            let scene = crate::scene_ir::load_or_build_scene_with_rotate(
                file,
                eff_audit_layout,
                !no_rotate,
            )?;
            Some(crate::scene_ir::line_faces::report(
                &scene,
                &layers,
                bbox_filter,
                &Default::default(),
            )?)
        } else {
            None
        };
        let doc_id = crate::request_doc_id_or_derive(file);
        let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
            res: &res,
            health: &health,
            domain,
            domain_payload: &prepared.domain_result.payload,
            extra_degraded_reasons: &prepared.domain_result.extra_degraded_reasons,
            max_anomalies: Some(max_anomalies),
            item_axis_grid: item_grid.as_deref(),
            axis_grid_summary: axis_summary,
            native: Some(&native),
            context: envelope.as_ref(),
            line_faces: line_faces_val,
        });
        let env = ResponseEnvelope::new(doc_id, body);
        serde_json::to_value(&env)
            .map_err(|e| CadError::runtime(format!("Failed serializing audit result: {e}")))
    })
}

fn tool_cad_axes(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let locate = if let Some(pt) = args.get("locate").filter(|v| !v.is_null()) {
        if let Some(s) = pt.as_str() {
            Some(crate::command_dispatch::parse_xy_str(s)?)
        } else if let Some(arr) = pt.as_array() {
            if arr.len() == 2 {
                match (arr[0].as_f64(), arr[1].as_f64()) {
                    (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x, y)),
                    _ => return Err(CadError::invalid_point("expected finite [x, y] numbers")),
                }
            } else {
                return Err(CadError::invalid_point("expected [x, y] array of length 2"));
            }
        } else {
            return Err(CadError::invalid_point("expected 'x,y' string or [x, y] array"));
        }
    } else {
        None
    };
    let (_, _, val) = crate::command_dispatch::execute_axes(crate::command_dispatch::AxesRequest {
        file,
        layout,
        auto_rotate: !no_rotate,
        locate,
        ctx: crate::command_dispatch::ContextOpts {
            context: context_arg.as_deref(),
            save_context,
        },
    })?;
    Ok(val)
}

fn tool_cad_cross_check(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let (_, val) = crate::command_dispatch::execute_cross_check(
        crate::command_dispatch::CrossCheckRequest {
            file,
            layout,
            auto_rotate: !no_rotate,
            ctx: crate::command_dispatch::ContextOpts {
                context: context_arg.as_deref(),
                save_context,
            },
        },
    )?;
    Ok(val)
}

fn tool_cad_overlay_check(args: &Value) -> Result<Value, CadError> {
    let files = opt_path_list(args, "files")?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let base_layers = opt_string_list(args, "base_layers");
    let other_layers = opt_string_list(args, "other_layers");
    let clash_tol = opt_f64(args, "clash_tol", 0.0);
    let limit = opt_usize(args, "limit", 200);
    let (_, val) = crate::command_dispatch::execute_overlay_check(
        crate::command_dispatch::OverlayCheckRequest {
            files: &files,
            layout,
            auto_rotate: !no_rotate,
            base_layers: &base_layers,
            other_layers: &other_layers,
            clash_tol,
            limit,
            ctx: crate::command_dispatch::ContextOpts {
                context: context_arg.as_deref(),
                save_context,
            },
        },
    )?;
    Ok(val)
}

fn tool_cad_pmi(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let (_, val) = crate::command_dispatch::execute_pmi(crate::command_dispatch::PmiRequest {
        file,
        layout,
        auto_rotate: !no_rotate,
        ctx: crate::command_dispatch::ContextOpts {
            context: context_arg.as_deref(),
            save_context,
        },
    })?;
    Ok(val)
}

fn tool_cad_diff(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let file_a = req_str(args, "file_a")?;
    let file_b = req_str(args, "file_b")?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let tol = args.get("tol").and_then(|v| v.as_f64());
    let auto_align = opt_bool(args, "auto_align", false);
    let with_axes = opt_bool(args, "with_axes", false);
    let out = opt_str(args, "out");
    let jpg = opt_str(args, "jpg");
    let pdf = opt_str(args, "pdf");
    for p in [out, jpg, pdf].into_iter().flatten() {
        policy::validate_mcp_output_path(p, OutputTargetKind::File, &[file_a, file_b], config)?;
    }
    let theme = opt_str(args, "theme").unwrap_or("color");
    let (_, val) = crate::command_dispatch::execute_diff(crate::command_dispatch::DiffRequest {
        file_a,
        file_b,
        layout,
        auto_rotate: !no_rotate,
        tol,
        auto_align,
        with_axes,
        out,
        pdf,
        jpg,
        theme,
        ctx: crate::command_dispatch::ContextOpts {
            context: context_arg.as_deref(),
            save_context,
        },
    })?;
    Ok(val)
}

fn run_tile_tool_with_out(
    args: &Value,
    out_dir: &str,
    config: &McpServerConfig,
) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    policy::validate_mcp_output_path(out_dir, OutputTargetKind::Directory, &[file], config)?;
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
    let mut gcps: Vec<GcpPoint> = Vec::new();
    if let Some(gcp_val) = args.get("gcp").or_else(|| args.get("gcps")) {
        if let Some(arr) = gcp_val.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    gcps.push(parse_gcp_arg(s)?);
                } else if let Some(nums) = item.as_array() {
                    if nums.len() == 4 {
                        let vals: Option<Vec<f64>> = nums.iter().map(|n| n.as_f64()).collect();
                        let v = vals.ok_or_else(|| "InvalidGCP: expected 4 numbers".to_string())?;
                        gcps.push(parse_gcp_arg(&format!("{},{},{},{}", v[0], v[1], v[2], v[3]))?);
                    }
                }
            }
        }
    }
    let ctb = opt_str(args, "ctb");
    let font = opt_str(args, "font");
    let shx_dir = opt_str(args, "shx_dir");
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    let res = command_dispatch::execute_tile_render(&TileRenderRequest {
        file,
        out: out_dir,
        layout,
        auto_rotate: !no_rotate,
        theme,
        min_zoom,
        max_zoom,
        tile_size,
        format,
        epsg,
        gcps: &gcps,
        ctb,
        font,
        shx_dir,
        layers: layers_opt,
    })?;
    serde_json::to_value(&res)
        .map_err(|e| CadError::runtime(format!("Failed serializing tile result: {e}")))
}

fn tool_cad_tile(args: &Value, config: &McpServerConfig) -> Result<Value, CadError> {
    let out_dir = opt_str(args, "out_dir")
        .or_else(|| opt_str(args, "out"))
        .ok_or_else(|| CadError::invalid_args("missing required string argument 'out_dir'"))?;
    run_tile_tool_with_out(args, out_dir, config)
}

fn tool_cad_health(args: &Value) -> Result<Value, CadError> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let (_, val) = crate::command_dispatch::execute_health(crate::command_dispatch::HealthRequest {
        file,
        layout,
        auto_rotate: !no_rotate,
    })?;
    Ok(val)
}

fn parse_annotations_value(val: &Value) -> Result<Vec<ReviewAnnotation>, CadError> {
    let arr_val = if val.is_array() {
        val.clone()
    } else if let Some(n) = val.get("notes").filter(|v| v.is_array()) {
        n.clone()
    } else if let Some(a) = val.get("annotations").filter(|v| v.is_array()) {
        a.clone()
    } else {
        return Err(CadError::invalid_args(
            "expected JSON array or object with 'notes' array",
        ));
    };
    serde_json::from_value::<Vec<ReviewAnnotation>>(arr_val)
        .map_err(|e| CadError::invalid_args(format!("invalid review annotation schema: {e}")))
}

fn tool_cad_annotate(args: &Value, config: &McpServerConfig) -> Result<Value, output::ToolFailure> {
    let published = std::cell::Cell::new(false);
    annotate_inner(args, config, &published)
        .map_err(|err| output::ToolFailure::from_cad_error(err, Some(published.get())))
}

/// `published` turns true once the reviewed drawing is published, so that a later
/// failure (such as saving the context) reports the call as executed. Create and edit
/// publish only on success, so their failures leave it false.
fn annotate_inner(
    args: &Value,
    config: &McpServerConfig,
    published: &std::cell::Cell<bool>,
) -> Result<Value, CadError> {
    let out = req_str(args, "out")?;
    let non_null_count = args
        .as_object()
        .map(|obj| obj.iter().filter(|(_, v)| !v.is_null()).count());
    if let Some(spec) = args.get("create").filter(|v| !v.is_null()) {
        if non_null_count != Some(2) {
            return Err(CadError::invalid_args(
                "create accepts only create and out, without a source file or review options",
            ));
        }
        policy::validate_mcp_output_path(out, OutputTargetKind::File, &[], config)?;
        return crate::drawing::create(spec, out).map_err(CadError::from);
    }
    let file = req_str(args, "file")?;
    if let Some(spec) = args.get("edit").filter(|v| !v.is_null()) {
        if non_null_count != Some(3) {
            return Err(CadError::invalid_args(
                "edit accepts only file, edit and out",
            ));
        }
        policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
        return crate::drawing::edit(file, spec, out).map_err(CadError::from);
    }
    policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
    let context_arg = rule_pack_ctx::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let include_audit = opt_bool(args, "include_audit", false);
    let allow_lossy_dwg =
        opt_bool(args, "allow_lossy_dwg", false) || opt_bool(args, "allow_lossy", false);
    let strict_lossless = opt_bool(args, "strict_lossless", false);
    let overlay = opt_bool(args, "overlay", false) || opt_bool(args, "xref_overlay", false);
    let layer = opt_str(args, "layer");

    let mut all_notes: Vec<ReviewAnnotation> = Vec::new();
    if let Some(notes_val) = args.get("notes").filter(|v| !v.is_null()) {
        all_notes.extend(parse_annotations_value(notes_val)?);
    }
    if let Some(nj) = opt_str(args, "notes_json") {
        let parsed: Value = if nj.starts_with('[') || nj.starts_with('{') {
            serde_json::from_str(nj)
                .map_err(|e| CadError::invalid_args(format!("invalid notes_json: {e}")))?
        } else {
            if !Path::new(nj).exists() {
                return Err(CadError::file_not_found(format!(
                    "notes_json file does not exist: {nj}"
                )));
            }
            let raw = fs::read_to_string(nj)
                .map_err(|e| CadError::runtime(format!("Failed reading notes_json '{nj}': {e}")))?;
            serde_json::from_str(&raw)
                .map_err(|e| CadError::invalid_args(format!("invalid notes_json '{nj}': {e}")))?
        };
        all_notes.extend(parse_annotations_value(&parsed)?);
    }

    let (result, done) = crate::command_dispatch::execute_annotate_with_status(
        crate::command_dispatch::AnnotateRequest {
            file,
            out,
            notes: &all_notes,
            include_audit,
            layer,
            layout,
            auto_rotate: !no_rotate,
            allow_lossy_dwg,
            strict_lossless,
            overlay,
            ctx: crate::command_dispatch::ContextOpts {
                context: context_arg.as_deref(),
                save_context,
            },
        },
    );
    published.set(done);
    let (_, val) = result?;
    Ok(val)
}

// ---------------------------------------------------------------------------
// MCP Tool Definitions (7 orthogonal core tools + 15 legacy full-profile tools)
// ---------------------------------------------------------------------------

pub fn mcp_tool_definitions_for_profile(profile: &str) -> Value {
    policy::enrich_mcp_tools_list(cad_plugin_api::generate_mcp_tools_list(
        cad_plugin_api::McpProfile::parse(profile),
    ))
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

        // Newer MCP clients (WorkBuddy / Cursor / Claude Code 2025-03-26 / 2025-06-18) negotiate cleanly
        let init_2025 = r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        let resp_2025: Value = serde_json::from_str(&handle_mcp_message(init_2025).unwrap()).unwrap();
        assert_eq!(resp_2025["result"]["protocolVersion"], "2025-06-18");

        // Unsupported/missing version falls back to default 2024-11-05
        let init_old = r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#;
        let resp_old: Value = serde_json::from_str(&handle_mcp_message(init_old).unwrap()).unwrap();
        assert_eq!(resp_old["result"]["protocolVersion"], "2024-11-05");

        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","id":99,"method":"notifications/cancelled"}"#).is_none());
    }

    #[test]
    fn test_mcp_ping_and_unknown_method() {
        let ping_raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#).unwrap();
        let ping_v: Value = serde_json::from_str(&ping_raw).unwrap();
        assert_eq!(ping_v["id"], "p1");
        assert_eq!(ping_v["result"], json!({}));

        let unk_raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":2,"method":"completion/complete"}"#).unwrap();
        let unk_v: Value = serde_json::from_str(&unk_raw).unwrap();
        assert_eq!(unk_v["id"], 2);
        assert_eq!(unk_v["error"]["code"], -32601);
    }

    #[test]
    fn test_mcp_resources_without_session() {
        let answer = |req: Value| -> Value {
            serde_json::from_str(&handle_mcp_message(&req.to_string()).unwrap()).unwrap()
        };
        let init = answer(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}));
        assert_eq!(
            init.pointer("/result/capabilities"),
            Some(&json!({"tools": {}, "resources": {}, "prompts": {}}))
        );
        let list = answer(json!({"jsonrpc":"2.0","id":2,"method":"resources/list"}));
        assert_eq!(list.get("result"), Some(&json!({"resources": []})));
        let templates = answer(json!({"jsonrpc":"2.0","id":3,"method":"resources/templates/list"}));
        assert_eq!(templates.get("result"), Some(&resources::templates_list()));

        // The tool runs inline here; a missing drawing is -32002 like an unknown URI.
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let tmp_path = tmp.path().to_str().unwrap();
        let missing = format!("maiyulao-cad://measure/{tmp_path}/missing.dwg");
        // Compared as text with the temporary directory masked.
        let masked = |v: &Value| v.to_string().replace(tmp_path, "<tmp>");
        for (id, uri) in [(4, json!(missing)), (5, json!("maiyulao-cad://render//tmp/a.dwg"))] {
            let read = answer(json!({"jsonrpc":"2.0","id":id,"method":"resources/read","params":{"uri":uri}}));
            let expected = json!({"jsonrpc":"2.0","id":id,"error":{
                "code":-32002,"message":"Resource not found","data":{"uri":uri}
            }});
            assert_eq!(masked(&read), masked(&expected));
        }
        // A URI that is not a string is invalid params, not an unknown resource.
        let read = answer(json!({"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":7}}));
        let expected = json!({"jsonrpc":"2.0","id":6,"error":{
            "code":-32602,"message":"Invalid params: resource 'uri' must be a string"
        }});
        assert_eq!(read, expected);
    }

    #[test]
    fn resource_uri_rejects_missing_and_non_string() {
        let missing = Err("Invalid params: missing resource 'uri'");
        for params in [None, Some(json!({})), Some(json!({"uri": null})), Some(json!(5))] {
            assert_eq!(resource_uri(params.as_ref()), missing, "{params:?}");
        }
        let not_string = Err("Invalid params: resource 'uri' must be a string");
        assert_eq!(resource_uri(Some(&json!({"uri": 5}))), not_string);
        assert_eq!(resource_uri(Some(&json!({"uri": "x"}))), Ok("x"));
    }

    #[test]
    fn resources_read_suggestion_follows_session_protocol() {
        use std::fmt::Write as _;
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        // An R12 DXF of 300 distinct TEXT entities: the first page of 200 rows is far over an
        // 8 KiB frame cap.
        let mut dxf = String::from(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
             0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n",
        );
        for i in 0..300u32 {
            let (x, y) = (f64::from(i % 20) * 10.0, f64::from(i / 20) * 10.0);
            write!(dxf, "0\nTEXT\n8\n0\n10\n{x:.1}\n20\n{y:.1}\n30\n0.0\n40\n2.5\n1\nNOTE{i:03}\n").unwrap();
        }
        dxf.push_str("0\nENDSEC\n0\nEOF\n");
        let path = tmp.path().join("texts.dxf");
        std::fs::write(&path, dxf).unwrap();
        // Percent-encode everything but unreserved characters and '/'.
        let encoded: String = path
            .to_str()
            .unwrap()
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let params = json!({"uri": format!("maiyulao-cad://query/texts/0/{encoded}")});
        let read = |protocol: McpProtocol| -> Value {
            let budget = Arc::new(output::Budget::with_frame_cap(64 << 20, 8192));
            let (body, _permit) =
                handle_resources_read(&json!(1), Some(&params), &budget, protocol, &McpServerConfig::default())
                    .expect("an answer");
            let frame: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(frame.pointer("/error/code"), Some(&json!(-32603)));
            let error = frame.pointer("/error/data/error").cloned().expect("data.error");
            assert_eq!(error.get("error_code"), Some(&json!("OUTPUT_TOO_LARGE")));
            error
        };
        let (plain, newer) = (read(McpProtocol::V2024_11_05), read(McpProtocol::V2025_06_18));
        let result_bytes = |error: &Value| error.get("result_bytes").cloned().expect("result_bytes");
        // The resource frame is the same in both sessions.
        assert_eq!(result_bytes(&plain), result_bytes(&newer));
        let limit = |error: &Value| {
            error
                .pointer("/degraded_hints/0/suggested_call/arguments/limit")
                .and_then(Value::as_u64)
                .expect("a suggested limit")
        };
        // A structured session counts the suggested tools/call's two copies of the result.
        if McpProtocol::V2025_06_18.structured() {
            assert!(limit(&newer) < limit(&plain), "{} vs {}", limit(&newer), limit(&plain));
        } else {
            assert_eq!(limit(&newer), limit(&plain));
        }
    }

    #[test]
    fn test_mcp_tools_list_defaults_to_compiler_and_core_profile_exposes_seven_tools() {
        let raw_default =
            handle_mcp_message(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
        let val_default: Value = serde_json::from_str(&raw_default).unwrap();
        let default_tools = val_default["result"]["tools"]
            .as_array()
            .expect("default tools array");
        assert_eq!(default_tools.len(), 1);
        assert_eq!(default_tools[0]["name"], "cad_eval");
        assert!(default_tools[0]["description"]
            .as_str()
            .map(|s| !s.is_empty())
            .unwrap_or(false));
        assert_eq!(default_tools[0]["inputSchema"]["type"], "object");
        assert!(default_tools[0]["inputSchema"]["properties"]["code"].is_object());
        assert_eq!(default_tools[0]["inputSchema"]["required"], json!(["code"]));

        let raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            "core",
        )
        .unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let tools = val["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 7);

        let expected = [
            "cad_inspect",
            "cad_query",
            "cad_measure",
            "cad_render",
            "cad_audit",
            "cad_diff",
            "cad_annotate",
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
            80
        );
        assert_eq!(
            tools[3]["inputSchema"]["properties"]["max_kb"]["default"],
            100
        );
    }

    #[test]
    fn test_mcp_tools_list_has_fifteen_valid_tools_and_unified_defaults() {
        let raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            "full",
        )
        .unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let tools = val["result"]["tools"].as_array().expect("tools array");
        // Full profile is a strict superset of the 7 core tools + all legacy tools (17 unique tools).
        assert_eq!(tools.len(), 17);

        let names: HashSet<&str> = tools
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for required in [
            "cad_inspect",
            "cad_query",
            "cad_measure",
            "cad_render",
            "cad_audit",
            "cad_diff",
            "cad_annotate",
            "cad_search",
            "cad_stats",
            "cad_loops",
            "cad_crop",
            "cad_svg",
            "cad_pdf",
            "cad_frames",
            "cad_health",
            "cad_tile",
            "cad_batch",
        ] {
            assert!(names.contains(required), "full profile missing tool {required}");
        }
        for tool in tools {
            assert!(tool["description"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
            assert!(tool["inputSchema"]["required"].is_array());
        }
        let find_tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(
            find_tool("cad_inspect")["inputSchema"]["properties"]["max_texts"]["default"],
            80
        );
        assert_eq!(
            find_tool("cad_crop")["inputSchema"]["properties"]["max_kb"]["default"],
            100
        );
        assert_eq!(
            find_tool("cad_batch")["inputSchema"]["properties"]["recursive"]["default"],
            true
        );
    }

    #[test]
    fn mcp_protocol_negotiation_table() {
        for (requested, expected) in [
            (Some("2024-11-05"), McpProtocol::V2024_11_05),
            (Some("2025-06-18"), McpProtocol::V2025_06_18),
            (Some("2025-11-25"), McpProtocol::V2025_11_25),
            (Some("2026-99-99"), McpProtocol::V2024_11_05),
            (Some(" 2025-06-18"), McpProtocol::V2024_11_05),
            (Some(""), McpProtocol::V2024_11_05),
            (None, McpProtocol::V2024_11_05),
            // An unknown date gets the newest revision not later than it.
            (Some("2026-06-30"), McpProtocol::V2025_11_25),
            (Some("2025-12-31"), McpProtocol::V2025_11_25),
            (Some("2025-07-01"), McpProtocol::V2025_06_18),
            (Some("2025-03-26"), McpProtocol::V2024_11_05),
            (Some("1999-01-01"), McpProtocol::V2024_11_05),
            // Not a YYYY-MM-DD date: malformed, so the default.
            (Some("2025-13-01"), McpProtocol::V2024_11_05),
            (Some("2025-06-32"), McpProtocol::V2024_11_05),
            (Some("2026-6-30"), McpProtocol::V2024_11_05),
            (Some("2025-06-18T00:00:00Z"), McpProtocol::V2024_11_05),
        ] {
            assert_eq!(McpProtocol::negotiate(requested), expected, "{requested:?}");
        }
        assert_eq!(McpProtocol::default(), McpProtocol::V2024_11_05);
        assert!(McpProtocol::V2024_11_05 < McpProtocol::V2025_06_18);
        assert!(McpProtocol::V2025_06_18 < McpProtocol::V2025_11_25);
        assert_eq!(
            McpProtocol::SUPPORTED.map(McpProtocol::as_str),
            ["2024-11-05", "2025-06-18", "2025-11-25"]
        );
        // Structured output needs 2025-06-18 or later; the env switch (read, never set here)
        // can only turn it off.
        assert!(!McpProtocol::V2024_11_05.structured());
        for protocol in [McpProtocol::V2025_06_18, McpProtocol::V2025_11_25] {
            assert_eq!(
                protocol.structured(),
                structured_output_enabled(),
                "{protocol:?}"
            );
        }
    }

    #[test]
    fn stateless_tools_list_never_has_output_schema() {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        let init_resp: Value = serde_json::from_str(&handle_mcp_message(init).unwrap()).unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-06-18");

        let raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        assert!(
            !raw.contains("outputSchema"),
            "stateless tools/list carries outputSchema"
        );
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            val["result"]["tools"],
            mcp_tool_definitions_for_profile("compiler")
        );

        let raw_core = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "core",
        )
        .unwrap();
        assert!(
            !raw_core.contains("outputSchema"),
            "stateless core tools/list carries outputSchema"
        );
        let val_core: Value = serde_json::from_str(&raw_core).unwrap();
        assert_eq!(
            val_core["result"]["tools"],
            mcp_tool_definitions_for_profile("core")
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
    fn test_mcp_measure_and_query_enum_values_are_case_insensitive() {
        use acadrust::{entities::Line, CadDocument, DxfWriter, EntityType};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("enums.dxf");
        let mut doc = CadDocument::new();
        let line = Line::from_coords(0., 0., 0., 30., 40., 0.);
        doc.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&doc).write_to_file(&file).unwrap();

        let call = |name: &str, mut args: Value| -> Value {
            args["file"] = json!(file);
            let req = json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": args}
            });
            let raw = handle_mcp_message(&req.to_string()).unwrap();
            let reply: Value = serde_json::from_str(&raw).unwrap();
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        let lengths = call("cad_measure", json!({"only": " LeNgThS "}));
        assert_eq!(lengths["only"], "lengths", "{lengths}");
        assert_eq!(lengths["total_linear_length"], 50.);
        let blocks = call("cad_measure", json!({"only": "BLOCKS"}));
        assert_eq!(blocks["only"], "blocks");
        assert_eq!(blocks["total_inserts"], 0);

        let types = call("cad_query", json!({"group_by": " TyPe "}));
        assert_eq!(types["group_by"], "type", "{types}");
        assert_eq!(types["groups"], json!([{"type": "LINE", "count": 1}]));
        let layers = call("cad_query", json!({"group_by": "LaYer"}));
        assert_eq!(layers["group_by"], "layer");
        let inserts = call("cad_query", json!({"group_by": "BlOcK_NaMe"}));
        assert_eq!(inserts["group_by"], "block_name");
        assert_eq!(inserts["scope"], "instances");
        assert_eq!(inserts["total"], 0);

        for (tool, key) in [("cad_measure", "only"), ("cad_query", "group_by")] {
            assert_eq!(call(tool, json!({(key): null}))["ok"], true);
            for bad in [json!(" "), json!("UNKNOWN"), json!(false)] {
                let error = call(tool, json!({(key): bad}));
                assert_eq!(error["error_code"], "INVALID_ARGS", "{error}");
            }
        }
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

        // 7. New core tools under default "core" profile: cad_measure, cad_render, cad_audit (with embedded health), cad_query --text, and legacy cad_search
        let ms_loops_req = json!({
            "jsonrpc": "2.0", "id": 18, "method": "tools/call",
            "params": { "name": "cad_measure", "arguments": { "file": dxf_str, "loops": true, "min_area": 100.0 } }
        });
        let ms_loops_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ms_loops_req.to_string()).unwrap()).unwrap();
        assert_eq!(ms_loops_resp["result"]["isError"], false);
        let ms_loops_body: Value = serde_json::from_str(
            ms_loops_resp["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(ms_loops_body["ok"], true);
        assert!(ms_loops_body["total"].as_u64().unwrap() >= 1);
        assert!(ms_loops_body.get("line_faces").is_none());
        assert!(ms_loops_body.get("mixed_faces").is_none());
        let test_cfg = McpServerConfig::default();
        let shadow = tool_cad_measure(&json!({"file":dxf_str,"mixed_faces":true}), &test_cfg).unwrap();
        assert_eq!(shadow["mixed_faces"]["mode"], "shadow");
        assert!(tool_cad_measure(&json!({"file":dxf_str,"mixed_faces":true,"instances":true}), &test_cfg).is_err());
        let opts = json!({"file": dxf_str, "line_faces": true});
        let summary = tool_cad_measure(&opts, &test_cfg).unwrap();
        let audit = tool_cad_audit(&opts).unwrap();
        assert!(summary["line_faces"]["complete"].is_boolean());
        assert_eq!(summary["line_faces"], audit["line_faces"]);
        let detail = tool_cad_measure(&json!({
            "file": dxf_str, "loops": true, "line_faces": true,
        }), &test_cfg).unwrap();
        assert_eq!(detail["line_faces"]["total"], summary["line_faces"]["total"]);
        assert!(detail["line_faces"]["faces"].is_array());

        let ms_bom_req = json!({
            "jsonrpc": "2.0", "id": 19, "method": "tools/call",
            "params": { "name": "cad_measure", "arguments": { "file": dxf_str } }
        });
        let ms_bom_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ms_bom_req.to_string()).unwrap()).unwrap();
        assert_eq!(ms_bom_resp["result"]["isError"], false);

        let ren_jpg_path = tmp.join("render_out.jpg");
        let ren_svg_path = tmp.join("render_out.svg");
        let ren_pdf_path = tmp.join("render_out.pdf");
        for (req_id, out_p) in [(20, &ren_jpg_path), (21, &ren_svg_path), (22, &ren_pdf_path)] {
            let ren_req = json!({
                "jsonrpc": "2.0", "id": req_id, "method": "tools/call",
                "params": { "name": "cad_render", "arguments": { "file": dxf_str, "out": out_p.to_str().unwrap() } }
            });
            let ren_resp: Value =
                serde_json::from_str(&handle_mcp_message(&ren_req.to_string()).unwrap()).unwrap();
            assert_eq!(ren_resp["result"]["isError"], false);
            assert!(out_p.exists());
        }

        let au_req = json!({
            "jsonrpc": "2.0", "id": 23, "method": "tools/call",
            "params": { "name": "cad_audit", "arguments": { "file": dxf_str } }
        });
        let au_resp: Value =
            serde_json::from_str(&handle_mcp_message(&au_req.to_string()).unwrap()).unwrap();
        assert_eq!(au_resp["result"]["isError"], false);
        let au_body: Value =
            serde_json::from_str(au_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(au_body["ok"], true);
        assert!(au_body["health"]["status"].is_string());
        assert!(au_body["health"]["finding_count"].is_number());
        assert!(au_body["health"]["findings"].is_array());
        assert!(au_body["dim_anomalies"].is_array());

        let sr_req = json!({
            "jsonrpc": "2.0", "id": 24, "method": "tools/call",
            "params": { "name": "cad_search", "arguments": { "file": dxf_str, "pattern": "ROOM" } }
        });
        let sr_resp: Value =
            serde_json::from_str(&handle_mcp_message(&sr_req.to_string()).unwrap()).unwrap();
        assert_eq!(sr_resp["result"]["isError"], false);
        let sr_body: Value =
            serde_json::from_str(sr_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(sr_body["hit_count"].as_u64().unwrap() >= 1);

        let qt_req = json!({
            "jsonrpc": "2.0", "id": 25, "method": "tools/call",
            "params": { "name": "cad_query", "arguments": { "file": dxf_str, "text": "ROOM" } }
        });
        let qt_resp: Value =
            serde_json::from_str(&handle_mcp_message(&qt_req.to_string()).unwrap()).unwrap();
        assert_eq!(qt_resp["result"]["isError"], false);
        let qt_body: Value =
            serde_json::from_str(qt_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(qt_body["hit_count"].as_u64().unwrap() >= 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mcp_oversized_content_length_returns_32600_with_content_length_framing() {
        let oversized = MAX_MCP_MESSAGE_BYTES + 1;
        let payload = format!("Content-Length: {oversized}\r\n\r\n");
        let mut cursor = Cursor::new(payload.as_bytes());
        let mut out = Vec::new();
        assert!(run_mcp_stdio_with_rw(&mut cursor, &mut out).is_err());
        let resp_str = String::from_utf8(out).unwrap_or_default();
        assert!(resp_str.starts_with("Content-Length: "));
        let body = resp_str.split("\r\n\r\n").nth(1).unwrap_or("");
        let val: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        assert_eq!(val["error"]["code"], -32600);
    }

    #[test]
    fn test_mcp_norm_validation_and_schema_no_rotate_fields() {
        let raw_core_tools = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":30,"method":"tools/list"}"#,
            "core",
        )
        .unwrap_or_default();
        let core_val: Value = serde_json::from_str(&raw_core_tools).unwrap_or(Value::Null);
        let core_tools = core_val["result"]["tools"].as_array().cloned().unwrap_or_default();
        for name in ["cad_query", "cad_measure", "cad_render", "cad_annotate"] {
            let t = core_tools.iter().find(|item| item["name"] == name);
            assert!(t.is_some(), "missing core tool {name}");
            if let Some(tool) = t {
                assert!(tool["inputSchema"]["properties"]["no_rotate"].is_object());
                if name == "cad_annotate" {
                    assert!(tool["inputSchema"]["properties"]["layout"].is_object());
                }
            }
        }

        let raw_full_tools = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":31,"method":"tools/list"}"#,
            "full",
        )
        .unwrap_or_default();
        let full_val: Value = serde_json::from_str(&raw_full_tools).unwrap_or(Value::Null);
        let full_tools = full_val["result"]["tools"].as_array().cloned().unwrap_or_default();
        for name in ["cad_query", "cad_loops", "cad_annotate"] {
            let t = full_tools.iter().find(|item| item["name"] == name);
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
            .as_ref()
            .is_some_and(|e| e.to_string().contains("--norm expects normalized [0.0..1.0] fractions")));
        assert_eq!(
            err.as_ref().map(|e| e.classify().code),
            Some("INVALID_BBOX")
        );
    }

    #[test]
    fn test_mcp_domain_profiles_aec_and_mcad() {
        let aec_raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":40,"method":"tools/list"}"#,
            "aec",
        )
        .unwrap();
        let aec_val: Value = serde_json::from_str(&aec_raw).unwrap();
        let aec_tools = aec_val["result"]["tools"].as_array().unwrap();
        assert_eq!(aec_tools.len(), 10);
        let aec_names: Vec<&str> = aec_tools
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(aec_names.contains(&"cad_axes"));
        assert!(aec_names.contains(&"cad_cross_check"));
        assert!(aec_names.contains(&"cad_overlay_check"));

        let mcad_raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":41,"method":"tools/list"}"#,
            "mcad",
        )
        .unwrap();
        let mcad_val: Value = serde_json::from_str(&mcad_raw).unwrap();
        let mcad_tools = mcad_val["result"]["tools"].as_array().unwrap();
        assert_eq!(mcad_tools.len(), 8);
        assert!(mcad_tools.iter().any(|t| t["name"] == "cad_pmi"));
    }

    #[test]
    fn test_wave1b_mcp_bounded_line_reader_rejects_oversized_header() {
        let oversized = "X".repeat(MAX_MCP_HEADER_LINE_BYTES + 128);
        let mut cursor = io::Cursor::new(oversized.into_bytes());
        let mut buf = String::new();
        let res = read_line_bounded(&mut cursor, &mut buf, MAX_MCP_HEADER_LINE_BYTES).unwrap();
        assert!(matches!(res, BoundedLineResult::TooLong(_)));
        assert!(
            buf.len() <= MAX_MCP_HEADER_LINE_BYTES + 4,
            "bounded reader must cap heap allocation"
        );
    }

    #[test]
    fn test_phase1_external_xrefs_raii_guard_resets_on_panic() {
        assert!(!crate::fidelity_ext::allow_external_xrefs_enabled());
        let panicked = std::panic::catch_unwind(|| {
            let _g = crate::fidelity_ext::enter_allow_external_xrefs(true);
            assert!(crate::fidelity_ext::allow_external_xrefs_enabled());
            panic!("simulated tool panic");
        });
        assert!(panicked.is_err());
        assert!(
            !crate::fidelity_ext::allow_external_xrefs_enabled(),
            "RAII guard must restore XREF sandbox after panic"
        );
    }

    #[test]
    fn test_phase1_shx_bigfont_overlapping_offset_bomb_rejected() {
        // Construct a tiny (~560 KB) hostile BigFont SHX declaring 65,535 entries pointing
        // to the same 65,535-byte slice (would allocate 4.29 GiB without total-byte cap).
        let mut raw = b"AutoCAD-86 bigfont 1.0\r\n\x1a".to_vec();
        let count: u16 = 2000;
        let change_num: u16 = 0;
        raw.extend_from_slice(&0u16.to_le_bytes()); // item_len
        raw.extend_from_slice(&count.to_le_bytes());
        raw.extend_from_slice(&change_num.to_le_bytes());
        let data_offset = (raw.len() + (count as usize) * 8) as u32;
        let entry_len: u16 = 32_768;
        for code in 1..=count {
            raw.extend_from_slice(&code.to_le_bytes());
            raw.extend_from_slice(&entry_len.to_le_bytes());
            raw.extend_from_slice(&data_offset.to_le_bytes());
        }
        raw.resize(data_offset as usize + entry_len as usize, 0x00);
        let err = crate::shx_font::ShxFont::parse("bomb".to_string(), &raw)
            .expect_err("overlapping BigFont bomb (>32 MiB) must be rejected cleanly");
        assert!(err.contains("32 MiB"), "unexpected error: {err}");
    }

    #[test]
    fn test_phase3_mcp_concurrent_stdio_and_cancelled_notification() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"cad_inspect","arguments":{"file":"/nonexistent/cancel_me.dwg"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2,"reason":"client_cancelled"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
            "\n",
        );
        let mut reader = io::Cursor::new(input.as_bytes());
        let mut out_bytes: Vec<u8> = Vec::new();
        run_mcp_stdio_with_rw(&mut reader, &mut out_bytes).expect("concurrent mcp loop ok");
        let text = String::from_utf8(out_bytes).expect("utf8");
        let ids: Vec<i64> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.get("id").and_then(Value::as_i64))
            .collect();
        assert!(ids.contains(&1), "ping 1 must succeed: {text}");
        assert!(ids.contains(&3), "ping 3 must succeed: {text}");
    }

    #[test]
    fn test_wave5_issue23_bom_null_garbage_and_bad_cl_do_not_wedge_session() {
        // 1. UTF-8 BOM on first JSON line must parse normally and allow subsequent requests
        let bom_stream = concat!(
            "\u{feff}{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n"
        );
        let mut reader = Cursor::new(bom_stream.as_bytes());
        let mut out = Vec::new();
        run_mcp_stdio_with_rw(&mut reader, &mut out).expect("BOM stream ok");
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["id"], 1);
        assert!(lines[0]["result"]["serverInfo"].is_object());
        assert_eq!(lines[1]["id"], 2);
        assert_eq!(lines[1]["result"], json!({}));

        // 2. Bare `null\n` (-32600), `garbage\n` (-32700), and bad `Content-Length: abc` (-32700)
        // must each return an immediate JSON-RPC error and keep processing subsequent valid lines.
        let malformed_stream = concat!(
            "null\n",
            "garbage_first_line\n",
            "Content-Length: not_a_number\r\n\r\n",
            "{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n"
        );
        let mut reader2 = Cursor::new(malformed_stream.as_bytes());
        let mut out2 = Vec::new();
        run_mcp_stdio_with_rw(&mut reader2, &mut out2).expect("recoverable malformed lines ok");
        let resp_text = String::from_utf8(out2).unwrap();
        assert!(resp_text.contains("\"-32600\"") || resp_text.contains("-32600"), "{resp_text}");
        assert!(resp_text.contains("-32700"), "{resp_text}");
        assert!(
            resp_text.contains("\"id\":99") && resp_text.contains("\"result\":{}"),
            "subsequent valid ping id=99 must still be served: {resp_text}"
        );
    }

    #[test]
    fn test_wave4_t1b_mcp_typed_envelope_fixed_point_query_measure_audit() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        std::fs::create_dir(tmp.path().join(".git")).expect("git boundary");
        let dxf_path = tmp.path().join("wave4_t1b_parity.dxf");
        let dxf = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n",
            "0\nLINE\n8\n0\n10\n100.0\n20\n0.0\n11\n100.0\n21\n50.0\n",
            "0\nLINE\n8\n0\n10\n100.0\n20\n50.0\n11\n0.0\n21\n50.0\n",
            "0\nLINE\n8\n0\n10\n0.0\n20\n50.0\n11\n0.0\n21\n0.0\n",
            "0\nTEXT\n8\n0\n10\n10.0\n20\n10.0\n40\n5.0\n1\nROOM_ALPHA\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        std::fs::write(&dxf_path, dxf).expect("write dxf");
        let file = dxf_path.to_str().expect("utf8 path");

        let cases = [
            ("cad_query_text", "cad_query", json!({"file": file, "text": "ALPHA"})),
            ("cad_query_count", "cad_query", json!({"file": file, "count_only": true})),
            ("cad_measure_stats", "cad_measure", json!({"file": file})),
            ("cad_measure_loops", "cad_measure", json!({"file": file, "loops": true})),
            ("cad_audit_core", "cad_audit", json!({"file": file})),
        ];

        for (tag, tool, arguments) in cases {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": tool, "arguments": arguments}
            });
            let raw = handle_mcp_message(&req.to_string()).expect("mcp response");
            let rpc: Value = serde_json::from_str(&raw).expect("valid rpc json");
            assert_eq!(rpc["result"]["isError"], false, "{tag}: {rpc}");
            let text = rpc["result"]["content"][0]["text"].as_str().expect("text");
            let mut payload: Value = serde_json::from_str(text).expect("payload json");
            let keys: Vec<&str> = payload
                .as_object()
                .expect("object")
                .keys()
                .map(String::as_str)
                .collect();
            let ok_pos = keys.iter().position(|&k| k == "ok").expect("ok key");
            assert_eq!(keys.get(ok_pos + 1).copied(), Some("doc_id"), "{tag}: doc_id must follow ok");
            if tag == "cad_query_text" {
                assert_eq!(keys[0], "snapshot_version", "{tag}: snapshot_version first");
                assert_eq!(payload["entities"], payload["hits"], "{tag}: entities == hits");
                assert_eq!(payload["hit_count"], 1);
            }
            let doc_id = payload["doc_id"].as_str().map(str::to_owned);
            let before = serde_json::to_string(&payload).unwrap();
            crate::doc_identity::attach_agent_fields(&mut payload, doc_id.as_deref());
            let after = serde_json::to_string(&payload).unwrap();
            assert_eq!(before, after, "{tag}: must be attach_agent_fields fixed point");
        }
    }
}
