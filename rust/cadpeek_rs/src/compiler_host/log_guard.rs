//! Rate-limited execution-step + data-flow tracing and console log compression
//! for the in-process CAD JS/TS compiler host (`compiler_host`).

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

/// Compress, deduplicate, and bound `console.log`/`warn`/`error` lines.
///
/// Guarantees:
/// - Per-line char length compression is UTF-8 char-boundary safe (`.chars()`).
/// - Consecutive identical lines fold into `"{line} [x{count}]"`.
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

    let mut any_truncated = false;
    let mut folded_pairs: Vec<(String, usize)> = Vec::new();
    for raw in raw_logs {
        let (line, truncated) = compress_log_line(raw);
        any_truncated |= truncated;
        if let Some(last) = folded_pairs.last_mut() {
            if last.0 == line {
                last.1 += 1;
                continue;
            }
        }
        folded_pairs.push((line, 1));
    }

    let folded: Vec<String> = folded_pairs
        .into_iter()
        .map(|(line, count)| {
            if count > 1 {
                format!("{line} [x{count}]")
            } else {
                line
            }
        })
        .collect();

    if folded.len() <= MAX_LOG_ENTRIES && serialized_json_bytes(&folded) <= MAX_LOG_TOTAL_BYTES {
        return CompressedLogs {
            logs: folded,
            raw_total,
            omitted_entries: 0,
            any_truncated,
        };
    }

    let (mut head, mut tail, mut omitted) = if folded.len() > MAX_LOG_ENTRIES {
        let h = folded[..HEAD_LOG_ENTRIES].to_vec();
        let t = folded[folded.len().saturating_sub(TAIL_LOG_ENTRIES)..].to_vec();
        let om = folded.len().saturating_sub(HEAD_LOG_ENTRIES + TAIL_LOG_ENTRIES);
        (h, t, om)
    } else {
        let split_tail = if folded.len() >= 4 {
            TAIL_LOG_ENTRIES
        } else if folded.len() >= 2 {
            1
        } else {
            0
        };
        let head_len = folded.len().saturating_sub(split_tail);
        (folded[..head_len].to_vec(), folded[head_len..].to_vec(), 0)
    };

    loop {
        let candidate = assemble_log_entries(&head, &tail, omitted, raw_total);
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
            if let Some(first) = head.first_mut() {
                *first = truncate_chars(first, 120);
                any_truncated = true;
            }
            let final_entries = assemble_log_entries(&head, &tail, omitted, raw_total);
            return CompressedLogs {
                logs: final_entries,
                raw_total,
                omitted_entries: omitted,
                any_truncated,
            };
        }
    }
}

fn assemble_log_entries(
    head: &[String],
    tail: &[String],
    omitted: usize,
    raw_total: usize,
) -> Vec<String> {
    let cap = head.len() + tail.len() + usize::from(omitted > 0);
    let mut out = Vec::with_capacity(cap);
    out.extend(head.iter().cloned());
    if omitted > 0 {
        out.push(format!(
            "... ({omitted} log entries omitted, {raw_total} total) ..."
        ));
    }
    out.extend(tail.iter().cloned());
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
    truncate_chars(&sanitize_single_line(err_msg.trim()), 40)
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
        "note" => {
            let src = arg_basename_limit(args, 0, 12);
            let out = arg_basename_limit(args, 1, 12);
            let n = args.get(2).and_then(Value::as_array).map_or(0, Vec::len);
            ("note", format!("note({src}->{out},n={n})"))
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
        other => (other, format!("{other}()")),
    };

    let output = if let Some(err_msg) = err {
        TraceOutput::Err(extract_err_tag(err_msg))
    } else if method == "open" {
        TraceOutput::Text(open_summary.unwrap_or_else(|| "ok".to_owned()))
    } else if let Some(val) = json_out {
        match method {
            "audit" => summarize_audit_output(val),
            "inspect" => summarize_inspect_output(val),
            "query" => summarize_query_output(val),
            "measure" => summarize_measure_output(val),
            _ => TraceOutput::Text("ok".to_owned()),
        }
    } else {
        TraceOutput::Text("ok".to_owned())
    };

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
        "note" => {
            let out = arg_basename_limit(args, 0, 12);
            let n = args.get(1).and_then(Value::as_array).map_or(0, Vec::len);
            format!("note({doc_base}->{out},n={n})")
        }
        "audit" => format!("audit({doc_base})"),
        "pointInLoop" => {
            let flt = format_query_filters(args.get(2).and_then(Value::as_object));
            if flt.is_empty() {
                "pointInLoop".to_owned()
            } else {
                format!("pointInLoop({flt})")
            }
        }
        "entities" | "rawEntities" | "texts" | "dimensions" | "inserts" | "loops" | "segments"
        | "duplicateSegments" | "query" | "measure" | "inspect" => {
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
            "entities" | "rawEntities" | "texts" | "inserts" | "segments" | "duplicateSegments" => {
                summarize_rows_output(val, "rows", false)
            }
            "dimensions" => summarize_rows_output(val, "rows", true),
            "loops" => summarize_rows_output(val, "loops", false),
            "pointInLoop" => TraceOutput::Inside(
                val.get("inside").and_then(Value::as_bool).unwrap_or(false),
            ),
            "audit" => summarize_audit_output(val),
            "inspect" => summarize_inspect_output(val),
            "query" => summarize_query_output(val),
            "measure" => summarize_measure_output(val),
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

    pub(super) fn last_was_err(&self) -> bool {
        self.entries.last().is_some_and(|e| e.output.is_err())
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

    /// Append a final fatal JS-level error step when a script throws after host steps.
    pub(super) fn render_with_terminal_error(
        &self,
        line: Option<usize>,
        err_name: &str,
        err_code: &str,
        err_msg: &str,
    ) -> Vec<String> {
        if self.entries.is_empty() || self.last_was_err() {
            return self.render();
        }
        let mut copy = self.clone_for_render();
        let input_label = match line {
            Some(l) if l > 0 => format!("script@L{l}"),
            _ => "script".to_owned(),
        };
        let clean_msg = sanitize_single_line(err_msg.trim());
        let tag = if !err_code.is_empty()
            && err_code != "RUNTIME_ERROR"
            && err_code != "HOST_ERROR"
            && err_code != err_name.to_ascii_uppercase()
        {
            if clean_msg.is_empty() {
                err_code.to_owned()
            } else {
                format!("{err_code}: {clean_msg}")
            }
        } else if !err_name.is_empty() && !clean_msg.is_empty() {
            format!("{err_name}: {clean_msg}")
        } else if !clean_msg.is_empty() {
            clean_msg
        } else {
            err_code.to_owned()
        };
        if copy.entries.len() >= MAX_CHECKPOINT_ENTRIES {
            if let Some(dropped) = copy.entries.pop() {
                copy.suppressed_ops += dropped.count;
            }
        }
        copy.next_seq += 1;
        copy.entries.push(CheckpointEntry {
            seq: copy.next_seq,
            op_key: "ERR:script".to_owned(),
            input_label,
            count: 1,
            varied_input: false,
            output: AggregatedOutput::Err(truncate_chars(&tag, 40)),
        });
        copy.render()
    }

    fn clone_for_render(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            op_entry_counts: self.op_entry_counts.clone(),
            suppressed_ops: self.suppressed_ops,
            total_calls: self.total_calls,
            next_seq: self.next_seq,
        }
    }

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
