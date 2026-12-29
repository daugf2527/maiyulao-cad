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
fn place_grid_respects_holes_obstacles_and_count() {
    let result = eval(
        r#"
const box = [0, 0, 6, 2];
const exterior = [[0, 0], [6, 0], [6, 2], [0, 2]];
const hole = [[1, 0.5], [2, 0.5], [2, 1.5], [1, 1.5]];
const area = {exterior, holes: [hole]};
const blocked = [[4, 0, 6, 2]];
const grid = cad.place(area, blocked, {minSpacing: 1});
const repeat = cad.place(area, blocked, {minSpacing: 1, mode: "grid", margin: 0});
return [
  grid.points.length,
  grid.points.every(p => p[0] < 4 && !(p[1] === 1 && (p[0] === 1 || p[0] === 2))),
  JSON.stringify(grid) === JSON.stringify(repeat),
  cad.place(box, [], {minSpacing: 2, count: 2}),
  cad.place(exterior, [{exterior}], {minSpacing: 2, count: 3}),
  cad.dts().includes("function place(region: PlaceRegion, obstacles: PlaceRegion[], opts: PlaceOptions)")
];
"#,
    );
    assert_eq!(
        result,
        json!([10, true, true, {"points": [[0, 0], [6, 2]]}, {"points": []}, true])
    );
}

#[test]
fn place_boundary_samples_only_the_inset_exterior() {
    let result = eval(
        r#"
const outer = [[0, 0], [8, 0], [8, 8], [0, 8]];
const hole = [[3, 3], [5, 3], [5, 5], [3, 5]];
const area = {exterior: outer, holes: [hole]};
const opts = {mode: "boundary", minSpacing: 2, margin: 1};
const edge = cad.place(area, [], opts).points;
const obstacle = [[0, 0], [2, 0], [2, 2], [0, 2]];
const filtered = cad.place(area, [obstacle], opts).points;
return [
  edge.length,
  edge.every(p => p[0] === 1 || p[0] === 7 || p[1] === 1 || p[1] === 7),
  filtered.length,
  filtered.every(p => p[0] >= 3 || p[1] >= 3)
];
"#,
    );
    assert_eq!(result, json!([12, true, 11, true]));
}

#[test]
fn place_rejects_malformed_and_oversized_arguments_before_dispatch() {
    let errors = eval(
        r#"
const box = [0, 0, 2, 2];
const ring = [[0, 0], [2, 0], [0, 2]];
const opts = {minSpacing: 1};
const exterior = [[0, 0], [520, 0], [520, 4], [0, 4]];
const holes = [];
for (let x = 1; x <= 513; x += 2) holes.push([[x, 1], [x + 1, 1], [x, 2]]);
const attempts = [
  () => cad.place(box, []), () => cad.place(box, [], opts, undefined),
  () => cad.place(box, null, opts), () => cad.place(box, [], null),
  () => cad.place(box, [], {}), () => cad.place(box, [], {minSpacing: 0}),
  () => cad.place(box, [], {minSpacing: Infinity}), () => cad.place(box, [], {minSpacing: "1"}),
  () => cad.place(box, [], {minSpacing: 1, margin: -1}), () => cad.place(box, [], {minSpacing: 1, margin: null}),
  () => cad.place(box, [], {minSpacing: 1, margin: 1e11 + 1}),
  () => cad.place(box, [], {minSpacing: 1, mode: "rows"}),
  () => cad.place(box, [], {minSpacing: 1, count: null}), () => cad.place(box, [], {minSpacing: 1, count: 1.5}),
  () => cad.place(box, [], {minSpacing: 1, count: 0}), () => cad.place(box, [], {minSpacing: 1, count: 65537}),
  () => cad.place([2, 0, 0, 2], [], opts), () => cad.place(box, [[0, 1, 2, 1]], opts),
  () => cad.place([0, 0, NaN, 1], [], opts), () => cad.place([[0, 0, 0], [1, 0], [0, 1]], [], opts),
  () => cad.place({exterior: ring, holes: null}, [], opts),
  () => cad.place({exterior, holes}, [], opts),
  () => cad.place({exterior, holes: holes.slice(0, 128)}, [{exterior, holes: holes.slice(128)}], opts),
  () => cad.place(new Array(3), [], opts), () => cad.place(box, new Array(1), opts),
  () => cad.place(box, new Array(21845).fill(ring), opts),
  () => cad.place(box, new Array(257).fill(new Array(257).fill([0, 0])), opts),
  () => cad.place(box, [], {minSpacing: 1, spacing: 4})
];
return attempts.map(fn => {
  try { fn(); return "accepted"; } catch (e) { return e.code; }
});
"#,
    );
    let mut expected = vec!["COACH_INVALID_PLACEMENT"; 27];
    expected.push("COACH_UNKNOWN_OPTION");
    assert_eq!(errors, json!(expected));
}
