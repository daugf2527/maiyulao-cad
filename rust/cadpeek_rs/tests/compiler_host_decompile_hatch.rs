#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! The code from `decompile()` draws the hatches of the drawing again. One hatch can fill several
//! separate areas, and islands inside its holes, which `d.hatch` does not take as `holes`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, HatchGradientPattern, HatchPattern,
            HatchStyleType, PolylineEdge,
        },
        Hatch, Line,
    },
    types::{Vector2, Vector3},
    CadDocument, Color, DxfWriter, EntityType,
};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn polygon(points: &[(f64, f64)]) -> BoundaryPath {
    let points = points.iter().map(|&(x, y)| Vector2::new(x, y)).collect();
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(points, true)));
    path
}

fn square(x: f64, y: f64, size: f64) -> BoundaryPath {
    polygon(&[(x, y), (x + size, y), (x + size, y + size), (x, y + size)])
}

/// A circle as a two-vertex bulged polyline loop; `bulge` -1 runs it clockwise.
fn circle(x: f64, y: f64, radius: f64, bulge: f64) -> BoundaryPath {
    let vertices = vec![Vector3::new(x - radius, y, bulge), Vector3::new(x + radius, y, bulge)];
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge { vertices, is_closed: true }));
    path
}

fn write_hatches(path: &Path, hatches: Vec<Vec<BoundaryPath>>) {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(0.0, -10.0, 0.0, 100.0, -10.0, 0.0)))
        .expect("add line");
    for loops in hatches {
        let mut hatch = Hatch::new();
        hatch.is_solid = true;
        hatch.style = HatchStyleType::Normal;
        hatch.pattern = HatchPattern::new("SOLID");
        for boundary in loops {
            hatch.add_path(boundary);
        }
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "decompile_hatch.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{e}\n{script}"));
    out["result"].clone()
}

/// Role and area of every boundary loop, hatch by hatch. Sorted, because `query` lists the
/// hatches by position.
fn loops(file: &Path) -> Value {
    let args = ["query", path_str(file), "--layout", "Model", "--no-rotate", "--type", "HATCH"];
    let out = hermetic_cmd().args(args).args(["--include-points", "--json"]).output().expect("query");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let found: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    let describe = |l: &Value| {
        format!("{} {:.0}", l["role"].as_str().expect("role"), l["area"].as_f64().expect("area"))
    };
    let mut hatches: Vec<Vec<String>> = found["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .map(|row| row["hatch"]["boundary_loops"].as_array().expect("loops"))
        .map(|loops| loops.iter().map(describe).collect())
        .collect();
    hatches.sort();
    json!(hatches)
}

/// A boundary loop as its role, the centre of its box rounded to whole units, and its area.
type PlacedLoop = (String, [i64; 2], f64);

/// The role and place of each loop, without its area.
fn shape(hatches: &[Vec<PlacedLoop>]) -> Vec<Vec<(String, [i64; 2])>> {
    hatches.iter().map(|h| h.iter().map(|l| (l.0.clone(), l.1)).collect()).collect()
}

/// Every boundary loop, hatch by hatch, each sorted. Unlike `loops`, the order in which a
/// hatch stores its loops does not count, because `decompile()` moves the loop flagged
/// external first.
fn placed_loops(file: &Path) -> Vec<Vec<PlacedLoop>> {
    let args = ["query", path_str(file), "--layout", "Model", "--no-rotate", "--type", "HATCH"];
    let out = hermetic_cmd().args(args).args(["--include-points", "--json"]).output().expect("query");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let found: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    let describe = |l: &Value| {
        let b: Vec<f64> = serde_json::from_value(l["bbox"].clone()).expect("bbox");
        let centre = [((b[0] + b[2]) / 2.0).round() as i64, ((b[1] + b[3]) / 2.0).round() as i64];
        // Of equal separate areas, whichever measures a hair larger is `outer`; both fill alike.
        let role = match l["role"].as_str().expect("role") {
            "disjoint" => "outer",
            role => role,
        };
        (role.to_owned(), centre, l["area"].as_f64().expect("area"))
    };
    let mut hatches: Vec<Vec<PlacedLoop>> = found["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .map(|row| {
            let rows = row["hatch"]["boundary_loops"].as_array().expect("loops");
            let mut placed: Vec<PlacedLoop> = rows.iter().map(&describe).collect();
            placed.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
            placed
        })
        .collect();
    hatches.sort_by(|a, b| shape(std::slice::from_ref(a)).cmp(&shape(std::slice::from_ref(b))));
    hatches
}

#[test]
fn hatches_with_separate_areas_and_islands_are_drawn_again() {
    let ws = hermetic_tempdir();
    let source = ws.path().join("areas.dxf");
    let repeated = [(400.0, 0.0), (400.0, 0.0), (450.0, 0.0), (450.0, 50.0), (400.0, 0.0)];
    write_hatches(
        &source,
        vec![
            vec![square(0.0, 0.0, 100.0), square(200.0, 0.0, 50.0)],
            vec![square(0.0, 200.0, 100.0), square(10.0, 210.0, 60.0), square(20.0, 220.0, 30.0)],
            // A point given twice in a row must not become an edge without a length.
            vec![square(300.0, 0.0, 40.0), polygon(&repeated)],
            vec![square(0.0, 400.0, 100.0), square(10.0, 410.0, 60.0)],
        ],
    );
    let got = eval(ws.path(), r#"return cad.open("areas.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);

    let before = loops(&source);
    let expected = json!([
        ["outer 10000", "disjoint 2500"],
        ["outer 10000", "hole 3600"],
        ["outer 10000", "hole 3600", "island 900"],
        ["outer 1600", "disjoint 1250"],
    ]);
    assert_eq!(before, expected);
    assert_eq!(loops(&ws.path().join("again.dxf")), before);

    // A hole inside its outline keeps the shorter form.
    let hatches: Vec<&Value> = got["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .filter(|e| e["type"] == "hatch")
        .collect();
    assert!(hatches[..3].iter().all(|h| h["hole_edges"].is_array() && h["points"].is_null()));
    assert_eq!(hatches[3]["holes"][0].as_array().map(Vec::len), Some(4));
    assert!(hatches[3]["edges"].is_null());
}

#[test]
fn bulged_hatches_keep_islands_separate_areas_touching_loops_and_a_late_outer_loop() {
    let ws = hermetic_tempdir();
    let source = ws.path().join("bulged.dxf");
    let mut late_outer = square(0.0, 0.0, 100.0);
    late_outer.flags.set_external(true);
    write_hatches(
        &source,
        vec![
            // The outer loop is stored after its clockwise circular hole.
            vec![circle(50.0, 50.0, 20.0, -1.0), late_outer],
            // A circular island inside a circular hole (Normal style).
            vec![square(0.0, 200.0, 100.0), circle(50.0, 250.0, 30.0, 1.0), circle(50.0, 250.0, 10.0, 1.0)],
            // Two separate round areas.
            vec![circle(250.0, 50.0, 20.0, 1.0), circle(350.0, 50.0, 20.0, 1.0)],
            // A circular hole that touches its outline.
            vec![square(200.0, 200.0, 100.0), circle(220.0, 250.0, 20.0, 1.0)],
        ],
    );
    let got = eval(ws.path(), r#"return cad.open("bulged.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);
    // The copy keeps every loop's role and place. Bulged spans come back as arc edges, which
    // `query` samples with other chords than bulges, so the areas agree to that sampling only.
    let before = placed_loops(&source);
    let again = placed_loops(&ws.path().join("again.dxf"));
    let owned = |r: &str, c: [i64; 2]| (r.to_owned(), c);
    assert_eq!(
        shape(&before),
        vec![
            vec![owned("hole", [50, 50]), owned("outer", [50, 50])],
            vec![owned("hole", [50, 250]), owned("island", [50, 250]), owned("outer", [50, 250])],
            vec![owned("hole", [220, 250]), owned("outer", [250, 250])],
            vec![owned("outer", [250, 50]), owned("outer", [350, 50])],
        ],
        "{before:?}"
    );
    assert_eq!(shape(&again), shape(&before), "{again:?}");
    for (copy, orig) in again.iter().flatten().zip(before.iter().flatten()) {
        let exact = match (copy.0.as_str(), copy.1) {
            ("outer", [50, 50] | [50, 250] | [250, 250]) => 10_000.0,
            ("hole", [50, 250]) => std::f64::consts::PI * 900.0,
            ("island", _) => std::f64::consts::PI * 100.0,
            _ => std::f64::consts::PI * 400.0,
        };
        for area in [copy.2, orig.2] {
            assert!((area - exact).abs() <= 0.01 * exact, "{copy:?} {orig:?} ~ {exact}");
        }
        assert!((copy.2 - orig.2).abs() <= 0.01 * exact, "{copy:?} != {orig:?}");
    }
    // Drawn once more from the copy, nothing moves: the arcs come back as the same arcs.
    let second = eval(ws.path(), r#"return cad.open("again.dxf").decompile();"#);
    assert_eq!(second["loss_report"]["skipped_count"], 0, "{}", second["loss_report"]);
    let code = second["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"third.dxf\").ok;"));
    assert_eq!(saved, true);
    let third = placed_loops(&ws.path().join("third.dxf"));
    assert_eq!(shape(&third), shape(&again), "{third:?}");
    for (copy, orig) in third.iter().flatten().zip(again.iter().flatten()) {
        assert!((copy.2 - orig.2).abs() <= 1e-9 * orig.2, "{copy:?} != {orig:?}");
    }

    let hatches: Vec<&Value> = got["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .filter(|e| e["type"] == "hatch")
        .collect();
    assert_eq!(hatches.len(), 4);
    // Once the outer loop leads, the circle is an ordinary bulged hole.
    assert_eq!(hatches[0]["points"].as_array().map(Vec::len), Some(4), "{}", hatches[0]);
    // Whether the script value prints as -1 or -1.0 does not matter, only the bulge does.
    let hole_bulges: Vec<Vec<f64>> =
        serde_json::from_value(hatches[0]["hole_bulges"].clone()).expect("hole_bulges");
    assert_eq!(hole_bulges, [[-1.0, -1.0]], "{}", hatches[0]);
    // The rest are edge loops whose bulged spans became arcs.
    for h in &hatches[1..] {
        assert!(h["points"].is_null() && h["hole_edges"].is_array(), "{h}");
        assert!(h.to_string().contains(r#""type":"arc""#), "{h}");
    }
}

#[test]
fn a_hatch_that_cannot_be_drawn_again_is_reported() {
    let ws = hermetic_tempdir();
    let round: Vec<(f64, f64)> = (0..5000)
        .map(|i| (f64::from(i) * std::f64::consts::TAU / 5000.0).sin_cos())
        .map(|(sin, cos)| (100.0 * cos, 100.0 * sin))
        .collect();
    // `d.hatch` takes at most 4096 vertices.
    let hatches = vec![vec![polygon(&round)], vec![square(200.0, 0.0, 50.0)]];
    write_hatches(&ws.path().join("large.dxf"), hatches);
    let got = eval(ws.path(), r#"return cad.open("large.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["lossy"], true);
    assert_eq!(got["loss_report"]["skipped_by_type"], json!({ "Hatch(unsupported)": 1 }));
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);
}

fn gradient(name: &str, degrees: f64, shift: f64, colors: &[(f64, Color)]) -> HatchGradientPattern {
    let mut gradient = HatchGradientPattern::new();
    gradient.enabled = true;
    gradient.name = name.to_owned();
    gradient.angle = degrees.to_radians();
    gradient.shift = shift;
    for &(at, color) in colors {
        gradient.add_color(at, color);
    }
    gradient
}

/// One square per gradient, from left to right.
fn write_gradients(path: &Path, gradients: Vec<HatchGradientPattern>) {
    let mut doc = CadDocument::new();
    for (x, gradient) in (0u32..).zip(gradients) {
        let mut hatch = Hatch::solid();
        hatch.add_path(square(f64::from(x) * 100.0, 0.0, 50.0));
        hatch.gradient_color = gradient;
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

/// Name, angle, shift and colors of every gradient in the drawing.
fn gradients(path: &Path) -> Vec<String> {
    let (doc, _) = _rust_core::load_cad_doc(path).expect("load");
    let describe = |e: &EntityType| {
        let EntityType::Hatch(h) = e else { return None };
        let g = &h.gradient_color;
        assert!(g.enabled && h.is_solid);
        let colors: Vec<_> = g.colors.iter().map(|c| (c.value, c.color)).collect();
        Some(format!("{} {:.3} {:.3} {colors:?}", g.name, g.angle.to_degrees(), g.shift))
    };
    doc.entities().filter_map(describe).collect()
}

#[test]
fn gradients_are_drawn_again_in_their_colors() {
    let ws = hermetic_tempdir();
    let source = ws.path().join("gradients.dxf");
    let (blue, sand) = (Color::from_rgb(12, 34, 200), Color::from_rgb(250, 240, 190));
    write_gradients(
        &source,
        vec![
            gradient("LINEAR", 30.0, 0.0, &[(0.0, blue), (1.0, sand)]),
            gradient("CYLINDER", 0.0, 1.0, &[(0.0, Color::Index(1)), (1.0, Color::Index(5))]),
            gradient("SPHERICAL", 90.0, 0.5, &[(0.0, Color::Index(3)), (1.0, sand)]),
        ],
    );
    let got = eval(ws.path(), r#"return cad.open("gradients.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    let code = got["code"].as_str().expect("code");
    let before = gradients(&source);
    assert_eq!(before.len(), 3);
    for name in ["again.dxf", "again.dwg"] {
        let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"{name}\").ok;"));
        assert_eq!(saved, true);
        assert_eq!(gradients(&ws.path().join(name)), before, "{name}");
    }
}

#[test]
fn a_gradient_that_cannot_be_drawn_again_is_reported() {
    let ws = hermetic_tempdir();
    let red = [(0.0, Color::Index(1)), (1.0, Color::from_rgb(255, 200, 200))];
    let by_layer = [(0.0, Color::Index(1)), (1.0, Color::ByLayer)];
    let drawn = vec![
        gradient("LINEAR", 0.0, 0.0, &red),
        gradient("WAVES", 0.0, 0.0, &red),
        gradient("LINEAR", 0.0, 0.0, &by_layer),
    ];
    write_gradients(&ws.path().join("gradients.dxf"), drawn);
    let got = eval(ws.path(), r#"return cad.open("gradients.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["skipped_by_type"], json!({ "Hatch(unsupported)": 2 }));
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);
    assert_eq!(gradients(&ws.path().join("again.dxf")).len(), 1);
}

#[test]
fn a_gradient_color_is_either_aci_or_rgb() {
    let ws = hermetic_tempdir();
    let script = r#"
const save = (color, i) => {
  const d = new cad.Drawing({ units: "mm" });
  const colors = [{ pos: 0, ...color }, { pos: 1, aci: 7 }];
  d.hatch([[0, 0], [9, 0], [9, 9]], { gradient: { name: "LINEAR", colors } });
  try { return d.save(`out${i}.dxf`).ok; } catch (e) { return String(e.message); }
};
return [{ rgb: [1, 2, 3] }, { aci: 1, rgb: [1, 2, 3] }, {}, { aci: null }, { aci: 0 }].map(save);
"#;
    let got = eval(ws.path(), script);
    let rows = got.as_array().expect("rows");
    assert_eq!(rows[0], true, "{got}");
    for row in &rows[1..] {
        assert!(row.as_str().is_some_and(|m| m.contains("either aci 1..255 or rgb")), "{got}");
    }
}
