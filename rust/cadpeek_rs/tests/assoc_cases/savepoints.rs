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
