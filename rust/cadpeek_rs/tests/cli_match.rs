#![cfg(feature = "cli")]
//! Exercise the public JS wrapper, native dispatch and TypeScript declaration together.

use serde_json::{json, Value};
use std::process::Command;

fn eval(code: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    let output = cmd
        .args(["eval", "--workspace"])
        .arg(dir.path())
        .args(["--code", code, "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut response: Value = serde_json::from_slice(&output.stdout).unwrap();
    response["result"].take()
}

#[test]
fn match_minimizes_the_total_in_both_orientations() {
    let result = eval(
        r#"
const costs = [[1, 1.5, 8], [1.25, 20, 9]];
const wide = cad.match(costs);
const tall = cad.match([[8, 9], [1, 1.25], [1.5, 20]]);
return [wide, tall, costs, cad.match([]), cad.match([[], []]),
        cad.dts().includes("function match(costMatrix: number[][])")];
"#,
    );
    assert_eq!(
        result,
        json!([
            {"pairs": [
                {"source_index": 0, "target_index": 1, "cost": 1.5},
                {"source_index": 1, "target_index": 0, "cost": 1.25}
            ], "total_cost": 2.75},
            {"pairs": [
                {"source_index": 1, "target_index": 1, "cost": 1.25},
                {"source_index": 2, "target_index": 0, "cost": 1.5}
            ], "total_cost": 2.75},
            [[1, 1.5, 8], [1.25, 20, 9]],
            {"pairs": [], "total_cost": 0},
            {"pairs": [], "total_cost": 0},
            true
        ])
    );
}

#[test]
fn match_rejects_bad_inputs_before_serialization() {
    let errors = eval(
        r#"
const matrix = [[0]];
const row = new Array(257).fill(0);
const attempts = [
  () => cad.match(), () => cad.match(matrix, undefined),
  () => cad.match(null), () => cad.match([0]), () => cad.match([[], [1]]),
  () => cad.match([["0"]]), () => cad.match([[null]]), () => cad.match([[false]]),
  () => cad.match([[-1]]), () => cad.match([[NaN]]), () => cad.match([[Infinity]]),
  () => cad.match(new Array(1)), () => cad.match([new Array(1)]),
  () => cad.match(new Array(256).fill(row))
];
return attempts.map(fn => {
  try { fn(); return "accepted"; } catch (e) { return e.code; }
});
"#,
    );
    assert_eq!(errors, json!(vec!["COACH_INVALID_COST_MATRIX"; 14]));
}
