#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `doc.entities()` rows of a HATCH: the loops inside `vertices`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, CircularArcEdge, PolylineEdge,
        },
        Hatch, Line, LwPolyline,
    },
    types::Vector2,
    CadDocument, DwgWriter, DxfWriter, EntityType,
};
use serde_json::{json, Value};
use std::{f64::consts::TAU, path::Path};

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

/// Three sheets over one hatch: shown whole, cut through outline and hole, cut around the hole.
const SHEETS: &str = r#"
    const d = new cad.Drawing({ units: "mm" });
    d.hatch({ points: [[0,0],[10,0],[10,10],[0,10]], holes: [[[3,3],[7,3],[7,7],[3,7]]] });
    const sheet = (name, size, view_center) =>
        d.layout(name, [100, 100], [{ center: [30, 30], size, view_center, scale: 2 }]);
    sheet("P1", [40, 40], [5, 5]);
    sheet("P2", [3, 3], [8, 5]);
    sheet("P3", [4, 4], [5, 5]);
    d.save("sheets.dwg");
    const row = layout => cad.open("sheets.dwg", { layout }).entities({ type: "HATCH" })[0];
    return Object.fromEntries(["Model", "P1", "P2", "P3"].map(name => [name, row(name)]));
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
