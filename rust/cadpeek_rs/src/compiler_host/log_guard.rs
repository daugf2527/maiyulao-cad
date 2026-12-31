//! Rate-limited execution-step + data-flow tracing and console log compression
//! for the in-process CAD JS/TS compiler host (`compiler_host`).

use cad_vm::{VmError, VmPhaseTelemetry};
use serde_json::{Map, Value};
use std::collections::HashMap;

const MAX_LOG_LINE_CHARS: usize = 240;
const LINE_HEAD_CHARS: usize = 170;
const LINE_TAIL_CHARS: usize = 40;
const MAX_LOG_ENTRIES: usize = 16;
const HEAD_LOG_ENTRIES: usize = 12;
const TAIL_LOG_ENTRIES: usize = 3;
const MAX_LOG_TOTAL_BYTES: usize = 2048;

const MAX_ARG_LABEL_CHARS: usize = 24;
const MAX_STEP_CHARS: usize = 96;
const MAX_CHECKPOINT_ENTRIES: usize = 12;
const MAX_ENTRIES_PER_OP: usize = 2;
const MAX_TRACE_TOTAL_BYTES: usize = 900;

/// Result of compressing raw VM `console.*` output into a context-safe payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CompressedLogs {
    pub logs: Vec<String>,
    pub raw_total: usize,
    pub omitted_entries: usize,
    pub any_truncated: bool,
}

/// One run of adjacent console records that are byte-identical in their raw
/// form (the VM's `[warn] ` / `[error] ` level prefix included).
///
/// Identity is decided on the raw record *before* any display transformation;
/// `preview` is only the bounded, single-line rendering of that record. Two
/// different records may share a preview (long-line head/tail elision, newline
/// normalization), so a preview is never used as a fold key.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LogRun {
    preview: String,
    count: usize,
}

impl LogRun {
    fn render(&self) -> String {
        Self::with_count(self.preview.clone(), self.count)
    }

    /// Shrink only the preview; the repeat marker is part of the record's
    /// accounting and must survive any display truncation.
    fn render_truncated(&self, max_preview_chars: usize) -> String {
        Self::with_count(truncate_chars(&self.preview, max_preview_chars), self.count)
    }

    fn with_count(preview: String, count: usize) -> String {
        if count > 1 {
            format!("{preview} [x{count}]")
        } else {
            preview
        }
    }
}

/// Fold adjacent raw records by exact equality, then build a preview once per run.
///
/// Only the previous raw record is kept, as a borrow of `raw_logs`; no second
/// copy of the original text is held.
fn fold_raw_log_runs(raw_logs: &[String]) -> (Vec<LogRun>, bool) {
    let mut runs: Vec<LogRun> = Vec::new();
    let mut prev_raw: Option<&str> = None;
    let mut any_truncated = false;
    for raw in raw_logs {
        let raw = raw.as_str();
        if prev_raw == Some(raw) {
            if let Some(run) = runs.last_mut() {
                run.count = run.count.saturating_add(1);
                continue;
            }
        }
        let (preview, truncated) = compress_log_line(raw);
        any_truncated |= truncated;
        runs.push(LogRun { preview, count: 1 });
        prev_raw = Some(raw);
    }
    (runs, any_truncated)
}

/// Compress, deduplicate, and bound `console.log`/`warn`/`error` lines.
///
/// Guarantees:
/// - Only adjacent records that are byte-identical in raw form (level prefix
///   included) fold into `"{preview} [x{count}]"`. Distinct records whose
///   previews happen to coincide stay separate entries without a repeat marker.
/// - Per-line char length compression is UTF-8 char-boundary safe (`.chars()`)
///   and happens after folding, purely for display.
/// - Total entries capped at `<= 16` (12 head + omission marker + 3 tail).
/// - Serialized JSON byte size capped at `<= 2048` bytes.
pub(super) fn compress_console_logs(raw_logs: &[String]) -> CompressedLogs {
    let raw_total = raw_logs.len();
    if raw_total == 0 {
        return CompressedLogs {
            logs: Vec::new(),
            raw_total: 0,
            omitted_entries: 0,
            any_truncated: false,
        };
    }

    let (runs, mut any_truncated) = fold_raw_log_runs(raw_logs);

    if runs.len() <= MAX_LOG_ENTRIES {
        let rendered: Vec<String> = runs.iter().map(LogRun::render).collect();
        if serialized_json_bytes(&rendered) <= MAX_LOG_TOTAL_BYTES {
            return CompressedLogs {
                logs: rendered,
                raw_total,
                omitted_entries: 0,
                any_truncated,
            };
        }
    }

    let (mut head, mut tail, mut omitted) = if runs.len() > MAX_LOG_ENTRIES {
        let h = runs[..HEAD_LOG_ENTRIES].to_vec();
        let t = runs[runs.len().saturating_sub(TAIL_LOG_ENTRIES)..].to_vec();
        let om = runs.len().saturating_sub(HEAD_LOG_ENTRIES + TAIL_LOG_ENTRIES);
        (h, t, om)
    } else {
        let split_tail = if runs.len() >= 4 {
            TAIL_LOG_ENTRIES
        } else if runs.len() >= 2 {
            1
        } else {
            0
        };
        let head_len = runs.len().saturating_sub(split_tail);
        (runs[..head_len].to_vec(), runs[head_len..].to_vec(), 0)
    };

    loop {
        let candidate = assemble_log_entries(&head, &tail, omitted, raw_total, None);
        if serialized_json_bytes(&candidate) <= MAX_LOG_TOTAL_BYTES {
            return CompressedLogs {
                logs: candidate,
                raw_total,
                omitted_entries: omitted,
                any_truncated,
            };
        }
        if head.len() > tail.len() && head.len() > 1 {
            head.pop();
            omitted += 1;
        } else if tail.len() > 1 {
            tail.remove(0);
            omitted += 1;
        } else if head.len() > 1 {
            head.pop();
            omitted += 1;
        } else if !tail.is_empty() {
            tail.remove(0);
            omitted += 1;
        } else {
            any_truncated |= !head.is_empty();
            let final_entries = assemble_log_entries(&head, &tail, omitted, raw_total, Some(120));
            return CompressedLogs {
                logs: final_entries,
                raw_total,
                omitted_entries: omitted,
                any_truncated,
            };
        }
    }
}

/// Render kept runs around the omission marker. `first_preview_cap` shrinks the
/// first run's preview (never its repeat marker) as the last-resort byte guard.
fn assemble_log_entries(
    head: &[LogRun],
    tail: &[LogRun],
    omitted: usize,
    raw_total: usize,
    first_preview_cap: Option<usize>,
) -> Vec<String> {
    let cap = head.len() + tail.len() + usize::from(omitted > 0);
    let mut out = Vec::with_capacity(cap);
    for (idx, run) in head.iter().enumerate() {
        match first_preview_cap {
            Some(max_chars) if idx == 0 => out.push(run.render_truncated(max_chars)),
            _ => out.push(run.render()),
        }
    }
    if omitted > 0 {
        out.push(format!(
            "... ({omitted} log entries omitted, {raw_total} total) ..."
        ));
    }
    out.extend(tail.iter().map(LogRun::render));
    out
}

fn sanitize_single_line(raw: &str) -> String {
    if !raw.contains(['\n', '\r']) {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut prev_nl = false;
    for ch in raw.chars() {
        if ch == '\n' || ch == '\r' {
            if !prev_nl {
                out.push(' ');
                prev_nl = true;
            }
        } else {
            prev_nl = false;
            out.push(ch);
        }
    }
    out
}

fn compress_log_line(raw: &str) -> (String, bool) {
    let clean = sanitize_single_line(raw);
    let char_count = clean.chars().count();
    if char_count <= MAX_LOG_LINE_CHARS {
        return (clean, false);
    }
    let head: String = clean.chars().take(LINE_HEAD_CHARS).collect();
    let tail_skip = char_count.saturating_sub(LINE_TAIL_CHARS);
    let tail: String = clean.chars().skip(tail_skip).collect();
    let omitted = char_count.saturating_sub(LINE_HEAD_CHARS + LINE_TAIL_CHARS);
    (format!("{head} ...(+{omitted} chars)... {tail}"), true)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let prefix: String = s.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

fn serialized_json_bytes(items: &[String]) -> usize {
    serde_json::to_string(items).map_or(usize::MAX, |s| s.len())
}

fn compact_basename_limit(raw_path: &str, max_chars: usize) -> String {
    let trimmed = raw_path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    truncate_chars(base, max_chars)
}

fn compact_basename(raw_path: &str) -> String {
    compact_basename_limit(raw_path, MAX_ARG_LABEL_CHARS)
}

fn arg_basename(args: &[Value], idx: usize) -> String {
    args.get(idx)
        .and_then(Value::as_str)
        .map(compact_basename)
        .unwrap_or_default()
}

fn arg_basename_limit(args: &[Value], idx: usize, max_chars: usize) -> String {
    args.get(idx)
        .and_then(Value::as_str)
        .map(|s| compact_basename_limit(s, max_chars))
        .unwrap_or_default()
}

fn compact_list_val(v: &Value, max_chars: usize) -> String {
    match v {
        Value::String(s) => truncate_chars(s.trim(), max_chars),
        Value::Array(arr) => {
            let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            truncate_chars(&joined.join("|"), max_chars)
        }
        _ => String::new(),
    }
}

fn format_query_filters(opts: Option<&Map<String, Value>>) -> String {
    let Some(o) = opts else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(v) = o.get("layer").or_else(|| o.get("layers")) {
        let s = compact_list_val(v, 14);
        if !s.is_empty() {
            parts.push(format!("layer={s}"));
        }
    }
    if let Some(v) = o.get("type").or_else(|| o.get("types")) {
        let s = compact_list_val(v, 12);
        if !s.is_empty() {
            parts.push(format!("type={s}"));
        }
    }
    if let Some(s) = o
        .get("block")
        .or_else(|| o.get("block_name"))
        .and_then(Value::as_str)
    {
        if !s.trim().is_empty() {
            parts.push(format!("block={}", truncate_chars(s.trim(), 14)));
        }
    }
    if let Some(s) = o
        .get("text")
        .or_else(|| o.get("regex"))
        .and_then(Value::as_str)
    {
        if !s.trim().is_empty() {
            parts.push(format!("pat={}", truncate_chars(s.trim(), 10)));
        }
    }
    if o.get("bbox").is_some_and(|v| !v.is_null()) {
        parts.push("bbox".to_owned());
    }
    if o.get("expand_blocks").and_then(Value::as_bool) == Some(false) {
        parts.push("raw=1".to_owned());
    }
    if o.get("include_hidden")
        .or_else(|| o.get("include_hidden_layers"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        parts.push("hid=1".to_owned());
    }
    parts.join(",")
}

/// Structured compact output payload for a single host execution step.
#[derive(Debug, Clone)]
pub(super) enum TraceOutput {
    Text(String),
    Rows {
        rows: usize,
        unit: &'static str,
        extra_label: Option<&'static str>,
        extra_count: usize,
    },
    Inside(bool),
    Err(String),
}

/// One traced host call `(op_key, input_label, output)` ready for folding.
#[derive(Debug, Clone)]
pub(super) struct TraceStep {
    pub op_key: String,
    pub input_label: String,
    pub output: TraceOutput,
}

fn extract_err_tag(err_msg: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<Value>(err_msg) {
        if let Some(code) = parsed.get("code").and_then(Value::as_str) {
            if !code.trim().is_empty() {
                return truncate_chars(code.trim(), 40);
            }
        }
        if let Some(msg) = parsed.get("message").and_then(Value::as_str) {
            return truncate_chars(&sanitize_single_line(msg), 40);
        }
    }
    let trimmed = err_msg.trim();
    if let Some((code, _)) = trimmed.split_once(": ") {
        if code.starts_with("COACH_") {
            return truncate_chars(code, 40);
        }
    }
    truncate_chars(&sanitize_single_line(trimmed), 40)
}

fn summarize_audit_output(val: &Value) -> TraceOutput {
    if val.get("mode").and_then(Value::as_str) == Some("project_graph") {
        let sheets = val.get("sheets_count").and_then(Value::as_u64).unwrap_or(0);
        let dangling = val
            .get("dangling_callouts_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let findings = val
            .get("project_consistency")
            .and_then(|pc| pc.get("findings"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        return TraceOutput::Text(format!(
            "sheets={sheets} dangling={dangling} findings={findings}"
        ));
    }
    if let Some(score) = val
        .get("health")
        .and_then(|h| h.get("score").or_else(|| h.get("health_score")))
        .and_then(Value::as_f64)
    {
        return TraceOutput::Text(format!("score={score:.0}"));
    }
    TraceOutput::Text("ok".to_owned())
}

fn summarize_summary_output(val: &Value) -> TraceOutput {
    let layout = val
        .get("layout")
        .and_then(Value::as_str)
        .unwrap_or("Model");
    let vis = val
        .get("visible_entity_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let hid = val
        .get("hidden_layer_entity_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let layers = val
        .get("layers")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    TraceOutput::Text(format!("{layout} vis={vis} hid={hid} layers={layers}"))
}

fn summarize_rows_output(val: &Value, unit: &'static str, check_overridden: bool) -> TraceOutput {
    let Some(arr) = val.as_array() else {
        return TraceOutput::Text("ok".to_owned());
    };
    let overridden = if check_overridden {
        arr.iter()
            .filter(|item| item.get("is_overridden").and_then(Value::as_bool) == Some(true))
            .count()
    } else {
        0
    };
    TraceOutput::Rows {
        rows: arr.len(),
        unit,
        extra_label: if check_overridden {
            Some("overridden")
        } else {
            None
        },
        extra_count: overridden,
    }
}

fn summarize_inspect_output(val: &Value) -> TraceOutput {
    if val.get("mode").and_then(Value::as_str) == Some("directory") {
        let count = val.get("files_count").and_then(Value::as_u64).unwrap_or(0);
        return TraceOutput::Text(format!("dir files={count}"));
    }
    if let Some(ents) = val
        .get("entity_count")
        .or_else(|| val.get("total_entities"))
        .and_then(Value::as_u64)
    {
        return TraceOutput::Text(format!("ents={ents}"));
    }
    TraceOutput::Text("ok".to_owned())
}

fn summarize_query_output(val: &Value) -> TraceOutput {
    if let Some(arr) = val.get("entities").and_then(Value::as_array) {
        return TraceOutput::Rows {
            rows: arr.len(),
            unit: "rows",
            extra_label: None,
            extra_count: 0,
        };
    }
    if let Some(total) = val.get("total").and_then(Value::as_u64) {
        return TraceOutput::Rows {
            rows: total as usize,
            unit: "rows",
            extra_label: None,
            extra_count: 0,
        };
    }
    TraceOutput::Text("ok".to_owned())
}

fn summarize_measure_output(val: &Value) -> TraceOutput {
    if let Some(arr) = val.get("loops").and_then(Value::as_array) {
        return TraceOutput::Rows {
            rows: arr.len(),
            unit: "loops",
            extra_label: None,
            extra_count: 0,
        };
    }
    TraceOutput::Text("ok".to_owned())
}

fn summarize_module_output(
    method: &str,
    json_out: Option<&Value>,
    open_summary: Option<String>,
    err: Option<&str>,
) -> TraceOutput {
    if let Some(err_msg) = err {
        return TraceOutput::Err(extract_err_tag(err_msg));
    }
    if method == "open" {
        return TraceOutput::Text(open_summary.unwrap_or_else(|| "ok".to_owned()));
    }
    let Some(val) = json_out else {
        return TraceOutput::Text("ok".to_owned());
    };
    match method {
        "audit" => summarize_audit_output(val),
        "inspect" => summarize_inspect_output(val),
        "query" => summarize_query_output(val),
        "measure" => summarize_measure_output(val),
        "solveSketch" => TraceOutput::Text(super::sketch_solver::solve_sketch_summary(val)),
        "offsetPolygon" => {
            let c = val
                .get("contours")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            TraceOutput::Text(format!("contours={c}"))
        }
        "booleanPolygons" => {
            let p = val
                .get("polygons")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            TraceOutput::Text(format!("polys={p}"))
        }
        "layoutLabels" => {
            let free = val
                .get("placed_conflict_free")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let tot = val.get("total").and_then(Value::as_u64).unwrap_or(0);
            TraceOutput::Text(format!("free={free}/{tot}"))
        }
        "exportXlsx" => {
            let sheets = val
                .get("sheet_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let bytes = val
                .get("bytes_written")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            TraceOutput::Text(format!("sheets={sheets},bytes={bytes}"))
        }
        _ => TraceOutput::Text("ok".to_owned()),
    }
}

/// Build an execution-step data-flow trace entry for a `__cad_native` module call.
pub(super) fn build_module_trace(
    method: &str,
    args: &[Value],
    json_out: Option<&Value>,
    open_summary: Option<String>,
    err: Option<&str>,
) -> TraceStep {
    let (op_key, input_label) = match method {
        "open" => {
            let base = arg_basename(args, 0);
            let opts = args.get(1).and_then(Value::as_object);
            let mut parts = vec![base];
            if let Some(o) = opts {
                if let Some(lay) = o.get("layout").and_then(Value::as_str) {
                    if !lay.is_empty() && lay != "auto" {
                        parts.push(format!("layout={}", truncate_chars(lay, 10)));
                    }
                }
                if o.get("include_hidden")
                    .or_else(|| o.get("include_hidden_layers"))
                    .and_then(Value::as_bool)
                    == Some(true)
                {
                    parts.push("hid=1".to_owned());
                }
            }
            ("open", format!("open({})", parts.join(",")))
        }
        "compileDrawing" => {
            let out = arg_basename(args, 1);
            let spec = args.first().and_then(Value::as_object);
            let mut parts = vec![out];
            if let Some(s) = spec {
                if let Some(n) = s.get("layers").and_then(Value::as_array).map(Vec::len) {
                    parts.push(format!("layers={n}"));
                }
                if let Some(n) = s.get("entities").and_then(Value::as_array).map(Vec::len) {
                    parts.push(format!("ents={n}"));
                }
            }
            ("create", format!("create({})", parts.join(",")))
        }
        "commitEdit" => {
            let src = arg_basename_limit(args, 0, 14);
            let out = arg_basename_limit(args, 2, 14);
            let ops = args
                .get(1)
                .and_then(|v| v.get("operations"))
                .and_then(Value::as_array)
                .map(Vec::len);
            let label = match ops {
                Some(n) => format!("edit({src}->{out},ops={n})"),
                None => format!("edit({src}->{out})"),
            };
            ("edit", label)
        }
        "render" => {
            let src = arg_basename_limit(args, 0, 14);
            let out = arg_basename_limit(args, 1, 14);
            ("render", format!("render({src}->{out})"))
        }
        "annotate" => {
            let src = arg_basename_limit(args, 0, 12);
            let out = arg_basename_limit(args, 1, 12);
            let n = args.get(2).and_then(Value::as_array).map_or(0, Vec::len);
            ("annotate", format!("annotate({src}->{out},n={n})"))
        }
        "audit" => ("audit", format!("audit({})", arg_basename(args, 0))),
        "diff" => {
            let a = arg_basename_limit(args, 0, 12);
            let b = arg_basename_limit(args, 1, 12);
            ("diff", format!("diff({a},{b})"))
        }
        "inspect" => ("inspect", format!("inspect({})", arg_basename(args, 0))),
        "query" => {
            let base = arg_basename_limit(args, 0, 14);
            let flt = format_query_filters(args.get(1).and_then(Value::as_object));
            let label = if flt.is_empty() {
                format!("query({base})")
            } else {
                format!("query({base},{flt})")
            };
            ("query", label)
        }
        "measure" => ("measure", format!("measure({})", arg_basename(args, 0))),
        "assertProtected" => {
            let a = arg_basename_limit(args, 0, 12);
            let b = arg_basename_limit(args, 1, 12);
            ("assertProtected", format!("assertProtected({a}->{b})"))
        }
        "solveSketch" => {
            let spec = args.first().and_then(Value::as_object);
            let pts = spec
                .and_then(|o| o.get("points"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let cs = spec
                .and_then(|o| o.get("constraints"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            ("solveSketch", format!("solveSketch(pts={pts},c={cs})"))
        }
        "irCreate" => {
            let units = args
                .first()
                .and_then(Value::as_object)
                .and_then(|o| o.get("units"))
                .and_then(Value::as_str)
                .unwrap_or("mm");
            ("ir.create", format!("ir.create({})", truncate_chars(units, 8)))
        }
        "irLoad" => ("ir.load", "ir.load()".to_owned()),
        "offsetPolygon" => {
            let n = args.first().and_then(Value::as_array).map_or(0, Vec::len);
            let d = args.get(1).and_then(Value::as_f64).unwrap_or(0.0);
            ("offsetPolygon", format!("offsetPolygon(n={n},d={d:.2})"))
        }
        "booleanPolygons" => {
            let op = args.first().and_then(Value::as_str).unwrap_or("op");
            ("booleanPolygons", format!("booleanPolygons({op})"))
        }
        "layoutLabels" => {
            let n = args.first().and_then(Value::as_array).map_or(0, Vec::len);
            let mode = args
                .get(2)
                .and_then(|v| v.get("mode"))
                .and_then(Value::as_str)
                .unwrap_or("interior");
            ("layoutLabels", format!("layoutLabels({mode},n={n})"))
        }
        "exportXlsx" => {
            let out = arg_basename(args, 0);
            let sheets = args
                .get(1)
                .and_then(|v| v.get("sheets"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            ("exportXlsx", format!("exportXlsx({out},sheets={sheets})"))
        }
        other => (other, format!("{other}()")),
    };

    let output = summarize_module_output(method, json_out, open_summary, err);
    TraceStep {
        op_key: op_key.to_owned(),
        input_label,
        output,
    }
}

/// Build an execution-step data-flow trace entry for a `DrawingDoc` handle call.
pub(super) fn build_handle_trace(
    doc_path: Option<&str>,
    method: &str,
    args: &[Value],
    json_out: Option<&Value>,
    err: Option<&str>,
) -> TraceStep {
    let doc_base = doc_path.map(|p| compact_basename_limit(p, 14)).unwrap_or_default();
    let input_label = match method {
        "render" => format!("render({doc_base}->{})", arg_basename_limit(args, 0, 14)),
        "annotate" => {
            let out = arg_basename_limit(args, 0, 12);
            let n = args.get(1).and_then(Value::as_array).map_or(0, Vec::len);
            format!("annotate({doc_base}->{out},n={n})")
        }
        "audit" => format!("audit({doc_base})"),
        "decompileIR" => format!("decompileIR({doc_base})"),
        "pointInLoop" => {
            let flt = format_query_filters(args.get(2).and_then(Value::as_object));
            if flt.is_empty() {
                "pointInLoop".to_owned()
            } else {
                format!("pointInLoop({flt})")
            }
        }
        "entities" | "rawEntities" | "texts" | "dimensions" | "inserts" | "loops" | "segments"
        | "duplicateSegments" | "segmentRelations" | "viewports" | "query" | "measure"
        | "inspect" => {
            let flt = format_query_filters(args.first().and_then(Value::as_object));
            format!("{method}({flt})")
        }
        other => format!("{other}()"),
    };

    let output = if let Some(err_msg) = err {
        TraceOutput::Err(extract_err_tag(err_msg))
    } else if let Some(val) = json_out {
        match method {
            "summary" => summarize_summary_output(val),
            "entities" | "rawEntities" | "texts" | "inserts" | "segments" | "duplicateSegments"
            | "viewports" => {
                summarize_rows_output(val, "rows", false)
            }
            "segmentRelations" => {
                let raw = val.get("raw_len").and_then(Value::as_f64).unwrap_or(0.0);
                let uniq = val.get("unique_len").and_then(Value::as_f64).unwrap_or(0.0);
                let paired = val.get("paired_face_len").and_then(Value::as_f64).unwrap_or(0.0);
                TraceOutput::Text(format!("raw={raw:.1},uniq={uniq:.1},paired={paired:.1}"))
            }
            "dimensions" => summarize_rows_output(val, "rows", true),
            "loops" => summarize_rows_output(val, "loops", false),
            "pointInLoop" => TraceOutput::Inside(
                val.get("inside").and_then(Value::as_bool).unwrap_or(false),
            ),
            "audit" => summarize_audit_output(val),
            "decompileIR" => {
                let n = val
                    .get("nodes")
                    .and_then(Value::as_object)
                    .map_or(0, Map::len);
                TraceOutput::Text(format!("nodes={n}"))
            }
            "inspect" => summarize_inspect_output(val),
            "query" => summarize_query_output(val),
            "measure" => summarize_measure_output(val),
            "offsetPolygon" => {
                let c = val
                    .get("contours")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                TraceOutput::Text(format!("contours={c}"))
            }
            "booleanPolygons" => {
                let p = val
                    .get("polygons")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                TraceOutput::Text(format!("polys={p}"))
            }
            "layoutLabels" => {
                let free = val
                    .get("placed_conflict_free")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tot = val.get("total").and_then(Value::as_u64).unwrap_or(0);
                TraceOutput::Text(format!("free={free}/{tot}"))
            }
            _ => TraceOutput::Text("ok".to_owned()),
        }
    } else {
        TraceOutput::Text("ok".to_owned())
    };

    TraceStep {
        op_key: method.to_owned(),
        input_label,
        output,
    }
}

fn format_compact_kv(obj: &Map<String, Value>, max_chars: usize) -> String {
    let mut parts = Vec::with_capacity(obj.len().min(4));
    for (k, v) in obj.iter().take(4) {
        let val_s = match v {
            Value::Number(n) => n.to_string(),
            Value::String(s) => truncate_chars(s, 8),
            Value::Bool(b) => b.to_string(),
            _ => "...".to_owned(),
        };
        parts.push(format!("{k}={val_s}"));
    }
    if obj.len() > 4 {
        parts.push(format!("+{}", obj.len() - 4));
    }
    truncate_chars(&parts.join(","), max_chars)
}

fn summarize_ir_patch_output(val: &Value) -> TraceOutput {
    let rev = val.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let dirty = val
        .get("dirty_nodes")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let kept = val
        .get("preserved_nodes")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    TraceOutput::Text(format!("rev={rev},dirty={dirty},kept={kept}"))
}

/// Build a compact execution-step trace entry for a `ConstructionIR` handle call.
pub(super) fn build_ir_handle_trace(
    method: &str,
    args: &[Value],
    json_out: Option<&Value>,
    err: Option<&str>,
) -> TraceStep {
    let input_label = match method {
        "param" => {
            let k = args.first().and_then(Value::as_str).unwrap_or("");
            let v = args
                .get(1)
                .and_then(Value::as_f64)
                .map_or_else(String::new, |n| format!("{n}"));
            format!("ir.param({}={})", truncate_chars(k, 14), truncate_chars(&v, 10))
        }
        "setParams" | "patchParams" => {
            let kv = args
                .first()
                .and_then(Value::as_object)
                .map_or_else(String::new, |o| format_compact_kv(o, 28));
            format!("ir.{method}({kv})")
        }
        "addNode" => {
            let id = args
                .first()
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!("ir.addNode({})", truncate_chars(id, 20))
        }
        "removeNode" | "patchNode" => {
            let id = args.first().and_then(Value::as_str).unwrap_or("");
            format!("ir.{method}({})", truncate_chars(id, 20))
        }
        "compileTo" => format!("ir.compileTo({})", arg_basename_limit(args, 0, 20)),
        other => format!("ir.{other}()"),
    };

    let output = if let Some(err_msg) = err {
        TraceOutput::Err(extract_err_tag(err_msg))
    } else if let Some(val) = json_out {
        match method {
            "addNode" | "removeNode" | "evaluate" | "patchParams" | "patchNode" => {
                summarize_ir_patch_output(val)
            }
            "inspect" => {
                let rev = val.get("revision").and_then(Value::as_u64).unwrap_or(0);
                let fc = val.get("feature_count").and_then(Value::as_u64).unwrap_or(0);
                let ents = val
                    .get("total_entities")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                TraceOutput::Text(format!("rev={rev},nodes={fc},ents={ents}"))
            }
            "flatten" => {
                let n = val
                    .get("entities")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                TraceOutput::Text(format!("ents={n}"))
            }
            "compileTo" => match val.get("entities_created").and_then(Value::as_u64) {
                Some(n) => TraceOutput::Text(format!("ok (ents={n})")),
                None => TraceOutput::Text("ok".to_owned()),
            },
            _ => TraceOutput::Text("ok".to_owned()),
        }
    } else {
        TraceOutput::Text("ok".to_owned())
    };

    TraceStep {
        op_key: format!("ir.{method}"),
        input_label,
        output,
    }
}

#[derive(Debug, Clone)]
enum AggregatedOutput {
    Text(String),
    Rows {
        total_rows: usize,
        unit: &'static str,
        extra_label: Option<&'static str>,
        extra_total: usize,
    },
    Inside {
        hits: usize,
    },
    Err(String),
}

impl AggregatedOutput {
    fn from_trace(out: TraceOutput) -> Self {
        match out {
            TraceOutput::Text(s) => Self::Text(s),
            TraceOutput::Rows {
                rows,
                unit,
                extra_label,
                extra_count,
            } => Self::Rows {
                total_rows: rows,
                unit,
                extra_label,
                extra_total: extra_count,
            },
            TraceOutput::Inside(hit) => Self::Inside {
                hits: usize::from(hit),
            },
            TraceOutput::Err(e) => Self::Err(e),
        }
    }

    fn is_err(&self) -> bool {
        matches!(self, Self::Err(_))
    }

    fn merge(&mut self, next: TraceOutput) {
        match (self, next) {
            (
                Self::Rows {
                    total_rows,
                    extra_total,
                    ..
                },
                TraceOutput::Rows {
                    rows, extra_count, ..
                },
            ) => {
                *total_rows = total_rows.saturating_add(rows);
                *extra_total = extra_total.saturating_add(extra_count);
            }
            (Self::Inside { hits }, TraceOutput::Inside(hit)) => {
                *hits = hits.saturating_add(usize::from(hit));
            }
            (Self::Text(cur), TraceOutput::Text(s)) => {
                *cur = s;
            }
            (Self::Err(cur), TraceOutput::Err(e)) => {
                *cur = e;
            }
            (slot, other) => {
                *slot = Self::from_trace(other);
            }
        }
    }

    fn format_output(&self, call_count: usize) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Rows {
                total_rows,
                unit,
                extra_label,
                extra_total,
            } => match extra_label {
                Some(lbl) if *extra_total > 0 => {
                    format!("{total_rows} {unit}({lbl}={extra_total})")
                }
                _ => format!("{total_rows} {unit}"),
            },
            Self::Inside { hits } => {
                if call_count <= 1 {
                    format!("inside={}", *hits > 0)
                } else {
                    format!("inside={hits}")
                }
            }
            Self::Err(e) => format!("ERR:{e}"),
        }
    }
}

#[derive(Debug, Clone)]
struct CheckpointEntry {
    seq: usize,
    op_key: String,
    input_label: String,
    count: usize,
    varied_input: bool,
    output: AggregatedOutput,
}

impl CheckpointEntry {
    fn format_display(&self) -> String {
        let head_raw = if self.varied_input {
            self.op_key
                .strip_prefix("ERR:")
                .unwrap_or(self.op_key.as_str())
        } else {
            self.input_label.as_str()
        };
        let repeat = if self.count > 1 {
            format!(" [x{}]", self.count)
        } else {
            String::new()
        };
        let out_raw = self.output.format_output(self.count);
        let out_budget = if self.output.is_err() { 44 } else { 36 };
        let out = truncate_chars(&out_raw, out_budget);
        let prefix = format!("#{} ", self.seq);
        let reserved = prefix.len() + repeat.len() + 4 + out.chars().count();
        let head_budget = MAX_STEP_CHARS.saturating_sub(reserved).max(12);
        let head = truncate_chars(head_raw, head_budget);
        let line = format!("{prefix}{head}{repeat} -> {out}");
        truncate_chars(&line, MAX_STEP_CHARS)
    }
}

/// Rate-limited, folded execution-step & data-flow trajectory tracker.
#[derive(Debug, Default)]
pub(super) struct CheckpointTracker {
    entries: Vec<CheckpointEntry>,
    op_entry_counts: HashMap<String, usize>,
    suppressed_ops: usize,
    total_calls: usize,
    next_seq: usize,
}

impl CheckpointTracker {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn total_calls(&self) -> usize {
        self.total_calls
    }

    pub(super) fn record_step(&mut self, step: TraceStep) {
        self.total_calls += 1;
        if crate::cad_trace::is_recording_flow() {
            let out_s = AggregatedOutput::from_trace(step.output.clone()).format_output(1);
            crate::cad_trace::record_step(
                &format!("eval.{}", step.op_key),
                &step.input_label,
                &out_s,
            );
        }
        let is_err = matches!(step.output, TraceOutput::Err(_));
        let key = if is_err {
            format!("ERR:{}", step.op_key)
        } else {
            step.op_key
        };

        if let Some(last) = self.entries.last_mut() {
            if last.op_key == key {
                if last.input_label != step.input_label {
                    last.varied_input = true;
                }
                last.count += 1;
                last.output.merge(step.output);
                return;
            }
        }

        let seen = self.op_entry_counts.get(&key).copied().unwrap_or(0);
        if seen >= MAX_ENTRIES_PER_OP {
            if let Some(prev) = self.entries.iter_mut().rev().find(|e| e.op_key == key) {
                if prev.input_label != step.input_label {
                    prev.varied_input = true;
                }
                prev.count += 1;
                prev.output.merge(step.output);
                return;
            }
            self.suppressed_ops += 1;
            return;
        }

        if self.entries.len() >= MAX_CHECKPOINT_ENTRIES {
            if is_err {
                if let Some(dropped) = self.entries.pop() {
                    self.suppressed_ops += dropped.count;
                    if let Some(cnt) = self.op_entry_counts.get_mut(&dropped.op_key) {
                        *cnt = cnt.saturating_sub(1);
                    }
                }
            } else {
                self.suppressed_ops += 1;
                return;
            }
        }

        self.next_seq += 1;
        *self.op_entry_counts.entry(key.clone()).or_insert(0) += 1;
        self.entries.push(CheckpointEntry {
            seq: self.next_seq,
            op_key: key,
            input_label: step.input_label,
            count: 1,
            varied_input: false,
            output: AggregatedOutput::from_trace(step.output),
        });
    }

    /// Render checkpoints bracketed by compact `vm.preflight` / `vm.compile` / `vm.exec`
    /// telemetry steps while preserving existing host `#1/#2/...` numbering and budget caps.
    pub(super) fn render_with_vm_telemetry(
        &self,
        telemetry: Option<&VmPhaseTelemetry>,
        err: Option<&VmError>,
    ) -> Vec<String> {
        if let Some(e) = err {
            if e.code == "PREFLIGHT_ERROR" {
                return vec![format_vm_preflight_err(telemetry)];
            }
            if e.code == "SYNTAX_ERROR" || e.code == "VM_INIT_ERROR" {
                return vec![format_vm_compile_err(telemetry, &e.code)];
            }
        }

        let compile_line = telemetry.map(format_vm_compile_ok);
        let exec_line = match err {
            Some(e) => Some(format_vm_exec_err(telemetry, e)),
            None => telemetry.map(format_vm_exec_ok),
        };

        let mut mid: Vec<(String, usize)> = self
            .entries
            .iter()
            .map(|e| (e.format_display(), e.count))
            .collect();
        let mut suppressed = self.suppressed_ops;
        let bookend_count = usize::from(compile_line.is_some()) + usize::from(exec_line.is_some());
        let max_mid = MAX_CHECKPOINT_ENTRIES.saturating_sub(bookend_count);

        while mid.len() > max_mid || (suppressed > 0 && mid.len() >= max_mid && !mid.is_empty()) {
            if let Some((_, cnt)) = mid.pop() {
                suppressed += cnt;
            } else {
                break;
            }
        }

        loop {
            let out = assemble_vm_trace_items(
                compile_line.as_deref(),
                &mid,
                suppressed,
                exec_line.as_deref(),
            );
            if serialized_json_bytes(&out) <= MAX_TRACE_TOTAL_BYTES || mid.is_empty() {
                return out;
            }
            if let Some((_, cnt)) = mid.pop() {
                suppressed += cnt;
            } else {
                return out;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn render(&self) -> Vec<String> {
        let mut items: Vec<(String, usize, bool)> = self
            .entries
            .iter()
            .map(|e| (e.format_display(), e.count, e.output.is_err()))
            .collect();
        let mut suppressed = self.suppressed_ops;
        let keep_last_err = items.last().is_some_and(|(_, _, is_err)| *is_err);

        let drop_one = |list: &mut Vec<(String, usize, bool)>, keep_err: bool| -> Option<usize> {
            if keep_err && list.len() >= 2 {
                let idx = list.len() - 2;
                Some(list.remove(idx).1)
            } else {
                list.pop().map(|x| x.1)
            }
        };

        if suppressed > 0 && items.len() >= MAX_CHECKPOINT_ENTRIES {
            while items.len() >= MAX_CHECKPOINT_ENTRIES {
                if let Some(dropped_cnt) = drop_one(&mut items, keep_last_err) {
                    suppressed += dropped_cnt;
                } else {
                    break;
                }
            }
        }

        loop {
            let out = assemble_trace_items(&items, suppressed, keep_last_err);
            if serialized_json_bytes(&out) <= MAX_TRACE_TOTAL_BYTES || items.len() <= 1 {
                return out;
            }
            if let Some(dropped_cnt) = drop_one(&mut items, keep_last_err) {
                suppressed += dropped_cnt;
            } else {
                return out;
            }
        }
    }
}

#[cfg(test)]
fn assemble_trace_items(
    items: &[(String, usize, bool)],
    suppressed: usize,
    keep_last_err: bool,
) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len() + usize::from(suppressed > 0));
    if suppressed > 0 && keep_last_err && !items.is_empty() {
        for (text, _, _) in &items[..items.len() - 1] {
            out.push(text.clone());
        }
        out.push(format!("... (+{suppressed} ops)"));
        if let Some((last_text, _, _)) = items.last() {
            out.push(last_text.clone());
        }
    } else {
        for (text, _, _) in items {
            out.push(text.clone());
        }
        if suppressed > 0 {
            out.push(format!("... (+{suppressed} ops)"));
        }
    }
    out
}

fn format_us_ms(us: u64) -> String {
    format!("{}ms", (us.saturating_add(500)) / 1000)
}

fn format_heap_compact(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{}MB", bytes / (1024 * 1024))
    } else if bytes >= 1024 {
        format!("{}KB", bytes / 1024)
    } else {
        format!("{bytes}B")
    }
}

fn format_hot_lines_compact(lines: &[Value]) -> String {
    let mut parts = Vec::with_capacity(lines.len().min(3));
    for item in lines.iter().take(3) {
        let line = item.get("line").and_then(Value::as_u64).unwrap_or(0);
        let ops = item
            .get("instructions")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if line > 0 {
            parts.push(format!("L{line}:{ops}"));
        }
    }
    parts.join(",")
}

fn format_vm_preflight_err(telemetry: Option<&VmPhaseTelemetry>) -> String {
    let (src, ast) = telemetry.map_or((0, 0), |t| (t.source_bytes, t.ast_nodes));
    truncate_chars(
        &format!("vm.preflight(src={src}B,ast={ast}) -> ERR:PREFLIGHT_ERROR"),
        MAX_STEP_CHARS,
    )
}

fn format_vm_compile_err(telemetry: Option<&VmPhaseTelemetry>, code: &str) -> String {
    let src = telemetry.map_or(0, |t| t.source_bytes);
    truncate_chars(
        &format!("vm.compile(src={src}B) -> ERR:{code}"),
        MAX_STEP_CHARS,
    )
}

fn format_vm_compile_ok(t: &VmPhaseTelemetry) -> String {
    truncate_chars(
        &format!(
            "vm.compile(src={}B,fn={},ops={}) -> ok ({})",
            t.source_bytes,
            t.compiled_functions,
            t.compiled_instructions,
            format_us_ms(t.compile_us)
        ),
        MAX_STEP_CHARS,
    )
}

fn format_vm_exec_ok(t: &VmPhaseTelemetry) -> String {
    truncate_chars(
        &format!(
            "vm.exec(ops={},heap={},gc={}) -> ok ({})",
            t.instructions_used,
            format_heap_compact(t.heap_bytes_peak),
            t.gc_runs,
            format_us_ms(t.exec_us)
        ),
        MAX_STEP_CHARS,
    )
}

fn format_vm_exec_err(telemetry: Option<&VmPhaseTelemetry>, err: &VmError) -> String {
    let is_fuel_err = matches!(
        err.code.as_str(),
        "INSTRUCTION_LIMIT" | "INSTRUCTION_BUDGET_EXCEEDED" | "INSTRUCTION_BUDGET_EXHAUSTED"
    );
    let hot_src = if !err.hot_lines.is_empty() {
        err.hot_lines.as_slice()
    } else {
        telemetry.map_or(&[][..], |t| t.hot_lines.as_slice())
    };
    let ops = telemetry.map_or(0, |t| t.instructions_used);
    if is_fuel_err && !hot_src.is_empty() {
        let hot = format_hot_lines_compact(hot_src);
        let head = format!("vm.exec(ops={ops})");
        let line = if hot.is_empty() {
            format!("{head} -> ERR:{}", err.code)
        } else {
            format!("{head} -> ERR:{} hot=[{hot}]", err.code)
        };
        return truncate_chars(&line, MAX_STEP_CHARS);
    }

    let head = match err.location.as_ref().map(|l| l.line) {
        Some(l) if l > 0 => format!("vm.exec@L{l}(ops={ops})"),
        _ => format!("vm.exec(ops={ops})"),
    };
    let clean_msg = sanitize_single_line(err.message.trim());
    let tag = if !err.code.is_empty()
        && err.code != "RUNTIME_ERROR"
        && err.code != "HOST_ERROR"
        && err.code != err.name.to_ascii_uppercase()
    {
        if clean_msg.is_empty() {
            err.code.clone()
        } else {
            format!("{}: {}", err.code, clean_msg)
        }
    } else if !err.name.is_empty() && !clean_msg.is_empty() {
        format!("{}: {}", err.name, clean_msg)
    } else if !clean_msg.is_empty() {
        clean_msg
    } else {
        err.code.clone()
    };
    truncate_chars(&format!("{head} -> ERR:{}", truncate_chars(&tag, 48)), MAX_STEP_CHARS)
}

fn assemble_vm_trace_items(
    compile_line: Option<&str>,
    mid: &[(String, usize)],
    suppressed: usize,
    exec_line: Option<&str>,
) -> Vec<String> {
    let cap = mid.len()
        + usize::from(compile_line.is_some())
        + usize::from(suppressed > 0)
        + usize::from(exec_line.is_some());
    let mut out = Vec::with_capacity(cap);
    if let Some(c) = compile_line {
        out.push(c.to_owned());
    }
    for (text, _) in mid {
        out.push(text.clone());
    }
    if suppressed > 0 {
        out.push(format!("... (+{suppressed} ops)"));
    }
    if let Some(e) = exec_line {
        out.push(e.to_owned());
    }
    out
}

/// Record VM lifecycle telemetry steps (`vm.preflight`, `vm.compile`, `vm.exec`) into
/// `crate::cad_trace` when flow tracing is active.
pub(super) fn record_vm_phase_traces(
    telemetry: Option<&VmPhaseTelemetry>,
    err: Option<&VmError>,
) {
    if !crate::cad_trace::is_recording_flow() {
        return;
    }
    let Some(t) = telemetry else {
        return;
    };
    let preflight_in = format!("src={}B,ast={}", t.source_bytes, t.ast_nodes);
    if let Some(e) = err {
        if e.code == "PREFLIGHT_ERROR" {
            crate::cad_trace::record_step("vm.preflight", &preflight_in, "ERR:PREFLIGHT_ERROR");
            return;
        }
    }
    let preflight_out = if t.preflight_warnings.is_empty() {
        format!("ok ({})", format_us_ms(t.preflight_us))
    } else {
        format!(
            "ok (warn={}, {})",
            t.preflight_warnings.len(),
            format_us_ms(t.preflight_us)
        )
    };
    crate::cad_trace::record_step("vm.preflight", &preflight_in, &preflight_out);

    if let Some(e) = err {
        if e.code == "SYNTAX_ERROR" || e.code == "VM_INIT_ERROR" {
            crate::cad_trace::record_step(
                "vm.compile",
                &format!("src={}B", t.source_bytes),
                &format!("ERR:{}", e.code),
            );
            return;
        }
    }
    crate::cad_trace::record_step(
        "vm.compile",
        &format!(
            "src={}B,fn={},ops={}",
            t.source_bytes, t.compiled_functions, t.compiled_instructions
        ),
        &format!("ok ({})", format_us_ms(t.compile_us)),
    );

    let exec_in = format!(
        "ops={},heap={},gc={}",
        t.instructions_used,
        format_heap_compact(t.heap_bytes_peak),
        t.gc_runs
    );
    match err {
        None => crate::cad_trace::record_step(
            "vm.exec",
            &exec_in,
            &format!("ok ({})", format_us_ms(t.exec_us)),
        ),
        Some(e) => {
            let hot_src = if !e.hot_lines.is_empty() {
                e.hot_lines.as_slice()
            } else {
                t.hot_lines.as_slice()
            };
            let hot = format_hot_lines_compact(hot_src);
            let out = if hot.is_empty() {
                format!("ERR:{}", e.code)
            } else {
                format!("ERR:{} hot=[{hot}]", e.code)
            };
            crate::cad_trace::record_step("vm.exec", &exec_in, &out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn short_single_log_is_preserved_verbatim() {
        let out = compress_console_logs(&["hello".to_owned()]);
        assert_eq!(out.logs, vec!["hello".to_owned()]);
        assert_eq!(out.raw_total, 1);
        assert_eq!(out.omitted_entries, 0);
        assert!(!out.any_truncated);
    }

    #[test]
    fn duplicate_loop_and_multibyte_line_compression_are_safe() {
        let repeated = vec!["step".to_owned(); 500];
        let out = compress_console_logs(&repeated);
        assert_eq!(out.logs, vec!["step [x500]".to_owned()]);
        assert_eq!(out.raw_total, 500);
        assert_eq!(out.omitted_entries, 0);

        let multibyte = "\u{4E2D}\u{6587}Wall_".repeat(300);
        let mut mixed = vec![multibyte];
        for i in 0..100 {
            mixed.push(format!("row-{i}"));
        }
        let res = compress_console_logs(&mixed);
        assert!(res.any_truncated);
        assert!(res.logs.len() <= MAX_LOG_ENTRIES);
        assert!(serialized_json_bytes(&res.logs) <= MAX_LOG_TOTAL_BYTES);
        assert!(res.logs[0].chars().count() <= 260);
        assert!(res.logs[0].contains("...(+"));
    }

    /// Issue #887 reproduction: a long line whose only difference sits in the
    /// elided middle (180 head chars + id + 120 tail chars, 91 chars elided).
    fn long_line_with_middle(id: &str) -> String {
        format!("{}{id}{}", "x".repeat(180), "y".repeat(120))
    }

    fn kept_entries(out: &CompressedLogs) -> Vec<&String> {
        out.logs
            .iter()
            .filter(|line| !(line.starts_with("... (") && line.contains("log entries omitted")))
            .collect()
    }

    #[test]
    fn distinct_long_lines_sharing_a_preview_are_not_folded() {
        let out = compress_console_logs(&[long_line_with_middle("A"), long_line_with_middle("B")]);
        assert_eq!(out.logs.len(), 2, "logs={:?}", out.logs);
        assert_eq!(out.raw_total, 2);
        assert_eq!(out.omitted_entries, 0);
        assert!(out.any_truncated);
        for line in &out.logs {
            assert!(line.contains("...(+91 chars)..."), "line={line}");
            assert!(!line.contains("[x"), "distinct records got a repeat marker: {line}");
        }
        // Both previews are byte-identical; they stay independent entries.
        assert_eq!(out.logs[0], out.logs[1]);
    }

    #[test]
    fn identical_long_lines_fold_with_repeat_count() {
        let out = compress_console_logs(&[long_line_with_middle("A"), long_line_with_middle("A")]);
        let (preview, truncated) = compress_log_line(&long_line_with_middle("A"));
        assert!(truncated);
        assert_eq!(out.logs, vec![format!("{preview} [x2]")]);
        assert_eq!(out.raw_total, 2);
        assert_eq!(out.omitted_entries, 0);

        // A/B and A/A must no longer produce the same payload.
        let ab = compress_console_logs(&[long_line_with_middle("A"), long_line_with_middle("B")]);
        assert_ne!(ab.logs, out.logs);
    }

    #[test]
    fn long_cjk_lines_fold_only_on_exact_raw_equality() {
        let head = "\u{4E2D}\u{6587}\u{6BB5}\u{843D}".repeat(60);
        let tail = "\u{6D4B}\u{8BD5}".repeat(60);
        let make = |mid: char| format!("{head}{mid}{tail}");
        let distinct = compress_console_logs(&[make('\u{7532}'), make('\u{4E59}')]);
        assert_eq!(distinct.logs.len(), 2, "logs={:?}", distinct.logs);
        assert!(distinct.logs.iter().all(|l| !l.contains("[x") && l.contains("...(+")));
        assert_eq!(distinct.logs[0], distinct.logs[1]);

        let same = compress_console_logs(&[make('\u{7532}'), make('\u{7532}'), make('\u{7532}')]);
        assert_eq!(same.logs.len(), 1);
        assert!(same.logs[0].ends_with(" [x3]"), "line={}", same.logs[0]);
        assert!(same.logs[0].starts_with("\u{4E2D}\u{6587}\u{6BB5}\u{843D}"));
        assert_eq!(same.raw_total, 3);
    }

    #[test]
    fn newline_normalization_collisions_stay_separate() {
        let raws: Vec<String> = ["a\nb", "a\r\nb", "a b", "a\n\nb"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let out = compress_console_logs(&raws);
        assert_eq!(out.logs, vec!["a b".to_owned(); 4]);
        assert_eq!(out.raw_total, 4);
        assert_eq!(out.omitted_entries, 0);

        let repeated = compress_console_logs(&["a\nb".to_owned(), "a\nb".to_owned()]);
        assert_eq!(repeated.logs, vec!["a b [x2]".to_owned()]);
    }

    #[test]
    fn level_prefix_is_part_of_raw_identity() {
        let raws: Vec<String> = ["[warn] same", "same", "[error] same", "[error] same"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let out = compress_console_logs(&raws);
        assert_eq!(
            out.logs,
            vec!["[warn] same".to_owned(), "same".to_owned(), "[error] same [x2]".to_owned()]
        );
    }

    #[test]
    fn short_distinct_and_non_adjacent_duplicates_are_kept() {
        let raws: Vec<String> = ["A", "B", "A"].iter().map(|s| (*s).to_owned()).collect();
        let out = compress_console_logs(&raws);
        assert_eq!(out.logs, raws);
    }

    #[test]
    fn over_budget_colliding_previews_never_gain_repeat_markers() {
        let raws: Vec<String> = (0..40)
            .map(|i| long_line_with_middle(&format!("{i:03}")))
            .collect();
        let out = compress_console_logs(&raws);
        assert_eq!(out.raw_total, 40);
        assert!(out.omitted_entries > 0);
        assert!(out.logs.len() <= MAX_LOG_ENTRIES);
        assert!(serialized_json_bytes(&out.logs) <= MAX_LOG_TOTAL_BYTES);
        let kept = kept_entries(&out);
        assert_eq!(kept.len() + out.omitted_entries, 40, "kept + omitted must cover every run");
        assert!(kept.iter().all(|l| !l.contains("[x")), "logs={:?}", out.logs);
        let marker = format!("... ({} log entries omitted, 40 total) ...", out.omitted_entries);
        assert!(out.logs.contains(&marker), "logs={:?}", out.logs);
    }

    #[test]
    fn over_budget_genuine_duplicates_keep_their_counts() {
        let mut raws = Vec::new();
        for i in 0..30 {
            let line = long_line_with_middle(&format!("{i:03}"));
            raws.push(line.clone());
            raws.push(line);
        }
        let out = compress_console_logs(&raws);
        assert_eq!(out.raw_total, 60);
        assert!(out.logs.len() <= MAX_LOG_ENTRIES);
        assert!(serialized_json_bytes(&out.logs) <= MAX_LOG_TOTAL_BYTES);
        let kept = kept_entries(&out);
        assert_eq!(kept.len() + out.omitted_entries, 30);
        assert!(kept.iter().all(|l| l.ends_with(" [x2]")), "logs={:?}", out.logs);
    }

    #[test]
    fn last_resort_truncation_keeps_repeat_marker() {
        let run = LogRun { preview: "z".repeat(300), count: 7 };
        let rendered = run.render_truncated(120);
        assert!(rendered.ends_with("... [x7]"), "rendered={rendered}");
        assert_eq!(rendered.chars().count(), 120 + " [x7]".len());
        let single = LogRun { preview: "z".repeat(300), count: 1 };
        assert_eq!(single.render_truncated(120).chars().count(), 120);
        assert!(!single.render_truncated(120).contains("[x"));
    }

    #[test]
    fn data_flow_trace_captures_seq_io_folding_and_budget_caps() {
        let mut tracker = CheckpointTracker::new();
        tracker.record_step(build_module_trace(
            "open",
            &[json!("plan.dxf")],
            None,
            Some("Model vis=142 hid=18 raw=35".to_owned()),
            None,
        ));
        let ents_val = json!([{"h": "1"}, {"h": "2"}]);
        tracker.record_step(build_handle_trace(
            Some("plan.dxf"),
            "entities",
            &[json!({"layer": "A-WALL", "include_hidden": true})],
            Some(&ents_val),
            None,
        ));
        let dims_val = json!([
            {"is_overridden": false},
            {"is_overridden": true},
        ]);
        tracker.record_step(build_handle_trace(
            Some("plan.dxf"),
            "dimensions",
            &[json!({})],
            Some(&dims_val),
            None,
        ));
        for i in 0..200 {
            let hit = json!({"inside": i < 34});
            tracker.record_step(build_handle_trace(
                Some("plan.dxf"),
                "pointInLoop",
                &[json!(10), json!(10), json!({})],
                Some(&hit),
                None,
            ));
        }
        let audit_val = json!({
            "mode": "project_graph",
            "sheets_count": 5,
            "dangling_callouts_count": 0,
            "project_consistency": { "findings": [] }
        });
        tracker.record_step(build_module_trace(
            "audit",
            &[json!("project")],
            Some(&audit_val),
            None,
            None,
        ));
        let err_json = r#"{"code":"COACH_PROTECTED_GEOMETRY_MODIFIED","message":"violated"}"#;
        tracker.record_step(build_module_trace(
            "commitEdit",
            &[
                json!("plan.dxf"),
                json!({"operations": [{"op": "move"}]}),
                json!("out.dxf"),
            ],
            None,
            None,
            Some(err_json),
        ));

        let rendered = tracker.render();
        assert_eq!(rendered[0], "#1 open(plan.dxf) -> Model vis=142 hid=18 raw=35");
        assert_eq!(rendered[1], "#2 entities(layer=A-WALL,hid=1) -> 2 rows");
        assert_eq!(rendered[2], "#3 dimensions() -> 2 rows(overridden=1)");
        assert_eq!(rendered[3], "#4 pointInLoop [x200] -> inside=34");
        assert_eq!(
            rendered[4],
            "#5 audit(project) -> sheets=5 dangling=0 findings=0"
        );
        assert_eq!(
            rendered[5],
            "#6 edit(plan.dxf->out.dxf,ops=1) -> ERR:COACH_PROTECTED_GEOMETRY_MODIFIED"
        );
        assert!(rendered.iter().all(|s| s.chars().count() <= MAX_STEP_CHARS));
        assert!(serialized_json_bytes(&rendered) <= MAX_TRACE_TOTAL_BYTES);

        for i in 0..20 {
            tracker.record_step(TraceStep {
                op_key: format!("op_{i}"),
                input_label: format!("op_{i}(very_long_target_name_{i:02}.dxf)"),
                output: TraceOutput::Text("ok".to_owned()),
            });
        }
        let capped = tracker.render();
        assert!(capped.len() <= MAX_CHECKPOINT_ENTRIES);
        assert!(capped.iter().all(|s| s.chars().count() <= MAX_STEP_CHARS));
        assert!(serialized_json_bytes(&capped) <= MAX_TRACE_TOTAL_BYTES);
    }
}
