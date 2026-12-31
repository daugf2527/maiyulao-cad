#![cfg(feature = "cli")]
//! Issue #1502: `diff --auto-align` must not flag an INSERT whose visible ATTRIB moved with it
//! when the whole drawing was translated; an attribute moved relative to its block, or a changed
//! value, must still count as one modification.

#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{AttributeEntity, Insert, Line},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use std::path::Path;

/// One synthetic sheet: a 5 x 4 grid of lines plus one `TAG` reference carrying attribute `N`.
struct Sheet {
    /// Whole-drawing X translation.
    dx: f64,
    /// Extra X offset of the attribute relative to its INSERT.
    att_dx: f64,
    value: &'static str,
}

const BASE: Sheet = Sheet { dx: 0., att_dx: 0., value: "A1" };

fn add_line(doc: &mut CadDocument, a: (f64, f64), b: (f64, f64)) {
    let line = Line::from_coords(a.0, a.1, 0., b.0, b.1, 0.);
    doc.add_entity(EntityType::Line(line)).unwrap();
}

fn drawing(path: &Path, s: &Sheet) {
    let mut doc = CadDocument::new();
    for x in (0..=1200).step_by(300).map(f64::from) {
        add_line(&mut doc, (s.dx + x, 0.), (s.dx + x, 900.));
    }
    for y in (0..=900).step_by(300).map(f64::from) {
        add_line(&mut doc, (s.dx, y), (s.dx + 1200., y));
    }

    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut glyph = Line::from_coords(0., 0., 0., 100., 0., 0.);
    glyph.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Line(glyph)).unwrap();

    let mut ins = Insert::new("TAG", Vector3::new(s.dx + 100., 100., 0.));
    ins.common.handle = doc.allocate_handle();
    let mut a = AttributeEntity::new("N".into(), s.value.into());
    a.common.handle = doc.allocate_handle();
    a.common.owner_handle = ins.common.handle;
    a.insertion_point = Vector3::new(s.dx + 110. + s.att_dx, 120., 0.);
    a.height = 10.;
    ins.attributes.push(a);
    ins.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(ins)).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

/// Returns `[unchanged, added, removed, modified]` and whether alignment was applied.
fn diff_counts(before: &Sheet, after: &Sheet, auto_align: bool) -> ([u64; 4], bool) {
    let dir = hermetic_tempdir();
    let a = dir.path().join("a.dxf");
    let b = dir.path().join("b.dxf");
    drawing(&a, before);
    drawing(&b, after);
    let mut args = vec!["diff", path_str(&a), path_str(&b), "--layout", "Model", "--no-rotate"];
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
    (counts, diff["alignment"]["applied"].as_bool().unwrap_or(false))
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

#[test]
fn attribute_offset_still_counts_without_alignment() {
    let (same, _) = diff_counts(&BASE, &BASE, false);
    assert_eq!(same, [10, 0, 0, 0], "identical drawings");
    let moved = Sheet { att_dx: 30., ..BASE };
    let (counts, _) = diff_counts(&BASE, &moved, false);
    assert_eq!(counts, [9, 0, 0, 1], "attribute moved off its INSERT");
}
