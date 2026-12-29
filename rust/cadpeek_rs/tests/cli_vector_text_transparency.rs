#![cfg(feature = "cli")]
//! Verify the paint actually used by visible glyphs, underline strokes and the SHX search layer.

use acadrust::entities::{MText, Text};
use acadrust::tables::{Layer, TextStyle};
use acadrust::{types::Transparency, CadDocument, DxfWriter, EntityType, Vector3};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn render(dir: &Path, doc: &CadDocument, format: &str) -> std::path::PathBuf {
    let source = dir.join("input.dxf");
    let output = dir.join(format!("result.{format}"));
    DxfWriter::new(doc).write_to_file(&source).unwrap();
    let result = hermetic_cmd()
        .current_dir(dir)
        .args([
            "render",
            path_str(&source),
            "--layout",
            "Model",
            "-o",
            path_str(&output),
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    output
}

#[derive(Default, Debug)]
struct Paints {
    text: Vec<u8>,
    strokes: Vec<u8>,
    hidden_text: bool,
}

// Follow the active graphics state. A resource dictionary alone doesn't prove
// that the exporter used an opacity on a text run or restored it afterwards.
fn pdf_paints(path: &Path) -> Paints {
    let pdf = lopdf::Document::load(path).unwrap();
    let page = pdf.get_pages()[&1];
    let resources = pdf
        .get_dictionary(page)
        .unwrap()
        .get_deref(b"Resources", &pdf)
        .unwrap()
        .as_dict()
        .unwrap();
    let mut paints = Paints::default();
    let mut stack = Vec::new();
    let (mut fill, mut stroke, mut hidden) = (255, 255, false);
    for op in pdf.get_and_decode_page_content(page).unwrap().operations {
        match op.operator.as_str() {
            "q" => stack.push((fill, stroke, hidden)),
            "Q" => (fill, stroke, hidden) = stack.pop().unwrap(),
            "gs" => {
                let name = op.operands[0].as_name().unwrap();
                let state = resources
                    .get_deref(b"ExtGState", &pdf)
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get_deref(name, &pdf)
                    .unwrap()
                    .as_dict()
                    .unwrap();
                for (key, channel) in [(b"ca", &mut fill), (b"CA", &mut stroke)] {
                    if let Ok(value) = state.get(key) {
                        *channel = (value.as_float().unwrap() * 255.0).round() as u8;
                    }
                }
            }
            "Tr" => hidden = op.operands[0].as_i64().unwrap() == 3,
            "Tj" | "TJ" if hidden => paints.hidden_text = true,
            "Tj" | "TJ" => paints.text.push(fill),
            "S" => paints.strokes.push(stroke),
            _ => {}
        }
    }
    paints
}

#[test]
fn text_inherits_layer_opacity_and_explicit_opacity_wins_in_both_formats() {
    let tmp = hermetic_tempdir();
    let mut doc = CadDocument::new();
    let mut layer = Layer::new("FADED");
    layer.transparency = Transparency::from_percent_points(50.0);
    doc.layers.add(layer).unwrap();
    let mut style = TextStyle::new("PLAIN");
    style.font_file = "sans.ttf".into();
    doc.text_styles.add(style).unwrap();
    for (value, y, tr) in [
        ("%%uFAINT%%u", 10.0, Transparency::ByLayer),
        ("SOLID", 50.0, Transparency::OPAQUE),
    ] {
        let mut text = Text::with_value(value, Vector3::new(2., y, 0.)).with_height(8.);
        text.style = "PLAIN".into();
        text.common.layer = "FADED".into();
        text.common.transparency = tr;
        doc.add_entity(EntityType::Text(text)).unwrap();
    }
    let mut m = MText::with_value("TINT", Vector3::new(2., 30., 0.)).with_height(8.);
    m.style = "PLAIN".into();
    m.common.transparency = Transparency::from_percent_points(75.);
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();

    let svg = std::fs::read_to_string(render(tmp.path(), &doc, "svg")).unwrap();
    let tag = |label: &str| {
        svg.lines()
            .find(|line| line.contains(&format!(">{label}</text>")))
            .unwrap()
    };
    assert!(tag("FAINT").contains("text-decoration=\"underline\""));
    assert!(tag("FAINT").contains("fill-opacity=\"0.498\""));
    assert!(tag("TINT").contains("fill-opacity=\"0.247\""));
    assert!(!tag("SOLID").contains("opacity"));

    let pdf = pdf_paints(&render(tmp.path(), &doc, "pdf"));
    assert_eq!(pdf.text, [127, 255, 63], "{pdf:?}");
    assert_eq!(pdf.strokes, [127], "underline: {pdf:?}");
}

#[test]
fn shx_strokes_take_the_text_opacity_and_the_search_overlay_stays_invisible() {
    let tmp = hermetic_tempdir();
    std::fs::write(
        tmp.path().join("simplex.shx"),
        acadrust::render::acadrust_shx(),
    )
    .unwrap();
    let mut doc = CadDocument::new();
    let mut style = TextStyle::new("STROKE");
    style.font_file = "simplex.shx".into();
    doc.text_styles.add(style).unwrap();
    let mut text = Text::with_value("ABC", Vector3::new(2., 10., 0.)).with_height(8.);
    text.style = "STROKE".into();
    text.common.transparency = Transparency::from_percent_points(20.);
    doc.add_entity(EntityType::Text(text)).unwrap();
    let pdf = pdf_paints(&render(tmp.path(), &doc, "pdf"));
    assert_eq!(pdf.strokes, [204], "{pdf:?}");
    assert!(pdf.hidden_text && pdf.text.is_empty(), "{pdf:?}");
}

// A one-sheet drawing whose only text uses `frame_only.shx`. The font lives in
// its own directory (not beside the drawing, nor in a `fonts`/`shx` subfolder of
// it), so it is found only through `--shx-dir` or `MAIYULAO_SHX_DIR`. The frame is
// opaque, so 204-alpha strokes in a PDF can only come from the SHX glyphs.
fn external_shx_sheet(dir: &Path) -> (std::path::PathBuf, tempfile::TempDir) {
    use acadrust::{entities::LwPolyline, Vector2};

    let fonts = hermetic_tempdir();
    std::fs::write(
        fonts.path().join("frame_only.shx"),
        acadrust::render::acadrust_shx(),
    )
    .unwrap();
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let mut frame = LwPolyline::from_points(vec![
        Vector2::new(0., 0.),
        Vector2::new(841., 0.),
        Vector2::new(841., 594.),
        Vector2::new(0., 594.),
    ]);
    frame.is_closed = true;
    doc.add_entity(EntityType::LwPolyline(frame)).unwrap();
    let mut style = TextStyle::new("EXTERNAL");
    style.font_file = "frame_only.shx".into();
    doc.text_styles.add(style).unwrap();
    let mut text = Text::with_value("ABC", Vector3::new(100., 300., 0.)).with_height(24.);
    text.style = "EXTERNAL".into();
    text.common.transparency = Transparency::from_percent_points(20.);
    doc.add_entity(EntityType::Text(text)).unwrap();
    let source = dir.join("sheet.dxf");
    DxfWriter::new(&doc).write_to_file(&source).unwrap();
    (source, fonts)
}

fn has_shx_strokes(pdf: &serde_json::Value) -> bool {
    pdf_paints(Path::new(pdf.as_str().expect("pdf path"))).strokes.contains(&204)
}

fn reports_missing_shx(reasons: &serde_json::Value) -> bool {
    reasons
        .as_array()
        .is_some_and(|reasons| reasons.iter().any(|reason| reason == "missing_shx_fonts(1)"))
}

#[test]
fn split_pdfs_use_the_same_shx_directory_as_the_frame_image() {
    let tmp = hermetic_tempdir();
    let (source, fonts) = external_shx_sheet(tmp.path());

    let mut reference = None;
    for mode in ["missing", "environment", "option"] {
        let output = tmp.path().join(mode);
        let mut cmd = hermetic_cmd();
        cmd.current_dir(tmp.path()).args([
            "render",
            path_str(&source),
            "--split-frames",
            "--format",
            "pdf",
            "-o",
            path_str(&output),
            "--json",
        ]);
        if mode == "environment" {
            cmd.env("MAIYULAO_SHX_DIR", fonts.path());
        } else if mode == "option" {
            cmd.arg("--shx-dir").arg(fonts.path());
        }
        let result = cmd.output().unwrap();
        assert!(result.status.success(), "{mode}: {result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["frame_count"], 1, "{mode}: {report}");
        let item = &report["items"][0];
        let jpg = std::fs::read(item["jpg_path"].as_str().unwrap()).unwrap();
        if mode == "environment" {
            reference = Some(jpg);
        } else if mode == "option" {
            assert!(
                reference.as_ref() == Some(&jpg),
                "JPG differs from environment"
            );
        }
        let strokes = [&item["pdf_path"], &report["combined_pdf_path"]].map(has_shx_strokes);
        assert_eq!(strokes, [mode != "missing"; 2], "{mode}: {report}");
        assert_eq!(
            reports_missing_shx(&report["pdf_degraded_reasons"]),
            mode == "missing",
            "{mode}: {report}"
        );
    }
}

// `render -o x.pdf --export-cad-dir DIR` (the ExportCad route) writes its combined
// PDF through the unified frame exporter, which must honour the same SHX
// directory as every other PDF route. The option augments the environment, so an
// environment directory without the font must not hide the one given by option,
// and a directory that does not exist only degrades instead of failing.
#[test]
fn export_cad_combined_pdf_uses_the_shx_directory() {
    let tmp = hermetic_tempdir();
    let (source, fonts) = external_shx_sheet(tmp.path());
    let empty = hermetic_tempdir();
    let absent = tmp.path().join("no_such_shx_dir");

    let cases: [(&str, Option<&Path>, Option<&Path>, bool); 5] = [
        ("missing", None, None, false),
        ("absent_option", None, Some(absent.as_path()), false),
        ("environment", Some(fonts.path()), None, true),
        ("option", None, Some(fonts.path()), true),
        ("option_over_empty_environment", Some(empty.path()), Some(fonts.path()), true),
    ];
    for (mode, env_dir, opt_dir, found) in cases {
        let pdf = tmp.path().join(format!("{mode}.pdf"));
        let cad_dir = tmp.path().join(format!("cad_{mode}"));
        let mut cmd = hermetic_cmd();
        cmd.current_dir(tmp.path()).args([
            "render",
            path_str(&source),
            "-o",
            path_str(&pdf),
            "--export-cad-dir",
            path_str(&cad_dir),
            "--cad-format",
            "dxf",
            "--json",
        ]);
        if let Some(dir) = env_dir {
            cmd.env("MAIYULAO_SHX_DIR", dir);
        }
        if let Some(dir) = opt_dir {
            cmd.arg("--shx-dir").arg(dir);
        }
        let result = cmd.output().unwrap();
        assert!(result.status.success(), "{mode}: {result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["frame_count"], 1, "{mode}: {report}");
        assert_eq!(report["combined_pdf_path"], path_str(&pdf), "{mode}: {report}");
        assert_eq!(has_shx_strokes(&report["combined_pdf_path"]), found, "{mode}: {report}");
        assert_eq!(
            reports_missing_shx(&report["pdf_degraded_reasons"]),
            !found,
            "{mode}: {report}"
        );
        let cad_path = report["items"][0]["cad_path"].as_str().expect("cad_path");
        assert!(Path::new(cad_path).is_file(), "{mode}: {report}");
    }
}

// Library callers reach the unified exporter with both a per-frame directory and
// a custom combined PDF; both PDFs must resolve the glyphs from `shx_dir`.
#[test]
fn unified_export_passes_shx_dir_to_frame_and_custom_pdfs() {
    use _rust_core::batch_frames::export_frames_unified_with_cad_rs;

    let tmp = hermetic_tempdir();
    let (source, fonts) = external_shx_sheet(tmp.path());
    for (mode, shx_dir) in [("missing", None), ("option", fonts.path().to_str())] {
        let frames_dir = tmp.path().join(format!("frames_{mode}"));
        let custom = tmp.path().join(format!("custom_{mode}.pdf"));
        let res = export_frames_unified_with_cad_rs(
            path_str(&source),
            "Model",
            false,
            frames_dir.to_str(),
            custom.to_str(),
            None,
            "dwg",
            "color",
            800,
            100,
            None,
            None,
            false,
            shx_dir,
        )
        .unwrap_or_else(|e| panic!("{mode}: {e}"));
        assert_eq!(res.frame_count, 1, "{mode}");
        assert_eq!(res.combined_pdf_path.as_deref(), custom.to_str(), "{mode}");
        let found = shx_dir.is_some();
        let item_pdf = res.items[0].pdf_path.clone().expect("per-frame pdf");
        let strokes = [item_pdf.as_str(), custom.to_str().unwrap()]
            .map(|pdf| pdf_paints(Path::new(pdf)).strokes.contains(&204));
        assert_eq!(strokes, [found; 2], "{mode}: {:?}", res.pdf_degraded_reasons);
        assert_eq!(
            res.pdf_degraded_reasons.iter().any(|r| r == "missing_shx_fonts(1)"),
            !found,
            "{mode}: {:?}",
            res.pdf_degraded_reasons
        );
    }
}

// `PdfRenderRequest { split_frames: true, .. }` (shared by CLI and MCP) must not
// drop the request's `shx_dir` on its split-frame branch.
#[test]
fn pdf_render_request_split_frames_honours_shx_dir() {
    use _rust_core::command_dispatch::{execute_pdf_render, PdfRenderOutput, PdfRenderRequest};

    let tmp = hermetic_tempdir();
    let (source, fonts) = external_shx_sheet(tmp.path());
    for (mode, shx_dir) in [("missing", None), ("option", fonts.path().to_str())] {
        let out = tmp.path().join(format!("split_{mode}"));
        let output = execute_pdf_render(&PdfRenderRequest {
            file: path_str(&source),
            out: path_str(&out),
            layout: "Model",
            theme: "color",
            split_frames: true,
            shx_dir,
            ..Default::default()
        })
        .unwrap_or_else(|e| panic!("{mode}: {e}"));
        let PdfRenderOutput::SplitFrames(res) = output else {
            panic!("{mode}: expected split-frame output");
        };
        let found = shx_dir.is_some();
        let combined = res.combined_pdf_path.clone().expect("combined pdf");
        assert_eq!(
            pdf_paints(Path::new(&combined)).strokes.contains(&204),
            found,
            "{mode}: {:?}",
            res.pdf_degraded_reasons
        );
        assert_eq!(
            res.pdf_degraded_reasons.iter().any(|r| r == "missing_shx_fonts(1)"),
            !found,
            "{mode}: {:?}",
            res.pdf_degraded_reasons
        );
    }
}
