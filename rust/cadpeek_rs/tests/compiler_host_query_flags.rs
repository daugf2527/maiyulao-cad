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

#[test]
fn room_mode_returns_evidence_on_both_measure_entry_points() {
    let result = eval_plan(
        r#"
const a = cad.measure("plan.dxf", {rooms:true});
const b = doc.measure({rooms:true});
const ordinary = doc.measure({rooms:false});
return [a.ok, a.rooms.length, a.total, a.doc_id, b.doc_id, b.rooms, b.rooms_meta,
        b.degraded, typeof ordinary.rooms];
"#,
    )
    .expect("measure rooms");
    assert_eq!(result[0], true);
    assert_eq!(result[1], result[2]);
    assert!(result[3].is_string());
    assert_eq!(result[3], result[4]);
    assert_eq!(result[5].as_array().unwrap().len() as u64, result[2]);
    assert!(result[6].is_object());
    assert!(result[7].is_boolean());
    assert_eq!(result[8], "undefined");
}

#[test]
fn room_measurement_rejects_ignored_filters_and_mixed_modes() {
    for opts in [
        "{rooms:'true'}",
        "{rooms:true,loops:true}",
        "{rooms:true,layout:'all'}",
        "{rooms:true,source:'1'}",
        "{rooms:true,layer:[5]}",
        "{rooms:true,offset:4}",
        "{rooms:true,limit:-1}",
        "{rooms:true,include_hidden:true}",
    ] {
        eval_plan(&format!("return doc.measure({opts});")).expect_err(opts);
    }
}

#[test]
fn invalid_numeric_options_never_fall_back_to_the_first_page_or_all_files() {
    let failures = eval_plan(
        r#"
const failures = [];
function check(name, key, value, run) {
  try { run(); failures.push([name, key, value, "accepted"]); }
  catch (e) {
    if (e.code !== "COACH_INVALID_OPTIONS" || e.name !== "CoachError" ||
        !e.message.includes(key) || e.detail.option !== key || !e.detail.how_to_fix.includes(key))
      failures.push([name, key, value, e.message]);
  }
}
const unsafe = Number.MAX_SAFE_INTEGER + 1;
for (const bad of [-1, 1.5, "2", false, [], {}, NaN, Infinity, -Infinity, unsafe, 1e20, Number.MAX_VALUE, -Number.MIN_VALUE]) {
  for (const key of ["offset", "limit"]) {
    const opts = {};
    opts[key] = bad;
    check("query", key, bad, () => cad.query("plan.dxf", opts));
    check("doc.query", key, bad, () => doc.query(opts));
    check("measure", key, bad, () => cad.measure("plan.dxf", opts));
    check("loops", key, bad, () => doc.measure({...opts, loops: true}));
    check("all", key, bad, () => doc.measure({...opts, layout: "all", instances: true}));
    check("entities", key, bad, () => doc.entities(opts));
    check("raw", key, bad, () => doc.entities({...opts, expand_blocks: false}));
    check("rawEntities", key, bad, () => doc.rawEntities(opts));
    check("texts", key, bad, () => doc.texts(opts));
  }
  check("inspect", "max_files", bad, () => cad.inspect(".", {max_files: bad}));
  check("audit", "max_files", bad, () => cad.audit(".", {max_files: bad}));
}
return failures;
"#,
    )
    .expect("exercise invalid options");
    assert_eq!(failures, json!([]));
}

#[test]
fn valid_page_windows_keep_null_defaults_and_zero_limit_semantics() {
    let result = eval_plan(
        r#"
const page = cad.query("plan.dxf", {offset: 1, limit: 2.0});
const all = doc.query({offset: null, limit: 0});
const rows = doc.entities({limit: null});
const widest = doc.query({offset: -0, limit: Number.MAX_SAFE_INTEGER});
return [
  page.offset, page.returned, all.returned, rows.length,
  widest.offset, widest.returned,
  doc.entities({offset: Number.MAX_SAFE_INTEGER}).length,
  doc.entities({offset: 1, limit: 0}).length,
  doc.entities({expand_blocks: false, offset: 1, limit: 2}).length,
  doc.texts({offset: 1}).length,
  cad.inspect(".", {max_files: null}).files_count,
  cad.inspect(".", {max_files: 0}).files_count
];
"#,
    )
    .expect("valid options");
    assert_eq!(result, json!([1, 2, 6, 6, 0, 6, 0, 5, 2, 0, 1, 0]));
}

#[test]
fn uncaught_numeric_option_error_reports_the_key_and_repair() {
    let err = eval_plan(r#"return cad.query("plan.dxf", {offset: "2"});"#).unwrap_err();
    let body: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(body["error_code"], "COACH_INVALID_OPTIONS");
    assert_eq!(body["detail"]["option"], "offset");
    assert!(body["detail"]["how_to_fix"].as_str().unwrap().contains("offset"));
}
