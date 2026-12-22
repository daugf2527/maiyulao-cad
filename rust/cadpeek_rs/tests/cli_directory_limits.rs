#![cfg(feature = "cli")]
//! inspect <dir> 与 audit <dir> 的文件数限额与递归开关 —— CLI / MCP 黑盒测试
//! 合成目录（R12 DXF，全部 ASCII，各含一条 LINE）：drawings/a.dxf、b.dxf、c.dxf 与 drawings/sub/d.dxf。
//! - `--max-files N`（MCP `max_files`）截断时，结果根对象的 degraded_reasons 恰含一条
//!   "max_files_truncated(limit=N,total=M)"（M 为截断前发现的图纸数），同下标的 degraded_hints
//!   reason_code 为 max_files_truncated、suggested_call 为 null；catalog.json 记录相同原因。
//! - 未截断（N ≥ 总数或不带限额）时不出现该原因。
//! - `--no-recursive`（MCP `recursive: false`）只扫描顶层目录。
//! - audit <dir> 使用同名同默认的参数，根对象紧跟 sheets_count 报告 members_total（限额前应检查的
//!   图纸数）与 members_checked（实际读取的图纸数），截断原因与提示的约定同上。
//! 不使用 --context / --save-context；原因串不含路径，断言不依赖宿主路径；失败消息中的 stderr 以 <tmp>
//! 占位临时目录。
use serde_json::{json, Value};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// CLI 调用与 MCP 读取 / 退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢一次调用约 0.02 s（4 张图的目录 inspect，debug 构建），60 s 远超 15×
const LIVENESS: Duration = Duration::from_secs(60);

/// 轮询子进程退出的间隔
const POLL: Duration = Duration::from_millis(20);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

#[path = "support/directory.rs"]
mod directory;
use directory::{ reasons, stderr_tail, write_line_dxf, McpSession};

const TRUNCATION_PREFIX: &str = "max_files_truncated(";

/// 在 tmp/drawings 下生成 a.dxf、b.dxf、c.dxf 与 sub/d.dxf，返回 drawings 目录
fn stage_drawings(tmp: &Path) -> PathBuf {
    let dir = tmp.join("drawings");
    std::fs::create_dir_all(dir.join("sub")).expect("create drawings/sub");
    write_line_dxf(&dir.join("a.dxf"), "10");
    write_line_dxf(&dir.join("b.dxf"), "20");
    write_line_dxf(&dir.join("c.dxf"), "30");
    write_line_dxf(&dir.join("sub").join("d.dxf"), "40");
    dir
}

/// 有界运行 CLI：stdout / stderr 重定向到临时目录内的文件，每 POLL 轮询 try_wait；超过 LIVENESS
/// 先 kill + wait 回收再 panic。断言成功退出并把 stdout 解析为 JSON；失败消息引用 stderr 尾部
fn run_cli_json(tmp: &Path, tag: &str, args: &[&str]) -> Value {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut child = hermetic_cmd()
        .args(args)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"))
        .spawn()
        .expect("spawn maiyulao-cad");
    let deadline = Instant::now() + LIVENESS;
    let exit: ExitStatus = loop {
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
    assert!(
        exit.success(),
        "{tag}: CLI exited with {:?}; stderr tail: {}",
        exit.code(),
        stderr_tail(&err_path, tmp)
    );
    let stdout = std::fs::read(&out_path).expect("read stdout capture");
    serde_json::from_slice(&stdout).unwrap_or_else(|e| {
        panic!("{tag}: CLI stdout is not JSON: {e}; stderr tail: {}", stderr_tail(&err_path, tmp))
    })
}

/// `inspect <dir> --json -o <tmp>/<tag>.out` 加额外参数
fn inspect_dir(tmp: &Path, dir: &Path, tag: &str, extra: &[&str]) -> Value {
    let out = tmp.join(format!("{tag}.out"));
    let mut args = vec!["inspect", path_str(dir), "--out", path_str(&out), "--json"];
    args.extend_from_slice(extra);
    run_cli_json(tmp, tag, &args)
}

/// `audit <dir> --json` 加额外参数
fn audit_dir(tmp: &Path, dir: &Path, tag: &str, extra: &[&str]) -> Value {
    let mut args = vec!["audit", path_str(dir), "--json"];
    args.extend_from_slice(extra);
    run_cli_json(tmp, tag, &args)
}

/// audit 结果 project_graph.sheets 的 file_path（排序后）
fn audit_sheet_paths(v: &Value) -> Vec<String> {
    let mut paths: Vec<String> = v["project_graph"]["sheets"]
        .as_array()
        .expect("project_graph.sheets array")
        .iter()
        .map(|s| s["file_path"].as_str().expect("file_path string").to_owned())
        .collect();
    paths.sort();
    paths
}

/// 以 max_files_truncated( 开头的原因
fn truncation_reasons(v: &Value) -> Vec<&str> {
    reasons(v).into_iter().filter(|r| r.starts_with(TRUNCATION_PREFIX)).collect()
}

/// 断言根对象恰有一条截断原因且等于 expected，degraded == true，同下标提示为 max_files_truncated
fn assert_truncated(tag: &str, v: &Value, expected: &str) {
    assert_eq!(truncation_reasons(v), vec![expected], "{tag}: truncation reasons");
    assert_eq!(v["degraded"], true, "{tag}: degraded flag");
    let index = reasons(v).iter().position(|r| *r == expected).expect("reason index");
    let hint = &v["degraded_hints"][index];
    assert_eq!(hint["reason_code"], "max_files_truncated", "{tag}: hint reason_code");
    assert!(hint["suggested_call"].is_null(), "{tag}: hint suggested_call must be null");
    assert_eq!(
        v["degraded_hints"].as_array().map(Vec::len),
        Some(reasons(v).len()),
        "{tag}: degraded_hints align 1:1 with degraded_reasons"
    );
}

/// 读取输出目录中的 catalog.json
fn catalog_json(tmp: &Path, tag: &str) -> Value {
    let path = tmp.join(format!("{tag}.out")).join("catalog.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{tag}: read catalog.json: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{tag}: catalog.json is not JSON: {e}"))
}

/// catalog.json 条目的 rel_path（排序后）
fn catalog_rel_paths(catalog: &Value) -> Vec<String> {
    let mut paths: Vec<String> = catalog["entries"]
        .as_array()
        .expect("catalog entries array")
        .iter()
        .map(|e| e["rel_path"].as_str().expect("rel_path string").to_owned())
        .collect();
    paths.sort();
    paths
}

#[test]
fn inspect_directory_max_files_reports_truncation() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    let v = inspect_dir(tmp.path(), &dir, "max2", &["--max-files", "2"]);
    assert_eq!(v["total_files"], 2, "processed file count");
    assert_truncated("max2", &v, "max_files_truncated(limit=2,total=4)");
    let catalog = catalog_json(tmp.path(), "max2");
    assert_eq!(
        truncation_reasons(&catalog),
        vec!["max_files_truncated(limit=2,total=4)"],
        "catalog.json records the same truncation reason"
    );
    assert_eq!(catalog_rel_paths(&catalog), vec!["a.dxf", "b.dxf"], "sorted discovery keeps the first files");
}

#[test]
fn inspect_directory_within_limit_has_no_truncation_reason() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    for (tag, extra) in [("max4", &["--max-files", "4"][..]), ("unlimited", &[][..])] {
        let v = inspect_dir(tmp.path(), &dir, tag, extra);
        assert_eq!(v["total_files"], 4, "{tag}: processed file count");
        assert!(truncation_reasons(&v).is_empty(), "{tag}: unexpected truncation reason");
        assert!(truncation_reasons(&catalog_json(tmp.path(), tag)).is_empty(), "{tag}: catalog.json");
    }
}

#[test]
fn inspect_directory_no_recursive_skips_subdirectories() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());

    let v = inspect_dir(tmp.path(), &dir, "flat", &["--no-recursive"]);
    assert_eq!(v["total_files"], 3, "top-level file count");
    assert!(truncation_reasons(&v).is_empty(), "flat: unexpected truncation reason");
    let rel_paths = catalog_rel_paths(&catalog_json(tmp.path(), "flat"));
    assert_eq!(rel_paths, vec!["a.dxf", "b.dxf", "c.dxf"], "flat: catalog entries");
    assert!(rel_paths.iter().all(|p| !p.starts_with("sub/")), "flat: subdirectory entries leaked");

    let v = inspect_dir(tmp.path(), &dir, "flat_max2", &["--no-recursive", "--max-files", "2"]);
    assert_eq!(v["total_files"], 2, "flat_max2: processed file count");
    assert_truncated("flat_max2", &v, "max_files_truncated(limit=2,total=3)");
    let rel_paths = catalog_rel_paths(&catalog_json(tmp.path(), "flat_max2"));
    assert!(rel_paths.iter().all(|p| !p.starts_with("sub/")), "flat_max2: subdirectory entries leaked");
}

#[test]
fn audit_directory_max_files_reports_truncation() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    let v = audit_dir(tmp.path(), &dir, "audit_max2", &["--max-files", "2"]);
    assert_eq!(v["members_total"], 4, "drawings found before the limit");
    assert_eq!(v["members_checked"], 2, "drawings actually read");
    assert_eq!(v["sheets_count"], 2, "sheets reduced from the checked drawings");
    assert_truncated("audit_max2", &v, "max_files_truncated(limit=2,total=4)");
    assert_eq!(audit_sheet_paths(&v), vec!["a.dxf", "b.dxf"], "sorted discovery keeps the first drawings");
}

#[test]
fn audit_directory_no_recursive_skips_subdirectories() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    let v = audit_dir(tmp.path(), &dir, "audit_flat", &["--no-recursive"]);
    assert_eq!(v["members_total"], 3, "top-level drawing count");
    assert_eq!(v["members_checked"], 3, "top-level drawings read");
    assert!(truncation_reasons(&v).is_empty(), "audit_flat: unexpected truncation reason");
    let paths = audit_sheet_paths(&v);
    assert_eq!(paths, vec!["a.dxf", "b.dxf", "c.dxf"], "audit_flat: sheets");
    assert!(paths.iter().all(|p| !p.starts_with("sub/")), "audit_flat: subdirectory sheets leaked");
}

#[test]
fn audit_directory_reports_member_counts() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    for (tag, extra) in [("audit_unlimited", &[][..]), ("audit_max4", &["--max-files", "4"][..])] {
        let v = audit_dir(tmp.path(), &dir, tag, extra);
        assert_eq!(v["members_total"], 4, "{tag}: drawings found");
        assert_eq!(v["members_checked"], 4, "{tag}: drawings read");
        assert_eq!(v["sheets_count"], 4, "{tag}: sheets");
        assert!(truncation_reasons(&v).is_empty(), "{tag}: unexpected truncation reason");
        let keys: Vec<&str> = v.as_object().expect("root object").keys().map(String::as_str).collect();
        let at = keys.iter().position(|k| *k == "sheets_count").expect("sheets_count key");
        assert_eq!(
            keys.get(at + 1..at + 3),
            Some(&["members_total", "members_checked"][..]),
            "{tag}: member counts follow sheets_count"
        );
    }
}

#[test]
fn inspect_directory_truncation_matches_between_cli_and_mcp() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    let cli = inspect_dir(tmp.path(), &dir, "cli_max2", &["--max-files", "2"]);

    let mut mcp = McpSession::spawn(tmp.path());
    mcp.initialize();
    let out_max2 = tmp.path().join("mcp_max2.out");
    let truncated = mcp.call_tool(
        1,
        "cad_inspect",
        json!({"file": path_str(&dir), "out": path_str(&out_max2), "max_files": 2}),
    );
    let out_flat = tmp.path().join("mcp_flat.out");
    let flat = mcp.call_tool(
        2,
        "cad_inspect",
        json!({"file": path_str(&dir), "out": path_str(&out_flat), "recursive": false}),
    );
    mcp.finish();

    assert_eq!(truncated["total_files"], 2, "MCP max_files: processed file count");
    assert_truncated("mcp_max2", &truncated, "max_files_truncated(limit=2,total=4)");
    assert_eq!(reasons(&truncated), reasons(&cli), "CLI and MCP degraded_reasons");
    assert_eq!(flat["total_files"], 3, "MCP recursive=false: top-level file count");
    assert!(truncation_reasons(&flat).is_empty(), "MCP recursive=false: unexpected truncation reason");
}

#[test]
fn audit_limits_match_between_cli_and_mcp() {
    let tmp = hermetic_tempdir();
    let dir = stage_drawings(tmp.path());
    let cli = audit_dir(tmp.path(), &dir, "audit_cli_max2", &["--max-files", "2"]);

    let mut mcp = McpSession::spawn(tmp.path());
    mcp.initialize();
    let truncated = mcp.call_tool(1, "cad_audit", json!({"file": path_str(&dir), "max_files": 2}));
    let flat = mcp.call_tool(2, "cad_audit", json!({"file": path_str(&dir), "recursive": false}));
    mcp.finish();

    assert_truncated("audit_mcp_max2", &truncated, "max_files_truncated(limit=2,total=4)");
    assert_eq!(truncated, cli, "CLI and MCP audit results with the same limit");
    assert_eq!(flat["members_total"], 3, "MCP recursive=false: top-level drawing count");
    assert!(truncation_reasons(&flat).is_empty(), "MCP recursive=false: unexpected truncation reason");
}
