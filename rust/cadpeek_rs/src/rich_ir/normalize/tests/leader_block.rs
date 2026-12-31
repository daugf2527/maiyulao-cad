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
            .add_entity(EntityType::AttributeDefinition(def))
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
        doc.add_entity(EntityType::AttributeDefinition(def))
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
            .add_entity(EntityType::AttributeDefinition(def))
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
            .add_entity(EntityType::AttributeDefinition(def))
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
fn multileader_block_placement_ignores_every_valid_group_47_matrix() {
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
        .add_entity(EntityType::AttributeDefinition(def))
        .unwrap();
    block.entity_handles.push(h);
    let mut attr = BlockAttribute::new("T42");
    attr.attribute_definition_handle = Some(h);
    ml.block_attributes.push(attr);
    doc.block_records.add(block).unwrap();
    let boxes = HashMap::from([("BUBBLE".to_owned(), (3., 4., 6., 4.))]);

    // Group 47 per the MLEADER DXF reference: identity, the full block transform that
    // groups 15, 16 and 46 describe (in both storage orders), and a matrix
    // carrying only a translation that a producer left behind. Those groups and the
    // block scale are authoritative; none of these may move or scale the block a second time.
    let p = ml.context.block_content_location;
    let full = Mat4::translation(p.x, p.y, p.z)
        .mul(&Mat4::rotation_z(ml.context.block_rotation))
        .mul(&Mat4::scale(2., 3., 1.))
        .mul(&Mat4::translation(-3., -4., 0.))
        .0;
    let transposed: [f64; 16] = std::array::from_fn(|i| full[(i % 4) * 4 + i / 4]);
    let identity: [f64; 16] = std::array::from_fn(|i| if i % 5 == 0 { 1. } else { 0. });
    let mut stale = identity;
    stale[3] = 999.;
    stale[7] = -999.;
    stale[12] = 999.;
    stale[13] = -999.;

    let mut baseline = ml.clone();
    baseline.context.transform_matrix = identity;
    let expected_frame = frame(&doc, &baseline, &boxes);
    let expected_draw = labels_and_lines(&draw(&doc, baseline, false));
    // (3, 4) is the base point: the line starts at the WCS anchor and runs along +Y.
    assert_eq!(expected_draw.1, [vec![[110., 220.], [110., 226.]]]);
    assert_eq!(expected_draw.0, [("T42".to_owned(), [104., 222.])]);
    for matrix in [full, transposed, stale] {
        let mut variant = ml.clone();
        variant.context.transform_matrix = matrix;
        assert_eq!(frame(&doc, &variant, &boxes), expected_frame, "{matrix:?}");
        assert_eq!(labels_and_lines(&draw(&doc, variant, false)), expected_draw, "{matrix:?}");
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
        .add_entity(EntityType::AttributeDefinition(inner_def))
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
        .push(doc.add_entity(EntityType::Insert(ins)).unwrap());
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
        .add_entity(EntityType::AttributeDefinition(def))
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
        .add_entity(EntityType::AttributeDefinition(def))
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
        &EntityType::Insert(ins),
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
    use crate::entity_geom::leader::{
        block_content_placement, block_content_placement_in, BlockContentIssue, BlockHandles,
    };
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
    assert!(block_content_placement(&doc, &ml).is_ok());

    // Only a NaN/Inf component leaves the normal undefined (`ocs_normal_is_defined`). A
    // zero-length group 11 is the DXF default extrusion: it takes +Z like every other OCS
    // entity, so it places exactly like the explicit +Z normal and is not an issue.
    let mut zero = ml.clone();
    zero.context.block_content_normal = Vector3::ZERO;
    let ok = block_content_placement(&doc, &ml).expect("placed");
    let zero_ok = block_content_placement(&doc, &zero).expect("zero normal places like +Z");
    assert_eq!(zero_ok.0, ok.0);
    assert_eq!(zero_ok.1 .0, ok.1 .0);
    let mut undefined = ml.clone();
    undefined.context.block_content_normal = Vector3::new(0., f64::NAN, 1.);
    let mut missing = ml.clone();
    missing.context.block_content_handle = Some(doc.allocate_handle());
    missing.block_content_handle = None;
    let mut far = ml.clone();
    far.context.block_content_location = Vector3::new(f64::INFINITY, 0., 0.);
    let mut text = ml.clone();
    text.content_type = acadrust::entities::LeaderContentType::MText;
    // A layout's own block record is never content, whichever handle names it.
    let mut sheet = BlockRecord::new("*Paper_Space9");
    sheet.handle = doc.allocate_handle();
    sheet.layout = doc.allocate_handle();
    let mut layout = ml.clone();
    layout.context.block_content_handle = Some(sheet.handle);
    doc.block_records.add(sheet).expect("add layout block");
    // The index a walk shares resolves exactly what the per-leader scan resolves.
    let blocks = BlockHandles::new(&doc);
    for placed in [&ml, &zero] {
        let (name, mat) = block_content_placement_in(&blocks, placed).expect("indexed placement");
        let (scan_name, scan_mat) = block_content_placement(&doc, placed).expect("scanned placement");
        assert_eq!((name, mat.0), (scan_name, scan_mat.0));
    }
    for (variant, issue, reason) in [
        (&undefined, BlockContentIssue::InvalidNormal, "invalid_block_normal"),
        (&missing, BlockContentIssue::UnresolvedBlock, "unresolved_block"),
        (&layout, BlockContentIssue::UnresolvedBlock, "unresolved_block"),
        (&far, BlockContentIssue::NonFinitePlacement, "nonfinite_projection"),
        (&text, BlockContentIssue::NotBlock, "not_block_content"),
    ] {
        assert_eq!(block_content_placement(&doc, variant).err(), Some(issue));
        assert_eq!(block_content_placement_in(&blocks, variant).err(), Some(issue));
        assert_eq!(issue.reason(), reason);
    }

    // Only the block is left out: every leader stroke of the placed draw remains.
    let (labels, placed) = labels_and_lines(&draw(&doc, ml, false));
    assert_eq!(labels.len(), 1, "{labels:?}");
    // The zero-normal leader draws its block and value exactly like the +Z one.
    assert_eq!(labels_and_lines(&draw(&doc, zero, false)), (labels, placed.clone()));
    for variant in [undefined, missing] {
        let (labels, lines) = labels_and_lines(&draw(&doc, variant, false));
        assert!(labels.is_empty(), "{labels:?}");
        assert!(!lines.is_empty());
        assert_eq!(lines.len() + 1, placed.len(), "{lines:?} vs {placed:?}");
        assert!(lines.iter().all(|l| placed.contains(l)), "{lines:?}");
    }
}

#[test]
fn multileader_block_frames_share_one_cache_across_a_walk() {
    use crate::geometry_core::{entity_raw_bbox_2d_in_doc, leaf_entity_bbox_mat4_scaled_with, LeaderContentCache, TextSource};
    let mut doc = CadDocument::new();
    let ml = valued_leader(&mut doc, "0");
    let mut moved = ml.clone();
    moved.context.block_content_location = Vector3::new(-40., 7., 0.);
    let mut scaled = ml.clone();
    scaled.context.block_content_scale = Vector3::new(3., 3., 1.);
    let mut text = MultiLeader::new();
    text.content_type = acadrust::entities::LeaderContentType::MText;
    let leaders: Vec<EntityType> = [ml, moved, scaled, text]
        .into_iter()
        .map(|ml| EntityType::MultiLeader(Box::new(ml)))
        .collect();
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
    let source = TextSource { doc: &doc, decode: &decode };
    // Measured one by one, each with its own lookups and its own block walk.
    let alone: Vec<_> = leaders
        .iter()
        .map(|e| entity_raw_bbox_2d_in_doc(e, source).expect("complete"))
        .collect();
    assert!(alone[..3].iter().all(Option::is_some), "{alone:?}");
    assert_ne!(alone[0], alone[1]);
    assert_ne!(alone[0], alone[2]);
    // One walk measures every leader through one cache, twice over: the second pass reads
    // the cached content block, and every box stays exactly the one measured alone.
    let mut cache = LeaderContentCache::default();
    for _ in 0..2 {
        let shared: Vec<_> = leaders
            .iter()
            .map(|e| {
                leaf_entity_bbox_mat4_scaled_with(e, &Mat4::IDENTITY, true, source, doc.header.dim_scale, &mut cache)
                    .expect("complete")
            })
            .collect();
        assert_eq!(shared, alone);
    }
}

/// `count` blocks `C0..`, each holding a unit diagonal and `fanout` INSERTs of the next.
fn block_chain(doc: &mut CadDocument, count: usize, fanout: usize) -> MultiLeader {
    let mut handle = None;
    for i in (0..count).rev() {
        let mut block = BlockRecord::new(format!("C{i}"));
        block.handle = doc.allocate_handle();
        handle = Some(block.handle);
        block.entity_handles.push(
            doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1., 1., 0.)))
                .expect("add line"),
        );
        if i + 1 < count {
            for _ in 0..fanout {
                let ins = acadrust::entities::Insert::new(format!("C{}", i + 1), Vector3::ZERO);
                block
                    .entity_handles
                    .push(doc.add_entity(EntityType::Insert(ins)).expect("add insert"));
            }
        }
        doc.block_records.add(block).expect("add block");
    }
    let mut ml = MultiLeader::new();
    ml.set_block_content(handle.expect("C0"), Vector3::ZERO);
    ml
}

#[test]
fn multileader_block_cut_at_the_depth_limit_keeps_its_box() {
    let mut doc = CadDocument::new();
    let ml = block_chain(&mut doc, crate::MAX_BLOCK_DEPTH + 2, 1);
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
    let bounds = crate::geometry_core::entity_raw_bbox_2d_in_doc(
        &EntityType::MultiLeader(Box::new(ml)),
        crate::geometry_core::TextSource { doc: &doc, decode: &decode },
    );
    // As for an INSERT of the same chain: the blocks past the limit are left out.
    assert_box(bounds.expect("depth cut is not an error"), (0., 0., 1., 1.));
}

#[test]
fn multileader_block_never_passes_an_exhausted_walk_as_complete() {
    let mut doc = CadDocument::new();
    // Every subtree reaches the depth limit, so none is cached and the walk doubles per
    // level until the block budget runs out long before it finishes.
    let ml = block_chain(&mut doc, crate::MAX_BLOCK_DEPTH + 2, 2);
    let e = EntityType::MultiLeader(Box::new(ml));
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
    let source = crate::geometry_core::TextSource { doc: &doc, decode: &decode };
    let err = crate::geometry_core::entity_raw_bbox_2d_in_doc(&e, source).expect_err("unmeasured block");
    assert!(err.to_string().contains("budget exhausted"), "{err}");
    // Callers without an error channel drop the estimate rather than keep a partial box.
    assert_eq!(crate::geometry_core::leaf_entity_bbox_mat4(&e, &Mat4::IDENTITY, true, source), None);
}
