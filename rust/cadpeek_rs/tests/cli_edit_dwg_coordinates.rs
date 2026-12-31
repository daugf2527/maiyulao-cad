#![cfg(feature = "cli")]
//! A move adds exactly its delta to the coordinates of an R2013 DWG (#802).
use acadrust::{CadDocument, DwgReader, DxfVersion, EntityType, Vector3};
use serde_json::json;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

/// The ends of the line and the place of the block reference, with their handles.
fn places(path: &Path) -> (CadDocument, [(String, Vec<Vector3>); 2]) {
    let doc = DwgReader::from_file(path).expect("open DWG").read().expect("read DWG");
    let model = doc.block_records.get("*Model_Space").expect("model space");
    let entities: Vec<_> = model.entity_handles.iter().filter_map(|h| doc.get_entity(*h)).collect();
    let id = |e: &EntityType| format!("{:X}", e.common().handle.value());
    let line = entities.iter().find_map(|e| match e {
        EntityType::Line(l) => Some((id(e), vec![l.start, l.end])),
        _ => None,
    });
    let insert = entities.iter().find_map(|e| match e {
        EntityType::Insert(i) => Some((id(e), vec![i.insert_point])),
        _ => None,
    });
    let found = [line.expect("line"), insert.expect("block reference")];
    (doc, found)
}

#[test]
fn moves_in_an_r2013_dwg_add_exactly_the_delta_802() {
    let dir = hermetic_tempdir();
    let (plan, edit) = (dir.path().join("plan.dwg"), dir.path().join("edit.json"));
    // The coordinates of LINE 2C7 and INSERT 783 in the sample. They need all 17 digits.
    let code = r#"
        const d = new cad.Drawing({ units: "mm", version: "AC1027" });
        d.block("ITEM", b => b.line(0, 0, 1, 0));
        d.line(3.5925339989093885, 1.477241896180196, 6.8635470339795575, 1.477241896180196);
        d.insert("ITEM", -208.14953276960784, 8.990124365984101);
        return d.save("plan.dwg");"#;
    let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
    let made = run_json(&args, dir.path(), "create");
    assert_eq!(made["ok"], true, "{made}");
    let (doc, before) = places(&plan);
    assert_eq!(doc.version, DxfVersion::AC1027);
    assert_eq!(before[0].1[0].x, 3.5925339989093885);
    let args = ["query", path_str(&plan), "--dependencies", &before[0].0, "--json"];
    let snapshot = run_json(&args, dir.path(), "snapshot")["snapshot_version"].clone();

    for delta in [[100.0, 0.0], [0.0, 5.0], [12.5, -0.75], [123.456, 1000.0]] {
        let operations: Vec<_> = [("LINE", &before[0].0), ("INSERT", &before[1].0)]
            .map(|(etype, h)| json!({"op": "move", "handle_hex": h, "etype": etype, "delta": delta}))
            .to_vec();
        let edits = json!({"snapshot_version": snapshot, "operations": operations});
        std::fs::write(&edit, edits.to_string()).expect("write edit");
        let out = dir.path().join(format!("moved_{}_{}.dwg", delta[0], delta[1]));
        let args = ["annotate", path_str(&plan), "--edit", path_str(&edit), "-o", path_str(&out), "--json"];
        let saved = run_json(&args, dir.path(), "edit");
        assert_eq!(saved["ok"], true, "{saved}");
        let (_, after) = places(&out);
        for ((id, from), (moved_id, to)) in before.iter().zip(&after) {
            assert_eq!(id, moved_id);
            let expected: Vec<_> =
                from.iter().map(|p| Vector3::new(p.x + delta[0], p.y + delta[1], p.z)).collect();
            assert_eq!(to, &expected, "{delta:?}");
        }
    }
}
