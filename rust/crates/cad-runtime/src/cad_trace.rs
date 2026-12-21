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
//! Document identity counters and execution-step data-flow traces are request-scoped:
//! [`IdentityTrace`] installs an [`IdentityStats`] scope only while tracing is enabled and emits
//! both `identity.summary` (exact 12-field contract) and `flow.trajectory` when the CLI command,
//! MCP `tools/call`, or PyO3 call ends.

pub use cad_kernel::request_ctx::{
    add_identity_elapsed, child_read_scope, count_identity, enter_identity_stats,
    identity_stats_scope, identity_timer, in_child_read, ChildReadGuard, IdentityCounter,
    IdentityStats, IdentityStatsGuard,
};

use cad_kernel::request_ctx::elapsed_us;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

struct GlobalNodeWindow {
    started: Instant,
    emits: BTreeMap<String, u64>,
}

static ENABLED_INIT: OnceLock<bool> = OnceLock::new();
static ENABLED_FLAG: AtomicBool = AtomicBool::new(false);
static TRACE_FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
static ACTIVE_FLOW_SCOPES: AtomicUsize = AtomicUsize::new(0);
static FLOW_BY_STATS: OnceLock<Mutex<BTreeMap<usize, Weak<Mutex<FlowTracker>>>>> = OnceLock::new();
static ACTIVE_FLOW: OnceLock<Mutex<Option<Weak<Mutex<FlowTracker>>>>> = OnceLock::new();
static GLOBAL_NODE_EMITS: OnceLock<Mutex<GlobalNodeWindow>> = OnceLock::new();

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

fn is_exempt_node(node: &str) -> bool {
    matches!(node, "identity.summary" | "flow.trajectory" | "measure.disk")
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
    let mtx = ACTIVE_FLOW.get_or_init(|| Mutex::new(None));
    let guard = mtx.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().and_then(Weak::upgrade)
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

pub fn emit(node: &str, fields: Value) {
    if !is_enabled() {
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
    let handle = TRACE_FILE.get_or_init(|| {
        let path = crate::runtime_config::RuntimeConfig::from_env().trace_jsonl?;
        let p = path.trim();
        if p.is_empty() {
            return None;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
            .map(Mutex::new)
    });
    if let Some(mtx) = handle {
        if let Ok(mut f) = mtx.lock() {
            let ts_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let tid = format!("{:?}", std::thread::current().id());
            let rec = serde_json::json!({
                "ts_ms": ts_ms,
                "tid": tid,
                "node": node,
                "data": payload,
            });
            // Serialize the entire JSONL record + newline into one buffer and issue a single
            // `write_all` call so O_APPEND stays atomic across concurrent processes (#5.24).
            if let Ok(mut buf) = serde_json::to_vec(&rec) {
                buf.push(b'\n');
                let _ = f.write_all(&buf);
            }
        }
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
    head: Vec<FlowStep>,
    tail: VecDeque<FlowStep>,
    next_seq: usize,
    steps_total: u64,
    steps_omitted: u64,
    emits_by_node: BTreeMap<String, u64>,
    suppressed_by_node: BTreeMap<String, u64>,
    ok: bool,
    outcome_note: Option<String>,
}

impl Default for FlowTracker {
    fn default() -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            next_seq: 0,
            steps_total: 0,
            steps_omitted: 0,
            emits_by_node: BTreeMap::new(),
            suppressed_by_node: BTreeMap::new(),
            ok: true,
            outcome_note: None,
        }
    }
}

struct FlowSnapshot {
    ok: bool,
    outcome_note: Option<String>,
    steps_total: u64,
    steps_omitted: u64,
    suppressed_events: u64,
    suppressed_by_node: BTreeMap<String, u64>,
    steps: Vec<String>,
}

impl FlowTracker {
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
        self.ok = ok;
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
        let suppressed_events: u64 = self.suppressed_by_node.values().copied().sum();
        FlowSnapshot {
            ok: self.ok,
            outcome_note: self.outcome_note.clone(),
            steps_total: self.steps_total,
            steps_omitted: self.steps_omitted,
            suppressed_events,
            suppressed_by_node: self.suppressed_by_node.clone(),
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

/// One `identity.summary` + one `flow.trajectory` record per CLI command, MCP `tools/call`,
/// or PyO3 call, emitted on drop.
pub struct IdentityTrace {
    stats: Arc<IdentityStats>,
    flow: Arc<Mutex<FlowTracker>>,
    stats_key: usize,
    started: Instant,
    verb: String,
    transport: &'static str,
    prev_active: Option<Weak<Mutex<FlowTracker>>>,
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
        {
            let map = FLOW_BY_STATS.get_or_init(|| Mutex::new(BTreeMap::new()));
            let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(stats_key, Arc::downgrade(&flow));
        }
        let prev_active = {
            let mtx = ACTIVE_FLOW.get_or_init(|| Mutex::new(None));
            let mut guard = mtx.lock().unwrap_or_else(|e| e.into_inner());
            guard.replace(Arc::downgrade(&flow))
        };
        ACTIVE_FLOW_SCOPES.fetch_add(1, Ordering::Relaxed);
        clear_global_node_emits();
        let scope = enter_identity_stats(Some(Arc::clone(&stats)));
        Self {
            stats,
            flow,
            stats_key,
            started: Instant::now(),
            verb: verb.to_owned(),
            transport,
            prev_active,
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
        traj.insert("ok".into(), Value::Bool(snap.ok));
        if let Some(note) = snap.outcome_note {
            traj.insert("outcome".into(), Value::String(note));
        }
        traj.insert("steps_total".into(), serde_json::json!(snap.steps_total));
        traj.insert("steps_omitted".into(), serde_json::json!(snap.steps_omitted));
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
        if let Some(map) = FLOW_BY_STATS.get() {
            let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.stats_key);
        }
        if let Some(mtx) = ACTIVE_FLOW.get() {
            let mut guard = mtx.lock().unwrap_or_else(|e| e.into_inner());
            let self_weak = Arc::downgrade(&self.flow);
            if guard.as_ref().is_some_and(|w| w.ptr_eq(&self_weak)) {
                *guard = self.prev_active.take().filter(|w| w.strong_count() > 0);
            }
        }
        ACTIVE_FLOW_SCOPES.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(!snap.ok);
        assert_eq!(snap.suppressed_events, 46);
        assert!(snap.steps.len() <= MAX_FLOW_HEAD_STEPS + MAX_FLOW_TAIL_STEPS + 1);
        assert!(snap.steps.iter().all(|s| s.chars().count() <= MAX_FLOW_STEP_CHARS));
        assert!(snap.steps[0].starts_with("#1 doc.load(plan.dxf) -> parse,ents=100"));
        assert!(snap.steps[1].contains("query.filter [x40] -> matched=5"));
        assert!(snap.steps.iter().any(|s| s.contains("steps omitted")));
    }

    #[test]
    fn two_tier_limits_and_cross_thread_active_request_attribution() {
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
}
