#![cfg(feature = "cli")]
//! MCP 协议版本协商与 tools/list 的 outputSchema 门控 —— MCP 黑盒测试（子进程 `maiyulao-cad mcp`）。
//! 契约：initialize 协商出的版本保存在会话中；只有协商到 2025-06-18 或 2025-11-25 时，tools/list 才给
//! 7 个核心工具附带 outputSchema（等于 cad_plugin_api 的 core_output_schema），legacy 工具始终不带；
//! 不发 initialize、协商 2024-11-05、请求未知版本（回落 2024-11-05）时都不带；
//! CADPEEK_MCP_STRUCTURED 去首尾空白后为 "0" 时，tools/list 响应行与 2024-11-05 会话逐字节相同。
//! 每个会话一次写入全部请求行后关闭 stdin，读取全部输出行，再按 id 取响应（读线程直接应答轻量方法，
//! tools/call 排队交给 worker，响应顺序不保证与请求顺序一致）。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，只在需要的用例里再设置 CADPEEK_MCP_STRUCTURED；
//! 本文件的用例不读图纸。
use cad_plugin_api::command_spec::core_output_schema;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 默认 / core profile 的 7 个正交核心工具（tools/list 顺序）
const CORE: [&str; 7] = [
    "cad_inspect",
    "cad_query",
    "cad_measure",
    "cad_render",
    "cad_audit",
    "cad_diff",
    "cad_annotate",
];
/// full profile 在 CORE 之后追加的 legacy 工具
const FULL_EXTRA: [&str; 10] = [
    "cad_search",
    "cad_stats",
    "cad_loops",
    "cad_crop",
    "cad_svg",
    "cad_pdf",
    "cad_frames",
    "cad_health",
    "cad_tile",
    "cad_batch",
];

/// initialize 与 tools/list 请求的 id；各会话取相同的 id，响应行才能逐字节比较
const INIT_ID: u64 = 1;
const TOOLS_LIST_ID: u64 = 2;

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 CADPEEK_MCP_WORKERS、CADPEEK_MCP_STRUCTURED）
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

/// 一个 MCP 会话：`maiyulao-cad mcp [--profile p]`，在封闭环境上再设置 env；一次写入全部请求行
/// （UTF-8 JSON、换行分隔）后关闭 stdin，等待退出并断言退出码 0，返回全部输出行（原始文本，供逐字节比较）
fn mcp_session(profile: Option<&str>, env: &[(&str, &str)], requests: &[Value]) -> Vec<String> {
    let mut cmd = hermetic_cmd();
    cmd.arg("mcp");
    if let Some(p) = profile {
        cmd.args(["--profile", p]);
    }
    let mut child = cmd
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn maiyulao-cad mcp");
    let mut stdin = child.stdin.take().expect("piped stdin");
    for req in requests {
        writeln!(stdin, "{req}").expect("write MCP request");
    }
    // 关闭 stdin（EOF）：服务端答完已收到的请求后退出
    drop(stdin);
    let out = child.wait_with_output().expect("wait for maiyulao-cad mcp");
    assert!(
        out.status.success(),
        "maiyulao-cad mcp exited with {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("MCP stdout is UTF-8")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// 按 id 取唯一的响应行（原始文本）；响应可能乱序，不按行序配对
fn response_line(lines: &[String], id: u64) -> &str {
    let mut matching = lines.iter().filter(|line| {
        let resp: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}): {line}"));
        resp.get("id") == Some(&json!(id))
    });
    let line = matching
        .next()
        .unwrap_or_else(|| panic!("no MCP response with id {id} among {} lines", lines.len()));
    assert!(
        matching.next().is_none(),
        "more than one MCP response with id {id}"
    );
    line
}

fn initialize_request(id: u64, version: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "mcp_protocol_gating", "version": "0"}
        }
    })
}

/// version 为 Some 时先发 initialize（INIT_ID），然后发 tools/list（TOOLS_LIST_ID）
fn tools_list_requests(version: Option<&str>) -> Vec<Value> {
    let mut requests: Vec<Value> = version
        .map(|v| initialize_request(INIT_ID, v))
        .into_iter()
        .collect();
    requests.push(json!({"jsonrpc": "2.0", "id": TOOLS_LIST_ID, "method": "tools/list"}));
    requests
}

/// tools/list 响应行中的 result.tools 数组
fn tools_of(line: &str) -> Vec<Value> {
    let resp: Value = serde_json::from_str(line).expect("tools/list response is JSON");
    resp.pointer("/result/tools")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("tools/list response has no result.tools array: {line}"))
        .clone()
}

fn tool_name(tool: &Value) -> &str {
    tool.get("name")
        .and_then(Value::as_str)
        .expect("tool entry has a string name")
}

fn has_output_schema(tool: &Value) -> bool {
    tool.as_object()
        .expect("tool entry is an object")
        .contains_key("outputSchema")
}

/// core profile 下五种会话：不发 initialize、2024-11-05、2025-06-18、2025-11-25、未知版本 2026-99-99
/// （initialize 回 2024-11-05）；7 个核心工具都带 outputSchema 当且仅当协商到 2025-06-18 或 2025-11-25。
/// full profile 协商 2025-06-18 时，7 个核心工具带 outputSchema，10 个 legacy 工具不带
#[test]
fn tools_list_output_schema_follows_negotiated_version() {
    for (requested, negotiated, structured) in [
        (None, None, false),
        (Some("2024-11-05"), Some("2024-11-05"), false),
        (Some("2025-06-18"), Some("2025-06-18"), true),
        (Some("2025-11-25"), Some("2025-11-25"), true),
        (Some("2026-99-99"), Some("2024-11-05"), false),
    ] {
        let lines = mcp_session(None, &[], &tools_list_requests(requested));
        if let Some(expected) = negotiated {
            let init: Value = serde_json::from_str(response_line(&lines, INIT_ID))
                .expect("initialize response is JSON");
            assert_eq!(
                init.pointer("/result/protocolVersion"),
                Some(&json!(expected)),
                "initialize {requested:?}"
            );
        }
        let tools = tools_of(response_line(&lines, TOOLS_LIST_ID));
        assert_eq!(
            tools.iter().map(tool_name).collect::<Vec<_>>(),
            CORE,
            "core {requested:?}"
        );
        for tool in &tools {
            assert_eq!(
                has_output_schema(tool),
                structured,
                "core {requested:?} {}",
                tool_name(tool)
            );
        }
    }

    let lines = mcp_session(Some("full"), &[], &tools_list_requests(Some("2025-06-18")));
    let tools = tools_of(response_line(&lines, TOOLS_LIST_ID));
    let expected: Vec<&str> = CORE.iter().chain(&FULL_EXTRA).copied().collect();
    assert_eq!(tools.iter().map(tool_name).collect::<Vec<_>>(), expected);
    for tool in &tools {
        let name = tool_name(tool);
        assert_eq!(has_output_schema(tool), CORE.contains(&name), "full {name}");
    }
}

/// 协商 2025-06-18 时，tools/list 中每个核心工具的 outputSchema 都等于 core_output_schema(工具名)
#[test]
fn output_schema_in_tools_list_equals_core_output_schema() {
    let lines = mcp_session(None, &[], &tools_list_requests(Some("2025-06-18")));
    let tools = tools_of(response_line(&lines, TOOLS_LIST_ID));
    assert_eq!(tools.iter().map(tool_name).collect::<Vec<_>>(), CORE);
    for tool in &tools {
        let name = tool_name(tool);
        assert!(has_output_schema(tool), "{name}: outputSchema missing");
        let expected = core_output_schema(name)
            .unwrap_or_else(|| panic!("{name}: core tool has no core_output_schema"));
        assert_eq!(tool["outputSchema"], expected, "{name}");
    }
}

/// CADPEEK_MCP_STRUCTURED 为 "0"（含首尾空白的 " 0 "）时，协商 2025-06-18 的 tools/list 响应行与
/// 2024-11-05 会话逐字节相同；对照：未设置或设为 "1" 时同一会话仍带 outputSchema
#[test]
fn structured_switch_off_keeps_tools_list_bytes() {
    let baseline_lines = mcp_session(None, &[], &tools_list_requests(Some("2024-11-05")));
    let baseline = response_line(&baseline_lines, TOOLS_LIST_ID);
    assert!(
        !baseline.contains("\"outputSchema\""),
        "2024-11-05 tools/list carries outputSchema"
    );

    for value in ["0", " 0 "] {
        let lines = mcp_session(
            None,
            &[("CADPEEK_MCP_STRUCTURED", value)],
            &tools_list_requests(Some("2025-06-18")),
        );
        let line = response_line(&lines, TOOLS_LIST_ID);
        assert!(
            line == baseline,
            "CADPEEK_MCP_STRUCTURED={value:?}: tools/list differs from the 2024-11-05 session \
             ({} vs {} bytes)",
            line.len(),
            baseline.len()
        );
    }

    for env in [vec![], vec![("CADPEEK_MCP_STRUCTURED", "1")]] {
        let lines = mcp_session(None, &env, &tools_list_requests(Some("2025-06-18")));
        assert!(
            response_line(&lines, TOOLS_LIST_ID).contains("\"outputSchema\""),
            "{env:?}: 2025-06-18 tools/list lacks outputSchema"
        );
    }
}
