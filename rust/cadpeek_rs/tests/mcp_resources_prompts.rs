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
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub mod support;
use support::hermetic_cmd;

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢请求为排队测试中 canteen.dwg 的 cad_inspect（debug 构建约 2.4 s），120 s ≥ 40×
const LIVENESS: Duration = Duration::from_secs(120);

/// 模板表与资源模板均已随 legacy MCP profile 退役；仅保留 prompt 测试与空资源/404 契约检查。
const PROMPTS: [(&str, &[(&str, bool)]); 6] = [
    ("read-drawing", &[("file", true)]),
    ("check-project", &[("path", true)]),
    ("edit-and-verify", &[("file", true), ("intent", true)]),
    ("measure-quantities", &[("file", true), ("layout", false)]),
    ("triage-degraded", &[("file", true)]),
    ("diagnose-setup", &[]),
];

/// prompt 调用示例校验用的默认（compiler）profile 工具列表
const DEFAULT_COMPILER_TOOLS: [&str; 1] = ["cad_eval"];

/// diagnose-setup 让 agent 读取的 `maiyulao-cad doctor --json` 顶层键
const DOCTOR_KEYS: [&str; 3] = ["version", "runtime", "cjk_font_detected"];

/// 行业词：prompt 文本小写后不得含其中任何子串
const DOMAIN_WORDS: [&str; 32] = [
    "wall", "door", "window", "beam", "column", "rebar", "hvac", "duct", "piping", "plumbing",
    "electrical", "architect", "structural", "mechanical", "building", "floor plan", "apartment",
    "tianzheng", "tarch", "aec", "mcad", "pmi", "墙", "门", "窗", "梁", "柱", "建筑", "结构", "暖通",
    "给排水", "电气",
];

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
        Self::spawn_with_args(&["mcp"], env)
    }

    fn spawn_default(env: &[(&str, &str)]) -> Self {
        Self::spawn_with_args(&["mcp"], env)
    }

    fn spawn_with_args(args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut child = hermetic_cmd()
            .args(args)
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

/// 默认 compiler MCP 会话：capabilities 只含 tools 与 prompts；resources/list 与 resources/templates/list
/// 恒为空数组；resources/read 返回 -32002；completion/complete 返回 -32601。
#[test]
fn retired_resources_return_empty_or_not_found() {
    for version in ["2024-11-05", "2025-06-18"] {
        let mut session = McpSession::spawn(&[]);
        let init = session.initialize(version);
        let capabilities = result_of(&init, version)
            .get("capabilities")
            .unwrap_or_else(|| panic!("{version}: initialize has no capabilities"));
        assert_eq!(keys(capabilities), ["tools", "prompts"], "{version}: capabilities");
        assert_eq!(capabilities["tools"], json!({}), "{version}: capabilities.tools");
        assert_eq!(capabilities["prompts"], json!({}), "{version}: capabilities.prompts");

        let list = session.call(json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list"}));
        assert_eq!(*result_of(&list, version), json!({"resources": []}), "{version}: resources/list");

        let listed = session.call(json!({"jsonrpc": "2.0", "id": 2, "method": "resources/templates/list"}));
        assert_eq!(
            *result_of(&listed, version),
            json!({"resourceTemplates": []}),
            "{version}: resources/templates/list"
        );

        let uri = "maiyulao-cad://inspect/a.dwg";
        let resp = session.call(read_request(3, uri));
        assert_eq!(error_of(&resp, uri)["code"], -32002, "{version}: resources/read");

        let resp = session.call(json!({"jsonrpc": "2.0", "id": 4, "method": "completion/complete", "params": {}}));
        assert_eq!(error_of(&resp, "completion/complete")["code"], -32601);
        assert!(session.finish().is_empty(), "{version}: unexpected extra MCP output");
    }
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

/// 从默认 compiler profile 的 tools/list 取各工具 inputSchema；每个 prompt 以示例参数调用 prompts/get
/// （参数值带引号与反斜杠，路径不存在——prompts/get 不读文件），文本中含 "Call " 的行都必须匹配
/// `Call (cad_[a-z_]+) with (\{.*\})$`：工具在 tools/list 中，JSON 可解析且通过 check_call_arguments；
/// 6 个 prompt 合计引用的工具恰为默认暴露的 `cad_eval`
#[test]
fn prompts_reference_real_tools_and_arguments() {
    let call_line = Regex::new(r"Call (cad_[a-z_]+) with (\{.*\})$").expect("call line regex");
    let mut session = McpSession::spawn_default(&[]);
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
                .unwrap_or_else(|| panic!("{name}: {tool} is not in the default tools/list"));
            let arguments: Value = serde_json::from_str(&captures[2])
                .unwrap_or_else(|e| panic!("{name}: {tool} arguments are not JSON ({e}): {line}"));
            check_call_arguments(&arguments, schema, &format!("{name} {tool}"));
            referenced.insert(tool.to_owned());
        }
    }
    let expected: BTreeSet<String> = DEFAULT_COMPILER_TOOLS.map(str::to_owned).into();
    assert_eq!(referenced, expected, "tools referenced by the prompts");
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

/// --workspace 指向文件时，mcp 与 eval 都以参数错误退出：退出码 2，stdout 为空，stderr 为完整文案
#[test]
fn workspace_must_be_a_directory() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/public_dwgs/lineweights.dwg"
    );
    let cases: [&[&str]; 2] = [
        &["mcp", "--workspace", file],
        &["eval", "--code", "return 1;", "--workspace", file],
    ];
    for args in cases {
        let out = hermetic_cmd()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run maiyulao-cad");
        assert_eq!(out.status.code(), Some(2), "{}", args[0]);
        assert!(out.stdout.is_empty(), "{}", args[0]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let expected = format!("InvalidArgs: --workspace '{file}' exists and is not a directory");
        assert!(stderr.contains(&expected), "{}: {stderr}", args[0]);
    }
}
