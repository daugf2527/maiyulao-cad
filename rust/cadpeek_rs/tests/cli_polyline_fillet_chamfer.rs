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
    assert!(
        !output.status.success(),
        "expected failure, stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn polyline_fillet_chamfer_all_and_single_corner_and_cross_layer_lines() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let expected_bulge = (std::f64::consts::FRAC_PI_8).tan();

    let res = eval(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("L1", { color: 1 });
d.layer("L2", { color: 2 });
d.layer("CORNERS", { color: 3 });

d.polyline([[0, 0], [100, 0], [100, 60], [0, 60]], { closed: true, id: "rectAll" });
d.fillet("rectAll", 10, { all: true });

d.polyline([[200, 0], [200, 60], [300, 60], [300, 0]], { closed: true, id: "rectCw" });
d.fillet("rectCw", 10, { picks: [[200, 30], [250, 60]] });

d.polyline([[0, 100], [50, 100], [50, 150]], { closed: false, id: "openL" });
d.chamfer("openL", 10, { distance2: 5, picks: [[25, 100], [50, 125]] });

d.polyline([[100, 100], [180, 100], [180, 160], [100, 160]], { closed: true, id: "chamAll" });
d.chamfer("chamAll", 8, { all: true });

d.line([0, 200], [40, 200], { layer: "L1", id: "la" });
d.line([40, 200], [40, 240], { layer: "L2", id: "lb" });
d.fillet("la", "lb", 5, { layer: "CORNERS" });

d.save("out.dxf");
return true;
"#,
    );
    assert_eq!(res, json!(true));

    let doc = DxfReader::from_file(ws.join("out.dxf")).unwrap().read().unwrap();
    let polys: Vec<_> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::LwPolyline(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(polys.len(), 4);

    // 1. rectAll: closed CCW -> 8 vertices, 4 positive bulges tan(pi/8)
    let rect_all = polys
        .iter()
        .find(|p| p.vertices.iter().all(|v| v.location.x <= 100.0 && v.location.y <= 60.0))
        .expect("rectAll");
    assert_eq!(rect_all.vertices.len(), 8);
    let pos_bulges: Vec<f64> = rect_all.vertices.iter().map(|v| v.bulge).filter(|b| b.abs() > 1e-6).collect();
    assert_eq!(pos_bulges.len(), 4);
    for b in pos_bulges {
        assert!((b - expected_bulge).abs() < 1e-6, "got bulge {b}");
    }

    // 2. rectCw: closed CW -> 5 vertices, 1 negative bulge -tan(pi/8)
    let rect_cw = polys
        .iter()
        .find(|p| p.vertices.iter().any(|v| v.location.x >= 200.0))
        .expect("rectCw");
    assert_eq!(rect_cw.vertices.len(), 5);
    let neg_bulges: Vec<f64> = rect_cw.vertices.iter().map(|v| v.bulge).filter(|b| b.abs() > 1e-6).collect();
    assert_eq!(neg_bulges.len(), 1);
    assert!((neg_bulges[0] + expected_bulge).abs() < 1e-6, "got bulge {}", neg_bulges[0]);

    // 3. openL: 3 -> 4 vertices, chamfered at (40, 100) -> (50, 105)
    let open_l = polys
        .iter()
        .find(|p| !p.is_closed)
        .expect("openL");
    assert_eq!(open_l.vertices.len(), 4);
    assert!((open_l.vertices[1].location.x - 40.0).abs() < 1e-6);
    assert!((open_l.vertices[2].location.y - 105.0).abs() < 1e-6);

    // 4. chamAll: 8 vertices, 0 bulges
    let cham_all = polys
        .iter()
        .find(|p| p.is_closed && p.vertices.iter().all(|v| v.location.y >= 100.0))
        .expect("chamAll");
    assert_eq!(cham_all.vertices.len(), 8);
    assert!(cham_all.vertices.iter().all(|v| v.bulge.abs() < 1e-9));

    // 5. Cross-layer LINE fillet connector sits on CORNERS
    let arc = doc
        .entities()
        .find_map(|e| match e {
            EntityType::Arc(a) => Some(a),
            _ => None,
        })
        .expect("cross-layer fillet arc");
    assert_eq!(arc.common.layer, "CORNERS");
    assert!((arc.radius - 5.0).abs() < 1e-6);
}

#[test]
fn polyline_and_cross_layer_corner_reject_invalid_cases() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();

    // Non-adjacent picks rejected
    let e1 = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [100, 0], [100, 60], [0, 60]], { closed: true, id: "r" });
d.fillet("r", 5, { picks: [[50, 0], [50, 60]] });
d.save("e1.dxf");
"#,
    );
    assert!(e1.contains("neighbouring"), "e1={e1}");

    // Radius exceeding half-side rejected
    let e2 = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [20, 0], [20, 20], [0, 20]], { closed: true, id: "r" });
d.fillet("r", 12, { all: true });
d.save("e2.dxf");
"#,
    );
    assert!(e2.contains("exceeds available polyline segment length"), "e2={e2}");

    // Cross-layer lines without `layer` still rejected
    let e3 = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("L1", { color: 1 });
d.layer("L2", { color: 2 });
d.line([0, 0], [40, 0], { layer: "L1", id: "a" });
d.line([40, 0], [40, 40], { layer: "L2", id: "b" });
d.fillet("a", "b", 5);
d.save("e3.dxf");
"#,
    );
    assert!(e3.contains("same layer"), "e3={e3}");

    // Unknown `layer` rejected
    let e4 = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("L1", { color: 1 });
d.layer("L2", { color: 2 });
d.line([0, 0], [40, 0], { layer: "L1", id: "a" });
d.line([40, 0], [40, 40], { layer: "L2", id: "b" });
d.fillet("a", "b", 5, { layer: "NO_SUCH" });
d.save("e4.dxf");
"#,
    );
    assert!(e4.contains("unknown layer"), "e4={e4}");

    // Second fillet on already-bulged corner rejected explicitly
    let e5 = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [100, 0], [100, 60], [0, 60]], { closed: true, id: "r" });
d.fillet("r", 10, { all: true });
d.fillet("r", 5, { all: true });
d.save("e5.dxf");
"#,
    );
    assert!(e5.contains("straight adjacent segments"), "e5={e5}");
}

fn polyline_points(path: &Path) -> Vec<(f64, f64, f64)> {
    let doc = DxfReader::from_file(path).unwrap().read().unwrap();
    let poly = doc
        .entities()
        .find_map(|e| match e {
            EntityType::LwPolyline(p) => Some(p),
            _ => None,
        })
        .expect("polyline");
    poly.vertices
        .iter()
        .map(|v| (v.location.x, v.location.y, v.bulge))
        .collect()
}

fn assert_points(got: &[(f64, f64, f64)], want: &[(f64, f64, f64)], label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: got {got:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(
            (g.0 - w.0).abs() < 1e-9 && (g.1 - w.1).abs() < 1e-9 && (g.2 - w.2).abs() < 1e-9,
            "{label}: got {got:?}, want {want:?}"
        );
    }
}

#[test]
fn open_polyline_end_point_picks_stay_on_their_end_segments() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let b = (std::f64::consts::FRAC_PI_8).tan();
    let res = eval(
        ws,
        r#"
const square = [[0, 0], [100, 0], [100, 100], [0, 100]];
const corner = (name, op, picks) => {
  const d = new cad.Drawing({ units: "mm" });
  d.polyline(square, { id: "p" });
  d[op]("p", 10, { picks });
  d.save(name + ".dxf");
};
// The last segment's end point, and a pick past it, are on the last segment, not the first.
corner("interior", "fillet", [[100, 50], [50, 100]]);
corner("end", "fillet", [[100, 50], [0, 100]]);
corner("past_end", "fillet", [[100, 50], [-10, 100]]);
corner("end_first", "fillet", [[0, 100], [100, 50]]);
corner("chamfer_end", "chamfer", [[100, 50], [0, 100]]);
// The start point stays on the first segment.
corner("start", "fillet", [[0, 0], [100, 50]]);
// A two-segment polyline picked at its end point fillets its only corner.
const two = new cad.Drawing({ units: "mm" });
two.polyline([[0, 0], [100, 0], [100, 100]], { id: "p" });
two.fillet("p", 10, { picks: [[50, 0], [100, 100]] });
two.save("two.dxf");
const ends = new cad.Drawing({ units: "mm" });
ends.polyline([[0, 0], [100, 0], [100, 100]], { id: "p" });
ends.fillet("p", 10, { picks: [[0, 0], [100, 100]] });
ends.save("two_ends.dxf");
return true;
"#,
    );
    assert_eq!(res, json!(true));

    let top_right = [
        (0.0, 0.0, 0.0),
        (100.0, 0.0, 0.0),
        (100.0, 90.0, b),
        (90.0, 100.0, 0.0),
        (0.0, 100.0, 0.0),
    ];
    for name in ["interior", "end", "past_end", "end_first"] {
        assert_points(&polyline_points(&ws.join(format!("{name}.dxf"))), &top_right, name);
    }
    assert_points(
        &polyline_points(&ws.join("chamfer_end.dxf")),
        &[
            (0.0, 0.0, 0.0),
            (100.0, 0.0, 0.0),
            (100.0, 90.0, 0.0),
            (90.0, 100.0, 0.0),
            (0.0, 100.0, 0.0),
        ],
        "chamfer_end",
    );
    assert_points(
        &polyline_points(&ws.join("start.dxf")),
        &[
            (0.0, 0.0, 0.0),
            (90.0, 0.0, b),
            (100.0, 10.0, 0.0),
            (100.0, 100.0, 0.0),
            (0.0, 100.0, 0.0),
        ],
        "start",
    );
    let corner = [
        (0.0, 0.0, 0.0),
        (90.0, 0.0, b),
        (100.0, 10.0, 0.0),
        (100.0, 100.0, 0.0),
    ];
    assert_points(&polyline_points(&ws.join("two.dxf")), &corner, "two");
    assert_points(&polyline_points(&ws.join("two_ends.dxf")), &corner, "two_ends");
}

#[test]
fn open_polyline_end_point_picks_still_require_neighbouring_segments() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    // Start and end points of a three-segment polyline are on segments 0 and 2.
    let err = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [100, 0], [100, 100], [0, 100]], { id: "p" });
d.fillet("p", 10, { picks: [[0, 0], [0, 100]] });
d.save("bad.dxf");
"#,
    );
    assert!(err.contains("neighbouring"), "err={err}");
    // Both picks on the last segment, one of them its end point, name a single segment.
    let err = eval_err(
        ws,
        r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [100, 0], [100, 100]], { id: "p" });
d.chamfer("p", 10, { picks: [[100, 50], [100, 100]] });
d.save("same.dxf");
"#,
    );
    assert!(err.contains("neighbouring"), "err={err}");
}
