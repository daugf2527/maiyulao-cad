//! Zero-overhead opt-in key-node JSONL decision tracer (`CADPEEK_TRACE_JSONL`).
//!
//! When `CADPEEK_TRACE_JSONL` is unset (the default in production), `is_enabled()` performs a
//! single `AtomicBool::load(Ordering::Relaxed)` with zero allocations and zero lock acquisitions.
//! When `CADPEEK_TRACE_JSONL=/path/to/trace.jsonl` is set, structured decision records are
//! appended as newline-delimited JSON for offline root-cause auditing.
//!
//! Document identity counters are request-scoped: [`IdentityTrace`] installs an
//! [`IdentityStats`] scope only while tracing is enabled and emits one `identity.summary`
//! record when the CLI command or MCP `tools/call` ends. Without a scope every counter call
//! is a single thread-local read.

use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

static ENABLED_INIT: OnceLock<bool> = OnceLock::new();
static ENABLED_FLAG: AtomicBool = AtomicBool::new(false);
static TRACE_FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();

#[inline]
pub fn is_enabled() -> bool {
    if ENABLED_FLAG.load(Ordering::Relaxed) {
        return true;
    }
    *ENABLED_INIT.get_or_init(|| {
        let on = std::env::var("CADPEEK_TRACE_JSONL")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        if on {
            ENABLED_FLAG.store(true, Ordering::Relaxed);
        }
        on
    })
}

pub fn emit(node: &str, fields: Value) {
    if !is_enabled() {
        return;
    }
    let handle = TRACE_FILE.get_or_init(|| {
        let path = std::env::var("CADPEEK_TRACE_JSONL").ok()?;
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
                "data": fields,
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
            $crate::cad_trace::emit($node, serde_json::json!({ $($k: $v),* }));
        }
    }};
}

/// Per-request document identity counters (see `identity.summary`).
#[derive(Default, Debug)]
pub struct IdentityStats {
    identity_computes: AtomicU64,
    identity_cold_paths: AtomicU64,
    host_hashes: AtomicU64,
    child_hashes: AtomicU64,
    hashed_bytes: AtomicU64,
    stats: AtomicU64,
    xref_replays: AtomicU64,
    child_parses: AtomicU64,
    identity_us: AtomicU64,
}

#[derive(Clone, Copy, Debug)]
pub enum IdentityCounter {
    IdentityComputes,
    IdentityColdPaths,
    HostHashes,
    ChildHashes,
    HashedBytes,
    Stats,
    XrefReplays,
    ChildParses,
    IdentityUs,
}

impl IdentityStats {
    fn slot(&self, counter: IdentityCounter) -> &AtomicU64 {
        match counter {
            IdentityCounter::IdentityComputes => &self.identity_computes,
            IdentityCounter::IdentityColdPaths => &self.identity_cold_paths,
            IdentityCounter::HostHashes => &self.host_hashes,
            IdentityCounter::ChildHashes => &self.child_hashes,
            IdentityCounter::HashedBytes => &self.hashed_bytes,
            IdentityCounter::Stats => &self.stats,
            IdentityCounter::XrefReplays => &self.xref_replays,
            IdentityCounter::ChildParses => &self.child_parses,
            IdentityCounter::IdentityUs => &self.identity_us,
        }
    }

    pub fn get(&self, counter: IdentityCounter) -> u64 {
        self.slot(counter).load(Ordering::Relaxed)
    }
}

thread_local! {
    static IDENTITY_STATS: RefCell<Option<Arc<IdentityStats>>> = const { RefCell::new(None) };
    static CHILD_READ: Cell<bool> = const { Cell::new(false) };
}

/// Add `n` to `counter` in the active request scope; no-op outside a scope.
#[inline]
pub fn count_identity(counter: IdentityCounter, n: u64) {
    IDENTITY_STATS.with_borrow(|stats| {
        if let Some(stats) = stats {
            stats.slot(counter).fetch_add(n, Ordering::Relaxed);
        }
    });
}

/// Snapshot of the active scope, for propagation into Rayon tasks via `RequestContext`.
pub fn identity_stats_scope() -> Option<Arc<IdentityStats>> {
    IDENTITY_STATS.with_borrow(Clone::clone)
}

fn identity_scope_active() -> bool {
    IDENTITY_STATS.with_borrow(Option::is_some)
}

/// Restores the previously installed scope on drop.
#[must_use]
pub struct IdentityStatsGuard(Option<Arc<IdentityStats>>);

impl Drop for IdentityStatsGuard {
    fn drop(&mut self) {
        IDENTITY_STATS.set(self.0.take());
    }
}

pub fn enter_identity_stats(stats: Option<Arc<IdentityStats>>) -> IdentityStatsGuard {
    IdentityStatsGuard(IDENTITY_STATS.replace(stats))
}

/// Restores the previous child-read flag on drop; inert outside a scope.
#[must_use]
pub struct ChildReadGuard(Option<bool>);

impl Drop for ChildReadGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            CHILD_READ.set(previous);
        }
    }
}

/// Mark file reads as XREF child reads (`child_hashes` instead of `host_hashes`).
pub fn child_read_scope() -> ChildReadGuard {
    ChildReadGuard(identity_scope_active().then(|| CHILD_READ.replace(true)))
}

pub fn in_child_read() -> bool {
    CHILD_READ.get()
}

/// Start time for `identity_us`; `None` (no clock read) outside a scope.
pub fn identity_timer() -> Option<Instant> {
    identity_scope_active().then(Instant::now)
}

pub fn add_identity_elapsed(start: Option<Instant>) {
    if let Some(start) = start {
        count_identity(IdentityCounter::IdentityUs, elapsed_us(start));
    }
}

fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// One `identity.summary` record per CLI command or MCP `tools/call`, emitted on drop.
pub struct IdentityTrace {
    stats: Arc<IdentityStats>,
    started: Instant,
    verb: String,
    transport: &'static str,
    _scope: IdentityStatsGuard,
}

impl IdentityTrace {
    /// Install a fresh counter scope on this thread; `None` unless tracing is enabled.
    pub fn begin(transport: &'static str, verb: &str) -> Option<Self> {
        if !is_enabled() {
            return None;
        }
        let stats = Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(Arc::clone(&stats)));
        Some(Self {
            stats,
            started: Instant::now(),
            verb: verb.to_owned(),
            transport,
            _scope: scope,
        })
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
    }
}
