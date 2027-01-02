#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A `cad.Drawing` runs in the order the script is written: a dimension or snap written after a
//! fillet, trim, mirror or offset measures the edited geometry, and it can measure what the edit
//! made by its id (#1349).

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};
use std::path::Path;

/// `dims(path)` gives the x range of each line on y = 0 and the text of each dimension of a saved
/// file. `wall()` starts a drawing with one 100 mm line named `wall`.
const HELPERS: &str = r#"
const dims = (path) => {
  const doc = cad.open(path, { layout: "Model" });
  const rows = doc.query({ include_hidden: true }).entities;
  const out = {
    wall: rows.filter((e) => e.etype === "LINE" && e.bbox[1] === 0 && e.bbox[3] === 0)
      .map((e) => [e.bbox[0], e.bbox[2]]),
    dims: rows.filter((e) => e.etype === "DIMENSION").map((e) => e.text),
  };
  doc.close();
  return out;
};
const wall = () => {
  const d = new cad.Drawing({ units: "mm" });
  d.addLine([0, 0], [100, 0], { id: "wall" });
  return d;
};
const err = (f) => { try { f(); return ""; } catch (e) { return (e.code || "") + " " + e.message; } };
"#;

fn workspace() -> tempfile::TempDir {
    let ws = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    ws
}

fn run(ws: &Path, body: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        max_instructions: 50_000_000,
        filename: "edit_order.js".to_owned(),
        ..Default::default()
    };
    eval_cad_script(&format!("{HELPERS}\n{body}"), &opts)
        .map(|out| out["result"].clone())
        .unwrap_or_else(|e| panic!("script failed: {e}"))
}

#[test]
fn a_reference_after_an_edit_measures_the_edited_geometry() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
let d = wall();
d.addLine([50, -10], [50, 10], { id: "cut" });
d.trim("wall", "cut", [80, 0]);
d.alignedDim(null, null, { of: "wall", offset: 5 });
d.save("trim.dxf");
d = wall();
d.addLine([0, 0], [0, 100], { id: "post" });
d.fillet("wall", "post", 10);
d.linearDim(cad.snap.endpoint("wall", { end: "start" }), cad.snap.endpoint("wall", { end: "end" }),
  { axis: "x", offset: -10 });
d.save("fillet.dwg");
return [dims("trim.dxf"), dims("fillet.dwg")];
"#,
    );
    assert_eq!(
        got,
        json!([{"wall": [[0, 50]], "dims": ["50"]}, {"wall": [[10, 100]], "dims": ["90"]}])
    );
}

#[test]
fn what_an_edit_makes_can_be_measured_by_its_id() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.addLine([0, 0], [0, 100], { id: "post" });
d.offset("wall", 20, "left", { id: "o" });
d.mirror("wall", [[0, 50], [100, 50]], { id: "m" });
d.fillet("wall", "post", 10, { id: "f" });
d.alignedDim(null, null, { of: "o", offset: 5 });
d.alignedDim(null, null, { of: "m", offset: 5 });
d.radialDim("f");
d.save("ids.dxf");
return dims("ids.dxf").dims;
"#,
    );
    assert_eq!(got, json!(["100", "100", "R10"]));
}

#[test]
fn a_reference_before_an_edit_keeps_what_it_measured() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.addLine([50, -10], [50, 10], { id: "cut" });
d.alignedDim(null, null, { of: "wall", offset: 5 });
d.trim("wall", "cut", [80, 0]);
d.save("before.dxf");
return dims("before.dxf");
"#,
    );
    assert_eq!(got, json!({"wall": [[0, 50]], "dims": ["100"]}));
}

#[test]
fn a_chain_after_an_edit_continues_the_dimension_written_before_it() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.linearDim([0, 0], [30, 0], { axis: "x", offset: -20 });
d.trim("wall", d.addLine([50, -10], [50, 10]), [80, 0]);
d.add({ type: "dimension", chain: true, axis: "x", to: [50, 0] });
d.linearDim([0, 0], [10, 0], { axis: "x", offset: -40 });
d.save("chain.dxf");
return dims("chain.dxf").dims;
"#,
    );
    assert_eq!(got, json!(["30", "20", "10"]));
}

#[test]
fn the_spec_lists_a_reference_after_an_edit_as_an_operation_and_plain_objects_stay() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.trim("wall", d.addLine([50, -10], [50, 10]), [80, 0]);
d.line(0, 30, 10, 30);
d.addCircle(0, 0, 3);
d.alignedDim(null, null, { of: "wall", offset: 5 });
const spec = d.toSpec();
return {
  entities: spec.entities.map((e) => e.type),
  operations: spec.operations.map((o) => o.op + (o.type ? ":" + o.type : "")),
};
"#,
    );
    assert_eq!(
        got,
        json!({"entities": ["line", "line", "line", "circle"], "operations": ["trim", "add:dimension"]})
    );
}

#[test]
fn a_reference_after_an_edit_and_a_save_still_measures_the_edited_geometry() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.trim("wall", d.addLine([50, -10], [50, 10]), [80, 0]);
d.save("first.dxf");
d.alignedDim(null, null, { of: "wall", offset: 5 });
d.save("second.dxf");
return [dims("first.dxf"), dims("second.dxf")];
"#,
    );
    assert_eq!(
        got,
        json!([{"wall": [[0, 50]], "dims": []}, {"wall": [[0, 50]], "dims": ["50"]}])
    );
}

#[test]
fn a_closed_drawing_refuses_a_reference_after_an_edit() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.offset("wall", 5, "left");
d.close();
return err(() => d.alignedDim(null, null, { of: "wall" }));
"#,
    );
    let text = got.as_str().expect("error text");
    assert!(text.starts_with("COACH_DRAWING_CLOSED"), "{text}");
}

#[test]
fn one_edit_and_more_than_10000_references_still_save() {
    // An object written after an edit is an `add` operation. It counts toward max_entities, not
    // toward the 10000 edits, and the operations stream in chunks like the objects.
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.trim("wall", d.addLine([50, -10], [50, 10]), [80, 0]);
const end = cad.snap.endpoint("wall", { end: "end" });
for (let i = 1; i <= 10050; i++) d.add({ type: "line", from: end, to: [60, i] });
let spec = "";
try { d.toSpec(); } catch (e) { spec = e.code; }
const r = d.save("many.dxf");
const doc = cad.open("many.dxf", { layout: "Model" });
const first = doc.query({ include_hidden: true, limit: 0 }).entities
  .filter((e) => e.etype === "LINE" && e.bbox[3] === 1).map((e) => e.bbox[0]);
doc.close();
return { ok: r.ok, created: r.entities_created, spec: spec, first: first };
"#,
    );
    assert_eq!(got["ok"], json!(true), "{got}");
    assert_eq!(got["spec"], json!("COACH_SPEC_STREAMED"), "{got}");
    assert!(got["created"].as_u64().unwrap() >= 10_052, "{got}");
    // The snap read the trimmed wall, whose end is at x = 50.
    assert_eq!(got["first"], json!([50]), "{got}");
}

#[test]
fn references_after_an_edit_count_toward_max_entities() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = new cad.Drawing({ units: "mm", max_entities: 5 });
d.addLine([0, 0], [100, 0], { id: "wall" });
d.offset("wall", 5, "left");
for (let i = 1; i <= 10; i++) d.linearDim([0, 0], [100, 0], { axis: "x", offset: -i });
return err(() => d.save("capped.dxf"));
"#,
    );
    let text = got.as_str().expect("error text");
    assert!(text.contains("max_entities (5)"), "{text}");
}

#[test]
fn more_than_10000_edits_are_still_refused() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
return err(() => { for (let i = 0; i < 10050; i++) d.offset("wall", 1 + i, "left"); d.save("edits.dxf"); });
"#,
    );
    let text = got.as_str().expect("error text");
    assert!(text.contains("maximum 10000 drawing operations"), "{text}");
}

#[test]
fn a_spec_with_one_edit_and_more_than_1024_references_compiles() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.trim("wall", d.addLine([50, -10], [50, 10]), [80, 0]);
for (let i = 1; i <= 1100; i++) d.linearDim([0, 0], [50, 0], { axis: "x", offset: -i });
const spec = d.toSpec();
const r = cad.create(spec, "spec.dxf");
return { ops: spec.operations.length, ok: r.ok };
"#,
    );
    assert_eq!(got, json!({"ops": 1101, "ok": true}));
}

#[test]
fn an_edit_in_a_block_builder_is_refused_and_a_reference_there_stays_in_the_block() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"
const d = wall();
d.offset("wall", 5, "left");
const refused = err(() => d.block("B", (b) => {
  b.addLine([0, 0], [100, 0], { id: "l" });
  b.offset("l", 5, "left");
  b.alignedDim(null, null, { of: "l", offset: 5 });
}));
// The drawing has an edit queued; the block's own dimension still belongs to the block.
d.block("C", (b) => {
  b.addLine([0, 0], [40, 0], { id: "k" });
  b.alignedDim(null, null, { of: "k", offset: 5 });
});
const blocks = d.toSpec().blocks;
return { refused: refused, c: blocks.filter((b) => b.name === "C").map((b) => b.entities.map((e) => e.type)) };
"#,
    );
    let refused = got["refused"].as_str().expect("error text");
    assert!(refused.starts_with("COACH_EDIT_IN_BLOCK"), "{refused}");
    assert_eq!(got["c"], json!([["line", "dimension"]]));
}

/// Model objects of a saved DXF from the first drawn to the last: `fill` for the hatch, `late`
/// for the line on y = 30, `other` for the rest.
fn drawn(path: &Path) -> Vec<&'static str> {
    let doc = acadrust::DxfReader::from_file(path).expect("open dxf").read().expect("read dxf");
    let block = doc.block_records.get("*Model_Space").expect("Model");
    cad_kernel::sort_order::SortOrderIndex::build(&doc)
        .ordered_handles(block.handle, &block.entity_handles)
        .into_iter()
        .filter_map(|h| doc.get_entity(h))
        .map(|e| match e {
            acadrust::EntityType::Hatch(_) => "fill",
            acadrust::EntityType::Line(l) if l.start.y == 30.0 => "late",
            _ => "other",
        })
        .collect()
}

#[test]
fn a_reference_after_an_edit_is_drawn_after_the_plain_objects_written_after_it() {
    // An associative fill written after an edit is an `add` operation. Operations run after all
    // objects, so the fill is drawn on top of a plain line written after it, in the session and in
    // the spec. A `draw_order` operation at the end of the spec puts it back under the line.
    let ws = workspace();
    run(
        ws.path(),
        r#"
const build = () => {
  const d = wall();
  d.addLine([50, -10], [50, 10], { id: "cut" });
  const room = d.addRect(0, 20, 40, 20);
  d.trim("wall", "cut", [80, 0]);
  d.hatch({ refs: [room] }, { associative: true, pattern: "SOLID", id: "fill" });
  d.addLine([0, 30], [40, 30]);
  return d;
};
build().save("session.dxf");
const spec = build().toSpec();
cad.create(spec, "spec.dxf");
spec.operations.push({ op: "draw_order", handles: ["fill"], to: "back" });
cad.create(spec, "back.dxf");
return true;
"#,
    );
    for file in ["session.dxf", "spec.dxf"] {
        let order = drawn(&ws.path().join(file));
        assert_eq!(order.last(), Some(&"fill"), "{file}: {order:?}");
        assert!(order.contains(&"late"), "{file}: {order:?}");
    }
    let order = drawn(&ws.path().join("back.dxf"));
    assert_eq!(order.first(), Some(&"fill"), "back.dxf: {order:?}");
}

/// DIMTXT and DIMCEN of the Standard style of a saved DXF.
fn standard_sizes(path: &Path) -> (f64, f64) {
    let doc = acadrust::DxfReader::from_file(path).expect("open dxf").read().expect("read dxf");
    let style = doc.dim_styles.get("Standard").expect("Standard");
    (style.dimtxt, style.dimcen)
}

#[test]
fn a_dimension_after_an_edit_sizes_the_default_label_like_one_without_the_edit() {
    // No dimension_height: the label is 1/24 of the shortest numeric span. A dimension written
    // after an edit is an `add` operation and must count, in the session and in the spec.
    let ws = workspace();
    run(
        ws.path(),
        r#"
const build = (edit, before) => {
  const d = wall();
  d.addLine([50, -10], [50, 10], { id: "cut" });
  if (before) d.linearDim([0, 0], [4800, 0], { axis: "x", offset: -10 });
  if (edit) d.trim("wall", "cut", [80, 0]);
  if (before) d.add({ type: "dimension", axis: "x", start: [0, 0], end: [2400, 0], offset: -20 });
  else d.linearDim([0, 0], [4800, 0], { axis: "x", offset: -10 });
  return d;
};
for (const before of [false, true]) {
  for (const edit of [false, true]) {
    const name = (before ? "before" : "after") + (edit ? "-edit" : "-plain") + ".dxf";
    build(edit, before).save("session-" + name);
    cad.create(build(edit, before).toSpec(), "spec-" + name);
  }
}
return true;
"#,
    );
    // Only a dimension after the edit: 4800 / 24. One before (4800) and a shorter one after (2400,
    // given as `start`/`end`): 2400 / 24. DIMCEN follows DIMTXT.
    for (case, h) in [("after", 200.0), ("before", 100.0)] {
        for path in ["session", "spec"] {
            for mode in ["plain", "edit"] {
                let file = format!("{path}-{case}-{mode}.dxf");
                assert_eq!(standard_sizes(&ws.path().join(&file)), (h, h * 0.5), "{file}");
            }
        }
    }
}

#[test]
fn late_plain_entity_does_not_shift_numeric_continue_from_dimension_refs() {
    let ws = workspace();
    let out = run(
        ws.path(),
        r#"
const build = () => {
  const d = new cad.Drawing();
  d.addLine([0, 0], [100, 0], { id: "w" });
  d.addLine([50, -10], [50, 10], { id: "c" });
  d.trim("w", "c", [80, 0]);
  d.linearDim([0, 0], [10, 0], { axis: "x", offset: -5 });
  d.linearDim([0, 0], [30, 0], { axis: "x", offset: -15 });
  d.raw({ type: "dimension", continue_from: 4, to: [50, 0] });
  return d;
};
const d = build();
d.save("r1.dxf");
d.line(500, 500, 600, 600);
d.save("r2.dxf");
d.close();
const s = build();
s.line(500, 500, 600, 600);
cad.create(s.toSpec(), "spec.dxf");
return [dims("r1.dxf").dims.sort(), dims("r2.dxf").dims.sort(), dims("spec.dxf").dims.sort()];
"#,
    );
    assert_eq!(out, json!([["10", "20", "30"], ["10", "20", "30"], ["10", "20", "30"]]));
}

#[test]
fn max_entities_limit_is_independent_of_block_vs_edit_submission_order() {
    let ws = workspace();
    let out = run(
        ws.path(),
        r#"
const check = (blockFirst) => {
  const d = new cad.Drawing({ max_entities: 3 });
  try {
    d.addLine([0, 0], [100, 0], { id: "w" });
    d.addLine([50, -10], [50, 10], { id: "c" });
    if (blockFirst) d.block("B", b => b.line(0, 0, 1, 1));
    d.trim("w", "c", [80, 0]);
    d.line(cad.snap.endpoint("w", { end: "end" }), [70, 4]);
    if (!blockFirst) d.block("B", b => b.line(0, 0, 1, 1));
    d.save(blockFirst ? "bf.dxf" : "ef.dxf");
    return "ok";
  } catch (e) {
    return String(e.message).includes("max_entities") ? "limit" : String(e.message);
  } finally {
    d.close();
  }
};
const centerCheck = (withTrim) => {
  const d = new cad.Drawing({ max_entities: 4 });
  try {
    d.addLine([0, 0], [100, 0], { id: "w" });
    d.addLine([50, -10], [50, 10], { id: "c" });
    d.centerMark([10, 10], { radius: 10, size: 2 });
    d.block("B", b => b.line(0, 0, 1, 1));
    if (withTrim) d.trim("w", "c", [80, 0]);
    d.save(withTrim ? "ct.dxf" : "cp.dxf");
    return "ok";
  } catch (e) {
    return String(e.message).includes("max_entities") ? "limit" : String(e.message);
  } finally {
    d.close();
  }
};
return [check(true), check(false), centerCheck(false), centerCheck(true)];
"#,
    );
    assert_eq!(out, json!(["limit", "limit", "limit", "limit"]));
}
