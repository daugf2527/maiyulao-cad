#![cfg(feature = "cli")]
//! 下层 crate（cad-kernel / cad-shx / cad-sidecar）不读环境变量，配置由入口注入（#283）——
//! CLI 与 MCP 子进程黑盒测试；PyO3 入口见 tests/test_python_runtime.py。
//! 漏掉注入时开关会静默失效，因此每个入口都用真实子进程验证环境变量确实生效：
//! - 词表消融：title_block-iso.dwg 默认识别出 title_block，任一消融变量置真后为 null；
//! - OCR sidecar：炸开的笔画文字在未配置时报 sidecar_not_configured，主名与旧名都能启用。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量后只设置用例需要的变量。
use serde_json::{json, Value};
use std::fs::File;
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

/// 在一个 MCP 会话中调用 cad_inspect，返回其 inspect 结果
fn mcp_inspect(tmp: &Path, file: &Path, env: &[(&str, &str)]) -> Value {
    let requests = [
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "cad_inspect", "arguments": {"file": path_str(file)}}}),
    ];
    let input = tmp.join("requests.jsonl");
    std::fs::write(&input, requests.map(|r| format!("{r}\n")).concat()).expect("write MCP requests");
    let text = stdout_of(
        hermetic_cmd()
            .args(["mcp", "--profile", "core", "--workspace", path_str(tmp)])
            .envs(env.iter().copied())
            .stdin(File::open(&input).expect("open MCP requests")),
        &format!("mcp with {env:?}"),
    );
    let response = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("MCP line is JSON"))
        .find(|v| v["id"] == 1)
        .expect("cad_inspect response");
    assert_eq!(response["result"]["isError"], false, "cad_inspect failed");
    let body = response["result"]["content"][0]["text"].as_str().expect("text content");
    serde_json::from_str(body).expect("cad_inspect text is JSON")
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

#[test]
fn mcp_entry_injects_domain_lexicon_ablation() {
    let tmp = hermetic_tempdir();
    let file = stage_title_block(tmp.path());
    assert_title_block(&mcp_inspect(tmp.path(), &file, &[]), true, "default");
    let ablated = mcp_inspect(tmp.path(), &file, &[("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1")]);
    assert_title_block(&ablated, false, "ablated");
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

/// 指向不存在的程序即可区分"已配置但启动失败"与"未配置"，无需真实 OCR 程序
#[test]
fn ocr_sidecar_accepts_primary_and_legacy_variable() {
    let tmp = hermetic_tempdir();
    let file = tmp.path().join("exploded.dxf");
    write_exploded_text_dxf(&file);
    let absent = tmp.path().join("no-such-ocr");
    let status = |env: &[(&str, &str)]| cli_inspect(&file, env)["exploded_stroke_text"]["ocr_status"].take();
    assert_eq!(status(&[]), "sidecar_not_configured");
    for name in ["MAIYULAO_OCR_SIDECAR", "CADPEEK_OCR_SIDECAR"] {
        assert_eq!(status(&[(name, "  ")]), "sidecar_not_configured", "blank {name}");
        assert_eq!(status(&[(name, path_str(&absent))]), "sidecar_error", "{name}");
    }
}
