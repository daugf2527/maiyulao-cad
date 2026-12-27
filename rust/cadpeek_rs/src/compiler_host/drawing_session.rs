//! Host handle wrapping `crate::drawing::session::NativeDrawingBuilder` for chunked JS draws.

use super::label_layout;
use crate::drawing::session::NativeDrawingBuilder;
use serde_json::{json, Value};

pub(super) const MAX_OPEN_SESSIONS: usize = 8;

pub(super) struct DrawingSessionHandle {
    builder: Option<NativeDrawingBuilder>,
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
        if method == "save" {
            let out_raw = args
                .first()
                .and_then(Value::as_str)
                .ok_or_else(|| "InvalidArgs: save(out, opts?) requires output path".to_owned())?;
            let out_path = resolve_path(out_raw)?;
            let opts = args.get(1).and_then(Value::as_object);
            let builder = self
                .builder
                .take()
                .ok_or_else(|| "InvalidState: DrawingSession already saved or closed".to_owned())?;
            return builder.save(&out_path.to_string_lossy(), opts);
        }
        let b = self
            .builder
            .as_mut()
            .ok_or_else(|| "InvalidState: DrawingSession already saved or closed".to_owned())?;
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
