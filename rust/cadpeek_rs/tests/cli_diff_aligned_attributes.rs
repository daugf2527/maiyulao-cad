#![cfg(feature = "cli")]
//! Issue #1502: `diff --auto-align` must not flag an INSERT whose visible ATTRIB moved with it
//! when the whole drawing was moved, turned or scaled (also inside a turned UCS); an attribute moved
//! relative to its block, or a changed value, must still count as one modification.

#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{AttributeEntity, Insert, Line, Text},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use serde_json::Value;
use std::path::Path;

/// One synthetic sheet: a 5 x 4 grid of lines plus one `TAG` reference carrying attribute `N`,
/// all placed through one similarity (scale, turn about the origin, then X translation).
struct Sheet {
    /// Whole-drawing X translation.
    dx: f64,
    /// Whole-drawing turn about the origin, in degrees.
    turn_deg: f64,
    /// Whole-drawing uniform scale.
    scale: f64,
    /// Extra X offset of the attribute relative to its INSERT, before the similarity.
    att_dx: f64,
    value: &'static str,
    /// Two unique labels, so auto-align can recover a turn and a scale from landmarks.
    labels: bool,
    /// Model-space UCS X axis angle; texts are drawn along it so auto-rotate picks it up.
    ucs_deg: Option<f64>,
}

const BASE: Sheet = Sheet {
    dx: 0.,
    turn_deg: 0.,
    scale: 1.,
    att_dx: 0.,
    value: "A1",
    labels: false,
    ucs_deg: None,
};
const LABELED: Sheet = Sheet { labels: true, ..BASE };
const TURNED: Sheet = Sheet { dx: 8500., turn_deg: 90., scale: 2., ..LABELED };
const UCS: Sheet = Sheet { ucs_deg: Some(30.), ..LABELED };

impl Sheet {
    fn at(&self, x: f64, y: f64) -> Vector3 {
        let (s, c) = self.turn_deg.to_radians().sin_cos();
        Vector3::new(self.scale * (c * x - s * y) + self.dx, self.scale * (s * x + c * y), 0.)
    }

    fn text_rotation(&self) -> f64 {
        (self.turn_deg + self.ucs_deg.unwrap_or(0.)).to_radians()
    }

    fn entity_count(&self) -> u64 {
        if self.labels { 12 } else { 10 }
    }
}

fn drawing(path: &Path, s: &Sheet) {
    let mut doc = CadDocument::new();
    if let Some(deg) = s.ucs_deg {
        let (sin, cos) = deg.to_radians().sin_cos();
        doc.header.model_space_ucs_x_axis = Vector3::new(cos, sin, 0.);
        doc.header.model_space_ucs_y_axis = Vector3::new(-sin, cos, 0.);
    }
    for x in (0..=1200).step_by(300).map(f64::from) {
        let line = Line::from_points(s.at(x, 0.), s.at(x, 900.));
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    for y in (0..=900).step_by(300).map(f64::from) {
        let line = Line::from_points(s.at(0., y), s.at(1200., y));
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    if s.labels {
        for (label, x, y) in [("NORTH", 150., 800.), ("EAST", 1100., 450.)] {
            let mut text = Text::with_value(label, s.at(x, y)).with_height(20. * s.scale);
            text.rotation = s.text_rotation();
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        }
    }

    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut glyph = Line::from_coords(0., 0., 0., 100., 0., 0.);
    glyph.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Line(glyph)).unwrap();

    let mut ins = Insert::new("TAG", s.at(100., 100.))
        .with_scale(s.scale, s.scale, 1.)
        .with_rotation(s.turn_deg.to_radians());
    ins.common.handle = doc.allocate_handle();
    let mut a = AttributeEntity::new("N".into(), s.value.into());
    a.common.handle = doc.allocate_handle();
    a.common.owner_handle = ins.common.handle;
    a.insertion_point = s.at(110. + s.att_dx, 120.);
    a.height = 10. * s.scale;
    a.rotation = s.text_rotation();
    ins.attributes.push(a);
    ins.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

/// Returns `[unchanged, added, removed, modified]` and the `alignment` report. UCS auto-rotate
/// stays off (`--no-rotate`) unless a sheet sets a UCS.
fn diff_counts(before: &Sheet, after: &Sheet, auto_align: bool) -> ([u64; 4], Value) {
    let dir = hermetic_tempdir();
    let a = dir.path().join("a.dxf");
    let b = dir.path().join("b.dxf");
    drawing(&a, before);
    drawing(&b, after);
    let mut args = vec!["diff", path_str(&a), path_str(&b), "--layout", "Model"];
    if before.ucs_deg.is_none() && after.ucs_deg.is_none() {
        args.push("--no-rotate");
    }
    if auto_align {
        args.push("--auto-align");
    }
    args.push("--json");
    let diff = run_json(&args, dir.path(), "diff");
    let counts = ["unchanged", "added", "removed", "modified"].map(|k| {
        diff[k]
            .as_u64()
            .unwrap_or_else(|| panic!("`{k}` missing: {diff}"))
    });
    (counts, diff["alignment"].clone())
}

fn assert_applied(alignment: &Value, label: &str) {
    assert_eq!(alignment["applied"], true, "{label}: alignment not applied: {alignment}");
}

fn assert_near(actual: &Value, expected: f64, label: &str) {
    let v = actual.as_f64().unwrap_or(f64::NAN);
    assert!((v - expected).abs() < 1e-3, "{label}: got {actual}, want {expected}");
}

#[test]
fn attributes_translated_with_the_whole_drawing_stay_unchanged() {
    let shifted = Sheet { dx: 8500., ..BASE };
    let far = Sheet { dx: 12_345_678.9, ..BASE };
    for (before, after, label) in [
        (&BASE, &shifted, "0 -> +8500"),
        (&shifted, &BASE, "+8500 -> 0"),
        (&BASE, &far, "0 -> +12345678.9"),
        (&far, &BASE, "+12345678.9 -> 0"),
    ] {
        let (counts, alignment) = diff_counts(before, after, true);
        assert_applied(&alignment, label);
        assert_eq!(counts, [10, 0, 0, 0], "{label}");
    }
}

#[test]
fn attribute_edits_still_count_after_alignment() {
    for (after, label) in [
        (Sheet { dx: 8500., att_dx: 30., ..BASE }, "attribute moved off its INSERT"),
        (Sheet { dx: 8500., value: "B2", ..BASE }, "attribute value changed"),
    ] {
        let (counts, alignment) = diff_counts(&BASE, &after, true);
        assert_applied(&alignment, label);
        assert_eq!(counts, [9, 0, 0, 1], "{label}");
    }
}

#[test]
fn attributes_follow_an_alignment_that_turns_and_scales() {
    for (before, after, turn, scale, label) in [
        (&LABELED, &TURNED, 90., 2., "0 -> turned 90 x2"),
        (&TURNED, &LABELED, -90., 0.5, "turned 90 x2 -> 0"),
    ] {
        let (counts, alignment) = diff_counts(before, after, true);
        assert_applied(&alignment, label);
        assert_near(&alignment["rotation_deg"], turn, label);
        assert_near(&alignment["scale"], scale, label);
        assert_eq!(counts, [LABELED.entity_count(), 0, 0, 0], "{label}");
    }
    for (after, label) in [
        (Sheet { att_dx: 30., ..TURNED }, "attribute moved off its INSERT"),
        (Sheet { value: "B2", ..TURNED }, "attribute value changed"),
    ] {
        let (counts, alignment) = diff_counts(&LABELED, &after, true);
        assert_applied(&alignment, label);
        assert_eq!(counts, [LABELED.entity_count() - 1, 0, 0, 1], "{label}");
    }
}

#[test]
fn attributes_follow_an_alignment_inside_a_turned_ucs() {
    let shifted = Sheet { dx: 8500., ..UCS };
    let (counts, alignment) = diff_counts(&UCS, &shifted, true);
    assert_applied(&alignment, "UCS 30, +8500");
    // The shift is reported in the de-rotated (UCS) frame, so auto-rotate really ran.
    let (s, c) = (-30f64).to_radians().sin_cos();
    assert_near(&alignment["translation"][0], 8500. * c, "UCS translation x");
    assert_near(&alignment["translation"][1], 8500. * s, "UCS translation y");
    assert_eq!(counts, [UCS.entity_count(), 0, 0, 0], "UCS 30, +8500");

    let moved = Sheet { att_dx: 30., ..shifted };
    let (counts, alignment) = diff_counts(&UCS, &moved, true);
    assert_applied(&alignment, "UCS 30, attribute moved");
    assert_eq!(counts, [UCS.entity_count() - 1, 0, 0, 1], "UCS 30, attribute moved off its INSERT");
}

#[test]
fn attribute_offset_still_counts_without_alignment() {
    let (same, _) = diff_counts(&BASE, &BASE, false);
    assert_eq!(same, [10, 0, 0, 0], "identical drawings");
    let moved = Sheet { att_dx: 30., ..BASE };
    let (counts, _) = diff_counts(&BASE, &moved, false);
    assert_eq!(counts, [9, 0, 0, 1], "attribute moved off its INSERT");
}
