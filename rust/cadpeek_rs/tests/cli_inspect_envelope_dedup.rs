#![cfg(feature = "cli")]
//! CLI inspect --json 包络去重（#273）—— CLI / MCP 黑盒测试
//! 默认路径（不带 --fields / --budget-tokens 的单布局 inspect --json）输出 {doc_id, inspect, preview}：
//! elicitation 与 context_applied 只出现在内层 .inspect 中，顶层不再重复；整段 stdout 中
//! "protocol":"mcp-elicitation/ 恰好出现 1 次。内层两个字段与 MCP（core profile）cad_inspect 响应根上的值相同。
//! 合成样本在临时目录内生成（R12 DXF，全部 ASCII，不写 $INSUNITS）：同目录 .maiyulao-context.toml
//! 只给出 domain，使 context_applied 出现而 elicitation 仍被触发。
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// 顶层只允许这三个键（doc_id 恒在首位）
const CLI_TOP_KEYS: [&str; 3] = ["doc_id", "inspect", "preview"];

/// 只应出现在内层 .inspect 的两个字段
const INNER_ONLY: [&str; 2] = ["elicitation", "context_applied"];

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量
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

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// 无单位 R12 图纸（文件头只有 $ACADVER）+ 只含 domain 的上下文文件；返回图纸路径
fn stage(dir: &Path) -> String {
    let doc = dxf(&[
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "0", "ENDSEC", "0", "SECTION",
        "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11", "1000", "21",
        "0", "31", "0", "0", "LINE", "8", "0", "10", "1000", "20", "0", "30", "0", "11", "1000",
        "21", "1000", "31", "0", "0", "TEXT", "8", "0", "10", "100", "20", "100", "30", "0", "40",
        "50", "1", "ROOM", "0", "ENDSEC", "0", "EOF",
    ]);
    let path = dir.join("unitless.dxf");
    std::fs::write(&path, doc).expect("write unitless.dxf");
    std::fs::write(dir.join(".maiyulao-context.toml"), "[context]\ndomain = \"aec\"\n")
        .expect("write .maiyulao-context.toml");
    path.to_str().expect("utf-8 path").to_owned()
}

/// 默认 inspect --json：断言成功退出，返回原始 stdout 文本
fn cli_inspect_stdout(file: &str) -> String {
    let out = hermetic_cmd()
        .args(["inspect", file, "--json"])
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "CLI inspect failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("CLI stdout is UTF-8")
}

/// 一次性 MCP 会话（core profile）：initialize 后调用一次 cad_inspect，关闭 stdin 等待退出；
/// 返回 content[0].text 解析出的响应根
fn mcp_inspect(file: &str, workspace: &Path) -> Value {
    let mut child = hermetic_cmd()
        .args(["mcp", "--profile", "core", "--workspace"])
        .arg(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maiyulao-cad mcp");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let requests = [
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "cli_inspect_envelope_dedup", "version": "0"}
        }}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "cad_inspect", "arguments": {"file": file}
        }}),
    ];
    let mut responses = Vec::new();
    for req in &requests {
        writeln!(stdin, "{req}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
        let line = lines.next().expect("MCP response line").expect("MCP stdout is UTF-8");
        let resp: Value = serde_json::from_str(&line).expect("MCP response is JSON");
        assert_eq!(resp["id"], req["id"], "MCP response id mismatch");
        responses.push(resp);
    }
    drop(stdin);
    assert!(child.wait().expect("wait maiyulao-cad mcp").success(), "MCP server exit status");
    let result = &responses[1]["result"];
    let text = result["content"][0]["text"].as_str().expect("cad_inspect content[0].text");
    assert_eq!(result["isError"], false, "cad_inspect failed: {text}");
    serde_json::from_str(text).expect("cad_inspect text is JSON")
}

#[test]
fn default_inspect_json_serializes_elicitation_and_context_once_inside_inspect() {
    let tmp = hermetic_tempdir();
    let file = stage(tmp.path());

    let stdout = cli_inspect_stdout(&file);
    assert_eq!(
        stdout.matches("\"protocol\":\"mcp-elicitation/").count(),
        1,
        "elicitation envelope must be serialized exactly once"
    );
    let cli: Value = serde_json::from_str(&stdout).expect("CLI stdout is JSON");
    let top_keys: Vec<&str> = cli
        .as_object()
        .expect("CLI envelope is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(top_keys, CLI_TOP_KEYS, "CLI top-level keys");

    let mcp = mcp_inspect(&file, tmp.path());
    let inner = &cli["inspect"];
    for key in INNER_ONLY {
        assert!(inner.get(key).is_some(), "CLI .inspect missing {key}");
        assert_eq!(inner.get(key), mcp.get(key), "CLI .inspect.{key} differs from MCP cad_inspect root");
    }
}
