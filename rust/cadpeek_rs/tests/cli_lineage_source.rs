#![cfg(feature = "cli")]
//! Resolve a persistent entity ID on each reopen, with no fallback to a
//! reused handle, a stale placement, a descendant or the first visible row.
mod support;

use acadrust::{
    entities::{Insert, Line},
    tables::BlockRecord,
    types::Vector3,
    CadDocument, DwgWriter, DxfVersion, DxfWriter, EntityType,
};
use serde_json::{json, Value};
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn call(dir: &Path, args: &[&str], ok: bool) -> Value {
    let output = hermetic_cmd()
        .current_dir(dir)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        ok,
        "{args:?}: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn eval(dir: &Path, code: &str) -> Value {
    call(
        dir,
        &["eval", "--workspace", path_str(dir), "--code", code],
        true,
    )["result"]
        .clone()
}

fn edit(dir: &Path, from: &str, to: &str, operation: Value) {
    let version = eval(dir, &format!("return cad.open('{from}').snapshotVersion()"));
    let body = json!({"snapshot_version":version,"operations":[operation]});
    std::fs::write(dir.join("edit.json"), body.to_string()).unwrap();
    let result = call(
        dir,
        &["annotate", from, "--edit", "edit.json", "-o", to],
        true,
    );
    assert_eq!(result["readback_verified"], true);
}

#[test]
fn source_follows_move_but_rejects_a_reused_handle_after_split() {
    for version in [DxfVersion::AC1021, DxfVersion::AC1032] {
        let temp = hermetic_tempdir();
        let dir = temp.path();
        let mut doc = CadDocument::with_version(version);
        let h = doc
            .add_entity(EntityType::Line(Line::from_coords(
                0., 0., 0., 100., 0., 0.,
            )))
            .unwrap();
        DwgWriter::write_to_file(dir.join("before.dwg"), &doc).unwrap();
        let handle = format!("{:X}", h.value());
        let old = call(dir, &["query", "before.dwg", "--source", &handle], true);
        let old_ref = old["entities"][0]["source_ref"].as_str().unwrap();
        let row = eval(
            dir,
            "return cad.open('before.dwg').rawEntities({lineage:true})[0]",
        );
        let id = row["lineage"]["id"].as_str().unwrap();
        let original = call(dir, &["query", "before.dwg", "--source", id], true);
        assert_eq!(original["entity"]["source_ref"], old_ref);

        edit(
            dir,
            "before.dwg",
            "moved.dwg",
            json!({"op":"move","handle_hex":handle,"etype":"LINE","delta":[0,25]}),
        );
        let stale = call(dir, &["query", "moved.dwg", "--source", old_ref], false);
        assert_eq!(stale["error_code"], "STALE_SOURCE");
        let moved = call(
            dir,
            &["query", "moved.dwg", "--source", &id.to_ascii_uppercase()],
            true,
        );
        assert_eq!(moved["entity"]["lineage_id"], id);
        assert_eq!(moved["entity"]["handle_hex"], handle);
        let current = moved["entity"]["source_ref"].as_str().unwrap();
        assert_ne!(current, old_ref);
        let measured = call(dir, &["measure", "moved.dwg", "--source", id], true);
        assert_eq!(measured["length_xy"], 100.0);
        assert_eq!(measured["entity"]["source_ref"], current);
        let rendered = call(
            dir,
            &["render", "moved.dwg", "--source", id, "-o", "cli.png"],
            true,
        );
        assert_eq!(rendered["entity"]["source_ref"], current);
        let scripted = eval(
            dir,
            &format!(
                r#"
            const d = cad.open('moved.dwg');
            const opts = {{source:'{id}'}};
            const q = d.query(opts);
            const m = cad.measure('moved.dwg', opts);
            const r = d.render('js.png', opts);
            return [q.entity.source_ref, m.length_xy, r.entity.source_ref,
                    d.measure({{source:q.entity.source_ref}}).length_xy,
                    cad.query('moved.dwg', opts).entity.lineage_id];
        "#
            ),
        );
        assert_eq!(scripted[0], current);
        assert_eq!(scripted[1].as_f64(), Some(100.));
        assert_eq!(scripted[2], current);
        assert_eq!(scripted[3].as_f64(), Some(100.));
        assert_eq!(scripted[4], id);
        assert_eq!(
            std::fs::read(dir.join("cli.png")).unwrap(),
            std::fs::read(dir.join("js.png")).unwrap()
        );

        edit(
            dir,
            "moved.dwg",
            "cut.dwg",
            json!({"op":"break","handle_hex":handle,"at":[30,25]}),
        );
        for verb in ["query", "measure"] {
            let gone = call(dir, &[verb, "cut.dwg", "--source", id], false);
            assert_eq!(gone["error_code"], "STALE_SOURCE");
        }
        let gone = call(
            dir,
            &["render", "cut.dwg", "--source", id, "-o", "absent.png"],
            false,
        );
        assert_eq!(gone["error_code"], "STALE_SOURCE");
        assert!(!dir.join("absent.png").exists());
        let parts = eval(
            dir,
            "return cad.open('cut.dwg').rawEntities({lineage:true})",
        );
        let mut lengths = parts
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                let child = part["lineage"]["id"].as_str().unwrap();
                call(dir, &["measure", "cut.dwg", "--source", child], true)["length_xy"]
                    .as_f64()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        lengths.sort_by(f64::total_cmp);
        assert_eq!(lengths, [30., 70.]);
    }
}

#[test]
fn a_repeated_block_child_requires_a_specific_source_ref() {
    let temp = hermetic_tempdir();
    let dir = temp.path();
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 20., 0., 0.);
    line.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    for x in [0., 100.] {
        doc.add_entity(EntityType::Insert(Insert::new(
            "PART",
            Vector3::new(x, 0., 0.),
        )))
        .unwrap();
    }
    DxfWriter::new(&doc)
        .write_to_file(dir.join("array.dxf"))
        .unwrap();
    let rows = call(dir, &["query", "array.dxf", "--type", "LINE"], true);
    let handle = rows["entities"][0]["handle_hex"].as_str().unwrap();
    let instances = call(dir, &["query", "array.dxf", "--source", handle], true);
    assert_eq!(instances["total"], 2);
    let id = eval(
        dir,
        &format!("return cad.open('array.dxf').lineage({{handle:'{handle}'}}).id"),
    );
    let error = call(
        dir,
        &["measure", "array.dxf", "--source", id.as_str().unwrap()],
        false,
    );
    assert_eq!(error["error_code"], "AMBIGUOUS_SOURCE");
    for instance in instances["entities"].as_array().unwrap() {
        let key = instance["source_ref"].as_str().unwrap();
        let measured = call(dir, &["measure", "array.dxf", "--source", key], true);
        assert_eq!(measured["entity"]["source_ref"], key);
        assert_eq!(measured["length_xy"], 20.);
    }
}
