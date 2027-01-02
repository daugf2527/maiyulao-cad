#![cfg(feature = "cli")]
//! Files remain usable when rendering hits a path limit, with an explicit warning.
use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, LineEdge, PolylineEdge};
use acadrust::entities::{Hatch, Insert, Viewport};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DxfWriter, EntityType, Handle, Vector2, Vector3};
use serde_json::{json, Value};
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn square(i: usize) -> BoundaryPath {
    let x = (i % 64) as f64 * 2.;
    let y = (i / 64) as f64 * 2.;
    let points =
        [(x, y), (x + 1., y), (x + 1., y + 1.), (x, y + 1.)].map(|(u, v)| Vector2::new(u, v));
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        points.to_vec(),
        true,
    )));
    path
}

fn dense(count: usize) -> Hatch {
    let mut hatch = Hatch::solid();
    hatch.paths = (0..count).map(square).collect();
    hatch
}

fn hatch(count: usize, owner: Option<Handle>) -> EntityType {
    let mut hatch = dense(count);
    if let Some(owner) = owner {
        hatch.common.owner_handle = owner;
    }
    EntityType::Hatch(Box::new(hatch))
}

/// The drawings and the warning each one must report. `None` means a clean render.
fn fixtures(dir: &Path) -> Vec<(String, Option<Value>)> {
    let warn = |n: usize| Some(json!([format!("hatch_path_limit({n})")]));
    let mut cases = Vec::new();
    let mut write = |name: &str, doc: CadDocument, expected: Option<Value>| {
        let input = dir.join(format!("{name}.dxf"));
        DxfWriter::new(&doc).write_to_file(&input).unwrap();
        cases.push((path_str(&input).to_owned(), expected));
    };
    for count in [2048, 2049] {
        let mut doc = CadDocument::new();
        doc.add_entity(hatch(count, None)).unwrap();
        write(&format!("paths-{count}"), doc, if count > 2048 { warn(1) } else { None });
    }
    // A two-point loop past the budget is never drawn, so nothing is lost.
    let mut doc = CadDocument::new();
    let mut with_segment = dense(2048);
    let mut segment = BoundaryPath::new();
    segment.add_edge(BoundaryEdge::Line(LineEdge {
        start: Vector2::new(0., 200.),
        end: Vector2::new(100., 200.),
    }));
    with_segment.paths.push(segment);
    doc.add_entity(EntityType::Hatch(Box::new(with_segment))).unwrap();
    write("paths-2048-segment", doc, None);
    // Two truncated entities are two handles.
    let mut doc = CadDocument::new();
    doc.add_entity(hatch(2049, None)).unwrap();
    doc.add_entity(hatch(2049, None)).unwrap();
    write("two-entities", doc, warn(2));
    // One truncated block entity placed twice is one handle.
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("Dense");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(hatch(2049, Some(owner))).unwrap();
    for x in [0., 1000.] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("Dense", Vector3::new(x, 0., 0.))))).unwrap();
    }
    write("two-inserts", doc, warn(1));
    cases
}

fn assert_reasons(result: &Value, expected: Option<&Value>, tag: &str) {
    assert_eq!(result["degraded"], expected.is_some(), "{tag}: {result}");
    match expected {
        // Exactly one entry: no format reports the same truncation twice.
        Some(reasons) => assert_eq!(&result["degraded_reasons"], reasons, "{tag}: {result}"),
        None => {
            let reasons = result["degraded_reasons"].as_array().cloned().unwrap_or_default();
            assert!(reasons.is_empty(), "{tag}: {result}");
        }
    }
}

#[test]
fn hatch_truncation_is_visible_in_all_render_formats() {
    let dir = hermetic_tempdir();
    for (input, expected) in fixtures(dir.path()) {
        for ext in ["png", "svg", "pdf"] {
            let output = Path::new(&input).with_extension(ext);
            let tag = format!("{}.{ext}", Path::new(&input).file_stem().unwrap().to_string_lossy());
            let result = run_json(
                &["render", input.as_str(), "-o", path_str(&output), "--max-px", "512", "--json"],
                dir.path(),
                &tag,
            );
            assert!(output.metadata().unwrap().len() > 0, "{tag}");
            assert_reasons(&result, expected.as_ref(), &tag);
        }
    }
}

/// One model space HATCH seen on the Model page and through a viewport on each of two sheets.
fn sheets(count: usize) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.add_entity(hatch(count, None)).unwrap();
    for name in ["SheetA", "SheetB"] {
        doc.add_layout(name).unwrap();
        let mut vp = Viewport::new();
        vp.id = 2;
        vp.dxf_status = Some(1);
        vp.center = Vector3::new(150., 100., 0.);
        vp.width = 200.;
        vp.height = 150.;
        vp.view_center = Vector3::ZERO;
        vp.view_target = Vector3::new(64., 32., 0.);
        vp.view_direction = Vector3::UNIT_Z;
        vp.view_height = 100.;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), name).unwrap();
    }
    doc
}

#[test]
fn hatch_truncation_counts_once_across_pdf_pages() {
    let dir = hermetic_tempdir();
    for count in [2048, 2049] {
        let input = dir.path().join(format!("sheets-{count}.dxf"));
        DxfWriter::new(&sheets(count)).write_to_file(&input).unwrap();
        let output = input.with_extension("pdf");
        let tag = format!("sheets-{count}.pdf");
        let result = run_json(
            &["render", path_str(&input), "-o", path_str(&output), "--layout", "all", "--json"],
            dir.path(),
            &tag,
        );
        let pages = result["pages"].as_array().cloned().unwrap_or_default();
        let drawing = pages
            .iter()
            .filter(|page| page["drawn_primitives"].as_u64().unwrap_or(0) > 0)
            .count();
        // The same source handle is drawn on several pages but reported once for the book.
        assert!(drawing >= 2, "{tag}: the HATCH must be drawn on more than one page: {result}");
        let expected = (count > 2048).then(|| json!(["hatch_path_limit(1)"]));
        assert_reasons(&result, expected.as_ref(), &tag);
    }
}

#[test]
fn hatch_truncation_is_visible_in_tiles_and_geojson() {
    let dir = hermetic_tempdir();
    for (input, expected) in fixtures(dir.path()) {
        for kind in ["png", "geojson"] {
            let stem = Path::new(&input).file_stem().unwrap().to_string_lossy().into_owned();
            let tag = format!("{stem}.tiles-{kind}");
            let output = dir.path().join(&tag);
            let result = run_json(
                &[
                    "render", input.as_str(), "-o", path_str(&output), "--tiles", "--min-zoom", "0",
                    "--max-zoom", "0", "--format", kind, "--json",
                ],
                dir.path(),
                &tag,
            );
            assert_reasons(&result, expected.as_ref(), &tag);
        }
    }
}
