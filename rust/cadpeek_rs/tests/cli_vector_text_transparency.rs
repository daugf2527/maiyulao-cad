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
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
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
    doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let pdf = pdf_paints(&render(tmp.path(), &doc, "pdf"));
    assert_eq!(pdf.strokes, [204], "{pdf:?}");
    assert!(pdf.hidden_text && pdf.text.is_empty(), "{pdf:?}");
}

/// One opaque A1 frame with a 20%-transparent text whose SHX font
/// (`frame_only.shx`) exists only in the returned font directory, never next
/// to the drawing. A 204-alpha stroke in a PDF can therefore only come from
/// the text compiled out of that directory.
fn shx_only_in_font_dir(dir: &Path) -> (std::path::PathBuf, tempfile::TempDir) {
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
    doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let source = dir.join("sheet.dxf");
    DxfWriter::new(&doc).write_to_file(&source).unwrap();
    (source, fonts)
}

/// How the SHX directory reaches the CLI. `EmptyOption` passes `--shx-dir`
/// pointing at a directory without the font: it must not mask the diagnostic.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ShxSource {
    Missing,
    Environment,
    Option,
    EmptyOption,
}

const SHX_SOURCES: [ShxSource; 4] = [
    ShxSource::Missing,
    ShxSource::Environment,
    ShxSource::Option,
    ShxSource::EmptyOption,
];

impl ShxSource {
    fn apply(self, cmd: &mut std::process::Command, fonts: &Path, empty: &Path) {
        match self {
            ShxSource::Missing => {}
            ShxSource::Environment => {
                cmd.env("MAIYULAO_SHX_DIR", fonts);
            }
            ShxSource::Option => {
                cmd.arg("--shx-dir").arg(fonts);
            }
            ShxSource::EmptyOption => {
                cmd.arg("--shx-dir").arg(empty);
            }
        }
    }

    fn resolves_font(self) -> bool {
        matches!(self, ShxSource::Environment | ShxSource::Option)
    }
}

fn reports_missing_shx(report: &serde_json::Value) -> bool {
    report["pdf_degraded_reasons"]
        .as_array()
        .is_some_and(|reasons| reasons.iter().any(|reason| reason == "missing_shx_fonts(1)"))
}

fn has_text_strokes(pdf: &serde_json::Value) -> bool {
    pdf_paints(Path::new(pdf.as_str().unwrap())).strokes.contains(&204)
}

#[test]
fn split_pdfs_use_the_same_shx_directory_as_the_frame_image() {
    let tmp = hermetic_tempdir();
    let empty = hermetic_tempdir();
    let (source, fonts) = shx_only_in_font_dir(tmp.path());

    let mut reference = None;
    for mode in SHX_SOURCES {
        let output = tmp.path().join(format!("{mode:?}"));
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
        mode.apply(&mut cmd, fonts.path(), empty.path());
        let result = cmd.output().unwrap();
        assert!(result.status.success(), "{mode:?}: {result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["frame_count"], 1, "{mode:?}: {report}");
        let item = &report["items"][0];
        let jpg = std::fs::read(item["jpg_path"].as_str().unwrap()).unwrap();
        if mode == ShxSource::Environment {
            reference = Some(jpg);
        } else if mode == ShxSource::Option {
            assert!(
                reference.as_ref() == Some(&jpg),
                "JPG differs from environment"
            );
        }
        let strokes = [&item["pdf_path"], &report["combined_pdf_path"]].map(has_text_strokes);
        assert_eq!(strokes, [mode.resolves_font(); 2], "{mode:?}: {report}");
        assert_eq!(reports_missing_shx(&report), !mode.resolves_font(), "{mode:?}: {report}");
    }
}

// `render -o <file>.pdf --export-cad-dir <dir>` (no `--split-frames`) takes the
// ExportCad route: the combined PDF comes from the unified frame export, which
// must honour `--shx-dir` exactly like `MAIYULAO_SHX_DIR`, both for the strokes
// and for the `missing_shx_fonts` diagnostic.
#[test]
fn export_cad_combined_pdf_uses_the_shx_directory() {
    let tmp = hermetic_tempdir();
    let empty = hermetic_tempdir();
    let (source, fonts) = shx_only_in_font_dir(tmp.path());

    for mode in SHX_SOURCES {
        let combined = tmp.path().join(format!("{mode:?}.pdf"));
        let cad_dir = tmp.path().join(format!("{mode:?}_cad"));
        let mut cmd = hermetic_cmd();
        cmd.current_dir(tmp.path()).args([
            "render",
            path_str(&source),
            "-o",
            path_str(&combined),
            "--export-cad-dir",
            path_str(&cad_dir),
            "--cad-format",
            "dxf",
            "--json",
        ]);
        mode.apply(&mut cmd, fonts.path(), empty.path());
        let result = cmd.output().unwrap();
        assert!(result.status.success(), "{mode:?}: {result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["frame_count"], 1, "{mode:?}: {report}");
        assert_eq!(
            report["combined_pdf_path"].as_str().map(Path::new),
            Some(combined.as_path()),
            "{mode:?}: {report}"
        );
        assert!(
            Path::new(report["items"][0]["cad_path"].as_str().unwrap()).is_file(),
            "{mode:?}: {report}"
        );
        assert_eq!(
            has_text_strokes(&report["combined_pdf_path"]),
            mode.resolves_font(),
            "{mode:?}: {report}"
        );
        assert_eq!(reports_missing_shx(&report), !mode.resolves_font(), "{mode:?}: {report}");
    }
}
