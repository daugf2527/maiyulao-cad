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

#[test]
fn trace_nested_placement_from_model_through_pdf_and_replay_without_writing() {
    let temp = hermetic_tempdir();
    let dir = temp.path();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut part = BlockRecord::new("PART");
    part.handle = doc.allocate_handle();
    let mut holder = BlockRecord::new("HOLDER");
    holder.handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 20., 10., 0.);
    line.common.owner_handle = part.handle;
    let mut child = Insert::new("PART", Vector3::new(0., 0., 0.));
    child.common.owner_handle = holder.handle;
    doc.block_records.add(part).unwrap();
    doc.block_records.add(holder).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc.add_entity(EntityType::Insert(child)).unwrap();
    for x in [0., 100.] {
        doc.add_entity(EntityType::Insert(Insert::new(
            "HOLDER",
            Vector3::new(x, 0., 0.),
        )))
        .unwrap();
    }
    DwgWriter::write_to_file(dir.join("in.dwg"), &doc).unwrap();
    let log = dir.join("run.jsonl");
    let traced = |args: &[&str], ok: bool| -> Value {
        let out = hermetic_cmd()
            .current_dir(dir)
            .env("MAIYULAO_TRACE_JSONL", &log)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            ok,
            "{args:?}: {} {}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let origins = traced(&["query", "in.dwg", "--origin-index"], true);
    let rows = origins["instances"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["lineage_id"], rows[1]["lineage_id"]);
    assert_ne!(rows[0]["instance"], rows[1]["instance"]);
    assert_eq!(rows[0]["placements"].as_array().unwrap().len(), 2);
    let id = rows[0]["instance"].as_str().unwrap();
    let src = format!("instance:{id}");
    let m = traced(&["measure", "in.dwg", "--source", &src], true);
    assert_eq!(
        m["entity"]["insert_handle_path"],
        rows[0]["insert_handle_path"]
    );
    assert_eq!(m["length_xy"], 20.0_f64.hypot(10.));
    traced(
        &["render", "in.dwg", "--source", &src, "-o", "one.png"],
        true,
    );
    traced(
        &["render", "in.dwg", "--layout", "Model", "-o", "out.pdf"],
        true,
    );
    traced(
        &[
            "eval",
            "--workspace",
            path_str(dir),
            "--code",
            "return cad.importPdf('out.pdf','copy.dwg',{useSourceIdentity:true})",
        ],
        true,
    );
    let matched = traced(
        &[
            "query",
            "in.dwg",
            "--origin-index",
            "--returned",
            "copy.dwg",
        ],
        true,
    );
    assert_eq!(matched["returned"]["matched"], 2);
    assert_eq!(matched["returned"]["nested"], 2);
    let failed = traced(
        &[
            "query",
            "in.dwg",
            "--source",
            "instance:00000000000000000000000000000001",
        ],
        false,
    );
    assert_eq!(failed["error_code"], "STALE_SOURCE");
    traced(&["measure", "in.dwg", "--layout", "Model"], true);
    let before = std::fs::read(&log).unwrap();
    let inner = rows[0]["placements"][1]["lineage_id"].as_str().unwrap();
    let parents = traced(
        &["doctor", "--replay", "run.jsonl", "--source", inner],
        true,
    );
    assert!(parents["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["data"]["stage"] == "render.placement"
            && e["data"]["detail"]["placements"][1]["lineage_id"] == inner));
    let reference = m["entity"]["source_ref"].as_str().unwrap();
    let lengths = traced(
        &["doctor", "--replay", "run.jsonl", "--source", reference],
        true,
    );
    assert!(lengths["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["data"]["stage"] == "measure.contribution"
            && e["data"]["detail"]["length_before_xclip"] == m["length_xy"]));
    let events = traced(&["doctor", "--replay", "run.jsonl", "--source", id], true);
    assert_eq!(events["complete"], true);
    for stage in [
        "measure.source",
        "render.source",
        "render.placement",
        "pdf.mark",
        "pdf.import",
        "query.returned",
    ] {
        assert!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["data"]["stage"] == stage),
            "{stage} {events}"
        );
    }
    assert_eq!(std::fs::read(&log).unwrap(), before);
    std::fs::write(dir.join("partial.jsonl"), &before[..before.len() - 1]).unwrap();
    traced(
        &["doctor", "--replay", "partial.jsonl", "--limit", "1"],
        false,
    );
}
