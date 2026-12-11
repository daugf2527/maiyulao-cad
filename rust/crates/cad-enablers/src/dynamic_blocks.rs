//! Dynamic block parameter, visibility, lookup/properties-table evaluation,
//! BOM variant grouping, and pre-R2018 `ACAD_MLATT` multiline attribute merging.
//!
//! Built directly on top of `acadrust`'s `dynamic_block` object model
//! (`BlockEvaluationGraph`, `BlockVisibilityParameter`, `BlockLinearParameter`,
//! `BlockFlipParameter`, `BlockRotationParameter`, `BlockXYParameter`,
//! `BlockAlignmentParameter`, `BlockLookupParameter`, `BlockLookupAction`,
//! `BlockPropertiesTable`) and `CadDocument::dynamic_block_properties`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use acadrust::entities::{AttributeEntity, EntityType, Insert};
use acadrust::objects::{
    BlockAlignmentParameter, BlockEvalValue, BlockEvaluationGraph, BlockFlipParameter,
    BlockLinearParameter, BlockLookupAction, BlockLookupParameter, BlockPropertiesTable,
    BlockPropertiesTableField, BlockPropertiesTableValue, BlockRotationParameter,
    BlockTwoPointParameter, BlockVisibilityParameter, BlockXYParameter, DynamicBlockData,
    DynamicBlockObject, ObjectType, XRecord, XRecordValue,
};
use acadrust::types::{Handle, Vector3};
use acadrust::xdata::XDataValue;
use acadrust::CadDocument;
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Typed value for an extracted dynamic block parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum DynamicParamValue {
    Real(f64),
    Bool(bool),
    Integer(i64),
    Text(String),
    Point([f64; 2]),
    Handle(String),
    None,
}

impl DynamicParamValue {
    fn from_eval_value(value: &BlockEvalValue) -> Self {
        match value {
            BlockEvalValue::None => Self::None,
            BlockEvalValue::Real(v) => Self::Real(*v),
            BlockEvalValue::Point(p) => Self::Point(*p),
            BlockEvalValue::Text(s) => Self::Text(s.clone()),
            BlockEvalValue::Long(v) => Self::Integer(i64::from(*v)),
            BlockEvalValue::Short(v) => Self::Integer(i64::from(*v)),
            BlockEvalValue::Handle(h) => Self::Handle(format!("{:X}", h.value())),
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Real(v) => Some(*v),
            Self::Integer(v) => Some(*v as f64),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Self::Text(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    fn as_text(&self) -> Option<String> {
        match self {
            Self::Text(s) => Some(s.clone()),
            Self::Real(v) => Some(format_canonical_float(*v)),
            Self::Integer(v) => Some(v.to_string()),
            Self::Bool(b) => Some(if *b { "1".to_string() } else { "0".to_string() }),
            Self::Handle(h) => Some(h.clone()),
            Self::Point([x, y]) => Some(format!(
                "{},{}",
                format_canonical_float(*x),
                format_canonical_float(*y)
            )),
            Self::None => None,
        }
    }

    fn canonical_key(&self) -> String {
        match self {
            Self::Real(v) => format_canonical_float(*v),
            Self::Bool(b) => b.to_string(),
            Self::Integer(v) => v.to_string(),
            Self::Text(s) => s.clone(),
            Self::Point([x, y]) => format!(
                "[{},{}]",
                format_canonical_float(*x),
                format_canonical_float(*y)
            ),
            Self::Handle(h) => h.clone(),
            Self::None => "none".to_string(),
        }
    }
}

/// Resolution record for a `BlockLookupParameter` or `BlockPropertiesTable` match.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicLookupMatch {
    pub parameter_name: String,
    pub resolved_value: String,
    pub matched_row_index: usize,
    pub matched_from_table: bool,
    pub source: String,
}

/// Full dynamic block metadata extracted for a single `INSERT` entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicBlockInstanceInfo {
    pub insert_handle: String,
    pub raw_block_name: String,
    pub canonical_block_name: String,
    pub definition_handle: Option<String>,
    pub is_dynamic: bool,
    pub has_purge_preventer: bool,
    pub visibility_state: Option<String>,
    pub available_visibility_states: Vec<String>,
    pub parameters: BTreeMap<String, DynamicParamValue>,
    pub lookup_matches: Vec<DynamicLookupMatch>,
    pub attributes: BTreeMap<String, String>,
}

/// BOM variant aggregated by `(canonical_block_name, visibility_state, key_dimensional_params)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicBomVariant {
    pub canonical_block_name: String,
    pub visibility_state: Option<String>,
    pub key_dimensional_params: BTreeMap<String, DynamicParamValue>,
    pub variant_signature: String,
    pub count: usize,
    pub insert_handles: Vec<String>,
}

/// Extract full dynamic block metadata, parameters, visibility state, evaluated
/// lookup/properties-table rows, and merged attributes for an `INSERT`.
pub fn extract_dynamic_block_instance(
    doc: &CadDocument,
    insert: &Insert,
) -> DynamicBlockInstanceInfo {
    let insert_handle_hex = format!("{:X}", insert.common.handle.value());
    let def_handle = resolve_canonical_definition_handle(doc, insert);
    let canonical_block_name = def_handle
        .and_then(|h| doc.block_records.iter().find(|r| r.handle == h))
        .map(|r| r.name.clone())
        .unwrap_or_else(|| insert.block_name.clone());

    let has_purge_preventer = detect_purge_preventer(doc, insert, def_handle);
    let graph = def_handle.and_then(|h| find_evaluation_graph(doc, h));
    let is_dynamic = graph.is_some()
        || def_handle.is_some_and(|h| doc.is_dynamic_block(h))
        || canonical_block_name != insert.block_name
        || has_purge_preventer;

    let mut parameters: BTreeMap<String, DynamicParamValue> = BTreeMap::new();
    let mut node_values: HashMap<i32, DynamicParamValue> = HashMap::new();
    let mut handle_values: HashMap<Handle, DynamicParamValue> = HashMap::new();
    let mut visibility_state: Option<String> = None;
    let mut available_visibility_states: Vec<String> = Vec::new();
    let mut lookup_matches: Vec<DynamicLookupMatch> = Vec::new();
    let mut flip_labels: HashMap<i32, (String, String)> = HashMap::new();
    let mut flip_handles: HashMap<Handle, bool> = HashMap::new();

    // 0. Query authoritative `acadrust::CadDocument::dynamic_block_properties` FIRST
    //    (handles uniform scaling, FlipAction-reflected rotations, constraints, user params).
    //    Manual graph evaluation below only fills parameters not already resolved upstream.
    let upstream_props_by_handle: HashMap<Handle, _> = def_handle
        .and_then(|def_h| doc.dynamic_block_properties(def_h, Some(insert.common.handle)).ok())
        .map(|props| {
            props
                .into_iter()
                .map(|p| (p.parameter_handle, p))
                .collect()
        })
        .unwrap_or_default();

    // 1. Collect parameter metadata from BlockEvaluationGraph nodes so we know
    //    node_id -> handle mappings, flip state labels, lookup/property tables, and fallback values.
    let mut lookup_params: Vec<(Handle, &BlockLookupParameter)> = Vec::new();
    let mut lookup_actions: HashMap<i32, &BlockLookupAction> = HashMap::new();
    let mut prop_tables: Vec<(Handle, &BlockPropertiesTable)> = Vec::new();
    let mut param_handle_to_node: HashMap<Handle, i32> = HashMap::new();
    let mut param_name_to_node: HashMap<String, i32> = HashMap::new();

    if let Some(graph) = graph {
        for node in &graph.nodes {
            let Some(obj) = doc.objects.get(&node.expression) else {
                continue;
            };
            let has_upstream = upstream_props_by_handle.contains_key(&node.expression);
            match obj {
                ObjectType::BlockVisibilityParameter(v) => {
                    record_visibility_meta(
                        doc,
                        insert.common.handle,
                        v,
                        &mut visibility_state,
                        &mut available_visibility_states,
                        &mut parameters,
                        &mut node_values,
                        &mut handle_values,
                    );
                    param_handle_to_node.insert(node.expression, v.eval_node_id);
                    param_name_to_node.insert(v.name.clone(), v.eval_node_id);
                }
                ObjectType::DynamicBlock(DynamicBlockObject { data, .. }) => match data {
                    DynamicBlockData::VisibilityParameter(v) => {
                        record_visibility_meta(
                            doc,
                            insert.common.handle,
                            v,
                            &mut visibility_state,
                            &mut available_visibility_states,
                            &mut parameters,
                            &mut node_values,
                            &mut handle_values,
                        );
                        param_handle_to_node.insert(node.expression, v.eval_node_id);
                        param_name_to_node.insert(v.name.clone(), v.eval_node_id);
                    }
                    DynamicBlockData::LinearParameter(p) => {
                        let nid = p.parameter.parameter.element.eval.node_id;
                        if has_upstream {
                            param_handle_to_node.insert(node.expression, nid);
                            param_name_to_node.insert(p.distance_name.clone(), nid);
                        } else {
                            let val = evaluate_linear_parameter(doc, insert, p);
                            record_param(
                                &p.distance_name,
                                node.expression,
                                nid,
                                DynamicParamValue::Real(val),
                                &mut parameters,
                                &mut node_values,
                                &mut handle_values,
                                &mut param_handle_to_node,
                                &mut param_name_to_node,
                            );
                        }
                    }
                    DynamicBlockData::FlipParameter(p) => {
                        let nid = p.parameter.parameter.element.eval.node_id;
                        flip_labels.insert(
                            nid,
                            (p.base_state_label.clone(), p.flipped_state_label.clone()),
                        );
                        flip_handles.insert(node.expression, true);
                        if has_upstream {
                            param_handle_to_node.insert(node.expression, nid);
                            param_name_to_node.insert(p.flip_label.clone(), nid);
                        } else {
                            let flipped = evaluate_flip_parameter(doc, insert, p);
                            record_param(
                                &p.flip_label,
                                node.expression,
                                nid,
                                DynamicParamValue::Bool(flipped),
                                &mut parameters,
                                &mut node_values,
                                &mut handle_values,
                                &mut param_handle_to_node,
                                &mut param_name_to_node,
                            );
                        }
                    }
                    DynamicBlockData::RotationParameter(p) => {
                        let nid = p.parameter.parameter.element.eval.node_id;
                        if has_upstream {
                            param_handle_to_node.insert(node.expression, nid);
                            param_name_to_node.insert(p.angle_name.clone(), nid);
                        } else {
                            let angle = evaluate_rotation_parameter(doc, insert, p);
                            record_param(
                                &p.angle_name,
                                node.expression,
                                nid,
                                DynamicParamValue::Real(angle),
                                &mut parameters,
                                &mut node_values,
                                &mut handle_values,
                                &mut param_handle_to_node,
                                &mut param_name_to_node,
                            );
                        }
                    }
                    DynamicBlockData::XYParameter(p) => {
                        let (xv, yv) = evaluate_xy_parameter(doc, insert, p);
                        let nid = p.parameter.parameter.element.eval.node_id;
                        record_param(
                            &p.x_label,
                            node.expression,
                            nid,
                            DynamicParamValue::Real(xv),
                            &mut parameters,
                            &mut node_values,
                            &mut handle_values,
                            &mut param_handle_to_node,
                            &mut param_name_to_node,
                        );
                        parameters.insert(p.y_label.clone(), DynamicParamValue::Real(yv));
                    }
                    DynamicBlockData::AlignmentParameter(p) => {
                        let (angle, perp) = evaluate_alignment_parameter(doc, insert, p);
                        let nid = p.parameter.parameter.element.eval.node_id;
                        let name = if p.parameter.parameter.element.name.is_empty() {
                            "Alignment".to_string()
                        } else {
                            p.parameter.parameter.element.name.clone()
                        };
                        record_param(
                            &name,
                            node.expression,
                            nid,
                            DynamicParamValue::Real(angle),
                            &mut parameters,
                            &mut node_values,
                            &mut handle_values,
                            &mut param_handle_to_node,
                            &mut param_name_to_node,
                        );
                        parameters.insert(
                            format!("{name}_perpendicular"),
                            DynamicParamValue::Bool(perp),
                        );
                    }
                    DynamicBlockData::LookupParameter(p) => {
                        let nid = p.parameter.parameter.element.eval.node_id;
                        param_handle_to_node.insert(node.expression, nid);
                        param_name_to_node.insert(p.lookup_name.clone(), nid);
                        lookup_params.push((node.expression, p));
                    }
                    DynamicBlockData::LookupAction(a) => {
                        lookup_actions.insert(a.action.element.eval.node_id, a);
                    }
                    DynamicBlockData::PropertiesTable(t) => {
                        prop_tables.push((node.expression, t));
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    // 2. Apply authoritative values from `CadDocument::dynamic_block_properties`
    for prop in upstream_props_by_handle.into_values() {
        let is_flip = flip_handles.contains_key(&prop.parameter_handle);
        let typed = if is_flip {
            match prop.value {
                BlockEvalValue::Short(v) => DynamicParamValue::Bool(v != 0),
                BlockEvalValue::Long(v) => DynamicParamValue::Bool(v != 0),
                other => DynamicParamValue::from_eval_value(&other),
            }
        } else {
            DynamicParamValue::from_eval_value(&prop.value)
        };
        if let Some(&nid) = param_handle_to_node.get(&prop.parameter_handle) {
            node_values.insert(nid, typed.clone());
        }
        handle_values.insert(prop.parameter_handle, typed.clone());
        parameters.insert(prop.name.clone(), typed);
    }

    if def_handle.is_some() {
        // Also check `CadDocument::dynamic_visibility_for_insert` side-view when
        // visibility parameter was stored as a side view rather than in the graph.
        if visibility_state.is_none() {
            if let Some((_, vis_param)) = doc.dynamic_visibility_for_insert(insert.common.handle) {
                record_visibility_meta(
                    doc,
                    insert.common.handle,
                    vis_param,
                    &mut visibility_state,
                    &mut available_visibility_states,
                    &mut parameters,
                    &mut node_values,
                    &mut handle_values,
                );
            }
        }
    }

    // 3. Evaluate `BlockLookupParameter` + `BlockLookupAction` row matching
    //    (fixes acadrust #1134 where uncached instances fall back to "Custom").
    for (param_handle, lp) in &lookup_params {
        let nid = lp.parameter.parameter.element.eval.node_id;
        let cached = saved_parameter_xrecord(doc, insert.common.handle, nid).and_then(xrecord_text);
        if let Some(action) = lookup_actions.get(&lp.index) {
            if let Some(matched) = evaluate_lookup_action_for_param(
                lp,
                action,
                cached.as_deref(),
                &node_values,
                &parameters,
                &flip_labels,
            ) {
                let val = DynamicParamValue::Text(matched.resolved_value.clone());
                parameters.insert(lp.lookup_name.clone(), val.clone());
                node_values.insert(nid, val.clone());
                handle_values.insert(*param_handle, val);
                lookup_matches.push(matched);
            } else if let Some(cached_val) = cached {
                let val = DynamicParamValue::Text(cached_val);
                parameters.insert(lp.lookup_name.clone(), val.clone());
                node_values.insert(nid, val.clone());
                handle_values.insert(*param_handle, val);
            }
        } else if let Some(cached_val) = cached {
            parameters.insert(lp.lookup_name.clone(), DynamicParamValue::Text(cached_val));
        }
    }

    // 4. Evaluate `BlockPropertiesTable` rows against current parameter values.
    for (_table_handle, table) in &prop_tables {
        let table_matches =
            evaluate_properties_table(table, &handle_values, &node_values, &parameters);
        for m in table_matches {
            parameters.insert(
                m.parameter_name.clone(),
                DynamicParamValue::Text(m.resolved_value.clone()),
            );
            lookup_matches.push(m);
        }
    }

    let attributes = merge_legacy_multiline_attribs(&insert.attributes, doc);

    DynamicBlockInstanceInfo {
        insert_handle: insert_handle_hex,
        raw_block_name: insert.block_name.clone(),
        canonical_block_name,
        definition_handle: def_handle.map(|h| format!("{:X}", h.value())),
        is_dynamic,
        has_purge_preventer,
        visibility_state,
        available_visibility_states,
        parameters,
        lookup_matches,
        attributes,
    }
}

/// Extract dynamic block info for genuinely dynamic `INSERT` entities in the provided
/// entity iterator (supports both ModelSpace and PaperSpace layout entities; excludes
/// ordinary static blocks so `dynamic_blocks` never false-positives on static drawings).
pub fn extract_dynamic_blocks_from_entities<'a>(
    doc: &CadDocument,
    entities: impl IntoIterator<Item = &'a EntityType>,
) -> Vec<DynamicBlockInstanceInfo> {
    entities
        .into_iter()
        .filter_map(|e| cad_kernel::as_insert(e).map(|ins| extract_dynamic_block_instance(doc, ins)))
        .filter(|info| info.is_dynamic)
        .collect()
}

/// Extract dynamic block info for every `INSERT` entity in model space.
pub fn extract_all_dynamic_blocks(doc: &CadDocument) -> Vec<DynamicBlockInstanceInfo> {
    extract_dynamic_blocks_from_entities(doc, doc.model_space_entities())
}

/// Group `INSERT` entities from an arbitrary entity iterator (ModelSpace or PaperSpace layout)
/// into distinct BOM variants keyed by `(canonical_block_name, visibility_state, key_dimensional_params)`.
pub fn group_dynamic_bom_variants_from_entities<'a>(
    doc: &CadDocument,
    entities: impl IntoIterator<Item = &'a EntityType>,
) -> Vec<DynamicBomVariant> {
    let mut grouped: BTreeMap<String, DynamicBomVariant> = BTreeMap::new();

    for info in extract_dynamic_blocks_from_entities(doc, entities) {
        let mut key_params: BTreeMap<String, DynamicParamValue> = BTreeMap::new();
        for (k, v) in &info.parameters {
            // Skip visibility parameter itself (represented in visibility_state) and None.
            if matches!(v, DynamicParamValue::None) {
                continue;
            }
            if let Some(vis) = &info.visibility_state {
                if matches!(v, DynamicParamValue::Text(t) if t == vis)
                    && k.to_ascii_lowercase().contains("visibility")
                {
                    continue;
                }
            }
            let normalized = match v {
                DynamicParamValue::Real(r) => {
                    DynamicParamValue::Real((r * 10_000.0).round() / 10_000.0)
                }
                other => other.clone(),
            };
            key_params.insert(k.clone(), normalized);
        }

        let sig_parts: Vec<String> = key_params
            .iter()
            .map(|(k, v)| format!("{k}={}", v.canonical_key()))
            .collect();
        let variant_signature = format!(
            "{}|vis={}|params=[{}]",
            info.canonical_block_name,
            info.visibility_state.as_deref().unwrap_or(""),
            sig_parts.join(",")
        );

        let entry = grouped
            .entry(variant_signature.clone())
            .or_insert_with(|| DynamicBomVariant {
                canonical_block_name: info.canonical_block_name.clone(),
                visibility_state: info.visibility_state.clone(),
                key_dimensional_params: key_params,
                variant_signature,
                count: 0,
                insert_handles: Vec::new(),
            });
        entry.count += 1;
        entry.insert_handles.push(info.insert_handle);
    }

    grouped.into_values().collect()
}

/// Group model-space `INSERT`s into distinct BOM variants keyed by
/// `(canonical_block_name, visibility_state, key_dimensional_params)` so e.g.
/// a `900mm` door and `1500mm` door of the same dynamic block are counted separately.
pub fn group_dynamic_bom_variants(doc: &CadDocument) -> Vec<DynamicBomVariant> {
    group_dynamic_bom_variants_from_entities(doc, doc.model_space_entities())
}

/// Merge pre-R2018 multiline attributes (`ACAD_MLATT` in extension dictionary or
/// XData, or sequential `<TAG>`, `<TAG>_001`, `<TAG>_002` attributes) as well as
/// R2018+ `embedded_mtext` attributes into a clean `TAG -> value` map stitched with `\n`.
///
/// To avoid falsely merging independent suffixed attributes (such as `SENSOR_01`/`SENSOR_02`,
/// `PIN_01`/`PIN_02`, or `REV_2026`), `<BASE>_<SEQ>` is merged into `<BASE>` ONLY when:
/// (a) an exact unsuffixed `<BASE>` tag exists in `attribs`, OR
/// (b) an `ACAD_MLATT` extension-dictionary / XRecord / XData marker is present, OR
/// (c) `<BASE>` has a 3-digit zero-padded sequence starting at `_001` (`<BASE>_001` and `<BASE>_002`...).
pub fn merge_legacy_multiline_attribs(
    attribs: &[AttributeEntity],
    doc: &CadDocument,
) -> BTreeMap<String, String> {
    static SEQ_RE: OnceLock<Regex> = OnceLock::new();
    let seq_re = SEQ_RE.get_or_init(|| {
        Regex::new(r"^(?P<base>.+?)_(?P<seq>\d{2,4})$").expect("valid multiline sequence regex")
    });

    // Pass 1: record unsuffixed tags, ACAD_MLATT markers, and 3-digit `_001` chains.
    let mut unsuffixed_tags: HashSet<String> = HashSet::new();
    let mut canonical_tag: HashMap<String, String> = HashMap::new();
    let mut attrib_mlatt: Vec<bool> = Vec::with_capacity(attribs.len());
    let mut mlatt_bases: HashSet<String> = HashSet::new();
    let mut three_digit_seqs: HashMap<String, HashSet<u32>> = HashMap::new();

    for attrib in attribs {
        let tag_trimmed = attrib.tag.trim();
        let has_mlatt = attrib_has_acad_mlatt(attrib, doc);
        attrib_mlatt.push(has_mlatt);

        if let Some(caps) = seq_re.captures(tag_trimmed) {
            let base = caps
                .name("base")
                .map(|m| m.as_str())
                .unwrap_or(tag_trimmed);
            let seq_str = caps.name("seq").map(|m| m.as_str()).unwrap_or("");
            let base_upper = base.to_ascii_uppercase();
            if has_mlatt {
                mlatt_bases.insert(base_upper.clone());
            }
            if seq_str.len() == 3 {
                if let Ok(seq) = seq_str.parse::<u32>() {
                    if seq >= 1 {
                        three_digit_seqs.entry(base_upper).or_default().insert(seq);
                    }
                }
            }
        } else {
            let upper = tag_trimmed.to_ascii_uppercase();
            unsuffixed_tags.insert(upper.clone());
            canonical_tag
                .entry(upper.clone())
                .or_insert_with(|| tag_trimmed.to_string());
            if has_mlatt {
                mlatt_bases.insert(upper);
            }
        }
    }

    let three_digit_chain_bases: HashSet<String> = three_digit_seqs
        .into_iter()
        .filter_map(|(base_upper, seqs)| {
            if seqs.contains(&1) && seqs.contains(&2) {
                Some(base_upper)
            } else {
                None
            }
        })
        .collect();

    // Pass 2: collect tag -> ordered (sequence_number, text_lines)
    let mut buckets: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();

    for (idx, attrib) in attribs.iter().enumerate() {
        let raw_text = extract_single_attrib_text(attrib, doc);
        let tag_trimmed = attrib.tag.trim();

        if let Some(caps) = seq_re.captures(tag_trimmed) {
            let base = caps.name("base").map(|m| m.as_str()).unwrap_or(tag_trimmed);
            let seq_str = caps.name("seq").map(|m| m.as_str()).unwrap_or("");
            let seq: u32 = seq_str.parse::<u32>().unwrap_or(0);
            let base_upper = base.to_ascii_uppercase();

            let has_unsuffixed_base = unsuffixed_tags.contains(&base_upper);
            let has_mlatt_marker = attrib_mlatt[idx] || mlatt_bases.contains(&base_upper);
            let in_three_digit_chain =
                seq_str.len() == 3 && seq >= 1 && three_digit_chain_bases.contains(&base_upper);

            if seq >= 1 && (has_unsuffixed_base || has_mlatt_marker || in_three_digit_chain) {
                let key = canonical_tag
                    .entry(base_upper)
                    .or_insert_with(|| base.to_string())
                    .clone();
                buckets.entry(key).or_default().push((seq, raw_text));
                continue;
            }
        }

        let upper = tag_trimmed.to_ascii_uppercase();
        let key = canonical_tag
            .entry(upper)
            .or_insert_with(|| tag_trimmed.to_string())
            .clone();
        buckets.entry(key).or_default().push((0, raw_text));
    }

    let mut out = BTreeMap::new();
    for (tag, mut parts) in buckets {
        parts.sort_by_key(|(seq, _)| *seq);
        let merged = parts
            .into_iter()
            .map(|(_, text)| text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        out.insert(tag, merged);
    }
    out
}

fn attrib_has_acad_mlatt(attrib: &AttributeEntity, doc: &CadDocument) -> bool {
    if attrib.common.extended_data.get_record("ACAD_MLATT").is_some() {
        return true;
    }
    let Some(xdict_handle) = attrib
        .common
        .xdictionary_handle
        .or_else(|| doc.extension_dictionary_handle(attrib.common.handle))
    else {
        return false;
    };
    let Some(ObjectType::Dictionary(xdict)) = doc.objects.get(&xdict_handle) else {
        return false;
    };
    xdict
        .entries
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("ACAD_MLATT"))
}

fn extract_single_attrib_text(attrib: &AttributeEntity, doc: &CadDocument) -> String {
    // 1. Modern R2018+ embedded MTEXT payload carries all lines.
    if let Some(mtext) = &attrib.embedded_mtext {
        let normalized = normalize_mtext_newlines(&mtext.value);
        if !normalized.is_empty() {
            return normalized;
        }
    }

    // 2. Pre-R2018 `ACAD_MLATT` stored in attribute extension dictionary.
    if let Some(mlatt_lines) = extract_acad_mlatt_from_xdict(attrib, doc) {
        if !mlatt_lines.is_empty() {
            let base = normalize_mtext_newlines(&attrib.value);
            // If ACAD_MLATT already includes the first line, return it directly;
            // otherwise prepend the primary attribute value.
            if !base.is_empty() && mlatt_lines.first().is_some_and(|first| first == &base) {
                return mlatt_lines.join("\n");
            }
            let mut combined = Vec::new();
            if !base.is_empty() {
                combined.push(base);
            }
            combined.extend(mlatt_lines);
            return combined.join("\n");
        }
    }

    // 3. Pre-R2018 `ACAD_MLATT` stored in attribute XData.
    if let Some(record) = attrib.common.extended_data.get_record("ACAD_MLATT") {
        let xdata_lines: Vec<String> = record
            .values
            .iter()
            .filter_map(|v| match v {
                XDataValue::String(s) if !s.is_empty() => Some(normalize_mtext_newlines(s)),
                _ => None,
            })
            .collect();
        if !xdata_lines.is_empty() {
            let base = normalize_mtext_newlines(&attrib.value);
            if !base.is_empty() && xdata_lines.first().is_some_and(|first| first == &base) {
                return xdata_lines.join("\n");
            }
            let mut combined = Vec::new();
            if !base.is_empty() {
                combined.push(base);
            }
            combined.extend(xdata_lines);
            return combined.join("\n");
        }
    }

    normalize_mtext_newlines(&attrib.value)
}

fn extract_acad_mlatt_from_xdict(attrib: &AttributeEntity, doc: &CadDocument) -> Option<Vec<String>> {
    let xdict_handle = attrib
        .common
        .xdictionary_handle
        .or_else(|| doc.extension_dictionary_handle(attrib.common.handle))?;
    let ObjectType::Dictionary(xdict) = doc.objects.get(&xdict_handle)? else {
        return None;
    };
    let mlatt_handle = xdict
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_MLATT"))
        .map(|(_, h)| *h)?;

    let mut lines = Vec::new();
    collect_mlatt_strings(doc, mlatt_handle, &mut lines, 0);
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}

fn collect_mlatt_strings(doc: &CadDocument, handle: Handle, out: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    let Some(obj) = doc.objects.get(&handle) else {
        return;
    };
    match obj {
        ObjectType::XRecord(xr) => {
            for entry in &xr.entries {
                if matches!(entry.code, 1 | 3 | 300 | 301 | 302 | 303 | 304) {
                    if let XRecordValue::String(s) = &entry.value {
                        let norm = normalize_mtext_newlines(s);
                        if !norm.is_empty() {
                            out.push(norm);
                        }
                    }
                }
            }
        }
        ObjectType::DictionaryVariable(dv) => {
            let norm = normalize_mtext_newlines(&dv.value);
            if !norm.is_empty() {
                out.push(norm);
            }
        }
        ObjectType::Dictionary(dict) => {
            for (_, child_h) in &dict.entries {
                collect_mlatt_strings(doc, *child_h, out, depth + 1);
            }
        }
        ObjectType::Unknown {
            raw_dxf_codes: Some(codes),
            ..
        } => {
            for (code, val) in codes {
                if matches!(*code, 1 | 3 | 300 | 304) {
                    let norm = normalize_mtext_newlines(val);
                    if !norm.is_empty() {
                        out.push(norm);
                    }
                }
            }
        }
        _ => {}
    }
}

fn normalize_mtext_newlines(raw: &str) -> String {
    raw.replace("\\P", "\n")
        .replace("\\p", "\n")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn resolve_canonical_definition_handle(doc: &CadDocument, insert: &Insert) -> Option<Handle> {
    // 1. Native `CadDocument::dynamic_definition_for_insert` (walks AcDbBlockRepresentationData)
    if let Some(def_h) = doc.dynamic_definition_for_insert(insert.common.handle) {
        if let Some(resolved) = doc.dynamic_block_definition(def_h) {
            return Some(resolved);
        }
        if doc.is_dynamic_block(def_h) {
            return Some(def_h);
        }
        // Check if insert's own block record differs from def_h (anonymous *U -> parent)
        let raw_h = cad_kernel::resolve_insert_block(doc, insert).map(|r| r.handle);
        if raw_h != Some(def_h) {
            return Some(def_h);
        }
    }

    // 2. Check `DynamicBlockData::Representation` explicitly inside INSERT extension dictionary
    if let Some(xdict) = insert
        .common
        .xdictionary_handle
        .or_else(|| doc.extension_dictionary_handle(insert.common.handle))
    {
        if let Some(rep_block) = find_representation_block_in_tree(doc, xdict, 0) {
            return Some(rep_block);
        }
    }

    // 3. Native `doc.dynamic_block_definition` (since acadrust #1153, reads BOTH DWG
    //    `eed_by_handle` and in-memory `object_xdata` `AcDbBlockRepBTag`) + INSERT XData fallback.
    if let Some(h) = extract_block_rep_btag_handle(&insert.common.extended_data) {
        if doc.block_records.iter().any(|r| r.handle == h) {
            return Some(h);
        }
    }
    if let Some(rec) = cad_kernel::resolve_insert_block(doc, insert) {
        if let Some(resolved) = doc.dynamic_block_definition(rec.handle) {
            return Some(resolved);
        }
        return Some(rec.handle);
    }
    None
}

fn find_representation_block_in_tree(
    doc: &CadDocument,
    dict_handle: Handle,
    depth: usize,
) -> Option<Handle> {
    if depth > 8 {
        return None;
    }
    match doc.objects.get(&dict_handle)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::Representation(rep),
            ..
        }) if !rep.block.is_null() => Some(rep.block),
        ObjectType::Dictionary(d) => d
            .entries
            .iter()
            .find_map(|(_, h)| find_representation_block_in_tree(doc, *h, depth + 1)),
        ObjectType::DictionaryWithDefault(d) => d
            .entries
            .iter()
            .find_map(|(_, h)| find_representation_block_in_tree(doc, *h, depth + 1)),
        _ => None,
    }
}

fn extract_block_rep_btag_handle(xdata: &acadrust::xdata::ExtendedData) -> Option<Handle> {
    let record = xdata.get_record("AcDbBlockRepBTag")?;
    record.values.iter().find_map(|v| match v {
        XDataValue::Handle(h) if !h.is_null() => Some(*h),
        _ => None,
    })
}

fn detect_purge_preventer(
    doc: &CadDocument,
    insert: &Insert,
    def_handle: Option<Handle>,
) -> bool {
    if insert
        .common
        .extended_data
        .get_record("AcDbDynamicBlockPurgePreventer")
        .is_some()
    {
        return true;
    }
    let check_dict = |root: Handle| -> bool {
        let mut stack = vec![(root, 0usize)];
        while let Some((h, depth)) = stack.pop() {
            if depth > 6 {
                continue;
            }
            match doc.objects.get(&h) {
                Some(ObjectType::Dictionary(d)) => {
                    for (k, child) in &d.entries {
                        if k.to_ascii_uppercase().contains("PURGEPREVENTER") {
                            return true;
                        }
                        stack.push((*child, depth + 1));
                    }
                }
                Some(ObjectType::DynamicBlock(o)) => {
                    if o.dxf_name.to_ascii_uppercase().contains("PURGEPREVENTER")
                        || o.cpp_class_name
                            .to_ascii_uppercase()
                            .contains("PURGEPREVENTER")
                    {
                        return true;
                    }
                }
                Some(ObjectType::Unknown { type_name, .. }) => {
                    if type_name.to_ascii_uppercase().contains("PURGEPREVENTER") {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    };

    if let Some(xdict) = insert.common.xdictionary_handle {
        if check_dict(xdict) {
            return true;
        }
    }
    if let Some(def_h) = def_handle {
        if let Some(xdict) = doc.extension_dictionary_handle(def_h) {
            if check_dict(xdict) {
                return true;
            }
        }
    }
    false
}

fn find_evaluation_graph(doc: &CadDocument, def_handle: Handle) -> Option<&BlockEvaluationGraph> {
    let xdict = doc.extension_dictionary_handle(def_handle)?;
    let ObjectType::Dictionary(dict) = doc.objects.get(&xdict)? else {
        return None;
    };
    let graph_handle = dict
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_ENHANCEDBLOCK"))
        .map(|(_, h)| *h)?;
    match doc.objects.get(&graph_handle)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::EvaluationGraph(graph),
            ..
        }) => Some(graph),
        _ => None,
    }
}

fn saved_parameter_xrecord(doc: &CadDocument, insert: Handle, node_id: i32) -> Option<&XRecord> {
    let mut dict_handle = doc
        .get_entity(insert)
        .and_then(|e| e.common().xdictionary_handle)
        .or_else(|| doc.extension_dictionary_handle(insert))?;

    for key in [
        "AcDbBlockRepresentation",
        "AppDataCache",
        "ACAD_ENHANCEDBLOCKDATA",
    ] {
        let ObjectType::Dictionary(d) = doc.objects.get(&dict_handle)? else {
            return None;
        };
        dict_handle = d
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, h)| *h)?;
    }

    let ObjectType::Dictionary(data_dict) = doc.objects.get(&dict_handle)? else {
        return None;
    };
    let target_key = node_id.to_string();
    let rec_handle = data_dict
        .entries
        .iter()
        .find(|(k, _)| k == &target_key)
        .map(|(_, h)| *h)?;
    match doc.objects.get(&rec_handle)? {
        ObjectType::XRecord(xr) => Some(xr),
        _ => None,
    }
}

fn xrecord_points(record: &XRecord) -> Vec<Vector3> {
    record
        .entries
        .iter()
        .filter_map(|e| match e.value {
            XRecordValue::Point3D(x, y, z) => Some(Vector3::new(x, y, z)),
            _ => None,
        })
        .collect()
}

fn xrecord_text(record: &XRecord) -> Option<String> {
    record.entries.iter().find_map(|e| match &e.value {
        XRecordValue::String(s) if e.code == 1 || e.code == 300 => Some(s.clone()),
        _ => None,
    })
}

fn xrecord_flip(record: &XRecord) -> Option<bool> {
    record
        .entries
        .iter()
        .rev()
        .find_map(|e| match e.value {
            XRecordValue::Int16(v) => Some(v != 0),
            XRecordValue::Int32(v) => Some(v != 0),
            _ => None,
        })
}

fn two_point_endpoints(
    doc: &CadDocument,
    insert: &Insert,
    p: &BlockTwoPointParameter,
) -> (Vector3, Vector3) {
    let nid = p.parameter.element.eval.node_id;
    let pts = saved_parameter_xrecord(doc, insert.common.handle, nid)
        .map(xrecord_points)
        .unwrap_or_default();
    let a = pts
        .first()
        .copied()
        .or(p.updated_base_point)
        .or(p.base_point)
        .unwrap_or(p.definition_base_point);
    let b = pts
        .get(1)
        .copied()
        .or(p.updated_end_point)
        .or(p.end_point)
        .unwrap_or(p.definition_end_point);
    (a, b)
}

fn evaluate_linear_parameter(
    doc: &CadDocument,
    insert: &Insert,
    p: &BlockLinearParameter,
) -> f64 {
    let (a, b) = two_point_endpoints(doc, insert, &p.parameter);
    let dist = (b - a).length();
    if dist > 0.0 || p.distance == 0.0 {
        dist * insert.x_scale().abs()
    } else {
        p.distance * insert.x_scale().abs()
    }
}

fn evaluate_flip_parameter(doc: &CadDocument, insert: &Insert, p: &BlockFlipParameter) -> bool {
    let nid = p.parameter.parameter.element.eval.node_id;
    saved_parameter_xrecord(doc, insert.common.handle, nid)
        .and_then(xrecord_flip)
        .unwrap_or(false)
}

fn evaluate_rotation_parameter(
    doc: &CadDocument,
    insert: &Insert,
    p: &BlockRotationParameter,
) -> f64 {
    let (a, b) = two_point_endpoints(doc, insert, &p.parameter);
    let d = b - a;
    if d.length() > 1e-12 {
        let base = p.definition_base_angle_point - a;
        let cur = d.y.atan2(d.x);
        let ref_a = if base.length() > 1e-12 {
            base.y.atan2(base.x)
        } else {
            0.0
        };
        (cur - ref_a).rem_euclid(std::f64::consts::TAU)
    } else {
        p.angle
    }
}

fn evaluate_xy_parameter(
    doc: &CadDocument,
    insert: &Insert,
    p: &BlockXYParameter,
) -> (f64, f64) {
    let (a, b) = two_point_endpoints(doc, insert, &p.parameter);
    let dx = (b.x - a.x).abs();
    let dy = (b.y - a.y).abs();
    let x = if dx > 0.0 || p.x_value == 0.0 {
        dx
    } else {
        p.x_value
    };
    let y = if dy > 0.0 || p.y_value == 0.0 {
        dy
    } else {
        p.y_value
    };
    (x * insert.x_scale().abs(), y * insert.y_scale().abs())
}

fn evaluate_alignment_parameter(
    doc: &CadDocument,
    insert: &Insert,
    p: &BlockAlignmentParameter,
) -> (f64, bool) {
    let (a, b) = two_point_endpoints(doc, insert, &p.parameter);
    let d = b - a;
    let angle = if d.length() > 1e-12 {
        d.y.atan2(d.x).rem_euclid(std::f64::consts::TAU)
    } else {
        insert.rotation.rem_euclid(std::f64::consts::TAU)
    };
    (angle, p.align_perpendicular)
}

#[allow(clippy::too_many_arguments)]
fn record_visibility_meta(
    doc: &CadDocument,
    insert_handle: Handle,
    v: &BlockVisibilityParameter,
    visibility_state: &mut Option<String>,
    available_states: &mut Vec<String>,
    parameters: &mut BTreeMap<String, DynamicParamValue>,
    node_values: &mut HashMap<i32, DynamicParamValue>,
    handle_values: &mut HashMap<Handle, DynamicParamValue>,
) {
    if available_states.is_empty() {
        *available_states = v.states.iter().map(|s| s.name.clone()).collect();
    }
    let state = saved_parameter_xrecord(doc, insert_handle, v.eval_node_id)
        .and_then(xrecord_text)
        .or_else(|| match &v.eval_value {
            BlockEvalValue::Text(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .or_else(|| v.states.first().map(|s| s.name.clone()));

    if let Some(state_name) = state {
        *visibility_state = Some(state_name.clone());
        let val = DynamicParamValue::Text(state_name);
        let param_name = if v.name.is_empty() {
            "Visibility".to_string()
        } else {
            v.name.clone()
        };
        parameters.insert(param_name, val.clone());
        node_values.insert(v.eval_node_id, val.clone());
        handle_values.insert(v.handle, val);
    }
}

#[allow(clippy::too_many_arguments)]
fn record_param(
    name: &str,
    handle: Handle,
    node_id: i32,
    value: DynamicParamValue,
    parameters: &mut BTreeMap<String, DynamicParamValue>,
    node_values: &mut HashMap<i32, DynamicParamValue>,
    handle_values: &mut HashMap<Handle, DynamicParamValue>,
    handle_to_node: &mut HashMap<Handle, i32>,
    name_to_node: &mut HashMap<String, i32>,
) {
    if !name.is_empty() {
        parameters.insert(name.to_string(), value.clone());
        name_to_node.insert(name.to_string(), node_id);
    }
    node_values.insert(node_id, value.clone());
    handle_values.insert(handle, value);
    handle_to_node.insert(handle, node_id);
}

/// Evaluate a `BlockLookupAction` table against live input parameter values
/// so uncached dynamic block instances resolve their real lookup label
/// (e.g. `"M12x40"` or `"DN150"`) instead of falling back to `"Custom"`.
fn evaluate_lookup_action_for_param(
    lp: &BlockLookupParameter,
    action: &BlockLookupAction,
    cached_value: Option<&str>,
    node_values: &HashMap<i32, DynamicParamValue>,
    parameters: &BTreeMap<String, DynamicParamValue>,
    flip_labels: &HashMap<i32, (String, String)>,
) -> Option<DynamicLookupMatch> {
    let width = usize::try_from(action.column_count).ok()?;
    let rows = usize::try_from(action.row_count).ok()?;
    if width == 0 || rows == 0 || action.columns.len() != width {
        return None;
    }
    if action.expressions.len() < width * rows {
        return None;
    }

    let target_node_id = lp.parameter.parameter.element.eval.node_id;
    let (out_col_idx, out_col_desc) = action
        .columns
        .iter()
        .enumerate()
        .find(|(_, c)| c.node_id == target_node_id || c.lookup_property)?;

    let input_cols: Vec<(usize, &acadrust::objects::BlockLookupColumn)> = action
        .columns
        .iter()
        .enumerate()
        .filter(|(idx, c)| *idx != out_col_idx && !c.lookup_property)
        .collect();

    // If cached value is present and NOT the unmatched placeholder, honor it unless
    // we can confirm/refine it from input columns.
    let cached_is_unmatched = cached_value.is_none()
        || cached_value.is_some_and(|v| {
            v.trim().is_empty()
                || (!out_col_desc.unmatched_name.is_empty()
                    && v.eq_ignore_ascii_case(&out_col_desc.unmatched_name))
                || v.eq_ignore_ascii_case("Custom")
        });

    if !cached_is_unmatched {
        if let Some(cv) = cached_value {
            if let Some(row_idx) = action
                .expressions
                .chunks_exact(width)
                .position(|row| row[out_col_idx].eq_ignore_ascii_case(cv))
            {
                return Some(DynamicLookupMatch {
                    parameter_name: lp.lookup_name.clone(),
                    resolved_value: action.expressions[row_idx * width + out_col_idx].clone(),
                    matched_row_index: row_idx,
                    matched_from_table: false,
                    source: "cached_lookup".to_string(),
                });
            }
        }
    }

    if input_cols.is_empty() {
        return None;
    }

    for (row_idx, row) in action.expressions.chunks_exact(width).take(rows).enumerate() {
        let mut all_match = true;
        let mut matched_any_input = false;
        for (col_idx, col) in &input_cols {
            let expr = row[*col_idx].trim();
            if expr.is_empty() || expr == "*" {
                continue;
            }
            let current_val = node_values.get(&col.node_id).or_else(|| {
                parameters
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&col.connection_name))
                    .map(|(_, v)| v)
            });
            let Some(val) = current_val else {
                all_match = false;
                break;
            };
            let flip_lbl = flip_labels.get(&col.node_id);
            if lookup_cell_matches(expr, val, flip_lbl) {
                matched_any_input = true;
            } else {
                all_match = false;
                break;
            }
        }
        if all_match && matched_any_input {
            let resolved = row[out_col_idx].trim().to_string();
            if !resolved.is_empty() {
                return Some(DynamicLookupMatch {
                    parameter_name: lp.lookup_name.clone(),
                    resolved_value: resolved,
                    matched_row_index: row_idx,
                    matched_from_table: true,
                    source: "BlockLookupAction".to_string(),
                });
            }
        }
    }

    None
}

/// Match an AutoCAD dynamic block lookup cell expression against a live parameter value.
/// Supports exact numbers, AutoCAD interval notation (`[a,b]`, `(a,b]`, `[,b]`, `[a,]`),
/// unbracketed comma-separated discrete choice lists (`"900,1000"`, `"DN50, DN80, DN100"`),
/// flip state labels, and case-insensitive text.
fn lookup_cell_matches(
    expr: &str,
    value: &DynamicParamValue,
    flip_labels: Option<&(String, String)>,
) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }

    if lookup_cell_matches_single(trimmed, value, flip_labels) {
        return true;
    }

    let is_range_bracket = (trimmed.starts_with('[') || trimmed.starts_with('('))
        && (trimmed.ends_with(']') || trimmed.ends_with(')'))
        && trimmed.contains(',');

    // Support unbracketed comma-separated discrete choice lists (e.g. "900,1000" or
    // "DN50, DN80, DN100") as well as top-level comma lists of sub-expressions.
    if !matches!(value, DynamicParamValue::Point(_)) && trimmed.contains(',') {
        let parts = split_top_level_commas(trimmed);
        if parts.len() > 1 {
            return parts
                .into_iter()
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .any(|item| lookup_cell_matches_single(item, value, flip_labels));
        } else if !is_range_bracket {
            return trimmed
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .any(|item| lookup_cell_matches_single(item, value, flip_labels));
        }
    }

    false
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn lookup_cell_matches_single(
    trimmed: &str,
    value: &DynamicParamValue,
    flip_labels: Option<&(String, String)>,
) -> bool {
    // Check AutoCAD interval syntax: [a,b], (a,b), [a,b), (a,b], [,b], [a,]
    if (trimmed.starts_with('[') || trimmed.starts_with('('))
        && (trimmed.ends_with(']') || trimmed.ends_with(')'))
        && trimmed.contains(',')
    {
        let inner = &trimmed[1..trimmed.len() - 1];
        if let Some((lo_s, hi_s)) = inner.split_once(',') {
            if !lo_s.contains(',') && !hi_s.contains(',') {
                let lo_parsed = if lo_s.trim().is_empty() {
                    Ok(None)
                } else {
                    lo_s.trim().parse::<f64>().map(Some)
                };
                let hi_parsed = if hi_s.trim().is_empty() {
                    Ok(None)
                } else {
                    hi_s.trim().parse::<f64>().map(Some)
                };
                if let (Ok(lo_bound), Ok(hi_bound)) = (lo_parsed, hi_parsed) {
                    let Some(num) = value.as_f64() else {
                        return false;
                    };
                    let inc_lo = trimmed.starts_with('[');
                    let inc_hi = trimmed.ends_with(']');
                    let lo_ok = match lo_bound {
                        None => true,
                        Some(lo) if inc_lo => num >= lo - 1e-6,
                        Some(lo) => num > lo + 1e-6,
                    };
                    let hi_ok = match hi_bound {
                        None => true,
                        Some(hi) if inc_hi => num <= hi + 1e-6,
                        Some(hi) => num < hi - 1e-6,
                    };
                    return lo_ok && hi_ok;
                }
            }
        }
    }

    // Numeric comparison
    if let (Ok(target_num), Some(actual_num)) = (trimmed.parse::<f64>(), value.as_f64()) {
        let tol = 1e-6 * target_num.abs().max(actual_num.abs()).max(1.0);
        if (target_num - actual_num).abs() <= tol {
            return true;
        }
    }

    // Flip parameter label comparison
    if let DynamicParamValue::Bool(flipped) = value {
        if let Some((base_lbl, flip_lbl)) = flip_labels {
            let expected = if *flipped { flip_lbl } else { base_lbl };
            if !expected.is_empty() && trimmed.eq_ignore_ascii_case(expected) {
                return true;
            }
        }
        if (*flipped && (trimmed.eq_ignore_ascii_case("flipped") || trimmed == "1"))
            || (!*flipped && (trimmed.eq_ignore_ascii_case("not flipped") || trimmed == "0"))
        {
            return true;
        }
    }

    // Exact case-insensitive text comparison
    if let Some(actual_text) = value.as_text() {
        if actual_text.trim().eq_ignore_ascii_case(trimmed) {
            return true;
        }
    }

    false
}

/// Parsed column metadata from `BlockPropertiesTable.fields`.
struct ParsedPropTableColumn {
    param_handle: Handle,
    name: String,
    node_id: i32,
}

/// Parse and evaluate `BlockPropertiesTable` rows against current dynamic parameter values.
fn evaluate_properties_table(
    table: &BlockPropertiesTable,
    handle_values: &HashMap<Handle, DynamicParamValue>,
    node_values: &HashMap<i32, DynamicParamValue>,
    parameters: &BTreeMap<String, DynamicParamValue>,
) -> Vec<DynamicLookupMatch> {
    let Some((columns, rows)) = parse_properties_table_fields(&table.fields) else {
        return Vec::new();
    };
    if columns.is_empty() || rows.is_empty() {
        return Vec::new();
    }

    // Identify which columns have a known live input value on this instance
    let live_cols: Vec<Option<&DynamicParamValue>> = columns
        .iter()
        .map(|col| {
            handle_values
                .get(&col.param_handle)
                .or_else(|| node_values.get(&col.node_id))
                .or_else(|| {
                    parameters
                        .iter()
                        .find(|(k, _)| !col.name.is_empty() && k.eq_ignore_ascii_case(&col.name))
                        .map(|(_, v)| v)
                })
        })
        .collect();

    let mut matched_row_idx = None;
    for (r_idx, row) in rows.iter().enumerate() {
        let mut matched_inputs = 0usize;
        let mut all_ok = true;
        for (c_idx, live_opt) in live_cols.iter().enumerate() {
            let Some(live_val) = live_opt else {
                continue;
            };
            let Some(cell_val) = row.get(c_idx).and_then(|c| c.as_ref()) else {
                continue;
            };
            let cell_str = cell_val.as_text().unwrap_or_default();
            if lookup_cell_matches(&cell_str, live_val, None) {
                matched_inputs += 1;
            } else {
                all_ok = false;
                break;
            }
        }
        if all_ok && matched_inputs > 0 {
            matched_row_idx = Some(r_idx);
            break;
        }
    }

    let Some(r_idx) = matched_row_idx else {
        return Vec::new();
    };

    let row = &rows[r_idx];
    let mut results = Vec::new();
    for (c_idx, col) in columns.iter().enumerate() {
        // Emit resolved values for columns that were NOT already bound as inputs
        // (i.e. lookup/output columns like PartNumber / Model / SizeLabel).
        if live_cols[c_idx].is_some() {
            continue;
        }
        if let Some(Some(cell_val)) = row.get(c_idx) {
            if let Some(text) = cell_val.as_text() {
                if !text.is_empty() {
                    let param_name = if col.name.is_empty() {
                        format!("TableCol{c_idx}")
                    } else {
                        col.name.clone()
                    };
                    results.push(DynamicLookupMatch {
                        parameter_name: param_name,
                        resolved_value: text,
                        matched_row_index: r_idx,
                        matched_from_table: true,
                        source: "BlockPropertiesTable".to_string(),
                    });
                }
            }
        }
    }
    results
}

/// Parse the ordered group-code stream stored in `BlockPropertiesTable.fields`
/// (matching `acadrust-0.6.9`'s exact DWG/DXF reader layout).
fn parse_properties_table_fields(
    fields: &[BlockPropertiesTableField],
) -> Option<(Vec<ParsedPropTableColumn>, Vec<Vec<Option<DynamicParamValue>>>)> {
    let mut idx = 0usize;
    // Locate column_count (group code 91)
    while idx < fields.len() && fields[idx].code != 91 {
        idx += 1;
    }
    let col_count = match fields.get(idx)?.value {
        BlockPropertiesTableValue::Integer(n) if n > 0 => n as usize,
        _ => return None,
    };
    idx += 1;

    let mut columns = Vec::with_capacity(col_count);
    for _ in 0..col_count {
        let mut param_handle = Handle::NULL;
        let mut name = String::new();
        let mut node_id = 0i32;

        // Column starts with 340 handle
        if let Some(f) = fields.get(idx) {
            if f.code == 340 {
                if let BlockPropertiesTableValue::Handle(h) = f.value {
                    param_handle = h;
                }
                idx += 1;
            }
        }
        // Skip 170, 171
        for expected in [170, 171] {
            if fields.get(idx).is_some_and(|f| f.code == expected) {
                idx += 1;
            }
        }
        // Read 300 (name) and 301 (description)
        if let Some(f) = fields.get(idx) {
            if f.code == 300 {
                if let BlockPropertiesTableValue::Text(s) = &f.value {
                    name = s.clone();
                }
                idx += 1;
            }
        }
        if fields.get(idx).is_some_and(|f| f.code == 301) {
            idx += 1;
        }
        // Read 90 (node_id)
        if let Some(f) = fields.get(idx) {
            if f.code == 90 {
                if let BlockPropertiesTableValue::Integer(n) = f.value {
                    node_id = n as i32;
                }
                idx += 1;
            }
        }
        // Skip 2 typed column values (each starts with 170)
        for _ in 0..2 {
            consume_properties_table_value(fields, &mut idx);
        }
        // Skip booleans 290..=294, text 302, trailing handle 340
        for expected in 290..=294 {
            if fields.get(idx).is_some_and(|f| f.code == expected) {
                idx += 1;
            }
        }
        if fields.get(idx).is_some_and(|f| f.code == 302) {
            idx += 1;
        }
        if fields.get(idx).is_some_and(|f| f.code == 340) {
            idx += 1;
        }

        columns.push(ParsedPropTableColumn {
            param_handle,
            name,
            node_id,
        });
    }

    // Locate row_count (group code 92)
    while idx < fields.len() && fields[idx].code != 92 {
        idx += 1;
    }
    let row_count = match fields.get(idx)?.value {
        BlockPropertiesTableValue::Integer(n) if n >= 0 => n as usize,
        _ => return None,
    };
    idx += 1;

    let mut rows = Vec::with_capacity(row_count);
    for _ in 0..row_count {
        if fields.get(idx).is_some_and(|f| f.code == 90) {
            idx += 1;
        }
        let mut row = Vec::with_capacity(col_count);
        for _ in 0..col_count {
            row.push(consume_properties_table_value(fields, &mut idx));
        }
        rows.push(row);
    }

    Some((columns, rows))
}

fn consume_properties_table_value(
    fields: &[BlockPropertiesTableField],
    idx: &mut usize,
) -> Option<DynamicParamValue> {
    let type_field = fields.get(*idx)?;
    if type_field.code != 170 {
        return None;
    }
    let value_type = match type_field.value {
        BlockPropertiesTableValue::Integer(n) => n,
        _ => return None,
    };
    *idx += 1;
    if value_type == -9999 {
        return None;
    }
    let val_field = fields.get(*idx)?;
    *idx += 1;
    match &val_field.value {
        BlockPropertiesTableValue::Real(v) => Some(DynamicParamValue::Real(*v)),
        BlockPropertiesTableValue::Text(s) => Some(DynamicParamValue::Text(s.clone())),
        BlockPropertiesTableValue::Integer(n) => Some(DynamicParamValue::Integer(*n)),
        BlockPropertiesTableValue::Boolean(b) => Some(DynamicParamValue::Bool(*b)),
        BlockPropertiesTableValue::Handle(h) => {
            Some(DynamicParamValue::Handle(format!("{:X}", h.value())))
        }
        BlockPropertiesTableValue::Binary(_) => None,
    }
}

fn format_canonical_float(v: f64) -> String {
    let rounded = (v * 10_000.0).round() / 10_000.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}
