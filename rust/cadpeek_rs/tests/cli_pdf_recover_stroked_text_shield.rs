#![cfg(feature = "cli")]
//! PDF 导入 `recover` 阶段的笔画文字屏蔽 —— CLI 黑盒测试（#937 复核）
//!
//! 页面没有任何文字对象，只有 15 行笔画 `T`（每行 8 个：横笔共线等距，竖笔落在横笔上）
//! 和一条远处的真实虚线（24 段 6 pt 短划、3 pt 间隙，尺寸与字形笔画相当）。
//! * 等距重复字形的横笔不得被并成 DASHED：只有那条真实虚线被合并；
//! * 每行字形都原样进入 `stroked_text_rois`，`recover_report.stroked_text_strokes_shielded`
//!   恰好等于字形笔画数（240），虚线不被屏蔽。
//!
//! 另一页是两行曲线字形（各 12 个 3.5 mm 高的圆环，字距 0.3 h、行距 1 h）和一根孤立短竖线，
//! 分别以「每个圆环一条闭合路径」和「每个圆环炸成 24 段弦线」两种写法输出：
//! * 两种写法的 ROI 划分必须一致 —— 每行恰好一个 ROI，不按弦线拆成逐字 ROI，也不把两行并成一个；
//! * 孤立短竖线不进入任何 ROI、不被屏蔽。
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");
const ROWS: usize = 15;
const GLYPHS_PER_ROW: usize = 8;
const DASHES: usize = 24;

fn write_pdf(path: &Path, ops: &[String]) {
    let content = ops.join("\n");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1));
    for off in offsets {
        out.push_str(&format!("{off:010} 00000 n \n"));
    }
    out.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1));
    std::fs::write(path, out).expect("write stroked text pdf");
}

fn write_stroked_t_rows_pdf(path: &Path) {
    let mut ops = vec!["0.3 w".to_string(), "20 20 m 575 20 l 575 822 l 20 822 l h S".to_string()];
    let mut seg = |x0: f64, y0: f64, x1: f64, y1: f64| ops.push(format!("{x0:.3} {y0:.3} m {x1:.3} {y1:.3} l S"));
    let (h, w, adv) = (10.0, 6.0, 8.0);
    for r in 0..ROWS {
        let y = 700.0 - r as f64 * 20.0;
        for i in 0..GLYPHS_PER_ROW {
            let x = 60.0 + i as f64 * adv;
            seg(x, y + h, x + w, y + h);
            seg(x + w / 2.0, y + h, x + w / 2.0, y);
        }
    }
    for i in 0..DASHES {
        let x = 300.0 + i as f64 * 9.0;
        seg(x, 150.0, x + 6.0, 150.0);
    }
    write_pdf(path, &ops);
}

fn render_recover(dir: &Path, pdf: &str) -> Value {
    let dxf = pdf.replace(".pdf", ".dxf");
    let out = Command::new(BIN)
        .current_dir(dir)
        .args(["import-pdf", pdf, "-o", &dxf, "--json"])
        .output()
        .expect("run maiyulao-cad import-pdf");
    assert!(out.status.success(), "import-pdf failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("render json")
}

#[test]
fn equidistant_stroked_glyphs_are_shielded_while_the_real_dashed_line_still_merges() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_stroked_t_rows_pdf(&tmp.path().join("stroked_t_rows.pdf"));
    let res = render_recover(tmp.path(), "stroked_t_rows.pdf");
    assert_eq!(res["text_entities"], 0, "{res}");
    assert_eq!(res["stroked_text_suspected"], true, "{res}");

    let rep = &res["recover_report"];
    let glyph_strokes = ROWS * GLYPHS_PER_ROW * 2;
    assert_eq!(rep["dashed_count"], 1, "only the real dashed line may merge: {rep}");
    assert_eq!(rep["groups_merged"], 1, "{rep}");
    assert_eq!(rep["segments_removed"], DASHES, "{rep}");
    assert_eq!(rep["stroked_text_strokes_shielded"], glyph_strokes, "{rep}");

    let rois = res["stroked_text_rois"].as_array().expect("stroked_text_rois");
    assert_eq!(rois.len(), ROWS, "one ROI per glyph row: {rois:?}");
    for roi in rois {
        assert_eq!(roi["stroke_count"], GLYPHS_PER_ROW * 2, "{roi}");
        assert_eq!(roi["handles"].as_array().map(Vec::len), Some(GLYPHS_PER_ROW * 2), "{roi}");
    }
    let mut all: Vec<&str> = rois
        .iter()
        .flat_map(|r| r["handles"].as_array().into_iter().flatten().filter_map(Value::as_str))
        .collect();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), glyph_strokes, "every glyph stroke survives exactly once");
}

const RING_ROWS: usize = 2;
const RINGS_PER_ROW: usize = 12;
const RING_CHORDS: usize = 24;

/// Two rows of stroked rings (3.5 mm high, 0.3 h apart, rows 1 h apart) and a lone 3 mm stub
/// 0.9 h right of the first row. `chords` explodes every ring into 24 LINE segments, as PDF
/// writers do with curved SHX glyphs; otherwise each ring is one closed path.
fn write_ring_rows_pdf(path: &Path, chords: bool) {
    let mm = 72.0 / 25.4;
    let (h, x0, y0) = (3.5 * mm, 100.0, 600.0);
    let p = |x: f64, y: f64| format!("{:.4} {:.4}", x0 + x, y0 + y);
    let mut ops = vec!["0.3 w".to_string()];
    for r in 0..RING_ROWS {
        let cy = -2.0 * h * r as f64;
        for g in 0..RINGS_PER_ROW {
            let cx = g as f64 * 1.3 * h;
            let pts: Vec<String> = (0..RING_CHORDS)
                .map(|k| {
                    let a = std::f64::consts::TAU * k as f64 / RING_CHORDS as f64;
                    p(cx + 0.5 * h * a.cos(), cy + 0.5 * h * a.sin())
                })
                .collect();
            if chords {
                for k in 0..RING_CHORDS {
                    ops.push(format!("{} m {} l S", pts[k], pts[(k + 1) % RING_CHORDS]));
                }
            } else {
                let tail: Vec<String> = pts[1..].iter().map(|q| format!("{q} l")).collect();
                ops.push(format!("{} m {} h S", pts[0], tail.join(" ")));
            }
        }
    }
    let x = (RINGS_PER_ROW - 1) as f64 * 1.3 * h + 0.5 * h + 0.9 * h;
    ops.push(format!("{} m {} l S", p(x, -0.5 * h), p(x, 0.5 * h - 0.5 * mm)));
    write_pdf(path, &ops);
}

#[test]
fn curved_stroked_glyph_rows_get_one_roi_each_whether_drawn_as_paths_or_exploded_chords() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for (chords, strokes_per_ring) in [(false, 1), (true, RING_CHORDS)] {
        let name = if chords { "ring_chords.pdf" } else { "ring_paths.pdf" };
        write_ring_rows_pdf(&tmp.path().join(name), chords);
        let res = render_recover(tmp.path(), name);
        assert_eq!(res["text_entities"], 0, "{res}");
        assert_eq!(res["stroked_text_suspected"], true, "{res}");
        let row_strokes = RINGS_PER_ROW * strokes_per_ring;
        let rois = res["stroked_text_rois"].as_array().expect("stroked_text_rois");
        assert_eq!(rois.len(), RING_ROWS, "chords={chords}: one ROI per row: {rois:?}");
        for roi in rois {
            assert_eq!(roi["stroke_count"], row_strokes, "chords={chords}: {roi}");
        }
        // Only the rings are shielded: the lone stub reads as no text and is in no ROI.
        assert_eq!(
            res["recover_report"]["stroked_text_strokes_shielded"],
            RING_ROWS * row_strokes,
            "chords={chords}: {res}"
        );
    }
}
