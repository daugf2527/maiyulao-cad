#![cfg(feature = "cli")]
//! missing_font_glyphs degraded 信号 —— CLI 黑盒测试
//!
//! 字形覆盖缺失（渲染 tofu）必须触发 degraded 并携带可操作的 remediation；
//! 纯 ASCII 等被覆盖文本不得误报。使用 U+E000 私用区字符保证任何系统字体环境
//! 下都确定缺失（不依赖测试机是否安装 CJK 字体）。
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn run_json(args: &[&str]) -> Value {
    let out: Output = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

/// 最小 DXF：一个 TTF 样式 TEXT 实体，内容自定义
fn write_text_dxf(path: &Path, text: &str) {
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n0\nENDSEC\n\
         0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n\
         0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n\
         0\nTABLE\n2\nSTYLE\n70\n1\n\
         0\nSTYLE\n2\nTTFSTYLE\n70\n0\n40\n0.0\n41\n1.0\n50\n0.0\n71\n0\n42\n0.2\n3\nsimhei.ttf\n4\n\n0\nENDTAB\n\
         0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
         0\nTEXT\n8\n0\n7\nTTFSTYLE\n10\n100.0\n20\n100.0\n30\n0.0\n40\n20.0\n1\n{text}\n\
         0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(path, dxf).expect("write dxf");
}

fn render_json(tmp: &Path, dxf: &Path) -> Value {
    let out = tmp.join("out.png");
    run_json(&[
        "render",
        dxf.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--json",
    ])
}

#[test]
fn uncovered_glyph_triggers_degraded_with_remediation() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("pua.dxf");
    // U+E000 私用区：任何正常字体都不覆盖，测试结果与系统字体环境无关
    write_text_dxf(&dxf, "AB\u{E000}12");
    let v = render_json(tmp.path(), &dxf);
    assert_eq!(v["degraded"], true, "uncovered glyph must degrade: {v}");
    let reasons = v["degraded_reasons"].as_array().expect("reasons array");
    assert!(
        reasons.iter().any(|r| r.as_str().unwrap_or("").starts_with("missing_font_glyphs(")),
        "expected missing_font_glyphs reason, got {reasons:?}"
    );
    let mg = &v["missing_glyphs"];
    assert!(mg["count"].as_u64().unwrap_or(0) >= 1, "missing count: {mg}");
    assert!(
        mg["remediation"].as_str().unwrap_or("").contains("--font"),
        "remediation must be actionable: {mg}"
    );
}

#[test]
fn covered_ascii_text_does_not_flag_missing_glyphs() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("ascii.dxf");
    write_text_dxf(&dxf, "ABC123");
    let v = render_json(tmp.path(), &dxf);
    let reasons: Vec<String> = v["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().filter_map(|r| r.as_str().map(String::from)).collect())
        .unwrap_or_default();
    assert!(
        !reasons.iter().any(|r| r.starts_with("missing_font_glyphs(")),
        "covered ASCII must not flag missing glyphs: {reasons:?}"
    );
    assert!(
        v.get("missing_glyphs").is_none() || v["missing_glyphs"].is_null(),
        "no missing_glyphs report expected: {}",
        v["missing_glyphs"]
    );
}
