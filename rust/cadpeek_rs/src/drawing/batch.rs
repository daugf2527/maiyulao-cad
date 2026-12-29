//! Ordered command scope. Resolve request aliases to native handles before recording edits.
use super::{
    derive, document, entities, layout_space,
    lineage::{Event, Op},
    schema::{Item, Shape},
    snap,
    transforms::{Change, Operation, Outcome},
};
use acadrust::{CadDocument, EntityType, Handle};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

pub(super) fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

mod sequence;

const MAX_EXPANDED_BLOCK_COST: usize = 500_000;

pub(super) fn expanded_block_cost(
    doc: &CadDocument,
    block_name: &str,
    memo: &mut HashMap<String, usize>,
    depths: &mut HashMap<String, usize>,
    stack: &mut Vec<String>,
    depth: usize,
) -> Result<(usize, usize), String> {
    match cad_kernel::check_block_expand(depth, block_name, stack) {
        cad_kernel::BlockExpandGuard::Allow => {}
        cad_kernel::BlockExpandGuard::EmptyName => return Err("empty block name".into()),
        cad_kernel::BlockExpandGuard::DepthExceeded => {
            return Err("nested block exceeds geometry budget or depth".into())
        }
        cad_kernel::BlockExpandGuard::CycleDetected => {
            return Err(format!("cyclic block reference {block_name}"))
        }
    }
    let key = block_name.to_lowercase();
    if let (Some(&cost), Some(&sub_depth)) = (memo.get(&key), depths.get(&key)) {
        if depth.saturating_add(sub_depth) > crate::MAX_BLOCK_DEPTH {
            return Err("nested block exceeds geometry budget or depth".into());
        }
        return Ok((cost, sub_depth));
    }
    stack.push(key.clone());
    let res = (|| -> Result<(usize, usize), String> {
        let blk = doc
            .block_records
            .get(block_name)
            .ok_or_else(|| format!("unknown block {block_name}"))?;
        let mut cost = 0usize;
        let mut max_sub = 1usize;
        for &h in &blk.entity_handles {
            let Some(ent) = doc.get_entity(h) else {
                continue;
            };
            let step = if let Some(ins) = cad_kernel::as_insert(ent) {
                let (rows, cols, _) = cad_kernel::minsert_grid_dims(ins, 1024);
                let mult = (rows as usize).saturating_mul(cols as usize).max(1);
                let (child_cost, child_depth) =
                    expanded_block_cost(doc, &ins.block_name, memo, depths, stack, depth + 1)?;
                max_sub = max_sub.max(child_depth.saturating_add(1));
                child_cost.saturating_add(1).saturating_mul(mult)
            } else {
                1
            };
            cost = cost.saturating_add(step);
            if cost > MAX_EXPANDED_BLOCK_COST {
                return Err("nested block exceeds geometry budget or depth".into());
            }
        }
        Ok((cost, max_sub))
    })();
    stack.pop();
    let (total, sub_depth) = res?;
    memo.insert(key.clone(), total);
    depths.insert(key, sub_depth);
    Ok((total, sub_depth))
}

#[derive(Clone, Default)]
pub(super) struct Batch {
    pub costs: HashMap<String, usize>,
    pub subtree_depths: HashMap<String, usize>,
    budget: usize,
    max_entities: usize,
    aliases: HashMap<String, Handle>,
    /// An `id` that names several objects made by one request, such as the lines of a
    /// center mark. Each member is also bound on its own as `id.0`, `id.1`, ...
    groups: HashMap<String, Vec<Handle>>,
    created: Vec<(usize, String, Option<String>, Handle)>,
    /// The script line that drew the entity with this index in `created`, in a traced run.
    pub source_lines: HashMap<usize, u64>,
    pub modified: HashSet<Handle>,
    pub added_blocks: HashSet<String>,
    pub renamed_blocks: HashMap<String, String>,
    pub annotation_labels: HashSet<Handle>,
    pub driven_dimensions: BTreeSet<Handle>,
    pub dimension_edges: HashSet<(Handle, Handle)>,
    pub detached_hatches: HashSet<Handle>,
    pub detach: super::erase::Detachment,
    pub retired_links: HashMap<(Handle, Handle), &'static str>,
    pub relink: Option<super::relink::Links>,
    pub reconnected: BTreeSet<Handle>,
    pub endpoint_edit: Option<Handle>,
    pub sequence_cuts: BTreeSet<Handle>,
    pub geometry_kept: HashSet<Handle>,
    /// Texts that lost the link to a deleted LEADER.
    pub unlinked: BTreeSet<Handle>,
    /// The graphics that change layer with each DIMENSION, chosen at its first layer change.
    pub dimension_parts: HashMap<Handle, Vec<Handle>>,
    pub deleted: HashSet<Handle>,
    pub similarities: HashMap<Handle, super::associative::Similarity>,
    touch_counts: HashMap<Handle, usize>,
    pub pending_hatches: Vec<super::associative::NewHatch>,
    pub new_hatches: super::associative::Created,
    pub propagated_hatches: HashMap<Handle, super::associative::HatchUpdate>,
    pub changes: Vec<Value>,
    pub(super) lineage: Vec<Event>,
    pub(super) trace_ends: Vec<usize>,
    pub(super) targets: super::lineage::Targets,
    pub actions: Vec<Change>,
    pub associations_updated: bool,
    pub new_linetypes: Vec<String>,
    /// Objects with a new place in the draw order. The objects themselves are not modified.
    pub reordered: HashSet<Handle>,
    snaps: HashMap<Handle, Vec<Value>>,
    dims: usize,
    next_dim: usize,
    chains: HashMap<String, Handle>,
    indexed: HashMap<usize, Handle>,
    editing: bool,
    /// The layout of the current operation, see `layout_space::of_operation`.
    space: Option<Handle>,
}

fn take_id(item: &mut Value) -> Result<Option<String>, String> {
    item.as_object_mut()
        .ok_or("expected object")?
        .remove("id")
        .map(|id| {
            let id = id
                .as_str()
                .filter(|s| entities::valid_name(s))
                .ok_or("invalid id")?;
            Ok(id.to_owned())
        })
        .transpose()
}

pub(super) fn handle(s: &str) -> Result<Handle, String> {
    if s.len() > 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid handle_hex".into());
    }
    let h = Handle::new(u64::from_str_radix(s, 16).map_err(|_| "invalid handle_hex")?);
    if h.is_null() {
        return Err("null handle".into());
    }
    Ok(h)
}

impl Batch {
    pub(super) fn record_lineage(&mut self, op: Op, inputs: &[Handle], outputs: &[Handle]) {
        self.lineage.push(Event::new(op, inputs, outputs));
    }

    /// A single surviving interval keeps the original ID. When the curve
    /// splits, both children are new even though the first reuses its handle.
    pub(super) fn record_split(&mut self, op: Op, source: Handle, parts: &[Handle]) {
        if parts.len() > 1 {
            self.record_lineage(op, &[source], parts);
        }
    }

    fn check_entity_limit(&self, count: usize) -> Result<(), String> {
        let cap = if self.max_entities == 0 {
            super::MAX_DRAWING_ENTITIES
        } else {
            self.max_entities
        };
        if self.created.len().saturating_add(count) > cap {
            return Err(format!("maximum {cap} generated Model entities"));
        }
        Ok(())
    }

    pub fn reserve(&mut self, count: usize, weight: usize) -> Result<(), String> {
        self.check_entity_limit(count)?;
        self.budget = self
            .budget
            .checked_sub(count.saturating_mul(weight.max(1)))
            .ok_or("expanded drawing exceeds geometry budget")?;
        Ok(())
    }
    /// Undo `reserve` for objects that were not added.
    pub fn give_back(&mut self, count: usize, weight: usize) {
        self.budget = self.budget.saturating_add(count.saturating_mul(weight.max(1)));
    }
    pub fn new() -> Self {
        Self {
            budget: 500_000,
            max_entities: super::MAX_DRAWING_ENTITIES,
            ..Self::default()
        }
    }
    pub(super) fn with_limits(max_entities: usize, budget: usize) -> Self {
        Self {
            budget,
            max_entities,
            ..Self::default()
        }
    }
    pub(super) fn created_count(&self) -> usize {
        self.created.len()
    }
    pub(super) fn record_immediate(&mut self, i: usize, kind: String, h: Handle) {
        self.created.push((i, kind, None, h));
    }
    pub(super) fn created_handles(&self) -> Vec<Handle> {
        self.created.iter().map(|(_, _, _, h)| *h).collect()
    }
    pub(super) fn sample_handles(&self, max: usize) -> Vec<String> {
        self.created
            .iter()
            .take(max)
            .map(|(_, _, _, h)| hex(*h))
            .collect()
    }
    pub fn reference(&self, key: &str) -> Result<Handle, String> {
        if let Some(h) = self.aliases.get(key) {
            return Ok(*h);
        }
        if let Some(members) = self.groups.get(key) {
            // One target cannot stand for several objects: say how to pick one.
            return Err(format!(
                "{key} names {} objects; use {key}.0 to {key}.{} for one of them, or {key} in refs for all",
                members.len(),
                members.len() - 1
            ));
        }
        if self.editing {
            if let Ok(h) = handle(key) {
                return Ok(h);
            }
        }
        Err(format!("unknown or forward reference {key}"))
    }
    /// Every object `key` names: each member of a group, otherwise the one object.
    pub fn references(&self, key: &str) -> Result<Vec<Handle>, crate::CadError> {
        match self.groups.get(key) {
            Some(members) => Ok(members.clone()),
            None => self.reference(key).map(|h| vec![h]).map_err(crate::CadError::invalid_args),
        }
    }
    /// An object that the current operation takes a point or an edge from.
    pub fn source<'a>(&self, doc: &'a CadDocument, key: &str) -> Result<&'a EntityType, String> {
        let (e, space) = self.on_layout(doc, key)?;
        if let Some(current) = self.space {
            layout_space::check_same(doc, current, space)?;
        }
        Ok(e)
    }
    /// An object directly on Model or a sheet, and its layout.
    pub fn on_layout<'a>(
        &self,
        doc: &'a CadDocument,
        key: &str,
    ) -> Result<(&'a EntityType, Handle), String> {
        let e = doc
            .get_entity(self.reference(key)?)
            .ok_or("missing or removed source")?;
        let space =
            layout_space::of(doc, e).ok_or("snap requires a top-level entity of Model or a sheet")?;
        Ok((e, space))
    }
    /// The layout that a new object goes to. `None` lets the document choose Model.
    pub(super) fn space(&self) -> Option<Handle> {
        self.space
    }
    pub fn bind(&mut self, id: &str, h: Handle) -> Result<(), String> {
        if !entities::valid_name(id)
            || self.groups.contains_key(id)
            || self.aliases.insert(id.to_owned(), h).is_some()
        {
            return Err(format!("invalid or duplicate id {id}"));
        }
        Ok(())
    }
    /// Name everything one request made, and return the name of each object in order:
    /// `id` for a single object; otherwise `id.0`, `id.1`, ... for each one and `id` for
    /// the group.
    pub(super) fn bind_all(
        &mut self,
        id: &str,
        members: &[Handle],
    ) -> Result<Vec<String>, crate::CadError> {
        if let [only] = members {
            self.bind(id, *only).map_err(crate::CadError::invalid_args)?;
            return Ok(vec![id.to_owned()]);
        }
        if members.is_empty()
            || !entities::valid_name(id)
            || self.aliases.contains_key(id)
            || self.groups.contains_key(id)
        {
            return Err(crate::CadError::invalid_args(format!("invalid or duplicate id {id}")));
        }
        let names: Vec<String> = (0..members.len()).map(|n| format!("{id}.{n}")).collect();
        for (name, &h) in names.iter().zip(members) {
            self.bind(name, h).map_err(crate::CadError::invalid_args)?;
        }
        self.groups.insert(id.to_owned(), members.to_vec());
        Ok(names)
    }
    /// The number of objects a group `id` names, or `None` for any other key.
    fn group_len(&self, key: &str) -> Option<usize> {
        self.groups.get(key).map(Vec::len)
    }
    /// Replace each group in a list of references with its members, so an operation
    /// that takes several objects takes all of them.
    fn expand_group_lists(&self, raw: &mut Value) {
        let Some(obj) = raw.as_object_mut() else {
            return;
        };
        for key in ["refs", "handles", "below"] {
            let Some(Value::Array(list)) = obj.get_mut(key) else {
                continue;
            };
            if !list.iter().any(|v| v.as_str().is_some_and(|s| self.groups.contains_key(s))) {
                continue;
            }
            let old = std::mem::take(list);
            for v in old {
                let name = v.as_str().map(str::to_owned);
                match name.as_deref().and_then(|s| self.group_len(s)) {
                    Some(n) => {
                        let name = name.unwrap_or_default();
                        list.extend((0..n).map(|k| json!(format!("{name}.{k}"))));
                    }
                    None => list.push(v),
                }
            }
        }
    }
    /// Defer restyling until geometry and incoming links have been checked.
    pub(super) fn record_geometry_kept(&mut self, original: &CadDocument) {
        self.modified.extend(self.geometry_kept.iter().copied().filter(|h| original.get_entity(*h).is_some()));
    }
    pub(super) fn bump_touch(&mut self, h: Handle) {
        *self.touch_counts.entry(h).or_insert(0) += 1;
        self.similarities.remove(&h);
    }
    pub(super) fn record_similarity_touch(&mut self, h: Handle, sim: super::associative::Similarity) {
        *self.touch_counts.entry(h).or_insert(0) += 1;
        self.similarities.insert(h, sim);
    }
    pub(super) fn touch_count(&self, h: Handle) -> usize {
        self.touch_counts.get(&h).copied().unwrap_or(0)
    }
    fn record_non_similarity_touches(&mut self, before: &HashSet<Handle>, outputs: &[Handle]) {
        // A retained output is also in the newly modified set. Count it
        // once for this command, but count it again on subsequent edits.
        let other = outputs.iter().filter(|h| before.contains(h) || !self.modified.contains(h));
        for &h in self.modified.difference(before).chain(other) {
            *self.touch_counts.entry(h).or_insert(0) += 1;
            self.similarities.remove(&h);
        }
    }
    pub fn entities(&self, doc: &CadDocument) -> Value {
        self.created.iter().filter_map(|(i,kind,id,h)|{
            let entity=doc.get_entity(*h)?;
            let kind=if kind=="circle" && matches!(entity,EntityType::Arc(_)){"arc"}else{kind.as_str()};
            let mut row=json!({"index":i,"type":kind,"etype":entity.as_entity().entity_type(),"id":id,"handle_hex":hex(*h)});
            if let Some(snaps)=self.snaps.get(h){row["snaps"]=json!(snaps)}
            Some(row)
        }).collect()
    }
    fn chain(&self, doc: &CadDocument, item: &mut Value) -> Result<(), String> {
        let obj = item.as_object_mut().ok_or("expected dimension")?;
        let baseline = obj.remove("baseline_from");
        let chain = obj
            .remove("chain")
            .map(|b| b.as_bool().ok_or("chain must be boolean"))
            .transpose()?
            .unwrap_or(false);
        let continued = obj.remove("continue_from");
        if baseline.is_some() && (continued.is_some() || chain || !obj.contains_key("offset")) {
            return Err("baseline_from needs its own offset and cannot continue a chain".into());
        }
        let is_base = baseline.is_some();
        let prior = match continued.or(baseline) {
            Some(idx) if !chain => self.indexed.get(
                &idx.as_u64()
                    .ok_or("continue_from must be an earlier index")?
                    .try_into()
                    .map_err(|_| "invalid dimension index")?,
            ),
            Some(_) => return Err("use chain or continue_from, not both".into()),
            None if chain => self.chains.get(
                obj.get("axis")
                    .and_then(Value::as_str)
                    .ok_or("chain requires axis")?,
            ),
            None => return Ok(()),
        }
        .ok_or("no preceding dimension to continue")?;
        // Read the current witnesses, including any intervening `set`.
        let Some(EntityType::Dimension(dim)) = doc.get_entity(*prior) else {
            return Err("missing prior dimension".into());
        };
        if self.space.is_some_and(|space| space != dim.base().common.owner_handle) {
            return Err("the preceding dimension is on another layout".into());
        }
        let acadrust::entities::Dimension::Linear(d) = dim.as_ref() else {
            return Err("expected linear dimension".into());
        };
        let (axis, offset) = if d.rotation == 0. {
            ("x", d.definition_point.y - d.second_point.y)
        } else {
            ("y", d.definition_point.x - d.second_point.x)
        };
        let witness = if is_base {
            d.first_point
        } else {
            d.second_point
        };
        let start = [witness.x, witness.y];
        if obj.get("axis").is_some_and(|v| *v != axis)
            || obj
                .get("from")
                .is_some_and(|v| serde_json::from_value::<[f64; 2]>(v.clone()).ok() != Some(start))
        {
            return Err("chain axis or start does not match previous dimension".into());
        }
        obj.insert("from".into(), json!(start));
        obj.insert("axis".into(), json!(axis));
        obj.entry("style").or_insert(json!(d.base.style_name));
        obj.entry("layer").or_insert(json!(d.base.common.layer));
        obj.entry("offset").or_insert(json!(offset));
        Ok(())
    }
    pub fn dimension_index(&mut self, doc: &CadDocument) -> Result<usize, String> {
        self.dims += 1;
        if self.dims > 16_384 {
            return Err("maximum 16384 dimensions".into());
        }
        self.next_dim += 1;
        while doc.block_records.contains(&format!("*D{}", self.next_dim)) {
            self.next_dim += 1;
        }
        Ok(self.next_dim)
    }
    pub fn add(
        &mut self,
        doc: &mut CadDocument,
        mut raw: Value,
        i: usize,
    ) -> Result<Handle, String> {
        super::field_aliases::normalize(&mut raw);
        let id = take_id(&mut raw)?;
        let kind = raw["type"].as_str().ok_or("missing type")?.to_owned();
        if kind == "hatch"
            && (raw.get("refs").is_some()
                || raw.get("associative").and_then(Value::as_bool) == Some(true))
        {
            let h = super::associative::create_from_refs(doc, self, raw)?;
            if let Some(name) = &id {
                self.bind(name, h)?;
            }
            self.created.push((i, kind, id, h));
            return Ok(h);
        }
        let axis = if kind == "dimension" {
            self.dimension_index(doc)?;
            if raw.get("mode").is_none() || raw["mode"] == "linear" {
                self.chain(doc, &mut raw)?;
                if let Some(a) = raw.get("axis") {
                    Some(
                        a.as_str()
                            .ok_or("dimension axis must be 'x' or 'y'")?
                            .to_owned(),
                    )
                } else if raw.get("rotation_deg").is_some() {
                    None
                } else {
                    return Err("dimension requires axis or rotation_deg".into());
                }
            } else {
                super::dimensions::resolve(doc, self, &mut raw)?;
                None
            }
        } else {
            None
        };
        if kind == "center_mark" {
            super::center_mark::resolve(doc, self, &mut raw)
                .map_err(|e| e.message().to_owned())?;
        }
        let snaps = snap::points(doc, self, &mut raw)?;
        let item: Item = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        let weight = match &item.shape {
            Shape::Insert { block, .. } => {
                let key = block.to_lowercase();
                if let Some(&cost) = self.costs.get(&key) {
                    if let Some(&sub_depth) = self.subtree_depths.get(&key) {
                        if sub_depth > crate::MAX_BLOCK_DEPTH {
                            return Err("nested block exceeds geometry budget or depth".into());
                        }
                    }
                    cost
                } else {
                    let b = doc
                        .block_records
                        .get(block)
                        .ok_or_else(|| format!("unknown block {block}"))?;
                    if !self.editing || b.is_anonymous() || doc.is_dynamic_block(b.handle) {
                        return Err("expected static block".into());
                    }
                    let mut stack = Vec::new();
                    expanded_block_cost(
                        doc,
                        block,
                        &mut self.costs,
                        &mut self.subtree_depths,
                        &mut stack,
                        0,
                    )?
                    .0
                }
            }
            _ => document::weight(&item),
        };
        // The limits count objects, and a center mark is up to six lines.
        let planned = if matches!(item.shape, Shape::CenterMark { .. }) {
            super::center_mark::MAX_LINES
        } else {
            1
        };
        self.reserve(planned, weight)?;
        let added = super::center_mark::add_items(doc, item, self.space, self.next_dim)
            .map_err(|e| e.message().to_owned())?;
        self.give_back(planned.saturating_sub(added.len()), weight);
        let h = *added.first().ok_or("nothing was added")?;
        if !snaps.is_empty() {
            self.snaps.insert(h, snaps);
        }
        if let Some(axis) = axis {
            self.chains.insert(axis, h);
            self.indexed.insert(i, h);
        }
        // Every object of a center mark is named, so each one can be edited or deleted.
        let names: Vec<Option<String>> = match &id {
            Some(name) => self
                .bind_all(name, &added)
                .map_err(|e| e.message().to_owned())?
                .into_iter()
                .map(Some)
                .collect(),
            None => vec![None; added.len()],
        };
        for (&part, name) in added.iter().zip(names) {
            self.created.push((i, kind.clone(), name, part));
        }
        Ok(h)
    }

    pub fn run(
        &mut self,
        doc: &mut CadDocument,
        ops: Vec<Value>,
        editing: bool,
    ) -> Result<(), String> {
        self.run_at(doc, ops, editing, 0)
    }

    fn resolve_handle(&self, raw: &mut Value) -> Result<(), String> {
        if let Some(key) = raw.as_object_mut().ok_or("expected object")?.remove("ref") {
            if raw.get("handle_hex").is_some() {
                return Err("use ref or handle_hex".into());
            }
            let h = self.reference(key.as_str().ok_or("invalid ref")?)?;
            raw["handle_hex"] = json!(hex(h));
        } else if !self.editing && raw.get("handle_hex").is_some() {
            return Err("create requires a previous id".into());
        }
        Ok(())
    }

    fn run_at(
        &mut self,
        doc: &mut CadDocument,
        ops: Vec<Value>,
        editing: bool,
        offset: usize,
    ) -> Result<(), String> {
        self.editing = editing;
        let single_edit = editing && ops.len() == 1;
        let mut seen = HashSet::new();
        let base = self.created.len();
        for (i, raw) in (offset..).zip(ops) {
            crate::cache_version::check_cancelled()?;
            let checkpoint = self.lineage.len();
            let result = self.apply_op(doc, raw, base + i, editing, single_edit, &mut seen);
            let change = result.map_err(|e| {
                self.lineage.truncate(checkpoint);
                format!("InvalidArgs: operations[{i}]: {e}")
            })?;
            self.targets.check(i, &self.lineage[checkpoint..])?;
            if crate::cad_trace::is_enabled() { self.trace_ends.push(self.lineage.len()); }
            self.changes.push(change);
        }
        self.space = None;
        super::associative::follow_new_hatches(doc, self)
            .map_err(|e| format!("InvalidArgs: {e}"))?;
        crate::writeback::remove_draw_order_entries(doc, &self.deleted);
        super::draw_order::finish(doc, self).map_err(|e| format!("InvalidArgs: {e}"))?;
        super::parameters::check(doc)
            .map_err(|e| format!("InvalidArgs: parameter validation: {e}"))?;
        Ok(())
    }

    /// Run one operation. An operation whose `ref` names a group, such as a center mark,
    /// runs once on each member.
    fn apply_op(
        &mut self,
        doc: &mut CadDocument,
        mut raw: Value,
        index: usize,
        editing: bool,
        single_edit: bool,
        seen: &mut HashSet<Handle>,
    ) -> Result<Value, String> {
        if editing
            && raw
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| handle(s).ok())
                .is_some_and(|h| doc.get_entity(h).is_some())
        {
            return Err("id shadows an existing handle".into());
        }
        self.expand_group_lists(&mut raw);
        let group = match raw.get("ref").and_then(Value::as_str) {
            Some(key) if raw["op"] != "add" => self.group_len(key).map(|n| (key.to_owned(), n)),
            _ => None,
        };
        if let Some((key, count)) = group {
            return self
                .apply_to_group(doc, raw, (key.as_str(), count), index, editing, seen)
                .map_err(|e| e.message().to_owned());
        }
        self.space = layout_space::of_operation(doc, self, &mut raw, editing)?;
        if raw["op"] == "add" {
            raw.as_object_mut().ok_or("expected object")?.remove("op");
            let id = raw.get("id").cloned();
            let before = self.created.len();
            let h = self.add(doc, raw, index)?;
            let added: Vec<(Handle, Option<String>)> =
                self.created[before..].iter().map(|c| (c.3, c.2.clone())).collect();
            for (output, _) in &added {
                self.record_lineage(Op::Add, &[], &[*output]);
            }
            let mut receipt = json!({"op":"add","handle_hex":hex(h),"id":id});
            // A center mark is several lines: report every handle, and the name of each.
            if added.len() > 1 {
                receipt["handles"] = Value::Array(added.iter().map(|(h, _)| json!(hex(*h))).collect());
                if receipt["id"].is_string() {
                    receipt["ids"] = Value::Array(added.iter().map(|(_, name)| json!(name)).collect());
                }
            }
            return Ok(receipt);
        }
        if raw["op"] == "draw_order" {
            return super::draw_order::apply(doc, self, raw);
        }
        super::field_aliases::normalize(&mut raw);
        let id = take_id(&mut raw)?;
        let snaps = snap::points(doc, self, &mut raw)?;
        self.resolve_handle(&mut raw)?;
        let (mut change, outputs, existing) =
            if matches!(raw["on_association"].as_str(), Some("rebind" | "reconnect" | "repair" | "merge_hatches")) {
                let result = super::relink::adjust(doc, self, raw, single_edit)?;
                for &h in &self.reconnected {
                    *self.touch_counts.entry(h).or_insert(0) += 1;
                }
                result
            } else if matches!(raw["op"].as_str(), Some("bind_parameter" | "set_parameter")) {
                let before_mod = self.modified.clone();
                let (receipt, h) = super::parameters::apply(doc, self, raw)?;
                self.record_non_similarity_touches(&before_mod, &[h]);
                (receipt, vec![h], 1)
            } else if matches!(raw["op"].as_str(), Some("rename_block" | "blockify")) {
                super::block_ops::apply(doc, self, raw)
                    .map_err(|e| e.message().to_owned())?
            } else if raw["op"].as_str() == Some("stretch") {
                super::stretch::apply(doc, self, raw)
                    .map_err(|e| e.message().to_owned())?
            } else if raw["op"].as_str() == Some("explode") {
                super::explode::apply(doc, self, raw)
                    .map_err(|e| e.message().to_owned())?
            } else if matches!(
                raw["op"].as_str(),
                Some(
                    "set"
                        | "stretch_rect_edge"
                        | "offset"
                        | "trim"
                        | "extend"
                        | "join"
                        | "break"
                        | "fillet"
                        | "chamfer"
                        | "mirror"
                        | "array"
                )
            ) {
                let before_mod = self.modified.clone();
                let done = derive::apply(doc, self, raw, single_edit)?;
                // A linked hatch has to follow a move, but not a new color or layer.
                if !done.appearance_only {
                    self.record_non_similarity_touches(&before_mod, &done.handles);
                }
                (done.receipt, done.handles, done.existing)
            } else {
                self.apply_transform_op(doc, raw, seen, single_edit)?
            };
        if let Some(id) = &id {
            if outputs.is_empty() {
                return Err("cannot name a deleted object".into());
            }
            for (n, h) in outputs.iter().enumerate() {
                let name = if outputs.len() == 1 {
                    id.clone()
                } else {
                    format!("{id}.{n}")
                };
                self.bind(&name, *h)?;
            }
            change["id"] = json!(id);
        }
        // Retained handles come first. Never report an in-place edit as a creation.
        for (n, &h) in outputs.iter().enumerate().skip(existing) {
            let kind = doc
                .get_entity(h)
                .ok_or("missing command result")?
                .as_entity()
                .entity_type()
                .to_ascii_lowercase();
            let name = id.as_ref().map(|s| {
                if outputs.len() == 1 {
                    s.clone()
                } else {
                    format!("{s}.{n}")
                }
            });
            self.created.push((index, kind, name, h));
        }
        if !snaps.is_empty() {
            change["snaps"] = Value::Array(snaps)
        }
        Ok(change)
    }

    /// Run `raw` on each member of the group `key`. `id` then names the result of member N
    /// `id.N`, and names them all when each member gave one object.
    fn apply_to_group(
        &mut self,
        doc: &mut CadDocument,
        mut raw: Value,
        (key, count): (&str, usize),
        index: usize,
        editing: bool,
        seen: &mut HashSet<Handle>,
    ) -> Result<Value, crate::CadError> {
        let id = take_id(&mut raw).map_err(crate::CadError::invalid_args)?;
        if let Some(id) = &id {
            if self.aliases.contains_key(id) || self.groups.contains_key(id) {
                return Err(crate::CadError::invalid_args(format!("invalid or duplicate id {id}")));
            }
        }
        let mut parts = Vec::with_capacity(count);
        for n in 0..count {
            let mut part = raw.clone();
            part["ref"] = json!(format!("{key}.{n}"));
            if let Some(id) = &id {
                part["id"] = json!(format!("{id}.{n}"));
            }
            // These are several operations, so a detach, which needs a single one, is refused.
            let change = self
                .apply_op(doc, part, index, editing, false, seen)
                .map_err(crate::CadError::invalid_args)?;
            parts.push(change);
        }
        let mut change = json!({"op": raw["op"].clone(), "ref": key, "parts": parts});
        if let Some(id) = id {
            let members: Option<Vec<Handle>> =
                (0..count).map(|n| self.aliases.get(&format!("{id}.{n}")).copied()).collect();
            if let Some(members) = members {
                self.groups.insert(id.clone(), members);
            }
            change["id"] = json!(id);
        }
        Ok(change)
    }

    fn apply_transform_op(
        &mut self,
        doc: &mut CadDocument,
        raw: Value,
        seen: &mut HashSet<Handle>,
        single_edit: bool,
    ) -> Result<(Value, Vec<Handle>, usize), String> {
        let op: Operation = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        let action = Change::resolve(doc, op, seen)?;
        if action.detach_target().is_some() && !single_edit {
            return Err("detach requires a single delete or move operation".into());
        }
        if let Some(h) = action.deletion() {
            super::leaders::unlink(doc, self, h);
        }
        if let Some(h) = action.modifies_original() {
            self.modified.insert(h);
            *self.touch_counts.entry(h).or_insert(0) += 1;
            if let Some(sim) = action.similarity() {
                self.similarities.insert(h, sim);
            } else {
                self.similarities.remove(&h);
            }
        }
        let (result, outcome) = action.apply(doc)?;
        let (outputs, existing) = match outcome {
            Outcome::InPlace(h) => (vec![h], 1),
            Outcome::Copied { source, new } => {
                self.record_lineage(Op::Copy, &[source], &[new]);
                (vec![new], 0)
            }
            Outcome::Deleted(h) => {
                self.deleted.insert(h);
                self.record_lineage(Op::Delete, &[h], &[]);
                (vec![], 0)
            }
        };
        self.actions.push(action);
        Ok((result, outputs, existing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(id: &str, min: f64, max: f64) -> Value {
        json!({"op": "add", "id": id, "type": "polyline", "layer": "0", "closed": true,
            "points": [[min, min], [max, min], [max, max], [min, max]]})
    }

    fn hatch(id: &str, holes: &[&str]) -> Value {
        json!({"op": "add", "id": id, "type": "hatch", "layer": "0", "associative": true,
            "pattern": "ANSI31", "refs": ["outer"], "hole_refs": holes})
    }

    fn shift(id: &str, etype: &str, dx: f64) -> Value {
        json!({"op": "move", "ref": id, "etype": etype, "delta": [dx, 0]})
    }

    fn run(ops: &[Value]) -> Result<(CadDocument, Batch), String> {
        let mut doc = CadDocument::new();
        let mut batch = Batch::new();
        batch.run(&mut doc, ops.to_vec(), false)?;
        Ok((doc, batch))
    }

    fn entity(doc: &CadDocument, batch: &Batch, id: &str) -> EntityType {
        doc.get_entity(batch.reference(id).unwrap()).unwrap().clone()
    }

    #[test]
    fn lineage_records_actual_outputs_and_keeps_retired_intermediate_handles() {
        let (_, batch) = run(&[
            json!({"op":"add","id":"wall","type":"line","layer":"0","from":[0,0],"to":[100,0]}),
            json!({"op":"copy","id":"duplicate","ref":"wall","etype":"LINE","delta":[0,20]}),
            json!({"op":"break","id":"halves","ref":"duplicate","at":[30,20]}),
            json!({"op":"join","id":"merged","refs":["halves.0","halves.1"]}),
            json!({"op":"array","id":"row","ref":"wall","rows":1,"cols":3,"spacing":[120,0]}),
            json!({"op":"mirror","id":"images","refs":["row.1","row.2"],"axis":[[0,0],[0,1]]}),
            json!({"op":"mirror","refs":["images.0"],"axis":[[0,0],[0,1]],"keep_source":false}),
            shift("images.1", "LINE", 5.),
            json!({"op":"delete","ref":"row.2","etype":"LINE"}),
        ]).unwrap();
        let h = |id| batch.reference(id).unwrap().value();
        let (a, b, c) = (h("wall"), h("duplicate"), h("halves.1"));
        let (d, e) = (h("row.1"), h("row.2"));
        assert_eq!(b, h("halves.0"));
        assert_eq!(serde_json::to_value(&batch.lineage).unwrap(), json!([
            {"op":"add","inputs":[],"outputs":[a]},
            {"op":"copy","inputs":[a],"outputs":[b]},
            {"op":"break","inputs":[b],"outputs":[b,c]},
            {"op":"join","inputs":[b,c],"outputs":[h("merged")]},
            {"op":"array","inputs":[a],"outputs":[d,e]},
            {"op":"mirror","inputs":[d],"outputs":[h("images.0")]},
            {"op":"mirror","inputs":[e],"outputs":[h("images.1")]},
            {"op":"delete","inputs":[e],"outputs":[]}
        ]));
    }

    #[test]
    fn lineage_trim_records_only_a_split_and_rollback_drops_failed_copy() {
        let (mut doc, mut batch) = run(&[
            json!({"op":"add","id":"wall","type":"line","layer":"0","from":[0,0],"to":[100,0]}),
            json!({"op":"add","id":"left","type":"line","layer":"0","from":[20,-10],"to":[20,10]}),
            json!({"op":"add","id":"right","type":"line","layer":"0","from":[80,-10],"to":[80,10]}),
            json!({"op":"offset","id":"parallel","ref":"wall","distance":3,"side":"left"}),
            json!({"op":"trim","ref":"wall","against":["left"],"pick":[5,0]}),
            json!({"op":"trim","id":"pieces","ref":"parallel","against":["left","right"],"pick":[50,3]}),
        ]).unwrap();
        let h = |id| batch.reference(id).unwrap().value();
        let (a, b, c) = (h("wall"), h("parallel"), h("pieces.1"));
        assert_eq!(serde_json::to_value(&batch.lineage[3..]).unwrap(), json!([
            {"op":"offset","inputs":[a],"outputs":[b]},
            {"op":"trim","inputs":[b],"outputs":[b,c]}
        ]));
        let bad = json!({"op":"copy","id":"wall","ref":"right","etype":"LINE","delta":[10,0]});
        let err = batch.run(&mut doc, vec![bad], false).unwrap_err();
        assert!(err.contains("duplicate id"), "{err}");
        assert_eq!(batch.lineage.len(), 5);
    }

    #[test]
    fn new_hatch_follows_like_a_saved_one() {
        let add = [outline("outer", 0., 100.), outline("hole", 30., 70.), hatch("fill", &["hole"])];
        for change in [
            json!({"op": "move", "delta": [50, 0]}),
            json!({"op": "rotate", "center": [10, 20], "angle_deg": 30}),
            json!({"op": "scale", "center": [10, 20], "factor": 2}),
        ] {
            let on = |key: &str, value: String| {
                let mut op = change.clone();
                op["etype"] = json!("LWPOLYLINE");
                op[key] = json!(value);
                op
            };
            let mut ops = add.to_vec();
            ops.extend([on("ref", "outer".into()), on("ref", "hole".into())]);
            let (one_edit, batch) = run(&ops).unwrap();

            let (saved, first) = run(&add).unwrap();
            let mut two_edits = saved.clone();
            let mut second = Batch::new();
            let later = ["outer", "hole"]
                .map(|id| on("handle_hex", hex(first.reference(id).unwrap())))
                .to_vec();
            second.run(&mut two_edits, later, true).unwrap();
            super::super::associative::reconcile_and_propagate(&saved, &mut two_edits, &mut second, true)
                .unwrap();

            let fill = entity(&one_edit, &batch, "fill");
            assert_ne!(fill, entity(&saved, &first, "fill"), "{change}");
            assert_eq!(fill, entity(&two_edits, &first, "fill"), "{change}");
        }
    }

    #[test]
    fn new_hatch_follows_only_moves_made_after_it() {
        let (doc, batch) = run(&[
            outline("outer", 0., 100.),
            hatch("before", &[]),
            shift("outer", "LWPOLYLINE", 50.),
            hatch("after", &[]),
        ])
        .unwrap();
        let (before, after) = (entity(&doc, &batch, "before"), entity(&doc, &batch, "after"));
        let (EntityType::Hatch(before), EntityType::Hatch(after)) = (before, after) else {
            panic!("expected hatches");
        };
        assert_eq!(before.paths[0].edges, after.paths[0].edges);
    }

    #[test]
    fn new_hatch_moved_together_with_its_outline_is_not_moved_twice() {
        let both = |dx| {
            run(&[
                outline("outer", 0., 100.),
                hatch("fill", &[]),
                shift("outer", "LWPOLYLINE", 50.),
                shift("fill", "HATCH", dx),
            ])
        };
        let (doc, batch) = both(50.).unwrap();
        let (alone, other) =
            run(&[outline("outer", 0., 100.), hatch("fill", &[]), shift("outer", "LWPOLYLINE", 50.)])
                .unwrap();
        assert_eq!(entity(&doc, &batch, "fill"), entity(&alone, &other, "fill"));
        let err = both(20.).err().expect("different moves");
        assert!(err.contains("conflicts with its boundary transform"), "{err}");
    }

    #[test]
    fn new_hatch_refuses_a_partial_move() {
        let add = [outline("outer", 0., 100.), outline("hole", 30., 70.), hatch("fill", &["hole"])];
        for moves in [
            vec![shift("outer", "LWPOLYLINE", 50.)],
            vec![shift("outer", "LWPOLYLINE", 50.), shift("hole", "LWPOLYLINE", 20.)],
            vec![shift("fill", "HATCH", 50.)],
        ] {
            let ops: Vec<_> = add.iter().cloned().chain(moves).collect();
            let err = run(&ops).err().expect("partial move");
            assert!(err.contains("requires the same transform on all 2 boundary handles"), "{err}");
        }
    }

    fn mark(id: &str, center: [f64; 2], radius: f64, size: f64) -> Value {
        json!({"op": "add", "id": id, "type": "center_mark", "layer": "0",
            "center": center, "radius": radius, "size": size})
    }

    fn lines(doc: &CadDocument) -> Vec<[f64; 4]> {
        doc.entities()
            .filter_map(|e| match e {
                EntityType::Line(l) => Some([l.start.x, l.start.y, l.end.x, l.end.y]),
                _ => None,
            })
            .collect()
    }

    fn line(id: &str) -> Value {
        json!({"op": "add", "id": id, "type": "line", "layer": "0", "from": [0, 0], "to": [1, 0]})
    }

    #[test]
    fn a_center_mark_id_names_the_mark_and_each_of_its_lines() {
        let (doc, batch) = run(&[
            mark("cm", [0., 0.], 10., -1.),
            mark("small", [50., 0.], 10., 1.),
            // No room for center lines when the radius is not larger than the mark.
            mark("tight", [100., 0.], 10., -10.),
        ])
        .unwrap();
        let parts: Vec<Handle> = (0..6).map(|n| batch.reference(&format!("cm.{n}")).unwrap()).collect();
        assert_eq!(parts.iter().collect::<HashSet<_>>().len(), 6);
        assert!(parts.iter().all(|h| matches!(doc.get_entity(*h), Some(EntityType::Line(_)))));
        assert_eq!(batch.references("cm").unwrap(), parts);
        assert_eq!(batch.references("cm.4").unwrap(), [parts[4]]);
        assert_eq!(batch.references("small").unwrap().len(), 2);
        assert_eq!(batch.references("tight").unwrap().len(), 2);
        for (key, message) in [
            ("cm", "cm names 6 objects; use cm.0 to cm.5"),
            ("small", "small names 2 objects; use small.0 to small.1"),
            ("cm.6", "unknown or forward reference cm.6"),
            ("tight.2", "unknown or forward reference tight.2"),
        ] {
            let err = batch.reference(key).unwrap_err();
            assert!(err.contains(message), "{key}: {err}");
        }
        // The receipt and the list of new objects give every line and its name.
        let receipt = &batch.changes[0];
        assert_eq!(receipt["handle_hex"], json!(hex(parts[0])));
        assert_eq!(receipt["id"], "cm");
        assert_eq!(receipt["handles"], json!(parts.iter().map(|h| hex(*h)).collect::<Vec<_>>()));
        assert_eq!(receipt["ids"], json!((0..6).map(|n| format!("cm.{n}")).collect::<Vec<_>>()));
        let rows = batch.entities(&doc);
        let ids: Vec<&str> = rows.as_array().unwrap().iter().filter_map(|r| r["id"].as_str()).collect();
        let expected = ["cm.0", "cm.1", "cm.2", "cm.3", "cm.4", "cm.5", "small.0", "small.1", "tight.0", "tight.1"];
        assert_eq!(ids, expected);
        assert_eq!(batch.lineage.len(), 10, "one add per line");

        // One object, or a mark with no id, keeps the plain receipt.
        let (_, plain) = run(&[line("wall"), json!({"op": "add", "type": "center_mark", "layer": "0", "center": [0, 0], "size": 1})])
            .unwrap();
        let wall = hex(plain.reference("wall").unwrap());
        assert_eq!(plain.changes[0], json!({"op": "add", "handle_hex": wall, "id": "wall"}));
        assert!(plain.changes[1].get("ids").is_none(), "{}", plain.changes[1]);
        assert_eq!(plain.changes[1]["handles"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn an_operation_on_a_center_mark_reaches_every_line() {
        let original = lines(&run(&[mark("cm", [0., 0.], 10., -1.)]).unwrap().0);
        assert_eq!(original.len(), 6);
        let (doc, batch) = run(&[
            mark("cm", [0., 0.], 10., -1.),
            json!({"op": "copy", "id": "up", "ref": "cm", "etype": "LINE", "delta": [0, 100]}),
            shift("up", "LINE", 5.),
        ])
        .unwrap();
        let now = lines(&doc);
        assert_eq!(now.len(), 12, "{now:?}");
        let moved = original.iter().map(|[a, b, c, d]| [a + 5., b + 100., c + 5., d + 100.]);
        for l in original.iter().copied().chain(moved) {
            assert!(now.contains(&l), "{l:?} in {now:?}");
        }
        // The copy of a group is a group, named member by member.
        assert_eq!(batch.references("up").unwrap().len(), 6);
        assert_eq!(batch.changes[1]["id"], "up");
        assert_eq!(batch.changes[1]["ref"], "cm");
        assert_eq!(batch.changes[1]["parts"].as_array().map(Vec::len), Some(6));
        assert_eq!(batch.changes[2]["parts"].as_array().map(Vec::len), Some(6));

        // One member is one line.
        let (doc, _) = run(&[mark("cm", [0., 0.], 10., -1.), json!({"op": "delete", "ref": "cm.0", "etype": "LINE"})])
            .unwrap();
        let now = lines(&doc);
        assert_eq!(now.len(), 5, "{now:?}");
        assert!(!now.contains(&[-1., 0., 1., 0.]), "{now:?}");

        // Deleting the group deletes every line, with one lineage event each.
        let (doc, batch) = run(&[mark("cm", [0., 0.], 10., -1.), json!({"op": "delete", "ref": "cm", "etype": "LINE"})])
            .unwrap();
        assert!(lines(&doc).is_empty());
        let events = serde_json::to_value(&batch.lineage).unwrap();
        let deletes = events.as_array().unwrap().iter().filter(|e| e["op"] == "delete").count();
        assert_eq!(deletes, 6);

        // A list of references takes the whole group.
        let (doc, _) = run(&[
            mark("cm", [0., 0.], 10., 1.),
            json!({"op": "mirror", "refs": ["cm"], "axis": [[20, 0], [20, 1]], "keep_source": false}),
        ])
        .unwrap();
        let mut ends: Vec<[f64; 4]> = lines(&doc);
        ends.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(ends.len(), 2);
        assert!(ends.iter().flatten().step_by(2).all(|x| (39.0..=41.0).contains(x)), "{ends:?}");
    }

    #[test]
    fn a_center_mark_id_is_one_name_and_one_target_is_refused() {
        for (ops, message) in [
            (vec![mark("cm", [0., 0.], 10., -1.), line("cm")], "duplicate id cm"),
            (vec![mark("cm", [0., 0.], 10., -1.), line("cm.3")], "duplicate id cm.3"),
            (vec![line("cm.1"), mark("cm", [0., 0.], 10., -1.)], "duplicate id cm.1"),
            (vec![line("cm"), mark("cm", [0., 0.], 10., 1.)], "duplicate id cm"),
            (vec![mark("cm", [0., 0.], 10., 1.), mark("cm", [9., 0.], 10., 1.)], "duplicate id cm"),
            (
                vec![mark("cm", [0., 0.], 10., -1.), json!({"op": "add", "type": "center_mark", "layer": "0", "of": "cm", "size": 1})],
                "cm names 6 objects",
            ),
            (
                vec![
                    mark("cm", [0., 0.], 10., -1.),
                    mark("cm2", [0., 0.], 10., 1.),
                    json!({"op": "copy", "id": "cm2", "ref": "cm", "etype": "LINE", "delta": [0, 1]}),
                ],
                "duplicate id cm2",
            ),
            (
                vec![mark("cm", [0., 0.], 10., -1.), json!({"op": "delete", "id": "gone", "ref": "cm", "etype": "LINE"})],
                "cannot name a deleted object",
            ),
        ] {
            let err = run(&ops).err().unwrap_or_else(|| panic!("accepted: {ops:?}"));
            assert!(err.contains(message), "{message}: {err}");
        }
    }
}
