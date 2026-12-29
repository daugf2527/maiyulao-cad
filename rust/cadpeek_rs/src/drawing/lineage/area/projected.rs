//! A projected path has its own identity. Preserve the placement of the
//! unique model instance separately, before the source file goes away.
use super::{bad, CadError, Record};
use crate::scene_ir::{load_or_build_scene_with_rotate, source};
use serde_json::json;
use std::collections::HashMap;

pub(super) fn bind(file: &str, record: &mut Record) -> Result<(), CadError> {
    let mut rows = record
        .areas
        .iter_mut()
        .flat_map(|a| &mut a.area_evidence.instances)
        .filter(|row| row.get("viewport").is_some())
        .peekable();
    if rows.peek().is_none() {
        return Ok(());
    }
    let model = load_or_build_scene_with_rotate(file, "Model", false)?;
    if model.truncated || model.doc_id() != Some(record.source_doc_id.as_str()) {
        return Err(CadError::stale_source(
            "incomplete or mismatched model for projected area",
        ));
    }
    let mut index = HashMap::new();
    for e in &model.entities {
        let key = (
            e.source_document_id,
            e.handle_hex.as_str(),
            e.insert_handle_path.as_ref(),
            e.etype.as_str(),
            e.sub_id.as_deref(),
        );
        index
            .entry(key)
            .and_modify(|v| *v = None)
            .or_insert(Some(e));
    }
    for row in rows {
        let path: Vec<String> = serde_json::from_value(row["insert_handle_path"].clone())
            .map_err(|_| bad("invalid area instance path"))?;
        let key = (
            row["source_document_id"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| bad("missing input document"))?,
            row["handle_hex"]
                .as_str()
                .ok_or_else(|| bad("missing input handle"))?,
            path.as_slice(),
            row["etype"]
                .as_str()
                .ok_or_else(|| bad("missing entity type"))?,
            row["sub_id"].as_str(),
        );
        let e = index.get(&key).copied().flatten().ok_or_else(|| {
            CadError::stale_source("missing or ambiguous model placement for area")
        })?;
        let spatial = e
            .spatial
            .as_ref()
            .ok_or_else(|| bad("missing model matrix for projected area"))?;
        row["model"] = json!({
            "source_ref":source::key(&record.source_doc_id,&model,e),
            "placement":spatial.matrix().0,
            "native_geometry":spatial.geometry,
        });
    }
    Ok(())
}
