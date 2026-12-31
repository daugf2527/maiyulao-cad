#![cfg(all(feature = "cli", feature = "agent-compiler"))]

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{types::Transparency, Color, DwgReader, DxfReader, EntityType};
use serde_json::Value;
use std::path::Path;

fn hermetic_tempdir() -> tempfile::TempDir {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    ws
}

fn eval(ws: &Path, code: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "color_tr_grad.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts).expect("eval script")["result"].clone()
}

fn eval_err(ws: &Path, code: &str) -> String {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "color_tr_grad_err.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts)
        .expect_err("expected script error")
        .to_string()
}

#[test]
fn gradient_enforces_two_colors_for_dxf_453_compatibility() {
    let ws = hermetic_tempdir();
    let err3 = eval_err(
        ws.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.hatch([[0, 0], [100, 0], [100, 100], [0, 100]], {
  gradient: {
    name: "LINEAR",
    colors: [
      { pos: 0.0, rgb: [10, 20, 30] },
      { pos: 0.5, rgb: [100, 120, 140] },
      { pos: 1.0, rgb: [240, 250, 255] },
    ],
  },
});
return d.save("bad3.dwg");
"#,
    );
    assert!(
        err3.contains("exactly 2 colors")
            && err3.contains("453")
            && err3.contains("Fix: pass 2 stops"),
        "{err3}"
    );

    let err1 = eval_err(
        ws.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.hatch([[0, 0], [100, 0], [100, 100], [0, 100]], {
  gradient: {
    name: "LINEAR",
    colors: [{ pos: 0.0, rgb: [10, 20, 30] }],
  },
});
return d.save("bad1.dwg");
"#,
    );
    assert!(err1.contains("exactly 2 colors") && err1.contains("453"), "{err1}");

    let ok = eval(
        ws.path(),
        r#"
const make = () => {
  const d = new cad.Drawing({ units: "mm" });
  d.hatch([[0, 0], [100, 0], [100, 100], [0, 100]], {
    gradient: {
      name: "SPHERICAL",
      colors: [
        { pos: 0.0, rgb: [255, 220, 80] },
        { pos: 1.0, rgb: [40, 80, 200] },
      ],
    },
  });
  return d;
};
return { dxf: make().save("ok2.dxf").ok, dwg: make().save("ok2.dwg").ok };
"#,
    );
    assert_eq!(ok["dxf"], true);
    assert_eq!(ok["dwg"], true);

    let dxf_text = std::fs::read_to_string(ws.path().join("ok2.dxf")).expect("read dxf");
    let lines: Vec<&str> = dxf_text.lines().map(str::trim).collect();
    let code_453: Vec<&str> = lines
        .windows(2)
        .filter(|w| w[0] == "453")
        .map(|w| w[1])
        .collect();
    assert_eq!(code_453, vec!["2"], "DXF must encode group code 453 = 2");
    let doc = DwgReader::from_file(ws.path().join("ok2.dwg"))
        .expect("open dwg")
        .read()
        .expect("read dwg");
    let hatch_count = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Hatch(h) if h.gradient_color.enabled => Some(h.gradient_color.colors.len()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(hatch_count, vec![2]);
}

#[test]
fn truecolor_and_transparency_roundtrip_in_dxf_and_dwg() {
    let ws = hermetic_tempdir();
    let res = eval(
        ws.path(),
        r#"
const make = () => {
  const d = new cad.Drawing({ units: "mm" });
  d.layer("GLASS", { rgb: [12, 180, 240], transparency: 50 });
  d.line([0, 0], [100, 0], { layer: "GLASS" });
  d.line([0, 20], [100, 20], { layer: "GLASS", color: { rgb: [255, 80, 12] }, transparency: 20 });
  d.line([0, 40], [100, 40], { layer: "GLASS", color: "ByBlock", transparency: "ByBlock" });
  return d;
};
return { dxf: make().save("tc_tr.dxf").ok, dwg: make().save("tc_tr.dwg").ok };
"#,
    );
    assert_eq!(res["dxf"], true);
    assert_eq!(res["dwg"], true);

    for (label, doc) in [
        (
            "dxf",
            DxfReader::from_file(ws.path().join("tc_tr.dxf"))
                .expect("open dxf")
                .read()
                .expect("read dxf"),
        ),
        (
            "dwg",
            DwgReader::from_file(ws.path().join("tc_tr.dwg"))
                .expect("open dwg")
                .read()
                .expect("read dwg"),
        ),
    ] {
        let glass = doc.layers.get("GLASS").expect("GLASS layer");
        assert_eq!(glass.color, Color::from_rgb(12, 180, 240), "{label} layer rgb");
        assert_eq!(
            glass.transparency,
            Transparency::from_percent_points(50.0),
            "{label} layer transparency"
        );
        let mut lines: Vec<_> = doc
            .model_space_entities()
            .filter_map(|e| match e {
                EntityType::Line(l) => Some(l),
                _ => None,
            })
            .collect();
        lines.sort_by(|a, b| a.start.y.total_cmp(&b.start.y));
        assert_eq!(lines.len(), 3, "{label}");
        assert_eq!(lines[0].common.color, Color::ByLayer, "{label}");
        assert_eq!(lines[0].common.transparency, Transparency::ByLayer, "{label}");
        assert_eq!(lines[1].common.color, Color::from_rgb(255, 80, 12), "{label}");
        assert_eq!(
            lines[1].common.transparency,
            Transparency::from_percent_points(20.0),
            "{label}"
        );
        assert_eq!(lines[2].common.color, Color::ByBlock, "{label}");
        assert_eq!(lines[2].common.transparency, Transparency::ByBlock, "{label}");
    }

    let bad_layer_tr = eval_err(
        ws.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("BAD", { transparency: "ByLayer" });
d.line([0, 0], [10, 0], { layer: "BAD" });
return d.save("bad.dxf");
"#,
    );
    assert!(
        bad_layer_tr.contains("layer transparency")
            && bad_layer_tr.contains("Fix: pass e.g. transparency: 50"),
        "{bad_layer_tr}"
    );

    let bad_pct = eval_err(
        ws.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.line([0, 0], [10, 0], { transparency: 95 });
return d.save("bad_pct.dxf");
"#,
    );
    assert!(
        bad_pct.contains("0..90") && bad_pct.contains("Fix: pass e.g. transparency: 50"),
        "{bad_pct}"
    );
}

#[test]
fn render_warns_when_legacy_drawing_has_gradient_exceeding_two_colors() {
    use acadrust::entities::hatch::{
        BoundaryEdge, BoundaryPath, BoundaryPathFlags, Hatch, HatchGradientPattern, PolylineEdge,
    };
    use acadrust::{CadDocument, DxfWriter, Vector3};

    let ws = hermetic_tempdir();
    let dxf = ws.path().join("legacy3.dxf");
    let png = ws.path().join("legacy3.png");
    let mut doc = CadDocument::new();
    let mut h = Hatch::solid();
    let mut flags = BoundaryPathFlags::POLYLINE;
    flags.set_external(true);
    let mut bp = BoundaryPath::with_flags(flags);
    bp.add_edge(BoundaryEdge::Polyline(PolylineEdge {
        vertices: vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
            Vector3::new(100.0, 100.0, 0.0),
            Vector3::new(0.0, 100.0, 0.0),
        ],
        is_closed: true,
    }));
    h.add_path(bp);
    let mut gp = HatchGradientPattern::new();
    gp.enabled = true;
    gp.name = "LINEAR".to_owned();
    gp.add_color(0.0, Color::from_rgb(255, 0, 0));
    gp.add_color(0.5, Color::from_rgb(0, 255, 0));
    gp.add_color(1.0, Color::from_rgb(0, 0, 255));
    h.gradient_color = gp;
    doc.add_entity(EntityType::Hatch(Box::new(h))).expect("add hatch");
    DxfWriter::new(&doc).write_to_file(&dxf).expect("write legacy3.dxf");

    let out = _rust_core::render::render_file_with_options(
        dxf.to_str().unwrap(),
        png.to_str().unwrap(),
        "Model",
        false,
        "light",
        None,
        400,
        256,
        None,
        None,
        false,
        &[],
        None,
    )
    .expect("render legacy3.dxf");
    assert!(
        out.degraded_reasons
            .iter()
            .any(|r| r.starts_with("hatch_gradient_exceeds_2_colors(1):")),
        "expected 453>2 compatibility warning: {:?}",
        out.degraded_reasons
    );
}

#[test]
fn edited_layers_keep_the_same_color_and_transparency_as_new_layers() {
    let ws = hermetic_tempdir();
    let result = eval(
        ws.path(),
        r#"
        return ["dxf", "dwg"].map(ext => {
            const d = new cad.Drawing({ units: "mm" });
            d.line(0, 0, 100, 0).save("base." + ext);
            const tx = cad.open("base." + ext).beginEdit();
            tx.layer("GLASS", { rgb: [12, 180, 240], transparency: 50 });
            tx.layer("INDEX", { color: 3, plot: false });
            tx.line(0, 10, 100, 10, { layer: "GLASS" });
            tx.line(0, 20, 100, 20, { layer: "INDEX" });
            return tx.commit("edited." + ext, { strict: true }).published;
        });
        "#,
    );
    assert_eq!(result, serde_json::json!([true, true]));
    for doc in [
        DxfReader::from_file(ws.path().join("edited.dxf")).unwrap().read().unwrap(),
        DwgReader::from_file(ws.path().join("edited.dwg")).unwrap().read().unwrap(),
    ] {
        let glass = doc.layers.get("GLASS").unwrap();
        assert_eq!(glass.color, Color::from_rgb(12, 180, 240));
        assert_eq!(glass.transparency, Transparency::from_percent_points(50.0));
        let index = doc.layers.get("INDEX").unwrap();
        assert_eq!(index.color, Color::from_index(3));
        assert!(!index.is_plottable);
    }
}

#[test]
fn invalid_layer_options_do_not_add_an_edit_step() {
    let ws = hermetic_tempdir();
    let result = eval(
        ws.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 100, 0).save("base.dxf");
        const tx = cad.open("base.dxf").beginEdit();
        const errors = [{ rbg: [4, 5, 6] }, { color: "red" }, { plot: 1 }].map(opts => {
            try { tx.layer("CHECK", opts); return "accepted"; }
            catch (e) { return e.code; }
        });
        tx.layer("CHECK", { color: 5 }).line(0, 10, 100, 10, { layer: "CHECK" });
        return [errors, tx.commit("copy.dxf").published];
        "#,
    );
    assert_eq!(result, serde_json::json!([
        ["COACH_UNKNOWN_OPTION", "COACH_INVALID_COLOR", "COACH_INVALID_OPTIONS"], true
    ]));
}

#[test]
fn ac1021_rejects_non_default_transparency_on_layers_entities_and_save_override() {
    let ws = hermetic_tempdir();
    let result = eval(
        ws.path(),
        r#"
        const capture = fn => { try { fn(); return "accepted"; } catch (e) { return e.message || String(e); } };
        const errLayer = capture(() => {
            const d = new cad.Drawing({ units: "mm", version: "AC1021" });
            d.layer("T_LAYER", { transparency: 30 });
            d.line(0, 0, 10, 0, { layer: "T_LAYER" });
            d.save("bad_layer.dwg");
        });
        const errEntity = capture(() => {
            const d = new cad.Drawing({ units: "mm", version: "AC1021" });
            d.line(0, 0, 10, 0, { transparency: 25 });
            d.save("bad_entity.dwg");
        });
        const errSaveOverride = capture(() => {
            const d = new cad.Drawing({ units: "mm" });
            d.line(0, 0, 10, 0, { transparency: 40 });
            d.save("bad_override.dwg", { version: "AC1021" });
        });
        const dOk = new cad.Drawing({ units: "mm", version: "AC1021" });
        dOk.layer("ZERO_TR", { transparency: 0 });
        dOk.line(0, 0, 10, 0, { layer: "ZERO_TR", transparency: "ByLayer" });
        const okSave = dOk.save("ok_ac1021.dwg");
        return { errLayer, errEntity, errSaveOverride, ok: okSave.ok };
        "#,
    );
    assert_eq!(result["ok"], true, "{result}");
    for key in ["errLayer", "errEntity", "errSaveOverride"] {
        let msg = result[key].as_str().unwrap_or("");
        assert!(msg.contains("AC1024"), "{key}: expected AC1024+ version guard error, got: {msg}");
    }
}
