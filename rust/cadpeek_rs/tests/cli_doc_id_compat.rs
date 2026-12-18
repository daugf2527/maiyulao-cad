#![cfg(feature = "cli")]
//! 无外参图纸的文档身份兼容黄金值 —— CLI / MCP 黑盒测试
//! 无外参时 snapshot_version 就是宿主文件内容 token（xxh3-128 的 32 位小写十六进制 + "-" + 字节数），
//! 与接入文档身份之前逐字节相同；视口路径 source_ref 以该 token 为哈希输入，其字面量取自接入之前的实现。
//! 样本：公开样本 blocks_and_tables_-_metric.dwg（无外参），复制进带 .git 边界的临时目录后以绝对路径调用；
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，不使用 --context / --save-context。
//! 只用跨平台 API（不用 Unix 专有接口、符号链接或写死的临时目录），Windows 上同样以 debug 构建运行。
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 无外参的公开样本
const FIXTURE: &str = "blocks_and_tables_-_metric.dwg";

/// 接入文档身份之前，该样本 `query --type LINE --limit 1` 首条结果（ISO A1 布局视口内的 LINE）的 source_ref
const GOLDEN_SOURCE_REF: &str = "357F.v84.a836fc3311bd834b1ad7c363a992518c";

/// MCP 读取的存活性上限（存活性检查，非性能断言）
const LIVENESS: Duration = Duration::from_secs(120);

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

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

/// 把公开样本复制进临时目录，返回副本路径
fn stage_fixture(tmp: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(FIXTURE);
    let dst = tmp.join(FIXTURE);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage {FIXTURE}: {e}"));
    dst
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 文件内容 token：xxh3-128 的 32 位小写十六进制 + "-" + 字节数
fn file_token(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read staged fixture");
    format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len())
}

/// 运行 CLI，断言成功退出，返回解析后的 stdout JSON
fn cli_json(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

/// 取顶层 snapshot_version（先确认键存在，避免缺键时得到 Null）
fn snapshot_version(tag: &str, value: &Value) -> String {
    let obj = value.as_object().unwrap_or_else(|| panic!("{tag}: output is not a JSON object"));
    assert!(obj.contains_key("snapshot_version"), "{tag}: no snapshot_version key");
    obj["snapshot_version"]
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: snapshot_version is not a string"))
        .to_owned()
}

/// `maiyulao-cad mcp` 子进程：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}

impl McpSession {
    fn spawn() -> Self {
        let mut child = hermetic_cmd()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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
        }
    }

    /// 写一行纯 JSON 请求，再读取输出直到出现同一 id 的响应（跳过不带该 id 的行，如通知）
    fn call(&mut self, req: Value) -> Value {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        writeln!(stdin, "{req}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
        loop {
            let line = match self.lines.recv_timeout(LIVENESS) {
                Ok(line) => line.expect("MCP stdout line is UTF-8"),
                Err(RecvTimeoutError::Timeout) => {
                    panic!("MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言)")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("MCP server closed stdout before responding")
                }
            };
            let resp: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}): {line}"));
            if resp.get("id") == req.get("id") {
                return resp;
            }
        }
    }

    fn initialize(&mut self) {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "cli_doc_id_compat", "version": "0"}
            }
        }));
        assert_eq!(resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION, "initialize: {resp}");
    }

    /// tools/call：断言 isError == false，返回 content[0].text 解析后的 JSON
    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        let content = &resp["result"]["content"][0];
        assert_eq!(
            resp["result"]["isError"], false,
            "{name} failed: text={} error={}",
            content["text"], resp["error"]
        );
        let text = content["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: content[0].text is not a string"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{name}: content[0].text is not JSON: {e}"))
    }
}

/// 测试结束或中途 panic 时回收 MCP 子进程与读线程（子进程退出后 stdout 关闭，读线程随之结束）；
/// drop 中不能再 panic，故忽略结果
impl Drop for McpSession {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// CLI query 的 snapshot_version 等于宿主文件内容 token
#[test]
fn no_xref_snapshot_version_equals_file_token() {
    let tmp = hermetic_tempdir();
    let host = stage_fixture(tmp.path());
    let out = cli_json(&["query", path_str(&host), "--limit", "1", "--json"]);
    assert_eq!(snapshot_version("cli query", &out), file_token(&host));
}

/// 视口路径 source_ref 与接入文档身份之前的字面量逐字节相同
#[test]
fn no_xref_source_ref_golden() {
    let tmp = hermetic_tempdir();
    let host = stage_fixture(tmp.path());
    let out = cli_json(&["query", path_str(&host), "--type", "LINE", "--limit", "1", "--json"]);
    let entities = out["entities"].as_array().expect("entities is an array");
    assert_eq!(entities.len(), 1, "query --limit 1 returns one entity");
    let first = entities[0].as_object().expect("entity is an object");
    assert!(first.contains_key("source_ref"), "first LINE carries a viewport source_ref: {first:?}");
    assert_eq!(first["source_ref"], GOLDEN_SOURCE_REF);
}

/// MCP cad_query 的 snapshot_version 同样等于宿主文件内容 token
#[test]
fn no_xref_mcp_snapshot_version_equals_file_token() {
    let tmp = hermetic_tempdir();
    let host = stage_fixture(tmp.path());
    let mut session = McpSession::spawn();
    session.initialize();
    let out = session.call_tool(1, "cad_query", json!({"file": path_str(&host), "limit": 1}));
    assert_eq!(snapshot_version("mcp cad_query", &out), file_token(&host));
}
