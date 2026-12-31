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

/// Rows of a flag-only ATTRIB grouped by baseline, each with its start and joined text.
fn rows(entity: EntityType) -> Vec<([f64; 2], String, f64)> {
    let mut out: Vec<([f64; 2], String, f64)> = Vec::new();
    for run in labels(entity) {
        match out.last_mut() {
            Some((at, text, _)) if at[1] == run.anchor_world[1] => text.push_str(&run.text),
            _ => out.push((run.anchor_world, run.text.clone(), run.width_factor)),
        }
    }
    out
}

fn near(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9
}

const LONG_ROW: &str = "A FIRST ROW FAR WIDER THAN TEN DRAWING UNITS";

fn flag_only(value: &str) -> AttributeEntity {
    let mut att = AttributeEntity::simple("NOTE", value);
    att.height = 2.5;
    att.insertion_point = Vector3::new(4., 6., 0.);
    att.is_multiline = true;
    att
}

#[test]
fn flag_only_multiline_attrib_keeps_a_long_row_whole_with_its_baseline_on_the_anchor() {
    let got = rows(EntityType::AttributeEntity(flag_only(&format!(r"{LONG_ROW}\PB"))));
    // MText::new() would wrap at its 10-unit default box; the record has no box at all.
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0].1, LONG_ROW);
    assert_eq!(got[1].1, "B");
    // Left/baseline: the first row's baseline starts on the insertion point, not a row lower.
    assert!(near(got[0].0, [104., 206.]), "{got:?}");
    assert_eq!(got[1].0[0], got[0].0[0]);
    assert!(got[1].0[1] < 206. - 2.5);
}

#[test]
fn flag_only_multiline_attrib_keeps_its_justification_and_width_factor() {
    use acadrust::entities::{HorizontalAlignment as H, VerticalAlignment as V};
    let mut att = flag_only(&format!(r"{LONG_ROW}\PB"));
    att.width_factor = 0.7;
    att.horizontal_alignment = H::Right;
    att.vertical_alignment = V::Top;
    att.alignment_point = Vector3::new(30., 6., 0.);
    let got = rows(EntityType::AttributeEntity(att.clone()));
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|r| (r.2 - 0.7).abs() < 1e-12), "{got:?}");
    // Top: the first row hangs one height below the alignment point.
    assert!((got[0].0[1] - (206. - 2.5)).abs() < 1e-9, "{got:?}");
    // Right: both rows end on the alignment point, so the short row starts further right.
    assert!(got[0].0[0] < 130. && got[1].0[0] > got[0].0[0], "{got:?}");
    att.vertical_alignment = V::Middle;
    let middle = rows(EntityType::AttributeEntity(att));
    assert!((middle[0].0[1] - (206. - 1.25)).abs() < 1e-9, "{middle:?}");
}

#[test]
fn flag_only_multiline_attrib_rows_follow_its_rotation() {
    let mut att = flag_only(r"A\PB");
    att.rotation = std::f64::consts::FRAC_PI_2;
    let got: Vec<_> = labels(EntityType::AttributeEntity(att)).into_iter().map(|r| (r.text.clone(), r.anchor_world)).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!((got[0].0.as_str(), got[1].0.as_str()), ("A", "B"));
    assert!(near(got[0].1, [104., 206.]), "{got:?}");
    // The next row lies below the first in the text's own frame: +X once turned 90 degrees.
    assert!(got[1].1[0] > 104. + 2.5 && (got[1].1[1] - 206.).abs() < 1e-9, "{got:?}");
}
