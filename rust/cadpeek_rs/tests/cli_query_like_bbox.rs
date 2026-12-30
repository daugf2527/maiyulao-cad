#![cfg(feature = "cli")]
//! Error codes and exit codes of `query --like-bbox` when the sample box holds no usable template.
use serde_json::Value;

pub mod support;
use support::hermetic_cmd;

const DRAWING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/takeoff_bench/03_layer0_exploded_symbols.dxf"
);

fn query(args: &[&str]) -> (Option<i32>, Value) {
    let out = hermetic_cmd()
        .args(["query", DRAWING, "--json"])
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let body = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{args:?} did not print JSON: {e}\nstdout: {stdout}"));
    (out.status.code(), body)
}

fn assert_usage_error(args: &[&str], code: &str, message: &str) {
    let (exit, body) = query(args);
    assert_eq!(exit, Some(2), "{args:?}: {body}");
    assert_eq!(body["error_code"], code, "{args:?}: {body}");
    assert_eq!(body["message"], message, "{args:?}: {body}");
}

#[test]
fn unusable_sample_box_is_a_usage_error() {
    assert_usage_error(
        &["--like-bbox=9000000,9000000,9000001,9000001"],
        "INVALID_ARGS",
        "InvalidArgs: EmptyTemplate: no vector segments or circles found inside sample_bbox [9000000.0, 9000000.0, 9000001.0, 9000001.0]",
    );
    assert_usage_error(
        &["--like-bbox=0,0,0,0"],
        "INVALID_BBOX",
        "InvalidBBox: sample_bbox has zero area",
    );
}

#[test]
fn layer_filter_that_empties_the_template_is_a_usage_error() {
    let sample = "--like-bbox=4840,7690,5160,8010";
    let (exit, body) = query(&[sample]);
    assert_eq!(exit, Some(0), "{body}");
    assert!(
        body["total_matches"].as_u64().is_some_and(|n| n > 0),
        "{body}"
    );
    assert_usage_error(
        &[sample, "--layer", "NO-SUCH-LAYER"],
        "INVALID_ARGS",
        "InvalidArgs: EmptyTemplate: no vector segments or circles found inside sample_bbox [4840.0, 7690.0, 5160.0, 8010.0]",
    );
}
