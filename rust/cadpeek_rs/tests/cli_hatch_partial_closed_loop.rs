#![cfg(feature = "cli")]
use _rust_core::stats_impl;
use _rust_core::render::render_file_ex;
use _rust_core::svg_labels::{export_svg_to_vec, SvgExportMemOpts};
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
        Circle, Hatch, Line, LwPolyline, LwVertex,
    },
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Vector2, Vector3,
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

fn read_cad(path: &Path) -> CadDocument {
    if path.extension().and_then(|e| e.to_str()) == Some("dxf") {
        DxfReader::from_file(path).unwrap().read().unwrap()
    } else {
        DwgReader::from_file(path).unwrap().read().unwrap()
    }
}

fn edit_with_mode(src: &Path, out: &Path, ops: Value, strict: bool) -> Result<Value, String> {
    let ver = _rust_core::scene_ir::drawing_snapshot_version(src).unwrap();
    let spec_path = out.with_extension("spec.json");
    let req = json!({
        "snapshot_version": ver,
        "strict": strict,
        "operations": ops,
    });
    std::fs::write(&spec_path, req.to_string()).unwrap();
    _rust_core::drawing::edit_from_file_with_opts(
        src.to_str().unwrap(),
        spec_path.to_str().unwrap(),
        out.to_str().unwrap(),
        strict,
    )
    .map_err(|e| e.to_string())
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

#[test]
fn partial_scale_rotate_stretch_mirror_and_mixed_batch_recompute_without_degrading() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ["dwg", "dxf"] {
        let raw_src = dir.path().join(format!("base_{ext}.{ext}"));
        create_dwg(
            &raw_src,
            json!({
                "units": "mm",
                "entities": [
                    {"type":"polyline","layer":"0","closed":true,"id":"sq","points":[[0,0],[200,0],[200,200],[0,200]]},
                    {"type":"circle","layer":"0","id":"c","center":[100,100],"radius":40},
                    {
                        "type":"hatch","layer":"0","refs":["sq"],"hole_refs":["c"],
                        "associative":true,"pattern":"ANSI31","pattern_scale":2.0,
                        "pattern_angle":45.0,"origin":[5.0,7.0]
                    }
                ]
            }),
        );
        // Attach explicit XDATA to the hatch to prove XDATA survives partial boundary recomputation.
        let mut doc0 = read_cad(&raw_src);
        let sq_h = find_single(&doc0, |e| matches!(e, EntityType::LwPolyline(_)));
        let c_h = find_single(&doc0, |e| matches!(e, EntityType::Circle(_)));
        let hatch_h = find_single(&doc0, |e| matches!(e, EntityType::Hatch(_)));
        let mut rec = ExtendedDataRecord::new("ISSUE542_TEST");
        rec.values.push(XDataValue::String("keep_me".to_owned()));
        doc0.get_entity_mut(hatch_h)
            .unwrap()
            .common_mut()
            .extended_data
            .add_record(rec);
        let src = dir.path().join(format!("xdata_{ext}.{ext}"));
        if ext == "dwg" {
            DwgWriter::write_to_file(&src, &doc0).unwrap();
        } else {
            DxfWriter::new(&doc0).write_to_file(&src).unwrap();
        }
        let orig_doc = read_cad(&src);
        let orig_hatch = match orig_doc.get_entity(hatch_h).unwrap() {
            EntityType::Hatch(h) => h.clone(),
            _ => unreachable!(),
        };
        let sq_hex = format!("{:X}", sq_h.value());
        let c_hex = format!("{:X}", c_h.value());

        let cases: Vec<(&str, Value, f64)> = vec![
            (
                "scale_hole",
                json!([{"op":"scale","handle_hex":c_hex,"etype":"CIRCLE","center":[100,100],"factor":0.5}]),
                40_000.0 - std::f64::consts::PI * 20.0 * 20.0,
            ),
            (
                "rotate_outer",
                json!([{"op":"rotate","handle_hex":sq_hex,"etype":"LWPOLYLINE","center":[100,100],"angle_deg":15}]),
                40_000.0 - std::f64::consts::PI * 40.0 * 40.0,
            ),
            (
                "scale_outer",
                json!([{"op":"scale","handle_hex":sq_hex,"etype":"LWPOLYLINE","center":[100,100],"factor":1.25}]),
                62_500.0 - std::f64::consts::PI * 40.0 * 40.0,
            ),
            (
                "stretch_outer",
                json!([{"op":"stretch","handles":[sq_hex],"box":[[190,-10],[210,210]],"delta":[50,0]}]),
                50_000.0 - std::f64::consts::PI * 40.0 * 40.0,
            ),
            (
                "mixed_diff_moves",
                json!([
                    {"op":"move","handle_hex":sq_hex,"etype":"LWPOLYLINE","delta":[10,0]},
                    {"op":"move","handle_hex":c_hex,"etype":"CIRCLE","delta":[35,5]}
                ]),
                40_000.0 - std::f64::consts::PI * 40.0 * 40.0,
            ),
            (
                "mixed_move_and_scale",
                json!([
                    {"op":"move","handle_hex":sq_hex,"etype":"LWPOLYLINE","delta":[10,0]},
                    {"op":"scale","handle_hex":c_hex,"etype":"CIRCLE","center":[100,100],"factor":0.75}
                ]),
                40_000.0 - std::f64::consts::PI * 30.0 * 30.0,
            ),
        ];

        for (label, ops, expected_area) in cases {
            for strict in [true, false] {
                let out = dir.path().join(format!("{label}_{ext}_s{strict}.{ext}"));
                let res = edit_with_mode(&src, &out, ops.clone(), strict)
                    .unwrap_or_else(|e| panic!("{label} ({ext}, strict={strict}) failed: {e}"));
                assert_eq!(res["ok"], true, "{label}: {res}");
                assert_eq!(res["associations_updated"], true, "{label}: {res}");
                assert_ne!(res["degraded"], true, "{label} must not degrade: {res}");
                assert!(!res.to_string().contains("association_detached_fallback"), "{label}: {res}");

                let saved = read_cad(&out);
                let EntityType::Hatch(h) = saved.get_entity(hatch_h).unwrap() else {
                    panic!("missing hatch for {label}");
                };
                assert!(h.is_associative, "{label} lost associativity");
                assert_eq!(h.paths[0].boundary_handles, [sq_h]);
                assert_eq!(h.paths[1].boundary_handles, [c_h]);
                assert_eq!(h.pattern.name, orig_hatch.pattern.name);
                assert!((h.pattern_scale - orig_hatch.pattern_scale).abs() < 1e-9);
                assert!((h.pattern_angle - orig_hatch.pattern_angle).abs() < 1e-9);
                assert_eq!(h.stored_pattern_origin(), orig_hatch.stored_pattern_origin());
                assert!(
                    h.common.extended_data.records().iter().any(|r| r.application_name == "ISSUE542_TEST"),
                    "{label} ({ext}) lost hatch XDATA"
                );
                let area = h.area().expect("hatch area");
                assert!(
                    (area - expected_area).abs() < 1.0,
                    "{label} ({ext}): expected area ~{expected_area}, got {area}"
                );
            }
        }
    }
}

#[test]
fn cross_pipeline_area_and_visual_conservation_after_hole_recompute() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("visual_hole.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"sq","points":[[0,0],[200,0],[200,200],[0,200]]},
                {"type":"circle","layer":"0","id":"c","center":[65,100],"radius":30},
                {"type":"hatch","layer":"0","refs":["sq"],"hole_refs":["c"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let doc0 = read_cad(&src);
    let c_h = find_single(&doc0, |e| matches!(e, EntityType::Circle(_)));
    let hatch_h = find_single(&doc0, |e| matches!(e, EntityType::Hatch(_)));
    let c_hex = format!("{:X}", c_h.value());

    // Step 1: Move hole from (65, 100) to (135, 100); Step 2: shrink radius 30 -> 20.
    let mid = dir.path().join("visual_hole_step1.dwg");
    let res1 = edit_with_mode(
        &src,
        &mid,
        json!([{"op":"move","handle_hex":c_hex,"etype":"CIRCLE","delta":[70,0]}]),
        true,
    )
    .expect("move hole must succeed");
    assert_eq!(res1["associations_updated"], true, "{res1}");
    assert_ne!(res1["degraded"], true, "{res1}");

    let out = dir.path().join("visual_hole_moved.dwg");
    let res2 = edit_with_mode(
        &mid,
        &out,
        json!([{"op":"scale","handle_hex":c_hex,"etype":"CIRCLE","center":[135,100],"factor":2.0/3.0}]),
        true,
    )
    .expect("scale hole must succeed");
    assert_eq!(res2["associations_updated"], true, "{res2}");
    assert_ne!(res2["degraded"], true, "{res2}");

    let expected_net = 200.0 * 200.0 - std::f64::consts::PI * 20.0 * 20.0;
    let saved = read_cad(&out);
    let EntityType::Hatch(h) = saved.get_entity(hatch_h).unwrap() else {
        panic!("missing hatch");
    };
    let entity_area = h.area().expect("entity hatch area");
    assert!((entity_area - expected_net).abs() < 1.0, "entity_area={entity_area} expected={expected_net}");

    // Cross-pipeline measure check (`stats_impl` hatch_area).
    let stats = stats_impl(out.to_str().unwrap(), "Model", false, None, None)
        .expect("measure stats");
    let measured = stats.hatch_area;
    assert!(
        (measured - expected_net).abs() < 5.0,
        "measured={measured} expected={expected_net}"
    );

    // Visual PNG check: old hole center (65, 100) must now have dark hatch fill,
    // and new hole center (135, 100) must now be white background!
    let png_path = dir.path().join("visual_hole_moved.png");
    render_file_ex(
        out.to_str().unwrap(),
        png_path.to_str().unwrap(),
        "Model",
        false,
        "light",
        Some((0.0, 0.0, 200.0, 200.0)),
        400,
        4096,
        None,
        None,
        false,
    )
    .expect("render PNG");
    let img = image::open(&png_path).expect("open PNG").to_rgb8();
    let (w, ht) = img.dimensions();
    let pixel_at = |wx: f64, wy: f64| {
        let px = ((wx / 200.0) * f64::from(w)).round().clamp(0.0, f64::from(w - 1)) as u32;
        let py = (((200.0 - wy) / 200.0) * f64::from(ht)).round().clamp(0.0, f64::from(ht - 1)) as u32;
        *img.get_pixel(px, py)
    };
    let old_center = pixel_at(65.0, 100.0);
    let new_center = pixel_at(135.0, 100.0);
    assert!(old_center[0] < 120, "old hole center (65,100) should now be filled hatch, got {old_center:?}");
    assert!(new_center[0] > 235, "new hole center (135,100) should now be hollow white, got {new_center:?}");

    // SVG export succeeds and contains the hatch path.
    let (_svg_out, svg_bytes) = export_svg_to_vec(&SvgExportMemOpts {
        path: out.to_str().unwrap(),
        layout: "Model",
        auto_rotate: false,
        theme: "light",
        bbox_override: Some((0.0, 0.0, 200.0, 200.0)),
        max_px: 400,
        ctb_path: None,
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .expect("export SVG");
    let svg = String::from_utf8(svg_bytes).unwrap();
    assert!(svg.contains("<path"), "SVG should contain rendered hatch path");
}

#[test]
fn multiple_holes_and_concentric_circles_recompute_and_reject_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("two_holes.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"sq","points":[[0,0],[300,0],[300,200],[0,200]]},
                {"type":"circle","layer":"0","id":"c1","center":[80,100],"radius":25},
                {"type":"circle","layer":"0","id":"c2","center":[220,100],"radius":25},
                {"type":"hatch","layer":"0","refs":["sq"],"hole_refs":["c1","c2"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let doc0 = read_cad(&src);
    let mut circles: Vec<(Handle, f64)> = doc0
        .entities()
        .filter_map(|e| match e {
            EntityType::Circle(c) => Some((c.common.handle, c.center.x)),
            _ => None,
        })
        .collect();
    circles.sort_by(|a, b| a.1.total_cmp(&b.1));
    let (c1, c2) = (circles[0].0, circles[1].0);
    let hatch_h = find_single(&doc0, |e| matches!(e, EntityType::Hatch(_)));

    // Move only c1 by (20, 0) -> (100, 100), still strictly inside outer and disjoint from c2.
    let ok_out = dir.path().join("two_holes_ok.dwg");
    let res = edit_with_mode(
        &src,
        &ok_out,
        json!([{"op":"move","handle_hex":format!("{:X}", c1.value()),"etype":"CIRCLE","delta":[20,0]}]),
        true,
    )
    .expect("moving one of two disjoint holes must succeed");
    assert_eq!(res["associations_updated"], true, "{res}");
    let saved = read_cad(&ok_out);
    let EntityType::Hatch(h) = saved.get_entity(hatch_h).unwrap() else { panic!() };
    assert!(h.is_associative && h.paths.len() == 3);
    assert_eq!(h.paths[2].boundary_handles, [c2]);

    // Move c1 to overlap c2 (delta=[110, 0] -> distance 30 < 50) or touch c2 (delta=[90, 0]).
    for (tag, dx) in [("touch_hole", 90.0), ("overlap_hole", 110.0)] {
        let strict_out = dir.path().join(format!("{tag}_strict.dwg"));
        assert!(
            edit_with_mode(
                &src,
                &strict_out,
                json!([{"op":"move","handle_hex":format!("{:X}", c1.value()),"etype":"CIRCLE","delta":[dx,0]}]),
                true,
            )
            .is_err(),
            "{tag} must be refused in strict mode"
        );
        assert!(!strict_out.exists());

        let lossy_out = dir.path().join(format!("{tag}_lossy.dwg"));
        let res = edit_with_mode(
            &src,
            &lossy_out,
            json!([{"op":"move","handle_hex":format!("{:X}", c1.value()),"etype":"CIRCLE","delta":[dx,0]}]),
            false,
        )
        .expect("non-strict fallback must succeed cleanly");
        assert_eq!(res["degraded"], true, "{tag}: {res}");
        assert!(res["degraded_reasons"].to_string().contains("association_detached_fallback"), "{res}");
    }

    // Concentric pure-circle hatch: scaling ONLY inner circle hole succeeds in strict mode!
    let conc_src = dir.path().join("concentric.dwg");
    create_dwg(
        &conc_src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"circle","layer":"0","id":"outer","center":[100,100],"radius":80},
                {"type":"circle","layer":"0","id":"inner","center":[100,100],"radius":25},
                {"type":"hatch","layer":"0","refs":["outer"],"hole_refs":["inner"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let cdoc = read_cad(&conc_src);
    let inner_h = cdoc
        .entities()
        .find_map(|e| match e {
            EntityType::Circle(c) if c.radius < 50.0 => Some(c.common.handle),
            _ => None,
        })
        .unwrap();
    let chatch_h = find_single(&cdoc, |e| matches!(e, EntityType::Hatch(_)));
    let conc_out = dir.path().join("concentric_scaled.dwg");
    let cres = edit_with_mode(
        &conc_src,
        &conc_out,
        json!([{"op":"scale","handle_hex":format!("{:X}", inner_h.value()),"etype":"CIRCLE","center":[100,100],"factor":2.0}]),
        true,
    )
    .expect("scaling inner circle inside outer circle must succeed");
    assert_eq!(cres["associations_updated"], true, "{cres}");
    let csaved = read_cad(&conc_out);
    let EntityType::Hatch(ch) = csaved.get_entity(chatch_h).unwrap() else { panic!() };
    assert!(ch.is_associative);
    let expected = std::f64::consts::PI * (80.0 * 80.0 - 50.0 * 50.0);
    assert!((ch.area().unwrap() - expected).abs() < 1.0);

    // Pure straight-polyline outer + hole: rotating only the inner polyline hole succeeds!
    let poly_src = dir.path().join("poly_pair.dwg");
    create_dwg(
        &poly_src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"outer","points":[[0,0],[200,0],[200,200],[0,200]]},
                {"type":"polyline","layer":"0","closed":true,"id":"hole","points":[[80,80],[120,80],[120,120],[80,120]]},
                {"type":"hatch","layer":"0","refs":["outer"],"hole_refs":["hole"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let pdoc = read_cad(&poly_src);
    let hole_h = pdoc
        .entities()
        .find_map(|e| match e {
            EntityType::LwPolyline(lp) if lp.vertices[0].location.x > 50.0 => Some(lp.common.handle),
            _ => None,
        })
        .unwrap();
    let phatch_h = find_single(&pdoc, |e| matches!(e, EntityType::Hatch(_)));
    let poly_out = dir.path().join("poly_pair_rot.dwg");
    let pres = edit_with_mode(
        &poly_src,
        &poly_out,
        json!([{"op":"rotate","handle_hex":format!("{:X}", hole_h.value()),"etype":"LWPOLYLINE","center":[100,100],"angle_deg":45}]),
        true,
    )
    .expect("rotating straight polyline hole inside straight polyline outer must succeed");
    assert_eq!(pres["associations_updated"], true, "{pres}");
    let psaved = read_cad(&poly_out);
    let EntityType::Hatch(ph) = psaved.get_entity(phatch_h).unwrap() else { panic!() };
    assert!(ph.is_associative);
    assert!((ph.area().unwrap() - (40_000.0 - 1_600.0)).abs() < 1.0);

    // Single-loop closed polyline stretched in-place recomputes its associative hatch cleanly!
    let single_src = dir.path().join("single_poly.dwg");
    create_dwg(
        &single_src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"room","points":[[0,0],[100,0],[100,100],[0,100]]},
                {"type":"hatch","layer":"0","refs":["room"],"associative":true,"pattern":"ANSI31"}
            ]
        }),
    );
    let sdoc = read_cad(&single_src);
    let room_h = find_single(&sdoc, |e| matches!(e, EntityType::LwPolyline(_)));
    let shatch_h = find_single(&sdoc, |e| matches!(e, EntityType::Hatch(_)));
    let single_out = dir.path().join("single_poly_stretched.dwg");
    let sres = edit_with_mode(
        &single_src,
        &single_out,
        json!([{"op":"stretch","handles":[format!("{:X}", room_h.value())],"box":[[90,-10],[110,110]],"delta":[40,0]}]),
        true,
    )
    .expect("stretching single closed polyline associative hatch must succeed");
    assert_eq!(sres["associations_updated"], true, "{sres}");
    let ssaved = read_cad(&single_out);
    let EntityType::Hatch(sh) = ssaved.get_entity(shatch_h).unwrap() else { panic!() };
    assert!(sh.is_associative);
    assert!((sh.area().unwrap() - 14_000.0).abs() < 1.0);
}

#[test]
fn falsification_invalid_transforms_deletes_and_composite_loops_refuse_safely() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("falsify.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"id":"sq","points":[[0,0],[200,0],[200,200],[0,200]]},
                {"type":"circle","layer":"0","id":"c","center":[150,150],"radius":35},
                {"type":"hatch","layer":"0","refs":["sq"],"hole_refs":["c"],"associative":true,"pattern":"SOLID"}
            ]
        }),
    );
    let doc0 = read_cad(&src);
    let sq_h = find_single(&doc0, |e| matches!(e, EntityType::LwPolyline(_)));
    let c_h = find_single(&doc0, |e| matches!(e, EntityType::Circle(_)));
    let sq_hex = format!("{:X}", sq_h.value());
    let c_hex = format!("{:X}", c_h.value());

    let invalid_ops = [
        ("scale_hole_past_outer", json!([{"op":"scale","handle_hex":c_hex,"etype":"CIRCLE","center":[150,150],"factor":2.5}])),
        ("scale_outer_across_hole", json!([{"op":"scale","handle_hex":sq_hex,"etype":"LWPOLYLINE","center":[100,100],"factor":0.5}])),
        ("rotate_outer_across_corner_hole", json!([{"op":"rotate","handle_hex":sq_hex,"etype":"LWPOLYLINE","center":[100,100],"angle_deg":45}])),
        ("stretch_outer_across_hole", json!([{"op":"stretch","handles":[sq_hex],"box":[[190,-10],[210,210]],"delta":[-50,0]}])),
        ("delete_hole", json!([{"op":"delete","handle_hex":c_hex,"etype":"CIRCLE"}])),
    ];
    for (tag, ops) in invalid_ops {
        let strict_out = dir.path().join(format!("{tag}_strict.dwg"));
        assert!(
            edit_with_mode(&src, &strict_out, ops.clone(), true).is_err(),
            "{tag} must be refused in strict mode"
        );
        assert!(!strict_out.exists(), "{tag} must not write strict output");

        let lossy_out = dir.path().join(format!("{tag}_lossy.dwg"));
        let res = edit_with_mode(&src, &lossy_out, ops, false)
            .unwrap_or_else(|e| panic!("{tag} non-strict fallback should succeed: {e}"));
        assert_eq!(res["degraded"], true, "{tag}: {res}");
        assert!(res["degraded_reasons"].to_string().contains("association_detached_fallback"), "{tag}: {res}");
    }

    // Multi-entity composite boundary (4 LINE edges): rotating 1 edge must be refused in strict mode.
    let mut comp = CadDocument::new();
    let pts = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)];
    let mut line_handles = Vec::new();
    let mut path = BoundaryPath::external();
    for i in 0..4 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % 4];
        let lh = comp
            .add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .unwrap();
        line_handles.push(lh);
        path.add_edge(BoundaryEdge::Line(acadrust::entities::hatch::LineEdge {
            start: Vector2::new(x0, y0),
            end: Vector2::new(x1, y1),
        }));
        path.boundary_handles.push(lh);
    }
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    hatch.add_path(path);
    let hh = comp.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for &lh in &line_handles {
        comp.get_entity_mut(lh).unwrap().common_mut().reactors.push(hh);
    }
    let comp_src = dir.path().join("composite_4lines.dwg");
    DwgWriter::write_to_file(&comp_src, &comp).unwrap();

    let comp_out = dir.path().join("composite_rot.dwg");
    assert!(
        edit_with_mode(
            &comp_src,
            &comp_out,
            json!([{"op":"rotate","handle_hex":format!("{:X}", line_handles[0].value()),"etype":"LINE","center":[50,0],"angle_deg":20}]),
            true,
        )
        .is_err(),
        "rotating one edge of a 4-LINE composite boundary must be refused in strict mode"
    );
    assert!(!comp_out.exists());

    // Every edge is translated, but by different deltas that push opposite edges
    // past each other (bottom above top, right left of left), so no valid loop can
    // be rebuilt. The partial recompute is tried first and must fail; the strict
    // refusal must still name the root cause (the mismatched sibling transform)
    // instead of only the internal loop-rebuild reason.
    let skew_out = dir.path().join("composite_skew.dwg");
    let skew_deltas = [[0.0, 150.0], [-150.0, 0.0], [0.0, -60.0], [10.0, 0.0]];
    let skew_ops: Vec<Value> = line_handles
        .iter()
        .zip(skew_deltas)
        .map(|(h, delta)| {
            json!({
                "op": "move",
                "handle_hex": format!("{:X}", h.value()),
                "etype": "LINE",
                "delta": delta,
            })
        })
        .collect();
    let err = edit_with_mode(&comp_src, &skew_out, Value::Array(skew_ops), true)
        .expect_err("non-uniform translation of every composite edge must be refused in strict mode");
    assert!(err.contains("does not match sibling boundary transform"), "{err}");
    assert!(err.contains("partial recompute"), "{err}");
    assert!(!skew_out.exists());
}

#[test]
fn stored_line_edges_on_lwpolyline_verify_stored_geometry_and_reject_stale_or_disconnected() {
    use acadrust::entities::hatch::{CircularArcEdge, LineEdge};

    let dir = tempfile::tempdir().unwrap();
    let build_doc = |stored_edges: Vec<BoundaryEdge>, file: &Path| -> (Handle, Handle, Handle) {
        let mut doc = CadDocument::new();
        let sq = doc
            .add_entity(EntityType::LwPolyline(LwPolyline {
                is_closed: true,
                vertices: [(0.0, 0.0), (200.0, 0.0), (200.0, 200.0), (0.0, 200.0)]
                    .into_iter()
                    .map(|(x, y)| LwVertex::from_coords(x, y))
                    .collect(),
                ..Default::default()
            }))
            .unwrap();
        let c = doc
            .add_entity(EntityType::Circle(Circle::from_center_radius(
                Vector3::new(100.0, 100.0, 0.0),
                30.0,
            )))
            .unwrap();
        let mut hatch = Hatch::solid();
        hatch.is_associative = true;
        let mut p0 = BoundaryPath::external();
        for edge in stored_edges {
            p0.add_edge(edge);
        }
        p0.boundary_handles.push(sq);
        hatch.add_path(p0);
        let mut p1 = BoundaryPath::with_flags(BoundaryPathFlags::DEFAULT);
        p1.add_edge(BoundaryEdge::CircularArc(CircularArcEdge {
            center: Vector2::new(100.0, 100.0),
            radius: 30.0,
            start_angle: 0.0,
            end_angle: std::f64::consts::TAU,
            counter_clockwise: true,
        }));
        p1.boundary_handles.push(c);
        hatch.add_path(p1);
        let hh = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
        doc.get_entity_mut(sq).unwrap().common_mut().reactors.push(hh);
        doc.get_entity_mut(c).unwrap().common_mut().reactors.push(hh);
        DwgWriter::write_to_file(file, &doc).unwrap();
        (sq, c, hh)
    };
    let line_edge = |x0: f64, y0: f64, x1: f64, y1: f64| {
        BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x0, y0),
            end: Vector2::new(x1, y1),
        })
    };

    // 1. Positive case: exact closed 4-LINE chain matching outer LWPOLYLINE rotates cleanly.
    let valid_src = dir.path().join("line_edges_valid.dwg");
    let (sq, _, hh) = build_doc(
        vec![
            line_edge(0.0, 0.0, 200.0, 0.0),
            line_edge(200.0, 0.0, 200.0, 200.0),
            line_edge(200.0, 200.0, 0.0, 200.0),
            line_edge(0.0, 200.0, 0.0, 0.0),
        ],
        &valid_src,
    );
    let valid_out = dir.path().join("line_edges_valid_rot.dwg");
    let res = edit_with_mode(
        &valid_src,
        &valid_out,
        json!([{"op":"rotate","handle_hex":format!("{:X}", sq.value()),"etype":"LWPOLYLINE","center":[100,100],"angle_deg":15}]),
        true,
    )
    .expect("valid LINE-encoded LWPOLYLINE outer rotation must succeed");
    assert_eq!(res["associations_updated"], true, "{res}");
    let saved = read_cad(&valid_out);
    let EntityType::Hatch(h) = saved.get_entity(hh).unwrap() else { panic!() };
    assert_eq!(h.paths[0].edges.len(), 4);
    assert!(h.paths[0].edges.iter().all(|e| matches!(e, BoundaryEdge::Line(_))));

    // 2. Negative falsification: stale/trimmed stored LINE edges do NOT match LWPOLYLINE -> refused.
    let stale_src = dir.path().join("line_edges_stale.dwg");
    let (stale_sq, stale_c, _) = build_doc(
        vec![
            line_edge(0.0, 0.0, 180.0, 0.0),
            line_edge(180.0, 0.0, 180.0, 200.0),
            line_edge(180.0, 200.0, 0.0, 200.0),
            line_edge(0.0, 200.0, 0.0, 0.0),
        ],
        &stale_src,
    );
    for (tag, ops) in [
        ("stale_rotate_outer", json!([{"op":"rotate","handle_hex":format!("{:X}", stale_sq.value()),"etype":"LWPOLYLINE","center":[100,100],"angle_deg":15}])),
        ("stale_scale_hole", json!([{"op":"scale","handle_hex":format!("{:X}", stale_c.value()),"etype":"CIRCLE","center":[100,100],"factor":0.5}])),
    ] {
        let out = dir.path().join(format!("{tag}.dwg"));
        assert!(
            edit_with_mode(&stale_src, &out, ops, true).is_err(),
            "{tag}: stale LINE edges must be refused in strict mode"
        );
        assert!(!out.exists(), "{tag}: must not publish output");
    }

    // 3. Negative falsification: disconnected LINE chain -> refused.
    let broken_src = dir.path().join("line_edges_broken.dwg");
    let (broken_sq, _, _) = build_doc(
        vec![
            line_edge(0.0, 0.0, 200.0, 0.0),
            line_edge(200.0, 0.0, 200.0, 200.0),
            line_edge(200.0, 200.0, 10.0, 200.0),
            line_edge(0.0, 200.0, 0.0, 0.0),
        ],
        &broken_src,
    );
    let broken_out = dir.path().join("line_edges_broken_out.dwg");
    assert!(
        edit_with_mode(
            &broken_src,
            &broken_out,
            json!([{"op":"rotate","handle_hex":format!("{:X}", broken_sq.value()),"etype":"LWPOLYLINE","center":[100,100],"angle_deg":15}]),
            true,
        )
        .is_err(),
        "disconnected LINE edge chain must be refused in strict mode"
    );
    assert!(!broken_out.exists());
}
