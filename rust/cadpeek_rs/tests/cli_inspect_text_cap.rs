#![cfg(feature = "cli")]

use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

fn inspect(path: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .arg("inspect")
        .arg(path)
        .args(["--layout", "Model", "--json"])
        .args(args)
        .output()
        .expect("run inspect");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: Value = serde_json::from_slice(&output.stdout).expect("inspect JSON");
    payload["inspect"].clone()
}

#[test]
fn text_summary_cap_explains_partial_results_and_recovery() {
    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let path = dir.path().join("dense-text.dxf");
    let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");
    for i in 0..85 {
        write!(
            dxf,
            "0\nTEXT\n8\n0\n10\n0.0\n20\n{i}.0\n40\n0.5\n1\nLABEL_{i:03}\n"
        )
        .unwrap();
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(&path, dxf).expect("synthetic text drawing");

    for (args, cap) in [(&[][..], 80), (&["--max-texts", "0"][..], 0)] {
        let summary = inspect(&path, args);
        assert_eq!(summary["texts_total"], 85);
        assert_eq!(summary["texts_truncated"], true);
        assert_eq!(summary["texts"].as_array().unwrap().len(), cap);
        let hint = summary["hint"].as_str().unwrap();
        assert!(hint.starts_with(&format!("Text summary capped at {cap} of 85 texts.")));
        let keys: Vec<_> = summary.as_object().unwrap().keys().map(String::as_str).collect();
        assert!(
            keys.iter().position(|&key| key == "hint").unwrap()
                < keys.iter().position(|&key| key == "texts").unwrap()
        );
        for recovery in ["--max-texts", "--full", "ANY_TEXT", "next_offset"] {
            assert!(hint.contains(recovery), "missing {recovery}: {hint}");
        }
    }

    let complete = inspect(&path, &["--max-texts", "85"]);
    assert_eq!(complete["texts_truncated"], false);
    assert_eq!(complete["texts"].as_array().unwrap().len(), 85);
    assert!(!complete["hint"].as_str().unwrap().contains("Text summary capped"));

    let full = inspect(&path, &["--full", "--max-texts", "0"]);
    assert_eq!(full["texts_truncated"], false);
    assert_eq!(full["texts"].as_array().unwrap().len(), 85);

    let projection = inspect(&path, &["--fields", "texts"]);
    assert_eq!(projection["texts_truncated"], true);
    assert_eq!(projection["texts_total"], 85);
    assert!(projection.get("hint").is_none());
}

#[test]
fn design_note_summary_caps_both_the_sheet_and_its_frame() {
    use acadrust::entities::MText;
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};

    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let path = dir.path().join("notes.dxf");
    let mut doc = CadDocument::new();
    for i in 0..85 {
        let position = Vector3::new(f64::from(i % 10) * 500., f64::from(i / 10) * 100., 0.);
        let value = format!(r"FCU-{i:04}\PDesign airflow 680 m3/h, cooling load 3.6 kW");
        let note = MText::with_value(value, position).with_height(10.);
        doc.add_entity(EntityType::MText(Box::new(note)))
            .expect("add note");
    }
    DxfWriter::new(&doc)
        .write_to_file(&path)
        .expect("write notes");

    let full = inspect(&path, &["--full", "--max-texts", "0"]);
    let notes = full["design_notes"].as_array().unwrap();
    assert_eq!(notes.len(), 85);
    let frame = &full["frames"]["frames"][0];
    assert_eq!(frame["design_notes"].as_array().unwrap().len(), 85);
    assert_eq!(frame["design_note_indices"].as_array().unwrap().len(), 85);
    for (args, cap) in [
        (&[][..], 80),
        (&["--max-texts", "2"][..], 2),
        (&["--max-texts", "0"][..], 0),
    ] {
        let summary = inspect(&path, args);
        assert_eq!(summary["design_notes"].as_array().unwrap().len(), cap);
        assert_eq!(summary["design_notes_total"], 85);
        assert_eq!(summary["design_notes_truncated"], true);
        assert!(summary["hint"].as_str().unwrap().contains("--full to retrieve all design notes"));
        let frame = &summary["frames"]["frames"][0];
        let len = |key: &str| frame[key].as_array().map_or(0, Vec::len);
        assert_eq!(len("design_notes"), cap);
        assert_eq!(len("design_note_indices"), cap);
        if cap > 0 {
            assert_eq!(frame["design_notes"], summary["design_notes"]);
            assert_eq!(frame["design_note_indices"][cap - 1], cap - 1);
        }
    }
    assert_eq!(full["design_notes_total"], 85);
    assert_eq!(full["design_notes_truncated"], false);
    for fields in [
        "design_notes",
        "design_notes,frames",
        "design_notes,summary_mode",
    ] {
        let page = inspect(&path, &["--max-texts", "2", "--fields", fields]);
        assert_eq!(page["design_notes"].as_array().unwrap(), &notes[..2]);
        assert_eq!(page["design_notes_total"], 85);
        assert_eq!(page["design_notes_truncated"], true);
    }
    let counts = inspect(
        &path,
        &["--fields", "design_notes_total,design_notes_truncated"],
    );
    assert_eq!(counts["design_notes_total"], 85);
    assert_eq!(counts["design_notes_truncated"], true);
    assert!(counts.get("design_notes").is_none());
    for fields in ["texts", "frames", "texts,summary_mode"] {
        let narrow = inspect(&path, &["--fields", fields]);
        assert!(narrow.get("design_notes_total").is_none());
        assert!(narrow.get("design_notes_truncated").is_none());
    }

    let budget = inspect(&path, &["--full", "--budget-tokens", "2000"]);
    assert_eq!(budget["design_notes_total"], 85);
    assert_eq!(budget["design_notes_truncated"], true);
    let kept = budget["design_notes"].as_array().unwrap().len();
    assert!(kept < 85);
    if let Some(indices) = budget["frames"]["frames"][0]["design_note_indices"].as_array() {
        assert!(indices.iter().all(|i| i.as_u64().unwrap() < kept as u64));
    }
}
