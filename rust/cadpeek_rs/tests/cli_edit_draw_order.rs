#![cfg(feature = "cli")]
//! `annotate --edit` deletes entities that have a place in the draw order (#440).

use acadrust::{
    objects::{Dictionary, ObjectType, SortEntitiesTable},
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, Handle,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("CLI JSON")
}

fn read(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn write(path: &Path, doc: &CadDocument) {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgWriter::write_to_file(path, doc).unwrap();
    } else {
        DxfWriter::new(doc).write_to_file(path).unwrap();
    }
}

/// Entity to sort key, for the table of the model space.
fn draw_order(doc: &CadDocument) -> BTreeMap<Handle, Handle> {
    let model = doc.block_records.get("*Model_Space").unwrap().handle;
    let mut tables = doc.objects.values().filter_map(|o| match o {
        ObjectType::SortEntitiesTable(t) if t.block_owner_handle == model => Some(t),
        _ => None,
    });
    let table = tables.next().expect("draw order table");
    assert!(tables.next().is_none(), "one table for the model space");
    table.entries().map(|e| (e.entity_handle, e.sort_handle)).collect()
}

/// Model entities from back to front. One without an entry is drawn by its own handle.
fn back_to_front(doc: &CadDocument) -> Vec<Handle> {
    let keys = draw_order(doc);
    let mut handles = doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
    handles.sort_by_key(|h| keys.get(h).copied().unwrap_or(*h));
    handles
}

fn delete(src: &Path, handle: Handle, etype: &str, out: &Path) -> Value {
    let hex = format!("{:X}", handle.value());
    let links = run_json(&["query", path_str(src), "--dependencies", &hex, "--json"]);
    let spec = src.with_extension("edit.json");
    let edit = json!({
        "snapshot_version": links["snapshot_version"],
        "operations": [{"op": "delete", "etype": etype, "handle_hex": hex}],
    });
    std::fs::write(&spec, edit.to_string()).unwrap();
    run_json(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(out), "--json"])
}

/// Four lines A, B, C, D, drawn B, D, C, A. C is not in the table. The key of D is the handle
/// of B, as after a swap in the CAD program.
fn drawing_with_draw_order(dir: &Path, ext: &str) -> (PathBuf, [Handle; 4]) {
    let spec = dir.join("create.json");
    let lines: Vec<Value> = (0..4)
        .map(|i| json!({"type": "line", "from": [0, 10 * i], "to": [100, 10 * i]}))
        .collect();
    std::fs::write(&spec, json!({"units": "mm", "entities": lines}).to_string()).unwrap();
    let path = dir.join(format!("plan.{ext}"));
    run_json(&["annotate", "--create", path_str(&spec), "-o", path_str(&path), "--json"]);

    let mut doc = read(&path);
    let model = doc.block_records.get("*Model_Space").unwrap();
    let (block, mut lines) = (model.handle, model.entity_handles.clone());
    lines.sort_unstable();
    let [a, b, c, d]: [Handle; 4] = lines.try_into().unwrap();
    let dictionary = doc.allocate_handle();
    let mut table = SortEntitiesTable::for_block(block);
    table.handle = doc.allocate_handle();
    table.owner_handle = dictionary;
    let hex = |h: Handle| format!("{:X}", h.value());
    let mut codes = vec![
        (5, hex(table.handle)),
        (330, hex(dictionary)),
        (100, SortEntitiesTable::SUBCLASS_MARKER.to_owned()),
        (330, hex(block)),
    ];
    for (entity, key) in [(a, d), (b, a), (d, b)] {
        table.add_entry(entity, key);
        codes.extend([(331, hex(entity)), (5, hex(key))]);
    }
    // Without the groups the DXF writer would list C too.
    table.raw_dxf_codes = Some(codes);
    table.raw_dxf_version = Some(doc.version);
    let mut owner = Dictionary::new();
    owner.handle = dictionary;
    owner.owner = block;
    owner.add_entry(SortEntitiesTable::DICTIONARY_KEY, table.handle);
    doc.objects.insert(dictionary, ObjectType::Dictionary(owner));
    doc.objects.insert(table.handle, ObjectType::SortEntitiesTable(table));
    write(&path, &doc);

    let saved = read(&path);
    assert_eq!(draw_order(&saved), BTreeMap::from([(a, d), (b, a), (d, b)]));
    assert_eq!(back_to_front(&saved), [b, d, c, a]);
    (path, [a, b, c, d])
}

#[test]
fn a_deleted_entity_leaves_the_draw_order_of_the_others_alone() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let (src, [a, b, c, d]) = drawing_with_draw_order(dir.path(), ext);

        let out = dir.path().join(format!("without-b.{ext}"));
        let receipt = delete(&src, b, "LINE", &out);
        assert_eq!(receipt["impact"]["removed"], json!([format!("{:X}", b.value())]));
        assert_eq!(receipt["impact"]["modified"], json!([]), "{ext}");
        let saved = read(&out);
        // The same keys as before, and C is still not listed.
        assert_eq!(draw_order(&saved), BTreeMap::from([(a, d), (d, b)]), "{ext}");
        assert_eq!(back_to_front(&saved), [d, c, a], "{ext}");

        // The output can be edited again, down to an empty table.
        let next = dir.path().join(format!("without-b-d.{ext}"));
        delete(&out, d, "LINE", &next);
        let last = dir.path().join(format!("only-c.{ext}"));
        delete(&next, a, "LINE", &last);
        let saved = read(&last);
        assert!(draw_order(&saved).is_empty(), "{ext}");
        assert_eq!(back_to_front(&saved), [c], "{ext}");
    }
}

/// The drawing and the object named in #440.
#[test]
fn a_text_in_the_draw_order_of_a_real_drawing_can_be_deleted() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("canteen.dwg");
    let fixture = "../../tests/fixtures/public_dwgs/canteen.dwg";
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture), &src).unwrap();
    let text = Handle::new(0x51701);
    let before = read(&src);
    let out = dir.path().join("out.dwg");
    delete(&src, text, "TEXT", &out);
    let after = read(&out);

    assert!(after.get_entity(text).is_none());
    let mut keys = draw_order(&before);
    assert!(keys.remove(&text).is_some());
    assert_eq!(draw_order(&after), keys);
    let mut order = back_to_front(&before);
    order.retain(|h| *h != text);
    assert_eq!(back_to_front(&after), order);
}
