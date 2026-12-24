use super::*;
use acadrust::objects::{AssociativeData, ObjectType};

fn split(h: Handle) -> Value {
    json!({"op":"break","handle_hex":format!("{:X}",h.value()),"id":"parts",
        "at":[40,0],"on_association":"preserve"})
}
fn join() -> Value {
    json!({"op":"join","handles":["parts.0","parts.1"],"on_association":"preserve"})
}
fn cutter(doc: &mut CadDocument, x: f64) -> String {
    let h = doc
        .add_entity(EntityType::Line(Line::from_coords(x, -10., 0., x, 10., 0.)))
        .unwrap();
    format!("{:X}", h.value())
}
fn trim(key: &str) -> Value {
    json!({"op":"trim","ref":"parts.1","against":[key],"pick":[90,0],"on_association":"preserve"})
}
fn read(path: &Path) -> CadDocument {
    DwgReader::from_file(path).unwrap().read().unwrap()
}
fn dimension(doc: &CadDocument, label: Handle, expected: f64) {
    let Some(EntityType::Dimension(dim)) = doc.get_entity(label) else {
        panic!()
    };
    assert_eq!(dim.measurement(), expected);
    assert_eq!(dim.base().actual_measurement, expected);
    let block = doc.block_records.get(&dim.base().block_name).unwrap();
    let text = block
        .entity_handles
        .iter()
        .find_map(|&h| match doc.get_entity(h) {
            Some(EntityType::MText(t)) => Some(t),
            _ => None,
        })
        .unwrap();
    assert_eq!(text.value, format!(r"\A1;{expected:.4}"));
}

#[test]
fn split_trim_join_keeps_only_the_live_endpoint_and_retires_the_child() {
    let (mut d, h, label) = pair();
    let edge = cutter(&mut d, 75.);
    let stop = cutter(&mut d, 100.);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("input.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let original = read(&src);
    let id = original.get_entity(h).unwrap().common().reactors[0];
    let mid = t.path().join("trimmed.dwg");
    let result = edit(&src, &mid, json!([split(h), trim(&edge)])).unwrap();
    let child = half_handle(&result);
    let saved = read(&mid);
    dimension(&saved, label, 75.);
    assert_eq!(saved.get_entity(child).unwrap().common().reactors, [id]);
    let Some(ObjectType::Associative(obj)) = saved.objects.get(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &obj.data else {
        panic!()
    };
    assert_eq!(data.references[1][0].xrefs, [child]);
    let out = t.path().join("merged.dwg");
    let result = edit(&src, &out, json!([split(h), trim(&edge), join()])).unwrap();
    assert_eq!(result["entities"], json!([]));
    assert_eq!(result["impact"]["added"], json!([]));
    assert_eq!(result["impact"]["removed"], json!([]));
    let merged = read(&out);
    assert!(merged.get_entity(half_handle(&result)).is_none());
    assert_eq!(merged.objects.get(&id), original.objects.get(&id));
    dimension(&merged, label, 75.);
    let back = t.path().join("back.dwg");
    let extend =
        json!({"op":"extend","ref":"parts.1","to":stop,"end":"end","on_association":"preserve"});
    let result = edit(&src, &back, json!([split(h), trim(&edge), extend, join()])).unwrap();
    assert_eq!(result["impact"]["modified"], json!([]));
    let restored = read(&back);
    for e in original.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
}
fn half_handle(result: &Value) -> Handle {
    Handle::new(
        u64::from_str_radix(result["changes"][0]["new_handle_hex"].as_str().unwrap(), 16).unwrap(),
    )
}

#[test]
fn split_reconnect_join_rebuilds_the_hatch_and_matches_one_wall_move() {
    let (d, h, fill) = super::relink::rectangle();
    let Some(EntityType::Hatch(f)) = d.get_entity(fill) else {
        panic!()
    };
    let wall = f.paths[0].boundary_handles[0];
    let mut op = move_line(wall, [15., 0.]);
    op["on_association"] = json!("reconnect");
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("input.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let out = t.path().join("result.dwg");
    let simple = t.path().join("simple.dwg");
    edit(&src, &simple, json!([op])).unwrap();
    let result = edit(&src, &out, json!([split(h), op, join()])).unwrap();
    let saved = read(&out);
    assert!(saved.get_entity(half_handle(&result)).is_none());
    for e in read(&simple).entities() {
        assert_eq!(saved.get_entity(e.common().handle), Some(e));
    }
}

#[test]
fn invalid_join_and_reuse_of_retired_alias_are_atomic() {
    let (mut d, h, _) = pair();
    let edge = cutter(&mut d, 75.);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("input.dwg");
    let out = t.path().join("reject.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    let mut reversed = join();
    reversed["handles"] = json!(["parts.1", "parts.0"]);
    for ops in [
        json!([split(h), trim(&edge), reversed]),
        json!([split(h), join(), trim(&edge)]),
    ] {
        let err = edit(&src, &out, ops).unwrap_err();
        assert!(err.contains("operations[2]"), "{err}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
}

#[test]
fn successive_cuts_report_the_original_handle_even_with_a_reversed_duplicate() {
    let (mut doc, h, label) = pair();
    let first = cutter(&mut doc, 85.);
    let second = cutter(&mut doc, 75.);
    let duplicate = doc
        .add_entity(EntityType::Line(Line::from_coords(75., 0., 0., 0., 0., 0.)))
        .unwrap();
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("input.dwg");
    let out = t.path().join("cut.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let hx = |v: Handle| format!("{:X}", v.value());
    let cut = |edge: String, pick: i32| {
        json!({"op":"trim","handle_hex":hx(h),"against":[edge],
        "pick":[pick,0],"on_association":"preserve"})
    };
    let version = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let mut tx = json!({"snapshot_version":version,"operations":[cut(first,95),cut(second,80)],
        "expected_changes":{"modified":[hx(duplicate),hx(label)]}});
    let apply = |spec: &Value| {
        _rust_core::drawing::edit(src.to_str().unwrap(), spec, out.to_str().unwrap())
    };
    assert!(apply(&tx).unwrap_err().contains("ExpectedChangesMismatch"));
    assert!(!out.exists());
    tx["expected_changes"]["modified"] = json!([hx(h), hx(label)]);
    apply(&tx).unwrap();
    let saved = read(&out);
    assert_eq!(
        saved.get_entity(duplicate),
        read(&src).get_entity(duplicate)
    );
    dimension(&saved, label, 75.);
}
