//! Dynamic block parameter, visibility, lookup/properties-table evaluation,
//! BOM variant grouping, and pre-R2018 `ACAD_MLATT` multiline attribute merging.
//!
//! Built directly on top of `acadrust`'s `dynamic_block` object model
//! (`BlockEvaluationGraph`, `BlockVisibilityParameter`, `BlockLinearParameter`,
//! `BlockFlipParameter`, `BlockRotationParameter`, `BlockXYParameter`,
//! `BlockAlignmentParameter`, `BlockLookupParameter`, `BlockLookupAction`,
//! `BlockPropertiesTable`) and `CadDocument::dynamic_block_properties`.

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use acadrust::document::DynamicBlockProperty;
use acadrust::entities::{AttributeEntity, EntityType, Insert};
use acadrust::objects::{
    BlockEvalValue, BlockEvaluationGraph, BlockLookupAction, BlockLookupParameter,
    BlockPropertiesTable, BlockPropertiesTableField, BlockPropertiesTableValue,
    BlockVisibilityParameter, DynamicBlockData, DynamicBlockObject, ObjectType, XRecord,
    XRecordValue,
};
use acadrust::tables::BlockRecord;
use acadrust::types::Handle;
use acadrust::xdata::XDataValue;
use acadrust::CadDocument;
use cad_kernel::DynamicBlockIndex;

pub use cad_plugin_api::{
    DynamicBlockInstanceInfo, DynamicBomVariant, DynamicLookupMatch, DynamicParamValue,
};

fn param_value_from_eval(value: &BlockEvalValue) -> DynamicParamValue {
    match value {
        BlockEvalValue::None => DynamicParamValue::None,
        BlockEvalValue::Real(v) => DynamicParamValue::Real(*v),
        BlockEvalValue::Point(p) => DynamicParamValue::Point(*p),
        BlockEvalValue::Text(s) => DynamicParamValue::Text(s.clone()),
        BlockEvalValue::Long(v) => DynamicParamValue::Integer(i64::from(*v)),
        BlockEvalValue::Short(v) => DynamicParamValue::Integer(i64::from(*v)),
        BlockEvalValue::Handle(h) => DynamicParamValue::Handle(format!("{:X}", h.value())),
    }
}

/// The facts that decide whether an `INSERT` is dynamic, gathered once per `INSERT`.
struct InsertDefinition<'a> {
    /// The dynamic definition, or None for a static block.
    dynamic: Option<&'a BlockRecord>,
    /// The dynamic definition, else the referenced block record.
    handle: Option<Handle>,
    graph: Option<&'a BlockEvaluationGraph>,
    has_purge_preventer: bool,
}

impl<'a> InsertDefinition<'a> {
    fn of(doc: &'a CadDocument, insert: &Insert, index: Option<&DynamicBlockIndex>) -> Self {
        // One resolution yields the definition, the record and its graph; the graph a
        // direct reference was decided by is not looked up again.
        let resolved = cad_kernel::resolve_dynamic_insert(doc, insert, index);
        let handle = resolved.record.map(|r| r.handle);
        Self {
            dynamic: resolved.definition,
            handle,
            graph: resolved.graph,
            has_purge_preventer: detect_purge_preventer(doc, insert, handle, index),
        }
    }

    fn is_dynamic(&self) -> bool {
        self.dynamic.is_some() || self.graph.is_some() || self.has_purge_preventer
    }
}

/// What one pass over a drawing's `INSERT`s asks of acadrust, answered once.
///
/// acadrust reads an `INSERT`'s saved parameters (`dynamic_block_properties`) through
/// `CadDocument::extension_dictionary_handle`, which walks every object of the drawing
/// whenever the owner saved no dictionary handle. A direct reference to an unmodified
/// dynamic definition owns no extension dictionary, so each such `INSERT` walked every
/// object once per parameter node. The memo answers those lookups from the
/// [`DynamicBlockIndex`] (one walk per drawing) and shares the answers that depend
/// only on the definition.
///
/// Like the index it holds, it belongs to one drawing: build one per document, pass it
/// to [`extract_dynamic_block_instance_in`] for every `INSERT` of that document, and
/// only while that document is unchanged.
pub struct DynamicInsertMemo<'a> {
    index: DynamicBlockIndex,
    /// `dynamic_block_properties` of `INSERT`s that own no extension dictionary, keyed
    /// by the definition and the stored `INSERT`'s absolute scale factors, the only
    /// facts such an answer reads. `None` is an `INSERT` read at unit scale, which
    /// acadrust answers exactly as it does without an `INSERT`.
    plain_properties: RefCell<HashMap<(Handle, Option<[u64; 3]>), Vec<DynamicBlockProperty>>>,
    /// `CadDocument::block_visibility_param_for_def` of each definition, which scans
    /// every visibility parameter of the drawing.
    visibility: RefCell<HashMap<Handle, Option<&'a BlockVisibilityParameter>>>,
    #[cfg(test)]
    visibility_misses: std::cell::Cell<usize>,
}

impl Default for DynamicInsertMemo<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> DynamicInsertMemo<'a> {
    /// A memo whose index is filled from the first document that asks it.
    pub fn new() -> Self {
        Self::with_index(DynamicBlockIndex::default())
    }

    /// A memo answering every extension-dictionary and definition lookup through
    /// `index`, an index of the same document.
    pub fn with_index(index: DynamicBlockIndex) -> Self {
        Self {
            index,
            plain_properties: RefCell::default(),
            visibility: RefCell::default(),
            #[cfg(test)]
            visibility_misses: std::cell::Cell::new(0),
        }
    }

    /// `doc.dynamic_block_properties(definition, Some(insert))`, the error read as no
    /// properties, as the extraction always did.
    fn properties(
        &self,
        doc: &CadDocument,
        definition: Handle,
        insert: Handle,
    ) -> Vec<DynamicBlockProperty> {
        let ask = |insert| doc.dynamic_block_properties(definition, insert).unwrap_or_default();
        // An INSERT with saved parameters reads them; only one without may share.
        if self.index.extension_dictionary(doc, insert).is_some() {
            return ask(Some(insert));
        }
        let scale = plain_scale(doc, insert);
        let key = (definition, scale);
        if let Some(known) = self.plain_properties.borrow().get(&key) {
            return known.clone();
        }
        let answer = ask(scale.map(|_| insert));
        self.plain_properties.borrow_mut().insert(key, answer.clone());
        answer
    }

    /// `doc.dynamic_visibility_for_insert(insert)`, each definition's parameter found once.
    fn visibility_for_insert(
        &self,
        doc: &'a CadDocument,
        insert: Handle,
    ) -> Option<(Handle, &'a BlockVisibilityParameter)> {
        let definition = doc.dynamic_definition_for_insert(insert)?;
        let known = self.visibility.borrow().get(&definition).copied();
        let parameter = match known {
            Some(parameter) => parameter,
            None => {
                #[cfg(test)]
                self.visibility_misses.set(self.visibility_misses.get() + 1);
                let parameter = doc.block_visibility_param_for_def(definition);
                self.visibility.borrow_mut().insert(definition, parameter);
                parameter
            }
        };
        parameter.map(|p| (definition, p))
    }
}

/// The absolute scale factors `dynamic_block_properties` reads from the stored `INSERT`
/// under `insert`, or None when it reads unit scale: no stored `INSERT`, or factors of
/// magnitude one, which multiply every value by one and pass its uniform-scale check.
fn plain_scale(doc: &CadDocument, insert: Handle) -> Option<[u64; 3]> {
    let stored = doc.get_entity(insert).and_then(cad_kernel::as_insert)?;
    let factors = [stored.x_scale(), stored.y_scale(), stored.z_scale()].map(f64::abs);
    (factors != [1.0; 3]).then(|| factors.map(f64::to_bits))
}

fn upstream_properties(
    doc: &CadDocument,
    definition: Handle,
    insert: Handle,
    memo: Option<&DynamicInsertMemo<'_>>,
) -> Vec<DynamicBlockProperty> {
    match memo {
        Some(memo) => memo.properties(doc, definition, insert),
        None => doc
            .dynamic_block_properties(definition, Some(insert))
            .unwrap_or_default(),
    }
}

fn side_visibility<'a>(
    doc: &'a CadDocument,
    insert: Handle,
    memo: Option<&DynamicInsertMemo<'a>>,
) -> Option<(Handle, &'a BlockVisibilityParameter)> {
    match memo {
        Some(memo) => memo.visibility_for_insert(doc, insert),
        None => doc.dynamic_visibility_for_insert(insert),
    }
}

/// Graph metadata needed for Flip labels, Visibility handle/states, uncached
/// `BlockLookupAction` evaluation (#1134), and `BlockPropertiesTable` matching.
#[derive(Default)]
struct GraphMeta<'a> {
    lookup_params: Vec<(Handle, &'a BlockLookupParameter)>,
    lookup_actions: HashMap<i32, &'a BlockLookupAction>,
    prop_tables: Vec<(Handle, &'a BlockPropertiesTable)>,
    param_handle_to_node: HashMap<Handle, i32>,
    vis_handles: HashSet<Handle>,
    visibility_states: Vec<String>,
    flip_labels: HashMap<i32, (String, String)>,
    flip_handles: HashMap<Handle, bool>,
}

impl<'a> GraphMeta<'a> {
    fn collect(doc: &'a CadDocument, graph: &BlockEvaluationGraph) -> Self {
        let mut meta = Self::default();
        for node in &graph.nodes {
            let Some(obj) = doc.objects.get(&node.expression) else {
                continue;
            };
            match obj {
                ObjectType::BlockVisibilityParameter(v) => {
                    meta.vis_handles.insert(node.expression);
                    if meta.visibility_states.is_empty() {
                        meta.visibility_states =
                            v.states.iter().map(|s| s.name.clone()).collect();
                    }
                    meta.param_handle_to_node.insert(node.expression, v.eval_node_id);
                }
                ObjectType::DynamicBlock(DynamicBlockObject { data, .. }) => match data {
                    DynamicBlockData::VisibilityParameter(v) => {
                        meta.vis_handles.insert(node.expression);
                        if meta.visibility_states.is_empty() {
                            meta.visibility_states =
                                v.states.iter().map(|s| s.name.clone()).collect();
                        }
                        meta.param_handle_to_node.insert(node.expression, v.eval_node_id);
                    }
                    DynamicBlockData::LinearParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                    }
                    DynamicBlockData::PolarParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                    }
                    DynamicBlockData::FlipParameter(p) => {
                        let nid = p.parameter.parameter.element.eval.node_id;
                        meta.flip_labels.insert(
                            nid,
                            (p.base_state_label.clone(), p.flipped_state_label.clone()),
                        );
                        meta.flip_handles.insert(node.expression, true);
                        meta.param_handle_to_node.insert(node.expression, nid);
                    }
                    DynamicBlockData::RotationParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                    }
                    DynamicBlockData::XYParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                    }
                    DynamicBlockData::PointParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                    }
                    DynamicBlockData::UserParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                    }
                    DynamicBlockData::LookupParameter(p) => {
                        meta.param_handle_to_node
                            .insert(node.expression, p.parameter.parameter.element.eval.node_id);
                        meta.lookup_params.push((node.expression, p));
                    }
                    DynamicBlockData::LookupAction(a) => {
                        meta.lookup_actions.insert(a.action.element.eval.node_id, a);
                    }
                    DynamicBlockData::PropertiesTable(t) => {
                        meta.prop_tables.push((node.expression, t));
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        meta
    }
}

/// Extract full dynamic block metadata, parameters, visibility state, evaluated
/// lookup/properties-table rows, and merged attributes for an `INSERT`.
pub fn extract_dynamic_block_instance(
    doc: &CadDocument,
    insert: &Insert,
) -> DynamicBlockInstanceInfo {
    let definition = InsertDefinition::of(doc, insert, None);
    extract_defined_instance(doc, insert, &definition, None)
}

fn extract_defined_instance<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    definition: &InsertDefinition<'_>,
    memo: Option<&DynamicInsertMemo<'a>>,
) -> DynamicBlockInstanceInfo {
    let index = memo.map(|memo| &memo.index);
    let insert_handle_hex = format!("{:X}", insert.common.handle.value());
    let def_handle = definition.handle;
    let canonical_block_name = definition
        .dynamic
        .map_or_else(|| insert.block_name.clone(), |r| r.name.clone());

    let mut parameters: BTreeMap<String, DynamicParamValue> = BTreeMap::new();
    let mut node_values: HashMap<i32, DynamicParamValue> = HashMap::new();
    let mut handle_values: HashMap<Handle, DynamicParamValue> = HashMap::new();
    let mut visibility_state: Option<String> = None;
    let mut lookup_matches: Vec<DynamicLookupMatch> = Vec::new();

    // 0. Query authoritative `acadrust::CadDocument::dynamic_block_properties`
    //    (handles Visibility, Linear, Polar, Rotation + FlipAction reflection, XY, Point, Flip,
    //    User, and Constraint parameters with uniform scale multiplication).
    //    An owner-only DWG graph is missed there (acadrust d38da920 `block_graph`),
    //    so such an INSERT lists no graph-read parameters here.
    let upstream_props = def_handle
        .map(|def_h| upstream_properties(doc, def_h, insert.common.handle, memo))
        .unwrap_or_default();

    // 1. Collect minimal graph metadata needed for Flip labels, Visibility handle/states,
    //    uncached BlockLookupAction evaluation (#1134), and BlockPropertiesTable matching.
    let GraphMeta {
        lookup_params,
        lookup_actions,
        prop_tables,
        param_handle_to_node,
        vis_handles,
        visibility_states: mut available_visibility_states,
        flip_labels,
        flip_handles,
    } = definition.graph.map(|g| GraphMeta::collect(doc, g)).unwrap_or_default();

    // 2. Apply authoritative values from `CadDocument::dynamic_block_properties`
    for prop in &upstream_props {
        let is_flip = flip_handles.contains_key(&prop.parameter_handle);
        let typed = if is_flip {
            match prop.value {
                BlockEvalValue::Short(v) => DynamicParamValue::Bool(v != 0),
                BlockEvalValue::Long(v) => DynamicParamValue::Bool(v != 0),
                ref other => param_value_from_eval(other),
            }
        } else {
            param_value_from_eval(&prop.value)
        };
        if vis_handles.contains(&prop.parameter_handle) {
            if let DynamicParamValue::Text(ref state_name) = typed {
                if !state_name.is_empty() {
                    visibility_state = Some(state_name.clone());
                }
            }
            if available_visibility_states.is_empty() {
                available_visibility_states = prop
                    .allowed_values
                    .iter()
                    .filter_map(|v| match v {
                        BlockEvalValue::Text(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
            }
        }
        if let Some(&nid) = param_handle_to_node.get(&prop.parameter_handle) {
            node_values.insert(nid, typed.clone());
        }
        handle_values.insert(prop.parameter_handle, typed.clone());
        if !prop.name.is_empty() {
            parameters.insert(prop.name.clone(), typed);
        }
    }

    // Side-view fallback when visibility parameter was registered outside the evaluation graph.
    if visibility_state.is_none() {
        if let Some((_, vis_param)) = side_visibility(doc, insert.common.handle, memo) {
            apply_side_visibility(
                doc,
                insert.common.handle,
                index,
                vis_param,
                &mut visibility_state,
                &mut available_visibility_states,
                &mut parameters,
                &mut node_values,
                &mut handle_values,
            );
        }
    }

    // 3. Evaluate `BlockLookupParameter` + `BlockLookupAction` row matching
    //    (fixes acadrust #1134 where uncached instances fall back to "Custom").
    for (param_handle, lp) in &lookup_params {
        let nid = lp.parameter.parameter.element.eval.node_id;
        let cached =
            saved_parameter_xrecord(doc, insert.common.handle, nid, index).and_then(xrecord_text);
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
                let key = (*param_handle, nid, lp.lookup_name.as_str());
                insert_lookup_value(val, key, &mut parameters, &mut node_values, &mut handle_values);
                lookup_matches.push(matched);
            } else if let Some(cached_val) = cached {
                let val = DynamicParamValue::Text(cached_val);
                let key = (*param_handle, nid, lp.lookup_name.as_str());
                insert_lookup_value(val, key, &mut parameters, &mut node_values, &mut handle_values);
            }
        } else if let Some(cached_val) = cached {
            parameters.insert(lp.lookup_name.clone(), DynamicParamValue::Text(cached_val));
        }
    }

    // 4. Evaluate `BlockPropertiesTable` rows against current parameter values.
    for (_table_handle, table) in &prop_tables {
        let table_matches =
            evaluate_properties_table(table, &handle_values, &node_values, &parameters);
        apply_table_matches(table_matches, &mut parameters, &mut lookup_matches);
    }

    let attributes = merge_legacy_multiline_attribs(&insert.attributes, doc);

    DynamicBlockInstanceInfo {
        insert_handle: insert_handle_hex,
        raw_block_name: insert.block_name.clone(),
        canonical_block_name,
        definition_handle: def_handle.map(|h| format!("{:X}", h.value())),
        is_dynamic: definition.is_dynamic(),
        has_purge_preventer: definition.has_purge_preventer,
        visibility_state,
        available_visibility_states,
        point_grip_parameters: point_grip_names(doc, &upstream_props, &parameters),
        parameters,
        lookup_matches,
        attributes,
    }
}

fn apply_table_matches(
    table_matches: Vec<DynamicLookupMatch>,
    parameters: &mut BTreeMap<String, DynamicParamValue>,
    lookup_matches: &mut Vec<DynamicLookupMatch>,
) {
    for m in table_matches {
        parameters.insert(
            m.parameter_name.clone(),
            DynamicParamValue::Text(m.resolved_value.clone()),
        );
        lookup_matches.push(m);
    }
}

fn insert_lookup_value(
    val: DynamicParamValue,
    (handle, nid, name): (Handle, i32, &str),
    parameters: &mut BTreeMap<String, DynamicParamValue>,
    node_values: &mut HashMap<i32, DynamicParamValue>,
    handle_values: &mut HashMap<Handle, DynamicParamValue>,
) {
    parameters.insert(name.to_owned(), val.clone());
    node_values.insert(nid, val.clone());
    handle_values.insert(handle, val);
}

/// Names in `parameters` that hold a `BlockPointParameter` grip coordinate: where the
/// grip sits on this instance, not a dimension of the block. The last property of a
/// name wins in `parameters`, so that property's source decides; a lookup or
/// properties table can then replace a grip with a same-named text value, so only a
/// name that still holds the grip's coordinate is a grip.
fn point_grip_names(
    doc: &CadDocument,
    properties: &[DynamicBlockProperty],
    parameters: &BTreeMap<String, DynamicParamValue>,
) -> BTreeSet<String> {
    let mut grips: HashSet<&str> = HashSet::new();
    for prop in properties.iter().filter(|p| !p.name.is_empty()) {
        let is_point = matches!(
            doc.objects.get(&prop.parameter_handle),
            Some(ObjectType::DynamicBlock(DynamicBlockObject {
                data: DynamicBlockData::PointParameter(_),
                ..
            }))
        );
        if is_point {
            grips.insert(prop.name.as_str());
        } else {
            grips.remove(prop.name.as_str());
        }
    }
    grips
        .into_iter()
        .filter(|name| matches!(parameters.get(*name), Some(DynamicParamValue::Real(_))))
        .map(str::to_owned)
        .collect()
}

/// Extract dynamic block info for genuinely dynamic `INSERT` entities in the provided
/// entity iterator (supports both ModelSpace and PaperSpace layout entities; excludes
/// ordinary static blocks so `dynamic_blocks` never false-positives on static drawings).
///
/// One [`DynamicInsertMemo`] serves every `INSERT`, and a static `INSERT` stops at
/// the facts that make it static, so a drawing of many static `INSERT`s costs
/// one walk of its objects rather than one per `INSERT`.
pub fn extract_dynamic_blocks_from_entities<'a>(
    doc: &CadDocument,
    entities: impl IntoIterator<Item = &'a EntityType>,
) -> Vec<DynamicBlockInstanceInfo> {
    let memo = DynamicInsertMemo::new();
    entities
        .into_iter()
        .filter_map(cad_kernel::as_insert)
        .filter_map(|insert| extract_dynamic_block_instance_in(doc, insert, &memo))
        .collect()
}

/// [`extract_dynamic_block_instance`] for a caller asking about many `INSERT`s of
/// `doc`, through its one `memo`; None for a static `INSERT`, which stops at the
/// facts that make it static. Without a shared memo, each `INSERT` that has no
/// extension dictionary of its own walks every object of the drawing, once per
/// parameter node of its definition.
pub fn extract_dynamic_block_instance_in<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    memo: &DynamicInsertMemo<'a>,
) -> Option<DynamicBlockInstanceInfo> {
    let definition = InsertDefinition::of(doc, insert, Some(&memo.index));
    definition
        .is_dynamic()
        .then(|| extract_defined_instance(doc, insert, &definition, Some(memo)))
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
    group_dynamic_bom_variants_from_instances(&extract_dynamic_blocks_from_entities(doc, entities))
}

/// Group instances already extracted by [`extract_dynamic_blocks_from_entities`] into
/// BOM variants, one placement each, so a caller that needs both the instances and their
/// variants extracts the drawing once.
pub fn group_dynamic_bom_variants_from_instances(
    instances: &[DynamicBlockInstanceInfo],
) -> Vec<DynamicBomVariant> {
    group_dynamic_bom_variants_from_placements(instances.iter().map(|info| (info, 1)))
}

/// Group already-extracted dynamic instances (owned or borrowed), each paired with how
/// many placements it stands for. A nested or MINSERT placement repeats one INSERT handle,
/// so callers that count placements (e.g. `measure`'s `by_block`) pass that multiplicity
/// instead of re-evaluating the same INSERT for every placement. Rows with no placement
/// and static rows never become variants.
pub fn group_dynamic_bom_variants_from_placements<I, B>(placements: I) -> Vec<DynamicBomVariant>
where
    I: IntoIterator<Item = (B, usize)>,
    B: Borrow<DynamicBlockInstanceInfo>,
{
    let mut grouped: BTreeMap<String, DynamicBomVariant> = BTreeMap::new();

    for (info, placements) in placements {
        let info: &DynamicBlockInstanceInfo = info.borrow();
        if placements == 0 || !info.is_dynamic {
            continue;
        }
        let mut key_params: BTreeMap<String, DynamicParamValue> = BTreeMap::new();
        for (k, v) in &info.parameters {
            // A grip coordinate places this instance's grip; it is not a dimension.
            if info.point_grip_parameters.contains(k) {
                continue;
            }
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
                insert_handle_paths: Vec::new(),
                insert_spaces: Vec::new(),
            });
        entry.count += placements;
        entry.insert_handles.push(info.insert_handle.clone());
    }

    grouped.into_values().collect()
}

/// Group model-space `INSERT`s into distinct BOM variants keyed by
/// `(canonical_block_name, visibility_state, key_dimensional_params)` so e.g.
/// a `900mm` door and `1500mm` door of the same dynamic block are counted separately.
pub fn group_dynamic_bom_variants(doc: &CadDocument) -> Vec<DynamicBomVariant> {
    group_dynamic_bom_variants_from_entities(doc, doc.model_space_entities())
}

/// Split a `<BASE>_<SEQ>` attribute tag (`SEQ` 2 to 4 digits, `BASE` non-empty and on one
/// line) into its parts; the zero-regex form of `^(.+?)_(\d{2,4})$` (#279). Digits are ASCII
/// and full-width.
fn split_seq_suffix(tag: &str) -> Option<(&str, &str)> {
    let underscore = tag.rfind('_')?;
    let (base, seq) = (&tag[..underscore], &tag[underscore + 1..]);
    let is_digit = |c: char| c.is_ascii_digit() || ('０'..='９').contains(&c);
    let digits = seq.chars().count();
    let ok = !base.is_empty()
        && !base.contains('\n')
        && (2..=4).contains(&digits)
        && seq.chars().all(is_digit);
    ok.then_some((base, seq))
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

        if let Some((base, seq_str)) = split_seq_suffix(tag_trimmed) {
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

        if let Some((base, seq_str)) = split_seq_suffix(tag_trimmed) {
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
    xdict.contains_key("ACAD_MLATT")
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
    let mlatt_handle = xdict.get("ACAD_MLATT")?;

    let mut lines = Vec::new();
    collect_mlatt_strings(doc, mlatt_handle, &mut lines);
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}

fn collect_mlatt_strings(doc: &CadDocument, root: Handle, out: &mut Vec<String>) {
    let mut stack = vec![root];
    let mut visited: HashSet<Handle> = HashSet::new();
    while let Some(handle) = stack.pop() {
        if !visited.insert(handle) {
            continue;
        }
        let Some(obj) = doc.objects.get(&handle) else {
            continue;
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
                for (_, child_h) in dict.entries.iter().rev() {
                    stack.push(*child_h);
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
}

fn normalize_mtext_newlines(raw: &str) -> String {
    raw.replace("\\P", "\n")
        .replace("\\p", "\n")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn detect_purge_preventer(
    doc: &CadDocument,
    insert: &Insert,
    def_handle: Option<Handle>,
    index: Option<&DynamicBlockIndex>,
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
        let mut stack = vec![root];
        let mut visited: HashSet<Handle> = HashSet::new();
        while let Some(h) = stack.pop() {
            if !visited.insert(h) {
                continue;
            }
            match doc.objects.get(&h) {
                Some(ObjectType::Dictionary(d)) => {
                    for (k, child) in &d.entries {
                        if k.to_ascii_uppercase().contains("PURGEPREVENTER") {
                            return true;
                        }
                        stack.push(*child);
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
        if let Some(xdict) = cad_kernel::owner_extension_dictionary(doc, def_h, index) {
            if check_dict(xdict) {
                return true;
            }
        }
    }
    false
}

fn saved_parameter_xrecord<'a>(
    doc: &'a CadDocument,
    insert: Handle,
    node_id: i32,
    index: Option<&DynamicBlockIndex>,
) -> Option<&'a XRecord> {
    let mut dict_handle = doc
        .get_entity(insert)
        .and_then(|e| e.common().xdictionary_handle)
        .or_else(|| cad_kernel::owner_extension_dictionary(doc, insert, index))?;

    for key in [
        "AcDbBlockRepresentation",
        "AppDataCache",
        "ACAD_ENHANCEDBLOCKDATA",
    ] {
        let ObjectType::Dictionary(d) = doc.objects.get(&dict_handle)? else {
            return None;
        };
        dict_handle = d.get(key)?;
    }

    let ObjectType::Dictionary(data_dict) = doc.objects.get(&dict_handle)? else {
        return None;
    };
    let rec_handle = data_dict.get(&node_id.to_string())?;
    match doc.objects.get(&rec_handle)? {
        ObjectType::XRecord(xr) => Some(xr),
        _ => None,
    }
}

fn xrecord_text(record: &XRecord) -> Option<String> {
    record.entries.iter().find_map(|e| match &e.value {
        XRecordValue::String(s) if e.code == 1 || e.code == 300 => Some(s.clone()),
        _ => None,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_side_visibility(
    doc: &CadDocument,
    insert_handle: Handle,
    index: Option<&DynamicBlockIndex>,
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
    let state = saved_parameter_xrecord(doc, insert_handle, v.eval_node_id, index)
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

#[cfg(test)]
mod dict_traversal_tests {
    use super::*;
    use acadrust::objects::{Dictionary, DictionaryVariable};

    fn make_deep_dict_chain(doc: &mut CadDocument, levels: usize, leaf: Handle) -> Handle {
        let mut cur = leaf;
        for i in 0..levels {
            let mut d = Dictionary::new();
            let h = doc.allocate_handle();
            d.handle = h;
            d.entries.push((format!("LEVEL_{i}"), cur));
            doc.objects.insert(h, ObjectType::Dictionary(d));
            cur = h;
        }
        cur
    }

    #[test]
    fn collect_mlatt_strings_follows_deep_dict_and_stops_on_cycle() {
        let mut doc = CadDocument::new();
        let leaf_h = doc.allocate_handle();
        let mut leaf = DictionaryVariable::default();
        leaf.handle = leaf_h;
        leaf.value = "LINE1\\PLINE2".to_string();
        doc.objects.insert(leaf_h, ObjectType::DictionaryVariable(leaf));

        // 10 dictionary hops (> old depth > 4 cap) plus a back-edge creating a cycle.
        let root = make_deep_dict_chain(&mut doc, 10, leaf_h);
        if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&root) {
            d.entries.push(("LOOP".to_string(), root));
        }

        let mut out = Vec::new();
        collect_mlatt_strings(&doc, root, &mut out);
        assert_eq!(out, vec!["LINE1\nLINE2"]);
    }

    #[test]
    fn detect_purge_preventer_follows_deep_dict_and_stops_on_cycle() {
        let mut doc = CadDocument::new();
        let leaf_h = doc.allocate_handle();
        let mut leaf = Dictionary::new();
        leaf.handle = leaf_h;
        let dummy_h = doc.allocate_handle();
        leaf.entries.push(("AcDbDynamicBlockPurgePreventer".to_string(), dummy_h));
        doc.objects.insert(leaf_h, ObjectType::Dictionary(leaf));

        // 10 dictionary hops (> old depth > 6 cap) plus a self-cycle on the root.
        let root = make_deep_dict_chain(&mut doc, 10, leaf_h);
        if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&root) {
            d.entries.push(("CYCLE".to_string(), root));
        }

        let mut ins = Insert::new("BLOCK", acadrust::types::Vector3::ZERO);
        ins.common.xdictionary_handle = Some(root);
        assert!(detect_purge_preventer(&doc, &ins, None, None));
    }
}

#[cfg(test)]
mod memo_tests {
    use super::*;
    use acadrust::objects::{BlockEvaluationNode, BlockLinearParameter, Dictionary};
    use acadrust::types::Vector3;

    /// A dynamic definition `DYN` with one linear parameter `Width` of 900.
    fn dynamic_definition(doc: &mut CadDocument) -> Handle {
        let definition = doc.allocate_handle();
        let mut record = BlockRecord::new("DYN");
        record.handle = definition;
        doc.block_records.add(record).unwrap();
        let (root, graph, linear) =
            (doc.allocate_handle(), doc.allocate_handle(), doc.allocate_handle());
        let mut parameter = BlockLinearParameter::default();
        parameter.parameter.parameter.element.eval.node_id = 1;
        parameter.parameter.definition_end_point = Vector3::new(900.0, 0.0, 0.0);
        parameter.distance_name = "Width".into();
        let object = |handle, owner, data| {
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle,
                owner,
                data,
                ..Default::default()
            })
        };
        doc.objects.insert(
            linear,
            object(linear, graph, DynamicBlockData::LinearParameter(Box::new(parameter))),
        );
        let nodes = vec![BlockEvaluationNode { id: 1, expression: linear, ..Default::default() }];
        let evaluation = BlockEvaluationGraph { nodes, ..Default::default() };
        doc.objects.insert(
            graph,
            object(graph, root, DynamicBlockData::EvaluationGraph(evaluation)),
        );
        let mut dictionary = Dictionary::new();
        dictionary.handle = root;
        dictionary.owner = definition;
        dictionary.add_entry("ACAD_ENHANCEDBLOCK", graph);
        doc.objects.insert(root, ObjectType::Dictionary(dictionary));
        doc.set_extension_dictionary(definition, root);
        definition
    }

    fn width(info: &DynamicBlockInstanceInfo) -> Option<&DynamicParamValue> {
        info.parameters.get("Width")
    }

    #[test]
    fn direct_references_share_one_answer_per_definition_and_scale() {
        let mut doc = CadDocument::new();
        let definition = dynamic_definition(&mut doc);
        let scales = [1.0, 1.0, -1.0, 2.0, 2.0, -2.0];
        for (i, s) in scales.into_iter().enumerate() {
            let insert = Insert::new("DYN", Vector3::new(i as f64, 0.0, 0.0)).with_scale(s, s, s);
            doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        }
        let memo = DynamicInsertMemo::new();
        let infos: Vec<_> = doc
            .entities()
            .filter_map(cad_kernel::as_insert)
            .map(|insert| {
                let definition = InsertDefinition::of(&doc, insert, Some(&memo.index));
                assert!(definition.is_dynamic());
                extract_defined_instance(&doc, insert, &definition, Some(&memo))
            })
            .collect();
        // Unit and mirrored references share the unit answer; |2| shares one scaled answer.
        let keys: HashSet<_> = memo.plain_properties.borrow().keys().copied().collect();
        let doubled = Some([2.0_f64.to_bits(); 3]);
        assert_eq!(keys, HashSet::from([(definition, None), (definition, doubled)]));
        let widths: Vec<_> = infos.iter().map(width).collect();
        let unit = Some(&DynamicParamValue::Real(900.0));
        let twice = Some(&DynamicParamValue::Real(1800.0));
        assert_eq!(widths, [unit, unit, unit, twice, twice, twice]);
        // Each definition's visibility parameter is looked up once (this one has none).
        assert_eq!(memo.visibility.borrow().get(&definition).copied(), Some(None));
        assert_eq!(memo.visibility_misses.get(), 1);
    }

    #[test]
    fn nonuniform_references_read_no_properties_under_their_own_key() {
        let mut doc = CadDocument::new();
        let definition = dynamic_definition(&mut doc);
        // x and y scaled alike with z apart (nonuniform, mirrored or not), then uniform.
        for (i, (xy, z)) in [(2.0, 1.0), (2.0, 2.0), (-2.0, 1.0)].into_iter().enumerate() {
            let at = Vector3::new(i as f64, 0.0, 0.0);
            let insert = Insert::new("DYN", at).with_scale(xy, xy, z);
            doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        }
        let memo = DynamicInsertMemo::new();
        let infos: Vec<_> = doc
            .entities()
            .filter_map(cad_kernel::as_insert)
            .filter_map(|insert| extract_dynamic_block_instance_in(&doc, insert, &memo))
            .collect();
        // acadrust lists no property of a nonuniform reference; the definition stays dynamic.
        assert!(infos.iter().all(|info| info.is_dynamic));
        let widths: Vec<_> = infos.iter().map(width).collect();
        assert_eq!(widths, [None, Some(&DynamicParamValue::Real(1800.0)), None]);
        // The nonuniform answer never shares the key of the uniform one.
        let key = |factors: [f64; 3]| (definition, Some(factors.map(f64::to_bits)));
        let keys: HashSet<_> = memo.plain_properties.borrow().keys().copied().collect();
        assert_eq!(keys, HashSet::from([key([2.0, 2.0, 1.0]), key([2.0; 3])]));
        for insert in doc.entities().filter_map(cad_kernel::as_insert) {
            let handle = insert.common.handle;
            let upstream = doc.dynamic_block_properties(definition, Some(handle)).unwrap();
            assert_eq!(memo.properties(&doc, definition, handle), upstream);
        }
    }

    #[test]
    fn insert_with_saved_parameters_never_reads_the_shared_answer() {
        let mut doc = CadDocument::new();
        dynamic_definition(&mut doc);
        let plain =
            doc.add_entity(EntityType::Insert(Box::new(Insert::new("DYN", Vector3::ZERO)))).unwrap();
        let saved =
            doc.add_entity(EntityType::Insert(Box::new(Insert::new("DYN", Vector3::ZERO)))).unwrap();
        let (xdict, rep, cache, data, record) = (
            doc.allocate_handle(),
            doc.allocate_handle(),
            doc.allocate_handle(),
            doc.allocate_handle(),
            doc.allocate_handle(),
        );
        let mut entry = XRecord::named("1");
        entry.handle = record;
        entry.owner = data;
        entry.entries = vec![
            acadrust::objects::XRecordEntry::point3d(10, 0.0, 0.0, 0.0),
            acadrust::objects::XRecordEntry::point3d(11, 1200.0, 0.0, 0.0),
        ];
        doc.objects.insert(record, ObjectType::XRecord(entry));
        for (handle, owner, key, child) in [
            (data, cache, "1", record),
            (cache, rep, "ACAD_ENHANCEDBLOCKDATA", data),
            (rep, xdict, "AppDataCache", cache),
            (xdict, saved, "AcDbBlockRepresentation", rep),
        ] {
            let mut dictionary = Dictionary::new();
            dictionary.handle = handle;
            dictionary.owner = owner;
            dictionary.add_entry(key, child);
            doc.objects.insert(handle, ObjectType::Dictionary(dictionary));
        }
        let memo = DynamicInsertMemo::new();
        // The saved INSERT is found by its owned dictionary alone, as acadrust's walk finds it.
        assert_eq!(memo.index.extension_dictionary(&doc, saved), Some(xdict));
        assert_eq!(memo.index.extension_dictionary(&doc, plain), None);
        let definition = doc.block_records.get("DYN").unwrap().handle;
        let read = |h| memo.properties(&doc, definition, h);
        assert_eq!(read(plain), doc.dynamic_block_properties(definition, Some(plain)).unwrap());
        assert_eq!(read(saved), doc.dynamic_block_properties(definition, Some(saved)).unwrap());
        let value = |props: Vec<DynamicBlockProperty>| {
            props.into_iter().map(|p| p.value).collect::<Vec<_>>()
        };
        assert_eq!(value(read(plain)), [BlockEvalValue::Real(900.0)]);
        assert_eq!(value(read(saved)), [BlockEvalValue::Real(1200.0)]);
        assert_eq!(memo.plain_properties.borrow().len(), 1);
    }
}
