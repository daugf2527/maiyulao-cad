#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `cad.Drawing` and decompile replay name symbol-table records with the same
//! character set `audit --spec` checks (#1300, same root cause as #1287). That set
//! is Autodesk's extended-name rule, which allows the apostrophe (`Owner's`).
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
    for name in ["A,B", "x`y", "a;b", "a=b"] {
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
    let names = ["Owner's", "'", "云 墙-1", "$PLAN_01", "#1 (B)", "Café-€", "A-WALL 2", "a.b+c~d"];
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
    doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, 10., 0.)))))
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
    for name in ["Owner's", "A_B", "A_B_2", "云 墙-1", "$P#1"] {
        assert!(copy.layers.contains(name), "layer {name}\ncode={code}");
    }
    for name in ["Bob's", "X_Y", "门-1"] {
        assert!(copy.block_records.contains(name), "block {name}\ncode={code}");
    }
    // Legal apostrophe names are kept verbatim: no renamed copies appear.
    assert!(!copy.layers.contains("Owner_s") && !copy.block_records.contains("Bob_s"), "code={code}");
    assert!(copy.line_types.contains("Dash's"), "code={code}");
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

/// A source whose text style name carries an apostrophe.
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

fn annotate_edit(ws: &Path, src: &Path, style: &str, out: &Path) -> std::process::Output {
    let q = cli(&["query", src.to_str().unwrap(), "--limit", "1", "--json"]);
    assert!(q.status.success(), "{}", String::from_utf8_lossy(&q.stderr));
    let qv: Value = serde_json::from_slice(&q.stdout).unwrap();
    let spec = serde_json::json!({
        "snapshot_version": qv["snapshot_version"],
        "text_styles": [{ "name": style, "font_file": "isocp.shx" }],
        "operations": []
    });
    let edit_json = ws.join("edit.json");
    std::fs::write(&edit_json, spec.to_string()).unwrap();
    cli(&[
        "annotate",
        src.to_str().unwrap(),
        "--edit",
        edit_json.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--json",
    ])
}

/// `edit` updates an existing `Owner's` style and creates a new `Bob's` one on
/// both the transaction and the JSON edit path, with no `symbol_name_*`
/// finding, while a new style with a forbidden character is still refused.
#[test]
fn edit_accepts_apostrophe_text_styles_and_refuses_forbidden_characters() {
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
                 tx.textStyle(\"Bob's\", {{ font_file: \"romans.shx\" }});\n\
                 const r = tx.commit(\"tx.{ext}\");\n\
                 cad.assert(r.published, \"commit\");\n\
                 return true;"
            ),
        );
        let tx_out = ws.path().join(format!("tx.{ext}"));
        let doc = read_cad(&tx_out);
        let style = doc.text_styles.get("Owner's").expect("Owner's kept");
        assert_eq!(style.font_file, "romans.shx", "{ext}");
        assert!((style.width_factor - 0.8).abs() < 1e-9, "{ext}");
        assert!(doc.text_styles.get("Bob's").is_some(), "{ext}: new Bob's");
        assert!(doc.text_styles.get("Owner_s").is_none(), "{ext}: no renamed copy");
        assert_eq!(symbol_name_findings(&tx_out), Vec::<Value>::new(), "{ext}");

        // JSON edit path (`annotate --edit` -> edit_lossy.rs).
        let out = ws.path().join(format!("edit.{ext}"));
        let res = annotate_edit(ws.path(), &src, "Owner's", &out);
        assert!(res.status.success(), "{ext}: {}", String::from_utf8_lossy(&res.stdout));
        assert_eq!(read_cad(&out).text_styles.get("Owner's").expect("Owner's").font_file, "isocp.shx");
        let out = ws.path().join(format!("edit_new.{ext}"));
        let res = annotate_edit(ws.path(), &src, "Bob's", &out);
        assert!(res.status.success(), "{ext}: {}", String::from_utf8_lossy(&res.stdout));
        assert_eq!(read_cad(&out).text_styles.get("Bob's").expect("Bob's").font_file, "isocp.shx");
        assert_eq!(symbol_name_findings(&out), Vec::<Value>::new(), "{ext}");

        // A forbidden character is still refused on both paths.
        let bad = ws.path().join(format!("bad.{ext}"));
        let res = annotate_edit(ws.path(), &src, "A,B", &bad);
        assert!(!res.status.success(), "{ext}: new A,B must be refused");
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
                 tx.textStyle(\"A,B\", {{ font_file: \"romans.shx\" }});\n\
                 tx.commit(\"bad_tx.{ext}\");\n\
                 return true;"
            ),
        )
        .expect_err("new A,B via transaction");
        assert!(err.contains("invalid text style name"), "{ext}: {err}");
        assert!(!ws.path().join(format!("bad_tx.{ext}")).exists(), "{ext}");
    }
}

/// `edit` reports an existing `Owner's` layer as a duplicate, adds a new
/// `Ann's` layer as is, and refuses a new layer with a forbidden character.
#[test]
fn edit_layers_with_apostrophes_follow_the_extended_name_rule() {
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
    assert!(!ws.path().join("dup.dxf").exists());

    let err = run(ws.path(), &tx("A,B", "bad.dxf")).expect_err("new A,B");
    assert!(err.contains("invalid layer 'A,B'"), "{err}");
    assert!(!ws.path().join("bad.dxf").exists());

    eval(ws.path(), &tx("Ann's", "good.dxf"));
    let path = ws.path().join("good.dxf");
    let copy = DxfReader::from_file(&path).unwrap().read().unwrap();
    assert!(copy.layers.contains("Ann's"));
    assert!(copy.layers.contains("Owner's"), "the source layer is kept as is");
    assert_eq!(symbol_name_findings(&path), Vec::<Value>::new());
}
