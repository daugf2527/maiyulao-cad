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
