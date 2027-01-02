//! Wave 3 PR-3B-2 parity & regression suite for `cad_kernel::expander::SceneWalker`
//! and `inspect_engine`'s `InspectSink` / `InspectWalkHooks` unification (B7 elimination).

use _rust_core::{inspect_doc_rs, scene_ir, ProbeInfo};
use acadrust::entities::{
    AttributeEntity, EntityType, Insert, LeaderContentType, LeaderLine, LeaderRoot, MText,
    MultiLeader, Text, Viewport,
};
use acadrust::objects::{
    Dictionary, MTextContext, ObjectContextData, ObjectContextKind, ObjectType, Scale,
    SpatialFilter,
};
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::{Vector2, Vector3};
use acadrust::{CadDocument, Handle};

fn remove_from_model_space(doc: &mut CadDocument, h: Handle) {
    if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
        ms.entity_handles.retain(|&eh| eh != h);
    }
}

fn attach_scale_context(
    doc: &mut CadDocument,
    ent_h: Handle,
    entries: Vec<(Handle, bool, ObjectContextKind)>,
) {
    let xdict_h = doc.allocate_handle();
    let mgr_h = doc.allocate_handle();
    let scales_h = doc.allocate_handle();

    let mut scales_dict = Dictionary::new();
    scales_dict.handle = scales_h;
    scales_dict.owner = mgr_h;

    for (idx, (scale_h, is_default, kind)) in entries.into_iter().enumerate() {
        let leaf_h = doc.allocate_handle();
        let ctx = ObjectContextData {
            handle: leaf_h,
            owner_handle: scales_h,
            reactors: vec![scales_h],
            xdictionary_handle: None,
            class_version: 4,
            has_file_to_extension_dictionary: true,
            uses_legacy_mleader_context_base: false,
            is_default,
            scale: scale_h,
            kind,
        };
        doc.objects
            .insert(leaf_h, ObjectType::ObjectContextData(Box::new(ctx)));
        scales_dict.add_entry(format!("*A{}", idx + 1), leaf_h);
    }

    doc.objects
        .insert(scales_h, ObjectType::Dictionary(scales_dict));

    let mut mgr_dict = Dictionary::new();
    mgr_dict.handle = mgr_h;
    mgr_dict.owner = xdict_h;
    mgr_dict.add_entry("ACDB_ANNOTATIONSCALES", scales_h);
    doc.objects
        .insert(mgr_h, ObjectType::Dictionary(mgr_dict));

    let mut xdict = Dictionary::new();
    xdict.handle = xdict_h;
    xdict.owner = ent_h;
    xdict.add_entry("AcDbContextDataManager", mgr_h);
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

    doc.get_entity_mut(ent_h)
        .expect("entity exists")
        .common_mut()
        .xdictionary_handle = Some(xdict_h);
}

fn attach_xclip(doc: &mut CadDocument, ins_h: Handle, pts: Vec<Vector2>, inverted: bool) {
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
    root_dic.owner = ins_h;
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
    if let Some(ent) = doc.get_entity_mut(ins_h) {
        ent.common_mut().xdictionary_handle = Some(root_h);
    }
}

fn make_text(value: &str, x: f64, y: f64, height: f64) -> Text {
    let mut t = Text::new();
    t.value = value.to_string();
    t.insertion_point = Vector3::new(x, y, 0.0);
    t.height = height;
    t
}

fn make_mtext(value: &str, x: f64, y: f64, height: f64) -> MText {
    let mut m = MText::new();
    m.value = value.to_string();
    m.insertion_point = Vector3::new(x, y, 0.0);
    m.height = height;
    m
}

fn ensure_paper_layout(doc: &mut CadDocument) -> (String, Handle) {
    for obj in doc.objects.values() {
        if let ObjectType::Layout(ly) = obj {
            if !ly.name.eq_ignore_ascii_case("Model") && !ly.block_record.is_null() {
                return (ly.name.clone(), ly.block_record);
            }
        }
    }
    let ps_h = doc
        .block_records
        .get("*Paper_Space")
        .expect("*Paper_Space exists")
        .handle;
    let ly_h = doc.allocate_handle();
    let mut ly = acadrust::objects::Layout::new("Layout1");
    ly.handle = ly_h;
    ly.block_record = ps_h;
    doc.objects.insert(ly_h, ObjectType::Layout(Box::new(ly)));
    ("Layout1".to_string(), ps_h)
}

#[test]
fn b7_block_annotative_full_mat2d_rotation_and_scale_parity() {
    let mut doc = CadDocument::new();
    let s50_h = doc.allocate_handle();
    let mut s50 = Scale::new("1:50", 1.0, 50.0);
    s50.handle = s50_h;
    doc.objects.insert(s50_h, ObjectType::Scale(s50));
    doc.header.current_annotation_scale = "1:50".to_string();
    assert!(doc.set_drawing_variable("ANNOALLVISIBLE", "0"));

    // Inner block containing a plain text at local (10, 0), height 4.0
    let mut inner_br = BlockRecord::new("INNER_SYM");
    let h_inner_txt = doc
        .add_entity(EntityType::Text(Box::new(make_text("SCALED_ROT", 10.0, 0.0, 4.0))))
        .unwrap();
    remove_from_model_space(&mut doc, h_inner_txt);
    inner_br.entity_handles.push(h_inner_txt);
    doc.block_records.add(inner_br).unwrap();

    // Outer block containing an annotative INSERT of INNER_SYM with 90-deg rotation + 2x scale
    // + location override (20, 30). Previously, inspect_engine degraded block entities to
    // evaluate_entity_annotative_shift (losing rotation and 2x scale completely!).
    let mut outer_br = BlockRecord::new("OUTER_SYM");
    let sub_ins = Insert::new("INNER_SYM", Vector3::new(0.0, 0.0, 0.0));
    let h_sub_ins = doc.add_entity(EntityType::Insert(Box::new(sub_ins))).unwrap();
    remove_from_model_space(&mut doc, h_sub_ins);
    attach_scale_context(
        &mut doc,
        h_sub_ins,
        vec![(
            s50_h,
            true,
            ObjectContextKind::BlkRef {
                insertion: Vector3::new(20.0, 30.0, 0.0),
                rotation: std::f64::consts::FRAC_PI_2,
                scale_factor: Vector3::new(2.0, 2.0, 1.0),
            },
        )],
    );
    outer_br.entity_handles.push(h_sub_ins);
    doc.block_records.add(outer_br).unwrap();

    // Root insert at (100, 200)
    let root_ins = Insert::new("OUTER_SYM", Vector3::new(100.0, 200.0, 0.0));
    doc.add_entity(EntityType::Insert(Box::new(root_ins))).unwrap();

    let inspect = inspect_doc_rs("anno_block.dxf", &doc, ProbeInfo::default(), "Model", false)
        .expect("inspect_doc_rs");
    let scene = scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
        .expect("build_normalized_scene");

    let ins_item = inspect
        .texts
        .iter()
        .find(|t| t.text == "SCALED_ROT")
        .expect("SCALED_ROT must be extracted from nested annotative block");
    let scene_item = scene
        .entities
        .iter()
        .find(|e| e.text.as_deref() == Some("SCALED_ROT"))
        .expect("SCALED_ROT must be in scene_ir");

    // Local (10, 0) -> R(90deg)*S(2,2) -> (0, 20) -> +T(20, 30) -> (20, 50) -> +root(100, 200) = (120, 250)
    assert!(
        (ins_item.x - 120.0).abs() < 1e-6 && (ins_item.y - 250.0).abs() < 1e-6,
        "expected (120, 250) with full 2D affine rotation+scale, got ({}, {})",
        ins_item.x,
        ins_item.y
    );
    assert!(
        (ins_item.height - 8.0).abs() < 1e-6,
        "expected scaled text height 8.0 (4.0 * 2.0), got {}",
        ins_item.height
    );
    assert!(
        (ins_item.x - scene_item.points[0][0]).abs() < 1e-6
            && (ins_item.y - scene_item.points[0][1]).abs() < 1e-6,
        "inspect_engine must match scene_ir exact coordinates"
    );
    assert!(
        (ins_item.height - scene_item.height).abs() < 1e-6,
        "inspect_engine height must match scene_ir height"
    );
}

#[test]
fn b7_paperspace_top_level_annotative_visibility_and_mat2d_parity() {
    let mut doc = CadDocument::new();
    let s50_h = doc.allocate_handle();
    let mut s50 = Scale::new("1:50", 1.0, 50.0);
    s50.handle = s50_h;
    doc.objects.insert(s50_h, ObjectType::Scale(s50));

    let s200_h = doc.allocate_handle();
    let mut s200 = Scale::new("1:200", 1.0, 200.0);
    s200.handle = s200_h;
    doc.objects.insert(s200_h, ObjectType::Scale(s200));

    doc.header.current_annotation_scale = "1:50".to_string();
    assert!(doc.set_drawing_variable("ANNOALLVISIBLE", "0"));

    // Keep ModelSpace non-empty so `auto` selects Model and runs PaperSpace summary discovery.
    doc.add_entity(EntityType::Text(Box::new(make_text("MODEL_ANCHOR", 0.0, 0.0, 5.0))))
        .unwrap();

    let (layout_name, ps_br_h) = ensure_paper_layout(&mut doc);

    // Visible PaperSpace annotative MTEXT (1:50) with position override to (120, 80) + 90-deg rot
    let h_vis = doc
        .add_entity(EntityType::MText(Box::new(make_mtext(
            "PS_VISIBLE_NOTE",
            10.0,
            10.0,
            3.5,
        ))))
        .unwrap();
    remove_from_model_space(&mut doc, h_vis);
    attach_scale_context(
        &mut doc,
        h_vis,
        vec![(
            s50_h,
            true,
            ObjectContextKind::MText(MTextContext {
                attachment: 1,
                x_axis_dir: Vector3::new(0.0, 1.0, 0.0),
                insertion: Vector3::new(120.0, 80.0, 0.0),
                rect_width: 40.0,
                rect_height: 10.0,
                extents_width: 30.0,
                extents_height: 8.0,
                column_type: 0,
                columns: None,
            }),
        )],
    );

    // Hidden PaperSpace annotative MTEXT (only 1:200; must be hidden at 1:50 when ANNOALLVISIBLE=0)
    let h_hid = doc
        .add_entity(EntityType::MText(Box::new(make_mtext(
            "PS_HIDDEN_SCALE_200",
            10.0,
            20.0,
            3.5,
        ))))
        .unwrap();
    remove_from_model_space(&mut doc, h_hid);
    attach_scale_context(
        &mut doc,
        h_hid,
        vec![(
            s200_h,
            true,
            ObjectContextKind::MText(MTextContext {
                attachment: 1,
                x_axis_dir: Vector3::new(1.0, 0.0, 0.0),
                insertion: Vector3::new(10.0, 20.0, 0.0),
                rect_width: 40.0,
                rect_height: 10.0,
                extents_width: 30.0,
                extents_height: 8.0,
                column_type: 0,
                columns: None,
            }),
        )],
    );

    // Attach both entities to PaperSpace block record
    let ps_br = doc
        .block_records
        .iter_mut()
        .find(|br| br.handle == ps_br_h)
        .expect("paper block record");
    ps_br.entity_handles.extend([h_vis, h_hid]);

    // 1. Direct PaperSpace layout inspection
    let ps_out = inspect_doc_rs(
        "anno_paper.dxf",
        &doc,
        ProbeInfo::default(),
        &layout_name,
        false,
    )
    .expect("inspect PaperSpace");
    let vis_item = ps_out
        .texts
        .iter()
        .find(|t| t.text == "PS_VISIBLE_NOTE")
        .expect("PS_VISIBLE_NOTE must be present");
    assert!(
        ps_out.texts.iter().all(|t| t.text != "PS_HIDDEN_SCALE_200"),
        "PS_HIDDEN_SCALE_200 must be filtered by PaperSpace annotative evaluation"
    );
    assert!(
        (vis_item.x - 120.0).abs() < 1e-6 && (vis_item.y - 80.0).abs() < 1e-6,
        "PaperSpace annotative override location (120, 80) must apply, got ({}, {})",
        vis_item.x,
        vis_item.y
    );

    // 2. Hybrid auto mode (collect_paper_layouts_summary -> walk_paper_summary)
    // Verify PaperSpace summary pass runs annotative evaluation: visible note is discovered
    // while hidden 1:200 note is strictly excluded.
    let auto_out =
        inspect_doc_rs("anno_paper.dxf", &doc, ProbeInfo::default(), "auto", false)
            .expect("inspect auto");
    assert_eq!(
        auto_out.paper_layouts_summary.len(),
        1,
        "PaperSpace summary must discover the visible annotative PaperSpace layout"
    );
    let all_ps_note_text: String = auto_out
        .design_notes
        .iter()
        .map(|dn| dn.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !all_ps_note_text.contains("PS_HIDDEN_SCALE_200"),
        "PaperSpace summary pass must filter hidden annotative entities"
    );
}

#[test]
fn b7_multileader_single_source_entity_geom_parity() {
    let mut doc = CadDocument::new();

    // Top-level MText MultiLeader
    let mut top_ml = MultiLeader::default();
    top_ml.content_type = LeaderContentType::MText;
    top_ml.context.has_text_contents = true;
    top_ml.context.text_string = "TOP_CALLOUT".to_string();
    top_ml.context.text_location = Vector3::new(30.0, 40.0, 0.0);
    top_ml.context.text_height = 5.0;
    let mut root = LeaderRoot::default();
    root.connection_point = Vector3::new(25.0, 40.0, 0.0);
    root.direction = Vector3::new(1.0, 0.0, 0.0);
    let mut line = LeaderLine::default();
    line.points = vec![Vector3::new(10.0, 10.0, 0.0), Vector3::new(25.0, 40.0, 0.0)];
    root.lines.push(line);
    top_ml.context.leader_roots.push(root);
    doc.add_entity(EntityType::MultiLeader(Box::new(top_ml)))
        .unwrap();

    // Block-content MultiLeader must NOT emit text
    let mut blk_content_ml = MultiLeader::default();
    blk_content_ml.content_type = LeaderContentType::Block;
    blk_content_ml.context.text_string = "IGNORED_BLOCK_ML".to_string();
    blk_content_ml.context.text_location = Vector3::new(50.0, 50.0, 0.0);
    blk_content_ml.context.text_height = 5.0;
    doc.add_entity(EntityType::MultiLeader(Box::new(blk_content_ml)))
        .unwrap();

    // Nested MultiLeader inside a rotated & scaled block
    let mut ml_br = BlockRecord::new("ML_BLK");
    let mut inner_ml = MultiLeader::default();
    inner_ml.content_type = LeaderContentType::MText;
    inner_ml.context.has_text_contents = true;
    inner_ml.context.text_string = "BLK_CALLOUT".to_string();
    inner_ml.context.text_location = Vector3::new(10.0, 0.0, 0.0);
    inner_ml.context.text_height = 3.0;
    let h_inner_ml = doc
        .add_entity(EntityType::MultiLeader(Box::new(inner_ml)))
        .unwrap();
    remove_from_model_space(&mut doc, h_inner_ml);
    ml_br.entity_handles.push(h_inner_ml);
    doc.block_records.add(ml_br).unwrap();

    let mut ins = Insert::new("ML_BLK", Vector3::new(100.0, 200.0, 0.0));
    ins.set_x_scale(2.0);
    ins.set_y_scale(2.0);
    ins.rotation = std::f64::consts::FRAC_PI_2;
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

    let inspect = inspect_doc_rs("ml.dxf", &doc, ProbeInfo::default(), "Model", false)
        .expect("inspect_doc_rs");
    let scene = scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
        .expect("build_normalized_scene");

    assert!(
        inspect.texts.iter().all(|t| t.text != "IGNORED_BLOCK_ML"),
        "Block-content MultiLeader must not emit text"
    );

    for label in ["TOP_CALLOUT", "BLK_CALLOUT"] {
        let it = inspect
            .texts
            .iter()
            .find(|t| t.text == label)
            .unwrap_or_else(|| panic!("missing {label} in inspect.texts"));
        let se = scene
            .entities
            .iter()
            .find(|e| e.text.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("missing {label} in scene_ir"));
        let content_at = se
            .multileader
            .as_ref()
            .and_then(|ml| ml.content_at)
            .expect("multileader content_at");
        assert!(
            (it.x - content_at[0]).abs() < 1e-6 && (it.y - content_at[1]).abs() < 1e-6,
            "{label}: inspect ({}, {}) != scene_ir ({}, {})",
            it.x,
            it.y,
            content_at[0],
            content_at[1]
        );
        assert!(
            (it.height - se.height).abs() < 1e-6,
            "{label}: inspect height {} != scene_ir height {}",
            it.height,
            se.height
        );
    }
}

#[test]
fn xclip_per_cell_and_insert_attribs_unclipped_autocad_protocol_parity() {
    let mut doc = CadDocument::new();

    let mut br = BlockRecord::new("PANEL_BLK");
    let h_in = doc
        .add_entity(EntityType::Text(Box::new(make_text("INSIDE_CLIP", 10.0, 10.0, 2.0))))
        .unwrap();
    let h_out = doc
        .add_entity(EntityType::Text(Box::new(make_text("OUTSIDE_CLIP", 40.0, 10.0, 2.0))))
        .unwrap();
    remove_from_model_space(&mut doc, h_in);
    remove_from_model_space(&mut doc, h_out);
    br.entity_handles.extend([h_in, h_out]);
    doc.block_records.add(br).unwrap();

    // 2x2 MINSERT with per-cell XCLIP [0..20, 0..20] and an ATTRIB far outside XCLIP at (500, 500)
    let mut ins = Insert::new("PANEL_BLK", Vector3::new(100.0, 100.0, 0.0));
    ins.row_count = 2;
    ins.column_count = 2;
    ins.row_spacing = 100.0;
    ins.column_spacing = 100.0;
    let mut att = AttributeEntity::new("TAG".to_string(), "OUTER_ATTR_UNCLIPPED".to_string());
    att.insertion_point = Vector3::new(500.0, 500.0, 0.0);
    att.height = 3.0;
    ins.attributes.push(att);
    let h_ins = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    attach_xclip(
        &mut doc,
        h_ins,
        vec![Vector2::new(0.0, 0.0), Vector2::new(20.0, 20.0)],
        false,
    );

    let inspect = inspect_doc_rs("xclip.dxf", &doc, ProbeInfo::default(), "Model", false)
        .expect("inspect_doc_rs");
    let scene = scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
        .expect("build_normalized_scene");

    let ins_inside: Vec<_> = inspect
        .texts
        .iter()
        .filter(|t| t.text == "INSIDE_CLIP")
        .collect();
    let scene_inside: Vec<_> = scene
        .entities
        .iter()
        .filter(|e| e.text.as_deref() == Some("INSIDE_CLIP"))
        .collect();
    assert_eq!(ins_inside.len(), 4, "all 4 MINSERT cells must preserve INSIDE_CLIP");
    assert_eq!(ins_inside.len(), scene_inside.len());

    assert!(
        inspect.texts.iter().all(|t| t.text != "OUTSIDE_CLIP"),
        "OUTSIDE_CLIP must be clipped in every MINSERT cell"
    );
    assert!(
        scene
            .entities
            .iter()
            .all(|e| e.text.as_deref() != Some("OUTSIDE_CLIP")),
        "scene_ir must also clip OUTSIDE_CLIP"
    );

    // #1371: each of the 4 cells shows the unclipped ATTRIB at its (100 c, 100 r) offset; cell
    // (0, 0) keeps the stored parent WCS (500, 500). inspect lists texts in reading order (top
    // row first), so match the whole set instead of taking the first hit.
    let inspect_attr: Vec<(f64, f64)> = inspect
        .texts
        .iter()
        .filter(|t| t.text == "OUTER_ATTR_UNCLIPPED")
        .map(|t| (t.x, t.y))
        .collect();
    assert!(
        !inspect_attr.is_empty(),
        "AutoCAD protocol: INSERT.attributes must NOT be clipped by block XCLIP"
    );
    assert!(
        inspect_attr
            .iter()
            .any(|&(x, y)| (x - 500.0).abs() < 1e-6 && (y - 500.0).abs() < 1e-6),
        "cell (0, 0) ATTRIB must stay in parent WCS (500, 500)"
    );
    let expected = [(500.0, 500.0), (500.0, 600.0), (600.0, 500.0), (600.0, 600.0)];
    assert_eq!(inspect_attr.len(), expected.len(), "one ATTRIB per MINSERT cell: {inspect_attr:?}");
    for (ex, ey) in expected {
        assert!(
            inspect_attr
                .iter()
                .any(|&(x, y)| (x - ex).abs() < 1e-6 && (y - ey).abs() < 1e-6),
            "missing ATTRIB at ({ex}, {ey}): {inspect_attr:?}"
        );
    }
    let scene_attr = scene
        .entities
        .iter()
        .filter(|e| e.text.as_deref() == Some("OUTER_ATTR_UNCLIPPED"))
        .count();
    assert_eq!(scene_attr, 4, "scene_ir must show the ATTRIB in all 4 MINSERT cells");
}

#[test]
fn paperspace_viewport_hidden_frame_and_vpfrozen_parity() {
    let mut doc = CadDocument::new();

    let mut border_ly = Layer::new("VP_BORDER_OFF");
    border_ly.flags.frozen = true;
    doc.layers.add(border_ly).unwrap();

    let vp_fz_ly = Layer::new("VP_FZ_LAYER");
    let vp_fz_h = doc.allocate_handle();
    let mut vp_fz_ly = vp_fz_ly;
    vp_fz_ly.handle = vp_fz_h;
    doc.layers.add(vp_fz_ly).unwrap();

    // ModelSpace entities: one inside VP, one outside VP, one on VPFROZEN layer
    doc.add_entity(EntityType::Text(Box::new(make_text("VP_IN_MODEL", 50.0, 50.0, 4.0))))
        .unwrap();
    doc.add_entity(EntityType::Text(Box::new(make_text("VP_OUT_MODEL", 500.0, 500.0, 4.0))))
        .unwrap();
    let mut fz_t = make_text("VP_FROZEN_MODEL", 55.0, 55.0, 4.0);
    fz_t.common.layer = "VP_FZ_LAYER".to_string();
    doc.add_entity(EntityType::Text(Box::new(fz_t))).unwrap();

    let (layout_name, ps_br_h) = ensure_paper_layout(&mut doc);

    // Viewport with 1:1 projection centered at (50, 50), size 100x100, border layer FROZEN
    let mut vp = Viewport::new();
    vp.id = 2;
    vp.common.layer = "VP_BORDER_OFF".to_string();
    vp.center = Vector3::new(50.0, 50.0, 0.0);
    vp.width = 100.0;
    vp.height = 100.0;
    vp.view_center = Vector3::new(50.0, 50.0, 0.0);
    vp.view_height = 100.0;
    vp.dxf_status = Some(1);
    vp.frozen_layers.push(vp_fz_h);
    let h_vp = doc.add_entity(EntityType::Viewport(Box::new(vp))).unwrap();
    remove_from_model_space(&mut doc, h_vp);

    let ps_br = doc
        .block_records
        .iter_mut()
        .find(|br| br.handle == ps_br_h)
        .expect("paper block record");
    ps_br.entity_handles.push(h_vp);

    let out = inspect_doc_rs(
        "vp_parity.dxf",
        &doc,
        ProbeInfo::default(),
        &layout_name,
        false,
    )
    .expect("inspect PaperSpace viewport");

    assert!(
        out.texts.iter().any(|t| t.text == "VP_IN_MODEL"),
        "AutoCAD V6-06: hidden viewport border layer must still project ModelSpace contents"
    );
    assert!(
        out.texts.iter().all(|t| t.text != "VP_OUT_MODEL"),
        "ModelSpace text outside viewport window must be clipped"
    );
    assert!(
        out.texts.iter().all(|t| t.text != "VP_FROZEN_MODEL"),
        "ModelSpace text on VPFROZEN layer must be excluded in this viewport"
    );
}

#[test]
fn block_cycle_layer0_color_inheritance_and_draw_order_parity() {
    use acadrust::objects::SortEntitiesTable;
    use acadrust::Color;

    let mut doc = CadDocument::new();
    let mut wall_ly = Layer::new("A-WALL");
    wall_ly.color = Color::Index(3);
    doc.layers.add(wall_ly).unwrap();

    // Mutual cycle A -> B -> A must terminate cleanly without panic/hang, while still
    // extracting valid text inside both blocks with proper Layer "0" & ByBlock/ByLayer color.
    let mut br_a = BlockRecord::new("CYC_A");
    let br_a_h = doc.allocate_handle();
    br_a.handle = br_a_h;
    let mut ta = make_text("TEXT_A", 1.0, 2.0, 3.0);
    ta.common.layer = "0".to_string();
    ta.common.color = Color::ByBlock;
    let h_ta = doc.add_entity(EntityType::Text(Box::new(ta))).unwrap();
    remove_from_model_space(&mut doc, h_ta);

    let ins_b = Insert::new("CYC_B", Vector3::new(10.0, 0.0, 0.0));
    let h_ins_b = doc.add_entity(EntityType::Insert(Box::new(ins_b))).unwrap();
    remove_from_model_space(&mut doc, h_ins_b);
    br_a.entity_handles.extend([h_ta, h_ins_b]);
    doc.block_records.add(br_a).unwrap();

    let mut br_b = BlockRecord::new("CYC_B");
    let mut tb = make_text("TEXT_B", 4.0, 5.0, 3.0);
    tb.common.layer = "0".to_string();
    tb.common.color = Color::ByLayer;
    let h_tb = doc.add_entity(EntityType::Text(Box::new(tb))).unwrap();
    remove_from_model_space(&mut doc, h_tb);

    let ins_a_back = Insert::new("CYC_A", Vector3::new(5.0, 0.0, 0.0));
    let h_ins_a_back = doc.add_entity(EntityType::Insert(Box::new(ins_a_back))).unwrap();
    remove_from_model_space(&mut doc, h_ins_a_back);
    br_b.entity_handles.extend([h_tb, h_ins_a_back]);
    doc.block_records.add(br_b).unwrap();

    // Attach SORTENTSTABLE on CYC_A to verify SceneWalker respects DRAWORDER
    let st_h = doc.allocate_handle();
    let mut st = SortEntitiesTable::for_block(br_a_h);
    st.handle = st_h;
    st.add_entry(h_ins_b, Handle::new(1));
    st.add_entry(h_ta, Handle::new(2));
    doc.objects.insert(st_h, ObjectType::SortEntitiesTable(st));

    let mut root = Insert::new("CYC_A", Vector3::new(100.0, 200.0, 0.0));
    root.common.layer = "A-WALL".to_string();
    root.common.color = Color::Index(5);
    doc.add_entity(EntityType::Insert(Box::new(root))).unwrap();

    let inspect = inspect_doc_rs("cycle.dxf", &doc, ProbeInfo::default(), "Model", false)
        .expect("inspect cycle doc");
    assert!(
        inspect.cycle_refs_count >= 1,
        "cycle_refs_count must record A->B->A cycle"
    );

    let item_a = inspect
        .texts
        .iter()
        .find(|t| t.text == "TEXT_A")
        .expect("TEXT_A extracted");
    assert_eq!(item_a.layer, "A-WALL", "Layer 0 must inherit parent INSERT layer");
    assert_eq!(item_a.aci, 5, "ByBlock must inherit parent INSERT color 5");
    assert!((item_a.x - 101.0).abs() < 1e-6 && (item_a.y - 202.0).abs() < 1e-6);

    let item_b = inspect
        .texts
        .iter()
        .find(|t| t.text == "TEXT_B")
        .expect("TEXT_B extracted");
    assert_eq!(item_b.layer, "A-WALL", "Nested Layer 0 must inherit A-WALL");
    assert_eq!(item_b.aci, 3, "ByLayer must resolve inherited A-WALL color 3");
    assert!((item_b.x - 114.0).abs() < 1e-6 && (item_b.y - 205.0).abs() < 1e-6);
}

/// #1057: under a nonuniform INSERT, inspect must report the glyph height measured on the
/// transformed baseline normal, the same value scene IR reports, not the mean column scale.
#[test]
fn nonuniform_insert_text_height_follows_baseline_normal_parity() {
    use acadrust::entities::AttributeDefinition;
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

    for (sx, sy) in [(2.0_f64, 0.5_f64), (-2.0, 0.5), (3.0, 3.0)] {
        let mut doc = CadDocument::new();

        let mut inner_br = BlockRecord::new("NU_INNER");
        let h_line = doc
            .add_entity(EntityType::Text(Box::new(make_text("inner_anchor", 0.0, -60.0, 1.0))))
            .unwrap();
        remove_from_model_space(&mut doc, h_line);
        inner_br.entity_handles.push(h_line);
        doc.block_records.add(inner_br).unwrap();

        let mut outer_br = BlockRecord::new("NU_OUTER");
        for (value, angle, y) in [
            ("nu_flat", 0.0, 0.0),
            ("nu_vertical", FRAC_PI_2, -20.0),
            ("nu_diagonal", FRAC_PI_4, -40.0),
        ] {
            let mut t = make_text(value, 0.0, y, 2.5);
            t.rotation = angle;
            let h = doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
            remove_from_model_space(&mut doc, h);
            outer_br.entity_handles.push(h);
        }
        let h_m = doc
            .add_entity(EntityType::MText(Box::new(make_mtext("nu_multi", 0.0, 10.0, 2.5))))
            .unwrap();
        remove_from_model_space(&mut doc, h_m);
        outer_br.entity_handles.push(h_m);
        // Rotated MTEXT goes through the fallible bounds path merged from main (#1107);
        // its height must still come from the baseline normal, not the mean scale.
        let mut m_rot = make_mtext("nu_multi_vertical", 0.0, 30.0, 2.5);
        m_rot.rotation = FRAC_PI_2;
        let h_m_rot = doc.add_entity(EntityType::MText(Box::new(m_rot))).unwrap();
        remove_from_model_space(&mut doc, h_m_rot);
        outer_br.entity_handles.push(h_m_rot);

        let mut def = AttributeDefinition::default();
        def.tag = "NU_LABEL".into();
        def.default_value = "nu_constant".into();
        def.flags.constant = true;
        def.height = 2.5;
        def.rotation = FRAC_PI_2;
        let h_def = doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap();
        remove_from_model_space(&mut doc, h_def);
        outer_br.entity_handles.push(h_def);

        let mut nested = Insert::new("NU_INNER", Vector3::new(0.0, 20.0, 0.0));
        let mut att = AttributeEntity::new("NU_CODE".to_string(), "nu_nested".to_string());
        att.insertion_point = Vector3::new(0.0, 20.0, 0.0);
        att.height = 2.5;
        nested.attributes.push(att);
        let h_nested = doc.add_entity(EntityType::Insert(Box::new(nested))).unwrap();
        remove_from_model_space(&mut doc, h_nested);
        outer_br.entity_handles.push(h_nested);
        doc.block_records.add(outer_br).unwrap();

        let mut root = Insert::new("NU_OUTER", Vector3::new(100.0, 50.0, 0.0));
        root.set_x_scale(sx);
        root.set_y_scale(sy);
        root.rotation = 0.3;
        doc.add_entity(EntityType::Insert(Box::new(root))).unwrap();

        let inspect = inspect_doc_rs("nonuniform.dxf", &doc, ProbeInfo::default(), "Model", false)
            .expect("inspect_doc_rs");
        let scene = scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("build_normalized_scene");

        let diagonal = (sx * sy).abs() * 2.0_f64.sqrt() / sx.hypot(sy);
        let mean = 0.5 * (sx.abs() + sy.abs());
        for (label, scale) in [
            ("nu_flat", sy.abs()),
            ("nu_vertical", sx.abs()),
            ("nu_diagonal", diagonal),
            ("nu_multi", sy.abs()),
            ("nu_multi_vertical", sx.abs()),
            ("nu_constant", sx.abs()),
            ("nu_nested", sy.abs()),
        ] {
            let expected = scale * 2.5;
            let it = inspect
                .texts
                .iter()
                .find(|t| t.text == label)
                .unwrap_or_else(|| panic!("inspect missing {label} ({sx}, {sy})"));
            let se = scene
                .entities
                .iter()
                .find(|e| e.text.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("scene_ir missing {label} ({sx}, {sy})"));
            assert!(
                (it.height - expected).abs() < 1e-9,
                "{label} ({sx}, {sy}): inspect expected {expected}, got {}",
                it.height
            );
            assert!(
                (it.height - se.height).abs() < 1e-9,
                "{label} ({sx}, {sy}): inspect {} != scene_ir {}",
                it.height,
                se.height
            );
            // Negative control: the old mean-scale value only survives a uniform INSERT.
            let old = 2.5 * mean;
            if (sx.abs() - sy.abs()).abs() > 1e-12 {
                assert!(
                    (it.height - old).abs() > 1e-3,
                    "{label} ({sx}, {sy}): inspect still reports mean-scale height {old}"
                );
            } else {
                assert!((it.height - old).abs() < 1e-9, "{label}: uniform control");
            }
        }
    }
}
