#![cfg(feature = "cli")]
//! Every call reopens on disk. No cached state or file name can supply the answer.
mod support;
use acadrust::{entities::Line, CadDocument, DwgWriter, DxfVersion, EntityType};
use serde_json::{json, Value};
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(dir: &Path, args: &[&str]) -> Value {
    let output = hermetic_cmd()
        .current_dir(dir)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn eval(dir: &Path, file: &str, call: &str) -> Value {
    let script = format!("return cad.open('{file}').{call}");
    run(
        dir,
        &["eval", "--workspace", path_str(dir), "--code", &script],
    )["result"]
        .clone()
}

fn edit(dir: &Path, input: &str, output: &str, op: Value) {
    let version = eval(dir, input, "snapshotVersion()");
    let body = json!({"snapshot_version":version,"operations":[op]});
    std::fs::write(dir.join("edit.json"), body.to_string()).unwrap();
    let r = run(
        dir,
        &["annotate", input, "--edit", "edit.json", "-o", output],
    );
    assert_eq!(r["readback_verified"], true);
}

#[test]
fn entity_lineage_survives_split_join_and_handle_reuse() {
    for version in [DxfVersion::AC1021, DxfVersion::AC1032] {
        let tmp = hermetic_tempdir();
        let dir = tmp.path();
        let mut d = CadDocument::with_version(version);
        let h = d
            .add_entity(EntityType::Line(Line::from_coords(
                0., 0., 0., 100., 0., 0.,
            )))
            .unwrap();
        let key = format!("{:X}", h.value());
        DwgWriter::write_to_file(dir.join("original.dwg"), &d).unwrap();
        let rows = "rawEntities({lineage:true})";
        let initial = eval(dir, "original.dwg", rows);
        let id = initial[0]["lineage"]["id"].as_str().unwrap();
        edit(
            dir,
            "original.dwg",
            "cut.dwg",
            json!({"op":"break","handle_hex":key,"at":[30,0]}),
        );
        let cut = eval(dir, "cut.dwg", rows);
        let parts = cut.as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_ne!(parts[0]["lineage"]["id"], parts[1]["lineage"]["id"]);
        for part in parts {
            assert_ne!(part["lineage"]["id"], id);
            assert_eq!(part["lineage"]["parents"], json!([id]));
        }
        let other = parts.iter().find(|p| p["handle"] != key).unwrap();
        edit(
            dir,
            "cut.dwg",
            "joined.dwg",
            json!({"op":"join","handles":[key,other["handle"]]}),
        );
        // The in-place LINE variant keeps the first handle, but both inputs
        // must still be recorded as parents of the new live identity.
        edit(
            dir,
            "cut.dwg",
            "straight.dwg",
            json!({"op":"join","result":"line","handles":[key,other["handle"]]}),
        );
        let line = eval(dir, "straight.dwg", rows);
        assert_eq!(line[0]["handle"], key);
        assert_eq!(line[0]["lineage"]["parents"].as_array().unwrap().len(), 2);
        for part in parts {
            assert_ne!(line[0]["lineage"]["id"], part["lineage"]["id"]);
            assert!(line[0]["lineage"]["parents"].as_array().unwrap().contains(&part["lineage"]["id"]));
        }
        let current = eval(dir, "joined.dwg", rows);
        let joined = &current[0]["lineage"];
        let diff = run(dir, &["diff", "original.dwg", "joined.dwg"]);
        let steps = &diff["lineage"]["transitions"];
        assert_eq!(steps[0]["inputs"], json!([id]));
        assert_eq!(steps[0]["operation"], "break");
        assert_eq!(steps[0]["outputs"], steps[1]["inputs"]);
        assert_eq!(steps[1]["operation"], "join");
        assert_eq!(steps[1]["outputs"], json!([joined["id"]]));
        let root = eval(dir, "joined.dwg", &format!("lineage({{id:'{id}'}})"));
        assert_eq!(root["retired_by"], "break");
        let mut children = root["children"].as_array().unwrap().clone();
        let mut parents = joined["parents"].as_array().unwrap().clone();
        assert_eq!(parents.len(), 2);
        children.sort_by_key(Value::to_string);
        parents.sort_by_key(Value::to_string);
        assert_eq!(children, parents);
        for parent in parents {
            let retired = eval(dir, "joined.dwg", &format!("lineage({{id:{parent}}})"));
            assert_eq!(retired["retired_by"], "join");
            assert_eq!(retired["children"], json!([joined["id"]]));
        }
    }
}

#[test]
fn entity_lineage_branch_copies_do_not_alias() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let spec = json!({"units":"mm","entities":[{"type":"line","from":[0,0],"to":[100,0]}]});
    std::fs::write(dir.join("draw.json"), spec.to_string()).unwrap();
    let created = run(
        dir,
        &["annotate", "--create", "draw.json", "-o", "start.dxf"],
    );
    let h = &created["entities"][0]["handle_hex"];
    let rows = "rawEntities({lineage:true})";
    let src = eval(dir, "start.dxf", rows);
    let branches = ["one.dxf", "two.dxf"].map(|out| {
        edit(
            dir,
            "start.dxf",
            out,
            json!({"op":"copy","handle_hex":h,"etype":"LINE","delta":[0,50]}),
        );
        let current = eval(dir, out, rows);
        let copy = current
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["handle"] != *h)
            .unwrap();
        assert_eq!(copy["lineage"]["parents"], json!([src[0]["lineage"]["id"]]));
        copy.clone()
    });
    assert_eq!(branches[0]["handle"], branches[1]["handle"]);
    assert_ne!(branches[0]["lineage"]["id"], branches[1]["lineage"]["id"]);
    let diff = run(dir, &["diff", "one.dxf", "two.dxf"]);
    let steps = &diff["lineage"]["transitions"];
    assert_eq!(steps[0]["side"], "a");
    assert_eq!(steps[1]["side"], "b");
    assert_eq!(steps[0]["inputs"], steps[1]["inputs"]);
    assert_ne!(steps[0]["outputs"], steps[1]["outputs"]);
}

#[test]
fn id_targets_are_checked_before_publication() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.add_entity(EntityType::Line(Line::from_coords(
        0., 0., 0., 100., 0., 0.,
    )))
    .unwrap();
    DwgWriter::write_to_file(dir.join("in.dwg"), &doc).unwrap();
    let rows = "rawEntities({lineage:true})";
    let original = eval(dir, "in.dwg", rows);
    let id = &original[0]["lineage"]["id"];
    let action = format!("beginEdit().move({id},0,5).commit('move.dwg')");
    eval(dir, "in.dwg", &action);
    let moved = eval(dir, "move.dwg", rows);
    assert_eq!(&moved[0]["lineage"]["id"], id);
    let version = eval(dir, "move.dwg", "snapshotVersion()");
    let cut = json!({"op":"break","lineage_id":id,"at":[30,5]});
    for (ops, code) in [
        (
            json!([cut,{"op":"move","lineage_id":id,"etype":"LINE","delta":[1,0]}]),
            "STALE_SOURCE",
        ),
        (
            json!([{"op":"delete","lineage_id":id,"handle_hex":moved[0]["handle"],"etype":"LINE"}]),
            "INVALID_ARGS",
        ),
        (
            json!([{"op":"delete","lineage_id":"00000000000000000000000000000000","etype":"LINE"}]),
            "STALE_SOURCE",
        ),
    ] {
        let body = json!({"snapshot_version":version,"operations":ops});
        std::fs::write(dir.join("edit.json"), body.to_string()).unwrap();
        let result = hermetic_cmd()
            .current_dir(dir)
            .args([
                "annotate",
                "move.dwg",
                "--edit",
                "edit.json",
                "-o",
                "bad.dwg",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(!result.status.success());
        let err: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(err["error_code"], code, "{err}");
        assert!(!dir.join("bad.dwg").exists());
    }
    edit(dir, "move.dwg", "cut.dwg", cut);
    let parts = eval(dir, "cut.dwg", rows);
    let ids = parts
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["lineage"]["id"])
        .collect::<Vec<_>>();
    edit(
        dir,
        "cut.dwg",
        "join.dwg",
        json!({"op":"join","lineage_ids":ids}),
    );
    let joined = eval(dir, "join.dwg", rows);
    assert_eq!(joined[0]["lineage"]["parents"].as_array().unwrap().len(), 2);
}

#[test]
fn blockify_retires_split_inputs_and_preserves_individual_members() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let spec = json!({
        "version":"AC1032", "units":"mm",
        "entities":[{"type":"line","from":[0,0],"to":[100,0]}]
    });
    std::fs::write(dir.join("draw.json"), spec.to_string()).unwrap();
    let src = run(dir, &["annotate", "--create", "draw.json", "-o", "start.dwg"]);
    edit(dir, "start.dwg", "cut.dwg", json!({
        "op":"break","handle_hex":src["entities"][0]["handle_hex"],"at":[30,0]
    }));
    let rows = "rawEntities({lineage:true})";
    let cut = eval(dir, "cut.dwg", rows);
    let ids = json!([cut[0]["lineage"]["id"], cut[1]["lineage"]["id"]]);
    edit(dir, "cut.dwg", "block.dwg", json!({
        "op":"blockify","name":"PART","lineage_ids":ids
    }));
    let after = eval(dir, "block.dwg", rows);
    let insert = &after[0]["lineage"];
    assert_eq!(insert["op"], "blockify");
    assert_eq!(insert["parents"], ids);
    for id in ids.as_array().unwrap() {
        let old = eval(dir, "block.dwg", &format!("lineage({{id:{id}}})"));
        assert_eq!(old["retired_by"], "blockify");
        let children = old["children"].as_array().unwrap();
        assert_eq!(children.len(), 2);
        assert!(children.contains(&insert["id"]));
        let member = children.iter().find(|v| **v != insert["id"]).unwrap();
        let info = eval(dir, "block.dwg", &format!("lineage({{id:{member}}})"));
        assert_eq!(info["parents"], json!([id]));
        assert_eq!(info["op"], "copy");
    }
}
