#![cfg(feature = "cli")]
//! SVG 数值格式与视口一致、瓦片命名/缩放钳制/查看器脚本转义、零/负线型渲染有界终止 —— CLI 黑盒测试
//!
//! 已知缺陷避让：渲染输出只用 .jpg/.pdf/.svg，瓦片 .png 文件名由工具生成（当前任何非 pdf/svg/glb 扩展名
//! 都写出 JPEG 字节）；每次瓦片输出都用全新子目录（输出目录既不清理也不校验，旧瓦片会残留）；不读取、
//! 不比较、不断言任何路径类字段（index.html 与 tilemap.json 嵌入调用方的绝对输出路径）；局部瓦片模式的
//! max_zoom 元数据不作为钳制证据，改由 GCP 地理模式的瓦片文件名观察（瓦片金字塔会静默截断缩放级别，
//! 而结果仍报告请求的 max_zoom）。
use regex::Regex;
use serde_json::Value;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::time::{Duration, Instant};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Output {
    hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad")
}

fn parse_json(label: &str, stdout: &[u8]) -> Value {
    serde_json::from_slice(stdout).unwrap_or_else(|e| {
        panic!(
            "{label}: stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(stdout)
        )
    })
}

fn run_json(args: &[&str]) -> Value {
    let out = run(args);
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&format!("maiyulao-cad {args:?}"), &out.stdout)
}

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

/// 先复制进 TempDir 再以绝对路径调用（输入保护：render 不检查输出路径是否就是输入文件，误用时会覆盖源图）
fn stage(tmp: &Path, rel: &str) -> PathBuf {
    let dst = tmp.join(rel);
    std::fs::copy(public_fixture(rel), &dst).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    dst
}

const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];

// ---------------------------------------------------------------------------------------------
// SVG 数值属性只用十进制点号格式，视口与栅格 render 一致
// ---------------------------------------------------------------------------------------------

/// 实测 SVG (width, height)（debug 构建）：(1200,948)、(1200,812)、(1200,408)、(1200,982)、(900,1200)
const SVG_SAMPLES: [&str; 5] = [
    "map-of-uae.dwg",
    "blocks_and_tables_-_metric.dwg",
    "sample_AC1018.dwg",
    "mechanical_example-imperial.dwg",
    "lineweights.dwg",
];

/// 取值为数值或数值列表的 SVG 属性白名单
const NUMERIC_ATTRS: [&str; 23] = [
    "viewBox",
    "width",
    "height",
    "x",
    "y",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "x1",
    "y1",
    "x2",
    "y2",
    "d",
    "points",
    "transform",
    "font-size",
    "stroke-width",
    "stroke-opacity",
    "fill-opacity",
    "opacity",
    "stroke-dasharray",
];

/// 数值 token 全部为 ^-?\d+(\.\d+)?$（无指数、无 '+'、无负零、无小数逗号——十进制点号格式本身
/// 与 locale 无关，故不另做 locale 对照）；SVG 头 viewBox/width/height 与 svg/jpg JSON 宽高一致、bbox 一致
#[test]
fn svg_numbers_plain_decimal_and_viewport_matches_raster() {
    // 起始标签 = 名字 + 若干 name="value" + 可选自闭合；匹配数必须等于 '<字母' 出现数（无漏解析标签）
    let tag_re =
        Regex::new(r#"<([A-Za-z][A-Za-z0-9:_-]*)((?:\s+[^\s=>/]+="[^"]*")*)\s*/?>"#).unwrap();
    let open_re = Regex::new(r"<[A-Za-z]").unwrap();
    let attr_re = Regex::new(r#"([^\s=>/]+)="([^"]*)""#).unwrap();
    let token_re = Regex::new(r"[0-9eE.+-]+").unwrap();
    let plain_re = Regex::new(r"^-?\d+(\.\d+)?$").unwrap();

    let tmp = hermetic_tempdir();
    for rel in SVG_SAMPLES {
        let src = stage(tmp.path(), rel);
        let stem = rel.trim_end_matches(".dwg");
        let svg = tmp.path().join(format!("{stem}.svg"));
        let jpg = tmp.path().join(format!("{stem}.jpg"));
        let sv = run_json(&["render", path_str(&src), "-o", path_str(&svg), "--json"]);
        let jv = run_json(&["render", path_str(&src), "-o", path_str(&jpg), "--json"]);
        assert_eq!(sv["ok"].as_bool(), Some(true), "{rel}: svg render ok");
        assert_eq!(jv["ok"].as_bool(), Some(true), "{rel}: jpg render ok");
        let text = std::fs::read_to_string(&svg).unwrap_or_else(|e| panic!("{rel}: read svg: {e}"));

        let tags: Vec<_> = tag_re.captures_iter(&text).collect();
        assert_eq!(
            tags.len(),
            open_re.find_iter(&text).count(),
            "{rel}: every start tag must parse as name + quoted attributes"
        );

        let mut tokens = 0usize;
        for tag in &tags {
            for attr in attr_re.captures_iter(&tag[2]) {
                let name = &attr[1];
                if !NUMERIC_ATTRS.contains(&name) {
                    continue;
                }
                let numeric = token_re
                    .find_iter(&attr[2])
                    .map(|m| m.as_str())
                    .filter(|t| t.bytes().any(|b| b.is_ascii_digit()));
                for tok in numeric {
                    assert!(
                        plain_re.is_match(tok),
                        "{rel}: non-plain SVG number token {tok:?} in <{} {name}=...>",
                        &tag[1]
                    );
                    assert!(
                        !(tok.starts_with('-') && tok.parse::<f64>() == Ok(0.0)),
                        "{rel}: negative-zero SVG number token {tok:?} in <{} {name}=...>",
                        &tag[1]
                    );
                    tokens += 1;
                }
            }
        }
        assert!(
            tokens >= 100,
            "{rel}: only {tokens} numeric tokens checked (non-vacuity guard)"
        );

        let root = tags
            .iter()
            .find(|t| &t[1] == "svg")
            .unwrap_or_else(|| panic!("{rel}: no <svg> start tag"));
        let root_attrs = root.get(2).map_or("", |m| m.as_str());
        let header_attr = |key: &str| -> Option<String> {
            attr_re
                .captures_iter(root_attrs)
                .find(|a| &a[1] == key)
                .map(|a| a[2].to_string())
        };
        let w = sv["width"]
            .as_u64()
            .unwrap_or_else(|| panic!("{rel}: svg JSON width missing: {sv}"));
        let h = sv["height"]
            .as_u64()
            .unwrap_or_else(|| panic!("{rel}: svg JSON height missing: {sv}"));
        assert_eq!(
            header_attr("viewBox"),
            Some(format!("0 0 {w} {h}")),
            "{rel}: svg viewBox vs JSON (width, height)"
        );
        assert_eq!(header_attr("width"), Some(w.to_string()), "{rel}: svg width attr");
        assert_eq!(header_attr("height"), Some(h.to_string()), "{rel}: svg height attr");
        assert_eq!(
            (jv["width"].as_u64(), jv["height"].as_u64()),
            (Some(w), Some(h)),
            "{rel}: svg viewport vs raster render (width, height)"
        );
        assert!(
            sv["bbox"].as_array().is_some_and(|b| b.len() == 4),
            "{rel}: svg JSON bbox must be [xmin, ymin, xmax, ymax]: {}",
            sv["bbox"]
        );
        // 两侧经同一 2 位小数序列化，直接比较
        assert_eq!(sv["bbox"], jv["bbox"], "{rel}: svg bbox vs raster render bbox");
    }
}

// ---------------------------------------------------------------------------------------------
// 瓦片文件名只由数字 z/x/y 构成；zoom 钳到 22、tile_size 钳到 128..=1024
// ---------------------------------------------------------------------------------------------

/// 递归列出 dir 下文件的相对路径（组件以 '/' 连接，排序）
fn list_files_rel(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, acc: &mut Vec<String>) {
        let entries =
            std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
        for entry in entries {
            let p = entry.expect("dir entry").path();
            if p.is_dir() {
                walk(base, &p, acc);
            } else {
                let rel = p.strip_prefix(base).expect("entry under base dir");
                let parts: Vec<&str> = rel
                    .components()
                    .map(|c| c.as_os_str().to_str().expect("utf-8 file name"))
                    .collect();
                acc.push(parts.join("/"));
            }
        }
    }
    let mut acc = Vec::new();
    walk(dir, dir, &mut acc);
    acc.sort();
    acc
}

/// PNG 签名校验 + IHDR 宽高（bytes[16..20] / [20..24] 大端）
fn png_dims(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    assert!(
        b.len() >= 24 && b.starts_with(b"\x89PNG\r\n\x1a\n") && &b[12..16] == b"IHDR",
        "{} is not a PNG with a leading IHDR chunk",
        p.display()
    );
    (
        u32::from_be_bytes([b[16], b[17], b[18], b[19]]),
        u32::from_be_bytes([b[20], b[21], b[22], b[23]]),
    )
}

/// 瓦片输出树：除 index.html / tilemap.json 外只允许数字 z/x/y.png，且 png 数 == JSON tile_count；
/// 返回 png 相对路径
fn tile_pngs(dest: &Path, v: &Value, tag: &str) -> Vec<String> {
    let numeric = Regex::new(r"^[0-9]+/[0-9]+/[0-9]+\.png$").unwrap();
    let files = list_files_rel(dest);
    for meta in ["index.html", "tilemap.json"] {
        assert!(
            files.iter().any(|f| f == meta),
            "{tag}: {meta} missing from tile output {files:?}"
        );
    }
    let pngs: Vec<String> = files
        .into_iter()
        .filter(|f| f != "index.html" && f != "tilemap.json")
        .collect();
    for f in &pngs {
        assert!(numeric.is_match(f), "{tag}: non-numeric tile file {f:?}");
    }
    assert_eq!(
        Some(pngs.len() as u64),
        v["tile_count"].as_u64(),
        "{tag}: png file count vs JSON tile_count"
    );
    pngs
}


#[test]
fn geo_viewer_grid_is_independent_of_encoded_tile_size() {
    use acadrust::{entities::Line, CadDocument, DxfWriter, EntityType};

    let tmp = hermetic_tempdir();
    let src = tmp.path().join("site.dxf");
    let mut doc = CadDocument::new();
    let line = Line::from_coords(14.0, 35.0, 0.0, 16.0, 36.0, 0.0);
    doc.add_entity(EntityType::Line(line)).expect("add LINE");
    DxfWriter::new(&doc).write_to_file(&src).expect("write site");

    for size in [128_u32, 512] {
        let requested_size = size.to_string();
        let dest = tmp.path().join(&requested_size);
        let result = run_json(&[
            "render", path_str(&src), "--layout", "Model", "--no-rotate", "--tiles",
            "--epsg", "4326", "--min-zoom", "4", "--max-zoom", "4", "--tile-size",
            &requested_size, "-o", path_str(&dest), "--json",
        ]);
        assert_eq!(result["mode"], "geo_xyz");
        assert_eq!(png_dims(&dest.join("4/8/6.png")), (size, size));
        let html = std::fs::read_to_string(dest.join("index.html")).expect("read viewer");
        let (_, overlay) = html.split_once("const cadLayer = L.tileLayer(").expect("CAD overlay");
        let (options, _) = overlay.split_once(".addTo(map)").expect("layer options");
        assert!(options.contains("tileSize: 256"), "wrong Leaflet grid: {options}");
    }
}

#[test]
fn tile_names_numeric_and_zoom_size_clamped() {
    let tmp = hermetic_tempdir();
    let src = stage(tmp.path(), "title_block-iso.dwg");
    let src_s = path_str(&src);
    // 每次输出都写入尚不存在的全新子目录（瓦片输出目录不清理旧文件）
    let render_tiles = |name: &str, extra: &[&str]| -> (Value, PathBuf) {
        let dest = tmp.path().join(name);
        let v = {
            let mut args = vec!["render", src_s, "-o", path_str(&dest), "--tiles"];
            args.extend_from_slice(extra);
            args.push("--json");
            run_json(&args)
        };
        assert_eq!(v["ok"].as_bool(), Some(true), "{name}: ok");
        (v, dest)
    };

    // (a) 局部 Deep-Zoom：z 0..=2 全网格 1 + 4 + 16
    let (local, dest) = render_tiles("local", &["--max-zoom", "2"]);
    assert_eq!(local["mode"].as_str(), Some("local_deepzoom"), "local: mode");
    tile_pngs(&dest, &local, "local");
    assert_eq!(local["tile_count"].as_u64(), Some(21), "local: tile_count");

    // (b) zoom 钳制：GCP 地理模式在 z=22 真实生成瓦片，钳制直接由文件名首段观察
    let (geo, dest) = render_tiles(
        "geo",
        &[
            "--min-zoom",
            "30",
            "--max-zoom",
            "40",
            "--gcp",
            "0,0,114.0,22.0",
            "--gcp",
            "841,0,114.0002,22.0",
        ],
    );
    assert_eq!(geo["mode"].as_str(), Some("geo_xyz"), "geo: mode");
    assert_eq!(geo["min_zoom"].as_u64(), Some(22), "geo: min_zoom clamped");
    assert_eq!(geo["max_zoom"].as_u64(), Some(22), "geo: max_zoom clamped");
    let pngs = tile_pngs(&dest, &geo, "geo");
    assert!(!pngs.is_empty(), "geo: no tile generated at the clamped zoom");
    for p in &pngs {
        assert_eq!(
            p.split('/').next(),
            Some("22"),
            "geo: tile {p:?} is outside the clamped zoom 22"
        );
    }

    // (c) tile_size 钳到 128..=1024：JSON 与 0/0/0.png 的 IHDR 宽高一致
    for (name, requested, clamped) in [("ts64", "64", 128u32), ("ts5000", "5000", 1024u32)] {
        let (v, dest) = render_tiles(name, &["--max-zoom", "0", "--tile-size", requested]);
        assert_eq!(
            v["tile_size"].as_u64(),
            Some(u64::from(clamped)),
            "--tile-size {requested}: JSON tile_size"
        );
        tile_pngs(&dest, &v, name);
        assert_eq!(
            png_dims(&dest.join("0/0/0.png")),
            (clamped, clamped),
            "--tile-size {requested}: 0/0/0.png IHDR (width, height)"
        );
    }
}

// ---- TILE_META 转义：载荷来自图纸布局名（TilePyramidOutcome.layout ← ir.active_layout），
// 与输出中嵌入绝对路径的路径类字段无关。本测试不读取、不比较、不断言任何路径类字段，也不比较 TILE_META
// 与 stdout 的整体 Value；index.html 以 <输出目录>/index.html 定位，输出目录变量命名为 dest。
const LAYOUT_PAYLOAD: &str = "L</script><img src=x onerror=alert(1)>&amp";
const CONTROL_LAYOUT: &str = "Layout1";

fn tile_line(x0: u32, y0: u32, x1: u32, y1: u32, extra: &str) -> String {
    format!("0\nLINE\n{extra}8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n")
}

/// $TILEMODE=0；唯一图纸空间布局（LAYOUT 组码 1 与 ACAD_LAYOUT 字典键均为 ps_name）；
/// 2 条模型空间 LINE + 6 条 67=1 图纸空间 LINE（图纸空间不可为空：$TILEMODE=0 且所有图纸空间布局都没有
/// 可见实体时，当前实现回落到 Model 并给出与 $TILEMODE 矛盾的选择原因）；无 INSERT/文字/曲线。
fn tile_layout_dxf(ps_name: &str) -> String {
    let mut s = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$TILEMODE\n70\n0\n0\nENDSEC\n",
    );
    s.push_str("0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nBLOCK_RECORD\n70\n2\n");
    s.push_str("0\nBLOCK_RECORD\n5\n17\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*Model_Space\n340\n1A\n");
    s.push_str("0\nBLOCK_RECORD\n5\n1B\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*Paper_Space\n340\n1E\n");
    s.push_str("0\nENDTAB\n0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n");
    for i in 0..2 {
        s.push_str(&tile_line(i * 10, 0, i * 10 + 5, 5, ""));
    }
    for i in 0..6 {
        s.push_str(&tile_line(i * 20, 100, i * 20 + 8, 108, "67\n1\n"));
    }
    s.push_str("0\nENDSEC\n0\nSECTION\n2\nOBJECTS\n0\nDICTIONARY\n5\nC\n330\n0\n100\nAcDbDictionary\n3\nACAD_LAYOUT\n350\n1A0\n");
    s.push_str(&format!(
        "0\nDICTIONARY\n5\n1A0\n330\nC\n100\nAcDbDictionary\n3\nModel\n350\n1A\n3\n{ps_name}\n350\n1E\n"
    ));
    for (name, lh, br, tab) in [("Model", "1A", "17", 0), (ps_name, "1E", "1B", 1)] {
        s.push_str(&format!(
            "0\nLAYOUT\n5\n{lh}\n330\n1A0\n100\nAcDbPlotSettings\n1\n\n100\nAcDbLayout\n1\n{name}\n70\n1\n71\n{tab}\n330\n{br}\n"
        ));
    }
    s.push_str("0\nENDSEC\n0\nEOF\n");
    s
}

#[test]
fn tile_meta_script_breakout_escaped() {
    let tmp = hermetic_tempdir();
    let pay = tmp.path().join("pay.dxf");
    std::fs::write(&pay, tile_layout_dxf(LAYOUT_PAYLOAD)).expect("write pay.dxf");
    let ctl = tmp.path().join("ctl.dxf");
    std::fs::write(&ctl, tile_layout_dxf(CONTROL_LAYOUT)).expect("write ctl.dxf");
    // 自动选布局（不带 --layout/--gcp），局部模式；不读取 stdout 的任何路径键
    let render_tiles = |src: &Path, name: &str| -> (Value, String) {
        let dest = tmp.path().join(name); // 普通 ASCII 目录名
        let v = run_json(&[
            "render",
            path_str(src),
            "-o",
            path_str(&dest),
            "--tiles",
            "--max-zoom",
            "1",
            "--json",
        ]);
        let html = std::fs::read_to_string(dest.join("index.html"))
            .unwrap_or_else(|e| panic!("{name}: read index.html: {e}"));
        (v, html)
    };
    let (pay_v, pay_html) = render_tiles(&pay, "tiles_pay");
    let (_, ctl_html) = render_tiles(&ctl, "tiles_ctl");

    let re = Regex::new(r"const TILE_META = (.*);\n").unwrap();
    let caps: Vec<_> = re.captures_iter(&pay_html).collect();
    assert_eq!(
        caps.len(),
        1,
        "index.html must contain exactly one TILE_META assignment line"
    );
    let meta_line = caps[0].get(0).expect("whole match").as_str();
    let meta: Value = serde_json::from_str(&caps[0][1]).expect("TILE_META is JSON");
    assert!(meta.is_object(), "TILE_META must be a JSON object: {meta_line}");
    assert_eq!(
        meta["layout"], LAYOUT_PAYLOAD,
        "TILE_META.layout must round-trip the drawing layout name (stdout.layout = {})",
        pay_v["layout"]
    );
    assert_eq!(pay_v["layout"], LAYOUT_PAYLOAD, "stdout layout");
    assert!(
        !meta_line.contains(['<', '>', '&']),
        "TILE_META line must not contain raw '<' '>' '&': {meta_line}"
    );
    assert_eq!(
        pay_html.matches("</script>").count(),
        ctl_html.matches("</script>").count(),
        "'</script>' count vs control"
    );
    assert_eq!(
        pay_html.matches("<script").count(),
        ctl_html.matches("<script").count(),
        "'<script' count vs control"
    );
}

// ---------------------------------------------------------------------------------------------
// LTYPE 含 0 / 负 / 负零 / 极小元素时，jpg/pdf/svg 与极端放大渲染均有界终止
// ---------------------------------------------------------------------------------------------

/// 存活性上限（非性能断言）：实测单次 ≤ 0.46 s（debug 构建），120 s ≥ 100×
const LIVENESS_LIMIT: Duration = Duration::from_secs(120);

/// 存活性 hang guard（仅用于零/负线型渲染的终止性检查）：stdout/stderr 重定向到 TempDir 文件，try_wait 轮询；
/// 超过 limit 仍未退出则 kill + wait 回收并 panic。只判断“是否终止”，不做任何耗时/性能断言。
fn run_with_liveness_guard(
    args: &[&str],
    limit: Duration,
    tmp: &Path,
    tag: &str,
) -> (ExitStatus, Vec<u8>, String) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut child = hermetic_cmd()
        .args(args)
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"))
        .spawn()
        .expect("spawn maiyulao-cad");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll maiyulao-cad") {
            break status;
        }
        if start.elapsed() > limit {
            child.kill().expect("kill non-terminating maiyulao-cad");
            child.wait().expect("reap killed maiyulao-cad");
            panic!(
                "liveness failure (存活性检查，非性能断言): {tag} did not terminate within {limit:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = std::fs::read(&out_path).expect("read stdout capture");
    let stderr = std::fs::read(&err_path).expect("read stderr capture");
    (status, stdout, String::from_utf8_lossy(&stderr).into_owned())
}

/// 7 种零/负元素线型（名字避开 dash/dot/center/hidden 等关键词：当前渲染对未解析的线型按名字猜测虚线；
/// 元素数 ≤ 4：LTYPE 组码 73 的预检阈值永不触发，元素数大时会按条目预留巨量内存；不含形/文字复杂元素：
/// 复杂线型展开缺少全局预算）
const ZERO_NEG_LTYPES: [(&str, &[&str]); 7] = [
    ("LT_ZEROS", &["0.0", "0.0"]),
    ("LT_NEGZERO", &["0.0", "-0.0"]),
    ("LT_NEGONLY", &["-5.0", "-2.0"]),
    ("LT_TINY", &["0.000000000001", "-0.000000000001"]),
    ("LT_PENUP", &["0.0", "-1.0", "0.0", "-1.0"]),
    ("LT_ZERONEG", &["0.0", "-0.0001"]),
    ("LT_NEGLEAD", &["-0.0", "0.0", "-3.0"]),
];
/// 每种线型 LINE + CIRCLE + ARC + LWPOLYLINE 各 1 个
const LT_ENTITIES: u64 = 28;
/// 点 + 正长度间隙、在某个比例下会抬笔的线型。LWPOLYLINE 的 PLINEGEN 关闭（70=0，AutoCAD 默认）时
/// 线型在每个顶点重启，3 点 LWPOLYLINE 的两段各成一个图元；其余线型永不抬笔，与 CONTINUOUS 一样保持一条
/// 路径及其拐角（#1243）
const LT_DOTTED: [&str; 3] = ["LT_PENUP", "LT_ZERONEG", "LT_NEGLEAD"];
/// 每条 LWPOLYLINE 的段数（开放 3 点）
const LWPOLYLINE_SEGMENTS: u64 = 2;

/// lt.dxf：$INSUNITS=4、$LTSCALE=1.0；LTYPE 表 CONTINUOUS + ZERO_NEG_LTYPES（49 元素均带 74=0）；
/// 第 i 种线型：LINE (0,y)-(1000,y)、CIRCLE (1200+150i,y) r60、ARC (1200+150i,y+300) r50 10°→250°、
/// 开放 3 点 LWPOLYLINE（无 bulge），y = 100i
fn write_ltype_dxf(dir: &Path) -> PathBuf {
    let mut s = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n9\n$LTSCALE\n40\n1.0\n0\nENDSEC\n",
    );
    s.push_str("0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLTYPE\n70\n8\n");
    s.push_str("0\nLTYPE\n2\nCONTINUOUS\n70\n0\n3\nSolid\n72\n65\n73\n0\n40\n0.0\n");
    for (name, elems) in ZERO_NEG_LTYPES {
        let total: f64 = elems
            .iter()
            .map(|e| e.parse::<f64>().expect("numeric LTYPE element").abs())
            .sum();
        s.push_str(&format!(
            "0\nLTYPE\n2\n{name}\n70\n0\n3\n{name}\n72\n65\n73\n{}\n40\n{total:.12}\n",
            elems.len()
        ));
        for e in elems {
            s.push_str(&format!("49\n{e}\n74\n0\n"));
        }
    }
    s.push_str("0\nENDTAB\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n");
    s.push_str("0\nSECTION\n2\nENTITIES\n");
    for (i, (name, _)) in ZERO_NEG_LTYPES.iter().enumerate() {
        let y = 100.0 * i as f64;
        let cx = 1200.0 + 150.0 * i as f64;
        s.push_str(&format!(
            "0\nLINE\n8\n0\n6\n{name}\n10\n0.0\n20\n{y:.1}\n11\n1000.0\n21\n{y:.1}\n"
        ));
        s.push_str(&format!(
            "0\nCIRCLE\n8\n0\n6\n{name}\n10\n{cx:.1}\n20\n{y:.1}\n40\n60.0\n"
        ));
        s.push_str(&format!(
            "0\nARC\n8\n0\n6\n{name}\n10\n{cx:.1}\n20\n{:.1}\n40\n50.0\n50\n10.0\n51\n250.0\n",
            y + 300.0
        ));
        s.push_str(&format!(
            "0\nLWPOLYLINE\n8\n0\n6\n{name}\n90\n3\n70\n0\n10\n0.0\n20\n{:.1}\n10\n500.0\n20\n{:.1}\n10\n1000.0\n20\n{:.1}\n",
            y + 20.0,
            y + 60.0,
            y + 20.0
        ));
    }
    s.push_str("0\nENDSEC\n0\nEOF\n");
    let p = dir.join("lt.dxf");
    std::fs::write(&p, s).expect("write lt.dxf");
    p
}

#[test]
fn zero_negative_linetype_render_terminates() {
    let tmp = hermetic_tempdir();
    let dxf = write_ltype_dxf(tmp.path());
    let dxf_s = path_str(&dxf);
    // 每次渲染都在存活性 hang guard 下执行；返回 (JSON, 输出文件字节)
    let render = |name: &str, extra: &[&str]| -> (Value, Vec<u8>) {
        let dest = tmp.path().join(name);
        let (status, stdout, stderr) = {
            let mut args = vec!["render", dxf_s, "-o", path_str(&dest)];
            args.extend_from_slice(extra);
            args.push("--json");
            run_with_liveness_guard(&args, LIVENESS_LIMIT, tmp.path(), name)
        };
        assert!(
            status.success(),
            "render {name}: exit {:?}: {stderr}",
            status.code()
        );
        let v = parse_json(&format!("render {name}"), &stdout);
        assert_eq!(v["ok"].as_bool(), Some(true), "render {name}: ok");
        let bytes =
            std::fs::read(&dest).unwrap_or_else(|e| panic!("render {name}: output not written: {e}"));
        (v, bytes)
    };

    let (jpg, jpg_bytes) = render("a.jpg", &[]);
    assert_eq!(
        jpg["visible_entities"].as_u64(),
        Some(LT_ENTITIES),
        "a.jpg: visible_entities"
    );
    assert!(jpg_bytes.starts_with(&JPEG_MAGIC), "a.jpg: not a JPEG");

    let (pdf, pdf_bytes) = render("a.pdf", &[]);
    assert_eq!(
        pdf["pages"][0]["visible_entities"].as_u64(),
        Some(LT_ENTITIES),
        "a.pdf: pages[0].visible_entities"
    );
    assert!(pdf_bytes.starts_with(b"%PDF-"), "a.pdf: not a PDF");

    let (svg, svg_bytes) = render("a.svg", &[]);
    assert!(
        LT_DOTTED
            .iter()
            .all(|d| ZERO_NEG_LTYPES.iter().any(|(name, _)| name == d)),
        "LT_DOTTED names a linetype missing from lt.dxf"
    );
    assert_eq!(
        svg["elements_written"].as_u64(),
        Some(LT_ENTITIES + LT_DOTTED.len() as u64 * (LWPOLYLINE_SEGMENTS - 1)),
        "a.svg: elements_written"
    );
    let svg_text = String::from_utf8(svg_bytes).expect("a.svg is UTF-8");
    assert!(svg_text.contains("<svg"), "a.svg: no <svg> root element");
    // 证明 LTYPE 表确被解析并作用于描边（非空洞）；不断言虚线外观（已知缺陷：线型 dash 规范化会把相邻 gap
    // 当作 dash 绘制）
    assert!(
        svg_text.contains("stroke-dasharray"),
        "a.svg: no stroke-dasharray, LTYPE table not applied"
    );

    // 极端放大：10 × 2 世界单位窗口铺到 4096 px
    let (_, zoom_bytes) = render("z.jpg", &["--bbox=0,-1,10,1", "--max-px", "4096"]);
    assert!(zoom_bytes.starts_with(&JPEG_MAGIC), "z.jpg: not a JPEG");
}

// ---- #1777：`--gcp` 镜像 / 矛盾控制点，以及 `--gcp` + `--epsg`（合法或非法），都必须在 CLI 端到端
// fail-closed（exit 2 + INVALID_ARGS）且不创建输出目录；自洽控制点照常成功且场地尺寸不坍缩。
/// 100 × 100（$INSUNITS=6，米）闭合 LWPOLYLINE 场地，即 issue 复现脚本里的 site.dxf。
const GCP_SITE_DXF: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n6\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n\
10\n0.0\n20\n0.0\n10\n100.0\n20\n0.0\n10\n100.0\n20\n100.0\n10\n0.0\n20\n100.0\n\
0\nENDSEC\n0\nEOF\n";

const GCP_CONSISTENT: [&str; 6] = [
    "--gcp",
    "0,0,120.0000,30.0000",
    "--gcp",
    "100,0,120.0010,30.0000",
    "--gcp",
    "0,100,120.0000,30.0009",
];

#[test]
fn gcp_mirrored_contradictory_or_with_epsg_fail_closed_end_to_end() {
    let tmp = hermetic_tempdir();
    let site = tmp.path().join("site.dxf");
    std::fs::write(&site, GCP_SITE_DXF).expect("write site.dxf");
    let site_s = path_str(&site);
    let geojson = |name: &str, extra: &[&str]| -> (Output, PathBuf) {
        let dest = tmp.path().join(name);
        let out = {
            let mut args = vec!["render", site_s, "-o", path_str(&dest), "--tiles", "--format", "geojson"];
            args.extend_from_slice(extra);
            args.push("--json");
            run(&args)
        };
        (out, dest)
    };
    let fail_closed = |name: &str, extra: &[&str], needle: &str| {
        let (out, dest) = geojson(name, extra);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{name}: must exit 2: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v = parse_json(name, &out.stdout);
        assert_eq!(v["ok"].as_bool(), Some(false), "{name}: {v}");
        assert_eq!(v["error_code"].as_str(), Some("INVALID_ARGS"), "{name}: {v}");
        let msg = v["message"].as_str().unwrap_or_default();
        assert!(msg.contains(needle), "{name}: message {msg:?} lacks {needle:?}");
        assert!(!dest.exists(), "{name}: a fail-closed run must not create the output directory");
    };

    // Case A：左右镜像的四个角点（issue 原样），曾以 exit 0 把 ~96 m 场地压成 0.2 mm
    fail_closed(
        "mirrored",
        &[
            "--gcp",
            "0,0,120.0000,30.0000",
            "--gcp",
            "100,0,119.9990,30.0000",
            "--gcp",
            "100,100,119.9990,30.0008660254",
            "--gcp",
            "0,100,120.0000,30.0008660254",
        ],
        "InvalidGCP: control points are mirrored",
    );
    // 对角两点对调：旋转和反射都解释不了
    fail_closed(
        "swapped",
        &[
            "--gcp",
            "0,0,119.9990,30.0000",
            "--gcp",
            "100,0,120.0000,30.0000",
            "--gcp",
            "100,100,119.9990,30.0008660254",
            "--gcp",
            "0,100,120.0000,30.0008660254",
        ],
        "InvalidGCP: control points are inconsistent",
    );
    // Case B：--gcp 不再吞掉 --epsg，无论 --epsg 是否受支持
    for ep in ["99999", "3857"] {
        let mut extra = GCP_CONSISTENT.to_vec();
        extra.extend_from_slice(&["--epsg", ep]);
        fail_closed(
            &format!("gcp_epsg_{ep}"),
            &extra,
            "--gcp and --epsg are mutually exclusive",
        );
    }

    // 对照：同一组自洽控制点单独使用时成功，且导出宽度保持 ~100 m 量级（含 2% 边距），没有坍缩
    let (out, _) = geojson("consistent", &GCP_CONSISTENT);
    assert!(
        out.status.success(),
        "consistent: exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let v = parse_json("consistent", &out.stdout);
    assert_eq!(v["ok"].as_bool(), Some(true), "consistent: {v}");
    assert_eq!(v["epsg_source"].as_str(), Some("gcp"), "consistent: {v}");
    let bb: Vec<f64> = v["wgs84_bbox"]
        .as_array()
        .expect("consistent: wgs84_bbox")
        .iter()
        .map(|x| x.as_f64().expect("numeric wgs84_bbox"))
        .collect();
    let width_m = (bb[2] - bb[0]) * 111_319.49 * 30.0_f64.to_radians().cos();
    assert!((90.0..120.0).contains(&width_m), "consistent: exported width {width_m} m");
}
