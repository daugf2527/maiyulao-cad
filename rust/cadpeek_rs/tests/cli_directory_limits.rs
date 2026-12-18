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
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// CLI 调用与 MCP 读取 / 退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢一次调用约 0.02 s（4 张图的目录 inspect，debug 构建），60 s 远超 15×
const LIVENESS: Duration = Duration::from_secs(60);

/// 轮询子进程退出的间隔
const POLL: Duration = Duration::from_millis(20);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

const TRUNCATION_PREFIX: &str = "max_files_truncated(";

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

/// 根对象 degraded_reasons（缺省视为空）
fn reasons(v: &Value) -> Vec<&str> {
    v["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().map(|r| r.as_str().expect("reason is a string")).collect())
        .unwrap_or_default()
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
        // 输入目录与输出目录都在临时目录内，用 --workspace 放行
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
                "clientInfo": {"name": "cli_directory_limits", "version": "0"}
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
