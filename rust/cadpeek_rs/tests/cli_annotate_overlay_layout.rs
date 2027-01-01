#![cfg(feature = "cli")]
//! `annotate --overlay` writes a drawing whose model space references the source as an XREF, and an
//! XREF shows the model space of its file only. Notes for a paper layout have sheet coordinates.

use acadrust::{
    entities::{LwPolyline, Text},
    types::Vector2,
    CadDocument, DxfReader, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn rect(w: f64, h: f64) -> EntityType {
    let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    let mut rect =
        LwPolyline::from_points(corners.into_iter().map(|(x, y)| Vector2::new(x, y)).collect());
    rect.close();
    EntityType::LwPolyline(rect)
}

/// Model holds a 9000 x 6000 rectangle, `Layout1` a 420 x 297 sheet frame.
fn write_plan(path: &Path, model_is_active: bool) {
    let mut doc = CadDocument::new();
    doc.header.show_model_space = model_is_active;
    doc.add_entity(rect(9000.0, 6000.0)).expect("model rectangle");
    doc.add_entity_to_layout(rect(420.0, 297.0), "Layout1").expect("sheet frame");
    DxfWriter::new(&doc).write_to_file(path).expect("write fixture dxf");
}

/// Whether the command succeeded, and everything it printed.
fn annotate(input: &Path, out: &Path, extra: &[&str]) -> (bool, String) {
    let args = ["annotate", path_str(input), "-o", path_str(out), "--note", "210,148,CHECK", "--json"];
    let res = hermetic_cmd().args(args).args(extra).output().expect("spawn maiyulao-cad");
    let said = [res.stdout, res.stderr].concat();
    (res.status.success(), String::from_utf8_lossy(&said).into_owned())
}

#[test]
fn overlay_notes_for_a_paper_layout_are_refused() {
    let tmp = hermetic_tempdir();
    let (model, sheet) = (tmp.path().join("model.dxf"), tmp.path().join("sheet.dxf"));
    write_plan(&model, true);
    write_plan(&sheet, false);
    let out = tmp.path().join("review.dxf");
    for (input, extra) in [
        (&model, &["--overlay", "--layout", "Layout1"][..]),
        (&sheet, &["--overlay"][..]), // the drawing was saved with the sheet in front
    ] {
        let (ok, said) = annotate(input, &out, extra);
        assert!(!ok, "{extra:?} was accepted: {said}");
        assert!(said.contains("paper layout 'Layout1'"), "{said}");
        assert!(!out.exists(), "{extra:?} wrote the overlay");
    }
}

#[test]
fn overlay_notes_for_model_and_copies_with_sheet_notes_still_work() {
    let tmp = hermetic_tempdir();
    let sheet = tmp.path().join("sheet.dxf");
    write_plan(&sheet, false);
    let out = tmp.path().join("review.dxf");
    for (extra, target) in [
        (&["--overlay", "--layout", "Model"][..], "Model"),
        (&[][..], "Layout1"),
    ] {
        let (ok, said) = annotate(&sheet, &out, extra);
        assert!(ok, "{extra:?}: {said}");
        let result: Value = serde_json::from_str(&said).unwrap_or_else(|e| panic!("{e}: {said}"));
        assert_eq!(result["target_layout"], target);
        let reviewed = DxfReader::from_file(&out).expect("open result").read().expect("read result");
        let note = reviewed
            .entities()
            .find(|e| matches!(e, EntityType::Text(Text { value, .. }) if value.contains("CHECK")));
        assert!(note.is_some(), "{extra:?}: the note is missing");
    }
}

/// A radius near the largest number puts the label of an otherwise valid note at infinity: that is
/// a mistake in the notes, with and without `--overlay`.
#[test]
fn notes_that_place_a_label_at_infinity_are_invalid_arguments() {
    let tmp = hermetic_tempdir();
    let plan = tmp.path().join("plan.dxf");
    write_plan(&plan, true);
    let notes = tmp.path().join("notes.json");
    let huge = r#"[{"x": 1, "y": 2, "message": "CHECK", "radius": 1.5e308}]"#;
    std::fs::write(&notes, huge).expect("write notes");
    let out = tmp.path().join("review.dxf");
    let args = [
        "annotate", path_str(&plan), "-o", path_str(&out), "--notes-json", path_str(&notes), "--json",
    ];
    for extra in [&[][..], &["--overlay"][..]] {
        let res = hermetic_cmd().args(args).args(extra).output().expect("spawn maiyulao-cad");
        assert_eq!(res.status.code(), Some(2), "{extra:?}");
        let body: Value = serde_json::from_slice(&res.stdout).expect("JSON error");
        assert_eq!(body["error_code"], "INVALID_ARGS", "{extra:?}: {body}");
        assert_eq!(
            body["message"], "InvalidArgs: ReviewAnnotation coordinates must be finite numbers",
            "{extra:?}"
        );
        assert!(!out.exists(), "{extra:?} wrote the review");
    }
}
