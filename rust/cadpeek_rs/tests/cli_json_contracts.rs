#![cfg(feature = "cli")]
//! Lock the shape of the CLI's `--json` output.
//!
//! Each case in `tests/contracts/cases.json` runs one command on a drawing made from
//! `examples/apartment.json`. Its output is reduced to the set of `path: type` lines it contains
//! (values are ignored, array items are merged under `[]`) and compared with
//! `tests/contracts/<case>.txt`. A field that is renamed, removed, added or changes type fails the
//! test, so a change to what callers parse is always a visible change in review.
//!
//! After an intended change, write the files again with
//! `UPDATE_CLI_CONTRACTS=1 cargo test --features cli --test cli_json_contracts` and commit them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn contracts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/contracts")
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Every `path: type` pair in `value`. The root is `$`; array items share the path `name[]`.
fn shape(value: &Value, path: &str, out: &mut BTreeSet<String>) {
    let shown = if path.is_empty() { "$" } else { path };
    out.insert(format!("{shown}: {}", kind(value)));
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let next = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                shape(child, &next, out);
            }
        }
        Value::Array(items) => {
            let next = format!("{path}[]");
            for child in items {
                shape(child, &next, out);
            }
        }
        _ => {}
    }
}

fn run_json(args: &[&str], cwd: &Path) -> Value {
    let out = hermetic_cmd()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn maiyulao-cad");
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "{args:?} (exit {:?}) did not print JSON: {e}\nstdout: {stdout}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// The edit case changes the color of the first LINE, at the drawing's current snapshot.
fn write_edit_request(dir: &Path) {
    let lines = run_json(
        &["query", "a.dxf", "--type", "LINE", "--limit", "1", "--json"],
        dir,
    );
    let handle = lines["entities"][0]["handle_hex"]
        .as_str()
        .expect("a LINE handle");
    let request = json!({
        "snapshot_version": lines["snapshot_version"],
        "operations": [{ "op": "set", "handle_hex": handle, "color": 1 }],
    });
    std::fs::write(dir.join("edit.json"), request.to_string()).expect("write edit.json");
}

#[test]
fn cli_json_output_keeps_its_shape() {
    let dir = hermetic_tempdir();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::copy(
        repo.join("examples/apartment.json"),
        dir.path().join("apartment.json"),
    )
    .expect("copy fixture");

    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(contracts_dir().join("cases.json")).expect("read cases.json"),
    )
    .expect("parse cases.json");
    let update = std::env::var_os("UPDATE_CLI_CONTRACTS").is_some();
    let mut changed = Vec::new();

    for case in &cases {
        let name = case["name"].as_str().expect("case name");
        let args: Vec<&str> = case["args"]
            .as_array()
            .expect("case args")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if name == "annotate_edit" {
            write_edit_request(dir.path());
        }
        let output = run_json(&args, dir.path());
        let mut lines = BTreeSet::new();
        shape(&output, "", &mut lines);
        let mut text = lines.into_iter().collect::<Vec<_>>().join("\n");
        text.push('\n');

        let file = contracts_dir().join(format!("{name}.txt"));
        if update {
            std::fs::write(&file, &text)
                .unwrap_or_else(|e| panic!("write {}: {e}", file.display()));
            continue;
        }
        let want = std::fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        if want.replace("\r\n", "\n") != text {
            let old: BTreeSet<&str> = want.lines().collect();
            let new: BTreeSet<&str> = text.lines().collect();
            let gone: Vec<_> = old.difference(&new).map(|l| format!("  - {l}")).collect();
            let added: Vec<_> = new.difference(&old).map(|l| format!("  + {l}")).collect();
            changed.push(format!(
                "{name} ({}):\n{}\n{}",
                path_str(&file),
                gone.join("\n"),
                added.join("\n")
            ));
        }
    }
    assert!(
        changed.is_empty(),
        "the --json output changed shape. If this is intended, run \
         UPDATE_CLI_CONTRACTS=1 cargo test --features cli --test cli_json_contracts and commit the files.\n\n{}",
        changed.join("\n\n")
    );
}

#[test]
fn every_case_has_a_contract_file() {
    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(contracts_dir().join("cases.json")).expect("read cases.json"),
    )
    .expect("parse cases.json");
    let mut names = BTreeSet::new();
    for case in &cases {
        let name = case["name"].as_str().expect("case name");
        assert!(names.insert(name), "case {name} is listed twice");
        assert!(
            contracts_dir().join(format!("{name}.txt")).is_file(),
            "no contract file for {name}"
        );
    }
    for entry in std::fs::read_dir(contracts_dir()).expect("list contracts") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|e| e == "txt") {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            assert!(
                names.contains(stem),
                "{} has no case in cases.json",
                path.display()
            );
        }
    }
}
