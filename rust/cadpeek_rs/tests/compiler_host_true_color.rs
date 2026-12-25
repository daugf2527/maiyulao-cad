#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A layer or object with an RGB color reports the exact value in `rgb` and the nearest ACI in
//! `aci` / `color`, instead of ACI 7 (white).

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::entities::Line;
use acadrust::tables::Layer;
use acadrust::{CadDocument, Color, DxfWriter, EntityType};
use serde_json::{json, Value};

fn line_on(layer: &str, color: Color, y: f64) -> EntityType {
    let mut line = Line::from_coords(0.0, y, 0.0, 1000.0, y, 0.0);
    line.common.layer = layer.to_owned();
    line.common.color = color;
    EntityType::Line(line)
}

/// `ORANGE` has RGB 255,128,0 (closest to ACI 30), `IDX` has ACI 30, and a line on `IDX` has its
/// own RGB red.
fn eval_fixture(body: &str) -> Value {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    let mut doc = CadDocument::new();
    doc.layers
        .add(Layer::with_color("ORANGE", Color::from_rgb(255, 128, 0)))
        .expect("add ORANGE");
    doc.layers
        .add(Layer::with_color("IDX", Color::from_index(30)))
        .expect("add IDX");
    doc.add_entity(line_on("ORANGE", Color::ByLayer, 0.0)).expect("add line");
    doc.add_entity(line_on("IDX", Color::ByLayer, 100.0)).expect("add line");
    doc.add_entity(line_on("IDX", Color::from_rgb(255, 0, 0), 200.0))
        .expect("add line");
    DxfWriter::new(&doc)
        .write_to_file(ws.path().join("tc.dxf"))
        .expect("write fixture dxf");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "true_color.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let script = format!("const doc = cad.open(\"tc.dxf\");\n{body}");
    match eval_cad_script(&script, &opts) {
        Ok(out) => out["result"].clone(),
        Err(err) => panic!("script failed: {err}"),
    }
}

#[test]
fn layer_lists_report_rgb_and_nearest_aci() {
    let got = eval_fixture(
        r#"
const pick = (rows) => rows
  .filter((l) => l.name === "ORANGE" || l.name === "IDX")
  .map((l) => [l.name, l.color, l.rgb ?? null])
  .sort();
const code = doc.decompile().code;
return {
  summary: pick(doc.summary().layers),
  decompile: pick(doc.decompile().layers),
  orange_code: code.split("\n").filter((l) => l.includes('d.layer("ORANGE"')),
};
"#,
    );
    let layers = json!([["IDX", 30, null], ["ORANGE", 30, [255, 128, 0]]]);
    assert_eq!(
        got,
        json!({
            "summary": layers,
            "decompile": layers,
            "orange_code": ["d.layer(\"ORANGE\", { color: 30 });"],
        })
    );
}

#[test]
fn query_rows_report_rgb_and_nearest_aci() {
    let got = eval_fixture(
        r#"
const rows = doc.query({ type: "LINE" }).entities
  .map((e) => [e.layer, e.aci, e.rgb ?? null])
  .sort();
const raw = doc.rawEntities({ type: "LINE" }).map((e) => [e.layer, e.color]).sort();
return { rows, raw };
"#,
    );
    assert_eq!(
        got,
        json!({
            "rows": [["IDX", 1, [255, 0, 0]], ["IDX", 30, null], ["ORANGE", 30, [255, 128, 0]]],
            "raw": [["IDX", 1], ["IDX", 30], ["ORANGE", 30]],
        })
    );
}
