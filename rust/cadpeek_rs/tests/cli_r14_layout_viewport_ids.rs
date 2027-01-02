#![cfg(feature = "cli")]
//! #1837: an R14 DWG written back keeps each layout's overall viewport apart from its model
//! viewports. The R14 writer gives every VIEWPORT a VX record, so the viewports of the
//! layouts other than the active paper space read back with the global VX order as IDs.
use serde_json::Value;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn layout_rows(file: &Path, layout: &str, tmp: &Path) -> (u64, Vec<String>, Vec<String>) {
    let args = ["query", path_str(file), "--layout", layout, "--include-hidden", "--json"];
    let body = run_json(&args, tmp, "query");
    let entities = body["entities"].as_array().expect("entities");
    let mut viewports: Vec<String> = entities
        .iter()
        .filter(|e| e["etype"] == "VIEWPORT")
        .filter_map(|e| e["handle_hex"].as_str().map(str::to_string))
        .collect();
    viewports.sort();
    let mut spaces: Vec<String> = entities
        .iter()
        .filter_map(|e| e["space"].as_str())
        .filter(|s| s.contains(":VP"))
        .map(str::to_string)
        .collect();
    spaces.sort();
    spaces.dedup();
    (body["total"].as_u64().expect("total"), viewports, spaces)
}

#[test]
fn r14_writeback_keeps_the_overall_viewport_of_every_layout() {
    let dir = hermetic_tempdir();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1014.dwg");
    let out = dir.path().join("annotated_r14.dwg");
    let args = ["annotate", path_str(&source), "-o", path_str(&out), "--note", "0,0,check", "--json"];
    let annotated: Value = run_json(&args, dir.path(), "annotate");
    assert_eq!(annotated["ok"], true, "{annotated}");
    let warnings = annotated["write_warnings"].as_array().expect("warnings");
    assert!(
        !warnings.iter().any(|w| w.as_str().is_some_and(|w| w.contains("viewport changed"))),
        "{annotated}"
    );
    for layout in ["Layout1", "Layout2"] {
        let (src_total, src_viewports, src_spaces) = layout_rows(&source, layout, dir.path());
        let (total, viewports, spaces) = layout_rows(&out, layout, dir.path());
        assert_eq!(viewports, src_viewports, "{layout}: the overall viewport shows as a model viewport");
        assert_eq!(spaces, src_spaces, "{layout}");
        assert_eq!(spaces, vec![format!("{layout}:VP2")], "{layout}");
        // The `+ 1` is the note: `annotate` adds it to Model (`target_layout`), and a layout lists
        // a model entity once per model viewport whose view takes it in. On sample_AC1014 both
        // layouts show it as one `AI_REVIEW_NOTES` row in `<layout>:VP2`. An overall viewport
        // read as a model viewport would project the whole model again and add far more rows.
        assert!(total <= src_total + 1, "{layout}: {src_total} rows became {total}");
    }
}
