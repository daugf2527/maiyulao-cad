//! #1032：MTEXT 里 `\\` 是字面反斜杠，其后的 `U+XXXX` / `M+nXXXX` 是普通文字（AutoCAD、ezdxf
//! `plain_mtext` 语义）；真正的 `\U+` / `\M+` 转义在 MTEXT 分词时只解码一次，解出的字符是字面文字，
//! 不会再变成格式码，逐 span 解码也不会二次解码。TEXT 没有 `\\` 转义语义，其 `\U+` 解码保持不变。

use _rust_core::decode_ctx::{
    decode_cad_text_with_registry, decode_mtext_span_with_registry, DocDecodeCtx,
};
use cad_kernel::mtext::strip_mtext_codes;

/// (原始 MTEXT, 期望纯文字)：反例（转义反斜杠后不解码）与正例（真转义仍解码）。
const CASES: &[(&str, &str)] = &[
    (r"C:\\U+0041B", r"C:\U+0041B"),
    (r"50\\U+00B0 C", r"50\U+00B0 C"),
    (r"X\\u+0042Y", r"X\u+0042Y"),
    (r"{\\U+0043}Z", r"\U+0043Z"),
    (r"{{{\\U+0043}}}Z", r"\U+0043Z"),
    (r"{\C1;R\\M+5B0A1}", r"R\M+5B0A1"),
    (r"\\\\U+0041", r"\\U+0041"),
    (r"\U+00B0", "\u{00B0}"),
    (r"\u+00b0", "\u{00B0}"),
    (r"\\\U+00B0", "\\\u{00B0}"),
    (r"x\U+D83D\U+DE00y", "x\u{1F600}y"),
    (r"\M+5B0A1", "\u{554A}"),
    (r"a\U+005CPb", r"a\Pb"),
    (r"\U+005CU+0041", r"\U+0041"),
    (r"\U+007B\C1;x\U+007D", "{x}"),
    (r"\U+D83Dz", r"\U+D83Dz"),
];

#[test]
fn mtext_escaped_backslash_reads_as_text_under_every_code_page() {
    for code_page in ["ANSI_1252", "ANSI_936", "ANSI_932", "ANSI_949", "ANSI_950", "UTF-8"] {
        let ctx = DocDecodeCtx::from_code_page(code_page);
        for (raw, expected) in CASES {
            assert_eq!(ctx.strip_mtext(raw, ""), *expected, "{raw:?} under {code_page}");
            assert_eq!(strip_mtext_codes(raw), *expected, "{raw:?} stateless");
        }
    }
}

#[test]
fn mtext_escape_scan_holds_for_long_and_deeply_nested_text() {
    let ctx = DocDecodeCtx::default_western();
    let count = 8192;
    assert_eq!(
        ctx.strip_mtext(&r"\\U+0041".repeat(count), ""),
        r"\U+0041".repeat(count)
    );
    assert_eq!(ctx.strip_mtext(&r"\U+0041".repeat(count), ""), "A".repeat(count));
    let depth = 128;
    let nested = format!("{}\\\\U+0043{}Z", "{".repeat(depth), "}".repeat(depth));
    assert_eq!(ctx.strip_mtext(&nested, ""), r"\U+0043Z");
}

#[test]
fn mtext_span_is_never_decoded_twice_while_text_keeps_its_escapes() {
    let ctx = DocDecodeCtx::default_western();
    let enc = ctx.legacy_encoding;
    // 一个 MTEXT span 已是最终文字：其中的反斜杠是字面字符。
    let span = decode_mtext_span_with_registry(r"C:\U+0041B", "", "ANSI_1252", enc, None).0;
    assert_eq!(span, r"C:\U+0041B");
    assert_eq!(ctx.decode_mtext_span(r"50\U+00B0", ""), r"50\U+00B0");
    // TEXT 没有 `\\` 转义：每个 `\U+` 都是转义，行为不变。
    let text = decode_cad_text_with_registry(r"C:\\U+0041B", "", "ANSI_1252", enc, None).0;
    assert_eq!(text, r"C:\AB");
    assert_eq!(ctx.decode_text(r"5\u+00b0", ""), "5\u{00B0}");
}

/// CLI 黑盒：DWG 里的 MTEXT 经 `query --json` 读出时，转义反斜杠后的文字一个都不丢。
#[cfg(feature = "cli")]
#[test]
fn cli_query_keeps_text_after_escaped_backslash() {
    use acadrust::entities::MText;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DwgWriter, EntityType};
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let src = dir.path().join("mtext_1032.dwg");
    let mut doc = CadDocument::new();
    for (i, (raw, _)) in CASES.iter().enumerate() {
        let mut m = MText::new();
        m.value = (*raw).to_string();
        m.height = 2.5;
        m.insertion_point = Vector3::new(0.0, i as f64 * 20.0, 0.0);
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    }
    DwgWriter::write_to_file(&src, &doc).unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd
        .args(["query", src.to_str().unwrap(), "--type", "MTEXT", "--json", "--limit", "100"])
        .current_dir(dir.path())
        .output()
        .expect("run maiyulao-cad query");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("query json");
    let ents = v["entities"].as_array().expect("entities");
    assert_eq!(ents.len(), CASES.len(), "{v}");
    let mut dwg_failures = Vec::new();
    for e in ents {
        let (lo, hi) = (e["bbox"][1].as_f64().expect("bbox"), e["bbox"][3].as_f64().expect("bbox"));
        let i = ((lo + hi) / 2.0 / 20.0).round() as usize;
        let (raw, expected) = CASES[i];
        // Upstream daugf2527/acadrust bit_reader.rs:1811 (`decode_mif`) decodes `\M+` globally on
        // R2007+ DWG strings before cadpeek sees MText.value, so `\\M+5B0A1` arrives as `\啊`.
        // Keep that case tracked separately rather than weakening any other DWG assertion.
        if raw.contains(r"\\M+") {
            continue;
        }
        if e["text"].as_str() != Some(expected) || e["degraded"] == serde_json::Value::Bool(true) {
            dwg_failures.push(format!("{raw:?}: got {:?}, want {expected:?} ({e})", e["text"]));
        }
    }
    assert!(dwg_failures.is_empty(), "DWG CLI failures:\n{}", dwg_failures.join("\n"));
}

/// Blocked upstream in `daugf2527/acadrust` (`bit_reader.rs:1811` `decode_mif`,
/// `dxf/reader/text_reader.rs:144`, `dxf/reader/binary_reader.rs:129`): raw transport
/// decoding does not respect MTEXT's `\\` escaped backslash before `\M+nXXXX`.
#[cfg(feature = "cli")]
#[test]
#[ignore = "upstream acadrust decode_mif/decode_legacy_escapes_in ignores MTEXT \\\\"]
fn cli_query_keeps_text_after_escaped_backslash_mif_upstream() {
    use acadrust::entities::MText;
    use acadrust::{CadDocument, DwgWriter, EntityType};
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let src = dir.path().join("mtext_1032_mif.dwg");
    let mut doc = CadDocument::new();
    let mut m = MText::new();
    m.value = r"{\C1;R\\M+5B0A1}".to_string();
    m.height = 2.5;
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args(["query", src.to_str().unwrap(), "--type", "MTEXT", "--json"])
        .current_dir(dir.path())
        .output()
        .expect("run maiyulao-cad query");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("query json");
    assert_eq!(v["entities"][0]["text"].as_str(), Some(r"R\M+5B0A1"));
}
