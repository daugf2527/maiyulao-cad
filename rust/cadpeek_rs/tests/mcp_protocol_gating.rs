#![cfg(feature = "cli")]
//! MCP 协议版本协商与 outputSchema / structuredContent 门控 —— MCP 黑盒测试（子进程 `maiyulao-cad mcp`）。
//! 契约：initialize 协商出的版本保存在会话中；只有协商到 2025-06-18 或 2025-11-25 时，tools/list 才给
//! 7 个核心工具附带 outputSchema（等于 cad_plugin_api 的 core_output_schema），legacy 工具始终不带；
//! 不发 initialize、协商 2024-11-05、请求缺失或畸形版本（如 2026-99-99，回落 2024-11-05）时都不带；
//! 形如 YYYY-MM-DD 的未知日期协商为不晚于它的最新支持版本。
//! tools/call 在准入时快照会话当时的协商版本：快照为 2025-06-18 及以上时，核心工具的成功结果附带
//! structuredContent，其原始 JSON 文本与 content[0].text 逐字节相同；isError 结果、legacy 工具、
//! 2024-11-05 与未 initialize 的会话都不带；之后再次 initialize 不改变已准入调用的快照。
//! CADPEEK_MCP_STRUCTURED 去首尾空白后为 "0" 时，tools/list 与 tools/call 响应行都与 2024-11-05 会话
//! 逐字节相同。
//! 每个会话一次写入全部请求行后关闭 stdin，读取全部输出行，再按 id 取响应（读线程直接应答轻量方法，
//! tools/call 排队交给 worker，响应顺序不保证与请求顺序一致）。读取输出行与等待退出都以 LIVENESS 为
//! 存活性上限；超时、写请求失败或退出码非 0 时先回收子进程，失败消息引用服务端 stderr 的末尾。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，只在需要的用例里再设置 CADPEEK_MCP_STRUCTURED；
//! 读图纸的用例把公开样本 title_block-iso.dwg 复制进根部放空 .git 的临时目录，以绝对路径调用，
//! 断言消息不输出响应行（错误结果会回显临时路径）。
use cad_plugin_api::command_spec::core_output_schema;
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：实测最慢请求为 title_block-iso.dwg 上的
/// cad_query（debug 构建约 0.02 s）；取与其他 MCP 黑盒测试文件相同的 120 s
const LIVENESS: Duration = Duration::from_secs(120);

/// 失败消息引用的服务端 stderr 末尾字节数
const STDERR_TAIL: usize = 4096;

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
/// 被测 tools/call 请求的 id（同上，各会话取相同的 id）
const CALL_ID: u64 = 3;

/// 读图纸的用例使用的公开样本（无外参）
const SAMPLE: &str = "title_block-iso.dwg";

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
/// （UTF-8 JSON、换行分隔）后关闭 stdin，读完输出、等待退出并断言退出码 0，返回全部输出行（原始文本，供逐字节比较）
fn mcp_session(profile: Option<&str>, env: &[(&str, &str)], requests: &[Value]) -> Vec<String> {
    let mut server = McpServer::spawn(profile, env);
    for req in requests {
        server.send(req);
    }
    // 关闭 stdin（EOF）：服务端答完已收到的请求后退出
    server.close()
}

/// `maiyulao-cad mcp` 子进程：stdout 由读线程逐行送入 mpsc，stderr 由另一个读线程读到 EOF
struct McpServer {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

impl McpServer {
    fn spawn(profile: Option<&str>, env: &[(&str, &str)]) -> Self {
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
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let failed = line.is_err();
                if tx.send(line).is_err() || failed {
                    break;
                }
            }
        });
        let mut pipe = child.stderr.take().expect("piped stderr");
        let stderr = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Err(e) = pipe.read_to_end(&mut bytes) {
                bytes.extend_from_slice(format!("\n[reading stderr failed: {e}]").as_bytes());
            }
            bytes
        });
        McpServer {
            child,
            stdin,
            lines,
            stderr: Some(stderr),
        }
    }

    /// 写一行请求
    fn send(&mut self, req: &Value) {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        if let Err(e) = writeln!(stdin, "{req}").and_then(|()| stdin.flush()) {
            let tail = self.stderr_tail();
            panic!("write MCP request: {e}; server stderr tail: {tail}");
        }
    }

    /// 失败消息用：子进程仍在运行时先 kill，再等 stderr 读线程读到 EOF（存活性上限 LIVENESS），返回其末尾
    fn stderr_tail(&mut self) -> String {
        if self.child.try_wait().expect("try_wait maiyulao-cad mcp").is_none() {
            self.child.kill().expect("kill maiyulao-cad mcp");
        }
        let reader = self.stderr.take().expect("stderr is collected once");
        let deadline = Instant::now() + LIVENESS;
        while !reader.is_finished() {
            if Instant::now() >= deadline {
                return format!("<stderr still open {LIVENESS:?} after the server was stopped>");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let bytes = reader.join().expect("stderr reader thread panicked");
        String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(STDERR_TAIL)..]).into_owned()
    }

    /// 关闭 stdin（EOF）→ 读完全部输出行（每行存活性上限 LIVENESS）→ try_wait 轮询等待退出（存活性上限
    /// LIVENESS）→ 断言退出码 0，返回全部输出行
    fn close(mut self) -> Vec<String> {
        drop(self.stdin.take());
        let mut lines = Vec::new();
        loop {
            match self.lines.recv_timeout(LIVENESS) {
                Ok(line) => lines.push(line.expect("MCP stdout line is UTF-8")),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    let tail = self.stderr_tail();
                    panic!(
                        "MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言); \
                         server stderr tail: {tail}"
                    )
                }
            }
        }
        let deadline = Instant::now() + LIVENESS;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("try_wait maiyulao-cad mcp") {
                break status;
            }
            if Instant::now() >= deadline {
                let tail = self.stderr_tail();
                panic!(
                    "MCP server still running {LIVENESS:?} after its stdout closed (存活性检查，非性能断言); \
                     server stderr tail: {tail}"
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if !status.success() {
            let tail = self.stderr_tail();
            panic!("maiyulao-cad mcp exited with {status}; server stderr tail: {tail}");
        }
        lines
    }
}

/// 测试中途 panic 时也回收 MCP 子进程；drop 中不能再 panic，故忽略结果
impl Drop for McpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

/// 测试临时目录：根部放一个空的 .git 目录。MCP 会从图纸所在目录逐级向上查找
/// .maiyulao-context.toml，遇到含 .git 的目录即停止；没有这个边界时，系统临时目录的祖先
/// 目录（如 /tmp）里的规则包会被加载，改写或打断测试结果。
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

/// 把公开样本复制进临时目录，返回副本的绝对路径（tools/call 的 file 参数）
fn stage_sample(tmp: &Path) -> String {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(SAMPLE);
    let dst = tmp.join(SAMPLE);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage {SAMPLE}: {e}"));
    dst.to_str().expect("utf-8 path").to_owned()
}

fn tools_call_request(id: u64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}
    })
}

/// version 为 Some 时先发 initialize（INIT_ID），然后按顺序发 calls
fn call_requests(version: Option<&str>, calls: &[Value]) -> Vec<Value> {
    version
        .map(|v| initialize_request(INIT_ID, v))
        .into_iter()
        .chain(calls.iter().cloned())
        .collect()
}

/// tools/call 响应行中的 result 对象
fn call_result(line: &str) -> Map<String, Value> {
    let resp: Value = serde_json::from_str(line).expect("tools/call response is JSON");
    resp.get("result")
        .and_then(Value::as_object)
        .expect("tools/call response has a result object")
        .clone()
}

/// 直接在原始响应行上截取 structuredContent 的 JSON 文本（不解析、不重新序列化）；
/// 帧的键序为 content、structuredContent、isError
fn raw_structured_content(line: &str) -> &str {
    let (_, rest) = line
        .split_once("],\"structuredContent\":")
        .expect("structuredContent follows the content array");
    rest.strip_suffix(",\"isError\":false}}")
        .expect("structuredContent is followed by isError false at the end of the frame")
}

/// result.content[0].text 的字符串值（JSON 解码后）
fn text_block(result: &Map<String, Value>) -> &str {
    result
        .get("content")
        .and_then(|content| content.get(0))
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str)
        .expect("result.content[0].text is a string")
}

/// core profile 下七种会话：不发 initialize、2024-11-05、2025-06-18、2025-11-25、畸形版本 2026-99-99
/// （initialize 回 2024-11-05），以及未知日期 2026-06-30（协商为不晚于它的最新支持版本 2025-11-25）与
/// 2025-03-26（协商为 2024-11-05）；7 个核心工具都带 outputSchema 当且仅当协商到 2025-06-18 或 2025-11-25。
/// full profile 协商 2025-06-18 时，7 个核心工具带 outputSchema，10 个 legacy 工具不带
#[test]
fn tools_list_output_schema_follows_negotiated_version() {
    for (requested, negotiated, structured) in [
        (None, None, false),
        (Some("2024-11-05"), Some("2024-11-05"), false),
        (Some("2025-06-18"), Some("2025-06-18"), true),
        (Some("2025-11-25"), Some("2025-11-25"), true),
        (Some("2026-99-99"), Some("2024-11-05"), false),
        (Some("2026-06-30"), Some("2025-11-25"), true),
        (Some("2025-03-26"), Some("2024-11-05"), false),
    ] {
        let lines = mcp_session(Some("core"), &[], &tools_list_requests(requested));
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

    // Default compiler profile exposes strictly cad_eval with no core outputSchema.
    let default_lines = mcp_session(None, &[], &tools_list_requests(Some("2025-06-18")));
    let default_tools = tools_of(response_line(&default_lines, TOOLS_LIST_ID));
    assert_eq!(
        default_tools.iter().map(tool_name).collect::<Vec<_>>(),
        vec!["cad_eval"]
    );
    assert!(!has_output_schema(&default_tools[0]));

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
    let lines = mcp_session(Some("core"), &[], &tools_list_requests(Some("2025-06-18")));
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
    let baseline_lines = mcp_session(Some("core"), &[], &tools_list_requests(Some("2024-11-05")));
    let baseline = response_line(&baseline_lines, TOOLS_LIST_ID);
    assert!(
        !baseline.contains("\"outputSchema\""),
        "2024-11-05 tools/list carries outputSchema"
    );

    for value in ["0", " 0 "] {
        let lines = mcp_session(
            Some("core"),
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
        let lines = mcp_session(Some("core"), &env, &tools_list_requests(Some("2025-06-18")));
        assert!(
            response_line(&lines, TOOLS_LIST_ID).contains("\"outputSchema\""),
            "{env:?}: 2025-06-18 tools/list lacks outputSchema"
        );
    }
}

/// 协商 2025-06-18 的会话中，cad_query {file, limit:5} 与 cad_inspect {file} 的成功结果带 structuredContent：
/// 在原始响应行上截取的 structuredContent 文本与 content[0].text 逐字节相同，
/// 且整行解析出的 structuredContent 等于 text 解析出的 Value
#[test]
fn structured_content_mirrors_text_for_core_tools() {
    let tmp = hermetic_tempdir();
    let file = stage_sample(tmp.path());
    let calls = [
        (CALL_ID, "cad_query", json!({"file": file, "limit": 5})),
        (CALL_ID + 1, "cad_inspect", json!({"file": file})),
    ];
    let requests: Vec<Value> = calls
        .iter()
        .map(|(id, tool, args)| tools_call_request(*id, tool, args.clone()))
        .collect();
    let lines = mcp_session(None, &[], &call_requests(Some("2025-06-18"), &requests));
    for (id, tool, _) in &calls {
        let line = response_line(&lines, *id);
        let result = call_result(line);
        assert_eq!(result.get("isError"), Some(&json!(false)), "{tool}");
        assert!(
            result.contains_key("structuredContent"),
            "{tool}: structuredContent missing"
        );
        let raw = raw_structured_content(line);
        let text = text_block(&result);
        assert!(
            raw == text,
            "{tool}: structuredContent bytes differ from the text block ({} vs {} bytes)",
            raw.len(),
            text.len()
        );
        let parsed: Value = serde_json::from_str(text).expect("text block is JSON");
        assert_eq!(result.get("structuredContent"), Some(&parsed), "{tool}");
        assert_eq!(parsed.get("ok"), Some(&json!(true)), "{tool}");
    }
}

/// 协商 2024-11-05 的会话与不发 initialize 的会话中，cad_query 的成功结果不带 structuredContent 键
#[test]
fn no_structured_content_before_2025_06_18() {
    let tmp = hermetic_tempdir();
    let file = stage_sample(tmp.path());
    let query = [tools_call_request(
        CALL_ID,
        "cad_query",
        json!({"file": file, "limit": 5}),
    )];
    for version in [Some("2024-11-05"), None] {
        let lines = mcp_session(None, &[], &call_requests(version, &query));
        let result = call_result(response_line(&lines, CALL_ID));
        assert_eq!(result.get("isError"), Some(&json!(false)), "{version:?}");
        assert!(result.contains_key("content"), "{version:?}: content missing");
        assert!(
            !result.contains_key("structuredContent"),
            "{version:?}: structuredContent present"
        );
    }
}

/// 协商 2025-06-18 的会话中：cad_query 指向不存在的文件 → isError 为 true 且不带 structuredContent；
/// full profile 下 legacy 工具 cad_stats {file} 的成功结果不带 structuredContent。
/// 对照：两个会话里读同一图纸的成功 cad_query 都带 structuredContent
#[test]
fn error_and_legacy_results_have_no_structured_content() {
    let tmp = hermetic_tempdir();
    let file = stage_sample(tmp.path());
    let missing = tmp.path().join("missing.dwg");
    let missing = missing.to_str().expect("utf-8 path");
    let control_id = CALL_ID + 1;
    let control = tools_call_request(control_id, "cad_query", json!({"file": file, "limit": 5}));
    for (profile, tool, target, is_error) in [
        (None, "cad_query", missing, true),
        (Some("full"), "cad_stats", file.as_str(), false),
    ] {
        let call = tools_call_request(CALL_ID, tool, json!({"file": target}));
        let requests = [call, control.clone()];
        let lines = mcp_session(profile, &[], &call_requests(Some("2025-06-18"), &requests));
        let result = call_result(response_line(&lines, CALL_ID));
        assert_eq!(result.get("isError"), Some(&json!(is_error)), "{tool}");
        assert!(
            !result.contains_key("structuredContent"),
            "{tool}: structuredContent present"
        );
        let control = call_result(response_line(&lines, control_id));
        assert!(
            control.contains_key("structuredContent"),
            "{profile:?}: control cad_query lacks structuredContent"
        );
    }
}

/// CADPEEK_MCP_STRUCTURED=0 时，协商 2025-06-18 的 cad_query 响应行与 2024-11-05 会话同 id 的响应行
/// 逐字节相同；对照：未设置时同一请求的响应行带 structuredContent
#[test]
fn structured_switch_off_keeps_tools_call_bytes() {
    let tmp = hermetic_tempdir();
    let file = stage_sample(tmp.path());
    let query = [tools_call_request(
        CALL_ID,
        "cad_query",
        json!({"file": file, "limit": 5}),
    )];
    let baseline_lines = mcp_session(None, &[], &call_requests(Some("2024-11-05"), &query));
    let baseline = response_line(&baseline_lines, CALL_ID);
    assert!(
        !baseline.contains("\"structuredContent\""),
        "2024-11-05 tools/call carries structuredContent"
    );

    let lines = mcp_session(
        None,
        &[("CADPEEK_MCP_STRUCTURED", "0")],
        &call_requests(Some("2025-06-18"), &query),
    );
    let line = response_line(&lines, CALL_ID);
    assert!(
        line == baseline,
        "CADPEEK_MCP_STRUCTURED=0: tools/call differs from the 2024-11-05 session \
         ({} vs {} bytes)",
        line.len(),
        baseline.len()
    );

    let lines = mcp_session(None, &[], &call_requests(Some("2025-06-18"), &query));
    assert!(
        response_line(&lines, CALL_ID).contains("\"structuredContent\""),
        "2025-06-18 tools/call lacks structuredContent"
    );
}

/// 同一批写入 initialize 2025-06-18 (id 1)、cad_query (id 2)、initialize 2024-11-05 (id 3)、
/// cad_query (id 4)：tools/call 在准入时快照会话当时的版本，之后的 initialize 不改变已准入调用的
/// 快照，所以 id 2 带 structuredContent，id 4 不带
#[test]
fn reinitialize_keeps_admitted_snapshot() {
    let tmp = hermetic_tempdir();
    let file = stage_sample(tmp.path());
    let query = |id| tools_call_request(id, "cad_query", json!({"file": file, "limit": 5}));
    let requests = [
        initialize_request(1, "2025-06-18"),
        query(2),
        initialize_request(3, "2024-11-05"),
        query(4),
    ];
    let lines = mcp_session(None, &[], &requests);
    for (id, version) in [(1, "2025-06-18"), (3, "2024-11-05")] {
        let init: Value =
            serde_json::from_str(response_line(&lines, id)).expect("initialize response is JSON");
        assert_eq!(
            init.pointer("/result/protocolVersion"),
            Some(&json!(version)),
            "initialize id {id}"
        );
    }
    for (id, structured) in [(2, true), (4, false)] {
        let result = call_result(response_line(&lines, id));
        assert_eq!(result.get("isError"), Some(&json!(false)), "cad_query id {id}");
        assert_eq!(
            result.contains_key("structuredContent"),
            structured,
            "cad_query id {id}"
        );
    }
}
