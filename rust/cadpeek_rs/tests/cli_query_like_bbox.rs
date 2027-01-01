#![cfg(feature = "cli")]
//! Error codes and exit codes of `query --like-bbox` for invalid templates and incompatible filters.
use serde_json::Value;

pub mod support;
use support::hermetic_cmd;

const DRAWING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/takeoff_bench/03_layer0_exploded_symbols.dxf"
);

fn query(args: &[&str]) -> (Option<i32>, Value) {
    query_file(DRAWING, args)
}

fn query_file(file: &str, args: &[&str]) -> (Option<i32>, Value) {
    let out = hermetic_cmd()
        .args(["query", file, "--json"])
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

#[test]
fn symbol_matching_rejects_entity_filters_without_dropping_layer_or_paging() {
    use acadrust::{entities::Line, CadDocument, DxfWriter, EntityType};

    let tmp = support::hermetic_tempdir();
    let path = tmp.path().join("symbols.dxf");
    let mut doc = CadDocument::new();
    for x in [0.0, 40.0] {
        let a = (x, 0.0);
        let b = (x + 12.0, 0.0);
        let c = (x + 12.0, 6.0);
        let d = (x, 6.0);
        for ((x0, y0), (x1, y1)) in [(a, b), (b, c), (c, d), (d, a), (a, c)] {
            let line = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
    }
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let run = |args: &[&str]| query_file(support::path_str(&path), args);
    let sample = "--like-bbox=-1,-1,13,7";
    let (exit, page) = run(&[sample, "--layer=0", "--offset=1", "--limit=1"]);
    assert_eq!(exit, Some(0), "{page}");
    assert_eq!(page["total_matches"], 2);
    assert_eq!(page["returned"], 1);
    assert_eq!(page["matches"][0]["index"], 2);

    for filter in [
        "--bbox=900,900,910,910",
        "--norm=0.45,0,0.55,1",
        "--type=TEXT",
    ] {
        let (exit, rows) = run(&[filter]);
        assert_eq!(exit, Some(0), "{filter}: {rows}");
        assert_eq!(rows["total"], 0, "{filter}: {rows}");
        let (exit, error) = run(&[sample, filter]);
        assert_eq!(exit, Some(2), "{filter}: {error}");
        assert_eq!(error["error_code"], "INVALID_ARGS");
        assert!(error["message"].as_str().unwrap().contains("like_bbox"));
    }
}

#[test]
fn symbol_matching_rejects_hidden_layers_instead_of_silently_omitting_them() {
    use acadrust::{entities::Circle, tables::Layer, CadDocument, DxfWriter, EntityType};

    let tmp = support::hermetic_tempdir();
    let path = tmp.path().join("hidden.dxf");
    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN");
    frozen.freeze();
    doc.layers.add(frozen).unwrap();
    for (x, layer) in [(0., "0"), (40., "FROZEN")] {
        let mut circle = Circle::from_coords(x, 0., 0., 5.);
        circle.common.layer = layer.to_owned();
        doc.add_entity(EntityType::Circle(circle)).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let file = support::path_str(&path);
    let sample = "--like-bbox=-6,-6,6,6";
    let hidden = "--include-hidden";
    assert_eq!(query_file(file, &[]).1["total"], 1);
    assert_eq!(query_file(file, &[hidden]).1["total"], 2);
    assert_eq!(query_file(file, &[sample]).1["total_matches"], 1);
    let (exit, error) = query_file(file, &[sample, hidden]);
    assert_eq!(exit, Some(2), "{error}");
    assert_eq!(error["error_code"], "INVALID_ARGS");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("--like-bbox") && message.contains(hidden), "{message}");
    let plain = hermetic_cmd().args(["query", file, hidden, sample]).output().unwrap();
    assert_eq!(plain.status.code(), Some(2));
}
