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
