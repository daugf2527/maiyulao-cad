//! Model and the sheets (paper space). An object is on a layout when the block
//! record of that layout owns it. Objects inside other blocks are not.
use super::batch::{handle, Batch};
use acadrust::{
    objects::{Layout, ObjectType},
    tables::BlockRecord,
    CadDocument, EntityType, Handle,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};

fn is_space(b: &BlockRecord) -> bool {
    b.is_model_space() || b.is_paper_space()
}

pub(super) fn model(doc: &CadDocument) -> Option<Handle> {
    doc.block_records.get("*Model_Space").map(|b| b.handle)
}

pub(super) fn is_layout(doc: &CadDocument, h: Handle) -> bool {
    doc.block_records.iter().any(|b| b.handle == h && is_space(b))
}

/// The layout that directly holds `e`, as the handle of its block record.
pub(super) fn of(doc: &CadDocument, e: &EntityType) -> Option<Handle> {
    let owner = e.common().owner_handle;
    // Most objects are on Model, and a drawing can have thousands of blocks.
    (model(doc) == Some(owner) || is_layout(doc, owner)).then_some(owner)
}

fn layout_object(doc: &CadDocument, space: Handle) -> Option<&Layout> {
    doc.objects.values().find_map(|o| match o {
        ObjectType::Layout(l) if l.block_record == space => Some(l.as_ref()),
        _ => None,
    })
}

/// `Model`, or the name on the tab of the sheet.
pub(super) fn name(doc: &CadDocument, space: Handle) -> String {
    if model(doc) == Some(space) {
        return "Model".into();
    }
    match (layout_object(doc, space), doc.block_records.iter().find(|b| b.handle == space)) {
        (Some(l), _) => l.name.clone(),
        (None, Some(b)) => b.name.clone(),
        (None, None) => String::new(),
    }
}

/// Layout names ignore case, as in AutoCAD.
fn find(doc: &CadDocument, wanted: &str) -> Result<Handle, String> {
    if wanted.eq_ignore_ascii_case("Model") {
        return model(doc).ok_or("missing Model".into());
    }
    let key = wanted.to_lowercase();
    let spaces: HashSet<Handle> =
        doc.block_records.iter().filter(|b| b.is_paper_space()).map(|b| b.handle).collect();
    let mut hits = doc.objects.values().filter_map(|o| match o {
        ObjectType::Layout(l) if l.name.to_lowercase() == key => Some(l.block_record),
        _ => None,
    });
    match (hits.next(), hits.next()) {
        (Some(space), None) if spaces.contains(&space) => Ok(space),
        (Some(_), Some(_)) => Err(format!("ambiguous layout {wanted}")),
        _ => Err(format!("unknown layout {wanted}")),
    }
}

/// The layout an operation works on. It comes from the `layout` of `add`, or from
/// the objects that another operation names. An operation cannot mix two layouts:
/// their coordinates have nothing to do with each other.
///
/// `None` means that the named objects are missing or not on a layout. The operation itself
/// refuses those and explains why.
pub(super) fn of_operation(
    doc: &CadDocument,
    batch: &Batch,
    raw: &mut Value,
    editing: bool,
) -> Result<Option<Handle>, String> {
    let item = raw.as_object_mut().ok_or("expected object")?;
    if item.get("op").is_some_and(|op| op == "add") {
        return match item.remove("layout") {
            None => Ok(model(doc)),
            Some(_) if !editing => Err("layout needs an existing drawing".into()),
            Some(v) => find(doc, v.as_str().ok_or("layout must be a name")?).map(Some),
        };
    }
    // `handle_hex` is always a handle. The other keys can also hold the `id` of a new object.
    let target = item.get("handle_hex").and_then(Value::as_str).map(handle);
    let one = item.get("ref").into_iter();
    let many = ["handles", "refs"].into_iter().filter_map(|k| item.get(k)?.as_array()).flatten();
    let named = one.chain(many).filter_map(Value::as_str).map(|key| batch.reference(key));
    let mut space = None;
    for h in target.into_iter().chain(named).flatten() {
        let Some(next) = doc.get_entity(h).and_then(|e| of(doc, e)) else {
            continue;
        };
        check_same(doc, space.unwrap_or(next), next)?;
        space = Some(next);
    }
    Ok(space)
}

pub(super) fn check_same(doc: &CadDocument, a: Handle, b: Handle) -> Result<(), String> {
    if a == b {
        return Ok(());
    }
    let (a, b) = (name(doc, a), name(doc, b));
    Err(format!("one operation cannot use objects of two layouts: {a} and {b}"))
}

/// Handles of the objects directly on Model or on a sheet.
pub(super) fn handles(doc: &CadDocument) -> BTreeSet<Handle> {
    let spaces: HashSet<Handle> =
        doc.block_records.iter().filter(|b| is_space(b)).map(|b| b.handle).collect();
    let on_layout = |e: &&EntityType| spaces.contains(&e.common().owner_handle);
    doc.entities().filter(on_layout).map(|e| e.common().handle).collect()
}

/// The objects that the batch changed, added or removed, by layout. The handle of
/// a removed object is not in `working` any more.
pub(super) fn touched(
    original: &CadDocument,
    working: &CadDocument,
    batch: &Batch,
) -> BTreeMap<Handle, Vec<Handle>> {
    let mut out: BTreeMap<Handle, Vec<Handle>> = BTreeMap::new();
    for h in batch.modified.iter().copied().chain(batch.created_handles()) {
        let found = [working, original].into_iter().find_map(|d| of(d, d.get_entity(h)?));
        if let Some(space) = found {
            out.entry(space).or_default().push(h);
        }
    }
    out
}

/// Refuse a change to a block that existed before. A sheet is also a block: its
/// list may only lose the deleted objects and gain the new ones.
pub(super) fn verify_blocks(
    original: &CadDocument,
    working: &CadDocument,
    batch: &Batch,
    skip: &HashSet<String>,
) -> Result<(), crate::CadError> {
    let created = batch.created_handles();
    for block in original.block_records.iter().filter(|b| !b.is_model_space()) {
        let key = block.name.to_lowercase();
        if skip.contains(&key) || batch.added_blocks.contains(&key) {
            continue;
        }
        if let Some(new_name) = batch.renamed_blocks.get(&key) {
            let mut expected = block.clone();
            expected.name = new_name.clone();
            if working.block_records.get(new_name) != Some(&expected) {
                return Err(crate::CadError::lossy_write_refused(format!(
                    "unintended block edit at {}",
                    block.handle
                )));
            }
            continue;
        }
        let now = working.block_records.get(&block.name);
        let same = now == Some(block)
            || block.is_paper_space()
                && now.is_some_and(|now| {
                    let new = created.iter().copied().filter(|h| {
                        working.get_entity(*h).is_some_and(|e| e.common().owner_handle == block.handle)
                    });
                    let old = block.entity_handles.iter().copied();
                    let kept = old.filter(|h| !batch.deleted.contains(h));
                    let mut expected = block.clone();
                    expected.entity_handles.clone_from(&now.entity_handles);
                    expected == *now && kept.chain(new).eq(now.entity_handles.iter().copied())
                });
        if !same {
            return Err(crate::CadError::lossy_write_refused(format!(
                "unintended block edit at {}",
                block.handle
            )));
        }
    }
    Ok(())
}

/// Grow the saved bounds of each changed sheet. A sheet that never had bounds
/// keeps none, and the CAD program works them out when it opens the sheet.
pub(super) fn expand_extents(
    doc: &mut CadDocument,
    touched: &BTreeMap<Handle, Vec<Handle>>,
) -> Result<(), String> {
    let model = model(doc);
    for (&space, changed) in touched.iter().filter(|(space, _)| Some(**space) != model) {
        let Some([x0, y0, x1, y1]) = super::session::extents_of(doc, changed)? else {
            continue;
        };
        for object in doc.objects.values_mut() {
            let ObjectType::Layout(l) = object else {
                continue;
            };
            let (min, max) = (&mut l.min_extents, &mut l.max_extents);
            if l.block_record == space && min.0 <= max.0 && min.1 <= max.1 {
                (min.0, min.1) = (min.0.min(x0), min.1.min(y0));
                (max.0, max.1) = (max.0.max(x1), max.1.max(y1));
            }
        }
        let header = &mut doc.header;
        let (min, max) = (&mut header.paper_space_extents_min, &mut header.paper_space_extents_max);
        if header.paper_space_block_handle == space && min.x <= max.x && min.y <= max.y {
            (min.x, min.y) = (min.x.min(x0), min.y.min(y0));
            (max.x, max.y) = (max.x.max(x1), max.y.max(y1));
        }
    }
    Ok(())
}

/// Whether the edit changed Model. An edit without a change to any layout counts too.
pub(super) fn changes_model(doc: &CadDocument, touched: &BTreeMap<Handle, Vec<Handle>>) -> bool {
    let Some(model) = doc.block_records.get("*Model_Space") else {
        return false;
    };
    !model.entity_handles.is_empty() && (touched.is_empty() || touched.contains_key(&model.handle))
}

/// The `scope` of the response.
pub(super) fn scope(
    doc: &CadDocument,
    batch: &Batch,
    touched: &BTreeMap<Handle, Vec<Handle>>,
) -> &'static str {
    let model = model(doc);
    if touched.keys().any(|space| Some(*space) != model) {
        "layout_entities"
    } else if batch.changes.len() == batch.actions.len() && batch.actions.iter().all(|op| op.legacy()) {
        "model_insert_only"
    } else {
        "model_entities"
    }
}

/// Ordered layout names directly modified by this edit batch (e.g. `["Model"]`).
pub(super) fn touched_names(
    doc: &CadDocument,
    touched: &BTreeMap<Handle, Vec<Handle>>,
) -> Vec<String> {
    touched.keys().map(|&space| name(doc, space)).collect()
}
