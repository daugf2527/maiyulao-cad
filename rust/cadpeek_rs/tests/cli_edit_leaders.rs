#![cfg(feature = "cli")]
//! `delete`, `move`, `copy` and `set` of a LEADER and a MULTILEADER (#620). A move takes every
//! stored point along, and a delete leaves no link behind.

use acadrust::{
    entities::{
        multileader::{LeaderLineBreakInfo, StartEndPointPair, TextAlignmentType, TextAttachmentPointType, TextAttachmentType},
        MultiLeader,
    },
    objects::ObjectType,
    tables::{AppId, Layer},
    types::LineWeight,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, Color, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const DELTA: [f64; 2] = [128.0, -64.0];

fn run(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).arg("--json").output().expect("run CLI");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!("{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    })
}

fn read(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn write(doc: &CadDocument, path: &Path) {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgWriter::write_to_file(path, doc).unwrap();
    } else {
        DxfWriter::new(doc).write_to_file(path).unwrap();
    }
}

fn try_edit(src: &Path, mut request: Value) -> (PathBuf, Value) {
    let query = run(&["query", path_str(src), "--instances", "--limit", "1"]);
    request["snapshot_version"] = query["snapshot_version"].clone();
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name("out").with_extension(src.extension().unwrap());
    let _ = std::fs::remove_file(&out);
    let result = run(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(&out)]);
    (out, result)
}

#[track_caller]
fn edit(src: &Path, operations: Value) -> (CadDocument, Value) {
    let (out, result) = try_edit(src, json!({ "operations": operations }));
    assert_eq!(result["ok"], true, "{operations}: {result}");
    (read(&out), result)
}

#[track_caller]
fn assert_refused(src: &Path, request: Value, reasons: &[&str]) {
    let (out, result) = try_edit(src, request);
    let message = result["message"].as_str().unwrap_or_default();
    for reason in reasons {
        assert!(message.contains(reason), "expected {reason:?}: {result}");
    }
    assert!(!out.exists());
}

fn create(dir: &Path, name: &str, spec: &Value) -> PathBuf {
    let (input, out) = (dir.join("create.json"), dir.join(name));
    std::fs::write(&input, spec.to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    out
}

fn leader() -> Value {
    json!({"type": "leader", "points": [[0, 50], [20, 70], [40, 70]]})
}

fn multileader() -> Value {
    json!({"type": "multileader", "points": [[0, 100], [10, 90]], "at": [30, 120], "value": "NOTE", "height": 5})
}

fn on_sheet(mut item: Value) -> Value {
    item["op"] = json!("add");
    item["layout"] = json!("A-101");
    item
}

/// A line, a leader and a multileader in Model and the last two on a sheet as well.
fn drawing(dir: &Path, ext: &str) -> PathBuf {
    let sheet = json!({"name": "A-101", "paper_mm": [420, 297],
        "viewports": [{"center": [200, 150], "size": [100, 100], "view_center": [0, 0], "scale": 1}]});
    let line = json!({"type": "line", "from": [0, 0], "to": [100, 0]});
    let spec = json!({"units": "mm", "layouts": [sheet], "entities": [line, leader(), multileader()]});
    let src = create(dir, &format!("first.{ext}"), &spec);
    let (out, result) =
        try_edit(&src, json!({"operations": [on_sheet(leader()), on_sheet(multileader())]}));
    assert_eq!(result["ok"], true, "{result}");
    let ready = dir.join(format!("source.{ext}"));
    std::fs::rename(out, &ready).unwrap();
    ready
}

fn public(dir: &Path, name: &str) -> PathBuf {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let from = ["public_dwgs", "annotations"].map(|d| fixtures.join(d).join(name));
    let to = dir.join(name);
    std::fs::copy(from.iter().find(|p| p.exists()).expect(name), &to).unwrap();
    to
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

fn handle(s: &str) -> Handle {
    Handle::new(u64::from_str_radix(s, 16).unwrap())
}

fn is_leader(e: &EntityType) -> bool {
    matches!(e, EntityType::Leader(_) | EntityType::MultiLeader(_))
}

fn leaders(doc: &CadDocument) -> Vec<EntityType> {
    doc.entities().filter(|e| is_leader(e)).cloned().collect()
}

fn operation(op: &str, e: &EntityType) -> Value {
    let mut raw = json!({"op": op, "handle_hex": hex(e.common().handle), "etype": e.as_entity().entity_type()});
    if op != "delete" {
        raw["delta"] = json!(DELTA);
    }
    raw
}

/// Every stored point, written out here on purpose and not taken from the code under test.
fn shifted(e: &EntityType) -> EntityType {
    let by = Vector3::new(DELTA[0], DELTA[1], 0.);
    let mut e = e.clone();
    match &mut e {
        EntityType::Leader(l) => {
            l.vertices.iter_mut().for_each(|p| *p = *p + by);
            // Only DWG stores the origin.
            if l.origin != Vector3::ZERO {
                l.origin = l.origin + by;
            }
        }
        EntityType::MultiLeader(m) => {
            let c = &mut m.context;
            for p in [&mut c.content_base_point, &mut c.text_location, &mut c.base_point] {
                *p = *p + by;
            }
            let shift = |b: &mut StartEndPointPair| {
                b.start_point = b.start_point + by;
                b.end_point = b.end_point + by;
            };
            for root in &mut c.leader_roots {
                root.connection_point = root.connection_point + by;
                root.break_points.iter_mut().for_each(shift);
                for line in &mut root.lines {
                    line.points.iter_mut().for_each(|p| *p = *p + by);
                    line.break_points.iter_mut().for_each(shift);
                    line.break_infos.iter_mut().flat_map(|i| &mut i.break_points).for_each(shift);
                }
            }
        }
        _ => panic!("expected a leader"),
    }
    // The stored picture shows the old place.
    e.common_mut().graphic_data = None;
    e
}

/// The whole object is the same. `raw_record` is the unparsed source and is only kept while
/// the object does not change.
#[track_caller]
fn assert_same(actual: &EntityType, expected: &EntityType, case: &str) {
    let plain = |e: &EntityType| {
        let mut e = e.clone();
        e.common_mut().raw_record = None;
        e
    };
    assert_eq!(plain(actual), plain(expected), "{case}");
}

/// The file after an edit of something else. acadrust rewrites a few fields of an older public
/// drawing (grid flags, raw extended data) in every edit, so this shows what an edit may change.
fn control(src: &Path) -> CadDocument {
    let (mut doc, result) = edit(src, json!([{"op": "add", "type": "line", "from": [0, 0], "to": [1, 0]}]));
    let line = result["impact"]["added"][0].as_str().unwrap_or_else(|| panic!("{result}"));
    doc.remove_entity(handle(line)).unwrap();
    doc
}

#[track_caller]
fn assert_rest_unchanged(before: &CadDocument, after: &CadDocument, changed: &[Handle]) {
    for e in before.entities().filter(|e| !changed.contains(&e.common().handle)) {
        assert_eq!(after.get_entity(e.common().handle), Some(e), "{}", hex(e.common().handle));
    }
}

/// Deletes, moves and copies `e`, and compares the complete file each time.
fn check_all_three(src: &Path, before: &CadDocument, e: &EntityType) {
    let h = e.common().handle;
    let case = format!("{} {} {}", src.display(), e.as_entity().entity_type(), hex(h));
    let count = before.entities().count();

    let (after, result) = edit(src, json!([operation("delete", e)]));
    assert!(after.get_entity(h).is_none(), "{case}");
    assert_eq!(after.entities().count(), count - 1, "{case}");
    assert_eq!(result["impact"]["removed"], json!([hex(h)]), "{case}");
    assert_rest_unchanged(before, &after, &[h]);

    let (after, result) = edit(src, json!([operation("move", e)]));
    assert_same(after.get_entity(h).unwrap(), &shifted(e), &case);
    assert_eq!(after.entities().count(), count, "{case}");
    assert_eq!(result["impact"]["modified"], json!([hex(h)]), "{case}");
    assert_rest_unchanged(before, &after, &[h]);

    let (after, result) = edit(src, json!([operation("copy", e)]));
    let new = handle(result["changes"][0]["new_handle_hex"].as_str().unwrap());
    let mut copy = after.get_entity(new).unwrap().clone();
    assert_eq!(copy.common().owner_handle, e.common().owner_handle, "{case}");
    copy.common_mut().handle = h;
    assert_same(&copy, &shifted(e), &case);
    assert_eq!(after.entities().count(), count + 1, "{case}");
    assert_rest_unchanged(before, &after, &[]);
}

#[test]
fn new_leaders_in_model_and_on_a_sheet() {
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let before = read(&src);
        let all = leaders(&before);
        assert_eq!(all.len(), 4);
        for e in &all {
            check_all_three(&src, &before, e);
        }
    }
}

#[test]
fn multileaders_that_are_already_in_public_drawings() {
    for name in ["sample_AC1018.dwg", "sample_AC1015.dwg"] {
        multileaders_of(name);
    }
}

fn multileaders_of(name: &str) {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), name);
    let before = control(&src);
    let pictures = leaders(&before).iter().filter(|e| e.common().graphic_data.is_some()).count();
    assert!(pictures > 0);
    let all: Vec<_> = leaders(&before).into_iter().filter(|e| matches!(e, EntityType::MultiLeader(_))).collect();
    assert_eq!(all.len(), 15);
    // One has an extension dictionary, which no edit may leave behind or share.
    let (kept, all): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|e| e.common().xdictionary_handle.is_some_and(|h| !h.is_null()));
    assert_eq!(kept.len(), 1);
    for op in ["delete", "move", "copy"] {
        assert_refused(&src, json!({"operations": [operation(op, &kept[0])]}), &["extension dictionary"]);
    }
    for e in all.iter().step_by(4) {
        check_all_three(&src, &before, e);
    }
    // All of them in one edit.
    let moves: Vec<_> = all.iter().map(|e| operation("move", e)).collect();
    let (after, _) = edit(&src, json!(moves));
    for e in &all {
        assert_same(after.get_entity(e.common().handle).unwrap(), &shifted(e), "together");
    }
    assert_rest_unchanged(&before, &after, &all.iter().map(|e| e.common().handle).collect::<Vec<_>>());
}

/// AutoCAD puts the handle of the LEADER into the reactors of its text.
#[test]
fn deleting_a_leader_releases_its_text() {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), "sample_AC1018.dwg");
    let before = read(&src);
    let (leader, text) = (handle("512"), handle("513"));
    let e = before.get_entity(leader).unwrap();
    assert!(matches!(e, EntityType::Leader(l) if l.annotation_handle == text));
    assert_eq!(before.get_entity(text).unwrap().common().reactors, [leader]);

    let (after, result) = edit(&src, json!([operation("delete", e)]));
    assert!(after.get_entity(leader).is_none());
    let mut expected = before.get_entity(text).unwrap().clone();
    expected.common_mut().reactors.clear();
    assert_same(after.get_entity(text).unwrap(), &expected, "text");
    assert_rest_unchanged(&control(&src), &after, &[leader, text]);
    assert!(after.entities().all(|e| !e.common().reactors.contains(&leader)));
    assert_eq!(result["impact"]["removed"], json!(["512"]));
    assert_eq!(result["impact"]["modified"], json!(["513"]));

    // The declaration has to name the text too.
    let request = |expected: Value| json!({"operations": [operation("delete", e)], "expected_changes": expected});
    let (_, result) = try_edit(&src, request(json!({"removed": ["512"], "modified": ["513"]})));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["closed_world"]["modified"], json!(["513"]));
    assert_refused(&src, request(json!({"removed": ["512"]})), &["ExpectedChangesMismatch", "513"]);

    // Without the leader the text is free: both can go in one edit, or the text can move.
    let text = before.get_entity(text).unwrap();
    let (after, _) = edit(&src, json!([operation("delete", e), operation("delete", text)]));
    assert!(after.get_entity(leader).is_none() && after.get_entity(text.common().handle).is_none());
    let (after, _) = edit(&src, json!([operation("delete", e), operation("move", text)]));
    assert!(after.get_entity(text.common().handle).unwrap().common().reactors.is_empty());
}

#[test]
fn a_leader_with_a_linked_text_does_not_move_alone() {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), "sample_AC1018.dwg");
    let before = read(&src);
    let e = before.get_entity(handle("512")).unwrap();
    for op in ["move", "copy"] {
        assert_refused(&src, json!({"operations": [operation(op, e)]}), &["MTEXT 513", "linked"]);
    }
    let query = run(&["query", path_str(&src), "--dependencies", "512"]);
    assert!(query["transform_blocker"].as_str().unwrap_or_default().contains("MTEXT 513"), "{query}");
    let query = run(&["query", path_str(&src), "--dependencies", "7B8"]);
    assert_eq!(query["transform_blocker"], Value::Null, "{query}");
}

#[test]
fn a_locked_text_keeps_its_leader() {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), "sample_AC1018.dwg");
    let mut doc = read(&src);
    let layer = doc.get_entity(handle("512")).unwrap().common().layer.clone();
    let locked = doc.layers.iter().map(|l| l.name.clone()).find(|n| *n != layer).unwrap();
    doc.layers.get_mut(&locked).unwrap().flags.locked = true;
    let locked_handle = doc.layers.get(&locked).unwrap().handle;
    let common = doc.get_entity_mut(handle("513")).unwrap().common_mut();
    common.layer = locked;
    common.layer_handle = Some(locked_handle);
    common.raw_record = None;
    let src = dir.path().join("locked.dwg");
    write(&doc, &src);
    let e = doc.get_entity(handle("512")).unwrap();
    assert_refused(&src, json!({"operations": [operation("delete", e)]}), &["MTEXT 513", "locked"]);
}

#[test]
fn annotative_and_block_multileaders_are_refused() {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), "architectural_-_annotation_scaling_and_multileaders.dwg");
    let before = read(&src);
    for h in ["2C50", "323C"] {
        let e = before.get_entity(handle(h)).unwrap();
        for op in ["delete", "move", "copy"] {
            assert_refused(&src, json!({"operations": [operation(op, e)]}), &["annotative"]);
        }
        for fields in [json!({"color": 5}), json!({"value": "x"})] {
            assert_refused(&src, json!({"operations": [set(h, fields)]}), &["annotative"]);
        }
    }
    // The same objects without that dictionary: the reason is then the object itself.
    let simple = drawing(dir.path(), "dwg");
    let base = read(&simple);
    let id = leaders(&base).iter().find(|e| matches!(e, EntityType::MultiLeader(_))).unwrap().common().handle;
    let block = base.block_records.get("*Model_Space").unwrap().handle;
    type Change = fn(&mut MultiLeader, Handle);
    let cases: [(&str, Change); 2] = [
        ("annotative", |m, _| m.enable_annotation_scale = true),
        ("block", |m, block| {
            m.content_type = acadrust::entities::multileader::LeaderContentType::Block;
            m.block_content_handle = Some(block);
            m.context.has_text_contents = false;
            m.context.set_block_content(block, Vector3::new(30., 120., 0.));
        }),
    ];
    for (reason, change) in cases {
        let mut doc = base.clone();
        let Some(EntityType::MultiLeader(m)) = doc.get_entity_mut(id) else { panic!() };
        m.common.raw_record = None;
        change(m, block);
        let src = dir.path().join(format!("{reason}.dwg"));
        write(&doc, &src);
        let doc = read(&src);
        for op in ["delete", "move", "copy"] {
            let request = json!({"operations": [operation(op, doc.get_entity(id).unwrap())]});
            assert_refused(&src, request, &[reason]);
        }
        let set = |fields| json!({"operations": [set(&hex(id), fields)]});
        assert_refused(&src, set(json!({"value": "x"})), &[reason]);
        if reason == "annotative" {
            assert_refused(&src, set(json!({"color": 5})), &[reason]);
        } else {
            check_appearance(&src, &doc, doc.get_entity(id).unwrap());
        }
    }
}

/// `break_points` only has the breaks of the first segment. `break_infos` has all of them.
#[test]
fn breaks_and_the_stored_origin_move_along() {
    let pair = |x: f64| StartEndPointPair::new(Vector3::new(x, x, 0.), Vector3::new(x + 1., x + 1., 0.));
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let mut doc = read(&src);
        let ids: Vec<_> = leaders(&doc).iter().map(|e| e.common().handle).collect();
        for h in ids {
            let e = doc.get_entity_mut(h).unwrap();
            e.common_mut().raw_record = None;
            match e {
                EntityType::MultiLeader(m) => {
                    let line = &mut m.context.leader_roots[0].lines[0];
                    line.points.insert(1, Vector3::new(12., 112., 0.));
                    line.break_infos = [0, 1]
                        .map(|i| LeaderLineBreakInfo {
                            segment_index: i,
                            break_points: vec![pair(5. + 10. * f64::from(i))],
                        })
                        .to_vec();
                    line.break_info_count = 2;
                    line.break_points = line.break_infos[0].break_points.clone();
                    m.context.leader_roots[0].break_points = vec![pair(31.)];
                }
                EntityType::Leader(l) => l.origin = Vector3::new(7., 8., 0.),
                _ => unreachable!(),
            }
        }
        let src = dir.path().join(format!("breaks.{ext}"));
        write(&doc, &src);
        let before = read(&src);
        for e in leaders(&before) {
            if let EntityType::MultiLeader(m) = &e {
                assert_eq!(m.context.leader_roots[0].lines[0].break_infos.len(), 2, "{ext}");
            }
            check_all_three(&src, &before, &e);
        }
    }
}

#[test]
fn a_moved_drawing_looks_the_same() {
    for item in [leader(), multileader()] {
        let dir = hermetic_tempdir();
        let src = create(dir.path(), "source.dwg", &json!({"units": "mm", "entities": [item]}));
        let image = |file: &Path, name: &str| {
            let out = dir.path().join(name);
            let done = run(&["render", path_str(file), "--no-rotate", "-o", path_str(&out)]);
            assert_eq!(done["ok"], true, "{done}");
            std::fs::read(out).unwrap()
        };
        let before = read(&src);
        let (out, result) = try_edit(&src, json!({"operations": [operation("move", &leaders(&before)[0])]}));
        assert_eq!(result["ok"], true, "{result}");
        assert!(image(&src, "before.png") == image(&out, "after.png"), "{item}");
    }
}

#[test]
fn the_draw_order_keeps_only_objects_that_exist() {
    let order = |doc: &CadDocument| -> Vec<Handle> {
        let tables = doc.objects.values().filter_map(|o| match o {
            ObjectType::SortEntitiesTable(t) => Some(t),
            _ => None,
        });
        tables.flat_map(|t| t.entries()).map(|e| e.entity_handle).collect()
    };
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let doc = read(&src);
        let model = doc.block_records.get("*Model_Space").unwrap().handle;
        let id = leaders(&doc).iter().map(|e| e.common()).find(|c| c.owner_handle == model).map(|c| hex(c.handle));
        let id = id.unwrap();
        let (out, result) =
            try_edit(&src, json!({"operations": [{"op": "draw_order", "handles": [id], "to": "back"}]}));
        assert_eq!(result["ok"], true, "{result}");
        let sorted = dir.path().join(format!("sorted.{ext}"));
        std::fs::rename(out, &sorted).unwrap();
        let before = read(&sorted);
        let e = before.get_entity(handle(&id)).unwrap();
        assert!(order(&before).contains(&e.common().handle));
        let (after, _) = edit(&sorted, json!([operation("move", e)]));
        assert_eq!(order(&after), order(&before));
        let (after, _) = edit(&sorted, json!([operation("delete", e)]));
        assert!(!order(&after).contains(&e.common().handle));
        assert_eq!(order(&after).len(), order(&before).len() - 1);
    }
}

#[test]
fn expected_changes_confirm_leaders() {
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        for e in leaders(&read(&src)) {
            let h = hex(e.common().handle);
            for (op, expected) in [("delete", json!({"removed": [h]})), ("move", json!({"modified": [h]}))] {
                let request = |changes| json!({"operations": [operation(op, &e)], "expected_changes": changes});
                let (_, result) = try_edit(&src, request(expected));
                assert_eq!(result["ok"], true, "{ext} {op} {h}: {result}");
                assert_refused(&src, request(json!({})), &["ExpectedChangesMismatch", &h]);
            }
        }
    }
}

#[test]
fn other_operations_and_wrong_requests_stay_refused() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dwg");
    for e in leaders(&read(&src)) {
        let (h, etype) = (hex(e.common().handle), e.as_entity().entity_type());
        for request in [
            json!({"op": "rotate", "handle_hex": h, "etype": etype, "center": [0, 0], "angle_deg": 90}),
            json!({"op": "scale", "handle_hex": h, "etype": etype, "center": [0, 0], "factor": 2}),
            json!({"op": "mirror", "handles": [h], "axis": [[0, 0], [0, 10]]}),
            json!({"op": "array", "handle_hex": h, "rows": 1, "cols": 2, "spacing": [200, 0]}),
            json!({"op": "delete", "handle_hex": h, "etype": "LINE"}),
            json!({"op": "delete", "handle_hex": h, "etype": etype, "block": "X"}),
        ] {
            assert_refused(&src, json!({"operations": [request]}), &["unsupported XY entity or incorrect etype"]);
        }
        for delta in [json!([0, 0]), json!([1e-30, 0])] {
            let request = json!({"op": "move", "handle_hex": h, "etype": etype, "delta": delta});
            assert_refused(&src, json!({"operations": [request]}), &["displacement"]);
        }
    }
}

#[test]
fn a_leader_goes_together_with_other_changes() {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), "sample_AC1018.dwg");
    let before = read(&src);
    let get = |h: &str| before.get_entity(handle(h)).unwrap();
    let operations = json!([
        operation("delete", get("512")),
        operation("move", get("7B8")),
        {"op": "set", "handle_hex": "B1A", "color": 2}
    ]);
    let request = |modified: Value| {
        json!({"operations": operations, "expected_changes": {"removed": ["512"], "modified": modified}})
    };
    let (_, result) = try_edit(&src, request(json!(["513", "7B8", "B1A"])));
    assert_eq!(result["ok"], true, "{result}");
    assert_refused(&src, request(json!(["7B8", "B1A"])), &["ExpectedChangesMismatch", "513"]);
}

#[test]
fn positions_in_xdata_move_along() {
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let mut doc = read(&src);
        doc.app_ids.add(AppId::new("PLACES")).unwrap();
        for e in doc.entities_mut().filter(|e| is_leader(e)) {
            let mut record = ExtendedDataRecord::new("PLACES");
            record.add_value(XDataValue::Position3D(Vector3::new(40., 70., 0.)));
            record.add_value(XDataValue::Real(40.));
            e.common_mut().extended_data.add_record(record);
            e.common_mut().raw_record = None;
        }
        write(&doc, &src);
        for e in leaders(&read(&src)) {
            for op in ["move", "copy"] {
                let (after, result) = edit(&src, json!([operation(op, &e)]));
                let h = result["changes"][0]["new_handle_hex"].as_str().map_or(e.common().handle, handle);
                let records = after.get_entity(h).unwrap().common().extended_data.records();
                let expected = Vector3::new(40. + DELTA[0], 70. + DELTA[1], 0.);
                assert_eq!(records[0].values, [XDataValue::Position3D(expected), XDataValue::Real(40.)], "{ext} {op}");
            }
        }
    }
}

fn set(h: &str, fields: Value) -> Value {
    let mut op = json!({"op": "set", "handle_hex": h});
    op.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    op
}

/// `set` of the appearance changes these fields and nothing else, also in types that cannot move.
fn check_appearance(src: &Path, before: &CadDocument, e: &EntityType) {
    let h = hex(e.common().handle);
    let fields = json!({"color": 5, "lineweight": 50, "linetype": "ByBlock"});
    let request = json!({"operations": [set(&h, fields)], "expected_changes": {"modified": [h]}});
    let (out, result) = try_edit(src, request);
    assert_eq!(result["ok"], true, "{h}: {result}");
    let after = read(&out);
    let mut expected = e.clone();
    let common = expected.common_mut();
    common.color = Color::Index(5);
    common.line_weight = LineWeight::Value(50);
    let saved = after.get_entity(e.common().handle).unwrap();
    assert!(saved.common().linetype.eq_ignore_ascii_case("ByBlock"), "{h}");
    common.linetype = saved.common().linetype.clone();
    common.linetype_handle = saved.common().linetype_handle;
    common.graphic_data = None;
    assert_same(saved, &expected, &h);
    assert_rest_unchanged(before, &after, &[e.common().handle]);
}

#[test]
fn set_changes_the_appearance() {
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let before = read(&src);
        for e in leaders(&before) {
            check_appearance(&src, &before, &e);
        }
    }
    // A linked leader and one with an extension dictionary stay where they are.
    let of = |name: &str, handles: &[&str]| {
        let dir = hermetic_tempdir();
        let src = public(dir.path(), name);
        let before = control(&src);
        for h in handles {
            check_appearance(&src, &before, before.get_entity(handle(h)).unwrap());
        }
    };
    of("sample_AC1018.dwg", &["512", "7B8", "B27"]);
    of("sample_AC1015.dwg", &["B1A"]);
}

#[test]
fn set_layer_respects_locks() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dwg");
    let mut doc = read(&src);
    for (name, locked) in [("NOTES", false), ("FIXED", true)] {
        let mut layer = Layer::new(name);
        if locked {
            layer.lock();
        }
        doc.layers.add(layer).unwrap();
    }
    write(&doc, &src);
    let ids: Vec<_> = leaders(&read(&src)).iter().map(|e| hex(e.common().handle)).collect();
    for h in &ids {
        let (after, _) = edit(&src, json!([set(h, json!({"layer": "NOTES"}))]));
        assert_eq!(after.get_entity(handle(h)).unwrap().common().layer, "NOTES");
        assert_refused(&src, json!({"operations": [set(h, json!({"layer": "FIXED"}))]}), &["locked"]);
        assert_refused(&src, json!({"operations": [set(h, json!({"color": "ByLayer"}))]}), &["requires a change"]);
    }
}

fn multileaders(doc: &CadDocument) -> Vec<EntityType> {
    leaders(doc).into_iter().filter(|e| matches!(e, EntityType::MultiLeader(_))).collect()
}

/// Store this corner in every MULTILEADER, so that no test depends on what `add` stores.
fn set_corner(doc: &mut CadDocument, corner: TextAttachmentPointType) {
    for e in multileaders(doc) {
        let Some(EntityType::MultiLeader(m)) = doc.get_entity_mut(e.common().handle) else { unreachable!() };
        m.common.raw_record = None;
        m.text_attachment_point = corner;
        m.context.text_attachment_point = corner;
    }
}

/// `value` is plain text, as for an MTEXT: format codes are written as they read.
#[test]
fn set_value_replaces_only_the_text() {
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let mut doc = read(&src);
        set_corner(&mut doc, TextAttachmentPointType::TopLeft);
        write(&doc, &src);
        let before = read(&src);
        for e in multileaders(&before) {
            let h = hex(e.common().handle);
            for (value, stored) in [("A LONGER NOTE", "A LONGER NOTE"), (r"{\H5;x} 100%", r"\{\\H5;x\} 100%"), ("图纸", "图纸"), ("2^16", "2^16"), ("10^12 J", "10^12 J")] {
                let request = json!({"operations": [set(&h, json!({"value": value}))]});
                let (out, result) = try_edit(&src, request);
                assert_eq!(result["ok"], true, "{value}: {result}");
                assert_eq!(result["impact"]["modified"], json!([h]));
                let after = read(&out);
                let mut expected = e.clone();
                let EntityType::MultiLeader(m) = &mut expected else { unreachable!() };
                m.context.text_string = stored.into();
                assert_same(after.get_entity(e.common().handle).unwrap(), &expected, value);
                assert_rest_unchanged(&before, &after, &[e.common().handle]);
            }
            let (after, _) = edit(&src, json!([set(&h, json!({"value": "BOTH", "color": 3}))]));
            let EntityType::MultiLeader(m) = after.get_entity(handle(&h)).unwrap() else { unreachable!() };
            assert_eq!((m.text(), m.common.color), (Some("BOTH"), Color::Index(3)));
        }
        let h = hex(multileaders(&before)[0].common().handle);
        let huge = "x".repeat(16385);
        for value in ["", "  \n ", "a\tb", huge.as_str()] {
            let request = json!({"operations": [set(&h, json!({"value": value}))]});
            assert_refused(&src, request, &["invalid multiline text"]);
        }
        let request = json!({"operations": [set(&h, json!({"value": "NOTE"}))]});
        assert_refused(&src, request, &["requires a change"]);
        let line = json!({"operations": [set(&h, json!({"value": "x", "from": [1, 1]}))]});
        assert_refused(&src, line, &["LINE"]);
        let leader = leaders(&before).into_iter().find(|e| matches!(e, EntityType::Leader(_))).unwrap();
        let request = json!({"operations": [set(&hex(leader.common().handle), json!({"value": "x"}))]});
        assert_refused(&src, request, &["value requires TEXT, MTEXT or MULTILEADER"]);
    }
}

#[test]
fn set_value_in_public_drawings() {
    let dir = hermetic_tempdir();
    let src = public(dir.path(), "sample_AC1018.dwg");
    let before = control(&src);
    // Attached at its first line, so more lines hang down from it.
    for h in ["7B8", "B1A", "B1B", "B26"] {
        let (after, _) = edit(&src, json!([set(h, json!({"value": "ONE\nTWO"}))]));
        let mut expected = before.get_entity(handle(h)).unwrap().clone();
        let EntityType::MultiLeader(m) = &mut expected else { unreachable!() };
        m.context.text_string = r"ONE\PTWO".into();
        expected.common_mut().graphic_data = None;
        assert_same(after.get_entity(handle(h)).unwrap(), &expected, h);
        assert_rest_unchanged(&before, &after, &[handle(h)]);
    }
    // Centered or right aligned beside the end of its line, or with an underline.
    for h in ["B1C", "B1D", "B21", "B25"] {
        let request = json!({"operations": [set(h, json!({"value": "ONE"}))]});
        assert_refused(&src, request, &["leader lines"]);
    }
    let request = |h: &str| json!({"operations": [set(h, json!({"value": "ONE"}))]});
    assert_refused(&src, request("B27"), &["extension dictionary"]);
}

/// AutoCAD draws the text from its stored corner, also when the alignment says left. From a
/// centered corner a longer text grows over its leader lines. `add` stored
/// this in 12.5.0 and before.
#[test]
fn set_value_refuses_a_centered_corner() {
    use TextAttachmentPointType as Corner;
    for (ext, corner) in [("dwg", Corner::TopCenter), ("dxf", Corner::TopCenter), ("dwg", Corner::MiddleCenter), ("dwg", Corner::BottomCenter)] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let mut doc = read(&src);
        set_corner(&mut doc, corner);
        write(&doc, &src);
        let before = read(&src);
        for e in multileaders(&before) {
            let EntityType::MultiLeader(m) = &e else { unreachable!() };
            assert_eq!((m.context.text_attachment_point, m.context.text_alignment), (corner, TextAlignmentType::Left));
            for value in ["A MUCH LONGER NOTE", "X"] {
                let request = json!({"operations": [set(&hex(m.common.handle), json!({"value": value}))]});
                assert_refused(&src, request, &["operations[0]: the leader lines"]);
            }
            // Edits that keep the text are not affected.
            check_all_three(&src, &before, &e);
            check_appearance(&src, &before, &e);
        }
    }
}

/// Text attached at its middle or its last line may not change its height.
#[test]
fn set_value_keeps_the_text_at_its_leader_lines() {
    use {TextAlignmentType as Align, TextAttachmentType as At};
    // Side of the text, alignment, attachment, line break allowed or not, or no change at all.
    let cases = [
        (1., Align::Left, At::MiddleOfTopLine, Some(true)),
        (1., Align::Left, At::MiddleOfText, Some(false)),
        (1., Align::Left, At::BottomOfBottomLine, Some(false)),
        (1., Align::Right, At::MiddleOfTopLine, None),
        (-1., Align::Right, At::MiddleOfTopLine, Some(true)),
        (-1., Align::Right, At::MiddleOfText, Some(false)),
        (-1., Align::Left, At::MiddleOfTopLine, None),
        (1., Align::Left, At::BottomLine, None),
    ];
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "source.dwg", &json!({"units": "mm", "entities": [multileader()]}));
    let original = read(&src);
    let h = multileaders(&original)[0].common().handle;
    for (side, align, at, expected) in cases {
        let mut doc = original.clone();
        let Some(EntityType::MultiLeader(m)) = doc.get_entity_mut(h) else { unreachable!() };
        m.common.raw_record = None;
        m.context.leader_roots[0].direction = Vector3::new(side, 0., 0.);
        m.context.text_alignment = align;
        m.context.text_attachment_point =
            if align == Align::Left { TextAttachmentPointType::TopLeft } else { TextAttachmentPointType::TopRight };
        // The other side is never the reason.
        (m.context.text_left_attachment, m.context.text_right_attachment) =
            if side > 0. { (at, At::BottomLine) } else { (At::BottomLine, at) };
        write(&doc, &src);
        for (value, breaks) in [("ONE", false), ("ONE\nTWO", true)] {
            let request = json!({"operations": [set(&hex(h), json!({"value": value}))]});
            if expected.is_some_and(|more_lines| more_lines || !breaks) {
                let (_, result) = try_edit(&src, request);
                assert_eq!(result["ok"], true, "{side} {align:?} {at:?} {value}: {result}");
            } else {
                assert_refused(&src, request, &["leader lines"]);
            }
        }
    }
}

/// What the old text, a turned text or a far corner say about the place of the new text.
#[test]
fn set_value_looks_at_the_stored_layout() {
    use TextAttachmentType as At;
    type Change = fn(&mut MultiLeader);
    let cases: [(&str, At, Change, bool); 14] = [
        ("tall first line", At::MiddleOfTopLine, |m| m.context.text_string = r"{\H3x;BIG}\PX".into(), false),
        ("stacked first line", At::MiddleOfTopLine, |m| m.context.text_string = r"\S1/2;".into(), false),
        ("tall second line", At::MiddleOfTopLine, |m| m.context.text_string = r"A\P{\H3x;BIG}".into(), true),
        ("tall below the top", At::TopOfTopLine, |m| m.context.text_string = r"{\H3x;BIG}".into(), true),
        ("escaped H", At::MiddleOfTopLine, |m| m.context.text_string = r"\\H3x".into(), true),
        ("font", At::MiddleOfText, |m| m.context.text_string = r"{\fArial|b0|i0;NOTE}".into(), true),
        ("caret as text", At::MiddleOfText, |m| m.context.text_string = "2^16".into(), true),
        ("caret and J as text", At::MiddleOfText, |m| m.context.text_string = "A^JB".into(), true),
        ("two lines", At::MiddleOfText, |m| m.context.text_string = r"A\PB".into(), false),
        ("far corner", At::MiddleOfText, |m| m.context.text_attachment_point = TextAttachmentPointType::TopRight, false),
        ("centered corner", At::TopOfTopLine, |m| m.context.text_attachment_point = TextAttachmentPointType::TopCenter, false),
        ("text across", At::MiddleOfText, |m| turn(m, 90., 0.), false),
        ("only the angle turned", At::MiddleOfText, |m| m.context.text_rotation = 1., false),
        ("all turned", At::MiddleOfText, |m| turn(m, 15., 15.), true),
    ];
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "source.dwg", &json!({"units": "mm", "entities": [multileader()]}));
    let mut original = read(&src);
    set_corner(&mut original, TextAttachmentPointType::TopLeft);
    let h = multileaders(&original)[0].common().handle;
    for (case, at, change, accepted) in cases {
        let mut doc = original.clone();
        let Some(EntityType::MultiLeader(m)) = doc.get_entity_mut(h) else { unreachable!() };
        m.common.raw_record = None;
        m.context.text_left_attachment = at;
        change(m);
        write(&doc, &src);
        let request = json!({"operations": [set(&hex(h), json!({"value": "A NEW TEXT"}))]});
        if accepted {
            let (_, result) = try_edit(&src, request);
            assert_eq!(result["ok"], true, "{case}: {result}");
        } else {
            let (_, result) = try_edit(&src, request.clone());
            assert_eq!(result["ok"], false, "{case}");
            assert_refused(&src, request, &["operations[0]: the leader lines"]);
        }
    }
}

fn turn(m: &mut MultiLeader, text: f64, landing: f64) {
    let direction = |angle: f64| Vector3::new(angle.to_radians().cos(), angle.to_radians().sin(), 0.);
    m.context.text_rotation = text.to_radians();
    m.context.text_direction = direction(text);
    m.context.leader_roots[0].direction = direction(landing);
}

/// A new text works on a MULTILEADER from `add`: on both sides, for several tips, short or long.
#[test]
fn set_value_on_a_new_multileader() {
    for ext in ["dwg", "dxf"] {
        for tips in [json!([[0, 100]]), json!([[60, 100]]), json!([[0, 100], [10, 90]]), json!([[50, 90], [60, 100]]), json!([[0, 100], [60, 90]])] {
            let dir = hermetic_tempdir();
            let mut item = multileader();
            item["points"] = tips.clone();
            let src = create(dir.path(), &format!("new.{ext}"), &json!({"units": "mm", "entities": [item]}));
            let before = read(&src);
            let e = &multileaders(&before)[0];
            for value in ["X", "A MUCH LONGER TEXT THAN BEFORE"] {
                let (after, _) = edit(&src, json!([set(&hex(e.common().handle), json!({"value": value}))]));
                let mut expected = e.clone();
                let EntityType::MultiLeader(m) = &mut expected else { unreachable!() };
                m.context.text_string = value.into();
                assert_same(after.get_entity(e.common().handle).unwrap(), &expected, value);
            }
            // Attached at the middle of its first line, like a new leader with more lines, so more
            // lines hang down from it instead of being refused (#1338).
            let (after, _) = edit(&src, json!([set(&hex(e.common().handle), json!({"value": "ONE\nTWO"}))]));
            let mut expected = e.clone();
            let EntityType::MultiLeader(m) = &mut expected else { unreachable!() };
            m.context.text_string = r"ONE\PTWO".into();
            assert_same(after.get_entity(e.common().handle).unwrap(), &expected, &format!("{ext} {tips} ONE\\nTWO"));
        }
    }
}

/// A MULTILEADER from `add` with more than one line takes a new text too, with or without line
/// breaks, on both sides (#1338).
#[test]
fn set_value_on_a_new_multi_line_multileader() {
    for ext in ["dwg", "dxf"] {
        for tips in [json!([[0, 100]]), json!([[60, 100]]), json!([[0, 100], [10, 90]]), json!([[50, 90], [60, 100]])] {
            let dir = hermetic_tempdir();
            let mut item = multileader();
            item["points"] = tips.clone();
            item["value"] = json!("NOTE\nSECOND LINE");
            let src = create(dir.path(), &format!("new.{ext}"), &json!({"units": "mm", "entities": [item]}));
            let before = read(&src);
            let e = &multileaders(&before)[0];
            for value in ["X", "A MUCH LONGER FIRST LINE\nTWO\nTHREE"] {
                let (after, _) = edit(&src, json!([set(&hex(e.common().handle), json!({"value": value}))]));
                let mut expected = e.clone();
                let EntityType::MultiLeader(m) = &mut expected else { unreachable!() };
                m.context.text_string = value.replace('\n', r"\P");
                assert_same(after.get_entity(e.common().handle).unwrap(), &expected, &format!("{ext} {tips} {value}"));
            }
        }
    }
}
