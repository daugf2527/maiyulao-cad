//! Zero-overhead opt-in key-node JSONL decision tracer & data-flow trajectory engine
//! (`CADPEEK_TRACE_JSONL`).
//!
//! When `CADPEEK_TRACE_JSONL` is unset (the default in production), `is_enabled()` performs a
//! single `AtomicBool::load(Ordering::Relaxed)` with zero allocations and zero lock acquisitions.
//! When `CADPEEK_TRACE_JSONL=/path/to/trace.jsonl` is set, structured decision records are
//! appended as newline-delimited JSON with two-tier per-node rate limiting (`<= 4` raw emissions
//! for hot per-entity inner-loop nodes, `<= 256` for general diagnostic/decision nodes per
//! request scope) and recursive UTF-8 char-boundary safe payload compression.
//!
//! `trace.entity` keeps at most `MAIYULAO_TRACE_ENTITY_LIMIT` events per stage and request
//! (default [`crate::runtime_config::DEFAULT_TRACE_ENTITY_LIMIT`]). `trace.begin` states the cap in force
//! (`entity_limit`, `null` for `full`) and `trace.end` always states how many events each stage
//! dropped, in the manner of OpenTelemetry's span limits and dropped counts, so a reconciliation
//! can tell an unrecorded entity from a missing one. Audits set `full`.
//!
//! Document identity counters and execution-step data-flow traces are request-scoped:
//! [`IdentityTrace`] installs an [`IdentityStats`] scope only while tracing is enabled and emits
//! both `identity.summary` (exact 12-field contract) and `flow.trajectory` when the CLI command,
//! MCP `tools/call`, or PyO3 call ends.
//! Request-scoped records also carry a trace ID and a sequence in append order.
//! `trace.begin`, `trace.step`, `trace.entity` and `trace.end` are replayable,
//! bypass diagnostic sampling and never copy the legacy trajectory's arguments.

pub use cad_kernel::request_ctx::{
    add_identity_elapsed, child_read_scope, count_identity, enter_identity_stats,
    identity_stats_scope, identity_timer, in_child_read, ChildReadGuard, IdentityCounter,
    IdentityStats, IdentityStatsGuard,
};

use cad_kernel::request_ctx::elapsed_us;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct GlobalNodeWindow {
    started: Instant,
    emits: BTreeMap<String, u64>,
}

static ENABLED_INIT: OnceLock<bool> = OnceLock::new();
static ENABLED_FLAG: AtomicBool = AtomicBool::new(false);
static TRACE_FILE: OnceLock<io::Result<Mutex<File>>> = OnceLock::new();
static TRACE_FAILURE: OnceLock<io::Error> = OnceLock::new();
/// A single JSONL record, with its final newline. The reader enforces the same limit.
pub const MAX_RECORD_BYTES: u64 = 64 * 1024;
pub const MAX_JOURNAL_BYTES: u64 = 1024 * 1024 * 1024;
pub const JOURNAL_VERSION: u32 = 1;
static ACTIVE_FLOW_SCOPES: AtomicUsize = AtomicUsize::new(0);
static FLOW_BY_STATS: OnceLock<Mutex<BTreeMap<usize, Weak<Mutex<FlowTracker>>>>> = OnceLock::new();
static GLOBAL_NODE_EMITS: OnceLock<Mutex<GlobalNodeWindow>> = OnceLock::new();
static ENTITY_LIMIT: OnceLock<Option<u64>> = OnceLock::new();

const MAX_HOT_NODE_EMITS: u64 = 4;
const MAX_DECISION_NODE_EMITS: u64 = 256;
const GLOBAL_WINDOW_SECS: u64 = 1;
const MAX_TRACE_STR_CHARS: usize = 200;
const TRACE_STR_HEAD_CHARS: usize = 140;
const TRACE_STR_TAIL_CHARS: usize = 32;
const MAX_TRACE_ARRAY_ITEMS: usize = 64;
const MAX_FLOW_HEAD_STEPS: usize = 12;
const MAX_FLOW_TAIL_STEPS: usize = 3;
const MAX_FLOW_STEP_CHARS: usize = 96;

#[inline]
pub fn is_enabled() -> bool {
    if ENABLED_FLAG.load(Ordering::Relaxed) {
        return true;
    }
    *ENABLED_INIT.get_or_init(|| {
        let on = crate::runtime_config::RuntimeConfig::from_env()
            .trace_jsonl
            .is_some();
        if on {
            ENABLED_FLAG.store(true, Ordering::Relaxed);
        }
        on
    })
}

/// Per-stage `trace.entity` cap for new request scopes; `None` records every event.
fn configured_entity_limit() -> Option<u64> {
    *ENTITY_LIMIT.get_or_init(|| {
        crate::runtime_config::RuntimeConfig::from_env().trace_entity_limit
    })
}

fn is_exempt_node(node: &str) -> bool {
    matches!(
        node,
        "identity.summary"
            | "flow.trajectory"
            | "draw.summary"
            | "render.summary"
            | "measure.disk"
            | "trace.begin"
            | "trace.step"
            | "trace.entity"
            | "trace.end"
    )
}

fn node_emit_limit(node: &str) -> u64 {
    match node {
        "render.visit" | "text.decode" | "topo.spline_fallback" => MAX_HOT_NODE_EMITS,
        _ => MAX_DECISION_NODE_EMITS,
    }
}

fn flow_for_stats(stats: &Arc<IdentityStats>) -> Option<Arc<Mutex<FlowTracker>>> {
    let key = Arc::as_ptr(stats) as usize;
    let map = FLOW_BY_STATS.get()?;
    let guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard.get(&key).and_then(Weak::upgrade)
}

fn active_flow_tracker() -> Option<Arc<Mutex<FlowTracker>>> {
    if let Some(stats) = identity_stats_scope() {
        if let Some(flow) = flow_for_stats(&stats) {
            return Some(flow);
        }
    }
    let map = FLOW_BY_STATS.get()?;
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    // Work on a thread without a request scope belongs to a request only when exactly one live
    // scope exists in the registry. Pruning dead entries keeps out-of-order drops (A, B, C open;
    // B then C drop) attributing unscoped work to the sole survivor A.
    let mut sole: Option<Arc<Mutex<FlowTracker>>> = None;
    let mut live_count = 0usize;
    guard.retain(|_, weak| match weak.upgrade() {
        Some(flow) => {
            live_count += 1;
            if live_count == 1 {
                sole = Some(flow);
            } else {
                sole = None;
            }
            true
        }
        None => false,
    });
    (live_count == 1).then_some(sole).flatten()
}

fn clear_global_node_emits() {
    if let Some(mtx) = GLOBAL_NODE_EMITS.get() {
        let mut win = mtx.lock().unwrap_or_else(|e| e.into_inner());
        win.emits.clear();
        win.started = Instant::now();
    }
}

fn allow_or_suppress_node(node: &str) -> bool {
    if let Some(flow_mtx) = active_flow_tracker() {
        let mut flow = flow_mtx.lock().unwrap_or_else(|e| e.into_inner());
        return flow.allow_or_suppress_node(node);
    }
    let limit = node_emit_limit(node);
    let mtx = GLOBAL_NODE_EMITS.get_or_init(|| {
        Mutex::new(GlobalNodeWindow {
            started: Instant::now(),
            emits: BTreeMap::new(),
        })
    });
    let mut win = mtx.lock().unwrap_or_else(|e| e.into_inner());
    if win.started.elapsed() >= Duration::from_secs(GLOBAL_WINDOW_SECS) {
        win.emits.clear();
        win.started = Instant::now();
    }
    let entry = win.emits.entry(node.to_owned()).or_insert(0);
    *entry = entry.saturating_add(1);
    *entry <= limit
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

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let prefix: String = s.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

fn compress_trace_string(raw: &str) -> String {
    let clean = sanitize_single_line(raw);
    let char_count = clean.chars().count();
    if char_count <= MAX_TRACE_STR_CHARS {
        return clean;
    }
    let head: String = clean.chars().take(TRACE_STR_HEAD_CHARS).collect();
    let tail_skip = char_count.saturating_sub(TRACE_STR_TAIL_CHARS);
    let tail: String = clean.chars().skip(tail_skip).collect();
    let omitted = char_count.saturating_sub(TRACE_STR_HEAD_CHARS + TRACE_STR_TAIL_CHARS);
    format!("{head} ...(+{omitted} chars)... {tail}")
}

fn compress_trace_value(val: Value) -> Value {
    match val {
        Value::String(s) => Value::String(compress_trace_string(&s)),
        Value::Array(arr) => {
            let total = arr.len();
            if total <= MAX_TRACE_ARRAY_ITEMS {
                Value::Array(arr.into_iter().map(compress_trace_value).collect())
            } else {
                let keep = MAX_TRACE_ARRAY_ITEMS.saturating_sub(1);
                let mut out: Vec<Value> = arr
                    .into_iter()
                    .take(keep)
                    .map(compress_trace_value)
                    .collect();
                let omitted = total.saturating_sub(keep);
                out.push(Value::String(format!("... (+{omitted} items omitted)")));
                Value::Array(out)
            }
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k, compress_trace_value(v));
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn compress_trace_payload(fields: Value) -> Value {
    let compressed = compress_trace_value(fields);
    if compressed.is_object() {
        compressed
    } else {
        serde_json::json!({ "value": compressed })
    }
}

/// Extract a compact filename basename (<= 28 chars, UTF-8 safe) for flow traces.
pub fn compact_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    truncate_chars(base, 28)
}

// Never append to a drawing, an unrelated file or a partially written line.
fn validate_destination(file: &mut File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() >= MAX_JOURNAL_BYTES {
        return Err(io::Error::other(
            "trace destination must be a regular file below 1 GiB",
        ));
    }
    if meta.len() != 0 {
        let mut line = Vec::new();
        BufReader::new((&mut *file).take(MAX_RECORD_BYTES + 1)).read_until(b'\n', &mut line)?;
        if line.len() as u64 > MAX_RECORD_BYTES {
            return Err(io::Error::other("oversized trace file header"));
        }
        let record: Value = serde_json::from_slice(&line)
            .map_err(|_| io::Error::other("invalid trace file header"))?;
        if !record["ts_ms"].is_u64() || !record["node"].is_string() || !record["data"].is_object() {
            return Err(io::Error::other("not a CAD JSONL trace file"));
        }
        file.seek(SeekFrom::End(-1))?;
        let mut tail = [0];
        file.read_exact(&mut tail)?;
        if tail != [b'\n'] {
            return Err(io::Error::other(
                "incomplete trace file, select a new destination",
            ));
        }
    }
    Ok(())
}

fn trace_file() -> io::Result<&'static Mutex<File>> {
    TRACE_FILE
        .get_or_init(|| {
            let path = crate::runtime_config::RuntimeConfig::from_env()
                .trace_jsonl
                .ok_or_else(|| io::Error::other("no trace path configured"))?;
            let mut options = OpenOptions::new();
            options.create(true).read(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(path.trim())?;
            file.lock()?;
            validate_destination(&mut file)?;
            file.unlock()?;
            Ok(Mutex::new(file))
        })
        .as_ref()
        .map_err(|e| io::Error::new(e.kind(), e.to_string()))
}

/// Check before running an explicitly traced command and again after closing its request scope.
/// A failed write stays visible for the lifetime of this process.
pub fn check_sink() -> io::Result<()> {
    if let Some(err) = TRACE_FAILURE.get() {
        return Err(io::Error::new(err.kind(), err.to_string()));
    }
    if is_enabled() {
        trace_file()?;
    }
    Ok(())
}

/// Correlate only with the request on this thread or propagated via RequestContext.
/// A process-wide fallback can otherwise attribute an entity to another concurrent tool call.
fn request_flow() -> Option<Arc<Mutex<FlowTracker>>> {
    identity_stats_scope().and_then(|stats| flow_for_stats(&stats))
}

fn allow_or_suppress_entity(stage: &str) -> bool {
    let Some(flow_mtx) = request_flow() else {
        return false;
    };
    let mut flow = flow_mtx.lock().unwrap_or_else(|e| e.into_inner());
    flow.allow_or_suppress_entity(stage)
}

/// Add a structural entity event. Callers supply only IDs, controlled stage/type names,
/// flags and counts. Never pass document text, file names or script input.
pub fn emit_entity(stage: &str, source: &str, detail: Value) {
    if is_enabled() && is_recording_flow() && allow_or_suppress_entity(stage) {
        emit(
            "trace.entity",
            serde_json::json!({
                "stage": stage, "source": source, "detail": detail
            }),
        );
    }
}

fn append_record(node: &str, payload: Value) -> io::Result<()> {
    let flow = request_flow();
    if node.starts_with("trace.") && flow.is_none() {
        return Ok(());
    }
    // Sequence numbers are assigned while holding the sink lock, in actual append order.
    let mut file = trace_file()?
        .lock()
        .map_err(|_| io::Error::other("trace sink poisoned"))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut rec = serde_json::json!({
        "ts_ms": ts.as_millis() as u64,
        "tid": format!("{:?}", std::thread::current().id()),
        "node": node,
        "data": payload,
    });
    if let Some(flow) = flow {
        let mut scope = flow.lock().unwrap_or_else(|e| e.into_inner());
        scope.event_seq += 1;
        rec["version"] = JOURNAL_VERSION.into();
        rec["trace_id"] = Value::String(scope.trace_id.clone());
        rec["seq"] = scope.event_seq.into();
    }
    let mut bytes = serde_json::to_vec(&rec)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(io::Error::other(
            "trace record exceeds the JSONL line limit",
        ));
    }
    // Serialize cooperating processes around write_all as writes can be partial.
    file.lock()?;
    let result = file.metadata().and_then(|meta| {
        if meta.len() > MAX_JOURNAL_BYTES - bytes.len() as u64 {
            return Err(io::Error::other(
                "trace journal full, select a new output file",
            ));
        }
        file.write_all(&bytes)
    });
    let unlocked = file.unlock();
    result.and(unlocked)
}

pub fn emit(node: &str, fields: Value) {
    if !is_enabled() || TRACE_FAILURE.get().is_some() {
        return;
    }
    let exempt = is_exempt_node(node);
    if !exempt && !allow_or_suppress_node(node) {
        return;
    }
    let payload = if exempt {
        fields
    } else {
        compress_trace_payload(fields)
    };
    if let Err(e) = append_record(node, payload) {
        TRACE_FAILURE.get_or_init(|| e);
    }
}

#[macro_export]
macro_rules! cad_trace {
    ($node:expr, $($k:tt => $v:expr),* $(,)?) => {{
        if $crate::cad_trace::is_enabled() {
            $crate::cad_trace::emit($node, $crate::__serde_json::json!({ $($k: $v),* }));
        }
    }};
}

/// Zero-overhead execution-step + data-flow trace macro: evaluates format arguments ONLY
/// when an active request flow scope is installed.
#[macro_export]
macro_rules! cad_flow_step {
    ($stage:expr, $input:expr, $output:expr) => {{
        if $crate::cad_trace::is_recording_flow() {
            let _in_s = $input;
            let _out_s = $output;
            $crate::cad_trace::record_step($stage, &_in_s, &_out_s);
        }
    }};
}

#[derive(Clone, Debug)]
struct FlowStep {
    seq: usize,
    stage: String,
    input: String,
    output: String,
    count: usize,
    varied: bool,
}

impl FlowStep {
    fn format_line(&self) -> String {
        let prefix = format!("#{} ", self.seq);
        let repeat = if self.count > 1 {
            format!(" [x{}]", self.count)
        } else {
            String::new()
        };
        let head_raw = if self.varied || self.input.is_empty() {
            self.stage.clone()
        } else {
            format!("{}({})", self.stage, self.input)
        };
        let out = truncate_chars(&self.output, 40);
        let reserved = prefix.len() + repeat.len() + 4 + out.chars().count();
        let head_budget = MAX_FLOW_STEP_CHARS.saturating_sub(reserved).max(12);
        let head = truncate_chars(&head_raw, head_budget);
        let line = format!("{prefix}{head}{repeat} -> {out}");
        truncate_chars(&line, MAX_FLOW_STEP_CHARS)
    }
}

#[derive(Debug)]
struct FlowTracker {
    trace_id: String,
    event_seq: u64,
    head: Vec<FlowStep>,
    tail: VecDeque<FlowStep>,
    next_seq: usize,
    steps_total: u64,
    steps_omitted: u64,
    emits_by_node: BTreeMap<String, u64>,
    suppressed_by_node: BTreeMap<String, u64>,
    entity_emits_by_stage: BTreeMap<String, u64>,
    suppressed_entities_by_stage: BTreeMap<String, u64>,
    entity_limit: Option<u64>,
    ok: Option<bool>,
    outcome_note: Option<String>,
}

impl Default for FlowTracker {
    fn default() -> Self {
        // A local correlation key, never a credential. Include a per-process
        // ordinal since wall-clock resolution varies across platforms.
        static ORDINAL: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let ordinal = ORDINAL.fetch_add(1, Ordering::Relaxed);
        let seed = format!("{nanos}-{}-{ordinal}", std::process::id());
        let id = xxhash_rust::xxh3::xxh3_128(seed.as_bytes());
        Self {
            trace_id: format!("{id:032x}"),
            event_seq: 0,
            head: Vec::new(),
            tail: VecDeque::new(),
            next_seq: 0,
            steps_total: 0,
            steps_omitted: 0,
            emits_by_node: BTreeMap::new(),
            suppressed_by_node: BTreeMap::new(),
            entity_emits_by_stage: BTreeMap::new(),
            suppressed_entities_by_stage: BTreeMap::new(),
            entity_limit: configured_entity_limit(),
            ok: Some(true),
            outcome_note: None,
        }
    }
}

struct FlowSnapshot {
    ok: Option<bool>,
    outcome_note: Option<String>,
    steps_total: u64,
    steps_omitted: u64,
    suppressed_events: u64,
    suppressed_by_node: BTreeMap<String, u64>,
    suppressed_entities: u64,
    suppressed_entities_by_stage: BTreeMap<String, u64>,
    steps: Vec<String>,
}

impl FlowTracker {
    #[cfg(test)]
    fn with_entity_limit(entity_limit: Option<u64>) -> Self {
        Self {
            entity_limit,
            ..Self::default()
        }
    }

    fn allow_or_suppress_node(&mut self, node: &str) -> bool {
        let limit = node_emit_limit(node);
        let count = self.emits_by_node.entry(node.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
        if *count <= limit {
            true
        } else {
            let sup = self.suppressed_by_node.entry(node.to_owned()).or_insert(0);
            *sup = sup.saturating_add(1);
            false
        }
    }

    fn allow_or_suppress_entity(&mut self, stage: &str) -> bool {
        let count = self.entity_emits_by_stage.entry(stage.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
        if self.entity_limit.is_none_or(|limit| *count <= limit) {
            true
        } else {
            let sup = self
                .suppressed_entities_by_stage
                .entry(stage.to_owned())
                .or_insert(0);
            *sup = sup.saturating_add(1);
            false
        }
    }

    fn record_step(&mut self, stage: &str, input_flow: &str, output_flow: &str) {
        self.steps_total = self.steps_total.saturating_add(1);
        let clean_in = truncate_chars(&sanitize_single_line(input_flow.trim()), 44);
        let clean_out = truncate_chars(&sanitize_single_line(output_flow.trim()), 44);
        if let Some(last) = self.tail.back_mut().or_else(|| self.head.last_mut()) {
            if last.stage == stage {
                last.count = last.count.saturating_add(1);
                if last.input != clean_in {
                    last.varied = true;
                }
                last.output = clean_out;
                return;
            }
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let step = FlowStep {
            seq: self.next_seq,
            stage: truncate_chars(stage.trim(), 24),
            input: clean_in,
            output: clean_out,
            count: 1,
            varied: false,
        };
        if self.head.len() < MAX_FLOW_HEAD_STEPS {
            self.head.push(step);
        } else {
            if self.tail.len() >= MAX_FLOW_TAIL_STEPS {
                self.tail.pop_front();
                self.steps_omitted = self.steps_omitted.saturating_add(1);
            }
            self.tail.push_back(step);
        }
    }

    fn mark_outcome(&mut self, ok: bool, note: &str) {
        self.ok = Some(ok);
        let trimmed = note.trim();
        if !trimmed.is_empty() {
            self.outcome_note = Some(truncate_chars(&sanitize_single_line(trimmed), 64));
        }
    }

    fn mark_outcome_unset(&mut self, note: &str) {
        self.ok = None;
        let trimmed = note.trim();
        if !trimmed.is_empty() {
            self.outcome_note = Some(truncate_chars(&sanitize_single_line(trimmed), 64));
        }
    }

    fn snapshot(&self) -> FlowSnapshot {
        let mut steps = Vec::with_capacity(
            self.head.len() + self.tail.len() + usize::from(self.steps_omitted > 0),
        );
        for s in &self.head {
            steps.push(s.format_line());
        }
        if self.steps_omitted > 0 {
            steps.push(format!("... (+{} steps omitted)", self.steps_omitted));
        }
        for s in &self.tail {
            steps.push(s.format_line());
        }
        let suppressed_entities: u64 = self.suppressed_entities_by_stage.values().copied().sum();
        let mut suppressed_by_node = self.suppressed_by_node.clone();
        for (stage, count) in &self.suppressed_entities_by_stage {
            suppressed_by_node.insert(format!("trace.entity:{stage}"), *count);
        }
        let suppressed_events: u64 = suppressed_by_node.values().copied().sum();
        FlowSnapshot {
            ok: self.ok,
            outcome_note: self.outcome_note.clone(),
            steps_total: self.steps_total,
            steps_omitted: self.steps_omitted,
            suppressed_events,
            suppressed_by_node,
            suppressed_entities,
            suppressed_entities_by_stage: self.suppressed_entities_by_stage.clone(),
            steps,
        }
    }
}

/// Returns true when an active request flow scope is installed.
#[inline]
pub fn is_recording_flow() -> bool {
    ACTIVE_FLOW_SCOPES.load(Ordering::Relaxed) > 0
}

/// Record one execution-step + input->output data-flow milestone into the active scope.
/// Zero-cost no-op outside a tracing scope.
pub fn record_step(stage: &str, input_flow: &str, output_flow: &str) {
    if ACTIVE_FLOW_SCOPES.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some(flow_mtx) = active_flow_tracker() {
        let mut flow = flow_mtx.lock().unwrap_or_else(|e| e.into_inner());
        flow.record_step(stage, input_flow, output_flow);
    }
    // The legacy trajectory may contain argument text. Replay only the operation.
    emit("trace.step", serde_json::json!({"stage": stage}));
}

/// Mark final request outcome (`ok` + optional compact error/reply note) on the active scope.
pub fn mark_outcome(ok: bool, note: &str) {
    if ACTIVE_FLOW_SCOPES.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some(stats) = identity_stats_scope() {
        if let Some(flow_mtx) = flow_for_stats(&stats) {
            let mut flow = flow_mtx.lock().unwrap_or_else(|e| e.into_inner());
            flow.mark_outcome(ok, note);
        }
    }
}

/// Mark an active span outcome as OpenTelemetry `Unset` (`ok: null`) with an optional note,
/// e.g. for HTTP 4xx client errors that are neither server success nor server failure.
pub fn mark_outcome_unset(note: &str) {
    if ACTIVE_FLOW_SCOPES.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some(stats) = identity_stats_scope() {
        if let Some(flow_mtx) = flow_for_stats(&stats) {
            let mut flow = flow_mtx.lock().unwrap_or_else(|e| e.into_inner());
            flow.mark_outcome_unset(note);
        }
    }
}

/// One `identity.summary` + one `flow.trajectory` record per CLI command, MCP `tools/call`,
/// or PyO3 call, emitted on drop.
pub struct IdentityTrace {
    stats: Arc<IdentityStats>,
    flow: Arc<Mutex<FlowTracker>>,
    stats_key: usize,
    started: Instant,
    verb: String,
    transport: &'static str,
    _scope: IdentityStatsGuard,
}

impl IdentityTrace {
    /// Install a fresh counter + flow scope on this thread; `None` unless tracing is enabled.
    pub fn begin(transport: &'static str, verb: &str) -> Option<Self> {
        if !is_enabled() {
            return None;
        }
        Some(Self::begin_scoped(transport, verb))
    }

    fn begin_scoped(transport: &'static str, verb: &str) -> Self {
        let stats = Arc::new(IdentityStats::default());
        let flow = Arc::new(Mutex::new(FlowTracker::default()));
        let stats_key = Arc::as_ptr(&stats) as usize;
        let is_first = {
            let map = FLOW_BY_STATS.get_or_init(|| Mutex::new(BTreeMap::new()));
            let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(stats_key, Arc::downgrade(&flow));
            ACTIVE_FLOW_SCOPES.fetch_add(1, Ordering::Relaxed) == 0
        };
        // A fresh process-wide window only for the first live request: resetting it for an
        // overlapping one would lift the limits another request is still counting against.
        if is_first {
            clear_global_node_emits();
        }
        let scope = enter_identity_stats(Some(Arc::clone(&stats)));
        let entity_limit = flow.lock().unwrap_or_else(|e| e.into_inner()).entity_limit;
        emit(
            "trace.begin",
            serde_json::json!({
                "transport": transport, "verb": verb, "build": env!("CARGO_PKG_VERSION"),
                "entity_limit": entity_limit
            }),
        );
        Self {
            stats,
            flow,
            stats_key,
            started: Instant::now(),
            verb: verb.to_owned(),
            transport,
            _scope: scope,
        }
    }

    #[cfg(test)]
    fn snapshot_flow(&self) -> FlowSnapshot {
        self.flow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }
}

impl Drop for IdentityTrace {
    fn drop(&mut self) {
        let total_us = elapsed_us(self.started);
        let s = &self.stats;
        emit(
            "identity.summary",
            serde_json::json!({
                "verb": self.verb,
                "transport": self.transport,
                "identity_computes": s.get(IdentityCounter::IdentityComputes),
                "identity_cold_paths": s.get(IdentityCounter::IdentityColdPaths),
                "host_hashes": s.get(IdentityCounter::HostHashes),
                "child_hashes": s.get(IdentityCounter::ChildHashes),
                "hashed_bytes": s.get(IdentityCounter::HashedBytes),
                "stats": s.get(IdentityCounter::Stats),
                "xref_replays": s.get(IdentityCounter::XrefReplays),
                "child_parses": s.get(IdentityCounter::ChildParses),
                "identity_us": s.get(IdentityCounter::IdentityUs),
                "total_us": total_us,
            }),
        );
        let snap = self
            .flow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();
        let mut traj = Map::new();
        traj.insert("verb".into(), Value::String(self.verb.clone()));
        traj.insert("transport".into(), Value::String(self.transport.to_owned()));
        let ok_value = match snap.ok {
            Some(v) => Value::Bool(v),
            None => Value::Null,
        };
        traj.insert("ok".into(), ok_value);
        let code = snap
            .outcome_note
            .as_deref()
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
            })
            .map(str::to_owned);
        if let Some(note) = snap.outcome_note {
            traj.insert("outcome".into(), Value::String(note));
        }
        traj.insert("steps_total".into(), serde_json::json!(snap.steps_total));
        traj.insert(
            "steps_omitted".into(),
            serde_json::json!(snap.steps_omitted),
        );
        traj.insert(
            "suppressed_events".into(),
            serde_json::json!(snap.suppressed_events),
        );
        if !snap.suppressed_by_node.is_empty() {
            traj.insert(
                "suppressed_by_node".into(),
                serde_json::json!(snap.suppressed_by_node),
            );
        }
        traj.insert("steps".into(), serde_json::json!(snap.steps));
        emit("flow.trajectory", Value::Object(traj));
        let mut end_data = Map::new();
        let end_ok = if std::thread::panicking() {
            Value::Bool(false)
        } else {
            match snap.ok {
                Some(v) => Value::Bool(v),
                None => Value::Null,
            }
        };
        end_data.insert("ok".into(), end_ok);
        end_data.insert("total_us".into(), serde_json::json!(total_us));
        end_data.insert("error_code".into(), serde_json::json!(code));
        // Always present, so a reader never mistakes an absent field for a complete record.
        end_data.insert(
            "trace_entity_suppressed".into(),
            serde_json::json!(snap.suppressed_entities),
        );
        end_data.insert(
            "trace_entity_suppressed_by_stage".into(),
            serde_json::json!(snap.suppressed_entities_by_stage),
        );
        emit("trace.end", Value::Object(end_data));
        if let Some(map) = FLOW_BY_STATS.get() {
            let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.stats_key);
            ACTIVE_FLOW_SCOPES.fetch_sub(1, Ordering::Relaxed);
        } else {
            ACTIVE_FLOW_SCOPES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_config::DEFAULT_TRACE_ENTITY_LIMIT;

    /// Tests that open request scopes share the process-wide active flow and node window.
    static SCOPE_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn trace_destination_rejects_partial_lines_and_non_logs() -> io::Result<()> {
        let mut file = tempfile::tempfile()?;
        validate_destination(&mut file)?;
        file.write_all(br#"{"ts_ms":0,"tid":"T","node":"identity.summary","data":{}}"#)?;
        file.rewind()?;
        assert!(validate_destination(&mut file).is_err());
        file.seek(SeekFrom::End(0))?;
        file.write_all(b"\n")?;
        file.rewind()?;
        validate_destination(&mut file)?;
        file.rewind()?;
        file.write_all(b"AC1032")?;
        file.rewind()?;
        assert!(validate_destination(&mut file).is_err());
        Ok(())
    }

    #[test]
    fn replay_nodes_bypass_compression_and_request_sampling() {
        for node in [
            "trace.begin",
            "trace.step",
            "trace.entity",
            "trace.end",
            "draw.summary",
            "render.summary",
        ] {
            assert!(is_exempt_node(node));
        }
        assert!(!is_exempt_node("render.visit"));
        assert_ne!(
            FlowTracker::default().trace_id,
            FlowTracker::default().trace_id
        );
    }

    #[test]
    fn trace_entity_is_bounded_per_stage_and_counts_suppressed() {
        let mut tracker = FlowTracker::with_entity_limit(Some(DEFAULT_TRACE_ENTITY_LIMIT));
        let mut saved_allowed = 0u64;
        for _ in 0..(DEFAULT_TRACE_ENTITY_LIMIT + 40) {
            if tracker.allow_or_suppress_entity("draw.saved") {
                saved_allowed += 1;
            }
        }
        let mut pdf_allowed = 0u64;
        for _ in 0..5 {
            if tracker.allow_or_suppress_entity("pdf.import") {
                pdf_allowed += 1;
            }
        }
        assert_eq!(saved_allowed, DEFAULT_TRACE_ENTITY_LIMIT);
        assert_eq!(pdf_allowed, 5);
        let snap = tracker.snapshot();
        assert_eq!(snap.suppressed_entities, 40);
        assert_eq!(
            snap.suppressed_entities_by_stage.get("draw.saved"),
            Some(&40)
        );
        assert_eq!(
            snap.suppressed_by_node.get("trace.entity:draw.saved"),
            Some(&40)
        );
        assert_eq!(snap.suppressed_events, 40);
    }

    /// #877: the 256th event of a stage is kept and the 257th is counted, never silently lost.
    #[test]
    fn trace_entity_boundary_counts_exactly_the_events_past_the_cap() {
        for (events, dropped) in [(256u64, 0u64), (257, 1)] {
            let mut tracker = FlowTracker::with_entity_limit(Some(256));
            let kept = (0..events)
                .filter(|_| tracker.allow_or_suppress_entity("pdf.import"))
                .count() as u64;
            assert_eq!(kept + dropped, events);
            let snap = tracker.snapshot();
            assert_eq!(snap.suppressed_entities, dropped);
            assert_eq!(
                snap.suppressed_entities_by_stage.get("pdf.import").copied(),
                (dropped > 0).then_some(dropped)
            );
        }
    }

    #[test]
    fn full_entity_recording_keeps_every_event_and_reports_no_drops() {
        let mut tracker = FlowTracker::with_entity_limit(None);
        let events = DEFAULT_TRACE_ENTITY_LIMIT * 4 + 1;
        for stage in ["pdf.mark", "pdf.import", "measure.contribution"] {
            let kept = (0..events)
                .filter(|_| tracker.allow_or_suppress_entity(stage))
                .count() as u64;
            assert_eq!(kept, events, "{stage}");
        }
        let snap = tracker.snapshot();
        assert_eq!(snap.suppressed_entities, 0);
        assert!(snap.suppressed_entities_by_stage.is_empty());
        assert_eq!(snap.suppressed_events, 0);
    }

    #[test]
    fn compress_trace_payload_truncates_multibyte_strings_and_caps_arrays() {
        let long_cjk = "\u{4E2D}\u{6587}Layer_".repeat(60);
        let medium: Vec<Value> = (0..25).map(|i| serde_json::json!(i)).collect();
        let items: Vec<Value> = (0..(MAX_TRACE_ARRAY_ITEMS + 20))
            .map(|i| serde_json::json!(i))
            .collect();
        let out = compress_trace_payload(serde_json::json!({
            "msg": long_cjk,
            "medium": medium,
            "items": items,
        }));
        assert!(out.is_object());
        let msg = out["msg"].as_str().unwrap_or("");
        assert!(msg.chars().count() <= MAX_TRACE_STR_CHARS);
        assert!(msg.contains("...(+") && msg.contains("chars)..."));
        assert!(msg.starts_with("\u{4E2D}\u{6587}Layer_"));
        assert_eq!(out["medium"].as_array().map(Vec::len), Some(25));
        let arr = out["items"].as_array();
        assert_eq!(arr.map(Vec::len), Some(MAX_TRACE_ARRAY_ITEMS));
        assert!(arr
            .and_then(|a| a.last())
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("items omitted")));
    }

    #[test]
    fn flow_tracker_rate_limits_nodes_folds_loops_and_caps_steps() {
        let mut tracker = FlowTracker::default();
        let mut allowed = 0u64;
        for _ in 0..50 {
            if tracker.allow_or_suppress_node("render.visit") {
                allowed += 1;
            }
        }
        assert_eq!(allowed, MAX_HOT_NODE_EMITS);
        assert_eq!(tracker.suppressed_by_node.get("render.visit"), Some(&46));

        tracker.record_step("doc.load", "plan.dxf", "parse,ents=100");
        for i in 0..40 {
            tracker.record_step("query.filter", &format!("i={i}"), "matched=5");
        }
        for i in 0..20 {
            tracker.record_step(&format!("stage_{i}"), "in", "out");
        }
        tracker.mark_outcome(false, "RUNTIME_ERROR");
        let snap = tracker.snapshot();
        assert_eq!(snap.ok, Some(false));
        assert_eq!(snap.suppressed_events, 46);
        assert!(snap.steps.len() <= MAX_FLOW_HEAD_STEPS + MAX_FLOW_TAIL_STEPS + 1);
        assert!(snap
            .steps
            .iter()
            .all(|s| s.chars().count() <= MAX_FLOW_STEP_CHARS));
        assert!(snap.steps[0].starts_with("#1 doc.load(plan.dxf) -> parse,ents=100"));
        assert!(snap.steps[1].contains("query.filter [x40] -> matched=5"));
        assert!(snap.steps.iter().any(|s| s.contains("steps omitted")));
    }

    #[test]
    fn two_tier_limits_and_cross_thread_active_request_attribution() {
        let _serial = SCOPE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(node_emit_limit("render.visit"), MAX_HOT_NODE_EMITS);
        assert_eq!(node_emit_limit("text.decode"), MAX_HOT_NODE_EMITS);
        assert_eq!(node_emit_limit("topo.spline_fallback"), MAX_HOT_NODE_EMITS);
        assert_eq!(node_emit_limit("topo.polygonizer"), MAX_DECISION_NODE_EMITS);
        assert_eq!(node_emit_limit("scene.skip"), MAX_DECISION_NODE_EMITS);
        assert_eq!(node_emit_limit("render.skip"), MAX_DECISION_NODE_EMITS);

        clear_global_node_emits();
        for _ in 0..MAX_HOT_NODE_EMITS {
            assert!(allow_or_suppress_node("render.visit"));
        }
        assert!(!allow_or_suppress_node("render.visit"));

        let trace1 = IdentityTrace::begin_scoped("test", "first");
        let worker1 = std::thread::spawn(|| {
            let mut poly_allowed = 0u64;
            for _ in 0..48 {
                if allow_or_suppress_node("topo.polygonizer") {
                    poly_allowed += 1;
                }
            }
            let mut hot_allowed = 0u64;
            for _ in 0..10 {
                if allow_or_suppress_node("render.visit") {
                    hot_allowed += 1;
                }
            }
            record_step("worker.stage", "in", "out");
            (poly_allowed, hot_allowed)
        });
        let (poly1, hot1) = match worker1.join() {
            Ok(res) => res,
            Err(_) => panic!("worker1 thread panicked"),
        };
        assert_eq!(poly1, 48);
        assert_eq!(hot1, MAX_HOT_NODE_EMITS);
        let snap1 = trace1.snapshot_flow();
        assert_eq!(snap1.suppressed_by_node.get("render.visit"), Some(&6));
        assert_eq!(snap1.suppressed_by_node.get("topo.polygonizer"), None);
        assert!(snap1.steps.iter().any(|s| s.contains("worker.stage")));
        drop(trace1);

        assert!(allow_or_suppress_node("render.visit"));

        let trace2 = IdentityTrace::begin_scoped("test", "second");
        let worker2 = std::thread::spawn(|| {
            let mut hot_allowed = 0u64;
            for _ in 0..6 {
                if allow_or_suppress_node("render.visit") {
                    hot_allowed += 1;
                }
            }
            hot_allowed
        });
        let hot2 = match worker2.join() {
            Ok(res) => res,
            Err(_) => panic!("worker2 thread panicked"),
        };
        assert_eq!(hot2, MAX_HOT_NODE_EMITS);
        let snap2 = trace2.snapshot_flow();
        assert_eq!(snap2.suppressed_by_node.get("render.visit"), Some(&2));
        drop(trace2);
    }

    /// Overlapping requests (concurrent Web calls) never adopt work from a thread without a
    /// scope, and a later request never resets the shared window an earlier one counts against.
    #[test]
    fn overlapping_requests_leave_unscoped_work_unattributed() {
        use std::sync::mpsc;
        let _serial = SCOPE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let first = IdentityTrace::begin_scoped("test", "first");
        let (ready_tx, ready_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let second = std::thread::spawn(move || {
            let trace = IdentityTrace::begin_scoped("test", "second");
            // This request's own thread still records into its own scope.
            record_step("second.own", "in", "out");
            ready_tx.send(()).expect("main thread waits");
            go_rx.recv().expect("main thread releases");
            trace.snapshot_flow()
        });
        ready_rx.recv().expect("second request opened");

        let stray = std::thread::spawn(|| {
            record_step("stray.stage", "in", "out");
            (0..10).filter(|_| allow_or_suppress_node("render.visit")).count() as u64
        });
        let stray_allowed = stray.join().expect("unscoped worker");
        // Limited by the shared window, never by (and never counted in) a request.
        assert_eq!(stray_allowed, MAX_HOT_NODE_EMITS);

        let window_started = || {
            GLOBAL_NODE_EMITS
                .get()
                .map(|w| w.lock().unwrap_or_else(|e| e.into_inner()).started)
        };
        let before = window_started();
        let third = IdentityTrace::begin_scoped("test", "third");
        assert!(before.is_some());
        assert_eq!(window_started(), before, "an overlapping request reset the shared window");
        drop(third);

        go_tx.send(()).expect("second request waits");
        let snap2 = second.join().expect("second request thread");
        let snap1 = first.snapshot_flow();
        drop(first);
        for snap in [&snap1, &snap2] {
            assert!(!snap.steps.iter().any(|s| s.contains("stray.stage")), "{:?}", snap.steps);
            assert_eq!(snap.suppressed_by_node.get("render.visit"), None);
        }
        assert!(snap2.steps.iter().any(|s| s.contains("second.own")));
        assert!(!snap1.steps.iter().any(|s| s.contains("second.own")));
    }

    #[test]
    fn out_of_order_drops_keep_sole_surviving_scope_active() {
        let _serial = SCOPE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let a = IdentityTrace::begin_scoped("test", "a");
        let b = IdentityTrace::begin_scoped("test", "b");
        let c = IdentityTrace::begin_scoped("test", "c");
        drop(b);
        drop(c);
        // On a thread without an explicit scope, A is the sole live scope even though B closed before C.
        let survivor = std::thread::spawn(active_flow_tracker).join().expect("thread");
        assert!(survivor.is_some_and(|f| Arc::ptr_eq(&f, &a.flow)));
        drop(a);
    }
}
