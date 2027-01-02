#![cfg(feature = "cli")]
//! Regression tests for layout identity & exact raw name resolution (#1551, #1568).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{Line, Text},
    types::Vector3,
    CadDocument, DxfWriter, EntityType,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn add_marker_text(doc: &mut CadDocument, layout_name: Option<&str>, label: &str, x: f64) {
    let mut text = Text::with_value(label, Vector3::new(x, 0.0, 0.0));
    text.height = 5.0;
    let line = Line::from_coords(x, 10.0, 0.0, x + 20.0, 10.0, 0.0);
    if let Some(name) = layout_name {
        doc.add_entity_to_layout(EntityType::Text(Box::new(text)), name).unwrap();
        doc.add_entity_to_layout(EntityType::Line(line), name).unwrap();
    } else {
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
}

fn write_auto_tab_dxf(path: &Path, auto_tab_name: &str) {
    let mut doc = CadDocument::new();
    doc.header.show_model_space = true;
    add_marker_text(&mut doc, None, "FROM_MODEL", 0.0);
    doc.add_layout(auto_tab_name).unwrap();
    add_marker_text(&mut doc, Some(auto_tab_name), "FROM_PAPER_AUTO", 100.0);
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn write_escaped_collision_dxf(path: &Path) {
    let mut doc = CadDocument::new();
    doc.header.show_model_space = true;
    add_marker_text(&mut doc, None, "FROM_MODEL", 0.0);
    // `Tab%%065` decodes to `TabA` and precedes literal `TabA`.
    doc.add_layout("Tab%%065").unwrap();
    add_marker_text(&mut doc, Some("Tab%%065"), "FROM_RAW_ESCAPED", 100.0);
    doc.add_layout("TabA").unwrap();
    add_marker_text(&mut doc, Some("TabA"), "FROM_RAW_LITERAL", 200.0);
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn write_ambiguous_decoded_dxf(path: &Path) {
    let mut doc = CadDocument::new();
    doc.header.show_model_space = true;
    doc.add_layout("Sheet%%65").unwrap();
    add_marker_text(&mut doc, Some("Sheet%%65"), "FROM_FIRST", 0.0);
    doc.add_layout("Sheet%%065").unwrap();
    add_marker_text(&mut doc, Some("Sheet%%065"), "FROM_SECOND", 100.0);
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn inspected_texts_by_layout(all: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let entries = all["inspect"]["layouts_inspected"]
        .as_array()
        .expect("layouts_inspected array");
    for item in entries {
        let layout = item["raw_layout"]
            .as_str()
            .or_else(|| item["active_layout"].as_str())
            .expect("raw_layout or active_layout")
            .to_owned();
        let texts = item["texts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["text"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        assert!(
            out.insert(layout.clone(), texts).is_none(),
            "duplicate layout entry in inspect --layout all: {layout}"
        );
    }
    out
}

fn queried_texts_by_layout(all: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let rows = all["entities"].as_array().expect("entities array");
    for row in rows {
        let layout = row["layout"].as_str().expect("row layout").to_owned();
        let text = row["text"].as_str().expect("row text").to_owned();
        out.entry(layout).or_default().push(text);
    }
    out
}

fn run_expect_failure(args: &[&str]) -> String {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let output = cmd.args(args).output().expect("spawn maiyulao-cad");
    assert!(
        !output.status.success(),
        "expected failure for {args:?}, got success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn paperspace_named_auto_stays_distinct_in_inspect_and_query_all() {
    let tmp = hermetic_tempdir();
    for tab in ["auto", "Auto"] {
        let path = tmp.path().join(format!("tab_{tab}.dxf"));
        write_auto_tab_dxf(&path, tab);
        let file = path_str(&path);

        // Selector syntax still resolves to Model space first.
        let ins_sel = run_json(&["inspect", file, "--layout", tab, "--json"], tmp.path(), &format!("ins_sel_{tab}"));
        assert_eq!(ins_sel["inspect"]["active_layout"], "Model");
        let qry_sel = run_json(
            &["query", file, "--layout", tab, "--type", "TEXT", "--json"],
            tmp.path(),
            &format!("qry_sel_{tab}"),
        );
        assert_eq!(qry_sel["active_layout"], "Model");
        assert_eq!(qry_sel["entities"].as_array().unwrap().len(), 1);
        assert_eq!(qry_sel["entities"][0]["text"], "FROM_MODEL");

        // `--layout all` uses exact raw layout identity for both Model and literal `auto`/`Auto`.
        let ins_all = run_json(&["inspect", file, "--layout", "all", "--json"], tmp.path(), &format!("ins_all_{tab}"));
        assert_eq!(ins_all["inspect"]["layout_count"], 2, "{tab}: {ins_all}");
        let by_layout = inspected_texts_by_layout(&ins_all);
        assert_eq!(by_layout.len(), 2, "{tab}: {by_layout:?}");
        assert!(by_layout["Model"].iter().any(|t| t == "FROM_MODEL"), "{by_layout:?}");
        assert!(by_layout[tab].iter().any(|t| t == "FROM_PAPER_AUTO"), "{by_layout:?}");

        let qry_all = run_json(
            &["query", file, "--layout", "all", "--type", "TEXT", "--json"],
            tmp.path(),
            &format!("qry_all_{tab}"),
        );
        assert_eq!(qry_all["total"], 2, "{tab}: {qry_all}");
        let q_by_layout = queried_texts_by_layout(&qry_all);
        assert_eq!(q_by_layout["Model"], vec!["FROM_MODEL"]);
        assert_eq!(q_by_layout[tab], vec!["FROM_PAPER_AUTO"]);
    }
}

#[test]
fn raw_layout_name_beats_decoded_alias_and_ambiguous_decoded_name_fails_loudly() {
    let tmp = hermetic_tempdir();
    let path = tmp.path().join("escaped.dxf");
    write_escaped_collision_dxf(&path);
    let file = path_str(&path);

    let ins_lit = run_json(&["inspect", file, "--layout", "TabA", "--json"], tmp.path(), "ins_lit");
    assert_eq!(ins_lit["inspect"]["active_layout"], "TabA");
    let lit_texts: Vec<&str> = ins_lit["inspect"]["texts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["text"].as_str())
        .collect();
    assert!(lit_texts.contains(&"FROM_RAW_LITERAL"), "{lit_texts:?}");
    assert!(!lit_texts.contains(&"FROM_RAW_ESCAPED"), "{lit_texts:?}");

    let qry_lit = run_json(
        &["query", file, "--layout", "TabA", "--type", "TEXT", "--json"],
        tmp.path(),
        "qry_lit",
    );
    assert_eq!(qry_lit["active_layout"], "TabA");
    assert_eq!(qry_lit["entities"][0]["text"], "FROM_RAW_LITERAL");

    let ins_esc = run_json(&["inspect", file, "--layout", "Tab%%065", "--json"], tmp.path(), "ins_esc");
    assert_eq!(ins_esc["inspect"]["raw_layout"], "Tab%%065");
    assert_eq!(ins_esc["inspect"]["active_layout"], "TabA");
    let esc_texts: Vec<&str> = ins_esc["inspect"]["texts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["text"].as_str())
        .collect();
    assert!(esc_texts.contains(&"FROM_RAW_ESCAPED"), "{esc_texts:?}");

    let ins_all = run_json(&["inspect", file, "--layout", "all", "--json"], tmp.path(), "ins_all");
    assert_eq!(ins_all["inspect"]["layout_count"], 3, "{ins_all}");
    let by_layout = inspected_texts_by_layout(&ins_all);
    assert!(by_layout["Model"].iter().any(|t| t == "FROM_MODEL"));
    assert!(by_layout["Tab%%065"].iter().any(|t| t == "FROM_RAW_ESCAPED"));
    assert!(by_layout["TabA"].iter().any(|t| t == "FROM_RAW_LITERAL"));

    let qry_all = run_json(
        &["query", file, "--layout", "all", "--type", "TEXT", "--json"],
        tmp.path(),
        "qry_all",
    );
    assert_eq!(qry_all["total"], 3, "{qry_all}");
    let q_by_layout = queried_texts_by_layout(&qry_all);
    assert_eq!(q_by_layout["Model"], vec!["FROM_MODEL"]);
    // `query` rows carry decoded `scene.active_layout`, so both escaped and literal tabs
    // display as `TabA`, but each raw layout must contribute its own distinct text once.
    let mut tab_a = q_by_layout["TabA"].clone();
    tab_a.sort();
    assert_eq!(tab_a, vec!["FROM_RAW_ESCAPED", "FROM_RAW_LITERAL"]);

    let amb_path = tmp.path().join("ambiguous.dxf");
    write_ambiguous_decoded_dxf(&amb_path);
    let amb_file = path_str(&amb_path);
    let ins_err = run_expect_failure(&["inspect", amb_file, "--layout", "SheetA", "--json"]);
    assert!(ins_err.contains("ambiguous"), "{ins_err}");
    let qry_err = run_expect_failure(&["query", amb_file, "--layout", "SheetA", "--json"]);
    assert!(qry_err.contains("ambiguous"), "{qry_err}");
}
