//! Native pure-Rust JSON-RPC 2.0 `stdio` MCP server for `maiyulao-cad`.
//!
//! Protocol contract:
//! - Supports BOTH newline-delimited JSON-RPC 2.0 AND `Content-Length: N\r\n\r\n` LSP/MCP framing on `stdin`.
//! - Writes valid JSON-RPC 2.0 responses strictly to `stdout` using the matching framing.
//! - Any diagnostics or non-protocol notices go exclusively to `stderr`.

use crate::batch_frames::{
    batch_catalog_rs, detect_frames_rs, export_frames_unified_with_cad_rs, search_catalog_rs,
    search_dir_or_catalog_rs, split_frames_export_rs, split_frames_export_with_shx_rs,
};
use crate::domains::{
    attach_axis_locations_to_json, attach_axis_locations_with_grid,
    enrich_audit_json_with_domain_filtered_returning_grid,
};
use crate::health_annotate::{audit_with_health, ReviewAnnotation};
use crate::pdf_export::export_pdf_options;
use crate::render::{
    compute_robust_bbox_for_doc, render_file_with_labels_opts, resolve_raster_out_path,
};
use crate::scene_ir::{
    query_layouts_paged, QueryPage,
};
use crate::svg_labels::export_svg_with_font;
use crate::symbol_match::match_symbol_file_paged_rs;
use crate::tiles::{generate_tiles_with_opts_and_layers_rs, parse_gcp_arg, GcpPoint};
use crate::v7_bridge;
use crate::{
    attach_frames_to_inspect_obj, format_inspect_obj_value, inspect_for_output_scoped,
    list_target_layouts_for_all_file, load_cad_doc_cached, search_file_rs,
    truncate_json_array, CORE_VERSION,
};
use cad_plugin_api::VerbKind;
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
    !std::env::var("CADPEEK_MCP_STRUCTURED").is_ok_and(|v| v.trim() == "0")
}

/// Capacity shared by all MCP response frames in flight: `CADPEEK_MCP_OUTPUT_MB`
/// (whole MiB, default 64).
pub fn mcp_output_capacity_bytes() -> usize {
    crate::parse_cache_budget_bytes("CADPEEK_MCP_OUTPUT_MB", output::DEFAULT_OUTPUT_MB)
}

/// Size limit of one tool result frame: `CADPEEK_MCP_RESULT_MB` (whole MiB, default 6; 0 means
/// the default), never above the in-flight capacity or 32 MiB.
pub fn mcp_result_limit_bytes() -> usize {
    output::effective_result_limit(
        crate::parse_cache_budget_bytes("CADPEEK_MCP_RESULT_MB", output::DEFAULT_RESULT_MB),
        mcp_output_capacity_bytes(),
    )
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

type CancelFlag = std::sync::Arc<std::sync::atomic::AtomicBool>;

thread_local! {
    static ACTIVE_REQUEST: std::cell::RefCell<Option<CancelFlag>> = const { std::cell::RefCell::new(None) };
}

/// Shared checkpoint for CPU and I/O stages. Outside a tool invocation it is a no-op.
pub(crate) fn request_cancelled() -> bool {
    ACTIVE_REQUEST.with_borrow(|flag| flag.as_ref().is_some_and(|flag| {
        flag.load(std::sync::atomic::Ordering::Acquire)
    }))
}

pub(crate) fn current_request() -> Option<CancelFlag> {
    ACTIVE_REQUEST.with_borrow(Clone::clone)
}

pub(crate) fn with_request<T>(flag: Option<CancelFlag>, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<CancelFlag>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_REQUEST.set(self.0.take());
        }
    }
    let _restore = Restore(ACTIVE_REQUEST.replace(flag.clone()));
    cad_sidecar::stroke_ocr::with_cancellation(flag, run)
}

/// Snapshot before scheduling. Install inside *each* Rayon task since workers
/// can steal tasks from a caller with a different request context.
#[derive(Clone)]
pub(crate) struct RequestContext {
    cancellation: Option<CancelFlag>,
    rules: Option<cad_plugin_api::RulePack>,
    allow_external_xrefs: bool,
    identity: Option<Arc<crate::cad_trace::IdentityStats>>,
}

impl RequestContext {
    pub(crate) fn capture() -> Self {
        Self {
            cancellation: current_request(),
            rules: v7_bridge::snapshot_active_rule_pack(),
            allow_external_xrefs: crate::fidelity_ext::allow_external_xrefs_enabled(),
            identity: crate::cad_trace::identity_stats_scope(),
        }
    }

    pub(crate) fn run<T>(&self, run: impl FnOnce() -> T) -> T {
        let _identity = crate::cad_trace::enter_identity_stats(self.identity.clone());
        let _rules = v7_bridge::enter_rule_pack_snapshot(self.rules.as_ref());
        let _xrefs = crate::fidelity_ext::enter_allow_external_xrefs(self.allow_external_xrefs);
        with_request(self.cancellation.clone(), run)
    }
}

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
    if let Ok(raw) = std::env::var("CADPEEK_MCP_WORKERS") {
        if let Ok(n) = raw.trim().parse::<usize>() {
            return n.clamp(1, 8);
        }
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
    run_mcp_stdio_with_rw_profile(reader, writer, "core")
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop with explicit security & profile configuration.
pub fn run_mcp_stdio_with_config(config: McpServerConfig) -> Result<(), String> {
    runtime::stdio_with_config(config)
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop with the given tool profile.
pub fn run_mcp_stdio_with_profile(profile: &str) -> Result<(), String> {
    runtime::stdio(profile)
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop using the default `"core"` profile.
pub fn run_mcp_stdio() -> Result<(), String> {
    run_mcp_stdio_with_profile("core")
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop until EOF (defaults to `"core"` profile).
pub fn run_mcp_stdio_server() -> Result<(), String> {
    run_mcp_stdio_with_profile("core")
}

/// Process a single JSON-RPC 2.0 message under the default `"core"` profile.
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message(raw_line: &str) -> Option<String> {
    handle_mcp_message_with_profile(raw_line, "core")
}

/// Process a single JSON-RPC 2.0 message under the specified `profile` (`"core"` | `"full"` | `"aec"` | `"mcad"`).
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
            Some(jsonrpc_ok(
                id,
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
                }),
            ))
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
                message: format!("InternalPanic: {msg}"),
                executed: (tool_name == "cad_annotate").then_some(true),
            })
        }
    })
}

fn validate_arg_type(key: &str, val: &Value, arg_type: cad_plugin_api::ArgType) -> Result<(), String> {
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
        return Err(format!(
            "InvalidArgs: argument '{key}' expects {}, got {}",
            arg_type.cli_type_name(),
            val
        ));
    }
    Ok(())
}

// Match the MCP enum policy without changing case-sensitive drawing data or CLI flags.
fn canonical_measure_only(value: &str) -> Option<&'static str> {
    let value = value.trim();
    ["blocks", "lengths"]
        .into_iter()
        .find(|mode| mode.eq_ignore_ascii_case(value))
}

fn canonical_query_group(value: &str) -> Option<&'static str> {
    let value = value.trim();
    ["layer", "type", "block_name"]
        .into_iter()
        .find(|group| group.eq_ignore_ascii_case(value))
}

fn validate_mcp_enum_and_range_values(tool_name: &str, args: &Value) -> Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Ok(());
    };
    if let Some(s) = obj.get("theme").and_then(Value::as_str) {
        crate::error_classify::validate_theme(s)?;
    }
    if let Some(s) = obj.get("domain").and_then(Value::as_str) {
        crate::error_classify::validate_domain(s)?;
    }
    if let Some(s) = obj.get("cad_format").and_then(Value::as_str) {
        if !matches!(s.trim().to_ascii_lowercase().as_str(), "dwg" | "dxf") {
            return Err(format!(
                "InvalidArgs: invalid 'cad_format' '{s}' (expected 'dwg' or 'dxf')"
            ));
        }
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
            return Err(format!(
                "InvalidFormat: invalid 'format' '{s}' (expected {})",
                if is_tiles {
                    "'png', 'jpg', 'jpeg', or 'geojson'"
                } else if is_split {
                    "'jpg', 'jpeg', or 'pdf'"
                } else {
                    "'png', 'jpg', or 'jpeg'"
                }
            ));
        }
    }
    if let Some(s) = obj.get("unit").and_then(Value::as_str) {
        let u = s.trim().to_ascii_lowercase();
        if u.is_empty()
            || (u != "auto" && cad_plugin_api::rule_pack::unit_conversion_for(&u, "explicit").is_none())
        {
            return Err(format!(
                "InvalidUnit: unsupported 'unit' '{s}', expected auto|mm|cm|m|in|ft"
            ));
        }
    }
    if let Some(s) = obj.get("only").and_then(Value::as_str) {
        if canonical_measure_only(s).is_none() {
            return Err(format!(
                "InvalidArgs: invalid 'only' '{s}' (expected 'blocks' or 'lengths')"
            ));
        }
    }
    if let Some(s) = obj.get("group_by").and_then(Value::as_str) {
        if canonical_query_group(s).is_none() {
            return Err(format!(
                "InvalidArgs: invalid 'group_by' '{s}' (expected 'layer', 'type', or 'block_name')"
            ));
        }
    }
    if let Some(v) = obj.get("gap_tol").filter(|v| !v.is_null()) {
        crate::error_classify::validate_gap_tol(v.as_f64())?;
    }
    if let Some(v) = obj.get("min_area").filter(|v| !v.is_null()) {
        crate::error_classify::validate_finite_nonneg("min_area", v.as_f64())?;
    }
    if let Some(v) = obj.get("tol").filter(|v| !v.is_null()) {
        crate::error_classify::validate_finite_nonneg("tol", v.as_f64())?;
    }
    if let Some(v) = obj.get("clash_tol").filter(|v| !v.is_null()) {
        crate::error_classify::validate_finite_nonneg("clash_tol", v.as_f64())?;
    }
    if let Some(v) = obj.get("min_score").filter(|v| !v.is_null()) {
        if let Some(ms) = v.as_f64() {
            crate::error_classify::validate_min_score(ms)?;
        }
    }
    if let Some(v) = obj.get("scale").filter(|v| !v.is_null()) {
        if let Some(sc) = v.as_f64() {
            if !sc.is_finite() || sc <= 0.0 {
                return Err(format!(
                    "InvalidScale: 'scale' must be finite and > 0 (got {sc})"
                ));
            }
        }
    }
    Ok(())
}

fn validate_mcp_args_against_spec(tool_name: &str, args: &Value) -> Result<(), String> {
    use cad_plugin_api::ArgType;
    let Some(obj) = args.as_object() else {
        return Err("InvalidArgs: tool arguments must be a JSON object".to_string());
    };
    if let Some(v) = obj.get("allow_external_xrefs") {
        validate_arg_type("allow_external_xrefs", v, ArgType::Boolean)?;
    }
    for (k, ty) in [
        ("overwrite", ArgType::Boolean),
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
                        return Err(format!("InvalidArgs: argument '{key}' expects an object"));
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
    let rejected = |message: String| output::ToolFailure {
        message,
        executed: (name == "cad_annotate").then_some(false),
    };
    validate_mcp_args_against_spec(name, args).map_err(rejected)?;
    let allow_ext = policy::resolve_effective_allow_external_xrefs(args, config.allow_external_xrefs)
        .map_err(rejected)?;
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
        _ => Err(format!("UnknownTool: '{name}'")),
    }
    .map_err(output::ToolFailure::from)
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

/// Extract an array of file paths WITHOUT splitting array elements on commas
/// (so filenames like `"Plan, Rev A.dwg"` remain intact).
fn opt_path_list(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| format!("InvalidArgs: '{key}' array elements must be strings"))?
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
        Some(other) => Err(format!("InvalidArgs: '{key}' must be an array of file paths, got {other}")),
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
    resolve_bbox_or_norm_cached_opts(args, file, layout, auto_rotate, false)
}

fn resolve_bbox_or_norm_cached_opts(
    args: &Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    full_norm_unbounded: bool,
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
        if full_norm_unbounded
            && u0.min(u1) <= 0.0
            && v0.min(v1) <= 0.0
            && u0.max(u1) >= 1.0
            && v0.max(v1) >= 1.0
        {
            return Ok(None);
        }
        let cached = load_cad_doc_cached(file)?;
        let (xmin, ymin, xmax, ymax) =
            compute_robust_bbox_for_doc(&cached.doc, Path::new(file), layout, auto_rotate)?;
        return Ok(Some(crate::render::overview_window((xmin,ymin,xmax,ymax), [u0,v0,u1,v1])));
    }
    Ok(None)
}

fn classify_mcp_error(msg: &str) -> &'static str {
    crate::error_classify::classify_error_message(msg).code
}

// ---------------------------------------------------------------------------
// 15 Consolidated High-Cohesion MCP Tool Implementations
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn inspect_single_layout_base_mcp_value(
    file: &str,
    cached: &crate::CachedCadDoc,
    layout: &str,
    single_layout: bool,
    no_rotate: bool,
    fields: Option<&str>,
    full: bool,
    max_texts: usize,
    include_entities: bool,
    include_occluded: bool,
) -> Result<(Value, usize), String> {
    let (res, frames) = inspect_for_output_scoped(
        file, cached, layout, !no_rotate, include_occluded, fields, include_entities, single_layout,
    )?;
    let texts_len = res.texts.len();
    let mut val = format_inspect_obj_value(&res, fields, full, max_texts, include_entities);
    if let (Some(fr), Some(obj)) = (frames.as_ref(), val.as_object_mut()) {
        attach_frames_to_inspect_obj(obj, fr);
    }
    Ok((val, texts_len))
}

#[allow(clippy::too_many_arguments)]
fn inspect_single_layout_mcp_value(
    file: &str,
    cached: &crate::CachedCadDoc,
    layout: &str,
    single_layout: bool,
    no_rotate: bool,
    fields: Option<&str>,
    full: bool,
    max_texts: usize,
    include_entities: bool,
    include_occluded: bool,
    budget_tokens: Option<usize>,
    sheet_set: Option<&str>,
    source_file: Option<&Path>,
    pack: &cad_plugin_api::RulePack,
) -> Result<Value, String> {
    let (mut val, texts_len) = inspect_single_layout_base_mcp_value(
        file,
        cached,
        layout,
        single_layout,
        no_rotate,
        fields,
        full,
        max_texts,
        include_entities,
        include_occluded,
    )?;
    let fields_set = v7_bridge::parse_fields_set(fields);
    {
        let snap = v7_bridge::summary_inputs(&val);
        if let Some(obj) = val.as_object_mut() {
            v7_bridge::attach_inspect_native_enrichments_with_opts(
                obj,
                &cached.doc,
                texts_len,
                fields_set.as_ref(),
                Some(Path::new(file)),
                sheet_set.map(Path::new),
            );
            v7_bridge::attach_elicitation_and_context(
                obj,
                VerbKind::Inspect,
                &cached.doc,
                Some(&snap),
                None,
                source_file,
                pack,
                fields_set.as_ref(),
            );
        }
    }
    if let Some(bt) = budget_tokens {
        if let Some(obj) = val.as_object_mut() {
            crate::apply_inspect_token_budget(obj, bt, file);
        }
    }
    Ok(val)
}

fn resolve_catalog_dir_for_query(dir_str: &str) -> String {
    let p = Path::new(dir_str);
    if p.join("catalog_search.jsonl").is_file() || p.join("catalog.json").is_file() {
        return dir_str.to_string();
    }
    let nested = p.join(".cadpeek_catalog");
    if nested.join("catalog_search.jsonl").is_file() || nested.join("catalog.json").is_file() {
        return nested.to_string_lossy().into_owned();
    }
    dir_str.to_string()
}



fn tool_cad_inspect(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let fields = opt_str(args, "fields");
    let full = opt_bool(args, "full", false);
    let max_texts = opt_usize(args, "max_texts", DEFAULT_INSPECT_MAX_TEXTS);
    let include_entities = opt_bool(args, "include_entities", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let budget_tokens = args
        .get("budget_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n > 0);
    let sheet_set = opt_str(args, "sheet_set");
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
    let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);

    if v7_bridge::is_dst_path(Path::new(file)) {
        let mut val = v7_bridge::inspect_dst_path(Path::new(file))?;
        if let Some(ctx_v) = v7_bridge::build_context_applied_json(source_file.as_deref(), &pack) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("context_applied".into(), ctx_v);
            }
        }
        v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
        crate::doc_identity::attach_agent_fields(&mut val, None);
        return Ok(val);
    }

    if Path::new(file).is_dir() {
        let default_out = Path::new(file)
            .join(".cadpeek_catalog")
            .to_string_lossy()
            .into_owned();
        let out_dir = opt_str(args, "out")
            .or_else(|| opt_str(args, "out_dir"))
            .unwrap_or(&default_out);
        policy::validate_mcp_output_path(
            out_dir,
            OutputTargetKind::Directory,
            &[file],
            config,
        )?;
        let recursive = opt_bool(args, "recursive", true);
        let max_files = args
            .get("max_files")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let t0 = std::time::Instant::now();
        let mut batch_res =
            crate::batch_frames::inspect_directory_rs(file, out_dir, recursive, layout, !no_rotate, max_files)?;
        batch_res.elapsed_ms = Some(t0.elapsed().as_millis() as u64);
        let mut val = serde_json::to_value(&batch_res)
            .map_err(|e| format!("Failed serializing batch catalog result: {e}"))?;
        if let Some(ctx_v) = v7_bridge::build_context_applied_json(source_file.as_deref(), &pack) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("context_applied".into(), ctx_v);
            }
        }
        v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
        crate::doc_identity::attach_agent_fields(&mut val, None);
        return Ok(val);
    }

    crate::with_request_snapshot(file, || -> Result<Value, String> {
        let cached = load_cad_doc_cached(file)?;
        if layout.eq_ignore_ascii_case("all") {
            let layout_names = crate::list_target_layouts_for_all(&cached.doc, &crate::build_layer_states(&cached.doc));
            let mut layouts_inspected = Vec::with_capacity(layout_names.len());
            let mut primary_texts_len = 0usize;
            for (idx, lay) in layout_names.iter().enumerate() {
                let (v, tlen) = inspect_single_layout_base_mcp_value(
                    file,
                    &cached,
                    lay,
                    false,
                    no_rotate,
                    fields,
                    full,
                    max_texts,
                    include_entities,
                    include_occluded,
                )?;
                if idx == 0 {
                    primary_texts_len = tlen;
                }
                layouts_inspected.push(v);
            }
            let mut top_val = json!({
                "ok": true,
                "multi_layout": true,
                "active_layout": "all",
                "layout_count": layouts_inspected.len(),
                "layouts_inspected": layouts_inspected,
            });
            let fields_set = v7_bridge::parse_fields_set(fields);
            {
                let snap = top_val
                    .get("layouts_inspected")
                    .and_then(|a| a.as_array())
                    .and_then(|a| a.first())
                    .map(v7_bridge::summary_inputs)
                    .unwrap_or_else(|| v7_bridge::summary_inputs(&top_val));
                if let Some(top_obj) = top_val.as_object_mut() {
                    v7_bridge::attach_inspect_native_enrichments_with_opts(
                        top_obj,
                        &cached.doc,
                        primary_texts_len,
                        fields_set.as_ref(),
                        Some(Path::new(file)),
                        sheet_set.map(Path::new),
                    );
                    v7_bridge::attach_elicitation_and_context(
                        top_obj,
                        VerbKind::Inspect,
                        &cached.doc,
                        Some(&snap),
                        None,
                        source_file.as_deref(),
                        &pack,
                        fields_set.as_ref(),
                    );
                }
            }
            if let Some(bt) = budget_tokens {
                if let Some(top_obj) = top_val.as_object_mut() {
                    crate::apply_multi_layout_inspect_token_budget(top_obj, bt, file);
                }
            }
            v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut top_val))?;
            crate::doc_identity::attach_agent_fields(&mut top_val, crate::request_doc_id_or_derive(file).as_deref());
            return Ok(top_val);
        }

        let mut val = inspect_single_layout_mcp_value(
            file,
            &cached,
            layout,
            true,
            no_rotate,
            fields,
            full,
            max_texts,
            include_entities,
            include_occluded,
            budget_tokens,
            sheet_set,
            source_file.as_deref(),
            &pack,
        )?;
        v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
        crate::doc_identity::attach_agent_fields(&mut val, crate::request_doc_id_or_derive(file).as_deref());
        Ok(val)
    })
}

fn tool_cad_search(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let pattern = req_str(args, "pattern")?;
    let is_regex = opt_bool(args, "regex", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let limit = opt_usize(args, "limit", DEFAULT_SEARCH_LIMIT).max(1);

    if Path::new(file).is_dir() {
        let cat_dir = resolve_catalog_dir_for_query(file);
        let out = search_dir_or_catalog_rs(&cat_dir, pattern, is_regex, layout, !no_rotate, limit)?;
        return serde_json::to_value(&out)
            .map_err(|e| format!("Failed serializing catalog search result: {e}"));
    }

    let out = search_file_rs(file, pattern, is_regex, layout, !no_rotate, limit)?;
    serde_json::to_value(&out).map_err(|e| format!("Failed serializing search result: {e}"))
}

fn tool_cad_match_symbol(args: &Value, offset: Option<usize>) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let sample_bb = opt_bbox4(args, "like_bbox")?
        .or(opt_bbox4(args, "sample_bbox")?)
        .ok_or_else(|| "InvalidArgs: missing required bbox 'like_bbox' or 'sample_bbox'".to_string())?;
    let min_score = opt_f64(args, "min_score", 0.85);
    let allow_scale = opt_bool(args, "allow_scale", false);
    let allow_mirror = opt_bool(args, "allow_mirror", false);
    let limit = opt_usize(args, "limit", 200);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let page = match_symbol_file_paged_rs(
        file,
        [sample_bb.0, sample_bb.1, sample_bb.2, sample_bb.3],
        layout,
        !no_rotate,
        min_score,
        allow_scale,
        allow_mirror,
        &layers,
        offset.unwrap_or_default(),
        limit,
    )?;
    let result = if offset.is_some() {
        serde_json::to_value(&page)
    } else {
        serde_json::to_value(&page.outcome)
    };
    result.map_err(|e| format!("Failed serializing symbol_match result: {e}"))
}

fn source_action(args: &Value, action: crate::scene_ir::source::Action<'_>) -> Result<Value,String> {
    for name in ["bbox","norm","layer","layers","types","type","entity_type","entity_types",
        "instances","include_blocks","loops","line_faces","mixed_faces","block","block_name","text","pattern",
        "like_bbox","sample_bbox","include_points","with_axes","tiles","preview","split_frames",
        "export_cad_dir","ctb","grid","labels_json","scale","unit","csv_dir"] {
        if args.get(name).is_some_and(|v| !v.is_null() && v != false) {
            return Err(format!("InvalidArgs: source conflicts with {name}"));
        }
    }
    crate::scene_ir::source::run(req_str(args,"file")?, opt_str(args,"layout").unwrap_or("auto"),
        !opt_bool(args,"no_rotate",false), req_str(args,"source")?,action)
}

fn tool_cad_query(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    crate::with_request_snapshot(file, || query_with_context(args, file))
}

fn query_with_context(args: &Value, file: &str) -> Result<Value, String> {
    let link_field = if args.get("dependencies").is_some_and(|v| !v.is_null()) {
        "dependencies"
    } else {
        "suggest_links"
    };
    if args.get(link_field).is_some_and(|v| !v.is_null()) {
        let key = req_str(args, link_field)?;
        // Edit-preparation results keep their own file-level snapshot_version and no doc_id,
        // so CLI, MCP and Python return the same JSON.
        crate::verify_request_snapshot_version(Path::new(file), opt_str(args, "snapshot_version"))?;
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
        return query(file, key, opt_str(args, "layout").unwrap_or("auto"), filters);
    }
    let with_axes = opt_bool(args, "with_axes", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
    let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
    let has_like = args.get("like_bbox").is_some_and(|v| !v.is_null())
        || args.get("sample_bbox").is_some_and(|v| !v.is_null());
    let has_text = opt_str(args, "text").or_else(|| opt_str(args, "pattern")).is_some();
    let types = ["types","type","entity_types","entity_type"].iter()
        .map(|key| opt_string_list(args,key)).find(|v| !v.is_empty()).unwrap_or_default();
    let group = opt_str(args, "group_by").and_then(canonical_query_group);
    let aggregate = group.is_some() || opt_bool(args,"count_only",false);
    let has_instances = crate::scene_ir::instance_mode(&types, opt_bool(args,"instances",false),group)?;
    if aggregate && (has_text || has_like || args.get("source").is_some_and(|v| !v.is_null()) || opt_usize(args,"offset",0)!=0) {
        return Err("InvalidArgs: counts cannot combine with text, source, like_bbox or offset".into());
    }
    let has_block = opt_str(args, "block_name").or_else(|| opt_str(args, "block")).is_some();
    if has_like && (has_text || has_instances || has_block) {
        return Err(
            "InvalidArgs: `like_bbox` cannot be combined with `text`, `instances`, or `block`"
                .to_string(),
        );
    }
    if has_instances && has_text {
        return Err(
            "InvalidArgs: `instances=true` cannot be combined with `text`; omit `instances` to filter entities by both `block` and `text`"
                .to_string(),
        );
    }
    let include_blocks = opt_bool(args, "include_blocks", false);
    if include_blocks && (!has_instances || aggregate) {
        return Err(
            "InvalidArgs: `include_blocks=true` requires `instances=true` (without `count_only` or `group_by`)"
                .to_string(),
        );
    }
    let snapshot_version = opt_str(args, "snapshot_version");
    let mut val = if args.get("source").is_some_and(|v| !v.is_null()) {
        source_action(args, crate::scene_ir::source::Action::Query {
            offset: opt_usize(args,"offset",0), limit: opt_usize(args,"limit",200),
        })?
    } else if has_like {
        tool_cad_match_symbol(args, Some(opt_usize(args, "offset", 0)))?
    } else {
        tool_cad_query_inner(args, types, has_instances, aggregate, group)?
    };
    // The cursor check reuses the identity this request recorded while loading the scene.
    let doc_id: Option<String> = if Path::new(file).is_dir() {
        None
    } else {
        Some(crate::verify_request_snapshot_version(Path::new(file), snapshot_version)?)
    };
    if let Some(ref id) = doc_id {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("snapshot_version".into(), json!(id));
        }
    }
    if !Path::new(file).is_dir() {
        if with_axes {
            crate::domains::attach_axis_locations_for_layout_or_all(&mut val, file, layout, !no_rotate);
        }
        if has_instances && include_blocks {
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
            if let Ok(cached) = load_cad_doc_cached(file) {
                if let Some(obj) = val.as_object_mut() {
                    v7_bridge::attach_query_instances_blocks(obj, &cached.doc, &ref_names);
                }
            }
        }
        let cached_enrich = if !layout.eq_ignore_ascii_case("all") {
            crate::scene_ir::peek_cached_query_enrich(file, layout, !no_rotate)
        } else {
            None
        };
        if let Some(ref qe) = cached_enrich {
            v7_bridge::enrich_query_response_from_cache(
                &mut val, qe, has_instances, source_file.as_deref(), &pack,
            );
        } else if let Ok(cached) = load_cad_doc_cached(file) {
            v7_bridge::enrich_response(
                &mut val, VerbKind::Query, &cached.doc, has_instances, source_file.as_deref(), &pack,
            );
        }
    }
    v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
    crate::doc_identity::attach_agent_fields(&mut val, doc_id.as_deref());
    Ok(val)
}

fn tool_cad_query_inner(
    args: &Value,
    mut types: Vec<String>,
    is_instances: bool,
    aggregate: bool,
    group: Option<&str>,
) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let offset = opt_usize(args, "offset", 0);
    let limit = opt_usize(args, "limit", 200);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let block_name = opt_str(args, "block_name").or_else(|| opt_str(args, "block"));
    if is_instances { types.clear(); }
    let include_occluded = opt_bool(args, "include_occluded", false);
    if aggregate {
        let bbox = resolve_bbox_or_norm_cached_opts(args,file,layout,!no_rotate,true)?
            .map(|(x,y,u,v)| [x,y,u,v]);
        return QueryPage::counts(file,layout,!no_rotate,bbox,&layers,&types,block_name,
            is_instances, include_occluded, group);
    }

    if let Some(pattern) = opt_str(args, "text").or_else(|| opt_str(args, "pattern")) {
        let is_regex = opt_bool(args, "regex", false);
        let include_points = opt_bool(args, "include_points", false);
        let eff_limit = if limit == 0 { 0 } else { limit.max(1) };
        if Path::new(file).is_dir() {
            let spatial = ["bbox", "norm"]
                .iter()
                .any(|key| args.get(*key).is_some_and(|v| !v.is_null()));
            if spatial || block_name.is_some() || !layers.is_empty() || !types.is_empty() {
                return Err(
                    "InvalidArgs: directory catalog text search does not accept `block`, `bbox`, `norm`, `layer`, or `type`"
                        .to_string(),
                );
            }
            let cat_dir = resolve_catalog_dir_for_query(file);
            let out = crate::batch_frames::search_dir_or_catalog_paged_rs(
                &cat_dir,
                pattern,
                is_regex,
                layout,
                !no_rotate,
                offset,
                eff_limit,
            )?;
            return serde_json::to_value(&out)
                .map_err(|e| format!("Failed serializing catalog search result: {e}"));
        }
        // Unified NormalizedScene pipeline for ALL `cad_query(text=...)` calls (`P1-7`, `P1-10`, `BOMB-4`, `BOMB-10`):
        // identical `SceneEntityOut` element schema with or without `block`, honoring `include_occluded`.
        if layout.eq_ignore_ascii_case("all") {
            let layout_names = list_target_layouts_for_all_file(file)?;
            return query_layouts_paged(
                file, &layout_names, !no_rotate, &layers, &types, block_name,
                Some((pattern, is_regex)), false, include_points, include_occluded, offset, eff_limit,
                |lay| Ok(resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1])),
            );
        }
        let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?
            .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let page = QueryPage::load(file, layout, !no_rotate, bbox, &layers, &types, block_name,
            Some((pattern, is_regex)), false, offset, eff_limit)?;
        let res = page.entities(include_points, include_occluded)?;
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing query result: {e}"))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("query".into(), json!(pattern));
            obj.insert("hit_count".into(), json!(res.total));
            obj.insert("returned_hits".into(), json!(res.returned));
            let ents_clone = obj.get("entities").cloned().unwrap_or_else(|| json!([]));
            obj.insert("hits".into(), ents_clone);
        }
        return Ok(val);
    }

    let include_points = opt_bool(args, "include_points", false);
    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        return query_layouts_paged(
            file, &layout_names, !no_rotate, &layers, &types, block_name,
            None, is_instances, include_points, include_occluded, offset, limit,
            |lay| Ok(resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1])),
        );
    }

    // Resolve `--norm` in `query`'s OWN target layout (`layout`, which maps `"auto"` via
    // `resolve_active_layout`), NEVER `resolve_measure_layout_with_reason` (`P0-3`, `BOMB-2`).
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    if is_instances {
        let page = QueryPage::load(file, layout, !no_rotate, bbox, &layers, &[], block_name,
            None, true, offset, limit)?;
        let res = page.instances()?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing block instances result: {e}"));
    }

    let page = QueryPage::load(file, layout, !no_rotate, bbox, &layers, &types, block_name,
        None, false, offset, limit)?;
    let res = page.entities(include_points, include_occluded)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing query result: {e}"))
}

fn run_stats_or_instances_tool(
    args: &Value,
    default_limit: usize,
    config: &McpServerConfig,
) -> Result<Value, String> {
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
            );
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

    let (norm_layout, layout_selection_reason): (String, Option<String>) =
        if layout.eq_ignore_ascii_case("auto") {
            let cached = load_cad_doc_cached(file)?;
            let ls = crate::build_layer_states(&cached.doc);
            let (resolved, reason, _) =
                crate::resolve_measure_layout_with_reason(&cached.doc, layout, &ls)?;
            (resolved, Some(reason))
        } else {
            (layout.to_string(), None)
        };
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?;

    if instances {
        let bb = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let page = QueryPage::load(file, &norm_layout, !no_rotate, bb, &layers, &[], block_filter,
            None, true, offset, limit)?;
        let res = page.instances()?;
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing stats instances: {e}"))?;
        if let (Some(reason), Some(obj)) = (layout_selection_reason, val.as_object_mut()) {
            obj.insert("layout_selection_reason".into(), json!(reason));
        }
        return Ok(val);
    }

    let res = crate::stats_impl_with_all_opts(
        file,
        layout,
        !no_rotate,
        layer_csv.as_deref(),
        bbox,
        unit,
        scale,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    )?;
    if let Some(dir) = csv_dir {
        crate::batch_frames::write_stats_csv(Path::new(dir), &res)?;
    }

    let mut val = serde_json::to_value(&res)
        .map_err(|e| format!("Failed serializing stats result: {e}"))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), Value::Bool(true));
    }
    Ok(val)
}

fn tool_cad_stats(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    run_stats_or_instances_tool(args, 500, config)
}

fn tool_cad_loops(args: &Value) -> Result<Value, String> {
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

    let norm_layout: String = if layout.eq_ignore_ascii_case("auto") {
        let cached = load_cad_doc_cached(file)?;
        let ls = crate::build_layer_states(&cached.doc);
        crate::resolve_measure_layout_with_reason(&cached.doc, layout, &ls)?.0
    } else {
        layout.to_string()
    };
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    let res = crate::scene_ir::extract_closed_loops_rs_with_all_opts(
        file,
        layout,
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
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing loops result: {e}"))
}

fn tool_cad_measure(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    crate::with_measure_snapshot(file, || measure_with_context(args, file, config))
}

fn measure_with_context(
    args: &Value,
    file: &str,
    config: &McpServerConfig,
) -> Result<Value, String> {
    let only = opt_str(args, "only").and_then(canonical_measure_only);
    if args.get("only").is_some_and(|v| !v.is_null()) && (only.is_none()
        || ["loops","instances","line_faces","mixed_faces"].iter().any(|k| opt_bool(args, k, false))
        || ["csv_dir","gap_tol","block","block_filter","source"].iter().any(|k| args.get(*k).is_some_and(|v| !v.is_null()))
        || opt_str(args,"layout").is_some_and(|l| l.eq_ignore_ascii_case("all")))
    {
        return Err("InvalidArgs: only requires a single layout without other measurement modes".into());
    }
    if args.get("source").is_some_and(|v| !v.is_null()) {
        let mut val = source_action(args, crate::scene_ir::source::Action::Measure)?;
        crate::doc_identity::attach_agent_fields(&mut val, crate::request_doc_id_or_derive(file).as_deref());
        return Ok(val);
    }
    let line_faces = opt_bool(args, "line_faces", false);
    let mixed_faces = opt_bool(args, "mixed_faces", false);
    if (line_faces || mixed_faces) && (opt_bool(args, "instances", false)
        || opt_str(args, "layout").is_some_and(|s| s.eq_ignore_ascii_case("all"))) {
        return Err("InvalidArgs: face reports require a single layout without instances".into());
    }
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
    let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
    let explicit_unit = opt_str(args, "unit");
    let explicit_scale = args.get("scale").and_then(|v| v.as_f64());
    let (eff_unit, eff_scale, unit_from_context) =
        v7_bridge::resolve_measure_priors(explicit_unit, explicit_scale, &pack);

    let mut eff_args = args.clone();
    if let Some(m) = eff_args.as_object_mut() {
        if unit_from_context {
            if let Some(u) = eff_unit {
                m.insert("unit".into(), json!(u));
            }
        }
        if explicit_scale.is_none() {
            if let Some(s) = eff_scale {
                m.insert("scale".into(), json!(s));
            }
        }
    }

    let mut val = if let Some(mode) = only {
        let layout = opt_str(args, "layout").unwrap_or("auto");
        let rotate = !opt_bool(args, "no_rotate", false);
        let mut layers = opt_string_list(args, "layers");
        if layers.is_empty() { layers = opt_string_list(args, "layer"); }
        let cached = load_cad_doc_cached(file)?;
        let active = crate::resolve_measure_layout_with_reason(
            &cached.doc, layout, &crate::build_layer_states(&cached.doc),
        )?.0;
        let bounds = resolve_bbox_or_norm_cached_opts(args, file, &active, rotate, true)?;
        crate::measure_only(file, layout, rotate, &layers, bounds, eff_unit, eff_scale,
            opt_bool(args, "include_nonplot_layers", false), opt_bool(args, "include_occluded", false), mode)?
    } else if opt_bool(&eff_args, "loops", false) {
        tool_cad_loops(&eff_args)?
    } else {
        run_stats_or_instances_tool(&eff_args, 200, config)?
    };

    v7_bridge::finalize_measure_json(
        &mut val, file, unit_from_context, source_file.as_deref(), &pack,
    )?;
    if line_faces || mixed_faces {
        use crate::scene_ir::{line_faces, mixed_faces, load_or_build_scene_with_rotate};
        let active = val["active_layout"].as_str().ok_or("missing active layout")?;
        let rotate = !opt_bool(args, "no_rotate", false);
        let scene = load_or_build_scene_with_rotate(file, active, rotate)?;
        let bbox = resolve_bbox_or_norm_cached_opts(args, file, active, rotate, true)?
            .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let mut layers = opt_string_list(args, "layers");
        if layers.is_empty() {
            layers = opt_string_list(args, "layer");
        }
        let opts = line_faces::Options {
            include_nonplot_layers: opt_bool(args, "include_nonplot_layers", false),
            include_occluded: opt_bool(args, "include_occluded", false),
            details: opt_bool(args, "loops", false),
            no_vertices: opt_bool(args, "no_vertices", !opt_bool(args, "include_vertices", true)),
            offset: opt_usize(args, "offset", 0),
            limit: opt_usize(args, "limit", 200),
        };
        if line_faces {
            val["line_faces"] = line_faces::report(&scene, &layers, bbox, &opts)?;
        }
        if mixed_faces {
            val["mixed_faces"] = mixed_faces::report(&scene, &layers, bbox, &opts)?;
        }
    }
    v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
    crate::doc_identity::attach_agent_fields(&mut val, crate::request_doc_id_or_derive(file).as_deref());
    Ok(val)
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
) -> Result<(Value, Option<Vec<u8>>), String> {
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
    let overwrite = opt_bool(args, "overwrite", false);
    let return_base64 = opt_bool(args, "return_base64", false);

    let out_kind = if split_frames {
        OutputTargetKind::Directory
    } else {
        OutputTargetKind::File
    };
    policy::validate_mcp_output_path(out, out_kind, &[file], config)?;

    if split_frames {
        let export_pdf = match opt_str(args, "format")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("jpg") | Some("jpeg") => false,
            Some("pdf") => true,
            Some(other) => {
                return Err(format!(
                    "InvalidFormat: split_frames supports 'format' jpg|jpeg|pdf (got '{other}')"
                ));
            }
        };
        let res = split_frames_export_with_shx_rs(
            file,
            out,
            layout,
            !no_rotate,
            theme,
            max_px,
            max_kb,
            export_pdf,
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

    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());
    let (outcome, labels) = render_file_with_labels_opts(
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
        layers_opt,
        labels_out_path,
        overwrite,
    )?;

    let mut val = serde_json::to_value(&outcome)
        .map_err(|e| format!("Failed serializing render result: {e}"))?;

    if let Some(lo) = labels {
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
            .map_err(|e| format!("Failed reading rendered image '{}': {e}", outcome.out_path))?;
        Some(bytes)
    } else {
        None
    };

    Ok((val, img_bytes))
}

fn tool_cad_svg(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 1600).clamp(8, 4096);
    let ctb = opt_str(args, "ctb");
    let resolved_bbox = resolve_bbox_or_norm_cached(args, file, layout, !no_rotate)?;
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    let res = export_svg_with_font(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        resolved_bbox,
        max_px,
        ctb,
        layers_opt,
        opt_str(args, "font"),
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing SVG result: {e}"))
}

fn tool_cad_pdf(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let ctb = opt_str(args, "ctb");
    let grid = opt_bool(args, "grid", false);
    let font = opt_str(args, "font");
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
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    if split_frames {
        let res = split_frames_export_rs(
            file, out, layout, !no_rotate, theme, 1200, 150, true, ctb, font, grid,
        )?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing split-frames PDF result: {e}"));
    }

    let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?;
    let res = export_pdf_options(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        bbox,
        font,
        ctb,
        grid,
        layers_opt,
        opt_bool(args, "plot", false),
        opt_str(args, "stb_layers"),
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing PDF result: {e}"))
}

fn tool_cad_render(
    args: &Value,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), String> {
    if args.get("stb_layers").filter(|v| !v.is_null()).is_some() && !opt_bool(args, "plot", false) {
        return Err("InvalidArgs: stb_layers requires plot".into());
    }
    if opt_bool(args, "plot", false)
        && (!req_str(args, "out")?.to_ascii_lowercase().ends_with(".pdf")
            || ["preview", "tiles", "split_frames"]
                .iter()
                .any(|k| opt_bool(args, k, false))
            || args.get("source").filter(|v| !v.is_null()).is_some()
            || args.get("export_cad_dir").filter(|v| !v.is_null()).is_some())
    {
        return Err("InvalidArgs: plot requires full layout PDF output".into());
    }
    let file = req_str(args, "file")?;
    crate::with_request_snapshot(file, || -> Result<(Value, Option<Vec<u8>>), String> {
        if args.get("source").filter(|v| !v.is_null()).is_some() {
            let out = req_str(args, "out")?;
            policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
            let mut result = source_action(args, crate::scene_ir::source::Action::Render {
                out, max_px: opt_u32(args,"max_px",1200),
            })?;
            crate::doc_identity::attach_agent_fields(&mut result, crate::request_doc_id_or_derive(file).as_deref());
            return Ok((result,None));
        }
        let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
        let save_context = opt_bool(args, "save_context", false);
        let (source_file, pack) =
            v7_bridge::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
        let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);

        let (mut val, img_bytes) = if opt_bool(args, "preview", false) {
            let out = req_str(args, "out")?;
            policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
            let res = crate::rich_ir::explode_bridge::extract_dwg_preview_file(file, out)?;
            (
                serde_json::to_value(&res).map_err(|e| format!("SerializeError: {e}"))?,
                None,
            )
        } else if opt_bool(args, "tiles", false) {
            let out_dir = opt_str(args, "out")
                .or_else(|| opt_str(args, "out_dir"))
                .ok_or_else(|| "InvalidArgs: missing required string argument 'out'".to_string())?;
            (run_tile_tool_with_out(args, out_dir, config)?, None)
        } else if let Some(export_cad_dir) = opt_str(args, "export_cad_dir") {
            let layout = opt_str(args, "layout").unwrap_or("auto");
            let no_rotate = opt_bool(args, "no_rotate", false);
            let split_frames = opt_bool(args, "split_frames", false);
            let out = opt_str(args, "out");
            let out_is_pdf = out
                .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
                .map(|e| e.eq_ignore_ascii_case("pdf"))
                .unwrap_or(false);
            let exp_dir = opt_str(args, "export_dir")
                .or_else(|| if split_frames && !out_is_pdf { out } else { None });
            let exp_pdf = opt_str(args, "export_pdf")
                .or_else(|| if out_is_pdf { out } else { None });
            policy::validate_mcp_output_path(export_cad_dir, OutputTargetKind::Directory, &[file], config)?;
            if let Some(d) = exp_dir {
                policy::validate_mcp_output_path(d, OutputTargetKind::Directory, &[file], config)?;
            }
            if let Some(p) = exp_pdf {
                policy::validate_mcp_output_path(p, OutputTargetKind::File, &[file], config)?;
            }
            let cad_format = opt_str(args, "cad_format").unwrap_or("dwg");
            let theme = opt_str(args, "theme").unwrap_or("color");
            let max_px = opt_u32(args, "max_px", 1200).clamp(8, 4096);
            let max_kb = opt_usize(args, "max_kb", 100);
            let ctb = opt_str(args, "ctb");
            let font = opt_str(args, "font");
            let grid = opt_bool(args, "grid", false);
            let res = export_frames_unified_with_cad_rs(
                file,
                layout,
                !no_rotate,
                exp_dir,
                exp_pdf,
                Some(export_cad_dir),
                cad_format,
                theme,
                max_px,
                max_kb,
                ctb,
                font,
                grid,
            )?;
            (
                serde_json::to_value(&res)
                    .map_err(|e| format!("Failed serializing split-frames CAD: {e}"))?,
                None,
            )
        } else if opt_bool(args, "split_frames", false) {
            let out = req_str(args, "out")?;
            let ext = Path::new(out)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("pdf" | "jpg" | "jpeg" | "png" | "svg" | "glb")) {
                return Err(format!(
                    "InvalidArgs: split_frames expects 'out' to be an output directory, not a file path '{out}'; pass an output directory and format='pdf' for per-frame PDFs and <out>/frames_all.pdf"
                ));
            }
            tool_cad_crop(args, config)?
        } else {
            let out = req_str(args, "out")?;
            let ext = Path::new(out)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            match ext.as_deref() {
                Some("pdf") | Some("svg") | Some("glb") if opt_str(args, "format").is_some() => {
                    return Err(
                        "InvalidFormat: 'format' (png/jpg/jpeg) only applies to raster render output; omit it for .pdf/.svg/.glb"
                            .to_string(),
                    );
                }
                Some("glb") => {
                    policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
                    let chord_tol = args.get("chord_tol").and_then(|v| v.as_f64());
                    let close_gaps = args.get("close_gaps").and_then(|v| v.as_f64());
                    let res = crate::rich_ir::explode_bridge::export_document_glb_file(
                        file,
                        out,
                        chord_tol,
                        close_gaps,
                    )?;
                    (
                        serde_json::to_value(&res).map_err(|e| format!("SerializeError: {e}"))?,
                        None,
                    )
                }
                Some("pdf") => (tool_cad_pdf(args, config)?, None),
                Some("svg") => (tool_cad_svg(args, config)?, None),
                _ => {
                    // Honor an explicit raster format: rewrite the output
                    // extension so it matches the encoded bytes instead of
                    // silently ignoring `format`.
                    match opt_str(args, "format") {
                        Some(format) => {
                            policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
                            let resolved = resolve_raster_out_path(out, Some(format))?;
                            let mut adjusted = args.clone();
                            adjusted["out"] = json!(resolved);
                            tool_cad_crop(&adjusted, config)?
                        }
                        None => tool_cad_crop(args, config)?,
                    }
                }
            }
        };

        if let Ok(cached) = load_cad_doc_cached(file) {
            v7_bridge::enrich_response(
                &mut val, VerbKind::Render, &cached.doc, false, source_file.as_deref(), &pack,
            );
        }
        v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
        crate::doc_identity::attach_agent_fields(&mut val, crate::request_doc_id_or_derive(file).as_deref());
        Ok((val, img_bytes))
    })
}

fn tool_cad_frames(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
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
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing frames result: {e}"))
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
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing frames export: {e}"))
    }
}

fn tool_cad_batch(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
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
            .map_err(|e| format!("Failed serializing batch catalog result: {e}"))
    }
}

fn tool_cad_audit(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    if opt_bool(args, "line_faces", false) && (layout.eq_ignore_ascii_case("all")
        || Path::new(file).is_dir() || v7_bridge::is_dst_path(Path::new(file))) {
        return Err("InvalidArgs: line_faces requires one drawing and a single layout".into());
    }
    let no_rotate = opt_bool(args, "no_rotate", false);
    let raw_domain = opt_str(args, "domain").unwrap_or("core");
    crate::error_classify::validate_domain(raw_domain)?;
    let with_axes = opt_bool(args, "with_axes", false);
    let max_anomalies = opt_usize(args, "max_anomalies", DEFAULT_AUDIT_MAX_ANOMALIES).max(1);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());
    let standards = opt_str(args, "standards");
    let layer_state = opt_str(args, "layer_state");
    let lisp_expr = opt_str(args, "lisp");
    let accore_plugin = opt_str(args, "accore_plugin");
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack_readonly(Path::new(file), context_arg.as_deref())?;
    let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);

    if Path::new(file).is_dir() || v7_bridge::is_dst_path(Path::new(file)) {
        let opts = crate::project_audit::ProjectAuditOptions {
            recursive: opt_bool(args, "recursive", true),
            max_files: args.get("max_files").and_then(|v| v.as_u64()).map(|n| n as usize),
        };
        let mut val = v7_bridge::audit_project_graph_path(Path::new(file), &opts)?;
        if let Some(ctx_v) = v7_bridge::build_context_applied_json(source_file.as_deref(), &pack) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("context_applied".into(), ctx_v);
            }
        }
        v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
        crate::doc_identity::attach_agent_fields(&mut val, None);
        return Ok(val);
    }

    crate::with_request_snapshot(file, || -> Result<Value, String> {
        let domain = v7_bridge::resolve_audit_domain(raw_domain, &pack);
        let mut layers = opt_string_list(args, "layers");
        if layers.is_empty() {
            layers = opt_string_list(args, "layer");
        }

        if layout.eq_ignore_ascii_case("all") {
            let layout_names = list_target_layouts_for_all_file(file)?;
            let mut layouts_data = Vec::with_capacity(layout_names.len());
            let mut total_dims = 0usize;
            let mut total_anomalies = 0usize;
            let mut total_anchor_anomalies = 0usize;
            let mut total_chain_anomalies = 0usize;
            for lay in &layout_names {
                let bbox_filter = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let (res, health) =
                    audit_with_health(file, lay, !no_rotate, bbox_filter, &layers, gap_tol)?;
                let health_val = serde_json::to_value(&health)
                    .map_err(|e| format!("Failed serializing health result: {e}"))?;
                total_dims += res.total_dims;
                total_anomalies += res.dim_anomalies.len();
                total_anchor_anomalies += res.dim_anchor_anomalies_total;
                total_chain_anomalies += res.dim_chain_anomalies_total;
                let mut val = serde_json::to_value(&res)
                    .map_err(|e| format!("Failed serializing audit result: {e}"))?;
                let mut aec_grid = None;
                if let Some(obj) = val.as_object_mut() {
                    let (dim_anomalies_total, dim_anomalies_truncated) =
                        truncate_json_array(obj.get_mut("dim_anomalies"), max_anomalies);
                    obj.insert("dim_anomalies_total".into(), json!(dim_anomalies_total));
                    obj.insert(
                        "dim_anomalies_truncated".into(),
                        json!(dim_anomalies_truncated),
                    );
                    let (_, anchor_trunc) =
                        truncate_json_array(obj.get_mut("dim_anchor_anomalies"), max_anomalies);
                    obj.insert(
                        "dim_anchor_anomalies_truncated".into(),
                        json!(res.dim_anchor_anomalies_truncated || anchor_trunc),
                    );
                    let (_, chain_trunc) =
                        truncate_json_array(obj.get_mut("dim_chain_anomalies"), max_anomalies);
                    obj.insert(
                        "dim_chain_anomalies_truncated".into(),
                        json!(res.dim_chain_anomalies_truncated || chain_trunc),
                    );
                    obj.insert("domain".into(), json!(domain));
                    obj.insert("health".into(), health_val);
                    aec_grid = enrich_audit_json_with_domain_filtered_returning_grid(
                        obj, file, lay, !no_rotate, domain, bbox_filter, &layers,
                    )?;
                }
                if with_axes {
                    if let Some(ref grid) = aec_grid {
                        attach_axis_locations_with_grid(&mut val, grid);
                    } else {
                        attach_axis_locations_to_json(&mut val, file, lay, !no_rotate)?;
                    }
                }
                layouts_data.push(val);
            }
            let mut out_val = json!({
                "ok": true,
                "multi_layout": true,
                "active_layout": "all",
                "layout_count": layouts_data.len(),
                "domain": domain,
                "total_dims": total_dims,
                "dim_anomalies_total": total_anomalies,
                "dim_anchor_anomalies_total": total_anchor_anomalies,
                "dim_chain_anomalies_total": total_chain_anomalies,
                "layouts_data": layouts_data,
            });
            if let Ok(cached) = load_cad_doc_cached(file) {
                let snap = out_val.clone();
                if let Some(obj) = out_val.as_object_mut() {
                    v7_bridge::attach_audit_native_enrichments_with_plugin(
                        obj,
                        &cached.doc,
                        Some(Path::new(file)),
                        standards,
                        layer_state,
                        lisp_expr,
                        accore_plugin,
                    )?;
                    v7_bridge::attach_elicitation_and_context(
                        obj,
                        VerbKind::Audit,
                        &cached.doc,
                        Some(&snap),
                        None,
                        source_file.as_deref(),
                        &pack,
                        None,
                    );
                }
            }
            v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut out_val))?;
            crate::doc_identity::attach_agent_fields(&mut out_val, crate::request_doc_id_or_derive(file).as_deref());
            return Ok(out_val);
        }

        let norm_layout: String = if layout.eq_ignore_ascii_case("auto") {
            let cached = load_cad_doc_cached(file)?;
            let ls = crate::build_layer_states(&cached.doc);
            crate::resolve_measure_layout_with_reason(&cached.doc, layout, &ls)?.0
        } else {
            layout.to_string()
        };
        let bbox_filter = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?
            .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

        let (res, health) =
            audit_with_health(file, layout, !no_rotate, bbox_filter, &layers, gap_tol)?;
        let eff_audit_layout = res.active_layout.as_str();
        let health_val = serde_json::to_value(&health)
            .map_err(|e| format!("Failed serializing health result: {e}"))?;

        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing audit result: {e}"))?;
        let mut aec_grid = None;
        if let Some(obj) = val.as_object_mut() {
            let (dim_anomalies_total, dim_anomalies_truncated) =
                truncate_json_array(obj.get_mut("dim_anomalies"), max_anomalies);
            obj.insert("dim_anomalies_total".into(), json!(dim_anomalies_total));
            obj.insert(
                "dim_anomalies_truncated".into(),
                json!(dim_anomalies_truncated),
            );
            let (_, anchor_trunc) =
                truncate_json_array(obj.get_mut("dim_anchor_anomalies"), max_anomalies);
            obj.insert(
                "dim_anchor_anomalies_truncated".into(),
                json!(res.dim_anchor_anomalies_truncated || anchor_trunc),
            );
            let (_, chain_trunc) =
                truncate_json_array(obj.get_mut("dim_chain_anomalies"), max_anomalies);
            obj.insert(
                "dim_chain_anomalies_truncated".into(),
                json!(res.dim_chain_anomalies_truncated || chain_trunc),
            );
            obj.insert("domain".into(), json!(domain));
            obj.insert("health".into(), health_val);
            aec_grid = enrich_audit_json_with_domain_filtered_returning_grid(
                obj,
                file,
                eff_audit_layout,
                !no_rotate,
                domain,
                bbox_filter,
                &layers,
            )?;
            let cached = load_cad_doc_cached(file)?;
            v7_bridge::attach_audit_native_enrichments_with_plugin(
                obj,
                &cached.doc,
                Some(Path::new(file)),
                standards,
                layer_state,
                lisp_expr,
                accore_plugin,
            )?;
            let snap = Value::Object(obj.clone());
            v7_bridge::attach_elicitation_and_context(
                obj,
                VerbKind::Audit,
                &cached.doc,
                Some(&snap),
                None,
                source_file.as_deref(),
                &pack,
                None,
            );
        }
        if with_axes {
            if let Some(ref grid) = aec_grid {
                attach_axis_locations_with_grid(&mut val, grid);
            } else {
                attach_axis_locations_to_json(&mut val, file, eff_audit_layout, !no_rotate)?;
            }
        }
        if opt_bool(args, "line_faces", false) {
            let scene = crate::scene_ir::load_or_build_scene_with_rotate(file, eff_audit_layout, !no_rotate)?;
            val["line_faces"] = crate::scene_ir::line_faces::report(
                &scene, &layers, bbox_filter, &Default::default(),
            )?;
        }
        v7_bridge::finalize_saved_context_in_json(Path::new(file), &pack, save_context, Some(&mut val))?;
        crate::doc_identity::attach_agent_fields(&mut val, crate::request_doc_id_or_derive(file).as_deref());
        Ok(val)
    })
}

fn tool_cad_axes(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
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
                    _ => return Err("InvalidPoint: expected finite [x, y] numbers".to_string()),
                }
            } else {
                return Err("InvalidPoint: expected [x, y] array of length 2".to_string());
            }
        } else {
            return Err("InvalidPoint: expected 'x,y' string or [x, y] array".to_string());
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

fn tool_cad_cross_check(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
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

fn tool_cad_overlay_check(args: &Value) -> Result<Value, String> {
    let files = opt_path_list(args, "files")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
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

fn tool_cad_pmi(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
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

fn tool_cad_diff(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    let file_a = req_str(args, "file_a")?;
    let file_b = req_str(args, "file_b")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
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
) -> Result<Value, String> {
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

    let res = generate_tiles_with_opts_and_layers_rs(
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
        &gcps,
        layers_opt,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing tile result: {e}"))
}

fn tool_cad_tile(args: &Value, config: &McpServerConfig) -> Result<Value, String> {
    let out_dir = opt_str(args, "out_dir")
        .or_else(|| opt_str(args, "out"))
        .ok_or_else(|| "InvalidArgs: missing required string argument 'out_dir'".to_string())?;
    run_tile_tool_with_out(args, out_dir, config)
}

fn tool_cad_health(args: &Value) -> Result<Value, String> {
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

fn tool_cad_annotate(args: &Value, config: &McpServerConfig) -> Result<Value, output::ToolFailure> {
    let published = std::cell::Cell::new(false);
    annotate_inner(args, config, &published).map_err(|m| output::ToolFailure {
        message: m,
        executed: Some(published.get()),
    })
}

/// `published` turns true once the reviewed drawing is published, so that a later
/// failure (such as saving the context) reports the call as executed. Create and edit
/// publish only on success, so their failures leave it false.
fn annotate_inner(
    args: &Value,
    config: &McpServerConfig,
    published: &std::cell::Cell<bool>,
) -> Result<Value, String> {
    let out = req_str(args, "out")?;
    let non_null_count = args
        .as_object()
        .map(|obj| obj.iter().filter(|(_, v)| !v.is_null()).count());
    if let Some(spec) = args.get("create").filter(|v| !v.is_null()) {
        if non_null_count != Some(2) {
            return Err("InvalidArgs: create accepts only create and out, without a source file or review options".into());
        }
        policy::validate_mcp_output_path(out, OutputTargetKind::File, &[], config)?;
        return crate::drawing::create(spec, out);
    }
    let file = req_str(args, "file")?;
    if let Some(spec) = args.get("edit").filter(|v| !v.is_null()) {
        if non_null_count != Some(3) {
            return Err("InvalidArgs: edit accepts only file, edit and out".into());
        }
        policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
        return crate::drawing::edit(file, spec, out);
    }
    policy::validate_mcp_output_path(out, OutputTargetKind::File, &[file], config)?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let include_audit = opt_bool(args, "include_audit", false);
    let allow_lossy_dwg = opt_bool(args, "allow_lossy_dwg", false);
    let strict_lossless = opt_bool(args, "strict_lossless", false);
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
    fn test_mcp_tools_list_defaults_to_seven_core_tools() {
        let raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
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
        let raw_core_tools = handle_mcp_message(r#"{"jsonrpc":"2.0","id":30,"method":"tools/list"}"#)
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
            .as_deref()
            .is_some_and(|m| m.contains("--norm expects normalized [0.0..1.0] fractions")));
        assert_eq!(
            classify_mcp_error(err.as_deref().unwrap_or("")),
            "INVALID_BBOX"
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
}
