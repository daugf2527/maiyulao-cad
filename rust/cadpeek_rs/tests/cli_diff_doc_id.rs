#![cfg(feature = "cli")]
//! diff 响应的顶层 doc_id —— CLI / MCP 黑盒测试
//! diff 的 doc_id 是 file_b 的文档身份（file_a 的身份不计算、不输出）：紧跟 ok，与同一图纸 query 的
//! doc_id 相同，CLI 与 MCP 一致，闭包整体复制到别的目录后不变；最终响应再执行一次 attach 不变
//! （只覆盖 doc_id 与 degraded_hints，见 assert_attach_is_final）。
//! 为求 file_b 的闭包身份解析的外参子图只用于收集依赖、随即丢弃，不并入被比较的图纸，
//! 因此子图存在与被删除两种情况下，去掉 doc_id 后的 diff 结果逐字节相同。
//! 计次（CADPEEK_TRACE_JSONL 的 identity.summary）：每个 diff 请求只派生 1 次身份、不走冷路径，
//! 子图解析次数不超过 file_b 的子图数；file_a 的子图不解析。
//! 样本全部在带 .git 边界的临时目录内运行时生成：合成 R12 闭包（host.dxf 经组码 1 引用同目录
//! child.dxf）与一张无外参的 other.dxf，全部 ASCII。子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，
//! 不使用 --context / --save-context。
//! diff 缺 file_a 或 file_b 时消息都为 `FileNotFound: <path>`，不带系统错误文本，error_code 相同
//! （FILE_NOT_FOUND）；两者都缺时报 file_a。
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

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

/// 测试临时目录：根部放一个空的 .git 目录，作为 .maiyulao-context.toml 向上查找的边界，
/// 避免系统临时目录的祖先目录里的规则包改写测试结果
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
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

/// 无外参的 R12 图纸 other.dxf：两条 LINE，其中一条与 host.dxf 自身的 LINE 相同。返回其路径
fn write_other(dir: &Path) -> PathBuf {
    let mut other = r12_header() + dxf(&["0", "SECTION", "2", "ENTITIES"]).as_str();
    for (x0, y0, x1, y1) in [("0", "0", "10", "10"), ("0", "40", "100", "40")] {
        other.push_str(&dxf(&[
            "0", "LINE", "8", "0", "10", x0, "20", y0, "30", "0", "11", x1, "21", y1, "31", "0",
        ]));
    }
    other.push_str(&dxf(&["0", "ENDSEC", "0", "EOF"]));
    std::fs::write(dir.join("other.dxf"), other).expect("write other.dxf");
    dir.join("other.dxf")
}

/// 在 dir 中生成合成闭包与 other.dxf，返回 (other, host)
fn stage(dir: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(dir).expect("create fixture dir");
    (write_other(dir), write_r12_closure(dir))
}

/// 文件内容 token：xxh3-128 的 32 位小写十六进制 + "-" + 字节数（无外参图纸的 doc_id）
fn file_token(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read fixture");
    format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len())
}

/// 有外参闭包的 doc_id 形如 `v2:` + 32 位小写十六进制
fn is_v2_doc_id(id: &str) -> bool {
    id.strip_prefix("v2:").is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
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

/// 读取 trace 文件（每行必须是 JSON）中全部 identity.summary 记录的 data（必须是对象）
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

/// 带 trace 运行一次 CLI（CADPEEK_VERIFY_CONTENT=1：每次读取版本都做全量哈希），断言成功退出，
/// 返回该 trace 文件中的全部 identity.summary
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

/// summary 中一个计数字段的值（先确认键存在且为非负整数）
fn counter(tag: &str, obj: &Map<String, Value>, field: &str) -> u64 {
    assert!(obj.contains_key(field), "{tag}: summary has no {field}");
    obj[field]
        .as_u64()
        .unwrap_or_else(|| panic!("{tag}: {field} is not a non-negative integer: {}", obj[field]))
}

/// 单次派生判据：verb 为 diff、transport 为给定值；identity_computes == 1（只派生 file_b）、
/// identity_cold_paths == 0、child_parses ≤ file_b 的子图数。summary 以 println! 打印
/// （`--nocapture` 运行时即为本地计次基线）
fn assert_single_derivation(tag: &str, data: &Value, transport: &str, file_b_children: u64) {
    let obj = data
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: summary data is not an object: {data}"));
    println!("identity.summary {tag}: {data}");
    for (key, expected) in [("verb", "diff"), ("transport", transport)] {
        assert!(obj.contains_key(key), "{tag}: summary has no {key}");
        assert_eq!(obj[key], expected, "{tag}: {key}");
    }
    assert_eq!(counter(tag, obj, "identity_computes"), 1, "{tag}: identity_computes");
    assert_eq!(counter(tag, obj, "identity_cold_paths"), 0, "{tag}: identity_cold_paths");
    let child_parses = counter(tag, obj, "child_parses");
    assert!(
        child_parses <= file_b_children,
        "{tag}: child_parses = {child_parses} > {file_b_children} XREF children of file_b"
    );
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

/// 复制最终响应，以响应自身的 doc_id 再调用一次 attach_agent_fields：序列化结果逐字节不变，且 doc_id 紧跟 ok。
/// 再调用一次只会改写 doc_id 与 degraded_hints，因此这项检查只证明 doc_id 在最终位置、degraded_hints
/// 等于按最终 degraded_reasons 重建的结果；attach 之后对其他键的增删、重排或改值发现不了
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

/// 确认 doc_id 紧跟 ok 后将其删除（shift_remove 保持其余键序），返回其字符串值
fn take_doc_id(tag: &str, resp: &mut Value) -> String {
    doc_id_after_ok(tag, resp);
    let obj = resp.as_object_mut().expect("response is an object");
    match obj.shift_remove("doc_id") {
        Some(Value::String(id)) => id,
        other => panic!("{tag}: doc_id is not a string: {other:?}"),
    }
}

/// 序列化后把临时目录（JSON 转义形式）替换为 <tmp>，输出中的临时路径不参与比较
fn masked(resp: &Value, root: &Path) -> String {
    let root = serde_json::to_string(path_str(root)).expect("serialize temp root");
    let root = root.trim_matches('"');
    serde_json::to_string(resp).expect("serialize response").replace(root, "<tmp>")
}

/// `maiyulao-cad mcp` 子进程：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}

impl McpSession {
    /// trace 为 Some 时设置 CADPEEK_TRACE_JSONL 与 CADPEEK_VERIFY_CONTENT=1
    fn spawn(trace: Option<&Path>) -> Self {
        let mut cmd = hermetic_cmd();
        cmd.arg("mcp");
        if let Some(trace) = trace {
            cmd.env("CADPEEK_TRACE_JSONL", trace).env("CADPEEK_VERIFY_CONTENT", "1");
        }
        let mut child = cmd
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

    /// 一次只发一个请求：写一行纯 JSON，再读取输出直到出现同一 id 的响应（跳过不带该 id 的行，如通知）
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
                "clientInfo": {"name": "cli_diff_doc_id", "version": "0"}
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
        serde_json::from_str(text)
            .unwrap_or_else(|e| panic!("{name}: content[0].text is not JSON ({e}): {text}"))
    }

    /// tools/call：不断言 isError，返回响应的 result 对象（断言消息不输出响应，其中可能有临时路径）
    fn call_tool_result(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let mut resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        let obj = resp.as_object_mut().expect("MCP response is an object");
        assert!(obj.contains_key("result"), "{name}: MCP response has no result");
        obj.shift_remove("result").expect("result is present")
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

/// diff 的 doc_id 是 file_b 的身份：file_b 为外参闭包时等于同一图纸 query 的 doc_id（`v2:` 形式），
/// file_b 以含 `.` 路径段的非规范拼写传入时也是同一个值（身份按调用方传入的原始路径串登记与读取）；
/// file_b 无外参时等于测试内独立计算的文件内容 token（此时 file_a 是外参闭包，其身份不输出）
#[test]
fn diff_doc_id_is_file_b_identity() {
    let tmp = hermetic_tempdir();
    let (other, host) = stage(tmp.path());
    let (o, h) = (path_str(&other), path_str(&host));
    let query_id = doc_id_string("cli query host", &cli_json(&["query", h, "--limit", "1", "--json"]));
    assert!(is_v2_doc_id(&query_id), "closure doc_id is not v2: {query_id}");

    let forward = cli_json(&["diff", o, h, "--json"]);
    assert_eq!(doc_id_string("cli diff other host", &forward), query_id, "diff doc_id != query doc_id of file_b");
    let spelled = tmp.path().join(".").join("host.dxf");
    let forward = cli_json(&["diff", o, path_str(&spelled), "--json"]);
    assert_eq!(doc_id_string("cli diff other ./host", &forward), query_id, "non-canonical file_b spelling");
    let reverse = cli_json(&["diff", h, o, "--json"]);
    assert_eq!(doc_id_string("cli diff host other", &reverse), file_token(&other), "diff doc_id != file token of file_b");
}

/// doc_id 紧跟 ok；同一对图纸经 CLI 与 MCP cad_diff 得到同一个 doc_id（两个方向各比一次）
#[test]
fn diff_doc_id_follows_ok_cli_and_mcp_agree() {
    let tmp = hermetic_tempdir();
    let (other, host) = stage(tmp.path());
    let (o, h) = (path_str(&other), path_str(&host));
    let mut session = McpSession::spawn(None);
    session.initialize();
    for (id, (case, a, b)) in (1u64..).zip([("diff other host", o, h), ("diff host other", h, o)]) {
        let cli = doc_id_string(&format!("cli {case}"), &cli_json(&["diff", a, b, "--json"]));
        let mcp = session.call_tool(id, "cad_diff", json!({"file_a": a, "file_b": b}));
        assert_eq!(doc_id_string(&format!("mcp {case}"), &mcp), cli, "{case}: MCP doc_id differs from CLI");
    }
}

/// 闭包整体复制到两个深度不同的目录：两处 diff 的 doc_id 相等（闭包身份只取相对宿主的路径）
#[test]
fn diff_closure_doc_id_relocation_invariant() {
    let tmp = hermetic_tempdir();
    let shallow = tmp.path().join("shallow");
    let (other, host) = stage(&shallow);
    let deep = tmp.path().join("deep").join("level2").join("level3");
    std::fs::create_dir_all(&deep).expect("create deep dir");
    for name in ["host.dxf", "child.dxf", "other.dxf"] {
        std::fs::copy(shallow.join(name), deep.join(name)).unwrap_or_else(|e| panic!("copy {name}: {e}"));
    }
    let near = cli_json(&["diff", path_str(&other), path_str(&host), "--json"]);
    let near = doc_id_string("cli diff shallow", &near);
    assert!(is_v2_doc_id(&near), "closure doc_id is not v2: {near}");
    let far = cli_json(&["diff", path_str(&deep.join("other.dxf")), path_str(&deep.join("host.dxf")), "--json"]);
    assert_eq!(doc_id_string("cli diff deep", &far), near, "closure doc_id changed after relocation");
}

/// 外参子图只用于收集依赖、不并入被比较的图纸：同一 diff 在 child.dxf 存在与被删除两种情况下，
/// 去掉 doc_id 后的 JSON（临时目录掩码后）逐字节相同；doc_id 本身随闭包变化
#[test]
fn diff_does_not_merge_xref_children() {
    let tmp = hermetic_tempdir();
    let (other, host) = stage(tmp.path());
    let args = ["diff", path_str(&other), path_str(&host), "--json"];
    let mut with_child = cli_json(&args);
    std::fs::remove_file(tmp.path().join("child.dxf")).expect("delete child.dxf");
    let mut without_child = cli_json(&args);
    let id_with = take_doc_id("child present", &mut with_child);
    let id_without = take_doc_id("child deleted", &mut without_child);
    assert_ne!(id_with, id_without, "deleting the XREF child must change the doc_id of file_b");
    assert_eq!(
        masked(&with_child, tmp.path()),
        masked(&without_child, tmp.path()),
        "the diff result depends on the XREF child of file_b"
    );
}

/// 计次（CADPEEK_VERIFY_CONTENT=1）：CLI 与 MCP 的 diff 每请求只派生 1 次文档身份（只派生 file_b）、
/// 不走冷路径，子图解析次数不超过 file_b 的子图数。`diff other.dxf host.dxf` 的 file_b 含 1 个子图
/// （为求闭包身份新增的子图解析，此前 diff 不解析子图）；反向 `diff host.dxf other.dxf` 的 file_b
/// 无外参，子图解析为 0，即 file_a 的子图不解析
#[test]
fn diff_identity_counts() {
    let tmp = hermetic_tempdir();
    let (other, host) = stage(tmp.path());
    let (o, h) = (path_str(&other), path_str(&host));
    // (用例, file_a, file_b, file_b 的子图数)
    let cases = [("diff other host", o, h, 1), ("diff host other", h, o, 0)];
    for (n, (case, a, b, children)) in cases.into_iter().enumerate() {
        let trace = tmp.path().join(format!("trace-cli-{n}.jsonl"));
        let summaries = traced_cli(&["diff", a, b, "--json"], &trace);
        assert_eq!(summaries.len(), 1, "cli {case}: expected exactly one identity.summary: {summaries:?}");
        assert_single_derivation(&format!("cli {case}"), &summaries[0], "cli", children);
    }

    let trace = tmp.path().join("trace-mcp.jsonl");
    let mut session = McpSession::spawn(Some(&trace));
    session.initialize();
    for (n, (case, a, b, children)) in cases.into_iter().enumerate() {
        let id = u64::try_from(n).expect("request index") + 1;
        session.call_tool(id, "cad_diff", json!({"file_a": a, "file_b": b}));
        // summary 在 tools/call 响应写出之前落盘，收到响应后读取 trace 文件不存在竞态
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), n + 1, "mcp {case}: one identity.summary per tools/call: {summaries:?}");
        assert_single_derivation(&format!("mcp {case}"), &summaries[n], "mcp", children);
    }
}

/// 不动点：CLI `diff --json` 与 MCP cad_diff 的最终响应（两个方向，另含 with_axes 一例）各复制一份，
/// 以响应自身的 doc_id 再调用一次 attach_agent_fields，序列化逐字节不变，且 doc_id 紧跟 ok
#[test]
fn diff_attach_is_final() {
    let tmp = hermetic_tempdir();
    let (other, host) = stage(tmp.path());
    let (o, h) = (path_str(&other), path_str(&host));
    // (用例, CLI 参数, MCP 参数)
    let cases: [(&str, Vec<&str>, Value); 3] = [
        ("diff other host", vec!["diff", o, h, "--json"], json!({"file_a": o, "file_b": h})),
        ("diff host other", vec!["diff", h, o, "--json"], json!({"file_a": h, "file_b": o})),
        (
            "diff other host with_axes",
            vec!["diff", o, h, "--with-axes", "--json"],
            json!({"file_a": o, "file_b": h, "with_axes": true}),
        ),
    ];
    let mut session = McpSession::spawn(None);
    session.initialize();
    for (id, (case, cli_args, arguments)) in (1u64..).zip(&cases) {
        let cli = cli_json(cli_args);
        let mcp = session.call_tool(id, "cad_diff", arguments.clone());
        for (transport, resp) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} {case}");
            assert_attach_is_final(&tag, resp);
            assert!(resp["doc_id"].is_string(), "{tag}: doc_id is not a string");
            if case.ends_with("with_axes") {
                // with_axes 的增强在写入 doc_id 之前完成
                assert!(
                    resp.as_object().is_some_and(|obj| obj.contains_key("axis_grid_summary")),
                    "{tag}: with_axes enrichment missing"
                );
            }
        }
    }
}

/// 运行 CLI，断言非成功退出，返回 stdout 中解析后的 `--json` 错误包络（断言消息不输出参数，其中有临时路径）
fn cli_error_json(tag: &str, args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(!out.status.success(), "{tag}: expected a failing exit status");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{tag}: stdout is not JSON: {e}"))
}

/// 错误体为 ok false、error_code FILE_NOT_FOUND，message 逐字为 `FileNotFound: <reported>`（比较前临时目录以 <tmp> 占位）
fn assert_file_not_found(tag: &str, body: &Value, reported: &str, root: &Path) {
    let obj = body.as_object().unwrap_or_else(|| panic!("{tag}: error body is not an object"));
    for key in ["ok", "error_code", "message"] {
        assert!(obj.contains_key(key), "{tag}: error body has no {key}");
    }
    assert_eq!(obj["ok"], false, "{tag}: ok");
    assert_eq!(obj["error_code"], "FILE_NOT_FOUND", "{tag}: error_code");
    assert_eq!(
        masked(&obj["message"], root),
        masked(&json!(format!("FileNotFound: {reported}")), root),
        "{tag}: message"
    );
}

/// 缺文件对称：diff 缺 file_b、缺 file_a、两者都缺时，CLI `diff --json` 的错误包络与 MCP cad_diff 的 isError
/// 结果都是 error_code FILE_NOT_FOUND，message 逐字为 `FileNotFound: <path>`，不带系统错误文本；两者都缺时报 file_a
#[test]
fn diff_missing_file_reports_path_without_os_text() {
    let tmp = hermetic_tempdir();
    let (other, host) = stage(tmp.path());
    let (missing, missing2) = (tmp.path().join("missing.dxf"), tmp.path().join("missing2.dxf"));
    let (o, h, m, m2) = (path_str(&other), path_str(&host), path_str(&missing), path_str(&missing2));
    // (用例, file_a, file_b, 报告的缺失文件)
    let cases = [
        ("file_b missing", o, m, m),
        ("file_a missing", m, h, m),
        ("both missing", m, m2, m),
    ];
    let mut session = McpSession::spawn(None);
    session.initialize();
    for (id, (case, a, b, reported)) in (1u64..).zip(cases) {
        let tag = format!("cli {case}");
        let cli = cli_error_json(&tag, &["diff", a, b, "--json"]);
        assert_file_not_found(&tag, &cli, reported, tmp.path());

        let tag = format!("mcp {case}");
        let result = session.call_tool_result(id, "cad_diff", json!({"file_a": a, "file_b": b}));
        let obj = result.as_object().unwrap_or_else(|| panic!("{tag}: result is not an object"));
        assert!(obj.contains_key("isError"), "{tag}: result has no isError");
        assert_eq!(obj["isError"], true, "{tag}: isError");
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{tag}: content[0].text is not a string"));
        let body: Value =
            serde_json::from_str(text).unwrap_or_else(|e| panic!("{tag}: content[0].text is not JSON: {e}"));
        assert_file_not_found(&tag, &body, reported, tmp.path());
    }
}
