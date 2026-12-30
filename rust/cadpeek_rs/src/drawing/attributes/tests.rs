use super::*;
use crate::compiler_host::{eval_cad_script, CompilerEvalOpts};
use crate::writeback::near;
use acadrust::{
    entities::{AttributeDefinition, HorizontalAlignment, VerticalAlignment},
    tables::BlockRecord,
    DwgReader, DxfReader,
};

fn placed(sx: f64, sy: f64, degrees: f64, mirror: bool) -> AttributeEntity {
    let mut doc = CadDocument::new();
    doc.header.mirror_text = mirror;
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let mut def = AttributeDefinition::new("ID".into(), "ID".into(), "A".into())
        .with_position(Vector3::new(2., 3., 0.))
        .with_height(2.5)
        .with_rotation_degrees(degrees);
    def.common.owner_handle = block.handle;
    def.width_factor = 0.75;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::AttributeDefinition(def))
        .unwrap();
    let mut ins = Insert::new("PART", Vector3::new(20., 30., 0.))
        .with_scale(sx, sy, 1.)
        .with_rotation(std::f64::consts::FRAC_PI_2);
    attach(&mut doc, &mut ins, Values::new()).unwrap();
    ins.attributes.remove(0)
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() <= 1e-9, "{actual} != {expected}");
}

#[test]
fn insert_metrics_follow_the_transformed_glyph_axes() {
    let straight = placed(2., 0.5, 0., false);
    close(straight.height, 1.25);
    close(straight.width_factor, 3.);
    close(straight.insertion_point.x, 18.5);
    close(straight.insertion_point.y, 34.);
    assert_eq!(straight.alignment_point, Vector3::ZERO);

    // A vertical baseline exchanges the roles of the two scales.
    let vertical = placed(2., 0.5, 90., false);
    close(vertical.height, 5.);
    close(vertical.width_factor, 0.75 / 4.);
    close(vertical.rotation, std::f64::consts::PI);
    let uniform = placed(3., 3., 30., false);
    close(uniform.height, 7.5);
    close(uniform.width_factor, 0.75);
    close(uniform.rotation, 120_f64.to_radians());
    close(uniform.oblique_angle, 0.);
}

#[test]
fn insert_metrics_preserve_tilt_and_mirror_policy() {
    let tilted = placed(2., 1., 45., false);
    close(
        tilted.rotation,
        std::f64::consts::FRAC_PI_2 + 0.5_f64.atan(),
    );
    close(tilted.height, 2.5 * 2. / 2.5_f64.sqrt());
    close(tilted.width_factor, 0.75 * 2.5 / 2.);
    close(tilted.oblique_angle.tan(), -0.75);
    let mirrored = placed(-2., 0.5, 0., true);
    close(mirrored.height, 1.25);
    close(mirrored.width_factor, 3.);
    close(mirrored.insertion_point.x, 18.5);
    close(mirrored.insertion_point.y, 26.);
    assert_eq!(mirrored.text_generation_flags & 2, 2);
    let readable = placed(-2., 0.5, 0., false);
    assert_eq!(readable.text_generation_flags & 6, 0);
    close(readable.rotation, std::f64::consts::FRAC_PI_2);
    assert!(readable.insertion_point.y < mirrored.insertion_point.y);
    let upside_down = placed(2., -0.5, 0., true);
    close(upside_down.insertion_point.x, 21.5);
    close(upside_down.insertion_point.y, 34.);
    close(upside_down.rotation, 270_f64.to_radians());
    let half_turn = placed(-2., -0.5, 0., false);
    close(half_turn.rotation, 270_f64.to_radians());
    close(half_turn.insertion_point.x, 21.5);
    close(half_turn.insertion_point.y, 26.);
    assert_eq!(half_turn.text_generation_flags & 6, 0);
}

#[test]
fn insert_metrics_reject_overflow_before_creating_a_child() {
    let mut attr = AttributeEntity::simple("ID", "A");
    let ins = Insert::new("PART", Vector3::ZERO).with_scale(1., f64::MAX, 1.);
    assert!(place_attribute(&mut attr, &ins, &CadDocument::new()).is_err());
}

#[test]
fn insert_metrics_survive_cad_readback_and_decompile_replay() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let dec = eval_cad_script(
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("PART", b => {
  b.line(0, 0, 30, 0);
  b.attdef("ID", 2, 3, { height: 2.5 });
});
d.insert("PART", 0, 0, { scale_x: 2, scale_y: 0.5, attrs: { ID: "A" } });
d.insert("PART", 70, 0, { scale_x: 1, scale_y: 3, attrs: { ID: "B" } });
d.save("original.dxf");
const doc = cad.open("original.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#,
        &opts,
    )
    .unwrap();
    let code = dec["result"]["code"].as_str().unwrap();
    eval_cad_script(&format!("{code}\nd.save(\"replay.dwg\");"), &opts).unwrap();
    for doc in [
        DxfReader::from_file(dir.path().join("original.dxf"))
            .unwrap()
            .read()
            .unwrap(),
        DwgReader::from_file(dir.path().join("replay.dwg"))
            .unwrap()
            .read()
            .unwrap(),
    ] {
        let mut seen = Vec::new();
        for &handle in &doc
            .block_records
            .get("*Model_Space")
            .unwrap()
            .entity_handles
        {
            let Some(ins) = doc.get_entity(handle).and_then(cad_kernel::as_insert) else {
                continue;
            };
            let a = &ins.attributes[0];
            let (height, width) = match a.value.as_str() {
                "A" => (1.25, 4.),
                "B" => (7.5, 1. / 3.),
                _ => panic!("unexpected attribute"),
            };
            close(a.height, height);
            close(a.width_factor, width);
            seen.push(a.value.as_str());
        }
        seen.sort_unstable();
        assert_eq!(seen, ["A", "B"]);
    }
}

#[test]
fn left_attribute_keeps_its_start_for_every_vertical_justification() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "AA");
    a.insertion_point = Vector3::new(0., -3., 0.);
    a.alignment_point = Vector3::ZERO;
    // Left anchors at the start of the text, so group 11 at the block origin
    // only carries the vertical offset and a new value cannot move group 10.
    for vertical in [
        VerticalAlignment::Baseline,
        VerticalAlignment::Bottom,
        VerticalAlignment::Middle,
        VerticalAlignment::Top,
    ] {
        a.set_alignment(HorizontalAlignment::Left, vertical);
        assert_eq!(anchor_fraction(&a), None, "{vertical:?}");
        assert_eq!(anchored_start(&doc, &a, "AA", "AAAAAAAA"), a.insertion_point);
    }
}

#[test]
fn middle_attribute_shifts_by_half_the_advance_whatever_group_73_says() {
    let doc = CadDocument::new();
    for vertical in [VerticalAlignment::Baseline, VerticalAlignment::Top] {
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.set_alignment(HorizontalAlignment::Middle, vertical);
        a.insertion_point = Vector3::new(-8., -2., 0.);
        a.alignment_point = Vector3::ZERO;
        assert_eq!(
            anchor_fraction(&a).map(|j| j.align_x),
            Some(0.5),
            "{vertical:?}"
        );
        replace_value(&doc, &mut a, "AAAA".into(), None);
        assert!(near(a.insertion_point, Vector3::new(-16., -2., 0.)), "{vertical:?}");
        assert_eq!(a.alignment_point, Vector3::ZERO);
    }
}

#[test]
fn right_attribute_far_from_the_origin_keeps_full_precision() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "AA");
    a.horizontal_alignment = HorizontalAlignment::Right;
    a.insertion_point = Vector3::new(1e9 - 16., 1e9, 0.);
    a.alignment_point = Vector3::new(1e9, 1e9, 0.);
    replace_value(&doc, &mut a, "A".into(), None);
    assert!(near(a.insertion_point, Vector3::new(1e9 - 8., 1e9, 0.)));
    assert_eq!(a.alignment_point, Vector3::new(1e9, 1e9, 0.));
}

#[test]
fn centered_attribute_rotates_along_the_text_baseline_only() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "AA");
    a.horizontal_alignment = HorizontalAlignment::Middle;
    a.rotation = std::f64::consts::FRAC_PI_2;
    a.insertion_point = Vector3::new(3., -8., 2.);
    a.alignment_point = Vector3::new(0., 0., 2.);
    replace_value(&doc, &mut a, "A".into(), None);
    assert!(near(a.insertion_point, Vector3::new(3., -4., 2.)));
    assert_eq!(a.alignment_point, Vector3::new(0., 0., 2.));
}

#[test]
fn centered_attribute_without_a_measurable_default_uses_text_scale() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "");
    a.horizontal_alignment = HorizontalAlignment::Center;
    a.height = 4.;
    a.width_factor = 1.5;
    a.text_generation_flags = 2; // Backwards
    a.insertion_point = Vector3::new(0., -2., 0.);
    replace_value(&doc, &mut a, "标签".into(), None);
    assert_eq!(a.insertion_point, Vector3::new(6., -2., 0.));
    // Left anchors at group 10; Aligned and Fit rescale instead of moving it.
    for alignment in [
        HorizontalAlignment::Left,
        HorizontalAlignment::Aligned,
        HorizontalAlignment::Fit,
    ] {
        a.horizontal_alignment = alignment;
        assert_eq!(anchored_start(&doc, &a, &a.value, "X"), a.insertion_point);
    }
}

#[test]
fn right_attribute_moves_its_start_by_the_whole_advance() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "AA");
    a.horizontal_alignment = HorizontalAlignment::Right;
    a.rotation = std::f64::consts::FRAC_PI_2;
    a.insertion_point = Vector3::new(3., -16., 2.);
    a.alignment_point = Vector3::new(0., 0., 2.);
    replace_value(&doc, &mut a, "A".into(), None);
    // The baseline runs along +Y; the perpendicular X offset of 3 stays.
    assert!(near(a.insertion_point, Vector3::new(3., -8., 2.)));
    assert_eq!(a.alignment_point, Vector3::new(0., 0., 2.));
    replace_value(&doc, &mut a, "AAAA".into(), None);
    assert!(near(a.insertion_point, Vector3::new(3., -32., 2.)));
}

#[test]
fn right_attribute_without_a_measurable_default_uses_the_whole_text_scale() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "");
    a.horizontal_alignment = HorizontalAlignment::Right;
    a.height = 4.;
    a.width_factor = 1.5;
    a.text_generation_flags = 2; // Backwards
    a.insertion_point = Vector3::new(0., -2., 0.);
    replace_value(&doc, &mut a, "标签".into(), None);
    assert_eq!(a.insertion_point, Vector3::new(12., -2., 0.));
}

#[test]
fn coincident_points_take_the_box_height_before_group_11_932() {
    let doc = CadDocument::new();
    let anchor = Vector3::new(10., 20., 0.);
    // Middle (72 = 4) centres the box both ways, whatever group 73 says.
    // Two CJK glyphs advance two text heights: 4 units before group 11.
    let cases = [
        (HorizontalAlignment::Middle, VerticalAlignment::Baseline, 0, [6., 18.]),
        (HorizontalAlignment::Center, VerticalAlignment::Baseline, 0, [6., 20.]),
        (HorizontalAlignment::Center, VerticalAlignment::Top, 0, [6., 16.]),
        (HorizontalAlignment::Right, VerticalAlignment::Middle, 0, [2., 18.]),
        // Upside down (flag 4) hangs the box below group 11.
        (HorizontalAlignment::Center, VerticalAlignment::Top, 4, [6., 24.]),
        // Backwards (flag 2) puts the advance after group 11.
        (HorizontalAlignment::Right, VerticalAlignment::Baseline, 2, [18., 20.]),
    ];
    for (h, v, flags, [x, y]) in cases {
        for old in ["AA", ""] {
            let mut a = AttributeEntity::simple("TAG", old);
            a.set_alignment(h, v);
            a.height = 4.;
            a.text_generation_flags = flags;
            a.insertion_point = anchor;
            a.alignment_point = anchor;
            replace_value(&doc, &mut a, "标签".into(), None);
            assert_eq!(a.insertion_point, Vector3::new(x, y, 0.), "{h:?} {v:?} {old:?}");
            assert_eq!(a.alignment_point, anchor);
        }
    }
    // Left keeps its start at every height, even with both groups stored.
    for v in [VerticalAlignment::Middle, VerticalAlignment::Top] {
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.set_alignment(HorizontalAlignment::Left, v);
        a.insertion_point = anchor;
        a.alignment_point = anchor;
        assert_eq!(anchored_start(&doc, &a, "AA", "标签"), anchor, "{v:?}");
    }
}

#[test]
fn rotated_coincident_points_rise_across_the_baseline_932() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "");
    a.set_alignment(HorizontalAlignment::Middle, VerticalAlignment::Baseline);
    a.height = 4.;
    a.rotation = std::f64::consts::FRAC_PI_2;
    a.insertion_point = Vector3::new(10., 20., 0.);
    a.alignment_point = a.insertion_point;
    replace_value(&doc, &mut a, "标签".into(), None);
    // The baseline runs along +Y and the text's up along -X.
    assert!(near(a.insertion_point, Vector3::new(12., 16., 0.)), "{:?}", a.insertion_point);
}

#[test]
fn anchored_start_keeps_group_10_for_unchanged_multiline_or_overflowing_values() {
    let doc = CadDocument::new();
    let mut a = AttributeEntity::simple("TAG", "AA");
    a.horizontal_alignment = HorizontalAlignment::Right;
    a.insertion_point = Vector3::new(-16., 0., 0.);
    assert_eq!(anchored_start(&doc, &a, "AA", "AA"), a.insertion_point);
    a.insertion_point = Vector3::new(-f64::MAX, 0., 0.);
    a.alignment_point = Vector3::new(f64::MAX, 0., 0.);
    assert_eq!(anchored_start(&doc, &a, "AA", "A"), a.insertion_point);
    a.insertion_point = Vector3::new(-16., 0., 0.);
    a.alignment_point = Vector3::ZERO;
    a.is_multiline = true;
    assert_eq!(anchored_start(&doc, &a, "AA", "A"), a.insertion_point);
}

#[test]
fn start_fallback_uses_group_41_outside_the_preview_range_932() {
    // Coincident points and empty defaults scale the box by group 41 itself.
    // AutoCAD regenerates with any positive width factor, so the preview's
    // [0.30, 2.0] display clamp and its 0.1 floor must not move a stored start.
    let doc = CadDocument::new();
    let anchor = Vector3::new(10., 20., 0.);
    // 0.5 sits inside the preview range as a control; the others fall outside it.
    for wf in [0.0625, 0.125, 0.25, 0.5, 3., 100.] {
        // Two CJK glyphs advance two text heights: 8 units at width factor 1.
        let advance = 8. * wf;
        for (h, v, x, y) in [
            (HorizontalAlignment::Right, VerticalAlignment::Baseline, 10. - advance, 20.),
            (HorizontalAlignment::Middle, VerticalAlignment::Baseline, 10. - advance / 2., 18.),
        ] {
            for old in ["AA", ""] {
                let mut a = AttributeEntity::simple("TAG", old);
                a.set_alignment(h, v);
                a.height = 4.;
                a.width_factor = wf;
                a.insertion_point = anchor;
                a.alignment_point = anchor;
                replace_value(&doc, &mut a, "标签".into(), None);
                let expected = Vector3::new(x, y, 0.);
                assert_eq!(a.insertion_point, expected, "{wf} {h:?} {old:?}");
                assert_eq!(a.alignment_point, anchor);
            }
        }
        // An empty default with its start cached below group 11 keeps that rise.
        let mut a = AttributeEntity::simple("TAG", "");
        a.horizontal_alignment = HorizontalAlignment::Center;
        a.height = 4.;
        a.width_factor = wf;
        a.insertion_point = Vector3::new(0., -2., 0.);
        replace_value(&doc, &mut a, "标签".into(), None);
        assert_eq!(a.insertion_point, Vector3::new(-advance / 2., -2., 0.), "{wf}");
    }
}

#[test]
fn start_fallback_reads_the_style_only_for_an_unusable_group_41_932() {
    let mut doc = CadDocument::new();
    let style = doc.text_styles.get_mut("Standard").expect("default text style");
    style.width_factor = 0.125;
    style.height = 5.;
    let anchor = Vector3::new(10., 20., 0.);
    let start = |wf: f64, height: f64| {
        let mut a = AttributeEntity::simple("TAG", "");
        a.text_style = "Standard".into();
        a.horizontal_alignment = HorizontalAlignment::Right;
        a.height = height;
        a.width_factor = wf;
        a.insertion_point = anchor;
        a.alignment_point = anchor;
        replace_value(&doc, &mut a, "标签".into(), None);
        a.insertion_point
    };
    // An explicit group 41 wins, 1 included: AutoCAD copied the STYLE's factor
    // into it when the text was created and does not apply the STYLE again.
    assert_eq!(start(1., 4.), Vector3::new(2., 20., 0.));
    assert_eq!(start(3., 4.), Vector3::new(-14., 20., 0.));
    // A value no CAD writer accepts falls back to the STYLE's factor, and a
    // missing height to the STYLE's fixed height.
    for bad in [0., -2., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(start(bad, 4.), Vector3::new(9., 20., 0.), "{bad}");
        assert_eq!(start(bad, 0.), Vector3::new(8.75, 20., 0.), "{bad}");
    }
}

/// A Right ATTDEF in a block whose INSERT scales X and Y differently:
/// `template_starts` must compare against the text frame `attach` writes
/// through `place_attribute`, or a pre-#932 instance is never recognised (#932, #995).
#[test]
fn template_start_recovers_through_the_scaled_insert_frame_932() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let mut def = AttributeDefinition::new("ID".into(), "ID".into(), "AA".into())
        .with_position(Vector3::new(-16., -2., 0.))
        .with_height(4.);
    def.set_alignment(HorizontalAlignment::Right, VerticalAlignment::Baseline);
    def.alignment_point = Vector3::ZERO;
    def.common.owner_handle = block.handle;
    let template = def.clone();
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::AttributeDefinition(def)).unwrap();
    let insert = |sx: f64, sy: f64| {
        Insert::new("PART", Vector3::new(20., 30., 0.))
            .with_scale(sx, sy, 1.)
            .with_rotation(std::f64::consts::FRAC_PI_2)
    };
    let values = Values::from([("ID".to_owned(), "A".to_owned())]);
    for (sx, sy) in [(1., 1.), (2., 0.5), (0.5, 3.)] {
        let mut ins = insert(sx, sy);
        attach(&mut doc, &mut ins, Values::new()).unwrap();
        // A writer before #932 changed the value but kept the default's start.
        let stale = ins.attributes[0].insertion_point;
        ins.attributes[0].set_value("AAAA");
        let expected = super::placed(&doc, &ins, &template, Some("A".into()))
            .unwrap()
            .insertion_point;
        assert!(!near(expected, stale), "{sx} {sy}: the new value must move the start");
        let starts = template_starts(&doc, &ins, &values);
        assert_eq!(starts.get("ID").copied(), Some(expected), "{sx} {sy}");
        // A changed width factor is the user's own layout, never the template's.
        let mut widened = ins.clone();
        widened.attributes[0].width_factor *= 2.;
        assert!(template_starts(&doc, &widened, &values).is_empty(), "{sx} {sy}");
        // So is a moved anchor.
        ins.attributes[0].alignment_point.x += 1.;
        assert!(template_starts(&doc, &ins, &values).is_empty(), "{sx} {sy}");
    }
    // A frame no CAD reader can regenerate is neither attached nor recalibrated.
    let mut overflow = insert(1., f64::MAX);
    assert!(attach(&mut doc, &mut overflow, Values::new()).is_err());
    let mut ins = insert(1., 1.);
    attach(&mut doc, &mut ins, Values::new()).unwrap();
    ins.attributes[0].set_value("AAAA");
    let ins = ins.with_scale(1., f64::MAX, 1.);
    assert!(template_starts(&doc, &ins, &values).is_empty());
}

/// The ATTRIB a block with one `h`/`v` ATTDEF shows in an INSERT mirrored in X.
fn mirrored_child(
    h: HorizontalAlignment,
    v: VerticalAlignment,
    flags: i16,
    [start, anchor]: [Vector3; 2],
    mirror_text: bool,
) -> AttributeEntity {
    let mut doc = CadDocument::new();
    doc.header.mirror_text = mirror_text;
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    // Two CJK glyphs: the estimate advances two text heights, 8 units.
    let mut def = AttributeDefinition::new("ID".into(), "ID".into(), "标签".into())
        .with_position(start)
        .with_height(4.);
    def.set_alignment(h, v);
    def.alignment_point = anchor;
    def.text_generation_flags = flags;
    def.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::AttributeDefinition(def)).unwrap();
    let mut ins = Insert::new("PART", Vector3::ZERO).with_scale(-1., 1., 1.);
    attach(&mut doc, &mut ins, Values::new()).unwrap();
    ins.attributes.remove(0)
}

/// MIRRTEXT 0 keeps text readable and moves it by its advance. The stored group 10
/// to group 11 offset calibrates that advance (10 here, where the estimate says
/// 8), so a justified start keeps its share of it before the mirrored anchor.
#[test]
fn readable_mirror_keeps_the_calibrated_advance_before_group_11_932() {
    use HorizontalAlignment::{Center, Middle, Right};
    use VerticalAlignment::Baseline;
    let p = |x: f64, y: f64| Vector3::new(x, y, 0.);
    let anchor = p(10., 0.);
    let cases = [
        // (72, 73, flags, group 10 in the block, readable group 10, group 11)
        (Center, Baseline, 0, p(5., 0.), p(-15., 0.), p(-10., 0.)),
        (Middle, Baseline, 0, p(5., -2.), p(-15., -2.), p(-10., 0.)),
        // Right covers the mirrored box, so its end moves to the old start.
        (Right, Baseline, 0, p(0., 0.), p(-10., 0.), p(0., 0.)),
        // Backwards (flag 2) runs the advance from group 10 towards -X.
        (Center, Baseline, 2, p(15., 0.), p(-5., 0.), p(-10., 0.)),
    ];
    for (h, v, flags, start, readable, end) in cases {
        let a = mirrored_child(h, v, flags, [start, anchor], false);
        assert_eq!(a.text_generation_flags & 2, flags & 2, "{h:?} {flags}");
        assert!(near(a.insertion_point, readable), "{h:?} {flags}: {:?}", a.insertion_point);
        assert!(near(a.alignment_point, end), "{h:?} {flags}: {:?}", a.alignment_point);
        // The readable start still sits at the justification's share of the advance.
        let sign = if flags & 2 != 0 { -1. } else { 1. };
        let offset = (a.alignment_point.x - a.insertion_point.x) * sign;
        let share = attrib_justification(h, v).align_x;
        assert!((offset - share * 10.).abs() < 1e-9, "{h:?} {flags}: {offset}");
        // MIRRTEXT 1 reflects the glyphs instead and moves neither point.
        let reflected = mirrored_child(h, v, flags, [start, anchor], true);
        assert_eq!(reflected.text_generation_flags & 2, (flags ^ 2) & 2, "{h:?}");
        assert!(near(reflected.insertion_point, p(-start.x, start.y)), "{h:?} {flags}");
        assert!(near(reflected.alignment_point, p(-anchor.x, 0.)), "{h:?} {flags}");
    }
}

/// Without a stored offset (Left, or both groups at the anchor) the advance is the
/// deterministic estimate at the entity's own height, never acadrust's 0.6 per glyph.
/// A Left ATTRIB anchored at group 11 keeps group 11 on the start's side of the text.
#[test]
fn readable_mirror_moves_a_left_attribute_and_its_anchor_by_the_estimate_932() {
    use HorizontalAlignment::Left;
    use VerticalAlignment::{Baseline, Bottom, Middle, Top};
    let p = |x: f64, y: f64| Vector3::new(x, y, 0.);
    let estimate = cad_kernel::estimate_cad_text_width("标签", 4., 1.);
    assert!((estimate - 8.).abs() < 1e-9, "{estimate}");
    for (v, below) in [(Top, 4.), (Middle, 2.), (Bottom, 0.)] {
        let a = mirrored_child(Left, v, 0, [p(10., -below), p(10., 0.)], false);
        assert!(near(a.insertion_point, p(-18., -below)), "{v:?}: {:?}", a.insertion_point);
        assert!(near(a.alignment_point, p(-18., 0.)), "{v:?}: {:?}", a.alignment_point);
        // MIRRTEXT 1 keeps both points where the reflection puts them.
        let reflected = mirrored_child(Left, v, 0, [p(10., -below), p(10., 0.)], true);
        assert!(near(reflected.insertion_point, p(-10., -below)), "{v:?}");
        assert!(near(reflected.alignment_point, p(-10., 0.)), "{v:?}");
    }
    // Left/Baseline has no group 11 to carry.
    let a = mirrored_child(Left, Baseline, 0, [p(10., 0.), Vector3::ZERO], false);
    assert!(near(a.insertion_point, p(-18., 0.)), "{:?}", a.insertion_point);
    assert_eq!(a.alignment_point, Vector3::ZERO);
}
