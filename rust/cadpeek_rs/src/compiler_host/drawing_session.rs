//! Host handle wrapping `crate::drawing::session::NativeDrawingBuilder` for chunked JS draws.

use super::label_layout;
use crate::drawing::session::{NativeDrawingBuilder, HARD_MAX_DRAWING_ENTITIES};
use serde_json::{json, Value};

/// Limit for sessions on which `save()` was never called.
pub(super) const MAX_OPEN_SESSIONS: usize = 8;
/// Limit for the objects of all other sessions together.
pub(super) const MAX_KEPT_OBJECTS: usize = HARD_MAX_DRAWING_ENTITIES;

pub(super) struct DrawingSessionHandle {
    builder: Option<NativeDrawingBuilder>,
    /// The script called `save()`, with or without success.
    save_called: bool,
}

/// What the open sessions of one script hold.
pub(super) struct Usage {
    open: usize,
    never_saved: usize,
    kept_objects: usize,
}

impl Usage {
    pub(super) fn of<'a>(sessions: impl Iterator<Item = &'a DrawingSessionHandle>) -> Self {
        let mut usage = Self { open: 0, never_saved: 0, kept_objects: 0 };
        for session in sessions {
            usage.open += 1;
            if session.save_called {
                usage.kept_objects += session.builder.as_ref().map_or(0, |b| b.retained_entities());
            } else {
                usage.never_saved += 1;
            }
        }
        usage
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "too_many_open": self.open >= MAX_OPEN_SESSIONS,
            "too_many_objects": self.kept_objects > MAX_KEPT_OBJECTS,
        })
    }

    /// Why no other session can be opened. The script releases its saved drawings first.
    pub(super) fn limit_message(&self) -> Option<String> {
        if self.never_saved >= MAX_OPEN_SESSIONS {
            return Some(format!(
                "too many open drawings that were never saved (max {MAX_OPEN_SESSIONS}); call save() or close() on one of them"
            ));
        }
        (self.kept_objects > MAX_KEPT_OBJECTS).then(|| {
            format!(
                "drawings with a failed save or with changes after a save hold more than {MAX_KEPT_OBJECTS} objects together; save them again under a new name, or call close() on those you do not need"
            )
        })
    }
}

impl DrawingSessionHandle {
    pub(super) fn create(args: &[Value]) -> Result<Self, String> {
        let opts = args
            .first()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let builder = NativeDrawingBuilder::new(&opts)?;
        Ok(Self {
            builder: Some(builder),
            save_called: false,
        })
    }

    pub(super) fn call_method(
        &mut self,
        method: &str,
        args: &[Value],
        resolve_path: impl Fn(&str) -> Result<std::path::PathBuf, String>,
    ) -> Result<Value, String> {
        if method == "close" || method == "dispose" {
            let had = self.builder.take().is_some();
            return Ok(json!({ "ok": true, "closed": had }));
        }
        if method == "beginSave" || method == "save" {
            self.save_called = true;
            let out_raw = args
                .first()
                .and_then(Value::as_str)
                .ok_or_else(|| "InvalidArgs: save(out, opts?) requires output path".to_owned())?;
            let out_path = resolve_path(out_raw)?;
            if method == "beginSave" {
                crate::drawing::new_target(&out_path.to_string_lossy())?;
                return Ok(json!({ "ok": true }));
            }
            let opts = args.get(1).and_then(Value::as_object);
            let builder = self
                .builder
                .as_ref()
                .ok_or_else(|| "InvalidState: DrawingSession is closed".to_owned())?;
            // Saving finishes the builder, so finish a copy: the script can go on or try again.
            return builder.clone().save(&out_path.to_string_lossy(), opts);
        }
        let b = self
            .builder
            .as_mut()
            .ok_or_else(|| "InvalidState: DrawingSession is closed".to_owned())?;
        match method {
            "configure" => {
                let opts = args
                    .first()
                    .and_then(Value::as_object)
                    .ok_or_else(|| "InvalidArgs: configure(opts) expects object".to_owned())?;
                b.configure(opts)?;
                Ok(json!({ "ok": true }))
            }
            "defineLayer" => {
                let spec = args
                    .first()
                    .ok_or_else(|| "InvalidArgs: defineLayer(spec) expects object".to_owned())?;
                b.define_layer(spec)?;
                Ok(json!({ "ok": true }))
            }
            "defineBlock" => {
                let spec = args
                    .first()
                    .ok_or_else(|| "InvalidArgs: defineBlock(spec) expects object".to_owned())?;
                b.define_block(spec)?;
                Ok(json!({ "ok": true }))
            }
            "pushChunk" => {
                let items = args
                    .first()
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or_else(|| "InvalidArgs: pushChunk(items) expects array".to_owned())?;
                let count = b.push_chunk_from(items, args.get(1))?;
                Ok(json!({ "ok": true, "entity_count": count }))
            }
            "pushOps" => {
                let ops = args
                    .first()
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or_else(|| "InvalidArgs: pushOps(ops) expects array".to_owned())?;
                let count = b.push_ops(ops, args.get(1))?;
                Ok(json!({ "ok": true, "ops_count": count }))
            }
            "layoutLabels" => {
                let labels = args
                    .first()
                    .cloned()
                    .ok_or_else(|| "InvalidArgs: layoutLabels(labels, extraObs?, opts?)".to_owned())?;
                let mut obs: Vec<Value> = b
                    .obstacles()
                    .iter()
                    .map(|box4| json!(box4))
                    .collect();
                if let Some(extra) = args.get(1).and_then(Value::as_array) {
                    obs.extend(extra.iter().cloned());
                }
                let mut opts = args.get(2).cloned().unwrap_or_else(|| json!({}));
                if let Some(obj) = opts.as_object_mut() {
                    let segs = obj
                        .entry("obstacle_segments".to_owned())
                        .or_insert_with(|| json!([]));
                    if let Some(arr) = segs.as_array_mut() {
                        arr.extend(b.obstacle_segments().iter().map(|s| json!(s)));
                    }
                }
                label_layout::eval_layout_labels(&[labels, Value::Array(obs), opts])
                    .map_err(|e| e.to_string())
            }
            "stats" => Ok(json!({
                "ok": true,
                "entity_count": b.entity_count(),
                "immediate_count": b.immediate_count,
                "obstacle_count": b.obstacles().len(),
            })),
            _ => Err(format!(
                "TypeError: DrawingSession has no method '{method}'"
            )),
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.builder.is_some()
    }
}
