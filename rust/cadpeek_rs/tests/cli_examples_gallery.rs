#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Run every script in `examples/gallery` and check the files it saves and the facts it returns
//! against `examples/gallery/expected.json`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::DxfReader;
use serde_json::Value;

const SCRIPTS: &[(&str, &str)] = &[
    (
        "a3-title-sheet",
        include_str!("../../../examples/gallery/a3-title-sheet.js"),
    ),
    (
        "bolted-plate",
        include_str!("../../../examples/gallery/bolted-plate.js"),
    ),
    (
        "door-window-schedule",
        include_str!("../../../examples/gallery/door-window-schedule.js"),
    ),
    (
        "floor-plan-two-bedroom",
        include_str!("../../../examples/gallery/floor-plan-two-bedroom.js"),
    ),
    (
        "parking-lot",
        include_str!("../../../examples/gallery/parking-lot.js"),
    ),
    (
        "pipe-layout",
        include_str!("../../../examples/gallery/pipe-layout.js"),
    ),
    (
        "quantity-takeoff",
        include_str!("../../../examples/gallery/quantity-takeoff.js"),
    ),
    (
        "revise-drawing",
        include_str!("../../../examples/gallery/revise-drawing.js"),
    ),
    (
        "road-cross-section",
        include_str!("../../../examples/gallery/road-cross-section.js"),
    ),
    (
        "sheet-metal-bracket",
        include_str!("../../../examples/gallery/sheet-metal-bracket.js"),
    ),
    (
        "single-line-diagram",
        include_str!("../../../examples/gallery/single-line-diagram.js"),
    ),
    (
        "spur-gear",
        include_str!("../../../examples/gallery/spur-gear.js"),
    ),
    (
        "stair-plan",
        include_str!("../../../examples/gallery/stair-plan.js"),
    ),
    (
        "stepped-shaft",
        include_str!("../../../examples/gallery/stepped-shaft.js"),
    ),
    (
        "survey-grid",
        include_str!("../../../examples/gallery/survey-grid.js"),
    ),
    (
        "symbol-library",
        include_str!("../../../examples/gallery/symbol-library.js"),
    ),
];

/// Numbers match to a part in a million, so a last-digit change in rounding does not fail the gallery.
fn same(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (
                a.as_f64().unwrap_or(f64::NAN),
                b.as_f64().unwrap_or(f64::NAN),
            );
            (a - b).abs() <= 1e-6 * a.abs().max(1.0)
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => expected == actual,
    }
}

/// Every save and commit receipt in a result that reports a read-back must have passed it.
fn readbacks(value: &Value, found: &mut Vec<bool>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Bool(ok)) = map.get("readback_verified") {
                found.push(*ok);
            }
            map.values().for_each(|v| readbacks(v, found));
        }
        Value::Array(items) => items.iter().for_each(|v| readbacks(v, found)),
        _ => {}
    }
}

#[test]
fn gallery_lists_every_script_once() {
    let expected: Vec<Value> =
        serde_json::from_str(include_str!("../../../examples/gallery/expected.json"))
            .expect("expected.json");
    let listed: Vec<&str> = expected.iter().filter_map(|e| e["name"].as_str()).collect();
    let scripts: Vec<&str> = SCRIPTS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        listed, scripts,
        "expected.json and SCRIPTS must name the same scripts in the same order"
    );
    let readme = include_str!("../../../examples/gallery/README.md");
    for name in scripts {
        assert!(
            readme.contains(&format!("examples/gallery/{name}.js")),
            "README.md has no run line for {name}"
        );
    }
}

#[test]
fn every_gallery_script_saves_its_files_and_returns_its_facts() {
    let expected: Vec<Value> =
        serde_json::from_str(include_str!("../../../examples/gallery/expected.json"))
            .expect("expected.json");
    for (name, script) in SCRIPTS {
        let want = expected
            .iter()
            .find(|e| e["name"] == *name)
            .unwrap_or_else(|| panic!("{name} not in expected.json"));
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir(dir.path().join(".git")).expect("workspace marker");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.path().to_owned()),
            ..CompilerEvalOpts::default()
        };
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{name} failed: {e}"));
        let result = &out["result"];

        let mut checks = Vec::new();
        readbacks(result, &mut checks);
        assert!(
            !checks.is_empty(),
            "{name} returned no save receipt: {result}"
        );
        assert!(
            checks.iter().all(|ok| *ok),
            "{name} has a save that did not read back: {result}"
        );

        assert!(
            same(&want["facts"], &result["facts"]),
            "{name} facts changed\nwant: {}\ngot:  {}",
            want["facts"],
            result["facts"]
        );

        for file in want["files"].as_array().expect("files") {
            let file = file.as_str().expect("file name");
            let path = dir.path().join(file);
            let doc = DxfReader::from_file(&path)
                .unwrap_or_else(|e| panic!("{name}: open {file}: {e}"))
                .read()
                .unwrap_or_else(|e| panic!("{name}: read {file}: {e}"));
            assert!(
                doc.entities().next().is_some(),
                "{name}: {file} has no entities"
            );
        }
    }
}
