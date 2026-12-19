#![cfg(feature = "cli")]
//! 项目级 audit（目录与 .dst）与 inspect .dst 的项目图编排 —— CLI / MCP 黑盒测试
//! - 图号只来自权威标题栏（模型空间与全部 paper layout）或图纸集 Number：xref_office 的 OFFICE_001
//!   位于 paper layout "ISO A3"；没有图号时为 null 并带 drawing_no_reason。
//! - 目录与 .dst 结果中的 file_path 是相对路径；.dst 指向文件夹外的条目记 <outside>、未解析的记
//!   <missing>，这些图纸不加载，输出不含主机绝对路径；相对路径给出的 .dst 同样应用其图号。
//! - 目录遍历深度上限与坏文件计数写入根 degraded_reasons，degraded_hints 同下标对齐。
//! - 项目图成员以 doc_id 为首键（未加载的图纸集条目为 null，根 doc_id 为 null）；inspect <dir> 与
//!   audit <dir> 给出相同的图号与成员 doc_id，目录含 .dst 或调用方 --layout / --no-rotate 非默认时
//!   两者的 project_graph.sheets 仍整体相等（catalog 行仍按调用方 layout）。
//! - 目录中无法解析的 .dst：inspect <dir> 成功并计入 project_graph.failed_files，audit <dir> 整体失败。
//! 合成图纸为全 ASCII 的 R12 DXF（各含一条 LINE）与内容为垃圾字节的 DWG；.dst 由 acadrust 的
//! SheetSetDatabase 在临时目录内生成。不使用 --context / --save-context；断言不依赖宿主路径，
//! 失败消息中的 stderr 以 <tmp> 占位临时目录。
use acadrust::sheet_set::{LayoutReference, SheetSetDatabase};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// CLI 调用与 MCP 读取 / 退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢一次调用约 0.3 s（xref_office 三图目录 audit，debug 构建），60 s 远超 15×
const LIVENESS: Duration = Duration::from_secs(60);

/// 轮询子进程退出的间隔
const POLL: Duration = Duration::from_millis(20);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// 公开样本 xref_office 的三张图纸
const XREF_OFFICE: [&str; 3] = [
    "new-office-layout-with-xref.dwg",
    "Landscaping_REV1.dwg",
    "title-block.dwg",
];

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量，CLI 与 MCP 子进程都经此创建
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

/// 测试临时目录：根部放一个空的 .git 目录，作为 .maiyulao-context.toml 向上查找的边界
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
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

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 图纸：$ACADVER AC1009、$INSUNITS 4（毫米），ENTITIES 中一条从 (0,0) 到 (len,len) 的 LINE
fn write_line_dxf(path: &Path, len: &str) {
    let body = [
        dxf(&[
            "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70",
            "4", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0",
            "11", len, "21", len, "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    std::fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// 有界运行 CLI（可指定工作目录）：stdout / stderr 重定向到临时目录根部的文件，每 POLL 轮询
/// try_wait；超过 LIVENESS 先 kill + wait 回收再 panic。返回 (退出状态, stdout 文本, stderr 尾部)
fn run_cli(tmp: &Path, tag: &str, args: &[&str], cwd: Option<&Path>) -> (ExitStatus, String, String) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut cmd = hermetic_cmd();
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"));
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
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

/// run_cli 并断言成功退出，返回 (stdout 文本, 解析后的 JSON)
fn run_cli_json(tmp: &Path, tag: &str, args: &[&str], cwd: Option<&Path>) -> (String, Value) {
    let (exit, stdout, stderr) = run_cli(tmp, tag, args, cwd);
    assert!(exit.success(), "{tag}: CLI exited with {:?}; stderr tail: {stderr}", exit.code());
    let value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}; stderr tail: {stderr}"));
    (stdout, value)
}

/// `audit <target> --json`
fn audit(tmp: &Path, tag: &str, target: &str, cwd: Option<&Path>) -> (String, Value) {
    run_cli_json(tmp, tag, &["audit", target, "--json"], cwd)
}

/// project_graph.sheets
fn sheets(v: &Value) -> &Vec<Value> {
    v["project_graph"]["sheets"].as_array().expect("project_graph.sheets array")
}

/// file_path 等于 name 的唯一 sheet
fn sheet<'a>(v: &'a Value, name: &str) -> &'a Value {
    let hits: Vec<&Value> = sheets(v).iter().filter(|s| s["file_path"] == name).collect();
    assert_eq!(hits.len(), 1, "exactly one sheet for {name}: {hits:?}");
    hits[0]
}

/// 根对象 degraded_reasons（缺省视为空）
fn reasons(v: &Value) -> Vec<&str> {
    v["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().map(|r| r.as_str().expect("reason is a string")).collect())
        .unwrap_or_default()
}

/// 断言根对象含 expected 原因、degraded == true，同下标提示的 reason_code 为 code，提示与原因 1:1
fn assert_reason(tag: &str, v: &Value, expected: &str, code: &str) {
    let all = reasons(v);
    let index = all
        .iter()
        .position(|r| *r == expected)
        .unwrap_or_else(|| panic!("{tag}: {expected} missing from {all:?}"));
    assert_eq!(v["degraded"], true, "{tag}: degraded flag");
    assert_eq!(v["degraded_hints"][index]["reason_code"], code, "{tag}: hint reason_code");
    assert_eq!(
        v["degraded_hints"].as_array().map(Vec::len),
        Some(all.len()),
        "{tag}: degraded_hints align 1:1 with degraded_reasons"
    );
}

/// 把 xref_office 三张图复制到 tmp/office，返回该目录
fn stage_office(tmp: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/xref_office");
    let dir = tmp.join("office");
    std::fs::create_dir_all(&dir).expect("create office dir");
    for name in XREF_OFFICE {
        std::fs::copy(src.join(name), dir.join(name)).unwrap_or_else(|e| panic!("copy {name}: {e}"));
    }
    dir
}

/// 图纸集夹具：tmp/proj 下 plan.dxf、detail.dxf 与 project.dst，tmp/outside/x.dxf（内容不是 DXF，
/// 一旦被加载就会成为失败成员）。project.dst 的条目：A-101 → plan.dxf、J-05 → detail.dxf、
/// X-01 → outside/x.dxf（文件夹外）、M-01 → proj/missing.dxf（不存在）。返回 proj 目录
fn stage_sheet_set(tmp: &Path) -> PathBuf {
    let proj = tmp.join("proj");
    let outside = tmp.join("outside");
    std::fs::create_dir_all(&proj).expect("create proj dir");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    write_line_dxf(&proj.join("plan.dxf"), "10");
    write_line_dxf(&proj.join("detail.dxf"), "20");
    std::fs::write(outside.join("x.dxf"), "NOT A DXF FILE\n").expect("write outside/x.dxf");

    let dst_path = proj.join("project.dst");
    let mut db = SheetSetDatabase::new("Synthetic Set", "Synthetic sheet set");
    // 先记录 .dst 路径，使布局引用同时写入相对文件名
    db.path = Some(path_str(&dst_path).to_owned());
    let root_id = db.sheet_set().id().to_string();
    let entries = [
        ("A-101", "First Floor Plan", proj.join("plan.dxf")),
        ("J-05", "Firestop Details", proj.join("detail.dxf")),
        ("X-01", "Foreign Sheet", outside.join("x.dxf")),
        ("M-01", "Missing Sheet", proj.join("missing.dxf")),
    ];
    for (number, title, file) in entries {
        let sheet = db.add_sheet(&root_id, number, title, "").expect("add sheet");
        let reference = LayoutReference {
            file_name: path_str(&file).to_owned(),
            name: "Model".to_owned(),
            handle: String::new(),
        };
        assert!(db.set_layout_reference(&sheet, "Layout", &reference), "set layout reference {number}");
    }
    db.write(path_str(&dst_path)).expect("write project.dst");
    proj
}

/// `maiyulao-cad mcp --profile core` 子进程：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc，
/// stderr 重定向到临时目录内的文件；一次只发一个请求，下一行响应的 id 必须与之相同
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
    tmp: PathBuf,
    stderr_path: PathBuf,
}

impl McpSession {
    fn spawn(tmp: &Path) -> Self {
        let stderr_path = tmp.join("mcp.stderr");
        // 审计目录在临时目录内，用 --workspace 放行
        let mut child = hermetic_cmd()
            .args(["mcp", "--profile", "core", "--workspace"])
            .arg(tmp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr_path).expect("create MCP stderr capture"))
            .spawn()
            .expect("spawn maiyulao-cad mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let failed = line.is_err();
                if tx.send(line).is_err() || failed {
                    break;
                }
            }
        });
        McpSession {
            child,
            stdin,
            lines,
            reader: Some(reader),
            tmp: tmp.to_path_buf(),
            stderr_path,
        }
    }

    /// 先 kill + wait 回收子进程，再带 stderr 尾部 panic
    fn fail(&mut self, msg: &str) -> ! {
        let _ = self.child.kill();
        let _ = self.child.wait();
        panic!("{msg}; MCP stderr tail: {}", stderr_tail(&self.stderr_path, &self.tmp))
    }

    /// 读取下一行输出并解析为 JSON；recv_timeout 只作存活性守卫
    fn recv(&mut self) -> Value {
        let line = match self.lines.recv_timeout(LIVENESS) {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => self.fail(&format!("MCP stdout read failed: {e}")),
            Err(RecvTimeoutError::Timeout) => {
                self.fail(&format!("MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言)"))
            }
            Err(RecvTimeoutError::Disconnected) => self.fail("MCP server closed stdout before responding"),
        };
        match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => self.fail(&format!("MCP output line is not JSON: {e}")),
        }
    }

    /// 发送一行纯 JSON 请求并读取响应，响应 id 必须与请求一致
    fn call(&mut self, req: Value) -> Value {
        let written = match self.stdin.as_mut() {
            Some(stdin) => writeln!(stdin, "{req}").and_then(|()| stdin.flush()),
            None => self.fail("MCP stdin is closed"),
        };
        if let Err(e) = written {
            self.fail(&format!("write MCP request failed: {e}"));
        }
        let resp = self.recv();
        assert_eq!(resp["id"], req["id"], "MCP response id does not match {} request", req["method"]);
        resp
    }

    fn initialize(&mut self) {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "cli_project_audit", "version": "0"}
            }
        }));
        assert_eq!(resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION, "negotiated protocol version");
    }

    /// tools/call：断言 isError == false，content[0].text 解析为 JSON 返回
    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        let Some(text) = resp["result"]["content"][0]["text"].as_str() else {
            self.fail(&format!("{name}: no content[0].text"))
        };
        if resp["result"]["isError"] != false {
            let head: String = text.chars().take(200).collect();
            self.fail(&format!("{name} failed: {}", head.replace(path_str(&self.tmp), "<tmp>")));
        }
        match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => self.fail(&format!("{name}: content[0].text is not JSON: {e}")),
        }
    }

    /// 关闭 stdin（EOF）→ 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 且没有多余输出行
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + LIVENESS;
        let exit = loop {
            if let Some(exit) = self.child.try_wait().expect("try_wait maiyulao-cad mcp") {
                break exit;
            }
            if Instant::now() > deadline {
                self.fail(&format!(
                    "MCP server still running {LIVENESS:?} after stdin EOF (存活性检查，非性能断言)"
                ));
            }
            std::thread::sleep(POLL);
        };
        if !exit.success() {
            self.fail(&format!("MCP server exited with {exit}"));
        }
        let mut extra = 0usize;
        loop {
            match self.lines.recv_timeout(LIVENESS) {
                Ok(_) => extra += 1,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => self.fail(&format!(
                    "MCP stdout still open {LIVENESS:?} after exit (存活性检查，非性能断言)"
                )),
            }
        }
        assert_eq!(extra, 0, "unexpected extra MCP output lines");
        self.reader
            .take()
            .expect("reader thread handle")
            .join()
            .expect("MCP reader thread panicked");
    }
}

/// 测试中途 panic 时也回收 MCP 子进程。drop 中不能再 panic，故忽略结果；
/// finish() 之后子进程已回收，此时 kill / wait 均为无操作
impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn audit_directory_reads_drawing_number_from_paper_layout() {
    let tmp = hermetic_tempdir();
    let dir = stage_office(tmp.path());
    let (_, cli) = audit(tmp.path(), "office", path_str(&dir), None);
    assert_eq!(cli["sheets_count"], 3, "one sheet per drawing");
    let office = sheet(&cli, "new-office-layout-with-xref.dwg");
    assert_eq!(office["drawing_no"], "OFFICE_001", "drawing number from the ISO A3 title block");
    assert_eq!(
        office["drawing_no_source"],
        json!({"kind": "title_block", "layout": "ISO A3", "frame_index": null}),
        "drawing number source"
    );
    assert!(office.get("drawing_no_reason").is_none(), "a numbered sheet has no drawing_no_reason");

    let mut mcp = McpSession::spawn(tmp.path());
    mcp.initialize();
    let via_mcp = mcp.call_tool(1, "cad_audit", json!({"file": path_str(&dir)}));
    mcp.finish();
    assert_eq!(via_mcp["project_graph"], cli["project_graph"], "MCP and CLI project graphs agree");
}

#[test]
fn audit_directory_missing_drawing_number_is_null_with_reason() {
    let tmp = hermetic_tempdir();
    let dir = stage_office(tmp.path());
    write_line_dxf(&dir.join("line.dxf"), "50");
    let (_, v) = audit(tmp.path(), "office_line", path_str(&dir), None);
    assert_eq!(v["sheets_count"], 4, "one sheet per drawing");
    for s in sheets(&v) {
        match &s["drawing_no"] {
            Value::Null => {
                let reason = s["drawing_no_reason"].as_str().unwrap_or_default();
                assert!(
                    ["title_block_absent", "title_block_conflict"].contains(&reason),
                    "null drawing_no needs a reason: {s}"
                );
                assert!(s.get("drawing_no_source").is_none(), "null drawing_no has no source: {s}");
            }
            Value::String(_) => {
                assert!(s.get("drawing_no_reason").is_none(), "numbered sheet carries a reason: {s}");
            }
            other => panic!("drawing_no must be a string or null, got {other}"),
        }
    }
    assert_eq!(sheet(&v, "line.dxf")["drawing_no_reason"], "title_block_absent", "LINE-only drawing");
}

#[test]
fn audit_sheet_set_relative_path_applies_sheet_numbers() {
    let tmp = hermetic_tempdir();
    let proj = stage_sheet_set(tmp.path());
    let (_, rel) = audit(tmp.path(), "dst_rel", "project.dst", Some(&proj));
    assert_eq!(rel["failed_files_count"], 0, "no member fails to load");
    let plan = sheet(&rel, "plan.dxf");
    assert_eq!(plan["drawing_no"], "A-101", "plan.dxf number from the sheet set");
    assert_eq!(plan["drawing_no_source"]["kind"], "sheet_set", "plan.dxf source kind");
    assert_eq!(plan["drawing_title"], "First Floor Plan", "plan.dxf title from the sheet set");
    assert_eq!(sheet(&rel, "detail.dxf")["drawing_no"], "J-05", "detail.dxf number");

    let entry = |no: &str| -> Value {
        let hits: Vec<&Value> = sheets(&rel).iter().filter(|s| s["drawing_no"] == no).collect();
        assert_eq!(hits.len(), 1, "exactly one sheet numbered {no}");
        hits[0].clone()
    };
    let foreign = entry("X-01");
    assert_eq!(foreign["role"], "dst_entry", "outside entry stays a sheet-set entry");
    assert_eq!(foreign["file_path"], "<outside>", "outside entry path");
    let missing = entry("M-01");
    assert_eq!(missing["role"], "dst_entry", "missing entry stays a sheet-set entry");
    assert_eq!(missing["file_path"], "<missing>", "missing entry path");

    let dst_abs = proj.join("project.dst");
    let (_, abs) = audit(tmp.path(), "dst_abs", path_str(&dst_abs), None);
    assert_eq!(abs["project_graph"], rel["project_graph"], "relative and absolute .dst agree");
}

#[test]
fn audit_sheet_set_never_loads_or_prints_outside_paths() {
    let tmp = hermetic_tempdir();
    let proj = stage_sheet_set(tmp.path());
    let dst_abs = proj.join("project.dst");
    for (tag, target, cwd) in [
        ("never_rel", "project.dst", Some(proj.as_path())),
        ("never_abs", path_str(&dst_abs), None),
    ] {
        let (stdout, v) = audit(tmp.path(), tag, target, cwd);
        assert_eq!(v["failed_files_count"], 0, "{tag}: the outside drawing was loaded");
        assert!(!stdout.contains(path_str(tmp.path())), "{tag}: stdout leaks the temporary directory");
        assert!(!stdout.contains("outside/x.dxf"), "{tag}: stdout names the outside drawing");
        for s in sheets(&v) {
            let path = s["file_path"].as_str().expect("file_path string");
            assert!(!path.starts_with('/') && !path.contains(".."), "{tag}: non-relative file_path {path}");
        }
    }
}

#[test]
fn inspect_sheet_set_matches_audit_project_graph() {
    let tmp = hermetic_tempdir();
    let proj = stage_sheet_set(tmp.path());
    let dst_abs = proj.join("project.dst");
    let (_, inspected) = run_cli_json(tmp.path(), "inspect_dst", &["inspect", path_str(&dst_abs), "--json"], None);
    let (_, audited) = audit(tmp.path(), "audit_dst", path_str(&dst_abs), None);
    assert!(inspected["project_graph"].is_object(), "inspect .dst has a project_graph");
    assert_eq!(inspected["project_graph"], audited["project_graph"], "inspect and audit project graphs agree");
}

#[test]
fn audit_directory_applies_sheet_set_and_skips_outside() {
    let tmp = hermetic_tempdir();
    let proj = stage_sheet_set(tmp.path());
    let (stdout, v) = audit(tmp.path(), "dir_dst", path_str(&proj), None);
    assert_eq!(sheet(&v, "plan.dxf")["drawing_no"], "A-101", "directory audit applies the sheet set");
    assert_eq!(sheet(&v, "detail.dxf")["drawing_no"], "J-05", "detail.dxf number");
    assert_eq!(v["failed_files_count"], 0, "the outside drawing was loaded");
    let loaded: Vec<&str> = sheets(&v)
        .iter()
        .filter(|s| s["role"] != "dst_entry")
        .map(|s| s["file_path"].as_str().expect("file_path string"))
        .collect();
    assert!(loaded.iter().all(|p| !p.ends_with("x.dxf")), "outside drawing became a member: {loaded:?}");
    assert!(!stdout.contains(path_str(tmp.path())), "stdout leaks the temporary directory");
}

#[test]
fn audit_directory_depth_limit_reports_limit_reached() {
    let tmp = hermetic_tempdir();
    let root = tmp.path().join("deep");
    std::fs::create_dir_all(&root).expect("create deep root");
    write_line_dxf(&root.join("top.dxf"), "10");
    let mut level = root.clone();
    for depth in 1..=32 {
        level = level.join("d");
        std::fs::create_dir_all(&level).expect("create nested dir");
        match depth {
            31 => write_line_dxf(&level.join("ok.dxf"), "20"),
            32 => write_line_dxf(&level.join("deep.dxf"), "30"),
            _ => {}
        }
    }
    let (_, v) = audit(tmp.path(), "depth", path_str(&root), None);
    let names: Vec<&str> = sheets(&v)
        .iter()
        .map(|s| s["file_path"].as_str().expect("file_path string"))
        .map(|p| p.rsplit('/').next().unwrap_or(p))
        .collect();
    assert!(names.contains(&"top.dxf"), "top-level drawing collected: {names:?}");
    assert!(names.contains(&"ok.dxf"), "drawing at depth 32 collected: {names:?}");
    assert!(!names.contains(&"deep.dxf"), "drawing beyond the depth limit collected: {names:?}");
    assert_reason("depth", &v, "project_graph_limit_reached(depth=32)", "project_graph_limit_reached");
}

#[test]
fn audit_directory_counts_unreadable_members() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path().join("mixed");
    std::fs::create_dir_all(&dir).expect("create mixed dir");
    write_line_dxf(&dir.join("a.dxf"), "10");
    std::fs::write(dir.join("corrupt.dwg"), b"GARBAGE-NOT-A-DWG").expect("write corrupt.dwg");
    let (_, v) = audit(tmp.path(), "mixed", path_str(&dir), None);
    assert_eq!(v["sheets_count"], 1, "only the readable drawing is a sheet");
    assert_eq!(v["failed_files_count"], 1, "one unreadable member");
    let failed = &v["project_graph"]["failed_files"][0];
    assert_eq!(failed["file_path"], "corrupt.dwg", "failed member path is relative");
    let error = failed["error"].as_str().expect("failed member error");
    assert!(!error.contains(path_str(tmp.path())), "failed member error leaks the temporary directory");
    assert_reason("mixed", &v, "project_graph_failed_files(1)", "project_graph_failed_files");
    let by_path: BTreeMap<&str, &Value> = sheets(&v)
        .iter()
        .map(|s| (s["file_path"].as_str().expect("file_path string"), s))
        .collect();
    assert_eq!(by_path.keys().copied().collect::<Vec<_>>(), ["a.dxf"], "sheet paths");
}

/// 无外参图纸的 doc_id：文件字节的 xxh3-128（32 位小写十六进制）+ "-" + 字节数
fn file_token(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len())
}

/// 断言 project_graph.sheets 每个成员以 doc_id 为首键，返回 file_path → doc_id
fn member_doc_ids<'a>(tag: &str, v: &'a Value) -> BTreeMap<&'a str, &'a Value> {
    sheets(v)
        .iter()
        .map(|s| {
            let first = s.as_object().and_then(|o| o.keys().next()).map(String::as_str);
            assert_eq!(first, Some("doc_id"), "{tag}: member first key: {s}");
            (s["file_path"].as_str().expect("file_path string"), &s["doc_id"])
        })
        .collect()
}

#[test]
fn sheet_set_members_carry_doc_id() {
    let tmp = hermetic_tempdir();
    let proj = stage_sheet_set(tmp.path());
    let dst = proj.join("project.dst");
    let (_, audited) = audit(tmp.path(), "audit_dst_ids", path_str(&dst), None);
    let (_, inspected) =
        run_cli_json(tmp.path(), "inspect_dst_ids", &["inspect", path_str(&dst), "--json"], None);
    for (tag, v) in [("audit .dst", &audited), ("inspect .dst", &inspected)] {
        let keys: Vec<&str> = v.as_object().expect("root object").keys().map(String::as_str).collect();
        assert_eq!(keys.get(..2), Some(&["ok", "doc_id"][..]), "{tag}: doc_id directly follows ok");
        assert_eq!(v["doc_id"], Value::Null, "{tag}: root doc_id is null");
        let ids = member_doc_ids(tag, v);
        for name in ["plan.dxf", "detail.dxf"] {
            assert_eq!(ids.get(name), Some(&&json!(file_token(&proj.join(name)))), "{tag}: {name} doc_id");
        }
        for s in sheets(v).iter().filter(|s| s["role"] == "dst_entry") {
            assert_eq!(s["doc_id"], Value::Null, "{tag}: unloaded sheet-set entry has a doc_id: {s}");
        }
        for name in ["<outside>", "<missing>"] {
            assert_eq!(ids.get(name), Some(&&Value::Null), "{tag}: {name} entry doc_id");
        }
    }
}

#[test]
fn inspect_and_audit_directories_agree_on_drawing_numbers() {
    let tmp = hermetic_tempdir();
    let dir = stage_office(tmp.path());
    let out = tmp.path().join("cat");
    let (_, inspected) = run_cli_json(
        tmp.path(),
        "inspect_dir",
        &["inspect", path_str(&dir), "--out", path_str(&out), "--json"],
        None,
    );
    let (_, audited) = audit(tmp.path(), "audit_dir", path_str(&dir), None);
    let drawing_numbers = |v: &Value| -> BTreeMap<String, Value> {
        sheets(v)
            .iter()
            .map(|s| (s["file_path"].as_str().expect("file_path string").to_owned(), s["drawing_no"].clone()))
            .collect()
    };
    let numbers = drawing_numbers(&inspected);
    assert_eq!(numbers.len(), XREF_OFFICE.len(), "one inspect member per drawing");
    assert_eq!(numbers, drawing_numbers(&audited), "inspect and audit drawing numbers agree");
    assert_eq!(numbers.get("new-office-layout-with-xref.dwg"), Some(&json!("OFFICE_001")), "office number");

    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(out.join("catalog.json")).expect("read catalog.json"),
    )
    .expect("catalog.json is JSON");
    let catalog_ids: BTreeMap<&str, &Value> = catalog["entries"]
        .as_array()
        .expect("catalog entries")
        .iter()
        .map(|e| (e["rel_path"].as_str().expect("rel_path string"), &e["doc_id"]))
        .collect();
    let inspect_ids = member_doc_ids("inspect directory", &inspected);
    for (path, id) in &inspect_ids {
        assert!(id.is_string(), "inspect member {path} has no doc_id");
        assert_eq!(catalog_ids.get(path), Some(id), "inspect member {path} doc_id != catalog entry doc_id");
    }
    assert_eq!(member_doc_ids("audit directory", &audited), inspect_ids, "audit and inspect member doc_ids agree");
}

#[test]
fn inspect_directory_applies_sheet_set_like_audit() {
    let tmp = hermetic_tempdir();
    let proj = stage_sheet_set(tmp.path());
    let out = tmp.path().join("cat");
    let (_, inspected) = run_cli_json(
        tmp.path(),
        "inspect_dir_dst",
        &["inspect", path_str(&proj), "--out", path_str(&out), "--json"],
        None,
    );
    let (_, audited) = audit(tmp.path(), "audit_dir_dst", path_str(&proj), None);
    assert_eq!(sheets(&inspected), sheets(&audited), "inspect and audit directory sheets agree");
    let plan = sheet(&inspected, "plan.dxf");
    assert_eq!(plan["drawing_no"], "A-101", "inspect directory applies the sheet set");
    assert_eq!(plan["drawing_no_source"]["kind"], "sheet_set", "plan.dxf source kind");
    assert_eq!(inspected["project_graph"]["failed_files"], 0, "no member or sheet set fails");
    let graph = serde_json::to_string(&inspected["project_graph"]).expect("serialize project_graph");
    assert!(!graph.contains(path_str(tmp.path())), "project_graph leaks the temporary directory");
}

#[test]
fn unreadable_sheet_set_counts_as_failed_in_inspect_but_fails_audit() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path().join("bad_dst");
    std::fs::create_dir_all(&dir).expect("create bad_dst dir");
    write_line_dxf(&dir.join("plan.dxf"), "10");
    std::fs::write(dir.join("bad.dst"), b"GARBAGE-NOT-A-SHEET-SET").expect("write bad.dst");
    let out = tmp.path().join("cat");
    let (_, inspected) = run_cli_json(
        tmp.path(),
        "inspect_bad_dst",
        &["inspect", path_str(&dir), "--out", path_str(&out), "--json"],
        None,
    );
    assert_eq!(inspected["project_graph"]["failed_files"], 1, "the unreadable sheet set is one failed file");
    assert_eq!(sheet(&inspected, "plan.dxf")["file_path"], "plan.dxf", "the readable drawing stays a sheet");
    let (exit, stdout, stderr) = run_cli(tmp.path(), "audit_bad_dst", &["audit", path_str(&dir), "--json"], None);
    assert!(!exit.success(), "audit must fail on an unreadable sheet set; stdout: {stdout}; stderr tail: {stderr}");
}

#[test]
fn inspect_directory_project_graph_ignores_caller_layout() {
    let tmp = hermetic_tempdir();
    let dir = stage_office(tmp.path());
    let (_, audited) = audit(tmp.path(), "audit_office", path_str(&dir), None);
    assert_eq!(sheets(&audited).len(), XREF_OFFICE.len(), "one audit sheet per drawing");
    let out_layout = tmp.path().join("cat_layout");
    let out_rotate = tmp.path().join("cat_rotate");
    let runs: [(&str, &Path, &[&str]); 2] = [
        ("inspect_layout", &out_layout, &["--layout", "ISO A3"]),
        ("inspect_no_rotate", &out_rotate, &["--no-rotate"]),
    ];
    for (tag, out, extra) in runs {
        let mut args = vec!["inspect", path_str(&dir), "--out", path_str(out), "--json"];
        args.extend_from_slice(extra);
        let (_, inspected) = run_cli_json(tmp.path(), tag, &args, None);
        assert_eq!(sheets(&inspected), sheets(&audited), "{tag}: project sheets equal audit");
        let office = sheet(&inspected, "new-office-layout-with-xref.dwg");
        assert_eq!(office["drawing_no"], "OFFICE_001", "{tag}: office number");
        assert_eq!(office["drawing_no_source"]["layout"], "ISO A3", "{tag}: office number source layout");
    }

    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(out_layout.join("catalog.json")).expect("read catalog.json"),
    )
    .expect("catalog.json is JSON");
    let entries: BTreeMap<&str, &Value> = catalog["entries"]
        .as_array()
        .expect("catalog entries")
        .iter()
        .map(|e| (e["rel_path"].as_str().expect("rel_path string"), e))
        .collect();
    for name in ["Landscaping_REV1.dwg", "title-block.dwg"] {
        assert_eq!(entries[name]["ok"], false, "catalog row {name} follows the caller layout");
    }
    let office = entries["new-office-layout-with-xref.dwg"];
    assert_eq!(office["active_layout"], "ISO A3", "catalog row uses the caller layout");
}

#[test]
fn project_audit_rejects_explicit_region_filters() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path().join("project");
    std::fs::create_dir(&dir).expect("create project directory");
    let drawing = dir.join("plan.dxf");
    write_line_dxf(&drawing, "10");

    let dst = dir.join("project.dst");
    let mut db = SheetSetDatabase::new("Synthetic Set", "Synthetic sheet set");
    db.path = Some(path_str(&dst).to_owned());
    let root = db.sheet_set().id().to_string();
    let sheet = db.add_sheet(&root, "P-01", "Plan", "").expect("add sheet");
    let reference = LayoutReference {
        file_name: path_str(&drawing).to_owned(),
        name: "Model".to_owned(),
        handle: String::new(),
    };
    assert!(db.set_layout_reference(&sheet, "Layout", &reference));
    db.write(path_str(&dst)).expect("write sheet set");

    let mut mcp = McpSession::spawn(tmp.path());
    mcp.initialize();
    let mut id = 1;
    for (tag, path) in [("dir", &dir), ("dst", &dst)] {
        let file = path_str(path);
        let (_, unfiltered) = audit(tmp.path(), &format!("{tag}_unfiltered"), file, None);
        assert_eq!(unfiltered["mode"], "project_graph");
        assert_eq!(unfiltered["members_checked"], 1);

        let mut args = json!({"file": file, "bbox": null, "norm": null});
        let with_nulls = mcp.call_tool(id, "cad_audit", args.clone());
        assert_eq!(with_nulls["project_graph"], unfiltered["project_graph"]);
        id += 1;

        for (key, cli_value, mcp_value) in [
            ("bbox", "100,100,200,200", json!([100, 100, 200, 200])),
            ("norm", "0.7,0.7,0.95,0.95", json!("0.7,0.7,0.95,0.95")),
        ] {
            let flag = format!("--{key}");
            let (exit, stdout, stderr) = run_cli(
                tmp.path(), &format!("{tag}_{key}"),
                &["audit", file, "--json", &flag, cli_value], None,
            );
            assert!(!exit.success(), "{tag} audit silently ignored {flag}: {stdout}");
            let cli_error: Value = serde_json::from_str(&stdout)
                .unwrap_or_else(|_| panic!("expected CLI audit error: {stderr}"));
            assert_eq!(cli_error["error_code"], "INVALID_ARGS");
            let guidance = "directory and .dst audits do not support bbox or norm";
            assert!(cli_error["message"].as_str().unwrap_or_default().contains(guidance));

            args[key] = mcp_value;
            let reply = mcp.call(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {"name": "cad_audit", "arguments": args}
            }));
            id += 1;
            let result = &reply["result"];
            assert_eq!(result["isError"], true, "{tag} audit silently ignored {key}: {result}");
            let err_text = result["content"][0]["text"].as_str().expect("MCP error text");
            let mcp_error: Value = serde_json::from_str(err_text).expect("JSON error text");
            assert_eq!(mcp_error["error_code"], cli_error["error_code"]);
            assert!(mcp_error["message"].as_str().unwrap_or_default().contains(guidance));
            args[key] = Value::Null;
        }
    }

    let (_, single) = run_cli_json(
        tmp.path(), "single_audit_bbox",
        &["audit", path_str(&drawing), "--bbox", "100,100,200,200", "--json"], None,
    );
    assert_eq!(single["ok"], true);
    let single = mcp.call_tool(id, "cad_audit", json!({
        "file": path_str(&drawing),
        "norm": [0.7, 0.7, 0.95, 0.95],
    }));
    assert_eq!(single["active_layout"], "Model");
    mcp.finish();
}
