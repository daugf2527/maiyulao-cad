use super::*;
use acadrust::entities::{
    AttachmentPoint, HorizontalAlignment as H, MText, VerticalAlignment as V,
};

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

/// A flag-only record next to the single-line ATTRIB it would otherwise be.
fn flag_only(value: &str, h: H, v: V) -> (AttributeEntity, AttributeEntity) {
    let mut single = AttributeEntity::simple("NOTE", value);
    single.height = 2.5;
    single.insertion_point = Vector3::new(1., 7., 0.);
    single.alignment_point = Vector3::new(5., 7., 0.);
    single.horizontal_alignment = h;
    single.vertical_alignment = v;
    let mut multi = single.clone();
    multi.is_multiline = true;
    (single, multi)
}

fn run_texts(runs: &[Box<crate::rich_ir::PositionedTextData>]) -> Vec<&str> {
    runs.iter().map(|t| t.text.as_str()).collect()
}

#[test]
fn multiline_attrib_flag_without_payload_does_not_wrap_a_long_line() {
    // Far wider than the 10-unit box `MText::new` starts with.
    let long = "A LONG ATTRIBUTE VALUE THAT IS FAR WIDER THAN TEN DRAWING UNITS";
    let (single, multi) = flag_only(long, H::Left, V::Baseline);
    assert_eq!(run_texts(&labels(EntityType::AttributeEntity(single))), [long]);
    let (_, mut two) = flag_only(long, H::Left, V::Baseline);
    two.value = format!(r"{long}\PB");
    assert_eq!(run_texts(&labels(EntityType::AttributeEntity(multi))), [long]);
    assert_eq!(run_texts(&labels(EntityType::AttributeEntity(two))), [long, "B"]);
}

#[test]
fn multiline_attrib_flag_without_payload_keeps_the_single_line_baseline() {
    for (h, v) in [
        (H::Left, V::Baseline),
        (H::Left, V::Bottom),
        (H::Left, V::Middle),
        (H::Left, V::Top),
        (H::Middle, V::Baseline),
        (H::Aligned, V::Baseline),
    ] {
        let (single, mut multi) = flag_only("AB", h, v);
        multi.value = r"AB\PCD".into();
        let single = labels(EntityType::AttributeEntity(single));
        let multi = labels(EntityType::AttributeEntity(multi));
        assert_eq!(run_texts(&multi), ["AB", "CD"], "{h:?}/{v:?}");
        let s = &single[0];
        let baseline = s.anchor_world[1] - f64::from(s.align_y) * s.height_world;
        assert!((multi[0].anchor_world[1] - baseline).abs() < 1e-9, "{h:?}/{v:?}: {} vs {baseline}", multi[0].anchor_world[1]);
        assert!(multi[1].anchor_world[1] < baseline, "{h:?}/{v:?}: later lines go down");
    }
}

#[test]
fn multiline_attrib_flag_without_payload_keeps_the_horizontal_justification() {
    for (h, v) in [
        (H::Left, V::Baseline),
        (H::Center, V::Baseline),
        (H::Right, V::Baseline),
        (H::Middle, V::Baseline),
        (H::Center, V::Top),
        (H::Right, V::Middle),
    ] {
        let (single, mut multi) = flag_only("AB", h, v);
        // The second line is the first one twice, so its offset from the first
        // gives the first line's width without assuming a glyph metric.
        multi.value = r"AB\PABAB".into();
        let single = labels(EntityType::AttributeEntity(single));
        let multi = labels(EntityType::AttributeEntity(multi));
        assert_eq!(run_texts(&multi), ["AB", "ABAB"], "{h:?}/{v:?}");
        let (x1, x2) = (multi[0].anchor_world[0], multi[1].anchor_world[0]);
        let width = match single[0].align_x {
            a if a == 0.0 => 0.0,
            a if a == 1.0 => x1 - x2,
            _ => 2. * (x1 - x2),
        };
        let reference = x1 + f64::from(single[0].align_x) * width;
        assert!(
            (reference - single[0].anchor_world[0]).abs() < 1e-9,
            "{h:?}/{v:?}: {reference} vs {}",
            single[0].anchor_world[0]
        );
        if single[0].align_x > 0.0 {
            assert!(width > 0.0, "{h:?}/{v:?}: lines share the anchor, not the left edge");
        } else {
            assert_eq!(x1, x2);
        }
    }
}
