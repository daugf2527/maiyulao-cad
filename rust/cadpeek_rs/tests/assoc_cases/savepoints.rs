//! Every accepted DWG is an immutable savepoint. An older one can be
//! reopened to branch even after a later save and a failed edit.
use super::*;
use std::fs;

fn request(version: &Value, line: Handle, dx: f64) -> Value {
    let mut operation = move_line(line, [dx, 0.]);
    operation["on_association"] = json!("reconnect");
    json!({"snapshot_version":version, "operations":[operation]})
}

#[test]
fn stale_version_and_failed_assertion_leave_every_savepoint_reusable() {
    let temp = tempfile::tempdir().unwrap();
    let file = |name: &str| temp.path().join(format!("{name}.dwg"));
    let (doc, [line, ..], _, [bottom, top, fixed]) = chain::box_with_dimensions();
    let src = file("source");
    let first = file("first");
    let second = file("second");
    let branch = file("branch");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let submit = |p: &Path, tx: &Value, out: &Path| {
        _rust_core::drawing::edit(p.to_str().unwrap(), tx, out.to_str().unwrap())
    };
    let input = json!(_rust_core::scene_ir::drawing_snapshot_version(&src).unwrap());
    let step = submit(&src, &request(&input, line, 10.), &first).unwrap();
    let next = request(&step["snapshot_version"], line, 15.);
    let saved = submit(&first, &next, &second).unwrap();
    let snapshots = [&src, &first, &second].map(|p| fs::read(p).unwrap());
    assert!(submit(&second, &next, &branch)
        .unwrap_err()
        .starts_with("InputChanged"));
    assert!(!branch.exists());
    let mut wrong = request(&saved["snapshot_version"], line, 5.);
    wrong["assertions"] =
        json!([{"type":"changed_handles","handles":[format!("{:X}",line.value())]}]);
    assert!(submit(&second, &wrong, &branch)
        .unwrap_err()
        .contains("changed_handles mismatch"));
    assert!(!branch.exists());
    let rollback = request(&step["snapshot_version"], line, -10.);
    assert!(submit(&first, &rollback, &second).is_err());
    submit(&first, &rollback, &branch).unwrap();
    assert_eq!(
        snapshots,
        [&src, &first, &second].map(|p| fs::read(p).unwrap())
    );
    for (p, length) in [(&first, 90.), (&second, 75.), (&branch, 100.)] {
        let read = DwgReader::from_file(p).unwrap().read().unwrap();
        for h in [bottom, top, fixed] {
            let Some(EntityType::Dimension(dim)) = read.get_entity(h) else {
                panic!()
            };
            assert_eq!(dim.measurement(), if h == fixed { 50. } else { length });
        }
    }
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    let restored = DwgReader::from_file(&branch).unwrap().read().unwrap();
    assert_eq!(original.entities().count(), restored.entities().count());
    for entity in original.entities() {
        assert_eq!(Some(entity), restored.get_entity(entity.common().handle));
    }
}

#[test]
fn returning_to_the_origin_after_an_intermediate_save_keeps_the_axis_exact() {
    let temp = tempfile::tempdir().unwrap();
    let (doc, [line, bottom_edge, _, top_edge], hatch, [bottom, top, fixed]) =
        chain::box_with_dimensions();
    let mut src = temp.path().join("base.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    for (i, dx) in [25., -10., -15.].into_iter().enumerate() {
        let out = temp.path().join(format!("step{i}.dwg"));
        let version = json!(_rust_core::scene_ir::drawing_snapshot_version(&src).unwrap());
        let mut tx = request(&version, line, dx);
        let changed =
            [line, bottom_edge, top_edge, hatch, bottom, top].map(|h| format!("{:X}", h.value()));
        tx["expected_changes"] = json!({"modified":changed});
        _rust_core::drawing::edit(src.to_str().unwrap(), &tx, out.to_str().unwrap()).unwrap();
        src = out;
    }
    let read = DwgReader::from_file(&src).unwrap().read().unwrap();
    for h in [line, bottom_edge, top_edge, hatch, bottom, top, fixed] {
        assert_eq!(original.get_entity(h), read.get_entity(h));
    }
}

fn shift(line: Handle, dx: f64) -> Value {
    let mut op = move_line(line, [dx, 0.]);
    op["on_association"] = json!("reconnect");
    op
}

#[test]
fn sequential_reconnects_match_separate_saves_and_report_net_changes() {
    let (doc, [wall, ..], _, _) = chain::box_with_dimensions();
    let t = tempfile::tempdir().unwrap();
    let file = |name: &str| t.path().join(format!("{name}.dwg"));
    let src = file("base");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let mut a = shift(wall, 25.);
    a["id"] = json!("wall");
    let b = json!({"op":"move","etype":"LINE","ref":"wall","on_association":"reconnect","delta":[-10.,0.]});
    let first = file("first");
    let separate = file("separate");
    let together = file("together");
    edit(&src, &first, json!([shift(wall, 25.)])).unwrap();
    edit(&first, &separate, json!([shift(wall, -10.)])).unwrap();
    let receipt = edit(&src, &together, json!([a, b])).unwrap();
    assert_eq!(receipt["changes"].as_array().unwrap().len(), 2);
    assert_eq!(receipt["impact"]["modified"].as_array().unwrap().len(), 6);
    let read = |p: &Path| DwgReader::from_file(p).unwrap().read().unwrap();
    let expected = read(&separate);
    let actual = read(&together);
    for e in expected.entities() {
        assert_eq!(actual.get_entity(e.common().handle), Some(e));
    }
    let restored = file("restored");
    let r = edit(&src, &restored, json!([a, b, shift(wall, -15.)])).unwrap();
    assert_eq!(r["impact"]["modified"], json!([]));
    let back = read(&restored);
    for e in read(&src).entities() {
        assert_eq!(back.get_entity(e.common().handle), Some(e));
    }
}

#[test]
fn later_invalid_reconnect_discards_work_even_when_final_delta_is_safe() {
    let (doc, [wall, ..], _, _) = chain::box_with_dimensions();
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("base.dwg");
    let out = t.path().join("rejected.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let bytes = fs::read(&src).unwrap();
    let err = edit(
        &src,
        &out,
        json!([shift(wall, 25.), shift(wall, 30.), shift(wall, -40.)]),
    )
    .unwrap_err();
    assert!(
        err.contains("operations[1]") && err.contains("seed crossed"),
        "{err}"
    );
    assert!(!out.exists());
    assert_eq!(fs::read(&src).unwrap(), bytes);
    assert!(edit(
        &src,
        &out,
        json!([shift(wall, 25.), move_line(wall, [-10., 0.])])
    )
    .is_err());
    assert!(!out.exists());
    assert_eq!(fs::read(&src).unwrap(), bytes);
}

#[test]
fn reconnect_sequence_preserves_both_axes_and_rejects_a_duplicate_alias() {
    let (doc, [wall, _, _, upper], _, _) = chain::box_with_dimensions();
    let t = tempfile::tempdir().unwrap();
    let file = |name: &str| t.path().join(format!("{name}.dwg"));
    let src = file("input");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let mut first = shift(wall, 10.);
    first["id"] = json!("wall");
    let mut second = shift(upper, 0.);
    second["delta"] = json!([0., -10.]);
    let out = file("combined");
    let mut duplicate = second.clone();
    duplicate["id"] = json!("wall");
    let err = edit(&src, &out, json!([first, duplicate])).unwrap_err();
    assert!(err.contains("duplicate id"), "{err}");
    assert!(!out.exists());
    let temp = file("intermediate");
    let separate = file("separate");
    edit(&src, &temp, json!([first])).unwrap();
    edit(&temp, &separate, json!([second])).unwrap();
    let result = edit(&src, &out, json!([first, second])).unwrap();
    assert_eq!(result["changes"].as_array().unwrap().len(), 2);
    let read = |p: &Path| DwgReader::from_file(p).unwrap().read().unwrap();
    let expected = read(&separate);
    let actual = read(&out);
    for e in expected.entities() {
        assert_eq!(actual.get_entity(e.common().handle), Some(e));
    }
}
