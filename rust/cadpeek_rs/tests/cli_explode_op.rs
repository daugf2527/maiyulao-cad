#![cfg(feature = "cli")]
use acadrust::{
    entities::{AttributeEntity, Insert, Line},
    tables::BlockRecord,
    CadDocument, DwgReader, DwgWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;

fn edit_dwg(src: &Path, out: &Path, op: Value) -> Result<Value, String> {
    let ver = _rust_core::scene_ir::drawing_snapshot_version(src).unwrap();
    _rust_core::drawing::edit(
        src.to_str().unwrap(),
        &json!({"snapshot_version": ver, "operations": [op]}),
        out.to_str().unwrap(),
    )
}

#[test]
fn explode_lwpolyline_and_insert_with_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("explode_src.dwg");
    _rust_core::drawing::create(
        &json!({
            "units": "mm",
            "blocks": [
                {
                    "name": "FRAME",
                    "entities": [
                        {"type":"line","layer":"0","from":[0,0],"to":[20,0]},
                        {"type":"line","layer":"0","from":[20,0],"to":[20,10]}
                    ]
                }
            ],
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"points":[[0,0],[100,0],[100,50],[0,50]]},
                {"type":"insert","layer":"0","block":"FRAME","at":[50,60]}
            ]
        }),
        src.to_str().unwrap(),
    )
    .expect("create explode fixture");

    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let poly_h = doc0.entities().find(|e| matches!(e, EntityType::LwPolyline(_))).unwrap().common().handle;
    let ins_h = doc0.entities().find(|e| cad_kernel::as_insert(e).is_some()).unwrap().common().handle;

    // 1. Explode closed LWPOLYLINE -> 4 LINE entities, old handle removed.
    let out_poly = dir.path().join("poly_exploded.dwg");
    let res1 = edit_dwg(
        &src,
        &out_poly,
        json!({"op":"explode","handle_hex":format!("{:X}", poly_h.value())}),
    )
    .expect("explode LWPOLYLINE");
    assert_eq!(res1["changes"][0]["removed_handles"], json!([format!("{:X}", poly_h.value())]));
    assert_eq!(res1["changes"][0]["result_handles"].as_array().unwrap().len(), 4);
    let doc1 = DwgReader::from_file(&out_poly).unwrap().read().unwrap();
    let ms1 = doc1.block_records.get("*Model_Space").unwrap().handle;
    assert!(doc1.get_entity(poly_h).is_none());
    assert_eq!(
        doc1.entities().filter(|e| e.common().owner_handle == ms1 && matches!(e, EntityType::Line(_))).count(),
        4
    );

    // 2. Explode INSERT -> 2 translated LINE entities.
    let out_ins = dir.path().join("ins_exploded.dwg");
    let res2 = edit_dwg(
        &out_poly,
        &out_ins,
        json!({"op":"explode","handle_hex":format!("{:X}", ins_h.value())}),
    )
    .expect("explode INSERT");
    assert_eq!(res2["changes"][0]["result_handles"].as_array().unwrap().len(), 2);
    assert_eq!(res2["changes"][0]["attributes_lost"], false);
    let doc2 = DwgReader::from_file(&out_ins).unwrap().read().unwrap();
    let ms2 = doc2.block_records.get("*Model_Space").unwrap().handle;
    assert!(doc2.get_entity(ins_h).is_none());
    assert_eq!(
        doc2.entities().filter(|e| e.common().owner_handle == ms2 && matches!(e, EntityType::Line(_))).count(),
        6
    );

    // 3. Explode INSERT with attribute reports lost_attributes.
    let attr_src = dir.path().join("attr_src.dwg");
    let mut adoc = CadDocument::new();
    let mut br = BlockRecord::new("TAGGED");
    br.handle = adoc.allocate_handle();
    let l_h = adoc.add_entity(EntityType::Line(Line::from_points(Vector3::ZERO, Vector3::new(10.0, 0.0, 0.0)))).unwrap();
    br.entity_handles.push(l_h);
    adoc.block_records.add(br).unwrap();
    let mut ins = Insert::new("TAGGED", Vector3::new(5.0, 5.0, 0.0));
    let mut attr = AttributeEntity::new("ID".to_owned(), "A-101".to_owned());
    attr.common.handle = adoc.allocate_handle();
    ins.attributes.push(attr);
    let tagged_h = adoc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    DwgWriter::write_to_file(&attr_src, &adoc).unwrap();

    let out_attr = dir.path().join("attr_out.dwg");
    let res3 = edit_dwg(
        &attr_src,
        &out_attr,
        json!({"op":"explode","handle_hex":format!("{:X}", tagged_h.value())}),
    )
    .expect("explode attributed INSERT");
    assert_eq!(res3["changes"][0]["attributes_lost"], true, "{res3}");
    assert_eq!(res3["changes"][0]["lost_attributes"][0]["tag"], "ID");
    assert_eq!(res3["changes"][0]["lost_attributes"][0]["value"], "A-101");
}

#[test]
fn explode_refuses_minsert_non_explodable_and_xref() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("blocked_blocks.dwg");
    let mut doc = CadDocument::new();

    let add_blk = |doc: &mut CadDocument, name: &str, explodable: bool, is_xref: bool| {
        let mut br = BlockRecord::new(name);
        br.handle = doc.allocate_handle();
        br.explodable = explodable;
        br.flags.is_xref = is_xref;
        let l = doc.add_entity(EntityType::Line(Line::from_points(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0)))).unwrap();
        br.entity_handles.push(l);
        doc.block_records.add(br).unwrap();
    };
    add_blk(&mut doc, "OKBLK", true, false);
    add_blk(&mut doc, "LOCKBLK", false, false);
    add_blk(&mut doc, "XREFBLK", true, true);

    let mut minsert = Insert::new("OKBLK", Vector3::ZERO);
    minsert.row_count = 2;
    minsert.column_count = 2;
    let m_h = doc.add_entity(EntityType::Insert(Box::new(minsert))).unwrap();
    let lock_h = doc.add_entity(EntityType::Insert(Box::new(Insert::new("LOCKBLK", Vector3::ZERO)))).unwrap();
    let xref_h = doc.add_entity(EntityType::Insert(Box::new(Insert::new("XREFBLK", Vector3::ZERO)))).unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();

    for (label, h) in [("minsert", m_h), ("non_explodable", lock_h), ("xref", xref_h)] {
        let out = dir.path().join(format!("{label}.dwg"));
        let err = edit_dwg(&src, &out, json!({"op":"explode","handle_hex":format!("{:X}", h.value())}));
        assert!(err.is_err(), "{label} should be refused: {err:?}");
        assert!(!out.exists(), "{label} must not write output");
    }
    let _ = Handle::NULL;
}
