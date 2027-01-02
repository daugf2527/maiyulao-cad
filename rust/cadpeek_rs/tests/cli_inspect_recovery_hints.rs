#![cfg(feature = "cli")]
//! Regression tests for inspect recovery hints (#1536, #1550, #1573, #1582).

use acadrust::{
    entities::{Text, Wipeout},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    dir
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn run_in_dir(cwd: &Path, args: &[String]) -> Value {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd.current_dir(cwd).args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "args={args:?} exit={:?} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
}

/// Minimal POSIX-like splitter handling double-quoted arguments in emitted recovery hints.
fn split_hint_argv(hint: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = hint.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => in_quotes = !in_quotes,
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    if args.first().map(String::as_str) == Some("maiyulao-cad") {
        args.remove(0);
    }
    args
}

fn add_texts(doc: &mut CadDocument, layout: Option<&str>, prefix: &str, count: usize) {
    for i in 0..count {
        let mut t = Text::with_value(&format!("{prefix}_{i:03}"), Vector3::new(20.0, i as f64 * 5.0, 0.0));
        t.height = 0.75;
        if let Some(name) = layout {
            doc.add_entity_to_layout(EntityType::Text(Box::new(t)), name).unwrap();
        } else {
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        }
    }
}

fn pick_recovery_hint(inspect: &Value) -> &str {
    inspect["retrieval_hints"]["texts"]
        .as_str()
        .or_else(|| inspect["retrieval_hints"]["reload"].as_str())
        .unwrap_or_else(|| panic!("missing recovery hint in {inspect}"))
}

fn extracted_texts(val: &Value) -> Vec<String> {
    let rows = val
        .get("entities")
        .or_else(|| val.get("inspect").and_then(|i| i.get("texts")))
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("missing entities/texts array in {val}"));
    rows.iter()
        .filter_map(|r| r["text"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn fields_texts_budget_keeps_explicit_layout_for_recovery() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("drawing.dxf");
    let mut doc = CadDocument::new();
    doc.header.show_model_space = false;
    add_texts(&mut doc, None, "MODEL", 120);
    doc.add_layout("Room's Schedule").unwrap();
    add_texts(&mut doc, Some("Room's Schedule"), "PAPER", 95);
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    let args = vec![
        "inspect", path_str(&dxf), "--layout", "Model",
        "--fields", "texts", "--max-texts", "40", "--budget-tokens", "300", "--json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    let resp = run_in_dir(tmp.path(), &args);
    let hint = pick_recovery_hint(&resp["inspect"]);
    assert!(hint.contains("--layout \"Model\""), "{hint}");

    let recovered = run_in_dir(tmp.path(), &split_hint_argv(hint));
    let texts = extracted_texts(&recovered);
    assert_eq!(texts.len(), 120, "{hint}");
    assert!(texts.iter().all(|t| t.starts_with("MODEL_")), "{texts:?}");
}

#[test]
fn compact_reload_hint_preserves_directory_and_doc_id() {
    let tmp = hermetic_tempdir();
    let sub = tmp.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    for (path, prefix) in [(sub.join("plan.dxf"), "SOURCE"), (tmp.path().join("plan.dxf"), "SIBLING")] {
        let mut doc = CadDocument::new();
        add_texts(&mut doc, None, prefix, 120);
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
    }

    for input in ["sub/plan.dxf".to_owned(), path_str(&sub.join("plan.dxf")).to_owned()] {
        let args = vec![
            "inspect".to_owned(), input.clone(), "--layout".to_owned(), "Model".to_owned(),
            "--max-texts".to_owned(), "40".to_owned(), "--budget-tokens".to_owned(), "300".to_owned(),
            "--json".to_owned(),
        ];
        let resp = run_in_dir(tmp.path(), &args);
        let orig_doc_id = resp["doc_id"].as_str().expect("doc_id");
        let hint = pick_recovery_hint(&resp["inspect"]);
        assert!(hint.contains(&format!("\"{input}\"")), "{hint}");

        let recovered = run_in_dir(tmp.path(), &split_hint_argv(hint));
        assert_eq!(recovered["doc_id"].as_str(), Some(orig_doc_id), "{hint}");
        let texts = extracted_texts(&recovered);
        assert_eq!(texts.len(), 120, "{hint}");
        assert!(texts.iter().all(|t| t.starts_with("SOURCE_")), "{texts:?}");
    }
}

#[test]
fn recovery_hints_preserve_include_occluded_flag() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("mask.dxf");
    let mut doc = CadDocument::new();
    for i in 0..30 {
        let mut t = Text::with_value(&format!("T{i:02}"), Vector3::new(10.0, i as f64 * 10.0, 0.0));
        t.height = 2.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }
    let mask = Wipeout::polygonal(
        &[
            Vector2::new(0.0, -5.0),
            Vector2::new(50.0, -5.0),
            Vector2::new(50.0, 195.0),
            Vector2::new(0.0, 195.0),
        ],
        0.0,
    );
    doc.add_entity(EntityType::Wipeout(Box::new(mask))).unwrap();
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    for extra_fields in [None, Some("texts")] {
        let mut args = vec![
            "inspect".to_owned(), path_str(&dxf).to_owned(),
            "--include-occluded".to_owned(), "--budget-tokens".to_owned(), "300".to_owned(),
            "--json".to_owned(),
        ];
        if let Some(f) = extra_fields {
            args.push("--fields".to_owned());
            args.push(f.to_owned());
        }
        let resp = run_in_dir(tmp.path(), &args);
        assert_eq!(resp["inspect"]["texts_total"], 30);
        let hint = pick_recovery_hint(&resp["inspect"]);
        assert!(hint.contains("--include-occluded"), "{hint}");
        let recovered = run_in_dir(tmp.path(), &split_hint_argv(hint));
        assert_eq!(recovered["doc_id"], resp["doc_id"], "{hint}");
        assert_eq!(extracted_texts(&recovered).len(), 30, "{hint}");
    }

    // Without `--include-occluded`, hints omit the flag and recover only the 10 visible texts.
    let vis_args = vec![
        "inspect", path_str(&dxf), "--budget-tokens", "300", "--json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    let vis_resp = run_in_dir(tmp.path(), &vis_args);
    let vis_hint = pick_recovery_hint(&vis_resp["inspect"]);
    assert!(!vis_hint.contains("--include-occluded"), "{vis_hint}");
    assert_eq!(extracted_texts(&run_in_dir(tmp.path(), &split_hint_argv(vis_hint))).len(), 10);
}

#[test]
fn dash_prefixed_layout_hint_uses_equals_syntax() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("sheet.dxf");
    let mut doc = CadDocument::new();
    doc.add_layout("-A").unwrap();
    for i in 0..30 {
        let mut t = Text::with_value(&format!("P{i:02}"), Vector3::new(10.0, i as f64 * 10.0, 0.0));
        t.height = 2.0;
        doc.add_entity_to_layout(EntityType::Text(Box::new(t)), "-A").unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    for budget in ["300", "800"] {
        let args = vec![
            "inspect", path_str(&dxf), "--layout=-A", "--budget-tokens", budget, "--json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        let resp = run_in_dir(tmp.path(), &args);
        assert_eq!(resp["inspect"]["active_layout"], "-A");
        let hint = pick_recovery_hint(&resp["inspect"]);
        assert!(
            hint.contains("--layout=\"REPLACE WITH EXACT LAYOUT NAME\""),
            "budget={budget}: {hint}"
        );
        let filled = hint.replace("REPLACE WITH EXACT LAYOUT NAME", "-A");
        let recovered = run_in_dir(tmp.path(), &split_hint_argv(&filled));
        assert_eq!(recovered["doc_id"], resp["doc_id"], "{filled}");
        let texts = extracted_texts(&recovered);
        assert_eq!(texts.len(), 30, "{filled}");
        assert!(texts.iter().all(|t| t.starts_with('P')), "{texts:?}");
    }
}

#[test]
fn other_layout_hints_reopen_the_exact_tab_despite_display_aliases() {
    let tmp = hermetic_tempdir();
    let mut doc = CadDocument::new();
    add_texts(&mut doc, None, "MODEL", 1);
    for (name, label) in [
        ("TabA", "FIRST"),
        ("Tab%%065", "SECOND"),
        ("Mod%%101l", "PAPER"),
        ("%%097uto", "ALIAS"),
        ("-A", "DASH"),
        ("Sheet 1", "PLAIN"),
    ] {
        doc.add_layout(name).unwrap();
        add_texts(&mut doc, Some(name), label, 1);
    }
    DxfWriter::new(&doc).write_to_file(tmp.path().join("tabs.dxf")).unwrap();

    let inspect = |layout: &str| {
        let mut args = split_hint_argv("inspect tabs.dxf --json");
        args.extend(split_hint_argv(layout));
        run_in_dir(tmp.path(), &args)
    };
    let result = inspect("--layout Model");
    let tabs = result["inspect"]["other_layouts"].as_array().unwrap();
    assert_eq!(tabs.iter().filter(|tab| tab["name"] == "TabA").count(), 2);
    let mut labels = Vec::new();
    for tab in tabs {
        let hint = tab["hint"].as_str().unwrap();
        let args = hint.strip_prefix("Re-run with ").unwrap();
        labels.extend(extracted_texts(&inspect(args)));
    }
    labels.sort();
    assert_eq!(
        labels,
        ["ALIAS_000", "DASH_000", "FIRST_000", "PAPER_000", "PLAIN_000", "SECOND_000"]
    );
}

#[test]
fn other_layout_hints_route_selector_and_shell_sensitive_names() {
    const MANUAL: &str = "Re-run with --layout \"REPLACE WITH EXACT LAYOUT NAME\"";
    let tmp = hermetic_tempdir();
    let mut doc = CadDocument::new();
    add_texts(&mut doc, None, "MODEL", 1);
    let tabs = [
        ("auto", "AUTO"),
        ("ALL", "ALLTAB"),
        ("Cost$1", "DOLLAR"),
        ("Tab`x`", "TICK"),
        ("Hi!", "BANG"),
        ("Say \"A\"", "QUOTE"),
        ("A\\B", "SLASH"),
        ("A%PATH%B", "PERCENT"),
        ("R&D #2", "AMP"),
    ];
    for (name, label) in tabs {
        doc.add_layout(name).unwrap();
        add_texts(&mut doc, Some(name), label, 1);
    }
    DxfWriter::new(&doc).write_to_file(tmp.path().join("tabs.dxf")).unwrap();
    let inspect = |extra: &[String]| {
        let mut args = split_hint_argv("inspect tabs.dxf --json");
        args.extend_from_slice(extra);
        run_in_dir(tmp.path(), &args)
    };

    let result = inspect(&split_hint_argv("--layout Model"));
    let listed = result["inspect"]["other_layouts"].as_array().unwrap();
    assert_eq!(listed.len(), tabs.len(), "{listed:?}");
    for entry in listed {
        let (raw, label) = *tabs
            .iter()
            .find(|(raw, _)| entry["name"] == *raw)
            .unwrap_or_else(|| panic!("unexpected tab {entry}"));
        let hint = entry["hint"].as_str().unwrap();
        // No sheet has a title block, so nothing may borrow one from a same-named sheet.
        assert!(entry["drawing_title"].is_null(), "{raw:?}: {entry}");
        let want = format!("{label}_000");
        match raw {
            "auto" | "ALL" => {
                assert_eq!(hint, "Re-run with --layout all", "{raw:?}");
                assert_eq!(entry["raw_name"], raw, "{raw:?}: {entry}");
                let all = inspect(&split_hint_argv(hint.strip_prefix("Re-run with ").unwrap()));
                assert!(all.to_string().contains(&want), "{raw:?}: {all}");
            }
            "R&D #2" => {
                // Inert inside double quotes in every shell, so it is printed as is.
                assert_eq!(hint, "Re-run with --layout \"R&D #2\"", "{raw:?}");
                let args = split_hint_argv(hint.strip_prefix("Re-run with ").unwrap());
                assert_eq!(args, ["--layout", raw]);
                assert!(entry.get("raw_name").is_none(), "{raw:?}: {entry}");
                assert_eq!(extracted_texts(&inspect(&args)), [want], "{raw:?}");
            }
            _ => {
                assert_eq!(hint, MANUAL, "{raw:?}");
                // The placeholder stands for `raw_name`, which reopens exactly this tab.
                let exact = entry["raw_name"].as_str().unwrap_or_else(|| panic!("{entry}"));
                assert_eq!(exact, raw);
                let reopened = inspect(&["--layout".to_owned(), exact.to_owned()]);
                assert_eq!(extracted_texts(&reopened), [want], "{raw:?}");
            }
        }
    }
}

#[test]
fn budget_hints_enumerate_literal_selector_tabs() {
    let tmp = hermetic_tempdir();
    let mut doc = CadDocument::new();
    add_texts(&mut doc, None, "MODEL", 221);
    // Distinct totals identify projected entries even when --fields omits raw_layout.
    let tabs = [("auto", "AUTO", 41), ("ALL", "ALLTAB", 42), ("Plan A", "PLAN", 43)];
    for (raw, prefix, count) in [("%%097uto", "ALIAS", 40)].into_iter().chain(tabs) {
        doc.add_layout(raw).unwrap();
        add_texts(&mut doc, Some(raw), prefix, count);
    }
    DxfWriter::new(&doc).write_to_file(tmp.path().join("tabs.dxf")).unwrap();

    for fields in ["", "--fields texts"] {
        let args = split_hint_argv(&format!(
            "inspect tabs.dxf --layout all --include-occluded --budget-tokens 850 --json {fields}"
        ));
        let limited = run_in_dir(tmp.path(), &args);
        let sheets = limited["inspect"]["layouts_inspected"].as_array().unwrap();
        for (raw, prefix, count) in tabs {
            let sheet = sheets.iter().find(|s| s["texts_total"] == count).unwrap();
            let hint = pick_recovery_hint(sheet);
            let args = split_hint_argv(hint);
            assert!(args.iter().any(|arg| arg == "--include-occluded"), "{hint}");
            let replay = run_in_dir(tmp.path(), &args);
            assert_eq!(replay["doc_id"], limited["doc_id"], "{hint}");
            let mut texts = if raw == "Plan A" {
                assert!(hint.contains("--layout \"Plan A\""), "{hint}");
                extracted_texts(&replay)
            } else {
                assert!(args.windows(2).any(|pair| pair == ["--layout", "all"]), "{hint}");
                let all = replay["inspect"]["layouts_inspected"].as_array().unwrap();
                let tab = all.iter().find(|s| s["raw_layout"] == raw).unwrap();
                tab["texts"].as_array().unwrap().iter()
                    .map(|t| t["text"].as_str().unwrap().to_owned())
                    .collect()
            };
            texts.sort();
            let expected: Vec<_> = (0..count).map(|i| format!("{prefix}_{i:03}")).collect();
            assert_eq!(texts, expected, "{raw}: {hint}");
        }
    }
}
