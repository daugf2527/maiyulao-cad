#![cfg(feature = "cli")]
//! MCP resources 与 prompts —— MCP 黑盒测试（子进程 `maiyulao-cad mcp`）。
//! 契约：initialize 的 capabilities 依次为 tools、resources、prompts 三个空对象；resources/list 恒为空数组；resources/templates/list 按固定顺序
//! 返回 6 个只读模板（inspect、query-texts、measure、audit、audit-project、diff），scheme 为 maiyulao-cad://；
//! render 与 annotate 会写文件，没有资源形式，doctor 与 schema 不是 MCP 工具，也不是资源。
//! resources/read 与 tools/call 一样进入 worker 队列执行（共用准入、取消与单条结果上限），返回
//! contents:[{uri, mimeType, text}]：uri 原样回显，text 与同参数 tools/call 的 content[0].text 逐字节相同，
//! 不附 structuredContent。缺少 params.uri、uri 为 null 或不是字符串回 -32602 Invalid params（error 不带 data）；
//! 字符串形式的未知或非法 URI、模板不接受的目标（目录的 inspect、目录或 .dst 的 audit、
//! 文件的 audit-project）与文件不存在回 -32002 Resource not found（data.uri 回显）；其他工具错误回 -32603，
//! data.error 为工具错误体。
//! prompts/list 按固定顺序返回 6 个流程指引（read-drawing、check-project、edit-and-verify、measure-quantities、
//! triage-degraded、diagnose-setup）；prompts/get 只渲染文本，不执行工具、不读文件，每个调用示例行形如
//! `Call cad_x with {紧凑 JSON}`，工具名与参数名都来自 core profile 的 tools/list，用户参数以 JSON 字符串代入；
//! doctor 只以命令行 `maiyulao-cad doctor --json` 的形式出现；未知名称、缺少必填参数与非字符串参数回 -32602。
//! 会话一次一个请求并按 id 匹配响应（排队测试除外：一次写入全部请求后关闭 stdin，读完全部输出）；
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量（排队测试另设 CADPEEK_MCP_WORKERS=1）；图纸复制进根部带空 .git
//! 的临时目录，绝对路径按 URI 模板百分号编码后拼进 URI；断言消息中的临时路径先以 <tmp> 占位。
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢请求为排队测试中 canteen.dwg 的 cad_inspect（debug 构建约 2.4 s），120 s ≥ 40×
const LIVENESS: Duration = Duration::from_secs(120);

/// 模板表（以测试内常量为准）：uriTemplate、name、映射的核心工具、URI 给出的工具参数名
const TEMPLATES: [(&str, &str, &str, &[&str]); 6] = [
    ("maiyulao-cad://inspect/{+file}", "inspect", "cad_inspect", &["file"]),
    (
        "maiyulao-cad://query/texts/{offset}/{+file}",
        "query-texts",
        "cad_query",
        &["file", "types", "offset"],
    ),
    ("maiyulao-cad://measure/{+file}", "measure", "cad_measure", &["file"]),
    ("maiyulao-cad://audit/{+file}", "audit", "cad_audit", &["file"]),
    ("maiyulao-cad://audit/project/{+path}", "audit-project", "cad_audit", &["file"]),
    ("maiyulao-cad://diff/{file_a}/{+file_b}", "diff", "cad_diff", &["file_a", "file_b"]),
];

/// prompt 目录（以测试内常量为准）：prompts/list 顺序的名称，以及各自的参数（参数名、是否必填）
const PROMPTS: [(&str, &[(&str, bool)]); 6] = [
    ("read-drawing", &[("file", true)]),
    ("check-project", &[("path", true)]),
    ("edit-and-verify", &[("file", true), ("intent", true)]),
    ("measure-quantities", &[("file", true), ("layout", false)]),
    ("triage-degraded", &[("file", true)]),
    ("diagnose-setup", &[]),
];

/// 默认（core）profile 的 7 个核心工具
const CORE_TOOLS: [&str; 7] = [
    "cad_inspect",
    "cad_query",
    "cad_measure",
    "cad_render",
    "cad_audit",
    "cad_diff",
    "cad_annotate",
];

/// diagnose-setup 让 agent 读取的 `maiyulao-cad doctor --json` 顶层键
const DOCTOR_KEYS: [&str; 3] = ["version", "runtime", "cjk_font_detected"];

/// 行业词：prompt 文本小写后不得含其中任何子串
const DOMAIN_WORDS: [&str; 32] = [
    "wall", "door", "window", "beam", "column", "rebar", "hvac", "duct", "piping", "plumbing",
    "electrical", "architect", "structural", "mechanical", "building", "floor plan", "apartment",
    "tianzheng", "tarch", "aec", "mcad", "pmi", "墙", "门", "窗", "梁", "柱", "建筑", "结构", "暖通",
    "给排水", "电气",
];

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 CADPEEK_MCP_WORKERS / CADPEEK_MCP_RESULT_MB）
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

/// 测试临时目录：根部放一个空的 .git 目录。MCP 会从图纸所在目录逐级向上查找
/// .maiyulao-context.toml，遇到含 .git 的目录即停止；没有这个边界时，系统临时目录的祖先
/// 目录（如 /tmp）里的规则包会被加载，改写或打断测试结果。
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

/// 把公开样本复制进 dir，返回副本路径
fn stage(dir: &Path, rel: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel);
    let dst = dir.join(rel);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    dst
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 百分号编码：非保留字符原样保留；reserved 为 true 时（`{+var}` 展开）保留字符也原样，
/// 为 false 时（`{var}` 展开，如 diff 的 file_a）保留字符（含 /）也编码
fn encode(s: &str, reserved: bool) -> String {
    s.bytes()
        .map(|b| {
            let keep = b.is_ascii_alphanumeric()
                || b"-._~".contains(&b)
                || (reserved && b":/?#[]@!$&'()*+,;=".contains(&b));
            if keep {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// JSON 值中嵌入的临时目录绝对路径替换为 <tmp>（按 JSON 转义后的形式匹配）
fn masked(value: &Value, tmp: &Path) -> Value {
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    let text = value.to_string().replace(&quoted[1..quoted.len() - 1], "<tmp>");
    serde_json::from_str(&text).expect("masked value is JSON")
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .map(|obj| obj.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

/// 响应的 result 对象（断言没有 error；失败消息只给错误码，不回显可能含临时路径的 data）
fn result_of<'a>(resp: &'a Value, tag: &str) -> &'a Value {
    assert!(
        resp.get("error").is_none(),
        "{tag}: unexpected error {:?}",
        resp.pointer("/error/code")
    );
    let result = resp
        .get("result")
        .unwrap_or_else(|| panic!("{tag}: response has no result"));
    assert!(result.is_object(), "{tag}: result is not an object");
    result
}

/// 响应的 error 对象（断言没有 result）
fn error_of<'a>(resp: &'a Value, tag: &str) -> &'a Value {
    assert!(resp.get("result").is_none(), "{tag}: unexpected result");
    let error = resp
        .get("error")
        .unwrap_or_else(|| panic!("{tag}: response has no error"));
    assert!(error.is_object(), "{tag}: error is not an object");
    error
}

fn read_request(id: u64, uri: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "resources/read", "params": {"uri": uri}})
}

fn get_request(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "prompts/get",
        "params": {"name": name, "arguments": arguments}
    })
}

/// prompts/get 的 arguments：目录中该 prompt 的每个参数都取 value(参数名)
fn arguments_for(args: &[(&str, bool)], value: impl Fn(&str) -> String) -> Value {
    Value::Object(args.iter().map(|&(name, _)| (name.to_owned(), json!(value(name)))).collect())
}

/// prompts/get 成功结果的文本：result 键序 description、messages；messages 恰 1 条，键序 role、content，
/// role 为 user；content 键序 type、text，type 为 text
fn prompt_text(resp: &Value, tag: &str) -> String {
    let result = result_of(resp, tag);
    assert_eq!(keys(result), ["description", "messages"], "{tag}: prompts/get result");
    let messages = result["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: messages is not an array"));
    assert_eq!(messages.len(), 1, "{tag}: message count");
    assert_eq!(keys(&messages[0]), ["role", "content"], "{tag}: message");
    assert_eq!(messages[0]["role"], "user", "{tag}: role");
    let content = &messages[0]["content"];
    assert_eq!(keys(content), ["type", "text"], "{tag}: content");
    assert_eq!(content["type"], "text", "{tag}: content type");
    content["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: content.text is not a string"))
        .to_owned()
}

/// text 是否以完整的词（由字母、数字、下划线组成）提到 word
fn mentions(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| w == word)
}

/// JSON 值是否符合 schema 的 type（字符串或字符串数组；integer 也满足 number）
fn type_matches(ty: &Value, value: &Value) -> bool {
    let actual = match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let allowed = |name: &str| name == actual || (name == "number" && actual == "integer");
    match ty {
        Value::String(name) => allowed(name),
        Value::Array(names) => names.iter().filter_map(Value::as_str).any(allowed),
        _ => false,
    }
}

/// 调用示例的参数对照工具 schema：每个键都在 properties 中；属性带 type 时值的 JSON 类型符合；不以 < 开头的
/// 字面字符串在属性带 enum 时属于该 enum；对象值按该属性的子 schema 递归检查
fn check_call_arguments(arguments: &Value, schema: &Value, tag: &str) {
    let arguments = arguments
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: arguments are not an object"));
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("{tag}: schema has no properties"));
    for (key, value) in arguments {
        let property = properties
            .get(key)
            .unwrap_or_else(|| panic!("{tag}: {key} is not in the schema properties"));
        if let Some(ty) = property.get("type") {
            assert!(type_matches(ty, value), "{tag}: {key} does not match type {ty}");
        }
        let literal = value.as_str().filter(|s| !s.starts_with('<'));
        if let (Some(literal), Some(allowed)) = (literal, property.get("enum").and_then(Value::as_array)) {
            assert!(
                allowed.iter().any(|v| v.as_str() == Some(literal)),
                "{tag}: {key}={literal} is not in its enum"
            );
        }
        if value.is_object() {
            check_call_arguments(value, property, &format!("{tag}.{key}"));
        }
    }
}

/// 封闭环境中运行 CLI：断言退出码 0，返回 stdout 解析出的 JSON
fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("run maiyulao-cad {args:?}: {e}"));
    assert!(out.status.success(), "maiyulao-cad {args:?} exited with {}", out.status);
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("maiyulao-cad {args:?} stdout is not JSON ({e})"))
}

/// `maiyulao-cad mcp` 子进程（默认 core profile）：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}

impl McpSession {
    /// 在封闭环境上再设置 env 后启动
    fn spawn(env: &[(&str, &str)]) -> Self {
        let mut child = hermetic_cmd()
            .args(["mcp", "--profile", "core"])
            .envs(env.iter().copied())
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

    /// 写一行纯 JSON（UTF-8、无 BOM、换行分隔）
    fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        writeln!(stdin, "{msg}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
    }

    /// 读取下一行输出并解析为 JSON；recv_timeout 只作存活性守卫
    fn recv(&self) -> Value {
        let line = match self.lines.recv_timeout(LIVENESS) {
            Ok(line) => line.expect("MCP stdout line is UTF-8"),
            Err(RecvTimeoutError::Timeout) => {
                panic!("MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言)")
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("MCP server closed stdout before responding")
            }
        };
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}), {} bytes", line.len()))
    }

    /// 一次一个请求：发送后读取下一行，其 id 必须与请求一致
    fn call(&mut self, req: Value) -> Value {
        self.send(&req);
        let resp = self.recv();
        assert_eq!(resp.get("id"), req.get("id"), "MCP response id does not match {} request", req["method"]);
        resp
    }

    /// 以 version 发送 initialize，断言协商结果等于 version，返回响应
    fn initialize(&mut self, version: &str) -> Value {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": {"name": "mcp_resources_prompts", "version": "0"}
            }
        }));
        assert_eq!(
            result_of(&resp, version).get("protocolVersion"),
            Some(&json!(version)),
            "negotiated protocol version"
        );
        resp
    }

    /// 关闭 stdin（EOF）→ try_wait 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 → 返回剩余输出行
    fn finish(mut self) -> Vec<String> {
        drop(self.stdin.take());
        let deadline = Instant::now() + LIVENESS;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("try_wait maiyulao-cad mcp") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "MCP server still running {LIVENESS:?} after stdin EOF (存活性检查，非性能断言)"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "MCP server exited with {status}");
        let mut rest = Vec::new();
        loop {
            match self.lines.recv_timeout(LIVENESS) {
                Ok(line) => rest.push(line.expect("MCP stdout line is UTF-8")),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("MCP stdout still open {LIVENESS:?} after exit (存活性检查，非性能断言)")
                }
            }
        }
        self.reader
            .take()
            .expect("reader thread handle")
            .join()
            .expect("MCP reader thread panicked");
        rest
    }
}

/// 测试中途 panic 时也回收 MCP 子进程；drop 中不能再 panic，故忽略结果
impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 2024-11-05 与 2025-06-18 两个会话：capabilities 的键依次为 tools、resources、prompts，tools 与 resources 为 {}
/// （prompts 见 prompts_capability_and_list）；resources/list 为 {"resources":[]}；
/// resources/templates/list 恰为 6 个模板，键序 uriTemplate、name、description、mimeType，uriTemplate 与 name
/// 按序等于模板表，mimeType 均为 application/json，description 为非空 ASCII 文本且不含路径（没有以 / 开头
/// 或含 \ 的词），任一 uriTemplate 都不含 render、annotate、doctor、schema
#[test]
fn resources_capability_and_lists() {
    for version in ["2024-11-05", "2025-06-18"] {
        let mut session = McpSession::spawn(&[]);
        let init = session.initialize(version);
        let capabilities = result_of(&init, version)
            .get("capabilities")
            .unwrap_or_else(|| panic!("{version}: initialize has no capabilities"));
        assert_eq!(keys(capabilities), ["tools", "resources", "prompts"], "{version}: capabilities");
        assert_eq!(capabilities["tools"], json!({}), "{version}: capabilities.tools");
        assert_eq!(capabilities["resources"], json!({}), "{version}: capabilities.resources");

        let list = session.call(json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list"}));
        assert_eq!(*result_of(&list, version), json!({"resources": []}), "{version}: resources/list");

        let listed = session.call(json!({"jsonrpc": "2.0", "id": 2, "method": "resources/templates/list"}));
        let result = result_of(&listed, version);
        assert_eq!(keys(result), ["resourceTemplates"], "{version}: resources/templates/list");
        let templates = result["resourceTemplates"]
            .as_array()
            .unwrap_or_else(|| panic!("{version}: resourceTemplates is not an array"));
        assert_eq!(templates.len(), TEMPLATES.len(), "{version}: template count");
        for (template, (uri_template, name, _, _)) in templates.iter().zip(TEMPLATES) {
            let tag = format!("{version} {name}");
            assert_eq!(keys(template), ["uriTemplate", "name", "description", "mimeType"], "{tag}");
            assert_eq!(template["uriTemplate"], uri_template, "{tag}");
            assert_eq!(template["name"], name, "{tag}");
            assert_eq!(template["mimeType"], "application/json", "{tag}");
            let description = template["description"]
                .as_str()
                .unwrap_or_else(|| panic!("{tag}: description is not a string"));
            assert!(!description.is_empty() && description.is_ascii(), "{tag}: description is not ASCII text");
            assert!(
                !description.split_whitespace().any(|w| w.starts_with('/') || w.contains('\\')),
                "{tag}: description names a path"
            );
            let served = template["uriTemplate"].as_str().expect("uriTemplate is a string");
            for word in ["render", "annotate", "doctor", "schema"] {
                assert!(!served.contains(word), "{tag}: uriTemplate contains {word}");
            }
        }
        assert!(session.finish().is_empty(), "{version}: unexpected extra MCP output");
    }
}

/// 模板表中每个模板映射的工具都在默认（core）profile 的 tools/list 中；URI 给出的参数名都在该工具
/// inputSchema.properties 中，inputSchema.required 的参数也都由 URI 给出
#[test]
fn resource_templates_map_to_core_tools() {
    let mut session = McpSession::spawn(&[]);
    let listed = session.call(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tools = result_of(&listed, "tools/list")["tools"]
        .as_array()
        .expect("tools/list result.tools is an array");
    for (_, name, tool, params) in TEMPLATES {
        let schema = tools
            .iter()
            .find(|t| t.get("name") == Some(&json!(tool)))
            .and_then(|t| t.get("inputSchema"))
            .unwrap_or_else(|| panic!("{name}: {tool} is not in the core tools/list"));
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{name}: {tool} inputSchema has no properties"));
        for param in params {
            assert!(properties.contains_key(*param), "{name}: {tool} inputSchema has no {param}");
        }
        for required in schema.get("required").and_then(Value::as_array).into_iter().flatten() {
            let required = required.as_str().expect("required entries are strings");
            assert!(params.contains(&required), "{name}: {tool} requires {required}, which the URI does not give");
        }
    }
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
}

/// 同一会话先 resources/read（id）再同参数 tools/call（id + 1）：tools/call 成功，structuredContent 的有无等于
/// structured（协商 2025-06-18 时核心工具附带，2024-11-05 时不附带）；resources/read 的 result 只有 contents，contents
/// 恰 1 项且键序 uri、mimeType、text，uri 原样回显，mimeType 为 application/json，text 与 tools/call 成功结果的
/// content[0].text 字符串相等。返回该 text
fn assert_read_matches_call(
    session: &mut McpSession,
    id: u64,
    (uri, tool, arguments): (&str, &str, &Value),
    structured: bool,
    tag: &str,
) -> String {
    let read = session.call(read_request(id, uri));
    let call = session.call(json!({
        "jsonrpc": "2.0",
        "id": id + 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}
    }));
    let called = result_of(&call, tag);
    assert_eq!(called.get("isError"), Some(&json!(false)), "{tag}: tools/call failed");
    assert_eq!(
        called.get("structuredContent").is_some(),
        structured,
        "{tag}: tools/call structuredContent presence"
    );
    let tool_text = called
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{tag}: tools/call content[0].text is not a string"));

    let result = result_of(&read, tag);
    assert_eq!(keys(result), ["contents"], "{tag}: resources/read result");
    let contents = result["contents"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: contents is not an array"));
    assert_eq!(contents.len(), 1, "{tag}: contents length");
    let content = &contents[0];
    assert_eq!(keys(content), ["uri", "mimeType", "text"], "{tag}: contents[0] keys");
    assert!(content["uri"] == json!(uri), "{tag}: contents[0].uri does not echo the request URI");
    assert_eq!(content["mimeType"], "application/json", "{tag}");
    let text = content["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: contents[0].text is not a string"));
    assert!(
        text == tool_text,
        "{tag}: resources/read text ({} bytes) differs from tools/call content[0].text ({} bytes) at byte {:?}",
        text.len(),
        tool_text.len(),
        text.bytes().zip(tool_text.bytes()).position(|(a, b)| a != b)
    );
    text.to_owned()
}

/// 2025-06-18 会话（核心工具的 tools/call 附带 structuredContent，资源不附带）：6 个模板各读一次
/// （query-texts 读 offset 0 与 5），与同参数 tools/call 比较（见 assert_read_matches_call）
#[test]
fn resources_read_matches_tools_call_bytes() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let iso = stage(dir, "title_block-iso.dwg");
    let ac14 = stage(dir, "sample_AC1014.dwg");
    let ac15 = stage(dir, "sample_AC1015.dwg");
    let project = dir.join("project");
    std::fs::create_dir(&project).expect("create project directory");
    stage(&project, "sample_AC1014.dwg");
    stage(&project, "sample_AC1015.dwg");
    let (iso, ac14, ac15, project) = (path_str(&iso), path_str(&ac14), path_str(&ac15), path_str(&project));
    let cases = [
        (format!("maiyulao-cad://inspect/{}", encode(iso, true)), "cad_inspect", json!({"file": iso})),
        (
            format!("maiyulao-cad://query/texts/0/{}", encode(ac14, true)),
            "cad_query",
            json!({"file": ac14, "types": "ANY_TEXT", "offset": 0}),
        ),
        (
            format!("maiyulao-cad://query/texts/5/{}", encode(ac14, true)),
            "cad_query",
            json!({"file": ac14, "types": "ANY_TEXT", "offset": 5}),
        ),
        (format!("maiyulao-cad://measure/{}", encode(ac15, true)), "cad_measure", json!({"file": ac15})),
        (format!("maiyulao-cad://audit/{}", encode(iso, true)), "cad_audit", json!({"file": iso})),
        (
            format!("maiyulao-cad://audit/project/{}", encode(project, true)),
            "cad_audit",
            json!({"file": project}),
        ),
        (
            format!("maiyulao-cad://diff/{}/{}", encode(ac14, false), encode(ac15, true)),
            "cad_diff",
            json!({"file_a": ac14, "file_b": ac15}),
        ),
    ];
    let mut session = McpSession::spawn(&[]);
    session.initialize("2025-06-18");
    for (i, (uri, tool, arguments)) in (0u64..).zip(&cases) {
        let tag = masked(&json!(uri), dir).to_string();
        assert_read_matches_call(&mut session, 2 * i + 1, (uri, tool, arguments), true, &tag);
    }
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
}

/// 路径含空格、#、%、?、+、;、中文与字面量 %41：目录 "dir with space#%?" 下放 "图纸 a+b;c.dwg"（lineweights.dwg
/// 副本）、"a%41.dwg"（title_block-iso.dwg 副本）与诱饵 "aA.dwg"（sample_AC1015.dwg 副本：%2541 若被再解码一次，
/// 读到的就是它）。URI 按模板展开规则编码：{+file} 保留字符原样、其余字节编码为 %XX，字面量 % 即 %25（a%41.dwg 发作
/// a%2541.dwg）；diff 的 file_a 为 {var} 展开，保留字符（含 /）也编码。2024-11-05 与 2025-06-18 两个会话中，两个
/// 特殊文件各读 inspect、query-texts、measure、audit，两者互为 file_a / file_b 各读一次 diff，另读诱饵的 inspect：
/// 都与同参数 tools/call 一致（见 assert_read_matches_call）；a%41.dwg 与诱饵的 inspect 文本中 doc_id 为不同的字符串
#[test]
fn resources_read_matches_tools_call_for_special_paths() {
    let tmp = hermetic_tempdir();
    let odd_dir = tmp.path().join("dir with space#%?");
    std::fs::create_dir(&odd_dir).expect("create the special-character directory");
    let place = |rel: &str, name: &str| -> PathBuf {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/public_dwgs")
            .join(rel);
        let dst = odd_dir.join(name);
        std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage {rel} as {name}: {e}"));
        dst
    };
    let odd = place("lineweights.dwg", "图纸 a+b;c.dwg");
    let literal = place("title_block-iso.dwg", "a%41.dwg");
    let decoy = place("sample_AC1015.dwg", "aA.dwg");
    let (odd, literal, decoy) = (path_str(&odd), path_str(&literal), path_str(&decoy));

    let mut cases = Vec::new();
    for file in [odd, literal] {
        let plus = encode(file, true);
        cases.push((format!("maiyulao-cad://inspect/{plus}"), "cad_inspect", json!({"file": file})));
        cases.push((
            format!("maiyulao-cad://query/texts/0/{plus}"),
            "cad_query",
            json!({"file": file, "types": "ANY_TEXT", "offset": 0}),
        ));
        cases.push((format!("maiyulao-cad://measure/{plus}"), "cad_measure", json!({"file": file})));
        cases.push((format!("maiyulao-cad://audit/{plus}"), "cad_audit", json!({"file": file})));
    }
    for (file_a, file_b) in [(odd, literal), (literal, odd)] {
        cases.push((
            format!("maiyulao-cad://diff/{}/{}", encode(file_a, false), encode(file_b, true)),
            "cad_diff",
            json!({"file_a": file_a, "file_b": file_b}),
        ));
    }
    cases.push((format!("maiyulao-cad://inspect/{}", encode(decoy, true)), "cad_inspect", json!({"file": decoy})));
    let sent = format!("{}/a%2541.dwg", encode(path_str(&odd_dir), true));
    assert!(cases[4].0.ends_with(&sent), "a%41.dwg is sent as a%2541.dwg");

    for (protocol, structured) in [("2024-11-05", false), ("2025-06-18", true)] {
        let mut session = McpSession::spawn(&[]);
        session.initialize(protocol);
        let mut texts = Vec::new();
        for (i, (uri, tool, arguments)) in (0u64..).zip(&cases) {
            let tag = format!("{protocol} {}", masked(&json!(uri), tmp.path()));
            texts.push(assert_read_matches_call(&mut session, 2 * i + 1, (uri, tool, arguments), structured, &tag));
        }
        assert!(session.finish().is_empty(), "{protocol}: unexpected extra MCP output");
        let doc_id = |text: &str| -> Value {
            let value: Value = serde_json::from_str(text).expect("inspect text is JSON");
            assert!(value.get("doc_id").is_some_and(Value::is_string), "{protocol}: inspect doc_id is not a string");
            value["doc_id"].clone()
        };
        assert!(
            doc_id(&texts[4]) != doc_id(&texts[texts.len() - 1]),
            "{protocol}: a%41.dwg and the decoy aA.dwg have the same doc_id"
        );
    }
}

/// 未知前缀（含 render、annotate）、其他 scheme、相对路径、非法 offset、目录的 inspect（含末尾带空格的目录路径）、
/// 目录与 .dst 的 audit、文件的 audit-project、文件不存在 → -32002 Resource not found，data 只含回显的 uri；
/// 目录的 inspect 未写 .cadpeek_catalog；内容不是 CAD 的 .dwg → -32603 Resource read failed，data.uri 回显、
/// data.error 为工具错误体（error_code 为字符串）；completion/complete → -32601
#[test]
fn resources_read_errors() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let iso = stage(dir, "title_block-iso.dwg");
    let project = dir.join("project");
    std::fs::create_dir(&project).expect("create project directory");
    stage(&project, "sample_AC1014.dwg");
    let bogus = dir.join("bogus.dwg");
    std::fs::write(&bogus, "not a drawing").expect("write bogus.dwg");
    let sheets = dir.join("sheets.dst");
    std::fs::write(&sheets, "not a sheet set").expect("write sheets.dst");
    let iso = encode(path_str(&iso), true);
    let project_uri = encode(path_str(&project), true);
    let missing = encode(path_str(&dir.join("missing.dwg")), true);
    let not_found = [
        format!("maiyulao-cad://stats/{iso}"),
        format!("maiyulao-cad://render/{iso}"),
        format!("maiyulao-cad://annotate/{iso}"),
        format!("file://{iso}"),
        "maiyulao-cad://inspect/title_block-iso.dwg".to_owned(),
        format!("maiyulao-cad://query/texts/abc/{iso}"),
        format!("maiyulao-cad://query/texts/-1/{iso}"),
        format!("maiyulao-cad://inspect/{project_uri}"),
        // 工具会去掉路径首尾空白，目录后跟空格仍是目录
        format!("maiyulao-cad://inspect/{project_uri}%20"),
        format!("maiyulao-cad://audit/{project_uri}"),
        format!("maiyulao-cad://audit/{}", encode(path_str(&sheets), true)),
        format!("maiyulao-cad://audit/project/{iso}"),
        format!("maiyulao-cad://inspect/{missing}"),
        format!("maiyulao-cad://measure/{missing}"),
    ];
    let mut session = McpSession::spawn(&[]);
    for (id, uri) in (1u64..).zip(&not_found) {
        let tag = masked(&json!(uri), dir).to_string();
        let resp = session.call(read_request(id, uri));
        let expected = json!({"code": -32002, "message": "Resource not found", "data": {"uri": uri}});
        assert_eq!(masked(error_of(&resp, &tag), dir), masked(&expected, dir), "{tag}");
    }
    assert!(!project.join(".cadpeek_catalog").exists(), "a directory read wrote a catalog");

    let uri = format!("maiyulao-cad://inspect/{}", encode(path_str(&bogus), true));
    let resp = session.call(read_request(100, &uri));
    let error = error_of(&resp, "non-CAD drawing");
    assert_eq!(keys(error), ["code", "message", "data"], "non-CAD drawing");
    assert_eq!(error["code"], -32603, "non-CAD drawing");
    assert_eq!(error["message"], "Resource read failed", "non-CAD drawing");
    let data = &error["data"];
    assert_eq!(keys(data), ["uri", "error"], "non-CAD drawing: data");
    assert!(data["uri"] == json!(uri), "non-CAD drawing: data.uri does not echo the request URI");
    assert_eq!(keys(&data["error"]), ["ok", "error_code", "error", "message"], "non-CAD drawing: data.error");
    assert_eq!(data["error"]["ok"], false, "non-CAD drawing: data.error.ok");
    assert!(data["error"]["error_code"].is_string(), "non-CAD drawing: data.error.error_code");

    let resp = session.call(json!({"jsonrpc": "2.0", "id": 200, "method": "completion/complete", "params": {}}));
    assert_eq!(error_of(&resp, "completion/complete")["code"], -32601);
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
}

/// 畸形参数：同一会话依次发无 params、params 为 {}、{"uri": null}、{"uri": 5} 的 resources/read，都回 -32602
/// Invalid params 且 error 不带 data（前三条为缺少 uri，第四条为 uri 不是字符串）；随后字符串形式的未知 URI
/// 仍回 -32002（data.uri 回显），ping 结果为 {}，会话正常结束、没有多余输出
#[test]
fn resources_read_rejects_malformed_params() {
    let missing = "Invalid params: missing resource 'uri'";
    let not_string = "Invalid params: resource 'uri' must be a string";
    let malformed = [
        (1u64, None, missing),
        (2, Some(json!({})), missing),
        (3, Some(json!({"uri": null})), missing),
        (4, Some(json!({"uri": 5})), not_string),
    ];
    let mut session = McpSession::spawn(&[]);
    for (id, params, message) in malformed {
        let tag = params.as_ref().map_or("no params".to_owned(), Value::to_string);
        let mut req = json!({"jsonrpc": "2.0", "id": id, "method": "resources/read"});
        if let Some(params) = params {
            req.as_object_mut().expect("request is an object").insert("params".into(), params);
        }
        let resp = session.call(req);
        assert_eq!(error_of(&resp, &tag), &json!({"code": -32602, "message": message}), "{tag}");
    }
    let uri = "maiyulao-cad://stats/a.dwg";
    let resp = session.call(read_request(5, uri));
    let expected = json!({"code": -32002, "message": "Resource not found", "data": {"uri": uri}});
    assert_eq!(error_of(&resp, uri), &expected, "{uri}");
    let resp = session.call(json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}));
    assert_eq!(result_of(&resp, "ping"), &json!({}), "ping");
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
}

/// CADPEEK_MCP_WORKERS=1：一次写入 canteen.dwg 的 cad_inspect {file, fields: "bbox"}（id 1，占住唯一 worker）、
/// resources/read inspect（id 2）、notifications/cancelled requestId 2、ping（id 3），关闭 stdin 后读完全部输出：
/// 响应 id 排序后恰为 [1, 3]——resources/read 在队列中被取消，没有在读线程中同步执行；id 1 成功，ping 结果为 {}
#[test]
fn resources_read_is_queued_and_cancellable() {
    let tmp = hermetic_tempdir();
    let canteen = stage(tmp.path(), "canteen.dwg");
    let iso = stage(tmp.path(), "title_block-iso.dwg");
    let mut session = McpSession::spawn(&[("CADPEEK_MCP_WORKERS", "1")]);
    session.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "cad_inspect", "arguments": {"file": path_str(&canteen), "fields": "bbox"}}
    }));
    session.send(&read_request(2, &format!("maiyulao-cad://inspect/{}", encode(path_str(&iso), true))));
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}}));
    session.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}));
    let responses: Vec<Value> = session
        .finish()
        .iter()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}), {} bytes", line.len()))
        })
        .collect();
    let mut ids: Vec<u64> = responses
        .iter()
        .map(|resp| resp.get("id").and_then(Value::as_u64).expect("response id is an integer"))
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, [1, 3], "response ids");
    let response = |id: u64| {
        responses
            .iter()
            .find(|resp| resp.get("id") == Some(&json!(id)))
            .expect("response by id")
    };
    assert_eq!(result_of(response(1), "cad_inspect").get("isError"), Some(&json!(false)));
    assert_eq!(*result_of(response(3), "ping"), json!({}));
}

/// 2024-11-05 与 2025-06-18 两个会话：capabilities 含 prompts 且为 {}；prompts/list 的 result 只有 prompts，
/// 名称、顺序与参数（参数名、required）等于 prompt 目录，键序 name、description、arguments，参数键序
/// name、description、required，各 description 为非空 ASCII 文本；diagnose-setup 的 arguments 为空数组
#[test]
fn prompts_capability_and_list() {
    for version in ["2024-11-05", "2025-06-18"] {
        let mut session = McpSession::spawn(&[]);
        let init = session.initialize(version);
        let capabilities = result_of(&init, version)
            .get("capabilities")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{version}: initialize has no capabilities object"));
        assert!(capabilities.contains_key("prompts"), "{version}: capabilities has no prompts");
        assert_eq!(capabilities["prompts"], json!({}), "{version}: capabilities.prompts");

        let listed = session.call(json!({"jsonrpc": "2.0", "id": 1, "method": "prompts/list"}));
        let result = result_of(&listed, version);
        assert_eq!(keys(result), ["prompts"], "{version}: prompts/list result");
        let prompts = result["prompts"]
            .as_array()
            .unwrap_or_else(|| panic!("{version}: prompts is not an array"));
        let names: Vec<&str> = prompts
            .iter()
            .map(|p| p.get("name").and_then(Value::as_str).unwrap_or_default())
            .collect();
        assert_eq!(names, PROMPTS.map(|(name, _)| name), "{version}: prompt names and order");
        for (prompt, (name, args)) in prompts.iter().zip(PROMPTS) {
            let tag = format!("{version} {name}");
            assert_eq!(keys(prompt), ["name", "description", "arguments"], "{tag}");
            assert!(
                prompt["description"].as_str().is_some_and(|d| !d.is_empty() && d.is_ascii()),
                "{tag}: description is not ASCII text"
            );
            let listed_args = prompt["arguments"]
                .as_array()
                .unwrap_or_else(|| panic!("{tag}: arguments is not an array"));
            assert_eq!(listed_args.len(), args.len(), "{tag}: argument count");
            for (arg, (arg_name, required)) in listed_args.iter().zip(args) {
                let tag = format!("{tag} {arg_name}");
                assert_eq!(keys(arg), ["name", "description", "required"], "{tag}");
                assert_eq!(arg["name"], *arg_name, "{tag}");
                assert_eq!(arg["required"], *required, "{tag}");
                assert!(
                    arg["description"].as_str().is_some_and(|d| !d.is_empty() && d.is_ascii()),
                    "{tag}: description is not ASCII text"
                );
            }
        }
        let diagnose = prompts
            .iter()
            .find(|p| p.get("name") == Some(&json!("diagnose-setup")))
            .unwrap_or_else(|| panic!("{version}: diagnose-setup is not listed"));
        assert_eq!(diagnose.get("arguments"), Some(&json!([])), "{version}: diagnose-setup arguments");
        assert!(session.finish().is_empty(), "{version}: unexpected extra MCP output");
    }
}

/// 从 core profile 的 tools/list 取各工具 inputSchema；每个 prompt 以示例参数调用 prompts/get（参数值带引号与
/// 反斜杠，路径不存在——prompts/get 不读文件），文本中含 "Call " 的行都必须匹配
/// `Call (cad_[a-z_]+) with (\{.*\})$`：工具在 tools/list 中，JSON 可解析且通过 check_call_arguments；
/// 6 个 prompt 合计引用的工具恰为 7 个核心工具
#[test]
fn prompts_reference_real_tools_and_arguments() {
    let call_line = Regex::new(r"Call (cad_[a-z_]+) with (\{.*\})$").expect("call line regex");
    let mut session = McpSession::spawn(&[]);
    let listed = session.call(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tools = result_of(&listed, "tools/list")["tools"]
        .as_array()
        .expect("tools/list result.tools is an array");
    let mut referenced = BTreeSet::new();
    for (id, (name, args)) in (2u64..).zip(PROMPTS) {
        let arguments = arguments_for(args, |arg| format!("/no such dir/{arg} \"1\"\\.dwg"));
        let resp = session.call(get_request(id, name, arguments));
        let text = prompt_text(&resp, name);
        for line in text.lines().filter(|line| line.contains("Call ")) {
            let captures = call_line
                .captures(line)
                .unwrap_or_else(|| panic!("{name}: malformed call line: {line}"));
            let tool = &captures[1];
            let schema = tools
                .iter()
                .find(|t| t.get("name") == Some(&json!(tool)))
                .and_then(|t| t.get("inputSchema"))
                .unwrap_or_else(|| panic!("{name}: {tool} is not in the core tools/list"));
            let arguments: Value = serde_json::from_str(&captures[2])
                .unwrap_or_else(|e| panic!("{name}: {tool} arguments are not JSON ({e}): {line}"));
            check_call_arguments(&arguments, schema, &format!("{name} {tool}"));
            referenced.insert(tool.to_owned());
        }
    }
    let core: BTreeSet<String> = CORE_TOOLS.map(str::to_owned).into();
    assert_eq!(referenced, core, "tools referenced by the prompts");
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
}

/// diagnose-setup 以命令行 `maiyulao-cad doctor --json` 的形式提到 doctor，并逐词提到 DOCTOR_KEYS，这些键都是
/// 该命令输出的顶层键；doctor 不在 core profile 的 tools/list 中（命令行检查，不是 MCP 工具），但在
/// `maiyulao-cad schema --json` 的 commands 中
#[test]
fn diagnose_setup_mentions_existing_doctor_keys() {
    let mut session = McpSession::spawn(&[]);
    let resp = session.call(get_request(1, "diagnose-setup", json!({})));
    let text = prompt_text(&resp, "diagnose-setup");
    let listed = session.call(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let tools = result_of(&listed, "tools/list")["tools"]
        .as_array()
        .expect("tools/list result.tools is an array");
    assert!(
        tools
            .iter()
            .all(|t| t.get("name").and_then(Value::as_str).is_some_and(|n| !n.contains("doctor"))),
        "doctor is listed as an MCP tool"
    );
    assert!(session.finish().is_empty(), "unexpected extra MCP output");

    assert!(text.contains("maiyulao-cad doctor --json"), "diagnose-setup does not name the doctor command");
    let doctor = run_json(&["doctor", "--json"]);
    let doctor = doctor.as_object().expect("doctor --json prints a JSON object");
    for key in DOCTOR_KEYS {
        assert!(mentions(&text, key), "diagnose-setup does not mention {key}");
        assert!(doctor.contains_key(key), "doctor --json has no top-level {key}");
    }
    let schema = run_json(&["schema", "--json"]);
    let commands = schema
        .get("commands")
        .and_then(Value::as_array)
        .expect("schema --json commands is an array");
    assert!(
        commands.iter().any(|c| c.get("name") == Some(&json!("doctor"))),
        "schema --json commands has no doctor"
    );
}

/// prompts/list 的 result 与 6 个 prompt 的 prompts/get 文本（参数取各自占位 <参数名>，文本即模板原文）
/// 小写后不含 DOMAIN_WORDS 中任何子串
#[test]
fn prompts_have_no_domain_vocabulary() {
    let mut session = McpSession::spawn(&[]);
    let listed = session.call(json!({"jsonrpc": "2.0", "id": 1, "method": "prompts/list"}));
    let mut texts = vec![result_of(&listed, "prompts/list").to_string()];
    for (id, (name, args)) in (2u64..).zip(PROMPTS) {
        let resp = session.call(get_request(id, name, arguments_for(args, |arg| format!("<{arg}>"))));
        texts.push(prompt_text(&resp, name));
    }
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
    for text in &texts {
        let lower = text.to_lowercase();
        for word in DOMAIN_WORDS {
            assert!(!lower.contains(word), "prompt text contains {word}: {text}");
        }
    }
}

/// 未知名称、缺少 name、缺少必填参数与非字符串参数都回 -32602，error 只含 code 与 message；之后 ping 仍正常响应
#[test]
fn prompts_get_errors() {
    let cases = [
        (json!({"name": "no-such-prompt"}), "Unknown prompt: no-such-prompt"),
        (json!({"arguments": {"file": "/no such dir/a.dwg"}}), "Invalid params: missing prompt 'name'"),
        (json!({"name": "read-drawing"}), "Missing required argument: file"),
        (
            json!({"name": "check-project", "arguments": {"file": "/no such dir"}}),
            "Missing required argument: path",
        ),
        (
            json!({"name": "edit-and-verify", "arguments": {"file": "/no such dir/a.dwg"}}),
            "Missing required argument: intent",
        ),
        (
            json!({"name": "read-drawing", "arguments": {"file": 7}}),
            "InvalidArgs: prompt arguments must be strings",
        ),
    ];
    let mut session = McpSession::spawn(&[]);
    for (id, (params, message)) in (1u64..).zip(&cases) {
        let resp = session.call(json!({"jsonrpc": "2.0", "id": id, "method": "prompts/get", "params": params}));
        let expected = json!({"code": -32602, "message": message});
        assert_eq!(*error_of(&resp, message), expected, "{params}");
    }
    let ping = session.call(json!({"jsonrpc": "2.0", "id": 100, "method": "ping"}));
    assert_eq!(*result_of(&ping, "ping"), json!({}), "ping after prompts/get errors");
    assert!(session.finish().is_empty(), "unexpected extra MCP output");
}
