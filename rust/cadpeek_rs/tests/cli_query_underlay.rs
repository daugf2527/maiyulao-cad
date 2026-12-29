#![cfg(feature = "cli")]
//! `query` names an underlay whose size the drawing does not store.
use serde_json::json;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn query_reports_the_unknown_extent_of_an_unclipped_underlay_280() {
    let dir = hermetic_tempdir();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1018.dwg");
    let drawing = dir.path().join("sample.dwg");
    std::fs::copy(source, &drawing).expect("copy the sample");
    let out = run_json(
        &["query", path_str(&drawing), "--type", "UNDERLAY", "--json"],
        dir.path(),
        "query",
    );
    assert_eq!(out["entities"].as_array().map(Vec::len), Some(1), "{out}");
    let bbox = &out["entities"][0]["bbox"];
    assert_eq!((&bbox[0], &bbox[1]), (&bbox[2], &bbox[3]), "only the insertion point is stored");
    assert_eq!(out["degraded"], json!(true), "{out}");
    let reasons = out["degraded_reasons"].as_array().expect("reasons");
    assert!(reasons.contains(&json!("underlay_extent_unknown(1)")), "{reasons:?}");
}
