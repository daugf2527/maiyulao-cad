//! Resolve against a single snapshot. Drop the working copy on any error.
use super::{batch::Batch, layout_space, new_target};
use crate::{cache_version::check_cancelled, writeback};
use serde::Deserialize;
use serde_json::{json, Value};
pub(crate) const DEFAULT_MAX_EDIT_OPS: usize = 10_000;
pub(crate) const HARD_MAX_EDIT_OPS: usize = 500_000;

use std::{
    collections::HashSet,
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    snapshot_version: String,
    operations: Vec<Value>,
    #[serde(default)]
    font_file: Option<String>,
    #[serde(default, alias = "big_font_file")]
    bigfont_file: Option<String>,
    #[serde(default)]
    text_styles: Vec<super::schema::TextStyleSpec>,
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

pub fn edit(file: &str, spec: &Value, out: &str) -> Result<Value, String> {
    edit_typed(file, spec, out).map_err(String::from)
}

pub fn edit_typed(file: &str, spec: &Value, out: &str) -> Result<Value, crate::CadError> {
    edit_impl(file, spec, out, false)
}

/// Apply a verified JSON edit transaction and pre-warm `CORE_DOC_CACHE` for `out`
/// with the readback-verified post-write document so subsequent Web UI sheet/tile/snap
/// requests hit memory without re-parsing the output file from disk.
pub fn edit_and_warm_cache_typed(
    file: &str,
    spec: &Value,
    out: &str,
) -> Result<Value, crate::CadError> {
    edit_impl(file, spec, out, true)
}

const BLANK_WEB_LAYERS: [(&str, u8, i16); 6] = [
    ("Wall", 7, 50),
    ("Door", 30, 25),
    ("Window", 4, 25),
    ("Furniture", 9, 18),
    ("Dimension", 3, 18),
    ("Text", 2, 25),
];

/// Create a verified empty `AC1027` `.dwg` (or `.dxf`) with standard Web UI layers,
/// upright-aligned dimension text (`DIMTIH = 0`, `DIMTOH = 0`), and pre-warm `CORE_DOC_CACHE`.
pub fn create_blank_web_drawing(units: &str, out: &str) -> Result<Value, crate::CadError> {
    let dim_height = match units {
        "mm" => 250.0,
        "in" => 9.0,
        _ => return Err(crate::CadError::invalid_args("A new drawing needs a unit.")),
    };
    let (target, format) = new_target(out).map_err(crate::CadError::from)?;
    let dwg = format == "dwg";
    let mut doc = super::settings::new_document(Some("AC1027"), units, None, None)?;
    super::settings::set_dimension_height(&mut doc, dim_height)?;
    if let Some(style) = doc.dim_styles.get_mut("Standard") {
        style.dimtih = false;
        style.dimtoh = false;
    }
    doc.header.dim_text_inside_horizontal = false;
    doc.header.dim_text_outside_horizontal = false;
    super::settings::apply_text_styles(&mut doc, None, None, Vec::new())?;
    for (name, color, lw) in BLANK_WEB_LAYERS {
        super::settings::add_layer(
            &mut doc,
            super::schema::LayerSpec {
                name: name.to_owned(),
                color,
                rgb: None,
                lineweight: Some(super::properties::Weight::Hundredths(lw)),
                linetype: None,
                plot: None,
                transparency: None,
            },
        )?;
    }
    super::lineage::initialize(&mut doc)?;
    writeback::check_encoding(&doc, dwg)?;
    let diagnostics: Vec<String> = if dwg {
        acadrust::DwgWriter::write_diagnostics(&doc)
            .into_iter()
            .map(|d| format!("{d:?}"))
            .collect()
    } else {
        Vec::new()
    };
    let mut warmed_doc: Option<std::sync::Arc<acadrust::CadDocument>> = None;
    let snapshot_version = writeback::publish_document_checked_typed(
        target,
        dwg,
        writeback::PublishMode::CreateNew,
        None,
        &doc,
        |read| {
            super::validation::verify(&doc, read)?;
            if !read
                .block_records
                .get("*Model_Space")
                .is_some_and(|b| b.entity_handles.is_empty())
                || read.entities().count() != 0
            {
                return Err(crate::CadError::lossy_write_refused(
                    "blank drawing readback unexpectedly contains entities",
                ));
            }
            let style_ok = read
                .dim_styles
                .get("Standard")
                .is_some_and(|s| !s.dimtih && !s.dimtoh);
            if !style_ok
                || read.header.dim_text_inside_horizontal
                || read.header.dim_text_outside_horizontal
            {
                return Err(crate::CadError::lossy_write_refused(
                    "Standard DimStyle DIMTIH/DIMTOH alignment did not survive writeback",
                ));
            }
            warmed_doc = Some(std::sync::Arc::new(read.clone()));
            Ok(())
        },
    )?;
    if let Some(readback_doc) = warmed_doc.take() {
        if let Err(warm_err) = warm_doc_cache(target, dwg, None, readback_doc) {
            crate::cad_trace!("create_blank.warm_cache", "err" => warm_err.message());
        }
    }
    Ok(json!({
        "ok": true,
        "mode": "create",
        "out_path": out,
        "format": format,
        "units": units,
        "version": super::document::format_dwg_version(doc.version),
        "readback_verified": true,
        "snapshot_version": snapshot_version,
        "entities_created": 0,
        "blocks_created": 0,
        "dimension_styles_created": 0,
        "layouts_created": 0,
        "viewports_created": 0,
        "layers_created": BLANK_WEB_LAYERS.len(),
        "dimension_height": dim_height,
        "write_diagnostics": diagnostics,
        "entities": [],
        "changes": [],
        "executed": true,
    }))
}

fn validate_edit_request<'a>(
    file: &str,
    spec: &Value,
    out: &'a str,
) -> Result<(&'a Path, String, Edit), crate::CadError> {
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
    let has_style_or_symbol_updates = request.font_file.is_some()
        || request.bigfont_file.is_some()
        || !request.text_styles.is_empty()
        || !request.dimension_styles.is_empty()
        || !request.linetypes.is_empty();
    if request.snapshot_version.trim().is_empty()
        || (request.operations.is_empty() && !has_style_or_symbol_updates)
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
    Ok((target, format, request))
}

fn warm_doc_cache(
    target: &Path,
    is_dwg: bool,
    source_probe: Option<&crate::ProbeInfo>,
    readback_doc: std::sync::Arc<acadrust::CadDocument>,
) -> Result<(), crate::CadError> {
    let meta = std::fs::metadata(target).map_err(|e| {
        crate::CadError::io(format!("Failed reading written output metadata: {e}"), &e)
    })?;
    let version = crate::cache_version::FileVersion::read(target, None)?;
    let mut probe = source_probe.cloned().unwrap_or_else(|| crate::ProbeInfo {
        version_code: is_dwg
            .then(|| super::document::format_dwg_version(readback_doc.version).to_owned()),
        ..Default::default()
    });
    probe.file_size_bytes = meta.len();
    probe.diag_count = 0;
    probe.invalid_entities = 0;
    probe.invalid_entity_samples.clear();
    probe.skipped_records = 0;
    probe.recovered_errors = 0;
    crate::doc_loader::inject_cached_cad_doc(target, readback_doc, probe, version)?;
    Ok(())
}

fn apply_edit_prelude(
    working: &mut acadrust::CadDocument,
    batch: &mut Batch,
    request: &mut Edit,
) -> Result<(), crate::CadError> {
    super::settings::apply_edit_text_styles(
        working,
        request.font_file.as_deref(),
        request.bigfont_file.as_deref(),
        std::mem::take(&mut request.text_styles),
    )?;
    super::dimensions::add_styles(working, std::mem::take(&mut request.dimension_styles))?;
    super::properties::add_linetypes(working, batch, std::mem::take(&mut request.linetypes))?;
    Ok(())
}

fn edit_impl(
    file: &str,
    spec: &Value,
    out: &str,
    warm_cache: bool,
) -> Result<Value, crate::CadError> {
    let (target, format, mut request) = validate_edit_request(file, spec, out)?;
    let source = Path::new(file);
    let (cached, _, version) = crate::doc_loader::load_versioned_doc(file, None)?;
    let probe = &cached.probe;
    let original = &cached.doc;
    if crate::writeback::incomplete_source(probe) {
        return Err(crate::CadError::lossy_write_refused(
            "incomplete source document",
        ));
    }
    let status = crate::fidelity_ext::collect_xref_status_rs(original, source);
    let refs = super::xref_guard::HostRefs::capture(original, source, target, status)?;
    refs.check_snapshot(version, &request.snapshot_version)?;
    let dwg = format == "dwg";
    writeback::inventory::before_edit(source, original, dwg)?;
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
    let mut batch = Batch::new();
    apply_edit_prelude(&mut working, &mut batch, &mut request)?;
    batch.targets = super::lineage::Targets::prepare(original, version, &mut request.operations)?;
    batch.apply_edit(original, &mut working, request.operations, dwg)?;
    batch.refuse_losses()?;
    super::lineage::append(&mut working, Some(version), std::mem::take(&mut batch.lineage))?;
    // Re-check encoding on the mutated working document so edits introducing non-ASCII
    // text into legacy (< AC1021) drawings or unencodable records cannot bypass preflight.
    writeback::check_encoding(&working, dwg)?;
    refs.verify(original, &working)?;
    let mut expected_changes = request
        .expected_changes
        .as_ref()
        .map(|e| e.resolve(&batch))
        .transpose()?;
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
    layout_space::verify_blocks(original, &working, &batch, &HashSet::new())?;
    // Expand the saved bounds for moved geometry without discarding hidden
    // content, Z extents, or the user's current viewport.
    let touched = layout_space::touched(original, &working, &batch);
    layout_space::expand_extents(&mut working, &touched)?;
    if layout_space::changes_model(&working, &touched) {
        let [x0, y0, x1, y1] = super::document::model_extents(&working)?;
        let min = &mut working.header.model_space_extents_min;
        min.x = min.x.min(x0);
        min.y = min.y.min(y0);
        let max = &mut working.header.model_space_extents_max;
        max.x = max.x.max(x1);
        max.y = max.y.max(y1);
    }
    // Handle sets are only needed for a declared closed-world check.
    let mut facts = expected_changes
        .as_ref()
        .map(|_| super::closed_world::Staged::before(original, &working, &batch));
    let mut impact = Value::Null;
    let mut warmed_doc: Option<std::sync::Arc<acadrust::CadDocument>> = None;
    let mut tx = writeback::WritebackTransaction::new(target, dwg, writeback::PublishMode::CreateNew)
        .with_source(source, Some(version))
        .with_edit_source(Some(original), &batch.annotation_labels)?;
    let encode_budget = crate::memory_budget::reserve("edit encode buffer", estimate)?;
    tx.stage_document_with_encode_budget(&working, None, Some(encode_budget), |read| {
        refs.verify(original, read)?;
        super::parameters::verify(&working, read)?;
        let issues = writeback::writeback_differences(&working, read);
        if !issues.is_empty() {
            return Err(crate::CadError::lossy_write_refused(issues.join(", ")));
        }
        writeback::verify_doc_settings(&working, read)
            .map_err(|e| crate::CadError::lossy_write_refused(e.to_string()))?;
        super::transforms::verify_actions(&batch.actions, original, read)?;
        super::associative::verify_readback(original, &working, read, &batch)?;
        let (verified, modified) =
            super::evidence::verify(original, &working, read, &batch, &request.assertions)?;
        impact = verified;
        if let Some(exp) = &mut expected_changes {
            exp.observe(original, read, &batch)?;
        }
        if let Some(facts) = &mut facts {
            facts.read(read, modified);
        }
        if warm_cache && !request.dry_run {
            warmed_doc = Some(std::sync::Arc::new(read.clone()));
        }
        Ok(())
    })?;
    let closed_world = match expected_changes.as_ref().zip(facts.as_ref()) {
        Some((exp, facts)) => {
            let staged_path = tx.staged_path().ok_or_else(|| {
                crate::CadError::runtime("Writeback transaction missing staged file")
            })?;
            Some(super::closed_world::compare(
                file,
                staged_path,
                facts,
                exp,
            )?)
        }
        None => None,
    };
    let output_version = refs.finish(tx, original, target, request.dry_run)?;
    super::lineage::trace_edit(&working, &batch, output_version.is_some(), true);
    if let Some(readback_doc) = warmed_doc.take() {
        if output_version.is_some() {
            if let Err(warm_err) = warm_doc_cache(target, dwg, Some(probe), readback_doc) {
                crate::cad_trace!("edit.warm_cache", "err" => warm_err.message());
            }
        }
    }
    let mut response =
        json!({"ok":true,"mode":"edit","out_path":output_version.as_ref().map(|_|out),"format":format,
        "published":output_version.is_some(),"impact":impact,"assertions_checked":request.assertions.len(),
        "input_snapshot_version":request.snapshot_version,"snapshot_version":output_version,
        "changes":batch.changes,"entities":batch.entities(&working),
        "readback_verified":true,"scope":layout_space::scope(&working, &batch, &touched),"touched_layouts":layout_space::touched_names(&working, &touched),"associations_updated":batch.associations_updated,"executed":true});
    if let Some(cw) = closed_world {
        response["closed_world"] = cw;
    }
    super::erase::report(&batch, &mut response);
    refs.report(&mut response);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{types::LineWeight, DwgReader, DxfVersion, EntityType};

    #[test]
    fn create_blank_web_drawing_and_edit_warm_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mm_dwg = dir.path().join("blank_mm.dwg");
        let in_dwg = dir.path().join("blank_in.dwg");
        let edited_dwg = dir.path().join("edited_mm.dwg");
        let mm_s = mm_dwg.to_string_lossy().into_owned();
        let in_s = in_dwg.to_string_lossy().into_owned();
        let edited_s = edited_dwg.to_string_lossy().into_owned();

        let err = create_blank_web_drawing("cm", &mm_s).unwrap_err();
        assert!(matches!(err, crate::CadError::InvalidArgs(_)));

        let mm_res = create_blank_web_drawing("mm", &mm_s).unwrap();
        assert_eq!(mm_res["ok"], true);
        assert_eq!(mm_res["version"], "AC1027");
        assert_eq!(mm_res["entities_created"], 0);
        assert_eq!(mm_res["layers_created"], 6);
        assert!(crate::doc_loader::doc_cache_contains_path_for_test(&mm_s));
        let (cached_mm, hit_mm, _) = crate::doc_loader::load_versioned_doc(&mm_s, None).unwrap();
        assert!(hit_mm);
        assert_eq!(cached_mm.doc.entities().count(), 0);

        let reread_mm = DwgReader::from_file(&mm_dwg).unwrap().read().unwrap();
        assert_eq!(reread_mm.version, DxfVersion::AC1027);
        assert_eq!(reread_mm.header.insertion_units, 4);
        assert_eq!(reread_mm.header.measurement, 1);
        assert!(!reread_mm.header.dim_text_inside_horizontal);
        assert!(!reread_mm.header.dim_text_outside_horizontal);
        assert_eq!(reread_mm.entities().count(), 0);
        let std_dim = reread_mm.dim_styles.get("Standard").unwrap();
        assert!(!std_dim.dimtih && !std_dim.dimtoh);
        assert!((std_dim.dimtxt - 250.0).abs() < 1e-9);
        for (name, color, lw) in BLANK_WEB_LAYERS {
            let layer = reread_mm.layers.get(name).unwrap();
            assert_eq!(layer.color.index(), Some(u16::from(color)));
            assert_eq!(layer.line_weight, LineWeight::Value(lw));
        }

        let in_res = create_blank_web_drawing("in", &in_s).unwrap();
        assert_eq!(in_res["ok"], true);
        let reread_in = DwgReader::from_file(&in_dwg).unwrap().read().unwrap();
        assert_eq!(reread_in.header.insertion_units, 1);
        assert_eq!(reread_in.header.measurement, 0);
        let in_dim = reread_in.dim_styles.get("Standard").unwrap();
        assert!(!in_dim.dimtih && !in_dim.dimtoh);
        assert!((in_dim.dimtxt - 9.0).abs() < 1e-9);

        let edit_spec = json!({
            "snapshot_version": mm_res["snapshot_version"],
            "operations": [{
                "op": "add",
                "type": "line",
                "layer": "Wall",
                "from": [0.0, 0.0],
                "to": [1000.0, 0.0]
            }]
        });
        let edit_res = edit_and_warm_cache_typed(&mm_s, &edit_spec, &edited_s).unwrap();
        assert_eq!(edit_res["ok"], true);
        assert!(crate::doc_loader::doc_cache_contains_path_for_test(&edited_s));
        let (cached_ed, hit_ed, _) =
            crate::doc_loader::load_versioned_doc(&edited_s, None).unwrap();
        assert!(hit_ed);
        assert!(cached_ed
            .doc
            .entities()
            .any(|e| matches!(e, EntityType::Line(_)) && e.common().layer == "Wall"));
    }
}
