#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `cad.Drawing` and decompile replay name symbol-table records with the same
//! character set `audit --spec` checks (#1300, same root cause as #1287).
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{Insert, Line},
    tables::{BlockRecord, Layer, LineType, LineTypeElement, TextStyle},
    types::Vector3,
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn workspace() -> tempfile::TempDir {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    ws
}

fn run(ws: &Path, code: &str) -> Result<Value, String> {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts)
        .map(|v| v["result"].clone())
        .map_err(|e| e.to_string())
}

fn eval(ws: &Path, code: &str) -> Value {
    run(ws, code).unwrap_or_else(|err| panic!("{err}\n{code}"))
}

fn js(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

/// Every `symbol_name_*` finding `audit --spec` reports for `path`.
fn symbol_name_findings(path: &Path) -> Vec<Value> {
    let out = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .arg("audit")
        .arg(path)
        .args(["--spec", "--json"])
        .output()
        .expect("run audit");
    assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).expect("audit json");
    report["spec_audit"]["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|f| f["code"].as_str().is_some_and(|c| c.starts_with("symbol_name")))
        .cloned()
        .collect()
}

#[test]
fn drawing_refuses_symbol_names_the_spec_audit_flags() {
    let ws = workspace();
    for name in ["Owner's", "A,B", "x`y", "'"] {
        let n = js(name);
        for op in [
            format!("d.line([0, 0], [1, 1], {{ layer: {n} }});"),
            format!("d.layer({n}, {{ color: 1 }});"),
            format!("d.block({n}, (b) => {{ b.line([0, 0], [1, 1]); }});"),
            format!("d.linetype({n}, [10, -5]);"),
            format!("d.textStyle({n}, {{ font_file: \"romans.shx\" }});"),
            format!("d.dimStyle({n}, {{ text_height: 2.5 }});"),
        ] {
            let code = format!("const d = new cad.Drawing();\nd.line([5, 5], [6, 6]);\n{op}\nd.save(\"bad.dxf\");\nreturn true;");
            let err = run(ws.path(), &code).expect_err(&code);
            assert!(err.contains("invalid"), "{code}\n{err}");
            assert!(!ws.path().join("bad.dxf").exists(), "{code}");
        }
    }
}

#[test]
fn drawing_keeps_legal_names_and_passes_its_own_spec_audit() {
    let ws = workspace();
    let names = ["云 墙-1", "$PLAN_01", "#1 (B)", "Café-€", "A-WALL 2", "a.b+c~d"];
    let mut code = String::from("const d = new cad.Drawing();\n");
    for (i, name) in names.iter().enumerate() {
        let n = js(name);
        code.push_str(&format!(
            "d.line([{i}, 0], [{i}, 1], {{ layer: {n} }});\n\
             d.block({n}, (b) => {{ b.line([0, 0], [1, 1]); b.attdef(\"OWNER'S\", 0, 0, {{ height: 2.5 }}); }});\n\
             d.insert({n}, {i}, 5);\n\
             d.textStyle({n}, {{ font_file: \"romans.shx\" }});\n"
        ));
    }
    code.push_str("d.save(\"good.dxf\");\nreturn true;");
    eval(ws.path(), &code);

    let path = ws.path().join("good.dxf");
    let doc = DxfReader::from_file(&path).unwrap().read().unwrap();
    for name in names {
        assert!(doc.layers.contains(name), "layer {name}");
        assert!(doc.block_records.contains(name), "block {name}");
        assert!(doc.text_styles.get(name).is_some(), "style {name}");
    }
    assert_eq!(symbol_name_findings(&path), Vec::<Value>::new());
}

fn add_block(doc: &mut CadDocument, name: &str, x: f64) {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 1., 1., 0.);
    line.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc.add_entity(EntityType::Insert(Insert::new(name, Vector3::new(x, 10., 0.))))
        .unwrap();
}

#[test]
fn decompiled_names_replay_into_a_drawing_with_no_symbol_name_findings() {
    let ws = workspace();
    let mut doc = CadDocument::new();
    let mut dash = LineType::new("Dash's");
    dash.add_element(LineTypeElement::dash(5.));
    dash.add_element(LineTypeElement::space(2.));
    doc.line_types.add(dash).unwrap();
    for (i, name) in ["Owner's", "A,B", "A_B", "云 墙-1", "$P#1"].iter().enumerate() {
        let mut layer = Layer::new(*name);
        if *name == "Owner's" {
            layer.line_type = "Dash's".into();
        }
        doc.layers.add(layer).unwrap();
        let mut line = Line::from_coords(i as f64, 0., 0., i as f64, 1., 0.);
        line.common.layer = (*name).into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    for (i, name) in ["Bob's", "X,Y", "门-1"].iter().enumerate() {
        add_block(&mut doc, name, 10. * i as f64);
    }
    DxfWriter::new(&doc)
        .write_to_file(ws.path().join("source.dxf"))
        .unwrap();

    let dec = eval(ws.path(), "return cad.open(\"source.dxf\").decompile();");
    let code = dec["code"].as_str().expect("code");
    eval(ws.path(), &format!("{code}\nd.save(\"copy.dxf\");\nreturn true;"));

    let path = ws.path().join("copy.dxf");
    assert_eq!(symbol_name_findings(&path), Vec::<Value>::new(), "code={code}");
    let copy = DxfReader::from_file(&path).unwrap().read().unwrap();
    for name in ["Owner_s", "A_B", "A_B_2", "云 墙-1", "$P#1"] {
        assert!(copy.layers.contains(name), "layer {name}\ncode={code}");
    }
    for name in ["Bob_s", "X_Y", "门-1"] {
        assert!(copy.block_records.contains(name), "block {name}\ncode={code}");
    }
    assert!(!copy.line_types.contains("Dash's"), "code={code}");
}

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args(args)
        .output()
        .expect("run maiyulao-cad")
}

fn read_cad(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dwg")) {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

/// A legacy source whose text style name carries an apostrophe.
fn write_owner_style_source(path: &Path) {
    let mut doc = CadDocument::new();
    let mut style = TextStyle::new("Owner's");
    style.handle = doc.allocate_handle();
    style.font_file = "txt.shx".into();
    doc.text_styles.add(style).unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1., 1., 0.)))
        .unwrap();
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dwg")) {
        DwgWriter::write_to_file(path, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(path).unwrap();
    }
}

/// `edit` keeps updating a text style the source already has under a name the
/// spec_audit charset would refuse for a new record, while a new style with such
/// a name is still refused (review of #1387 on #1300).
#[test]
fn edit_updates_an_existing_apostrophe_text_style_but_refuses_a_new_one() {
    for ext in ["dxf", "dwg"] {
        let ws = workspace();
        let src = ws.path().join(format!("source.{ext}"));
        write_owner_style_source(&src);

        // Transaction path (`tx.textStyle` -> transaction.rs).
        eval(
            ws.path(),
            &format!(
                "const tx = cad.open(\"source.{ext}\").beginEdit();\n\
                 tx.textStyle(\"Owner's\", {{ font_file: \"romans.shx\", width_factor: 0.8 }});\n\
                 const r = tx.commit(\"tx.{ext}\");\n\
                 cad.assert(r.published, \"commit\");\n\
                 return true;"
            ),
        );
        let doc = read_cad(&ws.path().join(format!("tx.{ext}")));
        let style = doc.text_styles.get("Owner's").expect("Owner's kept");
        assert_eq!(style.font_file, "romans.shx", "{ext}");
        assert!((style.width_factor - 0.8).abs() < 1e-9, "{ext}");
        assert!(doc.text_styles.get("Owner_s").is_none(), "{ext}: no renamed copy");

        // JSON edit path (`annotate --edit` -> edit_lossy.rs).
        let q = cli(&["query", src.to_str().unwrap(), "--limit", "1", "--json"]);
        assert!(q.status.success(), "{}", String::from_utf8_lossy(&q.stderr));
        let qv: Value = serde_json::from_slice(&q.stdout).unwrap();
        let spec = |name: &str| {
            serde_json::json!({
                "snapshot_version": qv["snapshot_version"],
                "text_styles": [{ "name": name, "font_file": "isocp.shx" }],
                "operations": []
            })
            .to_string()
        };
        let edit_json = ws.path().join("edit.json");
        std::fs::write(&edit_json, spec("Owner's")).unwrap();
        let out = ws.path().join(format!("edit.{ext}"));
        let res = cli(&[
            "annotate",
            src.to_str().unwrap(),
            "--edit",
            edit_json.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--json",
        ]);
        assert!(res.status.success(), "{ext}: {}", String::from_utf8_lossy(&res.stdout));
        let doc = read_cad(&out);
        assert_eq!(doc.text_styles.get("Owner's").expect("Owner's").font_file, "isocp.shx");

        // A new style still has to pass the symbol-record charset on both paths.
        std::fs::write(&edit_json, spec("Bob's")).unwrap();
        let bad = ws.path().join(format!("bad.{ext}"));
        let res = cli(&[
            "annotate",
            src.to_str().unwrap(),
            "--edit",
            edit_json.to_str().unwrap(),
            "-o",
            bad.to_str().unwrap(),
            "--json",
        ]);
        assert!(!res.status.success(), "{ext}: new Bob's must be refused");
        assert!(
            String::from_utf8_lossy(&res.stdout).contains("invalid text style name"),
            "{ext}: {}",
            String::from_utf8_lossy(&res.stdout)
        );
        assert!(!bad.exists(), "{ext}");
        let err = run(
            ws.path(),
            &format!(
                "const tx = cad.open(\"source.{ext}\").beginEdit();\n\
                 tx.textStyle(\"Bob's\", {{ font_file: \"romans.shx\" }});\n\
                 tx.commit(\"bad_tx.{ext}\");\n\
                 return true;"
            ),
        )
        .expect_err("new Bob's via transaction");
        assert!(err.contains("invalid text style name"), "{ext}: {err}");
        assert!(!ws.path().join(format!("bad_tx.{ext}")).exists(), "{ext}");
    }
}

/// `edit` names a layer the source already has (a legacy `Owner's`) as a
/// duplicate, not as an invalid name, while a new layer with such a name is
/// refused as invalid and a legal new layer is still added.
#[test]
fn edit_reports_an_existing_apostrophe_layer_as_a_duplicate_not_an_invalid_name() {
    let ws = workspace();
    let mut doc = CadDocument::new();
    doc.layers.add(Layer::new("Owner's")).unwrap();
    let mut line = Line::from_coords(0., 0., 0., 1., 1., 0.);
    line.common.layer = "Owner's".into();
    doc.add_entity(EntityType::Line(line)).unwrap();
    DxfWriter::new(&doc)
        .write_to_file(ws.path().join("source.dxf"))
        .unwrap();
    let tx = |layer: &str, out: &str| {
        format!(
            "const tx = cad.open(\"source.dxf\").beginEdit();\n\
             tx.layer({}, {{ color: 3 }});\n\
             cad.assert(tx.commit({}).published, \"commit\");\n\
             return true;",
            js(layer),
            js(out)
        )
    };

    let err = run(ws.path(), &tx("Owner's", "dup.dxf")).expect_err("existing Owner's");
    assert!(err.contains("duplicate layer 'Owner's'"), "{err}");
    assert!(!err.contains("invalid layer"), "{err}");
    assert!(!ws.path().join("dup.dxf").exists());

    let err = run(ws.path(), &tx("Ann's", "bad.dxf")).expect_err("new Ann's");
    assert!(err.contains("invalid layer 'Ann's'"), "{err}");
    assert!(!ws.path().join("bad.dxf").exists());

    eval(ws.path(), &tx("Ann_s", "good.dxf"));
    let path = ws.path().join("good.dxf");
    let copy = DxfReader::from_file(&path).unwrap().read().unwrap();
    assert!(copy.layers.contains("Ann_s"));
    assert!(copy.layers.contains("Owner's"), "the source layer is kept as is");
}
