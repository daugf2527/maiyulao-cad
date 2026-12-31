#![cfg(feature = "cli")]
//! #919: `import-pdf in.pdf -o out.dwg|.dxf` on a blank PDF page fails with `EMPTY_DRAWING` and writes
//! nothing, instead of writing a zero-entity drawing reported as `ok` that only a later render
//! rejects. Drawn pages of the same book still convert and report `page_content: "drawing"`.

use serde_json::Value;
use std::io::Write as _;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// Multi-page PDF, one `(width_pt, height_pt, content)` triple per page, with Helvetica as `/F1`.
fn book_pdf(pages: &[(f64, f64, &str)]) -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut kids = Vec::new();
    for (w, h, stream) in pages {
        let page_id = objs.len() + 1;
        kids.push(format!("{page_id} 0 R"));
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            page_id + 1
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len());
    let mut buf: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (idx, body) in objs.iter().enumerate() {
        offsets.push(buf.len());
        writeln!(buf, "{} 0 obj\n{body}\nendobj", idx + 1).unwrap();
    }
    let xref_pos = buf.len();
    writeln!(buf, "xref\n0 {}\n0000000000 65535 f ", objs.len() + 1).unwrap();
    for off in offsets {
        writeln!(buf, "{off:010} 00000 n ").unwrap();
    }
    write!(buf, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n", objs.len() + 1).unwrap();
    buf
}

fn import_pdf(src: &Path, out: &Path, layout: &str) -> (Option<i32>, Value) {
    let output = hermetic_cmd()
        .args(["import-pdf", path_str(src), "--layout", layout, "-o", path_str(out), "--json"])
        .output()
        .expect("run CLI");
    let json = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    });
    (output.status.code(), json)
}

#[test]
fn blank_pdf_page_is_an_empty_drawing_error_and_writes_nothing() {
    // US Letter as in the issue, plus the 3 x 3 unit minimum and 200 in maximum page sizes.
    for (w, h) in [(612.0, 792.0), (3.0, 3.0), (14_400.0, 14_400.0)] {
        for stream in ["", "q q Q Q"] {
            let dir = hermetic_tempdir();
            let src = dir.path().join("blank.pdf");
            std::fs::write(&src, book_pdf(&[(w, h, stream)])).unwrap();
            for ext in ["dwg", "dxf"] {
                let out = dir.path().join(format!("blank.{ext}"));
                let (code, json) = import_pdf(&src, &out, "Page 1");
                let what = format!("{w}x{h} {stream:?} {ext}: {json}");
                assert_eq!(code, Some(1), "{what}");
                assert_eq!(json["ok"], false, "{what}");
                assert_eq!(json["error_code"], "EMPTY_DRAWING", "{what}");
                assert!(json["message"].as_str().unwrap().contains("page 1 of 1 is blank"), "{what}");
                assert!(!out.exists(), "{what}");
            }
        }
    }
}

#[test]
fn blank_page_of_a_book_keeps_its_page_number_and_drawn_pages_still_convert() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("book.pdf");
    let pages = [
        (612.0, 792.0, "0 0 0 RG 1 w 72 72 m 540 720 l S"),
        (612.0, 792.0, ""),
        (612.0, 792.0, "BT /F1 12 Tf 72 72 Td (NOTE) Tj ET"),
    ];
    std::fs::write(&src, book_pdf(&pages)).unwrap();

    let out = dir.path().join("p2.dwg");
    let (code, json) = import_pdf(&src, &out, "Page 2");
    assert_eq!((code, &json["error_code"]), (Some(1), &Value::from("EMPTY_DRAWING")), "{json}");
    assert!(json["message"].as_str().unwrap().contains("page 2 of 3 is blank"), "{json}");
    assert!(!out.exists());

    for (page, layout) in [(1, "Page 1"), (3, "Page 3")] {
        for ext in ["dwg", "dxf"] {
            let out = dir.path().join(format!("p{page}.{ext}"));
            let (code, json) = import_pdf(&src, &out, layout);
            assert_eq!(code, Some(0), "{json}");
            assert_eq!(json["ok"], true, "{json}");
            assert_eq!(json["page"], page, "{json}");
            assert_eq!(json["page_count"], 3, "{json}");
            assert_eq!(json["page_content"], "drawing", "{json}");
            assert_eq!(json["empty_output"], false, "{json}");
            assert!(out.exists(), "{json}");
            // The converted drawing renders again; the issue's second step no longer fails.
            let again = out.with_extension(format!("{ext}.pdf"));
            let rerender = hermetic_cmd()
                .args(["render", path_str(&out), "-o", path_str(&again), "--json"])
                .output()
                .expect("rerender");
            assert!(rerender.status.success(), "{}", String::from_utf8_lossy(&rerender.stdout));
        }
    }
}
