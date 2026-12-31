#![cfg(feature = "cli")]
//! doctor 字体诊断与缺 SHX 提示 —— CLI 黑盒测试（#133）
//!
//! * `doctor --json` 在既有顶层键之后追加只读的 `fonts`：`fonts.shx` 列出 CADPEEK_SHX_DIR 的值、
//!   按查找顺序排列的 SHX 搜索目录（路径、来源、是否存在、目录内的 .shx 文件名），`fonts.ttf`
//!   给出未指定 --font 时渲染选中的字体及其来源；doctor 不创建任何目录。
//! * `doctor` 文本输出在原有各行之后追加 SHX dirs / TTF font / Font setup 三行。
//! * 图纸报告 missing_shx_fonts 时，degraded_hints 的 message 指向 missing_shx_fonts 中的字体名，
//!   并说明用 --shx-dir 或 CADPEEK_SHX_DIR 提供有授权的字体；missing_font_glyphs 归类为同名原因码。
use cad_plugin_api::reason_codes::{classify, ReasonCode};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd.current_dir(dir);
    cmd
}

fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let out = hermetic_cmd(dir)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .unwrap_or_else(|e| panic!("run maiyulao-cad {args:?}: {e}"));
    assert!(out.status.success(), "maiyulao-cad {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    out
}

fn run_json(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Value {
    let out = run(dir, args, env);
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().expect("object").keys().map(String::as_str).collect()
}

/// 未设置 CADPEEK_SHX_DIR：fonts 是最后一个顶层键，env_value 为 null，搜索目录全部来自 default，
/// 每项都有 path / source / exists / shx_files，不存在的目录 exists=false 且文件列表为空。
#[test]
fn doctor_json_reports_default_shx_search_dirs() {
    let tmp = hermetic_tempdir();
    let doctor = run_json(tmp.path(), &["doctor", "--json"], &[]);
    assert_eq!(keys(&doctor).last().copied(), Some("fonts"));
    let fonts = &doctor["fonts"];
    assert_eq!(keys(fonts), ["shx", "ttf", "setup_hint"]);
    let shx = &fonts["shx"];
    assert_eq!(shx["env_var"], "CADPEEK_SHX_DIR");
    assert!(shx["env_value"].is_null(), "env_value: {}", shx["env_value"]);
    let dirs = shx["search_dirs"].as_array().expect("search_dirs array");
    assert!(!dirs.is_empty(), "default SHX search dirs are listed");
    for d in dirs {
        assert_eq!(keys(d), ["path", "source", "exists", "shx_files"]);
        assert_eq!(d["source"], "default");
        let exists = d["exists"].as_bool().expect("exists bool");
        let files = d["shx_files"].as_array().expect("shx_files array");
        if !exists {
            assert!(files.is_empty());
        }
        for f in files {
            assert!(f.as_str().is_some_and(|f| f.to_ascii_lowercase().ends_with(".shx")), "file {f}");
        }
    }
    let ttf = &fonts["ttf"];
    if !ttf.is_null() {
        assert_eq!(keys(ttf), ["path", "source", "face_index", "covers_cjk"]);
        assert!(ttf["covers_cjk"].is_boolean());
    }
    assert!(fonts["setup_hint"].as_str().is_some_and(|h| h.contains("--shx-dir") && h.contains("CADPEEK_SHX_DIR")));
}

/// CADPEEK_SHX_DIR 指向含字体的目录和一个不存在的目录：env_value 原样给出，两个目录排在 default
/// 之前，来源为 CADPEEK_SHX_DIR；存在的目录列出其中的 .shx（忽略大小写扩展名，按名排序，非 .shx 不计），
/// 不存在的目录 exists=false，且 doctor 没有创建它。
#[test]
fn doctor_json_reports_cadpeek_shx_dir_entries() {
    let tmp = hermetic_tempdir();
    let fonts_dir = tmp.path().join("myshx");
    std::fs::create_dir(&fonts_dir).expect("mkdir");
    for name in ["romans.shx", "GBCBIG.SHX", "readme.txt"] {
        std::fs::write(fonts_dir.join(name), b"x").expect("write");
    }
    let absent = tmp.path().join("absent");
    let sep = if cfg!(windows) { ";" } else { ":" };
    let value = format!("{}{sep}{}", fonts_dir.display(), absent.display());
    let doctor = run_json(tmp.path(), &["doctor", "--json"], &[("CADPEEK_SHX_DIR", value.as_str())]);
    let shx = &doctor["fonts"]["shx"];
    assert_eq!(shx["env_value"], Value::String(value.clone()));
    let dirs = shx["search_dirs"].as_array().expect("search_dirs array");
    assert!(dirs.len() >= 2);
    assert_eq!(dirs[0]["path"], fonts_dir.to_string_lossy().as_ref());
    assert_eq!(dirs[0]["source"], "CADPEEK_SHX_DIR");
    assert_eq!(dirs[0]["exists"], Value::Bool(true));
    assert_eq!(dirs[0]["shx_files"], serde_json::json!(["GBCBIG.SHX", "romans.shx"]));
    assert_eq!(dirs[1]["path"], absent.to_string_lossy().as_ref());
    assert_eq!(dirs[1]["source"], "CADPEEK_SHX_DIR");
    assert_eq!(dirs[1]["exists"], Value::Bool(false));
    assert!(dirs[2..].iter().all(|d| d["source"] == "default"));
    assert!(!absent.exists(), "doctor created the missing SHX directory");
}

/// 主名 MAIYULAO_SHX_DIR 优先于旧名 CADPEEK_SHX_DIR：env_var、env_value 与目录来源都取主名，旧名的目录不再搜索。
#[test]
fn doctor_json_prefers_maiyulao_shx_dir() {
    let tmp = hermetic_tempdir();
    let (new, old) = (tmp.path().join("new"), tmp.path().join("old"));
    let env = [
        ("MAIYULAO_SHX_DIR", new.to_str().expect("utf-8 path")),
        ("CADPEEK_SHX_DIR", old.to_str().expect("utf-8 path")),
    ];
    let doctor = run_json(tmp.path(), &["doctor", "--json"], &env);
    let shx = &doctor["fonts"]["shx"];
    assert_eq!(shx["env_var"], "MAIYULAO_SHX_DIR");
    assert_eq!(shx["env_value"], env[0].1);
    let dirs = shx["search_dirs"].as_array().expect("search_dirs array");
    assert_eq!((&dirs[0]["path"], &dirs[0]["source"]), (&env[0].1.into(), &"MAIYULAO_SHX_DIR".into()));
    assert!(dirs[1..].iter().all(|d| d["source"] == "default"));
}

/// 主名 MAIYULAO_SHX_DIR 为空或纯空白时视为未设置：env_var、env_value 与目录来源一致地取旧名 CADPEEK_SHX_DIR；
/// 两个名字都为空白时与都未设置的输出相同。
#[test]
fn doctor_json_skips_blank_maiyulao_shx_dir() {
    let tmp = hermetic_tempdir();
    let old = tmp.path().join("old");
    std::fs::create_dir(&old).expect("mkdir");
    std::fs::write(old.join("romans.shx"), b"x").expect("write");
    let old = old.to_str().expect("utf-8 path");
    let shx = |env: &[(&str, &str)]| run_json(tmp.path(), &["doctor", "--json"], env)["fonts"]["shx"].take();
    let legacy_only = shx(&[("CADPEEK_SHX_DIR", old)]);
    assert_eq!((&legacy_only["env_var"], &legacy_only["env_value"]), (&"CADPEEK_SHX_DIR".into(), &old.into()));
    assert_eq!(legacy_only["search_dirs"][0]["shx_files"], serde_json::json!(["romans.shx"]));
    let unset = shx(&[]);
    for blank in ["", "  "] {
        assert_eq!(shx(&[("MAIYULAO_SHX_DIR", blank), ("CADPEEK_SHX_DIR", old)]), legacy_only, "{blank:?}");
        assert_eq!(shx(&[("MAIYULAO_SHX_DIR", blank), ("CADPEEK_SHX_DIR", blank)]), unset, "{blank:?}");
    }
}

/// MAIYULAO_CAD_FONT 指向一个存在的字体文件时，fonts.ttf 报告该文件且来源为 env:MAIYULAO_CAD_FONT。
/// 用系统里任意一个已知路径的字体；本机没有任何候选字体时跳过。
#[test]
fn doctor_json_reports_ttf_from_environment() {
    let candidates = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
    ];
    let Some(font) = candidates.iter().find(|p| Path::new(p).is_file()) else {
        return;
    };
    let tmp = hermetic_tempdir();
    let doctor = run_json(tmp.path(), &["doctor", "--json"], &[("MAIYULAO_CAD_FONT", font)]);
    let ttf = &doctor["fonts"]["ttf"];
    assert_eq!(ttf["path"], *font);
    assert_eq!(ttf["source"], "env:MAIYULAO_CAD_FONT");
}

/// 文本输出最后三行依次是 SHX dirs、TTF font、Font setup，SHX dirs 行给出 CADPEEK_SHX_DIR 的值。
#[test]
fn doctor_text_reports_font_diagnostics() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path().join("txtshx");
    std::fs::create_dir(&dir).expect("mkdir");
    std::fs::write(dir.join("simplex.shx"), b"x").expect("write");
    let dir_s = dir.to_string_lossy().into_owned();
    let out = run(tmp.path(), &["doctor"], &[("CADPEEK_SHX_DIR", dir_s.as_str())]);
    let text = String::from_utf8(out.stdout).expect("utf-8");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() >= 3, "{text}");
    let tail = &lines[lines.len() - 3..];
    assert!(tail[0].starts_with("SHX dirs    : CADPEEK_SHX_DIR="), "{text}");
    assert!(tail[0].contains(&dir_s) && tail[0].contains("simplex.shx"), "{text}");
    assert!(tail[1].starts_with("TTF font    : "), "{text}");
    assert!(tail[2].starts_with("Font setup  : "), "{text}");
}

/// 最小 DXF：STYLE 引用缺失的 SHX 字体，并有使用该样式的 TEXT。
fn write_shx_dxf(path: &Path) {
    let dxf = "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nSTYLE\n70\n1\n\
         0\nSTYLE\n2\nHZ\n70\n0\n40\n0.0\n41\n1.0\n50\n0.0\n71\n0\n42\n2.5\n3\nmissing_issue133.shx\n4\n\n0\nENDTAB\n\
         0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
         0\nTEXT\n8\n0\n7\nHZ\n10\n10.0\n20\n10.0\n30\n0.0\n40\n5.0\n1\nISSUE133\n\
         0\nENDSEC\n0\nEOF\n";
    std::fs::write(path, dxf).expect("write dxf");
}

fn assert_missing_shx_hint(obj: &Value, tag: &str) {
    let reasons = obj["degraded_reasons"].as_array().unwrap_or_else(|| panic!("{tag}: degraded_reasons"));
    let hints = obj["degraded_hints"].as_array().unwrap_or_else(|| panic!("{tag}: degraded_hints"));
    let i = reasons
        .iter()
        .position(|r| r.as_str().is_some_and(|r| r.starts_with("missing_shx_fonts(")))
        .unwrap_or_else(|| panic!("{tag}: no missing_shx_fonts reason: {reasons:?}"));
    let hint = &hints[i];
    assert_eq!(hint["reason_code"], "missing_shx_fonts", "{tag}");
    let msg = hint["message"].as_str().expect("message");
    for needle in ["missing_shx_fonts", "--shx-dir", "CADPEEK_SHX_DIR", "licensed"] {
        assert!(msg.contains(needle), "{tag}: message lacks {needle}: {msg}");
    }
}

/// inspect 与 render 报告缺失 SHX 时，提示说明缺哪些字体（见 missing_shx_fonts）以及如何配置。
#[test]
fn missing_shx_hint_names_fonts_field_and_configuration() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("shx.dxf");
    write_shx_dxf(&dxf);
    let dxf_s = dxf.to_string_lossy().into_owned();
    let inspect = run_json(tmp.path(), &["inspect", &dxf_s, "--json"], &[]);
    let inner = &inspect["inspect"];
    assert_eq!(inner["missing_shx_fonts"], serde_json::json!(["missing_issue133.shx"]));
    assert_missing_shx_hint(inner, "inspect");

    let png = tmp.path().join("out.png");
    let png_s = png.to_string_lossy().into_owned();
    let render = run_json(tmp.path(), &["render", &dxf_s, "-o", &png_s, "--json"], &[]);
    assert_missing_shx_hint(&render, "render");
}

/// missing_font_glyphs(...) 归类为 missing_font_glyphs，不再是 unclassified。
#[test]
fn missing_font_glyphs_is_classified() {
    assert_eq!(classify("missing_font_glyphs(2chars x3)"), ReasonCode::MissingFontGlyphs);
    assert_eq!(ReasonCode::MissingFontGlyphs.family().as_str(), "font");
}
