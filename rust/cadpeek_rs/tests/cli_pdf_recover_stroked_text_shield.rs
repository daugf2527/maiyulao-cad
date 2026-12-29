#![cfg(feature = "cli")]
//! PDF 导入 `recover` 阶段的笔画文字屏蔽 —— CLI 黑盒测试（#937 复核）
//!
//! 页面没有任何文字对象，只有 15 行笔画 `T`（每行 8 个：横笔共线等距，竖笔落在横笔上）
//! 和一条远处的真实虚线（24 段 6 pt 短划、3 pt 间隙，尺寸与字形笔画相当）。
//! * 等距重复字形的横笔不得被并成 DASHED：只有那条真实虚线被合并；
//! * 每行字形都原样进入 `stroked_text_rois`，`recover_report.stroked_text_strokes_shielded`
//!   恰好等于字形笔画数（240），虚线不被屏蔽。
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");
const ROWS: usize = 15;
const GLYPHS_PER_ROW: usize = 8;
const DASHES: usize = 24;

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

#[test]
fn equidistant_stroked_glyphs_are_shielded_while_the_real_dashed_line_still_merges() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let pdf = tmp.path().join("stroked_t_rows.pdf");
    write_stroked_t_rows_pdf(&pdf);
    let out = Command::new(BIN)
        .current_dir(tmp.path())
        .args(["render", "stroked_t_rows.pdf", "-o", "stroked_t_rows.dxf", "--json"])
        .output()
        .expect("run maiyulao-cad render");
    assert!(out.status.success(), "render failed: {}", String::from_utf8_lossy(&out.stderr));
    let res: Value = serde_json::from_slice(&out.stdout).expect("render json");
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
