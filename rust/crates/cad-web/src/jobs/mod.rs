//! Per-document job deduplication, warm caching, and cooperative disconnect cancellation.
//!
//! Mirrors `web/server/documents/jobs.ts`: concurrent callers asking for the same
//! `(doc_id, key)` share one execution, and the underlying `CancelFlag` is raised
//! only when the last waiting caller disconnects or cancels.

#[cfg(test)]
mod tests;

use crate::backend::WebError;
use cad_kernel::request_ctx::{with_request, CancelFlag};
use cad_runtime::error_classify::CadError;
use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

const MAX_JOBS: usize = 24;

type JobPayload = Arc<dyn Any + Send + Sync>;

/// Cooperative cancellation token with synchronous `on_cancel` listener propagation.
#[derive(Clone)]
pub struct CancelToken {
    inner: Arc<CancelState>,
}

struct CancelState {
    flag: CancelFlag,
    listeners: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(CancelState {
                flag: Arc::new(AtomicBool::new(false)),
                listeners: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn from_flag(flag: CancelFlag) -> Self {
        Self {
            inner: Arc::new(CancelState {
                flag,
                listeners: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn flag(&self) -> CancelFlag {
        Arc::clone(&self.inner.flag)
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.flag.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.inner.flag.store(true, Ordering::Release);
        let callbacks = {
            let mut guard = self
                .inner
                .listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for cb in callbacks {
            cb();
        }
    }

    pub fn subscribe(&self, listener: impl FnOnce() + Send + 'static) {
        let mut guard = self
            .inner
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            drop(guard);
            listener();
        } else {
            guard.push(Box::new(listener));
        }
    }
}

struct JobEntry {
    seq: u64,
    job_token: CancelToken,
    waiters: usize,
    done: bool,
    outcome: Option<Result<JobPayload, WebError>>,
}

struct JobsInner {
    keeps: bool,
    next_seq: u64,
    entries: HashMap<String, Arc<Mutex<JobEntry>>>,
}

/// Deduplicated job coordinator belonging to one [`crate::store::StoredDoc`].
#[derive(Clone)]
pub struct JobCoordinator {
    state: Arc<Mutex<JobsInner>>,
    cv: Arc<Condvar>,
}

impl Default for JobCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl JobCoordinator {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(JobsInner {
                keeps: true,
                next_seq: 0,
                entries: HashMap::new(),
            })),
            cv: Arc::new(Condvar::new()),
        }
    }

    /// Execute `make` once per `(doc, key)` while at least one caller waits, caching
    /// successful results for warm documents (`keeps == true`, capped at `MAX_JOBS`).
    pub fn share<T, F>(&self, key: &str, asker: &CancelToken, make: F) -> Result<T, WebError>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce() -> Result<T, CadError>,
    {
        self.share_inner(key, asker, true, make)
    }

    /// Coalesce concurrent in-flight requests for `(doc, key)` without retaining the finished
    /// payload in `entries` (avoids duplicating large binary caches already owned elsewhere).
    pub fn share_inflight<T, F>(
        &self,
        key: &str,
        asker: &CancelToken,
        make: F,
    ) -> Result<T, WebError>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce() -> Result<T, CadError>,
    {
        self.share_inner(key, asker, false, make)
    }

    fn share_inner<T, F>(
        &self,
        key: &str,
        asker: &CancelToken,
        retain_done: bool,
        make: F,
    ) -> Result<T, WebError>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce() -> Result<T, CadError>,
    {
        let (entry, is_runner) = self.acquire_entry(key)?;
        if is_runner {
            return self.run_as_leader(key, &entry, asker, retain_done, make);
        }
        self.wait_for_entry(key, &entry, asker)
    }

    /// Cache an already-computed value (e.g. `snapshot_version` from `inspect` or `edit`)
    /// when this document is still warm.
    pub fn remember<T: Send + Sync + 'static>(&self, key: &str, value: T) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.keeps || guard.entries.contains_key(key) {
            return;
        }
        evict_oldest_done(&mut guard.entries);
        let seq = guard.next_seq;
        guard.next_seq += 1;
        let payload: JobPayload = Arc::new(value);
        let entry = Arc::new(Mutex::new(JobEntry {
            seq,
            job_token: CancelToken::new(),
            waiters: 0,
            done: true,
            outcome: Some(Ok(payload)),
        }));
        guard.entries.insert(key.to_string(), entry);
    }

    pub fn set_keeping(&self, keeps: bool) {
        if keeps {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.keeps = true;
        } else {
            self.stop_keeping();
        }
    }

    /// Mark the document cold: drop all finished answers while letting active jobs finish.
    pub fn stop_keeping(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.keeps = false;
        guard.entries.retain(|_, entry| {
            let e = entry.lock().unwrap_or_else(|err| err.into_inner());
            !e.done
        });
    }

    /// Cancel all in-flight jobs and clear every entry.
    pub fn clear_jobs(&self) {
        let tokens: Vec<CancelToken> = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            for (_, entry) in guard.entries.drain() {
                let mut e = entry.lock().unwrap_or_else(|err| err.into_inner());
                if !e.done {
                    e.done = true;
                    e.outcome = Some(Err(cancelled_error()));
                    out.push(e.job_token.clone());
                }
            }
            out
        };
        for token in tokens {
            token.cancel();
        }
        self.cv.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn cached_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    fn acquire_entry(&self, key: &str) -> Result<(Arc<Mutex<JobEntry>>, bool), WebError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.entries.get(key) {
            let mut e = existing.lock().unwrap_or_else(|err| err.into_inner());
            if !e.done {
                e.waiters += 1;
            }
            return Ok((Arc::clone(existing), false));
        }

        evict_oldest_done(&mut guard.entries);
        let seq = guard.next_seq;
        guard.next_seq += 1;
        let entry = Arc::new(Mutex::new(JobEntry {
            seq,
            job_token: CancelToken::new(),
            waiters: 1,
            done: false,
            outcome: None,
        }));
        guard.entries.insert(key.to_string(), Arc::clone(&entry));
        Ok((entry, true))
    }

    fn run_as_leader<T, F>(
        &self,
        key: &str,
        entry: &Arc<Mutex<JobEntry>>,
        asker: &CancelToken,
        retain_done: bool,
        make: F,
    ) -> Result<T, WebError>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce() -> Result<T, CadError>,
    {
        let left_guard = self.register_waiter_leave(key, entry, asker);
        let job_flag = {
            let e = entry.lock().unwrap_or_else(|err| err.into_inner());
            e.job_token.flag()
        };
        let raw_result = with_request(Some(job_flag), make);
        let stored_result: Result<JobPayload, WebError> = match raw_result {
            Ok(val) => Ok(Arc::new(val)),
            Err(err) => Err(WebError::from(err)),
        };

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let should_keep = retain_done && guard.keeps && stored_result.is_ok();
            {
                let mut e = entry.lock().unwrap_or_else(|err| err.into_inner());
                e.done = true;
                e.outcome = Some(stored_result.clone());
            }
            if !should_keep {
                if let Some(cur) = guard.entries.get(key) {
                    if Arc::ptr_eq(cur, entry) {
                        guard.entries.remove(key);
                    }
                }
            }
        }
        drop(left_guard);
        self.cv.notify_all();

        if asker.is_cancelled() {
            return Err(cancelled_error());
        }
        downcast_outcome::<T>(stored_result)
    }

    fn wait_for_entry<T: Clone + Send + Sync + 'static>(
        &self,
        key: &str,
        entry: &Arc<Mutex<JobEntry>>,
        asker: &CancelToken,
    ) -> Result<T, WebError> {
        let _leave_guard = self.register_waiter_leave(key, entry, asker);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if asker.is_cancelled() {
                return Err(cancelled_error());
            }
            {
                let e = entry.lock().unwrap_or_else(|err| err.into_inner());
                if let Some(outcome) = &e.outcome {
                    return downcast_outcome::<T>(outcome.clone());
                }
            }
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn register_waiter_leave(
        &self,
        key: &str,
        entry: &Arc<Mutex<JobEntry>>,
        asker: &CancelToken,
    ) -> LeaveGuard {
        let left = Arc::new(AtomicBool::new(false));
        let state_ref = Arc::clone(&self.state);
        let cv_ref = Arc::clone(&self.cv);
        let entry_ref = Arc::clone(entry);
        let key_owned = key.to_string();
        let left_ref = Arc::clone(&left);
        asker.subscribe(move || {
            leave_entry(&state_ref, &cv_ref, &key_owned, &entry_ref, &left_ref);
        });
        LeaveGuard {
            state: Arc::clone(&self.state),
            cv: Arc::clone(&self.cv),
            key: key.to_string(),
            entry: Arc::clone(entry),
            left,
        }
    }
}

fn evict_oldest_done(entries: &mut HashMap<String, Arc<Mutex<JobEntry>>>) {
    if entries.len() < MAX_JOBS {
        return;
    }
    let oldest_done = entries
        .iter()
        .filter_map(|(k, entry)| {
            let e = entry.lock().unwrap_or_else(|err| err.into_inner());
            e.done.then(|| (e.seq, k.clone()))
        })
        .min_by_key(|(seq, _)| *seq)
        .map(|(_, k)| k);
    if let Some(evict_key) = oldest_done {
        entries.remove(&evict_key);
    }
}

struct LeaveGuard {
    state: Arc<Mutex<JobsInner>>,
    cv: Arc<Condvar>,
    key: String,
    entry: Arc<Mutex<JobEntry>>,
    left: Arc<AtomicBool>,
}

impl Drop for LeaveGuard {
    fn drop(&mut self) {
        leave_entry(&self.state, &self.cv, &self.key, &self.entry, &self.left);
    }
}

fn leave_entry(
    state: &Arc<Mutex<JobsInner>>,
    cv: &Arc<Condvar>,
    key: &str,
    entry: &Arc<Mutex<JobEntry>>,
    left: &Arc<AtomicBool>,
) {
    if left.swap(true, Ordering::AcqRel) {
        return;
    }
    let abort_token = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let mut e = entry.lock().unwrap_or_else(|err| err.into_inner());
        if e.done {
            None
        } else {
            e.waiters = e.waiters.saturating_sub(1);
            if e.waiters == 0 {
                if let Some(cur) = guard.entries.get(key) {
                    if Arc::ptr_eq(cur, entry) {
                        guard.entries.remove(key);
                    }
                }
                Some(e.job_token.clone())
            } else {
                None
            }
        }
    };
    if let Some(token) = abort_token {
        token.cancel();
    }
    cv.notify_all();
}

fn downcast_outcome<T: Clone + Send + Sync + 'static>(
    outcome: Result<JobPayload, WebError>,
) -> Result<T, WebError> {
    let payload = outcome?;
    payload
        .downcast_ref::<T>()
        .cloned()
        .ok_or_else(|| WebError::internal("Cached job result type mismatch."))
}

fn cancelled_error() -> WebError {
    WebError::unprocessable("CANCELLED", "This was stopped because it is no longer needed.")
}
