#![cfg(feature = "cli")]
//! A spline-fit POLYLINE stores its control frame as vertices with flag 16, which AutoCAD hides
//! (`SPLFRAME` 0). Only the fitted vertices are the curve, for every reader (#987).

use std::f64::consts::PI;
use std::path::{Path, PathBuf};

use acadrust::entities::{
    Dimension, DimensionAligned, Insert, Line, Polyline2D, Polyline3D, PolylineFlags, Text, Vertex2D,
    Vertex3DPolyline, VertexFlags, Viewport,
};
use acadrust::tables::BlockRecord;
use acadrust::types::Vector3;
use acadrust::{CadDocument, DwgWriter, DxfReader, DxfWriter, EntityType};
use serde_json::Value;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const FRAME: [(f64, f64); 4] = [(0., 0.), (30., 100.), (70., 100.), (100., 0.)];
const FIT: [(f64, f64); 5] = [(0., 0.), (25., 60.), (50., 75.), (75., 60.), (100., 0.)];
/// Length of the open curve through `FIT`.
const OPEN_LENGTH: f64 = 188.309_518_948;
/// Area between `FIT` and the X axis.
const CLOSED_AREA: f64 = 4875.0;

#[derive(Clone, Copy)]
struct Case {
    closed: bool,
    frame: bool,
    /// Bulge of the closing segment, on the last fitted vertex: a half circle below the X axis.
    bulge: f64,
}

struct Expected {
    length: f64,
    area: f64,
    bbox: [f64; 4],
}

const CASES: [(Case, Expected); 3] = [
    (
        Case { closed: false, frame: true, bulge: 0. },
        Expected { length: OPEN_LENGTH, area: 0., bbox: [0., 0., 100., 75.] },
    ),
    (
        Case { closed: true, frame: true, bulge: 0. },
        Expected { length: OPEN_LENGTH + 100., area: CLOSED_AREA, bbox: [0., 0., 100., 75.] },
    ),
    (
        Case { closed: true, frame: true, bulge: -1. },
        Expected {
            length: OPEN_LENGTH + 50. * PI,
            area: CLOSED_AREA + 1250. * PI,
            bbox: [0., -50., 100., 75.],
        },
    ),
];

fn spline_2d(case: Case) -> Polyline2D {
    let mut p = Polyline2D::new();
    p.flags = PolylineFlags::from_bits(u16::from(case.closed) | if case.frame { 4 } else { 0 });
    let mut push = |(x, y): (f64, f64), flags: VertexFlags, bulge: f64| {
        let mut v = Vertex2D::new(Vector3::new(x, y, 0.));
        (v.flags, v.bulge) = (flags, bulge);
        p.vertices.push(v);
    };
    if case.frame {
        // A bulge left on the hidden frame must not show either.
        for (i, corner) in FRAME.into_iter().enumerate() {
            push(corner, VertexFlags::SPLINE_CONTROL, if i == 1 { 1. } else { 0. });
        }
    }
    for (i, point) in FIT.into_iter().enumerate() {
        let flags = if case.frame { VertexFlags::SPLINE_VERTEX } else { VertexFlags::from_bits(0) };
        push(point, flags, if i + 1 == FIT.len() { case.bulge } else { 0. });
    }
    p
}

fn spline_3d(closed: bool) -> Polyline3D {
    let mut p = Polyline3D::new();
    (p.flags.closed, p.flags.spline_fit) = (closed, true);
    // Vertex flag 32 marks a 3D polyline vertex, 16 the frame and 8 the fitted curve.
    for (points, flags) in [(&FRAME[..], 32 | 16), (&FIT[..], 32 | 8)] {
        for &(x, y) in points {
            let mut v = Vertex3DPolyline::new(Vector3::new(x, y, 0.));
            v.flags = flags;
            p.vertices.push(v);
        }
    }
    p
}

fn save(dir: &Path, name: &str, entity: EntityType) -> PathBuf {
    let path = dir.join(name);
    let mut doc = CadDocument::new();
    doc.add_entity(entity).expect("add entity");
    if name.ends_with(".dwg") {
        DwgWriter::write_to_file(&path, &doc).expect("write dwg");
    } else {
        DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
    }
    path
}

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// `[x0, y0, x1, y1]` of an array or of an `{xmin, ..}` object.
fn bbox4(v: &Value) -> [f64; 4] {
    match v.as_array() {
        Some(a) => [num(&a[0]), num(&a[1]), num(&a[2]), num(&a[3])],
        None => ["xmin", "ymin", "xmax", "ymax"].map(|k| num(&v[k])),
    }
}

/// Arcs are sampled for areas, so those are compared more loosely.
#[track_caller]
fn near(got: f64, want: f64) {
    assert!((got - want).abs() <= want.abs() * 2e-3 + 1e-6, "got {got}, want {want}");
}

#[track_caller]
fn near_box(got: [f64; 4], want: [f64; 4]) {
    for (g, w) in got.into_iter().zip(want) {
        assert!((g - w).abs() < 1e-6, "got {got:?}, want {want:?}");
    }
}

/// Every reader of one file agrees on the fitted curve.
fn check_all_readers(dir: &Path, file: &Path, want: &Expected) {
    let f = path_str(file);
    let query = run_json(&["query", f, "--json", "--include-points"]);
    let entity = &query["entities"][0];
    near(num(&entity["length"]), want.length);
    near(num(&entity["area"]), want.area);
    near_box(bbox4(&entity["bbox"]), want.bbox);

    let inspect = run_json(&["inspect", f, "--json"]);
    near_box(bbox4(&inspect["inspect"]["bbox"]), want.bbox);
    for ext in ["png", "pdf"] {
        let out = dir.join(format!("out.{ext}"));
        let render = run_json(&["render", f, "--out", path_str(&out), "--json"]);
        near_box(bbox4(&render["bbox"]), want.bbox);
    }

    let measure = run_json(&["measure", f, "--json"]);
    near(num(&measure["total_linear_length"]), want.length);
    near(num(&measure["total_net_area"]), want.area);
    near(num(&run_json(&["measure", f, "--json", "--loops"])["total_net_area"]), want.area);
    near(num(&run_json(&["audit", f, "--json"])["total_net_area_cad"]), want.area);
}

#[test]
fn every_reader_measures_the_fitted_curve_of_a_2d_spline() {
    let tmp = hermetic_tempdir();
    for (i, (case, want)) in CASES.iter().enumerate() {
        for ext in ["dxf", "dwg"] {
            let name = format!("s{i}.{ext}");
            let file = save(tmp.path(), &name, EntityType::Polyline2D(Box::new(spline_2d(*case))));
            check_all_readers(tmp.path(), &file, want);
        }
    }
}

#[test]
fn every_reader_measures_the_fitted_curve_of_a_3d_spline() {
    let tmp = hermetic_tempdir();
    for (closed, (_, want)) in [false, true].into_iter().zip(&CASES) {
        for ext in ["dxf", "dwg"] {
            let name = format!("p{}.{ext}", u8::from(closed));
            let file = save(tmp.path(), &name, EntityType::Polyline3D(Box::new(spline_3d(closed))));
            check_all_readers(tmp.path(), &file, want);
        }
    }
}

/// A document whose `parts` form the block `B`, inserted once.
fn block_doc(parts: impl IntoIterator<Item = EntityType>) -> CadDocument {
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("B");
    br.handle = doc.allocate_handle();
    doc.block_records.add(br).expect("block record");
    for part in parts {
        let h = doc.add_entity(part).expect("block part");
        doc.block_records.get_mut("*Model_Space").expect("model").entity_handles.retain(|&x| x != h);
        doc.block_records.get_mut("B").expect("block").entity_handles.push(h);
    }
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("B", Vector3::ZERO)))).expect("insert");
    doc
}

/// One spline as drawn, with a corner of its hidden frame moved, and without the frame.
fn frame_variants_2d(case: Case) -> [EntityType; 3] {
    let drawn = spline_2d(case);
    let (mut moved, mut bare) = (drawn.clone(), drawn.clone());
    moved.vertices[1].location.y += 10.;
    bare.vertices.drain(..FRAME.len());
    [drawn, moved, bare].map(|p| EntityType::Polyline2D(Box::new(p)))
}

fn frame_variants_3d(closed: bool) -> [EntityType; 3] {
    let drawn = spline_3d(closed);
    let (mut moved, mut bare) = (drawn.clone(), drawn.clone());
    moved.vertices[1].position.y += 10.;
    bare.vertices.drain(..FRAME.len());
    [drawn, moved, bare].map(|p| EntityType::Polyline3D(Box::new(p)))
}

/// Each pair of variants has one visible curve, so nothing is modified, and a frame that
/// differs is named.
fn check_frame_diffs(dir: &Path, [drawn, moved, bare]: [CadDocument; 3]) {
    let paths = [("drawn", drawn), ("moved", moved), ("bare", bare)].map(|(name, doc)| {
        let path = dir.join(format!("{name}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
        path
    });
    let [drawn, moved, bare] = paths.each_ref().map(|p| path_str(p));
    for (a, b, listed) in [(drawn, moved, 1), (drawn, bare, 1), (bare, drawn, 1), (drawn, drawn, 0)] {
        let diff = run_json(&["diff", a, b, "--json"]);
        assert_eq!(diff["total_changes"], 0, "{diff}");
        assert_eq!(diff["unchanged"], 1, "{diff}");
        let items = diff["representation_only_changes"].as_array().expect("list");
        assert_eq!(items.len(), listed, "{diff}");
        for item in items {
            assert!(item["detail"].as_str().expect("detail").contains("spline control frame"), "{item}");
        }
    }
}

fn alone(entity: EntityType) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.add_entity(entity).expect("entity");
    doc
}

#[test]
fn diff_names_a_change_of_a_2d_spline_frame_as_representation_only() {
    let tmp = hermetic_tempdir();
    for (case, _) in CASES {
        check_frame_diffs(tmp.path(), frame_variants_2d(case).map(alone));
    }
}

#[test]
fn diff_names_a_change_of_a_3d_spline_frame_as_representation_only() {
    let tmp = hermetic_tempdir();
    for closed in [false, true] {
        check_frame_diffs(tmp.path(), frame_variants_3d(closed).map(alone));
    }
}

#[test]
fn diff_names_a_change_of_a_spline_frame_inside_a_block() {
    let tmp = hermetic_tempdir();
    check_frame_diffs(tmp.path(), frame_variants_2d(CASES[0].0).map(|e| block_doc([e])));
    let beside_a_line = |e| block_doc([line((0., 0.), (10., 0.)), e]);
    check_frame_diffs(tmp.path(), frame_variants_2d(CASES[0].0).map(beside_a_line));
}

#[test]
fn diff_counts_frame_changes_past_the_list_limit() {
    let tmp = hermetic_tempdir();
    // One more than the 500 items a diff lists.
    let [drawn, moved] = [0., 10.].map(|raise| {
        let mut doc = CadDocument::new();
        for i in 0..501 {
            let mut p = spline_2d(CASES[0].0);
            p.vertices.iter_mut().for_each(|v| v.location.x += 200. * f64::from(i));
            p.vertices[1].location.y += raise;
            doc.add_entity(EntityType::Polyline2D(Box::new(p))).expect("entity");
        }
        doc
    });
    let paths = [("drawn.dxf", drawn), ("moved.dxf", moved)].map(|(name, doc)| {
        let path = tmp.path().join(name);
        DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
        path
    });
    let diff = run_json(&["diff", path_str(&paths[0]), path_str(&paths[1]), "--json"]);
    assert_eq!(diff["representation_only_total"], 501);
    assert_eq!(diff["representation_only_truncated"], true);
    assert_eq!(diff["representation_only_changes"].as_array().map(Vec::len), Some(500));
}

/// A 3D spline-fit polyline with its own frame and fitted vertices.
fn fitted_3d(frame: &[(f64, f64)], fit: &[(f64, f64)]) -> EntityType {
    let mut p = spline_3d(false);
    p.vertices.clear();
    for (points, flags) in [(frame, 32 | 16), (fit, 32 | 8)] {
        for &(x, y) in points {
            let mut v = Vertex3DPolyline::new(Vector3::new(x, y, 0.));
            v.flags = flags;
            p.vertices.push(v);
        }
    }
    EntityType::Polyline3D(Box::new(p))
}

/// A plain 3D polyline, neither fitted nor framed.
fn plain_3d(points: &[(f64, f64, f64)], closed: bool) -> EntityType {
    let mut p = Polyline3D::new();
    p.flags.closed = closed;
    for &(x, y, z) in points {
        let mut v = Vertex3DPolyline::new(Vector3::new(x, y, z));
        v.flags = 32;
        p.vertices.push(v);
    }
    EntityType::Polyline3D(Box::new(p))
}

/// The diff of two documents, as `[unchanged, modified, representation_only_total]`.
fn diff_counts(dir: &Path, a: CadDocument, b: CadDocument, ext: &str, args: &[&str]) -> [u64; 3] {
    let paths = [("a", a), ("b", b)].map(|(name, doc)| {
        let path = dir.join(format!("{name}.{ext}"));
        if ext == "dwg" {
            DwgWriter::write_to_file(&path, &doc).expect("write dwg");
        } else {
            DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
        }
        path
    });
    let mut all = vec!["diff", path_str(&paths[0]), path_str(&paths[1]), "--json"];
    all.extend(args);
    let diff = run_json(&all);
    ["unchanged", "modified", "representation_only_total"].map(|k| diff[k].as_u64().expect(k))
}

fn many(entities: impl IntoIterator<Item = EntityType>) -> CadDocument {
    let mut doc = CadDocument::new();
    for e in entities {
        doc.add_entity(e).expect("entity");
    }
    doc
}

#[test]
fn diff_compares_the_visible_points_of_a_3d_polyline() {
    let tmp = hermetic_tempdir();
    let other_frame = [(0., 0.), (10., 90.), (50., -20.), (100., 0.)];
    let other_fit = [(0., 0.), (10., 75.), (50., 5.), (90., 40.), (100., 0.)];
    // The same box as `FIT`, with one inner point moved.
    let same_box = [(0., 0.), (25., 60.), (50., 75.), (75., 20.), (100., 0.)];
    let flat: &[(f64, f64, f64)] = &[(0., 0., 0.), (25., 60., 0.), (50., 75., 0.), (100., 0., 0.)];
    let lifted: &[(f64, f64, f64)] = &[(0., 0., 0.), (25., 60., 9.), (50., 75., 0.), (100., 0., 0.)];
    let inner: &[(f64, f64, f64)] = &[(0., 0., 0.), (30., 40., 0.), (50., 75., 0.), (100., 0., 0.)];
    let cases = [
        ("frame and curve", fitted_3d(&FRAME, &FIT), fitted_3d(&other_frame, &other_fit)),
        ("same box", fitted_3d(&FRAME, &FIT), fitted_3d(&FRAME, &same_box)),
        ("inner vertex", plain_3d(flat, false), plain_3d(inner, false)),
        ("height only", plain_3d(flat, false), plain_3d(lifted, false)),
        ("closed", plain_3d(flat, true), plain_3d(inner, true)),
    ];
    let mut wrong = Vec::new();
    for (name, a, b) in cases {
        let alone_counts = diff_counts(tmp.path(), alone(a.clone()), alone(b.clone()), "dxf", &[]);
        let in_block = diff_counts(tmp.path(), block_doc([a]), block_doc([b]), "dxf", &[]);
        for (place, counts) in [("", alone_counts), (" in a block", in_block)] {
            if counts != [0, 1, 0] {
                wrong.push(format!("{name}{place}: {counts:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn diff_takes_a_3d_polyline_from_either_end() {
    let tmp = hermetic_tempdir();
    let open = [(0., 0., 0.), (25., 60., 5.), (50., 75., 0.), (100., 0., 0.)];
    let mut reversed = open;
    reversed.reverse();
    let mut turned = open;
    turned.rotate_left(1);
    for (name, a, b) in [
        ("reversed", plain_3d(&open, false), plain_3d(&reversed, false)),
        ("closed, another start", plain_3d(&open, true), plain_3d(&turned, true)),
    ] {
        let counts = diff_counts(tmp.path(), alone(a.clone()), alone(b.clone()), "dxf", &[]);
        assert_eq!(counts, [1, 0, 0], "{name}");
        let in_block = diff_counts(tmp.path(), block_doc([a]), block_doc([b]), "dxf", &[]);
        assert_eq!(in_block, [1, 0, 0], "{name} in a block");
    }
}

#[test]
fn diff_pairs_equal_frames_first_in_any_order() {
    let tmp = hermetic_tempdir();
    let with = |x: f64| {
        let mut frame = FRAME;
        frame[1].0 = x;
        fitted(&frame, &FIT, false)
    };
    let (x, y, z) = (with(20.), with(30.), with(40.));
    for b in [[x.clone(), z.clone()], [z.clone(), x.clone()]] {
        let counts = diff_counts(tmp.path(), many([y.clone(), z.clone()]), many(b), "dxf", &[]);
        assert_eq!(counts, [2, 0, 1]);
    }
}

/// `fitted` with the second frame corner at `frame_x`, the whole polyline moved right by `dx`.
fn fitted_at(frame_x: f64, dx: f64, x0: f64) -> EntityType {
    let mut frame = FRAME;
    frame[1].0 = frame_x;
    let shift = |pts: &[(f64, f64)]| -> Vec<(f64, f64)> {
        pts.iter().map(|&(x, y)| (x + x0 + dx, y)).collect()
    };
    fitted(&shift(&frame), &shift(&FIT), false)
}

/// Moved by less than `--tol` but more than the signature grid, a pair is matched by tolerance
/// (Tier 2), not by signature. A hidden frame that differs is still named there (#987, #1239).
#[test]
fn diff_names_a_frame_change_of_a_pair_matched_within_tolerance() {
    let tmp = hermetic_tempdir();
    let a = || many([fitted_at(30., 0., 0.), fitted_at(30., 0., 300.)]);
    let same = many([fitted_at(30., 0.5, 0.), fitted_at(30., 0.5, 300.)]);
    let moved = many([fitted_at(30., 0.5, 0.), fitted_at(40., 0.5, 300.)]);
    assert_eq!(diff_counts(tmp.path(), a(), same, "dxf", &["--tol", "1"]), [2, 0, 0]);
    assert_eq!(diff_counts(tmp.path(), a(), moved, "dxf", &["--tol", "1"]), [2, 0, 1]);
}

/// Within tolerance, the pair that hides the same frame goes first whatever the order of the
/// objects, as for pairs matched by signature.
#[test]
fn diff_pairs_equal_frames_first_within_tolerance_in_any_order() {
    let tmp = hermetic_tempdir();
    let (y, z) = (fitted_at(30., 0., 0.), fitted_at(40., 0., 0.));
    let (x, z_moved) = (fitted_at(20., 0.5, 0.), fitted_at(40., 0.5, 0.));
    for a in [[y.clone(), z.clone()], [z.clone(), y.clone()]] {
        for b in [[x.clone(), z_moved.clone()], [z_moved.clone(), x.clone()]] {
            let counts = diff_counts(tmp.path(), many(a.clone()), many(b), "dxf", &["--tol", "1"]);
            assert_eq!(counts, [2, 0, 1]);
        }
    }
}

#[test]
fn a_file_with_a_corrupt_frame_is_the_same_as_itself() {
    let tmp = hermetic_tempdir();
    let mut p = spline_3d(false);
    p.vertices[1].position.y = f64::NAN;
    let doc = || alone(EntityType::Polyline3D(Box::new(p.clone())));
    assert_eq!(diff_counts(tmp.path(), doc(), doc(), "dwg", &[]), [1, 0, 0]);
}

#[test]
fn diff_takes_a_spline_in_a_block_from_either_end() {
    let tmp = hermetic_tempdir();
    let drawn = spline_2d(CASES[0].0);
    let mut reversed = drawn.clone();
    let (frame, fit) = reversed.vertices.split_at_mut(FRAME.len());
    (frame.reverse(), fit.reverse());
    let [a, b] = [drawn, reversed].map(|p| block_doc([EntityType::Polyline2D(Box::new(p))]));
    assert_eq!(diff_counts(tmp.path(), a, b, "dxf", &[]), [1, 0, 0]);
}

#[test]
fn a_frame_without_fitted_vertices_is_still_measured() {
    let tmp = hermetic_tempdir();
    let mut p = spline_2d(CASES[0].0);
    p.vertices.truncate(FRAME.len());
    p.vertices[1].bulge = 0.;
    let file = save(tmp.path(), "frame_only.dxf", EntityType::Polyline2D(Box::new(p)));
    let query = run_json(&["query", path_str(&file), "--json"]);
    near_box(bbox4(&query["entities"][0]["bbox"]), [0., 0., 100., 100.]);
}

#[test]
fn a_written_copy_keeps_the_frame() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let file = save(tmp.path(), &format!("in.{ext}"), EntityType::Polyline2D(Box::new(spline_2d(CASES[1].0))));
        let out = tmp.path().join(format!("out_{ext}.dxf"));
        run_json(&["annotate", path_str(&file), "--out", path_str(&out), "--note", "500,500,x", "--json"]);
        let doc = DxfReader::from_file(&out).expect("open").read().expect("read");
        let flags: Vec<u8> = doc
            .entities()
            .find_map(|e| match e {
                EntityType::Polyline2D(p) => Some(p.vertices.iter().map(|v| v.flags.bits()).collect()),
                _ => None,
            })
            .expect("the polyline");
        assert_eq!(flags, [16, 16, 16, 16, 8, 8, 8, 8, 8], "{ext}");
    }
}

/// A spline-fit polyline with its own frame and fitted vertices.
fn fitted(frame: &[(f64, f64)], fit: &[(f64, f64)], closed: bool) -> EntityType {
    let mut p = Polyline2D::new();
    p.flags = PolylineFlags::from_bits(4 | u16::from(closed));
    for (points, flags) in [(frame, VertexFlags::SPLINE_CONTROL), (fit, VertexFlags::SPLINE_VERTEX)] {
        for &(x, y) in points {
            let mut v = Vertex2D::new(Vector3::new(x, y, 0.));
            v.flags = flags;
            p.vertices.push(v);
        }
    }
    EntityType::Polyline2D(Box::new(p))
}

const RECT: [(f64, f64); 4] = [(0., 0.), (200., 0.), (200., 100.), (0., 100.)];
/// A diamond well inside `RECT`, with no horizontal or vertical edge.
const DIAMOND: [(f64, f64); 4] = [(60., 50.), (100., 30.), (140., 50.), (100., 70.)];

fn write_doc(dir: &Path, doc: &CadDocument) -> PathBuf {
    let path = dir.join("doc.dxf");
    DxfWriter::new(doc).write_to_file(&path).expect("write dxf");
    path
}

fn line(a: (f64, f64), b: (f64, f64)) -> EntityType {
    EntityType::Line(Line::from_coords(a.0, a.1, 0., b.0, b.1, 0.))
}

fn inspect(dir: &Path, doc: &CadDocument) -> Value {
    let f = write_doc(dir, doc);
    run_json(&["inspect", path_str(&f), "--json"])["inspect"].take()
}

fn add_text(doc: &mut CadDocument, value: &str, height: f64, (x, y): (f64, f64)) {
    let mut t = Text::default();
    (t.value, t.height, t.insertion_point) = (value.into(), height, Vector3::new(x, y, 0.));
    doc.add_entity(EntityType::Text(Box::new(t))).expect("text");
}

#[test]
fn a_dimension_on_the_hidden_frame_is_anchored_to_nothing() {
    let tmp = hermetic_tempdir();
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Polyline2D(Box::new(spline_2d(CASES[0].0)))).unwrap();
    // Both ends sit on corners of the frame.
    let mut dim = DimensionAligned::default();
    dim.first_point = Vector3::new(30., 100., 0.);
    dim.second_point = Vector3::new(70., 100., 0.);
    dim.base.definition_point = Vector3::new(70., 120., 0.);
    dim.base.actual_measurement = 40.;
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim)))).unwrap();
    let out = inspect(tmp.path(), &doc);
    assert!(out["dims"][0]["bound_targets"].is_null(), "{}", out["dims"][0]);
}

#[test]
fn a_spline_frame_draws_no_table_dividers() {
    let tmp = hermetic_tempdir();
    let mut doc = CadDocument::new();
    for (a, b) in [(0, 1), (1, 2), (2, 3), (3, 0)] {
        doc.add_entity(line(RECT[a], RECT[b])).unwrap();
    }
    // Only the frame has the two dividers of a 2 x 2 table.
    let dividers = [(100., 0.), (100., 100.), (0., 100.), (0., 50.), (200., 50.)];
    doc.add_entity(fitted(&dividers, &[(10., 5.), (20., 8.), (30., 5.)], false)).unwrap();
    for (i, at) in [(20., 70.), (120., 70.), (20., 20.), (120., 20.)].into_iter().enumerate() {
        add_text(&mut doc, &format!("C{i}"), 5., at);
    }
    let tables = inspect(tmp.path(), &doc)["grid_tables"].take();
    assert_eq!(tables.as_array().map(Vec::len), Some(0), "{tables}");
}

#[test]
fn a_spline_frame_is_no_block_border() {
    let tmp = hermetic_tempdir();
    // Two short lines give the block the size of the frame.
    let doc = block_doc([
        line((0., 0.), (10., 0.)),
        line((190., 100.), (200., 100.)),
        fitted(&RECT, &DIAMOND, true),
    ]);
    let frames = inspect(tmp.path(), &doc)["frames"].take();
    assert!(!frames.to_string().contains("insert:B"), "{frames}");
}

#[test]
fn a_spline_frame_is_no_drawing_frame() {
    let tmp = hermetic_tempdir();
    let big = |p: [(f64, f64); 4]| p.map(|(x, y)| (x * 100., y * 100.));
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let mut ring = big(RECT).to_vec();
    ring.push((0., 0.));
    doc.add_entity(fitted(&ring, &big(DIAMOND), true)).unwrap();
    doc.add_entity(line((0., 0.), (500., 0.))).unwrap();
    doc.add_entity(line((19500., 10000.), (20000., 10000.))).unwrap();
    add_text(&mut doc, "OFFICE", 250., (1000., 1000.));
    let frames = inspect(tmp.path(), &doc)["frames"].take();
    assert!(!frames.to_string().contains("line_rect"), "{frames}");
}

#[test]
fn a_spline_frame_encloses_no_room() {
    let tmp = hermetic_tempdir();
    let big = |p: [(f64, f64); 4]| p.map(|(x, y)| (x * 100., y * 100.));
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    doc.add_entity(fitted(&big(RECT), &big(DIAMOND), true)).unwrap();
    add_text(&mut doc, "OFFICE", 250., (9500., 5000.));
    let f = write_doc(tmp.path(), &doc);
    let rooms = run_json(&["measure", path_str(&f), "--json", "--rooms"])["rooms"].take();
    assert_eq!(rooms.as_array().map(Vec::len), Some(1), "{rooms}");
    near(num(&rooms[0]["area_cad"]), 16_000_000.);
}

/// Top of the clip polygon that a viewport takes from `boundary`.
fn clip_top(boundary: EntityType) -> f64 {
    let mut doc = CadDocument::new();
    let mut vp = Viewport::new();
    vp.clip_boundary_handle = doc.add_entity(boundary).expect("boundary");
    let clip = _rust_core::scene_ir::extract_viewport_clip_polygon(&doc, &vp).expect("clip");
    clip.iter().map(|p| p[1]).fold(f64::MIN, f64::max)
}

#[test]
fn a_viewport_is_clipped_by_a_fitted_2d_curve() {
    near(clip_top(EntityType::Polyline2D(Box::new(spline_2d(CASES[1].0)))), 75.);
}

#[test]
fn a_viewport_is_clipped_by_a_fitted_3d_curve() {
    near(clip_top(EntityType::Polyline3D(Box::new(spline_3d(true)))), 75.);
}
