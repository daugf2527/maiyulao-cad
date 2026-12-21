#![cfg(feature = "cli")]
//! 降级提示 degraded_hints —— CLI / MCP 黑盒测试
//! 6 个读动词（inspect / query / measure / render / audit / diff）的结果中，degraded_hints 按下标与
//! degraded_reasons 一一对应并紧跟其后：reason_code 等于 cad_plugin_api 注册表 classify(原因串) 的码且不是
//! unclassified，message 为该码的注册表静态文本（不含路径分隔符），suggested_call 为 null，条目键序固定；
//! 没有 degraded_reasons 的对象不带 degraded_hints。检查范围：结果根对象、CLI {inspect, preview} 包络中的
//! 内层 inspect 对象，以及二者 layouts_data / layouts_inspected 的每个条目（更深的子对象不检查）。
//! 同一用例 CLI 与 MCP（core profile、协议 2024-11-05）的 degraded_hints 相等。
//! 合成样本在临时目录内生成（R12 DXF，全部 ASCII）：blocked/host.dxf 的外参指向 ../outside/child.dxf
//! （文件存在，但位于宿主目录之外，被默认外参沙箱拦截），missing/host.dxf 的外参指向不存在的
//! missing_child.dxf；render 另以不存在的 ctb 文件触发 ctb_unreadable。公开样本复制进临时目录后只校验
//! 不变量（不要求非空）。
//! 不使用 --context / --save-context；原因串可能内嵌临时目录路径，断言消息只输出原因串 '(' 之前的部分，
//! CLI 与 MCP 的错误文本以 <tmp> 占位临时目录后再输出。
use cad_plugin_api::reason_codes::{classify, ReasonCode, ALL, REASON_CODES_VERSION};
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 6 个读动词（CLI 子命令名 = MCP 工具名去掉 cad_ 前缀）
const VERBS: [&str; 6] = ["inspect", "query", "measure", "render", "audit", "diff"];

/// 逐布局容器：其条目各自携带 degraded_reasons
const CONTAINERS: [&str; 2] = ["layouts_data", "layouts_inspected"];

/// 无外参的公开样本
const PUBLIC_SAMPLES: [&str; 3] = ["title_block-iso.dwg", "lineweights.dwg", "map-of-uae.dwg"];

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

/// 把文本中嵌入的临时目录绝对路径替换为 <tmp>（按 JSON 转义后的形式与原样各替换一次）
fn mask_tmp(text: &str, tmp: &Path) -> String {
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
        .replace(path_str(tmp), "<tmp>")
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

/// 合成 R12 宿主 dir/host.dxf：块 CHILD 为外参（70 = 4），经组码 1 引用 xref；
/// ENTITIES 中插入一次 CHILD，另有一条 LINE 与一个 TEXT "A"。返回宿主路径
fn write_host(dir: &Path, xref: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create host dir");
    let host = [
        r12_header(),
        dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10", "0",
            "20", "0", "30", "0", "3", "CHILD", "1", xref, "0", "ENDBLK", "8", "0", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0", "20",
            "0", "30", "0", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11", "10", "21",
            "10", "31", "0", "0", "TEXT", "8", "0", "10", "1", "20", "1", "30", "0", "40", "1", "1",
            "A", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    let path = dir.join("host.dxf");
    std::fs::write(&path, host).expect("write host.dxf");
    path
}

/// 与 write_host 同构但文件名可指定：循环外参对需要两个互相引用的宿主
fn write_named_host(dir: &Path, file_name: &str, xref: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create host dir");
    let host = [
        r12_header(),
        dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10", "0",
            "20", "0", "30", "0", "3", "CHILD", "1", xref, "0", "ENDBLK", "8", "0", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0", "20",
            "0", "30", "0", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11", "10", "21",
            "10", "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    let path = dir.join(file_name);
    std::fs::write(&path, host).expect("write named host");
    path
}

/// (样本名, 宿主路径)：blocked 宿主的外参 ../outside/child.dxf 存在但在宿主目录之外（被默认外参沙箱拦截），
/// missing 宿主的外参 missing_child.dxf 不存在
fn stage_synthetic(tmp: &Path) -> [(&'static str, PathBuf); 2] {
    let outside = tmp.join("outside");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    let child = r12_header()
        + dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0",
            "11", "5", "21", "5", "31", "0", "0", "ENDSEC", "0", "EOF",
        ])
        .as_str();
    std::fs::write(outside.join("child.dxf"), child).expect("write outside/child.dxf");
    [
        ("blocked", write_host(&tmp.join("blocked"), "../outside/child.dxf")),
        ("missing", write_host(&tmp.join("missing"), "missing_child.dxf")),
    ]
}

/// 公开样本整体复制进临时目录：3 个无外参样本，以及 xref_office 三件（同目录，外参按相对路径解析）；
/// 返回 (样本名, 宿主路径)
fn stage_public(tmp: &Path) -> Vec<(String, PathBuf)> {
    let mut samples: Vec<(String, PathBuf)> = PUBLIC_SAMPLES
        .iter()
        .map(|name| {
            let dst = tmp.join(name);
            std::fs::copy(public_fixture(name), &dst).unwrap_or_else(|e| panic!("stage {name}: {e}"));
            ((*name).to_owned(), dst)
        })
        .collect();
    let dir = tmp.join("xref_office");
    std::fs::create_dir_all(&dir).expect("create xref_office dir");
    for name in XREF_OFFICE {
        let rel = format!("xref_office/{name}");
        std::fs::copy(public_fixture(&rel), dir.join(name))
            .unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    }
    samples.push(("xref_office".to_owned(), dir.join(XREF_OFFICE[0])));
    samples
}

/// 读动词的 CLI 参数：render 输出到 out（临时目录内的 JPG），diff 为宿主自比较
fn cli_args<'a>(verb: &'a str, file: &'a str, out: &'a str) -> Vec<&'a str> {
    match verb {
        "render" => vec!["render", file, "-o", out, "--json"],
        "diff" => vec!["diff", file, file, "--json"],
        _ => vec![verb, file, "--json"],
    }
}

/// 同一用例的 MCP 参数：cad_render 输出到 out，cad_diff 为宿主自比较
fn mcp_args(verb: &str, file: &str, out: &str) -> Value {
    match verb {
        "render" => json!({"file": file, "out": out}),
        "diff" => json!({"file_a": file, "file_b": file}),
        _ => json!({"file": file}),
    }
}

/// 运行 CLI 并断言成功退出，stdout 解析为 JSON（失败时 stderr 以 <tmp> 占位后输出）
fn cli_json(tag: &str, args: &[&str], tmp: &Path) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "{tag}: CLI failed with {:?}: {}",
        out.status.code(),
        mask_tmp(&String::from_utf8_lossy(&out.stderr), tmp)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}"))
}

/// `maiyulao-cad mcp --profile core` 子进程：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc；
/// 一次只发一个请求，下一行响应的 id 必须与之相同
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
    tmp: PathBuf,
}

impl McpSession {
    fn spawn(tmp: &Path) -> Self {
        // 输出写在临时目录而图纸来自 fixtures，用 --workspace 放行该临时目录
        let mut child = hermetic_cmd()
            .args(["mcp", "--profile", "core", "--workspace"])
            .arg(tmp)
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
            tmp: tmp.to_path_buf(),
        }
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
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("MCP output line is not JSON: {e}"))
    }

    /// 发送一行纯 JSON 请求并读取响应，响应 id 必须与请求一致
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
                "clientInfo": {"name": "cli_degraded_hints", "version": "0"}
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
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or_else(|| {
            panic!("{name}: no content[0].text: {}", mask_tmp(&resp.to_string(), &self.tmp))
        });
        assert_eq!(resp["result"]["isError"], false, "{name} failed: {}", mask_tmp(text, &self.tmp));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{name}: content[0].text is not JSON: {e}"))
    }

    /// 关闭 stdin（EOF）→ 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 且没有多余输出行
    fn finish(mut self) {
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
        let mut extra = 0usize;
        loop {
            match self.lines.recv_timeout(LIVENESS) {
                Ok(_) => extra += 1,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("MCP stdout still open {LIVENESS:?} after exit (存活性检查，非性能断言)")
                }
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

/// 测试中途 panic 时也回收 MCP 子进程（不留僵尸 / 后台进程）。drop 中不能再 panic，故忽略结果；
/// finish() 之后子进程已回收，此时 kill / wait 均为无操作
impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 原因串在第一个 '(' 之前的部分（括号内的参数可能含临时目录路径，不进入断言消息）
fn stem(reason: &str) -> &str {
    reason.split('(').next().unwrap_or_default()
}

/// 校验一个对象：有 degraded_reasons 时 degraded_hints 紧跟其后、等长，逐条键序恰为
/// reason_code, message, suggested_call，reason_code == classify(原因) 且不是 unclassified，
/// message 为该码的注册表静态文本且不含路径分隔符，suggested_call 为 null；
/// 没有 degraded_reasons 时不得有 degraded_hints。返回检查过的原因条数
fn check_object(tag: &str, obj: &Map<String, Value>) -> usize {
    if !obj.contains_key("degraded_reasons") {
        assert!(!obj.contains_key("degraded_hints"), "{tag}: degraded_hints without degraded_reasons");
        return 0;
    }
    assert!(obj.contains_key("degraded_hints"), "{tag}: degraded_reasons without degraded_hints");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let at = keys
        .iter()
        .position(|k| *k == "degraded_reasons")
        .expect("contains_key checked degraded_reasons");
    assert_eq!(
        keys.get(at + 1),
        Some(&"degraded_hints"),
        "{tag}: degraded_hints does not directly follow degraded_reasons"
    );
    let reasons = obj["degraded_reasons"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: degraded_reasons is not an array"));
    let hints = obj["degraded_hints"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: degraded_hints is not an array"));
    assert_eq!(hints.len(), reasons.len(), "{tag}: one hint per reason");
    for (i, (reason, hint)) in reasons.iter().zip(hints).enumerate() {
        let reason = reason
            .as_str()
            .unwrap_or_else(|| panic!("{tag}: degraded_reasons[{i}] is not a string"));
        let code = classify(reason);
        assert_ne!(
            code,
            ReasonCode::Unclassified,
            "{tag}: degraded_reasons[{i}] ({}) is not in the reason code registry",
            stem(reason)
        );
        let hint = hint
            .as_object()
            .unwrap_or_else(|| panic!("{tag}: degraded_hints[{i}] is not an object"));
        let hint_keys: Vec<&str> = hint.keys().map(String::as_str).collect();
        assert_eq!(hint_keys, ["reason_code", "message", "suggested_call"], "{tag}: degraded_hints[{i}] keys");
        assert_eq!(hint["reason_code"], code.as_str(), "{tag}: degraded_hints[{i}].reason_code");
        assert_eq!(hint["message"], code.message(), "{tag}: degraded_hints[{i}].message");
        let message = hint["message"].as_str().expect("message equals a registry string");
        assert!(
            !message.contains('/') && !message.contains('\\') && !message.contains(":\\"),
            "{tag}: degraded_hints[{i}].message names a path"
        );
        assert!(hint["suggested_call"].is_null(), "{tag}: degraded_hints[{i}].suggested_call is not null");
    }
    reasons.len()
}

/// 结果中要检查的对象：根对象；CLI {inspect, preview} 包络（根无 ok）另加内层 inspect 对象；
/// 以及二者 layouts_data / layouts_inspected 的每个条目
fn carriers<'a>(tag: &str, v: &'a Value) -> Vec<(String, &'a Map<String, Value>)> {
    let root = v
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: result is not an object"));
    let mut tops = vec![(tag.to_owned(), root)];
    if !root.contains_key("ok") {
        let inner = root
            .get("inspect")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{tag}: result has neither ok nor an inspect object"));
        tops.push((format!("{tag} .inspect"), inner));
    }
    let mut out = Vec::new();
    for (top_tag, top) in tops {
        for container in CONTAINERS {
            let Some(entries) = top.get(container) else {
                continue;
            };
            let entries = entries
                .as_array()
                .unwrap_or_else(|| panic!("{top_tag}: {container} is not an array"));
            for (i, entry) in entries.iter().enumerate() {
                let entry = entry
                    .as_object()
                    .unwrap_or_else(|| panic!("{top_tag}: {container}[{i}] is not an object"));
                out.push((format!("{top_tag} .{container}[{i}]"), entry));
            }
        }
        out.push((top_tag, top));
    }
    out
}

/// 对 carriers 中每个对象执行 check_object，返回检查过的原因总条数
fn check_hints(tag: &str, v: &Value) -> usize {
    carriers(tag, v)
        .into_iter()
        .map(|(t, obj)| check_object(&t, obj))
        .sum()
}

/// 结果对象：CLI inspect 包络取内层 inspect 对象，其余为根对象
fn result_object(v: &Value) -> &Value {
    if v.get("ok").is_some() {
        v
    } else {
        &v["inspect"]
    }
}

/// CLI 与 MCP 对比用：结果对象及其 layouts_data / layouts_inspected 条目的 degraded_hints（缺键为 None）
fn hint_arrays(v: &Value) -> Vec<Option<&Value>> {
    let result = result_object(v);
    let mut out = vec![result.get("degraded_hints")];
    for container in CONTAINERS {
        if let Some(entries) = result.get(container).and_then(Value::as_array) {
            out.extend(entries.iter().map(|e| e.get("degraded_hints")));
        }
    }
    out
}

/// 结果对象及其逐布局条目中全部提示的 reason_code
fn hint_codes(v: &Value) -> Vec<&str> {
    hint_arrays(v)
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|h| h.get("reason_code").and_then(Value::as_str))
        .collect()
}

/// blocked 与 missing 两个合成宿主上，6 个动词在 CLI 与 MCP 各跑一次，另加 render 的 ctb 用例：
/// 每个结果满足 check_hints 不变量，同一用例 CLI 与 MCP 的 degraded_hints 相等；每个动词两侧合计
/// 检查到的原因 ≥ 1（非空前置）；blocked 产生 xref_blocked_by_sandbox、missing 产生 missing_xrefs、
/// 不可读 ctb 产生 ctb_unreadable（样本确实触发了所述原因）
#[test]
fn degraded_hints_mirror_reasons_for_six_verbs() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let hosts = stage_synthetic(root);
    let mut session = McpSession::spawn(root);
    session.initialize();
    let mut checked = [0usize; VERBS.len()];
    let mut id = 0u64;
    for ((name, host), trigger) in hosts.iter().zip(["xref_blocked_by_sandbox", "missing_xrefs"]) {
        let file = path_str(host);
        let mut host_codes: Vec<String> = Vec::new();
        for (slot, verb) in checked.iter_mut().zip(VERBS) {
            let tag = format!("{name} {verb}");
            let cli_out = root.join(format!("{name}-{verb}-cli.jpg"));
            let mcp_out = root.join(format!("{name}-{verb}-mcp.jpg"));
            let cli = cli_json(&format!("cli {tag}"), &cli_args(verb, file, path_str(&cli_out)), root);
            id += 1;
            let mcp = session.call_tool(id, &format!("cad_{verb}"), mcp_args(verb, file, path_str(&mcp_out)));
            *slot += check_hints(&format!("cli {tag}"), &cli) + check_hints(&format!("mcp {tag}"), &mcp);
            assert_eq!(hint_arrays(&cli), hint_arrays(&mcp), "{tag}: CLI and MCP degraded_hints differ");
            host_codes.extend(hint_codes(&cli).into_iter().map(str::to_owned));
        }
        assert!(host_codes.iter().any(|c| c == trigger), "{name}: no {trigger} hint from any verb");
    }

    // render 的 ctb 指向不存在的文件：原因串内嵌该路径，提示只给码与静态文本
    let (_, blocked) = &hosts[0];
    let file = path_str(blocked);
    let ctb = root.join("nope.ctb");
    let cli_out = root.join("ctb-cli.jpg");
    let mcp_out = root.join("ctb-mcp.jpg");
    let cli = cli_json(
        "cli render ctb",
        &["render", file, "-o", path_str(&cli_out), "--ctb", path_str(&ctb), "--json"],
        root,
    );
    id += 1;
    let mcp = session.call_tool(
        id,
        "cad_render",
        json!({"file": file, "out": path_str(&mcp_out), "ctb": path_str(&ctb)}),
    );
    let render = VERBS.iter().position(|v| *v == "render").expect("render is a read verb");
    checked[render] += check_hints("cli render ctb", &cli) + check_hints("mcp render ctb", &mcp);
    assert_eq!(hint_arrays(&cli), hint_arrays(&mcp), "render ctb: CLI and MCP degraded_hints differ");
    for (transport, v) in [("cli", &cli), ("mcp", &mcp)] {
        assert!(hint_codes(v).contains(&"ctb_unreadable"), "{transport} render ctb: no ctb_unreadable hint");
    }

    for (verb, n) in VERBS.iter().zip(checked) {
        assert!(n >= 1, "{verb}: no degraded_reasons checked on either synthetic host");
    }
    session.finish();
}

/// inspect 的 --fields 投影与 budget 裁剪下 degraded_hints 与 degraded_reasons 同进同出（blocked 宿主）：
/// --fields bbox 两者都不出现；只请求其中一个时两者都在（且未请求的 active_layout 不在）；
/// --budget-tokens 300 实际裁剪（budget_pruned 存在）后两者都在；--layout all 时 audit / measure 的
/// layouts_data 与 inspect 的 layouts_inspected 条目带提示。CLI 与 MCP 两侧一致
#[test]
fn degraded_hints_follow_projection_and_budget() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let [(_, blocked), _] = stage_synthetic(root);
    let file = path_str(&blocked);
    let mut session = McpSession::spawn(root);
    session.initialize();

    let cli = cli_json("cli inspect --fields bbox", &["inspect", file, "--fields", "bbox", "--json"], root);
    let mcp = session.call_tool(1, "cad_inspect", json!({"file": file, "fields": "bbox"}));
    for (tag, v) in [("cli inspect --fields bbox", &cli), ("mcp inspect fields bbox", &mcp)] {
        assert_eq!(check_hints(tag, v), 0, "{tag}: degraded_reasons checked");
        let obj = result_object(v)
            .as_object()
            .unwrap_or_else(|| panic!("{tag}: result is not an object"));
        assert!(obj.contains_key("bbox"), "{tag}: requested bbox missing");
        assert!(!obj.contains_key("degraded_reasons"), "{tag}: unrequested degraded_reasons kept");
        assert!(!obj.contains_key("degraded_hints"), "{tag}: unrequested degraded_hints kept");
    }

    let mut id = 1u64;
    for field in ["degraded_reasons", "degraded_hints"] {
        let cli = cli_json(
            &format!("cli inspect --fields {field}"),
            &["inspect", file, "--fields", field, "--json"],
            root,
        );
        id += 1;
        let mcp = session.call_tool(id, "cad_inspect", json!({"file": file, "fields": field}));
        for (transport, v) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} inspect --fields {field}");
            assert!(check_hints(&tag, v) >= 1, "{tag}: no degraded_reasons checked");
            let obj = result_object(v)
                .as_object()
                .unwrap_or_else(|| panic!("{tag}: result is not an object"));
            assert!(obj.contains_key("degraded_reasons"), "{tag}: degraded_reasons missing");
            assert!(obj.contains_key("degraded_hints"), "{tag}: degraded_hints missing");
            assert!(!obj.contains_key("active_layout"), "{tag}: unrequested active_layout kept");
        }
        assert_eq!(hint_arrays(&cli), hint_arrays(&mcp), "--fields {field}: CLI and MCP degraded_hints differ");
    }

    let cli = cli_json(
        "cli inspect --budget-tokens 300",
        &["inspect", file, "--budget-tokens", "300", "--json"],
        root,
    );
    id += 1;
    let mcp = session.call_tool(id, "cad_inspect", json!({"file": file, "budget_tokens": 300}));
    for (tag, v) in [("cli inspect --budget-tokens 300", &cli), ("mcp inspect budget_tokens 300", &mcp)] {
        assert!(check_hints(tag, v) >= 1, "{tag}: no degraded_reasons checked");
        let obj = result_object(v)
            .as_object()
            .unwrap_or_else(|| panic!("{tag}: result is not an object"));
        assert!(obj.contains_key("budget_pruned"), "{tag}: the budget pruned nothing");
        assert!(obj.contains_key("degraded_reasons"), "{tag}: degraded_reasons pruned");
        assert!(obj.contains_key("degraded_hints"), "{tag}: degraded_hints pruned");
    }
    assert_eq!(hint_arrays(&cli), hint_arrays(&mcp), "budget: CLI and MCP degraded_hints differ");

    for (verb, container) in [
        ("audit", "layouts_data"),
        ("measure", "layouts_data"),
        ("inspect", "layouts_inspected"),
    ] {
        let cli = cli_json(
            &format!("cli {verb} --layout all"),
            &[verb, file, "--layout", "all", "--json"],
            root,
        );
        id += 1;
        let mcp = session.call_tool(id, &format!("cad_{verb}"), json!({"file": file, "layout": "all"}));
        for (transport, v) in [("cli", &cli), ("mcp", &mcp)] {
            let tag = format!("{transport} {verb} --layout all");
            assert!(check_hints(&tag, v) >= 1, "{tag}: no degraded_reasons checked");
            let entries = result_object(v)
                .get(container)
                .and_then(Value::as_array)
                .unwrap_or_else(|| panic!("{tag}: {container} is not an array"));
            assert!(
                entries.iter().any(|e| e.get("degraded_hints").is_some()),
                "{tag}: no {container} entry carries degraded_hints"
            );
        }
        assert_eq!(hint_arrays(&cli), hint_arrays(&mcp), "{verb} --layout all: CLI and MCP degraded_hints differ");
    }
    session.finish();
}

/// 公开样本（title_block-iso、lineweights、map-of-uae 与 xref_office 宿主）上 6 个动词 CLI 与 MCP 各一次
/// （diff 为样本对自身）：只校验 check_hints 不变量，不要求存在降级原因
#[test]
fn public_samples_keep_hint_invariants() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let samples = stage_public(root);
    let mut session = McpSession::spawn(root);
    session.initialize();
    let mut id = 0u64;
    for (index, (name, host)) in samples.iter().enumerate() {
        let file = path_str(host);
        for verb in VERBS {
            let tag = format!("{name} {verb}");
            let cli_out = root.join(format!("public-{index}-{verb}-cli.jpg"));
            let mcp_out = root.join(format!("public-{index}-{verb}-mcp.jpg"));
            let cli = cli_json(&format!("cli {tag}"), &cli_args(verb, file, path_str(&cli_out)), root);
            id += 1;
            let mcp = session.call_tool(id, &format!("cad_{verb}"), mcp_args(verb, file, path_str(&mcp_out)));
            check_hints(&format!("cli {tag}"), &cli);
            check_hints(&format!("mcp {tag}"), &mcp);
        }
    }
    session.finish();
}

/// 隐藏 CLI 旧别名 loops / stats 在 blocked 与 missing 合成宿主上：结果根对象带 degraded_reasons，
/// 且满足 check_object 不变量（degraded_hints 紧跟其后、逐条对应）
#[test]
fn legacy_loops_and_stats_carry_hints() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    for (name, host) in stage_synthetic(root) {
        let file = path_str(&host);
        for verb in ["loops", "stats"] {
            let tag = format!("cli {name} {verb}");
            let v = cli_json(&tag, &[verb, file, "--json"], root);
            let obj = v
                .as_object()
                .unwrap_or_else(|| panic!("{tag}: result is not an object"));
            assert!(obj.contains_key("degraded_reasons"), "{tag}: degraded_reasons missing");
            check_object(&tag, obj);
        }
    }
}

/// 原因串数组中每条的 stem（断言消息用，不输出括号内可能含临时路径的参数）
fn reason_stems(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|reasons| reasons.iter().map(|r| stem(r.as_str().unwrap_or_default())).collect())
        .unwrap_or_default()
}

/// CLI 流式完整输出（inspect --full --json，不带 --fields / --include-entities / --budget-tokens）是类型化结构、
/// 不经 attach_agent_fields（blocked 宿主）：内层 inspect 对象满足 check_hints 不变量且检查到的原因 ≥ 1；复制内层
/// 对象后以其自身 doc_id 调用 attach_agent_fields，序列化逐字节不变；包络根（顶层对象）没有 degraded_hints；内层
/// degraded_reasons 与 degraded_hints 分别等于 Value 路径（同一宿主 CLI 非流式 inspect --json 的内层 inspect 对象、
/// MCP cad_inspect {file} 的根对象）的对应值
#[test]
fn inspect_full_streaming_carries_hints() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let [(_, blocked), _] = stage_synthetic(root);
    let file = path_str(&blocked);

    let streamed = cli_json("cli inspect --full", &["inspect", file, "--full", "--json"], root);
    let envelope = streamed
        .as_object()
        .expect("cli inspect --full: result is not an object");
    assert!(!envelope.contains_key("ok"), "cli inspect --full: the envelope root has ok");
    assert!(
        !envelope.contains_key("degraded_hints"),
        "cli inspect --full: the envelope root carries degraded_hints"
    );
    assert!(envelope.contains_key("inspect"), "cli inspect --full: no inner inspect object");
    let inner = &streamed["inspect"];
    let tag = "cli inspect --full .inspect";
    assert!(check_hints(tag, inner) >= 1, "{tag}: no degraded_reasons checked");
    let mut copy = inner.clone();
    _rust_core::doc_identity::attach_agent_fields(&mut copy, inner.get("doc_id").and_then(Value::as_str));
    let after = serde_json::to_string(&copy).expect("serialize copy");
    let before = serde_json::to_string(inner).expect("serialize inner inspect object");
    assert!(after == before, "{tag}: attach_agent_fields is not a fixed point of the streaming output");

    let plain = cli_json("cli inspect", &["inspect", file, "--json"], root);
    let mut session = McpSession::spawn(root);
    session.initialize();
    let mcp = session.call_tool(1, "cad_inspect", json!({"file": file}));
    session.finish();
    for (other_tag, other) in [("cli inspect --json .inspect", &plain["inspect"]), ("mcp cad_inspect", &mcp)] {
        let obj = other
            .as_object()
            .unwrap_or_else(|| panic!("{other_tag}: result is not an object"));
        for key in ["degraded_reasons", "degraded_hints"] {
            assert!(obj.contains_key(key), "{other_tag}: no {key}");
        }
        assert!(
            obj["degraded_reasons"] == inner["degraded_reasons"],
            "{other_tag}: degraded_reasons {:?} differ from the streaming output {:?}",
            reason_stems(&obj["degraded_reasons"]),
            reason_stems(&inner["degraded_reasons"])
        );
        assert_eq!(
            obj["degraded_hints"], inner["degraded_hints"],
            "{other_tag}: degraded_hints differ from the streaming output"
        );
    }
}

/// 对象的键（按输出顺序）
fn object_keys<'a>(tag: &str, v: &'a Value) -> Vec<&'a str> {
    v.as_object()
        .unwrap_or_else(|| panic!("{tag}: not a JSON object"))
        .keys()
        .map(String::as_str)
        .collect()
}

/// `schema --json`：顶层键序中 reason_codes 紧跟 agent_invariants（其余键名与顺序不变，v11.4 的 mcp_contract 在末尾）；reason_codes 只有
/// version 与 codes，version 等于注册表版本，codes 与注册表 ALL 等长且逐项相等（键序 code, family, message）；
/// `schema query|inspect --json` 的 json_output_keys 含 degraded_hints，`schema annotate --json` 含 executed，
/// `schema schema --json` 含 reason_codes
#[test]
fn schema_lists_reason_codes() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let top = cli_json("cli schema --json", &["schema", "--json"], root);
    assert_eq!(
        object_keys("schema --json", &top),
        [
            "ok",
            "tool",
            "version",
            "runtime",
            "single_source_of_truth",
            "global_flags",
            "commands",
            "legacy_aliases",
            "agent_invariants",
            "reason_codes",
            "exit_codes",
            "mcp_contract",
        ],
        "schema --json top-level keys"
    );
    let section = &top["reason_codes"];
    assert_eq!(object_keys("reason_codes", section), ["version", "codes"], "reason_codes keys");
    assert_eq!(section["version"], REASON_CODES_VERSION, "reason_codes.version");
    let codes = section["codes"].as_array().expect("reason_codes.codes is an array");
    assert_eq!(codes.len(), ALL.len(), "one entry per registry code");
    for (i, (entry, code)) in codes.iter().zip(ALL).enumerate() {
        let tag = format!("reason_codes.codes[{i}]");
        assert_eq!(object_keys(&tag, entry), ["code", "family", "message"], "{tag} keys");
        let expected = json!({
            "code": code.as_str(),
            "family": code.family().as_str(),
            "message": code.message(),
        });
        assert_eq!(entry, &expected, "{tag}");
    }

    for (command, key) in [
        ("query", "degraded_hints"),
        ("inspect", "degraded_hints"),
        ("annotate", "executed"),
        ("schema", "reason_codes"),
    ] {
        let tag = format!("schema {command} --json");
        let detail = cli_json(&tag, &["schema", command, "--json"], root);
        assert!(
            detail.as_object().is_some_and(|obj| obj.contains_key("json_output_keys")),
            "{tag}: no json_output_keys"
        );
        let keys = detail["json_output_keys"]
            .as_array()
            .unwrap_or_else(|| panic!("{tag}: json_output_keys is not an array"));
        assert!(keys.contains(&json!(key)), "{tag}: json_output_keys lacks {key}");
    }
}

/// 循环外参 a↔b：inspect / query / measure 的 degraded_reasons 必须含 xref_cycle_truncated(n)，
/// 且 degraded_hints 的 reason_code 走注册表分类为 xref_cycle_truncated（不是 unclassified）。
/// 对抗面：①非循环的正常外参宿主不得出现该标签（防误报）；②沙箱拦截宿主不得出现该标签
/// （拦截与循环是不同原因族，不可混淆）
#[test]
fn xref_cycle_truncated_surfaced_and_classified() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let dir = root.join("cyc");
    let a = write_named_host(&dir, "a.dxf", "b.dxf");
    write_named_host(&dir, "b.dxf", "a.dxf");

    for verb in ["inspect", "query", "measure"] {
        let file = path_str(&a).to_string();
        let args = cli_args(verb, &file, "");
        let cli = cli_json(&format!("cli {verb} cycle"), &args, root);
        let scoped = cli.get(verb).unwrap_or(&cli);
        let reasons = scoped
            .get("degraded_reasons")
            .or_else(|| cli.get("degraded_reasons"))
            .and_then(|v| v.as_array())
            .unwrap_or_else(|| panic!("{verb}: degraded_reasons missing"))
            .iter()
            .filter_map(|r| r.as_str())
            .collect::<Vec<_>>();
        assert!(
            reasons.iter().any(|r| r.starts_with("xref_cycle_truncated(")),
            "{verb}: no xref_cycle_truncated in {reasons:?}"
        );
        let codes = hint_codes(&cli);
        assert!(
            codes.contains(&"xref_cycle_truncated"),
            "{verb}: reason_code must classify through the registry, got {codes:?}"
        );
        assert!(
            !codes.contains(&"unclassified"),
            "{verb}: cycle must not fall through to unclassified"
        );
    }

    // 对抗①：b.dxf 改引用不存在的图纸——缺失不是循环，不得贴循环标签
    let solo = root.join("solo");
    let missing_host = write_named_host(&solo, "solo.dxf", "nonexistent_child.dxf");
    let file = path_str(&missing_host).to_string();
    let args = cli_args("inspect", &file, "");
    let cli = cli_json("cli inspect non-cyclic", &args, root);
    let reasons = cli["inspect"]["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().filter_map(|r| r.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        !reasons.iter().any(|r| r.starts_with("xref_cycle_truncated(")),
        "missing xref must not be labelled a cycle: {reasons:?}"
    );

    // 对抗②：沙箱拦截宿主不得贴循环标签
    let hosts = stage_synthetic(root);
    let (_, blocked) = &hosts[0];
    let file = path_str(blocked).to_string();
    let args = cli_args("inspect", &file, "");
    let cli = cli_json("cli inspect blocked", &args, root);
    let reasons = cli["inspect"]["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().filter_map(|r| r.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        !reasons.iter().any(|r| r.starts_with("xref_cycle_truncated(")),
        "sandbox-blocked xref must not be labelled a cycle: {reasons:?}"
    );
}
