//! Process-wide request execution context shared across all workspace layers (L0–L5).
//!
//! Centralizes cooperative cancellation (`CancelFlag`), per-request external-XREF policy
//! scoping (`allow_external_xrefs`), request-scoped document identity telemetry
//! (`IdentityStats`), and memory-budget overrides (`memory_limit_override`), plus
//! [`RequestContext`] to capture and propagate all four across Rayon worker threads without
//! any upward dependency on L5 (`mcp_stdio`) and with **zero `thread_local!` destructors**
//! (eliminating glibc `__cxa_thread_atexit_impl` ENOMEM aborts under tight `RLIMIT_AS`, `#261`).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::ThreadId;
use std::time::Instant;

/// Cooperative cancellation token shared across CPU, I/O, and sidecar stages.
pub type CancelFlag = Arc<AtomicBool>;

static ALLOW_EXTERNAL_XREFS_CLI: AtomicBool = AtomicBool::new(false);

/// Thread-scoped value table with zero `thread_local!` state, zero `RandomState` TLS,
/// and a single-atomic-load fast path when no scope is active.
///
/// Each entry is keyed by [`ThreadId`] and removed on RAII guard drop so worker thread exits
/// never register glibc TLS destructors or leak memory.
pub struct ScopedThreadSlot<T> {
    active: AtomicUsize,
    slots: RwLock<Vec<(ThreadId, T)>>,
}

impl<T> Default for ScopedThreadSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ScopedThreadSlot<T> {
    pub const fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            slots: RwLock::new(Vec::new()),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.active.load(Ordering::Acquire) == 0
    }

    #[inline]
    pub fn with<R>(&self, f: impl FnOnce(Option<&T>) -> R) -> R {
        if self.is_empty() {
            return f(None);
        }
        let tid = std::thread::current().id();
        let guard = self.slots.read().unwrap_or_else(|e| e.into_inner());
        let val = guard.iter().find(|(id, _)| *id == tid).map(|(_, v)| v);
        f(val)
    }

    #[inline]
    pub fn with_mut<R>(&self, f: impl FnOnce(Option<&mut T>) -> R) -> R {
        if self.is_empty() {
            return f(None);
        }
        let tid = std::thread::current().id();
        let mut guard = self.slots.write().unwrap_or_else(|e| e.into_inner());
        let val = guard
            .iter_mut()
            .find(|(id, _)| *id == tid)
            .map(|(_, v)| v);
        f(val)
    }

    pub fn replace(&self, value: Option<T>) -> Option<T> {
        if value.is_none() && self.is_empty() {
            return None;
        }
        let tid = std::thread::current().id();
        let mut guard = self.slots.write().unwrap_or_else(|e| e.into_inner());
        match (value, guard.iter().position(|(id, _)| *id == tid)) {
            (Some(v), Some(idx)) => Some(std::mem::replace(&mut guard[idx].1, v)),
            (Some(v), None) => {
                guard.push((tid, v));
                self.active.fetch_add(1, Ordering::Release);
                None
            }
            (None, Some(idx)) => {
                let (_, old) = guard.swap_remove(idx);
                self.active.fetch_sub(1, Ordering::Release);
                Some(old)
            }
            (None, None) => None,
        }
    }
}

static ACTIVE_REQUEST: ScopedThreadSlot<CancelFlag> = ScopedThreadSlot::new();
static ALLOW_EXTERNAL_XREFS_SLOT: ScopedThreadSlot<bool> = ScopedThreadSlot::new();
static IDENTITY_STATS: ScopedThreadSlot<Arc<IdentityStats>> = ScopedThreadSlot::new();
static CHILD_READ: ScopedThreadSlot<bool> = ScopedThreadSlot::new();
static MEMORY_LIMIT_OVERRIDE: ScopedThreadSlot<usize> = ScopedThreadSlot::new();

// ============================================================================
// 1. Cooperative Request Cancellation
// ============================================================================

/// Shared checkpoint for CPU, I/O, and sidecar stages. Outside a tool invocation it is a no-op.
pub fn request_cancelled() -> bool {
    ACTIVE_REQUEST.with(|flag| flag.is_some_and(|flag| flag.load(Ordering::Acquire)))
}

/// Snapshot of the active cancellation token on the current thread, if any.
pub fn current_request() -> Option<CancelFlag> {
    ACTIVE_REQUEST.with(|flag| flag.cloned())
}

/// Bind a cancellation token to the current thread for the duration of `run`,
/// restoring any outer request token on normal return or unwind.
pub fn with_request<T>(flag: Option<CancelFlag>, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<CancelFlag>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = ACTIVE_REQUEST.replace(self.0.take());
        }
    }
    let _restore = Restore(ACTIVE_REQUEST.replace(flag));
    run()
}

// ============================================================================
// 2. Scoped External-XREF Policy
// ============================================================================

/// Scoped RAII guard for per-request `allow_external_xrefs` override (thread-isolated & panic-safe).
#[must_use]
pub struct ExternalXrefsGuard {
    prev: Option<bool>,
}

impl Drop for ExternalXrefsGuard {
    fn drop(&mut self) {
        let _ = ALLOW_EXTERNAL_XREFS_SLOT.replace(self.prev.take());
    }
}

/// Enter a panic-safe, thread-isolated `allow_external_xrefs` scope (for MCP / concurrent requests).
/// An explicit per-request `allow` cleanly overrides the process-level CLI default in both directions.
pub fn enter_allow_external_xrefs(allow: bool) -> ExternalXrefsGuard {
    let prev = ALLOW_EXTERNAL_XREFS_SLOT.replace(Some(allow));
    ExternalXrefsGuard { prev }
}

/// Set the process-level `--allow-external-xrefs` CLI override (default `false` -> `SameDirOrSubdir`).
pub fn set_allow_external_xrefs(allow: bool) {
    ALLOW_EXTERNAL_XREFS_CLI.store(allow, Ordering::Relaxed);
}

/// Return whether external XREF resolution is currently permitted on this thread.
pub fn allow_external_xrefs_enabled() -> bool {
    match ALLOW_EXTERNAL_XREFS_SLOT.with(|v| v.copied()) {
        Some(v) => v,
        None => ALLOW_EXTERNAL_XREFS_CLI.load(Ordering::Relaxed),
    }
}

// ============================================================================
// 2b. Scoped Working-Set Memory Limit Override (propagated across Rayon via RequestContext)
// ============================================================================

/// Active per-request memory-budget override in bytes, if any.
#[inline]
pub fn memory_limit_override() -> Option<usize> {
    MEMORY_LIMIT_OVERRIDE.with(|v| v.copied())
}

/// Scoped RAII guard for per-request memory-budget override.
#[must_use]
pub struct MemoryLimitGuard {
    prev: Option<usize>,
}

impl Drop for MemoryLimitGuard {
    fn drop(&mut self) {
        let _ = MEMORY_LIMIT_OVERRIDE.replace(self.prev.take());
    }
}

/// Install an explicit memory-budget override for the active scope (restored on drop).
pub fn enter_memory_limit_override(limit: Option<usize>) -> MemoryLimitGuard {
    let prev = MEMORY_LIMIT_OVERRIDE.replace(limit);
    MemoryLimitGuard { prev }
}

/// Run `run` with an active memory-budget override (propagates across Rayon via [`RequestContext`]).
pub fn with_memory_limit_override<T>(limit: usize, run: impl FnOnce() -> T) -> T {
    let _guard = enter_memory_limit_override(Some(limit));
    run()
}

// ============================================================================
// 3. Request-Scoped Document Identity Telemetry
// ============================================================================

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

/// Add `n` to `counter` in the active request scope; no-op outside a scope.
#[inline]
pub fn count_identity(counter: IdentityCounter, n: u64) {
    IDENTITY_STATS.with(|stats| {
        if let Some(stats) = stats {
            stats.slot(counter).fetch_add(n, Ordering::Relaxed);
        }
    });
}

/// Snapshot of the active scope, for propagation into Rayon tasks via [`RequestContext`].
pub fn identity_stats_scope() -> Option<Arc<IdentityStats>> {
    IDENTITY_STATS.with(|stats| stats.cloned())
}

fn identity_scope_active() -> bool {
    IDENTITY_STATS.with(|stats| stats.is_some())
}

/// Restores the previously installed scope on drop.
#[must_use]
pub struct IdentityStatsGuard(Option<Arc<IdentityStats>>);

impl Drop for IdentityStatsGuard {
    fn drop(&mut self) {
        let _ = IDENTITY_STATS.replace(self.0.take());
    }
}

pub fn enter_identity_stats(stats: Option<Arc<IdentityStats>>) -> IdentityStatsGuard {
    IdentityStatsGuard(IDENTITY_STATS.replace(stats))
}

/// Restores the previous child-read flag on drop; inert outside a scope.
#[must_use]
pub struct ChildReadGuard(Option<Option<bool>>);

impl Drop for ChildReadGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            let _ = CHILD_READ.replace(previous);
        }
    }
}

/// Mark file reads as XREF child reads (`child_hashes` instead of `host_hashes`).
pub fn child_read_scope() -> ChildReadGuard {
    ChildReadGuard(identity_scope_active().then(|| CHILD_READ.replace(Some(true))))
}

pub fn in_child_read() -> bool {
    CHILD_READ.with(|v| v.copied().unwrap_or(false))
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

pub fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

// ============================================================================
// 4. Cross-Thread Request Context Snapshot
// ============================================================================

/// Snapshot before scheduling. Install inside *each* Rayon task since workers
/// can steal tasks from a caller with a different request context.
#[derive(Clone)]
pub struct RequestContext {
    cancellation: Option<CancelFlag>,
    allow_external_xrefs: bool,
    identity: Option<Arc<IdentityStats>>,
    memory_limit_override: Option<usize>,
}

impl RequestContext {
    pub fn capture() -> Self {
        Self {
            cancellation: current_request(),
            allow_external_xrefs: allow_external_xrefs_enabled(),
            identity: identity_stats_scope(),
            memory_limit_override: memory_limit_override(),
        }
    }

    pub fn run<T>(&self, run: impl FnOnce() -> T) -> T {
        let _identity = enter_identity_stats(self.identity.clone());
        let _xrefs = enter_allow_external_xrefs(self.allow_external_xrefs);
        let _mem_limit = enter_memory_limit_override(self.memory_limit_override);
        with_request(self.cancellation.clone(), run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_request_nests_and_restores_across_clear() {
        assert!(!request_cancelled());
        assert!(current_request().is_none());

        let flag = Arc::new(AtomicBool::new(true));
        with_request(Some(flag.clone()), || {
            assert!(request_cancelled());
            assert!(current_request().is_some());
            with_request(None, || {
                assert!(!request_cancelled());
                assert!(current_request().is_none());
            });
            assert!(request_cancelled());
        });

        assert!(!request_cancelled());
        assert!(current_request().is_none());
    }

    #[test]
    fn request_context_propagates_across_threads() {
        let flag = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(IdentityStats::default());
        let ctx = {
            let _id = enter_identity_stats(Some(Arc::clone(&stats)));
            let _xref = enter_allow_external_xrefs(true);
            with_memory_limit_override(4096, || {
                with_request(Some(Arc::clone(&flag)), RequestContext::capture)
            })
        };

        assert!(!request_cancelled());
        assert!(!allow_external_xrefs_enabled());
        assert!(identity_stats_scope().is_none());
        assert!(memory_limit_override().is_none());

        flag.store(true, Ordering::Release);
        std::thread::scope(|s| {
            s.spawn(|| {
                ctx.run(|| {
                    assert!(request_cancelled());
                    assert!(allow_external_xrefs_enabled());
                    assert_eq!(memory_limit_override(), Some(4096));
                    count_identity(IdentityCounter::Stats, 3);
                });
                assert!(!request_cancelled());
                assert!(!allow_external_xrefs_enabled());
                assert!(identity_stats_scope().is_none());
                assert!(memory_limit_override().is_none());
            });
        });

        assert_eq!(stats.get(IdentityCounter::Stats), 3);
    }
}
