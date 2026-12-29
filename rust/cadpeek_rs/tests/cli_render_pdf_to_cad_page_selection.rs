#![cfg(feature = "cli")]
//! `render <in>.pdf -o <out>.dwg|.dxf` converts exactly one whole page (#898).
//!
//! Positive cases check the page the JSON reports, the page that was really written (by geometry)
//! and the `flow.trajectory` steps; negative cases check that a page or option the import cannot
//! honour exits 2 before anything is written, instead of silently converting page 1 or the whole
//! page.

use std::path::Path;

use acadrust::{CadDocument, DwgReader, DxfReader, EntityType};
use serde_json::Value;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// Two 360 x 288 pt pages, each holding one horizontal stroke from x=36: 72 pt long on page 1
/// and 144 pt long on page 2, so the written geometry tells the pages apart.
fn write_two_page_pdf(path: &Path) {
    let page = |content: usize| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 360 288] /Resources << >> /Contents {content} 0 R >>")
    };
    let stream = |body: &str| format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len());
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_owned(),
        page(4),
        stream("0 0 0 RG 1 w 36 72 m 108 72 l S"),
        page(6),
        stream("0 0 0 RG 1 w 36 72 m 180 72 l S"),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (i, body) in objects.iter().enumerate() {
        xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    let start = pdf.len();
    pdf.push_str(&format!(
        "{xref}trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF",
        objects.len() + 1
    ));
    std::fs::write(path, pdf).expect("write two-page pdf");
}

struct Run {
    code: Option<i32>,
    json: Value,
    trace: Vec<Value>,
    stderr: String,
}

fn render(dir: &Path, pdf: &Path, out: &Path, extra: &[&str]) -> Run {
    let trace = dir.join(format!(
        "{}.trace.jsonl",
        out.file_name().and_then(|n| n.to_str()).expect("out name")
    ));
    let mut args = vec!["render", path_str(pdf), "-o", path_str(out), "--json"];
    args.extend_from_slice(extra);
    let output = hermetic_cmd()
        .args(&args)
        .env("CADPEEK_TRACE_JSONL", &trace)
        .output()
        .expect("run maiyulao-cad render");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let json = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    let trace = std::fs::read_to_string(&trace)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("trace jsonl"))
        .collect();
    Run {
        code: output.status.code(),
        json,
        trace,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn trajectory_steps(run: &Run) -> Vec<String> {
    let traj: Vec<&Value> = run
        .trace
        .iter()
        .filter(|r| r["node"] == "flow.trajectory")
        .map(|r| &r["data"])
        .collect();
    assert_eq!(traj.len(), 1, "expected one flow.trajectory: {:?}", run.trace);
    traj[0]["steps"]
        .as_array()
        .expect("trajectory steps")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn read_doc(path: &Path) -> CadDocument {
    let dwg = path.extension().and_then(|e| e.to_str()) == Some("dwg");
    if dwg {
        DwgReader::from_file(path).expect("open dwg").read().expect("read dwg")
    } else {
        DxfReader::from_file(path).expect("open dxf").read().expect("read dxf")
    }
}

/// Total drawn length of straight geometry in model space.
fn stroke_length(path: &Path) -> f64 {
    read_doc(path)
        .entities()
        .map(|e| match e {
            EntityType::Line(l) => {
                let (dx, dy) = (l.end.x - l.start.x, l.end.y - l.start.y);
                dx.hypot(dy)
            }
            EntityType::LwPolyline(p) => p
                .vertices
                .windows(2)
                .map(|w| (w[1].location.x - w[0].location.x).hypot(w[1].location.y - w[0].location.y))
                .sum(),
            _ => 0.0,
        })
        .sum()
}

fn assert_refused(run: &Run, out: &Path, case: &str) {
    assert_eq!(run.code, Some(2), "{case}: expected exit 2, stderr={}", run.stderr);
    assert_eq!(run.json["ok"], false, "{case}: {}", run.json);
    assert!(!out.exists(), "{case}: a refused import must not write {}", out.display());
}

#[test]
fn pdf_to_cad_writes_the_requested_whole_page_for_dwg_and_dxf() {
    let ws = hermetic_tempdir();
    let pdf = ws.path().join("pages.pdf");
    write_two_page_pdf(&pdf);

    for ext in ["dwg", "dxf"] {
        let default_out = ws.path().join(format!("default.{ext}"));
        let default = render(ws.path(), &pdf, &default_out, &[]);
        assert_eq!(default.code, Some(0), "default {ext}: {}", default.stderr);
        assert_eq!(default.json["page"], 1);
        assert_eq!(default.json["page_count"], 2);
        let page1 = stroke_length(&default_out);
        assert!(page1 > 0.0, "page 1 {ext} wrote no stroke");
        let steps = trajectory_steps(&default);
        assert!(
            steps.iter().any(|s| s.contains("pdf_import.select(auto) -> page=1 (auto)")),
            "{steps:?}"
        );

        for (i, layout) in ["Page 2", "2", "page_2"].into_iter().enumerate() {
            let out = ws.path().join(format!("page2_{i}.{ext}"));
            let run = render(ws.path(), &pdf, &out, &["--layout", layout]);
            assert_eq!(run.code, Some(0), "{layout} {ext}: {}", run.stderr);
            assert_eq!(run.json["page"], 2, "{layout} {ext}");
            let page2 = stroke_length(&out);
            assert!(
                (page2 / page1 - 2.0).abs() < 1e-6,
                "{layout} {ext}: page 2 stroke {page2} must be twice page 1 stroke {page1}"
            );
            let steps = trajectory_steps(&run);
            let wrote = format!("-> page=2/2 {ext}");
            for want in [
                "-> page=2 (explicit)",
                "pdf_import.region(bbox=none norm=none) -> full_page",
                wrote.as_str(),
                "cli.exit",
            ] {
                assert!(steps.iter().any(|s| s.contains(want)), "{layout} {ext}: missing {want} in {steps:?}");
            }
        }
    }
}

#[test]
fn pdf_to_cad_refuses_pages_and_options_it_cannot_honour_without_writing() {
    let ws = hermetic_tempdir();
    let pdf = ws.path().join("pages.pdf");
    write_two_page_pdf(&pdf);

    let cases: [(&str, &[&str]); 13] = [
        ("page_3_out_of_range", &["--layout", "Page 3"]),
        ("page_0", &["--layout", "Page 0"]),
        ("bare_0", &["--layout", "0"]),
        ("page_x", &["--layout", "Page X"]),
        ("all", &["--layout", "all"]),
        ("model", &["--layout", "Model"]),
        ("bbox", &["--layout", "Page 2", "--bbox", "0,0,1,1"]),
        ("norm", &["--layout", "Page 2", "--norm", "0,0,0.1,0.1"]),
        ("bbox_bad", &["--layout", "Page 2", "--bbox", "bad"]),
        ("norm_bad", &["--layout", "Page 2", "--norm", "bad"]),
        ("layer", &["--layout", "Page 2", "--layer", "A-WALL"]),
        ("grid", &["--layout", "Page 2", "--grid"]),
        ("save_context", &["--layout", "Page 2", "--save-context"]),
    ];
    for ext in ["dwg", "dxf"] {
        for (case, extra) in cases {
            let out = ws.path().join(format!("{case}.{ext}"));
            let run = render(ws.path(), &pdf, &out, extra);
            assert_refused(&run, &out, &format!("{case} {ext}"));
            if case != "page_3_out_of_range" {
                let want = if case.ends_with("_bad") { "INVALID_BBOX" } else { "INVALID_ARGS" };
                assert_eq!(run.json["error_code"], want, "{case} {ext}: {}", run.json);
            }
        }
    }
    assert!(
        !ws.path().join(".maiyulao-context.toml").exists(),
        "a refused import must not persist a context file"
    );
    // The region refusal names why, so callers do not mistake it for a bad coordinate.
    let out = ws.path().join("region_message.dwg");
    let run = render(ws.path(), &pdf, &out, &["--layout", "Page 2", "--bbox", "0,0,1,1"]);
    let message = run.json["message"].as_str().unwrap_or_default();
    assert!(message.contains("does not crop"), "{message}");
}
