use super::*;
use acadrust::entities::{AttachmentPoint, MText};

fn labels(entity: EntityType) -> Vec<Box<crate::rich_ir::PositionedTextData>> {
    let doc = CadDocument::new();
    let mut ctx = test_context(&doc);
    ctx.visit_entity(
        &entity,
        WalkCtx {
            mat: &Mat4::translation(100., 200., 0.),
            parent_color: ResolvedColor::Aci(7),
            parent_lt: "continuous",
            parent_layer: "0",
            clip_id: Some(3),
            depth: 1,
        },
        &mut Vec::new(),
    );
    ctx.primitives
        .into_iter()
        .filter_map(|p| match p {
            RichPrimitive::PositionedText(t) => Some(t),
            _ => None,
        })
        .collect()
}

#[test]
fn multiline_attrib_uses_embedded_layout_and_keeps_the_host_identity() {
    let mut m = MText::with_value(r"ONE\PTWO\PTHREE", Vector3::new(10., 20., 0.))
        .with_height(3.)
        .with_width(90.);
    m.attachment_point = AttachmentPoint::MiddleCenter;
    m.line_spacing_factor = 1.2;
    m.rotation = 0.4;
    let mut att = AttributeEntity::simple("NOTE", "ONE");
    att.common.handle = Handle::new(0xCA);
    att.insertion_point = Vector3::new(1., 2., 0.);
    att.embedded_mtext = Some(Box::new(m.clone()));
    let got = labels(EntityType::AttributeEntity(att.clone()));
    let expected = labels(EntityType::MText(Box::new(m)));
    assert_eq!(got.len(), 3);
    assert_eq!(got.len(), expected.len());
    assert_eq!(got[0].group_full_text.as_deref(), Some("ONE\nTWO\nTHREE"));
    assert_eq!(got[0].group_anchor_world, Some([110., 220.]));
    assert!(got[0].label_group.is_some());
    for (run, control) in got.iter().zip(expected) {
        assert_eq!(run.etype, "ATTRIB");
        assert_eq!(run.handle.as_deref(), Some("CA"));
        assert_eq!(run.clip_id, Some(3));
        assert_eq!(run.label_group, got[0].label_group);
        assert_eq!(run.text, control.text);
        assert_eq!(run.anchor_world, control.anchor_world);
        assert_eq!(run.rotation_rad, control.rotation_rad);
        assert_eq!(run.height_world, control.height_world);
    }
    att.flags.invisible = true;
    assert!(labels(EntityType::AttributeEntity(att)).is_empty());
}

#[test]
fn multiline_attrib_flag_without_payload_does_not_change_single_line_syntax() {
    let mut att = AttributeEntity::simple("NOTE", r"A\PB");
    att.height = 2.5;
    let single = labels(EntityType::AttributeEntity(att.clone()));
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].text, r"A\PB");
    att.is_multiline = true;
    let multi = labels(EntityType::AttributeEntity(att));
    assert_eq!(multi.len(), 2);
    assert_eq!(multi[0].text, "A");
    assert_eq!(multi[1].text, "B");
    assert!(multi[0].anchor_world[1] > multi[1].anchor_world[1]);
}
