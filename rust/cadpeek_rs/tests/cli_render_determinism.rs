#![cfg(feature = "cli")]
//! PDF/JPG 输出跨进程字节确定性（无时间戳）与 PDF 图层（OCG）内容流改写结构不变量 —— CLI 黑盒测试
use flate2::read::ZlibDecoder;
use regex::bytes::Regex;
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Output;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Output {
    hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad")
}

fn run_json(args: &[&str]) -> Value {
    let out = run(args);
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

/// 先复制进 TempDir 再以绝对路径调用（输入保护：render 不检查输出路径是否就是输入文件，误用时会覆盖源图）；
/// 保留原文件名（PDF /Title 取输入文件名）
fn stage(tmp: &Path, rel: &str) -> PathBuf {
    let dst = tmp.join(rel);
    std::fs::copy(public_fixture(rel), &dst).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    dst
}

/// TempDir 内全新的输出路径 <tmp>/<stem><suffix>；扩展名决定输出格式（只用 .pdf / .jpg）
fn out_path(tmp: &Path, src: &Path, suffix: &str) -> PathBuf {
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("utf-8 file stem");
    tmp.join(format!("{stem}{suffix}"))
}

fn read_out(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| panic!("{} not written: {e}", p.display()))
}

fn find(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    h.get(from..)?
        .windows(n.len())
        .position(|w| w == n)
        .map(|p| p + from)
}

fn count(h: &[u8], n: &[u8]) -> usize {
    h.windows(n.len()).filter(|w| *w == n).count()
}

/// 模型空间（map-of-uae → Model）+ 图纸空间（lineweights → 'Letter Size'）
const DET_SAMPLES: [&str; 2] = ["map-of-uae.dwg", "lineweights.dwg"];
/// 同一秒内两次渲染的时间戳相同，字节比较发现不了，故显式断言这些键缺席
const TIMESTAMP_KEYS: [&str; 4] = [
    "/CreationDate",
    "/ModDate",
    "xmp:CreateDate",
    "xmp:ModifyDate",
];

/// 读回同一输入两次渲染的输出：断言非空且字节完全一致，返回第一份
fn read_identical(rel: &str, first: &Path, second: &Path) -> Vec<u8> {
    let a = read_out(first);
    let b = read_out(second);
    assert!(!a.is_empty(), "{rel}: {} is empty", first.display());
    assert!(
        a == b,
        "{rel}: render output not byte-identical: {} ({} B) vs {} ({} B)",
        first.display(),
        a.len(),
        second.display(),
        b.len()
    );
    a
}

/// 同一输入、同一参数连续两次 render -o *.pdf / *.jpg（同一 TempDir、仅输出文件名不同），
/// 输出字节完全一致；PDF 结构首尾完整且不含时间戳
#[test]
fn pdf_jpg_bytes_identical_across_runs() {
    let tmp = hermetic_tempdir();
    for rel in DET_SAMPLES {
        let src = stage(tmp.path(), rel);
        let s = path_str(&src);
        let [pdf1, pdf2, jpg1, jpg2] = ["_first.pdf", "_second.pdf", "_first.jpg", "_second.jpg"]
            .map(|suffix| out_path(tmp.path(), &src, suffix));
        run_json(&["render", s, "-o", path_str(&pdf1), "--json"]);
        run_json(&["render", s, "-o", path_str(&pdf2), "--json"]);
        run_json(&["render", s, "-o", path_str(&jpg1), "--json"]);
        run_json(&["render", s, "-o", path_str(&jpg2), "--json"]);

        let pdf = read_identical(rel, &pdf1, &pdf2);
        read_identical(rel, &jpg1, &jpg2);
        assert!(pdf.starts_with(b"%PDF-"), "{rel}: PDF header '%PDF-' missing");
        // 最后一行只含 %%EOF（ISO 32000-1 第 7.5.5 节），其后的行尾符可有可无
        let body = [&b"\r\n"[..], b"\n", b"\r"]
            .iter()
            .find_map(|eol| pdf.strip_suffix(*eol))
            .unwrap_or(&pdf[..]);
        assert!(
            body.ends_with(b"\n%%EOF") || body.ends_with(b"\r%%EOF"),
            "{rel}: last line of the PDF is not '%%EOF'"
        );
        for key in TIMESTAMP_KEYS {
            let n = count(&pdf, key.as_bytes());
            assert_eq!(n, 0, "{rel}: PDF carries timestamp key {key} ({n}x)");
        }
    }
}

const OCG_SAMPLES: [&str; 5] = [
    "architectural_example-imperial.dwg",
    "mechanical_example-imperial.dwg",
    "canteen.dwg",
    "map-of-uae.dwg",
    "blocks_and_tables_-_metric.dwg",
];

/// 经典 xref 表：startxref → 'xref\n' → 一个或多个子段（'首号 条数' 行 + 条数 × 20 字节条目）
/// → 'trailer'，首个子段从 0 号起；返回在用（n）条目 (id, offset)
fn xref_entries(rel: &str, pdf: &[u8]) -> Vec<(u32, usize)> {
    let sx = pdf
        .windows(9)
        .rposition(|w| w == b"startxref")
        .unwrap_or_else(|| panic!("{rel}: no startxref"));
    let digits: String = pdf[sx + 9..]
        .iter()
        .skip_while(|b| b.is_ascii_whitespace())
        .take_while(|b| b.is_ascii_digit())
        .map(|&b| char::from(b))
        .collect();
    let xref_at: usize = digits
        .parse()
        .unwrap_or_else(|e| panic!("{rel}: startxref offset {digits:?}: {e}"));
    let xref = pdf
        .get(xref_at..)
        .unwrap_or_else(|| panic!("{rel}: startxref {xref_at} beyond EOF"));
    assert!(
        xref.starts_with(b"xref\n"),
        "{rel}: startxref {xref_at} does not point at 'xref\\n'"
    );
    let mut pos = b"xref\n".len();
    let mut entries = Vec::new();
    let mut first_subsection = true;
    while !xref[pos..].starts_with(b"trailer") {
        let hdr_end = find(xref, b"\n", pos)
            .unwrap_or_else(|| panic!("{rel}: truncated xref subsection header"));
        let hdr = String::from_utf8_lossy(&xref[pos..hdr_end]);
        let (start, n): (u32, usize) = hdr
            .trim_end()
            .split_once(' ')
            .and_then(|(first, count)| Some((first.parse().ok()?, count.parse().ok()?)))
            .unwrap_or_else(|| {
                panic!("{rel}: xref subsection header {hdr:?} is not 'first count'")
            });
        assert!(
            !first_subsection || start == 0,
            "{rel}: first xref subsection starts at object {start}, not 0"
        );
        first_subsection = false;
        let table = xref
            .get(hdr_end + 1..hdr_end + 1 + 20 * n)
            .unwrap_or_else(|| panic!("{rel}: xref subsection '{start} {n}' runs past EOF"));
        for (i, e) in table.chunks_exact(20).enumerate() {
            let id = start + i as u32;
            match e[17] {
                b'f' => {}
                b'n' => {
                    let off: usize = std::str::from_utf8(&e[..10])
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_else(|| {
                            panic!("{rel}: xref entry {id}: {:?}", String::from_utf8_lossy(e))
                        });
                    entries.push((id, off));
                }
                t => panic!("{rel}: xref entry {id} has type byte {:?}", char::from(t)),
            }
        }
        pos = hdr_end + 1 + 20 * n;
    }
    entries
}

/// 对象字典区段：从 off 到其后首个 'stream' 或 'endobj'（取较近者）
fn obj_dict(pdf: &[u8], off: usize) -> &[u8] {
    let end = [find(pdf, b"stream", off), find(pdf, b"endobj", off)]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(pdf.len());
    &pdf[off..end]
}

/// 流数据：字典内直接整数 /Length L；'stream' 后跳过一个 \r?\n 取恰好 L 字节，绝不 trim 尾部 \r/\n
/// （zlib 流末字节可能就是 0x0A/0x0D）；含 /FlateDecode 时用 ZlibDecoder 解压
fn stream_data(pdf: &[u8], off: usize) -> Result<Vec<u8>, String> {
    let dict = obj_dict(pdf, off);
    let kw = off + dict.len();
    if !pdf[kw..].starts_with(b"stream") {
        return Err("object has no stream".to_string());
    }
    let len: usize = Regex::new(r"/Length\s+(\d+)\s*[/>]")
        .expect("valid regex")
        .captures(dict)
        .and_then(|c| std::str::from_utf8(&c[1]).ok()?.parse().ok())
        .ok_or("no direct integer /Length")?;
    let mut start = kw + b"stream".len();
    if pdf.get(start) == Some(&b'\r') {
        start += 1;
    }
    if pdf.get(start) != Some(&b'\n') {
        return Err("'stream' keyword not followed by EOL".to_string());
    }
    start += 1;
    let raw = pdf
        .get(start..start + len)
        .ok_or("stream data shorter than /Length")?;
    if find(dict, b"/FlateDecode", 0).is_none() {
        return Ok(raw.to_vec());
    }
    let mut data = Vec::new();
    ZlibDecoder::new(raw)
        .read_to_end(&mut data)
        .map_err(|e| format!("zlib decode of {len} B: {e}"))?;
    Ok(data)
}

/// 页面对象（/Type/Page，排除 /Pages、/PageLabel）→ (页对象 id, 其单一 /Contents 内容流解压数据)
fn page_content_streams(rel: &str, pdf: &[u8], entries: &[(u32, usize)]) -> Vec<(u32, Vec<u8>)> {
    let page_re = Regex::new(r"/Type\s*/Page[/>\s]").expect("valid regex");
    let contents_re = Regex::new(r"/Contents\s+(\d+)\s+0\s+R").expect("valid regex");
    entries
        .iter()
        .filter_map(|&(page, off)| {
            let dict = obj_dict(pdf, off);
            if !page_re.is_match(dict) {
                return None;
            }
            let cid: u32 = contents_re
                .captures(dict)
                .and_then(|c| std::str::from_utf8(&c[1]).ok()?.parse().ok())
                .unwrap_or_else(|| panic!("{rel}: page {page} has no single '/Contents N 0 R'"));
            let coff = entries
                .iter()
                .find(|&&(id, _)| id == cid)
                .map(|&(_, o)| o)
                .unwrap_or_else(|| panic!("{rel}: page {page} /Contents {cid} not in xref"));
            let data = stream_data(pdf, coff)
                .unwrap_or_else(|e| panic!("{rel}: page {page} content stream {cid}: {e}"));
            Some((page, data))
        })
        .collect()
}

/// Parse instructions, not text substrings. BMC and BDC both end with EMC.
fn check_page_operators(data: &[u8], rel: &str, page: u32) {
    use hayro_interpret::hayro_syntax::{content::UntypedIter, object::Object};

    let mut bytes = data.to_vec();
    bytes.extend_from_slice(b"\nQ");
    let mut iter = UntypedIter::new(&bytes);
    let mut graphics = 0usize;
    let mut marks = Vec::new();
    let mut layers = 0usize;
    let mut dimensions = 0usize;
    let mut origins = 0usize;
    while let Some(op) = iter.next() {
        let token: &[u8] = op.operator;
        match token {
            b"q" => graphics += 1,
            b"Q" if std::ptr::eq(token, &bytes[data.len() + 1..]) => {
                assert_eq!(graphics, 0, "{rel}: page {page}: unclosed q");
                assert!(marks.is_empty(), "{rel}: page {page}: unclosed marked content");
                assert!(origins > 0 && origins <= layers, "{rel}: page {page}: invalid origin count");
                assert!(layers > 0, "{rel}: page {page}: no OCG runs");
                match rel {
                    "canteen.dwg" => assert!(dimensions > 0, "missing native dimension paint"),
                    // Every DIMENSION in these two samples is a dynamic constraint, which
                    // AutoCAD never plots (#1329).
                    "architectural_example-imperial.dwg" | "mechanical_example-imperial.dwg" => {
                        assert_eq!(dimensions, 0, "{rel}: dynamic constraints must not plot (#1329)")
                    }
                    _ => {}
                }
                return;
            }
            b"Q" => graphics = graphics.checked_sub(1).expect("unmatched Q"),
            b"BDC" | b"BMC" => {
                let mut operands = op.operands();
                let Some(Object::Name(tag)) = operands.next() else {
                    panic!("{rel}: page {page}: expected a content tag");
                };
                let layer = tag.as_ref() == b"OC";
                if layer {
                    assert_eq!(token, b"BDC");
                    assert!(matches!(operands.next(), Some(Object::Name(key)) if key.starts_with(b"OC")));
                    layers += 1;
                } else if tag.as_ref() == b"MaiyulaoDimensionV1" {
                    assert_eq!(token, b"BMC");
                    assert_eq!(marks.last(), Some(&true), "dimension outside OCG");
                    dimensions += 1;
                } else if tag.as_ref() == b"MaiyulaoOriginV1" {
                    use hayro_interpret::hayro_syntax::object::Name;
                    assert_eq!(token, b"BDC");
                    let Some(Object::Dict(props)) = operands.next() else { panic!("missing origin"); };
                    let kind = props.get::<Name<'_>>(b"K").unwrap();
                    let id = props.get::<Name<'_>>(b"I").unwrap();
                    let part = props.get::<Name<'_>>(b"P").unwrap();
                    assert!(cad_kernel::origin::PaintOrigin::parse(kind.as_ref(), id.as_ref(), part.as_ref()).is_some());
                    assert_eq!(marks.last(), Some(&(kind.as_ref() != b"DIMENSION")));
                    origins += 1;
                }
                marks.push(layer);
            }
            b"EMC" => { marks.pop().expect("unmatched EMC"); }
            _ => {}
        }
    }
    panic!("{rel}: page {page}: could not parse the entire stream");
}

/// Validate xref offsets, optional content, nesting and removal of sentinel strokes.
#[test]
fn pdf_ocg_content_stream_integrity() {
    let tmp = hermetic_tempdir();
    // 与 page_content_streams 中的 page_re 一致：容忍 /Type 与 /OCG 之间的空白
    let ocg_re = Regex::new(r"/Type\s*/OCG[/>\s]").expect("valid regex");
    for rel in OCG_SAMPLES {
        let src = stage(tmp.path(), rel);
        let out = out_path(tmp.path(), &src, ".pdf");
        run_json(&["render", path_str(&src), "-o", path_str(&out), "--json"]);
        let pdf = read_out(&out);

        let entries = xref_entries(rel, &pdf);
        assert!(!entries.is_empty(), "{rel}: xref has no in-use entry");
        for &(id, off) in &entries {
            let head = format!("{id} 0 obj");
            assert!(
                pdf.get(off..).is_some_and(|t| t.starts_with(head.as_bytes())),
                "{rel}: xref entry {id} (offset {off}) does not point at '{head}'"
            );
        }
        assert!(
            find(&pdf, b"/OCProperties", 0).is_some(),
            "{rel}: /OCProperties missing"
        );
        assert!(
            ocg_re.find_iter(&pdf).count() >= 1,
            "{rel}: no /Type /OCG layer object"
        );

        let pages = page_content_streams(rel, &pdf, &entries);
        assert!(!pages.is_empty(), "{rel}: no /Type/Page object found via xref");
        for (page, data) in &pages {
            check_page_operators(data, rel, *page);
            let sentinels = count(data, b"-912345");
            assert_eq!(
                sentinels, 0,
                "{rel}: page {page}: OCG sentinel '-912345' left in content stream"
            );
        }
    }
}
