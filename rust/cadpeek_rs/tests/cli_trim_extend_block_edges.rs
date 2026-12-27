#![cfg(feature = "cli")]

use acadrust::{DxfReader, EntityType};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

fn eval(workspace: &Path, code: &str) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(["eval", "--workspace"])
        .arg(workspace)
        .args(["--code", code]);
    let output = cmd.output().expect("run CLI");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut out: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    out["result"].take()
}

fn eval_err(workspace: &Path, code: &str) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(["eval", "--workspace"])
        .arg(workspace)
        .args(["--code", code]);
    let output = cmd.output().expect("run CLI");
    assert!(!output.status.success(), "expected failure, got stdout={}", String::from_utf8_lossy(&output.stdout));
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn trim_and_extend_use_block_and_nested_block_edges_readonly() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let res = eval(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("INNER", (b) => {
  b.arc([0, 0], 10, 0, 90);
});
d.block("WALL", (b) => {
  b.line([0, -20], [0, 20]);
  b.text(2, 2, "IGNORE", { height: 2.5 });
});
d.block("OUTER", (b) => {
  b.insert("INNER", [0, 0], { scale_x: -1, scale_y: 1 });
});
d.block("BOX", (b) => {
  b.polyline([[0, -10], [20, -10], [20, 10], [0, 10]], { closed: true });
});
d.insert("WALL", [50, 0], { id: "insWall" });
d.insert("OUTER", [100, 0], { id: "insOuter" });
d.insert("BOX", [200, 0], { id: "insBox" });
d.line([0, 0], [80, 0], { id: "lTrim" });
d.line([80, 5], [120, 5], { id: "lArc" });
d.line([150, 0], [170, 0], { id: "lExt" });
d.trim("lTrim", ["insWall"], [70, 0]);
d.trim("lArc", ["insOuter"], [85, 5]);
d.extend("lExt", "insBox", { end: "end" });
d.save("out.dxf");
return true;
"#,
    );
    assert_eq!(res, json!(true));

    let doc = DxfReader::from_file(ws.join("out.dxf")).unwrap().read().unwrap();
    let mut lines: Vec<(f64, f64, f64, f64)> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some((l.start.x, l.start.y, l.end.x, l.end.y)),
            _ => None,
        })
        .collect();
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Line trimmed at x=50 (WALL insert at 50,0).
    let trimmed = lines
        .iter()
        .find(|l| l.1.abs() < 1e-6 && l.0.abs() < 1e-6)
        .expect("trimmed wall line");
    assert!((trimmed.2 - 50.0).abs() < 1e-6, "got {trimmed:?}");

    // Line trimmed at mirrored INNER arc centered at (100,0), r=10, y=5 -> x = 100 - sqrt(75).
    let arc_cut = 100.0 - (75.0_f64).sqrt();
    let arc_line = lines
        .iter()
        .find(|l| (l.1 - 5.0).abs() < 1e-6)
        .expect("arc-trimmed line");
    assert!((arc_line.0 - arc_cut).abs() < 1e-5, "got {arc_line:?} expected x0={arc_cut}");
    assert!((arc_line.2 - 120.0).abs() < 1e-6, "got {arc_line:?}");

    // Line extended to x=200 (BOX insert at 200,0).
    let ext_line = lines
        .iter()
        .find(|l| (l.0 - 150.0).abs() < 1e-6)
        .expect("extended line");
    assert!((ext_line.2 - 200.0).abs() < 1e-6, "got {ext_line:?}");

    // Blocks remained intact (WALL still has its line + text).
    let wall_blk = doc.block_records.get("WALL").expect("WALL block");
    assert_eq!(wall_blk.entity_handles.len(), 2);
}

#[test]
fn non_uniform_scale_and_edge_less_blocks_fail_or_keep_straight_edges() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();

    // Arc-only block under non-uniform scale refuses cleanly with ellipse reason.
    let err = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("CIRC", (b) => { b.circle([0, 0], 10); });
d.insert("CIRC", [50, 0], { id: "ins", scale_x: 2, scale_y: 1 });
d.line([0, 0], [80, 0], { id: "ln" });
d.trim("ln", ["ins"], [70, 0]);
d.save("bad.dxf");
"#,
    );
    assert!(err.contains("ellipse"), "err={err}");

    // Text-only block refuses cleanly.
    let err2 = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("TXT", (b) => { b.text(0, 0, "NO_EDGE", { height: 2.5 }); });
d.insert("TXT", [50, 0], { id: "ins" });
d.line([0, 0], [80, 0], { id: "ln" });
d.trim("ln", ["ins"], [70, 0]);
d.save("bad2.dxf");
"#,
    );
    assert!(err2.contains("no usable XY curve edges"), "err2={err2}");

    // Mixed LINE + CIRCLE block under non-uniform scale still trims against LINE.
    eval(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("MIX", (b) => {
  b.circle([0, 0], 10);
  b.line([5, -20], [5, 20]);
});
d.insert("MIX", [50, 0], { id: "ins", scale_x: 2, scale_y: 1 });
d.line([0, 0], [90, 0], { id: "ln" });
d.trim("ln", ["ins"], [80, 0]);
d.save("mix.dxf");
return true;
"#,
    );
    let doc = DxfReader::from_file(ws.join("mix.dxf")).unwrap().read().unwrap();
    let trimmed = doc
        .entities()
        .find_map(|e| match e {
            EntityType::Line(l) if l.start.x.abs() < 1e-6 => Some(l),
            _ => None,
        })
        .expect("mixed trimmed line");
    // 50 + 5 * 2 = 60
    assert!((trimmed.end.x - 60.0).abs() < 1e-6, "got {:?}", trimmed.end);
}
