//! Optional compute-pool dispatch hook registered by embedding layers (PyO3).
//!
//! Keeps outer request orchestration, blocking `KeyLocks`, and `ScopedThreadSlot`
//! state (`REQUEST_SNAPSHOT`, `ACTIVE_DOC_SCENES`) on the caller's OS thread while
//! dispatching pure-CPU Rayon parallel phases onto a private thread pool. This
//! prevents Rayon work-stealing from re-entering `KeyLocks` on the same worker
//! thread (self-deadlock / AB-BA deadlock) or hijacking another request's snapshot.
use std::sync::OnceLock;

/// Runs a caller-borrowed `FnMut() + Send` closure on the registered compute pool.
pub type PoolRunner = fn(&mut (dyn FnMut() + Send));
/// Reports the worker count of the registered compute pool without touching Rayon's global pool.
pub type PoolThreads = fn() -> usize;

struct RegisteredPool {
    run: PoolRunner,
    threads: PoolThreads,
}

static COMPUTE_POOL: OnceLock<RegisteredPool> = OnceLock::new();

/// Register the process compute pool hook. First registration wins (idempotent).
pub fn register_compute_pool(run: PoolRunner, threads: PoolThreads) {
    let _ = COMPUTE_POOL.set(RegisteredPool { run, threads });
}

/// Return the registered pool's thread count, or `None` when callers use the global pool directly.
#[inline]
pub fn compute_pool_threads() -> Option<usize> {
    COMPUTE_POOL.get().map(|p| (p.threads)())
}

/// Execute a pure-CPU parallel phase on the registered compute pool when present,
/// forwarding the caller's [`cad_kernel::request_ctx::RequestContext`] onto the worker thread.
///
/// When no custom pool is registered (CLI / standalone MCP), executes `f` directly with zero
/// overhead.
#[inline]
pub fn run_in_compute_pool<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let Some(pool) = COMPUTE_POOL.get() else {
        return f();
    };
    let ctx = cad_kernel::request_ctx::RequestContext::capture();
    let mut input = Some(f);
    let mut output: Option<T> = None;
    let mut trampoline = || {
        if let Some(job) = input.take() {
            output = Some(ctx.run(job));
        }
    };
    (pool.run)(&mut trampoline);
    match output {
        Some(value) => value,
        None => unreachable!("registered compute pool runner did not execute job"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn run_on_scoped_thread(job: &mut (dyn FnMut() + Send)) {
        std::thread::scope(|s| {
            s.spawn(|| job()).join().expect("scoped runner panicked");
        });
    }

    fn scoped_threads() -> usize {
        2
    }

    #[test]
    fn compute_pool_forwards_request_context_across_os_threads() {
        register_compute_pool(run_on_scoped_thread, scoped_threads);
        assert_eq!(compute_pool_threads(), Some(2));
        let caller_tid = std::thread::current().id();
        let cancel = Arc::new(AtomicBool::new(true));
        let (worker_tid, saw_cancel) =
            cad_kernel::request_ctx::with_request(Some(cancel), || {
                run_in_compute_pool(|| {
                    (
                        std::thread::current().id(),
                        cad_kernel::request_ctx::request_cancelled(),
                    )
                })
            });
        assert_ne!(worker_tid, caller_tid);
        assert!(saw_cancel);
    }
}
