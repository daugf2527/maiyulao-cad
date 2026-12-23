#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `cad.query` / `doc.query` follow the flag rules of `maiyulao-cad query` and `cad_query`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};

fn eval(script: &str) -> Result<Value, String> {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "test.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(script, &opts)
        .map(|out| out["result"].clone())
        .map_err(|e| e.to_string())
}

const FIXTURE: &str = r#"
const d = new cad.Drawing({ units: "mm" });
d.block("DOOR", (b) => { b.line(0, 0, 900, 0); b.line(0, 0, 0, 900); });
d.block("WINDOW", (b) => { b.line(0, 0, 1200, 0); });
d.insert("DOOR", 0, 0).insert("DOOR", 5000, 0).insert("WINDOW", 0, 5000);
d.text(0, 8000, "ROOM A", { height: 100 });
d.save("plan.dxf");
const doc = cad.open("plan.dxf");
"#;

fn eval_plan(body: &str) -> Result<Value, String> {
    eval(&format!("{FIXTURE}{body}"))
}

#[test]
fn block_name_groups_count_blocks_and_insert_type_returns_instances() {
    let got = eval_plan(
        r#"
const blocks = cad.query("plan.dxf", { group_by: "block_name" });
const same = doc.query({ group_by: " Block_Name " });
const layers = doc.query({ group_by: "LAYER" });
const inserts = doc.query({ type: "INSERT" });
const lines = doc.query({ type: "LINE", count_only: true });
return {
  scope: blocks.scope, total: blocks.total, groups: blocks.groups,
  same: same.groups, layers: layers.group_by,
  inserts: inserts.instances.length, lines: [lines.scope, lines.total],
};
"#,
    )
    .expect("query script");
    let groups = json!([{ "block_name": "DOOR", "count": 2 }, { "block_name": "WINDOW", "count": 1 }]);
    assert_eq!(
        got,
        json!({
            "scope": "instances", "total": 3, "groups": groups,
            "same": groups, "layers": "layer",
            "inserts": 3, "lines": ["entities", 5],
        })
    );
}

#[test]
fn filters_that_a_query_cannot_apply_are_refused() {
    for (call, want) in [
        (r#"doc.query({ text: "ROOM", count_only: true })"#, "counts cannot combine with text"),
        (r#"doc.query({ text: "ROOM", instances: true })"#, "cannot be combined with `text`"),
        (r#"doc.query({ type: "LINE", group_by: "block_name" })"#, "query INSERT instances separately"),
        (r#"doc.query({ group_by: "color" })"#, "expected 'layer', 'type', or 'block_name'"),
    ] {
        let err = eval_plan(&format!("return {call};")).expect_err(call);
        assert!(err.contains(want), "{call}: {err}");
    }
}
