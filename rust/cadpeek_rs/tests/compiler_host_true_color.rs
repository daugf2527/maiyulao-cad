#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A layer or object with an RGB color reports the exact value in `rgb` and the nearest ACI in
//! `aci` / `color`, instead of ACI 7 (white).

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::entities::Line;
use acadrust::tables::Layer;
use acadrust::{types::Transparency, CadDocument, Color, DxfReader, DxfWriter, EntityType};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::hermetic_tempdir;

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
            "orange_code": ["d.layer(\"ORANGE\", { rgb: [255, 128, 0] });"],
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

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "true_color.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{e}\n{script}"))["result"].clone()
}

fn replay(ws: &Path, result: &Value) -> CadDocument {
    let code = result["code"].as_str().expect("decompiled JS");
    let save = format!("{code}\nreturn d.save(\"replayed.dxf\").ok;");
    assert_eq!(eval(ws, &save), true);
    DxfReader::from_file(ws.join("replayed.dxf"))
        .expect("open")
        .read()
        .expect("reopen DXF")
}

fn percent(value: u8) -> Transparency {
    Transparency::from_percent_points(f64::from(value))
}

#[test]
fn replay_preserves_true_color_inheritance_and_explicit_opaque() {
    let ws = hermetic_tempdir();
    let result = eval(
        ws.path(),
        r#"
const d = new cad.Drawing({units:"mm"});
d.layer("0", {rgb:[13,77,201], transparency:33});
d.layer("GLASS", {rgb:[12,180,240], transparency:50});
d.line([0,0],[100,0],{layer:"GLASS"});
d.line([0,20],[100,20],{layer:"GLASS",color:{rgb:[255,80,12]},transparency:20});
d.line([0,40],[100,40],{layer:"GLASS",color:"ByBlock",transparency:"ByBlock"});
d.line([0,60],[100,60],{layer:"GLASS",color:242,transparency:0});
d.block("CHIP",(b)=>{b.circle([0,0],2,{color:"ByBlock",transparency:"ByBlock"});});
d.insert("CHIP",20,80,{color:{rgb:[57,12,6]},transparency:90});
d.hatch([[0,90],[10,90],[10,100],[0,100]],{pattern:"SOLID",color:{rgb:[6,34,98]},transparency:73});
d.linearDim([0,120],[20,120],{offset:5,color:{rgb:[25,99,21]},transparency:37});
d.save("color.dxf");
return cad.open("color.dxf").decompile();
"#,
    );
    let doc = replay(ws.path(), &result);
    assert_eq!(result["loss_report"]["lossy"], false, "{result}");
    for (name, color, tr) in [
        ("0", Color::from_rgb(13, 77, 201), 33),
        ("GLASS", Color::from_rgb(12, 180, 240), 50),
    ] {
        let layer = doc.layers.get(name).expect("layer");
        assert_eq!(layer.color, color, "{name}");
        assert_eq!(layer.transparency, percent(tr), "{name}");
    }
    let mut lines = Vec::new();
    let mut others = Vec::new();
    for e in doc.model_space_entities() {
        let c = e.common();
        let style = (c.color, c.transparency);
        match e {
            EntityType::Line(line) => lines.push((line.start.y, style)),
            EntityType::Insert(_) => others.push(("insert", style)),
            EntityType::Dimension(_) => others.push(("dimension", style)),
            EntityType::Hatch(_) => others.push(("hatch", style)),
            _ => panic!("unexpected entity"),
        }
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(
        lines,
        [
            (0.0, (Color::ByLayer, Transparency::ByLayer)),
            (20.0, (Color::from_rgb(255, 80, 12), percent(20))),
            (40.0, (Color::ByBlock, Transparency::ByBlock)),
            (60.0, (Color::Index(242), Transparency::OPAQUE)),
        ]
    );
    others.sort_by_key(|(name, _)| *name);
    assert_eq!(
        others,
        [
            ("dimension", (Color::from_rgb(25, 99, 21), percent(37))),
            ("hatch", (Color::from_rgb(6, 34, 98), percent(73))),
            ("insert", (Color::from_rgb(57, 12, 6), percent(90))),
        ]
    );
    let block = doc.block_records.get("CHIP").expect("block");
    let [child] = block.entity_handles.as_slice() else {
        panic!("one member")
    };
    let child = doc.get_entity(*child).expect("circle").common();
    assert_eq!(child.color, Color::ByBlock);
    assert_eq!(child.transparency, Transparency::ByBlock);

    let glass = result["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "GLASS")
        .unwrap();
    assert!(glass["color"].is_number());
    assert_eq!(glass["rgb"], json!([12, 180, 240]));
    assert_eq!(glass["transparency"], 50);
    let lines = result["entities"].as_array().unwrap();
    let line = |y: f64| {
        lines
            .iter()
            .find(|e| e["type"] == "line" && e["from"][1].as_f64() == Some(y))
            .unwrap()
    };
    assert!(line(0.).get("color").is_none() && line(0.).get("transparency").is_none());
    assert_eq!(line(20.)["rgb"], json!([255, 80, 12]));
    assert_eq!(line(40.)["color_mode"], "ByBlock");
    assert_eq!(line(40.)["transparency"], "ByBlock");
    assert_eq!(line(60.)["color"], 242);
    assert_eq!(line(60.)["transparency"], 0);
}

#[test]
fn unrepresentable_transparency_keeps_source_bytes_and_flags_approximation() {
    let ws = hermetic_tempdir();
    let mut doc = CadDocument::new();
    let mut layer = Layer::new("FROSTED");
    layer.transparency = Transparency::Explicit(170);
    doc.layers.add(layer).expect("add layer");
    // Neither a fractional percentage nor >90% is expressible by Drawing.
    for alpha in [1u8, 241] {
        let y = f64::from(alpha);
        let mut line = Line::from_coords(0., y, 0., 40., y, 0.);
        line.common.layer = "FROSTED".to_owned();
        line.common.transparency = Transparency::Explicit(alpha);
        doc.add_entity(EntityType::Line(line)).expect("add line");
    }
    DxfWriter::new(&doc)
        .write_to_file(ws.path().join("alpha.dxf"))
        .expect("write");
    let result = eval(ws.path(), r#"return cad.open("alpha.dxf").decompile();"#);
    let report = &result["loss_report"];
    assert_eq!(report["lossy"], true);
    assert_eq!(report["skipped_by_type"]["ENTITY_TRANSPARENCY"], 2);
    assert_eq!(report["skipped_by_type"]["LAYER_TRANSPARENCY"], 1);
    let entities = result["entities"].as_array().unwrap();
    for (alpha, approx) in [(1, 0), (241, 90)] {
        let e = entities
            .iter()
            .find(|e| e["transparency_alpha"] == alpha)
            .unwrap();
        assert_eq!(e["transparency"], approx);
    }
    let replayed = replay(ws.path(), &result);
    assert_eq!(
        replayed.layers.get("FROSTED").unwrap().transparency,
        percent(67)
    );
    let mut values: Vec<_> = replayed
        .model_space_entities()
        .map(|e| e.common().transparency)
        .collect();
    values.sort();
    assert_eq!(values, [Transparency::OPAQUE, percent(90)]);
}
