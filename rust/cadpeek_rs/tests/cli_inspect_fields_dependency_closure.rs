#![cfg(feature = "cli")]
//! inspect `--fields` 依赖闭包回归：字段投影只允许跳过“仅被未请求字段消费”的派生工作，
//! 任何投影都会输出的键必须与完整 inspect 同值：
//! - `doc_id`：外参闭包（含缺失子图、循环引用）的 `v2:` 身份来自 WIPEOUT/XREF 场景构建记录的依赖，
//!   跳过场景解析会退化成宿主文件 token；
//! - `texts_total` / `stitched_tokens_total`：`project_fields` 保留所有 `*_total` 键，物理文本视图必须始终构建；
//! - `warning_counts` 中的 `xref_cycle_truncated` 与 `occluded_entities_count`：来自同一次场景解析；
//! - `dims[].bound_targets` 与 `frames`：绑定容差随去重文本高度缩放，帧检测读取物理文本与绑定后的尺寸。
//! 合成样本为运行时生成的 R12 DXF（全部 ASCII）；公开样本取自 tests/fixtures/public_dwgs。
use serde_json::Value;
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 文件头：$ACADVER AC1009、$INSUNITS 4（毫米）
fn r12_header() -> String {
    dxf(&[
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70", "4",
        "0", "ENDSEC",
    ])
}

/// 宿主：块 CHILD 为外参（70 = 4），经组码 1 引用 `xref_target` 并插入一次，另有一条自身的 LINE
fn xref_host(xref_target: &str) -> String {
    [
        r12_header(),
        dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10",
            "0.0", "20", "0.0", "30", "0.0", "3", "CHILD", "1", xref_target, "0", "ENDBLK", "8",
            "0", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0.0",
            "20", "0.0", "30", "0.0", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11",
            "10", "21", "10", "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat()
}

/// 只含实体段的 R12 图纸
fn r12_entities(entities: &str) -> String {
    r12_header() + &dxf(&["0", "SECTION", "2", "ENTITIES"]) + entities + &dxf(&["0", "ENDSEC", "0", "EOF"])
}

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap_or_else(|e| panic!("write {name}: {e}"));
    path
}

/// 合成样本（名称, 路径）：
/// - `closure`：宿主引用同目录 child.dxf（3 条 LINE）
/// - `missing_child`：宿主引用不存在的 absent.dxf
/// - `cycle`：a.dxf → b.dxf → a.dxf
/// - `texts`：12 条 TEXT，外加 4 个共线单字符数字（拼接出 1 个 STITCHED_TOKEN）
/// - `empty`：无实体
fn stage_synthetic(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut child = String::new();
    for y in ["0", "10", "20"] {
        child.push_str(&dxf(&["0", "LINE", "8", "0", "10", "0", "20", y, "30", "0", "11", "100", "21", y, "31", "0"]));
    }
    write(dir, "child.dxf", &r12_entities(&child));
    write(dir, "b.dxf", &xref_host("a.dxf"));
    let mut texts = String::new();
    for i in 0..12 {
        let x = format!("{}.0", i * 10);
        let label = format!("T{i}");
        texts.push_str(&dxf(&["0", "TEXT", "8", "0", "10", &x, "20", "0.0", "40", "2.5", "1", &label]));
    }
    for (j, digit) in ["1", "2", "5", "0"].into_iter().enumerate() {
        let x = format!("{}", 200.0 + j as f64 * 1.6);
        texts.push_str(&dxf(&["0", "TEXT", "8", "0", "10", &x, "20", "50.0", "40", "2.5", "1", digit]));
    }
    vec![
        ("closure", write(dir, "host.dxf", &xref_host("child.dxf"))),
        ("missing_child", write(dir, "missing.dxf", &xref_host("absent.dxf"))),
        ("cycle", write(dir, "a.dxf", &xref_host("b.dxf"))),
        ("texts", write(dir, "texts.dxf", &r12_entities(&texts))),
        ("empty", write(dir, "empty.dxf", &r12_entities(""))),
    ]
}

fn fixture<'a>(fixtures: &'a [(&'static str, PathBuf)], name: &str) -> &'a Path {
    fixtures
        .iter()
        .find(|(fixture, _)| *fixture == name)
        .map(|(_, path)| path.as_path())
        .unwrap_or_else(|| panic!("no synthetic fixture {name}"))
}

/// `inspect <file> [--fields f] --full --json` 的内层 inspect 对象
fn inspect(file: &Path, fields: Option<&str>) -> Value {
    let mut cmd = hermetic_cmd();
    cmd.args(["inspect", path_str(file), "--full", "--json"]);
    if let Some(fields) = fields {
        cmd.args(["--fields", fields]);
    }
    let out = cmd.output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "inspect {file:?} --fields {fields:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let root: Value = serde_json::from_slice(&out.stdout).expect("inspect JSON");
    assert_eq!(root["doc_id"], root["inspect"]["doc_id"], "envelope doc_id differs from .inspect");
    root["inspect"].clone()
}

/// 不消费任何文本或尺寸绑定的投影：快速投影路径（bbox / visible_entities）与通用投影路径（probe）各取
const NARROW_FIELDS: [&str; 4] = ["bbox", "probe", "visible_entities", "bbox,active_layout"];

/// 每个投影都保留且必须与完整 inspect 同值的键
const ALWAYS_PROJECTED: [&str; 3] = ["doc_id", "texts_total", "stitched_tokens_total"];

#[test]
fn narrow_projections_keep_always_projected_keys() {
    let tmp = hermetic_tempdir();
    for (fixture, file) in stage_synthetic(tmp.path()) {
        let full = inspect(&file, None);
        for fields in NARROW_FIELDS {
            let projected = inspect(&file, Some(fields));
            for key in ALWAYS_PROJECTED {
                assert_eq!(projected[key], full[key], "{fixture} --fields {fields}: {key} != full inspect");
            }
            assert!(projected.get("texts").is_none(), "{fixture} --fields {fields}: unrequested texts kept");
            assert!(projected.get("dims").is_none(), "{fixture} --fields {fields}: unrequested dims kept");
        }
    }
}

#[test]
fn closure_identity_survives_projection_with_missing_or_cyclic_children() {
    let tmp = hermetic_tempdir();
    for (fixture, file) in stage_synthetic(tmp.path()) {
        let full = inspect(&file, None);
        let doc_id = full["doc_id"].as_str().unwrap_or_else(|| panic!("{fixture}: no doc_id"));
        let is_closure = matches!(fixture, "closure" | "missing_child" | "cycle");
        assert_eq!(doc_id.starts_with("v2:"), is_closure, "{fixture}: unexpected identity kind {doc_id}");
        for fields in ["bbox", "probe", "warning_counts", "occluded_entities_count"] {
            let projected = inspect(&file, Some(fields));
            assert_eq!(projected["doc_id"], doc_id, "{fixture} --fields {fields}: identity collapsed");
        }
    }
}

#[test]
fn projected_warning_and_occlusion_counts_match_full_inspect() {
    let tmp = hermetic_tempdir();
    for (fixture, file) in stage_synthetic(tmp.path()) {
        let full = inspect(&file, None);
        let warnings = inspect(&file, Some("warning_counts"));
        assert_eq!(warnings["warning_counts"], full["warning_counts"], "{fixture}: warning_counts");
        let occluded = inspect(&file, Some("occluded_entities_count"));
        assert_eq!(
            occluded["occluded_entities_count"], full["occluded_entities_count"],
            "{fixture}: occluded_entities_count"
        );
        match fixture {
            "cycle" => assert_eq!(warnings["warning_counts"]["xref_cycle_truncated"], 1, "{fixture}"),
            "missing_child" => assert_eq!(warnings["warning_counts"]["missing_xrefs"], 1, "{fixture}"),
            _ => assert!(
                warnings["warning_counts"].get("xref_cycle_truncated").is_none(),
                "{fixture}: spurious xref cycle"
            ),
        }
    }
}

#[test]
fn text_totals_are_exact_at_the_edges() {
    let tmp = hermetic_tempdir();
    let fixtures = stage_synthetic(tmp.path());
    for fields in [None, Some("bbox"), Some("texts")] {
        let texts = inspect(fixture(&fixtures, "texts"), fields);
        assert_eq!(texts["texts_total"], 16, "texts --fields {fields:?}: texts_total");
        assert_eq!(texts["stitched_tokens_total"], 1, "texts --fields {fields:?}: stitched_tokens_total");
        let empty = inspect(fixture(&fixtures, "empty"), fields);
        assert_eq!(empty["texts_total"], 0, "empty --fields {fields:?}: texts_total");
        assert_eq!(empty["stitched_tokens_total"], 0, "empty --fields {fields:?}: stitched_tokens_total");
    }
}

fn public_sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(name)
}

/// 尺寸绑定与帧检测的投影结果逐字节等于完整 inspect 中的同名字段：canteen.dwg 有 28 个尺寸，
/// title_block-iso.dwg 的帧读取图框文本
#[test]
fn dims_and_frames_projections_match_full_inspect() {
    let canteen = public_sample("canteen.dwg");
    let full = inspect(&canteen, None);
    assert!(full["dims_total"].as_u64().is_some_and(|n| n > 0), "canteen has no dims");
    let dims = inspect(&canteen, Some("dims"));
    assert_eq!(dims["dims"], full["dims"], "canteen --fields dims: dims (incl. bound_targets) differ");
    assert_eq!(dims["texts_total"], full["texts_total"], "canteen --fields dims: texts_total");

    let title_block = public_sample("title_block-iso.dwg");
    let full = inspect(&title_block, None);
    assert!(full.get("frames").is_some_and(|f| !f.is_null()), "title_block-iso has no frames");
    let frames = inspect(&title_block, Some("frames"));
    assert_eq!(frames["frames"], full["frames"], "title_block-iso --fields frames: frames differ");
}
