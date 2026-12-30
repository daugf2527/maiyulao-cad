#![cfg(feature = "cli")]
//! `render --layout=all` to PDF leaves out the sheets without visible content and names them.

use acadrust::{
    entities::XLine, objects::ObjectType, types::Vector3, CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter,
    EntityType, Handle,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).arg("--json").output().expect("run CLI");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!("{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    })
}

fn sheet_space(doc: &CadDocument, name: &str) -> Handle {
    let found = doc.objects.values().find_map(|o| match o {
        ObjectType::Layout(l) if l.name == name => Some(l.block_record),
        _ => None,
    });
    found.expect(name)
}

/// Removes the lines of Model or the views of a sheet. What stays on a sheet is its own viewport,
/// as after it was opened once in AutoCAD and never used: an object, but nothing to draw.
fn empty_sheet(doc: &mut CadDocument, name: &str) {
    let space = sheet_space(doc, name);
    let on_sheet: Vec<_> = doc.entities().filter(|e| e.common().owner_handle == space).collect();
    let views: Vec<_> = on_sheet
        .iter()
        .filter(|e| !matches!(e, EntityType::Viewport(v) if v.id == 1))
        .map(|e| e.common().handle)
        .collect();
    assert_eq!(on_sheet.len() - views.len(), usize::from(name != "Model"), "{name} keeps its own viewport");
    for h in views {
        doc.remove_entity(h).expect("view");
    }
}

/// Model and the sheets A, B and C, without anything to draw on those in `empty`.
/// A new drawing also has a sheet `Layout1` without any object.
fn drawing(dir: &Path, ext: &str, empty: &[&str]) -> PathBuf {
    let sheet = |name: &str| {
        json!({"name": name, "paper_mm": [420, 297],
            "viewports": [{"center": [200, 150], "size": [100, 100], "view_center": [0, 0], "scale": 1}]})
    };
    let spec = json!({"units": "mm", "layouts": [sheet("A"), sheet("B"), sheet("C")],
        "entities": [{"type": "line", "from": [0, 0], "to": [1000, 0]}]});
    let (input, out) = (dir.join("create.json"), dir.join(format!("source.{ext}")));
    std::fs::write(&input, spec.to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    let mut doc = if ext == "dwg" {
        DwgReader::from_file(&out).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(&out).unwrap().read().unwrap()
    };
    for name in empty {
        empty_sheet(&mut doc, name);
    }
    if ext == "dwg" {
        DwgWriter::write_to_file(&out, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(&out).unwrap();
    }
    out
}

fn render(src: &Path, more: &[&str]) -> Value {
    let pdf = src.with_extension("pdf");
    let mut args = vec!["render", path_str(src), "-o", path_str(&pdf)];
    args.extend(more);
    let result = run(&args);
    assert_eq!(result["ok"] == true, pdf.exists(), "{result}");
    result
}

fn pages(result: &Value) -> Vec<&str> {
    let pages = result["pages"].as_array().unwrap_or_else(|| panic!("{result}"));
    pages.iter().map(|p| p["layout"].as_str().unwrap()).collect()
}

#[test]
fn sheets_with_nothing_to_draw_are_left_out_and_named() {
    let cases: [(&[&str], &[&str]); 5] = [
        (&["A"], &["Model", "B", "C"]),
        (&["B"], &["Model", "A", "C"]),
        (&["C"], &["Model", "A", "B"]),
        (&["A", "C"], &["Model", "B"]),
        (&["Model", "B"], &["A", "C"]),
    ];
    for ext in ["dxf", "dwg"] {
        for (empty, drawn) in cases {
            let dir = hermetic_tempdir();
            let result = render(&drawing(dir.path(), ext, empty), &["--layout=all"]);
            assert_eq!(pages(&result), drawn, "{ext} {empty:?}");
            assert_eq!(result["total_pages"], drawn.len());
            let skipped = result["skipped_layouts"].as_array().unwrap();
            let named: Vec<_> = skipped.iter().filter(|name| *name != "Layout1").collect();
            assert_eq!(named, empty.to_vec(), "{ext}");
            assert_eq!(skipped.len(), empty.len() + 1, "{ext}: {skipped:?}");
        }
    }
}

#[test]
fn sheets_that_are_drawn_are_not_named() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dxf", &[]);
    let result = render(&src, &["--layout=all"]);
    assert_eq!(pages(&result), ["Model", "A", "B", "C"]);
    // #1308: each sheet is fitted to the page like a --bbox crop, so its one viewport scale
    // calibrates it. The three sheets are the same, and so is their scale.
    let pages = result["pages"].as_array().unwrap();
    let scales: Vec<_> = pages.iter().map(|p| p["model_mm_per_paper_mm"].as_f64()).collect();
    assert!(scales.iter().all(Option::is_some), "{result}");
    assert!(scales[1] == scales[2] && scales[2] == scales[3], "{scales:?}");
    assert_eq!(result["skipped_layouts"], json!(["Layout1"]));
    assert_eq!(render(&src, &["--layout=A"]).get("skipped_layouts"), None);
}

#[test]
fn model_export_scale_restores_the_drawn_length_in_mm() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dwg", &[]);
    let result = render(&src, &["--layout=Model", "--bbox=-100,-100,1100,100"]);
    let ratio = result["pages"][0]["model_mm_per_paper_mm"].as_f64().unwrap();
    let code = format!(r#"return cad.importPdf("source.pdf","back.dwg",{{scale:{ratio}}})"#);
    let imported = run(&["eval", "--workspace", path_str(dir.path()), "--code", &code]);
    assert_eq!(imported["result"]["insertion_units"], 4, "{imported}");
    let stats = run(&["measure", path_str(&dir.path().join("back.dwg"))]);
    let mm = stats["total_linear_length"].as_f64().unwrap();
    // Allow one 0.001 pt PDF coordinate step at each end.
    assert!((mm - 1000.0).abs() <= 2.0 * 0.001 * 25.4 / 72.0 * ratio, "{stats}");
}

#[test]
fn a_drawing_or_a_chosen_sheet_with_nothing_to_draw_is_still_an_error() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dxf", &["Model", "A", "B", "C"]);
    for layout in ["--layout=all", "--layout=B"] {
        assert_eq!(render(&src, &[layout])["error_code"], "EMPTY_DRAWING", "{layout}");
    }
}

/// An XLINE has no bounds. A sheet with only that has content, so it must not disappear quietly.
#[test]
fn visible_content_without_bounds_is_not_left_out() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dxf", &["B"]);
    let mut doc = DxfReader::from_file(&src).unwrap().read().unwrap();
    let mut line = XLine::new(Vector3::new(10.0, 10.0, 0.0), Vector3::new(1.0, 0.0, 0.0));
    line.common.owner_handle = sheet_space(&doc, "B");
    let h = doc.add_entity(EntityType::XLine(line)).unwrap();
    let save = |doc: &CadDocument| DxfWriter::new(doc).write_to_file(&src).unwrap();
    save(&doc);
    let result = render(&src, &["--layout=all"]);
    assert_eq!(result["error_code"], "EMPTY_DRAWING", "{result}");
    assert!(result["message"].as_str().unwrap().contains("\"B\""), "{result}");
    // The same line shows nothing when it is invisible.
    doc.get_entity_mut(h).unwrap().common_mut().invisible = true;
    save(&doc);
    assert_eq!(pages(&render(&src, &["--layout=all"])), ["Model", "A", "C"]);
}

#[test]
fn a_public_drawing_with_an_unused_sheet_is_exported() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("title.dwg");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/title_block-iso.dwg");
    std::fs::copy(fixture, &src).unwrap();
    let result = render(&src, &["--layout=all"]);
    assert_eq!(pages(&result), ["Model"]);
    assert_eq!(result["skipped_layouts"], json!(["Architectural Title Block"]));
}
