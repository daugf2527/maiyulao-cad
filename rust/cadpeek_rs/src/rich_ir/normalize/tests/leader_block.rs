use super::*;
use acadrust::entities::{AttributeDefinition, BlockAttribute, Line, MultiLeader};
use acadrust::tables::BlockRecord;

fn draw(doc: &CadDocument, ml: MultiLeader, labels_only: bool) -> Vec<RichPrimitive> {
    let mut ctx = test_context(doc);
    ctx.text_only = labels_only;
    let mut stack = Vec::new();
    ctx.visit_entity(
        &EntityType::MultiLeader(Box::new(ml)),
        WalkCtx {
            mat: &Mat4::translation(100., 200., 0.),
            parent_color: ResolvedColor::Aci(7),
            parent_lt: "continuous",
            parent_layer: "0",
            clip_id: Some(3),
            depth: 1,
        },
        &mut stack,
    );
    assert!(stack.is_empty());
    ctx.primitives
}

#[test]
fn multileader_block_uses_the_parent_transform_and_the_attdef_handle() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("BUBBLE");
    block.handle = doc.allocate_handle();
    let mut ml = MultiLeader::new();
    ml.set_block_content(block.handle, Vector3::new(10., 20., 0.));
    ml.context.block_content_scale = Vector3::new(2., 3., 1.);
    ml.context.block_rotation = std::f64::consts::FRAC_PI_2;
    let line = Line::from_coords(0., 0., 0., 3., 0., 0.);
    block
        .entity_handles
        .push(doc.add_entity(EntityType::Line(line)).unwrap());
    for (mut def, value) in [
        (AttributeDefinition::simple("NUMBER"), Some("T42")),
        (
            AttributeDefinition::invisible("HIDDEN", "SECRET"),
            Some("HIDE"),
        ),
        (AttributeDefinition::constant("UNIT", "A"), None),
    ] {
        def.insertion_point = Vector3::new(1., 2., 0.);
        let h = doc
            .add_entity(EntityType::AttributeDefinition(Box::new(def)))
            .unwrap();
        block.entity_handles.push(h);
        if let Some(text) = value {
            let mut attr = BlockAttribute::new(text);
            attr.attribute_definition_handle = Some(h);
            ml.block_attributes.insert(0, attr);
        }
    }
    doc.block_records.add(block).unwrap();

    for labels_only in [true, false] {
        let primitives = draw(&doc, ml.clone(), labels_only);
        let mut labels = Vec::new();
        let mut lines = Vec::new();
        for primitive in &primitives {
            match primitive {
                RichPrimitive::PositionedText(label) => {
                    assert_eq!(label.clip_id, Some(3));
                    labels.push((label.text.as_str(), label.anchor_world));
                }
                RichPrimitive::StrokePolyline { pts, clip_id, .. } => {
                    assert_eq!(*clip_id, Some(3));
                    lines.push(pts.clone());
                }
                _ => {}
            }
        }
        if labels_only {
            // The generic ATTDEF text-only filter is separate from the instance override.
            assert_eq!(labels.iter().filter(|(s, _)| *s == "T42").count(), 1);
            assert!(!labels.iter().any(|(s, _)| *s == "HIDE"));
            assert!(lines.is_empty());
        } else {
            assert_eq!(labels, [("T42", [104., 222.]), ("A", [104., 222.])]);
            assert_eq!(lines, [vec![[110., 220.], [110., 226.]]]);
        }
    }
}

#[test]
fn multileader_block_keeps_its_wcs_anchor_with_a_reversed_normal() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("TAG");
    block.base_point = Vector3::new(3., 4., 0.);
    block.handle = doc.allocate_handle();
    let mut ml = MultiLeader::new();
    ml.set_block_content(block.handle, Vector3::new(10., 20., 0.));
    // A producer may store only the entity-level block handle (group 344).
    ml.context.block_content_handle = None;
    ml.context.block_content_normal = Vector3::new(0., 0., -1.);
    let mut def = AttributeDefinition::constant("ID", "R");
    def.insertion_point = Vector3::new(5., 5., 0.);
    block.entity_handles.push(
        doc.add_entity(EntityType::AttributeDefinition(Box::new(def)))
            .unwrap(),
    );
    doc.block_records.add(block).unwrap();
    // A sparse automatic frame must contain the placed definition, not just its anchor.
    let boxes = HashMap::from([("TAG".to_owned(), (1., 1., 5., 7.))]);
    let bounds = crate::geometry_core::entity_bbox_rotated_indexed(
        &doc,
        &EntityType::MultiLeader(Box::new(ml.clone())),
        &boxes,
        None,
        1.,
        0.,
        false,
    );
    assert_eq!(bounds, Some((8., 17., 12., 23.)));
    let primitives = draw(&doc, ml, false);
    assert!(
        matches!(&primitives[..], [RichPrimitive::PositionedText(label)]
        if label.anchor_world == [108., 221.])
    );
}

#[test]
fn multileader_frame_includes_instance_values_outside_the_symbol() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    block.base_point = Vector3::new(3., 4., 0.);
    let mut ml = MultiLeader::new();
    ml.set_block_content(block.handle, Vector3::new(10., 20., 0.));
    ml.context.block_content_scale = Vector3::new(2., 3., 1.);
    ml.context.block_rotation = std::f64::consts::FRAC_PI_2;
    for (mut def, x) in [
        (AttributeDefinition::simple("ID"), 21.),
        (AttributeDefinition::invisible("HIDDEN", "IGNORE"), 1000.),
    ] {
        def.insertion_point = Vector3::new(x, 4., 0.);
        def.height = 1.5;
        let h = doc
            .add_entity(EntityType::AttributeDefinition(Box::new(def)))
            .unwrap();
        block.entity_handles.push(h);
        let mut attr = BlockAttribute::new("T42");
        attr.attribute_definition_handle = Some(h);
        ml.block_attributes.push(attr);
    }
    doc.block_records.add(block).unwrap();
    let e = EntityType::MultiLeader(Box::new(ml));
    for boxes in [
        HashMap::new(),
        HashMap::from([("TAG".to_owned(), (0., 0., 6., 8.))]),
    ] {
        let bb = crate::geometry_core::entity_bbox_rotated_indexed(
            &doc, &e, &boxes, None, 1., 0., false,
        )
        .unwrap();
        // (21 - 3) * 2 projects above the anchor, then the value extends beyond that.
        assert!(bb.3 > 56. && bb.3 < 100., "{bb:?}");
        if !boxes.is_empty() {
            assert!(bb.0 <= -2. && bb.2 >= 22., "{bb:?}");
        }
    }
}

/// Labels and strokes of one draw, so variants can be compared exactly.
fn labels_and_lines(primitives: &[RichPrimitive]) -> (Vec<(String, [f64; 2])>, Vec<Vec<[f64; 2]>>) {
    let mut labels = Vec::new();
    let mut lines = Vec::new();
    for primitive in primitives {
        match primitive {
            RichPrimitive::PositionedText(label) => {
                labels.push((label.text.clone(), label.anchor_world))
            }
            RichPrimitive::StrokePolyline { pts, .. } => lines.push(pts.clone()),
            _ => {}
        }
    }
    (labels, lines)
}

fn frame(doc: &CadDocument, ml: &MultiLeader, boxes: &HashMap<String, (f64, f64, f64, f64)>) -> Option<(f64, f64, f64, f64)> {
    crate::geometry_core::entity_bbox_rotated_indexed(
        doc,
        &EntityType::MultiLeader(Box::new(ml.clone())),
        boxes,
        None,
        1.,
        0.,
        false,
    )
}

fn assert_box(actual: Option<(f64, f64, f64, f64)>, expected: (f64, f64, f64, f64)) {
    let a = actual.expect("frame");
    let close = |x: f64, y: f64| (x - y).abs() <= 1e-9 * y.abs().max(1.);
    assert!(
        close(a.0, expected.0) && close(a.1, expected.1) && close(a.2, expected.2) && close(a.3, expected.3),
        "{a:?} != {expected:?}"
    );
}

/// One shown and one hidden instance value, both outside the symbol's cached box.
fn tagged_leader(doc: &mut CadDocument, hidden_value: &str) -> MultiLeader {
    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    let mut ml = MultiLeader::new();
    ml.set_block_content(block.handle, Vector3::new(10., 20., 0.));
    for (mut def, x, value) in [
        (AttributeDefinition::simple("ID"), 21., "T42"),
        (AttributeDefinition::invisible("HIDDEN", "IGNORE"), 1000., hidden_value),
    ] {
        def.insertion_point = Vector3::new(x, 4., 0.);
        def.height = 1.5;
        let h = doc
            .add_entity(EntityType::AttributeDefinition(Box::new(def)))
            .expect("add ATTDEF");
        block.entity_handles.push(h);
        let mut attr = BlockAttribute::new(value);
        attr.attribute_definition_handle = Some(h);
        ml.block_attributes.push(attr);
    }
    doc.block_records.add(block).expect("add block");
    ml
}

#[test]
fn multileader_block_values_follow_attmode_in_frame_and_render() {
    let wf = AttributeDefinition::simple("ID").width_factor;
    let w = |s: &str| cad_kernel::mtext::estimate_cad_text_width(s, 1.5, wf).max(1.5 * 0.25);
    let boxes = HashMap::from([("TAG".to_owned(), (0., 0., 6., 8.))]);
    for (mode, shown, right) in [
        // ATTMODE 0 hides every value, 1 honors the definition flag, 2 shows hidden ones too.
        (0, &[][..], 16.),
        (1, &["T42"][..], 31. + w("T42")),
        (2, &["T42", "HIDE"][..], 1010. + w("HIDE")),
    ] {
        let mut doc = CadDocument::new();
        doc.header.attribute_visibility = mode;
        let ml = tagged_leader(&mut doc, "HIDE");
        // Values sit at y 24..25.5, inside the symbol box (world y 20..28).
        assert_box(frame(&doc, &ml, &boxes), (10., 20., right, 28.));
        if shown.is_empty() {
            // No cached symbol box and nothing shown: nothing to frame.
            assert_eq!(frame(&doc, &ml, &HashMap::new()), None, "ATTMODE {mode}");
        }
        let (labels, _) = labels_and_lines(&draw(&doc, ml, false));
        let texts: Vec<&str> = labels.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(texts, shown, "ATTMODE {mode}");
    }
}

#[test]
fn multileader_block_placement_validates_group_47_matrix() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("BUBBLE");
    block.handle = doc.allocate_handle();
    block.base_point = Vector3::new(3., 4., 0.);
    let mut ml = MultiLeader::new();
    ml.set_block_content(block.handle, Vector3::new(10., 20., 0.));
    ml.context.block_content_scale = Vector3::new(2., 3., 1.);
    ml.context.block_rotation = std::f64::consts::FRAC_PI_2;
    block.entity_handles.push(
        doc.add_entity(EntityType::Line(Line::from_coords(3., 4., 0., 6., 4., 0.)))
            .unwrap(),
    );
    let mut def = AttributeDefinition::simple("NUMBER");
    def.insertion_point = Vector3::new(4., 6., 0.);
    let h = doc
        .add_entity(EntityType::AttributeDefinition(Box::new(def)))
        .unwrap();
    block.entity_handles.push(h);
    let mut attr = BlockAttribute::new("T42");
    attr.attribute_definition_handle = Some(h);
    ml.block_attributes.push(attr);
    doc.block_records.add(block).unwrap();
    let boxes = HashMap::from([("BUBBLE".to_owned(), (3., 4., 6., 4.))]);

    // Group 47 per the MLEADER DXF reference: unset (all-zero), identity, and the exact
    // placement composed from groups 14/15/16/46 (with or without `-base`, row- or
    // column-major) agree with those groups without moving or scaling the block twice.
    // Contradicting non-identity matrices (e.g. stale translation or extra shear) fail loudly
    // with `UnsupportedBlockTransform` instead of silently drawing at the wrong position.
    let p = ml.context.block_content_location;
    let composed = Mat4::translation(p.x, p.y, p.z)
        .mul(&Mat4::rotation_z(ml.context.block_rotation))
        .mul(&Mat4::scale(2., 3., 1.))
        .0;
    let full = Mat4::translation(p.x, p.y, p.z)
        .mul(&Mat4::rotation_z(ml.context.block_rotation))
        .mul(&Mat4::scale(2., 3., 1.))
        .mul(&Mat4::translation(-3., -4., 0.))
        .0;
    let transposed: [f64; 16] = std::array::from_fn(|i| full[(i % 4) * 4 + i / 4]);
    let identity: [f64; 16] = std::array::from_fn(|i| if i % 5 == 0 { 1. } else { 0. });
    let zeros = [0.0; 16];
    let mut stale = identity;
    stale[3] = 999.;
    stale[7] = -999.;
    let mut shear = composed;
    shear[1] = 0.5;
    let mut nonfinite = identity;
    nonfinite[0] = f64::NAN;

    let mut baseline = ml.clone();
    baseline.context.transform_matrix = identity;
    let expected_frame = frame(&doc, &baseline, &boxes);
    let expected_draw = labels_and_lines(&draw(&doc, baseline, false));
    // (3, 4) is the base point: the line starts at the WCS anchor and runs along +Y.
    assert_eq!(expected_draw.1, [vec![[110., 220.], [110., 226.]]]);
    assert_eq!(expected_draw.0, [("T42".to_owned(), [104., 222.])]);
    for matrix in [zeros, composed, full, transposed] {
        let mut variant = ml.clone();
        variant.context.transform_matrix = matrix;
        assert_eq!(frame(&doc, &variant, &boxes), expected_frame, "{matrix:?}");
        assert_eq!(labels_and_lines(&draw(&doc, variant, false)), expected_draw, "{matrix:?}");
    }
    for (matrix, expected_issue) in [
        (stale, crate::entity_geom::leader::BlockContentIssue::UnsupportedBlockTransform),
        (shear, crate::entity_geom::leader::BlockContentIssue::UnsupportedBlockTransform),
        (nonfinite, crate::entity_geom::leader::BlockContentIssue::NonFinitePlacement),
    ] {
        let mut variant = ml.clone();
        variant.context.transform_matrix = matrix;
        assert_eq!(
            crate::entity_geom::leader::block_content_placement(&doc, &variant).err(),
            Some(expected_issue),
            "{matrix:?}"
        );
        let (labels, lines) = labels_and_lines(&draw(&doc, variant, false));
        assert!(labels.is_empty(), "{labels:?}");
        assert!(lines.is_empty(), "{lines:?}");
    }
}

#[test]
fn multileader_block_values_never_reach_a_nested_insert() {
    let mut doc = CadDocument::new();
    let mut inner = BlockRecord::new("INNER");
    inner.handle = doc.allocate_handle();
    let mut inner_def = AttributeDefinition::simple("INNER");
    inner_def.insertion_point = Vector3::new(1000., 0., 0.);
    inner_def.height = 1.;
    let inner_h = doc
        .add_entity(EntityType::AttributeDefinition(Box::new(inner_def)))
        .unwrap();
    inner.entity_handles.push(inner_h);
    doc.block_records.add(inner).unwrap();

    let mut outer = BlockRecord::new("OUTER");
    outer.handle = doc.allocate_handle();
    let mut ins = acadrust::entities::Insert::new("INNER", Vector3::ZERO);
    let mut own = acadrust::entities::AttributeEntity::new("INNER".into(), "OWN".into());
    own.insertion_point = Vector3::new(2., 0., 0.);
    own.height = 1.;
    ins.attributes.push(own);
    outer
        .entity_handles
        .push(doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap());
    let mut ml = MultiLeader::new();
    ml.set_block_content(outer.handle, Vector3::new(10., 20., 0.));
    doc.block_records.add(outer).unwrap();
    // An override that names the nested definition is not an override of this block.
    let mut attr = BlockAttribute::new("WRONG");
    attr.attribute_definition_handle = Some(inner_h);
    ml.block_attributes.push(attr);

    let (labels, _) = labels_and_lines(&draw(&doc, ml.clone(), false));
    assert_eq!(labels, [("OWN".to_owned(), [112., 220.])]);
    let boxes = HashMap::from([("OUTER".to_owned(), (2., 0., 4., 1.))]);
    assert_box(frame(&doc, &ml, &boxes), (12., 20., 14., 21.));
}

#[test]
fn multileader_block_frame_holds_leader_lines_but_not_the_bare_anchor() {
    use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    let handle = block.handle;
    doc.block_records.add(block).unwrap();
    let mut ml = MultiLeader::new();
    ml.set_block_content(handle, Vector3::new(10., 20., 0.));
    let boxes = HashMap::from([("TAG".to_owned(), (2., 2., 4., 4.))]);

    // The anchor (10, 20) is only where the base point lands, outside the drawn symbol.
    assert_box(frame(&doc, &ml, &boxes), (12., 22., 14., 24.));

    // Leader lines and the landing still count, reaching beyond the symbol.
    let mut line = LeaderLine::new(0);
    line.points = vec![Vector3::new(-5., 1., 0.)];
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(8., 21., 0.);
    root.direction = Vector3::new(1., 0., 0.);
    root.landing_distance = 2.;
    root.lines = vec![line];
    let mut with_leader = ml.clone();
    with_leader.context.leader_roots = vec![root];
    assert_box(frame(&doc, &with_leader, &boxes), (-5., 1., 14., 24.));

    // A block that does not resolve keeps the anchor as its only stand-in.
    let mut unresolved = ml;
    unresolved.context.block_content_handle = Some(doc.allocate_handle());
    unresolved.block_content_handle = None;
    assert_box(frame(&doc, &unresolved, &boxes), (10., 20., 10., 20.));
}

#[test]
fn multileader_block_keeps_an_overlong_instance_value_whole() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    let mut ml = MultiLeader::new();
    ml.set_block_content(block.handle, Vector3::new(10., 20., 0.));
    let mut def = AttributeDefinition::simple("ID");
    def.height = 2.;
    let width_factor = def.width_factor;
    let h = doc
        .add_entity(EntityType::AttributeDefinition(Box::new(def)))
        .unwrap();
    block.entity_handles.push(h);
    doc.block_records.add(block).unwrap();
    // Far beyond the 255-byte DXF string chunk and any symbol it is drawn on.
    let value = "8".repeat(5000);
    let mut attr = BlockAttribute::new(&value);
    attr.attribute_definition_handle = Some(h);
    ml.block_attributes.push(attr);

    let width = cad_kernel::mtext::estimate_cad_text_width(&value, 2., width_factor);
    assert!(width > 1000.);
    assert_box(frame(&doc, &ml, &HashMap::new()), (10., 20., 10. + width, 22.));
    let (labels, _) = labels_and_lines(&draw(&doc, ml, false));
    assert_eq!(labels, [(value, [110., 220.])]);
}

/// TAG draws a symbol from (2, 2) to (4, 4) and one instance value beyond it.
fn valued_leader(doc: &mut CadDocument, value_layer: &str) -> MultiLeader {
    let mut tag = BlockRecord::new("TAG");
    tag.handle = doc.allocate_handle();
    tag.entity_handles.push(
        doc.add_entity(EntityType::Line(Line::from_coords(2., 2., 0., 4., 4., 0.)))
            .expect("add symbol"),
    );
    let mut def = AttributeDefinition::simple("ID");
    def.insertion_point = Vector3::new(21., 4., 0.);
    def.height = 1.5;
    def.common.layer = value_layer.to_string();
    let h = doc
        .add_entity(EntityType::AttributeDefinition(Box::new(def)))
        .expect("add ATTDEF");
    tag.entity_handles.push(h);
    let mut ml = MultiLeader::new();
    ml.set_block_content(tag.handle, Vector3::new(10., 20., 0.));
    let mut attr = BlockAttribute::new("T42");
    attr.attribute_definition_handle = Some(h);
    ml.block_attributes.push(attr);
    doc.block_records.add(tag).expect("add block");
    ml
}

#[test]
fn multileader_block_frame_is_the_same_inside_an_insert() {
    let mut doc = CadDocument::new();
    let ml = valued_leader(&mut doc, "0");
    let mut host = BlockRecord::new("HOST");
    host.handle = doc.allocate_handle();
    host.entity_handles.push(
        doc.add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
            .expect("add leader"),
    );
    doc.block_records.add(host).expect("add host");
    let boxes = crate::geometry_core::compute_block_bboxes(&doc, &HashMap::new());

    // At the top level the frame is the symbol plus its value (y 24..25.5), never the
    // anchor (10, 20).
    let wf = AttributeDefinition::simple("ID").width_factor;
    let w = cad_kernel::mtext::estimate_cad_text_width("T42", 1.5, wf).max(1.5 * 0.25);
    let top = frame(&doc, &ml, &boxes).expect("top-level frame");
    assert_box(Some(top), (12., 22., 31. + w, 25.5));

    // A leader measured on its own walks its block exactly like the cached frame.
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
    let alone = crate::geometry_core::entity_raw_bbox_2d_in_doc(
        &EntityType::MultiLeader(Box::new(ml.clone())),
        crate::geometry_core::TextSource { doc: &doc, decode: &decode },
    )
    .expect("complete");
    assert_box(alone, top);

    // Placed again by an INSERT, the drawn block and its value stay inside the frame,
    // and the bare anchor still stays out of it.
    let ins = acadrust::entities::Insert::new("HOST", Vector3::new(100., 0., 0.));
    let nested = crate::geometry_core::entity_bbox_rotated_indexed(
        &doc,
        &EntityType::Insert(Box::new(ins)),
        &boxes,
        None,
        1.,
        0.,
        false,
    );
    assert_box(nested, (top.0 + 100., top.1, top.2 + 100., top.3));
}

#[test]
fn multileader_block_values_read_the_viewport_layer_states() {
    let mut doc = CadDocument::new();
    let mut notes = acadrust::tables::Layer::new("NOTES");
    notes.handle = doc.allocate_handle();
    doc.layers.add(notes).expect("add layer");
    let ml = valued_leader(&mut doc, "NOTES");
    let boxes = HashMap::from([("TAG".to_owned(), (2., 2., 4., 4.))]);
    let e = EntityType::MultiLeader(Box::new(ml));
    let measure = |states: Option<&HashMap<String, crate::LayerState>>| {
        crate::geometry_core::entity_bbox_rotated_indexed_with_layers(
            &doc, &e, &boxes, states, None, 1., 0., false,
        )
    };
    let mut states = crate::build_layer_states(&doc);
    // The document shows NOTES, so the value is framed.
    assert!(measure(Some(&states)).expect("frame").2 > 31.);
    assert!(measure(None).expect("frame").2 > 31.);
    // A viewport that freezes NOTES hides the value from the render walk; the frame follows.
    for state in states.values_mut() {
        if state.canonical_name.eq_ignore_ascii_case("NOTES") {
            state.visible = false;
        }
    }
    assert_box(measure(Some(&states)), (12., 22., 14., 24.));
}

/// HOST holds one TAG leader at (10, 20). TAG draws its symbol on layer 0, and a stroke to
/// (60, 4) and its value on NOTES.
fn hosted_notes_leader() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut notes = acadrust::tables::Layer::new("NOTES");
    notes.handle = doc.allocate_handle();
    doc.layers.add(notes).expect("add layer");
    let ml = valued_leader(&mut doc, "NOTES");
    let mut far = Line::from_coords(2., 2., 0., 60., 4., 0.);
    far.common.layer = "NOTES".into();
    let far = doc.add_entity(EntityType::Line(far)).expect("add stroke");
    doc.block_records.get_mut("TAG").expect("TAG").entity_handles.push(far);
    let mut host = BlockRecord::new("HOST");
    host.handle = doc.allocate_handle();
    host.entity_handles.push(
        doc.add_entity(EntityType::MultiLeader(Box::new(ml)))
            .expect("add leader"),
    );
    doc.block_records.add(host).expect("add host");
    doc
}

#[test]
fn multileader_block_inside_an_insert_reads_the_viewport_layer_states() {
    let doc = hosted_notes_leader();
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
    let leaf = crate::geometry_core::BlockLeafBounds { decode: &decode, shown: None };
    let ins = acadrust::entities::Insert::new("HOST", Vector3::new(100., 0., 0.));
    let expanded = |states: &HashMap<String, crate::LayerState>| {
        let mut out = Vec::new();
        crate::geometry_core::expand_insert_boxes_rec(
            &doc,
            &leaf,
            &ins,
            states,
            "",
            cad_kernel::KernelMat2D::identity(),
            1.,
            0.,
            false,
            0,
            &mut Vec::new(),
            &mut out,
        );
        out.into_iter()
            .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
    };
    let mut states = crate::build_layer_states(&doc);
    // The document shows NOTES: the stroke (to x 170) and the value are framed.
    let shown = expanded(&states).expect("frame");
    assert_box(Some(shown), (112., 22., 170., 25.5));
    // A viewport that freezes NOTES hides the stroke and the value from the render walk, so
    // the smart frame of the insert keeps only the symbol on layer 0.
    for state in states.values_mut() {
        if state.canonical_name.eq_ignore_ascii_case("NOTES") {
            state.visible = false;
        }
    }
    assert_box(expanded(&states), (112., 22., 114., 24.));
}

#[test]
fn multileader_block_in_its_own_block_stops_at_the_cycle() {
    let mut doc = CadDocument::new();
    let mut looped = BlockRecord::new("LOOP");
    looped.handle = doc.allocate_handle();
    looped.entity_handles.push(
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1., 1., 0.)))
            .expect("add line"),
    );
    let mut ml = MultiLeader::new();
    ml.set_block_content(looped.handle, Vector3::ZERO);
    looped.entity_handles.push(
        doc.add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
            .expect("add leader"),
    );
    doc.block_records.add(looped).expect("add block");

    let boxes = crate::geometry_core::compute_block_bboxes(&doc, &HashMap::new());
    assert_eq!(boxes.get("LOOP"), Some(&(0., 0., 1., 1.)));
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
    let alone = crate::geometry_core::entity_raw_bbox_2d_in_doc(
        &EntityType::MultiLeader(Box::new(ml)),
        crate::geometry_core::TextSource { doc: &doc, decode: &decode },
    )
    .expect("complete");
    assert_box(alone, (0., 0., 1., 1.));
}

#[test]
fn multileader_block_issues_leave_the_leader_drawn() {
    use crate::entity_geom::leader::{block_content_placement, BlockContentIssue};
    use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
    let mut doc = CadDocument::new();
    let mut ml = valued_leader(&mut doc, "0");
    let mut line = LeaderLine::new(0);
    line.points = vec![Vector3::new(-5., 1., 0.)];
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(8., 21., 0.);
    root.direction = Vector3::new(1., 0., 0.);
    root.landing_distance = 2.;
    root.lines = vec![line];
    ml.context.leader_roots = vec![root];
    let placed_at = block_content_placement(&doc, &ml).expect("placed");

    // A zero-length group 11 is not an issue: like every OCS entity it takes the DXF
    // default extrusion +Z (cad_kernel::transform::ocs_normal_is_defined), so the block
    // is placed and drawn exactly as with an explicit +Z normal.
    let mut zero = ml.clone();
    zero.context.block_content_normal = Vector3::ZERO;
    assert_eq!(block_content_placement(&doc, &zero), Ok(placed_at));
    assert_eq!(
        labels_and_lines(&draw(&doc, zero, false)),
        labels_and_lines(&draw(&doc, ml.clone(), false))
    );

    // A non-finite group 11 names no direction at all: the block has no placement.
    let mut flat = ml.clone();
    flat.context.block_content_normal = Vector3::new(f64::NAN, 0., 1.);
    let mut missing = ml.clone();
    missing.context.block_content_handle = Some(doc.allocate_handle());
    missing.block_content_handle = None;
    let mut far = ml.clone();
    far.context.block_content_location = Vector3::new(f64::INFINITY, 0., 0.);
    let mut bad_tm = ml.clone();
    bad_tm.context.transform_matrix[3] = 999.;
    let mut text = ml.clone();
    text.content_type = acadrust::entities::LeaderContentType::MText;
    for (variant, issue, reason) in [
        (&flat, BlockContentIssue::InvalidNormal, "invalid_block_normal"),
        (&missing, BlockContentIssue::UnresolvedBlock, "unresolved_block"),
        (&bad_tm, BlockContentIssue::UnsupportedBlockTransform, "unsupported_block_transform"),
        (&far, BlockContentIssue::NonFinitePlacement, "nonfinite_projection"),
        (&text, BlockContentIssue::NotBlock, "not_block_content"),
    ] {
        assert_eq!(block_content_placement(&doc, variant).err(), Some(issue));
        assert_eq!(issue.reason(), reason);
    }

    // Only the block is left out: every leader stroke of the placed draw remains.
    let (labels, placed) = labels_and_lines(&draw(&doc, ml, false));
    assert_eq!(labels.len(), 1, "{labels:?}");
    for variant in [flat, missing, bad_tm] {
        let (labels, lines) = labels_and_lines(&draw(&doc, variant, false));
        assert!(labels.is_empty(), "{labels:?}");
        assert!(!lines.is_empty());
        assert_eq!(lines.len() + 1, placed.len(), "{lines:?} vs {placed:?}");
        assert!(lines.iter().all(|l| placed.contains(l)), "{lines:?}");
    }
}

/// Moves `h` out of model space, leaving it only where a block record lists it.
fn out_of_model_space(doc: &mut CadDocument, h: acadrust::Handle) {
    if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
        ms.entity_handles.retain(|&eh| eh != h);
    }
}

/// #1375: the query/inspect row of a block MULTILEADER frames what render draws (leader
/// lines, landing, the content block and its shown value), never the bare content anchor,
/// both at the top level and placed again by an INSERT. Before, the scene row kept the kernel
/// box: the leader plus the anchor (10, 20), without the symbol or the value.
#[test]
fn multileader_block_scene_row_frames_like_render_1375() {
    use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
    let mut doc = CadDocument::new();
    let mut ml = valued_leader(&mut doc, "0");
    let members = doc.block_records.get("TAG").expect("TAG").entity_handles.clone();
    for h in members {
        out_of_model_space(&mut doc, h);
    }
    let mut line = LeaderLine::new(0);
    line.points = vec![Vector3::new(-5., 1., 0.)];
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(8., 21., 0.);
    root.direction = Vector3::new(1., 0., 0.);
    root.landing_distance = 2.;
    root.lines = vec![line];
    ml.context.leader_roots = vec![root];

    let top_h = doc
        .add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
        .expect("add leader");
    let mut host = BlockRecord::new("HOST");
    host.handle = doc.allocate_handle();
    let nested_h = doc
        .add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
        .expect("add hosted leader");
    out_of_model_space(&mut doc, nested_h);
    host.entity_handles.push(nested_h);
    doc.block_records.add(host).expect("add host");
    doc.add_entity(EntityType::Insert(Box::new(acadrust::entities::Insert::new(
        "HOST",
        Vector3::new(100., 0., 0.),
    ))))
    .expect("add insert");

    // Render's frame: the leader from (-5, 1), the symbol (12..14, 22..24) and the value
    // (x 31.., y 24..25.5).
    let wf = AttributeDefinition::simple("ID").width_factor;
    let w = cad_kernel::mtext::estimate_cad_text_width("T42", 1.5, wf).max(1.5 * 0.25);
    let boxes = crate::geometry_core::compute_block_bboxes(&doc, &HashMap::new());
    let rendered = frame(&doc, &ml, &boxes).expect("render frame");
    assert_box(Some(rendered), (-5., 1., 31. + w, 25.5));

    let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
        .expect("scene");
    let row = |h: acadrust::Handle| {
        let rows: Vec<_> = scene
            .entities
            .iter()
            .filter(|e| e.etype == "MULTILEADER" && e.handle == h.value())
            .collect();
        assert_eq!(rows.len(), 1, "one row for {h:?}");
        let b = rows[0].bbox;
        (b[0], b[1], b[2], b[3])
    };
    assert_box(Some(row(top_h)), rendered);
    assert_box(
        Some(row(nested_h)),
        (rendered.0 + 100., rendered.1, rendered.2 + 100., rendered.3),
    );
}

/// Giant drawings (golden `giant_latency`): Scene IR measures each block MULTILEADER on its own
/// (#1375), so the content block boxes carry over between leaders in a `LeaderContentMemo`.
/// Positive: 500 leaders of one symbol keep one box, and every carried frame is the fresh frame.
/// Negative: a box cut short by a cycle is never kept, so a carried memo cannot freeze it.
#[test]
fn multileader_block_memo_carries_only_complete_content_boxes() {
    use crate::geometry_core::{BlockLeafBounds, LeaderContentBounds, LeaderContentMemo};
    fn measure(
        doc: &CadDocument,
        ml: &MultiLeader,
        content: &str,
        memo: LeaderContentMemo,
        world: &Mat4,
    ) -> (Option<(f64, f64, f64, f64)>, LeaderContentMemo) {
        let decode = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
        let states = crate::build_layer_states(doc);
        let xclip = crate::scene_ir::build_xclip_index(doc);
        let leaf = BlockLeafBounds { decode: &decode, shown: None };
        let mut bounds =
            LeaderContentBounds::new(doc, leaf, Some(&states), Some(&xclip)).with_memo(memo);
        let mut stack = Vec::new();
        let frame = bounds.measure(ml, content, world, 0, &mut stack).expect("measure");
        assert!(stack.is_empty(), "{stack:?}");
        (frame, bounds.into_memo())
    }

    let mut doc = CadDocument::new();
    let ml = valued_leader(&mut doc, "0");
    let (fresh, first) = measure(&doc, &ml, "TAG", LeaderContentMemo::default(), &Mat4::IDENTITY);
    let fresh = fresh.expect("fresh frame");
    assert_eq!(first.len(), 1, "the complete TAG box is kept");
    let mut memo = first;
    for i in 1..=500 {
        let dx = f64::from(i) * 50.;
        let (carried, next) = measure(&doc, &ml, "TAG", memo, &Mat4::translation(dx, 0., 0.));
        assert_box(carried, (fresh.0 + dx, fresh.1, fresh.2 + dx, fresh.3));
        assert_eq!(next.len(), 1, "leader {i} walked TAG again");
        memo = next;
    }

    let mut doc = CadDocument::new();
    let mut looped = BlockRecord::new("LOOP");
    looped.handle = doc.allocate_handle();
    looped.entity_handles.push(
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1., 1., 0.)))
            .expect("add line"),
    );
    let mut ml = MultiLeader::new();
    ml.set_block_content(looped.handle, Vector3::ZERO);
    looped.entity_handles.push(
        doc.add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
            .expect("add leader"),
    );
    doc.block_records.add(looped).expect("add block");
    let (cut, memo) = measure(&doc, &ml, "LOOP", LeaderContentMemo::default(), &Mat4::IDENTITY);
    assert_box(cut, (0., 0., 1., 1.));
    assert!(memo.is_empty(), "a box cut at the cycle must not be kept");
    let (again, memo) = measure(&doc, &ml, "LOOP", memo, &Mat4::IDENTITY);
    assert_eq!(again, cut);
    assert!(memo.is_empty());
}

/// Giant drawings (golden `giant_latency`): with the content box carried between leaders, a
/// drawing with many leaders on one symbol, at the top level and placed again by many INSERTs,
/// still frames every scene row like render draws it (#1375).
#[test]
fn many_block_multileaders_keep_their_render_frames_in_the_scene() {
    use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
    const COPIES: usize = 120;
    let mut doc = CadDocument::new();
    let mut ml = valued_leader(&mut doc, "0");
    let members = doc.block_records.get("TAG").expect("TAG").entity_handles.clone();
    for h in members {
        out_of_model_space(&mut doc, h);
    }
    let mut line = LeaderLine::new(0);
    line.points = vec![Vector3::new(-5., 1., 0.)];
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(8., 21., 0.);
    root.direction = Vector3::new(1., 0., 0.);
    root.landing_distance = 2.;
    root.lines = vec![line];
    ml.context.leader_roots = vec![root];

    let top: Vec<_> = (0..COPIES)
        .map(|_| {
            doc.add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
                .expect("add leader")
        })
        .collect();
    let mut host = BlockRecord::new("HOST");
    host.handle = doc.allocate_handle();
    let nested_h = doc
        .add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
        .expect("add hosted leader");
    out_of_model_space(&mut doc, nested_h);
    host.entity_handles.push(nested_h);
    doc.block_records.add(host).expect("add host");
    for i in 1..=COPIES {
        doc.add_entity(EntityType::Insert(Box::new(acadrust::entities::Insert::new(
            "HOST",
            Vector3::new(100. * i as f64, 0., 0.),
        ))))
        .expect("add insert");
    }

    let boxes = crate::geometry_core::compute_block_bboxes(&doc, &HashMap::new());
    let rendered = frame(&doc, &ml, &boxes).expect("render frame");
    let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
        .expect("scene");
    let rows = |h: acadrust::Handle| -> Vec<(f64, f64, f64, f64)> {
        let mut rows: Vec<_> = scene
            .entities
            .iter()
            .filter(|e| e.etype == "MULTILEADER" && e.handle == h.value())
            .map(|e| (e.bbox[0], e.bbox[1], e.bbox[2], e.bbox[3]))
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows
    };
    for h in top {
        let row = rows(h);
        assert_eq!(row.len(), 1, "one row for {h:?}");
        assert_box(Some(row[0]), rendered);
    }
    let nested = rows(nested_h);
    assert_eq!(nested.len(), COPIES, "one row per INSERT");
    for (i, row) in nested.into_iter().enumerate() {
        let dx = 100. * (i + 1) as f64;
        assert_box(Some(row), (rendered.0 + dx, rendered.1, rendered.2 + dx, rendered.3));
    }
}
