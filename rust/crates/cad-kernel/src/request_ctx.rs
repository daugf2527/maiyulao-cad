//! Process-wide request execution context shared across all workspace layers (L0–L5).
//!
//! Centralizes cooperative cancellation (`CancelFlag`), per-request external-XREF policy
//! scoping (`allow_external_xrefs`), and request-scoped document identity telemetry
//! (`IdentityStats`), plus [`RequestContext`] to capture and propagate all three across
//! Rayon worker threads without any upward dependency on L5 (`mcp_stdio`).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Cooperative cancellation token shared across CPU, I/O, and sidecar stages.
pub type CancelFlag = Arc<AtomicBool>;

static ALLOW_EXTERNAL_XREFS_CLI: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ACTIVE_REQUEST: RefCell<Option<CancelFlag>> = const { RefCell::new(None) };
    static ALLOW_EXTERNAL_XREFS_TLS: Cell<Option<bool>> = const { Cell::new(None) };
    static IDENTITY_STATS: RefCell<Option<Arc<IdentityStats>>> = const { RefCell::new(None) };
    static CHILD_READ: Cell<bool> = const { Cell::new(false) };
}

// ============================================================================
// 1. Cooperative Request Cancellation
// ============================================================================

/// Shared checkpoint for CPU, I/O, and sidecar stages. Outside a tool invocation it is a no-op.
pub fn request_cancelled() -> bool {
    ACTIVE_REQUEST.with_borrow(|flag| {
        flag.as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
}

/// Snapshot of the active cancellation token on the current thread, if any.
pub fn current_request() -> Option<CancelFlag> {
    ACTIVE_REQUEST.with_borrow(Clone::clone)
}

/// Bind a cancellation token to the current thread for the duration of `run`,
/// restoring any outer request token on normal return or unwind.
pub fn with_request<T>(flag: Option<CancelFlag>, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<CancelFlag>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_REQUEST.set(self.0.take());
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
        let prev = self.prev;
        let _ = ALLOW_EXTERNAL_XREFS_TLS.try_with(|c| c.set(prev));
    }
}

/// Enter a panic-safe, thread-isolated `allow_external_xrefs` scope (for MCP / concurrent requests).
/// An explicit per-request `allow` cleanly overrides the process-level CLI default in both directions.
pub fn enter_allow_external_xrefs(allow: bool) -> ExternalXrefsGuard {
    let prev = ALLOW_EXTERNAL_XREFS_TLS.with(|c| {
        let old = c.get();
        c.set(Some(allow));
        old
    });
    ExternalXrefsGuard { prev }
}

/// Set the process-level `--allow-external-xrefs` CLI override (default `false` -> `SameDirOrSubdir`).
pub fn set_allow_external_xrefs(allow: bool) {
    ALLOW_EXTERNAL_XREFS_CLI.store(allow, Ordering::Relaxed);
}

/// Return whether external XREF resolution is currently permitted on this thread.
pub fn allow_external_xrefs_enabled() -> bool {
    match ALLOW_EXTERNAL_XREFS_TLS.try_with(|c| c.get()).ok().flatten() {
        Some(v) => v,
        None => ALLOW_EXTERNAL_XREFS_CLI.load(Ordering::Relaxed),
    }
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
    IDENTITY_STATS.with_borrow(|stats| {
        if let Some(stats) = stats {
            stats.slot(counter).fetch_add(n, Ordering::Relaxed);
        }
    });
}

/// Snapshot of the active scope, for propagation into Rayon tasks via [`RequestContext`].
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
}

impl RequestContext {
    pub fn capture() -> Self {
        Self {
            cancellation: current_request(),
            allow_external_xrefs: allow_external_xrefs_enabled(),
            identity: identity_stats_scope(),
        }
    }

    pub fn run<T>(&self, run: impl FnOnce() -> T) -> T {
        let _identity = enter_identity_stats(self.identity.clone());
        let _xrefs = enter_allow_external_xrefs(self.allow_external_xrefs);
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
            with_request(Some(Arc::clone(&flag)), RequestContext::capture)
        };

        assert!(!request_cancelled());
        assert!(!allow_external_xrefs_enabled());
        assert!(identity_stats_scope().is_none());

        flag.store(true, Ordering::Release);
        std::thread::scope(|s| {
            s.spawn(|| {
                ctx.run(|| {
                    assert!(request_cancelled());
                    assert!(allow_external_xrefs_enabled());
                    count_identity(IdentityCounter::Stats, 3);
                });
                assert!(!request_cancelled());
                assert!(!allow_external_xrefs_enabled());
                assert!(identity_stats_scope().is_none());
            });
        });

        assert_eq!(stats.get(IdentityCounter::Stats), 3);
    }
}
