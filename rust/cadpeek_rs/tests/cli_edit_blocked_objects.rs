#![cfg(feature = "cli")]
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
        Hatch, Line,
    },
    objects::{Dictionary, ObjectType, XRecord, XRecordEntry},
    CadDocument, DwgReader, DwgWriter, EntityType, Layer, Vector2, Vector3,
};
use serde_json::json;

#[test]
fn edit_refusal_lists_every_blocked_object_and_keeps_original_message() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("blocked.dwg");
    let spec_path = dir.path().join("ops.json");
    let out_fail = dir.path().join("fail.dwg");
    let out_retry = dir.path().join("retry.dwg");

    let mut doc = CadDocument::new();
    let mut locked = Layer::new("LOCKED");
    locked.flags.locked = true;
    locked.handle = doc.allocate_handle();
    doc.layers.add(locked).unwrap();

    let ok_line = doc
        .add_entity(EntityType::Line(Line::from_points(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
        )))
        .unwrap();

    let mut locked_e = Line::from_points(Vector3::new(0.0, 10.0, 0.0), Vector3::new(10.0, 10.0, 0.0));
    locked_e.common.layer = "LOCKED".to_owned();
    let locked_line = doc.add_entity(EntityType::Line(locked_e)).unwrap();

    let xdict_line = doc
        .add_entity(EntityType::Line(Line::from_points(
            Vector3::new(0.0, 20.0, 0.0),
            Vector3::new(10.0, 20.0, 0.0),
        )))
        .unwrap();
    let dict = Dictionary::new();
    let dict_h = doc.allocate_handle();
    let mut dict_obj = dict;
    dict_obj.handle = dict_h;
    dict_obj.owner = xdict_line;
    doc.objects.insert(dict_h, ObjectType::Dictionary(dict_obj));
    doc.get_entity_mut(xdict_line).unwrap().common_mut().xdictionary_handle = Some(dict_h);

    let pts = [(0.0, 40.0), (20.0, 40.0), (20.0, 60.0), (0.0, 60.0)];
    let mut h_lines = Vec::new();
    for i in 0..4 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % 4];
        h_lines.push(
            doc.add_entity(EntityType::Line(Line::from_points(
                Vector3::new(x0, y0, 0.0),
                Vector3::new(x1, y1, 0.0),
            )))
            .unwrap(),
        );
    }
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    let mut bp = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    bp.flags.set_external(true);
    bp.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        pts.iter().map(|&(x, y)| Vector2::new(x, y)).collect(),
        true,
    )));
    bp.boundary_handles = h_lines.clone();
    hatch.add_path(bp);
    let hatch_h = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for &lh in &h_lines {
        doc.get_entity_mut(lh).unwrap().common_mut().reactors.push(hatch_h);
    }

    let xrec_line = doc
        .add_entity(EntityType::Line(Line::from_points(
            Vector3::new(0.0, 80.0, 0.0),
            Vector3::new(10.0, 80.0, 0.0),
        )))
        .unwrap();
    let xrec_h = doc.allocate_handle();
    let mut xrec = XRecord::new();
    xrec.handle = xrec_h;
    xrec.entries.push(XRecordEntry::handle(330, xrec_line));
    doc.objects.insert(xrec_h, ObjectType::XRecord(xrec));

    DwgWriter::write_to_file(&src, &doc).unwrap();
    let ver = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let del = |h: acadrust::Handle| json!({"op": "delete", "etype": "LINE", "handle_hex": format!("{:X}", h.value())});

    let ops = json!({
        "snapshot_version": ver,
        "operations": [del(ok_line), del(locked_line), del(xdict_line), del(h_lines[0]), del(xrec_line)]
    });
    std::fs::write(&spec_path, serde_json::to_string(&ops).unwrap()).unwrap();

    let err = _rust_core::drawing::edit_from_file_with_opts(
        src.to_str().unwrap(),
        spec_path.to_str().unwrap(),
        out_fail.to_str().unwrap(),
        true,
    )
    .expect_err("batch with blocked objects must fail");
    assert!(!out_fail.exists(), "refused edit must not write output");
    assert!(
        err.to_string().contains("operations[1]"),
        "original error message must stay intact: {err}"
    );
    let (blocked, total) = err.blocked_report().expect("blocked report must be populated");
    assert_eq!(total, blocked.len());
    let handles: std::collections::BTreeSet<&str> = blocked.iter().map(|b| b.handle_hex.as_str()).collect();
    for expected in [locked_line, xdict_line, h_lines[0], xrec_line] {
        let hex = format!("{:X}", expected.value());
        assert!(
            handles.contains(hex.as_str()),
            "missing blocked handle {hex} in {blocked:?}"
        );
    }
    assert!(
        !handles.contains(format!("{:X}", ok_line.value()).as_str()),
        "unblocked handle must not be listed: {blocked:?}"
    );

    // Retry excluding blocked handles succeeds cleanly.
    let retry_ops = json!({
        "snapshot_version": ver,
        "operations": [del(ok_line)]
    });
    std::fs::write(&spec_path, serde_json::to_string(&retry_ops).unwrap()).unwrap();
    let res = _rust_core::drawing::edit_from_file_with_opts(
        src.to_str().unwrap(),
        spec_path.to_str().unwrap(),
        out_retry.to_str().unwrap(),
        true,
    )
    .expect("retry without blocked handles must succeed");
    assert_eq!(res["ok"], true);
    let saved = DwgReader::from_file(&out_retry).unwrap().read().unwrap();
    assert!(saved.get_entity(ok_line).is_none());
    assert!(saved.get_entity(locked_line).is_some());
}
