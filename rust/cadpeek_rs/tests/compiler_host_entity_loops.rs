#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `doc.entities()` rows of a HATCH: the loops inside `vertices` and the length of the boundary.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, CircularArcEdge, EllipticArcEdge,
            HatchStyleType, LineEdge, PolylineEdge, SplineEdge,
        },
        Hatch, Line, LwPolyline, Solid, Spline,
    },
    types::{Vector2, Vector3},
    CadDocument, DwgWriter, DxfWriter, EntityType,
};
use serde_json::{json, Value};
use std::{
    f64::consts::{PI, TAU},
    path::Path,
};

pub mod support;
use support::hermetic_tempdir;

const BOTH: &[&str] = &["dwg", "dxf"];

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "entity_loops.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{e}\n{script}"));
    out["result"].clone()
}

fn write(ws: &Path, name: &str, entities: &[EntityType]) {
    let mut doc = CadDocument::new();
    for entity in entities {
        doc.add_entity(entity.clone()).expect("add entity");
    }
    let path = ws.join(name);
    if name.ends_with(".dwg") {
        DwgWriter::write_to_file(&path, &doc).expect("write dwg");
    } else {
        DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
    }
}

fn polygon(points: &[(f64, f64)], closed: bool) -> BoundaryPath {
    let points = points.iter().map(|&(x, y)| Vector2::new(x, y)).collect();
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(points, closed)));
    path
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> BoundaryPath {
    polygon(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)], true)
}

fn square(x: f64, y: f64, size: f64) -> BoundaryPath {
    rect(x, y, size, size)
}

fn edge_path(edges: Vec<BoundaryEdge>) -> BoundaryPath {
    let mut path = BoundaryPath::new();
    path.edges = edges;
    path
}

fn line(from: (f64, f64), to: (f64, f64)) -> BoundaryEdge {
    BoundaryEdge::Line(LineEdge {
        start: Vector2::new(from.0, from.1),
        end: Vector2::new(to.0, to.1),
    })
}

fn arc(center: (f64, f64), radius: f64, start_angle: f64, end_angle: f64) -> BoundaryEdge {
    BoundaryEdge::CircularArc(CircularArcEdge {
        center: Vector2::new(center.0, center.1),
        radius,
        start_angle,
        end_angle,
        counter_clockwise: true,
    })
}

/// A circle of radius 5 drawn as a closed polyline with two half-circle bulges.
fn bulge_circle(cx: f64, cy: f64) -> BoundaryPath {
    let mut edge = PolylineEdge::new(Vec::new(), true);
    edge.add_vertex(Vector2::new(cx - 5.0, cy), 1.0);
    edge.add_vertex(Vector2::new(cx + 5.0, cy), 1.0);
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(edge));
    path
}

fn hatch(paths: Vec<BoundaryPath>) -> Hatch {
    Hatch { paths, ..Hatch::solid() }
}

fn hatches(loops: Vec<Vec<BoundaryPath>>) -> Vec<EntityType> {
    loops.into_iter().map(|paths| EntityType::Hatch(Box::new(hatch(paths)))).collect()
}

fn one_hole() -> Vec<BoundaryPath> {
    vec![square(0.0, 0.0, 10.0), square(3.0, 3.0, 4.0)]
}

fn nested() -> Vec<BoundaryPath> {
    vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 6.0), square(4.0, 4.0, 2.0)]
}

/// The HATCH rows in the order the entities were added.
const ROWS: &str = r#"
    const byHandle = (key) => (a, b) => parseInt(a[key], 16) - parseInt(b[key], 16);
    const rows = (doc, opts) =>
        doc.entities({ type: "HATCH", ...opts }).sort(byHandle("handle"));
"#;

fn hatch_rows(ws: &Path, name: &str) -> Vec<Value> {
    let rows = eval(ws, &format!("{ROWS}\nreturn rows(cad.open({name:?}));"));
    rows.as_array().expect("rows").clone()
}

fn points(value: &Value) -> Vec<[f64; 2]> {
    serde_json::from_value(value.clone()).expect("points")
}

fn number(row: &Value, key: &str) -> f64 {
    row[key].as_f64().unwrap_or_else(|| panic!("no number {key} in {row}"))
}

fn assert_close(what: &str, got: f64, want: f64, tolerance: f64) {
    assert!((got - want).abs() <= tolerance, "{what}: got {got}, want {want}");
}

/// Each loop cut out of `vertices`; together they use every vertex once.
fn cut(row: &Value) -> Vec<Vec<[f64; 2]>> {
    let vertices = points(&row["vertices"]);
    let mut next = 0;
    let loops = row["loops"].as_array().unwrap_or_else(|| panic!("no loops: {row}"));
    let rings = loops.iter().map(|l| {
        let (start, count) = (l["start"].as_u64().unwrap(), l["count"].as_u64().unwrap());
        assert_eq!(start, next, "{row}");
        next = start + count;
        vertices[start as usize..next as usize].to_vec()
    });
    let rings = rings.collect();
    assert_eq!(next as usize, vertices.len(), "{row}");
    rings
}

#[test]
fn hatch_rows_say_where_each_loop_starts() {
    let ws = hermetic_tempdir();
    let hole = |x| rect(x, 4.0, 2.0, 2.0);
    let drawing = hatches(vec![
        vec![square(0.0, 0.0, 10.0)],
        one_hole(),
        vec![rect(0.0, 0.0, 20.0, 10.0), hole(2.0), hole(8.0), hole(14.0)],
        vec![square(0.0, 0.0, 10.0), square(20.0, 0.0, 5.0)],
        nested(),
    ]);
    let expected = [
        (100.0, json!([{ "index": 0, "role": "outer", "start": 0, "count": 5 }])),
        (84.0, json!([
            { "index": 0, "role": "outer", "start": 0, "count": 5 },
            { "index": 1, "role": "hole", "parent_index": 0, "start": 5, "count": 5 },
        ])),
        (188.0, json!([
            { "index": 0, "role": "outer", "start": 0, "count": 5 },
            { "index": 1, "role": "hole", "parent_index": 0, "start": 5, "count": 5 },
            { "index": 2, "role": "hole", "parent_index": 0, "start": 10, "count": 5 },
            { "index": 3, "role": "hole", "parent_index": 0, "start": 15, "count": 5 },
        ])),
        (125.0, json!([
            { "index": 0, "role": "outer", "start": 0, "count": 5 },
            { "index": 1, "role": "disjoint", "start": 5, "count": 5 },
        ])),
        (68.0, json!([
            { "index": 0, "role": "outer", "start": 0, "count": 5 },
            { "index": 1, "role": "hole", "parent_index": 0, "start": 5, "count": 5 },
            { "index": 2, "role": "island", "parent_index": 1, "start": 10, "count": 5 },
        ])),
    ];
    for ext in BOTH {
        let name = format!("loops.{ext}");
        write(ws.path(), &name, &drawing);
        let rows = hatch_rows(ws.path(), &name);
        assert_eq!(rows.len(), expected.len());
        for (row, (area, loops)) in rows.iter().zip(&expected) {
            assert_eq!(&row["loops"], loops, "{name}");
            assert_close("area", number(row, "area"), *area, 1e-9 * area);
            for ring in cut(row) {
                assert_eq!(ring.first(), ring.last(), "{name}: {row}");
            }
        }
        // The joined list stays as it was, and no loop runs from the outline to the hole.
        assert_eq!(
            points(&rows[1]["vertices"]),
            [
                [0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0],
                [3.0, 3.0], [7.0, 3.0], [7.0, 7.0], [3.0, 7.0], [3.0, 3.0],
            ]
        );
        let jump = [[0.0, 0.0], [3.0, 3.0]];
        assert!(cut(&rows[1]).iter().all(|ring| ring.windows(2).all(|line| line != jump)));
    }
}

#[test]
fn a_curved_loop_covers_all_its_sampled_points() {
    let ws = hermetic_tempdir();
    let drawing = hatches(vec![
        vec![edge_path(vec![arc((0.0, 0.0), 5.0, 0.0, TAU)])],
        vec![bulge_circle(20.0, 0.0)],
    ]);
    for ext in BOTH {
        let name = format!("curved.{ext}");
        write(ws.path(), &name, &drawing);
        let rows = hatch_rows(ws.path(), &name);
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(cut(row).len(), 1, "{row}");
            assert!(points(&row["vertices"]).len() > 8, "{row}");
        }
    }
}

#[test]
fn a_path_without_extent_keeps_its_number_out_of_the_loops() {
    let ws = hermetic_tempdir();
    let dot = polygon(&[(1.0, 1.0); 4], true);
    let paths = vec![square(0.0, 0.0, 10.0), dot, square(3.0, 3.0, 4.0)];
    write(ws.path(), "dot.dxf", &hatches(vec![paths]));
    assert_eq!(
        hatch_rows(ws.path(), "dot.dxf")[0]["loops"],
        json!([
            { "index": 0, "role": "outer", "start": 0, "count": 5 },
            { "index": 2, "role": "hole", "parent_index": 0, "start": 5, "count": 5 },
        ])
    );
}

#[test]
fn loops_agree_with_the_boundary_loops_of_query() {
    let ws = hermetic_tempdir();
    let drawing = hatches(vec![
        one_hole(),
        // The outline is stored after the hole and the separate area.
        vec![square(20.0, 0.0, 5.0), square(3.0, 3.0, 4.0), square(0.0, 0.0, 10.0)],
        nested(),
        vec![edge_path(vec![arc((0.0, 0.0), 5.0, 0.0, TAU)]), square(-1.0, -1.0, 2.0)],
    ]);
    for ext in BOTH {
        let name = format!("query.{ext}");
        write(ws.path(), &name, &drawing);
        let script = format!(
            r#"{ROWS}
            const doc = cad.open({name:?});
            const found = doc.query({{ include_points: true }}).entities
                .filter(e => e.etype === "HATCH").sort(byHandle("handle_hex"));
            const pick = (l, count) => [l.index, l.role, l.parent_index ?? null, count];
            return {{
                entities: rows(doc).map(r => r.loops.map(l => pick(l, l.count))),
                query: found.map(r => r.hatch.boundary_loops.map(l => pick(l, l.points.length))),
            }};"#
        );
        let got = eval(ws.path(), &script);
        assert_eq!(got["entities"], got["query"], "{name}");
        assert_eq!(got["entities"].as_array().map(Vec::len), Some(4));
        assert_eq!(got["entities"][1][2], json!([2, "outer", null, 5]), "{name}");
    }
}

/// Sheets over one hatch: shown whole, cut through outline and hole, cut around the hole, and
/// shown whole by two viewports of different scale.
const SHEETS: &str = r#"
    const d = new cad.Drawing({ units: "mm" });
    d.hatch({ points: [[0,0],[10,0],[10,10],[0,10]], holes: [[[3,3],[7,3],[7,7],[3,7]]] });
    const sheet = (name, size, view_center) =>
        d.layout(name, [100, 100], [{ center: [30, 30], size, view_center, scale: 2 }]);
    sheet("P1", [40, 40], [5, 5]);
    sheet("P2", [3, 3], [8, 5]);
    sheet("P3", [4, 4], [5, 5]);
    d.layout("P4", [100, 100], [
        { center: [20, 20], size: [30, 30], view_center: [5, 5], scale: 2 },
        { center: [70, 70], size: [55, 55], view_center: [5, 5], scale: 5 },
    ]);
    d.save("sheets.dwg");
    const rows = layout => cad.open("sheets.dwg", { layout }).entities({ type: "HATCH" });
    const all = ["Model", "P1", "P2", "P3"].map(name => [name, rows(name)[0]]);
    return Object.fromEntries([...all, ["P4", rows("P4")]]);
"#;

#[test]
fn a_viewport_lists_the_loops_it_shows() {
    let ws = hermetic_tempdir();
    let rows = eval(ws.path(), SHEETS);
    let whole = json!([
        { "index": 0, "role": "outer", "start": 0, "count": 5 },
        { "index": 1, "role": "hole", "parent_index": 0, "start": 5, "count": 5 },
    ]);
    assert_eq!(rows["Model"]["loops"], whole);
    assert_eq!(rows["P1"]["loops"], whole);
    assert_eq!(
        rows["P2"]["loops"],
        json!([{ "index": 0, "role": "outer", "start": 0, "count": 8 }])
    );
    let cut_out = &rows["P3"];
    assert_eq!(cut(cut_out).len(), 2);
    assert_eq!(cut_out["loops"][0]["role"], "outer");
    assert_eq!(cut_out["loops"][1]["role"], "hole");
    assert_eq!(cut_out["loops"][1]["parent_index"], 0);
    assert_close("area", number(cut_out, "area"), 48.0, 1e-6);
}

#[test]
fn loops_are_left_out_together_with_the_vertices() {
    let ws = hermetic_tempdir();
    let script = r#"
        return [511, 512].map(n => {
            const d = new cad.Drawing({ units: "mm" });
            d.hatch(cad.polarPoints(n, 10).map(p => [p.x, p.y]));
            d.save(`poly${n}.dwg`);
            const [row] = cad.open(`poly${n}.dwg`).entities();
            return [row.vertices?.length ?? null, row.loops?.length ?? null];
        });
    "#;
    assert_eq!(eval(ws.path(), script), json!([[512, 1], [null, null]]));
}

#[test]
fn only_a_hatch_has_loops() {
    let ws = hermetic_tempdir();
    let corners = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)];
    let mut outline =
        LwPolyline::from_points(corners.iter().map(|&(x, y)| Vector2::new(x, y)).collect());
    outline.is_closed = true;
    let drawing = [
        EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 3.0, 4.0, 0.0)),
        EntityType::LwPolyline(outline),
    ];
    let public = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1018.dwg");
    std::fs::copy(public, ws.path().join("region.dwg")).expect("copy fixture");
    for ext in BOTH {
        let name = format!("plain.{ext}");
        write(ws.path(), &name, &drawing);
        let script = format!(
            r#"return cad.open({name:?}).entities()
                .concat(cad.open("region.dwg").entities({{ type: "REGION" }}))
                .map(r => [r.type, r.vertices?.length > 1, "loops" in r]);"#
        );
        let mut got = eval(ws.path(), &script);
        got.as_array_mut().expect("rows").sort_by_key(ToString::to_string);
        let expected = json!([
            ["LINE", true, false],
            ["LWPOLYLINE", true, false],
            ["REGION", true, false],
        ]);
        assert_eq!(got, expected, "{name}");
    }
}

/// `[outer, holes, total]` within `tolerance`, and whether the sum is exact.
fn assert_perimeter(what: &str, row: &Value, want: [f64; 3], tolerance: f64, exact: bool) {
    let found = &row["perimeter"];
    for (key, want) in ["outer", "holes", "total"].into_iter().zip(want) {
        assert_close(&format!("{what} {key}"), number(found, key), want, tolerance);
    }
    assert_eq!(found["exact"], exact, "{what}: {found}");
    assert!(row.get("perimeter_unavailable_reason").is_none(), "{what}: {row}");
}

fn assert_same_length(what: &str, row: &Value, want: [f64; 3], exact: bool) {
    assert_perimeter(what, row, want, 1e-9 * want[2], exact);
    assert_eq!(number(row, "length"), 0.0, "{what}: `length` keeps its value");
}

#[test]
fn perimeter_adds_the_outlines_and_the_holes() {
    let ws = hermetic_tempdir();
    let hole = |x| rect(x, 4.0, 2.0, 2.0);
    let mut drawing = hatches(vec![
        vec![square(0.0, 0.0, 10.0)],
        one_hole(),
        vec![rect(0.0, 0.0, 20.0, 10.0), hole(2.0), hole(8.0), hole(14.0)],
        vec![square(0.0, 0.0, 10.0), square(20.0, 0.0, 5.0)],
    ]);
    // Only the loops that bound the filled area count.
    for style in [HatchStyleType::Normal, HatchStyleType::Outer, HatchStyleType::Ignore] {
        drawing.push(EntityType::Hatch(Box::new(Hatch { style, ..hatch(nested()) })));
    }
    let expected = [
        (100.0, [40.0, 0.0, 40.0]),
        (84.0, [40.0, 16.0, 56.0]),
        (188.0, [60.0, 24.0, 84.0]),
        (125.0, [60.0, 0.0, 60.0]),
        (68.0, [48.0, 24.0, 72.0]),
        (64.0, [40.0, 24.0, 64.0]),
        (100.0, [40.0, 0.0, 40.0]),
    ];
    for ext in BOTH {
        let name = format!("perimeter.{ext}");
        write(ws.path(), &name, &drawing);
        let rows = hatch_rows(ws.path(), &name);
        assert_eq!(rows.len(), expected.len());
        for (i, (row, (area, want))) in rows.iter().zip(expected).enumerate() {
            assert_same_length(&format!("{name} {i}"), row, want, true);
            assert_close("area", number(row, "area"), area, 1e-9 * area);
        }
    }
}

#[test]
fn perimeter_is_not_exact_when_loops_overlap() {
    let ws = hermetic_tempdir();
    let styled = |style, paths| EntityType::Hatch(Box::new(Hatch { style, ..hatch(paths) }));
    let shifted = || vec![square(0.0, 0.0, 10.0), square(5.0, 0.0, 10.0)];
    let equal = || vec![square(0.0, 0.0, 10.0), square(0.0, 0.0, 10.0)];
    let far = 1e6;
    let drawing = [
        styled(HatchStyleType::Outer, shifted()),
        styled(HatchStyleType::Normal, equal()),
        styled(HatchStyleType::Ignore, equal()),
        // The length of each loop is right, and the fill has no other area than their difference.
        styled(HatchStyleType::Normal, vec![square(0.0, 0.0, 10.0), square(0.0, 3.0, 4.0)]),
        styled(HatchStyleType::Normal, vec![square(far, far, 10.0), square(far + 3.0, far + 3.0, 4.0)]),
    ];
    let expected = [
        (150.0, [80.0, 0.0, 80.0], false),
        (0.0, [80.0, 0.0, 80.0], false),
        (100.0, [80.0, 0.0, 80.0], false),
        (84.0, [40.0, 16.0, 56.0], true),
        (84.0, [40.0, 16.0, 56.0], true),
    ];
    for ext in BOTH {
        let name = format!("overlap.{ext}");
        write(ws.path(), &name, &drawing);
        let rows = hatch_rows(ws.path(), &name);
        assert_eq!(rows.len(), expected.len());
        for (i, (row, (area, want, exact))) in rows.iter().zip(expected).enumerate() {
            assert_same_length(&format!("{name} {i}"), row, want, exact);
            assert_close("area", number(row, "area"), area, 1e-7);
        }
    }
}

#[test]
fn perimeter_measures_the_stored_curves() {
    let ws = hermetic_tempdir();
    let ellipse = BoundaryEdge::EllipticArc(EllipticArcEdge {
        center: Vector2::new(40.0, 0.0),
        major_axis_endpoint: Vector2::new(3.0, 4.0),
        minor_axis_ratio: 0.4,
        start_angle: 0.0,
        end_angle: TAU,
        counter_clockwise: true,
    });
    let half = || arc((60.0, 0.0), 5.0, 0.0, PI);
    let controls = [(80.0, 0.0), (83.0, 8.0), (87.0, 8.0), (90.0, 0.0)];
    let controls = controls.map(|(x, y)| Vector3::new(x, y, 0.0)).to_vec();
    let knots = vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    let spline = BoundaryEdge::Spline(SplineEdge {
        degree: 3,
        rational: false,
        periodic: false,
        knots: knots.clone(),
        control_points: controls.clone(),
        fit_points: Vec::new(),
        start_tangent: Vector2::ZERO,
        end_tangent: Vector2::ZERO,
    });
    let mut drawing = hatches(vec![
        vec![edge_path(vec![arc((0.0, 0.0), 5.0, 0.0, TAU)])],
        vec![bulge_circle(20.0, 0.0)],
        vec![edge_path(vec![ellipse])],
        vec![edge_path(vec![half(), line((55.0, 0.0), (65.0, 0.0))])],
        // The fill closes the half circle with a straight line that is not stored.
        vec![edge_path(vec![half()])],
        vec![edge_path(vec![spline, line((90.0, 0.0), (80.0, 0.0))])],
    ]);
    let mut curve = Spline::new();
    curve.degree = 3;
    curve.control_points = controls;
    curve.knots = knots;
    drawing.push(EntityType::Spline(curve));

    let outline = |length: f64| [length, 0.0, length];
    for ext in BOTH {
        let name = format!("curves.{ext}");
        write(ws.path(), &name, &drawing);
        let rows = hatch_rows(ws.path(), &name);
        assert_eq!(rows.len(), 6);
        assert_same_length("arc", &rows[0], outline(10.0 * PI), true);
        assert_same_length("bulges", &rows[1], outline(10.0 * PI), true);
        // Semi-axes 5 and 2, by Ramanujan's second formula.
        assert_perimeter("ellipse", &rows[2], outline(23.0131), 1e-4, true);
        assert_same_length("half circle", &rows[3], outline(5.0 * PI + 10.0), true);
        assert_same_length("open half circle", &rows[4], outline(5.0 * PI + 10.0), false);
        let script = format!("return cad.open({name:?}).entities({{ type: \"SPLINE\" }})[0].length;");
        let curve = eval(ws.path(), &script).as_f64().expect("spline length");
        let want = curve + 10.0;
        assert_perimeter("spline", &rows[5], outline(want), 0.01 * want, false);
    }
}

#[test]
fn perimeter_follows_the_scale_of_a_block() {
    let ws = hermetic_tempdir();
    let script = format!(
        r#"{ROWS}
        const b = Math.tan(Math.PI / 8);
        return ["blocks.dwg", "blocks.dxf"].map(name => {{
            const d = new cad.Drawing({{ units: "mm" }});
            d.block("H", h => h.hatch({{ points: [[0,0],[10,0],[10,10],[0,10]],
                holes: [[[3,3],[7,3],[7,7],[3,7]]] }}));
            d.block("C", c =>
                c.hatch({{ points: [[5,0],[0,5],[-5,0],[0,-5]], bulges: [b, b, b, b] }}));
            d.insert("H", 0, 0, {{ scale: 2 }});
            d.insert("H", 100, 0, {{ scale_x: -1, scale_y: 1 }});
            d.insert("H", 200, 0, {{ scale_x: 2, scale_y: 1 }});
            d.insert("C", 300, 0, {{ scale_x: 2, scale_y: 1 }});
            d.save(name);
            return rows(cad.open(name)).sort((a, b) => a.bbox[0] - b.bbox[0]);
        }});"#
    );
    for rows in eval(ws.path(), &script).as_array().expect("files") {
        assert_eq!(rows.as_array().map(Vec::len), Some(4));
        assert_same_length("scale 2", &rows[0], [80.0, 32.0, 112.0], true);
        assert_same_length("mirrored", &rows[1], [40.0, 16.0, 56.0], true);
        assert_same_length("stretched", &rows[2], [60.0, 24.0, 84.0], true);
        assert_perimeter("stretched circle", &rows[3], [48.4422, 0.0, 48.4422], 1e-4, true);
    }
}

#[test]
fn perimeter_says_when_the_stored_loop_has_gaps() {
    let ws = hermetic_tempdir();
    let corners = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
    let [a, b, c, d] = corners;
    let mut drawing = hatches(vec![
        vec![edge_path(vec![line(a, b), line(b, c), line(c, d)])],
        vec![edge_path(vec![line(a, b), line(c, b), line(c, d), line(d, a)])],
        vec![polygon(&corners, false)],
    ]);
    let (sin, cos) = (PI / 3.0).sin_cos();
    let tilted = hatch(vec![square(0.0, 0.0, 10.0)]).with_normal(Vector3::new(sin, 0.0, cos));
    let polygon = Hatch { is_mpolygon: true, ..hatch(vec![square(0.0, 0.0, 10.0)]) };
    drawing.push(EntityType::Hatch(Box::new(tilted)));
    drawing.push(EntityType::Hatch(Box::new(polygon)));
    write(ws.path(), "gaps.dxf", &drawing);
    let rows = hatch_rows(ws.path(), "gaps.dxf");
    assert_eq!(rows.len(), 5);
    assert_same_length("missing side", &rows[0], [40.0, 0.0, 40.0], false);
    // The fill walks the reversed side three times.
    assert_same_length("reversed side", &rows[1], [60.0, 0.0, 60.0], false);
    assert_close("area", number(&rows[1], "area"), 100.0, 1e-7);
    assert_same_length("open polyline", &rows[2], [40.0, 0.0, 40.0], false);
    assert_same_length("tilted", &rows[3], [30.0, 0.0, 30.0], true);
    assert_same_length("mpolygon", &rows[4], [40.0, 0.0, 40.0], true);
}

#[test]
fn a_clipped_hatch_has_no_perimeter() {
    let ws = hermetic_tempdir();
    let rows = eval(ws.path(), SHEETS);
    assert_same_length("Model", &rows["Model"], [40.0, 16.0, 56.0], true);
    assert_same_length("P1", &rows["P1"], [40.0, 16.0, 56.0], true);
    let shared = rows["P4"].as_array().expect("one row per viewport");
    assert_eq!(shared.len(), 2);
    for row in shared {
        assert_same_length("P4", row, [40.0, 16.0, 56.0], true);
    }
    for name in ["P2", "P3"] {
        let row = rows[name].as_object().expect("row");
        assert_eq!(row.get("perimeter"), Some(&Value::Null), "{name}");
        assert_eq!(row["perimeter_unavailable_reason"], "viewport_clipped", "{name}");
    }
    // The visible part is a C shape.
    assert_close("length", number(&rows["P2"], "length"), 26.0, 1e-6);
    assert_close("area", number(&rows["P2"], "area"), 22.0, 1e-6);
}

#[test]
fn every_js_query_reports_the_same_perimeter() {
    let ws = hermetic_tempdir();
    for ext in BOTH {
        let name = format!("same.{ext}");
        write(ws.path(), &name, &hatches(vec![one_hole()]));
        let script = format!(
            r#"const doc = cad.open({name:?});
            const pick = found => found.entities
                .find(e => e.etype === "HATCH" && e.space === "Model").perimeter;
            const all = [doc.entities({{ type: "HATCH" }})[0].perimeter];
            for (const include_points of [true, false]) {{
                for (const layout of ["Model", "all"]) {{
                    all.push(pick(doc.query({{ include_points, layout }})));
                    all.push(pick(cad.query({name:?}, {{ include_points, layout }})));
                }}
            }}
            return all;"#
        );
        let got = eval(ws.path(), &script);
        let got = got.as_array().expect("perimeters");
        assert_eq!(got.len(), 9);
        for one in got {
            assert_eq!(one, &json!({ "outer": 40, "holes": 16, "total": 56, "exact": true }));
        }
    }
}

#[test]
fn other_entities_have_no_perimeter() {
    let ws = hermetic_tempdir();
    let corner = |x, y| Vector3::new(x, y, 0.0);
    let solid = Solid::new(corner(0.0, 0.0), corner(9.0, 0.0), corner(0.0, 9.0), corner(9.0, 9.0));
    let drawing = [
        EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 3.0, 4.0, 0.0)),
        EntityType::Solid(solid),
    ];
    let public = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1018.dwg");
    std::fs::copy(public, ws.path().join("region.dwg")).expect("copy fixture");
    for ext in BOTH {
        let name = format!("other.{ext}");
        write(ws.path(), &name, &drawing);
        let script = format!(
            r#"const rows = cad.open({name:?}).entities();
            return {{
                line: rows.find(r => r.type === "LINE").length,
                types: rows.concat(cad.open("region.dwg").entities({{ type: "REGION" }}))
                    .map(r => r.type).sort(),
                keys: rows.concat(cad.open("region.dwg").entities({{ type: "REGION" }}))
                    .flatMap(Object.keys).filter(key => key.startsWith("perimeter")),
            }};"#
        );
        let expected = json!({ "line": 5, "types": ["LINE", "REGION", "SOLID"], "keys": [] });
        assert_eq!(eval(ws.path(), &script), expected, "{name}");
    }
}
