//! `set` on an existing polyline or spline: PEDIT and SPLINEDIT (#818).
#![cfg(feature = "cli")]

use acadrust::entities::{Dimension, DimensionAligned, LwPolyline, Polyline2D, Spline, Vertex2D};
use acadrust::objects::{AssociativeData, DimensionOsnap, ObjectType};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfVersion, DxfWriter, EntityType, Handle,
    Vector2, Vector3,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FORMATS: [(&str, DxfVersion); 4] = [
    ("dwg", DxfVersion::AC1032),
    ("dxf", DxfVersion::AC1032),
    ("dwg", DxfVersion::AC1015),
    ("dxf", DxfVersion::AC1015),
];

fn cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run CLI")
}

#[track_caller]
fn ok(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("JSON output")
}

fn read(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

/// Write `doc` in the format and version, and return the path.
fn save(dir: &Path, mut doc: CadDocument, (ext, version): (&str, DxfVersion)) -> PathBuf {
    doc.version = version;
    let path = dir.join(format!("src-{version:?}.{ext}"));
    if ext == "dwg" {
        DwgWriter::write_to_file(&path, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
    }
    path
}

fn run_with(src: &Path, name: &str, operations: Value, strict: bool) -> (PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = ok(cli(&["query", src_str, "--limit", "1", "--json"]));
    let mut request =
        json!({"snapshot_version": query["snapshot_version"], "operations": operations});
    if strict {
        request["strict"] = json!(true);
    }
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src
        .with_file_name(name)
        .with_extension(src.extension().unwrap());
    let args = ["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o"];
    let result = cli(&[&args[..], &[out.to_str().unwrap(), "--json"]].concat());
    (out, result)
}

#[track_caller]
fn edit(src: &Path, name: &str, operations: Value) -> (PathBuf, Value) {
    let (out, result) = run_with(src, name, operations, false);
    let report = ok(result);
    (out, report)
}

#[track_caller]
fn refused_with(src: &Path, operations: Value, why: &str, strict: bool) {
    let original = std::fs::read(src).unwrap();
    let (out, result) = run_with(src, "refused", operations.clone(), strict);
    let said = String::from_utf8_lossy(&result.stdout).into_owned()
        + &String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && said.contains(why),
        "{operations}: expected '{why}', got {said}"
    );
    assert!(!out.exists(), "a refused edit must not publish");
    assert_eq!(std::fs::read(src).unwrap(), original);
}

#[track_caller]
fn refused(src: &Path, operations: Value, why: &str) {
    refused_with(src, operations, why, false);
}

fn set(h: Handle, fields: Value) -> Value {
    let mut op = json!({"op": "set", "handle_hex": hex(h)});
    op.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    op
}

#[track_caller]
fn light(doc: &CadDocument, h: Handle) -> LwPolyline {
    match doc.get_entity(h) {
        Some(EntityType::LwPolyline(p)) => p.clone(),
        other => panic!("expected LWPOLYLINE, got {other:?}"),
    }
}

#[track_caller]
fn heavy(doc: &CadDocument, h: Handle) -> Polyline2D {
    match doc.get_entity(h) {
        Some(EntityType::Polyline2D(p)) => p.clone(),
        other => panic!("expected 2D POLYLINE, got {other:?}"),
    }
}

#[track_caller]
fn spline(doc: &CadDocument, h: Handle) -> Spline {
    match doc.get_entity(h) {
        Some(EntityType::Spline(s)) => s.clone(),
        other => panic!("expected SPLINE, got {other:?}"),
    }
}

/// Positions, bulges and widths as `[x, y, bulge, start, end]`.
fn rows(p: &LwPolyline) -> Vec<[f64; 5]> {
    p.vertices
        .iter()
        .map(|v| {
            [
                v.location.x,
                v.location.y,
                v.bulge,
                v.start_width,
                v.end_width,
            ]
        })
        .collect()
}

#[track_caller]
fn near(a: &[[f64; 5]], b: &[[f64; 5]]) {
    assert_eq!(a.len(), b.len(), "{a:?} != {b:?}");
    for (x, y) in a.iter().flatten().zip(b.iter().flatten()) {
        assert!((x - y).abs() < 1e-9, "{a:?} != {b:?}");
    }
}

/// Open, four vertices: a tapered line, an arc, a wide line.
fn path() -> LwPolyline {
    let points = [[0., 0.], [100., 0.], [100., 100.], [200., 100.]];
    let mut p = LwPolyline::from_points(points.map(|[x, y]| Vector2::new(x, y)).to_vec());
    [p.vertices[0].start_width, p.vertices[0].end_width] = [2., 6.];
    p.vertices[1].bulge = 0.5;
    [p.vertices[2].start_width, p.vertices[2].end_width] = [4., 4.];
    p
}

const PATH: [[f64; 5]; 4] = [
    [0., 0., 0., 2., 6.],
    [100., 0., 0.5, 0., 0.],
    [100., 100., 0., 4., 4.],
    [200., 100., 0., 0., 0.],
];

fn one(e: EntityType) -> (CadDocument, Handle) {
    let mut doc = CadDocument::new();
    let h = doc.add_entity(e).unwrap();
    (doc, h)
}

#[test]
fn vertices_move_insert_remove_and_keep_their_segments() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::LwPolyline(path()));
        let src = save(dir.path(), doc, format);

        let (out, report) = edit(
            &src,
            "move",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 3, "move": [250, 120]}]})
            )]),
        );
        let mut want = PATH;
        want[3][..2].copy_from_slice(&[250., 120.]);
        near(&rows(&light(&read(&out), h)), &want);
        let row = &report["impact"]["details"][0];
        assert_eq!(row["before"]["vertices"][3][0], 200.0);
        assert_eq!(row["after"]["vertices"][3][0], 250.0);
        // The same values again change nothing.
        let (again, _) = edit(
            &out,
            "again",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 3, "move": [250, 120]}]})
            )]),
        );
        near(&rows(&light(&read(&again), h)), &want);

        // Half way along the tapered segment the width is half way too.
        let (out, _) = edit(
            &src,
            "insert",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 1, "insert": [50, 0]}]})
            )]),
        );
        near(
            &rows(&light(&read(&out), h)),
            &[
                [0., 0., 0., 2., 4.],
                [50., 0., 0., 4., 6.],
                PATH[1],
                PATH[2],
                PATH[3],
            ],
        );

        // Both ends: a new end segment takes the width next to it.
        let (out, _) = edit(
            &src,
            "ends",
            json!([set(
                h,
                json!({"vertex_edits": [
                {"index": 0, "insert": [-50, 0]}, {"index": 4, "insert": [200, 200]}]})
            )]),
        );
        near(
            &rows(&light(&read(&out), h)),
            &[
                [-50., 0., 0., 2., 2.],
                PATH[0],
                PATH[1],
                PATH[2],
                [200., 100., 0., 4., 4.],
                [200., 200., 0., 4., 4.],
            ],
        );

        // Removing a vertex joins its segments by a straight one.
        let (out, _) = edit(
            &src,
            "remove",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 1, "remove": true}]})
            )]),
        );
        near(
            &rows(&light(&read(&out), h)),
            &[[0., 0., 0., 2., 0.], PATH[2], PATH[3]],
        );

        // Numbers count in the original order, whatever else the request does.
        let (out, _) = edit(
            &src,
            "many",
            json!([set(
                h,
                json!({"vertex_edits": [
                {"index": 0, "remove": true},
                {"index": 2, "move": [90, 90], "bulge": -1, "width": [1, 3]},
                {"index": 3, "insert": [150, 100]}]})
            )]),
        );
        near(
            &rows(&light(&read(&out), h)),
            &[
                PATH[1],
                [90., 90., -1., 1., 3.],
                [150., 100., 0., 4., 4.],
                PATH[3],
            ],
        );
    }
}

#[test]
fn widths_bulge_and_linetype_generation() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::LwPolyline(path()));
        let src = save(dir.path(), doc, format);
        let (out, _) = edit(
            &src,
            "constant",
            json!([set(h, json!({"constant_width": 5, "plinegen": true}))]),
        );
        let p = light(&read(&out), h);
        assert_eq!(p.constant_width, 5.0);
        assert!(p.plinegen);
        assert!(p
            .vertices
            .iter()
            .all(|v| v.start_width == 0. && v.end_width == 0.));

        // One segment of its own makes every segment carry its width.
        let (one_wide, _) = edit(
            &out,
            "one",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 1, "width": [0, 8], "bulge": -0.25}]})
            )]),
        );
        let p = light(&read(&one_wide), h);
        assert_eq!(p.constant_width, 0.0);
        near(
            &rows(&p),
            &[
                [0., 0., 0., 5., 5.],
                [100., 0., -0.25, 0., 8.],
                [100., 100., 0., 5., 5.],
                [200., 100., 0., 5., 5.],
            ],
        );
    }
}

#[test]
fn close_and_open_with_a_repeated_last_vertex() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let points = [[0., 0.], [100., 0.], [100., 100.], [0., 0.]];
        let p = LwPolyline::from_points(points.map(|[x, y]| Vector2::new(x, y)).to_vec());
        let (doc, h) = one(EntityType::LwPolyline(p));
        let src = save(dir.path(), doc, format);
        let (closed, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        assert_eq!(report["changes"][0]["removed_closing_vertex"], true);
        let p = light(&read(&closed), h);
        assert!(p.is_closed);
        assert_eq!(p.vertices.len(), 3);
        let (open, _) = edit(&closed, "open", json!([set(h, json!({"closed": false}))]));
        let p = light(&read(&open), h);
        assert!(!p.is_closed);
        assert_eq!(p.vertices.len(), 3);
        refused(
            &closed,
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 0, "remove": true}]})
            )]),
            "too few vertices",
        );
    }
}

#[test]
fn reverse_keeps_each_segment_with_its_shape() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        for closed in [false, true] {
            let mut p = path();
            p.is_closed = closed;
            if closed {
                p.vertices[3].bulge = 0.25;
                [p.vertices[3].start_width, p.vertices[3].end_width] = [1., 3.];
            }
            let before = rows(&p);
            let (doc, h) = one(EntityType::LwPolyline(p));
            let src = save(dir.path(), doc, format);
            let name = |tag: &str| format!("{tag}-{closed}");
            let (out, _) = edit(
                &src,
                &name("reversed"),
                json!([set(h, json!({"reverse": true}))]),
            );
            let mut want = vec![
                [200., 100., 0., 4., 4.],
                [100., 100., -0.5, 0., 0.],
                [100., 0., 0., 6., 2.],
                [0., 0., 0., 0., 0.],
            ];
            if closed {
                want[3] = [0., 0., -0.25, 3., 1.];
            }
            near(&rows(&light(&read(&out), h)), &want);
            let (back, _) = edit(
                &out,
                &name("back"),
                json!([set(h, json!({"reverse": true}))]),
            );
            near(&rows(&light(&read(&back), h)), &before);
        }
    }
}

#[test]
fn everything_else_about_the_object_stays() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = CadDocument::new();
        let below = doc.add_entity(EntityType::LwPolyline(path())).unwrap();
        let mut p = path();
        p.normal = Vector3::new(0., 0., -1.);
        p.elevation = 7.;
        p.thickness = 3.;
        p.common.linetype_scale = 2.5;
        let mut record = ExtendedDataRecord::new("ACAD");
        record.add_value(XDataValue::String("kept".into()));
        p.common.extended_data.add_record(record);
        let h = doc.add_entity(EntityType::LwPolyline(p)).unwrap();
        let above = doc.add_entity(EntityType::LwPolyline(path())).unwrap();
        let src = save(dir.path(), doc, format);
        let original = light(&read(&src), h);
        let (out, _) = edit(
            &src,
            "mirrored",
            json!([set(
                h,
                json!({"closed": true, "vertex_edits": [{"index": 0, "move": [-10, 0]}]})
            )]),
        );
        let saved = read(&out);
        let p = light(&saved, h);
        assert_eq!(p.normal, original.normal);
        assert_eq!((p.elevation, p.thickness), (7., 3.));
        assert_eq!(p.common.extended_data, original.common.extended_data);
        assert_eq!(p.common.linetype_scale, 2.5);
        assert!(p.is_closed);
        assert_eq!(p.vertices[0].location.x, -10.);
        let order: Vec<Handle> = saved
            .entities()
            .map(|e| e.common().handle)
            .filter(|x| [below, h, above].contains(x))
            .collect();
        assert_eq!(order, [below, h, above]);
    }
}

/// A 2D POLYLINE as read from a drawing: each vertex has a handle.
fn heavy_path(doc: &mut CadDocument) -> Handle {
    let mut p = Polyline2D::new();
    for (i, row) in PATH.iter().enumerate() {
        let mut v = Vertex2D::new(Vector3::new(row[0], row[1], 0.));
        v.bulge = row[2];
        v.start_width = row[3];
        v.end_width = row[4];
        v.handle = doc.allocate_handle();
        v.id = i as i32;
        p.vertices.push(v);
    }
    p.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Polyline2D(p)).unwrap()
}

fn heavy_rows(p: &Polyline2D) -> Vec<[f64; 5]> {
    p.vertices
        .iter()
        .map(|v| {
            [
                v.location.x,
                v.location.y,
                v.bulge,
                v.start_width,
                v.end_width,
            ]
        })
        .collect()
}

#[test]
fn a_2d_polyline_takes_the_same_edits() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = CadDocument::new();
        let h = heavy_path(&mut doc);
        let src = save(dir.path(), doc, format);
        let kept = heavy(&read(&src), h).vertices[2].handle;
        let (out, _) = edit(
            &src,
            "vertices",
            json!([set(
                h,
                json!({"closed": true, "plinegen": true, "vertex_edits": [
                {"index": 1, "remove": true}, {"index": 3, "insert": [150, 100]}]})
            )]),
        );
        let p = heavy(&read(&out), h);
        near(
            &heavy_rows(&p),
            &[
                [0., 0., 0., 2., 0.],
                [100., 100., 0., 4., 4.],
                [150., 100., 0., 4., 4.],
                [200., 100., 0., 0., 0.],
            ],
        );
        assert!(p.is_closed());
        assert_eq!(p.flags.bits() & 128, 128);
        assert_eq!(p.vertices[1].handle, kept);
        let (wide, _) = edit(
            &out,
            "wide",
            json!([set(h, json!({"constant_width": 3, "reverse": true}))]),
        );
        let p = heavy(&read(&wide), h);
        assert!(p
            .vertices
            .iter()
            .all(|v| v.start_width == 3. && v.end_width == 3.));
        assert_eq!(p.vertices[0].location.x, 200.);
    }
}

#[test]
fn a_2d_polyline_with_default_widths_takes_a_width_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let h = heavy_path(&mut doc);
    if let Some(EntityType::Polyline2D(p)) = doc.get_entity_mut(h) {
        [p.start_width, p.end_width] = [5.0; 2];
        for v in &mut p.vertices {
            [v.start_width, v.end_width] = [5.0; 2];
        }
    }
    let src = save(dir.path(), doc, ("dxf", DxfVersion::AC1032));
    let (out, _) = edit(
        &src,
        "one",
        json!([set(
            h,
            json!({"vertex_edits": [{"index": 1, "width": [1, 2]}]})
        )]),
    );
    let widths: Vec<[f64; 2]> = heavy(&read(&out), h)
        .vertices
        .iter()
        .map(|v| [v.start_width, v.end_width])
        .collect();
    assert_eq!(widths, [[5., 5.], [1., 2.], [5., 5.], [5., 5.]]);
}

#[test]
fn removals_and_insertions_beside_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let points = [[0., 0.], [10., 0.], [20., 0.], [30., 0.], [40., 0.]];
    let mut p = LwPolyline::from_points(points.map(|[x, y]| Vector2::new(x, y)).to_vec());
    p.vertices[3].bulge = 1.0;
    let (doc, h) = one(EntityType::LwPolyline(p));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    // Vertex 2 is replaced, and a second vertex follows before number 3.
    let (out, _) = edit(
        &src,
        "both",
        json!([set(
            h,
            json!({"vertex_edits": [
            {"index": 2, "remove": true},
            {"index": 3, "insert": [25, 5], "bulge": 0.5},
            {"index": 2, "insert": [15, 5]}]})
        )]),
    );
    let got: Vec<[f64; 3]> = rows(&light(&read(&out), h))
        .iter()
        .map(|r| [r[0], r[1], r[2]])
        .collect();
    let want = [
        [0., 0., 0.],
        [10., 0., 0.],
        [15., 5., 0.],
        [25., 5., 0.5],
        [30., 0., 1.],
        [40., 0., 0.],
    ];
    assert_eq!(got, want);
    // Removing both ends of an open polyline keeps the middle as it was.
    let (out, _) = edit(
        &src,
        "ends",
        json!([set(
            h,
            json!({"vertex_edits": [
            {"index": 0, "remove": true}, {"index": 4, "remove": true}]})
        )]),
    );
    let got: Vec<[f64; 3]> = rows(&light(&read(&out), h))
        .iter()
        .map(|r| [r[0], r[1], r[2]])
        .collect();
    // The arc that led to the removed end is gone with it.
    assert_eq!(got, [[10., 0., 0.], [20., 0., 0.], [30., 0., 0.]]);
}

/// A fit spline with end tangents and uniform knots, as only a DWG keeps it.
#[test]
fn a_fit_spline_with_tangents_keeps_them_and_reverses_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut sp = fit_spline();
    sp.begin_tangent = Vector3::UNIT_X;
    sp.end_tangent = Vector3::UNIT_Y;
    let (doc, h) = one(EntityType::Spline(sp));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
    let s = spline(&read(&out), h);
    assert_eq!(s.begin_tangent, Vector3::UNIT_Y * -1.0);
    assert_eq!(s.end_tangent, Vector3::UNIT_X * -1.0);
    let mut line = drawn(&s);
    line.reverse();
    let original = drawn(&spline(&read(&src), h));
    assert!((line[1] - original[1]).length() < 1e-6);
    let (out, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
    let s = spline(&read(&out), h);
    assert_eq!(
        (s.begin_tangent, s.end_tangent),
        (Vector3::ZERO, Vector3::ZERO)
    );
}

/// The closed spline a DWG stores as periodic: one knot more than control points.
#[test]
fn a_periodic_spline_opens_and_reverses() {
    let dir = tempfile::tempdir().unwrap();
    let mut sp = control_spline();
    sp.flags.closed = true;
    sp.flags.periodic = true;
    sp.knots = (0..=CVS.len()).map(|i| i as f64).collect();
    let (doc, h) = one(EntityType::Spline(sp));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let original = spline(&read(&src), h);
    assert_eq!(original.knots.len(), CVS.len() + 1);
    let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
    let s = spline(&read(&out), h);
    let (mut back, forward) = (drawn(&s), drawn(&original));
    back.reverse();
    assert_eq!(back.len(), forward.len());
    for (p, q) in back.iter().zip(&forward) {
        assert!((*p - *q).length() < 1e-6, "{p:?} != {q:?}");
    }
    let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
    let s = spline(&read(&out), h);
    assert!(!s.flags.closed && !s.flags.periodic);
    assert_eq!(xy(&s.control_points), CVS);
}

fn curve(points: &[[f64; 2]]) -> Vec<Vector3> {
    points
        .iter()
        .map(|&[x, y]| Vector3::new(x, y, 0.))
        .collect()
}

const CVS: [[f64; 2]; 6] = [
    [0., 0.],
    [20., 60.],
    [60., 80.],
    [100., 20.],
    [140., 90.],
    [180., 0.],
];

fn control_spline() -> Spline {
    Spline::from_control_points(3, curve(&CVS))
}

const FIT: [[f64; 2]; 4] = [[0., 0.], [50., 80.], [120., 10.], [200., 60.]];

/// A fit spline as a drawing stores it: DXF has fit and control points, DWG only fit points.
fn fit_spline() -> Spline {
    Spline::from_fit_points(curve(&FIT))
}

/// Points along the curve, as the kernel draws it.
fn drawn(sp: &Spline) -> Vec<Vector3> {
    cad_kernel::curves::eval_spline_3d(sp)
}

#[track_caller]
fn passes_through(sp: &Spline, points: &[[f64; 2]]) {
    let line = drawn(sp);
    for &[x, y] in points {
        let gap = line
            .windows(2)
            .map(|w| {
                let (a, b) = (w[0], w[1]);
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let t = ((x - a.x) * dx + (y - a.y) * dy) / (dx * dx + dy * dy).max(1e-300);
                let t = t.clamp(0., 1.);
                (a.x + t * dx - x).hypot(a.y + t * dy - y)
            })
            .fold(f64::INFINITY, f64::min);
        assert!(gap < 0.05, "({x},{y}) is {gap} off the curve");
    }
}

fn same_curve(a: &Spline, b: &Spline) {
    let (a, b) = (drawn(a), drawn(b));
    assert_eq!(a.len(), b.len());
    for (p, q) in a.iter().zip(&b) {
        assert!((*p - *q).length() < 1e-6, "{p:?} != {q:?}");
    }
}

fn xy(points: &[Vector3]) -> Vec<[f64; 2]> {
    points.iter().map(|p| [p.x, p.y]).collect()
}

#[test]
fn fit_points_move_insert_remove_and_close() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(fit_spline()));
        let src = save(dir.path(), doc, format);
        let had_controls = !spline(&read(&src), h).control_points.is_empty();
        assert_eq!(had_controls, format.0 == "dxf");

        let (out, _) = edit(
            &src,
            "points",
            json!([set(
                h,
                json!({"fit_point_edits": [
                {"index": 1, "move": [50, 100]},
                {"index": 2, "remove": true},
                {"index": 3, "insert": [150, -20]}], "fit_tolerance": 0.5})
            )]),
        );
        let s = spline(&read(&out), h);
        let want = [[0., 0.], [50., 100.], [150., -20.], [200., 60.]];
        assert_eq!(xy(&s.fit_points), want);
        assert_eq!(s.fit_tolerance, 0.5);
        assert_eq!(!s.control_points.is_empty(), had_controls);
        passes_through(&s, &want);
        if had_controls {
            // As AutoCAD stores it: two more control points than fit points, simple knots.
            assert_eq!(s.control_points.len(), 6);
            assert_eq!(s.knots.len(), 10);
            let mut fit_only = s.clone();
            fit_only.control_points.clear();
            fit_only.knots.clear();
            same_curve(&s, &fit_only);
        }

        let (closed, _) = edit(&out, "closed", json!([set(h, json!({"closed": true}))]));
        let s = spline(&read(&closed), h);
        assert!(s.flags.closed);
        if had_controls {
            let mut fit_only = s.clone();
            fit_only.control_points.clear();
            fit_only.knots.clear();
            // Sampled differently when closed; every sample of one lies on the other.
            passes_through(&s, &xy(&drawn(&fit_only)));
        }
        assert_eq!(s.fit_points.len(), 5);
        assert_eq!(s.fit_points.first(), s.fit_points.last());
        passes_through(&s, &want);
        // Numbers do not count the repeated point; point 0 takes its repeat along.
        let (moved, _) = edit(
            &closed,
            "moved",
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 0, "move": [-10, -10]}]})
            )]),
        );
        let s = spline(&read(&moved), h);
        assert_eq!(xy(&s.fit_points)[0], [-10., -10.]);
        assert_eq!(xy(&s.fit_points)[4], [-10., -10.]);
        refused(
            &closed,
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 4, "remove": true}]})
            )]),
            "no point number 4",
        );
        let (open, _) = edit(&closed, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&open), h);
        assert!(!s.flags.closed);
        assert_eq!(xy(&s.fit_points), want);
        let (back, _) = edit(&out, "reversed", json!([set(h, json!({"reverse": true}))]));
        let mut reversed = want;
        reversed.reverse();
        assert_eq!(xy(&spline(&read(&back), h).fit_points), reversed);
    }
}

#[test]
fn control_points_drop_the_fit_data() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(fit_spline()));
        let src = save(dir.path(), doc, format);
        let (out, report) = edit(
            &src,
            "cv",
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 2, "move": [40, 140]}]})
            )]),
        );
        assert_eq!(report["changes"][0]["fit_data_dropped"], true);
        let s = spline(&read(&out), h);
        assert!(s.fit_points.is_empty());
        assert_eq!(s.control_points.len(), 6);
        assert_eq!(xy(&s.control_points)[2], [40., 140.]);
        assert_eq!(s.knots.len(), 10);
        assert!(s.knots.windows(2).all(|k| k[0] <= k[1]));
        refused(
            &out,
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 0, "move": [1, 1]}]})
            )]),
            "no fit data",
        );
    }
}

#[test]
fn control_points_and_weights_move_and_direction_reverses() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(control_spline()));
        let src = save(dir.path(), doc, format);
        let (out, _) = edit(
            &src,
            "cv",
            json!([set(
                h,
                json!({"control_point_edits": [
                {"index": 1, "move": [20, 90]}, {"index": 3, "weight": 4}]})
            )]),
        );
        let s = spline(&read(&out), h);
        assert_eq!(xy(&s.control_points)[1], [20., 90.]);
        assert_eq!(s.weights, [1., 1., 1., 4., 1., 1.]);
        assert!(s.flags.rational);
        let (back, _) = edit(&out, "reversed", json!([set(h, json!({"reverse": true}))]));
        let r = spline(&read(&back), h);
        assert_eq!(r.weights, [1., 1., 4., 1., 1., 1.]);
        assert_eq!(r.control_points[0], s.control_points[5]);
        let mut line = drawn(&r);
        line.reverse();
        assert!((line[0] - drawn(&s)[0]).length() < 1e-9);
        // All weights back to 1 is a non-rational spline again.
        let (plain, _) = edit(
            &out,
            "plain",
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 3, "weight": 1}]})
            )]),
        );
        let s = spline(&read(&plain), h);
        assert!(!s.flags.rational && s.weights.is_empty());
    }
}

#[test]
fn a_control_spline_closes_smoothly_and_opens_to_the_same_points() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(control_spline()));
        let src = save(dir.path(), doc, format);
        let (closed, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        let s = spline(&read(&closed), h);
        assert!(s.flags.closed);
        let line = drawn(&s);
        assert!((line[0] - line[line.len() - 1]).length() < 1e-9);
        assert_eq!(s.control_points.len(), CVS.len() + 3);
        let (open, _) = edit(&closed, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&open), h);
        assert!(!s.flags.closed);
        for (p, q) in xy(&s.control_points).iter().zip(CVS) {
            assert!(
                (p[0] - q[0]).abs() < 1e-9 && (p[1] - q[1]).abs() < 1e-9,
                "{p:?}"
            );
        }
        same_curve(&s, &spline(&read(&src), h));
        // Moving an end of the closed spline moves both, so it stays closed.
        let (moved, _) = edit(
            &closed,
            "moved",
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 0, "move": [5, 5]}]})
            )]),
        );
        let s = spline(&read(&moved), h);
        assert_eq!(s.control_points.first(), s.control_points.last());
    }
}

/// `add` two outlines with associative hatches and return them with their boundaries.
fn hatched(dir: &Path, ext: &str) -> (PathBuf, Handle, Handle) {
    let spec = dir.join("create.json");
    let outline = json!({"type": "polyline", "layer": "0", "closed": true, "id": "outline",
        "points": [[0, 0], [100, 0], [100, 100], [0, 100]]});
    let hatch = json!({"type": "hatch", "layer": "0", "associative": true, "pattern": "ANSI31",
        "refs": ["outline"]});
    std::fs::write(
        &spec,
        json!({"units": "mm", "entities": [outline, hatch]}).to_string(),
    )
    .unwrap();
    let out = dir.join(format!("hatched.{ext}"));
    ok(cli(&[
        "annotate",
        "--create",
        spec.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--json",
    ]));
    let doc = read(&out);
    let find = |want: &str| {
        doc.entities()
            .find(|e| e.as_entity().entity_type() == want)
            .unwrap()
            .common()
            .handle
    };
    (out.clone(), find("LWPOLYLINE"), find("HATCH"))
}

fn hatch_of(doc: &CadDocument, h: Handle) -> acadrust::entities::Hatch {
    match doc.get_entity(h) {
        Some(EntityType::Hatch(x)) => x.as_ref().clone(),
        other => panic!("expected HATCH, got {other:?}"),
    }
}

#[test]
fn an_associative_hatch_follows_or_is_reported() {
    for ext in ["dwg", "dxf"] {
        let dir = tempfile::tempdir().unwrap();
        let (src, outline, hatch) = hatched(dir.path(), ext);
        // Widths do not move the boundary.
        let (out, report) = edit(
            &src,
            "wide",
            json!([set(outline, json!({"constant_width": 2}))]),
        );
        assert_eq!(report["degraded_reasons"], json!([]));
        assert!(hatch_of(&read(&out), hatch).is_associative);

        // A moved vertex: the hatch follows it.
        let (out, report) = edit(
            &src,
            "moved",
            json!([set(
                outline,
                json!({"vertex_edits": [{"index": 2, "move": [150, 120]}]})
            )]),
        );
        assert_eq!(report["associations_updated"], true, "{report}");
        let h = hatch_of(&read(&out), hatch);
        assert!(h.is_associative);
        assert_eq!(h.paths[0].boundary_handles, [outline]);
        assert!((h.area().unwrap() - 13500.).abs() < 1e-6, "{:?}", h.area());
    }
}

#[test]
fn a_dimension_link_is_kept_or_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let line = LwPolyline::from_points(vec![Vector2::new(0., 0.), Vector2::new(100., 0.)]);
    let line = doc.add_entity(EntityType::LwPolyline(line)).unwrap();
    // Link the dimension to a helper LINE, then hand the link over to the polyline.
    let (a, b) = (Vector3::ZERO, Vector3::new(100., 0., 0.));
    let helper = doc
        .add_entity(EntityType::Line(acadrust::Line::from_points(a, b)))
        .unwrap();
    let mut dim = DimensionAligned::new(a, b);
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    let id = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    doc.build_dimension_block(id).unwrap();
    doc.associate_dimension_point(id, 0, helper, DimensionOsnap::Start)
        .unwrap();
    doc.associate_dimension_point(id, 1, helper, DimensionOsnap::End)
        .unwrap();
    let assoc = doc.get_entity(helper).unwrap().common().reactors[0];
    let Some(ObjectType::Associative(object)) = doc.objects.get_mut(&assoc) else {
        panic!("DIMASSOC")
    };
    let AssociativeData::DimensionAssociation(data) = &mut object.data else {
        panic!("DIMASSOC")
    };
    for reference in data.references.iter_mut().flatten() {
        reference.xrefs = vec![line];
        reference.main_gs_marker = 1;
    }
    doc.remove_entity(helper).unwrap();
    doc.get_entity_mut(line)
        .unwrap()
        .common_mut()
        .reactors
        .push(assoc);
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let links = |doc: &CadDocument| {
        doc.objects
            .values()
            .filter(|o| matches!(o, ObjectType::Associative(_)))
            .count()
    };
    assert_eq!(links(&read(&src)), 1);
    let move_end = json!([set(
        line,
        json!({"vertex_edits": [{"index": 1, "move": [150, 0]}]})
    )]);
    refused_with(&src, move_end.clone(), "reactor", true);
    let (out, report) = edit(&src, "detached", move_end);
    assert_eq!(
        report["degraded_reasons"],
        json!(["association_detached_fallback(1)"])
    );
    assert_eq!(links(&read(&out)), 0);
    let (out, report) = edit(
        &src,
        "wide",
        json!([set(line, json!({"constant_width": 2}))]),
    );
    assert_eq!(report["degraded_reasons"], json!([]));
    assert_eq!(links(&read(&out)), 1);
}

#[test]
fn bad_requests_leave_the_drawing_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let p = doc.add_entity(EntityType::LwPolyline(path())).unwrap();
    let s = doc
        .add_entity(EntityType::Spline(control_spline()))
        .unwrap();
    let f = doc.add_entity(EntityType::Spline(fit_spline())).unwrap();
    let line = doc
        .add_entity(EntityType::Line(acadrust::Line::from_points(
            Vector3::ZERO,
            Vector3::UNIT_X,
        )))
        .unwrap();
    let mut smoothed = Polyline2D::new();
    smoothed.flags = acadrust::entities::PolylineFlags::from_bits(4);
    for x in [0., 10., 20.] {
        let mut v = Vertex2D::new(Vector3::new(x, x, 0.));
        v.handle = doc.allocate_handle();
        smoothed.vertices.push(v);
    }
    smoothed.seqend_handle = Some(doc.allocate_handle());
    let smoothed = doc.add_entity(EntityType::Polyline2D(smoothed)).unwrap();
    let mut locked = acadrust::tables::Layer::new("locked");
    locked.flags.locked = true;
    locked.handle = doc.allocate_handle();
    doc.layers.add(locked).unwrap();
    let mut on_locked = path();
    on_locked.common.layer = "locked".into();
    let on_locked = doc.add_entity(EntityType::LwPolyline(on_locked)).unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let vertex = |fields: Value| json!([set(p, json!({"vertex_edits": [fields]}))]);
    let cases = [
        (
            vertex(json!({"index": 4, "move": [1, 1]})),
            "no point number 4",
        ),
        (vertex(json!({"index": 1, "move": [0, 0]})), "zero length"),
        (
            vertex(json!({"index": 2, "insert": [120, 50]})),
            "arc segment",
        ),
        (
            vertex(json!({"index": 2, "insert": [120, 50], "bulge": 0})),
            "arc segment",
        ),
        (vertex(json!({"index": 3, "bulge": 1})), "starts no segment"),
        (vertex(json!({"index": 1, "move": [null, 0]})), "null"),
        (vertex(json!({"index": 1, "move": [1e308, 0]})), "invalid"),
        (vertex(json!({"index": 1})), "changes nothing"),
        (
            vertex(json!({"index": 1, "remove": true, "bulge": 1})),
            "no other change",
        ),
        (vertex(json!({"index": 1, "width": [-1, 0]})), "widths"),
        (vertex(json!({"index": 1, "tangent": 1})), "unknown field"),
        (
            json!([set(
                p,
                json!({"vertex_edits": [
                {"index": 0, "remove": true}, {"index": 1, "remove": true},
                {"index": 2, "remove": true}]})
            )]),
            "too few vertices",
        ),
        (json!([set(p, json!({"constant_width": null}))]), "null"),
        (json!([set(p, json!({"smooth": true}))]), "not supported"),
        (
            json!([set(s, json!({"to_polyline": true, "precision": 10}))]),
            "not supported",
        ),
        (
            json!([set(p, json!({"closed": true, "from": [0, 0]}))]),
            "unknown field",
        ),
        (
            json!([set(
                p,
                json!({"closed": true, "expected_old": {"value": "x"}})
            )]),
            "expected_old",
        ),
        (json!([set(p, json!({"fit_tolerance": 1}))]), "do not apply"),
        (
            json!([set(s, json!({"constant_width": 1}))]),
            "do not apply",
        ),
        (json!([set(line, json!({"closed": true}))]), "require"),
        (json!([set(s, json!({"fit_tolerance": 1}))]), "no fit data"),
        (
            json!([set(f, json!({"fit_tolerance": -1}))]),
            "fit_tolerance",
        ),
        (
            json!([set(
                f,
                json!({"fit_point_edits": [{"index": 1, "move": [0, 0]}]})
            )]),
            "same place",
        ),
        (
            json!([set(
                f,
                json!({"fit_point_edits": [{"index": 3, "move": [0, 0]}]})
            )]),
            "set closed instead",
        ),
        (
            json!([set(
                f,
                json!({"fit_point_edits": [
                {"index": 0, "remove": true}, {"index": 1, "remove": true},
                {"index": 2, "remove": true}]})
            )]),
            "fit points",
        ),
        (
            json!([set(
                s,
                json!({"control_point_edits": [{"index": 1, "weight": 0}]})
            )]),
            "weights",
        ),
        (
            json!([set(
                s,
                json!({"control_point_edits": [{"index": 6, "weight": 2}]})
            )]),
            "no control point number 6",
        ),
        (
            json!([set(smoothed, json!({"closed": true}))]),
            "spline-fit",
        ),
        (json!([set(on_locked, json!({"closed": true}))]), "locked"),
        // A good operation does not get through beside a bad one.
        (
            json!([
                set(p, json!({"closed": true})),
                set(s, json!({"reverse": 1}))
            ]),
            "invalid type",
        ),
    ];
    for (operations, why) in cases {
        refused(&src, operations, why);
    }
}

#[test]
fn the_script_engine_offers_the_same_edit() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::LwPolyline(path()));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let out = dir.path().join("script.dwg");
    let code = format!(
        "const tx = cad.open({src:?}).beginEdit();\
         tx.set({id:?}, {{closed: true, vertex_edits: [{{index: 0, move: [-5, 0]}}]}});\
         tx.commit({out:?});",
        src = src.to_str().unwrap(),
        out = out.to_str().unwrap(),
        id = hex(h),
    );
    let script = dir.path().join("edit.js");
    std::fs::write(&script, code).unwrap();
    let result = cli(&[
        "eval",
        "--file",
        script.to_str().unwrap(),
        "--workspace",
        dir.path().to_str().unwrap(),
        "--json",
    ]);
    assert!(
        result.status.success(),
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let p = light(&read(&out), h);
    assert!(p.is_closed);
    assert_eq!(p.vertices[0].location.x, -5.);
}

/// A fit spline whose stored curve is not the one that its fit points give: other controls,
/// uneven knots and a weight.
fn foreign_fit_spline(degree: i32) -> Spline {
    let mut sp = Spline::from_control_points(degree, curve(&CVS));
    let p = usize::try_from(degree).unwrap();
    let inner = CVS.len() - p - 1;
    sp.knots = vec![0.0; p + 1];
    sp.knots.extend((1..=inner).map(|i| (i * i) as f64));
    let end = ((inner + 1) * (inner + 1)) as f64;
    sp.knots.extend(std::iter::repeat_n(end, p + 1));
    sp.weights = vec![1., 2., 1., 1., 3., 1.];
    sp.flags.rational = true;
    sp.fit_points = curve(&FIT);
    sp
}

const DXF: (&str, DxfVersion) = ("dxf", DxfVersion::AC1032);

fn degraded(report: &Value) -> String {
    report["degraded_reasons"].to_string()
}

#[track_caller]
fn same_stored_curve(a: &Spline, b: &Spline) {
    assert_eq!(a.control_points, b.control_points);
    assert_eq!(a.knots, b.knots);
    assert_eq!(a.weights, b.weights);
    assert_eq!(a.degree, b.degree);
}

#[test]
fn reverse_of_a_fit_spline_turns_the_stored_curve_round_exactly() {
    for degree in [2, 3] {
        let dir = tempfile::tempdir().unwrap();
        let mut sp = foreign_fit_spline(degree);
        sp.begin_tangent = Vector3::UNIT_X;
        sp.end_tangent = Vector3::UNIT_Y;
        let (doc, h) = one(EntityType::Spline(sp));
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        assert_eq!(before.fit_points.len(), FIT.len());
        let (out, report) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
        let s = spline(&read(&out), h);
        let turned: Vec<Vector3> = before.control_points.iter().rev().copied().collect();
        assert_eq!(s.control_points, turned);
        let weights: Vec<f64> = before.weights.iter().rev().copied().collect();
        assert_eq!(s.weights, weights);
        let end = before.knots[before.knots.len() - 1];
        let knots: Vec<f64> = before.knots.iter().rev().map(|k| end - k).collect();
        assert_eq!(s.knots, knots);
        assert_eq!(xy(&s.fit_points), [FIT[3], FIT[2], FIT[1], FIT[0]]);
        assert_eq!(s.begin_tangent, Vector3::UNIT_Y * -1.0);
        assert_eq!(s.end_tangent, Vector3::UNIT_X * -1.0);
        assert_eq!(degraded(&report), "[]");
        // Requests that need no new curve leave the stored one as it is.
        for (name, fields) in [
            ("tolerance", json!({"fit_tolerance": 0.5})),
            ("already", json!({"closed": false})),
            (
                "same",
                json!({"fit_point_edits": [{"index": 1, "move": [50, 80]}]}),
            ),
        ] {
            let (out, report) = edit(&src, name, json!([set(h, fields)]));
            same_stored_curve(&spline(&read(&out), h), &before);
            assert_eq!(degraded(&report), "[]", "{name}");
        }
    }
}

#[test]
fn a_refit_that_replaces_another_stored_curve_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::Spline(foreign_fit_spline(3)));
    let src = save(dir.path(), doc, DXF);
    let moved = json!([set(
        h,
        json!({"fit_point_edits": [{"index": 1, "move": [50, 90]}]})
    )]);
    let (out, report) = edit(&src, "moved", moved.clone());
    assert!(
        degraded(&report).contains("spline_refit_replaced_stored_curve"),
        "{report}"
    );
    refused_with(&src, moved, "spline_refit_replaced_stored_curve", true);
    // What this edit wrote is the curve of its fit points, so the next edit loses nothing.
    let again = json!([set(
        h,
        json!({"fit_point_edits": [{"index": 1, "move": [50, 80]}]})
    )]);
    let (_, report) = edit(&out, "again", again);
    assert_eq!(degraded(&report), "[]");
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(fit_spline()));
        let src = save(dir.path(), doc, format);
        let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        assert_eq!(degraded(&report), "[]", "{format:?}");
        let (_, report) = edit(&out, "open", json!([set(h, json!({"closed": false}))]));
        assert_eq!(degraded(&report), "[]", "{format:?}");
    }
}

/// A closed cubic as some programs store it: the first three control points again at the end.
fn wrapped(steps: [f64; 4]) -> Spline {
    wrapped_at(steps, (1., 0.))
}

/// `wrapped` at a scale and an offset from the origin.
fn wrapped_at(steps: [f64; 4], extreme: (f64, f64)) -> Spline {
    let square = [[0., 0.], [100., 0.], [100., 100.], [0., 100.]];
    let mut sp = Spline::from_control_points(3, placed(&square, extreme));
    let first = sp.control_points[..3].to_vec();
    sp.control_points.extend(first);
    let mut knot = -3.0;
    sp.knots = (0..11)
        .map(|i| {
            let here = knot;
            knot += steps[(i + 1) % 4];
            here
        })
        .collect();
    sp.flags.closed = true;
    sp.flags.periodic = true;
    sp
}

#[test]
fn a_wrapped_periodic_spline_opens_for_real_or_is_refused() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(wrapped([1.; 4])));
        let src = save(dir.path(), doc, format);
        let line = drawn(&spline(&read(&src), h));
        assert!((line[0] - line[line.len() - 1]).length() < 1e-9);
        let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&out), h);
        assert!(!s.flags.closed && !s.flags.periodic);
        let line = drawn(&s);
        assert!((line[0] - line[line.len() - 1]).length() > 1.0);
        assert_eq!(s.control_points.len(), 4);
    }
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::Spline(wrapped([1., 1., 2., 1.])));
    let src = save(dir.path(), doc, DXF);
    refused(
        &src,
        json!([set(h, json!({"closed": false}))]),
        "still meet",
    );
}

/// Whether the drawn curve ends where it starts.
fn ends_meet(sp: &Spline) -> bool {
    let line = drawn(sp);
    (line[0] - line[line.len() - 1]).length() < 1e-9
}

#[test]
fn a_control_point_that_a_wrapped_spline_stores_twice_moves_with_its_copy() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(wrapped([1.; 4])));
        let src = save(dir.path(), doc, format);
        let edits = |index: usize| {
            json!([set(
                h,
                json!({"control_point_edits": [{"index": index, "move": [-20, -20], "weight": 2}]})
            )])
        };
        // Seven stored points, four of the curve: 0, 1 and 2 are stored again as 4, 5 and 6.
        let cases = [
            (0, Some(4)),
            (2, Some(6)),
            (4, Some(0)),
            (6, Some(2)),
            (3, None),
        ];
        for (index, copy) in cases {
            let (out, report) = edit(&src, &format!("cv{index}"), edits(index));
            assert_eq!(degraded(&report), "[]", "{format:?} {index}");
            let s = spline(&read(&out), h);
            assert_eq!(s.control_points.len(), 7);
            assert_eq!(xy(&s.control_points)[index], [-20., -20.]);
            assert_eq!(s.weights[index], 2.);
            let mut want = spline(&read(&src), h).control_points;
            want[index] = s.control_points[index];
            if let Some(copy) = copy {
                assert_eq!(s.control_points[copy], s.control_points[index]);
                assert_eq!(s.weights[copy], 2.);
                want[copy] = s.control_points[index];
            }
            // Nothing else moved, and the curve is still closed.
            assert_eq!(s.control_points, want);
            assert!(ends_meet(&s), "{format:?} {index}");
            // Still stored the same way, so it opens to the four points of the curve.
            let opened = json!([set(h, json!({"closed": false}))]);
            let (open, _) = edit(&out, &format!("open{index}"), opened);
            let o = spline(&read(&open), h);
            assert_eq!(o.control_points.len(), 4);
            assert_eq!(xy(&o.control_points)[index % 4], [-20., -20.]);
        }
        // A point and its copy are one point: changing both is changing it twice.
        for (a, b) in [(0, 4), (6, 2), (5, 1)] {
            refused_with(
                &src,
                json!([set(
                    h,
                    json!({"control_point_edits": [
                        {"index": a, "move": [-20, -20]}, {"index": b, "move": [-30, -30]}]})
                )]),
                "is changed twice",
                true,
            );
        }
        refused(
            &src,
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 7, "move": [1, 1]}]})
            )]),
            "numbers run from 0 to 6",
        );
    }
}

#[test]
fn a_wrapped_spline_without_closed_flags_counts_as_closed() {
    let mut sp = wrapped([1.; 4]);
    sp.flags.closed = false;
    sp.flags.periodic = false;
    let (doc, h) = one(EntityType::Spline(sp));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, DXF);
    let before = spline(&read(&src), h);
    // Already closed: nothing to do, rather than closing the stored points a second time.
    let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
    assert_eq!(degraded(&report), "[]");
    same_stored_curve(&spline(&read(&out), h), &before);
    let (out, _) = edit(
        &src,
        "cv",
        json!([set(
            h,
            json!({"control_point_edits": [{"index": 1, "move": [50, -20]}]})
        )]),
    );
    let s = spline(&read(&out), h);
    assert_eq!(xy(&s.control_points)[1], [50., -20.]);
    assert_eq!(xy(&s.control_points)[5], [50., -20.]);
    let (open, _) = edit(&out, "open", json!([set(h, json!({"closed": false}))]));
    assert_eq!(spline(&read(&open), h).control_points.len(), 4);
}

#[test]
fn closing_a_control_spline_with_uneven_knots_is_refused() {
    let mut periodic = control_spline();
    periodic.flags.closed = true;
    periodic.flags.periodic = true;
    periodic.knots = vec![0., 1., 5., 6., 7., 8., 9.];
    let (doc, h) = one(EntityType::Spline(periodic));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    refused(
        &src,
        json!([set(h, json!({"closed": false}))]),
        "uneven knots",
    );
    let with = |knots: [f64; 10]| {
        let mut sp = control_spline();
        sp.knots = knots.to_vec();
        one(EntityType::Spline(sp))
    };
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = with([0., 0., 0., 0., 1., 9., 10., 10., 10., 10.]);
    let src = save(dir.path(), doc, DXF);
    refused(
        &src,
        json!([set(h, json!({"closed": true}))]),
        "uneven knots",
    );
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = with([5., 5., 5., 5., 7., 9., 11., 11., 11., 11.]);
    let src = save(dir.path(), doc, DXF);
    let (out, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
    assert!(spline(&read(&out), h).flags.closed);
}

#[test]
fn a_bulge_or_width_for_the_repeated_last_vertex_is_refused_on_close() {
    let mut p = path();
    p.vertices[3].location = Vector2::new(0., 0.);
    let (doc, h) = one(EntityType::LwPolyline(p));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, DXF);
    for fields in [
        json!({"index": 3, "bulge": 1}),
        json!({"index": 3, "width": [1, 1]}),
    ] {
        refused(
            &src,
            json!([set(h, json!({"closed": true, "vertex_edits": [fields]}))]),
            "repeats the first",
        );
    }
}

#[test]
fn an_end_vertex_replaced_keeps_the_end_widths() {
    let mut p = path();
    [p.vertices[2].start_width, p.vertices[2].end_width] = [4., 8.];
    let (doc, h) = one(EntityType::LwPolyline(p));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, DXF);
    let swap = |name: &str, edits: Value| {
        let (out, _) = edit(&src, name, json!([set(h, json!({"vertex_edits": edits}))]));
        rows(&light(&read(&out), h))
    };
    let end = swap(
        "end",
        json!([{"index": 3, "remove": true}, {"index": 4, "insert": [300, 100]}]),
    );
    near(&end[2..3], &[[100., 100., 0., 4., 8.]]);
    let start = swap(
        "start",
        json!([{"index": 0, "remove": true}, {"index": 0, "insert": [-100, 0]}]),
    );
    near(&start[..1], &[[-100., 0., 0., 2., 6.]]);
    // Two new vertices share the taper of the end segment along their length.
    let two = swap(
        "two",
        json!([{"index": 3, "remove": true}, {"index": 3, "insert": [200, 100]},
            {"index": 3, "insert": [300, 100]}]),
    );
    near(
        &two[2..4],
        &[[100., 100., 0., 4., 6.], [200., 100., 0., 6., 8.]],
    );
}

#[test]
fn an_insert_in_a_straight_segment_needs_no_bulge_because_another_is_in_an_arc() {
    let (doc, h) = one(EntityType::LwPolyline(path()));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, DXF);
    let (out, _) = edit(
        &src,
        "both",
        json!([set(
            h,
            json!({"vertex_edits": [{"index": 1, "insert": [50, 0]},
                {"index": 2, "insert": [125, 50], "bulge": 0.2}, {"index": 1, "bulge": 0.2}]})
        )]),
    );
    assert_eq!(light(&read(&out), h).vertices.len(), 6);
}

#[test]
fn an_open_fit_spline_whose_ends_coincide_closes() {
    // A DWG states "closed" by this repeat, so only a DXF can hold the open form.
    for format in FORMATS.into_iter().filter(|f| f.0 == "dxf") {
        let mut sp = fit_spline();
        sp.fit_points.push(sp.fit_points[0]);
        let (doc, h) = one(EntityType::Spline(sp));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, format);
        let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        let s = spline(&read(&out), h);
        assert!(s.flags.closed);
        passes_through(&s, &FIT);
        assert_eq!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{report}"
        );
    }
}

#[test]
fn a_2d_polyline_and_a_spline_keep_normal_xdata_and_draw_order() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let mut record = ExtendedDataRecord::new("ACAD");
        record.add_value(XDataValue::String("kept".into()));
        let mut doc = CadDocument::new();
        let below = doc.add_entity(EntityType::LwPolyline(path())).unwrap();
        let h = heavy_path(&mut doc);
        let mut sp = control_spline();
        sp.normal = Vector3::new(0., 0., -1.);
        sp.common.extended_data.add_record(record.clone());
        let s = doc.add_entity(EntityType::Spline(sp)).unwrap();
        let above = doc.add_entity(EntityType::LwPolyline(path())).unwrap();
        if let Some(EntityType::Polyline2D(p)) = doc.get_entity_mut(h) {
            p.normal = Vector3::new(0., 0., -1.);
            p.elevation = 7.;
            p.thickness = 3.;
            p.common.extended_data.add_record(record);
        }
        let src = save(dir.path(), doc, format);
        let source = read(&src);
        let (out, _) = edit(
            &src,
            "both",
            json!([
                set(h, json!({"vertex_edits": [{"index": 0, "move": [-10, 0]}]})),
                set(s, json!({"reverse": true}))
            ]),
        );
        let saved = read(&out);
        let (p, q) = (heavy(&saved, h), heavy(&source, h));
        assert_eq!(
            (p.normal, p.elevation, p.thickness),
            (q.normal, q.elevation, q.thickness)
        );
        assert_eq!(p.common.extended_data, q.common.extended_data);
        assert_eq!(p.vertices[0].location.x, -10.);
        let (a, b) = (spline(&saved, s), spline(&source, s));
        assert_eq!(a.normal, b.normal);
        assert_eq!(a.common.extended_data, b.common.extended_data);
        let order = |doc: &CadDocument| -> Vec<Handle> {
            doc.entities()
                .map(|e| e.common().handle)
                .filter(|x| [below, h, s, above].contains(x))
                .collect()
        };
        assert_eq!(order(&saved), order(&source));
    }
}

#[test]
fn objects_in_blocks_and_on_locked_layers_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let mut locked = acadrust::tables::Layer::new("locked");
    locked.flags.locked = true;
    locked.handle = doc.allocate_handle();
    doc.layers.add(locked).unwrap();
    let mut sp = control_spline();
    sp.common.layer = "locked".into();
    let on_locked = doc.add_entity(EntityType::Spline(sp)).unwrap();
    let mut block = acadrust::tables::BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut inner = path();
    inner.common.owner_handle = owner;
    let inner = doc.add_entity(EntityType::LwPolyline(inner)).unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    assert!(read(&src).get_entity(inner).is_some());
    refused(
        &src,
        json!([set(on_locked, json!({"reverse": true}))]),
        "locked",
    );
    refused(
        &src,
        json!([set(inner, json!({"reverse": true}))]),
        "top-level",
    );
}

#[test]
fn not_a_number_from_the_script_engine_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::LwPolyline(path()));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let original = std::fs::read(&src).unwrap();
    for fields in [
        "{vertex_edits: [{index: 0, move: [NaN, 0]}]}",
        "{vertex_edits: [{index: 0, bulge: Infinity}]}",
        "{constant_width: NaN}",
    ] {
        let out = dir.path().join("script.dwg");
        let code = format!(
            "const tx = cad.open({src:?}).beginEdit();tx.set({id:?}, {fields});tx.commit({out:?});",
            src = src.to_str().unwrap(),
            out = out.to_str().unwrap(),
            id = hex(h),
        );
        let script = dir.path().join("edit.js");
        std::fs::write(&script, code).unwrap();
        let result = cli(&[
            "eval",
            "--file",
            script.to_str().unwrap(),
            "--workspace",
            dir.path().to_str().unwrap(),
            "--json",
        ]);
        let said = String::from_utf8_lossy(&result.stdout).into_owned()
            + &String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && said.contains("non-finite number"),
            "{fields}: {said}"
        );
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), original);
    }
}

/// Scales and offsets at the ends of what drawings hold: a curve at the size of units, the same
/// curve 1e8 units from the origin (map coordinates) and a curve a million times smaller.
const EXTREMES: [(f64, f64); 3] = [(1., 0.), (1., 1e8), (1e-6, 0.)];

fn at([x, y]: [f64; 2], (scale, offset): (f64, f64)) -> [f64; 2] {
    [x * scale + offset, y * scale + offset]
}

fn placed(points: &[[f64; 2]], extreme: (f64, f64)) -> Vec<Vector3> {
    points
        .iter()
        .map(|&p| {
            let [x, y] = at(p, extreme);
            Vector3::new(x, y, 0.)
        })
        .collect()
}

/// `x`, not negative, `n` units in the last place further from 0: what writing it again in
/// another program can change.
fn ulps(x: f64, n: u64) -> f64 {
    assert!(x >= 0.);
    f64::from_bits(x.to_bits() + n)
}

/// A closed loop of control points whose last point is the first one, up to `seam`.
fn joined_loop(extreme: (f64, f64), seam: impl Fn(f64) -> f64) -> Spline {
    let points = [[10., 0.], [60., 50.], [10., 100.], [-40., 50.], [10., 0.]];
    let mut controls = placed(&points, extreme);
    controls[4].x = seam(controls[4].x);
    let mut sp = Spline::from_control_points(3, controls);
    sp.flags.closed = true;
    sp
}

fn move_control(h: Handle, index: usize, to: [f64; 2]) -> Value {
    json!([set(
        h,
        json!({"control_point_edits": [{"index": index, "move": to}]})
    )])
}

#[test]
fn a_seam_that_differs_by_round_off_moves_as_one_point_at_any_size_and_place() {
    for extreme in EXTREMES {
        for format in FORMATS {
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(joined_loop(extreme, |x| ulps(x, 3))));
            let src = save(dir.path(), doc, format);
            let before = spline(&read(&src), h);
            let case = format!("{format:?} {extreme:?}");
            assert_ne!(before.control_points[0], before.control_points[4], "{case}");
            let to = at([-20., -20.], extreme);
            for (index, copy) in [(0, 4), (4, 0)] {
                let (out, report) = edit(&src, &format!("cv{index}"), move_control(h, index, to));
                assert_eq!(degraded(&report), "[]", "{case} {index}");
                let s = spline(&read(&out), h);
                assert!(s.flags.closed, "{case} {index}");
                assert_eq!(xy(&s.control_points)[index], to, "{case} {index}");
                // Both ends move: the curve is still closed, exactly.
                assert_eq!(
                    s.control_points[copy], s.control_points[index],
                    "{case} {index}"
                );
                assert_eq!(
                    s.control_points[1..4],
                    before.control_points[1..4],
                    "{case}"
                );
            }
            refused_with(
                &src,
                json!([set(
                    h,
                    json!({"control_point_edits": [
                        {"index": 0, "move": to}, {"index": 4, "move": at([-30., -30.], extreme)}]})
                )]),
                "is changed twice",
                true,
            );
            refused(
                &src,
                json!([set(h, json!({"closed": false}))]),
                "still meet",
            );
        }
    }
}

#[test]
fn ends_apart_by_more_than_round_off_are_two_points_and_open_at_any_size_and_place() {
    for extreme in EXTREMES {
        // A millionth of the size of the curve: far less than the old tolerance at 1e8 from
        // the origin (0.1) and at a millionth of the size (1e-9), far more than round-off.
        let gap = 1e-6 * 100. * extreme.0;
        for format in FORMATS {
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(joined_loop(extreme, |x| x + gap)));
            let src = save(dir.path(), doc, format);
            let before = spline(&read(&src), h);
            let case = format!("{format:?} {extreme:?}");
            let to = at([-20., -20.], extreme);
            let (out, _) = edit(&src, "cv0", move_control(h, 0, to));
            let s = spline(&read(&out), h);
            assert_eq!(xy(&s.control_points)[0], to, "{case}");
            assert_eq!(s.control_points[4], before.control_points[4], "{case}");
            let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
            let s = spline(&read(&out), h);
            assert!(!s.flags.closed && !s.flags.periodic, "{case}");
            assert_eq!(s.control_points, before.control_points, "{case}");
        }
    }
}

#[test]
fn a_wrapped_copy_is_judged_at_the_size_of_the_curve_not_its_place() {
    for extreme in EXTREMES {
        let to = at([-20., -20.], extreme);
        // Point 1 is stored again as 5: a copy off by round-off is still the copy.
        let mut sp = wrapped_at([1.; 4], extreme);
        sp.control_points[5].x = ulps(sp.control_points[5].x, 3);
        let (doc, h) = one(EntityType::Spline(sp));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let (out, _) = edit(&src, "copy", move_control(h, 1, to));
        let s = spline(&read(&out), h);
        assert_eq!(s.control_points[5], s.control_points[1], "{extreme:?}");
        // Off by a millionth of the size of the curve, it is another point.
        let mut sp = wrapped_at([1.; 4], extreme);
        sp.control_points[5].x += 1e-6 * 100. * extreme.0;
        let before = sp.control_points[5];
        let (doc, h) = one(EntityType::Spline(sp));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let (out, _) = edit(&src, "other", move_control(h, 1, to));
        let s = spline(&read(&out), h);
        assert_eq!(xy(&s.control_points)[1], to, "{extreme:?}");
        assert_eq!(s.control_points[5], before, "{extreme:?}");
    }
}

#[test]
fn a_refit_reports_a_stored_curve_a_little_off_at_any_size_and_place() {
    for extreme in EXTREMES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Spline::from_fit_points(placed(
            &FIT, extreme,
        ))));
        let src = save(dir.path(), doc, DXF);
        let move_fit = |h: Handle, to: [f64; 2]| {
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 1, "move": at(to, extreme)}]})
            )])
        };
        // What this edit writes is the curve of its fit points.
        let (out, _) = edit(&src, "refit", move_fit(h, [50., 90.]));
        let own = spline(&read(&out), h);
        assert_eq!(own.control_points.len(), FIT.len() + 2, "{extreme:?}");
        // A millionth of the size of the curve: missed by the old tolerance at 1e8 from the
        // origin and at a millionth of the size, far more than round-off.
        let nudge = 1e-6 * 200. * extreme.0;
        for by in [0., nudge] {
            let mut sp = own.clone();
            sp.control_points[2].y += by;
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(sp));
            let src = save(dir.path(), doc, DXF);
            let back = move_fit(h, [50., 80.]);
            let (_, report) = edit(&src, "back", back.clone());
            if by == 0. {
                assert_eq!(degraded(&report), "[]", "{extreme:?}");
            } else {
                assert!(
                    degraded(&report).contains("spline_refit_replaced_stored_curve"),
                    "{extreme:?} {report}"
                );
                refused_with(&src, back, "spline_refit_replaced_stored_curve", true);
            }
        }
    }
}

#[test]
fn fit_ends_that_differ_by_round_off_are_one_point_at_any_size_and_place() {
    let loop_points = [[10., 10.], [50., 80.], [120., 10.], [200., 60.]];
    for extreme in EXTREMES {
        // The first fit point again at the end, up to round-off.
        let mut fit = placed(&loop_points, extreme);
        fit.push(Vector3::new(ulps(fit[0].x, 3), fit[0].y, 0.));
        // Open, it closes without the repeat.
        let (doc, h) = one(EntityType::Spline(Spline::from_fit_points(fit.clone())));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        assert_ne!(before.fit_points[0], before.fit_points[4], "{extreme:?}");
        let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        assert_eq!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{extreme:?} {report}"
        );
        let s = spline(&read(&out), h);
        assert!(s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 5, "{extreme:?}");
        assert_eq!(s.fit_points[4], s.fit_points[0], "{extreme:?}");
        // Open and asked for another edit, it is refused rather than left with no length
        // between its ends.
        refused(
            &src,
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 1, "move": at([50., 90.], extreme)}]})
            )]),
            "cannot end where it starts",
        );
        // Closed, the last point is the repeat: an edit of point 0 moves both ends, and no
        // second point is left next to the first.
        let mut closed = Spline::from_fit_points(fit);
        closed.flags.closed = true;
        let (doc, h) = one(EntityType::Spline(closed));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        assert_ne!(
            spline(&read(&src), h).fit_points[0],
            spline(&read(&src), h).fit_points[4]
        );
        let to = at([0., 0.], extreme);
        let (out, _) = edit(
            &src,
            "moved",
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 0, "move": to}]})
            )]),
        );
        let s = spline(&read(&out), h);
        assert!(s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 5, "{extreme:?}");
        assert_eq!(xy(&s.fit_points)[0], to, "{extreme:?}");
        assert_eq!(s.fit_points[4], s.fit_points[0], "{extreme:?}");
    }
}

/// An open square whose last vertex is at the place of the first one, up to `last`.
fn back_to_start(extreme: (f64, f64), last: impl Fn(f64) -> f64) -> LwPolyline {
    let square = [[10., 10.], [110., 10.], [110., 110.], [10., 10.]];
    let mut points = square.map(|p| at(p, extreme));
    points[3][0] = last(points[3][0]);
    LwPolyline::from_points(points.map(|[x, y]| Vector2::new(x, y)).to_vec())
}

#[test]
fn a_last_vertex_that_repeats_the_first_up_to_round_off_goes_away_on_close_at_any_size_and_place() {
    for extreme in EXTREMES {
        for format in FORMATS {
            let case = format!("{format:?} {extreme:?}");
            let dir = tempfile::tempdir().unwrap();
            let p = back_to_start(extreme, |x| ulps(x, 3));
            let (doc, h) = one(EntityType::LwPolyline(p));
            let src = save(dir.path(), doc, format);
            let before = light(&read(&src), h);
            assert_ne!(
                before.vertices[3].location, before.vertices[0].location,
                "{case}"
            );
            let (closed, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
            assert_eq!(
                report["changes"][0]["removed_closing_vertex"], true,
                "{case} {report}"
            );
            // Closed through the first vertex: no segment is left between the two copies.
            let p = light(&read(&closed), h);
            assert!(p.is_closed, "{case}");
            assert_eq!(rows(&p), rows(&before)[..3].to_vec(), "{case}");
            refused(
                &src,
                json!([set(
                    h,
                    json!({"closed": true, "vertex_edits": [{"index": 3, "bulge": 1}]})
                )]),
                "repeats the first",
            );
        }
    }
}

#[test]
fn a_last_vertex_apart_from_the_first_by_more_than_round_off_stays_on_close_at_any_size_and_place()
{
    for extreme in EXTREMES {
        // A millionth of the size of the polyline: far more than round-off, so a real segment.
        let gap = 1e-6 * 100. * extreme.0;
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::LwPolyline(back_to_start(extreme, |x| x + gap)));
        let src = save(dir.path(), doc, DXF);
        let before = light(&read(&src), h);
        let (closed, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        assert_ne!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{extreme:?} {report}"
        );
        let p = light(&read(&closed), h);
        assert!(p.is_closed, "{extreme:?}");
        assert_eq!(rows(&p), rows(&before), "{extreme:?}");
    }
}

#[test]
fn a_point_moved_far_away_leaves_the_rest_judged_at_its_own_size_at_any_size_and_place() {
    let route = [[10., 10.], [110., 10.], [110., 110.], [10., 10.]];
    let loop_points = [[10., 10.], [50., 80.], [120., 10.], [200., 60.]];
    for extreme in EXTREMES {
        let (scale, offset) = extreme;
        // A millionth of the size of the object: a real gap, far more than round-off, though
        // far less than a billionth of the size the far move gives it.
        let gap = 1e-6 * 100. * scale;
        let far = [1e6 * scale + offset, 10. * scale + offset];
        // A polyline back near its start: the last vertex stays a vertex on close.
        let mut points = route.map(|p| at(p, extreme));
        points[3][0] += gap;
        let p = LwPolyline::from_points(points.map(|[x, y]| Vector2::new(x, y)).to_vec());
        let (doc, h) = one(EntityType::LwPolyline(p));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let (out, report) = edit(
            &src,
            "closed",
            json!([set(
                h,
                json!({"closed": true, "vertex_edits": [{"index": 1, "move": far}]})
            )]),
        );
        assert_ne!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{extreme:?} {report}"
        );
        let p = light(&read(&out), h);
        assert!(p.is_closed, "{extreme:?}");
        assert_eq!(p.vertices.len(), 4, "{extreme:?}");
        assert_eq!(
            p.vertices[3].location,
            Vector2::new(points[3][0], points[3][1])
        );
        // A fit spline whose last point is near its first one.
        let mut fit = placed(&loop_points, extreme);
        fit.push(Vector3::new(fit[0].x + gap, fit[0].y, 0.));
        let (doc, h) = one(EntityType::Spline(Spline::from_fit_points(fit)));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let far_fit = json!([{"index": 2, "move": far}]);
        // Open, its ends stay apart.
        let (out, _) = edit(
            &src,
            "open",
            json!([set(h, json!({"fit_point_edits": far_fit}))]),
        );
        let s = spline(&read(&out), h);
        assert!(!s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 5, "{extreme:?}");
        assert_eq!(xy(&s.fit_points)[2], far, "{extreme:?}");
        // Closed, the last point stays a point of its own.
        let (out, report) = edit(
            &src,
            "closed",
            json!([set(h, json!({"closed": true, "fit_point_edits": far_fit}))]),
        );
        assert_ne!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{extreme:?} {report}"
        );
        let s = spline(&read(&out), h);
        assert!(s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 6, "{extreme:?}");
        assert_eq!(s.fit_points[5], s.fit_points[0], "{extreme:?}");
    }
}

#[test]
fn a_segment_of_no_length_taken_out_does_not_hide_one_made_in_dwg_and_dxf() {
    let doubled = [
        [10., 10.],
        [110., 10.],
        [110., 10.],
        [110., 110.],
        [210., 110.],
    ];
    for format in FORMATS {
        let p = LwPolyline::from_points(doubled.map(|[x, y]| Vector2::new(x, y)).to_vec());
        let (doc, h) = one(EntityType::LwPolyline(p));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, format);
        refused(
            &src,
            json!([set(
                h,
                json!({"vertex_edits": [
                    {"index": 2, "remove": true}, {"index": 4, "move": [110, 110]}]})
            )]),
            "zero length",
        );
        // The copy that was there may stay while another vertex moves, and may lose itself.
        let (out, _) = edit(
            &src,
            "moved",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 4, "move": [220, 120]}]})
            )]),
        );
        assert_eq!(light(&read(&out), h).vertices.len(), 5, "{format:?}");
        let (out, _) = edit(
            &src,
            "removed",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 2, "remove": true}]})
            )]),
        );
        assert_eq!(light(&read(&out), h).vertices.len(), 4, "{format:?}");
    }
}

#[test]
fn a_vertex_moved_onto_its_neighbour_up_to_round_off_is_refused_at_any_size_and_place() {
    let route = [[10., 10.], [110., 10.], [110., 110.], [210., 110.]];
    for extreme in EXTREMES {
        let points = route.map(|p| at(p, extreme));
        let p = LwPolyline::from_points(points.map(|[x, y]| Vector2::new(x, y)).to_vec());
        let (doc, h) = one(EntityType::LwPolyline(p));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let [x, y] = points[1];
        let move_to =
            |to: [f64; 2]| json!([set(h, json!({"vertex_edits": [{"index": 2, "move": to}]}))]);
        refused(&src, move_to([ulps(x, 3), y]), "zero length");
        // A millionth of the size of the polyline away, it is a segment of its own.
        let gap = 1e-6 * 100. * extreme.0;
        let (out, _) = edit(&src, "near", move_to([x + gap, y]));
        let p = light(&read(&out), h);
        assert_eq!(p.vertices.len(), 4, "{extreme:?}");
        assert_eq!(
            p.vertices[2].location,
            Vector2::new(x + gap, y),
            "{extreme:?}"
        );
    }
}

/// Closed fit splines whose control points the DXF writer can only compute roughly: two fit
/// points close together, and a long way from the origin. Each is a grid of a twentieth of the
/// size, the offset and the size. The writer's two end controls come out about 1000 and 1800
/// units in the last place of the coordinate apart, far more than round-off of a read back.
const ROUGH_SOLVES: [([[u32; 2]; 4], (f64, f64)); 2] = [
    ([[12, 4], [14, 20], [10, 2], [13, 4]], (1., 1e6)),
    ([[12, 20], [11, 0], [5, 11], [11, 20]], (0.01, 1e8)),
];

fn rough_fit_spline(grid: [[u32; 2]; 4], extreme: (f64, f64)) -> Spline {
    let points = grid.map(|p| p.map(|v| f64::from(v) / 20.));
    let mut fit = placed(&points, extreme);
    fit.push(fit[0]);
    let mut sp = Spline::from_fit_points(fit);
    sp.flags.closed = true;
    sp
}

#[test]
fn a_refit_of_a_curve_the_dxf_writer_solved_far_from_the_origin_loses_nothing() {
    for (grid, extreme) in ROUGH_SOLVES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(rough_fit_spline(grid, extreme)));
        let src = save(dir.path(), doc, DXF);
        let to = at([0.9, 0.9], extreme);
        let fit = json!([set(
            h,
            json!({"fit_point_edits": [{"index": 1, "move": to}]})
        )]);
        let (_, report) = edit(&src, "moved", fit.clone());
        assert_eq!(degraded(&report), "[]", "{extreme:?}");
        let (_, result) = run_with(&src, "strict", fit.clone(), true);
        ok(result);
        // A control point a millionth of the size off is another curve, and is still reported.
        let mut sp = spline(&read(&src), h);
        sp.control_points[2].y += 1e-6 * 1000. * extreme.0;
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(sp));
        let src = save(dir.path(), doc, DXF);
        let fit = json!([set(
            h,
            json!({"fit_point_edits": [{"index": 1, "move": to}]})
        )]);
        refused_with(&src, fit, "spline_refit_replaced_stored_curve", true);
    }
}

#[test]
fn both_ends_of_a_closed_fit_spline_the_dxf_writer_solved_move_together() {
    for (grid, extreme) in ROUGH_SOLVES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(rough_fit_spline(grid, extreme)));
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        let last = before.control_points.len() - 1;
        let to = at([-0.5, -0.5], extreme);
        for (index, copy) in [(0, last), (last, 0)] {
            let (out, _) = edit(&src, &format!("cv{index}"), move_control(h, index, to));
            let s = spline(&read(&out), h);
            assert_eq!(xy(&s.control_points)[index], to, "{extreme:?}");
            assert_eq!(
                s.control_points[copy], s.control_points[index],
                "{extreme:?}"
            );
        }
    }
}

/// A clamped spline with the closed flag whose controls are not the ones closing writes.
fn flagged_closed(extreme: (f64, f64), weights: Vec<f64>) -> Spline {
    let points = [
        [0., 0.],
        [20., 60.],
        [60., 80.],
        [100., 20.],
        [140., 90.],
        [180., 0.],
        [90., -40.],
    ];
    let mut sp = Spline::from_control_points(3, placed(&points, extreme));
    sp.flags.closed = true;
    sp.flags.rational = !weights.is_empty();
    sp.weights = weights;
    sp
}

#[test]
fn a_tiny_spline_is_not_taken_for_one_closing_wrote() {
    // At this size every point is within the round-off of the value 1 of every other.
    for extreme in [(1e-17, 0.), (1., 0.)] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(flagged_closed(extreme, Vec::new())));
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&out), h);
        assert_eq!(s.control_points, before.control_points, "{extreme:?}");
    }
}

#[test]
fn weights_are_compared_at_their_own_size() {
    // Weights that are all scaled alike give the same curve, so tiny ones mean no less.
    for unit in [1e-12, 1.] {
        let mut sp = wrapped([1.; 4]);
        sp.weights = [1., 1., 1., 1., 3., 1., 1.].map(|w| w * unit).to_vec();
        sp.flags.rational = true;
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(sp));
        let src = save(dir.path(), doc, DXF);
        let (out, _) = edit(&src, "cv", move_control(h, 0, [-20., -20.]));
        let s = spline(&read(&out), h);
        // The point stored as 4 has another weight, so it is not the copy of point 0.
        assert_eq!(xy(&s.control_points)[4], [0., 0.], "{unit}");
    }
}
