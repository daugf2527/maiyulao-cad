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
    // 堆叠文字里转义出的 `;` `/` `#` `^` 是字面字符：既不提前结束堆叠，也不拆分它。
    (r"\S1\U+003B2^3;", "1;2/3"),
    (r"\S1\;2^3;", "1;2/3"),
    (r"\S1\U+002F2/3;", "1/2/3"),
    // 转义出的 `%` 是字面字符，不和后面的 `%` 拼成 `%%d`。
    (r"\U+0025\U+0025d", "%%d"),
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

/// 把 CASES 写成 `ext` 格式、`version` 版本的图纸，用 `query --json` 读回每条 MTEXT 的文字。
#[cfg(feature = "cli")]
fn cli_query_cases(ext: &str, version: acadrust::DxfVersion) -> Vec<String> {
    use acadrust::entities::MText;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DwgWriter, DxfWriter, EntityType};
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let src = dir.path().join(format!("mtext_1032.{ext}"));
    let mut doc = CadDocument::new();
    doc.version = version;
    for (i, (raw, _)) in CASES.iter().enumerate() {
        let mut m = MText::new();
        m.value = (*raw).to_string();
        m.height = 2.5;
        m.insertion_point = Vector3::new(0.0, i as f64 * 20.0, 0.0);
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    }
    if ext == "dwg" {
        DwgWriter::write_to_file(&src, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(&src).unwrap();
    }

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
    assert!(out.status.success(), "{ext}: {}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("query json");
    let ents = v["entities"].as_array().expect("entities");
    assert_eq!(ents.len(), CASES.len(), "{ext}: {v}");
    let mut failures = Vec::new();
    for e in ents {
        let (lo, hi) = (e["bbox"][1].as_f64().expect("bbox"), e["bbox"][3].as_f64().expect("bbox"));
        let i = ((lo + hi) / 2.0 / 20.0).round() as usize;
        let (raw, expected) = CASES[i];
        // 上游 daugf2527/acadrust 读 R2007+ DWG（bit_reader.rs `decode_mif`）和各版本 DXF
        // （text_reader.rs / binary_reader.rs `decode_legacy_escapes_in`）时整串解 `\M+`，
        // `\\M+5B0A1` 在 cadpeek 拿到 MText.value 之前已是 `\啊`；单独用 #[ignore] 跟踪，
        // 不放宽其他断言。
        if raw.contains(r"\\M+") {
            continue;
        }
        if e["text"].as_str() != Some(expected) || e["degraded"] == serde_json::Value::Bool(true) {
            failures.push(format!("{raw:?}: got {:?}, want {expected:?} ({e})", e["text"]));
        }
    }
    failures
}

/// CLI 黑盒：R2018 DWG 里的 MTEXT 经 `query --json` 读出时，转义反斜杠后的文字一个都不丢。
#[cfg(feature = "cli")]
#[test]
fn cli_query_keeps_text_after_escaped_backslash() {
    let failures = cli_query_cases("dwg", acadrust::DxfVersion::AC1032);
    assert!(failures.is_empty(), "DWG CLI failures:\n{}", failures.join("\n"));
}

/// CLI 黑盒：R2007+ DXF 是 UTF-8 文本，读取时不整串解 CIF `\U+`，所以 `\\U+XXXX` 原样到达
/// MTEXT 分词，结果与 DWG 相同。pre-R2007 DXF/DWG 由上游按 AutoCAD 传输语义整串解 `\U+`，
/// `C:\\U+0041` 进 cadpeek 前已是 `C:\A`，不在 #1032 的覆盖范围内。
#[cfg(feature = "cli")]
#[test]
fn cli_query_keeps_text_after_escaped_backslash_in_r2007_dxf() {
    for version in [acadrust::DxfVersion::AC1021, acadrust::DxfVersion::AC1032] {
        let failures = cli_query_cases("dxf", version);
        assert!(failures.is_empty(), "DXF {version:?} CLI failures:\n{}", failures.join("\n"));
    }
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
