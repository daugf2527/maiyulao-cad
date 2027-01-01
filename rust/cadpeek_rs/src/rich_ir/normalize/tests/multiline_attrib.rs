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
    flag_only_with_normal(value, h, v, Vector3::new(0., 0., 1.))
}

/// [`flag_only`] in an OCS with extrusion `normal`; `(0, 0, -1)` mirrors it.
fn flag_only_with_normal(value: &str, h: H, v: V, normal: Vector3) -> (AttributeEntity, AttributeEntity) {
    let mut single = AttributeEntity::simple("NOTE", value);
    single.height = 2.5;
    single.normal = normal;
    single.insertion_point = Vector3::new(1., 7., 0.);
    single.alignment_point = Vector3::new(5., 7., 0.);
    single.horizontal_alignment = h;
    single.vertical_alignment = v;
    let mut multi = single.clone();
    multi.is_multiline = true;
    (single, multi)
}

/// The default extrusion and the mirroring one.
fn normals() -> [Vector3; 2] {
    [Vector3::new(0., 0., 1.), Vector3::new(0., 0., -1.)]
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
    for normal in normals() {
        for (h, v) in [
            (H::Left, V::Baseline),
            (H::Left, V::Bottom),
            (H::Left, V::Middle),
            (H::Left, V::Top),
            (H::Middle, V::Baseline),
            (H::Right, V::Top),
        ] {
            let case = format!("{h:?}/{v:?} normal {normal:?}");
            let (single, mut multi) = flag_only_with_normal("AB", h, v, normal);
            multi.value = r"AB\PCD".into();
            let single = labels(EntityType::AttributeEntity(single));
            let multi = labels(EntityType::AttributeEntity(multi));
            assert_eq!(run_texts(&multi), ["AB", "CD"], "{case}");
            let s = &single[0];
            // Same readable baseline: a mirroring OCS turns both around alike.
            for run in &multi {
                assert!((run.rotation_rad - s.rotation_rad).abs() < 1e-12, "{case}: {} vs {}", run.rotation_rad, s.rotation_rad);
            }
            let baseline = s.anchor_world[1] - f64::from(s.align_y) * s.height_world;
            assert!((multi[0].anchor_world[1] - baseline).abs() < 1e-9, "{case}: {} vs {baseline}", multi[0].anchor_world[1]);
            assert!(multi[1].anchor_world[1] < baseline, "{case}: later lines go down");
        }
    }
}

#[test]
fn multiline_attrib_flag_without_payload_keeps_the_horizontal_justification() {
    for normal in normals() {
        for (h, v) in [
            (H::Left, V::Baseline),
            (H::Center, V::Baseline),
            (H::Right, V::Baseline),
            (H::Middle, V::Baseline),
            (H::Center, V::Top),
            (H::Right, V::Middle),
        ] {
            let case = format!("{h:?}/{v:?} normal {normal:?}");
            let (single, mut multi) = flag_only_with_normal("AB", h, v, normal);
            // The second line is the first one twice, so its offset from the first
            // gives the first line's width without assuming a glyph metric.
            multi.value = r"AB\PABAB".into();
            let single = labels(EntityType::AttributeEntity(single));
            let multi = labels(EntityType::AttributeEntity(multi));
            assert_eq!(run_texts(&multi), ["AB", "ABAB"], "{case}");
            // `align_x` of the single-line label is already read along its readable
            // baseline, so a mirroring OCS swaps Left and Right here as well.
            let (x1, x2) = (multi[0].anchor_world[0], multi[1].anchor_world[0]);
            let width = match single[0].align_x {
                a if a == 0.0 => 0.0,
                a if a == 1.0 => x1 - x2,
                _ => 2. * (x1 - x2),
            };
            let reference = x1 + f64::from(single[0].align_x) * width;
            assert!(
                (reference - single[0].anchor_world[0]).abs() < 1e-9,
                "{case}: {reference} vs {}",
                single[0].anchor_world[0]
            );
            if single[0].align_x > 0.0 {
                assert!(width > 0.0, "{case}: lines share the anchor, not the left edge");
            } else {
                assert_eq!(x1, x2, "{case}");
            }
        }
    }
}

#[test]
fn multiline_attrib_flag_without_payload_mirrors_left_justification_to_the_right() {
    // Under normal (0, 0, -1) the true advance runs toward -X: a Left ATTRIB reads
    // left to right but ends at its insertion point, so every line ends there too.
    let (single, mut multi) = flag_only_with_normal("AB", H::Left, V::Baseline, normals()[1]);
    multi.value = r"AB\PABAB".into();
    let single = labels(EntityType::AttributeEntity(single));
    let multi = labels(EntityType::AttributeEntity(multi));
    assert_eq!(single[0].align_x, 1.0);
    assert_eq!(single[0].anchor_world, [100. - 1., 207.]);
    assert!(multi[1].anchor_world[0] < multi[0].anchor_world[0], "lines share the right edge");
    assert!(multi[0].anchor_world[0] < single[0].anchor_world[0], "text stays left of the anchor");
}

#[test]
fn multiline_attrib_flag_without_payload_keeps_its_own_width_factor() {
    for (h, v) in [(H::Left, V::Baseline), (H::Center, V::Baseline), (H::Right, V::Top)] {
        let (mut single, mut multi) = flag_only("AB", h, v);
        single.width_factor = 0.7;
        multi.width_factor = 0.7;
        multi.value = r"AB\PCD".into();
        let single = labels(EntityType::AttributeEntity(single));
        let multi = labels(EntityType::AttributeEntity(multi));
        assert_eq!(run_texts(&multi), ["AB", "CD"], "{h:?}/{v:?}");
        assert_eq!(single[0].width_factor, 0.7, "{h:?}/{v:?}");
        for run in &multi {
            assert!((run.width_factor - 0.7).abs() < 1e-6, "{h:?}/{v:?}: {}", run.width_factor);
        }
    }
    // A relative `\W` in the value still scales the ATTRIB's own factor.
    let (_, mut multi) = flag_only("AB", H::Left, V::Baseline);
    multi.width_factor = 0.7;
    multi.value = r"AB\P\W2x;CD".into();
    let multi = labels(EntityType::AttributeEntity(multi));
    assert_eq!(run_texts(&multi), ["AB", "CD"]);
    assert!((multi[0].width_factor - 0.7).abs() < 1e-6);
    assert!((multi[1].width_factor - 1.4).abs() < 1e-6);
}

#[test]
fn multiline_attrib_flag_without_payload_clamps_its_width_factor_like_the_single_line_text() {
    for wf in [0.2, 5.0] {
        let (mut single, mut multi) = flag_only("AB", H::Left, V::Baseline);
        single.width_factor = wf;
        multi.width_factor = wf;
        multi.value = r"AB\PCD".into();
        let single = labels(EntityType::AttributeEntity(single));
        let multi = labels(EntityType::AttributeEntity(multi));
        assert_eq!(run_texts(&multi), ["AB", "CD"], "{wf}");
        for run in &multi {
            assert!(
                (run.width_factor - single[0].width_factor).abs() < 1e-6,
                "{wf}: {} vs {}",
                run.width_factor,
                single[0].width_factor
            );
        }
    }
}

/// A multiline ATTDEF draws as the MTEXT of the ATTRIB it makes, under its own
/// identity and type; a single-line one keeps its literal `\P`.
#[test]
fn multiline_attdef_draws_like_the_attrib_it_makes() {
    use acadrust::entities::AttributeDefinition;
    let mut def = AttributeDefinition::constant("NOTE", r"AB\PCD");
    def.common.handle = Handle::new(0xCB);
    def.height = 2.5;
    def.insertion_point = Vector3::new(1., 7., 0.);
    def.width_factor = 0.7;
    let single = labels(EntityType::AttributeDefinition(def.clone()));
    assert_eq!(run_texts(&single), [r"AB\PCD"]);
    def.is_multiline = true;
    let got = labels(EntityType::AttributeDefinition(def.clone()));
    let attrib = crate::decode_ctx::attdef_as_attrib(&def, &def.default_value);
    let expected = labels(EntityType::AttributeEntity(attrib));
    assert_eq!(run_texts(&got), ["AB", "CD"]);
    assert_eq!(got.len(), expected.len());
    assert!(got[0].anchor_world[1] > got[1].anchor_world[1]);
    for (run, control) in got.iter().zip(&expected) {
        assert_eq!(run.etype, "ATTDEF");
        assert_eq!(run.handle.as_deref(), Some("CB"));
        assert_eq!(run.clip_id, Some(3));
        assert_eq!(run.anchor_world, control.anchor_world);
        assert_eq!(run.width_factor, control.width_factor);
        assert_eq!(run.height_world, control.height_world);
        assert_eq!(run.rotation_rad, control.rotation_rad);
    }
    def.flags.invisible = true;
    assert!(labels(EntityType::AttributeDefinition(def)).is_empty());
}

#[test]
fn multiline_attrib_flag_without_payload_keeps_the_aligned_and_fit_span() {
    // AutoCAD has no Aligned/Fit multiline attribute: such a record keeps the
    // single-line text stretched from the insertion point to the alignment point.
    for h in [H::Aligned, H::Fit] {
        let (single, multi) = flag_only("AB", h, V::Baseline);
        let single = labels(EntityType::AttributeEntity(single));
        let multi = labels(EntityType::AttributeEntity(multi));
        assert_eq!(multi.len(), 1, "{h:?}");
        let (s, m) = (&single[0], &multi[0]);
        assert_eq!(m.text, s.text, "{h:?}");
        assert_eq!(m.anchor_world, s.anchor_world, "{h:?}");
        assert_eq!(m.width_factor, s.width_factor, "{h:?}");
        assert_eq!(m.height_world, s.height_world, "{h:?}");
        assert_eq!(m.rotation_rad, s.rotation_rad, "{h:?}");
        assert_eq!((m.align_x, m.align_y), (s.align_x, s.align_y), "{h:?}");
    }
}
