#![cfg(feature = "cli")]

use acadrust::entities::{MText, Text};
use acadrust::tables::TextStyle;
use acadrust::{CadDocument, DxfReader, DxfWriter, EntityType, Vector3};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

fn eval(workspace: &Path, code: &str) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(["eval", "--workspace"])
        .arg(workspace)
        .args(["--code", code]);
    let output = cmd.output().expect("run CLI");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut out: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    out["result"].take()
}

#[test]
fn decompile_preserves_shx_text_styles_and_replays_losslessly() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let dec = eval(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.textStyle("NOTE", { font_file: "romans.shx", width_factor: 0.8 });
d.textStyle("CJK", { font_file: "simplex.shx", bigfont_file: "gbcbig.shx" });
d.block("TAG", (b) => {
  b.text(0, 0, "BLK", { height: 2.5, style: "NOTE" });
});
d.text(0, 20, "NOTE_TXT", { height: 2.5, style: "NOTE" });
d.mtext(0, 10, "CJK_MTXT", { height: 3.0, width: 40, style: "CJK" });
d.insert("TAG", [10, 0]);
d.save("a.dxf");
const dec = cad.open("a.dxf").decompile();
return { code: dec.code, loss: dec.loss_report, entities: dec.entities };
"#,
    );
    let code = dec["code"].as_str().expect("code");
    assert_eq!(dec["loss"]["lossy"], json!(false), "loss={}", dec["loss"]);
    assert!(
        code.contains(r#"d.textStyle("NOTE", { font_file: "romans.shx", width_factor: 0.8 });"#),
        "code={code}"
    );
    assert!(
        code.contains(r#"d.textStyle("CJK", { font_file: "simplex.shx", bigfont_file: "gbcbig.shx" });"#),
        "code={code}"
    );
    assert!(code.contains(r#"style: "NOTE""#), "code={code}");
    assert!(code.contains(r#"style: "CJK""#), "code={code}");

    let entities = dec["entities"].as_array().expect("entities");
    assert!(entities.iter().any(|e| e["type"] == "text" && e["style"] == "NOTE"));
    assert!(entities.iter().any(|e| e["type"] == "mtext" && e["style"] == "CJK"));

    let replay = format!(
        "{code}\nd.save(\"b.dxf\");\nreturn true;\n"
    );
    eval(ws, &replay);

    let doc = DxfReader::from_file(ws.join("b.dxf")).unwrap().read().unwrap();
    let note = doc.text_styles.get("NOTE").expect("NOTE style");
    assert_eq!(note.font_file, "romans.shx");
    assert!((note.width_factor - 0.8).abs() < 1e-6);
    let cjk = doc.text_styles.get("CJK").expect("CJK style");
    assert_eq!(cjk.font_file, "simplex.shx");
    assert_eq!(cjk.big_font_file, "gbcbig.shx");

    let mut saw_text = false;
    let mut saw_mtext = false;
    let mut saw_blk_text = false;
    for e in doc.entities() {
        match e {
            EntityType::Text(t) if t.value == "NOTE_TXT" => {
                assert_eq!(t.style, "NOTE");
                saw_text = true;
            }
            EntityType::Text(t) if t.value == "BLK" => {
                assert_eq!(t.style, "NOTE");
                saw_blk_text = true;
            }
            EntityType::MText(m) if m.value.contains("CJK_MTXT") => {
                assert_eq!(m.style, "CJK");
                saw_mtext = true;
            }
            _ => {}
        }
    }
    assert!(saw_text && saw_mtext && saw_blk_text);
}

fn add_style_and_text(doc: &mut CadDocument, name: &str, y: f64, configure: impl FnOnce(&mut TextStyle)) {
    let mut ts = TextStyle::new(name);
    ts.font_file = "simplex.shx".to_string();
    configure(&mut ts);
    doc.text_styles.add(ts).unwrap();
    let mut t = Text::with_value(name, Vector3::new(0.0, y, 0.0));
    t.height = 2.5;
    t.style = name.to_string();
    doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
}

#[test]
fn decompile_reports_unrebuildable_text_styles_in_loss_report() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let mut doc = CadDocument::new();

    add_style_and_text(&mut doc, "TTF_STYLE", 0.0, |s| {
        s.font_file.clear();
        s.true_type_font = "Arial".to_string();
    });
    add_style_and_text(&mut doc, "FIXED_H", 5.0, |s| s.height = 3.0);
    add_style_and_text(&mut doc, "OBLIQUE", 10.0, |s| s.oblique_angle = 0.25);
    add_style_and_text(&mut doc, "VERTICAL", 15.0, |s| s.is_vertical = true);
    add_style_and_text(&mut doc, "BACKWARD", 20.0, |s| s.flags.backward = true);
    add_style_and_text(&mut doc, "UPSIDE", 25.0, |s| s.flags.upside_down = true);
    add_style_and_text(&mut doc, "SHAPE", 30.0, |s| s.is_shape_file = true);
    add_style_and_text(&mut doc, "ANNOT", 35.0, |s| s.annotative = true);

    let mut m = MText::with_value("MISSING", Vector3::new(0.0, 40.0, 0.0));
    m.height = 2.5;
    m.style = "NO_SUCH_STYLE".to_string();
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();

    let src = ws.join("lossy_styles.dxf");
    DxfWriter::new(&doc).write_to_file(&src).unwrap();

    let dec = eval(
        ws,
        r#"
const dec = cad.open("lossy_styles.dxf").decompile();
return { code: dec.code, loss: dec.loss_report };
"#,
    );
    let code = dec["code"].as_str().expect("code");
    assert_eq!(dec["loss"]["lossy"], json!(true), "loss={}", dec["loss"]);
    assert_eq!(dec["loss"]["skipped_by_type"]["TEXT_STYLE"], json!(9), "loss={}", dec["loss"]);
    assert!(!code.contains("d.textStyle("), "code={code}");
    assert!(!code.contains("style: "), "code={code}");
}

#[test]
fn annotate_create_registers_text_styles_before_blocks_and_entities() {
    let td = tempfile::tempdir().unwrap();
    let spec = td.path().join("spec.json");
    let out = td.path().join("out.dxf");
    let drawing = json!({
        "units": "mm",
        "text_styles": [
            { "name": "NOTE", "font_file": "romans.shx", "width_factor": 0.85 }
        ],
        "blocks": [
            {
                "name": "B",
                "entities": [
                    { "type": "text", "at": [0.0, 0.0], "value": "IN_BLK", "height": 2.5, "style": "NOTE" }
                ]
            }
        ],
        "entities": [
            { "type": "text", "at": [0.0, 10.0], "value": "IN_MS", "height": 2.5, "style": "NOTE" },
            { "type": "insert", "block": "B", "at": [10.0, 0.0] }
        ]
    });
    std::fs::write(&spec, drawing.to_string()).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args(["annotate", "--create"])
        .arg(&spec)
        .args(["-o"])
        .arg(&out)
        .arg("--json")
        .output()
        .expect("run CLI");
    assert!(
        status.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
    let doc = DxfReader::from_file(&out).unwrap().read().unwrap();
    assert_eq!(doc.text_styles.get("NOTE").unwrap().font_file, "romans.shx");
}

// #1124: a file that redefines Standard must replay with its own Standard, or
// report the loss. Replay otherwise falls back to the Drawing's simplex.shx /
// gbcbig.shx / width 1 and every TEXT/MTEXT/ATTDEF on Standard silently moves.

fn mtext_bbox(ws: &Path, file: &str) -> Value {
    eval(
        ws,
        &format!(r#"return cad.open({file:?}).query({{ type: "mtext" }}).entities.map((e) => e.bbox);"#),
    )
}

#[test]
fn decompile_rebuilds_redefined_standard_before_entities_and_nested_blocks() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let dec = eval(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.textStyle("Standard", { font_file: "romans.shx", width_factor: 0.5 });
d.block("INNER", (b) => {
  b.text(0, 0, "IN_BLK", { height: 2.5 });
  b.attdef("TAG", 0, 5, { height: 2.5 });
});
d.block("OUTER", (b) => { b.insert("INNER", [0, 0]); });
d.mtext(0, 0, "ABCDEFGH", { height: 5 });
d.insert("OUTER", [50, 0]);
d.save("a.dxf");
const dec = cad.open("a.dxf").decompile();
return { code: dec.code, loss: dec.loss_report };
"#,
    );
    let code = dec["code"].as_str().expect("code");
    assert_eq!(dec["loss"]["lossy"], json!(false), "loss={}", dec["loss"]);
    let def = r#"d.textStyle("Standard", { font_file: "romans.shx", bigfont_file: "", width_factor: 0.5 });"#;
    let def_at = code.find(def).unwrap_or_else(|| panic!("code={code}"));
    let first_use = ["d.block(", "d.mtext(", "d.insert("]
        .iter()
        .filter_map(|s| code.find(s))
        .min()
        .expect("entities emitted");
    assert!(def_at < first_use, "Standard must be redefined before any entity: code={code}");
    assert_eq!(code.matches("d.textStyle(").count(), 1, "code={code}");
    assert!(!code.contains(r#"style: "Standard""#), "code={code}");

    eval(ws, &format!("{code}\nd.save(\"b.dxf\");\nreturn true;\n"));
    assert_eq!(mtext_bbox(ws, "a.dxf"), mtext_bbox(ws, "b.dxf"));
    let doc = DxfReader::from_file(ws.join("b.dxf")).unwrap().read().unwrap();
    let st = doc.text_styles.get("Standard").expect("Standard");
    assert_eq!(st.font_file, "romans.shx");
    assert_eq!(st.big_font_file, "");
    assert!((st.width_factor - 0.5).abs() < 1e-9);
}

/// One TEXT on "STANDARD" and one MTEXT with no style (DXF reads it as
/// Standard) under a Standard configured by `configure`.
fn standard_doc(ws: &Path, file: &str, configure: impl FnOnce(&mut TextStyle)) {
    let mut doc = CadDocument::new();
    configure(doc.text_styles.get_mut("Standard").expect("Standard style"));
    let mut t = Text::with_value("ON_STANDARD", Vector3::new(0.0, 10.0, 0.0));
    t.height = 2.5;
    t.style = "STANDARD".to_string();
    doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    let mut m = MText::with_value("NO_STYLE", Vector3::new(0.0, 0.0, 0.0));
    m.height = 5.0;
    m.style = String::new();
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    DxfWriter::new(&doc).write_to_file(ws.join(file)).unwrap();
}

#[test]
fn decompile_standard_round_trips_at_extreme_width_factors_and_fonts() {
    // (font, bigfont, width factor, emitted?, replayed font, replayed bigfont)
    let cases: [(&str, &str, f64, bool, &str, &str); 7] = [
        ("simplex.shx", "gbcbig.shx", 1.0, false, "simplex.shx", "gbcbig.shx"),
        ("SIMPLEX.SHX", "GBCBIG.SHX", 1.0, false, "simplex.shx", "gbcbig.shx"),
        // No SHX and no TrueType: loaders fall back to the Drawing default.
        ("", "", 1.0, false, "simplex.shx", "gbcbig.shx"),
        ("simplex.shx", "", 1.0, true, "simplex.shx", ""),
        ("tssdeng.shx", "gbcbig.shx", 0.7, true, "tssdeng.shx", "gbcbig.shx"),
        ("romans.shx", "", 1e-3, true, "romans.shx", ""),
        ("romans.shx", "", 100.0, true, "romans.shx", ""),
    ];
    for (i, (font, bigfont, wf, emitted, want_font, want_big)) in cases.into_iter().enumerate() {
        let td = tempfile::tempdir().unwrap();
        let ws = td.path();
        standard_doc(ws, "src.dxf", |s| {
            s.font_file = font.to_string();
            s.big_font_file = bigfont.to_string();
            s.true_type_font.clear();
            s.width_factor = wf;
        });
        let dec = eval(
            ws,
            r#"const dec = cad.open("src.dxf").decompile(); return { code: dec.code, loss: dec.loss_report };"#,
        );
        let code = dec["code"].as_str().expect("code");
        assert_eq!(dec["loss"]["lossy"], json!(false), "case {i}: loss={}", dec["loss"]);
        assert_eq!(code.contains("d.textStyle("), emitted, "case {i}: code={code}");
        assert!(!code.contains("style: "), "case {i}: code={code}");

        eval(ws, &format!("{code}\nd.save(\"b.dxf\");\nreturn true;\n"));
        let doc = DxfReader::from_file(ws.join("b.dxf")).unwrap().read().unwrap();
        let st = doc.text_styles.get("Standard").expect("Standard");
        assert!(st.font_file.eq_ignore_ascii_case(want_font), "case {i}: font={}", st.font_file);
        assert!(st.big_font_file.eq_ignore_ascii_case(want_big), "case {i}: bigfont={}", st.big_font_file);
        assert!((st.width_factor - wf).abs() <= wf * 1e-9, "case {i}: wf={}", st.width_factor);
        assert_eq!(mtext_bbox(ws, "src.dxf"), mtext_bbox(ws, "b.dxf"), "case {i}");
    }
}

#[test]
fn decompile_counts_every_entity_on_an_unrebuildable_standard() {
    let lossy: [(&str, fn(&mut TextStyle)); 3] = [
        ("truetype", |s| {
            s.font_file.clear();
            s.true_type_font = "Arial".to_string();
        }),
        ("oblique", |s| s.oblique_angle = 0.25),
        ("fixed_height", |s| s.height = 3.0),
    ];
    for (label, configure) in lossy {
        let td = tempfile::tempdir().unwrap();
        let ws = td.path();
        standard_doc(ws, "src.dxf", configure);
        let dec = eval(
            ws,
            r#"const dec = cad.open("src.dxf").decompile(); return { code: dec.code, loss: dec.loss_report };"#,
        );
        let code = dec["code"].as_str().expect("code");
        assert_eq!(dec["loss"]["lossy"], json!(true), "{label}: loss={}", dec["loss"]);
        assert_eq!(dec["loss"]["skipped_by_type"]["TEXT_STYLE"], json!(2), "{label}: loss={}", dec["loss"]);
        assert!(!code.contains("d.textStyle("), "{label}: code={code}");
    }
}

#[test]
fn decompile_leaves_out_a_redefined_standard_no_emitted_entity_uses() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let mut doc = CadDocument::new();
    {
        let st = doc.text_styles.get_mut("Standard").expect("Standard style");
        st.font_file = String::new();
        st.true_type_font = "Arial".to_string();
    }
    add_style_and_text(&mut doc, "NOTE", 0.0, |s| s.width_factor = 0.8);
    DxfWriter::new(&doc).write_to_file(ws.join("src.dxf")).unwrap();
    let dec = eval(
        ws,
        r#"const dec = cad.open("src.dxf").decompile(); return { code: dec.code, loss: dec.loss_report };"#,
    );
    let code = dec["code"].as_str().expect("code");
    assert_eq!(dec["loss"]["lossy"], json!(false), "loss={}", dec["loss"]);
    assert!(code.contains(r#"d.textStyle("NOTE", { font_file: "simplex.shx""#), "code={code}");
    assert!(code.contains(r#"style: "NOTE""#), "code={code}");
    assert!(!code.contains(r#"d.textStyle("Standard""#), "code={code}");
}
