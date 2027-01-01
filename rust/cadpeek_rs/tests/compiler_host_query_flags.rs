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
        (r#"cad.query("plan.dxf", { instances: true, include_points: true })"#, "include_points"),
        (r#"doc.query({ type: "INSERT", include_points: true })"#, "already carries its insertion point"),
        (r#"doc.query({ count_only: true, include_points: true })"#, "counts carry no point data"),
        (r#"cad.query("plan.dxf", { group_by: "layer", include_points: true })"#, "counts carry no point data"),
        (r#"doc.query({ type: "LINE", group_by: "block_name" })"#, "query INSERT instances separately"),
        (r#"doc.query({ group_by: "color" })"#, "expected 'layer', 'type', or 'block_name'"),
    ] {
        let err = eval_plan(&format!("return {call};")).expect_err(call);
        assert!(err.contains(want), "{call}: {err}");
    }
}

/// The host passes errors on as text, so a script sees exactly what the command prints.
#[test]
fn query_failures_keep_their_text() {
    let got = eval_plan(
        r#"
const caught = (run) => { try { run(); return null; } catch (e) { return String(e.message); } };
return [
  caught(() => cad.query("plan.dxf", { type: "LINE", instances: true })),
  caught(() => cad.query("plan.dxf", { layout: "FileNotFound" })),
  caught(() => doc.query({ layout: "FileNotFound", count_only: true })),
];
"#,
    )
    .expect("query script");
    let layout = "Layout 'FileNotFound' not found. Available: [\"Model\", \"Layout1\"]";
    assert_eq!(
        got,
        json!([
            "InvalidArgs: query INSERT instances separately from expanded entity types",
            layout,
            layout,
        ])
    );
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

/// Every invalid count the review names, as a JS expression list. `MAX_SAFE+1` is the first
/// integer a JS number cannot name exactly; `-Number.MIN_VALUE` is negative and not integral.
const INVALID_COUNTS: &str = "[-1, 1.5, \"2\", false, [], {}, NaN, Infinity, -Infinity, \
Number.MAX_SAFE_INTEGER + 1, 1e20, Number.MAX_VALUE, -Number.MIN_VALUE]";

/// One entry per public call that takes a count, and the same calls on the native handle
/// (`doc._h`), which skip the JS wrapper. `run(o)` merges the bad count into the call's options.
const COUNT_ENTRIES: &str = r#"
const pageEntries = [
  ["cad.query", (o) => cad.query("plan.dxf", o)],
  ["cad.query.all", (o) => cad.query("plan.dxf", {...o, layout: "all"})],
  ["cad.measure", (o) => cad.measure("plan.dxf", o)],
  ["cad.loops", (o) => cad.measure("plan.dxf", {...o, loops: true})],
  ["cad.all", (o) => cad.measure("plan.dxf", {...o, layout: "all", instances: true})],
  ["cad.rooms", (o) => cad.measure("plan.dxf", {...o, rooms: true})],
  ["doc.query", (o) => doc.query(o)],
  ["doc.query.all", (o) => doc.query({...o, layout: "all"})],
  ["doc.measure", (o) => doc.measure(o)],
  ["doc.loops", (o) => doc.measure({...o, loops: true})],
  ["doc.all", (o) => doc.measure({...o, layout: "all", instances: true})],
  ["doc.rooms", (o) => doc.measure({...o, rooms: true})],
  ["doc.entities", (o) => doc.entities(o)],
  ["doc.raw", (o) => doc.entities({...o, expand_blocks: false})],
  ["doc.rawEntities", (o) => doc.rawEntities(o)],
  ["doc.texts", (o) => doc.texts(o)],
];
const fileEntries = [
  ["cad.inspect", (o) => cad.inspect(".", o)],
  ["cad.audit", (o) => cad.audit(".", o)],
  ["cad.inspect.drawing", (o) => cad.inspect("plan.dxf", o)],
  ["doc.inspect", (o) => doc.inspect(o)],
  ["doc.audit", (o) => doc.audit(o)],
];
const nativePageEntries = [
  ["_h.query", (o) => doc._h.query(o)],
  ["_h.query.all", (o) => doc._h.query({...o, layout: "all"})],
  ["_h.measure", (o) => doc._h.measure(o)],
  ["_h.loops", (o) => doc._h.measure({...o, loops: true})],
  ["_h.all", (o) => doc._h.measure({...o, layout: "all", instances: true})],
  ["_h.rooms", (o) => doc._h.measure({...o, rooms: true})],
  ["_h.entities", (o) => doc._h.entities(o)],
  ["_h.raw", (o) => doc._h.entities({...o, expand_blocks: false})],
  ["_h.rawEntities", (o) => doc._h.rawEntities(o)],
  ["_h.texts", (o) => doc._h.texts(o)],
];
const nativeFileEntries = [
  ["_h.inspect", (o) => doc._h.inspect(o)],
  ["_h.audit", (o) => doc._h.audit(o)],
];
const HOW_TO_FIX = (key) =>
  "Pass an integer from 0 to Number.MAX_SAFE_INTEGER for " + key + ", or null or nothing for the default.";
const ACTUAL = (value) => (typeof value === "number" ? String(value) : typeof value);
function caught(run) {
  try { run(); return null; } catch (e) { return e; }
}
"#;

#[test]
fn invalid_numeric_options_never_fall_back_to_the_first_page_or_all_files() {
    let failures = eval_plan(&format!(
        r#"{COUNT_ENTRIES}
const failures = [];
function check(name, key, value, run) {{
  const o = {{}};
  o[key] = value;
  const e = caught(() => run(o));
  if (e === null) {{ failures.push([name, key, String(value), "accepted"]); return; }}
  const want = "InvalidArgs: " + key + " must be a nonnegative integer";
  if (e.code !== "COACH_INVALID_OPTIONS" || e.name !== "CoachError" || e.message !== want ||
      !e.detail || e.detail.option !== key || e.detail.how_to_fix !== HOW_TO_FIX(key) ||
      e.detail.actual !== ACTUAL(value))
    failures.push([name, key, String(value), String(e.code) + " " + e.message + " " + JSON.stringify(e.detail)]);
}}
let checked = 0;
for (const bad of {INVALID_COUNTS}) {{
  for (const key of ["offset", "limit"])
    for (const [name, run] of pageEntries) {{ check(name, key, bad, run); checked++; }}
  for (const [name, run] of fileEntries) {{ check(name, "max_files", bad, run); checked++; }}
}}
return {{failures, checked}};
"#
    ))
    .expect("exercise invalid options");
    assert_eq!(failures["failures"], json!([]));
    // 13 values × (2 keys × 16 page entries + 5 file entries).
    assert_eq!(failures["checked"], 13 * (2 * 16 + 5));
}

#[test]
fn native_handle_entries_hold_the_same_count_contract_without_the_js_wrapper() {
    let got = eval_plan(&format!(
        r#"{COUNT_ENTRIES}
const failures = [];
let structured = 0, refusedByBridge = 0;
function check(name, key, value, run) {{
  const o = {{}};
  o[key] = value;
  const e = caught(() => run(o));
  if (e === null) {{ failures.push([name, key, String(value), "accepted"]); return; }}
  if (typeof value === "number" && !Number.isFinite(value)) {{
    // JSON cannot hold NaN or the infinities: the VM refuses the call before the host runs.
    if (!String(e.message).includes("non-finite number cannot cross the JSON host boundary"))
      failures.push([name, key, String(value), String(e.code) + " " + e.message]);
    else refusedByBridge++;
    return;
  }}
  // The native error is the wrapper's own, field for field.
  const viaWrapper = caught(() => wrapperError(key, value)) || {{detail: {{}}}};
  if (e.code !== viaWrapper.code || e.name !== viaWrapper.name || e.message !== viaWrapper.message ||
      !e.detail || e.detail.option !== key || e.detail.how_to_fix !== HOW_TO_FIX(key) ||
      e.detail.how_to_fix !== viaWrapper.detail.how_to_fix ||
      e.detail.actual !== ACTUAL(value) || e.detail.actual !== viaWrapper.detail.actual)
    failures.push([name, key, String(value), String(e.code) + " " + e.message + " " + JSON.stringify(e.detail)]);
  else structured++;
}}
function wrapperError(key, value) {{
  const o = {{}};
  o[key] = value;
  return key === "max_files" ? doc.inspect(o) : doc.query(o);
}}
for (const bad of {INVALID_COUNTS}) {{
  for (const key of ["offset", "limit"])
    for (const [name, run] of nativePageEntries) check(name, key, bad, run);
  for (const [name, run] of nativeFileEntries) check(name, "max_files", bad, run);
}}
// Wherever both sides can see the value, they report the same actual, the text String() gives.
const same = [];
for (const bad of [-1, 1.5, "2", false, [], {{}}, Number.MAX_SAFE_INTEGER + 1, 1e20, Number.MAX_VALUE,
                   -Number.MIN_VALUE, 1e21, Math.pow(2, 64)]) {{
  const a = caught(() => doc.query({{offset: bad}})), b = caught(() => doc._h.query({{offset: bad}}));
  const actual = (e) => (e && e.detail ? e.detail.actual : null);
  same.push(actual(a) === actual(b) ? actual(a) : [actual(a), actual(b)]);
}}
return {{failures, structured, refusedByBridge, same}};
"#
    ))
    .expect("exercise native entries");
    assert_eq!(got["failures"], json!([]));
    // 10 finite values × (2 keys × 10 page entries + 2 file entries); 3 non-finite likewise.
    assert_eq!(got["structured"], 10 * (2 * 10 + 2));
    assert_eq!(got["refusedByBridge"], 3 * (2 * 10 + 2));
    assert_eq!(
        got["same"],
        json!([
            "-1",
            "1.5",
            "string",
            "boolean",
            "object",
            "object",
            "9007199254740992",
            "100000000000000000000",
            "1.7976931348623157e+308",
            "-5e-324",
            "1e+21",
            "18446744073709552000"
        ])
    );
}

#[test]
fn uncaught_native_count_error_reports_the_key_and_repair() {
    let err = eval_plan(r#"return doc._h.query({limit: Number.MAX_SAFE_INTEGER + 1});"#).unwrap_err();
    let body: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(body["error_code"], "COACH_INVALID_OPTIONS");
    assert_eq!(body["detail"]["option"], "limit");
    assert_eq!(body["detail"]["actual"], "9007199254740992");
    assert!(body["detail"]["how_to_fix"].as_str().unwrap().contains("limit"));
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
  cad.inspect(".", {max_files: 0}).files_count,
  doc._h.query({offset: Number.MAX_SAFE_INTEGER}).returned,
  doc._h.entities({limit: Number.MAX_SAFE_INTEGER}).length,
  doc.measure({rooms: true, limit: null}).ok,
  doc._h.measure({rooms: true, limit: Number.MAX_SAFE_INTEGER}).ok
];
"#,
    )
    .expect("valid options");
    assert_eq!(result, json!([1, 2, 6, 6, 0, 6, 0, 5, 2, 0, 1, 0, 0, 6, true, true]));
}

#[test]
fn uncaught_numeric_option_error_reports_the_key_and_repair() {
    let err = eval_plan(r#"return cad.query("plan.dxf", {offset: "2"});"#).unwrap_err();
    let body: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(body["error_code"], "COACH_INVALID_OPTIONS");
    assert_eq!(body["detail"]["option"], "offset");
    assert!(body["detail"]["how_to_fix"].as_str().unwrap().contains("offset"));
}

/// Room mode reads `limit` from the one shared count parser and nothing else: the page it
/// returns is the query default, `DEFAULT_QUERY_LIMIT`, with null and absent alike, `0` is
/// unlimited, and `limit` stays a field the room options know while `offset` stays refused.
/// One room more than the default page shows the default actually truncates.
#[test]
fn room_limit_keeps_the_query_default_page_and_stays_a_known_option() {
    use _rust_core::command_dispatch::DEFAULT_QUERY_LIMIT;
    let rooms = DEFAULT_QUERY_LIMIT + 1;
    let script = ROOM_LIMIT_SCRIPT
        .replace("ROOMS", &rooms.to_string())
        .replace("DEFAULT_LIMIT", &DEFAULT_QUERY_LIMIT.to_string());
    let got = eval(&script).expect("room limits");
    let page = |returned: usize| json!([rooms, returned, returned, returned < rooms]);
    let on_every_entry = |returned: usize| json!([page(returned), page(returned), page(returned)]);
    for (case, returned) in [
        ("absent", DEFAULT_QUERY_LIMIT),
        ("nulled", DEFAULT_QUERY_LIMIT),
        ("explicit", DEFAULT_QUERY_LIMIT),
        ("one", 1),
        ("integral_float", 2),
        ("unlimited", rooms),
        ("widest", rooms),
    ] {
        assert_eq!(got[case], on_every_entry(returned), "{case}");
    }
    let misspelt = got["misspelt"].as_str().expect("a misspelt option is refused");
    assert!(
        misspelt.contains("unknown field `lmit`") && misspelt.contains("`limit`"),
        "{misspelt}"
    );
    let offset = got["offset"].as_str().expect("room mode takes no offset");
    assert!(offset.contains("unknown field `offset`"), "{offset}");
}

const ROOM_LIMIT_SCRIPT: &str = r#"
const d = new cad.Drawing({ units: "mm" });
for (let i = 0; i < ROOMS; i++) {
  const x = (i % 16) * 5000, y = Math.floor(i / 16) * 5000;
  d.polyline([[x, y], [x + 4000, y], [x + 4000, y + 4000], [x, y + 4000]], { closed: true, layer: "WALL" });
}
d.save("rooms.dxf");
const doc = cad.open("rooms.dxf");
const page = (r) => [r.total, r.returned, r.rooms.length, r.truncated];
const entries = [
  (o) => cad.measure("rooms.dxf", {...o, rooms: true}),
  (o) => doc.measure({...o, rooms: true}),
  (o) => doc._h.measure({...o, rooms: true}),
];
const pages = (o) => entries.map((run) => page(run(o)));
function refused(o) {
  try { doc.measure({...o, rooms: true}); return null; } catch (e) { return String(e.message); }
}
return {
  absent: pages({}),
  nulled: pages({limit: null}),
  explicit: pages({limit: DEFAULT_LIMIT}),
  one: pages({limit: 1}),
  integral_float: pages({limit: 2.0}),
  unlimited: pages({limit: 0}),
  widest: pages({limit: Number.MAX_SAFE_INTEGER}),
  misspelt: refused({lmit: 1}),
  offset: refused({offset: 0}),
};
"#;

#[test]
fn measure_instances_pages_the_selected_layout_on_both_script_entry_points() {
    let got = eval_plan(
        r#"
const opts = {instances:true, block:"DOOR", limit:1};
const first = cad.measure("plan.dxf", opts);
const second = doc.measure({...opts, layout:"Model", offset:1});
const missing = doc.measure({instances:true, block:"ABSENT"});
const window = cad.measure("plan.dxf", {instances:true, bbox:[4900,-100,6000,1000]});
return [
  [first.ok, second.ok, missing.ok],
  [typeof first.doc_id, first.doc_id === second.doc_id, missing.doc_id === first.doc_id],
  [typeof first.snapshot_version, first.snapshot_version === doc.query({instances:true}).snapshot_version,
   second.snapshot_version === first.snapshot_version, missing.snapshot_version === first.snapshot_version],
  [first.active_layout, first.total, first.returned, first.truncated, first.next_offset],
  [first.layout_selection_reason, first.overlapping_block_duplicates_count,
   "dynamic_bom_variants" in first, "dynamic_bom_variants" in missing],
  [second.total, second.offset, second.returned, second.truncated, second.instances[0].x],
  [missing.total, missing.instances.length],
  [window.total, window.instances[0].x],
  doc.measure().total_inserts
];
"#,
    )
    .expect("measure instances");
    assert_eq!(
        got,
        json!([
            [true, true, true],
            ["string", true, true],
            ["string", true, true, true],
            ["Model", 2, 1, true, 1],
            ["measure_defaults_to_model_space", 0, false, false],
            [2, 1, 1, false, 5000],
            [0, 0],
            [1, 5000],
            3
        ])
    );
}

#[test]
fn script_measure_keeps_calibrated_totals_while_paging_instances_under_a_saved_unit() {
    // #1321 x #1417: a conflicting saved unit must not override the calibrated
    // totals, and must not block the unit-free instance page on the same entry point.
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/takeoff_bench/01_dimlfac10_unitless.dxf"),
        ws.path().join("calibrated.dxf"),
    )
    .expect("copy calibrated fixture");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "test.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let script = r#"
const ctx = {context: {base_unit: "inch"}};
const conflict = (r) => (r.degraded_reasons || []).includes("unit_context_conflicts_with_calibration");
const totals = cad.measure("calibrated.dxf", ctx);
const loops = cad.measure("calibrated.dxf", {...ctx, loops: true});
const pages = cad.measure("calibrated.dxf", {...ctx, instances: true});
const matched = cad.measure("calibrated.dxf", {context: {base_unit: "cm"}});
return [
  [totals.total_net_area_m2, totals.area_m2_confidence, totals.units_source === "context_verified", totals.degraded, conflict(totals)],
  [loops.total_net_area_m2, loops.area_m2_confidence, loops.units_source === "context_verified", conflict(loops)],
  [pages.ok, Array.isArray(pages.instances), typeof pages.total, pages.units_source, conflict(pages)],
  [matched.total_net_area_m2, matched.area_m2_confidence, conflict(matched)],
];
"#;
    let got = eval_cad_script(script, &opts)
        .map(|out| out["result"].clone())
        .expect("measure with saved unit");
    // Script results cross the JS boundary, which has a single number type: an
    // integral area comes back as a JSON integer, so the exact value is `24`.
    assert_eq!(
        got,
        json!([
            [24, "conflicted", false, true, true],
            [24, "conflicted", false, true],
            [true, true, "number", "context_verified", false],
            [24, "context_verified", false]
        ])
    );
}
