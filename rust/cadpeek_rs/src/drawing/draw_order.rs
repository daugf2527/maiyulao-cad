//! Change which Model objects are drawn first, through the block's SORTENTSTABLE.
//!
//! The table gives each object a sort key, and the lowest key is drawn first. The keys written here
//! are the objects' own handles, dealt out again in the new order. They stay unique, and an object
//! added later has a higher handle than all of them, so it is still drawn on top.
use super::batch::{hex, Batch};
use acadrust::{
    objects::{Dictionary, ObjectType, SortEntitiesTable},
    CadDocument, Handle,
};
use cad_kernel::sort_order::SortOrderIndex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Back,
    Front,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DrawOrder {
    #[serde(rename = "op")]
    _op: String,
    #[serde(alias = "refs")]
    handles: Vec<String>,
    to: Option<Side>,
    below: Option<Vec<String>>,
}

fn model(doc: &CadDocument) -> Result<Handle, String> {
    Ok(doc.block_records.get("*Model_Space").ok_or("missing Model")?.handle)
}

/// Model objects from the first drawn to the last.
fn current(doc: &CadDocument) -> Result<Vec<Handle>, String> {
    let block = doc.block_records.get("*Model_Space").ok_or("missing Model")?;
    let mut order = SortOrderIndex::build(doc).ordered_handles(block.handle, &block.entity_handles);
    order.retain(|&h| doc.get_entity(h).is_some());
    Ok(order)
}

/// Resolve handles or earlier ids to distinct objects of `order`.
fn resolve(
    doc: &CadDocument,
    batch: &Batch,
    order: &[Handle],
    keys: &[String],
) -> Result<HashSet<Handle>, String> {
    if keys.is_empty() {
        return Err("draw_order requires at least one object".into());
    }
    let mut found = HashSet::new();
    for key in keys {
        let h = batch.source(doc, key)?.common().handle;
        if !found.insert(h) {
            return Err(format!("duplicate object {key}"));
        }
    }
    // Model also owns its BLOCK and ENDBLK records, which are never drawn.
    if order.iter().filter(|h| found.contains(h)).count() != found.len() {
        return Err("draw_order requires objects that are drawn in Model".into());
    }
    Ok(found)
}

pub(super) fn apply(doc: &mut CadDocument, batch: &mut Batch, raw: Value) -> Result<Value, String> {
    let cmd: DrawOrder = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    let before = current(doc)?;
    let moved = resolve(doc, batch, &before, &cmd.handles)?;
    for &h in &moved {
        let layer = &doc.get_entity(h).ok_or("missing object")?.common().layer;
        if doc.layers.get(layer).is_none_or(|l| l.is_locked()) {
            return Err(format!("locked or missing layer {layer}"));
        }
    }
    let (picked, mut order): (Vec<_>, Vec<_>) = before.iter().partition(|h| moved.contains(h));
    let at = match (cmd.to, cmd.below) {
        (Some(Side::Back), None) => 0,
        (Some(Side::Front), None) => order.len(),
        (None, Some(keys)) => {
            let above = resolve(doc, batch, &before, &keys)?;
            if !above.is_disjoint(&moved) {
                return Err("an object cannot be placed below itself".into());
            }
            order.iter().position(|h| above.contains(h)).ok_or("missing object in below")?
        }
        _ => return Err("draw_order requires either to or below".into()),
    };
    order.splice(at..at, picked);
    let changed = order != before;
    if changed {
        write(doc, &order)?;
        batch.reordered.extend(&moved);
    }
    let handles: Vec<_> = before.into_iter().filter(|h| moved.contains(h)).map(hex).collect();
    Ok(json!({"op":"draw_order","handles":handles,"changed":changed}))
}

/// List the objects added after the last `draw_order` too. The DXF writer gives every object of the
/// block a new key, but reserves handles only for the listed ones. Without the others, the next edit
/// would give new objects handles below existing keys, and draw them under older objects.
pub(super) fn finish(doc: &mut CadDocument, batch: &Batch) -> Result<(), String> {
    if batch.reordered.is_empty() {
        return Ok(());
    }
    let order = current(doc)?;
    write(doc, &order)
}

fn write(doc: &mut CadDocument, order: &[Handle]) -> Result<(), String> {
    let block = model(doc)?;
    let id = table(doc, block)?;
    let Some(ObjectType::SortEntitiesTable(table)) = doc.objects.get_mut(&id) else {
        return Err("missing draw order table".into());
    };
    let mut keys = order.to_vec();
    keys.sort_unstable();
    table.block_owner_handle = block;
    // The DXF groups the table was read with describe the old order.
    table.raw_dxf_codes = None;
    table.clear();
    for (&h, key) in order.iter().zip(keys) {
        table.add_entry(h, key);
    }
    Ok(())
}

/// The draw order table of `block`, created with its extension dictionary when there is none.
fn table(doc: &mut CadDocument, block: Handle) -> Result<Handle, String> {
    let key = SortEntitiesTable::DICTIONARY_KEY;
    let dictionary = doc.extension_dictionary_handle(block);
    let linked = match dictionary.map(|h| doc.objects.get(&h)) {
        None => None,
        Some(Some(ObjectType::Dictionary(d))) => {
            d.entries.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, h)| *h)
        }
        Some(_) => return Err("unreadable extension dictionary of Model".into()),
    };
    let used = SortOrderIndex::build(doc).get(block).map(|t| t.handle);
    match (linked, used) {
        (Some(a), Some(b)) if a == b => return Ok(a),
        (None, None) => {}
        // Changing one of two tables could leave a program that reads the other in the old order.
        _ => return Err("ambiguous or damaged draw order table of Model".into()),
    }
    let owner = match dictionary {
        Some(h) => h,
        None => {
            let h = doc.allocate_handle();
            let mut d = Dictionary::new();
            d.handle = h;
            d.owner = block;
            d.hard_owner = true;
            doc.objects.insert(h, ObjectType::Dictionary(d));
            h
        }
    };
    let h = doc.allocate_handle();
    let mut table = SortEntitiesTable::for_block(block);
    table.handle = h;
    table.owner_handle = owner;
    doc.objects.insert(h, ObjectType::SortEntitiesTable(table));
    if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&owner) {
        d.add_entry(key, h);
    }
    Ok(h)
}

/// The fidelity guards do not compare the entries of a draw order table, so compare the result:
/// the order in which the saved file draws the Model objects.
pub(super) fn verify(
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), String> {
    if batch.reordered.is_empty() {
        return Ok(());
    }
    let mut expected = current(working)?;
    let saved = current(read)?;
    // A lossy edit reports the objects it leaves out on its own.
    let kept: HashSet<_> = saved.iter().copied().collect();
    expected.retain(|h| kept.contains(h));
    if expected != saved {
        return Err("LOSSY_WRITE_REFUSED: draw order was not saved".into());
    }
    let block = model(read)?;
    let index = SortOrderIndex::build(read);
    let table = index.get(block).ok_or("LOSSY_WRITE_REFUSED: draw order table was not saved")?;
    let linked = read.extension_dictionary_handle(block).and_then(|h| match read.objects.get(&h) {
        Some(ObjectType::Dictionary(d)) => d.get(SortEntitiesTable::DICTIONARY_KEY),
        _ => None,
    });
    if linked != Some(table.handle) {
        return Err("LOSSY_WRITE_REFUSED: draw order table is not linked".into());
    }
    // The next new object takes this handle as its key and must be drawn on top.
    let next = read.next_handle().max(read.header.handle_seed);
    if table.entries().any(|e| e.sort_handle.value() >= next) {
        return Err("LOSSY_WRITE_REFUSED: draw order leaves no room for new objects".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: &str) -> Value {
        json!({"op":"add","id":id,"type":"line","layer":"0","from":[0,0],"to":[1,1]})
    }

    fn drawing() -> (CadDocument, Batch) {
        let mut doc = CadDocument::new();
        let mut batch = Batch::new();
        batch.run(&mut doc, ["a", "b", "c", "d"].map(line).to_vec(), true).unwrap();
        (doc, batch)
    }

    fn names(doc: &CadDocument, batch: &Batch) -> String {
        let ids: Vec<_> =
            ["a", "b", "c", "d", "e"].iter().map(|id| (*id, batch.reference(id).ok())).collect();
        let name = |h: &Handle| ids.iter().find(|(_, x)| *x == Some(*h)).unwrap().0;
        current(doc).unwrap().iter().map(name).collect()
    }

    fn order(mut op: Value) -> Value {
        op["op"] = json!("draw_order");
        op
    }

    #[test]
    fn moves_objects_and_keeps_their_order() {
        for (op, expected) in [
            (json!({"refs":["d"],"to":"back"}), "dabc"),
            (json!({"refs":["a"],"to":"front"}), "bcda"),
            (json!({"refs":["d","b"],"to":"back"}), "bdac"),
            (json!({"refs":["c","a"],"to":"front"}), "bdac"),
            (json!({"refs":["d"],"below":["b"]}), "adbc"),
            (json!({"refs":["d"],"below":["c","b"]}), "adbc"),
            (json!({"refs":["a"],"below":["d"]}), "bcad"),
        ] {
            let (mut doc, mut batch) = drawing();
            batch.run(&mut doc, vec![order(op.clone()), line("e")], true).unwrap();
            assert_eq!(names(&doc, &batch), format!("{expected}e"), "{op}");
        }
    }

    #[test]
    fn repeated_and_opposite_moves_use_one_table() {
        let (mut doc, mut batch) = drawing();
        let back = order(json!({"refs":["d"],"to":"back"}));
        batch.run(&mut doc, vec![back.clone(), back], true).unwrap();
        let changed: Vec<_> = batch.changes[4..].iter().map(|c| c["changed"].clone()).collect();
        assert_eq!(changed, [json!(true), json!(false)]);
        batch.run(&mut doc, vec![order(json!({"refs":["d"],"to":"front"}))], true).unwrap();
        assert_eq!(names(&doc, &batch), "abcd");
        let tables = doc.objects.values().filter(|o| matches!(o, ObjectType::SortEntitiesTable(_)));
        assert_eq!(tables.count(), 1);
    }

    #[test]
    fn a_lost_order_is_refused() {
        let (mut doc, mut batch) = drawing();
        batch.run(&mut doc, vec![order(json!({"refs":["d"],"to":"back"}))], true).unwrap();
        assert!(verify(&doc, &doc, &batch).is_ok());
        let mut read = doc.clone();
        read.objects.retain(|_, o| !matches!(o, ObjectType::SortEntitiesTable(_)));
        assert!(verify(&doc, &read, &batch).unwrap_err().contains("LOSSY_WRITE_REFUSED"));
    }

    #[test]
    fn a_second_table_is_refused() {
        let (mut doc, mut batch) = drawing();
        batch.run(&mut doc, vec![order(json!({"refs":["d"],"to":"back"}))], true).unwrap();
        let block = model(&doc).unwrap();
        let mut other = SortEntitiesTable::for_block(block);
        other.handle = doc.allocate_handle();
        other.add_entry(batch.reference("a").unwrap(), Handle::new(1));
        doc.objects.insert(other.handle, ObjectType::SortEntitiesTable(other));
        let err = batch.run(&mut doc, vec![order(json!({"refs":["b"],"to":"back"}))], true);
        assert!(err.unwrap_err().contains("ambiguous or damaged draw order table"));
    }
}
