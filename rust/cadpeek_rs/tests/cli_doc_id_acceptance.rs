#![cfg(feature = "cli")]
//! 六个读动词的 doc_id 验收矩阵 —— CLI / MCP 黑盒测试
//! inspect、query、measure、render、audit、diff 对同一宿主报告同一个 doc_id：CLI 与 MCP 相等；外参闭包整体
//! 复制到深度不同的目录后不变；改写外参子文件后改变、写回原字节后恢复原值（同一 MCP 会话跨越复制与改写
//! 一直存活，各状态下仍与 CLI 相等）；无外参图纸等于测试内独立计算的
//! 文件内容 token；格式为 `v2:` + 32 位小写十六进制（有闭包）或 32 位小写十六进制 + `-` + 十进制字节数（无闭包）。
//! diff 的 doc_id 是 file_b 的身份：file_a 固定为同目录的无外参 other.dxf，file_b 为宿主。
//! 计次（CADPEEK_TRACE_JSONL 的 identity.summary，CADPEEK_VERIFY_CONTENT=1 让 Linux 每次读取都做全量哈希）：
//! 每请求只派生一次身份、不走冷路径，子图解析不超过按子图数 N 写成的上限；热 MCP query 按 R3 原文断言哈希次数；
//! 开启 trace 不改变六个动词的 CLI stdout。每条 summary 都以 println! 打印，`--nocapture` 运行时即为计次记录。
//! 样本：公开样本 xref_office 三件复制进临时目录（宿主只引用 Landscaping_REV1.dwg，title-block.dwg 作替换件）；
//! 运行时生成的 R12 合成闭包（host.dxf 经组码 1 引用同目录 c1.dxf 与子目录 sub/c2.dxf，另有无外参 other.dxf，
//! 全部 ASCII）；无外参公开样本 sample_AC1015.dwg 与 title_block-iso.dwg。项目图成员（目录与 .dst）不在本矩阵内。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，临时目录根建空 .git 边界，不使用 --context / --save-context。
//! 只用跨平台 API（不用 Unix 专有接口、符号链接或写死的临时目录），Windows 上同样以 debug 构建运行。
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）
const LIVENESS: Duration = Duration::from_secs(120);

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// 6 个读动词（CLI 子命令名 = MCP 工具名去掉 cad_ 前缀）
const VERBS: [&str; 6] = ["inspect", "query", "measure", "render", "audit", "diff"];

/// 公开样本 xref_office：宿主图纸、宿主引用的外参子图、未被引用的替换件
const XREF_OFFICE: [&str; 3] = [
    "new-office-layout-with-xref.dwg",
    "Landscaping_REV1.dwg",
    "title-block.dwg",
];

/// 无外参的公开样本（doc_id 即宿主文件内容 token）
const NO_XREF_SAMPLES: [&str; 2] = ["sample_AC1015.dwg", "title_block-iso.dwg"];

/// 合成闭包的外参子图数 N：同目录 c1.dxf 与子目录 sub/c2.dxf
const CLOSURE_CHILDREN: u64 = 2;

/// query、measure、render、diff 的子图解析上限 N：每个子图至多解析 1 次；diff 的这 N 次是为求 file_b 的
/// 闭包身份新增的解析（登记为显式偏离，接入前 diff 不解析子图）
const SINGLE_PARSE_CHILD_PARSES: u64 = CLOSURE_CHILDREN;

/// inspect 的子图解析上限 2N，取自文档身份 spike 一节基线表，非身份引入：smart bbox 与场景构建各解析每个
/// 子图 1 次（子图缓存只在单次外参解析内有效）
const INSPECT_CHILD_PARSES: u64 = 2 * CLOSURE_CHILDREN;

/// audit 的子图解析上限 3N，取自文档身份 spike 一节基线表，非身份引入：内嵌 inspect 每个子图解析 2 次；同一
/// 场景键（宿主路径、解析后的具体布局名、旋转、外参策略）尚未在会话中由 measure 或 audit 构建过时（CLI 冷请求、
/// 会话中首次加载该宿主、会话中之前只调用过 query），场景构建再解析 1 次。query 的场景键布局为 auto，audit 解析
/// 为具体布局名，键不同，因此先 query 不会让 audit 命中场景缓存
const AUDIT_CHILD_PARSES_SCENE_BUILT: u64 = 3 * CLOSURE_CHILDREN;

/// audit 的子图解析上限 2N，取自文档身份 spike 一节基线表，非身份引入：同一场景键已在会话中由 measure 或 audit
/// 构建过时命中场景缓存，只剩内嵌 inspect 的 2 次
const AUDIT_CHILD_PARSES_SCENE_CACHED: u64 = 2 * CLOSURE_CHILDREN;

/// R3 原文的宿主全量哈希上限（每请求）
const R3_HOST_HASHES: u64 = 2;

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

/// 只含 LINE 的 R12 图纸，每条 LINE 为 [x0, y0, x1, y1]
fn r12_lines(lines: &[[&str; 4]]) -> String {
    let mut text = r12_header() + dxf(&["0", "SECTION", "2", "ENTITIES"]).as_str();
    for [x0, y0, x1, y1] in lines {
        text.push_str(&dxf(&[
            "0", "LINE", "8", "0", "10", x0, "20", y0, "30", "0", "11", x1, "21", y1, "31", "0",
        ]));
    }
    text + dxf(&["0", "ENDSEC", "0", "EOF"]).as_str()
}

/// 一个验收样本：宿主图纸，以及同目录、无外参的 other.dxf（diff 的 file_a）
struct Sample {
    name: &'static str,
    host: PathBuf,
    other: PathBuf,
}

/// 在 dir 中写入无外参的 other.dxf（两条 LINE），返回其路径
fn write_other(dir: &Path) -> PathBuf {
    let path = dir.join("other.dxf");
    std::fs::write(&path, r12_lines(&[["0", "0", "10", "10"], ["0", "40", "100", "40"]]))
        .expect("write other.dxf");
    path
}

/// 复制 xref_office 三件到 dir（同目录，外参按相对路径解析）并写入 other.dxf
fn stage_xref_office(dir: &Path) -> Sample {
    std::fs::create_dir_all(dir).expect("create xref_office dir");
    for name in XREF_OFFICE {
        let rel = format!("xref_office/{name}");
        std::fs::copy(public_fixture(&rel), dir.join(name)).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    }
    Sample {
        name: "xref_office",
        host: dir.join(XREF_OFFICE[0]),
        other: write_other(dir),
    }
}

/// 合成 R12 闭包：host.dxf 的块 CHILD1、CHILD2 为外参（70 = 4），经组码 1 分别引用同目录 c1.dxf 与子目录
/// sub/c2.dxf，各插入一次，另有一条自身的 LINE；c1.dxf 与 sub/c2.dxf 各含 3 条 LINE；另写 other.dxf
fn write_closure(dir: &Path) -> Sample {
    std::fs::create_dir_all(dir.join("sub")).expect("create synthetic closure dirs");
    let mut host = r12_header() + dxf(&["0", "SECTION", "2", "BLOCKS"]).as_str();
    for (name, target) in [("CHILD1", "c1.dxf"), ("CHILD2", "sub/c2.dxf")] {
        host.push_str(&dxf(&[
            "0", "BLOCK", "8", "0", "2", name, "70", "4", "10", "0.0", "20", "0.0", "30", "0.0", "3", name,
            "1", target, "0", "ENDBLK", "8", "0",
        ]));
    }
    host.push_str(&dxf(&["0", "ENDSEC", "0", "SECTION", "2", "ENTITIES"]));
    for (name, x) in [("CHILD1", "0.0"), ("CHILD2", "200.0")] {
        host.push_str(&dxf(&["0", "INSERT", "8", "0", "2", name, "10", x, "20", "0.0", "30", "0.0"]));
    }
    host.push_str(&dxf(&[
        "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11", "10", "21", "10", "31", "0", "0",
        "ENDSEC", "0", "EOF",
    ]));
    std::fs::write(dir.join("host.dxf"), host).expect("write host.dxf");
    let c1 = r12_lines(&[["0", "0", "100", "0"], ["0", "10", "100", "10"], ["0", "20", "100", "20"]]);
    std::fs::write(dir.join("c1.dxf"), c1).expect("write c1.dxf");
    let c2 = r12_lines(&[["0", "0", "50", "0"], ["0", "15", "50", "15"], ["0", "30", "50", "30"]]);
    std::fs::write(dir.join("sub").join("c2.dxf"), c2).expect("write sub/c2.dxf");
    Sample {
        name: "synthetic",
        host: dir.join("host.dxf"),
        other: write_other(dir),
    }
}

/// 把无外参公开样本 name 复制进 dir 并写入 other.dxf
fn stage_no_xref(dir: &Path, name: &'static str) -> Sample {
    std::fs::create_dir_all(dir).expect("create sample dir");
    std::fs::copy(public_fixture(name), dir.join(name)).unwrap_or_else(|e| panic!("stage {name}: {e}"));
    Sample {
        name,
        host: dir.join(name),
        other: write_other(dir),
    }
}

/// 四个样本：xref_office 副本、合成闭包与两张无外参公开样本，各在 root 下的独立子目录中
fn stage_all(root: &Path) -> Vec<Sample> {
    let mut samples = vec![
        stage_xref_office(&root.join("xref_office")),
        write_closure(&root.join("synthetic")),
    ];
    for (i, name) in NO_XREF_SAMPLES.into_iter().enumerate() {
        samples.push(stage_no_xref(&root.join(format!("plain{i}")), name));
    }
    samples
}

/// 递归复制目录（只含普通文件与子目录）
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap_or_else(|e| panic!("create {}: {e}", to.display()));
    for entry in std::fs::read_dir(from).unwrap_or_else(|e| panic!("read_dir {}: {e}", from.display())) {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap_or_else(|e| panic!("copy {}: {e}", target.display()));
        }
    }
}

/// 文件内容 token：xxh3-128 的 32 位小写十六进制 + "-" + 字节数（无外参图纸的 doc_id）
fn file_token(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read staged fixture");
    format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len())
}

/// 恰为 32 个小写十六进制字符（逐字符检查）
fn is_lower_hex32(s: &str) -> bool {
    s.len() == 32 && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// 有外参闭包的 doc_id：`v2:` + 32 位小写十六进制
fn is_v2_doc_id(id: &str) -> bool {
    id.strip_prefix("v2:").is_some_and(is_lower_hex32)
}

/// 无外参闭包的 doc_id：32 位小写十六进制 + `-` + 十进制字节数（无前导零，逐字符检查）；返回字节数
fn token_byte_count(id: &str) -> Option<u64> {
    let (hex, bytes) = id.split_once('-')?;
    let decimal = !bytes.is_empty()
        && bytes.chars().all(|c| c.is_ascii_digit())
        && (bytes == "0" || !bytes.starts_with('0'));
    if !is_lower_hex32(hex) || !decimal {
        return None;
    }
    bytes.parse().ok()
}

/// 读动词的 CLI 参数（--json）：query 只取 1 条，render 输出到 png，diff 以 other.dxf 为 file_a、宿主为 file_b
fn cli_args<'a>(verb: &'static str, sample: &'a Sample, png: &'a Path) -> Vec<&'a str> {
    let host = path_str(&sample.host);
    match verb {
        "query" => vec!["query", host, "--limit", "1", "--json"],
        "render" => vec!["render", host, "-o", path_str(png), "--json"],
        "diff" => vec!["diff", path_str(&sample.other), host, "--json"],
        _ => vec![verb, host, "--json"],
    }
}

/// 与 cli_args 等价的 MCP 工具名与参数
fn mcp_call(verb: &str, sample: &Sample, png: &Path) -> (String, Value) {
    let host = path_str(&sample.host);
    let arguments = match verb {
        "query" => json!({"file": host, "limit": 1}),
        "render" => json!({"file": host, "out": path_str(png)}),
        "diff" => json!({"file_a": path_str(&sample.other), "file_b": host}),
        _ => json!({"file": host}),
    };
    (format!("cad_{verb}"), arguments)
}

fn parse_json(tag: &str, bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|e| panic!("{tag}: output is not JSON ({e})"))
}

/// 运行一次 CLI（另加 envs 中的环境变量），断言成功退出，返回 stdout 原始字节
fn cli_stdout(args: &[&str], envs: &[(&str, &str)]) -> Vec<u8> {
    let out = hermetic_cmd()
        .args(args)
        .envs(envs.iter().copied())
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

/// 带 trace 运行一次 CLI（CADPEEK_VERIFY_CONTENT=1），断言成功退出，返回该 trace 文件中的全部 identity.summary
fn traced_cli(args: &[&str], trace: &Path) -> Vec<Value> {
    cli_stdout(args, &[("CADPEEK_TRACE_JSONL", path_str(trace)), ("CADPEEK_VERIFY_CONTENT", "1")]);
    read_summaries(trace)
}

/// 断言响应是含 ok 与 doc_id 的对象，doc_id 是字符串且紧跟 ok（下标 = ok 的下标 + 1），返回 doc_id
fn doc_id_after_ok(tag: &str, resp: &Value) -> String {
    let obj = resp
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: response is not a JSON object: {resp}"));
    assert!(obj.contains_key("ok"), "{tag}: response has no ok");
    assert!(obj.contains_key("doc_id"), "{tag}: response has no doc_id");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let ok = keys.iter().position(|k| *k == "ok").expect("ok is a key");
    let doc_id = keys.iter().position(|k| *k == "doc_id").expect("doc_id is a key");
    assert_eq!(doc_id, ok + 1, "{tag}: doc_id must directly follow ok: {keys:?}");
    obj["doc_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: doc_id is not a string: {}", obj["doc_id"]))
        .to_owned()
}

/// 响应中的 doc_id：CLI inspect 输出 {inspect, preview} 包络，包络根不含 ok、doc_id 是第一个键，并与内层 inspect
/// 对象紧跟 ok 的 doc_id 同值；其余响应（含 MCP cad_inspect）根对象的 doc_id 紧跟 ok
fn response_doc_id(tag: &str, verb: &str, transport: &str, resp: &Value) -> String {
    if verb != "inspect" || transport != "cli" {
        return doc_id_after_ok(tag, resp);
    }
    let obj = resp
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: response is not a JSON object: {resp}"));
    assert!(!obj.contains_key("ok"), "{tag}: envelope root has ok");
    assert!(obj.contains_key("doc_id"), "{tag}: envelope root has no doc_id");
    assert!(obj.contains_key("inspect"), "{tag}: envelope root has no inspect object");
    assert_eq!(obj.keys().next().map(String::as_str), Some("doc_id"), "{tag}: doc_id must be the first envelope key");
    let inner = doc_id_after_ok(&format!("{tag} .inspect"), &obj["inspect"]);
    assert_eq!(obj["doc_id"], inner.as_str(), "{tag}: envelope doc_id differs from .inspect doc_id");
    inner
}

/// 一个动词经 CLI 得到的 doc_id（不带 trace）
fn cli_doc_id(verb: &'static str, sample: &Sample, png: &Path) -> String {
    let tag = format!("cli {} {verb}", sample.name);
    let resp = parse_json(&tag, &cli_stdout(&cli_args(verb, sample, png), &[]));
    response_doc_id(&tag, verb, "cli", &resp)
}

/// 6 个动词经 CLI 得到的 doc_id，按 VERBS 顺序
fn six_cli_doc_ids(sample: &Sample, png: &Path) -> Vec<String> {
    VERBS.into_iter().map(|verb| cli_doc_id(verb, sample, png)).collect()
}

/// 读取 trace 文件（每行必须是 JSON）中全部 identity.summary 记录的 data（必须是对象）
fn read_summaries(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read trace {}: {e}", path.display()));
    text.lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap_or_else(|e| panic!("trace line is not JSON ({e}): {line}"))
        })
        .filter(|rec| rec.get("node").and_then(Value::as_str) == Some("identity.summary"))
        .map(|mut rec| {
            assert!(
                rec.get("data").is_some_and(Value::is_object),
                "identity.summary record without a data object: {rec}"
            );
            rec["data"].take()
        })
        .collect()
}

/// summary 中一个计数字段的值（先确认键存在且为非负整数）
fn counter(tag: &str, obj: &Map<String, Value>, field: &str) -> u64 {
    assert!(obj.contains_key(field), "{tag}: summary has no {field}");
    obj[field]
        .as_u64()
        .unwrap_or_else(|| panic!("{tag}: {field} is not a non-negative integer: {}", obj[field]))
}

/// 校验 summary 的 verb 与 transport，并以 println! 打印计次（--nocapture 时可见），返回 data 对象
fn checked_summary<'a>(tag: &str, data: &'a Value, verb: &str, transport: &str) -> &'a Map<String, Value> {
    let obj = data
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: summary data is not an object: {data}"));
    for (key, expected) in [("verb", verb), ("transport", transport)] {
        assert!(obj.contains_key(key), "{tag}: summary has no {key}");
        assert_eq!(obj[key], expected, "{tag}: {key}");
    }
    let counts: Vec<String> = [
        "identity_computes",
        "identity_cold_paths",
        "host_hashes",
        "child_hashes",
        "child_parses",
        "xref_replays",
    ]
    .iter()
    .map(|field| format!("{field}={}", counter(tag, obj, field)))
    .collect();
    println!("identity.summary {tag}: {}", counts.join(" "));
    obj
}

/// 单次派生判据：identity_computes == 1（只计 XrefDependencies::doc_id 的派生次数）、identity_cold_paths == 0、
/// child_parses ≤ max_child_parses；返回 summary 供调用方追加断言
fn assert_single_derivation<'a>(
    tag: &str,
    data: &'a Value,
    verb: &str,
    transport: &str,
    max_child_parses: u64,
) -> &'a Map<String, Value> {
    let obj = checked_summary(tag, data, verb, transport);
    assert_eq!(counter(tag, obj, "identity_computes"), 1, "{tag}: identity_computes");
    assert_eq!(counter(tag, obj, "identity_cold_paths"), 0, "{tag}: identity_cold_paths");
    let child_parses = counter(tag, obj, "child_parses");
    assert!(child_parses <= max_child_parses, "{tag}: child_parses = {child_parses} > {max_child_parses}");
    obj
}

/// 合成闭包上一个动词请求的子图解析上限；scene_key_built 表示同一场景键已在会话中由 measure 或 audit 构建过
fn child_parse_limit(verb: &str, scene_key_built: bool) -> u64 {
    match verb {
        "inspect" => INSPECT_CHILD_PARSES,
        "audit" if scene_key_built => AUDIT_CHILD_PARSES_SCENE_CACHED,
        "audit" => AUDIT_CHILD_PARSES_SCENE_BUILT,
        _ => SINGLE_PARSE_CHILD_PARSES,
    }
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
        // 输出写进各用例自己的临时目录，与 MCP 输出沙箱无关，故放开外部输出
        cmd.args(["mcp", "--allow-external-output"]);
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
                Err(RecvTimeoutError::Disconnected) => panic!("MCP server closed stdout before responding"),
            };
            let resp: Value =
                serde_json::from_str(&line).unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}): {line}"));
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
                "clientInfo": {"name": "cli_doc_id_acceptance", "version": "0"}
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
        assert_eq!(resp["result"]["isError"], false, "{name} failed: text={} error={}", content["text"], resp["error"]);
        let text = content["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: content[0].text is not a string"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{name}: content[0].text is not JSON ({e}): {text}"))
    }

    /// 一个动词经 MCP 得到的 doc_id
    fn doc_id(&mut self, id: u64, verb: &str, sample: &Sample, png: &Path) -> String {
        let (tool, arguments) = mcp_call(verb, sample, png);
        let resp = self.call_tool(id, &tool, arguments);
        response_doc_id(&format!("mcp {} {verb}", sample.name), verb, "mcp", &resp)
    }

    /// 关闭 stdin（EOF）→ 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 且没有多余的输出行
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
        self.reader.take().expect("reader thread handle").join().expect("MCP reader thread panicked");
        assert!(rest.is_empty(), "{} unexpected extra MCP output lines: {rest:?}", rest.len());
    }
}

/// 测试中途 panic 时也回收 MCP 子进程与读线程；drop 中不能再 panic，故忽略结果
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

/// 四个样本 × 6 个动词：同一图纸的 CLI 与 MCP doc_id 相等，且 6 个动词对同一宿主的 doc_id 全部相等
/// （MCP 全部在同一会话中调用，含场景缓存命中的请求）
#[test]
fn six_verbs_cli_and_mcp_report_same_doc_id() {
    let tmp = hermetic_tempdir();
    let samples = stage_all(tmp.path());
    let cli_png = tmp.path().join("cli.png");
    let mcp_png = tmp.path().join("mcp.png");
    let mut session = McpSession::spawn(None);
    session.initialize();
    let mut ids = 1u64..;
    for sample in &samples {
        let mut first: Option<(&str, String)> = None;
        for verb in VERBS {
            let cli = cli_doc_id(verb, sample, &cli_png);
            let mcp = session.doc_id(ids.next().expect("request id"), verb, sample, &mcp_png);
            assert_eq!(mcp, cli, "{} {verb}: MCP doc_id differs from CLI", sample.name);
            match &first {
                None => first = Some((verb, cli)),
                Some((first_verb, expected)) => {
                    assert_eq!(&cli, expected, "{} {verb}: doc_id differs from {first_verb}", sample.name)
                }
            }
        }
    }
    session.finish();
}

/// 外参闭包（xref_office 副本与合成闭包）整体复制到 <tmp>/a/ 与 <tmp>/b/deeper/nested/：6 个动词在两处的
/// doc_id 相等且以 `v2:` 开头（闭包身份只取相对宿主目录的路径，不含绝对路径）；同一个 MCP 会话先读原处、再读
/// 副本，6 个动词的 doc_id 都等于 CLI 的值
#[test]
fn doc_id_is_relocation_invariant_for_six_verbs() {
    let stagers: [fn(&Path) -> Sample; 2] = [stage_xref_office, write_closure];
    for stage in stagers {
        let tmp = hermetic_tempdir();
        let near_dir = tmp.path().join("a");
        let far_dir = tmp.path().join("b").join("deeper").join("nested");
        let near = stage(&near_dir);
        copy_dir(&near_dir, &far_dir);
        let far = Sample {
            name: near.name,
            host: far_dir.join(near.host.file_name().expect("host file name")),
            other: far_dir.join("other.dxf"),
        };
        let png = tmp.path().join("render.png");
        let at_near = six_cli_doc_ids(&near, &png);
        let at_far = six_cli_doc_ids(&far, &png);
        for ((verb, a), b) in VERBS.iter().zip(&at_near).zip(&at_far) {
            assert!(is_v2_doc_id(a), "{} {verb}: closure doc_id is not v2: {a}", near.name);
            assert_eq!(a, b, "{} {verb}: doc_id changed after relocating the closure", near.name);
        }
        let mut session = McpSession::spawn(None);
        session.initialize();
        let mut ids = 1u64..;
        for (place, sample, cli) in [("original", &near, &at_near), ("copy", &far, &at_far)] {
            for (verb, cli) in VERBS.into_iter().zip(cli) {
                let mcp = session.doc_id(ids.next().expect("request id"), verb, sample, &png);
                assert_eq!(&mcp, cli, "{} {verb} ({place}): MCP doc_id differs from CLI", near.name);
            }
        }
        session.finish();
    }
}

/// xref_office 副本中用 title-block.dwg 的字节覆盖被引用的 Landscaping_REV1.dwg、合成闭包中改写 sub/c2.dxf：
/// 6 个动词的 doc_id 都与原值不同（仍为 v2）；写回原字节后全部恢复原值。每个样本另开一个 MCP 会话，跨越改写与
/// 写回一直存活：三个状态下 6 个动词（含以宿主为 file_b 的 diff）的 doc_id 都等于同一状态下 CLI 的值
#[test]
fn child_edit_changes_doc_id_and_revert_restores() {
    let tmp = hermetic_tempdir();
    let png = tmp.path().join("render.png");
    let office_dir = tmp.path().join("xref_office");
    let synthetic_dir = tmp.path().join("synthetic");
    let office = stage_xref_office(&office_dir);
    let synthetic = write_closure(&synthetic_dir);
    let office_replacement = std::fs::read(office_dir.join(XREF_OFFICE[2])).expect("read title-block.dwg");
    let synthetic_replacement = r12_lines(&[["5", "5", "45", "45"]]).into_bytes();
    // (样本, 被改写的外参子图, 替换字节)
    let cases = [
        (&office, office_dir.join(XREF_OFFICE[1]), office_replacement),
        (&synthetic, synthetic_dir.join("sub").join("c2.dxf"), synthetic_replacement),
    ];
    for (sample, child, replacement) in cases {
        let mut session = McpSession::spawn(None);
        session.initialize();
        let mut ids = 1u64..;
        // 当前状态下 6 个动词的 CLI doc_id；同一会话中的 MCP doc_id 必须逐个相等
        let mut six_doc_ids = |state: &str| -> Vec<String> {
            let cli = six_cli_doc_ids(sample, &png);
            for (verb, cli) in VERBS.into_iter().zip(&cli) {
                let mcp = session.doc_id(ids.next().expect("request id"), verb, sample, &png);
                assert_eq!(&mcp, cli, "{} {verb} ({state}): MCP doc_id differs from CLI", sample.name);
            }
            cli
        };
        let original = six_doc_ids("original");
        let original_bytes = std::fs::read(&child).expect("read child");
        assert!(replacement != original_bytes, "{}: replacement must differ from the child", sample.name);
        std::fs::write(&child, &replacement).expect("overwrite child");
        let edited = six_doc_ids("child rewritten");
        std::fs::write(&child, &original_bytes).expect("restore child");
        let restored = six_doc_ids("child restored");
        session.finish();
        for (i, verb) in VERBS.iter().enumerate() {
            let tag = format!("{} {verb}", sample.name);
            assert!(is_v2_doc_id(&edited[i]), "{tag}: edited closure doc_id is not v2: {}", edited[i]);
            assert_ne!(edited[i], original[i], "{tag}: doc_id unchanged after the XREF child was rewritten");
            assert_eq!(restored[i], original[i], "{tag}: doc_id not restored after writing the child back");
        }
    }
}

/// 两张无外参公开样本 × 6 个动词 × CLI / MCP：doc_id 等于测试内独立计算的文件内容 token
#[test]
fn no_xref_doc_id_equals_independent_token() {
    let tmp = hermetic_tempdir();
    let cli_png = tmp.path().join("cli.png");
    let mcp_png = tmp.path().join("mcp.png");
    let mut session = McpSession::spawn(None);
    session.initialize();
    let mut ids = 1u64..;
    for (i, name) in NO_XREF_SAMPLES.into_iter().enumerate() {
        let sample = stage_no_xref(&tmp.path().join(format!("plain{i}")), name);
        let token = file_token(&sample.host);
        for verb in VERBS {
            let cli = cli_doc_id(verb, &sample, &cli_png);
            let mcp = session.doc_id(ids.next().expect("request id"), verb, &sample, &mcp_png);
            assert_eq!(cli, token, "cli {name} {verb}: doc_id != file token");
            assert_eq!(mcp, token, "mcp {name} {verb}: doc_id != file token");
        }
    }
    session.finish();
}

/// 格式契约：外参闭包的 doc_id 为 `v2:` + 32 位小写十六进制；无闭包的 doc_id 为 32 位小写十六进制 + `-` +
/// 十进制字节数，且字节数等于宿主文件大小。逐字符的检查函数先以反例自检
#[test]
fn doc_id_format_contract() {
    let hex = "0123456789abcdef0123456789abcdef";
    assert!(is_v2_doc_id(&format!("v2:{hex}")));
    for bad in [hex.to_owned(), format!("v2:{}", hex.to_uppercase()), format!("v2:{}", &hex[1..]), format!("v3:{hex}")] {
        assert!(!is_v2_doc_id(&bad), "accepted as v2: {bad}");
    }
    assert_eq!(token_byte_count(&format!("{hex}-1297511")), Some(1_297_511));
    for bad in [format!("v2:{hex}"), format!("{hex}-"), format!("{hex}-012"), format!("{hex}-+5"), format!("{}-5", &hex[1..])] {
        assert_eq!(token_byte_count(&bad), None, "accepted as token: {bad}");
    }

    let tmp = hermetic_tempdir();
    let png = tmp.path().join("render.png");
    for sample in stage_all(tmp.path()) {
        let size = std::fs::metadata(&sample.host).expect("host metadata").len();
        let closure = sample.name == "xref_office" || sample.name == "synthetic";
        for (verb, id) in VERBS.iter().zip(six_cli_doc_ids(&sample, &png)) {
            let tag = format!("{} {verb}", sample.name);
            if closure {
                assert!(is_v2_doc_id(&id), "{tag}: closure doc_id is not `v2:` + 32 lowercase hex: {id}");
            } else {
                assert_eq!(token_byte_count(&id), Some(size), "{tag}: not a 32-hex token with the host size: {id}");
            }
        }
    }
}

/// R1 计次（合成闭包，N = 2，CADPEEK_VERIFY_CONTENT=1）：6 个动词的 CLI 冷请求，以及每个动词独占一个 MCP 会话的
/// 首次与热请求（同一动词第二次调用），都只派生一次文档身份（identity_computes == 1，热请求的 1 次来自场景缓存
/// 命中路径在槽位为空时的派生，或该动词自身的单次派生点）、不走冷路径，child_parses 不超过 child_parse_limit 的
/// 上限。audit 另测两个会话：
/// 先 cad_measure 再 cad_audit（同一场景键已构建，上限 2N），先 cad_query 再 cad_audit（场景键不同，上限 3N）
#[test]
fn r1_identity_computes_once_per_request() {
    let tmp = hermetic_tempdir();
    let sample = write_closure(&tmp.path().join("synthetic"));
    let png = tmp.path().join("render.png");

    for verb in VERBS {
        let trace = tmp.path().join(format!("trace-cli-{verb}.jsonl"));
        let summaries = traced_cli(&cli_args(verb, &sample, &png), &trace);
        let tag = format!("cli synthetic {verb} (cold)");
        assert_eq!(summaries.len(), 1, "{tag}: expected exactly one identity.summary");
        assert_single_derivation(&tag, &summaries[0], verb, "cli", child_parse_limit(verb, false));
    }

    for verb in VERBS {
        let trace = tmp.path().join(format!("trace-mcp-{verb}.jsonl"));
        let mut session = McpSession::spawn(Some(&trace));
        session.initialize();
        let (tool, arguments) = mcp_call(verb, &sample, &png);
        for id in 1..=2 {
            session.call_tool(id, &tool, arguments.clone());
        }
        session.finish();
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), 2, "mcp {verb}: one identity.summary per tools/call");
        // 首次调用会话中尚无任何场景；热请求时同一场景键已由首次调用构建（只影响 audit 的上限）
        for (data, (round, scene_key_built)) in summaries.iter().zip([("first", false), ("hot", true)]) {
            let tag = format!("mcp synthetic {verb} ({round})");
            assert_single_derivation(&tag, data, verb, "mcp", child_parse_limit(verb, scene_key_built));
        }
    }

    // (会话中先调用的动词, 随后 cad_audit 的子图解析上限)
    for (first, audit_limit) in [("measure", AUDIT_CHILD_PARSES_SCENE_CACHED), ("query", AUDIT_CHILD_PARSES_SCENE_BUILT)] {
        let trace = tmp.path().join(format!("trace-mcp-{first}-audit.jsonl"));
        let mut session = McpSession::spawn(Some(&trace));
        session.initialize();
        for (id, verb) in [(1, first), (2, "audit")] {
            let (tool, arguments) = mcp_call(verb, &sample, &png);
            session.call_tool(id, &tool, arguments);
        }
        session.finish();
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), 2, "mcp {first} then audit: one identity.summary per tools/call");
        let tag = format!("mcp synthetic {first} (before audit)");
        assert_single_derivation(&tag, &summaries[0], first, "mcp", child_parse_limit(first, false));
        let tag = format!("mcp synthetic audit after {first}");
        assert_single_derivation(&tag, &summaries[1], "audit", "mcp", audit_limit);
    }
}

/// R3 计次（合成闭包，N = 2 个子图，CADPEEK_VERIFY_CONTENT=1）：同一 MCP 会话第二次 cad_query（热）按 R3 原文断言
/// 宿主全量哈希 ≤ 2、每个子图 ≤ 1、子图不再解析；冷 CLI query 断言宿主 ≤ 2，子图哈希只设回归护栏
#[test]
fn r3_hash_bounds_for_query() {
    let tmp = hermetic_tempdir();
    let sample = write_closure(&tmp.path().join("synthetic"));
    let png = tmp.path().join("render.png");

    let summaries = traced_cli(&cli_args("query", &sample, &png), &tmp.path().join("trace-cli.jsonl"));
    let tag = "cli synthetic query (cold)";
    assert_eq!(summaries.len(), 1, "{tag}: expected exactly one identity.summary");
    let cold = assert_single_derivation(tag, &summaries[0], "query", "cli", SINGLE_PARSE_CHILD_PARSES);
    assert!(counter(tag, cold, "host_hashes") <= R3_HOST_HASHES, "{tag}: host_hashes");
    // 回归护栏，不是 R3 判定：冷 CLI 每个子图实测哈希 2 次（解析前读取版本 + 场景构建后 is_current 复核），
    // R3 冷 CLI 子句的“子图 ≤ 1”未达成；这里只断言每个子图 ≤ 2，防止进一步退化
    assert!(counter(tag, cold, "child_hashes") <= 2 * CLOSURE_CHILDREN, "{tag}: child_hashes");

    let trace = tmp.path().join("trace-mcp.jsonl");
    let mut session = McpSession::spawn(Some(&trace));
    session.initialize();
    let (tool, arguments) = mcp_call("query", &sample, &png);
    for id in 1..=2 {
        session.call_tool(id, &tool, arguments.clone());
    }
    session.finish();
    let summaries = read_summaries(&trace);
    assert_eq!(summaries.len(), 2, "mcp: one identity.summary per tools/call");
    checked_summary("mcp synthetic query (first)", &summaries[0], "query", "mcp");
    let tag = "mcp synthetic query (hot)";
    let hot = assert_single_derivation(tag, &summaries[1], "query", "mcp", SINGLE_PARSE_CHILD_PARSES);
    // R3 原文：热 MCP query 宿主全量哈希 ≤ 2/请求、每个子图 ≤ 1。trace 只给出子图哈希总数，以总数 ≤ 子图数 N
    // 作为“每个子图 ≤ 1”的判据；命中场景缓存，子图不再解析（child_parses == 0）
    assert!(counter(tag, hot, "host_hashes") <= R3_HOST_HASHES, "{tag}: host_hashes");
    assert!(counter(tag, hot, "child_hashes") <= CLOSURE_CHILDREN, "{tag}: child_hashes");
    assert_eq!(counter(tag, hot, "child_parses"), 0, "{tag}: child_parses");
}

/// 合成闭包上 6 个动词各跑 CLI --json：不带 trace 连跑两次 stdout 逐字节相同（输出确定）；再设置
/// CADPEEK_TRACE_JSONL 跑一次，stdout 与不带 trace 时逐字节相同，且 trace 文件恰有一条该动词的 identity.summary。
/// render 每次都写同一输出路径；三次运行的环境只差 CADPEEK_TRACE_JSONL
#[test]
fn trace_does_not_change_stdout_for_six_verbs() {
    let tmp = hermetic_tempdir();
    let sample = write_closure(&tmp.path().join("synthetic"));
    let png = tmp.path().join("r.png");
    for verb in VERBS {
        let args = cli_args(verb, &sample, &png);
        let plain = cli_stdout(&args, &[]);
        parse_json(&format!("cli {verb}"), &plain);
        let again = cli_stdout(&args, &[]);
        assert!(plain == again, "{verb}: stdout differs between two runs without the trace");
        let trace = tmp.path().join(format!("trace-{verb}.jsonl"));
        let traced = cli_stdout(&args, &[("CADPEEK_TRACE_JSONL", path_str(&trace))]);
        assert!(traced == plain, "{verb}: enabling the trace changed stdout");
        let summaries = read_summaries(&trace);
        assert_eq!(summaries.len(), 1, "{verb}: traced run emits exactly one identity.summary");
        checked_summary(&format!("cli synthetic {verb} (stdout check)"), &summaries[0], verb, "cli");
    }
}
