//! Zero-overhead opt-in key-node JSONL decision tracer (`CADPEEK_TRACE_JSONL`).
//!
//! When `CADPEEK_TRACE_JSONL` is unset (the default in production), `is_enabled()` performs a
//! single `AtomicBool::load(Ordering::Relaxed)` with zero allocations and zero lock acquisitions.
//! When `CADPEEK_TRACE_JSONL=/path/to/trace.jsonl` is set, structured decision records are
//! appended as newline-delimited JSON for offline root-cause auditing.

use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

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
            let rec = serde_json::json!({
                "node": node,
                "data": fields,
            });
            let _ = writeln!(f, "{}", rec);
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
