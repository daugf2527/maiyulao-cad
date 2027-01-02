//! Strongly-typed AutoCAD native enablers, standards, and sidecar enrichment builders.
//!
//! Replaces legacy post-hoc JSON mutation helpers with strongly typed structs
//! (`InspectNativeEnrichments`, `MeasureNativeEnrichments`, `AuditNativeEnrichments`,
//! `AuditComplianceMetrics`) that serialize directly onto verb responses via
//! `#[serde(flatten)]` with 100% wire-schema compatibility.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use acadrust::CadDocument;
use cad_enablers::{
    decode_document_custom_entities_with_registry, document_anno_all_visible,
    document_annotation_scale, evaluate_document_fields, extract_document_upstream_metadata,
    extract_dynamic_block_instance_in, extract_underlays_and_gis,
    group_dynamic_bom_variants_from_placements, inspect_vertical_classes, list_document_scales,
    overlapping_insert_duplicates, run_db_integrity_audit, run_smart_block_count,
    run_smart_block_count_in_area,
    AnnotativeScaleInfo, DbAuditFinding, DocumentEnablersReport, DocumentUpstreamMetadata,
    DuplicateBlockAnomaly, DynamicBlockInstanceInfo, DynamicBomVariant, DynamicInsertMemo,
    EvaluatedFieldEntry, UnderlaysAndGisReport, VbaProjectAuditSummary, VerticalClassesReport,
};
use cad_sidecar::{detect_exploded_stroke_text, ExplodedStrokeDiagnosis, StrokeOcrConfig};
use cad_standards::{
    check_document_against_standards_with_metrics, extract_document_layer_states,
    load_standards_from_file, load_standards_from_toml_file, read_dst_database, read_las_file,
    validate_document_against_layer_state, LayerStateSummary, LayerStateValidationReport,
    StandardsAuditReport,
};
use serde::Serialize;
use serde_json::Value;

/// Summary payload for `"dynamic_blocks"` on `inspect`.
#[derive(Debug, Clone, Serialize)]
pub struct DynamicBlocksSummary {
    pub count: usize,
    pub variants: Vec<DynamicBomVariant>,
}

/// Dynamic INSERTs among `handles` (host-document INSERT handles, one per placement), each
/// paired with how many placements it stands for, in first-seen order. A nested or MINSERT
/// placement repeats its INSERT handle; each INSERT is evaluated once.
fn dynamic_placements(
    doc: &CadDocument,
    handles: impl IntoIterator<Item = u64>,
) -> Vec<(DynamicBlockInstanceInfo, usize)> {
    // One memo for every selected INSERT: each one without an extension dictionary of
    // its own walked every object of the drawing, once per parameter node of its
    // definition, and direct references of one definition share its answers.
    dynamic_placements_in(doc, handles, &DynamicInsertMemo::new())
}

/// [`dynamic_placements`] through `memo`, the one memo of `doc` every INSERT asks.
fn dynamic_placements_in<'a>(
    doc: &'a CadDocument,
    handles: impl IntoIterator<Item = u64>,
    memo: &DynamicInsertMemo<'a>,
) -> Vec<(DynamicBlockInstanceInfo, usize)> {
    let mut order = Vec::new();
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for handle in handles {
        let count = counts.entry(handle).or_insert(0);
        if *count == 0 {
            order.push(handle);
        }
        *count += 1;
    }
    order
        .into_iter()
        .filter_map(|handle| {
            let insert = doc
                .get_entity(acadrust::Handle::new(handle))
                .and_then(cad_kernel::as_insert)?;
            let info = extract_dynamic_block_instance_in(doc, insert, memo)?;
            Some((info, counts[&handle]))
        })
        .collect()
}

/// Dynamic-block info for the INSERTs a response already selected (one entry per INSERT),
/// so `dynamic_blocks` reports the same scope as the rows next to it.
pub fn dynamic_blocks_for_handles(
    doc: &CadDocument,
    handles: impl IntoIterator<Item = u64>,
) -> Vec<DynamicBlockInstanceInfo> {
    dynamic_placements(doc, handles).into_iter().map(|(info, _)| info).collect()
}

/// `dynamic_blocks` for the instance rows a response lists, given as
/// `(source_document_id, insert handle)`: each dynamic INSERT of the host drawing once, in row
/// order, and `None` when no listed row is dynamic. Rows of an external reference
/// (`source_document_id != 0`) belong to another drawing. Reads only the cached drawing and never
/// builds a scene, so it is bounded by the page it describes (filters and `--offset`/`--limit`
/// included) and stays within the working-set budget that page was planned under.
pub fn listed_dynamic_blocks(
    file: &str,
    rows: impl IntoIterator<Item = (usize, u64)>,
) -> Option<Vec<DynamicBlockInstanceInfo>> {
    let cached = crate::load_cad_doc_cached(file).ok()?;
    let host = rows.into_iter().filter(|&(document, _)| document == 0).map(|(_, handle)| handle);
    let blocks = dynamic_blocks_for_handles(&cached.doc, host);
    (!blocks.is_empty()).then_some(blocks)
}

/// Top-level INSERT handles of every layout (Model and each paper sheet), for
/// document-wide summaries such as `inspect`.
fn document_layout_insert_handles(doc: &CadDocument) -> Vec<u64> {
    let mut seen = HashSet::new();
    crate::collect_layouts(doc)
        .into_iter()
        .flat_map(|(_, block)| crate::layout_entities(doc, block))
        .filter_map(|e| cad_kernel::as_insert(e).map(|insert| insert.common.handle.value()))
        .filter(|handle| seen.insert(*handle))
        .collect()
}

/// Overlapping duplicate INSERTs drawn in `layout` (`None`: every layout, Model and each paper
/// sheet), each space checked on its own, so a stack on a sheet is that sheet's and a stack of
/// one evaluated dynamic-block variant (`*U<n>`) is found too (#1752). A layout name matches as
/// given, then ignoring case; a name that is no layout of the drawing has no duplicates.
pub fn overlapping_block_duplicates(
    doc: &CadDocument,
    layout: Option<&str>,
) -> Vec<DuplicateBlockAnomaly> {
    let layouts = crate::collect_layouts(doc);
    let chosen: Vec<acadrust::Handle> = match layout {
        None => layouts.iter().map(|(_, block)| *block).collect(),
        Some(name) => layouts
            .iter()
            .find(|(raw, _)| raw == name)
            .or_else(|| layouts.iter().find(|(raw, _)| raw.eq_ignore_ascii_case(name)))
            .map(|(_, block)| *block)
            .into_iter()
            .collect(),
    };
    let mut seen = HashSet::new();
    chosen
        .into_iter()
        .filter(|block| seen.insert(*block))
        .flat_map(|block| overlapping_insert_duplicates(doc, crate::layout_entities(doc, block)))
        .collect()
}

/// Summary payload for `"annotative_scale"` on `inspect`.
#[derive(Debug, Clone, Serialize)]
pub struct AnnotativeScaleSummary {
    pub current: AnnotativeScaleInfo,
    pub anno_all_visible: bool,
    pub scale_list_count: usize,
}

/// Strongly-typed native enabler enrichments attached to `inspect` responses.
#[derive(Debug, Clone, Default, Serialize)]
pub struct InspectNativeEnrichments {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_blocks: Option<DynamicBlocksSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluated_fields: Option<Vec<EvaluatedFieldEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluated_fields_sheet_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vertical_classes: Option<VerticalClassesReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotative_scale: Option<AnnotativeScaleSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exploded_stroke_text: Option<ExplodedStrokeDiagnosis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_object_enablers: Option<DocumentEnablersReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underlays_and_gis: Option<UnderlaysAndGisReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer_states: Option<Vec<LayerStateSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_metadata: Option<DocumentUpstreamMetadata>,
}

/// Options for [`build_inspect_native_enrichments`].
#[derive(Debug, Clone, Copy, Default)]
pub struct InspectNativeOpts<'a> {
    pub texts_total: usize,
    pub fields_filter: Option<&'a HashSet<String>>,
    pub dwg_path: Option<&'a Path>,
    pub sheet_set_path: Option<&'a Path>,
}

fn resolve_sheet_set_db(
    dwg_path: Option<&Path>,
    explicit_dst: Option<&Path>,
) -> Option<(PathBuf, acadrust::sheet_set::SheetSetDatabase)> {
    if let Some(p) = explicit_dst {
        if let Ok(db) = read_dst_database(p) {
            return Some((p.to_path_buf(), db));
        }
        return None;
    }
    let dir = dwg_path.and_then(|p| p.parent())?;
    let mut dsts: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dst"))
        })
        .collect();
    if dsts.len() == 1 {
        let p = dsts.pop()?;
        if let Ok(db) = read_dst_database(&p) {
            return Some((p, db));
        }
    }
    None
}

/// Build strongly-typed native AutoCAD enabler & stroke-OCR enrichments for `inspect`,
/// respecting optional `--fields` projection and explicit/auto-discovered `.dst` Sheet Sets.
pub fn build_inspect_native_enrichments(
    doc: &CadDocument,
    opts: &InspectNativeOpts<'_>,
) -> InspectNativeEnrichments {
    let wants = |k: &str| opts.fields_filter.map_or(true, |set| set.contains(k));
    let mut out = InspectNativeEnrichments::default();

    if wants("dynamic_blocks") {
        let placements = dynamic_placements(doc, document_layout_insert_handles(doc));
        if !placements.is_empty() {
            out.dynamic_blocks = Some(DynamicBlocksSummary {
                count: placements.len(),
                variants: group_dynamic_bom_variants_from_placements(placements),
            });
        }
    }

    if wants("evaluated_fields") {
        let resolved_dst = resolve_sheet_set_db(opts.dwg_path, opts.sheet_set_path);
        let eval_fields = evaluate_document_fields(doc, resolved_dst.as_ref().map(|(_, db)| db));
        if !eval_fields.is_empty() {
            out.evaluated_fields = Some(eval_fields);
            if let Some((dst_p, _)) = resolved_dst {
                out.evaluated_fields_sheet_set = Some(dst_p.to_string_lossy().into_owned());
            }
        }
    }

    if wants("vertical_classes") {
        let vc = inspect_vertical_classes(doc);
        if vc.has_arch
            || vc.has_civil3d
            || vc.has_map3d
            || !vc.arch_entities.is_empty()
            || !vc.civil_entities.is_empty()
            || !vc.vertical_objects.is_empty()
        {
            out.vertical_classes = Some(vc);
        }
    }

    if wants("annotative_scale") {
        let scales = list_document_scales(doc);
        let has_explicit_var = doc
            .drawing_variable("CANNOSCALE")
            .is_some_and(|s| !s.trim().is_empty())
            || !doc.header.current_annotation_scale.trim().is_empty();
        if !scales.is_empty() || has_explicit_var {
            out.annotative_scale = Some(AnnotativeScaleSummary {
                current: document_annotation_scale(doc),
                anno_all_visible: document_anno_all_visible(doc),
                scale_list_count: scales.len(),
            });
        }
    }

    if wants("exploded_stroke_text") && opts.texts_total <= 3 {
        let diag = detect_exploded_stroke_text(doc, &StrokeOcrConfig::default());
        if diag.exploded_stroke_text_detected {
            out.exploded_stroke_text = Some(diag);
        }
    }

    if wants("custom_object_enablers") {
        const MAX_ENABLER_DECODE_ENTITIES: usize =
            cad_enablers::enablers_impl::DEFAULT_MAX_ENABLER_ENTITIES;
        const MAX_ENABLER_SAMPLES: usize =
            cad_enablers::enablers_impl::DEFAULT_MAX_ENABLER_SAMPLES;
        let reg = crate::plugin_host::default_enabler_registry();
        let empty_extra = HashMap::new();
        let report = decode_document_custom_entities_with_registry(
            doc,
            &reg,
            &empty_extra,
            MAX_ENABLER_DECODE_ENTITIES,
            MAX_ENABLER_SAMPLES,
        );
        if report.matched_total > 0 || report.unmatched_total > 0 {
            out.custom_object_enablers = Some(report);
        }
    }

    if wants("underlays_and_gis") {
        let mut ug = extract_underlays_and_gis(doc);
        let has_geodata =
            crate::tiles::normalize_underlays_geodata(doc, opts.dwg_path, &mut ug);
        if !ug.underlays.is_empty()
            || has_geodata
            || !ug.object_data_tables.is_empty()
            || !ug.object_data_records.is_empty()
        {
            out.underlays_and_gis = Some(ug);
        }
    }

    if wants("layer_states") {
        let states = extract_document_layer_states(doc);
        if !states.is_empty() {
            out.layer_states = Some(states);
        }
    }

    if wants("upstream_metadata") {
        let meta = extract_document_upstream_metadata(doc);
        if !meta.is_empty() {
            out.upstream_metadata = Some(meta);
        }
    }

    out
}

/// Strongly-typed native enrichments attached to `measure` responses.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MeasureNativeEnrichments {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_bom_variants: Option<Vec<DynamicBomVariant>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlapping_block_duplicates_count: Option<usize>,
    /// Placement-scoped callers only: why the measured scene left host placements unexpanded
    /// (unresolved block references, block depth or cycle limits, MINSERT cap, entity budget).
    /// Present only then, when the variant counts and the duplicate count are lower bounds;
    /// geometry, XREF and document reasons never appear here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_bom_degraded_reasons: Option<Vec<String>>,
}

/// Build strongly-typed native enrichments for `measure` responses that counted no block
/// placements (automatically scoping smart block duplicate detection to `region_bbox` when
/// supplied, and skipping block-specific fields for `measure --only lengths` /
/// `--only layer-areas`, which count no blocks).
///
/// `dynamic_bom_variants` are never reported here: variants describe exactly the placements a
/// response counted, which only the measure `PlacementScope` knows, never the
/// whole drawing.
pub fn build_measure_native_enrichments(
    doc: &CadDocument,
    region_bbox: Option<[f64; 4]>,
    skip_for_lengths: bool,
) -> MeasureNativeEnrichments {
    if skip_for_lengths {
        return MeasureNativeEnrichments::default();
    }
    let region_poly = region_bbox.map(|[x0, y0, x1, y1]| [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]);
    let report = match region_poly.as_ref() {
        Some(poly) => run_smart_block_count_in_area(doc, Some(poly.as_slice())),
        None => run_smart_block_count(doc),
    };
    MeasureNativeEnrichments {
        dynamic_bom_variants: None,
        overlapping_block_duplicates_count: Some(report.overlapping_duplicates.len()),
        dynamic_bom_degraded_reasons: None,
    }
}

/// Strongly-typed compliance metrics collected from audit & domain computations for
/// declarative `[[compliance_rules]]` evaluation without reverse-scraping JSON.
#[derive(Debug, Clone, Default)]
pub struct AuditComplianceMetrics {
    pub total_net_area_cad: Option<f64>,
    pub total_net_area_m2: Option<f64>,
    pub door_min_clear_width_mm: Option<f64>,
}

impl AuditComplianceMetrics {
    /// Merge another layout's metrics into this aggregate (used for `--layout all`).
    pub fn merge_from(&mut self, other: &Self) {
        if let Some(a) = other.total_net_area_cad.filter(|v| v.is_finite()) {
            self.total_net_area_cad = Some(self.total_net_area_cad.unwrap_or(0.0) + a);
        }
        if let Some(m2) = other.total_net_area_m2.filter(|v| v.is_finite()) {
            self.total_net_area_m2 = Some(self.total_net_area_m2.unwrap_or(0.0) + m2);
        }
        if let Some(w) = other.door_min_clear_width_mm.filter(|v| v.is_finite() && *v > 0.0) {
            self.door_min_clear_width_mm = Some(match self.door_min_clear_width_mm {
                Some(cur) => cur.min(w),
                None => w,
            });
        }
    }

    /// Convert finite metrics into the numeric table consumed by `cad_standards`.
    pub fn to_metrics_map(&self) -> BTreeMap<String, f64> {
        let mut metrics = BTreeMap::new();
        if let Some(area) = self.total_net_area_cad.filter(|v| v.is_finite()) {
            metrics.insert("total_net_area_cad".to_string(), area);
        }
        if let Some(area_m2) = self.total_net_area_m2.filter(|v| v.is_finite()) {
            metrics.insert("total_net_area_m2".to_string(), area_m2);
        }
        if let Some(min_w) = self.door_min_clear_width_mm.filter(|v| v.is_finite() && *v > 0.0) {
            metrics.insert("door_min_clear_width_mm".to_string(), min_w);
        }
        metrics
    }
}

/// Options for [`build_audit_native_enrichments`].
#[derive(Debug, Clone, Copy, Default)]
pub struct AuditNativeOpts<'a> {
    pub dwg_path: Option<&'a Path>,
    /// The audited layout, whose own INSERTs `overlapping_block_duplicates` reports; `None` or
    /// `all` reports every layout's.
    pub layout: Option<&'a str>,
    pub standards_path: Option<&'a str>,
    pub layer_state_path: Option<&'a str>,
    pub accore_plugin_path: Option<&'a str>,
}

/// Strongly-typed database integrity summary serialized as `"db_integrity"`.
#[derive(Debug, Clone, Serialize)]
pub struct DbIntegritySummary {
    pub is_clean: bool,
    pub scanned_records: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub unused_app_id_count: usize,
    pub vba_projects: Vec<VbaProjectAuditSummary>,
    pub findings_count: usize,
    pub findings: Vec<DbAuditFinding>,
}

/// Strongly-typed duplicate block anomaly summary serialized as `"overlapping_block_duplicates"`.
#[derive(Debug, Clone, Serialize)]
pub struct OverlappingBlockDuplicatesSummary {
    pub count: usize,
    pub items: Vec<DuplicateBlockAnomaly>,
}

/// Strongly-typed native enrichments attached to `audit` responses.
#[derive(Debug, Clone, Serialize)]
pub struct AuditNativeEnrichments {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standards_audit: Option<StandardsAuditReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer_state_audit: Option<LayerStateValidationReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accore_plugin: Option<Value>,
    pub db_integrity: DbIntegritySummary,
    pub overlapping_block_duplicates: OverlappingBlockDuplicatesSummary,
}

/// Build strongly-typed `standards_audit`, `layer_state_audit`, `accore_plugin`,
/// `db_integrity`, and `overlapping_block_duplicates` enrichments for `audit`.
pub fn build_audit_native_enrichments(
    doc: &CadDocument,
    metrics: &AuditComplianceMetrics,
    opts: &AuditNativeOpts<'_>,
) -> Result<AuditNativeEnrichments, String> {
    let standards_audit = if let Some(sp) = opts
        .standards_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = Path::new(sp);
        let is_toml = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
        let profile = if is_toml {
            load_standards_from_toml_file(p)
                .map_err(|e| format!("Failed loading TOML standards '{}': {e}", p.display()))?
        } else {
            load_standards_from_file(p)
                .map_err(|e| format!("Failed loading CAD standards '{}': {e}", p.display()))?
        };
        let extra_metrics = metrics.to_metrics_map();
        Some(check_document_against_standards_with_metrics(
            doc,
            &profile,
            &extra_metrics,
        ))
    } else {
        None
    };

    let layer_state_audit = if let Some(lp) = opts
        .layer_state_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = Path::new(lp);
        let las = read_las_file(p)
            .map_err(|e| format!("Failed reading .las layer state '{}': {e}", p.display()))?;
        Some(validate_document_against_layer_state(doc, &las))
    } else {
        None
    };

    let accore_plugin = if let Some(plugin) = opts
        .accore_plugin_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(dp) = opts.dwg_path {
            let rt_cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
            let execute = rt_cfg.accore_bin.is_some();
            let plugin_pb = PathBuf::from(plugin);
            let mut commands: Vec<String> = rt_cfg
                .accore_commands
                .map(|raw| {
                    raw.split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if commands.is_empty() {
                if let Some(stem) = plugin_pb.file_stem().and_then(|s| s.to_str()) {
                    let safe_cmd: String = stem
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    if !safe_cmd.is_empty() {
                        commands.push(safe_cmd.to_ascii_uppercase());
                    }
                }
            }
            Some(crate::sidecar_accore::stage_or_run_accore_plugin(
                dp,
                &[plugin_pb],
                &commands,
                execute,
            )?)
        } else {
            None
        }
    } else {
        None
    };

    let db_rep = run_db_integrity_audit(doc);
    let findings_count = db_rep.findings.len();
    let findings: Vec<DbAuditFinding> = db_rep.findings.into_iter().take(20).collect();
    let db_integrity = DbIntegritySummary {
        is_clean: db_rep.is_clean,
        scanned_records: db_rep.scanned_records,
        error_count: db_rep.error_count,
        warning_count: db_rep.warning_count,
        unused_app_id_count: db_rep.unused_app_id_count,
        vba_projects: db_rep.vba_projects,
        findings_count,
        findings,
    };

    let layout = opts.layout.filter(|name| !name.eq_ignore_ascii_case("all"));
    let duplicates = overlapping_block_duplicates(doc, layout);
    let dup_count = duplicates.len();
    let dup_items: Vec<DuplicateBlockAnomaly> = duplicates.into_iter().take(20).collect();
    let overlapping_block_duplicates = OverlappingBlockDuplicatesSummary {
        count: dup_count,
        items: dup_items,
    };

    Ok(AuditNativeEnrichments {
        standards_audit,
        layer_state_audit,
        accore_plugin,
        db_integrity,
        overlapping_block_duplicates,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{AttributeEntity, Insert, Underlay, UnderlayType, UnknownEntity};
    use acadrust::EntityType;
    use acadrust::types::Vector3;
    use serde_json::json;

    /// #1752: `audit --layout` reports the duplicates of the layout it audits, never Model's.
    #[test]
    fn audit_duplicates_follow_the_audited_layout() {
        let mut doc = CadDocument::new();
        let mut record = acadrust::tables::BlockRecord::new("VALVE");
        record.handle = doc.allocate_handle();
        doc.block_records.add(record).unwrap();
        let valve = |x: f64| {
            EntityType::Insert(Box::new(Insert::new("VALVE", Vector3::new(x, x, 0.0))))
        };
        let hex = |h: acadrust::Handle| format!("{:X}", h.value());
        let model: Vec<String> =
            (0..2).map(|_| hex(doc.add_entity(valve(10.0)).unwrap())).collect();
        let paper: Vec<String> = (0..2)
            .map(|_| hex(doc.add_entity_to_layout(valve(20.0), "Layout1").unwrap()))
            .collect();
        let names = |layout: Option<&str>| -> Vec<(String, String)> {
            overlapping_block_duplicates(&doc, layout)
                .into_iter()
                .map(|d| (d.original_handle, d.duplicate_handle))
                .collect()
        };
        let model_pair = (model[0].clone(), model[1].clone());
        let paper_pair = (paper[0].clone(), paper[1].clone());
        assert_eq!(names(Some("Layout1")), [paper_pair.clone()]);
        assert_eq!(names(Some("layout1")), [paper_pair.clone()]);
        assert_eq!(names(Some("Model")), [model_pair.clone()]);
        assert_eq!(names(None), [model_pair.clone(), paper_pair.clone()]);
        assert!(names(Some("NO_SUCH_LAYOUT")).is_empty());

        let audit = |layout: Option<&str>| {
            let opts = AuditNativeOpts { layout, ..AuditNativeOpts::default() };
            build_audit_native_enrichments(&doc, &AuditComplianceMetrics::default(), &opts)
                .unwrap()
                .overlapping_block_duplicates
        };
        let sheet = audit(Some("Layout1"));
        assert_eq!(sheet.count, 1);
        assert_eq!(sheet.items[0].duplicate_handle, paper_pair.1);
        assert_eq!(sheet.items[0].insertion_point, [20.0, 20.0, 0.0]);
        assert_eq!(audit(Some("Model")).items[0].duplicate_handle, model_pair.1);
        assert_eq!(audit(Some("all")).count, 2);
        assert_eq!(audit(None).count, 2);
    }

    /// #1423: variants only ever come from the placements the response counted.
    #[test]
    fn measure_variants_never_fall_back_to_the_whole_drawing() {
        let mut doc = CadDocument::new();
        let plain = doc
            .add_entity(EntityType::Insert(Box::new(Insert::new("PLAIN", Vector3::ZERO))))
            .unwrap()
            .value();
        let none = build_measure_native_enrichments(&doc, None, false);
        assert!(none.dynamic_bom_variants.is_none());
        // Static INSERTs and handles that are not in the drawing are never dynamic placements.
        assert!(dynamic_blocks_for_handles(&doc, [plain, plain, 0xDEAD_BEEF]).is_empty());
    }

    /// The selected INSERTs are decided by one shared memo and its index, not one walk each.
    #[test]
    fn dynamic_placements_ask_one_shared_index() {
        use acadrust::objects::{
            BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType,
        };
        // A DWG definition whose graph is found only by its owner, and a static block.
        let mut doc = CadDocument::new();
        doc.dwg_source_version = Some(acadrust::types::DxfVersion::AC1032);
        let mut records = Vec::new();
        for name in ["Parent", "Bench"] {
            let mut record = acadrust::tables::BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            records.push(record.handle);
            doc.block_records.add(record).unwrap();
        }
        let (root, node) = (doc.allocate_handle(), doc.allocate_handle());
        let mut dict = Dictionary::new();
        dict.handle = root;
        dict.owner = records[0];
        dict.add_entry("ACAD_ENHANCEDBLOCK", node);
        doc.objects.insert(root, ObjectType::Dictionary(dict));
        doc.objects.insert(
            node,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: node,
                owner: root,
                data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
                ..Default::default()
            }),
        );
        let mut add = |name: &str| {
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::ZERO))))
                .unwrap()
                .value()
        };
        let (dynamic, fixed) = (add("Parent"), add("Bench"));
        let selected = [dynamic, fixed, dynamic];
        let counted = |rows: Vec<(DynamicBlockInstanceInfo, usize)>| -> Vec<usize> {
            rows.into_iter().map(|(_, n)| n).collect()
        };

        // Positive: the dynamic INSERT is found once, standing for both its placements,
        // through the public entry and through an index built from this drawing.
        assert_eq!(counted(dynamic_placements(&doc, selected)), [2]);
        let owned = doc.owned_dictionaries();
        let full = DynamicInsertMemo::with_index(
            cad_kernel::DynamicBlockIndex::with_owned_dictionaries(owned),
        );
        assert_eq!(counted(dynamic_placements_in(&doc, selected, &full)), [2]);
        assert_eq!(dynamic_blocks_for_handles(&doc, selected).len(), 1);
        // The static INSERT alone, and an empty selection, are no dynamic placements.
        assert!(dynamic_placements_in(&doc, [fixed], &full).is_empty());
        assert!(dynamic_placements_in(&doc, std::iter::empty(), &full).is_empty());

        // Negative: a memo whose index's owner table lacks Parent proves every selected
        // INSERT asks only that index; a per-INSERT walk over every object would
        // still find the graph.
        let blind = DynamicInsertMemo::with_index(
            cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default()),
        );
        assert!(dynamic_placements_in(&doc, selected, &blind).is_empty());
    }

    #[test]
    fn test_p2_all_six_newly_wired_plugin_capabilities() {
        let mut doc = CadDocument::new();

        // 1. CustomObjectEnabler (Civil3D AECC_TIN_SURFACE + TArch TCH_WALL)
        let mut u_civil = UnknownEntity::new("AECC_TIN_SURFACE");
        u_civil.common.layer = "C-TOPO".into();
        doc.add_entity(EntityType::Unknown(Box::new(u_civil))).unwrap();
        let mut u_tarch = UnknownEntity::new("TCH_WALL");
        u_tarch.common.layer = "WALL".into();
        doc.add_entity(EntityType::Unknown(Box::new(u_tarch))).unwrap();

        // 2. Underlay (PDFUNDERLAY)
        let mut pdf_u = Underlay::new(UnderlayType::Pdf);
        pdf_u.common.layer = "PDF-BG".into();
        doc.add_entity(EntityType::Underlay(Box::new(pdf_u))).unwrap();

        // 3. Embedded .las LayerState via cad_standards
        let las_path = std::env::temp_dir().join(format!(
            "maiyulao_p2_plugin_test_{}.las",
            std::process::id()
        ));
        let las_content = "AcDbLayerState\n1\nMY_STATE\n301\nTest\n91\n1\n90\n1\n8\n0\n90\n0\n62\n7\n6\nContinuous\n370\n-3\n";
        std::fs::write(&las_path, las_content).unwrap();
        let las_state = cad_standards::read_las_file(&las_path).unwrap();
        let (_lh, _restored) = cad_standards::import_las_into_document(&mut doc, las_state, true);
        let _ = std::fs::remove_file(&las_path);

        // Verify build_inspect_native_enrichments wires enablers + underlays_and_gis + layer_states
        let inspect_enrich = build_inspect_native_enrichments(
            &doc,
            &InspectNativeOpts {
                texts_total: 10,
                fields_filter: None,
                dwg_path: None,
                sheet_set_path: None,
            },
        );
        let obj = serde_json::to_value(&inspect_enrich).expect("serialize InspectNativeEnrichments");
        assert_eq!(
            obj["custom_object_enablers"]["matched_total"].as_u64(),
            Some(2),
            "default_enabler_registry must decode both Civil3D and TArch entities"
        );
        assert_eq!(
            obj["custom_object_enablers"]["by_enabler"]["enabler-civil3d"].as_u64(),
            Some(1)
        );
        assert_eq!(
            obj["custom_object_enablers"]["by_enabler"]["enabler-tarch"].as_u64(),
            Some(1)
        );
        assert_eq!(
            obj["underlays_and_gis"]["underlays"]
                .as_array()
                .map(|a| a.len()),
            Some(1),
            "extract_underlays_and_gis must surface PDFUNDERLAY"
        );
        assert!(
            obj.get("layer_states")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "extract_document_layer_states must surface imported .las state"
        );

        // 4. Region-scoped smart block count via build_measure_native_enrichments
        let m_enrich =
            build_measure_native_enrichments(&doc, Some([0.0, 0.0, 100.0, 100.0]), false);
        assert!(m_enrich.overlapping_block_duplicates_count.is_some());
        let m_lengths =
            build_measure_native_enrichments(&doc, Some([0.0, 0.0, 100.0, 100.0]), true);
        assert!(m_lengths.overlapping_block_duplicates_count.is_none());

        // 5. Legacy multiline ATTRIB stitching in cad_enablers
        let mut ins = Insert::new("ML_BLK", Vector3::ZERO);
        let mut a1 = AttributeEntity::new("NOTE_001".to_string(), "LINE_ONE".to_string());
        a1.common.handle = doc.allocate_handle();
        let mut a2 = AttributeEntity::new("NOTE_002".to_string(), "LINE_TWO".to_string());
        a2.common.handle = doc.allocate_handle();
        ins.attributes.push(a1);
        ins.attributes.push(a2);
        let merged = cad_enablers::merge_legacy_multiline_attribs(&ins.attributes, &doc);
        assert_eq!(
            merged.get("NOTE").map(String::as_str),
            Some("LINE_ONE\nLINE_TWO")
        );

        // 6. Headless accoreconsole plugin bridge dry-run staging
        let dwg_tmp = std::env::temp_dir().join(format!(
            "maiyulao_p2_accore_{}.dxf",
            std::process::id()
        ));
        std::fs::write(&dwg_tmp, "0\nEOF\n").unwrap();
        let staged = crate::sidecar_accore::stage_or_run_accore_plugin(
            &dwg_tmp,
            &[PathBuf::from("MyAudit.arx")],
            &["MYAUDIT".to_string()],
            false,
        )
        .expect("accore dry-run stage");
        let _ = std::fs::remove_file(&dwg_tmp);
        if let Some(sb) = staged["sandbox_dir"].as_str() {
            let _ = std::fs::remove_dir_all(sb);
        }
        assert_eq!(staged["mode"], "staged_dry_run");
        assert_eq!(staged["plugin_kinds"], json!(["ObjectArx"]));
    }

    #[test]
    fn typed_audit_compliance_metrics_maps_finite_positive_values() {
        let mut m = AuditComplianceMetrics {
            total_net_area_cad: Some(1200.5),
            total_net_area_m2: Some(12.0),
            door_min_clear_width_mm: Some(900.0),
        };
        m.merge_from(&AuditComplianceMetrics {
            total_net_area_cad: Some(300.0),
            total_net_area_m2: Some(f64::NAN),
            door_min_clear_width_mm: Some(820.0),
        });
        let map = m.to_metrics_map();
        assert_eq!(map.get("total_net_area_cad"), Some(&1500.5));
        assert_eq!(map.get("total_net_area_m2"), Some(&12.0));
        assert_eq!(map.get("door_min_clear_width_mm"), Some(&820.0));
    }
}
