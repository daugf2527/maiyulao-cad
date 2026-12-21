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

pub use cad_kernel::request_ctx::{
    add_identity_elapsed, child_read_scope, count_identity, enter_identity_stats,
    identity_stats_scope, identity_timer, in_child_read, ChildReadGuard, IdentityCounter,
    IdentityStats, IdentityStatsGuard,
};

use cad_kernel::request_ctx::elapsed_us;
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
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
        let on = crate::runtime_config::RuntimeConfig::from_env()
        .trace_jsonl
        .is_some();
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
            $crate::cad_trace::emit($node, $crate::__serde_json::json!({ $($k: $v),* }));
        }
    }};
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
