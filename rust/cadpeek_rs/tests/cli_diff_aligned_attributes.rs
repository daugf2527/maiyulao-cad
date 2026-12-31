#![cfg(feature = "cli")]
//! Issue #1502: `diff --auto-align` must not flag an INSERT whose visible ATTRIB moved with it
//! when the whole drawing was translated, rotated/scaled by the alignment, or de-rotated by the
//! model-space UCS; an attribute moved relative to its block, or a changed value, must still
//! count as one modification.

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
/// optionally with three unique TEXT landmarks. The whole sheet is scaled by `scale`, rotated by
/// `rot_deg` about the origin and then translated by `dx` along X.
#[derive(Clone, Copy)]
struct Sheet {
    /// Whole-drawing X translation.
    dx: f64,
    /// Whole-drawing rotation in degrees (lines, INSERT, ATTRIB and TEXT alike).
    rot_deg: f64,
    /// Whole-drawing uniform scale.
    scale: f64,
    /// Extra X offset of the attribute relative to its INSERT, before rotation and scale.
    att_dx: f64,
    value: &'static str,
    /// Marks the attribute invisible, so it must not reach the INSERT digest at all.
    hidden: bool,
    /// Adds the TEXT landmarks the alignment needs to recover a rotation or scale.
    landmarks: bool,
    /// Sets the model-space UCS X axis to `rot_deg`, so `diff` auto-rotates the sheet back.
    ucs: bool,
}

const BASE: Sheet = Sheet {
    dx: 0.,
    rot_deg: 0.,
    scale: 1.,
    att_dx: 0.,
    value: "A1",
    hidden: false,
    landmarks: false,
    ucs: false,
};

impl Sheet {
    fn place(&self, x: f64, y: f64) -> (f64, f64) {
        let (sin, cos) = self.rot_deg.to_radians().sin_cos();
        let (sx, sy) = (self.scale * x, self.scale * y);
        (sx * cos - sy * sin + self.dx, sx * sin + sy * cos)
    }

    fn point(&self, x: f64, y: f64) -> Vector3 {
        let (px, py) = self.place(x, y);
        Vector3::new(px, py, 0.)
    }
}

fn add_line(doc: &mut CadDocument, a: (f64, f64), b: (f64, f64)) {
    let line = Line::from_coords(a.0, a.1, 0., b.0, b.1, 0.);
    doc.add_entity(EntityType::Line(line)).unwrap();
}

fn drawing(path: &Path, s: &Sheet) {
    let mut doc = CadDocument::new();
    let rot = s.rot_deg.to_radians();
    if s.ucs {
        let (sin, cos) = rot.sin_cos();
        doc.header.model_space_ucs_x_axis = Vector3::new(cos, sin, 0.);
    }
    for x in (0..=1200).step_by(300).map(f64::from) {
        add_line(&mut doc, s.place(x, 0.), s.place(x, 900.));
    }
    for y in (0..=900).step_by(300).map(f64::from) {
        add_line(&mut doc, s.place(0., y), s.place(1200., y));
    }
    if s.landmarks {
        for (x, label) in [(400., "L0"), (500., "L1"), (600., "L2")] {
            let mut text = Text::with_value(label, s.point(x, 600.)).with_height(10. * s.scale);
            text.rotation = rot;
            doc.add_entity(EntityType::Text(text)).unwrap();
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

    let mut ins = Insert::new("TAG", s.point(100., 100.));
    ins.common.handle = doc.allocate_handle();
    ins.set_x_scale(s.scale);
    ins.set_y_scale(s.scale);
    ins.rotation = rot;
    let mut a = AttributeEntity::new("N".into(), s.value.into());
    a.common.handle = doc.allocate_handle();
    a.common.owner_handle = ins.common.handle;
    a.insertion_point = s.point(110. + s.att_dx, 120.);
    a.height = 10. * s.scale;
    a.rotation = rot;
    a.flags.invisible = s.hidden;
    ins.attributes.push(a);
    ins.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(ins)).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

/// Runs `diff` with `flags`; returns `[unchanged, added, removed, modified]` and the
/// `alignment` object (`null` without `--auto-align`).
fn diff_with(before: &Sheet, after: &Sheet, flags: &[&str]) -> ([u64; 4], Value) {
    let dir = hermetic_tempdir();
    let a = dir.path().join("a.dxf");
    let b = dir.path().join("b.dxf");
    drawing(&a, before);
    drawing(&b, after);
    let mut args = vec!["diff", path_str(&a), path_str(&b), "--layout", "Model"];
    args.extend_from_slice(flags);
    args.push("--json");
    let diff = run_json(&args, dir.path(), "diff");
    let counts = ["unchanged", "added", "removed", "modified"].map(|k| {
        diff[k]
            .as_u64()
            .unwrap_or_else(|| panic!("`{k}` missing: {diff}"))
    });
    (counts, diff["alignment"].clone())
}

/// Returns `[unchanged, added, removed, modified]` and whether alignment was applied.
fn diff_counts(before: &Sheet, after: &Sheet, auto_align: bool) -> ([u64; 4], bool) {
    let flags: &[&str] = if auto_align {
        &["--no-rotate", "--auto-align"]
    } else {
        &["--no-rotate"]
    };
    let (counts, alignment) = diff_with(before, after, flags);
    (counts, alignment["applied"].as_bool().unwrap_or(false))
}

fn assert_alignment(alignment: &Value, scale: f64, rotation_deg: f64, label: &str) {
    assert_eq!(alignment["applied"].as_bool(), Some(true), "{label}: alignment not applied");
    let got_scale = alignment["scale"].as_f64().expect("alignment.scale");
    let got_rot = alignment["rotation_deg"].as_f64().expect("alignment.rotation_deg");
    assert!((got_scale - scale).abs() < 1e-3, "{label}: scale {got_scale} != {scale}");
    assert!((got_rot - rotation_deg).abs() < 1e-2, "{label}: rotation {got_rot} != {rotation_deg}");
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
        let (counts, applied) = diff_counts(before, after, true);
        assert!(applied, "{label}: alignment not applied");
        assert_eq!(counts, [10, 0, 0, 0], "{label}");
    }
}

#[test]
fn attribute_edits_still_count_after_alignment() {
    for (after, label) in [
        (Sheet { dx: 8500., att_dx: 30., ..BASE }, "attribute moved off its INSERT"),
        (Sheet { dx: 8500., value: "B2", ..BASE }, "attribute value changed"),
    ] {
        let (counts, applied) = diff_counts(&BASE, &after, true);
        assert!(applied, "{label}: alignment not applied");
        assert_eq!(counts, [9, 0, 0, 1], "{label}");
    }
}

/// #1487 meets #1502: an INSERT whose only attribute is invisible hashes like one with no
/// attributes, so neither its offset nor its value may leak into the aligned digest, while
/// showing or hiding it is still one modification.
#[test]
fn hidden_attributes_stay_out_of_the_aligned_digest() {
    let hidden = Sheet { hidden: true, ..BASE };
    for (after, label) in [
        (Sheet { dx: 8500., ..hidden }, "hidden, translated"),
        (Sheet { dx: 8500., att_dx: 30., ..hidden }, "hidden, moved off its INSERT"),
        (Sheet { dx: 8500., value: "B2", ..hidden }, "hidden, value changed"),
    ] {
        let (counts, applied) = diff_counts(&hidden, &after, true);
        assert!(applied, "{label}: alignment not applied");
        assert_eq!(counts, [10, 0, 0, 0], "{label}");
    }
    for (before, after, label) in [
        (&BASE, &Sheet { dx: 8500., ..hidden }, "visible -> hidden"),
        (&hidden, &Sheet { dx: 8500., ..BASE }, "hidden -> visible"),
    ] {
        let (counts, applied) = diff_counts(before, after, true);
        assert!(applied, "{label}: alignment not applied");
        assert_eq!(counts, [9, 0, 0, 1], "{label}");
    }
}

#[test]
fn attribute_offset_still_counts_without_alignment() {
    let (same, _) = diff_counts(&BASE, &BASE, false);
    assert_eq!(same, [10, 0, 0, 0], "identical drawings");
    let moved = Sheet { att_dx: 30., ..BASE };
    let (counts, _) = diff_counts(&BASE, &moved, false);
    assert_eq!(counts, [9, 0, 0, 1], "attribute moved off its INSERT");
}

/// The alignment similarity rotates and scales the ATTRIB offset (`apply_vec`) exactly as it
/// maps the INSERT and its geometry, in both directions.
#[test]
fn attributes_follow_a_rotated_and_scaled_alignment() {
    let plain = Sheet { landmarks: true, ..BASE };
    let turned = Sheet { dx: 8500., rot_deg: 30., scale: 2., ..plain };
    let flags = ["--no-rotate", "--auto-align"];
    for (before, after, scale, rot, label) in [
        (&plain, &turned, 2., 30., "x2 @30deg"),
        (&turned, &plain, 0.5, -30., "x0.5 @-30deg"),
    ] {
        let (counts, alignment) = diff_with(before, after, &flags);
        assert_alignment(&alignment, scale, rot, label);
        assert_eq!(counts, [13, 0, 0, 0], "{label}");
    }
    for (after, label) in [
        (Sheet { att_dx: 30., ..turned }, "attribute moved off its INSERT"),
        (Sheet { value: "B2", ..turned }, "attribute value changed"),
    ] {
        let (counts, alignment) = diff_with(&plain, &after, &flags);
        assert_alignment(&alignment, 2., 30., label);
        assert_eq!(counts, [12, 0, 0, 1], "{label}");
    }
}

/// UCS auto-rotate de-rotates the ATTRIB offset (`rot_xy`) before the alignment maps it, the
/// same order `apply_r` uses for points.
#[test]
fn attributes_follow_ucs_auto_rotation_before_alignment() {
    let tilted = Sheet { rot_deg: 30., landmarks: true, ucs: true, ..BASE };
    let shifted = Sheet { dx: 8500., ..tilted };
    let dir = hermetic_tempdir();
    let probe = dir.path().join("ucs.dxf");
    drawing(&probe, &shifted);
    let inspect = run_json(&["inspect", path_str(&probe), "--json"], dir.path(), "inspect");
    let ucs = inspect["inspect"]["ucs_deg"].as_f64().expect("inspect.ucs_deg");
    assert!((ucs - 30.).abs() < 1e-6, "UCS auto-rotate not engaged: {ucs}");

    let flags = ["--auto-align"];
    for (before, after, label) in [
        (&tilted, &shifted, "UCS 30deg, +8500"),
        (&shifted, &tilted, "UCS 30deg, -8500"),
    ] {
        let (counts, alignment) = diff_with(before, after, &flags);
        assert_alignment(&alignment, 1., 0., label);
        assert_eq!(counts, [13, 0, 0, 0], "{label}");
    }
    let moved = Sheet { att_dx: 30., ..shifted };
    let (counts, alignment) = diff_with(&tilted, &moved, &flags);
    assert_alignment(&alignment, 1., 0., "UCS attribute moved");
    assert_eq!(counts, [12, 0, 0, 1], "UCS attribute moved off its INSERT");
    let (counts, _) = diff_with(&tilted, &Sheet { att_dx: 30., ..tilted }, &[]);
    assert_eq!(counts, [12, 0, 0, 1], "UCS attribute moved without alignment");
}
