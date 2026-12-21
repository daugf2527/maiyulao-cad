#![cfg(feature = "cli")]
//! MCP 单条结果上限 CADPEEK_MCP_RESULT_MB —— MCP 黑盒测试（子进程 `maiyulao-cad mcp`）。
//! 契约：单条 tools/call 结果的有效上限为 min(CADPEEK_MCP_RESULT_MB, CADPEEK_MCP_OUTPUT_MB, 32 MiB)
//! （默认 6 MiB），按完整 JSON-RPC 响应帧计量：转义后的 text 与协商 2025-06-18 时的 structuredContent
//! 都计入。超限的只读调用返回 isError 的 OUTPUT_TOO_LARGE（executed true、side_effects false、
//! result_bytes、limit_bytes，带原结果的 doc_id），不带 structuredContent；已写文件的调用（如 save_context）
//! 超限返回 isError false 的压缩回执（executed、output_truncated、omitted），按协商版本照常附带与 text
//! 逐字节相同的 structuredContent。cad_annotate 的成功与失败结果都带 executed：发布前失败为 false，
//! 发布后才失败（保存上下文失败）为 true。
//! 每个会话一次写入全部请求行后关闭 stdin，读取全部输出行（原始文本），再按 id 取响应（tools/call 由
//! worker 并行执行，响应顺序不保证与请求顺序一致）；帧长取响应行的字节数（不含换行符）。
//! 读取输出行与等待退出都以 LIVENESS 为存活性上限；超时、提前关闭 stdout、写请求失败或退出码非 0 时
//! 先回收子进程，失败消息引用服务端 stderr 的末尾。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，只设置用例需要的 CADPEEK_MCP_RESULT_MB /
//! CADPEEK_MCP_OUTPUT_MB；图纸放在根部带空 .git 的临时目录中，以绝对路径调用；
//! 断言消息不输出响应行（会回显临时路径），比较含路径的值前先以 <tmp> 占位临时目录。
//! 超限只读调用的 degraded_hints[0].suggested_call 是按请求自身参数收窄的调用（整数公式，
//! 例如 limit = max(1, 当前值 × 上限 × 8 / (结果字节数 × 10))），在同一会话原样重放即可成功；
//! 已写文件的调用一律为 null。
//! CADPEEK_MCP_RESULT_MB=0 视为未设置（即默认 6 MiB）；CADPEEK_MCP_OUTPUT_MB=0 时每个结果都被拒绝：
//! tools/call 回 JSON-RPC -32002，resources/read 回 data.retryable 为 false 的 -32603。
//! OUTPUT_TOO_LARGE 的消息点名起约束的上限：CADPEEK_MCP_RESULT_MB、CADPEEK_MCP_OUTPUT_MB，
//! 或说明 32 MiB 消息上限不可调。CADPEEK_MCP_STRUCTURED=0 时结果不带 structuredContent，只按 text 一份计量。
use serde_json::{json, Map, Value};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢请求为 canteen.dwg 上的 cad_measure {loops, no_vertices, limit: 0}（debug 构建约 7.8 s），120 s ≥ 15×
const LIVENESS: Duration = Duration::from_secs(120);

/// 失败消息引用的服务端 stderr 末尾字节数
const STDERR_TAIL: usize = 4096;

const MIB: usize = 1 << 20;

/// 不带 structuredContent 的协议版本（v11.3 结果形态）
const PLAIN: &str = "2024-11-05";
/// 核心工具成功结果附带 structuredContent 的协议版本
const STRUCTURED: &str = "2025-06-18";

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 CADPEEK_MCP_RESULT_MB、CADPEEK_MCP_OUTPUT_MB）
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

/// 资源 URI 中的路径编码：保留 RFC 3986 非保留字符（字母、数字、-._~）与 /，其余字节编码为大写 %XX
fn encode_path(path: &str) -> String {
    path.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

/// 合成大图 big.dxf：5000 个 TEXT（图层 0，字高 2.5），文字值各为 200 个 ASCII 字符（5 位序号 + 195 个 x），
/// 插入点按 100 列网格排布、互不相同。cad_query {limit: 0} 的整帧远超 1 MiB
fn write_big_dxf(dir: &Path) -> PathBuf {
    let mut dxf = String::from(DXF_HEAD);
    for i in 0..5000u32 {
        let (x, y) = (f64::from(i % 100) * 10.0, f64::from(i / 100) * 10.0);
        let value = format!("{i:05}{}", "x".repeat(195));
        write!(dxf, "0\nTEXT\n8\n0\n10\n{x:.1}\n20\n{y:.1}\n30\n0.0\n40\n2.5\n1\n{value}\n")
            .expect("format TEXT entity");
    }
    dxf.push_str(DXF_TAIL);
    let path = dir.join("big.dxf");
    std::fs::write(&path, dxf).expect("write big.dxf");
    path
}

/// 一个 MCP 会话：在封闭环境上再设置 env；protocol 为 Some 时先发 initialize（id 0），然后依次发
/// tools/call（id, 工具, 参数），关闭 stdin 后读完输出、等待退出并断言退出码 0，返回全部输出行（原始文本）
fn mcp_session(env: &[(&str, &str)], protocol: Option<&str>, calls: &[(u64, &str, Value)]) -> Vec<String> {
    let mut session = LiveSession::start(env);
    if let Some(version) = protocol {
        session.send(&initialize_request(version));
    }
    for (id, tool, arguments) in calls {
        session.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        }));
    }
    // 关闭 stdin（EOF）：服务端答完已收到的请求后退出
    session.close()
}

/// id 0 的 initialize 请求
fn initialize_request(protocol: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "initialize",
        "params": {
            "protocolVersion": protocol,
            "capabilities": {},
            "clientInfo": {"name": "mcp_result_limit", "version": "0"}
        }
    })
}

/// 按 id 取唯一的响应行（原始文本）
fn response_line(lines: &[String], id: u64) -> &str {
    let mut matching = lines.iter().filter(|line| {
        let resp: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}), {} bytes", line.len()));
        resp.get("id") == Some(&json!(id))
    });
    let line = matching
        .next()
        .unwrap_or_else(|| panic!("no MCP response with id {id} among {} lines", lines.len()));
    assert!(matching.next().is_none(), "more than one MCP response with id {id}");
    line
}

/// 响应行的 result 对象
fn result_of(line: &str) -> Map<String, Value> {
    let resp: Value = serde_json::from_str(line).expect("MCP response line is JSON");
    match resp.get("result") {
        Some(Value::Object(result)) => result.clone(),
        _ => panic!("MCP response has no result object (error: {:?})", resp.get("error")),
    }
}

/// result.content[0].text 解析后的 JSON
fn text_of(result: &Map<String, Value>) -> Value {
    let text = result
        .get("content")
        .and_then(|content| content.get(0))
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str)
        .expect("result.content[0].text is a string");
    serde_json::from_str(text).expect("result.content[0].text is JSON")
}

/// 断言对象含这些键（preserve_order 下缺键索引返回 Null，先确认键存在再比较取值）
fn assert_keys(value: &Value, keys: &[&str], tag: &str) {
    let obj = value
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: not a JSON object"));
    for key in keys {
        assert!(obj.contains_key(*key), "{tag}: missing {key}");
    }
}

/// OUTPUT_TOO_LARGE 错误体的键
const TOO_LARGE_KEYS: [&str; 7] = [
    "error_code",
    "executed",
    "side_effects",
    "result_bytes",
    "limit_bytes",
    "degraded_reasons",
    "degraded_hints",
];

/// 错误体 degraded_hints[0].suggested_call（逐层先确认键存在）
fn suggested_call<'a>(error: &'a Value, tag: &str) -> &'a Value {
    assert_keys(error, &["degraded_hints"], tag);
    let hint = error["degraded_hints"]
        .as_array()
        .and_then(|hints| hints.first())
        .unwrap_or_else(|| panic!("{tag}: degraded_hints is not a non-empty array"));
    assert_keys(hint, &["suggested_call"], tag);
    &hint["suggested_call"]
}

/// cad_query 的收窄 limit：max(1, returned × L × 8 / (N × 10))，L 为 1 MiB 上限、N 为错误体的 result_bytes（整数运算）
fn narrowed_limit(returned: u64, result_bytes: u64) -> u64 {
    (returned * MIB as u64 * 8 / (result_bytes * 10)).max(1)
}

/// JSON 值中嵌入的临时目录绝对路径替换为 <tmp>（断言消息不输出临时路径）
fn mask_tmp(value: &Value, tmp: &Path) -> Value {
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    let masked = value.to_string().replace(&quoted[1..quoted.len() - 1], "<tmp>");
    serde_json::from_str(&masked).expect("masked value is JSON")
}

/// 上限 1 MiB 时，结果超限的只读查询返回 isError 的 OUTPUT_TOO_LARGE：不带 structuredContent，
/// result_bytes 等于上限 64 MiB 时同一调用的整帧字节数，doc_id 与同会话小查询的 doc_id 相同，响应行不超过上限；
/// suggested_call 把 limit 0 换成 max(1, returned × L × 8 / (N × 10))（returned 取自上限 64 MiB 的同一调用）
#[test]
fn pure_read_over_limit_returns_output_too_large() {
    let tmp = hermetic_tempdir();
    let big = write_big_dxf(tmp.path());
    let file = path_str(&big);
    let everything = json!({"file": file, "limit": 0});

    // 前置：上限 64 MiB 时同一调用成功且整帧超过 1 MiB（否则下面的超限断言是空的）
    let lines = mcp_session(
        &[("CADPEEK_MCP_RESULT_MB", "64")],
        Some(STRUCTURED),
        &[(1, "cad_query", everything.clone())],
    );
    let full = response_line(&lines, 1);
    assert!(full.len() > MIB, "full frame is only {} bytes", full.len());
    assert_eq!(result_of(full).get("isError"), Some(&json!(false)), "cad_query limit 0 at 64 MiB");

    let lines = mcp_session(
        &[("CADPEEK_MCP_RESULT_MB", "1")],
        Some(STRUCTURED),
        &[(1, "cad_query", everything), (2, "cad_query", json!({"file": file, "limit": 1}))],
    );
    let line = response_line(&lines, 1);
    assert!(line.len() <= MIB, "error frame of {} bytes", line.len());
    let result = result_of(line);
    assert_eq!(result.get("isError"), Some(&json!(true)), "cad_query limit 0 at 1 MiB");
    assert!(!result.contains_key("structuredContent"), "an isError result carries structuredContent");
    let error = text_of(&result);
    assert_keys(&error, &TOO_LARGE_KEYS, "OUTPUT_TOO_LARGE");
    assert_keys(&error, &["doc_id"], "OUTPUT_TOO_LARGE");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    assert_eq!(error["executed"], true);
    assert_eq!(error["side_effects"], false);
    assert_eq!(error["limit_bytes"], MIB);
    assert_eq!(error["result_bytes"], full.len(), "result_bytes is the full frame size");
    let all = text_of(&result_of(full));
    assert_keys(&all, &["returned"], "cad_query limit 0 at 64 MiB");
    let returned = all["returned"].as_u64().expect("returned is an integer");
    let result_bytes = error["result_bytes"].as_u64().expect("result_bytes is an integer");
    let expected = json!({
        "tool": "cad_query",
        "arguments": {"file": file, "limit": narrowed_limit(returned, result_bytes)}
    });
    assert_eq!(
        mask_tmp(suggested_call(&error, "OUTPUT_TOO_LARGE"), tmp.path()),
        mask_tmp(&expected, tmp.path()),
        "suggested_call"
    );

    let small = result_of(response_line(&lines, 2));
    assert_eq!(small.get("isError"), Some(&json!(false)), "cad_query limit 1 at 1 MiB");
    assert!(small.contains_key("structuredContent"), "the session negotiated structured output");
    let small = text_of(&small);
    assert_keys(&small, &["doc_id"], "cad_query limit 1");
    assert!(small["doc_id"].is_string(), "cad_query limit 1: doc_id is a string");
    assert_eq!(error["doc_id"], small["doc_id"]);
}

/// 同一调用的整帧在 2024-11-05 会话中落在 (0.6 MiB, 0.95 MiB)，在 2025-06-18 会话中因
/// text 与 structuredContent 双发超过 1 MiB：上限 1 MiB 时前者成功、后者 OUTPUT_TOO_LARGE，
/// 且 result_bytes 等于双发整帧的字节数
#[test]
fn structured_session_counts_both_copies() {
    let tmp = hermetic_tempdir();
    let big = write_big_dxf(tmp.path());
    let file = path_str(&big);
    let roomy = [("CADPEEK_MCP_RESULT_MB", "64")];
    let tight = [("CADPEEK_MCP_RESULT_MB", "1")];
    let query = |env: &[(&str, &str)], protocol: &str, limit: usize| {
        let lines = mcp_session(env, Some(protocol), &[(1, "cad_query", json!({"file": file, "limit": limit}))]);
        let line = response_line(&lines, 1);
        (line.len(), result_of(line))
    };

    // limit 0 的整帧字节数 / total 估计每条实体的平均字节数，取整帧约 0.8 MiB 的 limit
    let (all_len, all) = query(&roomy, PLAIN, 0);
    let all = text_of(&all);
    assert_keys(&all, &["total"], "cad_query limit 0");
    let total = all["total"].as_u64().expect("total is an integer") as usize;
    let target = MIB * 8 / 10;
    let (low, high) = (MIB * 6 / 10, MIB * 95 / 100);
    let mut limit = target * total / all_len;
    let (mut plain_len, _) = query(&roomy, PLAIN, limit);
    if plain_len <= low || plain_len >= high {
        limit = limit * target / plain_len;
        plain_len = query(&roomy, PLAIN, limit).0;
    }
    assert!(
        plain_len > low && plain_len < high,
        "limit {limit}: plain frame of {plain_len} bytes is outside ({low}, {high})"
    );

    // 前置：2025-06-18 会话中同一调用的双发整帧确实超过 1 MiB
    let (structured_len, structured) = query(&roomy, STRUCTURED, limit);
    assert!(structured.contains_key("structuredContent"), "2025-06-18 result lacks structuredContent");
    assert!(structured_len > MIB, "structured frame is only {structured_len} bytes");

    let (_, plain) = query(&tight, PLAIN, limit);
    assert_eq!(plain.get("isError"), Some(&json!(false)), "2024-11-05 at 1 MiB");
    let (over_len, over) = query(&tight, STRUCTURED, limit);
    assert!(over_len <= MIB, "error frame of {over_len} bytes");
    assert_eq!(over.get("isError"), Some(&json!(true)), "2025-06-18 at 1 MiB");
    assert!(!over.contains_key("structuredContent"), "an isError result carries structuredContent");
    let error = text_of(&over);
    assert_keys(&error, &TOO_LARGE_KEYS, "OUTPUT_TOO_LARGE");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    assert_eq!(error["result_bytes"], structured_len, "result_bytes counts both copies");
    assert_eq!(error["limit_bytes"], MIB);
}

/// save_context 已写入 .maiyulao-context.toml 的超限调用返回 isError false 的压缩回执：
/// executed、output_truncated 为 true，omitted 列出 entities，degraded_reasons 以 output_too_large 结尾、
/// degraded_hints 与其等长；2025-06-18 会话中 structuredContent 的原始字节等于 text
#[test]
fn side_effect_over_limit_returns_compact_receipt() {
    let tmp = hermetic_tempdir();
    let big = write_big_dxf(tmp.path());
    let file = path_str(&big);
    let context = tmp.path().join(".maiyulao-context.toml");
    for protocol in [PLAIN, STRUCTURED] {
        if context.exists() {
            std::fs::remove_file(&context).expect("remove the context saved by the previous session");
        }
        let lines = mcp_session(
            &[("CADPEEK_MCP_RESULT_MB", "1")],
            Some(protocol),
            &[(1, "cad_query", json!({"file": file, "limit": 0, "save_context": true}))],
        );
        let line = response_line(&lines, 1);
        assert!(line.len() <= MIB, "{protocol}: receipt frame of {} bytes", line.len());
        let result = result_of(line);
        assert_eq!(result.get("isError"), Some(&json!(false)), "{protocol}: isError");
        let receipt = text_of(&result);
        assert_keys(
            &receipt,
            &[
                "ok",
                "doc_id",
                "degraded",
                "degraded_reasons",
                "degraded_hints",
                "executed",
                "output_truncated",
                "omitted",
                "result_bytes",
                "limit_bytes",
            ],
            protocol,
        );
        assert_eq!(receipt["ok"], true);
        assert!(receipt["doc_id"].is_string(), "{protocol}: doc_id is kept");
        assert_eq!(receipt["executed"], true);
        assert_eq!(receipt["output_truncated"], true);
        assert_eq!(receipt["degraded"], true);
        let omitted = receipt["omitted"].as_array().expect("omitted is an array");
        assert!(omitted.contains(&json!("entities")), "{protocol}: omitted {omitted:?}");
        let reasons = receipt["degraded_reasons"].as_array().expect("degraded_reasons is an array");
        assert_eq!(reasons.last(), Some(&json!("output_too_large")), "{protocol}");
        let hints = receipt["degraded_hints"].as_array().expect("degraded_hints is an array");
        assert_eq!(hints.len(), reasons.len(), "{protocol}: one hint per reason");
        for (i, hint) in hints.iter().enumerate() {
            assert_keys(hint, &["suggested_call"], protocol);
            assert!(hint["suggested_call"].is_null(), "{protocol}: receipt degraded_hints[{i}] suggests a call");
        }
        assert_eq!(receipt["limit_bytes"], MIB);
        assert!(receipt["result_bytes"].as_u64().is_some_and(|n| n > MIB as u64), "{protocol}: result_bytes");
        if protocol == STRUCTURED {
            let raw = line
                .split_once("],\"structuredContent\":")
                .and_then(|(_, rest)| rest.strip_suffix(",\"isError\":false}}"))
                .expect("frame is content, structuredContent, isError false in order");
            let text = result
                .get("content")
                .and_then(|content| content.get(0))
                .and_then(|block| block.get("text"))
                .and_then(Value::as_str)
                .expect("content[0].text is a string");
            assert!(raw == text, "structuredContent bytes differ from content[0].text");
        } else {
            assert!(!result.contains_key("structuredContent"), "2024-11-05 receipt carries structuredContent");
        }
        assert!(context.is_file(), "{protocol}: .maiyulao-context.toml was not saved");
    }
}

/// CADPEEK_MCP_RESULT_MB=64 时有效上限仍不超过在途容量 CADPEEK_MCP_OUTPUT_MB=1：limit_bytes 为 1 MiB，
/// 消息点名起约束的 CADPEEK_MCP_OUTPUT_MB、不提 CADPEEK_MCP_RESULT_MB
#[test]
fn result_limit_is_capped_by_output_capacity() {
    let tmp = hermetic_tempdir();
    let big = write_big_dxf(tmp.path());
    let lines = mcp_session(
        &[("CADPEEK_MCP_OUTPUT_MB", "1"), ("CADPEEK_MCP_RESULT_MB", "64")],
        None,
        &[(1, "cad_query", json!({"file": path_str(&big), "limit": 0}))],
    );
    let result = result_of(response_line(&lines, 1));
    assert_eq!(result.get("isError"), Some(&json!(true)), "cad_query limit 0");
    let error = text_of(&result);
    assert_keys(&error, &TOO_LARGE_KEYS, "OUTPUT_TOO_LARGE");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    assert_eq!(error["limit_bytes"], MIB);
    assert!(error["result_bytes"].as_u64().is_some_and(|n| n > MIB as u64), "result_bytes");
    assert_keys(&error, &["message"], "OUTPUT_TOO_LARGE");
    let message = error["message"].as_str().expect("message is a string");
    assert!(
        message.ends_with("narrow the request or raise CADPEEK_MCP_OUTPUT_MB"),
        "message: {message}"
    );
    assert!(!message.contains("CADPEEK_MCP_RESULT_MB"), "message: {message}");
}

/// CADPEEK_MCP_RESULT_MB=0 视为未设置，有效上限按默认 6 MiB 计算。canteen.dwg（公开样本）上 cad_query
/// {file, limit: 0} 的整帧在 (6 MiB, 32 MiB] 内（前置：上限 64 MiB 时同一调用成功）。2024-11-05 会话中设
/// CADPEEK_MCP_RESULT_MB=0：title_block-iso.dwg 上默认参数的 cad_query 与 query/texts 资源读取照常成功；canteen 调用
/// 返回 OUTPUT_TOO_LARGE，limit_bytes 为 6 MiB、result_bytes 为上述整帧的字节数；三个响应行都与不设置该变量的
/// 会话逐字节相同
#[test]
fn zero_result_limit_means_the_default() {
    let tmp = hermetic_tempdir();
    let source = stage(tmp.path(), "title_block-iso.dwg");
    let canteen = stage(tmp.path(), "canteen.dwg");
    let everything = json!({"file": path_str(&canteen), "limit": 0});

    // 前置：上限 64 MiB 时同一调用（同一 id）成功，整帧在 (6 MiB, 32 MiB] 内——否则区分不出默认 6 MiB 与不设上限
    let lines = mcp_session(&[("CADPEEK_MCP_RESULT_MB", "64")], Some(PLAIN), &[(2, "cad_query", everything.clone())]);
    let full = response_line(&lines, 2);
    assert!(full.len() > 6 * MIB && full.len() <= 32 * MIB, "full frame of {} bytes", full.len());
    assert_eq!(result_of(full).get("isError"), Some(&json!(false)), "cad_query limit 0 at 64 MiB");

    let uri = format!("maiyulao-cad://query/texts/0/{}", encode_path(path_str(&source)));
    let answers = |env: &[(&str, &str)]| -> Vec<String> {
        let mut session = LiveSession::spawn(env, PLAIN);
        let answers = vec![
            session.call(1, "cad_query", &json!({"file": path_str(&source)})),
            session.call(2, "cad_query", &everything),
            session.request(&json!({"jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": {"uri": uri}})),
        ];
        session.finish();
        answers
    };
    let zero = answers(&[("CADPEEK_MCP_RESULT_MB", "0")]);
    let small = result_of(&zero[0]);
    assert_eq!(small.get("isError"), Some(&json!(false)), "cad_query with CADPEEK_MCP_RESULT_MB=0");
    let error = text_of(&result_of(&zero[1]));
    assert_keys(&error, &TOO_LARGE_KEYS, "OUTPUT_TOO_LARGE");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    assert_eq!(error["limit_bytes"], 6 * MIB);
    assert_eq!(error["result_bytes"], full.len(), "result_bytes is the full frame size");
    let read: Value = serde_json::from_str(&zero[2]).expect("resources/read response is JSON");
    assert_keys(&read, &["result"], "resources/read with CADPEEK_MCP_RESULT_MB=0");

    let unset = answers(&[]);
    for (i, (zero, unset)) in zero.iter().zip(&unset).enumerate() {
        assert!(zero == unset, "response {} differs between CADPEEK_MCP_RESULT_MB=0 and unset", i + 1);
    }
}

/// CADPEEK_MCP_OUTPUT_MB=0 时在途容量为 0，任何结果帧都放不下：tools/call 回 JSON-RPC -32002，
/// data 为 {retryable: false, executed: true}；resources/read 回 -32603，data.retryable 为 false，
/// data.error 为 OUTPUT_TOO_LARGE 且消息以 raise CADPEEK_MCP_OUTPUT_MB 结尾；之后 ping 照常应答
#[test]
fn zero_output_capacity_rejects_every_result() {
    let tmp = hermetic_tempdir();
    let source = stage(tmp.path(), "title_block-iso.dwg");
    let file = path_str(&source);
    let mut session = LiveSession::spawn(&[("CADPEEK_MCP_OUTPUT_MB", "0")], PLAIN);

    let call: Value = serde_json::from_str(&session.call(1, "cad_query", &json!({"file": file})))
        .expect("cad_query response is JSON");
    assert_keys(&call, &["error"], "cad_query");
    assert_eq!(call.pointer("/error/code"), Some(&json!(-32002)), "cad_query error code");
    assert_eq!(
        call.pointer("/error/data"),
        Some(&json!({"retryable": false, "executed": true})),
        "cad_query error data"
    );

    let uri = format!("maiyulao-cad://query/texts/0/{}", encode_path(file));
    let read = session.request(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "resources/read",
        "params": {"uri": uri}
    }));
    let read: Value = serde_json::from_str(&read).expect("resources/read response is JSON");
    assert_keys(&read, &["error"], "resources/read");
    assert_eq!(read.pointer("/error/code"), Some(&json!(-32603)), "resources/read error code");
    let data = &read["error"]["data"];
    assert_keys(data, &["retryable", "error"], "resources/read error.data");
    assert_eq!(data["retryable"], false, "resources/read error.data.retryable");
    let error = &data["error"];
    assert_keys(error, &["error_code", "message"], "resources/read error.data.error");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    let message = error["message"].as_str().expect("message is a string");
    assert!(message.ends_with("raise CADPEEK_MCP_OUTPUT_MB"), "message: {message}");

    let ping: Value = serde_json::from_str(&session.request(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"})))
        .expect("ping response is JSON");
    assert_keys(&ping, &["result"], "ping");
    assert_eq!(ping["result"], json!({}), "ping result");
    session.finish();
}

/// 交互式 MCP 会话：在封闭环境上再设置 env，initialize 后一次只发一个请求，读到同 id 的响应行再发下一个，
/// 因此可以在同一会话内按上一个响应构造下一个请求。stdout 由读线程逐行送入 mpsc，stderr 由另一个读线程读到 EOF
struct LiveSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

impl LiveSession {
    /// 启动 `maiyulao-cad mcp`，不发 initialize
    fn start(env: &[(&str, &str)]) -> Self {
        // 输出写进各用例自己的临时目录，与 MCP 输出沙箱无关，故放开外部输出
        let mut child = hermetic_cmd()
            .args(["mcp", "--profile", "core", "--allow-external-output"])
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
        LiveSession {
            child,
            stdin,
            lines,
            stderr: Some(stderr),
        }
    }

    /// 启动并以 protocol 发送 initialize，断言协商结果等于 protocol
    fn spawn(env: &[(&str, &str)], protocol: &str) -> Self {
        let mut session = LiveSession::start(env);
        let init = session.request(&initialize_request(protocol));
        let init: Value = serde_json::from_str(&init).expect("initialize response is JSON");
        assert_eq!(init.pointer("/result/protocolVersion"), Some(&json!(protocol)), "negotiated protocol version");
        session
    }

    /// 写一行请求（UTF-8 JSON、换行分隔）
    fn send(&mut self, req: &Value) {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        if let Err(e) = writeln!(stdin, "{req}").and_then(|()| stdin.flush()) {
            let tail = self.stderr_tail();
            panic!("write MCP request: {e}; server stderr tail: {tail}");
        }
    }

    /// 下一行输出（不含换行符）；stdout 已关闭时为 None。recv_timeout 只作存活性守卫
    fn next_line(&mut self) -> Option<String> {
        match self.lines.recv_timeout(LIVENESS) {
            Ok(line) => Some(line.expect("MCP stdout line is UTF-8")),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                let tail = self.stderr_tail();
                panic!("MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言); server stderr tail: {tail}")
            }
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

    /// 写一行请求，读取输出行直到 id 相同的响应，返回该行（原始文本，不含换行符）
    fn request(&mut self, req: &Value) -> String {
        self.send(req);
        loop {
            let Some(line) = self.next_line() else {
                let tail = self.stderr_tail();
                panic!("MCP server closed stdout before answering id {}; server stderr tail: {tail}", req["id"]);
            };
            let resp: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}), {} bytes", line.len()));
            if resp.get("id") == req.get("id") {
                return line;
            }
        }
    }

    fn call(&mut self, id: u64, tool: &str, arguments: &Value) -> String {
        self.request(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        }))
    }

    /// 关闭 stdin（EOF）→ 读完剩余输出行 → try_wait 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0，
    /// 返回剩余输出行
    fn close(mut self) -> Vec<String> {
        drop(self.stdin.take());
        let mut rest = Vec::new();
        while let Some(line) = self.next_line() {
            rest.push(line);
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
        rest
    }

    /// 关闭会话，断言最后一个响应之后没有多余输出
    fn finish(self) {
        let rest = self.close();
        assert!(
            rest.iter().all(|line| line.trim().is_empty()),
            "unexpected extra MCP output after the last response"
        );
    }
}

/// 测试中途 panic 时也回收 MCP 子进程；drop 中不能再 panic，故忽略结果
impl Drop for LiveSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 用 tools/list 中该工具的 inputSchema 校验建议调用：required 的键都在 arguments 中；arguments 的每个键都在
/// properties 中，且值的 JSON 类型属于该属性的 type（字符串或字符串数组，整数也属于 number）
fn check_input_schema(tools: &Value, call: &Value, tag: &str) {
    assert_keys(call, &["tool", "arguments"], tag);
    let tool = call["tool"].as_str().expect("suggested_call.tool is a string");
    let schema = tools
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .and_then(|tools| tools.iter().find(|t| t.get("name") == Some(&json!(tool))))
        .and_then(|t| t.get("inputSchema"))
        .unwrap_or_else(|| panic!("{tag}: tools/list has no inputSchema for {tool}"));
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("{tag}: {tool} inputSchema has no properties"));
    let arguments = call["arguments"]
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: suggested_call.arguments is not an object"));
    for required in schema.get("required").and_then(Value::as_array).into_iter().flatten() {
        let key = required.as_str().expect("required entries are strings");
        assert!(arguments.contains_key(key), "{tag}: required {key} missing from the suggested arguments");
    }
    for (key, value) in arguments {
        let declared = properties
            .get(key)
            .and_then(|p| p.get("type"))
            .unwrap_or_else(|| panic!("{tag}: {key} has no typed property in the {tool} inputSchema"));
        let allowed: Vec<&str> = match declared {
            Value::String(t) => vec![t.as_str()],
            Value::Array(types) => types.iter().filter_map(Value::as_str).collect(),
            _ => panic!("{tag}: {tool}.{key} type is neither a string nor an array"),
        };
        let actual = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_u64() || n.is_i64() => "integer",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        assert!(
            allowed.contains(&actual) || (actual == "integer" && allowed.contains(&"number")),
            "{tag}: {key} is {actual}, the {tool} inputSchema allows {allowed:?}"
        );
    }
}

/// 上限 1 MiB（L = 1048576），2024-11-05 与 2025-06-18 各一个会话：超限只读调用的 suggested_call 按请求自身参数收窄
/// ——(a) cad_query {file, limit: 0}：limit 原位换成 max(1, returned × L × 8 / (N × 10))（returned 取自上限 64 MiB
/// 会话的同一调用，N 为错误体的 result_bytes）；(b) cad_inspect {file, full: true}：先断言超限，budget_tokens 追加在
/// 末尾，2024-11-05 为 L × 8 / 40 = 209715，2025-06-18（text 与 structuredContent 双发）为 L × 8 / 80 = 104857；
/// (c) 建议通过 tools/list 中该工具的 inputSchema 校验；(d) 在同一会话按建议原样重放，isError 为 false
#[test]
fn output_too_large_suggests_a_narrower_call() {
    let tmp = hermetic_tempdir();
    let big = write_big_dxf(tmp.path());
    let file = path_str(&big);
    let everything = json!({"file": file, "limit": 0});

    let roomy = [("CADPEEK_MCP_RESULT_MB", "64")];
    let lines = mcp_session(&roomy, Some(PLAIN), &[(1, "cad_query", everything.clone())]);
    let all = result_of(response_line(&lines, 1));
    assert_eq!(all.get("isError"), Some(&json!(false)), "cad_query limit 0 at 64 MiB");
    let all = text_of(&all);
    assert_keys(&all, &["returned"], "cad_query limit 0 at 64 MiB");
    let returned = all["returned"].as_u64().expect("returned is an integer");

    for (protocol, budget_tokens) in [(PLAIN, 209_715u64), (STRUCTURED, 104_857)] {
        let mut session = LiveSession::spawn(&[("CADPEEK_MCP_RESULT_MB", "1")], protocol);
        let tools = session.request(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        let tools: Value = serde_json::from_str(&tools).expect("tools/list response is JSON");
        let cases = [
            (2, "cad_query", everything.clone()),
            (3, "cad_inspect", json!({"file": file, "full": true})),
        ];
        for (id, tool, arguments) in cases {
            let tag = format!("{protocol} {tool}");
            let line = session.call(id, tool, &arguments);
            assert!(line.len() <= MIB, "{tag}: error frame of {} bytes", line.len());
            let result = result_of(&line);
            assert_eq!(result.get("isError"), Some(&json!(true)), "{tag}: not over the 1 MiB limit");
            let error = text_of(&result);
            assert_keys(&error, &TOO_LARGE_KEYS, &tag);
            assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE", "{tag}");
            assert_eq!(error["limit_bytes"], MIB, "{tag}");
            let result_bytes = error["result_bytes"].as_u64().expect("result_bytes is an integer");
            assert!(result_bytes > MIB as u64, "{tag}: result_bytes {result_bytes}");
            let narrowed = if tool == "cad_query" {
                json!({"file": file, "limit": narrowed_limit(returned, result_bytes)})
            } else {
                json!({"file": file, "full": true, "budget_tokens": budget_tokens})
            };
            let suggested = suggested_call(&error, &tag);
            assert_eq!(
                mask_tmp(suggested, tmp.path()),
                mask_tmp(&json!({"tool": tool, "arguments": narrowed}), tmp.path()),
                "{tag}: suggested_call"
            );
            let order = |v: &Value| -> Vec<String> {
                v.as_object().expect("arguments object").keys().cloned().collect()
            };
            assert_eq!(order(&suggested["arguments"]), order(&narrowed), "{tag}: argument order");
            check_input_schema(&tools, suggested, &tag);

            let replay = result_of(&session.call(id + 10, tool, &suggested["arguments"]));
            assert_eq!(replay.get("isError"), Some(&json!(false)), "{tag}: replaying suggested_call failed");
        }
        session.finish();
    }
}

/// 成功结果的最后一个键是 executed: true
fn assert_executed_last(result: &Map<String, Value>, tag: &str) {
    assert_eq!(result.get("isError"), Some(&json!(false)), "{tag}: isError");
    let value = text_of(result);
    let obj = value.as_object().unwrap_or_else(|| panic!("{tag}: not a JSON object"));
    assert_eq!(obj.keys().last().map(String::as_str), Some("executed"), "{tag}: last key");
    assert_eq!(obj.get("executed"), Some(&json!(true)), "{tag}: executed");
}

/// 失败结果带 executed（error_code 先于 executed 断言）
fn assert_failure(result: &Map<String, Value>, code: &str, executed: bool, tag: &str) {
    assert_eq!(result.get("isError"), Some(&json!(true)), "{tag}: isError");
    let error = text_of(result);
    assert_keys(&error, &["error_code", "executed"], tag);
    assert_eq!(error["error_code"], code, "{tag}: error_code");
    assert_eq!(error["executed"], executed, "{tag}: executed");
}

/// cad_annotate 的每个结果都带 executed：审阅、新建与编辑成功时为最后一个键 true；输出已存在、
/// 输入不存在、参数类型错误这些发布前的失败为 false；输出已发布后保存上下文失败
/// （输入目录下预先放一个名为 .maiyulao-context.toml 的目录：读取规则包时只认文件、会跳过它，
/// 保存时无法替换目录）为 true，且输出文件已存在
#[test]
fn annotate_reports_executed() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let source = stage(dir, "title_block-iso.dwg");
    let file = path_str(&source);
    let notes = json!([{"x": 10, "y": 20, "message": "check"}]);
    let reviewed = dir.join("reviewed.dxf");
    let created = dir.join("created.dxf");
    let taken = dir.join("taken.dxf");
    std::fs::write(&taken, "occupied").expect("write taken.dxf");
    let missing = dir.join("missing.dwg");
    let rejected = dir.join("rejected.dxf");
    let late_dir = dir.join("late");
    std::fs::create_dir(&late_dir).expect("create late directory");
    let late_source = stage(&late_dir, "title_block-iso.dwg");
    std::fs::create_dir(late_dir.join(".maiyulao-context.toml")).expect("create context directory");
    let late_out = late_dir.join("late.dxf");
    let spec = json!({
        "units": "m",
        "blocks": [{"name": "Mark", "entities": [{"type": "circle", "center": [0, 0], "radius": 1}]}],
        "entities": [{"type": "insert", "block": "Mark", "at": [2, 2]}]
    });

    let lines = mcp_session(
        &[],
        None,
        &[
            (1, "cad_annotate", json!({"file": file, "out": path_str(&reviewed), "notes": notes})),
            (2, "cad_annotate", json!({"create": spec, "out": path_str(&created)})),
            (3, "cad_annotate", json!({"create": spec, "out": path_str(&taken)})),
            (4, "cad_annotate", json!({"file": path_str(&missing), "out": path_str(&rejected), "notes": notes})),
            (
                5,
                "cad_annotate",
                json!({"file": file, "out": path_str(&rejected), "notes": notes, "include_audit": "yes"}),
            ),
            (
                6,
                "cad_annotate",
                json!({
                    "file": path_str(&late_source),
                    "out": path_str(&late_out),
                    "notes": notes,
                    "save_context": true
                }),
            ),
        ],
    );
    assert_executed_last(&result_of(response_line(&lines, 1)), "review");
    assert!(reviewed.is_file(), "review output was not written");
    assert_executed_last(&result_of(response_line(&lines, 2)), "create");
    assert!(created.is_file(), "create output was not written");
    assert_failure(&result_of(response_line(&lines, 3)), "INVALID_ARGS", false, "create onto an existing output");
    assert_eq!(std::fs::read(&taken).expect("read taken.dxf"), b"occupied", "existing output was replaced");
    assert_failure(&result_of(response_line(&lines, 4)), "FILE_NOT_FOUND", false, "review of a missing input");
    assert_failure(&result_of(response_line(&lines, 5)), "INVALID_ARGS", false, "review with a mistyped argument");
    assert!(!rejected.exists(), "a failed review wrote its output");
    assert_failure(&result_of(response_line(&lines, 6)), "RUNTIME_ERROR", true, "context save after publishing");
    assert!(late_out.is_file(), "output published before the context save is missing");

    // 编辑：先查询新建图纸里唯一的块参照，再把它平移
    let lines = mcp_session(
        &[],
        None,
        &[(1, "cad_query", json!({"file": path_str(&created), "instances": true, "layout": "Model"}))],
    );
    let listed = text_of(&result_of(response_line(&lines, 1)));
    assert_keys(&listed, &["snapshot_version", "instances"], "instances of the created drawing");
    let instances = listed["instances"].as_array().expect("instances is an array");
    assert_eq!(instances.len(), 1, "the created drawing has one insert");
    assert_keys(&instances[0], &["raw_block_name", "handle_hex"], "instance");
    let edit = json!({
        "snapshot_version": listed["snapshot_version"],
        "operations": [{
            "op": "move_insert",
            "block": instances[0]["raw_block_name"],
            "handle_hex": instances[0]["handle_hex"],
            "delta": [1, 0]
        }]
    });
    let moved = dir.join("moved.dxf");
    let lines = mcp_session(
        &[],
        None,
        &[(1, "cad_annotate", json!({"file": path_str(&created), "edit": edit, "out": path_str(&moved)}))],
    );
    assert_executed_last(&result_of(response_line(&lines, 1)), "edit");
    assert!(moved.is_file(), "edit output was not written");
}

/// 超限后按建议重放：isError false，或仍为 OUTPUT_TOO_LARGE 但 result_bytes 严格小于第一次的 first_bytes
fn assert_replay_narrower(replay: &Map<String, Value>, first_bytes: u64, tag: &str) {
    if replay.get("isError") == Some(&json!(false)) {
        return;
    }
    assert_eq!(replay.get("isError"), Some(&json!(true)), "{tag}: replay isError");
    let error = text_of(replay);
    assert_keys(&error, &["error_code", "result_bytes"], tag);
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE", "{tag}: replay error_code");
    let bytes = error["result_bytes"].as_u64().expect("result_bytes is an integer");
    assert!(bytes < first_bytes, "{tag}: replay result_bytes {bytes} is not below {first_bytes}");
}

/// canteen.dwg（公开样本）上 cad_query {file, limit: 10000000}：limit 远大于实际返回的行数。上限 1 MiB 的
/// 2024-11-05 会话中超限，suggested_call 只把 limit 换成小于 returned 的正整数（returned 取自上限 64 MiB 的同一调用，
/// 不硬编码），其余键与键序不变，并通过 tools/list 的 inputSchema 校验；在同一会话按建议重放：isError false，
/// 或仍为 OUTPUT_TOO_LARGE 但 result_bytes 严格小于第一次
#[test]
fn suggested_query_call_narrows_below_returned() {
    let tmp = hermetic_tempdir();
    let canteen = stage(tmp.path(), "canteen.dwg");
    let file = path_str(&canteen);
    let request = json!({"file": file, "limit": 10_000_000});

    let mut probe = LiveSession::spawn(&[("CADPEEK_MCP_RESULT_MB", "64")], PLAIN);
    let all = result_of(&probe.call(1, "cad_query", &request));
    probe.finish();
    assert_eq!(all.get("isError"), Some(&json!(false)), "cad_query limit 10000000 at 64 MiB");
    let all = text_of(&all);
    assert_keys(&all, &["returned"], "cad_query limit 10000000 at 64 MiB");
    let returned = all["returned"].as_u64().expect("returned is an integer");

    let mut session = LiveSession::spawn(&[("CADPEEK_MCP_RESULT_MB", "1")], PLAIN);
    let tools = session.request(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tools: Value = serde_json::from_str(&tools).expect("tools/list response is JSON");
    let first = result_of(&session.call(2, "cad_query", &request));
    assert_eq!(first.get("isError"), Some(&json!(true)), "cad_query limit 10000000 at 1 MiB");
    let error = text_of(&first);
    assert_keys(&error, &TOO_LARGE_KEYS, "cad_query");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    let first_bytes = error["result_bytes"].as_u64().expect("result_bytes is an integer");
    let suggested = suggested_call(&error, "cad_query");
    assert_keys(suggested, &["tool", "arguments"], "cad_query suggested_call");
    assert_eq!(suggested["tool"], "cad_query");
    let arguments = suggested["arguments"].as_object().expect("suggested arguments are an object");
    assert_eq!(arguments.keys().map(String::as_str).collect::<Vec<_>>(), ["file", "limit"], "argument order");
    assert!(arguments.get("file") == Some(&json!(file)), "cad_query: suggested file differs from the request");
    let limit = arguments.get("limit").and_then(Value::as_u64).expect("suggested limit is an integer");
    assert!(limit > 0 && limit < returned, "suggested limit {limit}, returned {returned}");
    check_input_schema(&tools, suggested, "cad_query");

    let replay = result_of(&session.call(3, "cad_query", &suggested["arguments"]));
    assert_replay_narrower(&replay, first_bytes, "cad_query");
    session.finish();
}

/// canteen.dwg 上 cad_measure {file, loops: true, no_vertices: true, limit: 0}：顶点已由 no_vertices 省略。上限 1 MiB 的
/// 2024-11-05 会话中超限，suggested_call 保留 no_vertices: true、不追加 include_vertices，只把 limit 换成正整数，
/// 键序不变；重放：isError false，或仍为 OUTPUT_TOO_LARGE 但 result_bytes 严格小于第一次
#[test]
fn suggested_measure_call_respects_no_vertices() {
    let tmp = hermetic_tempdir();
    let canteen = stage(tmp.path(), "canteen.dwg");
    let file = path_str(&canteen);
    let request = json!({"file": file, "loops": true, "no_vertices": true, "limit": 0});

    let mut session = LiveSession::spawn(&[("CADPEEK_MCP_RESULT_MB", "1")], PLAIN);
    let first = result_of(&session.call(1, "cad_measure", &request));
    assert_eq!(first.get("isError"), Some(&json!(true)), "cad_measure loops at 1 MiB");
    let error = text_of(&first);
    assert_keys(&error, &TOO_LARGE_KEYS, "cad_measure");
    assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
    let first_bytes = error["result_bytes"].as_u64().expect("result_bytes is an integer");
    let suggested = suggested_call(&error, "cad_measure");
    assert_keys(suggested, &["tool", "arguments"], "cad_measure suggested_call");
    assert_eq!(suggested["tool"], "cad_measure");
    let arguments = suggested["arguments"].as_object().expect("suggested arguments are an object");
    assert_eq!(
        arguments.keys().map(String::as_str).collect::<Vec<_>>(),
        ["file", "loops", "no_vertices", "limit"],
        "argument order"
    );
    assert!(!arguments.contains_key("include_vertices"), "cad_measure: include_vertices was suggested");
    assert!(arguments.get("file") == Some(&json!(file)), "cad_measure: suggested file differs from the request");
    assert_eq!(arguments.get("loops"), Some(&json!(true)), "loops is kept");
    assert_eq!(arguments.get("no_vertices"), Some(&json!(true)), "no_vertices is kept");
    let limit = arguments.get("limit").and_then(Value::as_u64).expect("suggested limit is an integer");
    assert!(limit > 0, "suggested limit {limit}");

    let replay = result_of(&session.call(2, "cad_measure", &suggested["arguments"]));
    assert_replay_narrower(&replay, first_bytes, "cad_measure");
    session.finish();
}

/// canteen.dwg（公开样本）上的 cad_query，2025-06-18 会话、CADPEEK_MCP_RESULT_MB=64（有效上限为 32 MiB 消息上限）：
/// (a) 再设 CADPEEK_MCP_STRUCTURED=0 时只按 text 一份计量，{file, limit: 0} 成功返回全部行（returned 等于 total），
/// 不带 structuredContent，整帧在 (6 MiB, 32 MiB] 内；(b) 结构化会话按两份计量，limit 0 与 limit 1000000（远大于实际
/// 行数）都返回 OUTPUT_TOO_LARGE：limit_bytes 为 32 MiB，result_bytes 超过它，消息说明 32 MiB 不可调、不提
/// CADPEEK_MCP_RESULT_MB；suggested_call 只把 limit 换成小于 returned 的正整数，键序不变并通过 tools/list 的
/// inputSchema 校验；在同一会话按建议原样重放成功且带 structuredContent。
/// 慢测试：canteen 的整表查询与重放共 5 次，debug 构建单独运行约 9 s
#[test]
fn hard_cap_query_recovers_by_suggestion_or_unstructured_output() {
    let tmp = hermetic_tempdir();
    let canteen = stage(tmp.path(), "canteen.dwg");
    let file = path_str(&canteen);
    let roomy = ("CADPEEK_MCP_RESULT_MB", "64");

    let lines = mcp_session(
        &[roomy, ("CADPEEK_MCP_STRUCTURED", "0")],
        Some(STRUCTURED),
        &[(1, "cad_query", json!({"file": file, "limit": 0}))],
    );
    let full = response_line(&lines, 1);
    assert!(full.len() > 6 * MIB && full.len() <= 32 * MIB, "unstructured frame of {} bytes", full.len());
    let result = result_of(full);
    assert_eq!(result.get("isError"), Some(&json!(false)), "limit 0 with CADPEEK_MCP_STRUCTURED=0");
    assert!(!result.contains_key("structuredContent"), "CADPEEK_MCP_STRUCTURED=0 result carries structuredContent");
    let all = text_of(&result);
    assert_keys(&all, &["returned", "total"], "limit 0 with CADPEEK_MCP_STRUCTURED=0");
    assert_eq!(all["returned"], all["total"], "limit 0 returns every row");
    let returned = all["returned"].as_u64().expect("returned is an integer");

    let mut session = LiveSession::spawn(&[roomy], STRUCTURED);
    let tools = session.request(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tools: Value = serde_json::from_str(&tools).expect("tools/list response is JSON");
    for (id, limit) in [(2, 0u64), (3, 1_000_000)] {
        let tag = format!("cad_query limit {limit}");
        let first = result_of(&session.call(id, "cad_query", &json!({"file": file, "limit": limit})));
        assert_eq!(first.get("isError"), Some(&json!(true)), "{tag}: not over the 32 MiB limit");
        let error = text_of(&first);
        assert_keys(&error, &TOO_LARGE_KEYS, &tag);
        assert_keys(&error, &["message"], &tag);
        assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE", "{tag}");
        assert_eq!(error["limit_bytes"], 32 * MIB, "{tag}");
        let result_bytes = error["result_bytes"].as_u64().expect("result_bytes is an integer");
        assert!(result_bytes > 32 * MIB as u64, "{tag}: result_bytes {result_bytes}");
        let message = error["message"].as_str().expect("message is a string");
        assert!(
            message.ends_with("32 MiB is the largest MCP message and cannot be raised"),
            "{tag}: message {message}"
        );
        assert!(!message.contains("CADPEEK_MCP_RESULT_MB"), "{tag}: message {message}");

        let suggested = suggested_call(&error, &tag);
        assert_keys(suggested, &["tool", "arguments"], &tag);
        assert_eq!(suggested["tool"], "cad_query", "{tag}");
        let arguments = suggested["arguments"].as_object().expect("suggested arguments are an object");
        assert_eq!(arguments.keys().map(String::as_str).collect::<Vec<_>>(), ["file", "limit"], "{tag}: argument order");
        assert!(arguments.get("file") == Some(&json!(file)), "{tag}: suggested file differs from the request");
        let narrowed = arguments.get("limit").and_then(Value::as_u64).expect("suggested limit is an integer");
        assert!(narrowed > 0 && narrowed < returned, "{tag}: suggested limit {narrowed}, returned {returned}");
        check_input_schema(&tools, suggested, &tag);

        let replay = result_of(&session.call(id + 10, "cad_query", &suggested["arguments"]));
        assert_eq!(replay.get("isError"), Some(&json!(false)), "{tag}: replaying suggested_call failed");
        assert!(replay.contains_key("structuredContent"), "{tag}: replay lacks structuredContent");
    }
    session.finish();
}
