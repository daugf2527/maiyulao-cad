#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `doc.entities()` rows of a HATCH: the loops inside `vertices`, the length of the boundary, and
//! what a row with too many vertices says instead.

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
    CadDocument, DwgReader, DwgWriter, DxfWriter, EntityType,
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

/// Boolean inputs describe the painted surface, even when the geometric loop roles
/// are identical. An island returns in Normal, stays cut out in Outer and fills in Ignore.
#[test]
fn boolean_polygons_use_the_hatch_fill_style() {
    let ws = hermetic_tempdir();
    for ext in BOTH {
        for (style, area, perimeter) in [
            (HatchStyleType::Normal, 68.0, 72.0),
            (HatchStyleType::Outer, 64.0, 64.0),
            (HatchStyleType::Ignore, 100.0, 40.0),
        ] {
            let name = format!("{style:?}.{ext}");
            let fill = Hatch { style, ..hatch(nested()) };
            write(ws.path(), &name, &[EntityType::Hatch(Box::new(fill))]);
            let script = r#"
                const row = cad.open(file).entities({ type: "HATCH" })[0];
                const box = [[0,0], [10,0], [10,10], [0,10]];
                const merged = cad.booleanPolygons("union", row, []);
                const cut = cad.booleanPolygons("difference", box, row.hatch);
                const output = "copy-" + file;
                new cad.Drawing({units: "mm"}).hatch(merged).save(output);
                return {
                    source: row.area, measured: cad.measure(file).hatch_area,
                    union: merged.area, perimeter: merged.perimeter, cut: cut.area,
                    saved: cad.measure(output).hatch_area,
                    legacy: cad.booleanPolygons("union", {boundary_loops: row.hatch.boundary_loops}, []).area
                };
            "#;
            let result = eval(ws.path(), &format!("const file = {name:?};\n{script}"));
            for key in ["source", "measured", "union", "saved"] {
                assert_close(&format!("{name} {key}"), number(&result, key), area, 1e-8);
            }
            assert_close(&name, number(&result, "perimeter"), perimeter, 1e-8);
            assert_close(&name, number(&result, "cut"), 100.0 - area, 1e-8);
            assert_close(&name, number(&result, "legacy"), 68.0, 1e-8);
        }
    }
}

/// Resolve the nesting of each hatch separately before a Boolean combines the inputs.
#[test]
fn boolean_polygons_keep_each_hatch_style_and_origin() {
    let ws = hermetic_tempdir();
    let result = eval(ws.path(), r#"
        const square = (x,y,w) => [[x,y],[x+w,y],[x+w,y+w],[x,y+w]];
        const fill = (style,x) => ({pattern: {style}, boundary_loops: [
            {points: square(x+4,4,2), role: "island", index: 0, parent_index: 4},
            {points: square(x+20,0,3), role: "disjoint", index: 5},
            {points: square(x+2,2,6).reverse(), role: "hole", index: 4, parent_index: 2},
            {points: square(x,0,10), role: "outer", index: 2}
        ]});
        const inputs = ["normal","outer","ignore"].map((style,i) => fill(style, 1e9 + i*30));
        const union = cad.booleanPolygons("union", inputs, []);
        const clip = cad.booleanPolygons("intersection", square(1e9,0,90), inputs);
        return [union.area, union.perimeter, clip.area];
    "#);
    // The three filled areas are 68, 64 and 100, each with a separate 3 x 3 piece.
    for (i, expected) in [259.0, 212.0, 259.0].into_iter().enumerate() {
        assert_close("mixed hatch styles", result[i].as_f64().unwrap(), expected, 1e-8);
    }
}

/// #910: a viewport clip rebuilds `hatch.boundary_loops`, so `booleanPolygons()` measures the
/// fill the row shows instead of the uncut hatch. Sheets cut the outline, cut around the hole,
/// cut the hatch into two pieces, show it whole, and cut it at scale 2.
const CLIPS: &str = r#"
    const d = new cad.Drawing({ units: "mm" });
    d.hatch({ points: [[0,0],[10,0],[10,10],[0,10]], holes: [[[3,3],[7,3],[7,7],[3,7]]] });
    const sheet = (name, size, view_center, scale) =>
        d.layout(name, [100, 100], [{ center: [50, 50], size, view_center, scale }]);
    sheet("WHOLE", [40, 40], [5, 5], 1);
    sheet("OUTLINE", [3, 3], [8, 5], 1);
    sheet("AROUND_HOLE", [6, 6], [5, 5], 1);
    sheet("PIECES", [12, 2], [5, 5], 1);
    sheet("SCALED", [3, 3], [8, 5], 2);
    d.save("clip.dwg");
    const shoelace = pts => Math.abs(pts.reduce((sum, p, i) => {
        const q = pts[(i + 1) % pts.length];
        return sum + p[0] * q[1] - q[0] * p[1];
    }, 0)) / 2;
    const inside = (p, b) => p[0] >= b[0] - 1e-9 && p[1] >= b[1] - 1e-9
        && p[0] <= b[2] + 1e-9 && p[1] <= b[3] + 1e-9;
    const sheets = ["Model", "WHOLE", "OUTLINE", "AROUND_HOLE", "PIECES", "SCALED"];
    return Object.fromEntries(sheets.map(layout => {
        const rows = cad.open("clip.dwg", { layout }).entities({ type: "HATCH" });
        const [row] = rows;
        const loops = row.hatch.boundary_loops;
        return [layout, {
            rows: rows.length,
            area: row.area,
            union: cad.booleanPolygons("union", [row], []).area,
            own: loops.reduce((s, l) => s + (l.role === "hole" ? -1 : 1) * shoelace(l.points), 0),
            in_bbox: loops.every(l => l.points.every(p => inside(p, row.bbox))),
            boundary: loops.map(l => [l.index, l.role, l.parent_index ?? null]),
            loops: row.loops.map(l => [l.index, l.role, l.parent_index ?? null]),
            style: row.hatch.pattern.style,
            boundary_style: row.hatch.boundary_style ?? null,
        }];
    }));
"#;

#[test]
fn boolean_polygons_measure_the_part_a_viewport_shows() {
    let ws = hermetic_tempdir();
    let got = eval(ws.path(), CLIPS);
    // (sheet, row area, union area, loops)
    let expected = [
        ("Model", 84.0, 84.0, json!([[0, "outer", null], [1, "hole", 0]])),
        ("WHOLE", 84.0, 84.0, json!([[0, "outer", null], [1, "hole", 0]])),
        // The example of the issue: before the fix the union was 84, the uncut hatch.
        ("OUTLINE", 7.5, 7.5, json!([[0, "outer", null]])),
        ("AROUND_HOLE", 20.0, 20.0, json!([[0, "outer", null], [1, "hole", 0]])),
        // Points stay on the sheet while `area` is in model units (1 sheet mm = 2 model mm),
        // so the union of the visible 22 model mm² is 22 / 2² on the sheet, not the uncut 21.
        ("SCALED", 22.0, 5.5, json!([[0, "outer", null]])),
    ];
    for (sheet, area, union, loops) in expected {
        let row = &got[sheet];
        assert_eq!(row["rows"], 1, "{sheet}: {row}");
        assert_close(&format!("{sheet} area"), number(row, "area"), area, 1e-6);
        assert_close(&format!("{sheet} union"), number(row, "union"), union, 1e-6);
        assert_close(&format!("{sheet} own loops"), number(row, "own"), union, 1e-6);
        assert_eq!(row["boundary"], loops, "{sheet}: {row}");
        assert_eq!(row["loops"], row["boundary"], "{sheet}: loops and boundary_loops agree");
        assert_eq!(row["in_bbox"], true, "{sheet}: no loop reaches past the clipped bbox");
        // Only cut rows carry the style of their resolved loops; the authored style stays.
        let cut = !matches!(sheet, "Model" | "WHOLE");
        assert_eq!(row["boundary_style"], if cut { json!("Normal") } else { Value::Null }, "{sheet}");
        assert_eq!(row["style"], "Normal", "{sheet}");
    }
    // Two separate pieces left and right of the hole: two filled loops and no hole.
    let pieces = &got["PIECES"];
    assert_close("PIECES area", number(pieces, "area"), 12.0, 1e-6);
    assert_close("PIECES union", number(pieces, "union"), 12.0, 1e-6);
    let mut roles: Vec<_> = pieces["boundary"]
        .as_array()
        .expect("loops")
        .iter()
        .map(|l| (l[1].as_str().expect("role").to_owned(), l[2].clone()))
        .collect();
    roles.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        roles,
        [("disjoint".to_owned(), Value::Null), ("outer".to_owned(), Value::Null)],
        "{pieces}"
    );
    assert_eq!(pieces["loops"], pieces["boundary"], "{pieces}");
    assert_eq!(pieces["boundary_style"], "Normal", "{pieces}");
}

/// A circle of radius `r` around the origin, drawn as a closed polyline with two half bulges.
fn bulge_disk(r: f64) -> BoundaryPath {
    let mut edge = PolylineEdge::new(Vec::new(), true);
    edge.add_vertex(Vector2::new(-r, 0.0), 1.0);
    edge.add_vertex(Vector2::new(r, 0.0), 1.0);
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(edge));
    path
}

/// Each HATCH row's area, the union `booleanPolygons()` measures on it alone, the shoelace
/// area of each loop's display `points`, and the kind of each loop's `curve` edges.
const UNIONS: &str = r#"
    const shoelace = pts => Math.abs(pts.reduce((sum, p, i) => {
        const q = pts[(i + 1) % pts.length];
        return sum + (p[0] - pts[0][0]) * (q[1] - pts[0][1]) - (q[0] - pts[0][0]) * (p[1] - pts[0][1]);
    }, 0)) / 2;
    const unions = rows => rows.map(row => ({
        area: row.area,
        union: cad.booleanPolygons("union", [row], []).area,
        display: row.hatch.boundary_loops.map(l => shoelace(l.points)),
        points: row.hatch.boundary_loops.map(l => l.points.length),
        curve: row.hatch.boundary_loops.map(l => (l.curve ?? []).map(e => Object.keys(e)[0])),
    }));
"#;

fn assert_relative(what: &str, got: f64, want: f64, tolerance: f64) {
    assert!(
        (got - want).abs() <= tolerance * want.abs(),
        "{what}: got {got}, want {want} (relative {:e})",
        (got - want).abs() / want.abs()
    );
}

/// #1114: `booleanPolygons()` measured the display chords of `points` (32 to 36 per circle,
/// about 0.5% too little), while `area` refines its arcs. Loops with an arc now carry their
/// `curve`, which Boolean operations sample as finely as `area`: circles from bulges, circular
/// and elliptic arc edges, an arc closed by a line, and a slab with a round hole and an
/// island in it, from 1 µm to GIS sizes.
#[test]
fn boolean_polygons_measure_curved_loops_as_finely_as_the_area() {
    let ws = hermetic_tempdir();
    for scale in [1e-3, 1.0, 1e3, 1e6] {
        let r = 5.0 * scale;
        let disk = PI * r * r;
        let ellipse = BoundaryEdge::EllipticArc(EllipticArcEdge {
            center: Vector2::new(0.0, 0.0),
            major_axis_endpoint: Vector2::new(3.0 * scale, 4.0 * scale),
            minor_axis_ratio: 0.4,
            start_angle: 0.0,
            end_angle: TAU,
            counter_clockwise: true,
        });
        let side = 40.0 * scale;
        let cases = [
            ("bulge circle", vec![bulge_disk(r)], disk),
            ("arc circle", vec![edge_path(vec![arc((0.0, 0.0), r, 0.0, TAU)])], disk),
            ("ellipse", vec![edge_path(vec![ellipse])], PI * r * 0.4 * r),
            (
                "half disk",
                vec![edge_path(vec![arc((0.0, 0.0), r, 0.0, PI), line((-r, 0.0), (r, 0.0))])],
                disk / 2.0,
            ),
            (
                "slab with a round hole and an island",
                vec![
                    rect(-side / 2.0, -side / 2.0, side, side),
                    bulge_disk(r),
                    edge_path(vec![arc((0.0, 0.0), r / 2.0, 0.0, TAU)]),
                ],
                side * side - disk + disk / 4.0,
            ),
        ];
        let drawing = hatches(cases.iter().map(|(_, paths, _)| paths.clone()).collect());
        for ext in BOTH {
            let name = format!("curved_{scale:e}.{ext}");
            write(ws.path(), &name, &drawing);
            let script = format!("{ROWS}\n{UNIONS}\nreturn unions(rows(cad.open({name:?})));");
            let got = eval(ws.path(), &script);
            for ((what, _, exact), row) in cases.iter().zip(got.as_array().expect("rows")) {
                let what = format!("{what} at {scale:e} ({ext})");
                let (area, union) = (number(row, "area"), number(row, "union"));
                assert_relative(&format!("{what}: area"), area, *exact, 1e-6);
                assert_relative(&format!("{what}: union of the row"), union, area, 1e-6);
                assert_relative(&format!("{what}: union"), union, *exact, 1e-6);
                // The display points stay a few chords per curve.
                let counts = row["points"].as_array().expect("point counts");
                assert!(counts.iter().all(|n| n.as_u64().is_some_and(|n| n < 80)), "{what}: {row}");
            }
            // One loop of chords alone misses the area by far more than the tolerance.
            for (i, row) in got.as_array().expect("rows").iter().take(3).enumerate() {
                let chords = row["display"][0].as_f64().expect("display area");
                let exact = cases[i].2;
                assert!((chords - exact).abs() > 1e-3 * exact, "{} at {scale:e}: {row}", cases[i].0);
            }
            let slab = &got[4]["curve"];
            assert_eq!(slab[0], json!([]), "a straight loop has no curve: {slab}");
            assert_eq!(slab[1], json!(["arc", "arc"]), "{slab}");
            assert_eq!(slab[2], json!(["arc"]), "{slab}");
            assert_eq!(got[3]["curve"][0], json!(["arc", "lines"]), "half disk: {}", got[3]);
        }
    }
}

/// #1114: the curve follows a block's scale, mirror and rotation, and the sheet placement of a
/// viewport, so the union of each row is its area in the plane of its points.
#[test]
fn boolean_polygons_measure_curved_loops_through_blocks_and_viewports() {
    let ws = hermetic_tempdir();
    let script = format!(
        r#"{UNIONS}
        const d = new cad.Drawing({{ units: "mm" }});
        d.hatch({{ points: [[0, 5], [10, 5]], bulges: [1, 1] }});
        d.block("C", c => c.hatch({{ points: [[0, 5], [10, 5]], bulges: [1, 1] }}));
        d.insert("C", 100, 0, {{ scale_x: 2, scale_y: 1 }});
        d.insert("C", 200, 0, {{ scale_x: -1, scale_y: 1, rotation: 30 }});
        d.layout("HALF", [100, 100], [{{ center: [50, 50], size: [60, 60], view_center: [5, 5], scale: 2 }}]);
        d.layout("DOUBLE", [100, 100], [{{ center: [50, 50], size: [60, 60], view_center: [5, 5], scale: 0.5 }}]);
        d.save("curved_views.dwg");
        // Instances of one block share its handle: order the rows by place instead.
        return ["Model", "HALF", "DOUBLE"].map(layout => unions(cad.open("curved_views.dwg", {{ layout }})
            .entities({{ type: "HATCH" }}).sort((a, b) => a.bbox[0] - b.bbox[0])));"#
    );
    let got = eval(ws.path(), &script);
    let disk = 25.0 * PI;
    let model = got[0].as_array().expect("model rows");
    assert_eq!(model.len(), 3, "{got}");
    for (row, (what, area)) in model.iter().zip([("plain", disk), ("stretched", 2.0 * disk), ("mirrored", disk)]) {
        assert_relative(&format!("{what}: area"), number(row, "area"), area, 1e-6);
        assert_relative(&format!("{what}: union"), number(row, "union"), area, 1e-6);
    }
    // `area` stays in model units while the points are placed on the sheet.
    for (sheet, rows, scale) in [("HALF", &got[1], 2.0), ("DOUBLE", &got[2], 0.5)] {
        let row = &rows[0];
        assert_relative(&format!("{sheet}: area"), number(row, "area"), disk, 1e-6);
        assert_relative(&format!("{sheet}: union"), number(row, "union"), disk / (scale * scale), 1e-6);
    }
}

/// A row without `curve` (written before #1114, or edited by a script) is measured on its
/// points as before. A malformed curve is an error; one that cannot be sampled falls back to
/// the points of every loop.
#[test]
fn boolean_polygons_read_points_when_a_loop_has_no_usable_curve() {
    let ws = hermetic_tempdir();
    let script = format!(
        r#"{UNIONS}
        const d = new cad.Drawing({{ units: "mm" }});
        d.hatch({{ points: [[0, 0], [40, 0], [40, 40], [0, 40]], holes: [[[15, 20], [25, 20]]], hole_bulges: [[1, 1]] }});
        d.save("legacy.dwg");
        const [row] = cad.open("legacy.dwg").entities({{ type: "HATCH" }});
        const display = row.hatch.boundary_loops.map(l => shoelace(l.points));
        const strip = JSON.parse(JSON.stringify(row));
        strip.hatch.boundary_loops.forEach(l => delete l.curve);
        const wide = JSON.parse(JSON.stringify(row));
        wide.hatch.boundary_loops[1].curve[0].arc.sweep = 7;
        const broken = JSON.parse(JSON.stringify(row));
        broken.hatch.boundary_loops[1].curve = [{{ arc: {{ center: [0, 0] }} }}];
        let error = null;
        try {{ cad.booleanPolygons("union", [broken], []); }} catch (e) {{ error = String(e.message ?? e); }}
        return {{
            area: row.area,
            union: cad.booleanPolygons("union", [row], []).area,
            chords: display[0] - display[1],
            stripped: cad.booleanPolygons("union", [strip], []).area,
            wide: cad.booleanPolygons("union", [wide], []).area,
            error,
        }};"#
    );
    let got = eval(ws.path(), &script);
    let want = 1600.0 - 25.0 * PI;
    assert_relative("area", number(&got, "area"), want, 1e-6);
    assert_relative("union", number(&got, "union"), want, 1e-6);
    let chords = number(&got, "chords");
    assert!((chords - want).abs() > 1e-4 * want, "the chords of the hole miss its area: {got}");
    assert_relative("without curve", number(&got, "stripped"), chords, 1e-7);
    assert_relative("unsampled curve", number(&got, "wide"), chords, 1e-7);
    let error = got["error"].as_str().unwrap_or_else(|| panic!("no error: {got}"));
    assert!(error.contains("boundary_loops[1].curve"), "{error}");
}

/// A C whose open side a bar closes: four sides around a 6 x 6 void. The two loops overlap
/// at the corners, so the styles paint 56 (Normal), 64 (Outer) and 64 (Ignore).
fn frame() -> Vec<BoundaryPath> {
    let c = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 8.0), (8.0, 8.0), (8.0, 2.0), (0.0, 2.0)];
    vec![polygon(&c, true), rect(0.0, 0.0, 2.0, 10.0)]
}

/// A viewport clip replaces `boundary_loops` by the resolved visible fill, and
/// `boundary_style` names the style that fills those loops (`Normal`), while `pattern.style`
/// keeps the authored one. `booleanPolygons()` then measures the visible fill for every
/// style. Re-solving the cut loops with the authored style is the defect this guards: an
/// Ignore frame read its void as a boundary again and filled it (54 became 90).
#[test]
fn boolean_polygons_measure_a_clipped_hatch_of_every_style() {
    use HatchStyleType::{Ignore, Normal, Outer};
    let ws = hermetic_tempdir();
    // The sheet shows model x 1..11, y -1..11: it cuts a 1-wide strip off the left side.
    eval(ws.path(), r#"
        const d = new cad.Drawing({ units: "mm" });
        d.line(100, 100, 101, 100);
        d.layout("CUT", [100, 100], [{ center: [50, 50], size: [10, 12], view_center: [6, 5], scale: 1 }]);
        d.save("sheets.dwg");
        return true;
    "#);
    let sheets = ws.path().join("sheets.dwg");
    // (shape, style, painted area, visible area, area when the cut loops lose `boundary_style`)
    let cases: [(&str, fn() -> Vec<BoundaryPath>, HatchStyleType, f64, f64, f64); 6] = [
        ("nested", nested, Normal, 68.0, 58.0, 58.0),
        ("nested", nested, Outer, 64.0, 54.0, 54.0),
        ("nested", nested, Ignore, 100.0, 90.0, 90.0),
        ("frame", frame, Normal, 56.0, 50.0, 50.0),
        ("frame", frame, Outer, 64.0, 54.0, 54.0),
        // The counterexample: the cut loops are a shell around the void, which Ignore fills.
        ("frame", frame, Ignore, 64.0, 54.0, 90.0),
    ];
    for (shape, paths, style, painted, visible, stale) in cases {
        let mut doc = DwgReader::from_file(&sheets).expect("open").read().expect("read");
        doc.add_entity(EntityType::Hatch(Box::new(Hatch { style, ..hatch(paths()) }))).expect("add hatch");
        let name = format!("{shape}-{style:?}.dwg");
        DwgWriter::write_to_file(ws.path().join(&name), &doc).expect("write dwg");
        let script = r#"
            return Object.fromEntries(["Model", "CUT"].map(layout => {
                const doc = cad.open(file, { layout });
                const [row] = doc.entities({ type: "HATCH" });
                const [x0, y0, x1, y1] = row.bbox;
                const box = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
                const boundary_style = row.hatch.boundary_style;
                const authored = { pattern: row.hatch.pattern, boundary_loops: row.hatch.boundary_loops };
                const result = {
                    area: row.area, bbox_area: (x1 - x0) * (y1 - y0),
                    union: cad.booleanPolygons("union", [row], []).area,
                    cut: cad.booleanPolygons("difference", box, [row]).area,
                    roles: cad.booleanPolygons("union", {boundary_loops: row.hatch.boundary_loops}, []).area,
                    stale: cad.booleanPolygons("union", {hatch: authored}, []).area,
                    style: row.hatch.pattern.style, boundary_style: boundary_style ?? null,
                };
                doc.close();
                return [layout, result];
            }));
        "#;
        let got = eval(ws.path(), &format!("const file = {name:?};\n{script}"));
        let style_name = format!("{style:?}");
        for (layout, area, loops_style) in [("Model", painted, Value::Null), ("CUT", visible, json!("Normal"))] {
            let row = &got[layout];
            let label = format!("{name} {layout}");
            for key in ["area", "union"] {
                assert_close(&format!("{label} {key}"), number(row, key), area, 1e-8);
            }
            assert_close(&format!("{label} cut"), number(row, "cut"), number(row, "bbox_area") - area, 1e-8);
            assert_eq!(row["style"], style_name.as_str(), "{label}: the authored style stays");
            assert_eq!(row["boundary_style"], loops_style, "{label}");
            if layout == "CUT" {
                // The cut loops are disjoint shells with their holes, so their roles agree too.
                assert_close(&format!("{label} roles"), number(row, "roles"), visible, 1e-8);
                assert_close(&format!("{label} stale"), number(row, "stale"), stale, 1e-8);
            } else {
                assert_close(&format!("{label} stale"), number(row, "stale"), painted, 1e-8);
            }
        }
    }
}

/// `boundary_style` wins over `pattern.style`, case-insensitively, also far from the origin;
/// a null one falls back to `pattern.style`, and a value that names no style is refused.
#[test]
fn boolean_polygons_read_boundary_style_before_pattern_style() {
    let ws = hermetic_tempdir();
    let got = eval(ws.path(), r#"
        const square = (x, y, w) => [[x, y], [x + w, y], [x + w, y + w], [x, y + w]];
        const at = 1e9;
        const boundary_loops = [
            { points: square(at, 0, 10), role: "outer", index: 0 },
            { points: square(at + 2, 2, 6).reverse(), role: "hole", index: 1, parent_index: 0 },
        ];
        const area = (boundary_style) => cad.booleanPolygons("union",
            [{ hatch: { pattern: { style: "Ignore" }, boundary_style, boundary_loops } }], []).area;
        const refused = (boundary_style) => {
            try { area(boundary_style); return null; } catch (e) { return String(e.message || e); }
        };
        return {
            resolved: area("Normal"), lower: area("normal"), outer: area("Outer"),
            fallback: area(null), absent: area(undefined),
            bad: refused("EvenOdd"), number: refused(0),
        };
    "#);
    for (key, expected) in [("resolved", 64.0), ("lower", 64.0), ("outer", 64.0), ("fallback", 100.0), ("absent", 100.0)] {
        assert_close(key, number(&got, key), expected, 1e-6);
    }
    for key in ["bad", "number"] {
        let message = got[key].as_str().unwrap_or_else(|| panic!("{key} must be refused: {got}"));
        assert!(message.contains("boundary_style"), "{key}: {message}");
    }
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
    drawing.push(EntityType::Spline(Box::new(curve)));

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
        EntityType::Solid(Box::new(solid)),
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

#[test]
fn a_row_above_the_limit_says_how_many_vertices_it_has() {
    let ws = hermetic_tempdir();
    let script = r#"
        const describe = row => ({
            vertices: row.vertices?.length ?? null,
            loops: row.loops?.length ?? null,
            omitted: row.vertices_omitted ?? null,
        });
        const save = (kind, n, ext, draw) => {
            const d = new cad.Drawing({ units: "mm" });
            draw(d, cad.polarPoints(n, 10).map(p => [p.x, p.y]));
            const name = `${kind}${n}.${ext}`;
            d.save(name);
            return describe(cad.open(name).entities()[0]);
        };
        return ["dwg", "dxf"].map(ext => ({
            hatches: [510, 511, 512, 513].map(n =>
                save("hatch", n, ext, (d, points) => d.hatch(points))),
            polylines: [512, 513].map(n =>
                save("polyline", n, ext, (d, points) => d.polyline(points, { closed: true }))),
        }));
    "#;
    let listed = |count: usize, loops: Option<usize>| {
        json!({ "vertices": count, "loops": loops, "omitted": null })
    };
    for got in eval(ws.path(), script).as_array().expect("formats") {
        // A hatch loop repeats its first point.
        assert_eq!(got["hatches"][0], listed(511, Some(1)));
        assert_eq!(got["hatches"][1], listed(512, Some(1)));
        assert_eq!(got["polylines"][0], listed(512, None));
        for (row, count, loop_count) in [
            (&got["hatches"][2], 513, Some(1)),
            (&got["hatches"][3], 514, Some(1)),
            (&got["polylines"][1], 513, None),
        ] {
            assert_eq!((&row["vertices"], &row["loops"]), (&Value::Null, &Value::Null), "{row}");
            let omitted = &row["omitted"];
            assert_eq!(omitted["count"], count);
            assert_eq!(omitted["limit"], 512);
            assert_eq!(omitted["reason"], "vertex_limit");
            assert_eq!(omitted.get("loop_count"), loop_count.map(Value::from).as_ref());
            assert!(omitted["fetch"].as_str().expect("fetch").contains("include_points: true"));
        }
    }
}

/// A plate of 320 x 80 with 256 square holes: 1285 points in 257 loops.
const PLATE: &str = r#"
    const ring = (x, y, w, h) => [[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
    const holes = Array.from({ length: 256 }, (_, i) =>
        ring((i % 32) * 10 + 2, Math.floor(i / 32) * 10 + 2, 5, 5));
    const plate = () => {
        const d = new cad.Drawing({ units: "mm" });
        d.hatch({ points: ring(0, 0, 320, 80), holes });
        return d;
    };
"#;

fn assert_omitted_plate(what: &str, row: &Value) {
    assert!(row.get("vertices").is_none() && row.get("loops").is_none(), "{what}: {row}");
    assert_eq!(row["vertices_omitted"]["count"], 1285, "{what}");
    assert_eq!(row["vertices_omitted"]["loop_count"], 257, "{what}");
    assert_same_length(what, row, [800.0, 5120.0, 5920.0], true);
}

fn assert_whole_plate(what: &str, row: &Value) {
    assert!(row.get("vertices_omitted").is_none(), "{what}");
    let rings = cut(row);
    assert_eq!(rings.len(), 257, "{what}");
    assert_eq!(rings.iter().map(Vec::len).sum::<usize>(), 1285, "{what}");
    assert!(rings.iter().all(|ring| ring.first() == ring.last()), "{what}");
    assert_same_length(what, row, [800.0, 5120.0, 5920.0], true);
}

#[test]
fn include_points_returns_every_loop() {
    let ws = hermetic_tempdir();
    let script = format!(
        r#"{PLATE}
        return ["plate.dwg", "plate.dxf"].map(name => {{
            plate().save(name);
            const doc = cad.open(name);
            const options = {{ type: "HATCH" }};
            const first = more => doc.entities({{ ...options, ...more }})[0];
            return {{
                short: first({{}}),
                refused: first({{ include_points: false }}),
                full: first({{ include_points: true }}),
                paged: first({{ include_points: true, offset: 0, limit: 1 }}),
            }};
        }});"#
    );
    for rows in eval(ws.path(), &script).as_array().expect("formats") {
        assert_close("area", number(&rows["short"], "area"), 19200.0, 1e-6);
        assert_omitted_plate("default", &rows["short"]);
        assert_eq!(rows["refused"], rows["short"]);
        assert_whole_plate("full", &rows["full"]);
        assert_eq!(rows["paged"], rows["full"]);
    }
}

#[test]
fn include_points_works_through_a_viewport() {
    let ws = hermetic_tempdir();
    let script = format!(
        r#"{PLATE}
        const d = plate();
        d.layout("Sheet", [200, 100],
            [{{ center: [100, 50], size: [170, 50], view_center: [160, 40], scale: 2 }}]);
        d.save("sheet.dwg");
        const doc = cad.open("sheet.dwg", {{ layout: "Sheet" }});
        const first = more => doc.entities({{ type: "HATCH", ...more }})[0];
        return [first({{}}), first({{ include_points: true }})];"#
    );
    let rows = eval(ws.path(), &script);
    assert_omitted_plate("default", &rows[0]);
    assert_whole_plate("full", &rows[1]);
}

#[test]
fn include_points_leaves_small_rows_alone() {
    let ws = hermetic_tempdir();
    let mut drawing = hatches(vec![one_hole(), nested(), vec![bulge_circle(20.0, 0.0)]]);
    drawing.push(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 3.0, 4.0, 0.0)));
    for ext in BOTH {
        let name = format!("small.{ext}");
        write(ws.path(), &name, &drawing);
        let script = format!(
            r#"const doc = cad.open({name:?});
            return [undefined, false, true]
                .map(include_points => doc.entities({{ include_points }}))
                .concat([doc.entities()]);"#
        );
        let got = eval(ws.path(), &script);
        let got = got.as_array().expect("calls");
        assert_eq!(got[3].as_array().map(Vec::len), Some(4));
        assert!(got.iter().all(|rows| rows == &got[3]), "{name}");
        assert!(!got[3].to_string().contains("vertices_omitted"), "{name}");
    }
}

#[test]
fn include_points_must_be_a_boolean_for_expanded_rows() {
    let ws = hermetic_tempdir();
    write(ws.path(), "plain.dxf", &hatches(vec![one_hole()]));
    let script = r#"
        const doc = cad.open("plain.dxf");
        const attempt = options => {
            try { return doc.entities(options).length; } catch (e) { return e.message; }
        };
        return [
            { include_points: "yes" }, { include_points: 1 }, { include_points: null },
            { include_points: true, expand_blocks: false },
            { include_points: false, expand_blocks: false },
        ].map(attempt);
    "#;
    let got = eval(ws.path(), script);
    for i in 0..3 {
        let message = got[i].as_str().unwrap_or_else(|| panic!("accepted: {got}"));
        assert!(message.contains("InvalidArgs: include_points must be boolean"), "{message}");
    }
    let message = got[3].as_str().unwrap_or_else(|| panic!("accepted: {got}"));
    assert!(message.contains("InvalidArgs: include_points needs expanded rows"), "{message}");
    assert_eq!(got[4], 1);
}
