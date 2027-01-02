#![cfg(feature = "cli")]

use acadrust::{
    entities::{Insert, Line},
    objects::ObjectType,
    tables::BlockRecord,
    CadDocument, DwgReader, DwgWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};

fn sample(populated: bool) -> (tempfile::TempDir, Handle, Handle) {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let mut part = BlockRecord::new("PART");
    part.handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 5., 2., 0.);
    line.common.owner_handle = part.handle;
    doc.block_records.add(part).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    let insert = Insert::new("PART", Vector3::new(10., 20., 0.))
        .with_scale(2., 3., 1.)
        .with_rotation(1.);
    let owner = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let child = doc.ensure_extension_dictionary(owner);
    if populated {
        doc.ensure_xrecord(owner, "CUSTOM");
    }
    DwgWriter::write_to_file(dir.path().join("source.dwg"), &doc).unwrap();
    (dir, owner, child)
}

fn edit(dir: &std::path::Path, owner: Handle, action: &str) -> Result<Value, String> {
    let path = dir.join("source.dwg");
    let version = _rust_core::scene_ir::drawing_snapshot_version(&path).unwrap();
    let mut op = json!({"op":action,"handle_hex":format!("{:X}",owner.value()),"block":"PART"});
    if action != "move_insert" {
        op["etype"] = json!("INSERT");
    }
    if action != "delete" {
        op["delta"] = json!([12, -7]);
    }
    let spec = json!({"snapshot_version":version,"operations":[op]});
    _rust_core::drawing::edit(
        path.to_str().unwrap(),
        &spec,
        dir.join("out.dwg").to_str().unwrap(),
    )
}

#[test]
fn in_place_move_preserves_the_empty_dictionary_and_its_owner() {
    let (dir, owner, id) = sample(false);
    let read = |name: &str| {
        DwgReader::from_file(dir.path().join(name))
            .unwrap()
            .read()
            .unwrap()
    };
    let before = read("source.dwg");
    let Some(ObjectType::Dictionary(original)) = before.objects.get(&id) else {
        panic!("missing source dictionary")
    };
    assert!(original.entries.is_empty() && original.hard_owner);
    assert_eq!(original.owner, owner);
    assert_eq!(
        edit(dir.path(), owner, "move_insert").unwrap()["readback_verified"],
        true
    );
    let after = read("out.dwg");
    let Some(ObjectType::Dictionary(saved)) = after.objects.get(&id) else {
        panic!("lost dictionary")
    };
    assert_eq!(original, saved);
    let entity = after.get_entity(owner).unwrap();
    assert_eq!(entity.common().xdictionary_handle, Some(id));
    let ins = cad_kernel::as_insert(entity).unwrap();
    assert_eq!(ins.insert_point, Vector3::new(22., 13., 0.));
    assert_eq!((ins.x_scale(), ins.y_scale(), ins.rotation), (2., 3., 1.));
}

#[test]
fn populated_dictionary_stays_protected() {
    let (dir, owner, _) = sample(true);
    let err = edit(dir.path(), owner, "move_insert").unwrap_err();
    assert!(err.contains("protected extension dictionary"), "{err}");
    assert!(!dir.path().join("out.dwg").exists());
}

#[test]
fn copy_and_delete_may_not_share_or_orphan_an_empty_dictionary() {
    let (dir, owner, _) = sample(false);
    for action in ["copy", "delete"] {
        let err = edit(dir.path(), owner, action).unwrap_err();
        assert!(err.contains("protected extension dictionary"), "{err}");
        assert!(!dir.path().join("out.dwg").exists());
    }
}
