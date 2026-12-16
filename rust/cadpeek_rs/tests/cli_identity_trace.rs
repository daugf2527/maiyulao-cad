#![cfg(feature = "cli")]
//! 文档身份计次 trace（identity.summary）—— CLI / MCP 黑盒测试
//! 设置 CADPEEK_TRACE_JSONL 后，每个 CLI 命令与每个 MCP tools/call 恰好输出一条 identity.summary，
//! data 为 12 个固定字段（键序固定）：verb / transport 为字符串，其余 10 个为非负整数。
//! 不断言计数的具体数值（后续去重会降低它们），只断言外参图纸的子图解析与宿主哈希确有计入；
//! 每条 summary 都以 println! 打印，`--nocapture` 运行时即为本地计次基线。
//! 带 trace 的子进程都设置 CADPEEK_VERIFY_CONTENT=1（Linux 上每次读取都做全量哈希，近似 Windows 的计次）。
//! 样本：公开样本 xref_office 三件复制进临时目录（宿主与两个外参同目录，按相对路径解析）；
//! 合成闭包为运行时生成的 R12 DXF（宿主经组码 1 引用同目录 child.dxf，全部 ASCII）。
//! 已知计数口径：字体文件同样经文件版本读取做全量哈希，不在子图读取作用域内，
//! 因此 render 的 host_hashes / hashed_bytes 含字体文件。
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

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

/// 测试临时目录：根部放一个空的 .git 目录，作为 .maiyulao-context.toml 向上查找的边界，
/// 避免系统临时目录的祖先目录里的规则包改写测试结果
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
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
    let mut child = r12_header() + &dxf(&["0", "SECTION", "2", "ENTITIES"]);
    for y in ["0", "10", "20"] {
        child += &dxf(&[
            "0", "LINE", "8", "0", "10", "0", "20", y, "30", "0", "11", "100", "21", y, "31", "0",
        ]);
    }
    child += &dxf(&["0", "ENDSEC", "0", "EOF"]);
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

/// 读取 trace 文件（每行必须是 JSON），只取 node == "identity.summary" 的记录，返回其 data
fn read_summaries(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read trace {}: {e}", path.display()));
    text.lines()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|e| panic!("trace line is not JSON ({e}): {line}"))
        })
        .filter(|rec| rec["node"] == "identity.summary")
        .map(|mut rec| {
            assert!(
                rec.get("data").is_some_and(Value::is_object),
                "identity.summary record without a data object: {rec}"
            );
            rec["data"].take()
        })
        .collect()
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

/// 带 trace 运行一次 CLI，断言成功退出，返回该 trace 文件中的全部 identity.summary
fn traced_cli(args: &[&str], trace: &Path) -> Vec<Value> {
    let out = hermetic_cmd()
        .args(args)
        .env("CADPEEK_TRACE_JSONL", trace)
        .env("CADPEEK_VERIFY_CONTENT", "1")
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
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
        let mut child = hermetic_cmd()
            .arg("mcp")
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

    /// tools/call：断言 isError == false
    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        assert_eq!(
            resp["result"]["isError"], false,
            "{name} failed: text={} error={}",
            resp["result"]["content"][0]["text"], resp["error"]
        );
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

/// 外参子图确有计入：除 diff 外的 5 个读动词在两个样本上 child_parses ≥ 1 且 host_hashes ≥ 1
/// （diff 当前不派生文档身份，只校验字段齐全，已由 cli_matrix 完成）
#[test]
fn trace_counts_cover_xref_children() {
    let tmp = hermetic_tempdir();
    let mut checked = 0;
    for (fixture, verb, data) in cli_matrix(tmp.path()) {
        if verb == "diff" {
            continue;
        }
        let tag = format!("cli {fixture} {verb}");
        let child_parses = data["child_parses"].as_u64();
        let host_hashes = data["host_hashes"].as_u64();
        assert!(child_parses.is_some_and(|n| n >= 1), "{tag}: child_parses = {child_parses:?}");
        assert!(host_hashes.is_some_and(|n| n >= 1), "{tag}: host_hashes = {host_hashes:?}");
        checked += 1;
    }
    assert_eq!(checked, 2 * (VERBS.len() - 1), "every non-diff verb on both fixtures");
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
