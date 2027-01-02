#![cfg(feature = "cli")]
//! 目录 audit 的 project_consistency —— CLI 黑盒测试
//! - 开关：MAIYULAO_DISABLE_PROJECT_CONSISTENCY=1 时 project_consistency 为 null、
//!   project_consistency_unavailable_reason 为 "disabled"，不写 degraded_reasons，去掉这两个键后其余输出与默认运行字节一致；
//! - 根键顺序：两个键紧跟 project_graph（默认与关闭两种运行）；
//! - 冒烟：公开样本 xref_office 三件只有 new-office-layout-with-xref.dwg 的 ISO A3 标题栏有显式图号 OFFICE_001，
//!   没有标题栏的 Landscaping_REV1.dwg 以占位记录计入，findings 与 dangling_refs 为空；
//! - 公开集（tests/fixtures/public_dwgs 全部 .dwg 与 xref_office/）无任何 finding 或悬空引用；
//! - 同一目录两次运行 stdout 字节一致。
//! 样本复制进临时目录（根部建空 .git 边界）；子进程清除所有 CADPEEK_* / MAIYULAO_* 变量后只按需设置开关，
//! 不使用 --context / --save-context，断言不依赖宿主路径；每次 CLI 调用都有存活性上限。
use serde_json::{json, Value};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// CLI 调用的存活性上限（存活性检查，非性能断言）：实测公开集目录 audit 约 3 s（debug 构建），120 s ≥ 15×
const LIVENESS: Duration = Duration::from_secs(120);

/// 轮询子进程退出的间隔
const POLL: Duration = Duration::from_millis(20);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

/// 开关环境变量
const SWITCH: &str = "MAIYULAO_DISABLE_PROJECT_CONSISTENCY";

/// 公开样本 xref_office：宿主图纸、宿主引用的外参子图（无标题栏）、全空标题栏的替换件
const XREF_OFFICE: [&str; 3] = [
    "new-office-layout-with-xref.dwg",
    "Landscaping_REV1.dwg",
    "title-block.dwg",
];

fn public_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs")
}

/// 复制 xref_office 三件到 tmp/name，返回该目录
fn stage_xref_office(tmp: &Path, name: &str) -> PathBuf {
    let dir = tmp.join(name);
    std::fs::create_dir_all(&dir).expect("create xref_office dir");
    for file in XREF_OFFICE {
        std::fs::copy(public_dir().join("xref_office").join(file), dir.join(file))
            .unwrap_or_else(|e| panic!("stage xref_office/{file}: {e}"));
    }
    dir
}

/// 复制公开集全部顶层 .dwg 与 xref_office/ 子目录到 tmp/public，返回该目录
fn stage_public_set(tmp: &Path) -> PathBuf {
    let dir = tmp.join("public");
    std::fs::create_dir(&dir).expect("create public dir");
    let entries = std::fs::read_dir(public_dir()).expect("list public_dwgs");
    let mut copied = 0;
    for entry in entries {
        let path = entry.expect("public_dwgs entry").path();
        let is_dwg = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dwg"));
        if path.is_file() && is_dwg {
            std::fs::copy(&path, dir.join(path.file_name().expect("file name")))
                .unwrap_or_else(|e| panic!("stage {}: {e}", path.display()));
            copied += 1;
        }
    }
    assert!(copied > 0, "no public .dwg fixture staged");
    stage_xref_office(&dir, "xref_office");
    dir
}

/// 读取 stderr 捕获文件的末尾约 STDERR_TAIL_BYTES 字节，临时目录绝对路径替换为 <tmp>
fn stderr_tail(path: &Path, tmp: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(STDERR_TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
        .replace(path_str(tmp), "<tmp>")
}

/// 有界运行 CLI：stdout / stderr 重定向到临时目录根部的文件，每 POLL 轮询 try_wait；超过 LIVENESS 先
/// kill + wait 回收再 panic（附 stderr 尾部）。disabled 为 true 时设置开关为 1。
/// 返回 (退出状态, stdout 文本, stderr 尾部)
fn run_cli(tmp: &Path, tag: &str, args: &[&str], disabled: bool) -> (ExitStatus, String, String) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut cmd = hermetic_cmd();
    if disabled {
        cmd.env(SWITCH, "1");
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"));
    let mut child = cmd.spawn().expect("spawn maiyulao-cad");
    let deadline = Instant::now() + LIVENESS;
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("poll maiyulao-cad") {
            break exit;
        }
        if Instant::now() > deadline {
            child.kill().expect("kill non-terminating maiyulao-cad");
            child.wait().expect("reap killed maiyulao-cad");
            panic!(
                "{tag}: CLI did not terminate within {LIVENESS:?} (存活性检查，非性能断言); stderr tail: {}",
                stderr_tail(&err_path, tmp)
            );
        }
        std::thread::sleep(POLL);
    };
    let stdout = std::fs::read_to_string(&out_path).expect("read stdout capture");
    (exit, stdout, stderr_tail(&err_path, tmp))
}

/// `audit <dir> --json`，断言成功退出；返回 (stdout 原文, 解析后的 JSON)
fn audit(tmp: &Path, tag: &str, dir: &Path, disabled: bool) -> (String, Value) {
    let (exit, stdout, stderr) = run_cli(tmp, tag, &["audit", path_str(dir), "--json"], disabled);
    assert!(exit.success(), "{tag}: CLI exited with {:?}; stderr tail: {stderr}", exit.code());
    let v = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}; stderr tail: {stderr}"));
    (stdout, v)
}

fn root_keys(v: &Value) -> Vec<&str> {
    v.as_object().expect("audit root object").keys().map(String::as_str).collect()
}

fn array<'a>(v: &'a Value, key: &str) -> &'a Vec<Value> {
    v[key].as_array().unwrap_or_else(|| panic!("{key} must be an array: {v}"))
}

fn assert_no_findings(tag: &str, pc: &Value) {
    assert_eq!(pc["scope"], "provided_inputs", "{tag}: scope");
    assert_eq!(pc["findings"], json!([]), "{tag}: findings");
    assert_eq!(pc["dangling_refs"], json!([]), "{tag}: dangling_refs");
}

#[test]
fn disabled_switch_nulls_only_project_consistency() {
    let tmp = hermetic_tempdir();
    let dir = stage_public_set(tmp.path());
    let (_, mut enabled) = audit(tmp.path(), "enabled", &dir, false);
    let (_, mut disabled) = audit(tmp.path(), "disabled", &dir, true);

    assert!(enabled["project_consistency"].is_object(), "enabled run reports the checks: {enabled}");
    assert_eq!(enabled["project_consistency_unavailable_reason"], Value::Null, "enabled run reason");
    assert_eq!(disabled["project_consistency"], Value::Null, "disabled run nulls the checks");
    assert_eq!(disabled["project_consistency_unavailable_reason"], "disabled", "disabled run reason");
    for reason in array(&disabled, "degraded_reasons") {
        let reason = reason.as_str().expect("degraded reason string");
        assert!(!reason.contains("project_consistency"), "switch must not degrade the result: {reason}");
    }

    for v in [&mut enabled, &mut disabled] {
        let obj = v.as_object_mut().expect("audit root object");
        obj.shift_remove("project_consistency").expect("project_consistency key");
        obj.shift_remove("project_consistency_unavailable_reason").expect("reason key");
    }
    let enabled = serde_json::to_string(&enabled).expect("serialize enabled");
    let disabled = serde_json::to_string(&disabled).expect("serialize disabled");
    assert!(enabled == disabled, "other keys must be byte-identical:\n{enabled}\n---\n{disabled}");
}

#[test]
fn root_key_order_places_consistency_after_project_graph() {
    let tmp = hermetic_tempdir();
    let dir = stage_xref_office(tmp.path(), "office");
    let expected = [
        "ok",
        "doc_id",
        "mode",
        "sheets_count",
        "members_total",
        "members_checked",
        "failed_files_count",
        "contradictions_count",
        "dangling_callouts_count",
        "degraded",
        "degraded_reasons",
        "degraded_hints",
        "project_graph",
        "project_consistency",
        "project_consistency_unavailable_reason",
    ];
    for (tag, disabled) in [("order_enabled", false), ("order_disabled", true)] {
        let (_, v) = audit(tmp.path(), tag, &dir, disabled);
        assert_eq!(root_keys(&v), expected, "{tag}: audit root key order");
    }
}

#[test]
fn xref_office_smoke_has_one_explicit_drawing_no_and_no_findings() {
    let tmp = hermetic_tempdir();
    let dir = stage_xref_office(tmp.path(), "office");
    let (_, v) = audit(tmp.path(), "office", &dir, false);
    let pc = &v["project_consistency"];
    assert_no_findings("office", pc);

    let sheets = array(pc, "sheets");
    let office: Vec<&Value> = sheets.iter().filter(|s| s["drawing_no"] == "OFFICE_001").collect();
    assert!(!office.is_empty(), "OFFICE_001 must be read from a title block: {sheets:?}");
    for s in &office {
        assert_eq!(s["key"]["file"], XREF_OFFICE[0], "OFFICE_001 belongs to the host drawing: {s}");
    }
    assert!(
        office.iter().any(|s| s["key"]["layout"] == "ISO A3"),
        "OFFICE_001 comes from the ISO A3 paper layout: {office:?}"
    );
    assert!(
        sheets.iter().any(|s| s["key"]
            == json!({"file": "Landscaping_REV1.dwg", "layout": "Model", "frame_index": null})
            && s["drawing_no"].is_null()),
        "the drawing without a title block is kept as a placeholder sheet: {sheets:?}"
    );

    let not_evaluated = array(pc, "not_evaluated");
    for file in ["Landscaping_REV1.dwg", "title-block.dwg"] {
        assert!(
            not_evaluated
                .iter()
                .any(|n| n["reason"] == "drawing_no_missing" && n["sheet"]["file"] == file),
            "{file} must be reported as drawing_no_missing: {not_evaluated:?}"
        );
    }
    assert_eq!(pc["coverage"]["sheets_total"], 3, "one sheet per drawing: {}", pc["coverage"]);
    assert_eq!(pc["coverage"]["sheets_with_drawing_no"], 1, "only OFFICE_001: {}", pc["coverage"]);
}

#[test]
fn public_set_has_no_consistency_findings() {
    let tmp = hermetic_tempdir();
    let dir = stage_public_set(tmp.path());
    let (_, v) = audit(tmp.path(), "public", &dir, false);
    assert_no_findings("public", &v["project_consistency"]);
}

#[test]
fn project_consistency_is_byte_identical_across_runs() {
    let tmp = hermetic_tempdir();
    let dir = stage_public_set(tmp.path());
    let (first, v) = audit(tmp.path(), "run1", &dir, false);
    assert!(v["project_consistency"].is_object(), "the checks run by default: {v}");
    let (second, _) = audit(tmp.path(), "run2", &dir, false);
    assert!(first == second, "two runs over the same directory must print identical stdout");
}

// #1765: a layout-wide pass and a frame-local pass can select the same title block.
#[test]
fn frame_sheets_count_each_title_block_once() {
    use acadrust::{
        entities::{LwPolyline, LwVertex, Text},
        types::Vector3,
        CadDocument, DxfWriter, EntityType,
    };

    fn add_title(doc: &mut CadDocument, x: f64, number: &str) {
        for (y, value) in [
            (110., format!("DWG NO: {number}")),
            (80., "TITLE: Plan".into()),
            (50., "PROJECT: Tower A".into()),
            (20., "COMPANY: Acme".into()),
        ] {
            let mut label = Text::new();
            label.value = value;
            label.insertion_point = Vector3::new(x, y, 0.);
            label.height = 15.;
            doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
        }
    }

    let tmp = hermetic_tempdir();
    let dir = tmp.path().join("sheets");
    std::fs::create_dir(&dir).unwrap();
    let mut doc = CadDocument::new();
    for (x, number) in [(0., "A-101"), (1500., "A-102")] {
        for (left, height) in [(x, 700.), (x + 600., 150.)] {
            let mut border = LwPolyline::new();
            border.is_closed = true;
            for (px, py) in [(left, 0.), (x + 1000., 0.), (x + 1000., height), (left, height)] {
                border.add_vertex(LwVertex::from_coords(px, py));
            }
            doc.add_entity(EntityType::LwPolyline(border)).unwrap();
        }
        add_title(&mut doc, x + 620., number);
    }
    let path = dir.join("combined.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();

    let (_, report) = audit(tmp.path(), "frames", &dir, false);
    let pc = &report["project_consistency"];
    assert_eq!(pc["coverage"]["sheets_total"], 2);
    let sheets = array(pc, "sheets");
    assert_eq!(sheets.len(), 2);
    for (index, number) in ["A-101", "A-102"].into_iter().enumerate() {
        assert_eq!(sheets[index]["key"]["frame_index"], index);
        assert_eq!(sheets[index]["drawing_no"], number);
    }
    let members = array(&report["project_graph"], "sheets");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["drawing_no_reason"], "title_block_conflict");

    // A separate title outside both frames must survive even with the same fields as frame 1.
    add_title(&mut doc, 4100., "A-102");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let (_, separate) = audit(tmp.path(), "outside", &dir, false);
    let sheets = array(&separate["project_consistency"], "sheets");
    assert_eq!(sheets.len(), 3);
    assert_eq!(sheets[0]["key"]["frame_index"], Value::Null);
    assert_eq!(sheets[0]["drawing_no"], "A-102");
}
