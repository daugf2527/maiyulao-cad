#![cfg(feature = "cli")]
//! 文档身份计次 trace（identity.summary）—— CLI / MCP 黑盒测试
//! 设置 CADPEEK_TRACE_JSONL 后，每个 CLI 命令与每个 MCP tools/call 恰好输出一条 identity.summary，
//! data 为 12 个固定字段（键序固定）：verb / transport 为字符串，其余 10 个为非负整数。
//! 矩阵测试不断言计数的具体数值，只断言外参图纸的子图解析与宿主哈希确有计入；query / measure / render / audit / inspect 的
//! 每请求单次派生另由计次测试按阈值断言（阈值与口径见各测试注释）。
//! 同文件还验证 query / measure / render / audit / inspect 响应的顶层 doc_id：紧跟 ok、query 中与 snapshot_version 同值、
//! render、audit、inspect 与 query 同值、CLI 与 MCP 一致、cursor 绑定、目录模式根为 null，以及每条输出路径的最终响应
//! 再执行一次 attach 不变（只覆盖 doc_id 与 degraded_hints，见 assert_attach_is_final）；
//! inspect 另验证 CLI {inspect, preview} 包络根镜像同值、--fields 投影与 budget 裁剪后 doc_id 仍在、目录成员条目带 doc_id。
//! 每条 summary 都以 println! 打印，`--nocapture` 运行时即为本地计次基线。
//! 带 trace 的子进程都设置 CADPEEK_VERIFY_CONTENT=1（Linux 上每次读取都做全量哈希，近似 Windows 的计次）。
//! 样本：公开样本 xref_office 三件复制进临时目录（宿主与两个外参同目录，按相对路径解析）；
//! 合成闭包为运行时生成的 R12 DXF（宿主经组码 1 引用同目录 child.dxf，全部 ASCII）。
//! 已知计数口径：字体文件同样经文件版本读取做全量哈希，不在子图读取作用域内，
//! 因此 render 的 host_hashes / hashed_bytes 含字体文件。
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// identity.summary 的契约字段，顺序即输出键序
const SUMMARY_FIELDS: [&str; 12] = [
    "verb",
    "transport",
    "identity_computes",
    "identity_cold_paths",
    "host_hashes",
    "child_hashes",
    "hashed_bytes",
    "stats",
    "xref_replays",
    "child_parses",
    "identity_us",
    "total_us",
];

/// 6 个读动词（CLI 子命令名 = MCP 工具名去掉 cad_ 前缀）
const VERBS: [&str; 6] = ["query", "inspect", "render", "audit", "measure", "diff"];

/// 公开样本 xref_office：宿主图纸在前，其后是两个外参子图
const XREF_OFFICE: [&str; 3] = [
    "new-office-layout-with-xref.dwg",
    "Landscaping_REV1.dwg",
    "title-block.dwg",
];

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢 tools/call 约 2.7 s（xref_office cad_measure，debug 构建），120 s ≥ 40×
const LIVENESS: Duration = Duration::from_secs(120);

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

/// 复制 xref_office 三件到 dir（同目录，外参按相对路径解析），返回宿主路径
fn stage_xref_office(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create xref_office dir");
    for name in XREF_OFFICE {
        let rel = format!("xref_office/{name}");
        std::fs::copy(public_fixture(&rel), dir.join(name))
            .unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    }
    dir.join(XREF_OFFICE[0])
}

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 文件头：$ACADVER AC1009、$INSUNITS 4（毫米）
fn r12_header() -> String {
    dxf(&[
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70", "4",
        "0", "ENDSEC",
    ])
}

/// 合成 R12 闭包：host.dxf 的块 CHILD 为外参（70 = 4），经组码 1 引用同目录 child.dxf 并插入一次，
/// 另有一条自身的 LINE；child.dxf 含 3 条 LINE。返回宿主路径
fn write_r12_closure(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create synthetic closure dir");
    let host = [
        r12_header(),
        dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10",
            "0.0", "20", "0.0", "30", "0.0", "3", "CHILD", "1", "child.dxf", "0", "ENDBLK", "8", "0",
            "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0.0",
            "20", "0.0", "30", "0.0", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11",
            "10", "21", "10", "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    let mut child = r12_header() + dxf(&["0", "SECTION", "2", "ENTITIES"]).as_str();
    for y in ["0", "10", "20"] {
        child.push_str(&dxf(&[
            "0", "LINE", "8", "0", "10", "0", "20", y, "30", "0", "11", "100", "21", y, "31", "0",
        ]));
    }
    child.push_str(&dxf(&["0", "ENDSEC", "0", "EOF"]));
    std::fs::write(dir.join("host.dxf"), host).expect("write host.dxf");
    std::fs::write(dir.join("child.dxf"), child).expect("write child.dxf");
    dir.join("host.dxf")
}

/// (样本名, 宿主路径)：xref_office 副本与合成闭包，各在临时目录的独立子目录中
fn stage_fixtures(tmp: &Path) -> [(&'static str, PathBuf); 2] {
    [
        ("xref_office", stage_xref_office(&tmp.join("xref_office"))),
        ("synthetic", write_r12_closure(&tmp.join("synthetic"))),
    ]
}

/// 读动词的 CLI 参数：query 只取 1 条，render 输出临时目录内的 PNG，diff 宿主自比较
fn cli_args<'a>(verb: &'a str, host: &'a str, png: &'a str) -> Vec<&'a str> {
    match verb {
        "query" => vec!["query", host, "--limit", "1", "--json"],
        "render" => vec!["render", host, "-o", png, "--json"],
        "diff" => vec!["diff", host, host, "--json"],
        _ => vec![verb, host, "--json"],
    }
}

/// 读取 trace 文件（每行必须是 JSON），只取 node 等于给定值的记录，返回其 data（必须是对象）
fn read_nodes(path: &Path, node: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read trace {}: {e}", path.display()));
    text.lines()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|e| panic!("trace line is not JSON ({e}): {line}"))
        })
        .filter(|rec| rec["node"] == node)
        .map(|mut rec| {
            assert!(
                rec.get("data").is_some_and(Value::is_object),
                "{node} record without a data object: {rec}"
            );
            rec["data"].take()
        })
        .collect()
}

/// 读取 trace 文件中全部 identity.summary 记录的 data
fn read_summaries(path: &Path) -> Vec<Value> {
    read_nodes(path, "identity.summary")
}

/// 校验一条 summary：键与键序恰为 12 个契约字段，verb / transport 为期望字符串，其余 10 个字段为 u64
fn check_summary<'a>(tag: &str, data: &'a Value, verb: &str, transport: &str) -> &'a Map<String, Value> {
    let obj = data
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: summary data is not an object: {data}"));
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys, SUMMARY_FIELDS, "{tag}: summary fields differ from the contract");
    assert_eq!(obj["verb"], verb, "{tag}: verb");
    assert_eq!(obj["transport"], transport, "{tag}: transport");
    for field in &SUMMARY_FIELDS[2..] {
        assert!(obj[*field].is_u64(), "{tag}: {field} is not a non-negative integer: {}", obj[*field]);
    }
    obj
}

/// 打印一行计次基线（--nocapture 时可见）
fn print_summary(tag: &str, obj: &Map<String, Value>) {
    let fields: Vec<String> = SUMMARY_FIELDS
        .iter()
        .map(|key| format!("{key}={}", obj[*key]))
        .collect();
    println!("identity.summary {tag}: {}", fields.join(" "));
}

/// 带 trace 运行一次 CLI（另加 extra 中的环境变量），断言成功退出，返回 stdout 原始字节
fn traced_cli_stdout(args: &[&str], trace: &Path, extra: &[(&str, &Path)]) -> Vec<u8> {
    let out = hermetic_cmd()
        .args(args)
        .env("CADPEEK_TRACE_JSONL", trace)
        .env("CADPEEK_VERIFY_CONTENT", "1")
        .envs(extra.iter().copied())
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// 带 trace 运行一次 CLI，断言成功退出，返回该 trace 文件中的全部 identity.summary
fn traced_cli(args: &[&str], trace: &Path) -> Vec<Value> {
    traced_cli_stdout(args, trace, &[]);
    read_summaries(trace)
}

/// 两个样本 × 6 个读动词各运行一次 CLI（每次一个新 trace 文件），断言每次恰好一条契约合规、
/// transport 为 cli、verb 为子命令名的 summary；返回 (样本名, 动词, data)
fn cli_matrix(tmp: &Path) -> Vec<(&'static str, &'static str, Value)> {
    let png = tmp.join("render.png");
    let mut rows = Vec::new();
    for (fixture, host) in stage_fixtures(tmp) {
        for verb in VERBS {
            let tag = format!("cli {fixture} {verb}");
            let trace = tmp.join(format!("trace-{fixture}-{verb}.jsonl"));
            let mut summaries = traced_cli(&cli_args(verb, path_str(&host), path_str(&png)), &trace);
            assert_eq!(summaries.len(), 1, "{tag}: expected exactly one identity.summary: {summaries:?}");
            let data = summaries.remove(0);
            print_summary(&tag, check_summary(&tag, &data, verb, "cli"));
            rows.push((fixture, verb, data));
        }
    }
    rows
}

/// `maiyulao-cad mcp` 子进程（带 trace 环境）：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}

impl McpSession {
    fn spawn(trace: &Path) -> Self {
        // 输出写进各用例自己的临时目录，与 MCP 输出沙箱无关，故放开外部输出
        let mut child = hermetic_cmd()
            .args(["mcp", "--allow-external-output"])
            .env("CADPEEK_TRACE_JSONL", trace)
            .env("CADPEEK_VERIFY_CONTENT", "1")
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

    /// 读取下一行输出；recv_timeout 只作存活性守卫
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
            .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}): {line}"))
    }

    /// 一次一个请求：写一行纯 JSON 后读取下一行，其 id 必须与请求一致
    fn call(&mut self, req: Value) -> Value {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        writeln!(stdin, "{req}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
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
                "clientInfo": {"name": "cli_identity_trace", "version": "0"}
            }
        }));
        assert_eq!(resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION, "initialize: {resp}");
    }

    /// tools/call：断言 isError 等于 is_error，返回 content[0].text
    fn tool_text(&mut self, id: u64, name: &str, arguments: Value, is_error: bool) -> String {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        assert_eq!(
            resp["result"]["isError"], is_error,
            "{name}: unexpected isError: text={} error={}",
            resp["result"]["content"][0]["text"], resp["error"]
        );
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: content[0].text is not a string"))
            .to_owned()
    }

    /// tools/call：断言 isError == false，返回 content[0].text 解析后的 JSON
    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let text = self.tool_text(id, name, arguments, false);
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name}: content[0].text is not JSON ({e}): {text}"))
    }

    /// 关闭 stdin（EOF）→ 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 → 返回剩余输出行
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

/// 递归列出目录下所有 .jsonl 文件
fn jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            found.extend(jsonl_files(&path));
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            found.push(path);
        }
    }
    found
}

/// 每个 CLI 命令恰好输出一条 identity.summary：两个样本 × 6 个读动词，字段与键序符合契约，
/// verb 为子命令名，transport 为 cli
#[test]
fn trace_summary_emitted_once_per_cli_request() {
    let tmp = hermetic_tempdir();
    let rows = cli_matrix(tmp.path());
    assert_eq!(rows.len(), 2 * VERBS.len(), "one summary per fixture and verb");
}

/// 外参子图确有计入：6 个读动词在两个样本上 child_parses ≥ 1 且 host_hashes ≥ 1。
/// diff 的 file_b 是带外参的宿主（cli_args 让宿主与自身比较），diff 为求 file_b 的闭包身份解析其外参子图
#[test]
fn trace_counts_cover_xref_children() {
    let tmp = hermetic_tempdir();
    let mut checked = 0;
    for (fixture, verb, data) in cli_matrix(tmp.path()) {
        let tag = format!("cli {fixture} {verb}");
        let child_parses = data["child_parses"].as_u64();
        let host_hashes = data["host_hashes"].as_u64();
        assert!(child_parses.is_some_and(|n| n >= 1), "{tag}: child_parses = {child_parses:?}");
        assert!(host_hashes.is_some_and(|n| n >= 1), "{tag}: host_hashes = {host_hashes:?}");
        checked += 1;
    }
    assert_eq!(checked, 2 * VERBS.len(), "every verb on both fixtures");
}

/// 每个 MCP tools/call 恰好输出一条 identity.summary：每个样本一个会话，依次调用 6 个核心读工具后，
/// trace 中恰有 6 条 transport 为 mcp 的 summary，verb 依次为去掉 cad_ 前缀的工具名；
/// 随后同一会话再调用一次 cad_query，第 7 条即热请求基线。
/// summary 在 tools/call 响应写出之前落盘，收到响应后读取 trace 文件不存在竞态
#[test]
fn trace_summary_emitted_per_mcp_tools_call() {
    let tmp = hermetic_tempdir();
    let png = tmp.path().join("render.png");
    for (fixture, host) in stage_fixtures(tmp.path()) {
        let file = path_str(&host);
        let calls = [
            ("cad_inspect", json!({"file": file})),
            ("cad_query", json!({"file": file, "limit": 1})),
            ("cad_measure", json!({"file": file})),
            ("cad_render", json!({"file": file, "out": path_str(&png)})),
            ("cad_audit", json!({"file": file})),
            ("cad_diff", json!({"file_a": file, "file_b": file})),
        ];
        let trace = tmp.path().join(format!("trace-mcp-{fixture}.jsonl"));
        let mut session = McpSession::spawn(&trace);
        session.initialize();
        for (id, (tool, arguments)) in (1u64..).zip(&calls) {
            session.call_tool(id, tool, arguments.clone());
        }
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), calls.len(), "mcp {fixture}: one summary per tools/call: {summaries:?}");
        for (data, (tool, _)) in summaries.iter().zip(&calls) {
            let verb = tool.strip_prefix("cad_").expect("core tools are cad_ prefixed");
            let tag = format!("mcp {fixture} {verb}");
            print_summary(&tag, check_summary(&tag, data, verb, "mcp"));
        }

        session.call_tool(7, "cad_query", json!({"file": file, "limit": 1}));
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), calls.len() + 1, "mcp {fixture}: hot query adds one summary");
        let tag = format!("mcp {fixture} query (hot)");
        print_summary(&tag, check_summary(&tag, &summaries[calls.len()], "query", "mcp"));

        let rest = session.finish();
        assert!(rest.is_empty(), "mcp {fixture}: {} unexpected extra MCP output lines", rest.len());
    }
}

/// 未设 CADPEEK_TRACE_JSONL 时不产生任何 trace 文件（工作目录与样本目录都检查）；
/// 对照同一命令开启 trace：恰好一条 summary，且 stdout 字节一致（插桩不改变输出）
#[test]
fn no_trace_file_without_env() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let args = ["query", path_str(&host), "--limit", "1", "--json"];
    let plain = hermetic_cmd()
        .args(args)
        .env("CADPEEK_VERIFY_CONTENT", "1")
        .current_dir(tmp.path())
        .output()
        .expect("spawn maiyulao-cad");
    assert!(plain.status.success(), "plain query failed: {}", String::from_utf8_lossy(&plain.stderr));
    let stray = jsonl_files(tmp.path());
    assert!(stray.is_empty(), "trace files written without CADPEEK_TRACE_JSONL: {stray:?}");

    let trace = tmp.path().join("trace.jsonl");
    let traced = hermetic_cmd()
        .args(args)
        .env("CADPEEK_TRACE_JSONL", &trace)
        .env("CADPEEK_VERIFY_CONTENT", "1")
        .current_dir(tmp.path())
        .output()
        .expect("spawn maiyulao-cad");
    assert!(traced.status.success(), "traced query failed: {}", String::from_utf8_lossy(&traced.stderr));
    assert_eq!(read_summaries(&trace).len(), 1, "traced query emits one summary");
    assert!(plain.stdout == traced.stdout, "enabling the trace changed query stdout");
}

/// 无外参的公开样本（doc_id 即宿主文件内容 token）
const NO_XREF_SAMPLE: &str = "lineweights.dwg";

/// 格式合法、但不对应任何图纸的 v2 文档身份（用作过期 cursor）
const STALE_DOC_ID: &str = "v2:00000000000000000000000000000000";

/// 把公开样本复制进 dir，返回副本路径
fn stage_public(dir: &Path, name: &str) -> PathBuf {
    let dst = dir.join(name);
    std::fs::copy(public_fixture(name), &dst).unwrap_or_else(|e| panic!("stage {name}: {e}"));
    dst
}

/// 文件内容 token：xxh3-128 的 32 位小写十六进制 + "-" + 字节数（无外参图纸的 doc_id）
fn file_token(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read staged fixture");
    format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len())
}

/// 有外参闭包的 doc_id 形如 `v2:` + 32 位小写十六进制
fn is_v2_doc_id(id: &str) -> bool {
    id.strip_prefix("v2:").is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn parse_json(tag: &str, bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|e| panic!("{tag}: output is not JSON ({e})"))
}

/// 不带 trace 运行一次 CLI，断言是否成功退出等于 success，返回解析后的 stdout JSON
/// （失败时为 --json 错误包络）
fn cli_json(args: &[&str], success: bool) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert_eq!(
        out.status.success(),
        success,
        "maiyulao-cad {args:?} exited with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&format!("{args:?}"), &out.stdout)
}

/// 断言响应是含 ok 与 doc_id 的对象，且 doc_id 紧跟 ok（下标 = ok 的下标 + 1），返回 doc_id 的值
fn doc_id_after_ok<'a>(tag: &str, resp: &'a Value) -> &'a Value {
    let obj = resp
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: response is not a JSON object: {resp}"));
    assert!(obj.contains_key("ok"), "{tag}: response has no ok");
    assert!(obj.contains_key("doc_id"), "{tag}: response has no doc_id");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let ok = keys.iter().position(|k| *k == "ok").expect("ok is a key");
    let doc_id = keys.iter().position(|k| *k == "doc_id").expect("doc_id is a key");
    assert_eq!(doc_id, ok + 1, "{tag}: doc_id must directly follow ok: {keys:?}");
    &obj["doc_id"]
}

/// 同 doc_id_after_ok，并要求 doc_id 是字符串
fn doc_id_string(tag: &str, resp: &Value) -> String {
    doc_id_after_ok(tag, resp)
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: doc_id is not a string: {resp}"))
        .to_owned()
}

/// summary 中一个计数字段的值（字段类型已由 check_summary 校验为 u64）
fn counter(obj: &Map<String, Value>, field: &str) -> u64 {
    obj[field].as_u64().expect("counter fields are checked by check_summary")
}

/// 单次派生判据：identity_computes == 1（只计 XrefDependencies::doc_id 的派生次数）、
/// identity_cold_paths == 0、child_parses ≤ 1；返回 summary 供调用方追加断言
fn assert_single_derivation<'a>(
    tag: &str,
    data: &'a Value,
    verb: &str,
    transport: &str,
) -> &'a Map<String, Value> {
    let obj = check_summary(tag, data, verb, transport);
    print_summary(tag, obj);
    assert_eq!(counter(obj, "identity_computes"), 1, "{tag}: identity_computes");
    assert_eq!(counter(obj, "identity_cold_paths"), 0, "{tag}: identity_cold_paths");
    assert!(counter(obj, "child_parses") <= 1, "{tag}: child_parses");
    obj
}

/// 复制最终响应，以响应自身的 doc_id 再调用一次 attach_agent_fields：序列化结果逐字节不变，且 doc_id 紧跟 ok。
/// 再调用一次只会改写 doc_id 与 degraded_hints，因此这项检查只证明 doc_id 在最终位置、根对象与
/// layouts_data / layouts_inspected 条目的 degraded_hints 等于按最终 degraded_reasons 重建的结果；
/// attach 之后对其他键的增删、重排或改值发现不了
fn assert_attach_is_final(tag: &str, resp: &Value) {
    assert!(
        resp.as_object().is_some_and(|obj| obj.contains_key("ok")),
        "{tag}: response has no ok: {resp}"
    );
    let mut copy = resp.clone();
    _rust_core::doc_identity::attach_agent_fields(&mut copy, resp.get("doc_id").and_then(Value::as_str));
    let after = serde_json::to_string(&copy).expect("serialize copy");
    let before = serde_json::to_string(resp).expect("serialize response");
    assert!(after == before, "{tag}: attach_agent_fields is not a fixed point of the final response");
    doc_id_after_ok(tag, resp);
}

/// measure 磁盘缓存目录：权限 0700（Unix 上缓存拒绝组或其他用户可访问的目录）
fn private_cache_dir(root: &Path) -> PathBuf {
    let dir = root.join("measure-cache");
    std::fs::create_dir(&dir).expect("create measure cache dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 measure cache dir");
    }
    dir
}

/// query 响应的顶层 doc_id：CLI 与 MCP 都紧跟 ok，并与 snapshot_version 同值；有外参闭包时为
/// `v2:` + 32 位十六进制，无外参时等于测试内独立计算的文件内容 token
#[test]
fn query_doc_id_follows_ok_and_equals_snapshot_version() {
    let tmp = hermetic_tempdir();
    let [(_, office), (_, synthetic)] = stage_fixtures(tmp.path());
    let plain = stage_public(tmp.path(), NO_XREF_SAMPLE);
    let plain_token = file_token(&plain);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let hosts = [("xref_office", &office), ("synthetic", &synthetic), (NO_XREF_SAMPLE, &plain)];
    for (id, (fixture, host)) in (1u64..).zip(hosts) {
        let file = path_str(host);
        let cli = cli_json(&["query", file, "--limit", "1", "--json"], true);
        let mcp = session.call_tool(id, "cad_query", json!({"file": file, "limit": 1}));
        for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} {fixture} query");
            let doc_id = doc_id_string(&tag, resp);
            assert!(
                resp.as_object().is_some_and(|obj| obj.contains_key("snapshot_version")),
                "{tag}: response has no snapshot_version"
            );
            assert_eq!(resp["snapshot_version"], doc_id.as_str(), "{tag}: snapshot_version != doc_id");
            if host == &plain {
                assert_eq!(doc_id, plain_token, "{tag}: closure-free doc_id is the file token");
            } else {
                assert!(is_v2_doc_id(&doc_id), "{tag}: closure doc_id is not v2: {doc_id}");
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 同一图纸经 CLI 与 MCP 得到同一个 doc_id；MCP 同一会话的冷、热两次请求（场景构建路径与
/// 场景缓存命中路径各自派生）也得到同一个值
#[test]
fn query_cli_and_mcp_doc_id_agree() {
    let tmp = hermetic_tempdir();
    let [(_, office), (_, synthetic)] = stage_fixtures(tmp.path());
    let plain = stage_public(tmp.path(), NO_XREF_SAMPLE);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mut ids = 1u64..;
    for (fixture, host) in [("xref_office", office), ("synthetic", synthetic), (NO_XREF_SAMPLE, plain)] {
        let file = path_str(&host);
        let cli = cli_json(&["query", file, "--limit", "1", "--json"], true);
        let expected = doc_id_string(&format!("cli {fixture}"), &cli);
        for round in ["cold", "hot"] {
            let id = ids.next().expect("request id");
            let resp = session.call_tool(id, "cad_query", json!({"file": file, "limit": 1}));
            let tag = format!("mcp {fixture} query ({round})");
            assert_eq!(doc_id_string(&tag, &resp), expected, "{tag}: MCP doc_id differs from CLI");
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// cursor 绑定：以本次 doc_id 作 --snapshot-version / snapshot_version 翻到第 2 页成功；格式合法但不对应
/// 当前图纸的 v2 值被拒绝（CLI --json 错误包络的 error_code 为 INPUT_CHANGED，MCP isError 文本含 INPUT_CHANGED）
#[test]
fn query_cursor_accepts_current_and_rejects_stale() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let first = cli_json(&["query", file, "--limit", "1", "--json"], true);
    let doc_id = doc_id_string("cli page 1", &first);
    assert_eq!(first.get("next_offset"), Some(&json!(1)), "cli page 1 must leave a second page");

    let page = ["query", file, "--limit", "1", "--offset", "1", "--snapshot-version"];
    let second = cli_json(&[&page[..], &[doc_id.as_str(), "--json"]].concat(), true);
    assert_eq!(doc_id_string("cli page 2", &second), doc_id);
    assert_eq!(second.get("offset"), Some(&json!(1)), "cli page 2 offset");
    let stale = cli_json(&[&page[..], &[STALE_DOC_ID, "--json"]].concat(), false);
    assert!(
        stale.as_object().is_some_and(|obj| obj.contains_key("error_code")),
        "cli stale cursor: no error_code: {stale}"
    );
    assert_eq!(stale["error_code"], "INPUT_CHANGED", "cli stale cursor: {stale}");

    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let args = |version: &str| json!({"file": file, "limit": 1, "offset": 1, "snapshot_version": version});
    let second = session.call_tool(1, "cad_query", args(&doc_id));
    assert_eq!(doc_id_string("mcp page 2", &second), doc_id);
    assert_eq!(second.get("offset"), Some(&json!(1)), "mcp page 2 offset");
    let text = session.tool_text(2, "cad_query", args(STALE_DOC_ID), true);
    assert!(text.contains("INPUT_CHANGED"), "mcp stale cursor: {text}");
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// query 每请求只派生一次文档身份（CADPEEK_VERIFY_CONTENT=1，合成闭包 1 个子图）：冷 CLI 请求只经场景
/// 构建路径派生；同一 MCP 会话第二次 cad_query 命中场景缓存，按 R3 原文断言（宿主 ≤ 2、每个子图 ≤ 1）
#[test]
fn query_identity_counts() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);

    let summaries = traced_cli(&["query", file, "--limit", "1", "--json"], &tmp.path().join("trace-cli.jsonl"));
    assert_eq!(summaries.len(), 1, "cli query: expected exactly one identity.summary");
    let tag = "cli synthetic query (cold)";
    let cold = assert_single_derivation(tag, &summaries[0], "query", "cli");
    assert!(counter(cold, "host_hashes") <= 2, "{tag}: host_hashes");
    // 回归护栏，不是 R3 判定：冷 CLI 每个子图实测哈希 2 次（解析前读取版本 + 构建后复核依赖），
    // R3 冷 CLI 子句的“子图 ≤ 1”未达成；这里只防止进一步退化
    assert!(counter(cold, "child_hashes") <= 2, "{tag}: child_hashes");

    let trace = tmp.path().join("trace-mcp.jsonl");
    let mut session = McpSession::spawn(&trace);
    session.initialize();
    for id in 1..=2 {
        session.call_tool(id, "cad_query", json!({"file": file, "limit": 1}));
    }
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 2, "mcp: one identity.summary per tools/call");
    print_summary("mcp synthetic query (first)", check_summary("mcp first", &summaries[0], "query", "mcp"));
    let tag = "mcp synthetic query (hot)";
    let hot = assert_single_derivation(tag, &summaries[1], "query", "mcp");
    // R3 原文：热 MCP query 宿主全量哈希 ≤ 2/请求、每个子图 ≤ 1；命中场景缓存不再解析子图
    assert!(counter(hot, "host_hashes") <= 2, "{tag}: host_hashes");
    assert!(counter(hot, "child_hashes") <= 1, "{tag}: child_hashes");
    assert_eq!(counter(hot, "child_parses"), 0, "{tag}: child_parses");
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// measure 响应的顶层 doc_id：CLI 与 MCP 都紧跟 ok 且等于 query 的 doc_id；每请求只派生一次身份、
/// 不走冷路径、子图至多解析一次
#[test]
fn measure_doc_id_and_counts() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let query_id = doc_id_string("cli query", &cli_json(&["query", file, "--limit", "1", "--json"], true));

    let trace = tmp.path().join("trace-cli.jsonl");
    let cli = parse_json("cli measure", &traced_cli_stdout(&["measure", file, "--json"], &trace, &[]));
    assert_eq!(doc_id_string("cli measure", &cli), query_id, "cli measure doc_id != query doc_id");
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 1, "cli measure: expected exactly one identity.summary");
    assert_single_derivation("cli synthetic measure", &summaries[0], "measure", "cli");

    let trace = tmp.path().join("trace-mcp.jsonl");
    let mut session = McpSession::spawn(&trace);
    session.initialize();
    let mcp = session.call_tool(1, "cad_measure", json!({"file": file}));
    assert_eq!(doc_id_string("mcp measure", &mcp), query_id, "mcp measure doc_id != query doc_id");
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 1, "mcp measure: expected exactly one identity.summary");
    assert_single_derivation("mcp synthetic measure", &summaries[0], "measure", "mcp");
    let query = session.call_tool(2, "cad_query", json!({"file": file, "limit": 1}));
    assert_eq!(doc_id_string("mcp query", &query), query_id, "mcp query doc_id != cli query doc_id");
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// measure 磁盘缓存（CADPEEK_MEASURE_CACHE_DIR）以流水线 doc_id 作为快照分量：首次运行由预取场景的构建
/// 路径派生 1 次，流水线随后命中同键场景，cursor 与 attach 取身份都槽位优先、不再派生；第二次运行命中
/// 磁盘缓存，stdout 与首次逐字节相同。合成宿主满足缓存写入条件（degraded == false、
/// loops_incomplete == false、total_net_area 为数字），由首次的写入记录与第二次的命中记录共同证明
#[test]
fn measure_cache_uses_pipeline_doc_id() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let query_id = doc_id_string("cli query", &cli_json(&["query", file, "--limit", "1", "--json"], true));
    let cache = private_cache_dir(tmp.path());
    let env = [("CADPEEK_MEASURE_CACHE_DIR", cache.as_path())];
    let args = ["measure", file, "--json"];

    let first_trace = tmp.path().join("trace-first.jsonl");
    let first = traced_cli_stdout(&args, &first_trace, &env);
    let second_trace = tmp.path().join("trace-second.jsonl");
    let second = traced_cli_stdout(&args, &second_trace, &env);
    assert!(first == second, "measure stdout served from the cache differs from the first run");
    let resp = parse_json("cli measure (cached)", &first);
    assert_eq!(doc_id_string("cli measure (cached)", &resp), query_id, "cached measure doc_id != query doc_id");
    assert_eq!(read_nodes(&first_trace, "measure.disk"), [json!({"hit": false})], "first run stores one entry");
    assert_eq!(read_nodes(&second_trace, "measure.disk"), [json!({"hit": true})], "second run is a cache hit");

    let summaries = read_summaries(&first_trace);
    assert_eq!(summaries.len(), 1, "first measure: expected exactly one identity.summary");
    assert_single_derivation("cli synthetic measure (cache, first)", &summaries[0], "measure", "cli");
}

/// 目录树中每个文件的相对路径与内容
fn file_tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read dir {}: {e}", dir.display())) {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                files.insert(path.strip_prefix(root).expect("entry under root").to_path_buf(), bytes);
            }
        }
    }
    files
}

/// measure 磁盘缓存跟随外参子图的内容：合成闭包首次 measure 写入缓存（measure.disk {"hit": false}）；
/// 改写 child.dxf（追加一条 LINE）后 doc_id 变为另一个 v2 身份且等于改写后 query 的 doc_id，measure 未命中并写入；
/// 再运行一次命中，stdout 与改写后首次逐字节相同；还原 child.dxf 后 doc_id 与 stdout 都与首次逐字节相同。
/// 缓存以有限个槽位存放条目，新条目可能落在首次条目的槽位上并替换它：改写后的两次运行之后，首次运行后的缓存
/// 文件全部逐字节不变时，还原后必须命中；否则首次条目已被替换，还原后必须未命中（重新写入）
#[test]
fn measure_cache_follows_xref_child_edits() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let child = host.with_file_name("child.dxf");
    let original = std::fs::read(&child).expect("read child.dxf");
    let tail = "0\nENDSEC\n0\nEOF\n";
    let text = std::str::from_utf8(&original).expect("child.dxf is ASCII");
    assert!(text.ends_with(tail), "child.dxf ends with ENDSEC and EOF");
    let edited = text.replacen(
        tail,
        &dxf(&[
            "0", "LINE", "8", "0", "10", "0", "20", "30", "30", "0", "11", "100", "21", "30", "31", "0",
            "0", "ENDSEC", "0", "EOF",
        ]),
        1,
    );
    let cache = private_cache_dir(tmp.path());
    let env = [("CADPEEK_MEASURE_CACHE_DIR", cache.as_path())];
    let mut runs = 0;
    // 每次运行写一个新 trace 文件；返回 (stdout, measure.disk 记录, doc_id)
    let mut measure = |label: &str| -> (Vec<u8>, Vec<Value>, String) {
        runs += 1;
        let trace = tmp.path().join(format!("trace-measure-{runs}.jsonl"));
        let stdout = traced_cli_stdout(&["measure", file, "--json"], &trace, &env);
        let doc_id = doc_id_string(label, &parse_json(label, &stdout));
        (stdout, read_nodes(&trace, "measure.disk"), doc_id)
    };

    let (first, disk, original_id) = measure("measure");
    assert_eq!(disk, [json!({"hit": false})], "the first run stores an entry");
    assert!(is_v2_doc_id(&original_id), "closure doc_id is not a v2 identity: {original_id}");
    let stored = file_tree(&cache);

    std::fs::write(&child, &edited).expect("rewrite child.dxf");
    let (changed, disk, edited_id) = measure("measure after the child edit");
    assert_eq!(disk, [json!({"hit": false})], "a child edit must miss the cache");
    assert!(is_v2_doc_id(&edited_id), "edited closure doc_id is not a v2 identity: {edited_id}");
    assert_ne!(edited_id, original_id, "the child edit did not change doc_id");
    let query = cli_json(&["query", file, "--limit", "1", "--json"], true);
    assert_eq!(edited_id, doc_id_string("query after the child edit", &query), "measure doc_id != query doc_id");
    let (again, disk, again_id) = measure("measure again after the child edit");
    assert_eq!(disk, [json!({"hit": true})], "the edited closure hits its own entry");
    assert_eq!(again_id, edited_id);
    assert!(again == changed, "cached stdout differs from the run that stored it");

    let current = file_tree(&cache);
    let survived = stored.iter().all(|(path, bytes)| current.get(path) == Some(bytes));
    std::fs::write(&child, &original).expect("restore child.dxf");
    let (reverted, disk, reverted_id) = measure("measure after the revert");
    assert_eq!(disk, [json!({"hit": survived})], "revert: the first entry survived = {survived}");
    assert_eq!(reverted_id, original_id, "the revert did not restore doc_id");
    assert!(reverted == first, "stdout after the revert differs from the first run");
}

/// 不动点：CLI 与 MCP 的 query（普通、with_axes、--source、目录）与 measure（单布局、--layout all、loops）
/// 最终响应各复制一份，以响应自身的 doc_id 再调用一次 attach_agent_fields，序列化逐字节不变，且 doc_id 紧跟 ok；
/// 目录模式根 doc_id 为 null
#[test]
fn query_and_measure_attach_is_final() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let dir = path_str(host.parent().expect("synthetic closure dir"));
    let first = cli_json(&["query", file, "--limit", "1", "--json"], true);
    // --source 用例取第一行实体的句柄（不带 source_ref 后缀的句柄选择器只用于 query）
    let handle = first["entities"][0]["handle_hex"].as_str().expect("first entity handle").to_owned();
    // (用例, CLI 参数, MCP 工具, MCP 参数)
    let cases: [(&str, Vec<&str>, &str, Value); 7] = [
        ("query", vec!["query", file, "--limit", "1", "--json"], "cad_query", json!({"file": file, "limit": 1})),
        // with_axes 不触发 with_axes_unavailable：本样本无轴网，轴网提取成功并只写入 axis_grid_summary。
        // 该原因只在轴网提取本身失败时追加，而提取与 query 共用同一份文档加载与布局解析，无法在 query
        // 成功的同时确定性地让它失败；这里只断言 axis_grid_summary 已写入（with_axes 在 attach 之前完成）
        (
            "query with_axes",
            vec!["query", file, "--with-axes", "--limit", "1", "--json"],
            "cad_query",
            json!({"file": file, "with_axes": true, "limit": 1}),
        ),
        ("query source", vec!["query", file, "--source", &handle, "--json"], "cad_query", json!({"file": file, "source": handle})),
        ("query directory", vec!["query", dir, "--text", "A", "--json"], "cad_query", json!({"file": dir, "text": "A"})),
        ("measure", vec!["measure", file, "--json"], "cad_measure", json!({"file": file})),
        (
            "measure all layouts",
            vec!["measure", file, "--layout", "all", "--json"],
            "cad_measure",
            json!({"file": file, "layout": "all"}),
        ),
        ("measure loops", vec!["measure", file, "--loops", "--json"], "cad_measure", json!({"file": file, "loops": true})),
    ];
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    for (id, (case, cli_args, tool, arguments)) in (1u64..).zip(&cases) {
        let cli = cli_json(cli_args, true);
        let mcp = session.call_tool(id, tool, arguments.clone());
        for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} {case}");
            assert_attach_is_final(&tag, resp);
            match *case {
                "query with_axes" => assert!(
                    resp.as_object().is_some_and(|obj| obj.contains_key("axis_grid_summary")),
                    "{tag}: with_axes enrichment missing"
                ),
                "query directory" => {
                    assert_eq!(resp.get("doc_id"), Some(&Value::Null), "{tag}: directory root doc_id is null")
                }
                _ => assert!(resp["doc_id"].is_string(), "{tag}: doc_id is not a string"),
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 无外参、且 query 行带完整 source_ref 的公开样本（render --source 只接受完整 source_ref，
/// 合成闭包的查询行不带 source_ref）
const SOURCE_SAMPLE: &str = "blocks_and_tables_-_metric.dwg";

/// render 的 CLI 参数：输出到 out（扩展名决定输出格式），--json
fn render_cli_args<'a>(file: &'a str, out: &'a str) -> [&'a str; 5] {
    ["render", file, "-o", out, "--json"]
}

/// 同一文件 CLI query 的 doc_id（render 断言的参照值）
fn query_doc_id(file: &str) -> String {
    doc_id_string("cli query", &cli_json(&["query", file, "--limit", "1", "--json"], true))
}

/// render 响应的顶层 doc_id：xref_office 副本与合成闭包上，CLI PNG --json 与 MCP cad_render 都紧跟 ok，
/// 取值为 v2 闭包身份并等于同一文件 query 的 doc_id，CLI 与 MCP 相等；合成闭包另以非规范写法
/// <目录>/sub/../host.dxf 与（Unix 上）经目录符号链接的路径渲染，doc_id 仍等于规范路径 query 的 doc_id
/// （身份不随宿主路径写法变化；符号链接写法无法按词法化简，只有宿主路径与场景构建同样规范化时才相等）
#[test]
fn render_doc_id_follows_ok_and_matches_query() {
    let tmp = hermetic_tempdir();
    let [(_, office), (_, synthetic)] = stage_fixtures(tmp.path());
    let synthetic_dir = synthetic.parent().expect("synthetic closure dir");
    std::fs::create_dir(synthetic_dir.join("sub")).expect("create sub dir");
    let spelled = synthetic_dir.join("sub").join("..").join("host.dxf");
    #[cfg(unix)]
    let symlinked = {
        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(synthetic_dir, &linked).expect("symlink synthetic closure dir");
        Some(("synthetic symlinked dir", linked.join("host.dxf"), synthetic.clone()))
    };
    #[cfg(not(unix))]
    let symlinked = None;
    // (用例, 渲染用的宿主路径, 参照 query 用的规范路径)
    let cases = [
        ("xref_office", office.clone(), office.clone()),
        ("synthetic", synthetic.clone(), synthetic.clone()),
        ("synthetic sub/..", spelled, synthetic.clone()),
    ]
    .into_iter()
    .chain(symlinked);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    for (id, (case, host, reference)) in (1u64..).zip(cases) {
        let file = path_str(&host);
        let query_id = query_doc_id(path_str(&reference));
        assert!(is_v2_doc_id(&query_id), "{case}: closure doc_id is not v2: {query_id}");
        let cli_png = tmp.path().join(format!("{id}-cli.png"));
        let mcp_png = tmp.path().join(format!("{id}-mcp.png"));
        let cli = cli_json(&render_cli_args(file, path_str(&cli_png)), true);
        let mcp = session.call_tool(id, "cad_render", json!({"file": file, "out": path_str(&mcp_png)}));
        let cli_id = doc_id_string(&format!("cli {case} render"), &cli);
        let mcp_id = doc_id_string(&format!("mcp {case} render"), &mcp);
        assert_eq!(cli_id, query_id, "cli {case} render: doc_id != query doc_id");
        assert_eq!(mcp_id, cli_id, "mcp {case} render: doc_id differs from CLI");
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 矢量输出：CLI 渲染为 .svg 与 .pdf 时，--json 结果同样带紧跟 ok 的 doc_id，且与 query 的 doc_id 同值
#[test]
fn render_vector_outputs_report_doc_id() {
    let tmp = hermetic_tempdir();
    for (fixture, host) in stage_fixtures(tmp.path()) {
        let file = path_str(&host);
        let query_id = query_doc_id(file);
        for ext in ["svg", "pdf"] {
            let out = tmp.path().join(format!("{fixture}.{ext}"));
            let tag = format!("cli {fixture} render .{ext}");
            let resp = cli_json(&render_cli_args(file, path_str(&out)), true);
            assert_eq!(doc_id_string(&tag, &resp), query_id, "{tag}: doc_id != query doc_id");
        }
    }
}

/// render 每请求只派生一次文档身份（CADPEEK_VERIFY_CONTENT=1，合成闭包 1 个子图）：布局准备在请求作用域内
/// 跟踪外参依赖并派生一次，写入 doc_id 时槽位优先、不走冷路径；CLI 的 PNG、SVG、PDF 输出（另含以非规范写法
/// <目录>/sub/../host.dxf 渲染 PNG：请求槽位按调用方原始路径串匹配）与 MCP 新会话的 cad_render
/// 都满足单次派生判据（identity_computes == 1、identity_cold_paths == 0、child_parses ≤ 1）
#[test]
fn render_identity_counts() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let synthetic_dir = host.parent().expect("synthetic closure dir");
    std::fs::create_dir(synthetic_dir.join("sub")).expect("create sub dir");
    let spelled = synthetic_dir.join("sub").join("..").join("host.dxf");
    // (用例, 输出扩展名, 宿主路径参数)
    let cases = [
        ("png", "png", file),
        ("svg", "svg", file),
        ("pdf", "pdf", file),
        ("png sub/..", "png", path_str(&spelled)),
    ];
    for (i, (case, ext, host_arg)) in cases.into_iter().enumerate() {
        let out = tmp.path().join(format!("cli-{i}.{ext}"));
        let trace = tmp.path().join(format!("trace-cli-{i}.jsonl"));
        let summaries = traced_cli(&render_cli_args(host_arg, path_str(&out)), &trace);
        assert_eq!(summaries.len(), 1, "cli render {case}: expected exactly one identity.summary");
        assert_single_derivation(&format!("cli synthetic render {case}"), &summaries[0], "render", "cli");
    }

    let trace = tmp.path().join("trace-mcp.jsonl");
    let mut session = McpSession::spawn(&trace);
    session.initialize();
    session.call_tool(1, "cad_render", json!({"file": file, "out": path_str(&tmp.path().join("mcp.png"))}));
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 1, "mcp render: expected exactly one identity.summary");
    assert_single_derivation("mcp synthetic render", &summaries[0], "render", "mcp");
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 隐藏的旧子命令 crop / pdf / svg 与 render 一样在请求作用域内运行（合成闭包 1 个子图，CADPEEK_VERIFY_CONTENT=1）：
/// 每个 `<cmd> <file> -o <out> --json` 恰好一条 verb 为子命令名的 identity.summary，满足单次派生判据
/// （identity_computes == 1、identity_cold_paths == 0、child_parses ≤ 1）；doc_id 紧跟 ok、等于同一文件 query 的
/// doc_id，也等于同一用例内 render --json 的 doc_id
#[test]
fn hidden_render_commands_derive_identity_once() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let expected = query_doc_id(file);
    let mut legacy_ids = Vec::new();
    for (cmd, ext) in [("crop", "jpg"), ("pdf", "pdf"), ("svg", "svg")] {
        let tag = format!("cli synthetic {cmd}");
        let out = tmp.path().join(format!("legacy.{ext}"));
        let trace = tmp.path().join(format!("trace-{cmd}.jsonl"));
        let stdout = traced_cli_stdout(&[cmd, file, "-o", path_str(&out), "--json"], &trace, &[]);
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), 1, "{tag}: expected exactly one identity.summary");
        assert_single_derivation(&tag, &summaries[0], cmd, "cli");
        let doc_id = doc_id_string(&tag, &parse_json(&tag, &stdout));
        assert_eq!(doc_id, expected, "{tag}: doc_id != query doc_id");
        legacy_ids.push((tag, doc_id));
    }
    let png = tmp.path().join("render.png");
    let render_doc_id = doc_id_string("cli render", &cli_json(&render_cli_args(file, path_str(&png)), true));
    assert_eq!(render_doc_id, expected, "cli render: doc_id != query doc_id");
    for (tag, doc_id) in legacy_ids {
        assert_eq!(doc_id, render_doc_id, "{tag}: doc_id != render doc_id");
    }
}

/// 不动点：合成闭包的 CLI --json 结果与 MCP cad_render 结果（PNG、SVG、PDF 三种成功输出）、隐藏的旧子命令
/// crop 的 CLI 结果，以及公开样本上 --source 高亮渲染的 CLI 与 MCP 结果，各复制一份后以响应自身的 doc_id
/// 再调用一次 attach_agent_fields，序列化逐字节不变，且 doc_id 紧跟 ok；合成闭包各输出的 doc_id 都等于
/// query 的 doc_id，--source 结果的 doc_id 等于测试内独立计算的文件内容 token。
/// 该 2D-only 闭包的 GLB 导出另行断言为显式错误（#243 P0-3）。
#[test]
fn render_attach_is_final() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let query_id = query_doc_id(file);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mut ids = 1u64..;
    for ext in ["png", "svg", "pdf"] {
        let cli_out = tmp.path().join(format!("cli.{ext}"));
        let mcp_out = tmp.path().join(format!("mcp.{ext}"));
        let cli = cli_json(&render_cli_args(file, path_str(&cli_out)), true);
        let id = ids.next().expect("request id");
        let mcp = session.call_tool(id, "cad_render", json!({"file": file, "out": path_str(&mcp_out)}));
        for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} render .{ext}");
            assert_attach_is_final(&tag, resp);
            assert_eq!(resp["doc_id"], query_id.as_str(), "{tag}: doc_id != query doc_id");
        }
    }
    // 2D-only 闭包：GLB 导出必须显式失败，CLI --json 与 MCP 均给出标准 error_code 且不写空文件
    let cli_glb = tmp.path().join("cli.glb");
    let mcp_glb = tmp.path().join("mcp.glb");
    let cli = cli_json(&render_cli_args(file, path_str(&cli_glb)), false);
    assert_eq!(cli["ok"], false, "cli glb: {cli}");
    assert_eq!(cli["error_code"], "INVALID_ARGS", "cli glb: {cli}");
    assert!(
        cli["message"].as_str().is_some_and(|m| m.contains("EmptyGlbExport")),
        "cli glb: {cli}"
    );
    assert!(!cli_glb.exists(), "empty GLB must not be written");
    let id = ids.next().expect("request id");
    let text = session.tool_text(
        id,
        "cad_render",
        json!({"file": file, "out": path_str(&mcp_glb)}),
        true,
    );
    let inner: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(inner["ok"], false, "mcp glb: {inner}");
    assert_eq!(inner["error_code"], "INVALID_ARGS", "mcp glb: {inner}");
    assert!(
        inner["message"].as_str().is_some_and(|m| m.contains("EmptyGlbExport")),
        "mcp glb: {inner}"
    );
    assert!(!mcp_glb.exists(), "empty GLB must not be written by MCP");
    // 旧子命令 crop 不带规则包上下文，走写入 doc_id 的另一个出口（与 render 一样在请求作用域内，槽位优先）
    let legacy_out = tmp.path().join("legacy.jpg");
    let legacy = cli_json(&["crop", file, "-o", path_str(&legacy_out), "--json"], true);
    assert_attach_is_final("cli legacy crop", &legacy);
    assert_eq!(legacy["doc_id"], query_id.as_str(), "cli legacy crop: doc_id != query doc_id");

    let sample = stage_public(tmp.path(), SOURCE_SAMPLE);
    let sample_file = path_str(&sample);
    let rows = cli_json(&["query", sample_file, "--type", "LINE", "--limit", "1", "--json"], true);
    let source_ref = rows["entities"][0]["source_ref"]
        .as_str()
        .unwrap_or_else(|| panic!("first LINE row has no source_ref: {rows}"))
        .to_owned();
    let cli_out = tmp.path().join("source-cli.png");
    let mcp_out = tmp.path().join("source-mcp.png");
    let cli = cli_json(
        &["render", sample_file, "--source", &source_ref, "-o", path_str(&cli_out), "--json"],
        true,
    );
    let id = ids.next().expect("request id");
    let mcp = session.call_tool(
        id,
        "cad_render",
        json!({"file": sample_file, "source": source_ref, "out": path_str(&mcp_out)}),
    );
    let token = file_token(&sample);
    for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
        let tag = format!("{transport} render source");
        assert_attach_is_final(&tag, resp);
        assert_eq!(resp["doc_id"], token.as_str(), "{tag}: closure-free doc_id is the file token");
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 两张无外参的公开样本：目录 audit（项目图）的成员图纸
const SHEET_SAMPLES: [&str; 2] = [NO_XREF_SAMPLE, "ACadSharp_geoloc.dwg"];

/// 合成闭包的外参子图数 N
const CLOSURE_CHILDREN: u64 = 1;

/// audit 的子图解析上限 3N，取自文档身份 spike 一节基线表，非身份引入：audit 内嵌 inspect 生成 health，
/// inspect 每个子图解析 2 次（子图缓存只在单次外参解析内有效）；同一场景键（宿主路径、解析后的具体布局名、
/// 旋转、外参策略）尚未在会话中由 measure 或 audit 构建过时，场景构建再解析 1 次
const AUDIT_CHILD_PARSES_SCENE_BUILT: u64 = 3 * CLOSURE_CHILDREN;

/// audit 的子图解析上限 2N，取自文档身份 spike 一节基线表，非身份引入：同一场景键已在会话中由 measure 或
/// audit 构建过时命中场景缓存，只剩内嵌 inspect 的 2 次
const AUDIT_CHILD_PARSES_SCENE_CACHED: u64 = 2 * CLOSURE_CHILDREN;

/// 把 SHEET_SAMPLES 复制进 dir，返回该目录（目录 audit 的输入）
fn stage_sheets(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create sheets dir");
    for name in SHEET_SAMPLES {
        stage_public(dir, name);
    }
    dir.to_path_buf()
}

/// 递归收集 value 之下（含 value 自身）所有含 doc_id 键的对象，记为 JSON 指针
fn objects_with_doc_id(value: &Value, pointer: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(obj) => {
            if obj.contains_key("doc_id") {
                found.push(pointer.to_owned());
            }
            for (key, item) in obj {
                objects_with_doc_id(item, &format!("{pointer}/{key}"), found);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                objects_with_doc_id(item, &format!("{pointer}/{i}"), found);
            }
        }
        _ => {}
    }
}

/// audit 计次判据：identity_computes == 1（只计 XrefDependencies::doc_id 的派生次数）、
/// identity_cold_paths == 0、child_parses ≤ max_child_parses
fn assert_audit_counts(tag: &str, data: &Value, transport: &str, max_child_parses: u64) {
    let obj = check_summary(tag, data, "audit", transport);
    print_summary(tag, obj);
    assert_eq!(counter(obj, "identity_computes"), 1, "{tag}: identity_computes");
    assert_eq!(counter(obj, "identity_cold_paths"), 0, "{tag}: identity_cold_paths");
    assert!(counter(obj, "child_parses") <= max_child_parses, "{tag}: child_parses > {max_child_parses}");
}

/// audit 响应的顶层 doc_id：xref_office 副本（v2 闭包身份）与无外参公开样本（文件内容 token）上，单布局与
/// --layout all 两种请求的 CLI --json 与 MCP cad_audit 结果都紧跟 ok，取值等于同一文件 query 的 doc_id，
/// CLI 与 MCP 相等
#[test]
fn audit_doc_id_follows_ok() {
    let tmp = hermetic_tempdir();
    let office = stage_xref_office(&tmp.path().join("xref_office"));
    let plain = stage_public(tmp.path(), NO_XREF_SAMPLE);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mut ids = 1u64..;
    for (fixture, host) in [("xref_office", &office), (NO_XREF_SAMPLE, &plain)] {
        let file = path_str(host);
        let query_id = query_doc_id(file);
        if host == &office {
            assert!(is_v2_doc_id(&query_id), "{fixture}: closure doc_id is not v2: {query_id}");
        } else {
            assert_eq!(query_id, file_token(host), "{fixture}: closure-free doc_id is the file token");
        }
        // (用例, CLI 参数, MCP 参数)
        let cases = [
            ("single layout", vec!["audit", file, "--json"], json!({"file": file})),
            (
                "all layouts",
                vec!["audit", file, "--layout", "all", "--json"],
                json!({"file": file, "layout": "all"}),
            ),
        ];
        for (case, cli_args, arguments) in cases {
            let cli = cli_json(&cli_args, true);
            let mcp = session.call_tool(ids.next().expect("request id"), "cad_audit", arguments);
            let cli_id = doc_id_string(&format!("cli {fixture} audit {case}"), &cli);
            let mcp_id = doc_id_string(&format!("mcp {fixture} audit {case}"), &mcp);
            assert_eq!(cli_id, query_id, "cli {fixture} audit {case}: doc_id != query doc_id");
            assert_eq!(mcp_id, cli_id, "mcp {fixture} audit {case}: doc_id differs from CLI");
            if case == "all layouts" {
                for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
                    assert_eq!(
                        resp.get("multi_layout"),
                        Some(&json!(true)),
                        "{transport} {fixture} audit {case}: not the multi-layout result"
                    );
                }
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 目录 audit（项目图）：临时目录放两张无外参公开样本，CLI --json 与 MCP cad_audit 的根对象含 doc_id 键、
/// 值为 JSON null、紧跟 ok；project_graph.sheets 的每个成员对象以 doc_id 为首键，取值等于该成员文件的内容
/// token；含 doc_id 键的对象恰为根与这些成员
#[test]
fn audit_directory_members_carry_doc_id() {
    let tmp = hermetic_tempdir();
    let sheets = stage_sheets(&tmp.path().join("sheets"));
    let dir = path_str(&sheets);
    let cli = cli_json(&["audit", dir, "--json"], true);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mcp = session.call_tool(1, "cad_audit", json!({"file": dir}));
    for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
        let tag = format!("{transport} audit directory");
        assert_eq!(doc_id_after_ok(&tag, resp), &Value::Null, "{tag}: root doc_id is not null");
        let root = resp.as_object().expect("doc_id_after_ok checked an object");
        assert!(root.contains_key("project_graph"), "{tag}: response has no project_graph");
        let members = resp["project_graph"]["sheets"]
            .as_array()
            .unwrap_or_else(|| panic!("{tag}: project_graph.sheets is not an array"));
        assert_eq!(members.len(), SHEET_SAMPLES.len(), "{tag}: one project graph member per staged drawing");
        let mut expected = Vec::new();
        for (i, member) in members.iter().enumerate() {
            let obj = member
                .as_object()
                .unwrap_or_else(|| panic!("{tag}: project graph member {i} is not an object"));
            assert_eq!(obj.keys().next().map(String::as_str), Some("doc_id"), "{tag}: member {i} first key");
            let file_path = obj["file_path"]
                .as_str()
                .unwrap_or_else(|| panic!("{tag}: member {i} file_path is not a string"));
            let token = file_token(&sheets.join(file_path));
            assert_eq!(obj["doc_id"], json!(token), "{tag}: member {file_path} doc_id != file token");
            expected.push(format!("/project_graph/sheets/{i}"));
        }
        let mut found = Vec::new();
        for (key, item) in root {
            objects_with_doc_id(item, &format!("/{key}"), &mut found);
        }
        assert_eq!(found, expected, "{tag}: objects below the root carrying doc_id");
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// audit 每请求只派生一次文档身份（CADPEEK_VERIFY_CONTENT=1，合成闭包 1 个子图）：CLI 冷请求由场景构建路径
/// 派生；MCP 会话中先 cad_measure 或先 cad_audit 同一文件、再 cad_audit 时，第二个 audit 命中同一场景键的
/// 场景缓存；先 cad_query 再 cad_audit 时，query 的场景键布局为 auto，audit 解析为具体布局名，键不同，audit
/// 重新构建场景（会话首个 audit 同理）。各情形都只派生一次、不走冷路径，子图解析不超过对应上限
#[test]
fn audit_identity_counts() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);

    let summaries = traced_cli(&["audit", file, "--json"], &tmp.path().join("trace-cli.jsonl"));
    assert_eq!(summaries.len(), 1, "cli audit: expected exactly one identity.summary");
    assert_audit_counts("cli synthetic audit (cold)", &summaries[0], "cli", AUDIT_CHILD_PARSES_SCENE_BUILT);

    // (会话中先调用的工具, 其参数, 随后 cad_audit 的子图解析上限)
    let sessions = [
        ("cad_measure", json!({"file": file}), AUDIT_CHILD_PARSES_SCENE_CACHED),
        ("cad_audit", json!({"file": file}), AUDIT_CHILD_PARSES_SCENE_CACHED),
        ("cad_query", json!({"file": file, "limit": 1}), AUDIT_CHILD_PARSES_SCENE_BUILT),
    ];
    for (first, arguments, max_child_parses) in sessions {
        let verb = first.strip_prefix("cad_").expect("core tools are cad_ prefixed");
        let trace = tmp.path().join(format!("trace-mcp-{verb}-audit.jsonl"));
        let mut session = McpSession::spawn(&trace);
        session.initialize();
        session.call_tool(1, first, arguments);
        session.call_tool(2, "cad_audit", json!({"file": file}));
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), 2, "mcp {verb} then audit: one identity.summary per tools/call");
        let tag = format!("mcp synthetic {verb} (first call)");
        if verb == "audit" {
            assert_audit_counts(&tag, &summaries[0], "mcp", AUDIT_CHILD_PARSES_SCENE_BUILT);
        } else {
            print_summary(&tag, check_summary(&tag, &summaries[0], verb, "mcp"));
        }
        let tag = format!("mcp synthetic audit after {verb}");
        assert_audit_counts(&tag, &summaries[1], "mcp", max_child_parses);
        let rest = session.finish();
        assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
    }
}

/// 不动点：合成闭包上单布局与 --layout all 的 audit，以及两张无外参公开样本所在目录的 audit，CLI --json 与
/// MCP cad_audit 的最终响应各复制一份，以响应自身的 doc_id 再调用一次 attach_agent_fields，序列化逐字节不变，
/// 且 doc_id 紧跟 ok；单文档响应的 doc_id 等于 query 的 doc_id，目录根 doc_id 为 null
#[test]
fn audit_attach_is_final() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let sheets = stage_sheets(&tmp.path().join("sheets"));
    let dir = path_str(&sheets);
    let query_id = query_doc_id(file);
    // (用例, CLI 参数, MCP 参数)
    let cases = [
        // 单布局用例走默认领域增强路径（domain 为 core，领域增强不写入任何键）：该路径的 degraded_reasons
        // 在 audit_with_health 返回的结果中已确定（aec 领域另在领域增强中追加虚拟房间的原因），随后的 native
        // enrichments、elicitation 与上下文保存只写入其余键，全部在写入 doc_id 之前完成
        ("single layout", vec!["audit", file, "--json"], json!({"file": file})),
        (
            "all layouts",
            vec!["audit", file, "--layout", "all", "--json"],
            json!({"file": file, "layout": "all"}),
        ),
        ("directory", vec!["audit", dir, "--json"], json!({"file": dir})),
    ];
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    for (id, (case, cli_args, arguments)) in (1u64..).zip(cases) {
        let cli = cli_json(&cli_args, true);
        let mcp = session.call_tool(id, "cad_audit", arguments);
        for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} audit {case}");
            assert_attach_is_final(&tag, resp);
            if case == "directory" {
                assert_eq!(resp.get("doc_id"), Some(&Value::Null), "{tag}: directory root doc_id is not null");
            } else {
                assert_eq!(resp["doc_id"], query_id.as_str(), "{tag}: doc_id != query doc_id");
            }
            if case == "single layout" {
                assert!(
                    resp.as_object().is_some_and(|obj| obj.contains_key("domain")),
                    "{tag}: response has no domain"
                );
                assert_eq!(resp["domain"], "core", "{tag}: not the default domain enrichment path");
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// inspect 的子图解析上限 2N，取自文档身份 spike 一节基线表，非身份引入：smart bbox 与 xref/wipeout 场景构建
/// 各解析每个子图 1 次（子图缓存只在单次外参解析内有效）
const INSPECT_CHILD_PARSES: u64 = 2 * CLOSURE_CHILDREN;

/// 目录 inspect 中解析失败的成员：内容不是图纸的 .dxf（只含 ASCII）
const BROKEN_MEMBER: &str = "broken.dxf";

/// 在 stage_sheets 的两张无外参公开样本之外再放一个 BROKEN_MEMBER，返回该目录（目录 inspect 的输入）
fn stage_catalog_dir(dir: &Path) -> PathBuf {
    let sheets = stage_sheets(dir);
    std::fs::write(sheets.join(BROKEN_MEMBER), "not a drawing\n").expect("write broken member");
    sheets
}

/// 合成子视图网格（R12 DXF，只含 ASCII）：6 列 × 5 行共 30 个互不相连的 Z 形（每个由 3 条 LINE 组成，边长 50、
/// 间距 100），多于 frames 检测保留的子视图上限 24，frames 以 sub_views_truncated 原因降级。返回路径
fn write_sub_view_grid(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create sub-view grid dir");
    let mut grid = r12_header() + dxf(&["0", "SECTION", "2", "ENTITIES"]).as_str();
    for row in 0..5 {
        for col in 0..6 {
            let (x0, y0) = (col * 100, row * 100);
            let (x1, y1) = (x0 + 50, y0 + 50);
            for line in [[x0, y0, x1, y0], [x1, y0, x0, y1], [x0, y1, x1, y1]] {
                let [xa, ya, xb, yb] = line.map(|v| v.to_string());
                grid.push_str(&dxf(&[
                    "0", "LINE", "8", "0", "10", &xa, "20", &ya, "30", "0", "11", &xb, "21", &yb, "31", "0",
                ]));
            }
        }
    }
    grid.push_str(&dxf(&["0", "ENDSEC", "0", "EOF"]));
    let path = dir.join("grid.dxf");
    std::fs::write(&path, grid).expect("write grid.dxf");
    path
}

/// CLI 单文件 inspect --json 的 {inspect, preview} 包络：根对象不含 ok，doc_id 是第一个键（attach_agent_fields
/// 在无 ok 的对象上写在下标 0），与内层 inspect 对象紧跟 ok 的 doc_id 同值；返回该值
fn inspect_envelope_doc_id(tag: &str, resp: &Value) -> String {
    let obj = resp
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: response is not a JSON object: {resp}"));
    assert!(!obj.contains_key("ok"), "{tag}: envelope root has ok");
    assert!(obj.contains_key("doc_id"), "{tag}: envelope root has no doc_id");
    assert!(obj.contains_key("inspect"), "{tag}: envelope root has no inspect object");
    assert_eq!(
        obj.keys().next().map(String::as_str),
        Some("doc_id"),
        "{tag}: doc_id must be the first envelope key"
    );
    let inner = doc_id_string(&format!("{tag} .inspect"), &obj["inspect"]);
    assert_eq!(obj["doc_id"], inner.as_str(), "{tag}: envelope doc_id differs from .inspect doc_id");
    inner
}

/// 不动点（CLI 包络）：包络根以自身的 doc_id 再调用一次 attach_agent_fields，序列化逐字节不变，doc_id 是第一个键；
/// 内层 inspect 对象按 assert_attach_is_final 校验
fn assert_envelope_attach_is_final(tag: &str, resp: &Value) {
    inspect_envelope_doc_id(tag, resp);
    let mut copy = resp.clone();
    _rust_core::doc_identity::attach_agent_fields(&mut copy, resp.get("doc_id").and_then(Value::as_str));
    let after = serde_json::to_string(&copy).expect("serialize copy");
    let before = serde_json::to_string(resp).expect("serialize response");
    assert!(after == before, "{tag}: attach_agent_fields is not a fixed point of the envelope");
    assert_attach_is_final(&format!("{tag} .inspect"), &resp["inspect"]);
}

/// inspect 计次判据：identity_computes == 1（只计 XrefDependencies::doc_id 的派生次数）、identity_cold_paths == 0；
/// 返回 summary 供调用方追加断言
fn assert_inspect_counts<'a>(tag: &str, data: &'a Value, transport: &str) -> &'a Map<String, Value> {
    let obj = check_summary(tag, data, "inspect", transport);
    print_summary(tag, obj);
    assert_eq!(counter(obj, "identity_computes"), 1, "{tag}: identity_computes");
    assert_eq!(counter(obj, "identity_cold_paths"), 0, "{tag}: identity_cold_paths");
    obj
}

/// inspect 响应的顶层 doc_id：xref_office 副本、合成闭包与无外参公开样本上，CLI 普通 --json 与流式完整输出
/// （--full --json）的包络中，内层 inspect 对象的 doc_id 紧跟 ok，包络根的 doc_id 是第一个键且与内层同值；
/// MCP cad_inspect 根对象的 doc_id 紧跟 ok；各值都等于同一文件 query 的 doc_id
#[test]
fn inspect_doc_id_follows_ok() {
    let tmp = hermetic_tempdir();
    let [(_, office), (_, synthetic)] = stage_fixtures(tmp.path());
    let plain = stage_public(tmp.path(), NO_XREF_SAMPLE);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let hosts = [("xref_office", &office), ("synthetic", &synthetic), (NO_XREF_SAMPLE, &plain)];
    for (id, (fixture, host)) in (1u64..).zip(hosts) {
        let file = path_str(host);
        let query_id = query_doc_id(file);
        if host == &plain {
            assert_eq!(query_id, file_token(host), "{fixture}: closure-free doc_id is the file token");
        } else {
            assert!(is_v2_doc_id(&query_id), "{fixture}: closure doc_id is not v2: {query_id}");
        }
        // (用例, CLI 参数)：普通 JSON 输出与流式完整输出
        let cli_cases = [
            ("json", vec!["inspect", file, "--json"]),
            ("streaming full", vec!["inspect", file, "--full", "--json"]),
        ];
        for (case, cli_args) in cli_cases {
            let tag = format!("cli {fixture} inspect {case}");
            let cli = cli_json(&cli_args, true);
            assert_eq!(inspect_envelope_doc_id(&tag, &cli), query_id, "{tag}: doc_id != query doc_id");
        }
        let mcp = session.call_tool(id, "cad_inspect", json!({"file": file}));
        let tag = format!("mcp {fixture} inspect");
        assert_eq!(doc_id_string(&tag, &mcp), query_id, "{tag}: doc_id != query doc_id");
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// --fields 只请求一个与 doc_id 无关的键：bbox 走快速投影（投影对象不含 doc_id，由最终写入补上），probe 走序列化后
/// 按请求键保留的路径；两种情形下 CLI 内层 inspect 对象与 MCP 根对象都含请求键、不含未请求的 active_layout，
/// doc_id 仍紧跟 ok 且等于 query 的 doc_id，CLI 包络根同值
#[test]
fn inspect_fields_projection_keeps_doc_id() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let query_id = query_doc_id(file);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    for (id, field) in (1u64..).zip(["bbox", "probe"]) {
        let cli = cli_json(&["inspect", file, "--fields", field, "--json"], true);
        let tag = format!("cli inspect --fields {field}");
        assert_eq!(inspect_envelope_doc_id(&tag, &cli), query_id, "{tag}: doc_id != query doc_id");
        let mcp = session.call_tool(id, "cad_inspect", json!({"file": file, "fields": field}));
        for (transport, resp) in [("cli", &cli["inspect"]), ("mcp", &mcp)] {
            let tag = format!("{transport} inspect --fields {field}");
            assert_eq!(doc_id_string(&tag, resp), query_id, "{tag}: doc_id != query doc_id");
            let obj = resp.as_object().expect("doc_id_string checked an object");
            assert!(obj.contains_key(field), "{tag}: requested field missing");
            assert!(!obj.contains_key("active_layout"), "{tag}: unrequested active_layout kept");
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 极小的 budget_tokens（50）触发 budget 裁剪（budget_pruned 非空）后，CLI 内层 inspect 对象与 MCP 根对象的
/// doc_id 仍紧跟 ok 且等于 query 的 doc_id，CLI 包络根同值
#[test]
fn inspect_budget_keeps_doc_id() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let query_id = query_doc_id(file);
    let cli = cli_json(&["inspect", file, "--budget-tokens", "50", "--json"], true);
    let tag = "cli inspect budget";
    assert_eq!(inspect_envelope_doc_id(tag, &cli), query_id, "{tag}: doc_id != query doc_id");
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mcp = session.call_tool(1, "cad_inspect", json!({"file": file, "budget_tokens": 50}));
    for (transport, resp) in [("cli", &cli["inspect"]), ("mcp", &mcp)] {
        let tag = format!("{transport} inspect budget");
        assert_eq!(doc_id_string(&tag, resp), query_id, "{tag}: doc_id != query doc_id");
        let obj = resp.as_object().expect("doc_id_string checked an object");
        assert!(obj.contains_key("budget_pruned"), "{tag}: response has no budget_pruned");
        assert!(
            resp["budget_pruned"].as_array().is_some_and(|pruned| !pruned.is_empty()),
            "{tag}: budget pruning did not remove anything"
        );
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// --layout all：xref_office 副本（至少 2 个布局）与合成闭包上，CLI 包络根与内层 inspect 对象、MCP 根对象的
/// doc_id 都紧跟 ok（包络根为第一个键）、multi_layout 为 true，取值与同一文件单 layout inspect 的 doc_id 相同
#[test]
fn inspect_layout_all_reports_doc_id() {
    let tmp = hermetic_tempdir();
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mut ids = 1u64..;
    for (fixture, host) in stage_fixtures(tmp.path()) {
        let file = path_str(&host);
        let single_tag = format!("cli {fixture} inspect");
        let single = inspect_envelope_doc_id(&single_tag, &cli_json(&["inspect", file, "--json"], true));
        let mcp_single = session.call_tool(ids.next().expect("request id"), "cad_inspect", json!({"file": file}));
        let tag = format!("mcp {fixture} inspect");
        assert_eq!(doc_id_string(&tag, &mcp_single), single, "{tag}: doc_id differs from CLI");

        let cli = cli_json(&["inspect", file, "--layout", "all", "--json"], true);
        let tag = format!("cli {fixture} inspect all layouts");
        assert_eq!(inspect_envelope_doc_id(&tag, &cli), single, "{tag}: doc_id != single layout doc_id");
        let mcp = session.call_tool(
            ids.next().expect("request id"),
            "cad_inspect",
            json!({"file": file, "layout": "all"}),
        );
        for (transport, resp) in [("cli", &cli["inspect"]), ("mcp", &mcp)] {
            let tag = format!("{transport} {fixture} inspect all layouts");
            assert_eq!(doc_id_string(&tag, resp), single, "{tag}: doc_id != single layout doc_id");
            let obj = resp.as_object().expect("doc_id_string checked an object");
            assert!(obj.contains_key("multi_layout"), "{tag}: response has no multi_layout");
            assert_eq!(resp["multi_layout"], true, "{tag}: not the multi-layout result");
            if fixture == "xref_office" {
                assert!(obj.contains_key("layout_count"), "{tag}: response has no layout_count");
                let count = resp["layout_count"].as_u64();
                assert!(count.is_some_and(|n| n >= 2), "{tag}: layout_count = {count:?}");
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 目录 inspect：临时目录放两张无外参公开样本与一个内容非法的 .dxf，CLI --json（--out）与 MCP cad_inspect（out）的
/// 根对象 doc_id 为 JSON null、紧跟 ok；响应指向的 catalog.json 中每个成员条目都有紧跟 ok 的 doc_id：解析成功的
/// 成员等于测试内独立计算的文件内容 token，解析失败的成员为 null
#[test]
fn inspect_directory_members_carry_doc_id() {
    let tmp = hermetic_tempdir();
    let sheets = stage_catalog_dir(&tmp.path().join("sheets"));
    let dir = path_str(&sheets);
    let cli_out = tmp.path().join("catalog-cli");
    let mcp_out = tmp.path().join("catalog-mcp");
    let cli = cli_json(&["inspect", dir, "--out", path_str(&cli_out), "--json"], true);
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    let mcp = session.call_tool(1, "cad_inspect", json!({"file": dir, "out": path_str(&mcp_out)}));
    let mut expected_names: Vec<&str> = SHEET_SAMPLES.iter().copied().chain([BROKEN_MEMBER]).collect();
    expected_names.sort_unstable();
    for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
        let tag = format!("{transport} inspect directory");
        assert_eq!(doc_id_after_ok(&tag, resp), &Value::Null, "{tag}: root doc_id is not null");
        let root = resp.as_object().expect("doc_id_after_ok checked an object");
        assert!(root.contains_key("catalog_json_path"), "{tag}: response has no catalog_json_path");
        let catalog_path = resp["catalog_json_path"]
            .as_str()
            .unwrap_or_else(|| panic!("{tag}: catalog_json_path is not a string"));
        let catalog = parse_json(&tag, &std::fs::read(catalog_path).expect("read catalog.json"));
        assert!(
            catalog.as_object().is_some_and(|obj| obj.contains_key("entries")),
            "{tag}: catalog.json has no entries"
        );
        let entries = catalog["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("{tag}: catalog.json entries is not an array"));
        let mut names = Vec::new();
        for entry in entries {
            assert!(
                entry.as_object().is_some_and(|obj| obj.contains_key("file_name")),
                "{tag}: entry without file_name: {entry}"
            );
            let name = entry["file_name"].as_str().expect("file_name is a string");
            let member = format!("{tag} member {name}");
            let doc_id = doc_id_after_ok(&member, entry);
            if name == BROKEN_MEMBER {
                assert_eq!(entry["ok"], false, "{member}: invalid drawing parsed");
                assert_eq!(doc_id, &Value::Null, "{member}: failed member doc_id is not null");
            } else {
                assert_eq!(entry["ok"], true, "{member}: sample failed to parse");
                assert_eq!(doc_id, &json!(file_token(&sheets.join(name))), "{member}: doc_id != file token");
            }
            names.push(name);
        }
        names.sort_unstable();
        assert_eq!(names, expected_names, "{tag}: one catalog entry per staged file");
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// inspect 每请求只派生一次文档身份（CADPEEK_VERIFY_CONTENT=1，合成闭包 1 个子图）：CLI 冷请求与同一 MCP 会话的
/// 首次、再次 cad_inspect 都只在构造结果处派生 1 次，写入 doc_id 时槽位优先、不走冷路径，子图解析不超过基线上限；
/// --layout all 取 xref_office 副本（合成闭包只有 1 个布局）：CLI 与 MCP 都只在第一个布局派生，后续布局槽位优先
#[test]
fn inspect_identity_counts() {
    let tmp = hermetic_tempdir();
    let [(_, office), (_, synthetic)] = stage_fixtures(tmp.path());
    let file = path_str(&synthetic);
    let office_file = path_str(&office);

    let summaries = traced_cli(&["inspect", file, "--json"], &tmp.path().join("trace-cli.jsonl"));
    assert_eq!(summaries.len(), 1, "cli inspect: expected exactly one identity.summary");
    let tag = "cli synthetic inspect (cold)";
    let cold = assert_inspect_counts(tag, &summaries[0], "cli");
    assert!(counter(cold, "child_parses") <= INSPECT_CHILD_PARSES, "{tag}: child_parses");

    let trace = tmp.path().join("trace-cli-all.jsonl");
    let args = ["inspect", office_file, "--layout", "all", "--json"];
    let all = parse_json("cli inspect all layouts", &traced_cli_stdout(&args, &trace, &[]));
    let tag = "cli xref_office inspect all layouts";
    inspect_envelope_doc_id(tag, &all);
    assert!(all["inspect"].as_object().is_some_and(|obj| obj.contains_key("layout_count")), "{tag}: no layout_count");
    let count = all["inspect"]["layout_count"].as_u64();
    assert!(count.is_some_and(|n| n >= 2), "{tag}: layout_count = {count:?}");
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 1, "{tag}: expected exactly one identity.summary");
    assert_inspect_counts(tag, &summaries[0], "cli");

    let trace = tmp.path().join("trace-mcp.jsonl");
    let mut session = McpSession::spawn(&trace);
    session.initialize();
    for id in 1..=2 {
        session.call_tool(id, "cad_inspect", json!({"file": file}));
    }
    let all = session.call_tool(3, "cad_inspect", json!({"file": office_file, "layout": "all"}));
    let tag = "mcp xref_office inspect all layouts";
    assert!(all.as_object().is_some_and(|obj| obj.contains_key("layout_count")), "{tag}: no layout_count");
    let count = all["layout_count"].as_u64();
    assert!(count.is_some_and(|n| n >= 2), "{tag}: layout_count = {count:?}");
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 3, "mcp: one identity.summary per tools/call");
    for (data, round) in summaries.iter().zip(["first", "hot"]) {
        let tag = format!("mcp synthetic inspect ({round})");
        let obj = assert_inspect_counts(&tag, data, "mcp");
        assert!(counter(obj, "child_parses") <= INSPECT_CHILD_PARSES, "{tag}: child_parses");
    }
    assert_inspect_counts(tag, &summaries[2], "mcp");
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 不动点：合成闭包上单 layout 与 --layout all、合成子视图网格（frames 以 sub_views_truncated 降级，原因经
/// attach_frames_to_inspect_obj 合并进 degraded_reasons）、以及两张无外参公开样本与一个非法 .dxf 所在目录的
/// MCP cad_inspect 最终响应与 CLI 非流式 --json 最终响应（单文件校验内层 inspect 对象与包络根），各复制一份后以
/// 响应自身的 doc_id 再调用一次 attach_agent_fields，序列化逐字节不变，且 doc_id 紧跟 ok（包络根为第一个键）；
/// 单文件的 doc_id 等于 query 的 doc_id 或无外参图纸的文件内容 token，目录根为 null。CLI 流式完整输出是类型化
/// 结构、不经 attach_agent_fields，不纳入本测试
#[test]
fn inspect_attach_is_final() {
    let tmp = hermetic_tempdir();
    let host = write_r12_closure(&tmp.path().join("synthetic"));
    let file = path_str(&host);
    let grid = write_sub_view_grid(&tmp.path().join("grid"));
    let grid_file = path_str(&grid);
    let sheets = stage_catalog_dir(&tmp.path().join("sheets"));
    let dir = path_str(&sheets);
    let cli_out = tmp.path().join("catalog-cli");
    let mcp_out = tmp.path().join("catalog-mcp");
    let query_id = json!(query_doc_id(file));
    let grid_token = json!(file_token(&grid));
    // (用例, CLI 参数, MCP 参数, 期望的 doc_id)
    let cases = [
        ("single layout", vec!["inspect", file, "--json"], json!({"file": file}), &query_id),
        (
            "all layouts",
            vec!["inspect", file, "--layout", "all", "--json"],
            json!({"file": file, "layout": "all"}),
            &query_id,
        ),
        ("frames degraded", vec!["inspect", grid_file, "--json"], json!({"file": grid_file}), &grid_token),
        (
            "directory",
            vec!["inspect", dir, "--out", path_str(&cli_out), "--json"],
            json!({"file": dir, "out": path_str(&mcp_out)}),
            &Value::Null,
        ),
    ];
    let mut session = McpSession::spawn(&tmp.path().join("trace-mcp.jsonl"));
    session.initialize();
    for (id, (case, cli_args, arguments, expected)) in (1u64..).zip(cases) {
        let cli = cli_json(&cli_args, true);
        let mcp = session.call_tool(id, "cad_inspect", arguments);
        let cli_tag = format!("cli inspect {case}");
        // 目录响应的根对象带 ok；单文件响应是 {inspect, preview} 包络，结果对象是内层 inspect
        let cli_result = if case == "directory" {
            assert_attach_is_final(&cli_tag, &cli);
            &cli
        } else {
            assert_envelope_attach_is_final(&cli_tag, &cli);
            &cli["inspect"]
        };
        assert_attach_is_final(&format!("mcp inspect {case}"), &mcp);
        for (transport, resp) in [("cli", cli_result), ("mcp", &mcp)] {
            let tag = format!("{transport} inspect {case}");
            assert_eq!(&resp["doc_id"], expected, "{tag}: doc_id");
            if case == "frames degraded" {
                let obj = resp.as_object().expect("assert_attach_is_final checked an object");
                assert!(obj.contains_key("degraded_reasons"), "{tag}: response has no degraded_reasons");
                let reasons = resp["degraded_reasons"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{tag}: degraded_reasons is not an array"));
                assert!(
                    reasons.iter().any(|r| r.as_str().is_some_and(|s| s.starts_with("sub_views_truncated("))),
                    "{tag}: frames degradation not merged into degraded_reasons: {reasons:?}"
                );
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}
