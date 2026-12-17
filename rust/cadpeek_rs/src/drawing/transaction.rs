//! Resolve against a single snapshot. Drop the working copy on any error.
use super::{
    new_target,
    transforms::{Change, Operation},
};
use crate::{
    cache_version::{check_cancelled, FileVersion},
    writeback,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    snapshot_version: String,
    operations: Vec<Operation>,
}

pub fn edit(file: &str, spec: &Value, out: &str) -> Result<Value, String> {
    let (target, format) = new_target(out)?;
    let source = Path::new(file);
    let request = Edit::deserialize(spec).map_err(|e| format!("InvalidArgs: edit: {e}"))?;
    if request.snapshot_version.trim().is_empty() || !(1..=1024).contains(&request.operations.len())
    {
        return Err("InvalidArgs: edit requires a snapshot_version and 1..1024 operations".into());
    }
    if !source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(&format))
    {
        return Err("InvalidArgs: edits require the same input and output format".into());
    }
    let (cached, _, version) = crate::doc_loader::load_versioned_doc(file, None)?;
    let probe = &cached.probe;
    let original = &cached.doc;
    if probe.skipped_records
        + probe.recovered_errors
        + probe.invalid_entities
        + probe.unknown_entities
        != 0
    {
        return Err("LOSSY_WRITE_REFUSED: incomplete source document".into());
    }
    if original
        .block_records
        .iter()
        .any(crate::fidelity_ext::is_xref_block)
    {
        return Err(
            "InvalidArgs: edits of drawings with external references are unsupported".into(),
        );
    }
    // A standalone document's snapshot token is its content version.
    if request.snapshot_version != version.token() {
        return Err("InputChanged: query --instances again before editing".into());
    }
    let dwg = format == "dwg";
    writeback::check_encoding(original, dwg)?;
    let mut seen = HashSet::new();
    let mut actions = Vec::new();
    for (i, op) in request.operations.into_iter().enumerate() {
        check_cancelled()?;
        actions.push(
            Change::resolve(original, op, &mut seen)
                .map_err(|e| format!("InvalidArgs: operations[{i}]: {e}"))?,
        );
    }
    let mut members = HashSet::new();
    for e in original.entities() {
        let h = e.common().handle;
        if seen.contains(&h) && !members.insert(h) {
            return Err("AmbiguousSource: duplicate entity handle".into());
        }
    }
    if members != seen {
        return Err("InvalidArgs: missing entity".into());
    }
    let estimate = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, original);
    let _budget = crate::memory_budget::reserve("edit clone & encode", estimate.saturating_mul(2))?;
    let mut working = (**original).clone();
    let mut changes = Vec::new();
    for (i, op) in actions.iter().enumerate() {
        check_cancelled()?;
        changes.push(
            op.apply(&mut working)
                .map_err(|e| format!("InvalidArgs: operations[{i}]: {e}"))?,
        );
    }
    // Expand the saved bounds for moved geometry without discarding hidden
    // content, Z extents, or the user's current viewport.
    if working
        .block_records
        .get("*Model_Space")
        .is_some_and(|b| !b.entity_handles.is_empty())
    {
        let [x0, y0, x1, y1] = super::document::model_extents(&working)?;
        let min = &mut working.header.model_space_extents_min;
        min.x = min.x.min(x0);
        min.y = min.y.min(y0);
        let max = &mut working.header.model_space_extents_max;
        max.x = max.x.max(x1);
        max.y = max.y.max(y1);
    }
    writeback::save_new(
        target,
        dwg,
        &working,
        |read| {
            let issues = writeback::writeback_differences(&working, read);
            if !issues.is_empty() {
                return Err(format!("LOSSY_WRITE_REFUSED: {}", issues.join(", ")));
            }
            super::validation::verify_settings(&working, read)
                .map_err(|e| format!("LOSSY_WRITE_REFUSED: {e}"))?;
            for op in &actions {
                op.verify(original, read)?;
            }
            Ok(())
        },
        || {
            if !version.same_content(FileVersion::read(source, None)?) {
                return Err("InputChanged: drawing changed before publication".into());
            }
            Ok(())
        },
    )?;
    Ok(
        json!({"ok":true,"mode":"edit","out_path":out,"format":format,
        "input_snapshot_version":request.snapshot_version,"changes":changes,
        "readback_verified":true,"scope":if actions.iter().all(Change::legacy){"model_insert_only"}else{"model_entities"},"associations_updated":false,"executed":true}),
    )
}
