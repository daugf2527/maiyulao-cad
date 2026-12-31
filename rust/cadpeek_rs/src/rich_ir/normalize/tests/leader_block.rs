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
