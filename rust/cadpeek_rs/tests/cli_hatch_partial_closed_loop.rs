#![cfg(feature = "cli")]
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
        Circle, Hatch, LwPolyline, LwVertex,
    },
    CadDocument, DwgReader, DwgWriter, EntityType, Handle, Vector2, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;

fn create_dwg(out: &Path, spec: Value) {
    _rust_core::drawing::create(&spec, out.to_str().unwrap()).expect("create dwg");
}

fn edit_dwg(src: &Path, out: &Path, ops: Value) -> Result<Value, String> {
    let ver = _rust_core::scene_ir::drawing_snapshot_version(src).unwrap();
    let req = json!({
        "snapshot_version": ver,
        "operations": ops,
    });
    _rust_core::drawing::edit(src.to_str().unwrap(), &req, out.to_str().unwrap())
}

fn find_single(doc: &CadDocument, pred: impl Fn(&EntityType) -> bool) -> Handle {
    doc.entities()
        .find(|e| pred(e))
        .expect("entity not found")
        .common()
        .handle
}

#[test]
fn partial_move_circle_hole_and_outer_poly_keep_associative_hatch() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hatch_542.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"sq","points":[[0,0],[200,0],[200,200],[0,200]]},
                {"type":"circle","layer":"0","id":"c","center":[100,100],"radius":40},
                {"type":"hatch","layer":"0","refs":["sq"],"hole_refs":["c"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let sq_h = find_single(&doc0, |e| matches!(e, EntityType::LwPolyline(_)));
    let c_h = find_single(&doc0, |e| matches!(e, EntityType::Circle(_)));
    let hatch_h = find_single(&doc0, |e| matches!(e, EntityType::Hatch(_)));

    // 1. Move only the circle hole by (30, 0).
    let out1 = dir.path().join("moved_hole.dwg");
    let res1 = edit_dwg(
        &src,
        &out1,
        json!([{"op":"move","handle_hex":format!("{:X}", c_h.value()),"etype":"CIRCLE","delta":[30,0]}]),
    )
    .expect("moving hole strictly inside outer boundary must succeed");
    assert_eq!(res1["associations_updated"], true, "{res1}");
    assert_ne!(res1["degraded"], true, "{res1}");
    assert!(
        !res1.to_string().contains("association_detached_fallback"),
        "{res1}"
    );
    assert!(
        res1["impact"]["modified"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v == &json!(format!("{:X}", hatch_h.value())))),
        "hatch must be reported modified: {res1}"
    );

    let doc1 = DwgReader::from_file(&out1).unwrap().read().unwrap();
    let EntityType::Hatch(h1) = doc1.get_entity(hatch_h).unwrap() else {
        panic!("missing hatch");
    };
    assert!(h1.is_associative);
    assert!(h1.is_solid);
    assert_eq!(h1.pattern.name, "SOLID");
    assert_eq!(h1.paths.len(), 2);
    assert_eq!(h1.paths[0].boundary_handles, [sq_h]);
    assert_eq!(h1.paths[1].boundary_handles, [c_h]);
    match h1.paths[1].edges.as_slice() {
        [BoundaryEdge::CircularArc(arc)] => {
            assert_eq!(arc.center, Vector2::new(130.0, 100.0));
            assert_eq!(arc.radius, 40.0);
        }
        other => panic!("unexpected hole edge: {other:?}"),
    }
    assert!(doc1.get_entity(c_h).unwrap().common().reactors.contains(&hatch_h));
    assert!(doc1.get_entity(sq_h).unwrap().common().reactors.contains(&hatch_h));

    // 2. Now move only the outer square by (10, -5) while hole stays strictly inside.
    let out2 = dir.path().join("moved_outer.dwg");
    let res2 = edit_dwg(
        &out1,
        &out2,
        json!([{"op":"move","handle_hex":format!("{:X}", sq_h.value()),"etype":"LWPOLYLINE","delta":[10,-5]}]),
    )
    .expect("moving outer loop while keeping hole inside must succeed");
    assert_eq!(res2["associations_updated"], true, "{res2}");
    let doc2 = DwgReader::from_file(&out2).unwrap().read().unwrap();
    let EntityType::Hatch(h2) = doc2.get_entity(hatch_h).unwrap() else {
        panic!("missing hatch");
    };
    assert!(h2.is_associative);
    match h2.paths[0].edges.as_slice() {
        [BoundaryEdge::Polyline(p)] => {
            assert_eq!(p.vertices[0], Vector3::new(10.0, -5.0, 0.0));
            assert_eq!(p.vertices[2], Vector3::new(210.0, 195.0, 0.0));
        }
        other => panic!("unexpected outer edge: {other:?}"),
    }
    match h2.paths[1].edges.as_slice() {
        [BoundaryEdge::CircularArc(arc)] => {
            assert_eq!(arc.center, Vector2::new(130.0, 100.0));
        }
        other => panic!("unexpected hole edge: {other:?}"),
    }
}

#[test]
fn partial_move_preserves_pattern_metadata_and_handles_bulge_gt_one() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("patterned_bulge.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {
                    "type": "polyline",
                    "layer": "0",
                    "closed": true,
                    "id": "outer",
                    "points": [[0,0],[200,0],[200,200],[0,200]],
                    "bulges": [0, 1.5, 0, 0]
                },
                {"type":"circle","layer":"0","id":"hole","center":[100,100],"radius":25},
                {
                    "type": "hatch",
                    "layer": "0",
                    "refs": ["outer"],
                    "hole_refs": ["hole"],
                    "associative": true,
                    "pattern": "ANSI31",
                    "pattern_scale": 2.5,
                    "pattern_angle": 30.0,
                    "origin": [12.0, 34.0]
                }
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let c_h = find_single(&doc0, |e| matches!(e, EntityType::Circle(_)));
    let hatch_h = find_single(&doc0, |e| matches!(e, EntityType::Hatch(_)));
    let orig_origin = match doc0.get_entity(hatch_h).unwrap() {
        EntityType::Hatch(h) => (h.pattern.clone(), h.pattern_scale, h.pattern_angle, h.stored_pattern_origin()),
        _ => unreachable!(),
    };

    let out = dir.path().join("out.dwg");
    let res = edit_dwg(
        &src,
        &out,
        json!([{"op":"move","handle_hex":format!("{:X}", c_h.value()),"etype":"CIRCLE","delta":[20,10]}]),
    )
    .expect("bulged outer loop + circle hole move must succeed");
    assert_eq!(res["associations_updated"], true, "{res}");

    let doc1 = DwgReader::from_file(&out).unwrap().read().unwrap();
    let EntityType::Hatch(h1) = doc1.get_entity(hatch_h).unwrap() else {
        panic!("missing hatch");
    };
    assert!(h1.is_associative);
    assert_eq!(h1.pattern, orig_origin.0);
    assert_eq!(h1.pattern_scale, orig_origin.1);
    assert_eq!(h1.pattern_angle, orig_origin.2);
    assert_eq!(h1.stored_pattern_origin(), orig_origin.3);
}

#[test]
fn invalid_hole_moves_and_seed_crossings_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hatch_invalid.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"sq","points":[[0,0],[200,0],[200,200],[0,200]]},
                {"type":"circle","layer":"0","id":"c","center":[100,100],"radius":40},
                {"type":"hatch","layer":"0","refs":["sq"],"hole_refs":["c"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let c_h = find_single(&doc0, |e| matches!(e, EntityType::Circle(_)));
    let h_hex = format!("{:X}", c_h.value());

    for (name, delta) in [("tangent", [60, 0]), ("crossing", [65, 0]), ("outside", [200, 0])] {
        let out = dir.path().join(format!("{name}.dwg"));
        let err = edit_dwg(
            &src,
            &out,
            json!([{"op":"move","handle_hex":h_hex,"etype":"CIRCLE","delta":delta}]),
        );
        assert!(err.is_err(), "{name} move should be refused: {err:?}");
        assert!(!out.exists(), "{name} should not write output");
    }

    // Seed-point crossing: explicit seed at (145, 100) starts outside circle (r=40 @ 100,100)
    // and would end up inside circle (r=40 @ 130,100).
    let mut doc = CadDocument::new();
    let sq = doc
        .add_entity(EntityType::LwPolyline(LwPolyline {
            is_closed: true,
            vertices: [
                (0.0, 0.0),
                (200.0, 0.0),
                (200.0, 200.0),
                (0.0, 200.0),
            ]
            .into_iter()
            .map(|(x, y)| LwVertex::from_coords(x, y))
            .collect(),
            ..Default::default()
        }))
        .unwrap();
    let c = doc
        .add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::new(100.0, 100.0, 0.0),
            40.0,
        )))
        .unwrap();
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    hatch.seed_points.push(Vector2::new(145.0, 100.0));
    let mut p0 = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    p0.flags.set_external(true);
    p0.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        vec![
            Vector2::new(0.0, 0.0),
            Vector2::new(200.0, 0.0),
            Vector2::new(200.0, 200.0),
            Vector2::new(0.0, 200.0),
        ],
        true,
    )));
    p0.boundary_handles.push(sq);
    hatch.add_path(p0);
    // Semicircle polyline encoding for circle hole (AutoCAD picked-loop form).
    let mut p1 = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    p1.flags.set_derived(true);
    p1.add_edge(BoundaryEdge::Polyline(PolylineEdge {
        vertices: vec![Vector3::new(60.0, 100.0, 1.0), Vector3::new(140.0, 100.0, 1.0)],
        is_closed: true,
    }));
    p1.boundary_handles.push(c);
    hatch.add_path(p1);
    let hh = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    doc.get_entity_mut(sq).unwrap().common_mut().reactors.push(hh);
    doc.get_entity_mut(c).unwrap().common_mut().reactors.push(hh);
    let seeded_src = dir.path().join("seeded.dwg");
    DwgWriter::write_to_file(&seeded_src, &doc).unwrap();

    // Moving by (30, 0) crosses seed (145, 100) -> refused.
    let err = edit_dwg(
        &seeded_src,
        &dir.path().join("seed_cross.dwg"),
        json!([{"op":"move","handle_hex":format!("{:X}", c.value()),"etype":"CIRCLE","delta":[30,0]}]),
    );
    assert!(err.is_err(), "seed crossing should be refused: {err:?}");

    // Moving by (0, 20) keeps seed (145, 100) outside circle -> succeeds and preserves semicircle encoding.
    let ok_out = dir.path().join("seed_ok.dwg");
    let res = edit_dwg(
        &seeded_src,
        &ok_out,
        json!([{"op":"move","handle_hex":format!("{:X}", c.value()),"etype":"CIRCLE","delta":[0,20]}]),
    )
    .expect("moving semicircle hole without crossing seed must succeed");
    assert_eq!(res["associations_updated"], true, "{res}");
    let saved = DwgReader::from_file(&ok_out).unwrap().read().unwrap();
    let EntityType::Hatch(sh) = saved.get_entity(hh).unwrap() else {
        panic!("missing hatch");
    };
    match sh.paths[1].edges.as_slice() {
        [BoundaryEdge::Polyline(p)] => {
            assert_eq!(p.vertices, vec![Vector3::new(60.0, 120.0, 1.0), Vector3::new(140.0, 120.0, 1.0)]);
        }
        other => panic!("expected preserved semicircle polyline, got {other:?}"),
    }
}
