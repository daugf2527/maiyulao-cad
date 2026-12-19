//! Resolve against a single snapshot. Drop the working copy on any error.
use super::{batch::Batch, new_target};
use crate::{
    cache_version::{check_cancelled, FileVersion},
    writeback,
};
use acadrust::Handle;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    snapshot_version: String,
    operations: Vec<Value>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    assertions: Vec<super::evidence::Assertion>,
    #[serde(default)]
    expected_changes: Option<super::closed_world::ExpectedChanges>,
}

pub fn edit(file: &str, spec: &Value, out: &str) -> Result<Value, String> {
    let (target, format) = new_target(out)?;
    let source = Path::new(file);
    let request = Edit::deserialize(spec).map_err(|e| format!("InvalidArgs: edit: {e}"))?;
    if request.assertions.len() > 1024 {
        return Err("InvalidArgs: edit accepts at most 1024 assertions".into());
    }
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
    let mut members = HashSet::new();
    for e in original.entities() {
        let h = e.common().handle;
        if !members.insert(h) {
            return Err("AmbiguousSource: duplicate entity handle".into());
        }
    }
    drop(members);
    let estimate = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, original);
    let _budget = crate::memory_budget::reserve("edit clone & encode", estimate.saturating_mul(2))?;
    let mut working = (**original).clone();
    check_cancelled()?;
    let mut batch = Batch::new();
    batch.run(&mut working, request.operations, true)?;
    super::associative::reconcile_and_propagate(original, &mut working, &mut batch)?;
    let expected_changes = request
        .expected_changes
        .as_ref()
        .map(|e| e.resolve(&batch))
        .transpose()?;
    let propagated_hatches: HashSet<_> = batch.propagated_hatches.keys().copied().collect();
    // Check against the untouched source, after resolving all intra-batch aliases.
    writeback::check_references(original, &batch.deleted, &batch.modified, &propagated_hatches)?;
    // The document clone shares immutable entity images. A write to an
    // unrelated entity (including a COPY source) would detach that image.
    for entity in original.entities() {
        let h = entity.common().handle;
        if !batch.modified.contains(&h)
            && !working
                .get_entity(h)
                .is_some_and(|saved| std::ptr::eq(entity, saved))
        {
            return Err(format!("LOSSY_WRITE_REFUSED: unintended edit at {h}"));
        }
    }
    for block in original
        .block_records
        .iter()
        .filter(|b| !b.is_model_space())
    {
        if working.block_records.get(&block.name) != Some(block) {
            return Err(format!(
                "LOSSY_WRITE_REFUSED: unintended block edit at {}",
                block.handle
            ));
        }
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
    let model = original
        .block_records
        .get("*Model_Space")
        .ok_or("missing Model")?
        .handle;
    let source_model: BTreeSet<Handle> = original
        .entities()
        .filter(|e| e.common().owner_handle == model)
        .map(|e| e.common().handle)
        .collect();
    let mut staged_model = BTreeSet::new();
    let mut impact = Value::Null;
    let staged = writeback::stage_native(target, dwg, &working, |read| {
        super::parameters::verify(&working, read)?;
        let issues = writeback::writeback_differences(&working, read);
        if !issues.is_empty() {
            return Err(format!("LOSSY_WRITE_REFUSED: {}", issues.join(", ")));
        }
        super::validation::verify_settings(&working, read)
            .map_err(|e| format!("LOSSY_WRITE_REFUSED: {e}"))?;
        for op in &batch.actions {
            op.verify(read)?;
        }
        super::associative::verify_readback(original, read, &batch)?;
        impact = super::evidence::verify(original, &working, read, &batch, &request.assertions)?;
        let read_model = read
            .block_records
            .get("*Model_Space")
            .ok_or("missing Model")?
            .handle;
        staged_model = read
            .entities()
            .filter(|e| e.common().owner_handle == read_model)
            .map(|e| e.common().handle)
            .collect();
        Ok(())
    })?;
    let closed_world = match &expected_changes {
        Some(exp) => Some(super::closed_world::compare(
            file,
            &staged,
            &source_model,
            &staged_model,
            exp,
        )?),
        None => None,
    };
    let check_source = || {
        if !version.same_content(FileVersion::read(source, None)?) {
            return Err("InputChanged: drawing changed before publication".into());
        }
        Ok(())
    };
    let output_version = if request.dry_run {
        check_source()?;
        drop(staged);
        None
    } else {
        Some(writeback::publish_new(staged, target, check_source)?)
    };
    let mut response =
        json!({"ok":true,"mode":"edit","out_path":output_version.as_ref().map(|_|out),"format":format,
        "published":output_version.is_some(),"impact":impact,"assertions_checked":request.assertions.len(),
        "input_snapshot_version":request.snapshot_version,"snapshot_version":output_version,
        "changes":batch.changes,"entities":batch.entities(&working),
        "readback_verified":true,"scope":if batch.changes.len()==batch.actions.len() && batch.actions.iter().all(|op|op.legacy()){"model_insert_only"}else{"model_entities"},"associations_updated":batch.associations_updated,"executed":true});
    if let Some(cw) = closed_world {
        response["closed_world"] = cw;
    }
    Ok(response)
}
