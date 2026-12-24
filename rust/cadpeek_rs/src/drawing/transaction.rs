//! Resolve against a single snapshot. Drop the working copy on any error.
use super::{batch::Batch, new_target};
use crate::{cache_version::check_cancelled, writeback};
use acadrust::Handle;
use serde::Deserialize;
use serde_json::{json, Value};
pub(crate) const DEFAULT_MAX_EDIT_OPS: usize = 10_000;
pub(crate) const HARD_MAX_EDIT_OPS: usize = 500_000;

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
    dimension_styles: Vec<super::schema::Style>,
    #[serde(default)]
    linetypes: Vec<super::schema::LineTypeSpec>,
    #[serde(default)]
    max_operations: Option<usize>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    assertions: Vec<super::evidence::Assertion>,
    #[serde(default)]
    expected_changes: Option<super::closed_world::ExpectedChanges>,
}

fn apply_request(
    working: &mut acadrust::CadDocument,
    linetypes: Vec<super::schema::LineTypeSpec>,
    styles: Vec<super::schema::Style>,
    operations: Vec<Value>,
) -> Result<Batch, crate::CadError> {
    super::dimensions::add_styles(working, styles)?;
    let mut batch = Batch::new();
    super::properties::add_linetypes(working, &mut batch, linetypes)?;
    batch.run(working, operations, true)?;
    Ok(batch)
}

pub fn edit(file: &str, spec: &Value, out: &str) -> Result<Value, String> {
    edit_typed(file, spec, out).map_err(String::from)
}

pub fn edit_typed(file: &str, spec: &Value, out: &str) -> Result<Value, crate::CadError> {
    let (target, format) = new_target(out)?;
    let source = Path::new(file);
    let request = Edit::deserialize(spec)
        .map_err(|e| crate::CadError::invalid_args(format!("edit: {e}")))?;
    if request.assertions.len() > 1024 {
        return Err(crate::CadError::invalid_args(
            "edit accepts at most 1024 assertions",
        ));
    }
    let op_cap = request.max_operations.unwrap_or(DEFAULT_MAX_EDIT_OPS);
    if !(1..=HARD_MAX_EDIT_OPS).contains(&op_cap) {
        return Err(crate::CadError::invalid_args(format!(
            "max_operations must be within 1..={HARD_MAX_EDIT_OPS} (got {op_cap})"
        )));
    }
    if request.snapshot_version.trim().is_empty()
        || request.operations.is_empty()
        || request.operations.len() > op_cap
    {
        return Err(crate::CadError::invalid_args(format!(
            "edit requires a snapshot_version and 1..={op_cap} operations (got {})",
            request.operations.len()
        )));
    }
    if !source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(&format))
    {
        return Err(crate::CadError::invalid_args(
            "edits require the same input and output format",
        ));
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
        return Err(crate::CadError::lossy_write_refused(
            "incomplete source document",
        ));
    }
    if original
        .block_records
        .iter()
        .any(crate::fidelity_ext::is_xref_block)
    {
        return Err(crate::CadError::invalid_args(
            "edits of drawings with external references are unsupported",
        ));
    }
    // A standalone document's snapshot token is its content version.
    if request.snapshot_version != version.token() {
        return Err(crate::CadError::input_changed(
            "query --instances again before editing",
        ));
    }
    let dwg = format == "dwg";
    writeback::check_encoding(original, dwg)?;
    let mut members = HashSet::new();
    for e in original.entities() {
        let h = e.common().handle;
        if !members.insert(h) {
            return Err(crate::CadError::ambiguous_source("duplicate entity handle"));
        }
    }
    drop(members);
    let estimate = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, original);
    let _working_budget = crate::memory_budget::reserve("edit working copy", estimate)?;
    let mut working = (**original).clone();
    check_cancelled()?;
    let mut batch =
        apply_request(&mut working, request.linetypes, request.dimension_styles, request.operations)?;
    super::associative::reconcile_and_propagate(original, &mut working, &mut batch)?;
    // Re-check encoding on the mutated working document so edits introducing non-ASCII
    // text into legacy (< AC1021) drawings or unencodable records cannot bypass preflight.
    writeback::check_encoding(&working, dwg)?;
    let expected_changes = request
        .expected_changes
        .as_ref()
        .map(|e| e.resolve(&batch))
        .transpose()?;
    let propagated_hatches: HashSet<_> = batch.propagated_hatches.keys().copied().collect();
    // Check against the untouched source, after resolving all intra-batch aliases.
    writeback::check_references_typed(original, &batch.deleted, &batch.geometry_modified(), &propagated_hatches)?;
    // The document clone shares immutable entity images. A write to an
    // unrelated entity (including a COPY source) would detach that image.
    for entity in original.entities() {
        let h = entity.common().handle;
        if !batch.modified.contains(&h)
            && !working
                .get_entity(h)
                .is_some_and(|saved| std::ptr::eq(entity, saved))
        {
            return Err(crate::CadError::lossy_write_refused(format!(
                "unintended edit at {h}"
            )));
        }
    }
    for block in original
        .block_records
        .iter()
        .filter(|b| !b.is_model_space())
    {
        if working.block_records.get(&block.name) != Some(block) {
            return Err(crate::CadError::lossy_write_refused(format!(
                "unintended block edit at {}",
                block.handle
            )));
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
    // Top-level Model handle sets are only needed for a declared closed-world check.
    let source_model: BTreeSet<Handle> = match expected_changes {
        Some(_) => super::closed_world::model_handles(original)?,
        None => BTreeSet::new(),
    };
    let mut staged_model = BTreeSet::new();
    let mut readback_modified = BTreeSet::new();
    let mut impact = Value::Null;
    let mut tx = writeback::WritebackTransaction::new(target, dwg, writeback::PublishMode::CreateNew)
        .with_source(source, Some(version));
    let encode_budget = crate::memory_budget::reserve("edit encode buffer", estimate)?;
    tx.stage_document_with_encode_budget(&working, None, Some(encode_budget), |read| {
        super::parameters::verify(&working, read)?;
        let issues = writeback::writeback_differences(&working, read);
        if !issues.is_empty() {
            return Err(crate::CadError::lossy_write_refused(issues.join(", ")));
        }
        writeback::verify_doc_settings(&working, read)
            .map_err(|e| crate::CadError::lossy_write_refused(e.to_string()))?;
        for op in &batch.actions {
            op.verify(read)?;
        }
        super::associative::verify_readback(original, read, &batch)?;
        let (verified, modified) =
            super::evidence::verify(original, &working, read, &batch, &request.assertions)?;
        impact = verified;
        if expected_changes.is_some() {
            readback_modified = modified;
            staged_model = super::closed_world::model_handles(read)?;
        }
        Ok(())
    })?;
    let closed_world = match &expected_changes {
        Some(exp) => {
            let staged_path = tx.staged_path().ok_or_else(|| {
                crate::CadError::runtime("Writeback transaction missing staged file")
            })?;
            Some(super::closed_world::compare(
                file,
                staged_path,
                &source_model,
                &staged_model,
                &readback_modified,
                exp,
            )?)
        }
        None => None,
    };
    let output_version = if request.dry_run {
        tx.verify_source_and_abort()?;
        None
    } else {
        Some(tx.commit(|| Ok(()))?)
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
