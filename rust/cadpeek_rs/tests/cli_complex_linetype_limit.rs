#![cfg(feature = "cli")]
//! Complex linetypes must never vanish beyond the expansion budget (#1061).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::entities::Line;
use acadrust::tables::linetype::LineTypeComplexContent;
use acadrust::tables::{LineType, LineTypeElement};
use acadrust::{CadDocument, DxfWriter, EntityType};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use std::path::Path;

fn write_drawing(path: &Path, length: f64) {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("LETTERS");
    let mut dash = LineTypeElement::dash(0.5);
    dash.complex_mut().content = LineTypeComplexContent::Text { text: "A".into() };
    pattern.add_element(dash);
    pattern.add_element(LineTypeElement::space(0.5));
    doc.line_types.add(pattern).unwrap();
    for y in [0.0, length / 4.0] {
        let mut line = Line::from_coords(0.0, y, 0.0, length, y, 0.0);
        line.common.linetype = "LETTERS".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn render_reports_only_over_budget_complex_linetypes() {
    let ws = hermetic_tempdir();
    for (case, length, limited) in [("long", 8192.0, true), ("short", 8.0, false)] {
        let input = ws.path().join(format!("{case}.dxf"));
        write_drawing(&input, length);
        for ext in ["svg", "png", "pdf"] {
            let out = input.with_extension(ext);
            let result = run_json(
                &["render", path_str(&input), "-o", path_str(&out), "--json"],
                ws.path(),
                &format!("{case}-{ext}"),
            );
            let reasons = &result["degraded_reasons"];
            let limits: Vec<_> = reasons
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r.as_str())
                .filter(|r| r.contains("complex_linetype_rep_limit"))
                .collect();
            if !limited {
                assert!(limits.is_empty(), "{case}-{ext}: {reasons}");
                continue;
            }
            assert_eq!(
                limits,
                ["resource_limit_exceeded(complex_linetype_rep_limit=2)"],
                "{case}-{ext}: {reasons}"
            );
            assert_eq!(result["degraded"], true, "{case}-{ext}");
            if ext == "svg" {
                let svg = std::fs::read_to_string(out).unwrap();
                let width = result["width"].as_f64().expect("SVG width");
                let ends: Vec<_> = svg
                    .split("<path d=\"")
                    .skip(1)
                    .filter_map(|p| p.split('"').next())
                    .flat_map(|d| d.split('H').skip(1))
                    .filter_map(|tail| tail.split('M').next()?.parse::<f64>().ok())
                    .collect();
                assert_eq!(ends.len(), 2);
                assert!(ends.iter().all(|x| *x > width * 0.9), "{ends:?}");
            }
        }
    }
}
