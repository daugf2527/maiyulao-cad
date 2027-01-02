#![cfg(feature = "cli")]
//! Resolve a persistent entity ID on each reopen, with no fallback to a
//! reused handle, a stale placement, a descendant or the first visible row.
mod support;

use acadrust::{
    entities::{Insert, Line},
    tables::{BlockRecord, Layer},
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
fn narrow_fills_keep_their_instances_and_holes_across_pdf() {
    use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, Hatch, PolylineEdge};
    use acadrust::types::Vector2;
    let temp = hermetic_tempdir();
    let dir = temp.path();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.header.insertion_units = 4;
    let strip = |x: f64, y: f64, w: f64, h: f64| {
        [(x,y), (x+w,y), (x+w,y+h), (x,y+h)]
    };
    let width = 2f64.powi(-15);
    for rings in [
        vec![strip(0., 0., 1000., 1000.)],
        vec![strip(50000., 30000., 5000., width)],
        vec![strip(80000., 50000., width, 4000.)],
        vec![[(20000., 20000.), (20000., 21000.), (20000. + width, 20000. + width),
              (22000., 20000.)]],
        vec![strip(60000., 40000., 6000., width * 4.),
             strip(61000., 40000. + width, 4000., width)],
    ] {
        let mut hatch = Hatch::solid();
        for (i, ring) in rings.iter().enumerate() {
            let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
            path.flags.set_external(i == 0);
            path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
                ring.iter().map(|&(x,y)| Vector2::new(x,y)).collect(), true,
            )));
            hatch.add_path(path);
        }
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    }
    DwgWriter::write_to_file(dir.join("in.dwg"), &doc).unwrap();
    let query = |name| call(dir, &["query", name, "--layout", "Model"], true);
    let before = query("in.dwg");
    let origins = call(dir, &["query", "in.dwg", "--origin-index"], true);
    let report = call(dir, &["render", "in.dwg", "--layout", "Model", "-o", "page.pdf"], true);
    assert_eq!(report["degraded"], false, "{report}");
    call(dir, &["import-pdf", "page.pdf", "-o", "back.dwg"], true);
    let after = query("back.dwg");
    assert_eq!(before["total"], 5);
    assert_eq!(after["total"], 5, "{after}");
    for source in before["entities"].as_array().unwrap() {
        let id = origins["instances"].as_array().unwrap().iter()
            .find(|row| row["handle"] == source["handle_hex"]).unwrap()["instance"].as_str().unwrap();
        let matched: Vec<_> = after["entities"].as_array().unwrap().iter()
            .filter(|row| row["pdf_origin"]["instance"] == id).collect();
        assert_eq!(matched.len(), 1, "{id}");
        assert_eq!(matched[0]["etype"], "HATCH");
        let expected = source["area"].as_f64().unwrap();
        let actual = matched[0]["area"].as_f64().unwrap();
        assert!(expected > 0. && (actual - expected).abs() <= expected * 0.001,
                "{id} {actual} vs {expected}");
    }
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
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(
            "PART",
            Vector3::new(x, 0., 0.),
        ))))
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
    doc.add_entity(EntityType::Insert(Box::new(child))).unwrap();
    for x in [0., 100.] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(
            "HOLDER",
            Vector3::new(x, 0., 0.),
        ))))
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
    // #886: the lineage both placements share, and the leaf handle, given as instances.
    let lineage = rows[0]["lineage_id"].as_str().unwrap();
    let wrong = format!("instance:{lineage}");
    let refused = traced(&["measure", "in.dwg", "--source", &wrong], false);
    assert_eq!(refused["error_code"], "STALE_SOURCE");
    let short = format!("instance:{}", rows[0]["handle"].as_str().unwrap());
    traced(&["measure", "in.dwg", "--source", &short], false);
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
    // #886: instance:ID never widens to the lineage, handle, parent or placement chain.
    let by_source = |source: &str| -> Vec<Value> {
        let page = traced(&["doctor", "--replay", "run.jsonl", "--source", source], true);
        page["events"].as_array().unwrap().clone()
    };
    for selector in [wrong.as_str(), short.as_str()] {
        let found = by_source(selector);
        assert_eq!(found.len(), 1, "{selector}: {found:?}");
        assert_eq!(found[0]["data"]["stage"], "measure.source");
        assert_eq!(found[0]["data"]["detail"]["selector"], "instance");
        assert_eq!(found[0]["outcome"], false);
    }
    let other = rows[1]["instance"].as_str().unwrap();
    for (instance, measured) in [(id, true), (other, false)] {
        let found = by_source(format!("instance:{instance}").as_str());
        assert!(!found.is_empty());
        for e in &found {
            let (data, detail) = (&e["data"], &e["data"]["detail"]);
            assert!(
                data["source"] == instance
                    || detail["instance"] == instance
                    || detail["pdf_origin"]["instance"] == instance,
                "{instance}: {e}"
            );
        }
        let success = found
            .iter()
            .any(|e| e["data"]["stage"] == "measure.source" && e["outcome"] == true);
        assert_eq!(success, measured, "{instance}");
    }
    assert_eq!(std::fs::read(&log).unwrap(), before);
    std::fs::write(dir.join("partial.jsonl"), &before[..before.len() - 1]).unwrap();
    traced(
        &["doctor", "--replay", "partial.jsonl", "--limit", "1"],
        false,
    );
}

#[test]
fn recovered_dash_keeps_each_parent_and_an_independent_line_after_reopen() {
    let temp = hermetic_tempdir();
    let dir = temp.path();
    let mut entities: Vec<_> = (0..12)
        .map(|i| json!({"type":"line","start":[i*15,0],"end":[i*15+10,0]}))
        .collect();
    entities.push(json!({"type":"line","start":[0,50],"end":[100,50]}));
    let spec = json!({"units":"mm","entities":entities});
    std::fs::write(dir.join("seed.json"), spec.to_string()).unwrap();
    call(
        dir,
        &["annotate", "--create", "seed.json", "-o", "in.dwg"],
        true,
    );
    call(
        dir,
        &["render", "in.dwg", "--layout", "Model", "-o", "in.pdf"],
        true,
    );
    for name in ["out.dwg", "out.dxf"] {
        let r = eval(
            dir,
            &format!(
                "return cad.importPdf('in.pdf','{name}',{{mode:'recover',useSourceIdentity:true}})"
            ),
        );
        assert_eq!(r["source_entities"], 13);
        assert_eq!(r["unattributed_entities"], 0);
        assert_eq!(r["recover_report"]["groups_merged"], 1);
        let rows = eval(
            dir,
            &format!("return cad.open('{name}').rawEntities({{lineage:true}})"),
        );
        let mut counts = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                assert_eq!(row["lineage"]["unmarked_inputs"], 0);
                row["lineage"]["pdf_origins"].as_array().unwrap().len()
            })
            .collect::<Vec<_>>();
        counts.sort_unstable();
        assert_eq!(counts, [1, 12]);
        let checked = call(
            dir,
            &["query", "in.dwg", "--origin-index", "--returned", name],
            true,
        );
        assert_eq!(checked["returned"]["scanned"], 2);
        assert_eq!(checked["returned"]["matched"], 13);
        let ids: std::collections::HashSet<_> = checked["returned"]["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["origin"]["instance"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 13);
    }
    eval(
        dir,
        "return cad.importPdf('in.pdf','plain.dwg',{mode:'recover',useSourceIdentity:false})",
    );
    let plain = eval(
        dir,
        "return cad.open('plain.dwg').rawEntities({lineage:true})",
    );
    assert!(plain
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["lineage"].get("pdf_origins").is_none()));
}

#[test]
fn source_identity_inserts_keep_the_layer_their_members_were_painted_on() {
    let temp = hermetic_tempdir();
    let dir = temp.path();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.header.insertion_units = 4;
    for name in ["A-WALL", "A-DOOR"] {
        let mut layer = Layer::new(name);
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).unwrap();
    }
    // The usual convention: block members on layer "0", the INSERT on A-DOOR.
    let mut door = BlockRecord::new("DOOR-900");
    door.handle = doc.allocate_handle();
    let owner = door.handle;
    doc.block_records.add(door).unwrap();
    for (x, y) in [(900., 0.), (0., 900.)] {
        let mut line = Line::from_coords(0., 0., 0., x, y, 0.);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let mut wall = Line::from_coords(0., -500., 0., 12000., -500., 0.);
    wall.common.layer = "A-WALL".to_owned();
    doc.add_entity(EntityType::Line(wall)).unwrap();
    for x in [1000., 4000., 7000., 10000.] {
        let mut insert = Insert::new("DOOR-900", Vector3::new(x, 0., 0.));
        insert.common.layer = "A-DOOR".to_owned();
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }
    DxfWriter::new(&doc)
        .write_to_file(dir.join("a.dxf"))
        .unwrap();
    call(
        dir,
        &["render", "a.dxf", "--layout", "Model", "-o", "a.pdf"],
        true,
    );
    let report = eval(
        dir,
        "return cad.importPdf('a.pdf','back.dwg',{mode:'recover',useSourceIdentity:true})",
    );
    assert_eq!(report["recover_report"]["source_inserts_recovered"], 4, "{report}");
    let all = call(dir, &["query", "back.dwg", "--type", "INSERT"], true);
    assert_eq!(all["total"], 4, "{all}");
    let doors = call(
        dir,
        &["query", "back.dwg", "--type", "INSERT", "--layer", "A-DOOR"],
        true,
    );
    assert_eq!(doors["total"], 4, "{doors}");
    let walls = call(
        dir,
        &["query", "back.dwg", "--type", "INSERT", "--layer", "A-WALL"],
        true,
    );
    assert_eq!(walls["total"], 0, "{walls}");
}

#[test]
fn recover_uses_page_bound_placements_for_each_nested_array_cell() {
    let temp = hermetic_tempdir();
    let dir = temp.path();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut part = BlockRecord::new("PART");
    part.handle = doc.allocate_handle();
    let mut holder = BlockRecord::new("HOLDER");
    holder.handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 10., 15., 0.);
    line.common.owner_handle = part.handle;
    let mut child = Insert::new("PART", Vector3::ZERO);
    child.common.owner_handle = holder.handle;
    doc.block_records.add(part).unwrap();
    doc.block_records.add(holder).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc.add_entity(EntityType::Insert(Box::new(child))).unwrap();
    let mut array = Insert::new("HOLDER", Vector3::ZERO);
    array.column_count = 2;
    array.column_spacing = 40.;
    doc.add_entity(EntityType::Insert(Box::new(array))).unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(
        5., 30., 0., 75., 30., 0.,
    )))
    .unwrap();
    DxfWriter::new(&doc)
        .write_to_file(dir.join("a.dxf"))
        .unwrap();
    call(
        dir,
        &["render", "a.dxf", "--layout", "Model", "-o", "a.pdf"],
        true,
    );
    for name in ["back.dwg", "back.dxf"] {
        let report = eval(
            dir,
            &format!(
                "return cad.importPdf('a.pdf','{name}',{{mode:'recover',useSourceIdentity:true}})"
            ),
        );
        let recovery = &report["recover_report"];
        assert_eq!(recovery["source_inserts_recovered"], 2, "{report}");
        assert_eq!(recovery["source_blocks_recovered"], 4);
        assert_eq!(recovery["source_inserts_skipped"], 0);
        let index = call(dir, &["query", name, "--origin-index"], true);
        let mut depths: Vec<_> = index["instances"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["placements"].as_array().unwrap().len())
            .collect();
        depths.sort();
        assert_eq!(depths, [0, 2, 2]);
        let result = call(
            dir,
            &["query", "a.dxf", "--origin-index", "--returned", name],
            true,
        );
        assert_eq!(result["returned"]["matched"], 3);
    }
    let mut pdf = lopdf::Document::load(dir.join("a.pdf")).unwrap();
    let page = pdf.get_pages()[&1];
    let mut content = pdf.get_page_content(page);
    content.extend_from_slice(b"\n0 0 m 1 1 l S\n");
    pdf.change_page_content(page, content).unwrap();
    pdf.save(dir.join("edited.pdf")).unwrap();
    call(dir, &["eval", "--workspace", path_str(dir), "--code",
        "return cad.importPdf('edited.pdf','invalid.dwg',{mode:'recover',useSourceIdentity:true})"], false);
    assert!(!dir.join("invalid.dwg").exists());
    eval(
        dir,
        "return cad.importPdf('edited.pdf','flat.dwg',{mode:'visual',useSourceIdentity:true})",
    );
    pdf.get_dictionary_mut(page)
        .unwrap()
        .remove(b"MaiyulaoPlacementsV1");
    pdf.save(dir.join("old.pdf")).unwrap();
    let old = eval(
        dir,
        "return cad.importPdf('old.pdf','old.dwg',{mode:'recover',useSourceIdentity:true})",
    );
    assert_eq!(old["recover_report"]["source_inserts_recovered"], 0);
}
