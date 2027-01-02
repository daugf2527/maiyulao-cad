use super::*;
use crate::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{entities::AttributeDefinition, tables::BlockRecord, DwgReader, DxfReader};

fn placed(sx: f64, sy: f64, degrees: f64, mirror: bool) -> AttributeEntity {
    placed_value(sx, sy, degrees, mirror, Values::new())
}

fn placed_value(sx: f64, sy: f64, degrees: f64, mirror: bool, values: Values) -> AttributeEntity {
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
    doc.add_entity(EntityType::AttributeDefinition(Box::new(def)))
        .unwrap();
    let mut ins = Insert::new("PART", Vector3::new(20., 30., 0.))
        .with_scale(sx, sy, 1.)
        .with_rotation(std::f64::consts::FRAC_PI_2);
    attach(&mut doc, &mut ins, values).unwrap();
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
    assert!(place_attribute(&mut attr, &ins, false, created_text().source()).is_err());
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

fn part_definition(degrees: f64) -> AttributeDefinition {
    let mut def = AttributeDefinition::new("ID".into(), "ID".into(), "A".into())
        .with_position(Vector3::new(2., 3., 0.))
        .with_height(2.5)
        .with_rotation_degrees(degrees);
    def.width_factor = 0.75;
    def
}

// Decompile predicts replay with `derived_attribute` (#1013), so it must be
// exactly what `attach` places, mirrored or not, under either MIRRTEXT.
#[test]
fn derived_attribute_is_what_attach_places_under_either_mirrtext() {
    let created = created_text();
    let text = created.source();
    for mirror in [false, true] {
        for (sx, sy) in [(2., 0.5), (-2., 0.5), (2., -0.5), (-2., -0.5), (-1e4, 1e-3)] {
            for degrees in [0., 30., 90., 271.] {
                let attached = placed(sx, sy, degrees, mirror);
                let ins = Insert::new("PART", Vector3::new(20., 30., 0.))
                    .with_scale(sx, sy, 1.)
                    .with_rotation(std::f64::consts::FRAC_PI_2);
                let derived =
                    derived_attribute(&part_definition(degrees), None, Vector3::ZERO, &ins, mirror, text)
                        .unwrap();
                let case = format!("scale ({sx}, {sy}) at {degrees} deg, MIRRTEXT={mirror}");
                assert_eq!(derived.value, attached.value, "{case}");
                assert_eq!(derived.insertion_point, attached.insertion_point, "{case}");
                assert_eq!(derived.alignment_point, attached.alignment_point, "{case}");
                assert_eq!(derived.rotation, attached.rotation, "{case}");
                assert_eq!(derived.height, attached.height, "{case}");
                assert_eq!(derived.width_factor, attached.width_factor, "{case}");
                assert_eq!(derived.oblique_angle, attached.oblique_angle, "{case}");
                assert_eq!(
                    derived.text_generation_flags & 6,
                    attached.text_generation_flags & 6,
                    "{case}"
                );
            }
        }
    }
}

// A reflection that keeps text readable (MIRRTEXT=0) moves the start point
// back by the text's own advance, so the value is part of what `attach`
// places. Decompile derives with the value replay passes (#1013).
#[test]
fn derived_attribute_places_the_value_attach_places() {
    let created = created_text();
    let text = created.source();
    let wide = "W".repeat(255);
    let values = ["", "A", "x", "图号A", wide.as_str()];
    for mirror in [false, true] {
        for (sx, sy) in [(-2., 0.5), (-1., 1.), (-1e4, 1e-3), (-1e-3, 1e4), (2., -0.5), (-2., -0.5)] {
            for degrees in [0., 90., 271.] {
                for value in values {
                    let given = Values::from([("id".to_owned(), value.to_owned())]);
                    let attached = placed_value(sx, sy, degrees, mirror, given);
                    let ins = Insert::new("PART", Vector3::new(20., 30., 0.))
                        .with_scale(sx, sy, 1.)
                        .with_rotation(std::f64::consts::FRAC_PI_2);
                    let derived = derived_attribute(
                        &part_definition(degrees),
                        Some(value.to_owned()),
                        Vector3::ZERO,
                        &ins,
                        mirror,
                        text,
                    )
                    .unwrap();
                    let case = format!("{value:?} at scale ({sx}, {sy}), {degrees} deg, MIRRTEXT={mirror}");
                    assert_eq!(derived.value, value, "{case}");
                    assert_eq!(derived.insertion_point, attached.insertion_point, "{case}");
                    assert_eq!(derived.alignment_point, attached.alignment_point, "{case}");
                    assert_eq!(derived.rotation, attached.rotation, "{case}");
                }
            }
        }
    }
    // The advance only moves a readable text reflected across its baseline
    // direction; a glyph reflection or a reflection along it keeps the start.
    let start = |sx: f64, sy: f64, mirror: bool, value: &str| {
        let ins = Insert::new("PART", Vector3::new(20., 30., 0.)).with_scale(sx, sy, 1.);
        derived_attribute(&part_definition(0.), Some(value.into()), Vector3::ZERO, &ins, mirror, text)
            .unwrap()
            .insertion_point
    };
    assert_ne!(start(-2., 0.5, false, "A"), start(-2., 0.5, false, "AAAA"));
    assert_ne!(start(-2., 0.5, false, ""), start(-2., 0.5, false, "A"));
    assert_eq!(start(-2., 0.5, true, "A"), start(-2., 0.5, true, "AAAA"));
    assert_eq!(start(2., -0.5, false, "A"), start(2., -0.5, false, "AAAA"));
    assert_eq!(start(2., 0.5, false, "A"), start(2., 0.5, false, "AAAA"));
    // With no value `attach` places the definition's default.
    let ins = Insert::new("PART", Vector3::ZERO).with_scale(-2., 0.5, 1.);
    let default = derived_attribute(&part_definition(0.), None, Vector3::ZERO, &ins, false, text).unwrap();
    let given = derived_attribute(&part_definition(0.), Some("A".into()), Vector3::ZERO, &ins, false, text)
        .unwrap();
    assert_eq!(default.insertion_point, given.insertion_point);
}

#[test]
fn derived_attribute_refuses_frames_attach_refuses() {
    let created = created_text();
    let text = created.source();
    let def = part_definition(15.);
    for (sx, sy) in [(1., f64::MAX), (-f64::MAX, 1.), (f64::MAX, -f64::MAX)] {
        let ins = Insert::new("PART", Vector3::ZERO).with_scale(sx, sy, 1.);
        for mirror in [false, true] {
            assert!(
                derived_attribute(&def, None, Vector3::ZERO, &ins, mirror, text).is_err(),
                "scale ({sx}, {sy}), MIRRTEXT={mirror}"
            );
        }
    }
}

// Decompile derives mirrored ATTRIBs under `created_mirror_text`, so it must be
// the MIRRTEXT a drawing replay creates and saves.
#[test]
fn created_mirror_text_is_the_mirrtext_a_created_drawing_saves() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..Default::default()
    };
    eval_cad_script(
        r#"
const d = new cad.Drawing({ units: "mm" });
d.line(0, 0, 1, 1);
d.save("created.dxf");
d.save("created.dwg");
"#,
        &opts,
    )
    .unwrap();
    let dxf = DxfReader::from_file(dir.path().join("created.dxf")).unwrap().read().unwrap();
    let dwg = DwgReader::from_file(dir.path().join("created.dwg")).unwrap().read().unwrap();
    assert_eq!(dxf.header.mirror_text, created_mirror_text());
    assert_eq!(dwg.header.mirror_text, created_mirror_text());
}

fn extent(corners: [(f64, f64); 4]) -> [f64; 4] {
    let xs = corners.map(|c| c.0);
    let ys = corners.map(|c| c.1);
    let lo = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
    let hi = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
    [lo(xs), lo(ys), hi(xs), hi(ys)]
}

fn shown_extent(attr: &AttributeEntity) -> [f64; 4] {
    styled_extent(attr, created_text().source())
}

/// The box `query` reports for a shown ATTRIB, its value decoded with its style font.
fn styled_extent(attr: &AttributeEntity, text: TextSource<'_>) -> [f64; 4] {
    extent(crate::geometry_core::attribute_corners_2d(attr, text).expect("visible ATTRIB"))
}

/// An absolute tolerance from the 120 glyph height of `label`: far above the
/// rounding at these coordinates and far below any per-character width error.
const EXTENT_TOL: f64 = 120. * 1e-9;

fn same_extent(actual: [f64; 4], expected: [f64; 4], case: &str) {
    for (a, e) in actual.into_iter().zip(expected) {
        assert!((a - e).abs() <= EXTENT_TOL, "{case}: {actual:?} != {expected:?}");
    }
}

fn label(value: &str, h: HorizontalAlignment, v: VerticalAlignment) -> AttributeEntity {
    let mut a = AttributeEntity::simple("NO", value);
    a.height = 120.;
    a.width_factor = 0.8;
    a.insertion_point = Vector3::new(60., 100., 0.);
    a.alignment_point = Vector3::new(60., 100., 0.);
    a.horizontal_alignment = h;
    a.vertical_alignment = v;
    a
}

const LABELS: [&str; 7] = ["A-101", "主卧 15.2m²", "WC", "M1021", "1500x2100", "iiii", "WWWW"];

// MIRRTEXT=0 keeps an ATTRIB readable: its box must be the reflection of the box
// `query` reports, as for TEXT, so it moves by its own measured advance and never
// by a per-character estimate (#1331). Centered and middle anchors do not depend
// on the width at all and stay exact as before.
#[test]
fn readable_mirror_moves_each_attribute_by_its_own_measured_advance() {
    use HorizontalAlignment as H;
    use VerticalAlignment as V;
    let created = created_text();
    let text = created.source();
    let axis = Transform::from_mirror_line(Vector3::new(7., 0., 0.), Vector3::new(7., 1., 0.));
    for (h, v) in [
        (H::Left, V::Baseline),
        (H::Left, V::Bottom),
        (H::Left, V::Middle),
        (H::Left, V::Top),
        (H::Right, V::Baseline),
        (H::Right, V::Top),
        (H::Center, V::Baseline),
        (H::Middle, V::Middle),
    ] {
        for value in LABELS {
            let mut attr = label(value, h, v);
            let before = shown_extent(&attr);
            mirror_attribute(&mut attr, &axis, false, text);
            let case = format!("{value:?} {h:?}/{v:?}");
            assert_eq!(attr.text_generation_flags & 6, 0, "{case} must stay readable");
            same_extent(
                shown_extent(&attr),
                [14. - before[2], before[1], 14. - before[0], before[3]],
                &case,
            );
        }
    }
}

// Across the baseline direction a readable reflection keeps the start, and under
// MIRRTEXT=1 the glyphs reflect in place: no width is involved either way, so the
// value does not change where the text starts.
#[test]
fn mirror_without_a_swapped_start_ignores_the_advance() {
    use HorizontalAlignment as H;
    use VerticalAlignment as V;
    let created = created_text();
    let text = created.source();
    let start = |value: &str, axis: &Transform, mirror_text: bool| {
        let mut attr = label(value, H::Left, V::Baseline);
        mirror_attribute(&mut attr, axis, mirror_text, text);
        attr.insertion_point
    };
    let across_y = Transform::from_mirror_line(Vector3::ZERO, Vector3::UNIT_Y);
    let across_x = Transform::from_mirror_line(Vector3::ZERO, Vector3::UNIT_X);
    assert_eq!(start("WC", &across_y, true), start("WWWW", &across_y, true));
    let reflected = start("WC", &across_y, true);
    close(reflected.x, -60.);
    close(reflected.y, 100.);
    assert_eq!(start("WC", &across_x, false).x, start("WWWW", &across_x, false).x);
    assert_ne!(start("WC", &across_y, false), start("WWWW", &across_y, false));
}

// A hidden ATTRIB still keeps its place for when it is shown again, and an ATTRIB
// with nothing to measure falls back to the estimate instead of being refused.
#[test]
fn hidden_and_blank_attributes_mirror_like_shown_ones() {
    use HorizontalAlignment as H;
    use VerticalAlignment as V;
    let created = created_text();
    let text = created.source();
    let axis = Transform::from_mirror_line(Vector3::ZERO, Vector3::UNIT_Y);
    for value in LABELS {
        let mut shown = label(value, H::Left, V::Top);
        let mut hidden = shown.clone();
        hidden.flags.invisible = true;
        mirror_attribute(&mut shown, &axis, false, text);
        mirror_attribute(&mut hidden, &axis, false, text);
        assert_eq!(hidden.insertion_point, shown.insertion_point, "{value:?}");
        assert_eq!(hidden.alignment_point, shown.alignment_point, "{value:?}");
    }
    for value in ["", "   "] {
        let mut blank = label(value, H::Left, V::Baseline);
        mirror_attribute(&mut blank, &axis, false, text);
        let p = blank.insertion_point;
        assert!(p.x.is_finite() && p.y.is_finite() && p.x <= -60. + 1e-9, "{value:?}: {p:?}");
    }
}

// Display policy belongs to the caller: a hidden multiline ATTRIB is measured by
// its laid-out label exactly as when shown, so editing and `$ATTMODE=2` agree.
#[test]
fn hidden_multiline_attribute_is_measured_like_a_shown_one() {
    use acadrust::entities::MText;
    let created = created_text();
    let text = created.source();
    let mut shown = label("A", HorizontalAlignment::Left, VerticalAlignment::Baseline);
    let rows = MText::with_value(r"WIDE ROW\PB", Vector3::new(60., 100., 0.)).with_height(120.);
    shown.embedded_mtext = Some(Box::new(rows));
    let mut hidden = shown.clone();
    hidden.flags.invisible = true;
    let width = readable_width(&shown, text).expect("laid-out label");
    let single = readable_width(&label("A", HorizontalAlignment::Left, VerticalAlignment::Baseline), text);
    assert!(width > single.expect("single-line label"), "{width} vs {single:?}");
    assert_eq!(readable_width(&hidden, text), Some(width));
    assert_eq!(styled_extent(&hidden, text), styled_extent(&shown, text));
}

// `attach` reflects the ATTRIBs of a negatively scaled INSERT with the same
// measurement: under MIRRTEXT=0 each box is the reflection of the box the
// unreflected INSERT places, about the INSERT's reflected axis.
#[test]
fn negative_scale_places_each_attribute_at_its_measured_reflection() {
    for degrees in [0., 90., 271.] {
        for value in LABELS {
            let given = || Values::from([("id".to_owned(), value.to_owned())]);
            let plain = shown_extent(&placed_value(1., 1., degrees, false, given()));
            let flipped = shown_extent(&placed_value(-1., 1., degrees, false, given()));
            // The INSERT at (20, 30) turns 90°, so its local Y axis is the line y = 30.
            same_extent(
                flipped,
                [plain[0], 60. - plain[3], plain[2], 60. - plain[1]],
                &format!("{value:?} at {degrees} deg"),
            );
        }
    }
}

/// A style whose SHX font decodes rebar codes: `%%130` draws "Φ(Ⅰ)" in it.
///
/// The AEC domain pack decodes those codes through the hook every CLI, MCP and PyO3
/// entry registers before it reads or draws text, `query` and `d.mirror` alike. A unit
/// test enters through none of them, and nextest runs each test in a process of its
/// own, so register the hooks here as those entries do; without them both sides read
/// the code as its plain code-page character and the styled case tests nothing.
#[cfg(feature = "domain-packs")]
fn rebar_document() -> CadDocument {
    crate::ensure_domain_hooks_registered();
    let mut doc = CadDocument::new();
    let mut style = acadrust::tables::TextStyle::new("REBAR");
    style.font_file = "tssdeng.shx".into();
    doc.text_styles.add(style).unwrap();
    doc
}

// A value is measured with the font of its style, as `query` decodes it: under a
// rebar SHX `%%130` is a wider run of glyphs than the same code read without it,
// so the box after a readable reflection is the reflection of the styled box.
#[cfg(feature = "domain-packs")]
#[test]
fn readable_mirror_measures_the_value_with_its_style_font() {
    use HorizontalAlignment as H;
    use VerticalAlignment as V;
    let doc = rebar_document();
    let decode = DocDecodeCtx::from_doc(&doc, None);
    let styled = TextSource { doc: &doc, decode: &decode };
    let created = created_text();
    let axis = Transform::from_mirror_line(Vector3::new(7., 0., 0.), Vector3::new(7., 1., 0.));
    for value in ["%%13012@150", "2%%13225", "%%13416@200(4)"] {
        for (h, v) in [(H::Left, V::Baseline), (H::Left, V::Top), (H::Right, V::Baseline)] {
            let mut attr = label(value, h, v);
            attr.text_style = "REBAR".into();
            let before = styled_extent(&attr, styled);
            // The code really decodes wider under the style, so the font decides the move.
            let plain = styled_extent(&attr, created.source());
            assert!(before[2] - before[0] > plain[2] - plain[0] + 1., "{value:?}: {before:?} vs {plain:?}");
            let case = format!("{value:?} {h:?}/{v:?}");
            let mut unstyled = attr.clone();
            mirror_attribute(&mut attr, &axis, false, styled);
            same_extent(
                styled_extent(&attr, styled),
                [14. - before[2], before[1], 14. - before[0], before[3]],
                &case,
            );
            // A left-aligned start moves by the advance: measured without the style
            // font it would land a whole width error away from the styled box.
            if h == H::Left {
                mirror_attribute(&mut unstyled, &axis, false, created.source());
                let off = styled_extent(&unstyled, styled);
                assert!((off[0] - (14. - before[2])).abs() > 1., "{case}: {off:?}");
            }
        }
    }
}

// `attach` reads the value with the style of its definition, so a negatively scaled
// INSERT places a rebar label at the reflection of the box `query` reports.
#[cfg(feature = "domain-packs")]
#[test]
fn attach_reflects_a_styled_value_by_its_styled_advance() {
    let place = |sx: f64| {
        let mut doc = rebar_document();
        doc.header.mirror_text = false;
        let mut block = BlockRecord::new("BAR");
        block.handle = doc.allocate_handle();
        let mut def = AttributeDefinition::new("NO".into(), "NO".into(), "X".into())
            .with_position(Vector3::new(2., 3., 0.))
            .with_height(2.5);
        def.common.owner_handle = block.handle;
        def.text_style = "REBAR".into();
        doc.block_records.add(block).unwrap();
        doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap();
        let mut ins = Insert::new("BAR", Vector3::new(20., 30., 0.)).with_scale(sx, 1., 1.);
        let values = Values::from([("NO".to_owned(), "%%13012@150".to_owned())]);
        attach(&mut doc, &mut ins, values).unwrap();
        let decode = DocDecodeCtx::from_doc(&doc, None);
        styled_extent(&ins.attributes[0], TextSource { doc: &doc, decode: &decode })
    };
    let (plain, flipped) = (place(1.), place(-1.));
    // The code really decodes wider under the style, so the font decides the move.
    let mut unstyled = AttributeEntity::simple("NO", "%%13012@150");
    unstyled.height = 2.5;
    unstyled.insertion_point = Vector3::new(20., 30., 0.);
    let narrow = styled_extent(&unstyled, created_text().source());
    assert!(plain[2] - plain[0] > narrow[2] - narrow[0] + 0.1, "{plain:?} vs {narrow:?}");
    // The INSERT at x = 20 reflects across its local Y axis, the line x = 20.
    same_extent(flipped, [40. - plain[2], plain[1], 40. - plain[0], plain[3]], "rebar label");
}

#[test]
fn middle_attribute_shifts_by_half_the_advance_and_ignores_group_73_field_length() {
    let mut doc = CadDocument::new();
    let mut attr = AttributeEntity::simple("MID", "AA");
    attr.height = 10.;
    attr.width_factor = 1.;
    attr.field_length = 99;
    attr.set_alignment(HorizontalAlignment::Center, VerticalAlignment::Middle);
    attr.alignment_point = Vector3::new(100., 30., 0.);
    attr.insertion_point = Vector3::new(100., 30., 0.);
    let decode = DocDecodeCtx::from_doc(&doc, None);
    let text = TextSource { doc: &doc, decode: &decode };
    let start_ww = anchored_start(&doc, &attr, "AA", "WW", text);
    assert!((start_ww.x - 100.).abs() > 1., "start_ww={start_ww:?}");
    assert!((start_ww.y - 25.).abs() < 1e-6, "group 74 Middle must lift by h/2: {start_ww:?}");
    // Group 73 field_length has zero effect on the alignment shift.
    attr.field_length = 0;
    let start_no_73 = anchored_start(&doc, &attr, "AA", "WW", text);
    assert!((start_ww.x - start_no_73.x).abs() < 1e-12 && (start_ww.y - start_no_73.y).abs() < 1e-12);
    // An explicit origin group 11 is a real anchor (#1233).
    attr.alignment_point = Vector3::ZERO;
    attr.insertion_point = Vector3::ZERO;
    let start_org = anchored_start(&doc, &attr, "AA", "WW", text);
    assert!(start_org.x < -1. && (start_org.y + 5.).abs() < 1e-6, "start_org={start_org:?}");
    let _ = &mut doc;
}

#[test]
fn justified_attribute_matches_bricscad_v27_real_font_metrics_when_installed() {
    use acadrust::tables::TextStyle;
    // 1. Proportional TTF: LiberationSans-Regular.ttf (exact IEEE-754 ttf-parser bounds:
    //    WW min_x=9, max_x=1933+1926=3859, sCapHeight=1409 -> sum=27.45209368).
    //    (BricsCAD V27 substituted FreeSerif.ttf when queried by bare filename; our code
    //    never substitutes a fallback font when computing real STYLE widths.)
    if crate::render::load_exact_style_font("LiberationSans-Regular.ttf").is_some() {
        let mut doc = CadDocument::new();
        let mut style = TextStyle::new("PROP");
        style.font_file = "LiberationSans-Regular.ttf".into();
        doc.text_styles.add(style).unwrap();
        let decode = DocDecodeCtx::from_doc(&doc, None);
        let text = TextSource { doc: &doc, decode: &decode };
        for (h, g11, old_g10, want_x) in [
            (HorizontalAlignment::Center, Vector3::new(100., 90., 0.), Vector3::new(100., 90., 0.), 86.2740),
            (HorizontalAlignment::Right, Vector3::new(100., 120., 0.), Vector3::new(150., 120., 0.), 72.5479),
        ] {
            let mut attr = AttributeEntity::simple("T", "AA");
            attr.text_style = "PROP".into();
            attr.height = 10.;
            attr.width_factor = 1.;
            attr.set_alignment(h, VerticalAlignment::Baseline);
            attr.alignment_point = g11;
            attr.insertion_point = old_g10;
            let got = anchored_start(&doc, &attr, "AA", "WW", text);
            assert!((got.x - want_x).abs() < 1e-3, "{h:?}: got={got:?}, want_x={want_x}");
        }
    }
    // Negative check (runs regardless of installed system fonts): unknown font filename must
    // NOT substitute a system fallback font.
    assert!(crate::render::load_exact_style_font("__nonexistent_style_font__.ttf").is_none());
    // 2. SHX: txt.shx (matches BricsCAD V27 when caller supplies a font directory via env)
    if let Some(shx_dir) = std::env::var_os("CAD_PARITY_SHX_DIR").map(std::path::PathBuf::from) {
        if shx_dir.join("txt.shx").is_file() {
            let mut doc = CadDocument::new();
            let mut style = TextStyle::new("Standard");
            style.font_file = "txt.shx".into();
            let _ = doc.text_styles.remove("Standard");
            doc.text_styles.add(style).unwrap();
            let decode = DocDecodeCtx::from_doc_with_shx_dir(&doc, None, Some(&shx_dir));
            let text = TextSource { doc: &doc, decode: &decode };
            for (h, v, g11, old_g10, want) in [
                (HorizontalAlignment::Center, VerticalAlignment::Baseline, Vector3::new(100., 0., 0.), Vector3::new(100., 0., 0.), (88.3333, 0.0)),
                (HorizontalAlignment::Center, VerticalAlignment::Middle, Vector3::new(100., 30., 0.), Vector3::new(100., 30., 0.), (88.3333, 25.0)),
                (HorizontalAlignment::Right, VerticalAlignment::Baseline, Vector3::new(100., 60., 0.), Vector3::new(150., 60., 0.), (76.6667, 60.0)),
                (HorizontalAlignment::Center, VerticalAlignment::Middle, Vector3::ZERO, Vector3::ZERO, (-11.6667, -5.0)),
            ] {
                let mut attr = AttributeEntity::simple("T", "AA");
                attr.text_style = "Standard".into();
                attr.height = 10.;
                attr.width_factor = 1.;
                attr.field_length = 99;
                attr.set_alignment(h, v);
                attr.alignment_point = g11;
                attr.insertion_point = old_g10;
                let got = anchored_start(&doc, &attr, "AA", "WW", text);
                assert!(
                    (got.x - want.0).abs() < 0.05 && (got.y - want.1).abs() < 0.05,
                    "{h:?}/{v:?}: got={got:?}, want={want:?}"
                );
            }
        }
    }
}
