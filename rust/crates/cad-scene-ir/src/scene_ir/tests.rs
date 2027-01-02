//! Extracted from `scene_ir.rs` — unit test suite for `scene_ir`.
use super::*;
use acadrust::entities::{
    Arc, AttributeEntity, Circle, Line, LwPolyline, MText, Text,
};
use acadrust::objects::{Dictionary, SpatialFilter};
use acadrust::tables::{BlockRecord, Layer, TextStyle};
use acadrust::types::{Color, Vector2, Vector3};
use acadrust::DxfWriter;

#[test]
fn stitch_extreme_coordinate_ratio_keeps_the_same_closed_face() {
    // Ratios below and above 1e14 exercise the grid and the R-tree.
    for x in [0.0, 1e9] {
        let corners = [(x, 0.), (x + 3., 0.), (x + 3., 4.), (x, 4.)];
        let segments = (0..4).map(|i| {
            OpenSeg::straight(corners[i], corners[(i + 1) % 4], String::new())
        }).collect::<Vec<_>>();
        let (rings, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
            &segments, 1e-6, 1e-6, 1e-12, None, 100, Some(100), FacePolicy::default(), None,
        );
        assert!(!truncated && reason.is_none());
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].pts.len(), 4);
        for (a, b) in corners {
            assert!(rings[0].pts.contains(&[a, b]));
        }
    }
}

#[test]
fn gap_projection_preserves_endpoints_and_degenerate_segments() {
    let project = closest_point_on_segment;
    assert_eq!(project((2., 0.), (0., 0.), (4., 4.)), (1., 1.));
    assert_eq!(project((-1., 0.), (0., 0.), (4., 4.)), (0., 0.));
    assert_eq!(project((4., 4.), (4., 4.), (0., 0.)), (4., 4.));
    assert_eq!(project((7., 5.), (2., 2.), (2., 2.)), (2., 2.));
    assert_eq!(project((1., 1.), (0., 0.), (1e-200, 0.)), (0., 0.));
    // Reconstructing the second endpoint as a + (b - a) loses its low bits.
    assert_eq!(project((-2., 0.), (1e16, 0.), (1., 0.)), (1., 0.));
}

pub(super) fn add_xclip_to_insert(
    doc: &mut CadDocument,
    ins_handle: Handle,
    pts: Vec<Vector2>,
    inverted: bool,
) {
    let sf_h = doc.allocate_handle();
    let mut sf = SpatialFilter::new();
    sf.handle = sf_h;
    sf.boundary_points = pts;
    sf.display_enabled = true;

    let filter_h = doc.allocate_handle();
    let mut filter_dic = Dictionary::new();
    filter_dic.handle = filter_h;
    filter_dic.add_entry("SPATIAL", sf_h);

    let root_h = doc.allocate_handle();
    let mut root_dic = Dictionary::new();
    root_dic.handle = root_h;
    root_dic.owner = ins_handle;
    root_dic.add_entry("ACAD_FILTER", filter_h);

    sf.owner = filter_h;
    filter_dic.owner = root_h;

    if inverted {
        let inv_h = doc.allocate_handle();
        let mut inv_dic = Dictionary::new();
        inv_dic.handle = inv_h;
        inv_dic.owner = sf_h;
        let mut xr = acadrust::objects::XRecord::new();
        xr.handle = doc.allocate_handle();
        xr.owner = inv_h;
        xr.add_int16(70, 1);
        inv_dic.add_entry("ACAD_XREC_ROUNDTRIP", xr.handle);
        doc.objects.insert(xr.handle, ObjectType::XRecord(xr));
        doc.objects.insert(inv_h, ObjectType::Dictionary(inv_dic));
    }

    doc.objects
        .insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
    doc.objects
        .insert(filter_h, ObjectType::Dictionary(filter_dic));
    doc.objects
        .insert(root_h, ObjectType::Dictionary(root_dic));
}

#[test]
fn clip_edge_rect_contacts_are_scale_independent() {
    for scale in [1e-6, 1., 1e9] {
        let bb = [0., 0., 2. * scale, 2. * scale];
        let gap = 1e-12;
        for (a, b, expected) in [
            ([-1., 1.], [3., 1.], true),
            ([-1., 1.], [1., -1.], true),
            ([3., 2.], [1., 2.], true),
            ([-1., 0.], [0., 0.], true),
            ([1., 1.], [1., 1.], true),
            ([3., 1.], [3., 1.], false),
            ([-1., 0.], [-gap, 0.], false),
            ([-1., 1.], [1., -1. - gap], false),
            ([-1., 2. + gap], [3., 2. + gap], false),
        ] {
            let a = a.map(|v| v * scale);
            let b = b.map(|v| v * scale);
            assert_eq!(polygon_edges_intersect_bbox(&[a, b], bb), expected,
                       "segment {a:?} to {b:?} against {bb:?}");
        }
    }
    let diagonal = [[-1., -1.], [1., 1.]];
    assert!(polygon_edges_intersect_bbox(&diagonal, [0., 0., 0., 0.]));
    assert!(polygon_edges_intersect_bbox(&diagonal, [0., -1., 0., 1.]));
    assert!(!polygon_edges_intersect_bbox(&diagonal, [0., 0.5, 0., 1.]));
    assert!(!polygon_edges_intersect_bbox(&[], [0., 0., 1., 1.]));
}

#[test]
fn clip_points_respect_true_boundary_and_inversion() {
    for scale in [1e-6, 1., 1e9] {
        let poly = vec![[0., 0.], [scale, 0.], [scale, scale], [0., scale]];
        for inv in [false, true] {
            let clip = ActiveClip::new(poly.clone(), inv);
            assert_eq!(clip.passes(scale, scale / 2.), !inv);
            assert_eq!(clip.passes(scale * (1. - 1e-8), scale / 2.), !inv);
            assert_eq!(clip.passes(scale * (1. + 1e-8), scale / 2.), inv);
            assert_eq!(clip.passes_box([scale * (1. + 1e-8), 0., 2. * scale, scale]), inv);
        }
    }
}

#[test]
fn clip_boundaries_agree_on_crossings_and_inversion() {
    let poly = [[0., 0.], [10., 0.], [10., 10.], [6., 10.],
                [6., 4.], [4., 4.], [4., 10.], [0., 10.]];
    for (bb, visible, inverted) in [
        ([-2., 5., 12., 6.], true, true),
        ([4.5, 5., 5.5, 6.], false, true),
        ([1., 1., 2., 2.], true, false),
        ([2., 3., 8., 8.], true, true),
        ([0., 0., 0., 0.], true, true),
        ([-1., 1., 0., 2.], true, true),
        ([-1., -1., 11., 11.], true, true),
    ] {
        let clip = ActiveClip::new(poly.to_vec(), false);
        assert_eq!(bbox_passes_vp_clip(bb, [0., 0., 10., 10.], Some(&clip)), visible);
        assert_eq!(XClipIndex::bbox_passes_poly(&poly, false, bb), visible);
        assert_eq!(XClipIndex::bbox_passes_poly(&poly, true, bb), inverted);
    }
}

#[test]
fn xclip_roundtrip_requires_matching_evidence() {
    use acadrust::objects::{XRecord, XRecordEntry};
    let mut sf = SpatialFilter::new();
    sf.boundary_points = [(0., 0.), (1., 0.), (0., 1.), (0., 0.),
        (-2., -2.), (-2., 2.), (2., 2.), (2., -2.), (-2., -2.), (0., 0.)]
        .map(|(x, y)| Vector2::new(x, y)).to_vec();
    let mut xr = XRecord::new();
    assert!(inverted_boundary(&sf, &xr).is_none());
    xr.add_int16(70, 0);
    assert!(inverted_boundary(&sf, &xr).is_none());
    xr.entries[0] = XRecordEntry::int16(70, 1);
    assert_eq!(inverted_boundary(&sf, &xr).as_deref(), Some(sf.boundary_points.as_slice()));
    xr.entries[0] = XRecordEntry::string(102, "OTHER");
    xr.add_int16(70, 1);
    assert!(inverted_boundary(&sf, &xr).is_none());

    let mut xr = XRecord::new();
    xr.add_string(102, "ACAD_INVERTEDCLIP_ROUNDTRIP");
    for i in [1, 2, 0] {
        let p = sf.boundary_points[i];
        xr.add_point3d(10, p.x, p.y, 0.);
    }
    assert!(inverted_boundary(&sf, &xr).is_none());
    xr.add_string(102, "ACAD_INVERTEDCLIP_ROUNDTRIP_COMPARE");
    for p in &sf.boundary_points {
        xr.add_point3d(10, p.x, p.y, 0.);
    }
    assert_eq!(&*inverted_boundary(&sf, &xr).unwrap(), &[
        sf.boundary_points[1], sf.boundary_points[2], sf.boundary_points[0],
    ]);
    for i in [0, 1, 4, 5, 10] {
        let mut stale = xr.clone();
        stale.entries[i] = XRecordEntry::point3d(10, 10., 10., 0.);
        assert!(inverted_boundary(&sf, &stale).is_none(), "entry {i}");
    }
    xr.entries.pop();
    assert!(inverted_boundary(&sf, &xr).is_none());
}

#[test]
fn xclip_rect_corners_are_valid_independent_of_clip_space_scale() {
    use acadrust::types::Matrix4;

    let small = 2_f64.powi(-45);
    let large = 2_f64.powi(45);
    for (sx, sy, valid) in [
        (1., 1., true),
        (small, 1., true),
        (1., small, true),
        (large, large, true),
        (0., 1., false),
        (1., 0., false),
        (f64::INFINITY, 1., false),
        (1., f64::NAN, false),
    ] {
        let mut doc = CadDocument::new();
        let mut ins = Insert::new("TEST", Vector3::new(0., 0., 0.));
        ins.common.handle = doc.allocate_handle();
        // Reversed corners, expressed in the boundary's own coordinate system.
        add_xclip_to_insert(
            &mut doc,
            ins.common.handle,
            vec![Vector2::new(4. * sx, 8. * sy), Vector2::new(sx, 2. * sy)],
            false,
        );
        ins.common.xdictionary_handle = doc.objects.values().find_map(|obj| match obj {
            ObjectType::Dictionary(d) if d.owner == ins.common.handle => Some(d.handle),
            _ => None,
        });
        if valid {
            let sf = doc.objects.values_mut().find_map(|obj| match obj {
                ObjectType::SpatialFilter(sf) => Some(sf),
                _ => None,
            }).unwrap();
            sf.clip_bound_transform = Matrix4::scaling(sx.recip(), sy.recip(), 1.);
        }

        let index = build_xclip_index(&doc);
        let expected = valid.then_some([1., 2., 4., 8.]);
        assert_eq!(index.clip_box_wcs(&ins, (0., 0.)), expected, "scale {sx} × {sy}");
        assert_eq!(XClipIndex::clip_box_wcs_single(&doc, &ins, (0., 0.)), expected);
        if valid {
            assert!(index.point_inside_clip(&ins, (0., 0.), 2., 4.));
            assert!(!index.point_inside_clip(&ins, (0., 0.), 5., 4.));
        }
    }
}

#[test]
fn xclip_missing_record_does_not_invert_or_shrink_differently() {
    let mut doc = CadDocument::new();
    let mut ins = Insert::new("TEST", Vector3::new(0., 0., 0.));
    ins.common.handle = doc.allocate_handle();
    add_xclip_to_insert(&mut doc, ins.common.handle,
        vec![Vector2::new(0., 0.), Vector2::new(4., 4.)], true);
    let h = doc.objects.values().find_map(|obj| match obj {
        ObjectType::Dictionary(d) if d.owner == ins.common.handle => Some(d.handle),
        _ => None,
    }).unwrap();
    ins.common.xdictionary_handle = Some(h);
    let base = (0., 0.);
    let idx = build_xclip_index(&doc);
    assert!(std::sync::Arc::ptr_eq(
        &idx.by_insert_handle[&ins.common.handle.value()],
        &idx.by_xdic_handle[&h.value()],
    ));
    assert!(idx.get(&ins).unwrap().inverted);
    assert!(XClipIndex::clip_box_wcs_single(&doc, &ins, base).is_none());
    doc.objects.retain(|_, o| !matches!(o, ObjectType::XRecord(_)));
    let idx = build_xclip_index(&doc);
    assert!(!idx.get(&ins).unwrap().inverted);
    assert_eq!(idx.clip_box_wcs(&ins, base), Some([0., 0., 4., 4.]));
    assert_eq!(XClipIndex::clip_box_wcs_single(&doc, &ins, base), idx.clip_box_wcs(&ins, base));
}

#[test]
fn test_xclip_index_lookup_base_point_and_inverted() {
    let mut doc = CadDocument::new();

    let mut ins = Insert::new("BLK_CLIP", Vector3::new(100.0, 200.0, 0.0));
    ins.set_x_scale(2.0);
    ins.set_y_scale(2.0);
    let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    add_xclip_to_insert(
        &mut doc,
        ins_h,
        vec![Vector2::new(10.0, 10.0), Vector2::new(20.0, 20.0)],
        false,
    );

    let mut ins_inv = Insert::new("BLK_INV", Vector3::new(0.0, 0.0, 0.0));
    let inv_h = doc.add_entity(EntityType::Insert(Box::new(ins_inv.clone()))).unwrap();
    add_xclip_to_insert(
        &mut doc,
        inv_h,
        vec![
            Vector2::new(0.0, 0.0),
            Vector2::new(10.0, 0.0),
            Vector2::new(10.0, 10.0),
            Vector2::new(0.0, 10.0),
        ],
        true,
    );
    ins_inv.common.handle = inv_h;

    let idx = build_xclip_index(&doc);
    let EntityType::Insert(ins_ref) = doc.get_entity(ins_h).unwrap() else {
        panic!("missing insert");
    };

    // With base_pt = (5.0, 5.0): local (10..20) - (5,5) = (5..15), scaled by 2 + (100,200) => (110..130, 210..230)
    let bb = idx.clip_box_wcs(ins_ref, (5.0, 5.0)).unwrap();
    assert!((bb[0] - 110.0).abs() < 1e-6);
    assert!((bb[1] - 210.0).abs() < 1e-6);
    assert!((bb[2] - 130.0).abs() < 1e-6);
    assert!((bb[3] - 230.0).abs() < 1e-6);
    assert!(idx.point_inside_clip(ins_ref, (5.0, 5.0), 120.0, 220.0));
    assert!(!idx.point_inside_clip(ins_ref, (5.0, 5.0), 105.0, 220.0));

    // Inverted clip: clip_box_wcs is None, inside polygon is rejected, outside is kept
    assert!(idx.clip_box_wcs(&ins_inv, (0.0, 0.0)).is_none());
    assert!(!idx.point_inside_clip(&ins_inv, (0.0, 0.0), 5.0, 5.0));
    assert!(idx.point_inside_clip(&ins_inv, (0.0, 0.0), 15.0, 5.0));
}

#[test]
fn test_layer_table_case_insensitive_zero_inheritance_and_vp_frozen() {
    let mut doc = CadDocument::new();
    let mut wall_ly = Layer::with_color("A-WALL", Color::from_index(1));
    wall_ly.turn_off();
    doc.layers.add(wall_ly).unwrap();

    let mut door_ly = Layer::with_color("A-Door", Color::from_rgb(10, 200, 30));
    let door_h = doc.allocate_handle();
    door_ly.handle = door_h;
    doc.layers.add(door_ly).unwrap();

    let table = build_normalized_layer_table(&doc);
    assert!(!table.is_visible("a-wall", None));
    assert!(!table.is_visible("A-WALL", None));
    assert!(table.is_visible("a-door", None));
    let st = table.get("A-DOOR").unwrap();
    assert_eq!(st.true_color, Some((10, 200, 30)));

    // 0-layer inheritance
    assert_eq!(resolve_effective_layer("0", Some("A-WALL")), "A-WALL");
    assert_eq!(resolve_effective_layer("0", None), "0");
    assert_eq!(resolve_effective_layer("FURN", Some("A-WALL")), "FURN");

    // Case-insensitive VPFROZEN
    let mut vp = Viewport::default();
    vp.frozen_layers.push(door_h);
    let vp_frozen = build_vp_frozen_set(&doc, &vp);
    assert!(vp_frozen.contains("a-door"));
    assert!(!table.is_visible("A-Door", Some(&vp_frozen)));
}

#[test]
fn test_mirrored_lwpolyline_bulge_arc_and_text_angle_no_double_negation() {
    // 1. Direct bulge flip check
    assert!((effective_bulge(0.5, false) - 0.5).abs() < 1e-12);
    assert!((effective_bulge(0.5, true) + 0.5).abs() < 1e-12);

    // 2. Build a document with mirrored LwPolyline (normal.z = -1, bulge = 0.5)
    //    and mirrored Arc (normal.z = -1, 0..PI/2), plus rotated+mirrored INSERT with Text.
    let mut doc = CadDocument::new();

    let mut lp = LwPolyline::new();
    lp.normal = Vector3::new(0.0, 0.0, -1.0);
    lp.add_point_with_bulge(Vector2::new(0.0, 0.0), 0.5);
    lp.add_point(Vector2::new(10.0, 0.0));
    doc.add_entity(EntityType::LwPolyline(lp)).unwrap();

    let mut arc = Arc::from_center_radius_angles(
        Vector3::new(10.0, 0.0, 0.0),
        5.0,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    arc.normal = Vector3::new(0.0, 0.0, -1.0);
    doc.add_entity(EntityType::Arc(arc)).unwrap();

    let mut br = BlockRecord::new("TXT_BLK");
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();
    let mut blk_txt = Text::default();
    blk_txt.common.owner_handle = br_h;
    blk_txt.value = "HELLO".to_string();
    blk_txt.insertion_point = Vector3::new(0.0, 0.0, 0.0);
    blk_txt.rotation = 30.0_f64.to_radians();
    doc.add_entity(EntityType::Text(Box::new(blk_txt))).unwrap();

    let mut ins = Insert::new("TXT_BLK", Vector3::new(0.0, 0.0, 0.0));
    ins.set_x_scale(-1.0);
    ins.rotation = 45.0_f64.to_radians();
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();

    // LwPolyline: (0,0) -> (-10,0), bulge > 0 in OCS bows toward -Y, so in WCS min_y < -1.0 and x in [-10, 0]
    let lw_ent = scene
        .entities
        .iter()
        .find(|e| e.etype == "LWPOLYLINE")
        .unwrap();
    assert!(lw_ent.bbox[0] >= -10.01 && lw_ent.bbox[2] <= 0.01);
    assert!(
        lw_ent.bbox[1] < -1.0,
        "expected negative Y bulge after mirror, got bbox {:?}",
        lw_ent.bbox
    );

    // Arc: center (10, 0) in OCS -> (-10, 0) in WCS; radius 5, 0..PI/2 in OCS -> x in [-15, -10], y in [0, 5]
    let arc_ent = scene.entities.iter().find(|e| e.etype == "ARC").unwrap();
    assert!((arc_ent.bbox[0] - (-15.0)).abs() < 0.05, "{:?}", arc_ent.bbox);
    assert!((arc_ent.bbox[2] - (-10.0)).abs() < 0.05, "{:?}", arc_ent.bbox);
    assert!((arc_ent.bbox[1] - 0.0).abs() < 0.05, "{:?}", arc_ent.bbox);
    assert!((arc_ent.bbox[3] - 5.0).abs() < 0.05, "{:?}", arc_ent.bbox);

    // Mirrored + rotated Text angle: local 30° reflected across Y -> 150°, then +45° -> -165° (195°)
    let txt_ent = scene.entities.iter().find(|e| e.etype == "TEXT").unwrap();
    let expected_deg = 195.0_f64;
    let diff = (txt_ent.rotation_deg - expected_deg)
        .rem_euclid(360.0)
        .min((expected_deg - txt_ent.rotation_deg).rem_euclid(360.0));
    assert!(
        diff < 1e-4,
        "expected ~195 deg, got {}",
        txt_ent.rotation_deg
    );
}

#[test]
fn query_text_height_is_perpendicular_to_the_transformed_baseline() {
    use acadrust::entities::AttributeDefinition;
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

    for (sx, sy) in [(2.0_f64, 0.5_f64), (-2., 0.5), (3., 3.)] {
        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("OUTER");
        let owner = doc.allocate_handle();
        block.handle = owner;
        doc.block_records.add(block).unwrap();
        let mut inner = BlockRecord::new("INNER");
        inner.handle = doc.allocate_handle();
        doc.block_records.add(inner).unwrap();

        for (value, angle) in [("flat", 0.), ("vertical", FRAC_PI_2), ("diagonal", FRAC_PI_4)] {
            let mut text = Text::with_value(value, Vector3::new(0., 0., 0.)).with_height(2.5);
            text.common.owner_handle = owner;
            text.rotation = angle;
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        }
        let mut m = MText::with_value("multi", Vector3::new(0., 10., 0.)).with_height(2.5);
        m.common.owner_handle = owner;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();

        let mut def = AttributeDefinition::default();
        def.common.owner_handle = owner;
        def.tag = "LABEL".into();
        def.default_value = "constant".into();
        def.flags.constant = true;
        def.height = 2.5;
        def.rotation = FRAC_PI_2;
        doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap();

        let mut nested = Insert::new("INNER", Vector3::new(0., 20., 0.));
        nested.common.owner_handle = owner;
        let mut att = AttributeEntity::default();
        att.tag = "CODE".into();
        att.value = "nested".into();
        att.height = 2.5;
        nested.attributes.push(att);
        doc.add_entity(EntityType::Insert(Box::new(nested))).unwrap();

        let mut ins = Insert::new("OUTER", Vector3::new(100., 50., 0.));
        ins.set_x_scale(sx);
        ins.set_y_scale(sy);
        ins.rotation = 0.3;
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        let diagonal = (sx * sy).abs() * 2.0_f64.sqrt() / sx.hypot(sy);
        for (label, scale) in [
            ("flat", sy.abs()), ("vertical", sx.abs()), ("diagonal", diagonal),
            ("multi", sy.abs()), ("constant", sx.abs()), ("nested", sy.abs()),
        ] {
            let row = scene.entities.iter().find(|e| e.text.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("missing {label}"));
            let expected = scale * 2.5;
            assert!((row.height - expected).abs() < 1e-10,
                "{label} ({sx}, {sy}): expected {expected}, got {}", row.height);
        }
    }
}

#[test]
fn test_minsert_3x4_instances_and_attribs() {
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("CHAIR");
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();

    let mut ln = Line::default();
    ln.common.owner_handle = br_h;
    ln.start = Vector3::new(0.0, 0.0, 0.0);
    ln.end = Vector3::new(1.0, 1.0, 0.0);
    doc.add_entity(EntityType::Line(ln)).unwrap();

    let mut ins = Insert::new("CHAIR", Vector3::new(10.0, 20.0, 0.0));
    ins.row_count = 3;
    ins.column_count = 4;
    ins.row_spacing = 5.0;
    ins.column_spacing = 10.0;
    let mut att = AttributeEntity::default();
    att.tag = "CODE".to_string();
    att.value = "C-01".to_string();
    att.height = 1.0;
    att.insertion_point = Vector3::new(12.0, 21.0, 0.0);
    ins.attributes.push(att);
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.block_instances.len(), 12);
    assert!(!scene.truncated);
    // #1371: every cell that reports the ATTRIB also shows it, moved by (10 c, 5 r).
    let attribs: Vec<_> = scene
        .entities
        .iter()
        .filter(|e| e.etype == "ATTRIB" && e.text.as_deref() == Some("C-01"))
        .collect();
    assert_eq!(attribs.len(), 12, "one ATTRIB row per MINSERT cell");
    let attrib_of = |path: &std::sync::Arc<[String]>| {
        attribs.iter().find(|e| &e.insert_handle_path == path).copied()
    };
    let origin = scene
        .block_instances
        .iter()
        .find(|b| (b.minsert_row, b.minsert_col) == (0, 0))
        .and_then(|b| attrib_of(&b.insert_handle_path))
        .expect("cell (0, 0) ATTRIB");
    let mut seen = std::collections::HashSet::new();
    for b in &scene.block_instances {
        let row = attrib_of(&b.insert_handle_path)
            .unwrap_or_else(|| panic!("cell ({}, {}) lost its ATTRIB", b.minsert_row, b.minsert_col));
        let (dx, dy) = (10.0 * f64::from(b.minsert_col), 5.0 * f64::from(b.minsert_row));
        assert!((row.bbox[0] - origin.bbox[0] - dx).abs() < 1e-9, "x offset of {:?}", row.insert_handle_path);
        assert!((row.bbox[1] - origin.bbox[1] - dy).abs() < 1e-9, "y offset of {:?}", row.insert_handle_path);
        assert!(seen.insert((b.minsert_row, b.minsert_col)));
    }

    let r2c3 = scene
        .block_instances
        .iter()
        .find(|b| b.minsert_row == 2 && b.minsert_col == 3)
        .unwrap();
    assert!((r2c3.x - 40.0).abs() < 1e-6);
    assert!((r2c3.y - 30.0).abs() < 1e-6);
    assert_eq!(r2c3.attribs.get("CODE").map(String::as_str), Some("C-01"));
    use std::sync::Arc as Shared;
    let view = scene.to_canonical_scene();
    let mut cells = std::collections::HashSet::new();
    for b in &scene.block_instances {
        assert!(Shared::ptr_eq(&b.attribs, &r2c3.attribs));
        assert!(Shared::ptr_eq(&b.definition, &r2c3.definition));
        assert!(cells.insert(b.insert_handle_path.as_ptr()));
        let (i, entity) = scene.entities.iter().enumerate().find(|(_, e)| {
            e.etype == "LINE" && Shared::ptr_eq(&e.insert_handle_path, &b.insert_handle_path)
        }).unwrap();
        assert!(Shared::ptr_eq(&entity.block_path, &scene.entities[0].block_path));
        assert!(Shared::ptr_eq(&entity.block_path, &view.entities[i].block_path));
        assert!(Shared::ptr_eq(&entity.insert_handle_path, &view.entities[i].insert_handle_path));
        let mut wire = serde_json::to_value(&view.entities[i]).unwrap();
        let mut old = view.entities[i].clone();
        assert_eq!(wire["insert_handle_path"], serde_json::json!(&b.insert_handle_path));
        wire.as_object_mut().unwrap().remove("insert_handle_path");
        old.insert_handle_path = Shared::default();
        assert_eq!(serde_json::from_value::<cad_kernel::canonical_scene::CanonicalEntity>(wire.clone()).unwrap(), old);
        assert_eq!(serde_json::to_value(old).unwrap(), wire);
    }
    assert_eq!(cells.len(), 12);
    let line_types = ["LINE".to_string()];
    let chair_filter = SceneQueryFilter {
        etypes: &line_types,
        block_name: Some("chair"),
        ..SceneQueryFilter::default()
    };
    for points in [false, true] {
        let page = query_entity_view(&scene, &chair_filter, PageCursor::new(1, 3), points).unwrap();
        let owned = query_scene_entities_in_scene_with_opts(
            &scene,
            &chair_filter,
            PageCursor::new(1, 3),
            points,
        )
        .unwrap();
        assert_eq!((page.total, page.returned, page.next_offset), (12, 3, Some(4)));
        assert_eq!(serde_json::to_vec(&page).unwrap(), serde_json::to_vec(&owned).unwrap());
        for row in &page.entities {
            assert!(scene.entities.iter().any(|src| std::ptr::eq(src, row.entity)));
            assert!(!row.entity.points.is_empty());
            let json = serde_json::to_value(row).unwrap();
            assert_eq!(json["points"].as_array().unwrap().is_empty(), !points);
            assert_eq!(json["insert_handle_path"], serde_json::json!(row.entity.insert_handle_path));
        }
    }
    let layer = r2c3.layer.clone();
    for (bounds, offset, limit) in [
        (None, 0, 0),
        (Some([9., 19., 42., 32.]), 2, 4),
        (None, usize::MAX, 1),
    ] {
        let page = block_instance_view(
            &scene, Some("hair"), bounds, std::slice::from_ref(&layer), offset, limit,
        );
        let owned = list_block_instances_in_scene_paged(
            &scene, Some("hair"), bounds, Some(&layer), offset, limit,
        );
        assert_eq!(page.total, 12);
        assert_eq!(serde_json::to_vec(&page).unwrap(), serde_json::to_vec(&owned).unwrap());
        for (row, original) in page.instances.iter().zip(scene.block_instances.iter().skip(page.offset)) {
            assert!(std::ptr::eq(*row, original));
        }
    }
    // A detached but equal allocation must be charged independently.
    let shared = estimate_scene_bytes(&scene);
    let path = scene.entities[0].block_path.clone();
    scene.entities[0].block_path = Shared::from(path.to_vec());
    let detached = estimate_scene_bytes(&scene);
    assert_eq!(detached - shared, 2 * std::mem::size_of::<usize>()
        + std::mem::size_of_val(path.as_ref()) + path.iter().map(String::len).sum::<usize>());
    scene.entities[0].block_path = path;
    let attrs = scene.block_instances[0].attribs.clone();
    scene.block_instances[0].attribs = Shared::new((*attrs).clone());
    assert!(estimate_scene_bytes(&scene) > shared);
    scene.block_instances[0].attribs = attrs;
    assert_eq!(estimate_scene_bytes(&scene), shared);
}

fn insert_with_attribs(doc: &mut CadDocument, block: &str, attribs: &[(&str, &str)]) {
    minsert_with_attribs(doc, block, attribs, |_| {});
}

fn minsert_with_attribs(
    doc: &mut CadDocument,
    block: &str,
    attribs: &[(&str, &str)],
    grid: impl FnOnce(&mut Insert),
) {
    let mut br = BlockRecord::new(block);
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();
    let mut ln = Line::default();
    ln.common.owner_handle = br_h;
    ln.end = Vector3::new(1.0, 1.0, 0.0);
    doc.add_entity(EntityType::Line(ln)).unwrap();
    let mut ins = Insert::new(block, Vector3::new(0.0, 0.0, 0.0));
    for &(tag, value) in attribs {
        let mut att = AttributeEntity::default();
        att.common.handle = doc.allocate_handle();
        att.tag = tag.to_string();
        att.value = value.to_string();
        ins.attributes.push(att);
    }
    grid(&mut ins);
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
}

/// #1360: AutoCAD allows repeated ATTRIB tags in one INSERT; `attribs` keeps the first value
/// (same rule as inspect and the properties panel) and `attrib_entries` keeps every ATTRIB.
#[test]
fn repeated_attrib_tags_keep_every_value_and_mark_instances_degraded() {
    let mut doc = CadDocument::new();
    let rows = [
        ("NAME", "ALICE"),
        ("NAME", "BOB"),
        ("REV", "A first"),
        ("REV", "B second"),
        ("REV", "C for construction"),
    ];
    insert_with_attribs(&mut doc, "REVTB", &rows);
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let row = &scene.block_instances[0];
    assert_eq!(row.attribs.get("NAME").map(String::as_str), Some("ALICE"));
    assert_eq!(row.attribs.get("REV").map(String::as_str), Some("A first"));
    assert!(row.has_duplicate_attrib_tags());
    let got: Vec<_> = row.attrib_entries.iter().map(|e| (e.tag.as_str(), e.value.as_str())).collect();
    assert_eq!(got, rows);
    let handles: std::collections::HashSet<_> =
        row.attrib_entries.iter().map(|e| e.handle_hex.as_str()).collect();
    assert_eq!(handles.len(), rows.len());

    let page = list_block_instances_in_scene(&scene, None, None, None, 0);
    assert!(page.degraded);
    assert!(page.degraded_reasons.iter().any(|r| r == "duplicate_attrib_tags(1)"), "{:?}", page.degraded_reasons);
    // Every raw reason must reach a registered code, or degraded_hints reports it as unclassified.
    use cad_plugin_api::reason_codes::{classify, ReasonCode};
    for reason in &page.degraded_reasons {
        assert_ne!(classify(reason), ReasonCode::Unclassified, "{reason}");
    }
    assert_eq!(classify("duplicate_attrib_tags(1)"), ReasonCode::DuplicateAttribTags);
    let wire = serde_json::to_value(&page).unwrap();
    let inst = &wire["instances"][0];
    assert_eq!(inst["attribs"], serde_json::json!({"NAME": "ALICE", "REV": "A first"}));
    let values: Vec<_> = inst["attrib_entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["ALICE", "BOB", "A first", "B second", "C for construction"]);
    // A block filter that excludes the INSERT drops the reason with it.
    let other = list_block_instances_in_scene(&scene, Some("nomatch"), None, None, 0);
    assert!(!other.degraded_reasons.iter().any(|r| r.starts_with("duplicate_attrib_tags")));
}

#[test]
fn distinct_attrib_tags_stay_a_plain_map_without_entries_or_degradation() {
    let mut doc = CadDocument::new();
    insert_with_attribs(&mut doc, "TB", &[("NAME", "ALICE"), (" DATE ", "2026-12-31"), ("", "no tag")]);
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let row = &scene.block_instances[0];
    assert!(!row.has_duplicate_attrib_tags());
    assert_eq!(row.attribs.len(), 2);
    assert_eq!(row.attribs.get("DATE").map(String::as_str), Some("2026-12-31"));
    let page = list_block_instances_in_scene(&scene, None, None, None, 0);
    assert!(!page.degraded_reasons.iter().any(|r| r.starts_with("duplicate_attrib_tags")));
    let wire = serde_json::to_value(&page).unwrap();
    assert!(wire["instances"][0].get("attrib_entries").is_none());
}

/// #1360: the full ATTRIB list belongs to the INSERT, so every MINSERT cell shares one copy and
/// the scene estimate charges it once. A per-cell copy or pointer grows each row and pushes large
/// arrays over the working-set budget (`test_sparse_layout_retains_intersections_and_layer_jobs`).
#[test]
fn repeated_attrib_tags_are_shared_by_every_minsert_cell_and_charged_once() {
    let repeated = [("NAME", "ALICE"), ("NAME", "BOB"), ("REV", "A")];
    let distinct = [("NAME", "ALICE"), ("NAMX", "BOB"), ("REV", "A")];
    let scene_for = |attribs: &[(&str, &str)], array: bool| {
        let mut doc = CadDocument::new();
        minsert_with_attribs(&mut doc, "REVTB", attribs, |ins| {
            if array {
                ins.row_count = 3;
                ins.column_count = 4;
                ins.row_spacing = 5.0;
                ins.column_spacing = 10.0;
            }
        });
        build_normalized_scene(&doc, "Model", &[]).unwrap()
    };
    let grid = scene_for(&repeated, true);
    assert_eq!(grid.block_instances.len(), 12);
    let first = &grid.block_instances[0];
    for cell in &grid.block_instances {
        assert!(cell.has_duplicate_attrib_tags());
        assert!(std::sync::Arc::ptr_eq(&cell.definition, &first.definition));
        let got: Vec<_> = cell.attrib_entries.iter().map(|e| (e.tag.as_str(), e.value.as_str())).collect();
        assert_eq!(got, repeated);
    }
    let page = list_block_instances_in_scene(&grid, None, None, None, 0);
    assert!(page.degraded_reasons.iter().any(|r| r == "duplicate_attrib_tags(12)"), "{:?}", page.degraded_reasons);
    let wire = serde_json::to_value(&page).unwrap();
    for inst in wire["instances"].as_array().unwrap() {
        assert_eq!(inst["attrib_entries"].as_array().map(Vec::len), Some(repeated.len()));
    }
    let plain = scene_for(&distinct, true);
    assert!(plain.block_instances.iter().all(|cell| !cell.has_duplicate_attrib_tags()));
    let cost = |a: &NormalizedScene, b: &NormalizedScene| {
        estimate_scene_bytes(a) as i128 - estimate_scene_bytes(b) as i128
    };
    // The same INSERT costs the same extra bytes as one cell or as twelve.
    assert_eq!(cost(&grid, &plain), cost(&scene_for(&repeated, false), &scene_for(&distinct, false)));
}

#[test]
fn split_layer_filter_csv_matches_cli_csv_contract_at_extremes() {
    let s = |v: Option<&str>| split_layer_filter_csv(v);
    assert!(s(None).is_empty());
    for blank in ["", ",", " , ,\t,", ",,,,,,"] {
        assert!(s(Some(blank)).is_empty(), "{blank:?} must mean no layer filter");
    }
    assert_eq!(s(Some("A-DOOR")), ["A-DOOR"]);
    assert_eq!(s(Some(" a-door , ,B-DOOR ,")), ["a-door", "B-DOOR"]);
    assert_eq!(s(Some("门,窗 , 设备")), ["门", "窗", "设备"]);
    // 255-char names (AutoCAD maximum) and internal spaces survive intact.
    let long = "L".repeat(255);
    assert_eq!(s(Some(&format!("{long},A B"))), [long.as_str(), "A B"]);
    // Many layers: every token is kept in order, duplicates harmless downstream.
    let many: Vec<String> = (0..4096).map(|i| format!("L{i}")).collect();
    assert_eq!(s(Some(&many.join(","))), many);
}

#[test]
fn block_instances_layer_filter_csv_equals_union_of_layers() {
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("DOOR");
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();
    let mut ln = Line::default();
    ln.common.owner_handle = br_h;
    ln.end = Vector3::new(1.0, 0.0, 0.0);
    doc.add_entity(EntityType::Line(ln)).unwrap();
    for (i, (layer, n)) in [("A-DOOR", 3), ("B-DOOR", 2), ("WIN", 1)].into_iter().enumerate() {
        doc.layers.add(Layer::new(layer)).unwrap();
        for k in 0..n {
            let x = i as f64 * 10.0 + k as f64 * 2.0;
            let mut ins = Insert::new("DOOR", Vector3::new(x, 0.0, 0.0));
            ins.common.layer = layer.to_string();
            doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        }
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let total = |lf: Option<&str>| {
        list_block_instances_in_scene_paged(&scene, None, None, lf, 0, 0).total
    };
    assert_eq!((total(Some("A-DOOR")), total(Some("B-DOOR")), total(None)), (3, 2, 6));
    // Comma-separated = union of the named layers (CLI `--layer A,B` / stats_drawing semantics).
    assert_eq!(total(Some("A-DOOR,B-DOOR")), 5);
    assert_eq!(total(Some(" a-door , ,b-door ,")), 5);
    assert_eq!(total(Some("A-DOOR,B-DOOR,WIN")), 6);
    // Duplicates do not double count; unknown names add nothing; blank means no filter.
    assert_eq!(total(Some("A-DOOR,A-DOOR")), 3);
    assert_eq!(total(Some("A-DOOR,NO_SUCH_LAYER")), 3);
    assert_eq!(total(Some("NO_SUCH_LAYER")), 0);
    assert_eq!(total(Some(",")), 6);
    assert_eq!(total(Some("")), 6);
    // Pagination stays consistent with the CSV union.
    let csv = Some("A-DOOR,B-DOOR");
    let page = list_block_instances_in_scene_paged(&scene, None, None, csv, 4, 10);
    assert_eq!((page.total, page.returned, page.next_offset), (5, 1, None));
    let view = block_instance_view(&scene, None, None, &split_layer_filter_csv(csv), 0, 0);
    assert_eq!(view.total, 5);
}

#[test]
fn test_substitute_dim_measurement() {
    assert_eq!(substitute_dim_measurement("L=<>mm", 1250.0), "L=1250mm");
    assert_eq!(substitute_dim_measurement("Ø<>", 25.4), "Ø25.4");
    assert_eq!(
        substitute_dim_measurement("<> (TYP)", 300.0),
        "300 (TYP)"
    );
    assert_eq!(
        substitute_dim_measurement("<> x <>", 50.0),
        "50 x 50"
    );
    assert_eq!(substitute_dim_measurement("", 420.0), "420");
    // Empty measurement (non-finite) must replace `<>` with empty string `""`
    assert_eq!(substitute_dim_measurement("<>", f64::NAN), "");
    assert_eq!(substitute_dim_measurement("A<>B", f64::NAN), "AB");
    assert_eq!(substitute_dim_measurement("", f64::INFINITY), "");
}

#[test]
fn test_decode_cad_text_for_font_latin_and_c1_strip() {
    let raw_c1 = "\u{0082}12@200 \u{0084}25";
    // Raw C1 control chars on non-rebar fonts are stripped globally (zero C1 control chars)
    assert_eq!(decode_cad_text_for_font(raw_c1, "arial.ttf"), "12@200 25");
    assert_eq!(decode_cad_text_for_font(raw_c1, "romans.shx"), "12@200 25");
    // Windows-1252 %%nnn decoding on standard fonts
    assert_eq!(decode_cad_text_for_font("E%%13216 %%131 %%233", "arial.ttf"), "E„16 ƒ é");
    assert_eq!(decode_cad_text_for_font("%%c25%%p0.1", "arial.ttf"), "Ø25±0.1");
}

#[test]
fn scene_shx_explicit_dirs_supplement_the_drawing_registry() {
    let local = tempfile::tempdir().unwrap();
    let fonts = local.path().join("fonts");
    fs::create_dir(&fonts).unwrap();
    let extra = tempfile::tempdir().unwrap();
    let data = acadrust::render::acadrust_shx();
    fs::write(fonts.join("bundled_1077.shx"), data).unwrap();
    fs::write(extra.path().join("extra_1077.shx"), data).unwrap();
    let mut doc = CadDocument::new();
    for (i, name) in ["bundled_1077", "extra_1077", "missing_1077"].iter().enumerate() {
        let mut style = TextStyle::new(*name);
        style.font_file = format!("{name}.shx");
        doc.text_styles.add(style).unwrap();
        let mut text = Text::with_value("A", Vector3::new(i as f64, 0., 0.));
        text.style = name.to_string();
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    }
    let path = local.path().join("model.dxf");
    let scene = build_normalized_scene_with_opts(
        &doc, Some(&path), "Model", false, &[extra.path().to_path_buf()],
    ).unwrap();
    assert_eq!(scene.missing_shx_fonts, ["missing_1077.shx"]);
}

#[test]
fn test_drawing_units_and_missing_shx_telemetry() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // Millimeters
    let units = resolve_drawing_units(&doc);
    assert_eq!(units.insunits_code, 4);
    assert_eq!(units.to_meters, Some(0.001));
    assert_eq!(units.to_mm, Some(1.0));

    let unitless = drawing_units_from_code(0);
    assert_eq!(unitless.to_meters, None);

    let dir = std::env::temp_dir().join(format!("cadpeek_shx_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("present.shx"), b"stub").unwrap();

    let mut st = TextStyle::new("HZ");
    st.font_file = "present.shx".to_string();
    st.big_font_file = "missing_big.shx".to_string();
    doc.text_styles.add(st).unwrap();

    let mut st2 = TextStyle::new("REBAR");
    st2.font_file = "C:\\CAD\\tssdeng.shx".to_string();
    doc.text_styles.add(st2).unwrap();

    let mut st_ttf = TextStyle::new("ARIAL");
    st_ttf.font_file = "arial.ttf".to_string();
    st_ttf.true_type_font = "Arial".to_string();
    doc.text_styles.add(st_ttf).unwrap();

    let missing = collect_missing_shx_fonts(&doc, std::slice::from_ref(&dir));
    assert!(missing.contains(&"missing_big.shx".to_string()));
    assert!(missing.contains(&"tssdeng.shx".to_string()));
    assert!(!missing.contains(&"present.shx".to_string()));
    assert!(!missing.contains(&"arial.ttf".to_string()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn spline_candidate_reports_directed_span_even_on_nonzero_knots() {
    let mut spline = acadrust::entities::Spline::from_control_points(
        3,
        [0., 0.5, 1., 5.].map(|x| Vector3::new(x, 0., 0.)).to_vec(),
    );
    spline.knots = vec![2., 2., 2., 2., 7., 7., 7., 7.];
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let row = scene.entities.iter().position(|e| e.etype == "SPLINE").unwrap();
    let sample = EdgeSource::whole(row, 0).portion(0.75, 0.875).oriented(true);
    let origins = LoopOrigins {
        touching_hole: Some(Box::new(TouchingHole {
            depth: 2, sample: Some(sample), from_duplicate: false,
        })),
        ..Default::default()
    };
    let detail = origins.hole_detail(&scene).unwrap();
    let info = &detail["sample"];
    assert_eq!(info["chord_interval"], serde_json::json!([0.875, 0.75]));
    let range = &info["spline_interval"];
    assert_eq!(range["span"], 3);
    assert_eq!(range["local"], info["chord_interval"]);
    assert_eq!(range["parameters"], serde_json::json!([6.375, 5.75]));
    assert_eq!(range["interpolated"], true);
}

#[test]
fn returning_spline_preserves_length_without_sliver_faces() {
    // Public canteen.dwg, INSERT A4949 / SPLINE A4930.
    let x = 37378.081822394626_f64;
    let mut sp = acadrust::entities::Spline::from_control_points(
        3,
        [12778.04727561542, 12778.047272886659, 12778.047272887197, 12778.04727561542]
            .map(|y| Vector3::new(x, y, 0.)).to_vec(),
    );
    sp.flags.closed = true;
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Spline(Box::new(sp))).unwrap();
    let mut scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let row = scene.entities.iter().position(|e| e.etype == "SPLINE").unwrap();
    let e = &scene.entities[row];
    assert!(e.closed && e.length > 0.);
    assert_eq!(e.area, 0.);
    assert!(e.points.iter().all(|p| p[0] == x));
    let compute = |s: &NormalizedScene| {
        // Bypass the scene cache because this test mutates the same spline below.
        compute_closed_loops_with_all_opts_budgeted(s, &[], None, None, false, false, LoopWork::Whole)
    };
    assert!(compute(&scene).rows.is_empty());

    // Replay the old seven samples alone. Two were one ulp off the fixed axis.
    let e = &mut scene.entities[row];
    let drift = x.next_down();
    e.points = vec![
        [x, 12778.04727561542], [x, 12778.047274403154],
        [x, 12778.047273830822], [x, 12778.047273619919],
        [drift, 12778.047273572078], [drift, 12778.047273569051],
        [x, 12778.04727561542],
    ];
    e.bbox = bbox_from_points(&e.points).unwrap();
    e.area = contour_signed_area(&e.points).abs();
    let before = compute(&scene);
    assert_eq!(before.rows.len(), 2);
    for (ring, (expected, bbox)) in before.rows.iter().zip([
        (7.24859376732e-18, [drift, 12778.04727357215, x, 12778.04727561542]),
        (1.6676966743e-23, [drift, 12778.047273569051, drift, 12778.04727357215]),
    ]) {
        assert_eq!(ring.origins.contours, [row]);
        assert_eq!(ring.bbox, bbox);
        assert!((ring.area - expected).abs() < expected * 1e-10);
    }
}

#[test]
fn split_shells_share_area_inputs_with_reported_loops() {
    let check = |side: f64, count: usize, scale: f64, shift: f64, mirror: f64, angle: f64| {
        let (sin, cos) = angle.to_radians().sin_cos();
        let mut doc = CadDocument::new();
        let mut poly = LwPolyline::new();
        poly.is_closed = true;
        for [x, y] in [
            [0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.],
            [-side, 0.], [-side, -side], [0., -side],
        ] {
            poly.add_point(Vector2::new(
                shift + scale * (mirror * x * cos - y * sin),
                -shift + scale * (mirror * x * sin + y * cos),
            ));
        }
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
        let frozen = HashSet::new();
        let region = prepare_model_region_contours(
            &scene,
            &[],
            &RegionPrepOpts {
                frozen_layers: &frozen,
                include_nonplot_layers: false,
                gap_tol: None,
                include_occluded: false,
            },
            None,
        );
        assert!(region.degraded_reasons.is_empty());
        assert_eq!(region.contours.len(), count);
        assert!(!sum.degraded && !sum.loops_incomplete);
        assert_eq!(sum.rows.len(), count);
        assert_eq!(sum.traces.len(), 1);
        assert_eq!(sum.traces[0].inputs, count);
        let expected = scale.powi(2) * if count == 2 { 1. + side.powi(2) } else { 1. };
        assert_eq!(sum.by_layer_net_area.len(), 1);
        for area in [sum.total_net_area.unwrap(), sum.by_layer_net_area["0"]] {
            assert!((area - expected).abs() < expected * 1e-9, "{area} vs {expected}");
        }
        let mut links = Vec::new();
        for ring in &sum.rows {
            assert_eq!(ring.origins.contours, [0]);
            links.extend_from_slice(&ring.origins.area_inputs);
        }
        links.sort_unstable();
        assert_eq!(links, (0..count).map(|i| (0, i)).collect::<Vec<_>>());
    };
    for (side, count) in [(1e-7, 1), (1e-4, 2)] {
        for (scale, shift) in [(0.001, 0.), (1., 0.), (1., 1e6), (1000., 1e6)] {
            for mirror in [-1., 1.] {
                for angle in [0., 37.] {
                    check(side, count, scale, shift, mirror, angle);
                }
            }
        }
    }
}

#[test]
fn closed_area_inputs_borrow_native_geometry_and_own_reconstructed_arcs() {
    let mut doc = CadDocument::new();
    let mut poly = LwPolyline::new();
    poly.is_closed = true;
    poly.add_point_with_bulge(Vector2::new(0., 0.), 0.5);
    poly.add_point(Vector2::new(10., 0.));
    poly.add_point(Vector2::new(10., 10.));
    doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    for start in [0.0, PI] {
        let arc = Arc::from_center_radius_angles(
            Vector3::new(30., 0., 0.), 5., start, start + PI,
        );
        doc.add_entity(EntityType::Arc(arc)).unwrap();
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let scope = AreaCollectScope {
        layers: &[],
        frozen_layers: None,
        norm_bbox: None,
        include_nonplot_layers: false,
        include_occluded: false,
    };
    let inputs = collect_scene_area_inputs(&scene, None, &scope);
    let bucket = inputs.by_space.values().next().unwrap();
    assert_eq!(bucket.closed_contours.len(), 2);
    let native = bucket.closed_contours.iter().find(|c| c.src == "lwpolyline").unwrap();
    let ent = &scene.entities[native.rows[0]];
    assert!(matches!(native.pts, std::borrow::Cow::Borrowed(_)));
    assert!(std::ptr::eq(native.pts.as_ref(), ent.points.as_slice()));
    assert!(std::ptr::eq(
        native.curve_segments.unwrap(),
        ent.curve_segments.as_ref().unwrap().as_slice(),
    ));
    let arc = bucket.closed_contours.iter().find(|c| c.src == "stitched_segments").unwrap();
    assert!(matches!(arc.pts, std::borrow::Cow::Owned(_)));
    assert_eq!(arc.rows.len(), 2);
    assert!(bucket.open_segments.is_empty());
    let mut overlay = FloatOverlay::new_empty(Default::default(), Default::default(), 64);
    let mut contour = inputs.by_space.into_values().next().unwrap().closed_contours.pop().unwrap();
    contour.pts = std::borrow::Cow::Owned(vec![[0., 0.], [1., 0.], [0., 0.], [0., 1.]]);
    assert!(contour.prepare(&mut overlay, &mut RingBuffer::default(), &mut Vec::new()).unwrap().shapes.unwrap().is_empty());
}

/// The perimeter rides on the hatch paths: a row without paths pays nothing for it, and a row
/// that drops its points still reports it without carrying rings or loops (#863 budget fix).
#[test]
fn an_owned_hatch_row_without_points_keeps_its_perimeter() {
    let mut doc = CadDocument::new();
    let mut edge = acadrust::entities::hatch::PolylineEdge::new(Vec::new(), true);
    for (x, y) in [(0., 0.), (10., 0.), (10., 10.), (0., 10.)] {
        edge.add_vertex(acadrust::types::Vector2::new(x, y), 0.);
    }
    let mut path = acadrust::entities::BoundaryPath::new();
    path.add_edge(acadrust::entities::BoundaryEdge::Polyline(edge));
    let mut hatch = acadrust::entities::Hatch::solid();
    hatch.paths.push(path);
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    // Negative control: a LINE carries neither a perimeter nor hatch paths.
    let mut line = Line::new();
    line.start = Vector3::ZERO;
    line.end = Vector3::new(3., 4., 0.);
    doc.add_entity(EntityType::Line(line)).unwrap();
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let built = |etype: &str| scene.entities.iter().find(|e| e.etype == etype).unwrap();
    let want = built("HATCH").perimeter().unwrap().unwrap();
    assert_eq!((want.outer, want.holes, want.total), (40., 0., 40.));
    assert!(want.exact);
    assert!(built("LINE").perimeter().is_none() && built("LINE").hatch_paths.is_none());

    let opts = QueryExecOpts::default();
    for points in [false, true] {
        let page = query_entity_view(&scene, &opts.filter, opts.cursor, points).unwrap();
        let owned = query_scene_entities_in_scene_with_opts(&scene, &opts.filter, opts.cursor, points).unwrap();
        assert_eq!(serde_json::to_vec(&page).unwrap(), serde_json::to_vec(&owned).unwrap());
        assert_eq!(owned.entities.len(), 2);
        for row in &owned.entities {
            let json = serde_json::to_value(row).unwrap();
            if row.etype == "HATCH" {
                assert_eq!(row.perimeter(), Some(Ok(want)));
                assert_eq!(json["perimeter"]["total"], 40.);
                assert_eq!(json.get("hatch_paths").is_some(), points, "{json}");
                assert_eq!(row.hatch_loops().is_some(), points);
                assert_eq!(row.hatch_rings().count(), usize::from(points));
            } else {
                assert!(row.perimeter().is_none() && row.hatch_paths.is_none());
                assert!(json.get("perimeter").is_none() && json.get("hatch_paths").is_none(), "{json}");
            }
        }
    }
}

#[test]
fn pdf_origin_controls_totals_without_changing_print_or_query_geometry() {
    use cad_kernel::origin::{attach, register, PaintOrigin};
    use length::{LengthPolicy, LengthReason};
    let mut doc = CadDocument::new();
    register(&mut doc).unwrap();
    for kind in [Some("DIMENSION"), Some("HATCH"), Some("LINE"), None] {
        let mut line = Line::new();
        line.start = Vector3::ZERO;
        line.end = Vector3::new(3., 4., 0.);
        if let Some(kind) = kind {
            attach(&mut line.common, PaintOrigin { kind, instance: 17, part: 0 });
        }
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let opts = QueryExecOpts::default();
    let page = query_entity_view(&scene, &opts.filter, opts.cursor, false).unwrap();
    let owned = query_scene_entities_in_scene_with_opts(&scene, &opts.filter, opts.cursor, false).unwrap();
    assert_eq!(serde_json::to_vec(&page).unwrap(), serde_json::to_vec(&owned).unwrap());
    assert_eq!(page.entities.len(), 4);
    let policy = LengthPolicy { explicit_layer: true, include_nonplot: true, ..Default::default() };
    for row in page.entities {
        let e = row.entity;
        assert_eq!(e.etype, "LINE");
        assert_eq!(e.length, 5.);
        assert!(!e.nonplot_in_source);
        let query = serde_json::to_value(row).unwrap();
        let source = source::evidence(&scene, e, "test");
        assert_eq!(query.get("pdf_origin"), source.get("pdf_origin"));
        let c = policy.contribution(&scene.layers, e);
        if let Some(origin) = &e.pdf_origin {
            assert_eq!(query["pdf_origin"]["instance"], "00000000000000000000000000000011");
            assert_eq!(query["pdf_origin"]["part"], 0);
            assert_eq!(query["pdf_origin"]["kind"], origin.kind);
            if origin.kind != "LINE" {
                assert_eq!((c.reason, c.length), (LengthReason::ExcludedType, 0.));
                continue;
            }
        } else {
            assert!(query.get("pdf_origin").is_none());
        }
        assert_eq!((c.reason, c.length), (LengthReason::Linear, 5.));
    }
    let scope = AreaCollectScope {
        layers: &["0".to_owned()], frozen_layers: None, norm_bbox: None,
        include_nonplot_layers: true, include_occluded: true,
    };
    for rows in [None, Some(vec![0, 1, 2, 3])] {
        let inputs = collect_scene_area_inputs(&scene, rows, &scope);
        let bucket = inputs.by_space.values().next().unwrap();
        assert_eq!(bucket.open_segments.len(), 2);
        assert!(inputs.excluded_nonplot_map.is_empty());
    }
}

#[test]
fn pdf_origin_keeps_filled_hatch_area_but_excludes_text_outlines() {
    use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, LineEdge};
    use cad_kernel::origin::{attach, register, PaintOrigin};
    let mut doc = CadDocument::new();
    register(&mut doc).unwrap();
    for kind in [None, Some("HATCH"), Some("TEXT")] {
        let mut h = Hatch::solid();
        let mut path = BoundaryPath::external();
        let corners = [(0., 0.), (2., 0.), (2., 3.), (0., 3.), (0., 0.)];
        for edge in corners.windows(2) {
            path.add_edge(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(edge[0].0, edge[0].1),
                end: Vector2::new(edge[1].0, edge[1].1),
            }));
        }
        h.paths.push(path);
        if let Some(kind) = kind {
            attach(&mut h.common, PaintOrigin { kind, instance: 1, part: 0 });
        }
        doc.add_entity(EntityType::Hatch(Box::new(h))).unwrap();
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let scope = AreaCollectScope {
        layers: &[], frozen_layers: None, norm_bbox: None,
        include_nonplot_layers: false, include_occluded: false,
    };
    let inputs = collect_scene_area_inputs(&scene, None, &scope);
    let bucket = inputs.by_space.values().next().unwrap();
    assert_eq!(scene.entities.len(), 3);
    assert_eq!(bucket.hatch_area_space, 12.);
    assert!(bucket.closed_contours.is_empty());
}

#[test]
fn area_candidates_keep_scene_ids_and_distinguish_an_empty_selection() {
    let mut doc = CadDocument::new();
    for (i, layer) in ["A", "B", "A", "A"].into_iter().enumerate() {
        let mut line = Line::default();
        line.common.layer = layer.into();
        line.start = Vector3::new(i as f64, 0., 0.);
        line.end = Vector3::new(i as f64, 1., 0.);
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let frozen = HashSet::from([String::from("b")]);
    let scope = AreaCollectScope {
        layers: &[],
        frozen_layers: Some(&frozen),
        norm_bbox: Some([-0.5, -1., 2.5, 2.]),
        include_nonplot_layers: false,
        include_occluded: false,
    };
    let collect = |ids| {
        collect_scene_area_inputs(&scene, ids, &scope)
            .by_space.into_values()
            .flat_map(|space| space.open_segments)
            .map(|seg| seg.origin.unwrap().chord[0])
            .collect::<Vec<_>>()
    };
    assert_eq!(collect(None), [0, 2]);
    assert!(collect(Some(Vec::new())).is_empty());
    assert_eq!(collect(Some(vec![2, 1, 0, 2, 3])), [2, 0, 2]);
}

#[test]
fn test_extract_closed_loops_nested_and_adjacent_with_contained_texts() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 6; // Meters -> area_m2 == area

    // 1. L-shaped room (concave! AABB is [0..20, 0..20], notch is [10..20, 10..20])
    let mut l_room = LwPolyline::new();
    l_room.common.layer = "ROOM".to_string();
    l_room.is_closed = true;
    for (x, y) in [
        (0.0, 0.0),
        (20.0, 0.0),
        (20.0, 10.0),
        (10.0, 10.0),
        (10.0, 20.0),
        (0.0, 20.0),
    ] {
        l_room.add_point(Vector2::new(x, y));
    }
    doc.add_entity(EntityType::LwPolyline(l_room)).unwrap();

    // 2. Adjacent room sitting inside the L-room's concave notch [10..20, 10..20], drawn as open Lines
    for ((x0, y0), (x1, y1)) in [
        ((10.0, 10.0), (20.0, 10.0)),
        ((20.0, 10.0), (20.0, 20.0)),
        ((20.0, 20.0), (10.0, 20.0)),
        ((10.0, 20.0), (10.0, 10.0)),
    ] {
        let mut ln = Line::default();
        ln.common.layer = "ROOM".to_string();
        ln.start = Vector3::new(x0, y0, 0.0);
        ln.end = Vector3::new(x1, y1, 0.0);
        doc.add_entity(EntityType::Line(ln)).unwrap();
    }

    // 3. Nested inner room [2..6, 2..6] inside the L-room
    let mut inner = LwPolyline::new();
    inner.common.layer = "ROOM".to_string();
    inner.is_closed = true;
    for (x, y) in [(2.0, 2.0), (6.0, 2.0), (6.0, 6.0), (2.0, 6.0)] {
        inner.add_point(Vector2::new(x, y));
    }
    doc.add_entity(EntityType::LwPolyline(inner)).unwrap();

    // Place labels
    let mut t_l = Text::default();
    t_l.value = "LivingRoom".to_string();
    t_l.insertion_point = Vector3::new(15.0, 5.0, 0.0);
    doc.add_entity(EntityType::Text(Box::new(t_l))).unwrap();

    let mut t_notch = MText::default();
    t_notch.value = "StudyNotch".to_string();
    t_notch.insertion_point = Vector3::new(15.0, 15.0, 0.0);
    doc.add_entity(EntityType::MText(Box::new(t_notch))).unwrap();

    let mut t_inner = Text::default();
    t_inner.value = "Closet".to_string();
    t_inner.insertion_point = Vector3::new(4.0, 4.0, 0.0);
    doc.add_entity(EntityType::Text(Box::new(t_inner))).unwrap();

    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    let res = extract_closed_loops_in_scene(&scene, &[], None, 1.0, true, 50);

    assert_eq!(res.total, 3, "expected L-room (300), notch (100), inner (16)");
    let l_loop = &res.loops[0];
    let compact = extract_closed_loops_in_scene(&scene, &[], None, 1.0, false, 1);
    assert_eq!((compact.total, compact.returned, compact.truncated), (3, 1, true));
    assert_eq!(compact.loops[0].vertices.capacity(), 0);
    assert!(std::sync::Arc::ptr_eq(&compact.loops[0].origins, &l_loop.origins));
    assert!(!l_loop.vertices.is_empty());
    let notch_loop = &res.loops[1];
    let inner_loop = &res.loops[2];

    assert!((l_loop.area - 300.0).abs() < 1e-4);
    // Dimensionless ($INSUNITS=0) DXF with no explicit unit evidence -> area_m2 is None (consistent with total_net_area_m2).
    assert_eq!(res.total_net_area_m2, None);
    assert_eq!(l_loop.area_m2, None);
    // Point-in-polygon MUST NOT assign StudyNotch (in concave notch!) to L-room!
    assert!(l_loop.contained_texts.contains(&"LivingRoom".to_string()));
    assert!(!l_loop.contained_texts.contains(&"StudyNotch".to_string()));

    assert!((notch_loop.area - 100.0).abs() < 1e-4);
    assert_eq!(notch_loop.contained_texts, vec!["StudyNotch".to_string()]);

    assert!((inner_loop.area - 16.0).abs() < 1e-4);
    assert_eq!(inner_loop.contained_texts, vec!["Closet".to_string()]);
}

#[test]
fn test_public_apis_on_dxf_and_scene_cache() {
    let dir = std::env::temp_dir().join(format!("cadpeek_scene_ir_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dxf_path = dir.join("sample.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let mut c = Circle::default();
    c.common.layer = "AXIS".to_string();
    c.center = Vector3::new(50.0, 50.0, 0.0);
    c.radius = 10.0;
    doc.add_entity(EntityType::Circle(c)).unwrap();

    let mut ln = Line::default();
    ln.common.layer = "WALL".to_string();
    ln.start = Vector3::new(0.0, 0.0, 0.0);
    ln.end = Vector3::new(100.0, 0.0, 0.0);
    doc.add_entity(EntityType::Line(ln)).unwrap();

    DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
    let p_str = dxf_path.to_str().unwrap();

    clear_scene_cache();
    let unrotated = load_or_build_scene_with_rotate(p_str, "Model", false).unwrap();
    let rotated = load_or_build_scene_with_rotate(p_str, "Model", true).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&unrotated, &rotated));
    assert!(!std::sync::Arc::ptr_eq(&unrotated.entity_rtree, &rotated.entity_rtree));
    assert!(unrotated.cached_canonical.get().is_none());
    assert!(rotated.cached_canonical.get().is_none());
    let axis_layers = ["axis".to_string()];
    let q1 = query_scene_entities_rs(
        p_str,
        "Model",
        &SceneQueryFilter {
            bbox: Some([45.0, 45.0, 55.0, 55.0]),
            layers: &axis_layers,
            ..SceneQueryFilter::default()
        },
        false,
        10,
    )
    .unwrap();
    assert_eq!(q1.total, 1);
    assert_eq!(q1.returned, 1);
    assert!(!q1.truncated);
    assert!(q1.entities[0].points.is_empty());
    assert!(rotated.cached_canonical.get().is_none());

    let q_lim =
        query_scene_entities_rs(p_str, "Model", &SceneQueryFilter::default(), true, 1).unwrap();
    assert_eq!(q_lim.total, 2);
    assert_eq!(q_lim.returned, 1);
    assert!(q_lim.truncated);

    let blks = list_block_instances_rs(p_str, "Model", None, None, None, 10).unwrap();
    assert_eq!(blks.total, 0);

    let loops = extract_closed_loops_rs(p_str, "Model", &[], None, 1.0, false, 10).unwrap();
    assert_eq!(loops.total, 1);
    assert!(loops.loops[0].vertices.is_empty());
    // Zero calibrating dimensions -> both total_net_area_m2 and loops[0].area_m2 stay None consistently.
    assert_eq!(loops.total_net_area_m2, None);
    assert_eq!(loops.loops[0].area_m2, None);
    assert_eq!(
        loops.area_m2_unavailable_reason.as_deref(),
        Some("no_calibrating_dimensions")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_xclip_child_pruning_cycle_guard_minsert_cap_and_lru_cache() {
    // 1. XClip prunes child entities outside clip boundary during scene normalization
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("CLIPPED_BLK");
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();

    let mut ln_in = Line::default();
    ln_in.common.owner_handle = br_h;
    ln_in.start = Vector3::new(2.0, 2.0, 0.0);
    ln_in.end = Vector3::new(8.0, 8.0, 0.0);
    doc.add_entity(EntityType::Line(ln_in)).unwrap();

    let mut ln_out = Line::default();
    ln_out.common.owner_handle = br_h;
    ln_out.start = Vector3::new(50.0, 50.0, 0.0);
    ln_out.end = Vector3::new(60.0, 60.0, 0.0);
    doc.add_entity(EntityType::Line(ln_out)).unwrap();

    let ins = Insert::new("CLIPPED_BLK", Vector3::new(0.0, 0.0, 0.0));
    let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    add_xclip_to_insert(
        &mut doc,
        ins_h,
        vec![Vector2::new(0.0, 0.0), Vector2::new(10.0, 10.0)],
        false,
    );

    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.entities.len(), 1, "outside line must be clipped out");

    // 2. Cycle guard & MINSERT > 200 cap set truncated = true
    let mut cyc_doc = CadDocument::new();
    let mut cyc_br = BlockRecord::new("SELF_REF");
    let cyc_h = cyc_doc.allocate_handle();
    cyc_br.handle = cyc_h;
    cyc_doc.block_records.add(cyc_br).unwrap();
    let mut self_ins = Insert::new("SELF_REF", Vector3::new(0.0, 0.0, 0.0));
    self_ins.common.owner_handle = cyc_h;
    cyc_doc.add_entity(EntityType::Insert(Box::new(self_ins))).unwrap();
    cyc_doc
        .add_entity(EntityType::Insert(Box::new(Insert::new(
            "SELF_REF",
            Vector3::new(0.0, 0.0, 0.0),
        ))))
        .unwrap();
    let cyc_scene = build_normalized_scene(&cyc_doc, "Model", &[]).unwrap();
    assert!(cyc_scene.truncated);

    let mut big_doc = CadDocument::new();
    let mut b_br = BlockRecord::new("DOT");
    let b_h = big_doc.allocate_handle();
    b_br.handle = b_h;
    big_doc.block_records.add(b_br).unwrap();
    let mut big_ins = Insert::new("DOT", Vector3::new(0.0, 0.0, 0.0));
    big_ins.row_count = 205;
    big_ins.column_count = 1;
    big_doc.add_entity(EntityType::Insert(Box::new(big_ins))).unwrap();
    let big_scene = build_normalized_scene(&big_doc, "Model", &[]).unwrap();
    assert_eq!(big_scene.block_instances.len(), MAX_MINSERT_DIM as usize);
    assert!(big_scene.truncated);

}

#[test]
fn the_text_index_is_built_on_the_first_lookup_and_already_counted_in_the_cache_size() {
    let mut doc = CadDocument::new();
    for (value, x) in [("A", 1.0), ("  ", 2.0), ("B", 3.0), ("B", 3.0)] {
        let mut text = Text::default();
        text.value = value.to_string();
        text.insertion_point = Vector3::new(x, 5.0, 0.0);
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    }
    doc.add_entity(EntityType::Line(acadrust::entities::Line::from_coords(0., 0., 0., 9., 0., 0.))).unwrap();
    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert!(scene.text_rtree.get().is_none());
    let size = estimate_scene_bytes(&scene);

    let mut rows: Vec<_> = scene.text_rtree().iter().map(|row| (row.data, *row.geom())).collect();
    rows.sort_unstable_by_key(|row| row.0);
    let expected: Vec<_> = scene.entities.iter().enumerate()
        .filter(|(_, e)| e.text.as_deref().is_some_and(|text| !text.trim().is_empty()))
        .map(|(i, e)| (i, [(e.bbox[0] + e.bbox[2]) * 0.5, (e.bbox[1] + e.bbox[3]) * 0.5]))
        .collect();
    assert_eq!(expected.len(), 3);
    assert_eq!(rows, expected);
    assert!(std::ptr::eq(scene.text_rtree(), scene.text_rtree()));

    assert_eq!(estimate_scene_bytes(&scene), size);
    let first = scene.entities.iter_mut().find(|e| e.text.as_deref() == Some("A")).unwrap();
    first.text = Some(" ".into());
    assert_eq!(estimate_scene_bytes(&scene), size - 64);
}

#[test]
fn scene_cache_mru_survives_capacity_eviction() {
    // Other parallel tests deliberately evict the global cache on budget pressure.
    // Keep the real loader and cache, but give the capacity test its own process.
    const CHILD: &str = "CADPEEK_TEST_ISOLATED_MRU";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "scene_ir::tests::scene_cache_mru_survives_capacity_eviction"])
            .env(CHILD, "1")
            .env("CADPEEK_SCENE_CACHE_MB", "128")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    clear_scene_cache();
    let dir = std::env::temp_dir().join(format!("cadpeek_lru_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    for i in 0..10 {
        let p = dir.join(format!("d{i}.dxf"));
        let mut d = CadDocument::new();
        let mut ln = Line::default();
        ln.start = Vector3::new(0.0, 0.0, 0.0);
        ln.end = Vector3::new((i + 1) as f64, 0.0, 0.0);
        d.add_entity(EntityType::Line(ln)).unwrap();
        DxfWriter::new(&d).write_to_file(&p).unwrap();
        paths.push(p);
    }
    for p in &paths[0..8] {
        let _ = load_or_build_scene(p.to_str().unwrap(), "Model").unwrap();
    }
    // Touch paths[0] so it becomes MRU, then insert 2 more -> paths[1] evicted, paths[0] kept
    let s0_a = load_or_build_scene(paths[0].to_str().unwrap(), "Model").unwrap();
    let _ = load_or_build_scene(paths[8].to_str().unwrap(), "Model").unwrap();
    let _ = load_or_build_scene(paths[9].to_str().unwrap(), "Model").unwrap();
    let s0_b = load_or_build_scene(paths[0].to_str().unwrap(), "Model").unwrap();
    assert!(std::sync::Arc::ptr_eq(&s0_a, &s0_b), "MRU slot should remain cached");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_scene_cache_byte_budget_lru_eviction() {
    let make_slot = |name: &str, est_bytes: usize| -> CachedSceneSlot {
        let scene = build_normalized_scene(&CadDocument::new(), "Model", &[]).unwrap();
        CachedSceneSlot {
            key: SceneKey {
                path: name.to_string(),
                layout: "Model".to_string(),
                exact_layout: false,
                auto_rotate: true,
                policy: crate::fidelity_ext::XrefSandboxPolicy::Disabled,
                include_hidden_layers: false,
            },
            version: FileVersion::sample(42),
            dependencies: std::sync::Arc::default(),
            est_bytes,
            scene: std::sync::Arc::new(scene),
            source_doc: std::sync::Weak::new(),
        }
    };

    let mut lazy = SceneLruCache::new();
    lazy.insert_with_budget(make_slot("cached", 40), 100);
    let held = std::sync::Arc::clone(&lazy.entries[0].scene);
    assert!(lazy.charge(&held, 60, 100).is_none());
    assert_eq!(lazy.total_bytes(), 100);
    assert!(lazy.charge(&held, 1, 100).is_some());
    lazy.insert_with_budget(make_slot("cached", 40), 100);
    assert!(lazy.charge(&held, 100, 100).is_none());
    assert_eq!(lazy.total_bytes(), 40);

    let budget = 100;
    let mut cache = SceneLruCache::new();
    assert!(cache.insert_with_budget(make_slot("a", 45), budget).is_empty());
    assert!(cache.insert_with_budget(make_slot("b", 45), budget).is_empty());
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.total_bytes(), 90);

    // Inserting 45 bytes exceeds 100-byte budget -> evicts LRU ("a")
    let evicted = cache.insert_with_budget(make_slot("c", 45), budget);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].key.path, "a");
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.total_bytes(), 90);

    // Mega scene exceeding budget must NOT reside in the global cache
    let evicted_mega = cache.insert_with_budget(make_slot("mega", 180), budget);
    assert_eq!(evicted_mega.len(), 1);
    assert_eq!(evicted_mega[0].key.path, "mega");
    assert_eq!(cache.entries.len(), 2);
    assert!(cache.total_bytes() <= budget);

    // L1 stat hit, L2 CAS utime immunity, and L2 content-change invalidation
    let b = make_slot("b", 45);
    assert!(cache.get_matching(&b.key, FileVersion::sample(42)).is_some());
    assert!(cache.get_matching(&b.key, FileVersion::sample(43)).is_none());

    // Budget == 0 disables caching and drains existing entries
    let evicted_zero = cache.insert_with_budget(make_slot("z", 10), 0);
    assert_eq!(evicted_zero.iter().map(|s| s.key.path.as_str()).collect::<Vec<_>>(), ["c", "b", "z"]);
    assert!(cache.entries.is_empty());
}

#[test]
fn strict_orientation_rejects_invalid_and_crossed_rings() {
    use geo::Orientation::{Clockwise, CounterClockwise};
    let mut buf = RingBuffer::default();
    let mut pts = [[0., 0.], [4., 0.], [4., 3.], [0., 3.]];
    for offset in [0., 22_500_123.] {
        let mut square = pts.map(|[x, y]| [x + offset, y + offset]);
        assert_eq!(buf.strict_orientation(&square), Some(CounterClockwise));
        square.reverse();
        assert_eq!(buf.strict_orientation(&square), Some(Clockwise));
    }
    let ptr = buf.0.as_ptr();
    assert_eq!(buf.strict_orientation(&pts[..3]), Some(CounterClockwise));
    assert_eq!(buf.0.as_ptr(), ptr);
    assert_eq!(buf.strict_orientation(&pts[..2]), None);
    pts.swap(0, 1);
    assert_eq!(buf.strict_orientation(&pts), None);
    for invalid in [
        [[0., 3.], [2., -3.], [-3., 1.], [3., 1.], [-2., -3.]],
        [[0., 0.], [3., 0.], [1., 1.], [3., 2.], [0., 2.]],
        [[0., 0.], [1., 0.], [2., 0.], [2., 2.], [0., 2.]],
        [[0., 0.], [2., 0.], [2., 0.], [2., 2.], [0., 2.]],
        [[0., 0.], [2., 0.], [2., 2.], [0., 2.], [0., 0.]],
        [[0., 0.], [2., 0.], [2., 2.], [0., 2.], [f64::NAN, 1.]],
    ] {
        assert_eq!(buf.strict_orientation(&invalid), None, "{invalid:?}");
    }
}

#[test]
fn centroid_reuses_storage_across_orientation_and_scale() {
    let mut buffer = RingBuffer::default();
    let origin = [22_500_123.0, 3_512_789.0];
    let [x, y] = origin;
    let mut pts = [[x, y], [x + 6., y], [x, y + 3.]];
    assert_eq!(buffer.compute(&pts, origin), [x + 2., y + 1.]);
    let ptr = buffer.0.as_ptr();
    pts.reverse();
    assert_eq!(buffer.compute(&pts, origin), [x + 2., y + 1.]);
    assert_eq!(buffer.0.as_ptr(), ptr);
    let flat = [[x, y], [x + 1., y], [x + 8., y]];
    assert_eq!(buffer.compute(&flat, origin), [x + 3., y]);
    let tiny = [[0., 0.], [6e-9, 0.], [0., 3e-9]];
    let c = buffer.compute(&tiny, [0.; 2]);
    assert!((c[0] - 2e-9).abs() < 1e-23 && (c[1] - 1e-9).abs() < 1e-23);
    assert_eq!(buffer.0.as_ptr(), ptr);
}

#[test]
fn test_cgcs2000_mega_coordinate_area_and_centroid_precision() {
    let ox = 22_500_123.456;
    let oy = 3_512_789.123;
    let rect = vec![
        [ox, oy],
        [ox + 10.0, oy],
        [ox + 10.0, oy + 10.0],
        [ox, oy + 10.0],
    ];
    let area = contour_signed_area(&rect).abs();
    assert!(
        (area - 100.0).abs() < 1e-6,
        "expected 100.0 at CGCS2000 mega coords, got {area}"
    );
    let centroid = polygon_centroid(&rect);
    assert!(
        (centroid[0] - (ox + 5.0)).abs() < 1e-6 && (centroid[1] - (oy + 5.0)).abs() < 1e-6,
        "unexpected centroid {centroid:?}"
    );
    let (overlay_area, count) = net_area_via_overlay(&[rect]);
    assert_eq!(count, 1);
    assert!(
        (overlay_area - 100.0).abs() < 1e-4,
        "expected FloatOverlay net area ~100.0 at CGCS2000 mega coords, got {overlay_area}"
    );
}

#[test]
fn test_scene_mline_length_and_slanted_single_char_stitching() {
    use acadrust::entities::MLine;
    let mut doc = CadDocument::new();

    // MLINE along (0,0) -> (100,0) -> (100,50)
    let mut ml = MLine::from_points(&[
        acadrust::Vector3::new(0.0, 0.0, 0.0),
        acadrust::Vector3::new(100.0, 0.0, 0.0),
        acadrust::Vector3::new(100.0, 50.0, 0.0),
    ]);
    ml.scale_factor = 10.0;
    doc.add_entity(EntityType::MLine(Box::new(ml))).unwrap();

    // Slanted single-char MTEXT tokens like '784.000' with h=3.46
    let coords = [
        ("7", 10.0, 10.0),
        ("8", 13.0, 10.0),
        ("4", 15.2, 12.0),
        (".", 17.5, 13.5),
        ("0", 19.8, 15.0),
        ("0", 22.1, 16.5),
        ("0", 24.4, 18.0),
    ];
    for (ch, x, y) in coords {
        let mut mt = MText::with_value(ch.to_string(), acadrust::Vector3::new(x, y, 0.0));
        mt.height = 3.46;
        doc.add_entity(EntityType::MText(Box::new(mt))).unwrap();
    }

    let scene = build_normalized_scene_with_opts(&doc, None, "auto", false, &[]).unwrap();
    let ml_len: f64 = scene
        .entities
        .iter()
        .filter(|e| e.etype == "MLINE")
        .map(|e| e.length)
        .sum();
    assert!(ml_len > 200.0, "expected positive exploded MLINE length, got {ml_len}");
    assert!(
        scene.entities.iter().any(|e| {
            e.etype == "STITCHED_TOKEN" && e.text.as_deref() == Some("784.000") && e.height > 3.0
        }),
        "expected slanted single-char MTEXT to stitch into 784.000 in SceneIR"
    );
}

#[test]
fn conic_overlay_disjoint_holes_and_nested_islands() {
    for count in [2, 64, 65] {
        let mut doc = CadDocument::new();
        let mut border = LwPolyline::new();
        border.is_closed = true;
        for (x, y) in [(0., 0.), (250., 0.), (250., 250.), (0., 250.)] {
            border.vertices.push(acadrust::entities::LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(border)).unwrap();
        for i in 0..count {
            let (x, y) = (15.0 + 25.0 * f64::from(i % 9), 15.0 + 25.0 * f64::from(i / 9));
            doc.add_entity(EntityType::Circle(Circle::from_coords(x, y, 0., 10.))).unwrap();
        }
        let mut expected = 62_500.0 - f64::from(count) * 100.0 * PI;
        if count == 2 {
            for x in [15., 40.] {
                doc.add_entity(EntityType::Circle(Circle::from_coords(x, 15., 0., 5.))).unwrap();
            }
            expected += 50. * PI;
        }
        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let sum = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
        assert!(!sum.degraded);
        assert!((sum.total_net_area.unwrap() - expected).abs() < 1e-8, "{count} holes");
        assert_eq!(sum.total_gross_area, Some(62_500.0));
    }
}

#[test]
fn conic_overlay_translated_tangent_and_overlap() {
    let ox = 22_500_123.456;
    for (dx, expected) in [(200., 2. * PI), (100., 4. * PI / 3. + 3f64.sqrt() / 2.)] {
        let mut doc = CadDocument::new();
        for x in [ox, ox + dx] {
            doc.add_entity(EntityType::Circle(Circle::from_coords(x, -ox, 0., 100.))).unwrap();
        }
        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let sum = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
        assert!(!sum.degraded);
        assert!((sum.total_net_area.unwrap() / 10000. / expected - 1.).abs() < 1e-6);
    }
}

#[test]
fn test_greens_theorem_exact_bulge_circle_and_hole_area() {
    use acadrust::entities::{LwPolyline, LwVertex};
    use acadrust::types::Vector2;
    let mut doc = CadDocument::new();
    // Outer circle R=100 as closed 2-vertex bulge=1.0 LWPOLYLINE
    let mut outer = LwPolyline::new();
    outer.is_closed = true;
    outer.vertices = vec![
        LwVertex::with_bulge(Vector2::new(-100.0, 0.0), 1.0),
        LwVertex::with_bulge(Vector2::new(100.0, 0.0), 1.0),
    ];
    doc.add_entity(EntityType::LwPolyline(outer)).unwrap();

    let scene1 = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let raw1 = compute_closed_loops_with_gap_tol(&scene1, &[], None, None);
    let loops1 = extract_closed_loops_in_scene(&scene1, &[], None, 0.0, false, 100);
    let exact_outer = std::f64::consts::PI * 100.0 * 100.0;
    let raw1_net = raw1.total_net_area.unwrap();
    let loops1_net = loops1.total_net_area.unwrap();
    let raw_err1 = (raw1_net - exact_outer).abs() / exact_outer;
    let json_err1 = (loops1_net - exact_outer).abs() / exact_outer;
    assert!(
        raw_err1 < 1e-12 && json_err1 < 1e-6,
        "Green's theorem bulge-circle area expected exact {exact_outer}, raw={raw1_net} (err={raw_err1}), json={loops1_net} (err={json_err1})",
    );

    // Add inner circular hole R=40 -> exact net area = pi*(100^2 - 40^2)
    let mut inner = LwPolyline::new();
    inner.is_closed = true;
    inner.vertices = vec![
        LwVertex::with_bulge(Vector2::new(-40.0, 0.0), 1.0),
        LwVertex::with_bulge(Vector2::new(40.0, 0.0), 1.0),
    ];
    doc.add_entity(EntityType::LwPolyline(inner)).unwrap();
    let scene2 = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let raw2 = compute_closed_loops_with_gap_tol(&scene2, &[], None, None);
    let loops2 = extract_closed_loops_in_scene(&scene2, &[], None, 0.0, false, 100);
    let exact_annulus = std::f64::consts::PI * (100.0 * 100.0 - 40.0 * 40.0);
    let raw2_net = raw2.total_net_area.unwrap();
    let loops2_net = loops2.total_net_area.unwrap();
    let raw_err2 = (raw2_net - exact_annulus).abs() / exact_annulus;
    let json_err2 = (loops2_net - exact_annulus).abs() / exact_annulus;
    assert!(
        raw_err2 < 1e-12 && json_err2 < 1e-6,
        "Green's theorem annulus area expected exact {exact_annulus}, raw={raw2_net} (err={raw_err2}), json={loops2_net} (err={json_err2})",
    );
}

#[test]
fn dimension_samples_borrow_contiguous_rows_and_preserve_fallback() {
    use std::borrow::Cow;
    let mut scene = build_normalized_scene(&CadDocument::new(), "Model", &[]).unwrap();
    scene.dim_samples = [0., 1., 4., 2.].into_iter().map(|x| crate::DimScaleSample {
        bbox: [x, 0., x, 1.],
        dimlfac: x + 1.,
        dimpost_unit_to_m: None,
        explicit_m_per_cad: None,
    }).collect();
    for bbox in [None, Some([9., 0., 10., 1.]), Some([4., 1., 0., 0.])] {
        let samples = scene.dim_samples_view(bbox);
        assert_eq!(samples.len(), 4);
        assert_eq!(samples.as_ptr(), scene.dim_samples.as_ptr());
    }
    let local = scene.dim_samples_view(Some([2., 0., 4., 1.]));
    assert_eq!(local.len(), 2);
    assert_eq!(local.as_ptr(), scene.dim_samples[2..].as_ptr());
    let sparse = scene.dim_samples_view(Some([2., 1., 0., 0.]));
    assert!(matches!(sparse, Cow::Owned(_)));
    assert_eq!(sparse.iter().map(|s| s.dimlfac).collect::<Vec<_>>(), [1., 2., 3.]);
}

#[test]
fn model_unit_reads_the_dimensions_measure_reads_under_a_wipeout() {
    use crate::scene_ir::spatial::Representation;
    // `$INSUNITS = 1` from an English template on a millimetre room with a 900 mm door.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/fixtures/takeoff_bench/02_fake_inches_metric_mm.dxf");
    let (doc, _) = crate::doc_loader::load_cad_doc(&path).unwrap();
    assert_eq!(doc.header.insertion_units, 1);
    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    // The fixture carries its own dimensions; verify Rule 1 fires with calibrating samples,
    // then clear them to test empty/unscoped behavior against measure's exact contract.
    assert!(!scene.dim_samples.is_empty());
    assert_eq!(scene.model_unit_mm(), Some(1.));
    scene.dim_samples.clear();
    // Without calibrating dimensions, measure returns `no_calibrating_dimensions` (not
    // `insunits`), so Rule 1 does not run and `model_unit_mm` leaves the declared header.
    assert_eq!(scene.model_unit_mm(), Some(25.4));
    let (none, unscoped) = scene.unit_dim_samples(None, false);
    assert!(none.is_empty() && !unscoped);

    // A host dimension whose DIMPOST names a unit, hidden under a WIPEOUT.
    scene.dim_samples.push(crate::DimScaleSample {
        bbox: [0., 0., 900., 50.],
        dimlfac: 1.,
        dimpost_unit_to_m: Some(0.001),
        explicit_m_per_cad: None,
    });
    scene.entities.push(SceneEntity {
        representation: Representation::Dimension,
        occluded_by_wipeout: true,
        bbox: [0., 0., 900., 50.],
        ..Default::default()
    });
    let (hidden, unscoped) = scene.unit_dim_samples(None, false);
    assert!(hidden.is_empty() && unscoped);
    for bbox in [None, Some([0., 0., 900., 50.]), Some([-1e8, -1e8, 1e8, 1e8])] {
        assert!(scene.unit_dim_samples(bbox, false).1);
        assert_eq!(scene.unit_dim_samples(bbox, true).0.len(), 1);
    }
    // With the host dimension hidden under a WIPEOUT, `unit_dim_samples` abstains and returns
    // `&[]`, so measure gets `no_calibrating_dimensions` rather than `insunits` or the hidden
    // `DIMPOST`, and `model_unit_mm` leaves the declared header untouched.
    assert_eq!(scene.model_unit_mm(), Some(25.4));

    // An occluded dimension from an XREF says nothing about the host's samples.
    let last = scene.entities.len() - 1;
    scene.entities[last].source_document_id = 1;
    let (kept, unscoped) = scene.unit_dim_samples(None, false);
    assert_eq!((kept.len(), unscoped), (1, false));
    // A visible host dimension is evidence as before.
    scene.entities[last].source_document_id = 0;
    scene.entities[last].occluded_by_wipeout = false;
    let (kept, unscoped) = scene.unit_dim_samples(None, false);
    assert_eq!((kept.len(), unscoped), (1, false));
    assert_eq!(kept.as_ptr(), scene.dim_samples.as_ptr());
}

#[test]
fn viewport_compaction_preserves_prefix_and_split_order() {
    let row = |handle| SceneEntity { handle, ..Default::default() };
    for counts in [[0, 0, 0, 0], [1, 1, 1, 1], [3, 2, 0, 4], [0, 2, 3, 1], [3, 0, 1, 0]] {
        let mut rows = (0..=4).map(row).collect::<Vec<_>>();
        let mut expected = vec![0];
        for (i, &count) in counts.iter().enumerate() {
            expected.extend((0..count).map(|n| (i as u64 + 1) * 10 + n));
        }
        compact_viewport_rows(&mut rows, 1, |r, extra| {
            let n = counts[r.handle as usize - 1];
            if n == 0 { return false; }
            extra.extend((0..n-1).map(|j| row(r.handle * 10 + j)));
            r.handle = r.handle * 10 + n - 1;
            true
        });
        assert_eq!(rows.iter().map(|r| r.handle).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn viewport_fragments_move_buffers_and_preserve_instance() {
    let row = SceneEntity {
        source_document_id: 3,
        handle: 17,
        insert_handle_path: std::sync::Arc::from(["F[1,2]".into()]),
        points: vec![[0., 0.]; 1024],
        seg_curvatures: vec![(1., 1.); 1023],
        ..Default::default()
    };
    let identity = row.insert_handle_path.as_ptr();
    let a = vec![[1., 0.], [2., 0.]];
    let b = vec![[5., 0.], [9., 0.]];
    let buffers = [a.as_ptr(), b.as_ptr()];
    let mut out = Vec::new();
    append_viewport_fragments(&mut out, row, [(a, 1., 0.), (b, 4., 0.)].into_iter());
    assert_eq!(out.len(), 2);
    for (fragment, buffer) in out.iter().zip(buffers) {
        assert_eq!(fragment.points.as_ptr(), buffer);
        assert_eq!(fragment.seg_curvatures.capacity(), 0);
        assert_eq!(fragment.insert_handle_path.as_ref(), ["F[1,2]"]);
        assert_eq!((fragment.source_document_id, fragment.handle), (3, 17));
    }
    assert_eq!(out[1].insert_handle_path.as_ptr(), identity);
    assert_eq!(out[1].bbox, [5., 0., 9., 0.]);
    assert_eq!(out[1].length, 4.);
}

#[test]
fn wipeout_borrows_ccw_and_unions_opposite_winding_by_draw_order() {
    let make = |kind: &str, points: Vec<[f64; 2]>| SceneEntity {
        bbox: bbox_from_points(&points).unwrap(),
        points,
        etype: kind.into(),
        space: "Model".into(),
        closed: kind != "LINE",
        ..Default::default()
    };
    let line = make("LINE", vec![[0., 1.], [10., 1.]]);
    let mut other_space = line.clone();
    other_space.space = "Layout1".into();
    let left = make("WIPEOUT", vec![[0., 0.], [7., 0.], [7., 2.], [0., 2.]]);
    let right = make("WIPEOUT", vec![[3., 0.], [3., 2.], [10., 2.], [10., 0.]]);
    assert_eq!(ccw_ring(&left.points).as_ptr(), left.points.as_ptr());
    assert!(matches!(ccw_ring(&right.points), std::borrow::Cow::Owned(_)));
    let closed = make("LWPOLYLINE", vec![[0., 0.], [0., 2.], [10., 2.], [10., 0.]]);
    let mut rows = [line.clone(), closed, other_space, left, right, line];
    assert_eq!(apply_wipeout_occlusion(&mut rows), 2);
    assert_eq!(rows.map(|e| e.occluded_by_wipeout), [true, true, false, false, false, false]);
}

#[test]
fn test_battle4_i_overlay_concave_nonrect_vpclip_polygon_and_polyline() {
    // Concave L-shaped VPCLIP contour (area = 100*100 - 50*50 = 7500)
    let l_clip: Vec<[f64; 2]> = vec![
        [0.0, 0.0],
        [100.0, 0.0],
        [100.0, 50.0],
        [50.0, 50.0],
        [50.0, 100.0],
        [0.0, 100.0],
    ];
    // Closed square covering full [0..100]^2 must clip to exact area 7500
    let full_sq = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
    let clipped_polys = clip_polygon_by_contour(&full_sq, &l_clip);
    let clipped_area: f64 = clipped_polys
        .iter()
        .map(|r| contour_signed_area(r).abs())
        .sum();
    assert!(
        (clipped_area - 7500.0).abs() < 1e-3,
        "expected L-clipped area 7500, got {clipped_area}"
    );

    // Open horizontal line at y=75 spanning x=-20..120 must clip strictly to [0..50] (length 50)
    let line_top = vec![[-20.0, 75.0], [120.0, 75.0]];
    let chains = clip_open_polyline_by_contour(&line_top, &l_clip);
    assert_eq!(chains.len(), 1, "expected 1 clipped segment, got {chains:?}");
    let len = polyline_perimeter(&chains[0], false);
    assert!((len - 50.0).abs() < 1e-3, "expected clipped length 50, got {len}");
}

#[test]
fn test_stage1_i_overlay_i64_mega_coords_relate_and_simplify_union() {
    // CGCS2000 mega-coordinate shift (38.5M, 4.2M): i32 engine would lose precision, i64 stays exact.
    let ox = 38_500_000.0_f64;
    let oy = 4_200_000.0_f64;
    let outer = vec![
        [ox, oy],
        [ox + 100.0, oy],
        [ox + 100.0, oy + 100.0],
        [ox, oy + 100.0],
    ];
    let inner = vec![
        [ox + 20.0, oy + 20.0],
        [ox + 80.0, oy + 20.0],
        [ox + 80.0, oy + 80.0],
        [ox + 20.0, oy + 80.0],
    ];
    let clipped = clip_polygon_by_contour(&inner, &outer);
    let area: f64 = clipped.iter().map(|r| contour_signed_area(r).abs()).sum();
    assert!((area - 3600.0).abs() < 1e-2, "expected 3600 at CGCS2000 coords, got {area}");

    // FloatRelate i64 predicates
    assert!(polygon_covers_i64(&outer, &inner));
    assert!(!polygon_covers_i64(&inner, &outer));
    assert!(polygons_intersect_i64(&outer, &inner));
    let distant = vec![
        [ox + 500.0, oy + 500.0],
        [ox + 600.0, oy + 500.0],
        [ox + 600.0, oy + 600.0],
        [ox + 500.0, oy + 600.0],
    ];
    assert!(!polygons_intersect_i64(&outer, &distant));

    // SimplifyShape batch union (two adjacent 10x10 tiles -> single 20x10 shape)
    let tiles = vec![
        vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
        vec![[10.0, 0.0], [20.0, 0.0], [20.0, 10.0], [10.0, 10.0]],
    ];
    let merged = union_polygons_i64(&tiles);
    assert_eq!(merged.len(), 1);
    let merged_area: f64 = merged[0].iter().map(|r| contour_signed_area(r).abs()).sum();
    assert!((merged_area - 200.0).abs() < 1e-3);

    // Overlapping WIPEOUT masks must union (NonZero), NOT XOR-cancel (EvenOdd)!
    let poly = vec![[2.0, 2.0], [8.0, 2.0], [8.0, 8.0], [2.0, 8.0]]; // area = 36
    let wipeout_a = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let wipeout_b = vec![[0.0, 0.0], [10.0, 10.0], [10.0, 0.0]]; // CW overlapping mask
    let wipeout_c = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]; // exact duplicate overlap
    let shapes = clip_polygon_shapes_by_contours(&poly, &[&wipeout_a, &wipeout_c]);
    let covered: f64 = shapes
        .iter()
        .map(|s| {
            let outer = contour_signed_area(&s[0]).abs();
            let holes: f64 = s[1..].iter().map(|h| contour_signed_area(h).abs()).sum();
            (outer - holes).max(0.0)
        })
        .sum();
    assert!(
        (covered - 36.0).abs() < 1e-3,
        "two identical overlapping WIPEOUTs must cover full 36.0 (NonZero union), not XOR to 0; got {covered}"
    );
    let line_covered = clip_open_polyline_by_contours(
        &[[2.0, 5.0], [8.0, 5.0]], &[&wipeout_a, &ccw_ring(&wipeout_b), &wipeout_c],
    );
    let cov_len: f64 = line_covered.iter().map(|c| polyline_perimeter(c, false)).sum();
    assert!(
        (cov_len - 6.0).abs() < 1e-3,
        "overlapping WIPEOUTs must cover full open segment length 6.0, got {cov_len}"
    );
}

#[test]
fn hatch_style_tracks_local_islands_independent_of_distance_and_winding() {
    use acadrust::entities::HatchStyleType::{Normal, Outer, Ignore};
    let square = |x: f64, y: f64, w: f64| vec![[x,y], [x+w,y], [x+w,y+w], [x,y+w]];
    for distance in [100., 1e10] {
        for reverse in [false, true] {
            let mut hole = square(2., 2., 6.);
            if reverse { hole.reverse(); }
            let rings = [square(0., 0., 10.), hole, square(4., 4., 2.), square(distance, 0., 3.)];
            for (style, expected) in [(Outer, 73.), (Normal, 77.), (Ignore, 109.)] {
                let area = compute_hatch_area_by_style(&rings, style);
                assert!((area - expected).abs() < 1e-8, "{distance} {reverse}: {area} vs {expected}");
            }
        }
    }
}

#[test]
fn partition_disjoint_bbox_components_keep_transitive_and_duplicate_ids() {
    let mut boxes = vec![[5., 0., 6., 1.], [0., 0., 1., 1.], [3., 0., 5., 1.],
                         [0., 3., 1., 4.], [1., 0., 3., 1.]];
    boxes.extend(std::iter::repeat_n([1., 0., 3., 1.], 8192));
    let groups = partition_disjoint_bbox_components(&boxes, 0.);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[1], [3]);
    assert!(groups[0].iter().copied().eq((0..boxes.len()).filter(|&i| i != 3)));
}

#[test]
fn partition_long_chains_and_cliques_keep_input_order() {
    let n = 16_384usize;
    let started = std::time::Instant::now();
    let groups = partition_by_bounds(3 * n, 0., |i| {
        let x = (i / 3) as f64;
        match i % 3 {
            0 => [x, 0., x + 1., 0.],
            1 => [-x, 3., x, 6.],
            _ => [x, 9., x, 9.],
        }
    });
    assert_eq!(groups.len(), n + 2);
    for j in 0..2 {
        assert!(groups[j].iter().copied().eq((j..n * 3).step_by(3)));
    }
    for (i, group) in groups[2..].iter().enumerate() {
        assert_eq!(group, &[i * 3 + 2]);
    }
    eprintln!("partition {} boxes in {:?}", 3 * n, started.elapsed());
}

#[test]
fn test_partition_disjoint_bbox_components_exact_vs_bruteforce() {
    // Deterministic LCG PRNG for reproducible fuzz equivalence against O(N^2) brute force
    // across random, clustered, nested-frame, touching-edge, and zero-area bounding boxes.
    struct Lcg(u64);
    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0
        }
        fn next_f64(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
        }
    }
    let mut rng = Lcg(0x9E37_79B9_7F4A_7C15);

    let brute = |bboxes: &[[f64; 4]], pad_rel: f64| -> Vec<Vec<usize>> {
        let n = bboxes.len();
        let exp: Vec<[f64; 4]> = bboxes
            .iter()
            .map(|b| {
                let d = (b[2] - b[0]).hypot(b[3] - b[1]);
                let p = (d * pad_rel).max(1e-9);
                [b[0] - p, b[1] - p, b[2] + p, b[3] + p]
            })
            .collect();
        let mut par: Vec<usize> = (0..n).collect();
        fn find(par: &mut [usize], mut x: usize) -> usize {
            while par[x] != x {
                par[x] = par[par[x]];
                x = par[x];
            }
            x
        }
        for i in 0..n {
            for j in (i + 1)..n {
                if exp[i][0] <= exp[j][2]
                    && exp[j][0] <= exp[i][2]
                    && exp[i][1] <= exp[j][3]
                    && exp[j][1] <= exp[i][3]
                {
                    let ri = find(&mut par, i);
                    let rj = find(&mut par, j);
                    if ri != rj {
                        if ri < rj {
                            par[rj] = ri;
                        } else {
                            par[ri] = rj;
                        }
                    }
                }
            }
        }
        let mut groups: std::collections::BTreeMap<usize, Vec<usize>> =
            std::collections::BTreeMap::new();
        for i in 0..n {
            groups.entry(find(&mut par, i)).or_default().push(i);
        }
        groups.into_values().collect()
    };

    for case in 0..80 {
        let n = if case < 8 { [0, 1, 2, 3, 16, 63, 64, 65][case] } else { 64 + (rng.next_u64() as usize % 160) };
        let mut boxes = Vec::with_capacity(n);
        for k in 0..n {
            let mode = case % 4;
            let (x0, y0, w, h) = if mode == 0 {
                // Sparse scattered boxes with occasional bridges
                (rng.next_f64() * 100.0, rng.next_f64() * 100.0, rng.next_f64() * 8.0, rng.next_f64() * 8.0)
            } else if mode == 1 {
                // Adversarial 3-level nested frames + disjoint islands
                if k % 25 == 0 {
                    (rng.next_f64() * 20.0, rng.next_f64() * 20.0, 30.0 + rng.next_f64() * 30.0, 30.0 + rng.next_f64() * 30.0)
                } else {
                    (rng.next_f64() * 80.0, rng.next_f64() * 80.0, rng.next_f64() * 4.0, rng.next_f64() * 4.0)
                }
            } else if mode == 2 {
                // Quantized integer grid with exact touching edges & zero-height segments
                let gx = (rng.next_u64() % 20) as f64;
                let gy = (rng.next_u64() % 20) as f64;
                let gw = (rng.next_u64() % 4) as f64;
                let gh = (rng.next_u64() % 4) as f64;
                (gx, gy, gw, gh)
            } else {
                // Dense clique + far outlier
                if k == 0 {
                    (1e6, 1e6, 5.0, 5.0)
                } else {
                    (rng.next_f64() * 5.0, rng.next_f64() * 5.0, 2.0 + rng.next_f64() * 5.0, 2.0 + rng.next_f64() * 5.0)
                }
            };
            boxes.push([x0, y0, x0 + w, y0 + h]);
        }
        let got = partition_disjoint_bbox_components(&boxes, 1e-4);
        let exp = brute(&boxes, 1e-4);
        assert_eq!(got, exp, "bbox partition mismatch on fuzz case {case} (n={n})");
    }
}

#[test]
fn indexed_ray_matches_scan_on_both_sides_and_vertices() {
    let pts = vec![[0.,0.], [10.,0.], [10.,2.], [3.,2.], [2.,3.],
                   [3.,4.], [10.,4.], [10.,6.], [0.,6.]];
    let parent = ContourNode::new(pts, [0.,0.,10.,6.], 45., None, 1e-8);
    let tree = build_polygon_edge_rtree(&parent.pts);
    for x in [0., 1., 2., 2.5, 3., 4.999, 5., 8., 10.] {
        for y in [0., 1., 2., 2.5, 3., 4., 5., 6.] {
            let p = [x, y];
            assert_eq!(indexed_point_test(p, &parent, &tree, 0.0),
                       point_in_or_on_polygon(p, &parent.pts, 0.0), "{p:?}");
            assert_eq!(indexed_point_test(p, &parent, &tree, 1e-8),
                       point_in_or_on_polygon(p, &parent.pts, 1e-8), "{p:?}");
        }
    }
}

#[test]
fn arc_sampling_stabilizes_roundoff_without_merging_distinct_angles() {
    let quarter = PI / 2.0;
    for scale in [1e-6, 1.0, 1e9] {
        assert_eq!(adaptive_arc_steps(quarter + 2e-15, scale), 16);
        assert_eq!(adaptive_arc_steps(quarter - 2e-15, scale), 16);
        assert_eq!(adaptive_arc_steps(quarter + 1e-10, scale), 17);
    }
    let source = EdgeSource::whole(7, 0).portion(0.25, 0.75).oriented(true);
    assert_eq!(source.portion(0.0, 0.5).interval, [0.75, 0.5]);
}

#[test]
fn split_and_coincident_edges_keep_original_chords() {
    let mut input = Vec::new();
    for (row, (a, b)) in [
        ((0., 0.), (10., 0.)), ((10., 0.), (10., 6.)),
        ((10., 6.), (0., 6.)), ((0., 6.), (0., 0.)),
        ((10., 0.), (0., 0.)), ((5., -1.), (5., 7.)),
    ].into_iter().enumerate() {
        let mut seg = OpenSeg::straight(a, b, "0");
        seg.origin = Some(EdgeSource::whole(row, row + 7));
        input.push(seg);
    }
    let (faces, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
        &input, 1e-6, 1e-8, 1e-12, None, 1000, None, FacePolicy { minimal: true, ..Default::default() }, None,
    );
    assert!(!truncated && reason.is_none());
    assert_eq!(faces.len(), 2);
    for face in faces {
        for (i, &[x, y]) in face.pts.iter().enumerate() {
            let [nx, ny] = face.pts[(i + 1) % face.pts.len()];
            let mut actual = Vec::new();
            for &(edge, source) in &face.origins.edges {
                if edge == i {
                    let [row, chord] = source.chord;
                    assert_eq!(chord, row + 7);
                    let seg = &input[row];
                    for (t, (px, py)) in source.interval.into_iter().zip([(x, y), (nx, ny)]) {
                        assert!((seg.a.0 + t * (seg.b.0 - seg.a.0) - px).abs() < 1e-12);
                        assert!((seg.a.1 + t * (seg.b.1 - seg.a.1) - py).abs() < 1e-12);
                    }
                    actual.push(row);
                }
            }
            actual.sort_unstable();
            let expected = if y == 0. && ny == 0. { vec![0, 4] }
                else if y == 6. && ny == 6. { vec![2] }
                else if x == 0. && nx == 0. { vec![3] }
                else if x == 10. && nx == 10. { vec![1] }
                else { assert_eq!((x, nx), (5., 5.)); vec![5] };
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn array_faces_resolve_every_directed_contributor_in_its_snapshot() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("CROSS");
    let owner = doc.allocate_handle();
    block.handle = owner;
    doc.block_records.add(block).unwrap();
    for (x, y, u, v) in [
        (0., 0., 10., 0.), (10., 0., 10., 6.), (10., 6., 0., 6.),
        (0., 6., 0., 0.), (10., 0., 0., 0.), (5., -1., 5., 7.),
    ] {
        let mut line = Line::from_coords(x, y, 0., u, v, 0.);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let mut array = Insert::new("CROSS", Vector3::new(100., 20., 0.));
    array.column_count = 2;
    array.column_spacing = 30.;
    doc.add_entity(EntityType::Insert(Box::new(array))).unwrap();
    let mut scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    scene.doc_id = Some("revision-a".into());
    let result = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
    assert_eq!(result.loops.len(), 4);
    let mut paths = std::collections::HashSet::new();
    let mut keys = std::collections::HashSet::new();
    for ring in &result.loops {
        let mut path = None;
        let mut shared = 0;
        assert_eq!(ring.origins.edges.len(), 5);
        for group in ring.origins.edges.chunk_by(|a, b| a.0 == b.0) {
            let i = group[0].0;
            let a = ring.vertices[i];
            let b = ring.vertices[(i + 1) % ring.vertices.len()];
            let mut directions = vec![];
            for &(_, edge) in group {
                let [row, chord] = edge.chord;
                let e = &scene.entities[row];
                let sample = LoopOrigins::chord_sample(&scene, edge.chord).unwrap();
                let key = sample["source_ref"].as_str().unwrap();
                assert_eq!(key, source::key("revision-a", &scene, e));
                assert_ne!(key, source::key("revision-b", &scene, e));
                assert_eq!(sample["source_document_id"], 0);
                assert_eq!(sample["space"], "Model");
                assert_eq!(sample["handle_hex"], e.handle_hex);
                assert_eq!(sample["insert_handle_path"], serde_json::json!(e.insert_handle_path));
                assert_eq!(*path.get_or_insert(&e.insert_handle_path), &e.insert_handle_path);
                keys.insert(key.to_owned());
                let p = e.points[chord];
                let q = e.points[chord + 1];
                for (t, target) in edge.interval.into_iter().zip([a, b]) {
                    for axis in 0..2 {
                        assert!((p[axis] + t * (q[axis] - p[axis]) - target[axis]).abs() < 1e-10);
                    }
                }
                directions.push(edge.interval[1] > edge.interval[0]);
            }
            if group.len() > 1 {
                assert_eq!(group.len(), 2);
                assert_ne!(directions[0], directions[1]);
                shared += 1;
            }
        }
        assert_eq!(shared, 1);
        paths.insert(path.unwrap());
    }
    assert_eq!(paths.len(), 2);
    assert_eq!(keys.len(), 12);
}

#[test]
fn repeated_closed_contours_have_distinct_origins() {
    let mut doc = CadDocument::new();
    for _ in 0..2 {
        let mut p = LwPolyline::new();
        for (x, y) in [(0., 0.), (2., 0.), (2., 3.), (0., 3.)] {
            p.add_point(Vector2::new(x, y));
        }
        p.is_closed = true;
        doc.add_entity(EntityType::LwPolyline(p)).unwrap();
    }
    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let result = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
    assert_eq!(result.loops.len(), 1);
    let ring = &result.loops[0];
    assert_eq!(ring.origins.contours, [0]);
    assert_eq!(ring.origins.duplicates, [1]);
    assert!(serde_json::to_value(ring).unwrap().get("origins").is_none());
}

#[test]
fn chord_orientation_survives_an_inverted_arc_correction() {
    let nodes = [[0., 0.], [2., 0.], [1., 0.01]];
    let straight = FaceEdgeStep {
        layer_id: 0, edge_idx: 0, delta_area: 0., exact_len: 0.,
        has_curve: false, is_approx: false, endpoint_moved: false, src_arc: None,
    };
    let curved = FaceEdgeStep {
        delta_area: -0.02, exact_len: 2.01, has_curve: true, ..straight
    };
    let walk = |ids: &[usize], steps: &[FaceEdgeStep]| {
        let mut cycles = Vec::new();
        decompose_face_at_pinch_vertices(ids, steps, &nodes, &["0".into()],
            &FxHashMap::default(), &EdgeOrigins::default(), None, 1e-10, &mut [0; 3], &mut 0, &mut cycles);
        cycles
    };
    let cycles = walk(&[0, 1, 2], &[curved, straight, straight]);
    assert_eq!(cycles.len(), 1);
    assert!(cycles[0].used_approx && cycles[0].exact_area.is_none());
    let reverse = FaceEdgeStep { delta_area: 0.02, ..curved };
    assert!(walk(&[1, 0, 2], &[reverse, straight, straight]).is_empty());
}

#[test]
fn skinny_adjacent_faces_match_overlay_with_and_without_index() {
    let mut ov = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
    for flip in [false, true] {
        for slope in [0., 0.125, -2.] {
            let node = |mut pts: Vec<[f64; 2]>| {
                for p in &mut pts {
                    p[1] += slope * p[0];
                }
                if flip { pts.reverse(); }
                let bounds = bbox_from_points(&pts).unwrap();
                let area = contour_signed_area(&pts).abs();
                ContourNode::new(pts, bounds, area, None, 1e-8)
            };
            let parent = node(vec![
                [0., 0.], [1024., 0.], [1024., 1.], [2., 1.],
                [2., 1.001], [1024., 1.001], [1024., 2.], [0., 2.],
            ]);
            let tree = build_polygon_edge_rtree(&parent.pts);
            for child in [
                node(vec![[2., 1.], [1024., 1.], [1024., 1.001], [2., 1.001]]),
                node(vec![[0., 0.], [1024., 0.], [1024., 1.], [0., 1.]]),
                node(vec![[0., 0.], [1024., 0.], [1024., 1.001], [0., 1.001]]),
            ] {
                let outside = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(
                    &child.pts, &parent.pts
                ).overlay(OverlayRule::Difference, FillRule::EvenOdd);
                let expected = shapes_net_area_local(&outside) <= child.area * 1e-4;
                for edges in [None, Some(&tree)] {
                    assert_eq!(polygon_strictly_contained_in_with_tree(
                        &child, &parent, 1e-8, edges, &mut ov,
                    ), expected, "flip={flip} slope={slope} child={:?}", child.pts);
                }
            }
        }
    }
}

#[test]
fn ring_boundary_preserves_small_offsets_on_long_and_short_edges() {
    let far = 2_f64.powi(40);
    let mut pts = vec![[far, far], [0., 0.], [far, 0.]];
    for _ in 0..2 {
        let node = ContourNode::new(
            pts.clone(), bbox_from_points(&pts).unwrap(), far * far * 0.5, None, 1e-6,
        );
        let tree = build_polygon_edge_rtree(&pts);
        for (y, expected) in [(1.00001, false), (1.000001, true), (1., true), (0.99999, true)] {
            assert_eq!(point_in_polygon(1., y, &pts), expected, "{pts:?}, {y}");
            for index in [None, Some(&tree)] {
                assert_eq!(point_in_or_on_polygon_fast([1., y], &node, 1e-6, index), expected);
            }
        }
        pts.reverse();
    }
    let tiny = [[0., 0.], [5e-13, 0.], [5e-13, 5e-13], [0., 5e-13]];
    assert!(point_in_or_on_polygon([2e-13, 5e-13], &tiny, 1e-16));
    assert!(!point_in_or_on_polygon([2e-13, 5.01e-13], &tiny, 1e-16));
}

#[test]
fn containment_rejects_bay_even_when_all_corners_touch_the_parent() {
    let node = |pts: Vec<[f64; 2]>| {
        let bounds = bbox_from_points(&pts).unwrap();
        let area = contour_signed_area(&pts).abs();
        ContourNode::new(pts, bounds, area, None, 1e-6)
    };
    let parent = node(vec![
        [0., 0.], [10., 0.], [10., 3.], [4., 3.],
        [4., 7.], [10., 7.], [10., 10.], [0., 10.],
    ]);
    let bay = node(vec![[4., 3.], [10., 3.], [10., 7.], [4., 7.]]);
    let bridge = node(vec![[0., 2.], [6., 2.], [6., 8.], [0., 8.]]);
    let inside = node(vec![[0., 3.], [4., 3.], [4., 7.], [0., 7.]]);
    let tree = build_polygon_edge_rtree(&parent.pts);
    let mut ov = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
    for edges in [None, Some(&tree)] {
        for (item, expected) in [(&bay, false), (&bridge, false), (&inside, true)] {
            assert_eq!(polygon_strictly_contained_in_with_tree(
                item, &parent, 1e-6, edges, &mut ov
            ), expected);
        }
    }
}

#[test]
fn straight_overlay_borrows_ccw_and_keeps_the_source_order() {
    let mut pts = vec![[0., 0.], [10., 0.], [10., 2.], [0., 2.]];
    for reverse in [false, true] {
        let node = ContourNode::new(pts.clone(), [0., 0., 10., 2.], 20., None, 1e-6);
        let steps = compute_level_overlay_steps(&[&node]);
        let mut budget = 0;
        let (path, approx) =
            materialize_contour_node_for_overlay(&node, steps, &mut budget).unwrap();
        assert!(!approx);
        assert_eq!(path.as_ptr() == node.pts.as_ptr(), !reverse);
        assert_eq!(contour_signed_area(&path), 20.);
        assert_eq!(node.pts, pts);
        pts.reverse();
    }
}

#[test]
fn local_contours_move_buffers_and_reuse_nesting_for_clips() {
    use acadrust::entities::HatchStyleType;
    let square = |lo: f64, hi: f64| vec![[lo, lo], [hi, lo], [hi, hi], [lo, hi]];
    let points = square(0., 10.);
    let segments: Vec<_> = (0..4)
        .map(|i| PolyCurveSeg::Line(points[i], points[(i + 1) % 4]))
        .collect();
    let point_ptr = points.as_ptr();
    let segment_ptr = segments.as_ptr();
    let input: AreaContour = (points, None, None, Some(segments), false, Default::default());
    let nodes = deduplicate_area_contours_local(std::iter::once(input), 1e-6, 1e-12, |_, _| {}, None);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].pts.as_ptr(), point_ptr);
    assert_eq!(nodes[0].curve_segments.as_ref().unwrap().as_ptr(), segment_ptr);
    assert!(nodes[0].is_curved);

    let rings = vec![square(0., 10.), square(2., 8.), square(4., 6.)];
    for (style, expected) in [
        (HatchStyleType::Normal, 68.),
        (HatchStyleType::Ignore, 100.),
        (HatchStyleType::Outer, 64.),
    ] {
        assert!((compute_hatch_area_by_style(&rings, style) - expected).abs() < 1e-7);
    }
    let prepared = PreparedModelRegionContours {
        bboxes: rings.iter().map(|p| bbox_from_points(p).unwrap()).collect(),
        source_approx: vec![false; rings.len()],
        contours: rings.into_iter().map(|p| (p, None, None, None, false, Default::default())).collect(),
        degraded_reasons: Vec::new(),
        omitted_regions: Vec::new(),
        empty_scene: false,
    };
    for (clip, net, gross) in [
        (square(-1., 11.), 68., 100.),
        (vec![[0., 0.], [5., 0.], [5., 10.], [0., 10.]], 34., 50.),
    ] {
        for need_world in [true, false] {
            let r = evaluate_clipped_model_region(&prepared, std::slice::from_ref(&clip), need_world);
            assert!((r.net_area.unwrap() - net).abs() < 1e-7);
            assert!((r.gross_area.unwrap() - gross).abs() < 1e-7);
            assert_eq!(!r.net_contours_world.is_empty(), need_world);
        }
    }
}

#[test]
fn test_strict_containment_depths_concave_c_shape_and_nested_rects() {
    // Large concave C-shaped polygon with >= 16 vertices (exercises lazy edge R*-Tree + Jordan Curve certificate)
    let mut c_poly: Vec<[f64; 2]> = Vec::new();
    // Bottom edge y=0, x=0..100 (5 subdivisions)
    for k in 0..=4 {
        c_poly.push([k as f64 * 25.0, 0.0]);
    }
    // Right lower stub x=100, y=0..20
    c_poly.push([100.0, 20.0]);
    // Inner bay bottom y=20, x=100..20 (4 subdivisions)
    for k in (1..=3).rev() {
        c_poly.push([k as f64 * 25.0, 20.0]);
    }
    c_poly.push([20.0, 20.0]);
    // Inner bay left x=20, y=20..80 (3 subdivisions)
    c_poly.push([20.0, 40.0]);
    c_poly.push([20.0, 60.0]);
    c_poly.push([20.0, 80.0]);
    // Inner bay top y=80, x=20..100
    for k in 1..=4 {
        c_poly.push([k as f64 * 25.0, 80.0]);
    }
    // Right upper stub x=100, y=80..100
    c_poly.push([100.0, 100.0]);
    // Top edge y=100, x=100..0
    for k in (0..4).rev() {
        c_poly.push([k as f64 * 25.0, 100.0]);
    }
    // Left edge x=0, y=100..0
    c_poly.push([0.0, 50.0]);
    assert!(c_poly.len() >= 16);

    let make = |pts: Vec<[f64; 2]>| {
        let bb = bbox_from_points(&pts).unwrap();
        let a = contour_signed_area(&pts).abs();
        ContourNode::new(pts, bb, a, None, 1e-4)
    };

    let outer_c = make(c_poly);
    // Inside the left vertical arm of the C (x in [4, 16], y in [30, 70]) -> depth 1
    let inside_arm = make(vec![[4.0, 30.0], [16.0, 30.0], [16.0, 70.0], [4.0, 70.0]]);
    // Inside the nested arm box -> depth 2 (exercises O(1) axis-aligned rect certificate!)
    let inside_nested = make(vec![[6.0, 40.0], [14.0, 40.0], [14.0, 60.0], [6.0, 60.0]]);
    // Sitting inside the empty bay of the C (x in [40, 80], y in [30, 70]): inside bbox, OUTSIDE C! -> depth 0
    let in_bay = make(vec![[40.0, 30.0], [80.0, 30.0], [80.0, 70.0], [40.0, 70.0]]);
    // Straddling the inner bay edge (x in [10, 30], y in [40, 60]): overlaps boundary -> depth 0
    let straddling = make(vec![[10.0, 40.0], [30.0, 40.0], [30.0, 60.0], [10.0, 60.0]]);

    let nodes = vec![outer_c, inside_arm, inside_nested, in_bay, straddling];
    let depths = compute_strict_containment_depths(&nodes, 1e-4).unwrap();
    assert_eq!(depths, vec![0, 1, 2, 0, 0]);
}

#[test]
fn canonical_style_and_plot_flags_follow_the_layer_table() {
    let doc = CadDocument::new();
    let mut scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();
    for layer in ["Defpoints", "DEFPOINTS", "0"] {
        scene.entities.push(SceneEntity { layer: layer.into(), ..Default::default() });
    }
    let view = scene.to_canonical_scene();
    assert_eq!(view.visual_styles.len(), 2);
    assert_eq!(view.entities[0].style_id, view.entities[1].style_id);
    assert!(view.entities[0].is_nonplot() && view.entities[1].is_nonplot());
    assert!(!view.entities[2].is_nonplot());
    assert_eq!(view.query_bbox([-1.; 4]), Vec::<usize>::new());
    assert_eq!(view.query_bbox([0.; 4]), [0, 1, 2]);
}

#[test]
fn test_canonical_scene_budget_failure_does_not_build_unbudgeted_scene() {
    let mut doc = CadDocument::new();
    let mut poly = acadrust::entities::LwPolyline::new();
    for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
        poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
    }
    poly.is_closed = true;
    doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    let scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();

    let degraded_cs = crate::memory_budget::with_test_limit(1, || scene.canonical_scene());
    assert!(
        degraded_cs.entities.is_empty(),
        "budget-rejected canonical_scene must NOT fall back to full unbudgeted scene build"
    );
    assert!(
        degraded_cs
            .diagnostics
            .degraded_reasons
            .iter()
            .any(|r| r.contains("ResourceLimitExceeded")),
        "expected ResourceLimitExceeded degraded reason, got {:?}",
        degraded_cs.diagnostics.degraded_reasons
    );
    assert!(crate::memory_budget::with_test_limit(1, || scene.try_canonical_scene()).is_err());
    let recovered = scene.try_canonical_scene().unwrap();
    assert_eq!(recovered.entities.len(), 1);
    assert_eq!(recovered.query_bbox([9., 9., 11., 11.]), [0]);
    assert!(std::ptr::eq(recovered, scene.canonical_scene()));
    assert!(degraded_cs.entities.is_empty());
}

#[test]
fn test_concurrent_try_closed_loops_all_coalesces_single_flight() {
    let mut doc = CadDocument::new();
    for i in 0..8 {
        let x0 = i as f64 * 20.0;
        let mut poly = acadrust::entities::LwPolyline::new();
        for (x, y) in [(x0, 0.0), (x0 + 10.0, 0.0), (x0 + 10.0, 10.0), (x0, 10.0)] {
            poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
        }
        poly.is_closed = true;
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    }
    let scene = std::sync::Arc::new(
        build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap(),
    );
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
    let handles: Vec<_> = (0..6)
        .map(|_| {
            let s = std::sync::Arc::clone(&scene);
            let b = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                b.wait();
                let loops = s.try_closed_loops_all().unwrap();
                (
                    std::ptr::from_ref(loops) as usize,
                    loops.total_net_area,
                    loops.area_certainty,
                )
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let first_ptr = results[0].0;
    for (ptr, net_area, certainty) in results {
        assert_eq!(
            ptr, first_ptr,
            "all concurrent callers must share single-flight cached loops"
        );
        assert!((net_area.unwrap() - 800.0).abs() < 1e-3);
        assert_eq!(certainty, AreaCertainty::Exact);
    }
}

#[test]
fn layer_pass_coalesces_and_supplies_whole_without_leaking_filters() {
    let mut doc = CadDocument::new();
    for (layer, x) in [("A", 0.), ("B", 20.)] {
        let mut p = LwPolyline::new();
        p.common.layer = layer.into();
        p.is_closed = true;
        for [u, v] in [[x, 0.], [x+10., 0.], [x+10., 10.], [x, 10.]] {
            p.add_point(Vector2::new(u, v));
        }
        doc.add_entity(EntityType::LwPolyline(p)).unwrap();
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    crate::memory_budget::with_test_limit(1, || {
        assert!(scene.layer_loops().is_err());
    });
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let workers = (0..4).map(|_| scope.spawn(|| {
            barrier.wait();
            let view = scene.layer_loops().unwrap();
            assert_eq!(view.total_net_area, Some(200.));
            assert_eq!(view.by_layer_net_area["a"], 100.);
            view.rows.as_ptr() as usize
        })).collect::<Vec<_>>();
        for worker in workers {
            let addr = worker.join().unwrap();
            assert_eq!(addr, scene.try_closed_loops_all().unwrap().rows.as_ptr() as usize);
        }
    });
    let local = compute_closed_loops_with_all_opts(&scene, &["A".into()], None, None, false, false);
    assert_eq!(local.total_net_area, Some(100.));
    assert!(!local.by_layer_net_area.contains_key("b"));
    let audit = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
    assert_eq!(audit.total_net_area, Some(200.));
    assert_eq!(audit.rows.len(), 2);
}

#[test]
fn measure_snapshot_restores_parent_and_rejects_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("host.dxf");
    DxfWriter::new(&CadDocument::new()).write_to_file(&path).unwrap();
    let file = path.to_str().unwrap();
    let result = crate::with_measure_snapshot(file, || {
        let first = crate::load_cad_doc_cached(file).unwrap();
        let nested = crate::with_measure_snapshot(file, || Err::<(), _>("nested failure"));
        assert!(nested.is_err());
        assert!(std::sync::Arc::ptr_eq(&first, &crate::load_cad_doc_cached(file).unwrap()));
        fs::write(&path, b"").unwrap();
        crate::load_cad_doc_cached(file).err()
    });
    assert!(result.unwrap().starts_with("InputChanged:"));
    assert!(!crate::load_cad_doc_cached(file).err().unwrap().starts_with("InputChanged:"));
}

#[test]
fn curve_partition_keeps_chord_incidence_and_integrates_each_side() {
    // Unit circle from -60 to +60 degrees. The cut at y=-1/2
    // leaves a 30-degree subarc, not 21.13% of the source arc.
    let h = PI / 3.0;
    let arc = crate::transform::ProjectedArc {
        center: (0., 0.), u: (1., 0.), v: (0., 1.), start: -h, sweep: 2. * h,
    };
    let len = 2. * h;
    let area = 0.5 * (len - len.sin());
    for sign in [1., -1.] {
        let a = if sign > 0. { arc } else { reverse_projected_arc(arc) };
        let input = [
            OpenSeg {
                src_arc: Some(a), delta_area: sign * area, exact_len: len,
                origin: Some(EdgeSource::whole(0, 0)),
                ..OpenSeg::straight((0.5, -sign * h.sin()), (0.5, sign * h.sin()), "arc")
            },
            OpenSeg::straight((0., -0.5), (1., -0.5), "line"),
        ];
        let (pieces, reason) = node_open_segments_local_with_limits(
            &input, 1e-8, 1e-9, None, 8, None, None, false,
        );
        assert_eq!(reason, None);
        assert_eq!(pieces.len(), 4);
        assert_eq!(pieces[0].b, pieces[1].a);
        for piece in &pieces[..2] {
            let source = piece.origin.unwrap();
            let projected = piece.src_arc.unwrap();
            let [p, q] = source.arc_parameters(&a).unwrap();
            assert!((p - projected.start).abs() < 1e-14);
            assert!((q - p - projected.sweep).abs() < 1e-14);
            assert_eq!(source.oriented(true).arc_parameters(&a), Some([q, p]));
        }
        assert!((pieces[0].b.0 - pieces[2].b.0).abs() < 1e-14);
        assert!((pieces[0].b.1 - pieces[2].b.1).abs() < 1e-14);
        let cut = &pieces[usize::from(sign < 0.)];
        assert!(cut.is_approx && pieces[0].src_arc.is_some() && pieces[1].src_arc.is_some());
        assert!((cut.exact_len - PI / 6.).abs() < 1e-14);
        // Integral of sqrt(1-y^2) - 1/2 from -sqrt(3)/2 to -1/2.
        let expected = PI / 12. - 0.5 * (h.sin() - 0.5);
        assert!((cut.delta_area - sign * expected).abs() < 1e-14);
        assert!((pieces[0].delta_area + pieces[1].delta_area - sign * area).abs() < 1e-14);
        assert!((pieces[0].exact_len + pieces[1].exact_len - len).abs() < 1e-14);
    }
}

#[test]
fn conic_lengths_survive_projection_clipping_and_tiny_mirrors() {
    for phase in [0.0_f64, 0.53, -1.12] {
        let (s, c) = phase.sin_cos();
        let arc = crate::transform::ProjectedArc {
            center: (0., 0.), u: (3. * c, 4. * c), v: (3. * s, 4. * s),
            start: phase + 0.3, sweep: TAU,
        };
        let e = conic_geometry(arc, &mut Default::default()).unwrap();
        assert!((e.length - 20.).abs() < 1e-12);
        assert!((length_in_rect(&e, [-3.1, -5., 0., 5.]) - 10.).abs() < 1e-12);
    }
    for sign in [-1., 1.] {
        let mat = SceneMat2D { a: -1e-5, d: 2e-7, ..SceneMat2D::identity() };
        assert!(!mat.is_conformal());
        let raw = [((-1., 0.), sign), ((1., 0.), 0.)];
        let (_, open, _, pieces) =
            tessellate_poly_world_with_curvatures(&raw, false, Vector3::UNIT_Z, &mat);
        assert!((open - pieces.iter().map(|p| p.1).sum::<f64>()).abs() < 1e-18);
        assert!(pieces[pieces.len()/2].1 > 10. * pieces[0].1);
        let (_, closed, area) = tessellate_poly_world(&raw, true, Vector3::UNIT_Z, &mat);
        assert!((closed - open - 2e-5).abs() < 1e-18);
        assert!((area - PI * 1e-12).abs() < 1e-25);
    }
}

#[test]
fn curve_partition_open_bulge_keeps_slots_and_mirrored_affine_intervals() {
    let raw = [((0., 0.), 0.), ((0., 0.), -1.), ((4., 0.), 0.), ((4., 1.), 0.)];
    let mat = SceneMat2D { a: -2., d: 3., ..SceneMat2D::identity() };
    let (pts, _, _, curvs) =
        tessellate_poly_world_with_curvatures(&raw, false, Vector3::UNIT_Z, &mat);
    let segs = build_poly_curve_segments(&raw, false, &mat).unwrap();
    let intervals: Vec<_> = open_poly_intervals(&segs).map(|(_, arc)| arc).collect();
    assert_eq!(intervals.len(), pts.len()-1);
    assert_eq!(intervals.len(), curvs.len());
    assert!(intervals[0].is_none() && intervals.last().unwrap().is_none());
    let mut sum = 0.;
    for (i, piece) in intervals.iter().enumerate() {
        if let Some(a) = piece {
            let p = a.point(a.start);
            let q = a.point(a.start + a.sweep);
            assert!((p.0 - pts[i][0]).hypot(p.1 - pts[i][1]) < 1e-12);
            assert!((q.0 - pts[i+1][0]).hypot(q.1 - pts[i+1][1]) < 1e-12);
            sum += curvs[i].0 + (p.0*q.1 - p.1*q.0) * 0.5;
        }
    }
    assert!((sum - PI * 12.).abs() < 1e-11);
}

#[test]
fn outgoing_order_preserves_near_collinear_directions_and_branch_cut() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let o = [4., 4.];
    let a = [0., 0.];
    let b = [1., 1. + f64::EPSILON];
    assert_eq!(b[1] - o[1], b[0] - o[0]);
    assert_eq!(cmp_polar_dir(o, a, b), Greater);
    assert_eq!(cmp_polar_dir(o, b, a), Less);
    assert_eq!(cmp_polar_dir(o, a, [1., 1.]), Equal);
    let rays = [[-1., -1.], [0., -1.], [1., 0.], [0., 1.], [-1., 0.]];
    for (i, &u) in rays.iter().enumerate() {
        for (j, &v) in rays.iter().enumerate() {
            assert_eq!(cmp_polar_dir([0., 0.], u, v), i.cmp(&j));
        }
    }
}

#[test]
fn orientation_preserves_offset_lost_in_coordinate_subtraction() {
    // (1 + EPSILON) - 4 rounds to -3. The represented point is still above y=x.
    let a = (0., 0.);
    let b = (1., 1. + f64::EPSILON);
    let c = (4., 4.);
    assert!(orient2d_pt(a, b, c) < 0.);
    assert!(orient2d_pt(a, c, b) > 0.);
    assert_eq!(orient2d_pt(a, (1., 1.), c), 0.);
    assert_eq!(orient2d_pt(a, c, (1., 2.)), 4.);
}

#[test]
fn proper_crossing_preserves_directed_source_intervals() {
    let mut a = OpenSeg::straight((0., 0.), (8., 0.), "A");
    let mut b = OpenSeg::straight((2., -1.), (2., 1.), "B");
    a.origin = Some(EdgeSource { chord: [7, 4], interval: [0.75, 0.25] });
    b.origin = Some(EdgeSource::whole(9, 0));
    assert!(proper_line_crossing(a.a, a.b, b.a, b.b));
    assert!(proper_line_crossing(b.b, b.a, a.a, a.b));
    assert!(!proper_line_crossing(a.a, a.b, a.a, b.b));
    assert!(!proper_line_crossing(a.a, a.b, a.b, a.a));
    let (parts, reason) = node_open_segments_local_with_limits(
        &[a, b], 1e-7, 1e-8, None, 2, None, None, false,
    );
    assert_eq!(reason, None);
    let sources: Vec<_> = parts.iter().map(|s| {
        let src = s.origin.unwrap();
        (src.chord, src.interval)
    }).collect();
    assert_eq!(sources, [
        ([7, 4], [0.75, 0.625]), ([7, 4], [0.625, 0.25]),
        ([9, 0], [0., 0.5]), ([9, 0], [0.5, 1.]),
    ]);
}

#[test]
fn shared_vertex_stays_exact_after_clustering() {
    let p = (0.7_f64, 0.7_f64);
    assert_ne!((p.0 + p.0 + p.0) * (1. / 3.), p.0);
    let a = (3., 0.);
    let b = (3., 3.);
    let c = (0., 3.);
    let graph = [(a,b), (c,p), (b,c), (p,a), (b,p)]
        .map(|(u,v)| OpenSeg::straight(u,v,"A"));
    let (faces, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
        &graph, 1e-6, 1e-7, 1e-12, None, 1000, None, FacePolicy::LINE, None);
    assert!(!truncated && reason.is_none());
    assert_eq!(faces.len(), 2);
    assert!(faces.iter().all(|f| f.pts.contains(&[p.0, p.1])));
}

#[test]
fn noding_keeps_endpoints_and_distinguishes_contact_types() {
    let start = (2_f64.powi(40), 0.);
    let end = (0.00001, 0.);
    assert_ne!(start.0 + (end.0 - start.0), end.0);
    let cut = OpenSeg::straight((10_000_000., -1.), (10_000_000., 1.), "B");
    for (a, b) in [(start, end), (end, start)] {
        let line = OpenSeg::straight(a, b, "A");
        let (parts, reason) = node_open_segments_local_with_limits(
            &[line, cut.clone()], 1e-7, 1e-8, None, 2, None, None, false,
        );
        assert_eq!(reason, None);
        assert_eq!(parts.len(), 4);
        assert_eq!((parts[0].a, parts[1].b), (a, b));
        assert_eq!(parts[0].b, parts[1].a);
    }
    for (a, b, expected) in [
        ((2., -1.), (2., 1.), 4),   // proper crossing
        ((2., 0.), (2., 1.), 3),    // T
        ((4., 0.), (6., 1.), 2),    // shared end
        ((4., 0.), (0., 0.), 2),    // reverse duplicate
        ((6., 0.), (2., 0.), 4),    // partial overlap
        ((2., 1e-8), (2., 1.), 2),  // gap in strict mode
        ((1., 0.01), (2., 1.), 2),
    ] {
        let mut lines = [
            OpenSeg::straight((0., 0.), (4., 0.), "A"),
            OpenSeg::straight(a, b, "B"),
        ];
        for (row, line) in lines.iter_mut().enumerate() {
            line.origin = Some(EdgeSource::whole(row, 0));
        }
        let (parts, reason) = node_open_segments_local_with_limits(
            &lines, 1e-7, 1e-8, None, 2, None, None, true,
        );
        assert_eq!(reason, None);
        assert_eq!(parts.len(), expected, "{a:?} {b:?}");
        for (row, line) in lines.iter().enumerate() {
            let mut pos = (line.a, 0.);
            for piece in parts.iter().filter(|s| s.origin.unwrap().chord[0] == row) {
                let [lo, hi] = piece.origin.unwrap().interval;
                assert_eq!((piece.a, lo), pos);
                assert!(hi > lo);
                pos = (piece.b, hi);
            }
            assert_eq!(pos, (line.b, 1.));
        }
    }
}

#[test]
fn repeated_contacts_charge_only_distinct_splits() {
    let edges = [
        OpenSeg::straight((0., 0.), (10., 0.), "A"),
        OpenSeg::straight((5., 0.), (5., 3.), "A"),
        OpenSeg::straight((5., 0.), (5., -3.), "A"),
    ];
    let (pieces, reason) = node_open_segments_local_with_limits(
        &edges, 1e-7, 1e-8, None, 1, None, None, false,
    );
    assert_eq!(reason, None);
    assert_eq!(pieces.len(), 4);
    let mut distinct = edges;
    distinct[2].a.0 = 7.;
    let (_, reason) = node_open_segments_local_with_limits(
        &distinct, 1e-7, 1e-8, None, 1, None, None, false,
    );
    assert!(reason.unwrap().contains("split_limit=1"));
}

/// k horizontal lines crossing k vertical lines: every horizontal edge has k
/// higher-index candidates, so the pair total is k * k.
fn straight_noding_grid(k: usize) -> Vec<OpenSeg> {
    let end = k as f64;
    (0..k)
        .map(|y| OpenSeg::straight((-1.0, y as f64), (end, y as f64), "A"))
        .chain((0..k).map(|x| OpenSeg::straight((x as f64, -1.0), (x as f64, end), "A")))
        .collect()
}

fn noding_reason_with_threads(
    threads: usize, segs: &[OpenSeg], budget_ms: Option<u64>,
) -> Option<String> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap()
        .install(|| {
            node_open_segments_local_with_limits(segs, 1e-7, 1e-8, budget_ms, 1, None, None, false).1
        })
}

#[test]
fn noding_budget_reason_is_thread_count_independent() {
    // Both budgets overflow (1100 * 1100 pairs > 50 ms * 200 checks, and the
    // first edge alone has 1100 cuts > 1), so the pair budget must win no matter
    // which worker fails first.
    let segs = straight_noding_grid(1100);
    for threads in [1, 2, 8] {
        assert_eq!(
            noding_reason_with_threads(threads, &segs, Some(50)).as_deref(),
            Some("loop_noding_budget_exceeded(n_segments=2200, pair_limit=10000)"),
            "threads={threads}",
        );
    }
}

#[test]
fn noding_split_only_overflow_is_thread_count_independent() {
    // 1100 * 1100 pairs stay under the 6_000_000 check cap, so only the split
    // budget overflows.
    let segs = straight_noding_grid(1100);
    for threads in [1, 2, 8] {
        assert_eq!(
            noding_reason_with_threads(threads, &segs, Some(30_000)).as_deref(),
            Some("loop_noding_budget_exceeded(n_segments=2200, split_limit=1)"),
            "threads={threads}",
        );
    }
}

#[test]
fn serial_noding_reports_pair_limit_when_both_budgets_overflow() {
    let segs = straight_noding_grid(30);
    let (_, reason) = node_open_segments_local_with_limits(
        &segs, 1e-7, 1e-8, None, 1, Some(50), None, false,
    );
    assert_eq!(reason, Some("loop_noding_budget_exceeded(n_segments=60, pair_limit=50)".to_string()));
}

#[test]
fn batched_union_keeps_holes_and_overlaps() {
    let rect = |x: f64, y: f64, w: f64, h: f64| {
        ContourNode::new(
            vec![[x,y], [x+w,y], [x+w,y+h], [x,y+h]],
            [x,y,x+w,y+h], w*h, None, 1e-9,
        )
    };
    let nodes = [
        rect(0.,0.,10.,2.), rect(0.,8.,10.,2.), rect(0.,2.,2.,6.), rect(8.,2.,2.,6.),
        rect(1.,1.,2.,2.), rect(1.,1.,2.,2.),
    ];
    let refs: Vec<_> = nodes.iter().collect();
    let plan = compute_level_overlay_steps(&refs);
    let mut stats = OverlayError::default();
    let (area, count) = batched_curve_union(&refs, plan, 16, &mut stats).unwrap();
    assert!(stats.union_calls > 1);
    assert!((area - 65.).abs() < 1e-6);
    assert_eq!(count, 1);
    assert!(batched_curve_union(&refs, plan, 3, &mut stats).is_none());
}

/// `batched_curve_union` before the early refusal, kept as the reference for its results.
fn batched_curve_union_reference(
    nodes: &[&ContourNode],
    plan: OverlaySampling,
    limit: usize,
    stats: &mut OverlayError,
) -> Option<(f64, usize)> {
    let mut ordered = nodes.to_vec();
    ordered.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));
    let mut pending = Vec::new();
    let mut remaining = limit;
    let mut area = 0.0;
    let mut count = 0;
    let mut batches = 0;
    for node in ordered {
        let mut budget = limit;
        let (pts, _) = materialize_contour_node_for_overlay(node, plan, &mut budget)?;
        if pts.len() > limit { return None; }
        if pts.len() > remaining {
            batches += 1;
            if batches >= 16 { return None; }
            let shapes = overlay_error::batch_union(&pending, stats);
            pending.clear();
            remaining = limit;
            for shape in shapes {
                let bb = bbox_from_points(shape.first()?)?;
                let one = std::slice::from_ref(&shape);
                if bb[2] < node.bbox[0] {
                    area += shapes_net_area_local(one);
                    count += 1;
                } else {
                    for ring in shapes_to_oriented_contours(one, 0.0, 0.0) {
                        remaining = remaining.checked_sub(ring.len())?;
                        pending.push(ring);
                    }
                }
            }
        }
        remaining = remaining.checked_sub(pts.len())?;
        pending.push(pts.into_owned());
    }
    let shapes = overlay_error::batch_union(&pending, stats);
    Some((area + shapes_net_area_local(&shapes), count + shapes.len()))
}

const PLAIN_RINGS: OverlaySampling = OverlaySampling { uniform: 8, weighted: None, estimated: 0 };

fn regular_node(x: f64, y: f64, r: f64, sides: usize) -> ContourNode {
    let pts: Vec<_> = (0..sides).map(|i| {
        let (sin, cos) = (TAU * i as f64 / sides as f64).sin_cos();
        [x + r * cos, y + r * sin]
    }).collect();
    let bb = bbox_from_points(&pts).unwrap();
    let area = contour_signed_area(&pts).abs();
    ContourNode::new(pts, bb, area, None, 1e-9)
}

fn circle_node(x: f64, y: f64, r: f64) -> ContourNode {
    let arc = crate::transform::ProjectedArc {
        center: (x, y), u: (r, 0.), v: (0., r), start: 0., sweep: TAU,
    };
    ContourNode::new(overlay_conic(&arc, 32), [x-r, y-r, x+r, y+r], PI * r * r, Some(arc), 1e-9)
}

#[test]
fn sixteen_overlay_intervals_fit_and_one_more_point_does_not() {
    // In x order each 4-point ring shares an interval of 9 points with a 5-point ring.
    let run = |last: usize| {
        let nodes: Vec<_> = (0..16).map(|i| regular_node(20. * i as f64, 0., 1., 4))
            .chain((0..16).map(|i| {
                regular_node(20. * i as f64 + 10., 0., 1., if i == 15 { last } else { 5 })
            }))
            .collect();
        let refs: Vec<_> = nodes.iter().collect();
        let mut stats = OverlayError::default();
        let result = batched_curve_union(&refs, PLAIN_RINGS, 9, &mut stats);
        (result.map(|r| r.1), stats.union_calls)
    };
    assert_eq!(run(5), (Some(32), 16));
    assert_eq!(run(6), (None, 0));
}

#[test]
fn retained_rings_refuse_the_sweep_after_a_flush() {
    // The bar stays pending to the end, so only half of each interval is free.
    let run = |small: usize| {
        let bar = ContourNode::new(
            vec![[0., 0.], [1000., 0.], [1000., 1.], [0., 1.]],
            [0., 0., 1000., 1.], 1000., None, 1e-9,
        );
        let nodes: Vec<_> = std::iter::once(bar)
            .chain((0..small).map(|i| regular_node(20. * i as f64 + 10., 10., 1., 4)))
            .collect();
        let refs: Vec<_> = nodes.iter().collect();
        let mut stats = OverlayError::default();
        let result = batched_curve_union(&refs, PLAIN_RINGS, 8, &mut stats);
        (result.map(|r| r.1), stats.union_calls)
    };
    assert_eq!(run(16), (Some(17), 16));
    assert_eq!(run(24), (None, 8));
}

#[test]
fn refusing_early_never_changes_a_finished_union() {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut pick = |n: u64| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) % n
    };
    let (mut flushed, mut refused_early) = (0, 0);
    for case in 0..80 {
        let nodes: Vec<_> = (0..5 + pick(80)).map(|_| {
            let (x, y) = (pick(9000) as f64 * 0.1, pick(600) as f64 * 0.1);
            let r = 2. + pick(150) as f64 * 0.1;
            match pick(3) {
                0 => regular_node(x, y, r, 4),
                1 => regular_node(x, y, r, 3 + pick(20) as usize),
                _ => circle_node(x, y, r),
            }
        }).collect();
        let refs: Vec<_> = nodes.iter().collect();
        let plan = OverlaySampling {
            uniform: 8 + pick(24) as usize,
            weighted: (case % 2 == 1).then_some(0.8),
            estimated: 0,
        };
        let limit = 40 + pick(61) as usize;
        let (mut stats, mut full_stats) = (OverlayError::default(), OverlayError::default());
        let result = batched_curve_union(&refs, plan, limit, &mut stats);
        let full = batched_curve_union_reference(&refs, plan, limit, &mut full_stats);
        assert_eq!(result.map(|r| (r.0.to_bits(), r.1)), full.map(|r| (r.0.to_bits(), r.1)), "case {case}");
        if full.is_some() {
            assert_eq!(serde_json::to_string(&stats).unwrap(), serde_json::to_string(&full_stats).unwrap());
            flushed += usize::from(stats.union_calls > 1);
        } else {
            assert!(stats.union_calls <= full_stats.union_calls, "case {case}");
            refused_early += usize::from(stats.union_calls < full_stats.union_calls);
        }
    }
    assert!(flushed >= 10 && refused_early >= 10, "{flushed} {refused_early}");
}

#[test]
fn sample_count_matches_the_materialized_ring() {
    let arc = |sweep| crate::transform::ProjectedArc {
        center: (0., 0.), u: (1., 0.), v: (0., 1.), start: 0., sweep,
    };
    let ring = || regular_node(0., 0., 1., 5);
    let half = PolyCurveSeg::Line([-1., 0.], [1., 0.]);
    let nodes = [
        circle_node(0., 0., 1.),
        ring(),
        ring().with_curve_segments(Some(vec![half.clone(), PolyCurveSeg::Arc(arc(PI))])),
        ring().with_curve_segments(Some(vec![
            half, PolyCurveSeg::Shallow(arc(PI), [[1., 0.], [-1., 0.]]),
        ])),
    ];
    // The sparse plan reaches the minimum counts, which differ for a full circle and an arc.
    for (uniform, weighted) in [(37, None), (37, Some(9.3)), (37, Some(0.5))] {
        let plan = OverlaySampling { uniform, weighted, estimated: 0 };
        for (i, node) in nodes.iter().enumerate() {
            let (pts, _) = materialize_contour_node_for_overlay(node, plan, &mut 1000).unwrap();
            assert_eq!(plan.sample_count(node), pts.len(), "{weighted:?} {i}");
        }
    }
}

#[test]
fn level_plans_estimate_the_points_they_materialize() {
    let half_disk = |x: f64, shallow: bool| {
        let arc = crate::transform::ProjectedArc {
            center: (x, 0.), u: (1., 0.), v: (0., 1.), start: 0., sweep: PI,
        };
        let (right, left) = ([x + 1., 0.], [x - 1., 0.]);
        let curve = if shallow {
            PolyCurveSeg::Shallow(arc, [right, left])
        } else {
            PolyCurveSeg::Arc(arc)
        };
        regular_node(x, 0., 1., 5)
            .with_curve_segments(Some(vec![PolyCurveSeg::Line(left, right), curve]))
    };
    let materialized = |nodes: &[&ContourNode], plan| nodes.iter().map(|node| {
        let mut budget = usize::MAX;
        materialize_contour_node_for_overlay(node, plan, &mut budget).unwrap().0.len()
    }).sum::<usize>();
    let empty = compute_level_overlay_steps(&[]);
    assert_eq!((empty.estimated, empty.weighted), (0, None));
    let polygon = regular_node(0., 0., 1., 5);
    assert_eq!(compute_level_overlay_steps(&[&polygon]).estimated, 5);
    // A few rings keep the uniform plan; sixty overlapping disks exceed its
    // budget and switch to the weighted one. Both must count what they emit.
    for (disks, weighted) in [(3, false), (60, true)] {
        let nodes: Vec<_> = (0..disks).map(|i| circle_node(0.5 * f64::from(i), 0., 1.))
            .chain([half_disk(-5., false), half_disk(-8., true), regular_node(-11., 0., 1., 7)])
            .collect();
        let refs: Vec<_> = nodes.iter().collect();
        let plan = compute_level_overlay_steps(&refs);
        assert_eq!(plan.weighted.is_some(), weighted, "{disks}");
        assert_eq!(plan.estimated, materialized(&refs, plan), "{disks}");
        assert!(plan.estimated <= MAX_OVERLAY_CONIC_POINTS, "{disks}");
    }
}

#[test]
fn a_dense_circle_grid_keeps_its_budget_reason() {
    let mut doc = CadDocument::new();
    for i in 0..58 * 53 {
        let (x, y) = (17. * f64::from(i % 58), 17. * f64::from(i / 58));
        doc.add_entity(EntityType::Circle(Circle::from_coords(x, y, 0., 10.))).unwrap();
    }
    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let sum = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
    assert_eq!(sum.degraded_reasons, ["conic_overlay_point_budget"]);
    assert_eq!(sum.total_net_area, None);
    assert_eq!(sum.rows.len(), 3074);
}

#[test]
fn preserved_auxiliary_records_are_scoped_to_model_measurements() {
    let mut probe = crate::ProbeInfo {
        recovered_errors: 2,
        preserved_auxiliary_records: Some(2),
        ..Default::default()
    };
    let check = |p: &crate::ProbeInfo, model| {
        let mut reasons = Vec::new();
        crate::append_scene_doc_degraded_reasons(&mut reasons, p, 0, model);
        crate::has_doc_completeness_degradation(&reasons)
    };
    assert!(!check(&probe, true));
    assert!(check(&probe, false));
    probe.skipped_records = 1;
    assert!(check(&probe, true));
    probe.skipped_records = 0;
    probe.recovered_errors = 3;
    assert!(check(&probe, true));
}

#[test]
fn invalid_coordinate_probe_degrades_scene_measurements_as_doc_completeness() {
    use crate::{DegradedReasonKind, DegradedScope};
    let reasons_of = |p: &crate::ProbeInfo, model| {
        let mut reasons = Vec::new();
        crate::append_scene_doc_degraded_reasons(&mut reasons, p, 0, model);
        reasons
    };
    let mut probe = crate::ProbeInfo::default();
    assert!(reasons_of(&probe, true).is_empty());
    for (count, model) in [(1, true), (1, false), (7, true), (usize::MAX, false)] {
        probe.invalid_entities = count;
        let reasons = reasons_of(&probe, model);
        let tag = format!("invalid_coordinates({count})");
        assert_eq!(reasons, [tag.clone()]);
        assert_eq!(DegradedReasonKind::InvalidCoordinates.format_with_count(count), tag);
        assert_eq!(DegradedReasonKind::classify(&tag), DegradedReasonKind::InvalidCoordinates);
        assert_eq!(DegradedReasonKind::InvalidCoordinates.scope(), DegradedScope::Document);
        assert!(crate::has_doc_completeness_degradation(&reasons));
        assert_eq!(crate::derive_area_m2_unavailable_reason(&reasons, None), "invalid_coordinates");
        assert_eq!(loop_area_unavailable_reason(&reasons, None), "invalid_coordinates");
    }
    // Render and the scene may share one list: a second pass adds no duplicate.
    let mut reasons = reasons_of(&probe, true);
    crate::append_scene_doc_degraded_reasons(&mut reasons, &probe, 0, true);
    assert_eq!(reasons.len(), 1);
    // A missing XREF still names the m2 reason first.
    reasons.push(DegradedReasonKind::MissingXrefs.format_with_count(1));
    assert_eq!(crate::derive_area_m2_unavailable_reason(&reasons, None), "missing_xrefs");
    // Look-alike scene tags are not this document defect.
    for other in ["invalid_coordinates", "skipped_scene_inputs", "invalid_geometry_or_metric(2)"] {
        assert_ne!(DegradedReasonKind::classify(other), DegradedReasonKind::InvalidCoordinates);
    }
}

#[test]
fn invalid_coordinate_leaves_are_skipped_and_counted_like_the_loader_probe() {
    let poly = |pts: &[(f64, f64, f64)], closed: bool| {
        let mut lp = LwPolyline::new();
        lp.vertices = pts
            .iter()
            .map(|&(x, y, b)| acadrust::entities::LwVertex::with_bulge(Vector2::new(x, y), b))
            .collect();
        lp.is_closed = closed;
        lp
    };
    let tri = [(0., 0., f64::NAN), (10., 0., 0.), (10., 10., 0.)];
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 100., 0., 0.))).unwrap();
    // Each must be skipped and counted once: NaN bulge on a drawn segment, ±Inf bulge on the
    // trailing vertex, a NaN radius and a coordinate past the safe ceiling.
    doc.add_entity(EntityType::LwPolyline(poly(&tri, true))).unwrap();
    let open = [(0., 0., 0.), (5., 0., 0.), (5., 5., f64::INFINITY)];
    doc.add_entity(EntityType::LwPolyline(poly(&open, false))).unwrap();
    let neg = [(0., 0., f64::NEG_INFINITY), (5., 5., 0.)];
    doc.add_entity(EntityType::LwPolyline(poly(&neg, false))).unwrap();
    doc.add_entity(EntityType::Circle(Circle::from_coords(10., 10., 0., f64::NAN))).unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1e300, 0., 0.))).unwrap();
    // Extreme but defined geometry stays: a near-chord bulge far from the origin and a
    // semicircle bulge on a unit chord.
    let far = [(1e14, 1e14, 1e-12), (1e14 + 3., 1e14 + 4., 0.)];
    doc.add_entity(EntityType::LwPolyline(poly(&far, false))).unwrap();
    let full = [(0., 0., 1.), (1., 0., 0.)];
    doc.add_entity(EntityType::LwPolyline(poly(&full, false))).unwrap();
    // Nested in a block, the corrupt polyline is skipped per placement while its valid
    // sibling is kept per placement.
    let mut br = BlockRecord::new("BAD_BULGE");
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();
    let mut nested = poly(&tri, true);
    nested.common.owner_handle = br_h;
    doc.add_entity(EntityType::LwPolyline(nested)).unwrap();
    let mut sibling = Line::from_coords(0., 0., 0., 2., 0., 0.);
    sibling.common.owner_handle = br_h;
    doc.add_entity(EntityType::Line(sibling)).unwrap();
    for x in [300., 600.] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("BAD_BULGE", Vector3::new(x, 0., 0.)))))
            .unwrap();
    }

    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.invalid_entities_skipped, 5 + 2, "{:?}", scene.entities);
    assert!(scene.entities.iter().all(|e| e.etype != "CIRCLE"));
    assert!(scene.entities.iter().all(|e| e.length.is_finite() && e.area.is_finite()));
    let mut lines: Vec<f64> =
        scene.entities.iter().filter(|e| e.etype == "LINE").map(|e| e.length).collect();
    lines.sort_by(f64::total_cmp);
    assert_eq!(lines, [2., 2., 100.]);
    let polys: Vec<_> = scene.entities.iter().filter(|e| e.etype == "LWPOLYLINE").collect();
    assert_eq!(polys.len(), 2, "only the defined polylines survive: {polys:?}");
    // Coordinates near 1e14 carry ~0.016 ulp, so the far chord is checked at that scale.
    assert!(polys.iter().any(|e| (e.length - 5.).abs() < 0.1 && e.bbox[0] >= 1e14 - 1.));
    let half = std::f64::consts::FRAC_PI_2;
    assert!(polys.iter().any(|e| (e.length - half).abs() < 1e-3 && e.bbox[3] - e.bbox[1] > 0.49));
    // The only closed inputs were the corrupt triangles: none of their chords (34.14) or
    // area (50) may reach the scene as a straightened closed ring.
    assert!(polys.iter().all(|e| !e.closed));
}

#[test]
fn stored_z_follows_one_rule_in_probe_and_scene() {
    use acadrust::entities::{Leader, Polyline2D, Polyline3D, Vertex2D, Vertex3DPolyline};
    let p2 = |z: f64| {
        let mut p = Polyline2D::new();
        p.flags.set_closed(true);
        for [x, y] in [[0., 0.], [10., 0.], [10., 10.]] {
            p.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.)));
        }
        p.vertices[0].location.z = z;
        EntityType::Polyline2D(Box::new(p))
    };
    let p3 = |z: f64| {
        let mut p = Polyline3D::new();
        p.vertices = vec![
            Vertex3DPolyline::new(Vector3::new(0., 0., z)),
            Vertex3DPolyline::new(Vector3::new(30., 40., 0.)),
        ];
        EntityType::Polyline3D(Box::new(p))
    };
    let leader = |z: f64| {
        let mut ld = Leader::new();
        ld.vertices = vec![Vector3::new(0., 0., z), Vector3::new(30., 40., 0.)];
        EntityType::Leader(Box::new(ld))
    };
    let line = |z: f64| EntityType::Line(Line::from_coords(0., 0., z, 30., 40., 0.));
    let max = crate::MAX_SAFE_COORD;
    let undefined: Vec<EntityType> = vec![
        p2(f64::NAN),
        p2(f64::NEG_INFINITY),
        p2(1e300),
        line(1e300),
        p3(-1e300),
        leader(f64::NAN),
        leader(f64::INFINITY),
    ];
    // Defined extremes: a vertex Z that differs from the elevation, and Z at the safe ceiling.
    let defined: Vec<EntityType> = vec![p2(7.), p2(-max), line(max), p3(max), leader(-max)];

    for (i, e) in undefined.iter().enumerate() {
        assert!(crate::text_decode::entity_has_invalid_coords(e), "undefined #{i}");
    }
    for (i, e) in defined.iter().enumerate() {
        assert!(!crate::text_decode::entity_has_invalid_coords(e), "defined #{i}");
    }
    let (n_undefined, n_defined) = (undefined.len(), defined.len());
    let mut doc = CadDocument::new();
    for e in undefined.into_iter().chain(defined) {
        doc.add_entity(e).unwrap();
    }

    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    // Every entity the probe counts is skipped and counted exactly once; nothing it accepts
    // is lost.
    assert_eq!(scene.invalid_entities_skipped, n_undefined, "{:?}", scene.entities);
    assert_eq!(scene.entities.len(), n_defined, "{:?}", scene.entities);
    assert!(scene.entities.iter().all(|e| e.length.is_finite() && e.area.is_finite()));
    // The corrupt closed POLYLINE2D triangles never reach the scene as a 50-unit face.
    let closed: Vec<_> = scene.entities.iter().filter(|e| e.closed).collect();
    assert_eq!(closed.len(), 2, "{closed:?}");
    for e in closed {
        assert!((e.area - 50.).abs() < 1e-9 && e.bbox[2] - e.bbox[0] > 9.99, "{e:?}");
    }
}

#[test]
fn ocs_normal_and_ellipse_sweep_follow_one_rule_in_probe_and_scene() {
    use acadrust::entities::{Ellipse, Polyline2D, Vertex2D};
    use std::f64::consts::{FRAC_PI_2, TAU};
    let lw = |normal: Vector3| {
        let mut lp = LwPolyline::new();
        lp.normal = normal;
        lp.is_closed = true;
        lp.vertices = [(0., 0.), (10., 0.), (10., 10.)]
            .into_iter()
            .map(|(x, y)| acadrust::entities::LwVertex::with_bulge(Vector2::new(x, y), 0.))
            .collect();
        EntityType::LwPolyline(lp)
    };
    let p2 = |normal: Vector3| {
        let mut p = Polyline2D::new();
        p.normal = normal;
        p.flags.set_closed(true);
        for [x, y] in [[0., 0.], [10., 0.], [10., 10.]] {
            p.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.)));
        }
        EntityType::Polyline2D(Box::new(p))
    };
    let ellipse = |start: f64, end: f64| {
        let mut el = Ellipse::new();
        el.major_axis = Vector3::new(10., 0., 0.);
        el.minor_axis_ratio = 0.5;
        el.start_parameter = start;
        el.end_parameter = end;
        EntityType::Ellipse(Box::new(el))
    };
    let circle = |normal: Vector3| {
        let mut ci = acadrust::entities::Circle::new();
        ci.normal = normal;
        ci.center = Vector3::new(50., 50., 0.);
        ci.radius = 5.;
        EntityType::Circle(ci)
    };
    let arc = |normal: Vector3| {
        let mut ar = acadrust::entities::Arc::new();
        ar.normal = normal;
        ar.center = Vector3::new(50., 50., 0.);
        ar.radius = 5.;
        ar.end_angle = FRAC_PI_2;
        EntityType::Arc(ar)
    };
    let ellipse_n = |normal: Vector3| {
        let mut el = Ellipse::new();
        el.normal = normal;
        el.major_axis = Vector3::new(10., 0., 0.);
        el.minor_axis_ratio = 0.5;
        el.start_parameter = 0.;
        el.end_parameter = TAU;
        EntityType::Ellipse(Box::new(el))
    };
    // The extractors always dropped these; the probe used to call them valid, so they
    // vanished from every total with `invalid_entities_skipped == 0` and no degradation.
    // Conics with a NaN/Inf normal were the opposite case: `normalize_ocs_normal` turned the
    // normal into +Z and the scene measured a plane the entity never named.
    let undefined: Vec<EntityType> = vec![
        circle(Vector3::new(0., 0., f64::NAN)),
        circle(Vector3::new(f64::INFINITY, 0., 1.)),
        arc(Vector3::new(0., f64::NEG_INFINITY, 1.)),
        arc(Vector3::new(f64::NAN, f64::NAN, f64::NAN)),
        ellipse_n(Vector3::new(0., 0., f64::INFINITY)),
        ellipse_n(Vector3::new(f64::NAN, 0., 1.)),
        lw(Vector3::new(0., 0., f64::NAN)),
        lw(Vector3::new(f64::INFINITY, 0., 1.)),
        p2(Vector3::new(0., f64::NEG_INFINITY, 1.)),
        p2(Vector3::new(0., 0., f64::NAN)),
        ellipse(f64::NAN, TAU),
        ellipse(0., f64::INFINITY),
        ellipse(f64::NEG_INFINITY, f64::NAN),
    ];
    // Defined extremes: flipped, huge and zero-length (+Z default) normals, a wrap-around
    // ellipse sweep and one far from parameter 0.
    let defined: Vec<EntityType> = vec![
        circle(Vector3::new(0., 0., -1.)),
        circle(Vector3::new(0., 0., 0.)),
        arc(Vector3::new(0., 0., f64::MAX)),
        ellipse_n(Vector3::new(0., 0., -f64::MAX)),
        lw(Vector3::new(0., 0., -1.)),
        lw(Vector3::new(0., 0., f64::MAX)),
        p2(Vector3::new(0., 0., 0.)),
        ellipse(3. * FRAC_PI_2, FRAC_PI_2),
        ellipse(-100. * TAU, -100. * TAU + FRAC_PI_2),
    ];

    for (i, e) in undefined.iter().enumerate() {
        assert!(crate::text_decode::entity_has_invalid_coords(e), "undefined #{i}");
    }
    for (i, e) in defined.iter().enumerate() {
        assert!(!crate::text_decode::entity_has_invalid_coords(e), "defined #{i}");
    }
    let (n_undefined, n_defined) = (undefined.len(), defined.len());
    let mut doc = CadDocument::new();
    for e in undefined.into_iter().chain(defined) {
        doc.add_entity(e).unwrap();
    }

    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.invalid_entities_skipped, n_undefined, "{:?}", scene.entities);
    assert_eq!(scene.entities.len(), n_defined, "{:?}", scene.entities);
    assert!(scene.entities.iter().all(|e| e.length.is_finite() && e.area.is_finite()));
    // Only the defined circles reach the scene, each with its exact r = 5 area.
    let circles: Vec<_> = scene.entities.iter().filter(|e| e.etype == "CIRCLE").collect();
    assert_eq!(circles.len(), 2, "{circles:?}");
    for c in circles {
        assert!((c.area - 25. * std::f64::consts::PI).abs() < 1e-6, "{c:?}");
    }
}

#[test]
fn distinguish_curve_overlay_and_open_noding_budgets() {
    for code in ["conic_overlay_point_budget", "loop_noding_budget_exceeded"] {
        assert_eq!(crate::derive_area_m2_unavailable_reason(&[code.into()], None), code);
    }
}

#[test]
fn transient_loop_failures_do_not_poison_scene_cache() {
    let mut doc = CadDocument::new();
    let mut poly = acadrust::entities::LwPolyline::new();
    for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
        poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
    }
    poly.is_closed = true;
    doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    let scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();
    let extract = || extract_closed_loops_in_scene(&scene, &[], None, 0.0, false, 10);
    crate::memory_budget::with_test_limit(1, || {
        assert!(scene.closed_loops_all().degraded);
        assert!(extract().degraded_reasons.iter().any(|r| r.contains("ResourceLimitExceeded")));
    });
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    cad_kernel::request_ctx::with_request(Some(flag), || {
        assert!(extract().degraded_reasons.iter().any(|r| r.contains("Cancelled")));
    });
    assert!(scene.cached_all_loops.get().is_none());
    assert_eq!(extract().total_net_area, Some(100.0));
}

#[test]
fn test_filtered_closed_loops_respects_memory_budget_and_degrades() {
    let mut doc = CadDocument::new();
    let mut poly = acadrust::entities::LwPolyline::new();
    poly.common.layer = "ROOMS".to_string();
    for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
        poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
    }
    poly.is_closed = true;
    doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    let scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();

    let layers = vec!["ROOMS".to_string()];
    let res = crate::memory_budget::with_test_limit(1, || {
        extract_closed_loops_in_scene_with_all_opts(
            &scene,
            &layers,
            Some([0.0, 0.0, 20.0, 20.0]),
            0.0,
            false,
            50,
            false,
            None,
            false,
        )
    });
    assert!(res.degraded, "filtered loop extraction under 1-byte budget must degrade");
    assert_eq!(res.area_certainty, AreaCertainty::Unavailable);
    assert!(res.total_net_area.is_none());
    assert!(res.total_net_area_lower_bound.is_none());
    assert!(
        res.degraded_reasons.iter().any(|r| r.contains("ResourceLimitExceeded")),
        "degraded_reasons={:?}",
        res.degraded_reasons
    );
}

#[test]
fn test_p0_conic_tangent_and_inscribed_polygon_containment_with_world_offset() {
    use crate::transform::ProjectedArc;

    // 1. Coaxial ellipses sharing exact major semi-axis a = 25, b_outer = 10 > b_inner = 8
    let outer_ell = ProjectedArc {
        center: (0.0, 0.0),
        u: (25.0, 0.0),
        v: (0.0, 10.0),
        start: 0.0,
        sweep: TAU,
    };
    let inner_ell = ProjectedArc {
        center: (0.0, 0.0),
        u: (25.0, 0.0),
        v: (0.0, 8.0),
        start: 0.0,
        sweep: TAU,
    };
    assert_eq!(
        contour_identity::inside_conic(inner_ell, outer_ell, 200.0 * PI, 250.0 * PI, 900.0),
        Some(true)
    );
    // Protruding inner conic must return Some(false)
    let protruding_ell = ProjectedArc {
        center: (0.01, 0.0),
        ..inner_ell
    };
    assert_eq!(
        contour_identity::inside_conic(protruding_ell, outer_ell, 200.0 * PI, 250.0 * PI, 900.0),
        Some(false)
    );

    // 2. Inscribed straight polygon whose vertices lie on the circle boundary (with world-offset roundoff)
    let circle = ProjectedArc {
        center: (0.0, 0.0),
        u: (4.0, 0.0),
        v: (0.0, 4.0),
        start: 0.0,
        sweep: TAU,
    };
    let inscribed_tri = [
        [4.0 * (1.0 + 3.5e-14), 0.0],
        [0.0, 4.0],
        [-3.2, -2.4],
    ];
    assert_eq!(
        contour_identity::contains_polygon(circle, &inscribed_tri, 12.0, 16.0 * PI, 400.0),
        Some(true)
    );
    let outside_tri = [[4.01, 0.0], [0.0, 4.0], [-3.2, -2.4]];
    assert_eq!(
        contour_identity::contains_polygon(circle, &outside_tri, 12.0, 16.0 * PI, 400.0),
        Some(false)
    );

    // 3. Tangent circle inside a 5-vertex (non-rect-shortcut) stitched square shifted from world origin
    let r = 7.0_f64;
    let eps_round = 4.5e-12; // world-coordinate roundoff before shifting by (300, 220)
    let sq_pts = vec![
        [0.0, 0.0],
        [2.0 * r, 0.0],
        [2.0 * r, 2.0 * r],
        [0.0, 2.0 * r],
        [0.0, 0.6 * r], // 5th collinear vertex disables O(1) is_axis_aligned_rect shortcut
    ];
    let mut outer_node = ContourNode::new(
        sq_pts,
        [0.0, 0.0, 2.0 * r, 2.0 * r],
        4.0 * r * r,
        None,
        1e-6,
    );
    outer_node.origin_mag = 380.0;
    let inner_arc = ProjectedArc {
        center: (r - eps_round, r),
        u: (r, 0.0),
        v: (0.0, r),
        start: 0.0,
        sweep: TAU,
    };
    let mut inner_node = ContourNode::new(
        overlay_conic(&inner_arc, 64),
        [-eps_round, 0.0, 2.0 * r - eps_round, 2.0 * r],
        PI * r * r,
        Some(inner_arc),
        1e-6,
    );
    inner_node.origin_mag = 380.0;
    let depths = compute_strict_containment_depths(&[outer_node, inner_node], 1e-4).unwrap();
    assert_eq!(depths, vec![0, 1]);

    // 4. Near-duplicate equal-area small circles displaced by sub-nanometer offset at distant world origin
    // must reject strict containment (`Some(false)`) rather than stalling with `None`.
    let small_a = ProjectedArc {
        center: (0.0, 0.0),
        u: (0.08, 0.0),
        v: (0.0, 0.08),
        start: 0.0,
        sweep: TAU,
    };
    let small_b = ProjectedArc {
        center: (1.1e-10, 0.0),
        u: (0.08 * (1.0 - 9e-11), 0.0),
        v: (0.0, 0.08 * (1.0 - 9e-11)),
        start: 0.0,
        sweep: TAU,
    };
    assert_eq!(
        contour_identity::inside_conic(
            small_b,
            small_a,
            PI * 0.08 * 0.08 * (1.0 - 1.8e-10),
            PI * 0.08 * 0.08,
            220.0,
        ),
        Some(false)
    );
}

#[test]
fn wave5_ir_line_style_inheritance_raw_text_ole_and_doc_meta() {
    use acadrust::entities::{Insert, Line, MText, Ole2Frame, Tolerance, UnderlayType};
    use acadrust::objects::{ObjectType, UnderlayDefinition};
    use acadrust::tables::{BlockRecord, Layer};
    use acadrust::types::{LineWeight, Vector3};

    let mut doc = CadDocument::new();
    doc.header.code_page = "ANSI_1252".to_string();
    doc.version = acadrust::DxfVersion::AC1014;
    doc.classes.add_or_update(acadrust::classes::DxfClass::new_entity(
        "CUSTOM_ITEM",
        "AcDbCustomItem",
    ));

    let def_h = doc.allocate_handle();
    let mut udef = UnderlayDefinition::new(UnderlayType::Pdf);
    udef.handle = def_h;
    udef.file_path = "ref_sheet.pdf".to_string();
    doc.objects
        .insert(def_h, ObjectType::UnderlayDefinition(udef));

    let mut wall_ly = Layer::new("A-WALL");
    wall_ly.line_weight = LineWeight::W0_35;
    wall_ly.line_type = "DASHED".to_string();
    doc.layers.add(wall_ly).unwrap();

    // 1. Line inheriting ByLayer lineweight & linetype from A-WALL
    let mut bylayer_ln = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    bylayer_ln.common.layer = "A-WALL".to_string();
    bylayer_ln.common.line_weight = LineWeight::ByLayer;
    bylayer_ln.common.linetype = "ByLayer".to_string();
    let h_bylayer = doc.add_entity(EntityType::Line(bylayer_ln)).unwrap();

    // 2. Line overriding lineweight & linetype explicitly
    let mut explicit_ln = Line::from_coords(0.0, 10.0, 0.0, 100.0, 10.0, 0.0);
    explicit_ln.common.layer = "A-WALL".to_string();
    explicit_ln.common.line_weight = LineWeight::W0_15;
    explicit_ln.common.linetype = "CENTER".to_string();
    let h_explicit = doc.add_entity(EntityType::Line(explicit_ln)).unwrap();

    // 3. Block child on layer "0" inheriting parent INSERT layer "A-WALL"
    let mut br = BlockRecord::new("SYM_BLK");
    let br_h = doc.allocate_handle();
    br.handle = br_h;
    doc.block_records.add(br).unwrap();
    let mut blk_ln = Line::from_coords(0.0, 0.0, 0.0, 20.0, 0.0, 0.0);
    blk_ln.common.owner_handle = br_h;
    blk_ln.common.layer = "0".to_string();
    doc.add_entity(EntityType::Line(blk_ln)).unwrap();
    let mut ins = Insert::new("SYM_BLK", Vector3::new(0.0, 20.0, 0.0));
    ins.common.layer = "A-WALL".to_string();
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

    // 4. Plain MTEXT (raw_text = None) vs formatted MTEXT (raw_text = Some) vs TOLERANCE (raw_text = Some)
    let mut mt_plain = MText::new();
    mt_plain.value = "PLAIN LABEL".to_string();
    mt_plain.insertion_point = Vector3::new(5.0, 30.0, 0.0);
    mt_plain.height = 3.0;
    let h_mt_plain = doc.add_entity(EntityType::MText(Box::new(mt_plain))).unwrap();

    let mut mt_fmt = MText::new();
    mt_fmt.value = r"{\fArial;50\S+0.02^-0.01;}".to_string();
    mt_fmt.insertion_point = Vector3::new(5.0, 40.0, 0.0);
    mt_fmt.height = 3.0;
    let h_mt_fmt = doc.add_entity(EntityType::MText(Box::new(mt_fmt))).unwrap();

    let mut tol = Tolerance::default();
    tol.text = r"{\Fgdt;j}%%v0.05%%vA".to_string();
    tol.insertion_point = Vector3::new(5.0, 50.0, 0.0);
    let h_tol = doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();

    // 5. Two high-byte Latin-1 texts to trigger r14_high_byte_suspicion on AC1014/ANSI_1252
    for (idx, val) in ["\u{00C4}\u{00D6}", "\u{00DC}\u{00DF}"].iter().enumerate() {
        let mut t = Text::default();
        t.value = (*val).to_string();
        t.insertion_point = Vector3::new(10.0, 60.0 + idx as f64 * 5.0, 0.0);
        t.height = 2.5;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }

    // 6. Lightweight OLE2FRAME entry
    let mut ole = Ole2Frame::new();
    ole.common.layer = "A-WALL".to_string();
    ole.source_application = "Excel.Sheet.12".to_string();
    ole.upper_left_corner = Vector3::new(0.0, 100.0, 0.0);
    ole.lower_right_corner = Vector3::new(50.0, 80.0, 0.0);
    let h_ole = doc.add_entity(EntityType::Ole2Frame(Box::new(ole))).unwrap();

    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();

    let e_bylayer = scene
        .entities
        .iter()
        .find(|e| e.handle == h_bylayer.value())
        .expect("bylayer line");
    assert_eq!(e_bylayer.lineweight_mm, Some(0.35));
    assert_eq!(e_bylayer.linetype.as_deref(), Some("DASHED"));
    assert!(!e_bylayer.inherited_parent_layer);
    assert!(e_bylayer.raw_text.is_none());

    // Wire JSON serialization must remain 100% backward compatible (internal fields omitted).
    let wire = serde_json::to_value(e_bylayer).unwrap();
    assert!(wire.get("lineweight_mm").is_none());
    assert!(wire.get("linetype").is_none());
    assert!(wire.get("inherited_parent_layer").is_none());
    assert!(wire.get("raw_text").is_none());

    let e_explicit = scene
        .entities
        .iter()
        .find(|e| e.handle == h_explicit.value())
        .expect("explicit line");
    assert_eq!(e_explicit.lineweight_mm, Some(0.15));
    assert_eq!(e_explicit.linetype.as_deref(), Some("CENTER"));

    let e_blk = scene
        .entities
        .iter()
        .find(|e| e.etype == "LINE" && !e.block_path.is_empty())
        .expect("block child line");
    assert_eq!(e_blk.layer, "A-WALL");
    assert!(e_blk.inherited_parent_layer);

    let e_mt_plain = scene
        .entities
        .iter()
        .find(|e| e.handle == h_mt_plain.value())
        .expect("plain mtext");
    assert!(e_mt_plain.raw_text.is_none());

    let e_mt_fmt = scene
        .entities
        .iter()
        .find(|e| e.handle == h_mt_fmt.value())
        .expect("formatted mtext");
    assert_eq!(
        e_mt_fmt.raw_text.as_deref(),
        Some(r"{\fArial;50\S+0.02^-0.01;}")
    );
    assert!(serde_json::to_value(e_mt_fmt).unwrap().get("raw_text").is_none());
    let opt_in = serde_json::to_value(QueryEntity {
        entity: e_mt_fmt,
        include_points: false,
        include_raw_text: true,
        viewport_ref: None,
        layer_hidden: false,
        layer_frozen: false,
        own: None,
    })
    .unwrap();
    assert_eq!(
        opt_in.get("raw_text").and_then(serde_json::Value::as_str),
        Some(r"{\fArial;50\S+0.02^-0.01;}")
    );

    let e_tol = scene
        .entities
        .iter()
        .find(|e| e.handle == h_tol.value())
        .expect("tolerance");
    assert_eq!(e_tol.raw_text.as_deref(), Some(r"{\Fgdt;j}%%v0.05%%vA"));

    assert_eq!(scene.ole_frames.len(), 1);
    assert_eq!(scene.ole_frames[0].handle, h_ole.value());
    assert_eq!(scene.ole_frames[0].layer, "A-WALL");
    assert_eq!(
        scene.ole_frames[0].source_application.as_deref(),
        Some("Excel.Sheet.12")
    );
    assert_eq!(scene.ole_frames[0].bbox, [0.0, 80.0, 50.0, 100.0]);

    assert_eq!(scene.doc_meta.code_page.as_deref(), Some("ANSI_1252"));
    assert!(scene.doc_meta.is_legacy_r14);
    assert!(scene
        .doc_meta
        .custom_classes
        .iter()
        .any(|c| c == "CUSTOM_ITEM"));
    assert_eq!(scene.doc_meta.underlay_paths, vec!["ref_sheet.pdf"]);
    assert!(scene.doc_meta.r14_high_byte_suspicion);
}

#[test]
fn loop_containment_30k_dense_loops_is_bounded_by_default_budget() {
    let budget = overlay_budget::LoopWorkBudget::from_env();
    assert!(
        !budget.is_active(),
        "default budget must allow parallel pre-admitted groups"
    );
    assert_eq!(
        budget.effective_work_limit(),
        overlay_budget::DEFAULT_LOOP_WORK_BUDGET
    );
    assert!(
        budget.remaining_work().is_none(),
        "unset custom budget must not override CADPEEK_NODING_BUDGET_MS in stitch"
    );

    // 30,000 concentric nested squares: O(n^2) candidate pairs (~450M) would hang 90s+ without a ceiling.
    let n = 30_000usize;
    let mut ring_buf = RingBuffer::default();
    let nodes: Vec<area_engine::ContourNode> = (0..n)
        .map(|i| {
            let half = (i + 1) as f64;
            let pts = vec![[-half, -half], [half, -half], [half, half], [-half, half]];
            area_engine::ContourNode::from_ring(
                pts,
                [-half, -half, half, half],
                4.0 * half * half,
                None,
                1e-4,
                &mut ring_buf,
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let res = area_engine::compute_strict_containment_depths_budgeted(&nodes, 1e-4, Some(&budget));
    assert!(res.is_none(), "30k concentric squares must trip default safety ceiling");
    assert!(budget.is_exceeded(), "budget must record exceeded");
    assert!(
        budget
            .format_exceeded_reason()
            .as_deref()
            .is_some_and(|r| r.starts_with("loop_budget_exceeded(")),
        "must emit structured loop_budget_exceeded reason"
    );
    assert!(
        budget.work_used() <= overlay_budget::DEFAULT_LOOP_WORK_BUDGET + (n as u64) * 2,
        "safety guard must stop promptly once ceiling is crossed (used={})",
        budget.work_used()
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "30k loop safety guard exceeded liveness bound: {:?}",
        started.elapsed()
    );
}

#[test]
fn planar_noding_and_containment_abort_promptly_on_cancel() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    // 1. Dense intersecting grid (2,400 segments, triggers Rayon parallel path >= 2048).
    let mut segs = Vec::with_capacity(2400);
    for i in 0..1200 {
        let p = i as f64;
        segs.push(planar_cycles::OpenSeg::straight(
            (0.0, p),
            (1200.0, p),
            "0".to_string(),
        ));
        segs.push(planar_cycles::OpenSeg::straight(
            (p, 0.0),
            (p, 1200.0),
            "0".to_string(),
        ));
    }
    let flag = Arc::new(AtomicBool::new(true));
    let started = std::time::Instant::now();
    let (_, reason) = cad_kernel::request_ctx::with_request(Some(Arc::clone(&flag)), || {
        planar_cycles::node_open_segments_local_with_limits(
            &segs,
            1e-4,
            1e-6,
            Some(5_000),
            2_000_000,
            None,
            None,
            false,
        )
    });
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r == "cancelled" || r.starts_with("Cancelled:")),
        "expected cancellation reason, got {reason:?}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_millis(200),
        "planar noding cancellation took {:?}",
        started.elapsed()
    );

    // 1b. Mid-flight cancellation inside the Rayon gather loop aborts within <200ms.
    let mid_flag = Arc::new(AtomicBool::new(false));
    let mid_flag_bg = Arc::clone(&mid_flag);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        mid_flag_bg.store(true, std::sync::atomic::Ordering::Release);
    });
    let started_mid = std::time::Instant::now();
    let (_, mid_reason) =
        cad_kernel::request_ctx::with_request(Some(Arc::clone(&mid_flag)), || {
            planar_cycles::node_open_segments_local_with_limits(
                &segs,
                1e-4,
                1e-6,
                Some(5_000),
                2_000_000,
                None,
                None,
                false,
            )
        });
    let _ = stopper.join();
    assert!(
        mid_reason
            .as_deref()
            .is_some_and(|r| r == "cancelled" || r.starts_with("Cancelled:")),
        "expected mid-flight cancellation reason, got {mid_reason:?}"
    );
    assert!(
        started_mid.elapsed() < std::time::Duration::from_millis(200),
        "mid-flight planar noding cancellation took {:?}",
        started_mid.elapsed()
    );

    // 2. Containment nesting respects cooperative cancellation without misreporting budget exhaustion.
    let mut ring_buf = RingBuffer::default();
    let nodes: Vec<area_engine::ContourNode> = (0..1024usize)
        .map(|i| {
            let half = (i + 1) as f64;
            let pts = vec![[-half, -half], [half, -half], [half, half], [-half, half]];
            area_engine::ContourNode::from_ring(
                pts,
                [-half, -half, half, half],
                4.0 * half * half,
                None,
                1e-4,
                &mut ring_buf,
            )
        })
        .collect();
    let budget = overlay_budget::LoopWorkBudget::from_env();
    let started2 = std::time::Instant::now();
    let res = cad_kernel::request_ctx::with_request(Some(Arc::clone(&flag)), || {
        area_engine::compute_strict_containment_depths_budgeted(&nodes, 1e-4, Some(&budget))
    });
    assert!(res.is_none());
    assert!(budget.is_cancelled());
    assert!(
        budget.format_exceeded_reason().is_none(),
        "cancelled work must not masquerade as loop_budget_exceeded"
    );
    assert!(
        started2.elapsed() < std::time::Duration::from_millis(200),
        "containment cancellation took {:?}",
        started2.elapsed()
    );
}

fn layer_budget_case(lines: bool) -> NormalizedScene {
    let mut doc = CadDocument::new();
    for (name, start) in [("B", 10.), ("A", 0.)] {
        doc.layers.add(Layer::new(name)).unwrap();
        let corners = [(start, 0.), (start + 10., 0.), (start + 10., 10.), (start, 10.)];
        if lines {
            // Adjacent squares share an edge. Each layer must be restitched
            // separately, and neither plan is a whole-space component.
            for i in 0..4 {
                let (x, y) = corners[i];
                let (u, v) = corners[(i + 1) % 4];
                let mut line = Line::from_coords(x, y, 0., u, v, 0.);
                line.common.layer = name.into();
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
        } else {
            let mut ring = LwPolyline::new();
            ring.common.layer = name.into();
            for (x, y) in corners {
                ring.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
            }
            ring.is_closed = true;
            doc.add_entity(EntityType::LwPolyline(ring)).unwrap();
        }
    }
    build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap()
}

#[test]
fn layer_budget_preserves_complete_whole_and_rejects_incomplete_whole() {
    for lines in [false, true] {
        let scene = layer_budget_case(lines);
        let run = |layers, limit| {
            compute_closed_loops_with_all_opts_budgeted(
                &scene, &[], None, None, false, false, LoopWork::Limited { layers, limit },
            )
        };
        let whole = run(false, overlay_budget::DEFAULT_LOOP_WORK_BUDGET);
        let full = run(true, overlay_budget::DEFAULT_LOOP_WORK_BUDGET);
        let limit = whole.loop_work_used.unwrap();
        assert_eq!(whole.total_net_area, Some(200.0));
        assert_eq!(full.total_net_area, whole.total_net_area);
        assert_eq!(full.by_layer_net_area["a"], 100.0);
        assert_eq!(full.by_layer_net_area["b"], 100.0);
        assert!(full.loop_work_used.unwrap() > limit);

        let limited = run(true, limit);
        assert_eq!(limited.total_net_area, whole.total_net_area);
        assert_eq!(limited.total_gross_area, whole.total_gross_area);
        assert_eq!(limited.rows.len(), whole.rows.len());
        assert!(!limited.rows.is_empty());
        assert!(!limited.loops_incomplete && limited.degraded);
        assert!(limited.partial_reasons.is_empty());
        assert_eq!(limited.degraded_reasons, ["layer_loop_budget_exceeded(2)"]);
        for key in ["a", "b"] {
            assert_eq!(limited.by_layer_certainty[key], AreaCertainty::Unavailable);
            assert!(!limited.by_layer_net_area.contains_key(key));
        }
        let insufficient = run(true, limit - 1);
        assert!(insufficient.total_net_area.is_none());
        assert!(insufficient.loops_incomplete);
        assert!(insufficient.partial_reasons.iter().any(|s| s.starts_with("loop_budget_exceeded(")));
        assert!(!insufficient.degraded_reasons.iter().any(|s| s == "cancelled"));

        // The partial result is never installed in either cache.
        assert!(scene.cached_layer_loops.get().is_none() && scene.cached_all_loops.get().is_none());
        assert_eq!(scene.try_closed_loops_all().unwrap().total_net_area, whole.total_net_area);
    }
}

#[test]
fn layer_budget_preserves_earlier_layers_in_key_order() {
    let scene = layer_budget_case(false);
    let run = |limit| {
        compute_closed_loops_with_all_opts_budgeted(
            &scene, &[], None, None, false, false, LoopWork::Limited { layers: true, limit },
        )
    };
    let full = run(overlay_budget::DEFAULT_LOOP_WORK_BUDGET);
    let partial = run(full.loop_work_used.unwrap() - 1);
    assert_eq!(partial.total_net_area, full.total_net_area);
    assert_eq!(partial.by_layer_net_area["a"], full.by_layer_net_area["a"]);
    assert_eq!(partial.by_layer_certainty["b"], AreaCertainty::Unavailable);
    assert_eq!(partial.degraded_reasons, ["layer_loop_budget_exceeded(1)"]);
}

#[test]
fn layer_budget_request_cancellation_is_not_exhaustion() {
    let scene = layer_budget_case(false);
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    cad_kernel::request_ctx::with_request(Some(flag), || {
        let run = |work| {
            let result = compute_closed_loops_with_all_opts_budgeted(
                &scene, &[], None, None, false, false, work,
            );
            assert!(result.total_net_area.is_none());
            assert!(result.loops_incomplete);
            assert!(result.partial_reasons.is_empty());
            result.degraded_reasons
        };
        // Local reservation observes the request first and propagates the runtime error.
        let reason = String::from(crate::CadError::cancelled("request cancelled"));
        assert_eq!(run(LoopWork::WithLayers), [reason]);
        // With the workspace already reserved, the area engine handles cancellation.
        assert_eq!(run(LoopWork::Reserved { layers: true, plan: None }), ["cancelled"]);
    });
}

/// Two PaperSpace viewports over one model that holds a missing block definition, a block
/// cycle and an unresolved XREF. Each viewport must report each reference once whether its
/// ModelSpace comes from a shared snapshot, a failed snapshot fallback or its own walk.
fn viewport_reference_diagnostics_case(spline: bool, share: bool) -> NormalizedScene {
    use acadrust::entities::{Insert, Spline, Viewport};
    let mut doc = CadDocument::new();
    let mut cyc = BlockRecord::new("CYC");
    cyc.handle = doc.allocate_handle();
    let cyc_h = cyc.handle;
    doc.block_records.add(cyc).unwrap();
    let mut self_ref = Insert::new("CYC", Vector3::ZERO);
    self_ref.common.owner_handle = cyc_h;
    doc.add_entity(EntityType::Insert(Box::new(self_ref))).unwrap();
    let mut xr = BlockRecord::new("XR");
    xr.handle = doc.allocate_handle();
    xr.flags.is_xref = true;
    doc.block_records.add(xr).unwrap();
    for name in ["MISSING", "CYC", "XR"] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(2., 2., 0.)))))
            .unwrap();
    }
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
        .unwrap();
    if spline {
        // A spline snapshot cannot be translated exactly, so both viewports walk again.
        let mut s = Spline::new();
        s.degree = 1;
        s.control_points = vec![Vector3::new(0., 5., 0.), Vector3::new(10., 5., 0.)];
        s.knots = vec![0., 0., 1., 1.];
        doc.add_entity(EntityType::Spline(Box::new(s))).unwrap();
    }
    let mut decoy = Layer::new("DECOY");
    decoy.handle = doc.allocate_handle();
    let decoy_h = decoy.handle;
    doc.layers.add(decoy).unwrap();
    for (id, px) in [(2, 50.0), (3, 150.0)] {
        let mut vp = Viewport::new();
        vp.id = id;
        vp.width = 40.0;
        vp.height = 40.0;
        vp.view_height = 40.0;
        vp.center = Vector3::new(px, 50.0, 0.0);
        vp.view_center = Vector3::new(5.0, 0.0, 0.0);
        if !share && id == 3 {
            // A different frozen set gives the second viewport its own expansion signature.
            vp.frozen_layers.push(decoy_h);
        }
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap()
}

#[test]
fn shared_viewport_snapshots_count_reference_diagnostics_once_per_viewport() {
    for (spline, share) in [(false, true), (true, true), (false, false), (true, false)] {
        let scene = viewport_reference_diagnostics_case(spline, share);
        let case = format!("spline={spline} share={share}");
        assert_eq!(scene.unresolved_blocks.count, 2, "{case}");
        assert_eq!(scene.unresolved_blocks.names, ["MISSING"], "{case}");
        assert_eq!(scene.cycle_refs_count, 2, "{case}");
        assert_eq!(scene.depth_truncated_count, 0, "{case}");
        assert_eq!(scene.missing_xrefs_count, 2, "{case}");
        assert_eq!(scene.missing_xref_blocks, ["xr"], "{case}");
        let issues: Vec<_> = scene
            .xref_issues
            .iter()
            .map(|i| (i.block_name.as_str(), i.count))
            .collect();
        assert_eq!(issues, [("xr", 2)], "{case}");
        assert!(scene.truncated, "{case}: the block cycle is a traversal limit");
        let reasons = scene.degraded_reasons();
        for reason in ["unresolved_block_refs(2)", "block_cycle_refs(2)", "missing_xrefs(2)"] {
            assert!(reasons.iter().any(|r| r == reason), "{case}: {reasons:?}");
        }
        // Only what drops a host placement: XREFs and geometry errors never do.
        assert_eq!(
            scene.placement_expansion_reasons(),
            ["unresolved_block_refs(2)", "block_cycle_refs(2)"],
            "{case}"
        );
        // Both viewports still show the valid geometry.
        assert_eq!(scene.entities.iter().filter(|e| e.etype == "LINE").count(), 2, "{case}");
    }
}

#[test]
fn placement_expansion_reasons_report_unresolved_blocks_without_truncation() {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("MISSING", Vector3::new(2., 2., 0.)))))
        .unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
        .unwrap();
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    // The dropped placement never sets `truncated`, yet any placement count is a lower bound.
    assert!(!scene.truncated);
    assert_eq!(scene.placement_expansion_reasons(), ["unresolved_block_refs(1)"]);
    let mut clean = CadDocument::new();
    clean
        .add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
        .unwrap();
    let scene = build_normalized_scene(&clean, "Model", &[]).unwrap();
    assert!(scene.placement_expansion_reasons().is_empty());
}

#[test]
fn default_work_ceiling_admits_the_same_component_prefix_in_every_pool() {
    use area_engine::{partitioned_area_indices, AreaContour};
    let contours: Vec<AreaContour> = (1..=256)
        .map(|i| {
            let width = f64::from(i);
            let x = width * 512.;
            let pts = vec![[x, 0.], [x + width, 0.], [x + width, 1.], [x, 1.]];
            (pts, None, None, None, false, Default::default())
        })
        .collect();
    let evaluate = |count, budget: &OverlayBudget| {
        partitioned_area_indices(
            &contours, 0..count, None, &mut OverlayError::default(), budget, None,
        )
    };
    // Measure the exact cost of a prefix, then leave that much of the real
    // implicit ceiling. An explicit cap would bypass the original race.
    let prefix = 64;
    let probe = OverlayBudget::default();
    let expected = evaluate(prefix, &probe);
    assert_eq!(expected, (2080., 2080., prefix, false, false));
    let run = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                let budget = OverlayBudget::default();
                let work = &budget.loop_work;
                assert!(!work.is_active());
                let reserve = work.effective_work_limit() - probe.loop_work.work_used();
                assert!(work.charge_work(reserve, "previous_space"));
                let result = evaluate(contours.len(), &budget);
                assert_eq!(result, (expected.0, expected.1, prefix, true, false));
                let reason = work.format_exceeded_reason().expect("default cap");
                assert!(reason.contains("stage=containment_nesting"));
                assert!(reason.contains("work_used="));
                (result, reason, work.work_used())
            })
    };
    let baseline = run(1);
    for threads in [2, 4, 8] {
        assert_eq!(run(threads), baseline);
    }
}

#[test]
fn clean_shared_viewports_report_no_reference_diagnostics() {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
        .unwrap();
    for (id, px) in [(2, 50.0), (3, 150.0)] {
        let mut vp = acadrust::entities::Viewport::new();
        vp.id = id;
        vp.width = 40.0;
        vp.height = 40.0;
        vp.view_height = 40.0;
        vp.center = Vector3::new(px, 50.0, 0.0);
        vp.view_center = Vector3::new(5.0, 0.0, 0.0);
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    let scene = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
    assert_eq!(scene.unresolved_blocks, cad_kernel::expander::UnresolvedBlocks::default());
    assert_eq!((scene.cycle_refs_count, scene.missing_xrefs_count), (0, 0));
    assert!(!scene.truncated && scene.xref_issues.is_empty());
    assert_eq!(scene.entities.iter().filter(|e| e.etype == "LINE").count(), 2);
}

#[test]
fn invalid_coords_are_not_double_reported_as_skipped_scene_inputs() {
    let mut doc = CadDocument::new();
    let line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    doc.add_entity(EntityType::Line(line)).unwrap();
    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();

    // Direct scene without loader probe still reports skipped_scene_inputs.
    scene.invalid_entities_skipped = 1;
    scene.invalid_coords_skipped = 1;
    assert_eq!(scene.degraded_reasons(), ["skipped_scene_inputs(1)"]);

    // Loader-probed scene carrying invalid_coordinates(1) suppresses the overlapping count.
    scene.doc_reasons = vec!["invalid_coordinates(1)".to_string()];
    assert_eq!(scene.degraded_reasons(), ["invalid_coordinates(1)"]);

    // A separate derived overflow (e.g. finite bulge = 1e15) stays reported alongside it.
    scene.invalid_entities_skipped = 2;
    assert_eq!(
        scene.degraded_reasons(),
        ["skipped_scene_inputs(1)", "invalid_coordinates(1)"]
    );
}

/// Resolve every instance placed as `raw` to `name`, the way a dynamic block representation
/// (`*U..`) resolves to its own block name. Everything else on the shared definition is carried
/// over unchanged, in particular the INSERT's full ATTRIB list (`attrib_entries`, #1360).
fn resolve_dynamic_block_name(scene: &mut NormalizedScene, raw: &str, name: &str) {
    for row in &mut scene.block_instances {
        if row.raw_block_name == raw {
            let d = std::sync::Arc::clone(&row.definition);
            row.definition = std::sync::Arc::new(InsertFields {
                handle: d.handle,
                handle_hex: d.handle_hex.clone(),
                block_name: name.into(),
                canonical_block: Some(name.into()),
                raw_block_name: d.raw_block_name.clone(),
                is_dynamic_block: true,
                layer: d.layer.clone(),
                space: d.space.clone(),
                attrib_entries: std::sync::Arc::clone(&d.attrib_entries),
            });
        }
    }
}

/// #1325 x #1360: a dynamic block matched through its resolved name by entity `--block` keeps
/// every repeated ATTRIB on its instance row (positive), while a sibling dynamic block with
/// distinct tags neither matches that name nor grows `attrib_entries` (negative).
#[test]
fn dynamic_block_filter_keeps_repeated_attrib_entries_and_rejects_other_blocks() {
    let repeated = [("TAG", "D-01"), ("TAG", "D-02")];
    let distinct = [("TAG", "W-01"), ("REV", "A")];
    let mut doc = CadDocument::new();
    insert_with_attribs(&mut doc, "*U9", &repeated);
    insert_with_attribs(&mut doc, "*U8", &distinct);
    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.block_instances.len(), 2);
    resolve_dynamic_block_name(&mut scene, "*U9", "Door");
    resolve_dynamic_block_name(&mut scene, "*U8", "Window");

    let lines = ["LINE".to_string()];
    let entity_rows = |pattern: &str| {
        let filter = SceneQueryFilter {
            etypes: &lines,
            block_name: Some(pattern),
            ..SceneQueryFilter::default()
        };
        let page = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
        let paths: Vec<Vec<String>> =
            page.entities.iter().map(|row| row.entity.block_path.to_vec()).collect();
        (page.total, paths)
    };
    // Positive: the resolved name, its case fold, its glob and the raw `*U9` reach only the
    // LINE inside the `*U9` placement.
    for pattern in ["Door", "DOOR", "Do?r", "D*", "*U9"] {
        let (total, paths) = entity_rows(pattern);
        assert_eq!(total, 1, "{pattern}");
        assert!(paths.iter().all(|p| p.iter().any(|b| b == "*U9")), "{pattern}: {paths:?}");
    }
    // Negative: no substring widening, no cross-match onto the sibling, nothing for empty.
    for pattern in ["Doo", "oor", "Doors", "*U", "", "*U10"] {
        assert_eq!(entity_rows(pattern).0, 0, "{pattern}");
    }

    let door = list_block_instances_in_scene(&scene, Some("Door"), None, None, 0);
    assert_eq!(door.instances.len(), 1);
    assert!(door.degraded_reasons.iter().any(|r| r == "duplicate_attrib_tags(1)"), "{:?}", door.degraded_reasons);
    let wire = serde_json::to_value(&door).unwrap();
    let inst = &wire["instances"][0];
    assert_eq!(inst["block_name"], "Door");
    assert_eq!(inst["is_dynamic_block"], true);
    let values: Vec<_> = inst["attrib_entries"]
        .as_array()
        .expect("resolved dynamic block keeps attrib_entries")
        .iter()
        .map(|e| e["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["D-01", "D-02"]);

    let window = list_block_instances_in_scene(&scene, Some("Window"), None, None, 0);
    assert_eq!(window.instances.len(), 1);
    assert!(!window.degraded_reasons.iter().any(|r| r.starts_with("duplicate_attrib_tags")));
    let wire = serde_json::to_value(&window).unwrap();
    assert!(wire["instances"][0].get("attrib_entries").is_none());
    assert_eq!(wire["instances"][0]["attribs"], serde_json::json!({"TAG": "W-01", "REV": "A"}));
}

/// Issue #1325: entity-mode `--block` resolves dynamic block names via `BlockInstanceRow`
/// placements (including nested children) with exact ASCII case-insensitive matching by default
/// (anonymous names like `*U7` always stay literal) and explicit `*`/`?` globbing; empty patterns
/// match nothing. Instance mode (`--instances`) preserves substring matching. Both modes fold
/// ASCII case only, like the raw INSERT listings (`block_name_filter_matches`).
#[test]
fn entity_block_filter_matches_dynamic_names_without_silent_substring_widening() {
    let mut doc = CadDocument::new();
    let mut owners = Vec::new();
    for name in ["*U7", "CHAIR", "Window2", "Window_Frame", "tür", "MY_U7"] {
        let mut br = BlockRecord::new(name);
        let h = doc.allocate_handle();
        br.handle = h;
        doc.block_records.add(br).unwrap();
        owners.push(h);
    }
    let line = |x: f64| {
        let mut ln = Line::default();
        ln.start = Vector3::new(x, 0.0, 0.0);
        ln.end = Vector3::new(x + 1.0, 1.0, 0.0);
        ln
    };
    for &owner in &owners {
        let mut ln = line(0.0);
        ln.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(ln)).unwrap();
    }
    let mut nested = Insert::new("CHAIR", Vector3::new(5.0, 0.0, 0.0));
    nested.common.owner_handle = owners[0];
    doc.add_entity(EntityType::Insert(Box::new(nested))).unwrap();
    for x in [0.0, 100.0] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("*U7", Vector3::new(x, 0.0, 0.0)))))
            .unwrap();
    }
    for (name, x) in [
        ("CHAIR", 0.0),
        ("Window2", 200.0),
        ("Window_Frame", 300.0),
        ("tür", 400.0),
        ("MY_U7", 500.0),
    ] {
        let y = if name == "CHAIR" { 50.0 } else { 0.0 };
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, y, 0.0)))))
            .unwrap();
    }
    doc.add_entity(EntityType::Line(line(600.0))).unwrap();

    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    // 2 `*U7`, 2 nested `CHAIR`, 1 top-level `CHAIR`, `Window2`, `Window_Frame`, `tür`, `MY_U7`.
    assert_eq!(scene.block_instances.len(), 9);
    resolve_dynamic_block_name(&mut scene, "*U7", "Window");
    assert!(scene.entities.iter().all(|e| !e.block_path.iter().any(|p| p == "Window")));

    let lines = ["LINE".to_string()];
    let all_instances = block_instance_view(&scene, None, None, &[], 0, 0);
    for (pattern, inst_total, ent_total) in [
        ("Window", 4, 4),
        ("WINDOW", 4, 4),
        ("Window*", 0, 6),
        ("Win?ow", 0, 4),
        ("wind", 4, 0),
        ("*u7", 2, 4),
        // AutoCAD WCMATCH semantics: with no block literally named `*U*`, the leading `*` is a
        // wildcard, so `*U*` means "contains u" and matches the 4 rows under the two `*U7`
        // placements plus the one LINE inside `MY_U7` (`Window`/`tür` contain no ASCII `u`).
        ("*U*", 0, 5),
        ("MY_U7", 1, 1),
        ("CHAIR", 3, 3),
        ("chai", 3, 0),
        // ASCII-only folding in both modes (same as `inserts`/`rawEntities`): `Ü` is not `ü`.
        ("TÜR", 0, 0),
        ("TüR", 1, 1),
        ("tür", 1, 1),
        ("", 9, 0),
        ("Door", 0, 0),
        ("Window2", 1, 1),
        ("Window_Frame", 1, 1),
    ] {
        let listed = block_instance_view(&scene, Some(pattern), None, &[], 0, 0);
        assert_eq!(listed.total, inst_total, "{pattern}: instances");
        let filter = SceneQueryFilter {
            etypes: &lines,
            block_name: Some(pattern),
            ..SceneQueryFilter::default()
        };
        let page = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
        assert_eq!(page.total, ent_total, "{pattern}: entities");
        for row in &page.entities {
            let path = &*row.entity.insert_handle_path;
            assert!(
                all_instances
                    .instances
                    .iter()
                    .any(|inst| path.starts_with(&inst.insert_handle_path)),
                "{pattern}: row outside every block instance"
            );
            if pattern == "Window" {
                assert!(
                    !row.entity
                        .block_path
                        .iter()
                        .any(|b| b == "Window2" || b == "Window_Frame"),
                    "exact Window must not match Window2 or Window_Frame"
                );
            }
            if pattern == "*U*" {
                assert!(
                    row.entity.block_path.iter().any(|b| b == "*U7" || b == "MY_U7"),
                    "*U* glob must only match rows under a name containing u"
                );
            }
            if pattern.eq_ignore_ascii_case("*u7") {
                assert!(
                    !row.entity.block_path.iter().any(|b| b == "MY_U7"),
                    "literal *U7 must not glob-match MY_U7"
                );
            }
        }
    }
    // `*U*` globbing reaches `MY_U7` exactly once, through its own placement.
    let filter = SceneQueryFilter {
        etypes: &lines,
        block_name: Some("*U*"),
        ..SceneQueryFilter::default()
    };
    let page = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
    let my_u7 = page
        .entities
        .iter()
        .filter(|row| row.entity.block_path.iter().any(|b| b == "MY_U7"))
        .count();
    assert_eq!(my_u7, 1, "*U* glob must reach MY_U7 exactly once");
    // The model-space LINE never matches a block filter.
    let filter = SceneQueryFilter { etypes: &lines, ..SceneQueryFilter::default() };
    let all = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
    assert_eq!(all.total, 10);
}

/// #1328 review: an anonymous-shaped `--block` (`*U4`, `*D12`, ...) that no block in this scene
/// carries stays literal and matches nothing, instead of globbing its leading `*` onto unrelated
/// names like `LU4`; any other `*`/`?` pattern keeps WCMATCH globbing.
#[test]
fn entity_block_filter_keeps_absent_anonymous_refs_literal() {
    let mut doc = CadDocument::new();
    for (name, x) in [("LU4", 0.0), ("XD12", 100.0)] {
        let mut br = BlockRecord::new(name);
        let h = doc.allocate_handle();
        br.handle = h;
        doc.block_records.add(br).unwrap();
        let mut ln = Line::default();
        ln.end = Vector3::new(1.0, 1.0, 0.0);
        ln.common.owner_handle = h;
        doc.add_entity(EntityType::Line(ln)).unwrap();
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, 0.0, 0.0)))))
            .unwrap();
    }
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.block_instances.len(), 2);

    let lines = ["LINE".to_string()];
    for (pattern, inst_total, ent_total) in [
        ("*U4", 0, 0),
        ("*u4", 0, 0),
        ("*D12", 0, 0),
        ("*LU4", 0, 1),
        ("*U4*", 0, 1),
        ("*4", 0, 1),
        ("*d1?", 0, 1),
        ("lu4", 1, 1),
        ("U4", 1, 0),
    ] {
        let listed = block_instance_view(&scene, Some(pattern), None, &[], 0, 0);
        assert_eq!(listed.total, inst_total, "{pattern}: instances");
        let filter = SceneQueryFilter {
            etypes: &lines,
            block_name: Some(pattern),
            ..SceneQueryFilter::default()
        };
        let page = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
        assert_eq!(page.total, ent_total, "{pattern}: entities");
    }
}

/// #1328 review: anonymous-block boundaries of entity-mode `--block` next to instance mode.
/// `*U7` stays literal (never `*U70`), `*7`/`*`/`*U?`/`*U7?` glob WCMATCH-style, an absent
/// anonymous `*U4` matches nothing even though `*U40`-like names exist, and `""` matches no
/// entity while instance mode keeps listing every placement (substring contract).
#[test]
fn entity_block_filter_anonymous_boundaries_match_review() {
    let mut doc = CadDocument::new();
    for (name, x) in [("*U7", 0.0), ("*U70", 100.0), ("MY_U7", 200.0), ("*U40", 300.0)] {
        let mut br = BlockRecord::new(name);
        let h = doc.allocate_handle();
        br.handle = h;
        doc.block_records.add(br).unwrap();
        let mut ln = Line::default();
        ln.end = Vector3::new(1.0, 1.0, 0.0);
        ln.common.owner_handle = h;
        doc.add_entity(EntityType::Line(ln)).unwrap();
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, 0.0, 0.0)))))
            .unwrap();
    }
    let mut loose = Line::default();
    loose.start = Vector3::new(900.0, 0.0, 0.0);
    loose.end = Vector3::new(901.0, 1.0, 0.0);
    doc.add_entity(EntityType::Line(loose)).unwrap();
    let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.block_instances.len(), 4);

    let lines = ["LINE".to_string()];
    for (pattern, inst_total, ent_total) in [
        ("*U7", 2, 1),
        ("*u70", 1, 1),
        ("*U4", 1, 0),
        ("*7", 0, 2),
        ("*", 3, 4),
        ("*U?", 0, 2),
        ("*U7?", 0, 1),
        ("", 4, 0),
    ] {
        let listed = block_instance_view(&scene, Some(pattern), None, &[], 0, 0);
        assert_eq!(listed.total, inst_total, "{pattern:?}: instances");
        let filter = SceneQueryFilter {
            etypes: &lines,
            block_name: Some(pattern),
            ..SceneQueryFilter::default()
        };
        let page = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
        assert_eq!(page.total, ent_total, "{pattern:?}: entities");
        for row in &page.entities {
            assert!(!row.entity.block_path.is_empty(), "{pattern:?}: loose LINE matched");
            if pattern == "*U7" {
                assert_eq!(row.entity.block_path.last().map(String::as_str), Some("*U7"));
            }
        }
    }
}

/// #1328 review: when an enclosing XCLIP drops an insert cell from `scene.block_instances`
/// (`model_vp_cache.rs`, `on_insert_cell_leave`) while some of its entities are still present,
/// those orphaned rows have no placement to resolve a dynamic name through. Entity-mode
/// `--block` then only reaches them through their raw `block_path` names (`*U5`), never through
/// the dynamic block name (`Window`), in literal and glob mode alike. Pins the documented
/// fallback so a change to it is deliberate.
#[test]
fn entity_block_filter_orphaned_by_xclip_falls_back_to_raw_block_path_only() {
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("*U5");
    let h = doc.allocate_handle();
    br.handle = h;
    doc.block_records.add(br).unwrap();
    let mut ln = Line::default();
    ln.end = Vector3::new(1.0, 1.0, 0.0);
    ln.common.owner_handle = h;
    doc.add_entity(EntityType::Line(ln)).unwrap();
    for x in [0.0, 100.0] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("*U5", Vector3::new(x, 0.0, 0.0)))))
            .unwrap();
    }
    let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.block_instances.len(), 2);
    resolve_dynamic_block_name(&mut scene, "*U5", "Window");
    // Model the XCLIP drop of the second placement: its row goes, its LINE stays.
    let dropped = scene
        .block_instances
        .iter()
        .position(|row| row.x > 50.0)
        .expect("second placement");
    let dropped_path = scene.block_instances.remove(dropped).insert_handle_path;
    let orphan = |row: &SceneEntity| row.insert_handle_path.starts_with(&dropped_path);
    assert_eq!(scene.entities.iter().filter(|&e| orphan(e)).count(), 1);

    let lines = ["LINE".to_string()];
    for (pattern, inst_total, ent_total, reaches_orphan) in [
        // Dynamic name: only the placement that still has an instance row.
        ("Window", 1, 1, false),
        ("WINDOW", 1, 1, false),
        ("Win*", 0, 1, false),
        ("W?ndow", 0, 1, false),
        // Raw anonymous name (literal) and its glob: the placement plus the orphan's block_path.
        ("*U5", 1, 2, true),
        ("*u5", 1, 2, true),
        ("*U?", 0, 2, true),
        ("", 1, 0, false),
    ] {
        let listed = block_instance_view(&scene, Some(pattern), None, &[], 0, 0);
        assert_eq!(listed.total, inst_total, "{pattern:?}: instances");
        let filter = SceneQueryFilter {
            etypes: &lines,
            block_name: Some(pattern),
            ..SceneQueryFilter::default()
        };
        let page = query_entity_view(&scene, &filter, PageCursor::new(0, 0), false).unwrap();
        assert_eq!(page.total, ent_total, "{pattern:?}: entities");
        assert_eq!(
            page.entities.iter().any(|row| orphan(row.entity)),
            reaches_orphan,
            "{pattern:?}: orphaned row"
        );
    }
}

/// A STITCHED_TOKEN reports a 0 degree baseline, so its frame flag is read from where its
/// contributors' up vectors point against that baseline. Contributors that disagree leave it
/// unmirrored.
#[test]
fn stitched_tokens_carry_the_contributors_frame_against_their_fixed_baseline() {
    let digit = |text: &str, x: f64, rotation_deg: f64, mirrored: bool| SceneEntity {
        handle_hex: format!("{:X}", 0x40 + x as u64).into(),
        etype: "TEXT".to_string(),
        layer: "0".into(),
        space: "Model".to_string(),
        bbox: [x, 40., x + 1.5, 43.],
        text: Some(text.to_string()),
        points: vec![[x, 40.]],
        height: 3.,
        rotation_deg,
        text_frame_mirrored: mirrored,
        ..Default::default()
    };
    // (rotation, mirrored) per contributor, then the stitched row's expected flag.
    for (frames, expected) in [
        ([(0., false); 3], false),
        // sy=-1: baseline kept, up turned below it.
        ([(0., true); 3], true),
        // sx=-1: baseline reported at 180 degrees and mirrored, up still above 0 degrees.
        ([(180., true); 3], false),
        // Half-turn: baseline at 180 degrees, unmirrored, up below 0 degrees.
        ([(180., false); 3], true),
        // Contributors that disagree do not claim a mirrored frame.
        ([(0., true), (0., false), (0., true)], false),
    ] {
        let mut rows: Vec<SceneEntity> = ["7", "8", "4"]
            .iter()
            .zip([40., 42., 44.])
            .zip(frames)
            .map(|((t, x), (rot, m))| digit(t, x, rot, m))
            .collect();
        stitch_collinear_scene_text_tokens(&mut rows);
        let stitched: Vec<_> = rows.iter().filter(|e| e.etype == "STITCHED_TOKEN").collect();
        assert_eq!(stitched.len(), 1, "{frames:?}");
        assert_eq!(stitched[0].text_frame_mirrored, expected, "{frames:?}");
        assert_eq!(stitched[0].rotation_deg, 0.0);
    }
}
