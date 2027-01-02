#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A HATCH keeps its boundary, pattern lines and gradient direction in its OCS
//! (#1101). `cad.Drawing` draws in plan view, so the decompiled code writes a
//! mirrored (-Z) hatch mirrored into world X, as the scene draws it, and
//! refuses a tilted one as `Hatch(tilted_ocs)` instead of flattening it.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, CircularArcEdge, EllipticArcEdge,
            HatchGradientPattern, HatchPattern, HatchPatternLine, LineEdge, PolylineEdge, SplineEdge,
        },
        Hatch, Insert, Line,
    },
    tables::BlockRecord,
    types::{Vector2, Vector3},
    CadDocument, Color, DxfReader, DxfWriter, EntityType,
};
use serde_json::{json, Value};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// The plane AutoCAD's MIRROR gives a planar object: OCS x is world -x.
const MIRRORED: [f64; 3] = [0.0, 0.0, -1.0];

fn normal([x, y, z]: [f64; 3]) -> Vector3 {
    Vector3::new(x, y, z)
}

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "decompile_hatch_ocs.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{e}\n{script}"));
    out["result"].clone()
}

fn solid(loops: Vec<BoundaryPath>, normal: Vector3) -> Hatch {
    let mut hatch = Hatch::solid();
    hatch.normal = normal;
    for boundary in loops {
        hatch.add_path(boundary);
    }
    hatch
}

fn polygon(points: &[(f64, f64, f64)]) -> BoundaryPath {
    let vertices = points.iter().map(|&(x, y, bulge)| Vector3::new(x, y, bulge)).collect();
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge { vertices, is_closed: true }));
    path
}

fn edges(list: Vec<BoundaryEdge>) -> BoundaryPath {
    let mut path = BoundaryPath::external();
    for edge in list {
        path.add_edge(edge);
    }
    path
}

/// One hatch per kind of boundary edge, and one with a hole and an island
/// inside it, `k` times the unit size with its corner at `origin` (OCS).
fn shapes(k: f64, [ox, oy]: [f64; 2]) -> Vec<Vec<BoundaryPath>> {
    let p = |x: f64, y: f64| Vector2::new(ox + k * x, oy + k * y);
    let v = |x: f64, y: f64| Vector2::new(k * x, k * y);
    let line = |a: Vector2, b: Vector2| BoundaryEdge::Line(LineEdge { start: a, end: b });
    let arc = |center: Vector2, start_deg: f64, end_deg: f64, ccw: bool| {
        BoundaryEdge::CircularArc(CircularArcEdge {
            center,
            radius: 5.0 * k,
            start_angle: start_deg.to_radians(),
            end_angle: end_deg.to_radians(),
            counter_clockwise: ccw,
        })
    };
    let ellipse = |center: Vector2, axis: Vector2, ratio: f64, (start, end): (f64, f64), ccw: bool| {
        BoundaryEdge::EllipticArc(EllipticArcEdge {
            center,
            major_axis_endpoint: axis,
            minor_axis_ratio: ratio,
            start_angle: start,
            end_angle: end,
            counter_clockwise: ccw,
        })
    };
    let square = |x: f64, y: f64, size: f64| {
        let (a, b) = (p(x, y), p(x + size, y + size));
        polygon(&[(a.x, a.y, 0.0), (b.x, a.y, 0.0), (b.x, b.y, 0.0), (a.x, b.y, 0.0)])
    };
    let bulged = {
        let corners = [(0.0, 0.0, 0.5), (10.0, 0.0, 0.0), (10.0, 5.0, -0.3), (0.0, 5.0, 0.0)];
        let points: Vec<(f64, f64, f64)> = corners.iter().map(|&(x, y, b)| (p(x, y).x, p(x, y).y, b)).collect();
        polygon(&points)
    };
    // Right side a ccw arc, left side a ccw half ellipse.
    let stadium = edges(vec![
        line(p(0.0, 0.0), p(10.0, 0.0)),
        arc(p(10.0, 5.0), -90.0, 90.0, true),
        line(p(10.0, 10.0), p(0.0, 10.0)),
        ellipse(p(0.0, 5.0), v(0.0, 5.0), 0.4, (0.0, PI), true),
    ]);
    // A clockwise edge is stored negated: 270..90 runs from 90 through 0 to -90.
    let half_disk = edges(vec![line(p(0.0, 0.0), p(0.0, 10.0)), arc(p(0.0, 5.0), 270.0, 90.0, false)]);
    let tilted_ellipse = edges(vec![ellipse(p(5.0, 5.0), v(6.0, 3.0), 0.5, (0.0, TAU), false)]);
    let spline = edges(vec![BoundaryEdge::Spline(SplineEdge {
        degree: 3,
        rational: false,
        periodic: false,
        knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
        control_points: [(0.0, 0.0), (10.0, 8.0), (20.0, 0.0), (0.0, 0.0)]
            .iter()
            .map(|&(x, y)| Vector3::new(p(x, y).x, p(x, y).y, 1.0))
            .collect(),
        fit_points: Vec::new(),
        start_tangent: Vector2::new(0.0, 0.0),
        end_tangent: Vector2::new(0.0, 0.0),
    })]);
    vec![
        vec![square(0.0, 0.0, 10.0)],
        vec![bulged],
        vec![stadium],
        vec![half_disk],
        vec![tilted_ellipse],
        vec![spline],
        vec![square(0.0, 20.0, 100.0), square(10.0, 30.0, 60.0), square(20.0, 40.0, 30.0)],
    ]
}

fn write(path: &Path, hatches: Vec<Hatch>) {
    let mut doc = CadDocument::new();
    for hatch in hatches {
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

/// World bbox and the role and area of every loop of each hatch the scene
/// draws, blocks expanded, sorted by position.
fn scene_hatches(file: &Path) -> Vec<(Vec<f64>, Vec<(String, f64)>)> {
    let args = ["query", path_str(file), "--layout", "Model", "--no-rotate", "--type", "HATCH"];
    let out = hermetic_cmd().args(args).args(["--include-points", "--json"]).output().expect("query");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let found: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    let mut rows: Vec<(Vec<f64>, Vec<(String, f64)>)> = found["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .map(|row| {
            let bbox = serde_json::from_value(row["bbox"].clone()).expect("bbox");
            let loops = row["hatch"]["boundary_loops"].as_array().expect("loops");
            let loops = loops
                .iter()
                .map(|l| (l["role"].as_str().expect("role").to_owned(), l["area"].as_f64().expect("area")))
                .collect();
            (bbox, loops)
        })
        .collect();
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).expect("finite bbox"));
    rows
}

#[track_caller]
fn assert_close(a: f64, b: f64, size: f64, case: &str) {
    assert!((a - b).abs() <= 1e-9 * size.max(1.0) + 1e-9, "{case}: {a} vs {b}");
}

#[track_caller]
fn assert_same_scene(copy: &Path, source: &Path) {
    let (before, after) = (scene_hatches(source), scene_hatches(copy));
    assert_eq!(before.len(), after.len(), "{before:?}\n{after:?}");
    for ((bb, lb), (ba, la)) in before.iter().zip(&after) {
        let size = bb.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
        let case = format!("{bb:?} {lb:?} -> {ba:?} {la:?}");
        for (x, y) in bb.iter().zip(ba) {
            assert_close(*y, *x, size, &case);
        }
        assert_eq!(lb.len(), la.len(), "{case}");
        for ((role_b, area_b), (role_a, area_a)) in lb.iter().zip(la) {
            assert_eq!(role_a, role_b, "{case}");
            assert_close(*area_a, *area_b, size * size, &case);
        }
    }
}

/// Decompile `source.dxf`, replay its code into `copy.dxf`, and return the result.
fn round_trip(ws: &Path) -> Value {
    let got = eval(ws, r#"return cad.open("source.dxf").decompile();"#);
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws, &format!("{code}\nreturn d.save(\"copy.dxf\").ok;"));
    assert_eq!(saved, true, "{code}");
    got
}

#[test]
fn mirrored_boundaries_are_written_in_plan_view_at_every_scale() {
    // Tiny, unit and large drawings, the last far from the origin.
    for (k, origin) in [(1e-3, [0.05, 0.0]), (1.0, [30.0, 0.0]), (1e3, [1e6, -2e5])] {
        let ws = hermetic_tempdir();
        let source = ws.path().join("source.dxf");
        let mut hatches = Vec::new();
        for n in [[0.0, 0.0, 1.0], MIRRORED, [0.0, 0.0, -7.0]] {
            hatches.extend(shapes(k, origin).into_iter().map(|loops| solid(loops, normal(n))));
        }
        write(&source, hatches);
        let got = round_trip(ws.path());
        assert_eq!(got["loss_report"]["skipped_count"], 0, "k={k}: {}", got["loss_report"]);
        assert_same_scene(&ws.path().join("copy.dxf"), &source);
        // The scene draws a -Z hatch on the other side of the Y axis.
        let scene = scene_hatches(&source);
        assert_eq!(scene.iter().filter(|(bbox, _)| bbox[2] < 0.0).count(), 14, "k={k}");
    }
}

#[test]
fn the_reported_mirrored_rectangle_keeps_its_world_x() {
    let ws = hermetic_tempdir();
    let ring = polygon(&[(10.0, 0.0, 0.0), (20.0, 0.0, 0.0), (20.0, 5.0, 0.0), (10.0, 5.0, 0.0)]);
    write(&ws.path().join("source.dxf"), vec![solid(vec![ring], normal(MIRRORED))]);
    let got = round_trip(ws.path());
    let hatch = got["entities"].as_array().expect("entities").iter().find(|e| e["type"] == "hatch").expect("hatch");
    let xs: Vec<f64> = hatch["points"].as_array().expect("points").iter().map(|p| p[0].as_f64().unwrap()).collect();
    assert_eq!(xs, vec![-10.0, -20.0, -20.0, -10.0], "{hatch}");
    assert!(got["code"].as_str().unwrap().contains("[-20.0,5.0]"), "{}", got["code"]);
    assert_same_scene(&ws.path().join("copy.dxf"), &ws.path().join("source.dxf"));
}

fn block(doc: &mut CadDocument, name: &str) -> BlockRecord {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    block
}

#[test]
fn mirrored_hatches_inside_nested_and_mirrored_blocks_are_written_in_plan_view() {
    let ws = hermetic_tempdir();
    let mut doc = CadDocument::new();
    let cell = block(&mut doc, "CELL");
    let outer = block(&mut doc, "OUTER");
    let (cell_handle, outer_handle) = (cell.handle, outer.handle);
    doc.block_records.add(cell).unwrap();
    doc.block_records.add(outer).unwrap();
    let ring = |x: f64| polygon(&[(x, 0.0, 0.0), (x + 10.0, 0.0, 0.0), (x + 10.0, 5.0, -0.4), (x, 5.0, 0.0)]);
    for (x, n) in [(10.0, MIRRORED), (40.0, [0.0, 0.0, 1.0])] {
        let mut hatch = solid(vec![ring(x)], normal(n));
        hatch.common.owner_handle = cell_handle;
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    }
    let mut nested = Insert::new("CELL", Vector3::new(100.0, 0.0, 0.0)).with_rotation(FRAC_PI_2);
    nested.common.owner_handle = outer_handle;
    doc.add_entity(EntityType::Insert(Box::new(nested))).unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("OUTER", Vector3::new(0.0, 50.0, 0.0))))).unwrap();
    // A mirrored INSERT of a mirrored hatch puts it back on +X.
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("CELL", Vector3::new(0.0, 200.0, 0.0)).with_normal(normal(MIRRORED)))))
        .unwrap();
    let source = ws.path().join("source.dxf");
    DxfWriter::new(&doc).write_to_file(&source).unwrap();
    let got = round_trip(ws.path());
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    assert!(got["code"].as_str().unwrap().contains("[[-10.0,0.0],[-20.0,0.0],[-20.0,5.0],[-10.0,5.0]]"), "{}", got["code"]);
    assert_same_scene(&ws.path().join("copy.dxf"), &source);
}

#[test]
fn a_tilted_hatch_is_refused_rather_than_flattened() {
    let ws = hermetic_tempdir();
    let mut doc = CadDocument::new();
    let cell = block(&mut doc, "TILTED");
    let cell_handle = cell.handle;
    doc.block_records.add(cell).unwrap();
    let ring = || polygon(&[(0.0, 0.0, 0.0), (5.0, 0.0, 0.0), (5.0, 5.0, 0.0)]);
    // Off -Z by far more than the 1e-12 the renderer allows is tilted too.
    for n in [[0.0, 0.6, 0.8], [1.0, 0.0, 0.0], [1e-5, 0.0, -1.0]] {
        doc.add_entity(EntityType::Hatch(Box::new(solid(vec![ring()], normal(n))))).unwrap();
    }
    let mut inside = solid(vec![ring()], normal([0.0, -0.6, 0.8]));
    inside.common.owner_handle = cell_handle;
    doc.add_entity(EntityType::Hatch(Box::new(inside))).unwrap();
    // The block keeps something to draw, so its INSERT stays.
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
    line.common.owner_handle = cell_handle;
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("TILTED", Vector3::new(50.0, 0.0, 0.0))))).unwrap();
    // A plan-view hatch beside them is still written.
    doc.add_entity(EntityType::Hatch(Box::new(solid(vec![ring()], normal(MIRRORED))))).unwrap();
    DxfWriter::new(&doc).write_to_file(ws.path().join("source.dxf")).unwrap();
    let got = round_trip(ws.path());
    let loss = &got["loss_report"];
    assert_eq!(loss["lossy"], true, "{loss}");
    assert_eq!(loss["skipped_by_type"], json!({ "Hatch(tilted_ocs)": 4 }), "{loss}");
    let code = got["code"].as_str().unwrap();
    assert_eq!(code.matches(".hatch(").count(), 1, "{code}");
    assert!(code.contains("[-5.0,5.0]"), "{code}");
}

fn read_hatches(path: &Path) -> Vec<Hatch> {
    let doc = DxfReader::from_file(path).unwrap().read().unwrap();
    doc.entities()
        .filter_map(|e| match e {
            EntityType::Hatch(h) => Some(h.as_ref().clone()),
            _ => None,
        })
        .collect()
}

/// A pattern stored the way DWG and DXF store it, its lines already scaled and
/// turned, on a box that grows with the scale.
fn patterned(name: &str, lines: Vec<HatchPatternLine>, scale: f64, angle_deg: f64, n: [f64; 3]) -> Hatch {
    let (w, h) = (50.0 * scale, 40.0 * scale);
    let mut hatch = solid(vec![polygon(&[(0.0, 0.0, 0.0), (w, 0.0, 0.0), (w, h, 0.0), (0.0, h, 0.0)])], normal(n));
    let mut pattern = HatchPattern::new(name);
    for line in lines {
        pattern.add_line(line);
    }
    hatch.is_solid = false;
    hatch.pattern = pattern;
    hatch.set_pattern_scale(scale);
    hatch.set_pattern_angle(angle_deg.to_radians());
    hatch
}

fn builtin(name: &str, scale: f64, angle: f64) -> Vec<HatchPatternLine> {
    cad_kernel::hatch_patterns::builtin_pat_lines(name, scale, angle).expect("acad.pat name")
}

/// The `acad.pat` lines the renderer draws a predefined pattern stored without
/// lines with: at the hatch's own scale and angle, moved to its pattern origin.
fn placed_builtin(h: &Hatch) -> Vec<HatchPatternLine> {
    let origin = h.pattern_origin();
    let mut lines = builtin(&h.pattern.name, h.pattern_scale, h.pattern_angle);
    for line in &mut lines {
        line.base_point = line.base_point + origin;
    }
    lines
}

/// The definition lines the scene draws `h` with, in its OCS.
fn scene_lines(h: &Hatch) -> Vec<HatchPatternLine> {
    if h.pattern.lines.is_empty() {
        placed_builtin(h)
    } else {
        h.pattern.lines.clone()
    }
}

fn is_plan(n: Vector3) -> bool {
    n.x == 0.0 && n.y == 0.0 && n.z == 1.0
}

#[track_caller]
fn assert_turn(a: f64, b: f64, case: &str) {
    let turn = (a - b).rem_euclid(TAU);
    assert!(turn.min(TAU - turn) <= 1e-9, "{case}: {a} vs {b}");
}

/// `copy` holds the lines `source`, or with `mirrored` their mirror `M·L`
/// across the Y axis.
#[track_caller]
fn assert_lines(copy: &[HatchPatternLine], source: &[HatchPatternLine], mirrored: bool, case: &str) {
    assert_eq!(copy.len(), source.len(), "{case}");
    let sign = if mirrored { -1.0 } else { 1.0 };
    for (a, b) in copy.iter().zip(source) {
        assert_turn(a.angle, if mirrored { PI - b.angle } else { b.angle }, case);
        let size = b.base_point.x.hypot(b.base_point.y) + b.offset.x.hypot(b.offset.y);
        assert_close(a.base_point.x, sign * b.base_point.x, size, case);
        assert_close(a.base_point.y, b.base_point.y, size, case);
        assert_close(a.offset.x, sign * b.offset.x, size, case);
        assert_close(a.offset.y, b.offset.y, size, case);
        assert_eq!(a.dash_lengths.len(), b.dash_lengths.len(), "{case}");
        for (x, y) in a.dash_lengths.iter().zip(&b.dash_lengths) {
            assert_close(*x, *y, y.abs(), case);
        }
    }
}

#[test]
fn mirrored_pattern_lines_and_gradients_are_written_in_plan_view() {
    let ws = hermetic_tempdir();
    let mine = vec![
        HatchPatternLine { angle: 0.0, base_point: Vector2::new(0.0, 0.0), offset: Vector2::new(0.0, 5.0), dash_lengths: vec![3.0, -1.0] },
        HatchPatternLine { angle: 0.25 * PI, base_point: Vector2::new(2.0, 1.0), offset: Vector2::new(1.0, 7.0), dash_lengths: vec![] },
    ];
    let mut gradient = HatchGradientPattern::new();
    gradient.enabled = true;
    gradient.name = "LINEAR".to_owned();
    gradient.angle = 30f64.to_radians();
    gradient.add_color(0.0, Color::from_rgb(12, 34, 200));
    gradient.add_color(1.0, Color::from_rgb(250, 240, 190));
    let mut shaded = solid(vec![polygon(&[(0.0, 0.0, 0.0), (9.0, 0.0, 0.0), (9.0, 9.0, 0.0)])], normal(MIRRORED));
    shaded.gradient_color = gradient;
    let hatches = vec![
        // BRICK mirrored is not BRICK turned, so its name alone cannot draw it.
        patterned("BRICK", builtin("BRICK", 1.0, 0.0), 2.0, 30.0, MIRRORED),
        patterned("MINE", mine, 0.25, 200.0, MIRRORED),
        // Stored without lines: drawn from acad.pat, so written with them.
        patterned("ANSI32", Vec::new(), 1.5, 10.0, MIRRORED),
        // In tiny and huge drawings too.
        patterned("AR-CONC", builtin("AR-CONC", 1.0, 0.0), 1e-3, -40.0, MIRRORED),
        patterned("AR-B816", builtin("AR-B816", 1.0, 0.0), 1e3, 75.0, MIRRORED),
        shaded,
    ];
    let source_path = ws.path().join("source.dxf");
    write(&source_path, hatches);
    let source = read_hatches(&source_path);
    let got = round_trip(ws.path());
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    let code: Vec<&str> = got["code"].as_str().unwrap().lines().filter(|l| l.starts_with("d.hatch(")).collect();
    assert_eq!(code.len(), 6, "{code:?}");
    assert!(code[..5].iter().all(|l| l.contains("pattern_lines")), "{code:?}");
    let copy = read_hatches(&ws.path().join("copy.dxf"));
    assert_eq!(copy.len(), 6);
    for (i, (a, b)) in copy.iter().zip(&source).enumerate().take(5) {
        let case = format!("hatch {i} {}", b.pattern.name);
        assert_eq!(a.pattern.name, b.pattern.name, "{case}");
        assert!(!a.is_solid && is_plan(a.normal), "{case}");
        assert_close(a.pattern_scale, b.pattern_scale, b.pattern_scale, &case);
        assert_turn(a.pattern_angle, -b.pattern_angle, &case);
        assert_lines(&a.pattern.lines, &scene_lines(b), true, &case);
    }
    assert_turn(copy[5].gradient_color.angle, PI - source[5].gradient_color.angle, "gradient");
}

fn linear_gradient(degrees: f64, n: [f64; 3]) -> Hatch {
    let mut gradient = HatchGradientPattern::new();
    gradient.enabled = true;
    gradient.name = "LINEAR".to_owned();
    gradient.angle = degrees.to_radians();
    gradient.add_color(0.0, Color::from_rgb(12, 34, 200));
    gradient.add_color(1.0, Color::from_rgb(250, 240, 190));
    let mut shaded = solid(vec![polygon(&[(0.0, 0.0, 0.0), (9.0, 0.0, 0.0), (9.0, 9.0, 0.0)])], normal(n));
    shaded.gradient_color = gradient;
    shaded
}

/// A +Z hatch is not mirrored, but its name alone does not draw what the scene
/// draws either: `d.hatch` would rebuild the built-in `acad.pat` lines at the
/// new drawing's `$MEASUREMENT` and without the origin. So a predefined name is written
/// with the decoded lines too, unmirrored, at its own angle and scale.
#[test]
fn plan_view_patterns_are_written_by_the_lines_the_scene_draws() {
    let ws = hermetic_tempdir();
    let plan = [0.0, 0.0, 1.0];
    // A PAT file of the drawing's own can define BRICK with lines that are
    // not acad.pat's: three families here, against acad.pat's two.
    let own_brick = vec![
        HatchPatternLine { angle: 0.0, base_point: Vector2::new(0.0, 0.0), offset: Vector2::new(0.0, 6.35), dash_lengths: vec![] },
        HatchPatternLine { angle: FRAC_PI_2, base_point: Vector2::new(0.0, 0.0), offset: Vector2::new(-6.35, 6.35), dash_lengths: vec![6.35, -6.35] },
        HatchPatternLine { angle: FRAC_PI_2, base_point: Vector2::new(6.35, 0.0), offset: Vector2::new(-6.35, 6.35), dash_lengths: vec![-6.35, 6.35] },
    ];
    let mine = vec![HatchPatternLine { angle: 0.25 * PI, base_point: Vector2::new(2.0, 1.0), offset: Vector2::new(1.0, 7.0), dash_lengths: vec![3.0, -1.0] }];
    // Stored without lines and away from the default origin.
    let mut moved = patterned("ANSI32", Vec::new(), 1.5, 10.0, plan);
    assert!(moved.set_pattern_origin(Vector2::new(12.0, -7.0)));
    let hatches = vec![
        patterned("BRICK", own_brick, 2.0, 30.0, plan),
        moved,
        patterned("AR-CONC", builtin("AR-CONC", 1.0, 0.0), 1e-3, -40.0, plan),
        patterned("AR-B816", builtin("AR-B816", 1.0, 0.0), 1e3, 75.0, plan),
        patterned("MINE", mine, 0.25, 200.0, plan),
        linear_gradient(30.0, plan),
    ];
    let source_path = ws.path().join("source.dxf");
    write(&source_path, hatches);
    let source = read_hatches(&source_path);
    let got = round_trip(ws.path());
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    let code: Vec<&str> = got["code"].as_str().unwrap().lines().filter(|l| l.starts_with("d.hatch(")).collect();
    assert_eq!(code.len(), 6, "{code:?}");
    assert!(code[..5].iter().all(|l| l.contains("pattern_lines")), "{code:?}");
    assert!(!code[5].contains("pattern_lines"), "{}", code[5]);
    let copy = read_hatches(&ws.path().join("copy.dxf"));
    assert_eq!(copy.len(), 6);
    for (i, (a, b)) in copy.iter().zip(&source).enumerate().take(5) {
        let case = format!("hatch {i} {}", b.pattern.name);
        assert_eq!(a.pattern.name, b.pattern.name, "{case}");
        assert!(!a.is_solid && is_plan(a.normal), "{case}");
        assert_close(a.pattern_scale, b.pattern_scale, b.pattern_scale, &case);
        assert_turn(a.pattern_angle, b.pattern_angle, &case);
        assert_lines(&a.pattern.lines, &scene_lines(b), false, &case);
    }
    // The decoded BRICK, not acad.pat's.
    assert_eq!(copy[0].pattern.lines.len(), 3);
    assert_turn(copy[5].gradient_color.angle, source[5].gradient_color.angle, "gradient");
}

/// Decoded lines `d.hatch` cannot take (it takes at most 1024) are replaced by
/// the `acad.pat` lines of a predefined name on either plane, as the name stood
/// in for them before; a custom pattern has nothing to stand in and is counted.
#[test]
fn lines_replay_cannot_take_fall_back_to_acad_pat_or_are_counted() {
    let ws = hermetic_tempdir();
    let too_many: Vec<HatchPatternLine> = (0..1100)
        .map(|i| HatchPatternLine {
            angle: 0.0,
            base_point: Vector2::new(0.0, 0.01 * f64::from(i)),
            offset: Vector2::new(0.0, 20.0),
            dash_lengths: vec![],
        })
        .collect();
    let mut hatches = Vec::new();
    for n in [[0.0, 0.0, 1.0], MIRRORED] {
        hatches.push(patterned("ANSI31", too_many.clone(), 2.0, 30.0, n));
        hatches.push(patterned("MINE", too_many.clone(), 2.0, 30.0, n));
    }
    let source_path = ws.path().join("source.dxf");
    write(&source_path, hatches);
    let source = read_hatches(&source_path);
    assert!(source.iter().all(|h| h.pattern.lines.len() == too_many.len()));
    let got = round_trip(ws.path());
    assert_eq!(got["loss_report"]["skipped_by_type"], json!({ "Hatch(unsupported)": 2 }), "{}", got["loss_report"]);
    let code: Vec<&str> = got["code"].as_str().unwrap().lines().filter(|l| l.starts_with("d.hatch(")).collect();
    assert_eq!(code.len(), 2, "{code:?}");
    assert!(code.iter().all(|l| l.contains("\"pattern\":\"ANSI31\"") && l.contains("pattern_lines")), "{code:?}");
    let copy = read_hatches(&ws.path().join("copy.dxf"));
    assert_eq!(copy.len(), 2);
    for ((a, b), mirrored) in copy.iter().zip([&source[0], &source[2]]).zip([false, true]) {
        let case = format!("ANSI31 mirrored={mirrored}");
        assert!(!a.is_solid && is_plan(a.normal), "{case}");
        let angle = if mirrored { -b.pattern_angle } else { b.pattern_angle };
        assert_turn(a.pattern_angle, angle, &case);
        assert_lines(&a.pattern.lines, &placed_builtin(b), mirrored, &case);
    }
}
