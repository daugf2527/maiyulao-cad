//! `set` on an existing polyline: PEDIT (#818).
#![cfg(feature = "cli")]

#[path = "support/shape_edit.rs"]
mod shape_edit;

use acadrust::entities::{Dimension, DimensionAligned, LwPolyline, Polyline2D, Vertex2D};
use acadrust::objects::{AssociativeData, DimensionOsnap, ObjectType};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle, Vector2, Vector3};
use serde_json::{json, Value};
use shape_edit::*;
use std::path::{Path, PathBuf};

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
        Some(EntityType::Polyline2D(p)) => (**p).clone(),
        other => panic!("expected 2D POLYLINE, got {other:?}"),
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
    doc.add_entity(EntityType::Polyline2D(Box::new(p))).unwrap()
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
fn a_2d_polyline_of_one_width_takes_another_for_one_segment() {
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
    let smoothed = doc.add_entity(EntityType::Polyline2D(Box::new(smoothed))).unwrap();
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
        (json!([set(p, json!({"fit_tolerance": 1}))]), "SPLINE"),
        (json!([set(line, json!({"closed": true}))]), "require"),
        (
            json!([set(smoothed, json!({"closed": true}))]),
            "spline-fit",
        ),
        (json!([set(on_locked, json!({"closed": true}))]), "locked"),
        // A good operation does not get through beside a bad one.
        (
            json!([
                set(p, json!({"closed": true})),
                set(p, json!({"reverse": 1}))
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
fn a_2d_polyline_keeps_normal_xdata_and_draw_order() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let mut record = ExtendedDataRecord::new("ACAD");
        record.add_value(XDataValue::String("kept".into()));
        let mut doc = CadDocument::new();
        let below = doc.add_entity(EntityType::LwPolyline(path())).unwrap();
        let h = heavy_path(&mut doc);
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
            "moved",
            json!([set(
                h,
                json!({"vertex_edits": [{"index": 0, "move": [-10, 0]}]})
            )]),
        );
        let saved = read(&out);
        let (p, q) = (heavy(&saved, h), heavy(&source, h));
        assert_eq!(
            (p.normal, p.elevation, p.thickness),
            (q.normal, q.elevation, q.thickness)
        );
        assert_eq!(p.common.extended_data, q.common.extended_data);
        assert_eq!(p.vertices[0].location.x, -10.);
        let order = |doc: &CadDocument| -> Vec<Handle> {
            doc.entities()
                .map(|e| e.common().handle)
                .filter(|x| [below, h, above].contains(x))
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
    let mut outside = path();
    outside.common.layer = "locked".into();
    let on_locked = doc.add_entity(EntityType::LwPolyline(outside)).unwrap();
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

#[test]
fn two_copies_of_a_vertex_may_move_together_or_apart() {
    let doubled = [[0., 0.], [10., 0.], [10., 0.], [10., 10.]];
    for format in FORMATS {
        let p = LwPolyline::from_points(doubled.map(|[x, y]| Vector2::new(x, y)).to_vec());
        let (doc, h) = one(EntityType::LwPolyline(p));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, format);
        for (name, edits) in [
            ("apart", json!([{"index": 2, "move": [ulps(10., 1), 0]}])),
            (
                "together",
                json!([{"index": 1, "move": [11, 1]}, {"index": 2, "move": [11, 1]}]),
            ),
        ] {
            let (out, _) = edit(&src, name, json!([set(h, json!({"vertex_edits": edits}))]));
            assert_eq!(light(&read(&out), h).vertices.len(), 4, "{format:?} {name}");
        }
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

/// The width each segment of a 2D POLYLINE is drawn with: a vertex with no width of its own has
/// the default width of the polyline.
fn drawn_widths(p: &Polyline2D) -> Vec<[f64; 2]> {
    let or = |w: f64, default: f64| if w == 0. { default } else { w };
    p.vertices
        .iter()
        .map(|v| {
            [
                or(v.start_width, p.start_width),
                or(v.end_width, p.end_width),
            ]
        })
        .collect()
}

#[test]
fn widths_a_2d_polyline_takes_from_its_default_survive_an_edit() {
    // A DXF vertex without a width gets the default when it is read, so only a DWG holds them so.
    for format in FORMATS.into_iter().filter(|f| f.0 == "dwg") {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = CadDocument::new();
        let h = heavy_path(&mut doc);
        if let Some(EntityType::Polyline2D(p)) = doc.get_entity_mut(h) {
            [p.start_width, p.end_width] = [2., 6.];
            for v in &mut p.vertices {
                [v.start_width, v.end_width] = [0.; 2];
            }
        }
        let src = save(dir.path(), doc, format);
        assert_eq!(drawn_widths(&heavy(&read(&src), h))[..3], [[2., 6.]; 3]);
        let widths = |name: &str, fields: Value| {
            let (out, _) = edit(&src, name, json!([set(h, fields)]));
            drawn_widths(&heavy(&read(&out), h))
        };
        let moved = widths(
            "moved",
            json!({"vertex_edits": [{"index": 3, "move": [250, 120]}]}),
        );
        assert_eq!(moved[..3], [[2., 6.]; 3], "{format:?}");
        // Each segment runs the other way, so its taper does too.
        let reversed = widths("reversed", json!({"reverse": true}));
        assert_eq!(reversed[..3], [[6., 2.]; 3], "{format:?}");
        // One segment gets a width of its own, the others keep theirs.
        let one = widths(
            "one",
            json!({"vertex_edits": [{"index": 1, "width": [1, 3]}]}),
        );
        assert_eq!(one[..3], [[2., 6.], [1., 3.], [2., 6.]], "{format:?}");
        // Half way along a tapered segment the width is half way too.
        let split = widths(
            "split",
            json!({"vertex_edits": [{"index": 1, "insert": [50, 0]}]}),
        );
        assert_eq!(split[..3], [[2., 4.], [4., 6.], [2., 6.]], "{format:?}");
        let none = widths("none", json!({"constant_width": 0}));
        assert_eq!(none, [[0., 0.]; 4], "{format:?}");
    }
}

/// Points along what a polyline draws, with the width at each: `[x, y, width]`, five to a
/// segment, from its own arc formula. `rows` are `[x, y, bulge, start, end]`.
fn outline(rows: &[[f64; 5]], closed: bool) -> Vec<[f64; 3]> {
    let segments = rows.len() - usize::from(!closed);
    let mut samples = Vec::new();
    for i in 0..segments {
        let [x, y, bulge, start, end] = rows[i];
        let [nx, ny, ..] = rows[(i + 1) % rows.len()];
        let (cx, cy) = (nx - x, ny - y);
        for k in 0..=4 {
            let t = f64::from(k) / 4.;
            // From the start of the segment, so that a far place does not lose digits.
            let (dx, dy) = if bulge == 0. {
                (cx * t, cy * t)
            } else {
                // The centre lies left of the chord for a bulge under 1 that turns left.
                let side = (1. - bulge * bulge) / (4. * bulge);
                let (ox, oy) = (cx / 2. - cy * side, cy / 2. + cx * side);
                let (sin, cos) = (4. * bulge.atan() * t).sin_cos();
                (ox - ox * cos + oy * sin, oy - ox * sin - oy * cos)
            };
            samples.push([x + dx, y + dy, start + (end - start) * t]);
        }
    }
    samples
}

#[track_caller]
fn same_outline(a: &[[f64; 3]], b: &[[f64; 3]], within: f64) {
    assert_eq!(a.len(), b.len());
    for (p, q) in a.iter().zip(b) {
        assert!(
            p.iter().zip(q).all(|(x, y)| (x - y).abs() <= within),
            "{p:?} != {q:?}"
        );
    }
}

/// Five vertices whose segments all differ: tapers both ways and arcs both ways, one a half
/// circle. The last one starts a segment only when closed.
const SHAPED: [[f64; 5]; 5] = [
    [0., 0., 0.5, 1., 7.],
    [100., 0., -0.3, 9., 2.],
    [100., 100., 1., 3., 5.],
    [200., 100., 0., 8., 4.],
    [200., 200., -0.2, 6., 10.],
];

/// `SHAPED` at a scale and a place; an open polyline holds nothing on its last vertex.
fn shaped(closed: bool, (scale, offset): (f64, f64)) -> Vec<[f64; 5]> {
    let mut rows = SHAPED.map(|[x, y, bulge, start, end]| {
        let [x, y] = at([x, y], (scale, offset));
        [x, y, bulge, start * scale, end * scale]
    });
    if !closed {
        rows[4][2..].copy_from_slice(&[0.; 3]);
    }
    rows.to_vec()
}

/// The same rows as an LWPOLYLINE or as a 2D POLYLINE.
fn shaped_entity(doc: &mut CadDocument, rows: &[[f64; 5]], closed: bool, two_d: bool) -> Handle {
    if !two_d {
        let points = rows.iter().map(|r| Vector2::new(r[0], r[1])).collect();
        let mut p = LwPolyline::from_points(points);
        for (v, r) in p.vertices.iter_mut().zip(rows) {
            [v.bulge, v.start_width, v.end_width] = [r[2], r[3], r[4]];
        }
        p.is_closed = closed;
        return doc.add_entity(EntityType::LwPolyline(p)).unwrap();
    }
    let mut p = Polyline2D::new();
    for r in rows {
        let mut v = Vertex2D::new(Vector3::new(r[0], r[1], 0.));
        [v.bulge, v.start_width, v.end_width] = [r[2], r[3], r[4]];
        v.handle = doc.allocate_handle();
        p.vertices.push(v);
    }
    p.seqend_handle = Some(doc.allocate_handle());
    p.flags.set_closed(closed);
    doc.add_entity(EntityType::Polyline2D(Box::new(p))).unwrap()
}

fn read_rows(doc: &CadDocument, h: Handle, two_d: bool) -> Vec<[f64; 5]> {
    if two_d {
        heavy_rows(&heavy(doc, h))
    } else {
        rows(&light(doc, h))
    }
}

#[test]
fn reverse_turns_round_the_bulges_and_tapered_widths_of_every_segment() {
    // At unit size and place, and small and far: the numbers in the file are exact either way.
    for extreme in [(1., 0.)].into_iter().chain(FAR) {
        let within = 8. * ulp(extreme.1 + 200. * extreme.0);
        for format in FORMATS {
            for (closed, two_d) in [(false, false), (true, false), (false, true), (true, true)] {
                let case = format!("{format:?} {extreme:?} closed={closed} 2d={two_d}");
                let source = shaped(closed, extreme);
                let mut doc = CadDocument::new();
                let h = shaped_entity(&mut doc, &source, closed, two_d);
                let dir = tempfile::tempdir().unwrap();
                let src = save(dir.path(), doc, format);
                assert_eq!(read_rows(&read(&src), h, two_d), source, "{case}");
                let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
                let got = read_rows(&read(&out), h, two_d);
                // Vertex k is old vertex n-1-k; its segment is old segment n-2-k backwards.
                let n = source.len();
                let want: Vec<[f64; 5]> = (0..n)
                    .map(|k| {
                        let [x, y, ..] = source[n - 1 - k];
                        let [_, _, bulge, start, end] = source[(2 * n - 2 - k) % n];
                        let bulge = if bulge == 0. { 0. } else { -bulge };
                        [x, y, bulge, end, start]
                    })
                    .collect();
                assert_eq!(got, want, "{case}");
                // What is drawn is the same, sampled from the other end. The segments of a
                // closed polyline start one segment later: the closing one now comes last.
                let mut backwards = outline(&source, closed);
                backwards.reverse();
                if closed {
                    backwards.rotate_left(5);
                }
                same_outline(
                    &outline(&got, closed),
                    &backwards,
                    within.max(1e-9 * extreme.0),
                );
                let (back, _) = edit(&out, "back", json!([set(h, json!({"reverse": true}))]));
                assert_eq!(read_rows(&read(&back), h, two_d), source, "{case}");
            }
        }
    }
}

#[test]
fn a_small_polyline_far_from_the_origin_reads_back_as_edited() {
    for extreme in FAR {
        let (scale, offset) = extreme;
        // The taper of a split segment follows the lengths of its parts, which are known to
        // a unit in the last place of the coordinates.
        let width_within = 10. * scale * 4. * ulp(offset) / (100. * scale);
        for format in FORMATS {
            for two_d in [false, true] {
                let case = format!("{format:?} {extreme:?} 2d={two_d}");
                let source = shaped(false, extreme);
                let mut doc = CadDocument::new();
                let h = shaped_entity(&mut doc, &source, false, two_d);
                let dir = tempfile::tempdir().unwrap();
                let src = save(dir.path(), doc, format);
                let to = at([250., 220.], extreme);
                let new = at([220., 150.], extreme);
                let (out, _) = edit(
                    &src,
                    "edited",
                    json!([set(
                        h,
                        json!({"vertex_edits": [
                            {"index": 4, "move": to}, {"index": 0, "remove": true},
                            {"index": 4, "insert": new}]})
                    )]),
                );
                let got = read_rows(&read(&out), h, two_d);
                // The new vertex divides the straight segment from (200,100) to (250,220),
                // which tapers from 8 to 4: its parts are sqrt(2900) and sqrt(5800) long.
                let first = 2900.0_f64.sqrt();
                let middle = (8. - 4. * first / (first + 5800.0_f64.sqrt())) * scale;
                assert_eq!(got.len(), 5, "{case}");
                // Coordinates and the values given are exact; only the divided width is computed.
                assert_eq!(got[..2], source[1..3], "{case}");
                assert_eq!(got[2][..4], source[3][..4], "{case}");
                assert_eq!(got[3][..2], new, "{case}");
                assert_eq!(got[3][4], source[3][4], "{case}");
                assert_eq!(got[4][..2], to, "{case}");
                for w in [got[2][4], got[3][3]] {
                    assert!((w - middle).abs() <= width_within, "{case} {w} {middle}");
                }
            }
        }
    }
}

/// A closed square. Only its closing segment, from vertex 3 back to vertex 0, tapers (2 to 8).
fn closing(bulge: f64) -> Vec<[f64; 5]> {
    vec![
        [0., 0., 0., 1., 6.],
        [100., 0., 0., 0., 0.],
        [100., 100., 0., 4., 4.],
        [0., 100., bulge, 2., 8.],
    ]
}

/// Both inserts into the closing segment, in either order of the two entries. Before vertex 0
/// is (0,20) and appended is (-30,60), so the segment runs 3, (-30,60), (0,20), 0 in parts of
/// 50, 50 and 20.
fn around_the_seam(before: Option<f64>, after: Option<f64>) -> [Vec<Value>; 2] {
    let entry = |index: usize, point: [f64; 2], bulge: Option<f64>| {
        let mut entry = json!({"index": index, "insert": point});
        if let Some(bulge) = bulge {
            entry["bulge"] = json!(bulge);
        }
        entry
    };
    let first = entry(0, [0., 20.], before);
    let last = entry(4, [-30., 60.], after);
    [vec![first.clone(), last.clone()], vec![last, first]]
}

/// A drawing with `rows` as a closed polyline of the kind asked for.
fn closed_source(
    rows: &[[f64; 5]],
    two_d: bool,
    format: (&str, DxfVersion),
) -> (tempfile::TempDir, PathBuf, Handle) {
    let mut doc = CadDocument::new();
    let h = shaped_entity(&mut doc, rows, true, two_d);
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, format);
    (dir, src, h)
}

#[test]
fn two_inserts_into_a_closing_arc_both_need_their_bulge() {
    for format in [DXF, ("dwg", DxfVersion::AC1032)] {
        for two_d in [false, true] {
            let (_dir, src, h) = closed_source(&closing(0.5), two_d, format);
            let given = [None, Some(0.25)];
            let mut run = 0;
            for (before, after) in given.iter().flat_map(|&b| given.map(|a| (b, a))) {
                for mut edits in around_the_seam(before, after) {
                    run += 1;
                    // Without the bulge of the vertex before, even two bulges are not enough.
                    refused(
                        &src,
                        json!([set(h, json!({"vertex_edits": edits}))]),
                        "bulge of both parts",
                    );
                    edits.push(json!({"index": 3, "bulge": 0.125}));
                    let ops = json!([set(h, json!({"vertex_edits": edits}))]);
                    if before.is_none() || after.is_none() {
                        refused(&src, ops, "bulge of both parts");
                        continue;
                    }
                    let (out, _) = edit(&src, &format!("seam-{run}"), ops);
                    let got = read_rows(&read(&out), h, two_d);
                    near(
                        &got,
                        &[
                            [0., 20., 0.25, 7., 8.],
                            closing(0.)[0],
                            closing(0.)[1],
                            closing(0.)[2],
                            [0., 100., 0.125, 2., 4.5],
                            [-30., 60., 0.25, 4.5, 7.],
                        ],
                    );
                }
            }
        }
    }
}

/// The closing segment has one taper, shared by length among all the parts it is divided in.
#[test]
fn two_inserts_into_a_closing_straight_segment_share_its_taper() {
    for format in [DXF, ("dwg", DxfVersion::AC1032)] {
        for two_d in [false, true] {
            let (_dir, src, h) = closed_source(&closing(0.), two_d, format);
            let given = [None, Some(0.25)];
            let mut run = 0;
            for (before, after) in given.iter().flat_map(|&b| given.map(|a| (b, a))) {
                for edits in around_the_seam(before, after) {
                    run += 1;
                    let ops = json!([set(h, json!({"vertex_edits": edits}))]);
                    let (out, _) = edit(&src, &format!("seam-{run}"), ops);
                    near(
                        &read_rows(&read(&out), h, two_d),
                        &[
                            [0., 20., before.unwrap_or(0.), 7., 8.],
                            closing(0.)[0],
                            closing(0.)[1],
                            closing(0.)[2],
                            [0., 100., 0., 2., 4.5],
                            [-30., 60., after.unwrap_or(0.), 4.5, 7.],
                        ],
                    );
                }
            }
        }
    }
}

/// With an end vertex gone too, the closing segment is the straight one that joins the ends
/// left, and both inserts divide that one.
#[test]
fn two_inserts_and_a_removed_end_vertex_divide_the_joined_closing_segment() {
    for two_d in [false, true] {
        let (_dir, src, h) = closed_source(&closing(0.5), two_d, DXF);
        let run = |name: &str, edits: Value| {
            let (out, _) = edit(&src, name, json!([set(h, json!({"vertex_edits": edits}))]));
            read_rows(&read(&out), h, two_d)
        };
        // From vertex 3 to vertex 1, 2 to 6: parts of 60, 80 and 100.
        let first = run(
            "first",
            json!([{"index": 0, "remove": true}, {"index": 0, "insert": [0, 0]},
                {"index": 4, "insert": [48, 64]}]),
        );
        near(
            &first,
            &[
                [0., 0., 0., 4. + 1. / 3., 6.],
                closing(0.)[1],
                closing(0.)[2],
                [0., 100., 0., 2., 3.],
                [48., 64., 0., 3., 4. + 1. / 3.],
            ],
        );
        // From vertex 2 to vertex 0, 4 to 8: parts of 60, 80 and 100.
        let last = run(
            "last",
            json!([{"index": 3, "remove": true}, {"index": 0, "insert": [0, 100]},
                {"index": 4, "insert": [64, 148]}]),
        );
        near(
            &last,
            &[
                [0., 100., 0., 6. + 1. / 3., 8.],
                closing(0.)[0],
                closing(0.)[1],
                [100., 100., 0., 4., 5.],
                [64., 148., 0., 5., 6. + 1. / 3.],
            ],
        );
    }
}

/// Opening drops the last segment of the result, so that one part of the closing arc needs no
/// bulge; it could not take one.
#[test]
fn opening_asks_no_bulge_for_the_part_of_the_closing_arc_that_it_drops() {
    let (_dir, src, h) = closed_source(&closing(0.5), false, DXF);
    let run = |name: &str, edits: Value| {
        let ops = json!([set(h, json!({"closed": false, "vertex_edits": edits}))]);
        let (out, _) = edit(&src, name, ops);
        light(&read(&out), h)
    };
    let before = json!({"index": 0, "insert": [0, 20], "bulge": 0.25});
    let after = json!({"index": 4, "insert": [0, 70]});
    let prior = json!({"index": 3, "bulge": 0.125});
    assert_eq!(run("both", json!([before, after, prior])).vertices.len(), 6);
    assert_eq!(run("before", json!([before])).vertices.len(), 5);
    assert_eq!(run("after", json!([after, prior])).vertices.len(), 5);
}

/// A unit square with its last vertex `gap` beside the first one, `offset` from the origin.
fn nearly_back(offset: f64, gap: f64) -> Vec<[f64; 5]> {
    [[0., 0.], [1., 0.], [1., 1.], [gap, 0.]]
        .map(|[x, y]| [x + offset, y + offset, 0., 0., 0.])
        .to_vec()
}

/// Only an exact repeat is one place, so the same shape has the same outcome at the origin and
/// 1e8 units from it. 2^-26 is the gap between two coordinates at 1e8, 2^-21 is about 5e-7.
#[test]
fn places_are_one_only_when_their_coordinates_are_equal_wherever_the_drawing_is() {
    for offset in [0., 1e6, 1e8] {
        for gap in [0., 2.0_f64.powi(-26), 2.0_f64.powi(-21)] {
            assert_eq!((offset + gap) - offset, gap);
            assert_eq!((offset + 1. + gap) - (offset + 1.), gap);
            for format in FORMATS {
                for two_d in [false, true] {
                    let case = format!("{format:?} {offset:e} {gap:e} 2d={two_d}");
                    let source = nearly_back(offset, gap);
                    let mut doc = CadDocument::new();
                    let h = shaped_entity(&mut doc, &source, false, two_d);
                    let dir = tempfile::tempdir().unwrap();
                    let src = save(dir.path(), doc, format);
                    assert_eq!(read_rows(&read(&src), h, two_d), source, "{case}");

                    let (out, report) =
                        edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
                    let repeats = gap == 0.;
                    assert_eq!(
                        report["changes"][0]["removed_closing_vertex"] == true,
                        repeats,
                        "{case} {report}"
                    );
                    let kept = if repeats { 3 } else { 4 };
                    assert_eq!(read_rows(&read(&out), h, two_d), source[..kept], "{case}");

                    // Vertex 2 moved next to vertex 1.
                    let to = [offset + 1. + gap, offset];
                    let onto = json!([set(h, json!({"vertex_edits": [{"index": 2, "move": to}]}))]);
                    if repeats {
                        refused(&src, onto, "zero length");
                    } else {
                        let (out, _) = edit(&src, "near", onto);
                        assert_eq!(read_rows(&read(&out), h, two_d)[2][..2], to, "{case}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_spline_is_refused_with_the_reason() {
    let mut doc = CadDocument::new();
    let points = [[0., 0.], [20., 60.], [60., 80.], [100., 20.]];
    let controls = points.map(|[x, y]| Vector3::new(x, y, 0.)).to_vec();
    let spline = acadrust::entities::Spline::from_control_points(3, controls);
    let h = doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    for (fields, why) in [
        (json!({"closed": true}), "require an LWPOLYLINE"),
        (json!({"reverse": true}), "require an LWPOLYLINE"),
        (
            json!({"control_point_edits": [{"index": 0, "move": [1, 1]}]}),
            "editing a SPLINE",
        ),
        (
            json!({"fit_point_edits": [{"index": 0, "move": [1, 1]}]}),
            "editing a SPLINE",
        ),
        (json!({"fit_tolerance": 1}), "editing a SPLINE"),
        (json!({"to_polyline": true}), "editing a SPLINE"),
    ] {
        refused(&src, json!([set(h, fields)]), why);
    }
}
