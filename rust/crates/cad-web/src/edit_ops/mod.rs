//! Edit request validation, operation lowering, refusal translation, and concurrent
//! protected-object filtering (`web/server/editing/`).

pub mod checks;
pub mod leave_out;
pub mod operations;
pub mod refusal;
pub mod request;

#[cfg(test)]
mod tests;

pub use checks::{
    is_handle, is_line, is_long_text, is_name, Shape, HATCH_PATTERNS, JUSTIFIES, LINE_WEIGHTS,
    MAX_CELLS, MAX_FIELDS, MAX_FILL_HOLES, MAX_FILL_POINTS, MAX_LEADER_POINTS, MAX_LONG_TEXT,
    MAX_NAME, MAX_NOTES, MAX_POINTS, MAX_TARGETS, MAX_TEXT,
};
pub use leave_out::{leave_out, Refusal};
pub use operations::{
    additions, additions_with_order, curve_operation, each_operation, needs_more_than,
    OperationStep,
};
pub use refusal::{blamed, explain};
pub use request::{parse_edit, EditAction, EditRequest, EditTarget};

use crate::backend::{map_cad_error, WebCadBackend, WebError};
use crate::jobs::CancelToken;
use crate::store::{DocPlan, DocStore, DocSummary, StoredDoc, TempSpec};
use cad_kernel::request_ctx::with_request;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const MAX_PROTECTED_WAIT: Duration = Duration::from_secs(10);

/// Result of `POST /api/docs/:id/edit` (`web/shared/types.ts::EditResult`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditOutcome {
    pub doc: DocSummary,
    pub skipped: Vec<String>,
}

struct EditCtx<'a> {
    store: &'a DocStore,
    doc: &'a StoredDoc,
    asker: &'a CancelToken,
    backend: &'a dyn WebCadBackend,
}

struct DeadlineWatchdog {
    state: Arc<(Mutex<bool>, Condvar)>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl DeadlineWatchdog {
    fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(false), Condvar::new())),
            handle: Mutex::new(None),
        }
    }

    fn arm(&self, probe_token: &CancelToken, timeout_hit: &Arc<AtomicBool>) {
        let mut handle_guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if handle_guard.is_some() {
            return;
        }
        let state = Arc::clone(&self.state);
        let token = probe_token.clone();
        let hit = Arc::clone(timeout_hit);
        if let Ok(handle) = std::thread::Builder::new()
            .name("cad-web-edit-deadline".to_string())
            .spawn(move || {
                let (mtx, cv) = &*state;
                let mut finished = mtx.lock().unwrap_or_else(|e| e.into_inner());
                let start = std::time::Instant::now();
                while !*finished {
                    let remaining = MAX_PROTECTED_WAIT.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        hit.store(true, Ordering::Release);
                        token.cancel();
                        return;
                    }
                    let (next_guard, wait_res) = cv
                        .wait_timeout(finished, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    finished = next_guard;
                    if !*finished && (wait_res.timed_out() || start.elapsed() >= MAX_PROTECTED_WAIT)
                    {
                        hit.store(true, Ordering::Release);
                        token.cancel();
                        return;
                    }
                }
            })
        {
            *handle_guard = Some(handle);
        }
    }

    fn disarm(&self) {
        {
            let (mtx, cv) = &*self.state;
            *mtx.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            drop(h.join());
        }
    }
}

/// Apply an [`EditRequest`] to `doc`, creating a new immutable document version on disk.
pub fn edit_doc(
    store: &DocStore,
    doc: &StoredDoc,
    req: &EditRequest,
    asker: &CancelToken,
    backend: &dyn WebCadBackend,
) -> Result<EditOutcome, WebError> {
    let ctx = EditCtx {
        store,
        doc,
        asker,
        backend,
    };
    match &req.action {
        EditAction::Add(add) => {
            let ops = additions(add);
            change_together(&ctx, &ops)
        }
        EditAction::Curve(curve) => {
            let ops = vec![curve_operation(curve, &req.targets)];
            change_together(&ctx, &ops)
        }
        EditAction::Each(each) => change_each(&ctx, each, &req.targets),
    }
}

fn reject_if_degraded(res: Value) -> Result<Value, WebError> {
    if res.get("degraded").and_then(Value::as_bool) == Some(true) {
        return Err(WebError::unprocessable(
            "LOSSY_WRITE_REFUSED",
            "The edit would lose drawing data.",
        ));
    }
    Ok(res)
}

fn is_unchanged_draw_order(res: &Value) -> bool {
    let Some(changes) = res.get("changes").and_then(Value::as_array) else {
        return false;
    };
    changes.len() == 1
        && changes[0].get("op").and_then(Value::as_str) == Some("draw_order")
        && changes[0].get("changed").and_then(Value::as_bool) == Some(false)
}

fn change_together(ctx: &EditCtx<'_>, operations: &[Value]) -> Result<EditOutcome, WebError> {
    let snapshot_version = doc_fingerprint(ctx.doc, ctx.asker, ctx.backend)?;
    let written: Mutex<Option<Value>> = Mutex::new(None);
    let next = ctx.store.create_doc(
        &ctx.doc.name,
        DocPlan {
            planned_bytes: ctx.doc.bytes,
            family: Some(Arc::clone(&ctx.doc.family)),
            is_new: ctx.doc.is_new,
        },
        |out| {
            let res = with_request(Some(ctx.asker.flag()), || {
                ctx.backend
                    .apply_edit_json(&ctx.doc.file, &snapshot_version, operations, out)
            })
            .map_err(map_cad_error)
            .and_then(reject_if_degraded)
            .map_err(explain)?;
            if is_unchanged_draw_order(&res) {
                return Err(WebError::unprocessable(
                    "EDIT_SAME_ORDER",
                    "These objects are already in that order.",
                ));
            }
            *written.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
            Ok(())
        },
    )?;
    if let Some(val) = written.into_inner().unwrap_or_else(|e| e.into_inner()) {
        remember_fingerprint(&next, &val);
    }
    Ok(EditOutcome {
        doc: next.summary(),
        skipped: Vec::new(),
    })
}

struct ProbeState<'a> {
    ctx: &'a EditCtx<'a>,
    snapshot_version: String,
    ext: String,
    probe_token: CancelToken,
    timeout_hit: Arc<AtomicBool>,
    watchdog: DeadlineWatchdog,
    reason: Mutex<Option<WebError>>,
    written_out: Mutex<Option<Value>>,
}

impl ProbeState<'_> {
    fn run_attempt(
        &self,
        action: &request::EachAction,
        left: &[EditTarget],
        out_path: &Path,
        last: bool,
    ) -> Result<Refusal, WebError> {
        if self.probe_token.is_cancelled() {
            return Err(probe_abort_error(self.ctx.asker, &self.timeout_hit));
        }
        let steps = each_operation(action, left);
        let ops: Vec<Value> = steps.iter().map(|s| s.operation.clone()).collect();
        let owners: Vec<String> = steps.iter().map(|s| s.owner.clone()).collect();
        let res = with_request(Some(self.probe_token.flag()), || {
            if last {
                self.ctx
                    .backend
                    .apply_edit_json(&self.ctx.doc.file, &self.snapshot_version, &ops, out_path)
                    .map_err(map_cad_error)
                    .and_then(reject_if_degraded)
            } else {
                self.ctx.store.with_temp(
                    self.ctx.doc,
                    TempSpec {
                        ext: &self.ext,
                        planned_bytes: self.ctx.doc.bytes,
                    },
                    |tmp| {
                        self.ctx
                            .backend
                            .apply_edit_json(&self.ctx.doc.file, &self.snapshot_version, &ops, tmp)
                            .map_err(map_cad_error)
                            .and_then(reject_if_degraded)
                            .map(|_| ())
                    },
                    |_| Ok(Value::Null),
                )
            }
        });
        match res {
            Ok(val) => {
                if last {
                    *self.written_out.lock().unwrap_or_else(|e| e.into_inner()) = Some(val);
                }
                Ok(Refusal::default())
            }
            Err(web_err) => {
                if self.probe_token.is_cancelled() {
                    return Err(probe_abort_error(self.ctx.asker, &self.timeout_hit));
                }
                let handles = blamed(&web_err.message, &owners);
                let explained = explain(web_err);
                if handles.is_empty() {
                    self.probe_token.cancel();
                    return Err(explained);
                }
                let linked = explained.code == "EDIT_LINKED";
                *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(explained);
                self.watchdog.arm(&self.probe_token, &self.timeout_hit);
                Ok(Refusal { handles, linked })
            }
        }
    }
}

fn change_each(
    ctx: &EditCtx<'_>,
    action: &request::EachAction,
    targets: &[EditTarget],
) -> Result<EditOutcome, WebError> {
    if needs_more_than(MAX_TARGETS, action, targets) {
        return Err(WebError::unprocessable(
            "EDIT_TOO_MANY",
            "That is too many changes at once.",
        ));
    }
    let snapshot_version = doc_fingerprint(ctx.doc, ctx.asker, ctx.backend)?;
    let ext = ctx
        .doc
        .file
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_else(|| ".dwg".to_string());

    let probe_token = CancelToken::new();
    let p_clone = probe_token.clone();
    ctx.asker.subscribe(move || p_clone.cancel());

    let probe = ProbeState {
        ctx,
        snapshot_version,
        ext,
        probe_token,
        timeout_hit: Arc::new(AtomicBool::new(false)),
        watchdog: DeadlineWatchdog::new(),
        reason: Mutex::new(None),
        written_out: Mutex::new(None),
    };
    let changed_out: Mutex<Vec<EditTarget>> = Mutex::new(Vec::new());

    let next = ctx.store.create_doc(
        &ctx.doc.name,
        DocPlan {
            planned_bytes: ctx.doc.bytes,
            family: Some(Arc::clone(&ctx.doc.family)),
            is_new: ctx.doc.is_new,
        },
        |out_path| {
            let leave_res = leave_out(targets.to_vec(), |left, last| {
                probe.run_attempt(action, left, out_path, last)
            });
            probe.watchdog.disarm();
            let changed = match leave_res {
                Ok(list) => list,
                Err(err) => {
                    probe.probe_token.cancel();
                    if probe.timeout_hit.load(Ordering::Acquire) && !ctx.asker.is_cancelled() {
                        return Err(WebError::unprocessable(
                            "EDIT_MOSTLY",
                            "Too many of these objects are protected.",
                        ));
                    }
                    return Err(err);
                }
            };
            if changed.is_empty() {
                if targets.len() > 1 {
                    return Err(WebError::unprocessable(
                        "EDIT_NONE",
                        "All of these objects are protected.",
                    ));
                }
                return Err(probe
                    .reason
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_else(|| {
                        WebError::unprocessable("EDIT_NONE", "All of these objects are protected.")
                    }));
            }
            *changed_out.lock().unwrap_or_else(|e| e.into_inner()) = changed;
            Ok(())
        },
    )?;

    if let Some(val) = probe
        .written_out
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
    {
        remember_fingerprint(&next, &val);
    }
    let changed = changed_out.into_inner().unwrap_or_else(|e| e.into_inner());
    let done: HashSet<&str> = changed.iter().map(|t| t.handle_hex.as_str()).collect();
    let skipped = targets
        .iter()
        .filter(|t| !done.contains(t.handle_hex.as_str()))
        .map(|t| t.handle_hex.clone())
        .collect();
    Ok(EditOutcome {
        doc: next.summary(),
        skipped,
    })
}

fn probe_abort_error(asker: &CancelToken, timeout_hit: &AtomicBool) -> WebError {
    if timeout_hit.load(Ordering::Acquire) && !asker.is_cancelled() {
        WebError::unprocessable("EDIT_MOSTLY", "Too many of these objects are protected.")
    } else {
        WebError::unprocessable("CANCELLED", "This was stopped because it is no longer needed.")
    }
}

pub fn doc_fingerprint(
    doc: &StoredDoc,
    asker: &CancelToken,
    backend: &dyn WebCadBackend,
) -> Result<String, WebError> {
    doc.jobs
        .share("fingerprint", asker, || backend.fingerprint(&doc.file))
}

pub fn remember_fingerprint(doc: &StoredDoc, answer: &Value) {
    if let Some(sv) = answer.get("snapshot_version").and_then(Value::as_str) {
        doc.jobs.remember("fingerprint", sv.to_string());
    }
}
