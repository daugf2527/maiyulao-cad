#![cfg(feature = "cli")]
//! 下层 crate（cad-kernel / cad-shx / cad-sidecar）不读环境变量，配置由入口注入（#283）——
//! CLI 子进程黑盒测试；PyO3 入口见 tests/test_python_runtime.py。
//! 漏掉注入时开关会静默失效，因此用真实子进程验证环境变量确实生效：
//! - 词表消融：title_block-iso.dwg 默认识别出 title_block，任一消融变量置真后为 null；
//! - 炸开笔画文字：inspect 仅输出纯几何 ROI 检测结果，不再拉起外置 OCR 子进程或返回 ocr_status。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量后只设置用例需要的变量。
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// 复制标题栏样本到临时目录，返回副本路径
fn stage_title_block(tmp: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/title_block-iso.dwg");
    let dst = tmp.join("title_block-iso.dwg");
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage title_block-iso.dwg: {e}"));
    dst
}

fn stdout_of(cmd: &mut Command, what: &str) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: spawn failed: {e}"));
    assert!(out.status.success(), "{what} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

/// `inspect <file> --json` 的 inspect 对象
fn cli_inspect(file: &Path, env: &[(&str, &str)]) -> Value {
    let text = stdout_of(
        hermetic_cmd().args(["inspect", path_str(file), "--json"]).envs(env.iter().copied()),
        &format!("inspect with {env:?}"),
    );
    let mut root: Value = serde_json::from_str(&text).expect("inspect stdout is JSON");
    root["inspect"].take()
}

fn assert_title_block(inspect: &Value, expected: bool, what: &str) {
    assert!(inspect["bbox"].is_object(), "{what}: inspect result has no bbox");
    assert_eq!(inspect["title_block"].is_object(), expected, "{what}: {}", inspect["title_block"]);
}

#[test]
fn cli_entry_injects_domain_lexicon_ablation() {
    let tmp = hermetic_tempdir();
    let file = stage_title_block(tmp.path());
    assert_title_block(&cli_inspect(&file, &[]), true, "default");
    for name in [
        "MAIYULAO_DISABLE_DOMAIN_LEXICONS",
        "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN",
        "MAIYULAO_NO_TITLEBLOCK_LEXICON",
    ] {
        assert_title_block(&cli_inspect(&file, &[(name, "1")]), false, name);
    }
}

/// 13 个炸开的 E 形字（各 4 条短线）排成一行，外加 400×300 图框；没有 TEXT
fn write_exploded_text_dxf(path: &Path) {
    let mut lines = vec![
        (0.0, 0.0, 400.0, 0.0),
        (400.0, 0.0, 400.0, 300.0),
        (400.0, 300.0, 0.0, 300.0),
        (0.0, 300.0, 0.0, 0.0),
    ];
    for i in 0..13 {
        let (x, y, w, h) = (50.0 + f64::from(i) * 5.5, 120.0, 3.5, 5.0);
        lines.extend([
            (x, y, x, y + h),
            (x, y + h, x + w, y + h),
            (x, y + h * 0.5, x + w * 0.8, y + h * 0.5),
            (x, y, x + w, y),
        ]);
    }
    let mut dxf = String::from("0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n");
    for (x0, y0, x1, y1) in lines {
        dxf.push_str(&format!("0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"));
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(path, dxf).expect("write exploded text dxf");
}

/// 炸开的笔画文字仅返回纯几何 ROI 诊断字段，不再包含外置 OCR 子进程字段。
#[test]
fn inspect_reports_pure_geometric_exploded_stroke_rois_without_ocr_sidecar() {
    let tmp = hermetic_tempdir();
    let file = tmp.path().join("exploded.dxf");
    write_exploded_text_dxf(&file);
    let inspect = cli_inspect(&file, &[]);
    let diag = &inspect["exploded_stroke_text"];
    assert_eq!(diag["exploded_stroke_text_detected"], true, "{diag}");
    assert!(
        diag["candidate_text_rois"]
            .as_array()
            .is_some_and(|rois| !rois.is_empty()),
        "{diag}"
    );
    assert!(diag.get("ocr_status").is_none(), "{diag}");
}
