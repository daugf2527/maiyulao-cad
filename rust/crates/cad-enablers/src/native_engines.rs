//! Native `acadrust` engine wrappers:
//! - [`acadrust::fields`]: `AcDbField` + `DIESEL` / `AcVar` / `AcSm` / `AcExpr` / `AcObjProp` evaluation
//! - [`acadrust::count`]: smart block counts + overlapping duplicate block placement detection
//! - [`acadrust::audit`]: database handle, owner, geometry, and table integrity checks
//! - `Underlay` (`PDFUNDERLAY` / `DGNUNDERLAY` / `DWFUNDERLAY`) paired with `UnderlayDefinition`
//! - `GeoData` CRS/EPSG/north-direction/design-point & Map 3D `ObjectData` extraction

use std::collections::{BTreeMap, HashMap, HashSet};

use acadrust::audit::{AuditIssue, AuditLocation, AuditReport, AuditSeverity};
use acadrust::count::{self, BlockInstance};
use acadrust::entities::{EntityType, UnderlayDisplayFlags, UnderlayType};
use acadrust::fields::{self, DateLocale, FieldContext};
use acadrust::objects::{
    GeoData, ObjectDataType, ObjectDataValue, ObjectType, UnderlayDefinition,
};
use acadrust::sheet_set::SheetSetDatabase;
use acadrust::types::Handle;
use acadrust::CadDocument;
use serde::{Deserialize, Serialize};

use crate::dynamic_blocks::{extract_dynamic_block_instance_in, DynamicInsertMemo};

mod crs_lex;

/// Configurable host context for `acadrust::fields` (`DIESEL`, `AcVar`, `AcSm`).
#[derive(Debug, Clone)]
pub struct EnablerFieldContext<'a> {
    /// Astronomical Julian date used for `$(getvar,date)` / `$(edtime,...)` / `AcVar Date`.
    pub now_julian: f64,
    pub login: Option<String>,
    pub plotting: bool,
    pub file_size: Option<u64>,
    pub env_vars: BTreeMap<String, String>,
    pub sys_vars: BTreeMap<String, String>,
    pub date_locale: DateLocale,
    pub sheet_set: Option<&'a SheetSetDatabase>,
}

impl<'a> Default for EnablerFieldContext<'a> {
    fn default() -> Self {
        Self {
            // 2026-01-01 00:00:00 UTC as deterministic default Julian date
            now_julian: 2461041.5,
            login: None,
            plotting: false,
            file_size: None,
            env_vars: BTreeMap::new(),
            sys_vars: BTreeMap::new(),
            date_locale: DateLocale::default(),
            sheet_set: None,
        }
    }
}

impl<'a> EnablerFieldContext<'a> {
    pub fn with_sheet_set(sheet_set: Option<&'a SheetSetDatabase>) -> Self {
        Self {
            sheet_set,
            ..Self::default()
        }
    }
}

impl FieldContext for EnablerFieldContext<'_> {
    fn now_julian(&self) -> f64 {
        self.now_julian
    }

    fn plotting(&self) -> bool {
        self.plotting
    }

    fn login(&self) -> Option<String> {
        self.login.clone()
    }

    fn getenv(&self, name: &str) -> Option<String> {
        self.env_vars
            .get(name)
            .cloned()
            .or_else(|| {
                self.env_vars
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone())
            })
    }

    fn getvar(&self, name: &str) -> Option<String> {
        self.sys_vars
            .get(name)
            .cloned()
            .or_else(|| {
                self.sys_vars
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone())
            })
    }

    fn file_size(&self) -> Option<u64> {
        self.file_size
    }

    fn date_locale(&self) -> DateLocale {
        self.date_locale.clone()
    }

    fn sheet_sets(
        &self,
        f: &mut dyn FnMut(&SheetSetDatabase) -> Option<String>,
    ) -> Option<String> {
        self.sheet_set.and_then(f)
    }
}

/// One dynamically evaluated `AcDbField` entry hosted by `TEXT`, `MTEXT`, `ATTRIB`, or `ACAD_TABLE`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedFieldEntry {
    pub host_handle: String,
    pub host_entity_type: String,
    pub field_handle: Option<String>,
    pub cell_location: Option<(usize, usize)>,
    pub evaluator: Option<String>,
    pub field_code: Option<String>,
    pub cached_text: String,
    pub evaluated_text: Option<String>,
    pub changed_from_cache: bool,
}

/// Evaluate all `AcDbField` objects on `TEXT`, `MTEXT`, `ATTRIB`, and `ACAD_TABLE`
/// entities in `doc` using `acadrust::fields` (`DIESEL`, `AcVar`, `AcSm`, `AcExpr`,
/// `AcObjProp`, `AcCount`).
pub fn evaluate_document_fields(
    doc: &CadDocument,
    sheet_set_opt: Option<&SheetSetDatabase>,
) -> Vec<EvaluatedFieldEntry> {
    let ctx = EnablerFieldContext::with_sheet_set(sheet_set_opt);
    evaluate_document_fields_with_context(doc, &ctx)
}

/// Evaluate all `AcDbField` objects in `doc` with a caller-supplied [`FieldContext`].
pub fn evaluate_document_fields_with_context(
    doc: &CadDocument,
    ctx: &dyn FieldContext,
) -> Vec<EvaluatedFieldEntry> {
    // O(N_objects) fast exit: if the document contains neither `doc.fields` nor any
    // `ObjectType::Field` / `FieldList` objects, zero entities can host dynamic fields.
    let has_any_field = !doc.fields.is_empty()
        || doc
            .objects
            .values()
            .any(|o| matches!(o, ObjectType::Field(_) | ObjectType::FieldList(_)));
    if !has_any_field {
        return Vec::new();
    }

    // Build a one-pass owner -> xdictionary index so we never call O(N_objects)
    // `doc.extension_dictionary_handle(host)` inside the entity loop.
    let mut xdict_by_owner: std::collections::HashMap<Handle, Handle> =
        std::collections::HashMap::new();
    for (&obj_h, obj) in &doc.objects {
        if let ObjectType::Dictionary(d) = obj {
            if !d.owner.is_null() && d.contains_key("ACAD_FIELD") {
                xdict_by_owner.entry(d.owner).or_insert(obj_h);
            }
        }
    }

    let mut results = Vec::new();
    let mut seen_hosts: HashSet<(Handle, Option<Handle>)> = HashSet::new();

    for entity in doc.entities() {
        match entity {
            EntityType::Text(t) => {
                let host = t.common.handle;
                if let Some(entry) =
                    eval_text_host(doc, host, t.common.xdictionary_handle, &xdict_by_owner, "TEXT", &t.value, ctx)
                {
                    seen_hosts.insert((host, None));
                    results.push(entry);
                }
            }
            EntityType::MText(m) => {
                let host = m.common.handle;
                if let Some(entry) =
                    eval_text_host(doc, host, m.common.xdictionary_handle, &xdict_by_owner, "MTEXT", &m.value, ctx)
                {
                    seen_hosts.insert((host, None));
                    results.push(entry);
                }
            }
            EntityType::AttributeEntity(a) => {
                let host = a.common.handle;
                if let Some(entry) =
                    eval_text_host(doc, host, a.common.xdictionary_handle, &xdict_by_owner, "ATTRIB", &a.value, ctx)
                {
                    seen_hosts.insert((host, None));
                    results.push(entry);
                }
            }
            other if cad_kernel::is_insert(other) => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    for a in &ins.attributes {
                        let host = a.common.handle;
                        if seen_hosts.contains(&(host, None)) {
                            continue;
                        }
                        if let Some(entry) = eval_text_host(
                            doc,
                            host,
                            a.common.xdictionary_handle,
                            &xdict_by_owner,
                            "ATTRIB",
                            &a.value,
                            ctx,
                        ) {
                            seen_hosts.insert((host, None));
                            results.push(entry);
                        }
                    }
                }
            }
            EntityType::Table(tbl) => {
                let host = tbl.common.handle;
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        for content in &cell.contents {
                            let Some(fh) = content.field_handle else {
                                continue;
                            };
                            if fh.is_null() || !seen_hosts.insert((host, Some(fh))) {
                                continue;
                            }
                            let cached = content.value.text.clone();
                            let evaluated = evaluate_single_field_handle(doc, fh, host, ctx);
                            let (evaluator, field_code) = field_meta(doc, fh);
                            let changed = evaluated
                                .as_deref()
                                .is_some_and(|ev| ev != cached.as_str());
                            results.push(EvaluatedFieldEntry {
                                host_handle: format!("{:X}", host.value()),
                                host_entity_type: "ACAD_TABLE".to_string(),
                                field_handle: Some(format!("{:X}", fh.value())),
                                cell_location: Some((r_idx, c_idx)),
                                evaluator,
                                field_code,
                                cached_text: cached,
                                evaluated_text: evaluated,
                                changed_from_cache: changed,
                            });
                        }
                        if let Some(fh) = cell.value_handle {
                            if !fh.is_null()
                                && (doc.fields.contains_key(&fh)
                                    || matches!(doc.objects.get(&fh), Some(ObjectType::Field(_))))
                                && seen_hosts.insert((host, Some(fh)))
                            {
                                let cached = cell
                                    .contents
                                    .first()
                                    .map(|c| c.value.text.clone())
                                    .unwrap_or_default();
                                let evaluated = evaluate_single_field_handle(doc, fh, host, ctx);
                                let (evaluator, field_code) = field_meta(doc, fh);
                                let changed = evaluated
                                    .as_deref()
                                    .is_some_and(|ev| ev != cached.as_str());
                                results.push(EvaluatedFieldEntry {
                                    host_handle: format!("{:X}", host.value()),
                                    host_entity_type: "ACAD_TABLE".to_string(),
                                    field_handle: Some(format!("{:X}", fh.value())),
                                    cell_location: Some((r_idx, c_idx)),
                                    evaluator,
                                    field_code,
                                    cached_text: cached,
                                    evaluated_text: evaluated,
                                    changed_from_cache: changed,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    results
}

/// Directly evaluate a standalone DIESEL or AutoCAD field expression via `acadrust::fields::evaluate_code`.
///
/// Accepts either a raw DIESEL expression like `$(upper,"hello")` (automatically wrapped
/// in `\AcDiesel `) or a full AutoCAD field code like `%<\AcVar Author>%` / `\AcDiesel $(+,2,3)`.
pub fn evaluate_diesel_expression(
    doc: &CadDocument,
    expr: &str,
    ctx: &dyn FieldContext,
) -> Option<String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return None;
    }
    let code = if trimmed.starts_with("%<") || trimmed.starts_with('\\') {
        trimmed.to_string()
    } else {
        format!("\\AcDiesel {trimmed}")
    };
    fields::evaluate_code(doc, &code, &[], None, ctx)
}

fn eval_text_host(
    doc: &CadDocument,
    host: Handle,
    direct_xdict: Option<Handle>,
    xdict_by_owner: &std::collections::HashMap<Handle, Handle>,
    entity_type: &str,
    cached_text: &str,
    ctx: &dyn FieldContext,
) -> Option<EvaluatedFieldEntry> {
    let xdict_opt = direct_xdict.or_else(|| xdict_by_owner.get(&host).copied());
    // Resolve a single deterministic container handle before evaluating so both
    // `evaluated_text` and `(field_handle, evaluator, field_code)` always come
    // from the exact same AcDbField regardless of `doc.fields` HashMap order.
    if let Some(field_handle) = find_deterministic_host_field_handle(doc, host, xdict_opt) {
        let evaluated = evaluate_single_field_handle(doc, field_handle, host, ctx);
        let (evaluator, field_code) = field_meta(doc, field_handle);
        let changed = evaluated
            .as_deref()
            .is_some_and(|ev| ev != cached_text);
        return Some(EvaluatedFieldEntry {
            host_handle: format!("{:X}", host.value()),
            host_entity_type: entity_type.to_string(),
            field_handle: Some(format!("{:X}", field_handle.value())),
            cell_location: None,
            evaluator,
            field_code,
            cached_text: cached_text.to_string(),
            evaluated_text: evaluated,
            changed_from_cache: changed,
        });
    }
    None
}

fn field_owner_of(doc: &CadDocument, h: Handle) -> Option<Handle> {
    if let Some(f) = doc.fields.get(&h) {
        return Some(f.owner);
    }
    match doc.objects.get(&h)? {
        ObjectType::Dictionary(d) => Some(d.owner),
        ObjectType::Field(f) => Some(f.owner),
        ObjectType::Unknown { owner, .. } => Some(*owner),
        other => other.toolset_record().map(|(_, object)| object.owner),
    }
}

fn field_host_of(doc: &CadDocument, field_handle: Handle) -> Option<Handle> {
    let mut h = field_handle;
    for _ in 0..12 {
        let o = field_owner_of(doc, h)?;
        if o.is_null() {
            return None;
        }
        if field_owner_of(doc, o).is_none() {
            return Some(o);
        }
        h = o;
    }
    None
}

fn find_deterministic_host_field_handle(
    doc: &CadDocument,
    host: Handle,
    xdict_opt: Option<Handle>,
) -> Option<Handle> {
    if let Some(fh) = xdict_opt.and_then(|xh| find_acad_field_handle_from_xdict(doc, xh)) {
        return Some(fh);
    }
    if doc.fields.is_empty() {
        return None;
    }
    // Without an extension dictionary entry, choose the lowest-handle `_text`
    // container whose owner chain terminates at `host`; fall back to lowest-handle
    // field owned directly by `host`.
    let mut text_containers: Vec<Handle> = doc
        .fields
        .iter()
        .filter(|(fh, fd)| fd.evaluator == "_text" && field_host_of(doc, **fh) == Some(host))
        .map(|(fh, _)| *fh)
        .collect();
    if let Some(min_h) = text_containers.drain(..).min_by_key(|h| h.value()) {
        return Some(min_h);
    }
    doc.fields
        .iter()
        .filter(|(_, fd)| fd.owner == host)
        .map(|(fh, _)| *fh)
        .min_by_key(|h| h.value())
}

/// Evaluate a single `AcDbField` handle (including `DIESEL`, `AcVar`, `AcExpr`, `AcObjProp`,
/// and composite `_text` child fields) in O(1) without scanning all document entities.
pub fn evaluate_field_handle(
    doc: &CadDocument,
    field_handle: Handle,
    host: Handle,
) -> Option<String> {
    let ctx = EnablerFieldContext::default();
    evaluate_single_field_handle(doc, field_handle, host, &ctx)
}

fn evaluate_single_field_handle(
    doc: &CadDocument,
    field_handle: Handle,
    host: Handle,
    ctx: &dyn FieldContext,
) -> Option<String> {
    let mut visited = std::collections::HashSet::new();
    evaluate_single_field_handle_rec(doc, field_handle, host, ctx, 0, &mut visited)
}

fn evaluate_single_field_handle_rec(
    doc: &CadDocument,
    field_handle: Handle,
    host: Handle,
    ctx: &dyn FieldContext,
    depth: usize,
    visited: &mut std::collections::HashSet<Handle>,
) -> Option<String> {
    const MAX_FIELD_DEPTH: usize = 16;
    if depth >= MAX_FIELD_DEPTH || field_handle.is_null() || !visited.insert(field_handle) {
        return None;
    }
    let out = if let Some(val) = fields::resolve_handle(doc, field_handle, host, ctx) {
        Some(val)
    } else if let Some(ObjectType::Field(f)) = doc.objects.get(&field_handle) {
        if f.evaluator_id == "_text" && !f.child_fields.is_empty() {
            let mut out = f.code.clone();
            for (idx, child_h) in f.child_fields.iter().enumerate() {
                let placeholder = format!("%<\\_FldIdx {idx}>%");
                let Some(child_val) =
                    evaluate_single_field_handle_rec(doc, *child_h, host, ctx, depth + 1, visited)
                else {
                    // Never surface an unresolved `%<\_FldIdx N>%` placeholder as an evaluated value.
                    return None;
                };
                out = out.replace(&placeholder, &child_val);
            }
            if out.contains("%<\\_FldIdx ") {
                None
            } else {
                Some(out)
            }
        } else {
            fields::evaluate_code(doc, &f.code, &f.referenced_objects, Some(host), ctx)
        }
    } else {
        None
    };
    visited.remove(&field_handle);
    out
}

fn find_acad_field_handle_from_xdict(doc: &CadDocument, xdict_h: Handle) -> Option<Handle> {
    let ObjectType::Dictionary(xdict) = doc.objects.get(&xdict_h)? else {
        return None;
    };
    let field_dict_h = xdict.get("ACAD_FIELD")?;
    match doc.objects.get(&field_dict_h)? {
        ObjectType::Dictionary(fd) => fd.get("TEXT").or_else(|| fd.values().next()),
        ObjectType::Field(_) => Some(field_dict_h),
        _ => None,
    }
}

fn field_meta(doc: &CadDocument, fh: Handle) -> (Option<String>, Option<String>) {
    if let Some(fd) = doc.fields.get(&fh) {
        return (Some(fd.evaluator.clone()), Some(fd.code.clone()));
    }
    if let Some(ObjectType::Field(f)) = doc.objects.get(&fh) {
        return (Some(f.evaluator_id.clone()), Some(f.code.clone()));
    }
    (None, None)
}

// ── Smart Block Count & Overlapping Duplicate Anomaly Detection ─────────────

/// An identical block pasted directly on top of another instance at the same transform.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuplicateBlockAnomaly {
    pub block_name: String,
    pub duplicate_handle: String,
    pub original_handle: String,
    pub layer: String,
    pub insertion_point: [f64; 3],
    pub scale: [f64; 3],
    pub rotation: f64,
}

/// Breakdown bucket by `(layer, scale, mirrored)` from `acadrust::count::expanded_counts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockCountBucket {
    pub layer: Option<String>,
    pub scale: Option<[f64; 3]>,
    pub mirrored: Option<bool>,
    pub label: String,
    pub count: usize,
}

/// Per-block summary combining unique counts, duplicate handles, and property buckets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockCountSummary {
    pub block_name: String,
    pub unique_count: usize,
    pub duplicate_count: usize,
    pub total_instances: usize,
    pub counted_handles: Vec<String>,
    pub duplicate_handles: Vec<String>,
    pub breakdown: Vec<BlockCountBucket>,
}

/// Full report from `acadrust::count` smart block counting + duplicate anomaly detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartBlockCountReport {
    pub total_block_definitions_counted: usize,
    pub total_unique_instances: usize,
    pub total_duplicate_anomalies: usize,
    pub counts: Vec<BlockCountSummary>,
    pub overlapping_duplicates: Vec<DuplicateBlockAnomaly>,
}

/// Run `acadrust::count` smart block counting over model space and report
/// overlapping duplicate placements (`duplicate_of`).
pub fn run_smart_block_count(doc: &CadDocument) -> SmartBlockCountReport {
    run_smart_block_count_in_area(doc, None)
}

/// Run `acadrust::count` smart block counting optionally restricted to a 2D polygon boundary.
pub fn run_smart_block_count_in_area(
    doc: &CadDocument,
    area: Option<&[[f64; 2]]>,
) -> SmartBlockCountReport {
    let instances: Vec<BlockInstance> = count::block_instances(doc, area);
    let grouped = count::block_counts(&instances);

    let mut overlapping_duplicates = Vec::new();
    for inst in &instances {
        if let Some(orig) = inst.duplicate_of {
            let (pt, rot) = match doc.get_entity(inst.handle).and_then(cad_kernel::as_insert) {
                Some(ins) => (
                    [ins.insert_point.x, ins.insert_point.y, ins.insert_point.z],
                    ins.rotation,
                ),
                _ => ([0.0, 0.0, 0.0], 0.0),
            };
            overlapping_duplicates.push(DuplicateBlockAnomaly {
                block_name: inst.name.clone(),
                duplicate_handle: format!("{:X}", inst.handle.value()),
                original_handle: format!("{:X}", orig.value()),
                layer: inst.layer.clone(),
                insertion_point: pt,
                scale: inst.scale,
                rotation: rot,
            });
        }
    }

    let mut counts = Vec::with_capacity(grouped.len());
    let mut total_unique = 0usize;
    for bc in grouped {
        total_unique += bc.counted.len();
        let expanded = count::expanded_counts(&instances, &bc.name, true, true, true);
        let breakdown = expanded
            .into_iter()
            .map(|(key, n)| BlockCountBucket {
                label: key.label(),
                layer: key.layer,
                scale: key.scale,
                mirrored: key.mirror_state,
                count: n,
            })
            .collect();
        counts.push(BlockCountSummary {
            block_name: bc.name,
            unique_count: bc.counted.len(),
            duplicate_count: bc.duplicates.len(),
            total_instances: bc.counted.len() + bc.duplicates.len(),
            counted_handles: bc
                .counted
                .iter()
                .map(|h| format!("{:X}", h.value()))
                .collect(),
            duplicate_handles: bc
                .duplicates
                .iter()
                .map(|h| format!("{:X}", h.value()))
                .collect(),
            breakdown,
        });
    }

    SmartBlockCountReport {
        total_block_definitions_counted: counts.len(),
        total_unique_instances: total_unique,
        total_duplicate_anomalies: overlapping_duplicates.len(),
        counts,
        overlapping_duplicates,
    }
}

/// Overlapping duplicates among the top-level `INSERT`s of one space (Model or one paper
/// layout), the entities that space lists.
///
/// `acadrust::count::block_instances` reads Model only and leaves out every `*` block, so a
/// stack on a paper sheet, or of one evaluated dynamic-block variant (`*U<n>`), was never
/// seen (#1752). This is the same exact-overlap test on the space a caller names: one block
/// record (by name, case-insensitive) at the same insertion point, rotation, scale factors and
/// extrusion, each rounded to 1e-6, with the first copy seen as the original. An anonymous
/// record takes part only when it is the evaluated representation of a dynamic block, and the
/// anomaly names it by that definition; other anonymous blocks and external references stay
/// out, as in acadrust. A stack never spans two spaces: call once per space.
pub fn overlapping_insert_duplicates<'a>(
    doc: &'a CadDocument,
    entities: impl IntoIterator<Item = &'a EntityType>,
) -> Vec<DuplicateBlockAnomaly> {
    let memo = DynamicInsertMemo::new();
    let round = |v: f64| (v * 1e6).round() as i64;
    let mut seen: HashMap<(String, [i64; 10]), Handle> = HashMap::new();
    let mut out = Vec::new();
    for insert in entities.into_iter().filter_map(cad_kernel::as_insert) {
        let Some(record) = cad_kernel::resolve_insert_block(doc, insert) else {
            continue;
        };
        if record.flags.is_xref || record.flags.is_xref_overlay || record.flags.is_external {
            continue;
        }
        let block_name = if record.name.starts_with('*') || record.flags.anonymous {
            match extract_dynamic_block_instance_in(doc, insert, &memo) {
                Some(info) if info.is_dynamic => info.canonical_block_name,
                _ => continue,
            }
        } else {
            record.name.clone()
        };
        let (sx, sy, sz) = (insert.x_scale(), insert.y_scale(), insert.z_scale());
        let (p, n) = (insert.insert_point, insert.normal);
        // The raw record, not the definition: two `*U` variants of one dynamic block differ.
        let key = (
            record.name.to_ascii_uppercase(),
            [p.x, p.y, p.z, insert.rotation, sx, sy, sz, n.x, n.y, n.z].map(round),
        );
        let handle = insert.common.handle;
        let Some(&original) = seen.get(&key) else {
            seen.insert(key, handle);
            continue;
        };
        out.push(DuplicateBlockAnomaly {
            block_name,
            duplicate_handle: format!("{:X}", handle.value()),
            original_handle: format!("{:X}", original.value()),
            layer: insert.common.layer.clone(),
            insertion_point: [p.x, p.y, p.z],
            scale: [sx.abs(), sy.abs(), sz.abs()],
            rotation: insert.rotation,
        });
    }
    out
}

// ── Database Integrity Audit (`acadrust::audit`) ───────────────────────────

/// One structured database integrity finding produced by `acadrust::audit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DbAuditFinding {
    pub code: String,
    pub severity: String,
    pub location: String,
    pub handle: Option<String>,
    pub message: String,
    pub repairable: bool,
}

/// Embedded VBA macro project security summary extracted via `acadrust::compound_file` + `acadrust::vba`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VbaModuleAudit {
    pub name: String,
    pub line_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suspicious_apis: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_preview: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VbaProjectAuditSummary {
    pub handle: String,
    pub payload_bytes: usize,
    pub module_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<VbaModuleAudit>,
}

/// Serializable database integrity audit report wrapping `acadrust::audit::AuditReport`
/// plus `acadrust::vba` security inspection and `CadDocument::unused_app_ids`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DbIntegrityAuditReport {
    pub is_clean: bool,
    pub scanned_records: usize,
    pub scanned_entities: usize,
    pub scanned_objects: usize,
    pub scanned_table_entries: usize,
    pub error_count: usize,
    pub warning_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub unused_app_id_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vba_projects: Vec<VbaProjectAuditSummary>,
    pub findings: Vec<DbAuditFinding>,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

const SUSPICIOUS_VBA_TOKENS: &[&str] = &[
    "shell(",
    "shell ",
    "wscript",
    "createobject",
    "powershell",
    "cmd.exe",
    "urldownloadtofile",
    "autoopen",
    "autoexec",
    "document_open",
    "acadstartup",
    "environ(",
    "kill ",
];

fn scan_vba_suspicious_apis(source: &str) -> Vec<String> {
    let lower = source.to_ascii_lowercase();
    let mut hits = Vec::new();
    for &tok in SUSPICIOUS_VBA_TOKENS {
        if lower.contains(tok) {
            hits.push(tok.trim().to_string());
        }
    }
    hits.sort();
    hits.dedup();
    hits
}

fn collect_vba_modules(
    storage: &acadrust::compound_file::CompoundStorage,
    names_out: &mut Vec<String>,
    modules_out: &mut Vec<VbaModuleAudit>,
) {
    collect_vba_modules_rec(storage, names_out, modules_out, 0);
}

fn collect_vba_modules_rec(
    storage: &acadrust::compound_file::CompoundStorage,
    names_out: &mut Vec<String>,
    modules_out: &mut Vec<VbaModuleAudit>,
    depth: usize,
) {
    const MAX_VBA_STORAGE_DEPTH: usize = 32;
    if depth >= MAX_VBA_STORAGE_DEPTH {
        return;
    }
    for entry in &storage.entries {
        match entry {
            acadrust::compound_file::CompoundEntry::Storage(sub) => {
                collect_vba_modules_rec(sub, names_out, modules_out, depth + 1);
            }
            acadrust::compound_file::CompoundEntry::Stream(stream) => match &stream.content {
                acadrust::compound_file::CompoundStreamContent::VbaDirectory(dir) => {
                    for desc in dir.module_descriptors() {
                        if !desc.name.is_empty() && !names_out.contains(&desc.name) {
                            names_out.push(desc.name);
                        }
                    }
                }
                acadrust::compound_file::CompoundStreamContent::VbaModule(module) => {
                    let mod_name = stream.name.clone();
                    if !mod_name.is_empty() && !names_out.contains(&mod_name) {
                        names_out.push(mod_name.clone());
                    }
                    let line_count = module.source.lines().count();
                    let suspicious_apis = scan_vba_suspicious_apis(&module.source);
                    let source_preview: String = module.source.chars().take(400).collect();
                    modules_out.push(VbaModuleAudit {
                        name: mod_name,
                        line_count,
                        suspicious_apis,
                        source_preview,
                    });
                }
                _ => {}
            },
        }
    }
}

/// Run `acadrust::audit` (`CadDocument::audit`), `CadDocument::unused_app_ids`, and
/// `acadrust::vba` macro source security inspection across the document.
pub fn run_db_integrity_audit(doc: &CadDocument) -> DbIntegrityAuditReport {
    let report: AuditReport = doc.audit();
    let mut findings: Vec<DbAuditFinding> = report.issues.iter().map(convert_audit_issue).collect();

    // Inspect embedded VBA macro projects (full decompressed VBA source security audit)
    let mut vba_projects: Vec<VbaProjectAuditSummary> = Vec::new();
    let mut vba_suspicious_errors = 0usize;
    let mut obj_handles: Vec<Handle> = doc.objects.keys().copied().collect();
    obj_handles.sort_by_key(|h| h.value());
    for h in obj_handles {
        if let Some(ObjectType::ClassObject(co)) = doc.objects.get(&h) {
            if let acadrust::objects::ClassObjectData::VbaProject(vba) = &co.data {
                let payload_bytes = vba.storage.encoded_len();
                let mut module_names = Vec::new();
                let mut modules = Vec::new();
                if let Some(ref cf) = vba.storage.compound_file {
                    collect_vba_modules(&cf.root, &mut module_names, &mut modules);
                }
                let h_hex = format!("{:X}", h.value());
                for m in &modules {
                    if !m.suspicious_apis.is_empty() {
                        vba_suspicious_errors += 1;
                        findings.push(DbAuditFinding {
                            code: "SuspiciousVbaMacroApi".to_string(),
                            severity: "error".to_string(),
                            location: format!("object:{h_hex}:{}", m.name),
                            handle: Some(h_hex.clone()),
                            message: format!(
                                "VBA module '{}' calls high-risk APIs: {:?}",
                                m.name, m.suspicious_apis
                            ),
                            repairable: false,
                        });
                    }
                }
                findings.push(DbAuditFinding {
                    code: "EmbeddedVbaMacroProject".to_string(),
                    severity: "warning".to_string(),
                    location: format!("object:{h_hex}"),
                    handle: Some(h_hex.clone()),
                    message: format!(
                        "Drawing embeds a VBA macro project ({payload_bytes} bytes, modules={module_names:?})"
                    ),
                    repairable: false,
                });
                vba_projects.push(VbaProjectAuditSummary {
                    handle: h_hex,
                    payload_bytes,
                    module_names,
                    modules,
                });
            }
        }
    }

    let unused_app_id_count = doc.unused_app_ids().len();

    findings.sort_by(|a, b| {
        (&a.severity, &a.code, &a.location, &a.handle, &a.message)
            .cmp(&(&b.severity, &b.code, &b.location, &b.handle, &b.message))
    });
    let warning_count = report.warning_count() + vba_projects.len();
    let error_count = report.error_count() + vba_suspicious_errors;
    DbIntegrityAuditReport {
        is_clean: report.is_clean() && vba_projects.is_empty(),
        scanned_records: report.scanned_records,
        scanned_entities: report.scanned_entities,
        scanned_objects: report.scanned_objects,
        scanned_table_entries: report.scanned_table_entries,
        error_count,
        warning_count,
        unused_app_id_count,
        vba_projects,
        findings,
    }
}

// ============================================================================
// 5. Upstream Document Metadata (Preview, FileDeps, Groups, Associative Constraints, CSG History)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileDependencySummary {
    pub feature: String,
    pub file_name: String,
    pub found_path: String,
    pub affects_graphics: bool,
    pub reference_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssocVariableSummary {
    pub name: String,
    pub expression: String,
    pub cached_value: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DocumentUpstreamMetadata {
    pub has_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_format: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub preview_bytes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_dependencies: Vec<FileDependencySummary>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub named_groups_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub named_groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associative_variables: Vec<AssocVariableSummary>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub associative_constraint_groups_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub solid_history_count: usize,
}

impl DocumentUpstreamMetadata {
    pub fn is_empty(&self) -> bool {
        !self.has_preview
            && self.file_dependencies.is_empty()
            && self.named_groups_count == 0
            && self.associative_variables.is_empty()
            && self.associative_constraint_groups_count == 0
            && self.solid_history_count == 0
    }
}

/// Extract native upstream document metadata: DWG preview thumbnail presence, `FileDepList`,
/// named entity `Group`s, MCAD `AssocVariable` / `Assoc2dConstraintGroup` parametric objects,
/// and 3D `Solid3D` CSG history trees.
pub fn extract_document_upstream_metadata(doc: &CadDocument) -> DocumentUpstreamMetadata {
    let (has_preview, preview_format, preview_bytes) = match &doc.preview {
        Some(p) if !p.data.is_empty() => {
            let fmt = match p.format {
                acadrust::PreviewFormat::Bmp => "bmp",
                acadrust::PreviewFormat::Wmf => "wmf",
                acadrust::PreviewFormat::Png => "png",
            };
            (true, Some(fmt.to_string()), p.data.len())
        }
        _ => (false, None, 0),
    };

    let mut file_dependencies: Vec<FileDependencySummary> = doc
        .file_dependencies
        .iter()
        .map(|fd| FileDependencySummary {
            feature: fd.feature.clone(),
            file_name: fd.file_name.clone(),
            found_path: fd.found_path.clone(),
            affects_graphics: fd.affects_graphics,
            reference_count: fd.reference_count,
        })
        .collect();
    file_dependencies.sort_by(|a, b| {
        a.feature
            .cmp(&b.feature)
            .then_with(|| a.file_name.cmp(&b.file_name))
            .then_with(|| a.found_path.cmp(&b.found_path))
    });
    file_dependencies.truncate(64);

    let mut group_names: Vec<String> = doc
        .groups()
        .map(|g| {
            if !g.name.is_empty() {
                g.name.clone()
            } else {
                g.description.clone()
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    let named_groups_count = doc.groups().count();
    group_names.sort();
    group_names.dedup();
    group_names.truncate(32);

    let mut associative_variables: Vec<AssocVariableSummary> = Vec::new();
    let mut associative_constraint_groups_count = 0usize;
    for obj in doc.objects.values() {
        if let ObjectType::Associative(assoc) = obj {
            match &assoc.data {
                acadrust::objects::AssociativeData::Variable(v) => {
                    associative_variables.push(AssocVariableSummary {
                        name: v.name.clone(),
                        expression: v.expression.clone(),
                        cached_value: v.cached_value.clone(),
                    });
                }
                acadrust::objects::AssociativeData::ConstraintGroup(_) => {
                    associative_constraint_groups_count += 1;
                }
                _ => {}
            }
        }
    }
    associative_variables.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.expression.cmp(&b.expression))
            .then_with(|| a.cached_value.cmp(&b.cached_value))
    });
    associative_variables.truncate(64);

    let mut solid_history_count = 0usize;
    for ent in doc.entities() {
        if let EntityType::Solid3D(s) = ent {
            if !s.common.handle.is_null() && doc.solid_history_tree(s.common.handle).is_some() {
                solid_history_count += 1;
            }
        }
    }

    DocumentUpstreamMetadata {
        has_preview,
        preview_format,
        preview_bytes,
        file_dependencies,
        named_groups_count,
        named_groups: group_names,
        associative_variables,
        associative_constraint_groups_count,
        solid_history_count,
    }
}

fn convert_audit_issue(issue: &AuditIssue) -> DbAuditFinding {
    let severity = match issue.severity {
        AuditSeverity::Info => "info",
        AuditSeverity::Warning => "warning",
        AuditSeverity::Error => "error",
        AuditSeverity::Critical => "critical",
    };
    let location = match &issue.location {
        AuditLocation::Document => "document".to_string(),
        AuditLocation::TableEntry {
            table,
            name,
            handle,
        } => format!("table:{table}:{name}:{:X}", handle.value()),
        AuditLocation::Entity { handle } => format!("entity:{:X}", handle.value()),
        AuditLocation::Object { handle } => format!("object:{:X}", handle.value()),
        AuditLocation::Reference { owner, target } => {
            format!("ref:{:X}->{:X}", owner.value(), target.value())
        }
    };
    DbAuditFinding {
        code: format!("{:?}", issue.code),
        severity: severity.to_string(),
        location,
        handle: issue.handle.map(|h| format!("{:X}", h.value())),
        message: issue.message.clone(),
        repairable: issue.repairable,
    }
}

// ── Underlays (PDF / DGN / DWF) + GeoData + Map 3D ObjectData ─────────────

/// Underlay reference (`PDFUNDERLAY` / `DGNUNDERLAY` / `DWFUNDERLAY`) paired with its
/// `UnderlayDefinition` object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnderlaySummary {
    pub entity_handle: String,
    pub definition_handle: String,
    pub underlay_type: String,
    pub file_path: String,
    pub page_or_item_name: String,
    pub definition_name: String,
    pub insertion_point: [f64; 3],
    pub scale: [f64; 3],
    pub rotation: f64,
    pub clip_boundary: Vec<[f64; 2]>,
    pub clip_inverted: bool,
    pub is_on: bool,
    pub is_clipped: bool,
    pub monochrome: bool,
    pub contrast: u8,
    pub fade: u8,
    pub unloaded: bool,
}

/// Structured CRS / georeferencing metadata from `ObjectType::GeoData`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeoDataSummary {
    pub handle: String,
    pub version: i32,
    pub coordinate_type: i16,
    pub coordinate_type_name: String,
    pub design_point: [f64; 3],
    pub reference_point: [f64; 3],
    pub north_direction: [f64; 2],
    pub north_angle_deg: f64,
    pub horizontal_unit_scale: f64,
    pub vertical_unit_scale: f64,
    pub coordinate_system_definition: String,
    pub epsg_code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crs_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crs_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datum_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crs_units: Option<String>,
}

/// Field schema inside a Map 3D `ObjectDataTable`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectDataFieldSummary {
    pub name: String,
    pub data_type: String,
    pub description: String,
}

/// Map 3D `ObjectDataTable` schema summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectDataTableSummary {
    pub handle: String,
    pub name: String,
    pub description: String,
    pub fields: Vec<ObjectDataFieldSummary>,
}

/// One entity's attached Map 3D `ObjectData` record resolved against its table schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityObjectDataSummary {
    pub entity_handle: String,
    pub record_handle: String,
    pub table_handle: String,
    pub table_name: String,
    pub values: BTreeMap<String, serde_json::Value>,
}

/// Combined report of external underlays, `GeoData` georeferencing, and Map 3D `ObjectData`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnderlaysAndGisReport {
    pub underlays: Vec<UnderlaySummary>,
    pub geodata: Vec<GeoDataSummary>,
    pub object_data_tables: Vec<ObjectDataTableSummary>,
    pub object_data_records: Vec<EntityObjectDataSummary>,
}

/// Extract all `EntityType::Underlay` paired with `ObjectType::UnderlayDefinition`,
/// all `ObjectType::GeoData` objects, and all Map 3D `ObjectData` tables and entity records.
pub fn extract_underlays_and_gis(doc: &CadDocument) -> UnderlaysAndGisReport {
    // 1. Index UnderlayDefinition objects by handle
    let defs: HashMap<Handle, &UnderlayDefinition> = doc
        .objects
        .iter()
        .filter_map(|(h, obj)| match obj {
            ObjectType::UnderlayDefinition(d) => Some((*h, d)),
            _ => None,
        })
        .collect();

    let mut underlays = Vec::new();
    for entity in doc.entities() {
        let EntityType::Underlay(u) = entity else {
            continue;
        };
        let def = defs.get(&u.definition_handle).copied();
        let underlay_type = match u.underlay_type {
            UnderlayType::Pdf => "PDFUNDERLAY",
            UnderlayType::Dwf => "DWFUNDERLAY",
            UnderlayType::Dgn => "DGNUNDERLAY",
        };
        let is_on = u.flags.contains(UnderlayDisplayFlags::ON);
        let is_clipped = u.flags.contains(UnderlayDisplayFlags::CLIPPING)
            && !u.clip_boundary_vertices.is_empty();
        let monochrome = u.flags.contains(UnderlayDisplayFlags::MONOCHROME);

        underlays.push(UnderlaySummary {
            entity_handle: format!("{:X}", u.common.handle.value()),
            definition_handle: format!("{:X}", u.definition_handle.value()),
            underlay_type: underlay_type.to_string(),
            file_path: def.map(|d| d.file_path.clone()).unwrap_or_default(),
            page_or_item_name: def.map(|d| d.page_name.clone()).unwrap_or_default(),
            definition_name: def.map(|d| d.name.clone()).unwrap_or_default(),
            insertion_point: [
                u.insertion_point.x,
                u.insertion_point.y,
                u.insertion_point.z,
            ],
            scale: [u.x_scale, u.y_scale, u.z_scale],
            rotation: u.rotation,
            clip_boundary: u
                .clip_boundary_vertices
                .iter()
                .map(|p| [p.x, p.y])
                .collect(),
            clip_inverted: u.clip_inverted,
            is_on,
            is_clipped,
            monochrome,
            contrast: u.contrast,
            fade: u.fade,
            unloaded: def.is_some_and(|d| d.unloaded),
        });
    }

    // 2. Extract GeoData objects
    let mut geodata = Vec::new();
    let mut geo_entries: Vec<(Handle, &GeoData)> = doc
        .objects
        .iter()
        .filter_map(|(h, obj)| match obj {
            ObjectType::GeoData(g) => Some((*h, g.as_ref())),
            _ => None,
        })
        .collect();
    geo_entries.sort_by_key(|(h, _)| h.value());
    for (h, g) in geo_entries {
        let coord_type_name = match g.coordinate_type {
            1 => "local_grid",
            2 => "projected_grid",
            3 => "geographic",
            _ => "unknown",
        };
        let north_angle_deg = if g.north_direction.x.abs() > 1e-12
            || g.north_direction.y.abs() > 1e-12
        {
            g.north_direction
                .x
                .atan2(g.north_direction.y)
                .to_degrees()
                .rem_euclid(360.0)
        } else {
            g.civil_north_angle_degrees
        };
        let cs_def = if !g.coordinate_system_definition.trim().is_empty() {
            g.coordinate_system_definition.clone()
        } else {
            g.coordinate_system_wkt.clone()
        };
        let epsg_code = extract_epsg_code(&cs_def);
        let parsed_crs = parse_crs_metadata(&cs_def);
        geodata.push(GeoDataSummary {
            handle: format!("{:X}", h.value()),
            version: g.version,
            coordinate_type: g.coordinate_type,
            coordinate_type_name: coord_type_name.to_string(),
            design_point: [g.design_point.x, g.design_point.y, g.design_point.z],
            reference_point: [
                g.reference_point.x,
                g.reference_point.y,
                g.reference_point.z,
            ],
            north_direction: [g.north_direction.x, g.north_direction.y],
            north_angle_deg,
            horizontal_unit_scale: g.horizontal_unit_scale,
            vertical_unit_scale: g.vertical_unit_scale,
            coordinate_system_definition: cs_def,
            epsg_code,
            crs_id: parsed_crs.crs_id,
            crs_name: parsed_crs.crs_name,
            datum_id: parsed_crs.datum_id,
            projection: parsed_crs.projection,
            crs_units: parsed_crs.crs_units,
        });
    }

    // 3. Extract Map 3D ObjectData tables and per-entity records
    let tables = doc.object_data_tables();
    let table_map: HashMap<Handle, &acadrust::objects::ObjectDataTable> =
        tables.iter().map(|(h, t)| (*h, t)).collect();

    let mut object_data_tables: Vec<ObjectDataTableSummary> = tables
        .iter()
        .map(|(h, t)| ObjectDataTableSummary {
            handle: format!("{:X}", h.value()),
            name: t.name.clone(),
            description: t.description.clone(),
            fields: t
                .fields
                .iter()
                .map(|f| ObjectDataFieldSummary {
                    name: f.name.clone(),
                    data_type: match &f.data_type {
                        ObjectDataType::Real => "real".to_string(),
                        ObjectDataType::Integer => "integer".to_string(),
                        ObjectDataType::Character => "character".to_string(),
                        ObjectDataType::Other(other) => other.clone(),
                    },
                    description: f.description.clone(),
                })
                .collect(),
        })
        .collect();
    object_data_tables.sort_by(|a, b| (&a.name, &a.handle).cmp(&(&b.name, &b.handle)));

    let mut object_data_records = Vec::new();
    for entity in doc.entities() {
        let eh = entity.common().handle;
        let attachments = doc.object_data(eh);
        for att in attachments {
            let Some(tbl) = table_map.get(&att.table) else {
                continue;
            };
            let mut values = BTreeMap::new();
            for (field, val) in tbl.fields.iter().zip(&att.values) {
                let json_val = match val {
                    ObjectDataValue::Real(v) => serde_json::json!(v),
                    ObjectDataValue::Integer(v) => serde_json::json!(v),
                    ObjectDataValue::Character(s) => serde_json::json!(s),
                };
                values.insert(field.name.clone(), json_val);
            }
            object_data_records.push(EntityObjectDataSummary {
                entity_handle: format!("{:X}", eh.value()),
                record_handle: format!("{:X}", att.record.value()),
                table_handle: format!("{:X}", att.table.value()),
                table_name: tbl.name.clone(),
                values,
            });
        }
    }

    UnderlaysAndGisReport {
        underlays,
        geodata,
        object_data_tables,
        object_data_records,
    }
}

fn extract_epsg_code(definition: &str) -> Option<u32> {
    if definition.trim().is_empty() {
        return None;
    }
    let lexers: [fn(&str) -> Option<&str>; 3] = [
        crs_lex::epsg_key_value,
        crs_lex::epsg_xml,
        crs_lex::epsg_wkt_authority,
    ];
    lexers
        .into_iter()
        .find_map(|lex| lex(definition).and_then(|code| code.parse::<u32>().ok()))
}

#[derive(Default)]
struct ParsedCrsMeta {
    crs_id: Option<String>,
    crs_name: Option<String>,
    datum_id: Option<String>,
    projection: Option<String>,
    crs_units: Option<String>,
}

fn parse_crs_metadata(def: &str) -> ParsedCrsMeta {
    if def.trim().is_empty() {
        return ParsedCrsMeta::default();
    }
    let clean = |raw: Option<&str>| -> Option<String> {
        raw.map(|m| m.trim().to_string()).filter(|s| !s.is_empty())
    };
    let crs_id = clean(crs_lex::coordinate_system_id(def));
    let crs_name = clean(crs_lex::tag_text(def, &["Name"], &["Name"]))
        .or_else(|| clean(crs_lex::wkt_cs_name(def)));
    let datum_id = clean(crs_lex::tag_text(def, &["DatumId"], &["DatumId"]));
    let projection = clean(crs_lex::tag_text(
        def,
        &["Projection", "OperationMethodId"],
        &["Projection", "OperationMethodId"],
    ));
    let crs_units = clean(crs_lex::tag_text(def, &["Unit", "LinearUnit"], &["Unit", "LinearUnit"]));

    ParsedCrsMeta {
        crs_id,
        crs_name,
        datum_id,
        projection,
        crs_units,
    }
}

#[cfg(test)]
mod phase_c_tests {
    use super::*;
    use acadrust::objects::{
        Assoc2dConstraintGroup, AssocVariable, AssociativeData, AssociativeObject,
    };
    use acadrust::{FileDependency, Preview, PreviewFormat};

    #[test]
    fn test_vba_suspicious_api_scanner_and_upstream_metadata_extraction() {
        let hits = scan_vba_suspicious_apis("Sub AutoOpen()\n  Shell \"cmd.exe /c whoami\"\n  CreateObject(\"WScript.Shell\")\nEnd Sub");
        assert!(hits.contains(&"autoopen".to_string()));
        assert!(hits.contains(&"shell".to_string()));
        assert!(hits.contains(&"cmd.exe".to_string()));
        assert!(hits.contains(&"createobject".to_string()));
        assert!(hits.contains(&"wscript".to_string()));

        let mut doc = CadDocument::new();
        doc.preview = Some(Preview {
            format: PreviewFormat::Png,
            data: vec![0x89, b'P', b'N', b'G'],
        });
        doc.file_dependencies.push(FileDependency {
            feature: "Acad:XRef".to_string(),
            file_name: "grid.dwg".to_string(),
            found_path: "grid.dwg".to_string(),
            fingerprint_guid: None,
            version_guid: None,
            timestamp: 0,
            file_size: 1024,
            affects_graphics: true,
            reference_count: 1,
        });
        let mut var = AssocVariable::default();
        var.name = "bolt_dia".to_string();
        var.expression = "d1 * 2".to_string();
        var.cached_value = "12".to_string();
        let h_var = Handle::new(0x5001);
        let mut obj_var = AssociativeObject::new("ASSOCVARIABLE", "AcDbAssocVariable");
        obj_var.handle = h_var;
        obj_var.data = AssociativeData::Variable(Box::new(var));
        doc.objects.insert(h_var, ObjectType::Associative(obj_var));
        let h_cg = Handle::new(0x5002);
        let mut obj_cg =
            AssociativeObject::new("ASSOC2DCONSTRAINTGROUP", "AcDbAssoc2dConstraintGroup");
        obj_cg.handle = h_cg;
        obj_cg.data = AssociativeData::ConstraintGroup(Box::new(Assoc2dConstraintGroup::default()));
        doc.objects.insert(h_cg, ObjectType::Associative(obj_cg));

        let meta = extract_document_upstream_metadata(&doc);
        assert!(!meta.is_empty());
        assert!(meta.has_preview);
        assert_eq!(meta.preview_format.as_deref(), Some("png"));
        assert_eq!(meta.file_dependencies.len(), 1);
        assert_eq!(meta.file_dependencies[0].file_name, "grid.dwg");
        assert_eq!(meta.associative_variables.len(), 1);
        assert_eq!(meta.associative_variables[0].name, "bolt_dia");
        assert_eq!(meta.associative_constraint_groups_count, 1);
    }
}
