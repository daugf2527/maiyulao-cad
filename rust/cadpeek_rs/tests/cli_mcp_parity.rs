#![cfg(feature = "cli")]
//! CLI 与原生 MCP 服务对拍、tools/list 各 profile 工具集、JSON-RPC 通知语义、协商 2025-06-18 时核心工具的
//! structuredContent 与 outputSchema —— CLI / MCP 黑盒测试
//! MCP 会话只发纯 JSON 行（UTF-8、无 BOM、换行分隔），一次一个请求并按 id 匹配响应
//! （已知缺陷：非 JSON 首行或 BOM 前缀会被当作 Content-Length 头块而挂起会话，单条非 UTF-8 消息会终止
//! 整个会话，作业队列满时 reader 线程阻塞）；工具数以实测 tools/list 为准，
//! 不断言帮助文本，也不断言 profile 对 tools/call 的限制（当前 profile 只影响 tools/list，帮助文本中的
//! 工具数与实际不符）；
//! 不使用 --context / --save-context（--save-context 在参数校验之前就写入 .maiyulao-context.toml，
//! 失败的命令也会留下这一副作用）。
//! 输出中嵌入的暂存绝对路径（如 audit 的 health.file）两侧都以 <tmp> 占位后再比较，不比较绝对路径本身。
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 CADPEEK_MCP_WORKERS / CADPEEK_XREF_ROOT）；
/// CLI 与 MCP 子进程都经此创建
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

/// 测试临时目录：根部放一个空的 .git 目录。CLI 与 MCP 会从图纸所在目录逐级向上查找
/// .maiyulao-context.toml，遇到含 .git 的目录即停止；没有这个边界时，系统临时目录的祖先
/// 目录（如 /tmp）里的规则包会被加载，改写或打断测试结果。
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

/// 先复制进 TempDir 再以绝对路径调用（输入保护：除 annotate 外，写文件的命令不检查输出路径是否就是
/// 输入文件，误用时会静默覆盖源图纸）；CLI 与 MCP 两侧读同一副本路径
fn stage(tmp: &Path, rel: &str) -> PathBuf {
    let dst = tmp.join(rel);
    std::fs::copy(public_fixture(rel), &dst).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    dst
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 把 JSON 文本中嵌入的暂存目录绝对路径替换为 <tmp>（按 JSON 转义后的形式匹配）
fn mask_tmp(json_text: &str, tmp: &Path) -> String {
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    json_text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
}

/// 运行 CLI 并断言成功退出，返回 <tmp> 占位后的 stdout 文本
fn cli_stdout(args: &[&str], tmp: &Path) -> String {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not UTF-8: {e}"));
    mask_tmp(&text, tmp)
}

fn parse_json(tag: &str, text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{tag}: output is not JSON: {e}"))
}

/// 同一 CLI 命令连跑两次：stdout（<tmp> 占位后）必须字节一致（键序确定），返回解析后的 JSON
fn cli_json_twice(tag: &str, args: &[&str], tmp: &Path) -> Value {
    let first = cli_stdout(args, tmp);
    let second = cli_stdout(args, tmp);
    assert!(
        first == second,
        "{tag}: CLI stdout differs between two identical runs (first differing byte {:?})",
        first.bytes().zip(second.bytes()).position(|(p, q)| p != q)
    );
    parse_json(tag, &first)
}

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
/// aec profile 在 CORE 之后追加的领域工具
const AEC_EXTRA: [&str; 3] = ["cad_axes", "cad_cross_check", "cad_overlay_check"];
/// mcad profile 在 CORE 之后追加的领域工具
const MCAD_EXTRA: [&str; 1] = ["cad_pmi"];

/// MCP cad_audit 独有的 max_anomalies 截断元数据（默认上限 150，见 src/mcp_stdio.rs 的
/// DEFAULT_AUDIT_MAX_ANOMALIES）；CLI 单布局 audit 不截断 dim_anomalies，也不输出这两个键。
/// 对拍时先断言其取值（total == CLI dim_anomalies 长度、truncated == false），再从 MCP 一侧去掉
const MCP_AUDIT_EXTRA: [&str; 2] = ["dim_anomalies_total", "dim_anomalies_truncated"];

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：
/// 实测最慢 tools/call 0.504 s（map-of-uae cad_audit，debug 构建），120 s ≥ 100×
const LIVENESS: Duration = Duration::from_secs(120);

/// initialize 只协商 2024-11-05、2025-06-18、2025-11-25 三个版本，其余回 2024-11-05；
/// 本文件默认发送 2024-11-05（v11.3 结果形态），结构化输出测试另发 2025-06-18
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// `maiyulao-cad mcp [--profile p]` 子进程：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}

impl McpSession {
    fn spawn(profile: Option<&str>) -> Self {
        let mut cmd = hermetic_cmd();
        cmd.arg("mcp");
        if let Some(p) = profile {
            cmd.args(["--profile", p]);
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

    /// 写一行纯 JSON（UTF-8、无 BOM、换行分隔）
    fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        writeln!(stdin, "{msg}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
    }

    /// 读取下一行原始输出（不解析，供逐字节比较）；recv_timeout 只作存活性守卫
    fn recv_line(&self) -> String {
        match self.lines.recv_timeout(LIVENESS) {
            Ok(line) => line.expect("MCP stdout line is UTF-8"),
            Err(RecvTimeoutError::Timeout) => {
                panic!("MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言)")
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("MCP server closed stdout before responding")
            }
        }
    }

    /// 读取下一行输出并解析为 JSON
    fn recv(&self) -> Value {
        let line = self.recv_line();
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("MCP output line is not JSON ({e}): {line}"))
    }

    /// 一次一个请求：发送后读取下一行，其 id 必须与请求一致
    fn call(&mut self, req: Value) -> Value {
        self.send(&req);
        let resp = self.recv();
        assert_eq!(
            resp["id"], req["id"],
            "MCP response id does not match {} request",
            req["method"]
        );
        resp
    }

    /// 默认版本入口：发送 MCP_PROTOCOL_VERSION；需要其他协议版本时用 initialize_with
    fn initialize(&mut self, id: Value) -> Value {
        self.initialize_with(id, MCP_PROTOCOL_VERSION)
    }

    /// 以指定的 protocolVersion 发送 initialize，返回响应
    fn initialize_with(&mut self, id: Value, version: &str) -> Value {
        self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": {"name": "cli_mcp_parity", "version": "0"}
            }
        }))
    }

    /// tools/call：断言 isError == false 且 content[0].type == "text"，返回 content[0].text
    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) -> String {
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
        assert_eq!(content["type"], "text", "{name}: content[0] is not text");
        content["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: content[0].text is not a string"))
            .to_owned()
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

/// 测试中途 panic 时也回收 MCP 子进程（不留僵尸 / 后台进程）。drop 中不能再 panic，故忽略结果；
/// finish() 之后子进程已回收，此时 kill / wait 均为无操作
impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 按键序递归比较：对象先比较键的顺序与集合，数组先比较长度，再逐项递归；返回首个差异路径
fn first_diff(path: &str, a: &Value, b: &Value) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let kx: Vec<&String> = x.keys().collect();
            let ky: Vec<&String> = y.keys().collect();
            if kx != ky {
                return Some(format!("{path}: key order/set differs: {kx:?} vs {ky:?}"));
            }
            x.iter()
                .find_map(|(k, v)| first_diff(&format!("{path}.{k}"), v, &y[k]))
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                return Some(format!("{path}: array length {} vs {}", x.len(), y.len()));
            }
            x.iter()
                .zip(y)
                .enumerate()
                .find_map(|(i, (p, q))| first_diff(&format!("{path}[{i}]"), p, q))
        }
        _ => (a != b).then(|| format!("{path}: {a} != {b}")),
    }
}

/// 去掉指定键并保持其余键的顺序（不用 Map::remove：preserve_order 下它等价 swap_remove，会打乱键序）
fn without_keys(v: Value, keys: &[&str]) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(k, _)| !keys.contains(&k.as_str()))
                .collect(),
        ),
        other => panic!("expected a JSON object, got {other}"),
    }
}

/// audit 对拍：先断言 MCP 独有的截断键与 CLI 相符（total == CLI dim_anomalies 长度、未截断），再去掉它们
fn without_audit_truncation_keys(tag: &str, cli: &Value, mcp: Value) -> Value {
    let cli_len = cli["dim_anomalies"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: CLI dim_anomalies is not an array"))
        .len();
    assert_eq!(
        mcp["dim_anomalies_total"].as_u64(),
        Some(cli_len as u64),
        "{tag}: MCP dim_anomalies_total vs CLI dim_anomalies length"
    );
    assert_eq!(
        mcp["dim_anomalies_truncated"].as_bool(),
        Some(false),
        "{tag}: MCP dim_anomalies_truncated"
    );
    without_keys(mcp, &MCP_AUDIT_EXTRA)
}

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

#[test]
fn cli_and_mcp_measure_lengths_report_unit_conflict() {
    let tmp = hermetic_tempdir();
    let head = DXF_HEAD
        .replacen("$INSUNITS\n70\n4\n", "$INSUNITS\n70\n6\n", 1)
        .replacen("2\nLAYER\n70\n1\n", "2\nLAYER\n70\n2\n", 1)
        .replacen(
            "0\nENDTAB\n",
            "0\nLAYER\n2\nNOTES\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n",
            1,
        );
    let line = "0\nLINE\n8\n0\n10\n0\n20\n0\n11\n2378277\n21\n0\n";
    let note = "0\nTEXT\n8\nNOTES\n10\n0\n20\n100\n40\n10\n1\nALL DIMENSIONS ARE IN MM\n";
    let path = tmp.path().join("length_units.dxf");
    std::fs::write(&path, format!("{head}{line}{note}{DXF_TAIL}")).expect("write length units DXF");
    let file = path_str(&path);
    let mut mcp = McpSession::spawn(Some("core"));
    mcp.initialize(json!(0));

    for (id, flags, extra, length, to_m) in [
        (1, &[][..], json!({}), 2_378_277.0, None),
        (2, &["--scale", "2"][..], json!({"scale": 2.0}), 4_756_554.0, None),
        (
            3,
            &["--scale", "2", "--unit", "mm"][..],
            json!({"scale": 2.0, "unit": "mm"}),
            4_756_554.0,
            Some(0.001),
        ),
    ] {
        let args = [
            &["measure", file, "--layout", "Model", "--layer", "0", "--only", "lengths", "--json"][..],
            flags,
        ].concat();
        let cli = parse_json("length units CLI", &cli_stdout(&args, tmp.path()));
        let mut arguments = json!({"file": file, "layout": "Model", "layers": "0", "only": "lengths"});
        arguments.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let response = mcp.call_tool(id, "cad_measure", arguments);
        let other = parse_json("length units MCP", &mask_tmp(&response, tmp.path()));
        assert_eq!(cli, other);
        assert_eq!(cli["total_linear_length"], json!(length));
        assert_eq!(cli["by_layer"][0]["total_length"], json!(length));
        assert_eq!(cli["units"]["insunits_code"], json!(6));
        assert_eq!(cli.get("meters_per_scaled_unit"), Some(&json!(to_m)));
        assert!(cli.get("total_net_area").is_none());
        if to_m.is_none() {
            assert_eq!(cli["degraded"], json!(true));
            let reason = "unit_note_conflicts_with_insunits";
            assert_eq!(cli["length_unit_unavailable_reason"], reason);
            assert!(cli["degraded_reasons"].as_array().unwrap().contains(&json!(reason)));
        } else {
            assert_eq!(cli["degraded"], json!(false));
            assert_eq!(cli["scale_source"], "explicit_override");
            assert!(cli.get("length_unit_unavailable_reason").is_none());
        }
    }
    assert!(mcp.finish().is_empty());

    let plain = tmp.path().join("header_only.dxf");
    std::fs::write(&plain, format!("{head}{line}{DXF_TAIL}")).expect("write header-only DXF");
    let args = ["measure", path_str(&plain), "--layout", "Model", "--only", "lengths", "--json"];
    let header_only = parse_json("header-only lengths", &cli_stdout(&args, tmp.path()));
    assert_eq!(header_only["degraded"], json!(false));
    assert_eq!(header_only["units_source"], "insunits");
    assert_eq!(header_only.get("meters_per_scaled_unit"), Some(&Value::Null));
    assert_eq!(header_only["length_unit_unavailable_reason"], "no_calibrating_dimensions");

    let args = ["measure", file, "--layout", "Model", "--only", "blocks", "--json"];
    let blocks = parse_json("blocks only", &cli_stdout(&args, tmp.path()));
    assert_eq!(blocks["degraded"], json!(false));
    assert!(blocks.get("meters_per_scaled_unit").is_none());
    assert!(blocks.get("length_unit_unavailable_reason").is_none());
}

#[test]
fn measure_lengths_distinguishes_display_units_from_physical_units() {
    use acadrust::entities::{Dimension, DimensionLinear, Line, Text};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter, EntityType};

    let tmp = hermetic_tempdir();
    for (name, dimlfac, expected_meters) in [
        ("inconsistent.dxf", 1.0, None),
        ("display_mm.dxf", 1000.0, Some(1.0)),
    ] {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6;
        let mut style = DimStyle::new("DisplayMm");
        style.dimlfac = dimlfac;
        style.dimpost = "<>mm".into();
        doc.dim_styles.add(style).unwrap();
        let line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(line)).unwrap();
        let text = Text::with_value("ALL DIMENSIONS ARE IN MM", Vector3::new(0.0, 5.0, 0.0));
        doc.add_entity(EntityType::Text(text)).unwrap();
        let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(10.0, 0.0, 0.0));
        dim.definition_point = Vector3::new(10.0, 2.0, 0.0);
        dim.base.text_middle_point = Vector3::new(5.0, 2.0, 0.0);
        dim.base.style_name = "DisplayMm".into();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();
        let path = tmp.path().join(name);
        DxfWriter::new(&doc).write_to_file(&path).unwrap();

        let args = ["measure", path_str(&path), "--layout", "Model", "--only", "lengths", "--json"];
        let report = parse_json(name, &cli_stdout(&args, tmp.path()));
        assert_eq!(report["total_linear_length"], json!(10.0));
        assert_eq!(report.get("meters_per_scaled_unit"), Some(&json!(expected_meters)));
        assert_eq!(report["degraded"], json!(expected_meters.is_none()));
        if expected_meters.is_none() {
            assert_eq!(report["length_unit_unavailable_reason"], "dimpost_conflicts_with_insunits");
        } else {
            assert_eq!(report["scale_source"], "dimpost");
            assert!(report.get("length_unit_unavailable_reason").is_none());
        }
    }
}

/// 目录检索没有单图坐标系。显式空间过滤必须报错，不能悄悄返回未过滤结果。
#[test]
fn catalog_text_search_rejects_spatial_filters() {
    let tmp = hermetic_tempdir();
    let drawing = tmp.path().join("target.dxf");
    let text = "0\nTEXT\n8\n0\n10\n10.0\n20\n10.0\n40\n2.0\n1\nTARGET\n";
    std::fs::write(&drawing, format!("{DXF_HEAD}{text}{DXF_TAIL}")).unwrap();
    let dir = path_str(tmp.path());
    let mut session = McpSession::spawn(None);
    session.initialize(json!(0));
    let mut args = json!({"file": dir, "text": "TARGET", "bbox": null, "norm": null});
    let all = session.call_tool(1, "cad_query", args.clone());
    assert_eq!(parse_json("unfiltered catalog", &all)["total_hits"], 1);

    for (id, key, value, filter) in [
        (2, "bbox", "500,500,550,550", json!([500, 500, 550, 550])),
        (3, "norm", "0.95,0.95,1,1", json!("0.95,0.95,1,1")),
    ] {
        let cli = hermetic_cmd()
            .args(["query", dir, "--text", "TARGET", "--json"])
            .arg(format!("--{key}"))
            .arg(value)
            .output()
            .unwrap();
        assert!(!cli.status.success());
        let cli_error: Value = serde_json::from_slice(&cli.stdout).unwrap();
        assert_eq!(cli_error["error_code"], "INVALID_ARGS");

        args[key] = filter;
        let reply = session.call(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "cad_query", "arguments": args}
        }));
        let result = &reply["result"];
        assert_eq!(result["isError"], true, "ignored {key}: {result}");
        let error = parse_json("catalog error", result["content"][0]["text"].as_str().unwrap());
        assert_eq!(error["error_code"], cli_error["error_code"]);
        assert!(error["message"].as_str().unwrap().contains(key));
        args[key] = Value::Null;
    }

    args["file"] = json!(path_str(&drawing));
    args["bbox"] = json!([500, 500, 550, 550]);
    let single = session.call_tool(4, "cad_query", args);
    assert_eq!(parse_json("single drawing", &single)["total"], 0);
    assert!(session.finish().is_empty());
}

/// 水平线性尺寸（70=0、50=0°）：尺寸界线原点 (0, y)、(len, y)，测量值 = len；
/// text 为 Some 时以组码 1 覆写尺寸文字（不含 "<>"，即显式覆写）
fn linear_dim(y: f64, len: f64, text: Option<&str>) -> String {
    let text = text.map_or(String::new(), |t| format!("1\n{t}\n"));
    format!(
        "0\nDIMENSION\n8\n0\n70\n0\n{text}10\n{len:.1}\n20\n{:.1}\n11\n{:.1}\n21\n{:.1}\n\
13\n0.0\n23\n{y:.1}\n14\n{len:.1}\n24\n{y:.1}\n50\n0.0\n",
        y + 10.0,
        len / 2.0,
        y + 12.0
    )
}

/// 尺寸异常合成图：4 个未覆写的尺寸（测量值 100/200/300/400，推断比例 1:1）+ 3 个覆写文字与测量值不符的
/// 尺寸（"200" 对 100、"75" 对 50 为数值比例不符，"XY" 对 80 为非数值文字）；实测 audit 给出 3 条
/// dim_anomalies（debug 构建）
fn write_dim_override_dxf(dir: &Path) -> PathBuf {
    let mut ents: String = [100.0, 200.0, 300.0, 400.0]
        .into_iter()
        .enumerate()
        .map(|(i, len)| linear_dim(50.0 * i as f64, len, None))
        .collect();
    for (i, (len, text)) in [(100.0, "200"), (50.0, "75"), (80.0, "XY")].into_iter().enumerate() {
        ents.push_str(&linear_dim(200.0 + 50.0 * i as f64, len, Some(text)));
    }
    let p = dir.join("dim_overrides.dxf");
    std::fs::write(&p, format!("{DXF_HEAD}{ents}{DXF_TAIL}")).expect("write dim_overrides.dxf");
    p
}

/// R12 LINE：图层 0（组码 8），起点 (x0, y0)（组码 10/20），终点 (x1, y1)（组码 11/21）
fn line_entity(x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    format!("0\nLINE\n8\n0\n10\n{x0:.1}\n20\n{y0:.1}\n11\n{x1:.1}\n21\n{y1:.1}\n")
}

/// diff 合成对：a.dxf 含两条 LINE (0,0)-(100,0)、(0,0)-(0,100)；b.dxf 为同样两条 LINE 再加一条
/// (0,50)-(100,50)
fn write_line_pair_dxf(dir: &Path) -> (PathBuf, PathBuf) {
    let base = line_entity(0.0, 0.0, 100.0, 0.0) + &line_entity(0.0, 0.0, 0.0, 100.0);
    let added = line_entity(0.0, 50.0, 100.0, 50.0);
    let a = dir.join("a.dxf");
    let b = dir.join("b.dxf");
    std::fs::write(&a, format!("{DXF_HEAD}{base}{DXF_TAIL}")).expect("write a.dxf");
    std::fs::write(&b, format!("{DXF_HEAD}{base}{added}{DXF_TAIL}")).expect("write b.dxf");
    (a, b)
}

/// 对拍样本：title_block-iso（Model）、lineweights（PaperSpace 'Letter Size'）、map-of-uae（Model）。
/// 连跑 5 次 CLI 输出稳定（已知缺陷：smart bbox 主簇、sub_views 连通分量、标题栏线段簇与网格表格单元索引
/// 在得分并列时依赖 HashMap 迭代顺序，输出可能跨进程变化；所选样本不触发）；
/// 无 WIPEOUT 遮挡图框（已知缺陷：CLI 与 MCP 的 inspect 图框检测实现已分叉，遮挡图框时两侧结果不同）
const PARITY_SAMPLES: [&str; 3] = ["title_block-iso.dwg", "lineweights.dwg", "map-of-uae.dwg"];

/// 默认参数下 CLI `--json` 与 MCP tools/call 的 inspect / measure / loops / query / audit 输出
/// 逐键一致（含键序；inspect 取 CLI 的 .inspect；audit 先断言 MCP 独有的两个截断键与 CLI 相符，再忽略它们）；
/// 同一 CLI 命令连跑两次 stdout 字节一致（键序确定）。CLI 为 pretty JSON、MCP 为紧凑 JSON，故比较解析后的值。
/// 公开样本都没有尺寸异常，另用 dim_anomalies 非空的合成图只对拍 audit，并以 max_anomalies = 1 验证 MCP 截断
#[test]
fn cli_and_mcp_core_tools_agree() {
    // 键序比较的前提：serde_json 启用 preserve_order。本包 Cargo.toml 已显式启用 serde_json 的 preserve_order
    // （生产 CLI / MCP 输出中经 serde_json::Value 构造的对象键序同样取决于它）。未启用时对象按键名排序，
    // first_diff 的键序检查会退化为键集合比较；下面的 probe 守住这一前提
    let probe: Value = serde_json::from_str(r#"{"b":0,"a":0}"#).expect("probe JSON");
    let probe_keys: Vec<&str> = probe
        .as_object()
        .expect("probe is a JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        probe_keys,
        ["b", "a"],
        "serde_json preserve_order is not enabled: key-order comparison would be vacuous"
    );
    let tmp = hermetic_tempdir();
    // (用例, CLI 子命令, CLI 额外参数, MCP 工具, MCP 额外参数)
    let cases: [(&str, &str, &[&str], &str, Option<(&str, Value)>); 6] = [
        ("inspect", "inspect", &[], "cad_inspect", None),
        ("measure", "measure", &[], "cad_measure", None),
        ("loops", "measure", &["--loops"], "cad_measure", Some(("loops", json!(true)))),
        ("query", "query", &[], "cad_query", None),
        ("query_text", "query", &["--text", "A"], "cad_query", Some(("text", json!("A")))),
        ("audit", "audit", &[], "cad_audit", None),
    ];
    for sample in PARITY_SAMPLES {
        let staged = stage(tmp.path(), sample);
        let file = path_str(&staged);
        let mut session = McpSession::spawn(Some("core"));
        session.initialize(json!(0));
        for (id, (case, sub, flags, tool, extra)) in (1u64..).zip(&cases) {
            let tag = format!("{sample} {case}");
            let args = [&[*sub, file][..], flags, &["--json"]].concat();
            let first = cli_stdout(&args, tmp.path());
            let second = cli_stdout(&args, tmp.path());
            assert!(
                first == second,
                "{tag}: CLI stdout differs between two identical runs (first differing byte {:?})",
                first.bytes().zip(second.bytes()).position(|(p, q)| p != q)
            );
            let parsed = parse_json(&tag, &first);
            let cli = if *case == "inspect" {
                parsed
                    .get("inspect")
                    .cloned()
                    .unwrap_or_else(|| panic!("{tag}: CLI JSON has no .inspect"))
            } else {
                parsed
            };

            let mut arguments = json!({"file": file});
            if let Some((key, value)) = extra {
                arguments[*key] = value.clone();
            }
            let text = session.call_tool(id, tool, arguments);
            let mut mcp = parse_json(&tag, &mask_tmp(&text, tmp.path()));
            if *case == "audit" {
                mcp = without_audit_truncation_keys(&tag, &cli, mcp);
            }
            if let Some(diff) = first_diff("$", &cli, &mcp) {
                panic!("CLI/MCP mismatch for {tag}: {diff}");
            }
        }
        let rest = session.finish();
        assert!(rest.is_empty(), "{sample}: {} unexpected extra MCP output lines", rest.len());
    }

    // 合成图：公开样本都没有尺寸异常，这里让 dim_anomalies 非空，只对拍 audit（不涉及 inspect 图框检测）
    let dims = write_dim_override_dxf(tmp.path());
    let file = path_str(&dims);
    let tag = "dim_overrides.dxf audit";
    let args = ["audit", file, "--json"];
    let first = cli_stdout(&args, tmp.path());
    let second = cli_stdout(&args, tmp.path());
    assert!(
        first == second,
        "{tag}: CLI stdout differs between two identical runs (first differing byte {:?})",
        first.bytes().zip(second.bytes()).position(|(p, q)| p != q)
    );
    let cli = parse_json(tag, &first);
    let cli_dims = cli["dim_anomalies"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: CLI dim_anomalies is not an array"));
    assert!(
        cli_dims.len() >= 2,
        "{tag}: need >= 2 dim_anomalies so that max_anomalies = 1 truncates, got {}",
        cli_dims.len()
    );
    let mut session = McpSession::spawn(Some("core"));
    session.initialize(json!(0));
    let text = session.call_tool(1, "cad_audit", json!({"file": file}));
    let mcp = without_audit_truncation_keys(tag, &cli, parse_json(tag, &mask_tmp(&text, tmp.path())));
    if let Some(diff) = first_diff("$", &cli, &mcp) {
        panic!("CLI/MCP mismatch for {tag}: {diff}");
    }
    // MCP 截断路径：max_anomalies = 1 只保留首项；total 仍为全量长度，truncated 为 true
    let text = session.call_tool(2, "cad_audit", json!({"file": file, "max_anomalies": 1}));
    let cut = parse_json(tag, &mask_tmp(&text, tmp.path()));
    assert_eq!(
        cut["dim_anomalies_total"].as_u64(),
        Some(cli_dims.len() as u64),
        "{tag} max_anomalies=1: dim_anomalies_total"
    );
    assert_eq!(
        cut["dim_anomalies_truncated"].as_bool(),
        Some(true),
        "{tag} max_anomalies=1: dim_anomalies_truncated"
    );
    let kept = cut["dim_anomalies"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag} max_anomalies=1: dim_anomalies is not an array"));
    assert_eq!(kept.len(), 1, "{tag} max_anomalies=1: dim_anomalies length");
    if let Some(diff) = first_diff("$.dim_anomalies[0]", &cli_dims[0], &kept[0]) {
        panic!("{tag} max_anomalies=1: kept anomaly differs from the CLI's first: {diff}");
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "{tag}: {} unexpected extra MCP output lines", rest.len());
}

/// 默认参数下 CLI `--json` 与 MCP tools/call 的 render / diff 输出逐键一致（含键序，比较解析后的值）；
/// 同一 CLI 命令连跑两次 stdout 字节一致。两侧写同一输出路径，先 CLI 后 MCP。
/// render：PARITY_SAMPLES 各渲染一张 .jpg 栅格图（return_base64 取默认 false）；每个样本单独开 MCP 会话，
/// cad_render 是该会话第一个 tools/call —— 输出中的 doc_cache_hit 反映进程内文档缓存是否已热，
/// CLI 一次性进程恒为冷缓存，MCP 一侧也必须是冷缓存。
/// diff：公开样本对 sample_AC1014.dwg → sample_AC1015.dwg 与合成 DXF 对（b 比 a 多一条 LINE，
/// CLI 结果须 added ≥ 1，保证对拍的不是空差异），每对不带输出与带红线 JPEG 各一次，
/// 全部在同一 MCP 会话内按 id 递增调用；带红线时 CLI 的 redline_jpg 须为字符串（红线图确已写出）
#[test]
fn cli_and_mcp_render_diff_agree() {
    let tmp = hermetic_tempdir();
    for sample in PARITY_SAMPLES {
        let staged = stage(tmp.path(), sample);
        let file = path_str(&staged);
        let out_path = tmp.path().join(format!("{sample}.render.jpg"));
        let out = path_str(&out_path);
        let tag = format!("{sample} render");
        let cli = cli_json_twice(&tag, &["render", file, "-o", out, "--json"], tmp.path());
        let mut session = McpSession::spawn(Some("core"));
        session.initialize(json!(0));
        let text = session.call_tool(1, "cad_render", json!({"file": file, "out": out}));
        let mcp = parse_json(&tag, &mask_tmp(&text, tmp.path()));
        if let Some(diff) = first_diff("$", &cli, &mcp) {
            panic!("CLI/MCP mismatch for {tag}: {diff}");
        }
        let rest = session.finish();
        assert!(rest.is_empty(), "{tag}: {} unexpected extra MCP output lines", rest.len());
    }

    let public = (
        stage(tmp.path(), "sample_AC1014.dwg"),
        stage(tmp.path(), "sample_AC1015.dwg"),
    );
    let synthetic = write_line_pair_dxf(tmp.path());
    let mut session = McpSession::spawn(Some("core"));
    session.initialize(json!(0));
    let mut id = 0;
    for (pair, (a, b)) in [("public", &public), ("synthetic", &synthetic)] {
        let (file_a, file_b) = (path_str(a), path_str(b));
        let redline_path = tmp.path().join(format!("{pair}.redline.jpg"));
        for redline in [None, Some(path_str(&redline_path))] {
            let tag = format!("{pair} diff (redline: {})", redline.is_some());
            let mut args = vec!["diff", file_a, file_b];
            let mut arguments = json!({"file_a": file_a, "file_b": file_b});
            if let Some(out) = redline {
                args.extend(["-o", out]);
                arguments["out"] = json!(out);
            }
            args.push("--json");
            let cli = cli_json_twice(&tag, &args, tmp.path());
            let fields = cli
                .as_object()
                .unwrap_or_else(|| panic!("{tag}: CLI JSON is not an object"));
            assert!(fields.contains_key("redline_jpg"), "{tag}: CLI JSON has no redline_jpg");
            assert_eq!(
                fields["redline_jpg"].is_string(),
                redline.is_some(),
                "{tag}: CLI redline_jpg = {}",
                fields["redline_jpg"]
            );
            if pair == "synthetic" {
                assert!(fields.contains_key("added"), "{tag}: CLI JSON has no added");
                assert!(
                    fields["added"].as_u64().is_some_and(|n| n >= 1),
                    "{tag}: CLI added = {}, expected >= 1",
                    fields["added"]
                );
            }
            id += 1;
            let text = session.call_tool(id, "cad_diff", arguments);
            let mcp = parse_json(&tag, &mask_tmp(&text, tmp.path()));
            if let Some(diff) = first_diff("$", &cli, &mcp) {
                panic!("CLI/MCP mismatch for {tag}: {diff}");
            }
        }
    }
    let rest = session.finish();
    assert!(rest.is_empty(), "diff: {} unexpected extra MCP output lines", rest.len());
}

/// `mcp [--profile p]` 的 tools/list 以实测为准 —— 默认与 core 7、full 17、aec 10、mcad 8，
/// 名称与顺序为 CORE + 各 profile 追加工具；initialize 回 MCP_PROTOCOL_VERSION 与 serverInfo.name；
/// 关闭 stdin 后退出码 0 且无多余输出
#[test]
fn mcp_tools_list_counts_per_profile() {
    let profiles: [(Option<&str>, usize, &[&str]); 5] = [
        (None, 7, &[]),
        (Some("core"), 7, &[]),
        (Some("full"), 17, &FULL_EXTRA),
        (Some("aec"), 10, &AEC_EXTRA),
        (Some("mcad"), 8, &MCAD_EXTRA),
    ];
    for (profile, count, extra) in profiles {
        let label = profile.unwrap_or("<default>");
        let mut session = McpSession::spawn(profile);
        let init = session.initialize(json!(1));
        assert_eq!(
            init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION,
            "{label}: initialize protocolVersion"
        );
        assert_eq!(
            init["result"]["serverInfo"]["name"], "maiyulao-cad",
            "{label}: initialize serverInfo.name"
        );
        let list = session.call(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: tools/list result.tools is not an array"))
            .iter()
            .map(|t| {
                t["name"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{label}: tool without string name: {t}"))
            })
            .collect();
        assert_eq!(names.len(), count, "{label}: tools/list count");
        let expected: Vec<&str> = CORE.iter().chain(extra).copied().collect();
        assert_eq!(names, expected, "{label}: tools/list names");
        let rest = session.finish();
        assert!(rest.is_empty(), "{label}: unexpected extra MCP output: {rest:?}");
    }
}

/// notifications/initialized 与无 id 的 tools/call 都不回响应、也不执行；
/// 同参（仅输出路径不同）带 id 的 tools/call 为正对照：会执行并创建输出
#[test]
fn mcp_notification_not_answered_nor_executed() {
    let tmp = hermetic_tempdir();
    let staged = stage(tmp.path(), "title_block-iso.dwg");
    let file = path_str(&staged);
    let notif = tmp.path().join("notif.jpg");
    let withid = tmp.path().join("withid.jpg");

    let mut session = McpSession::spawn(Some("core"));
    session.initialize(json!(1));
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    session.send(&json!({
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {"name": "cad_render", "arguments": {"file": file, "out": path_str(&notif)}}
    }));
    // 两条通知都不回响应：下一行必须是 ping 的响应
    let pong = session.call(json!({"jsonrpc": "2.0", "id": "p1", "method": "ping"}));
    assert_eq!(pong, json!({"jsonrpc": "2.0", "id": "p1", "result": {}}));
    session.call_tool(7, "cad_render", json!({"file": file, "out": path_str(&withid)}));
    let rest = session.finish();
    assert!(rest.is_empty(), "a notification was answered: {rest:?}");
    assert!(!notif.exists(), "id-less tools/call was executed: notif.jpg exists");
    assert!(withid.exists(), "positive control: tools/call id 7 did not create withid.jpg");
}

/// 最小 schema 校验器支持的关键字（description 只作说明）；outputSchema 出现其他关键字时 conforms 返回 Err，
/// 不让校验器不支持的约束被静默放过
const SCHEMA_KEYWORDS: [&str; 5] = ["type", "properties", "required", "items", "description"];

fn type_matches(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 最小 JSON Schema 校验器：type（类型名或类型名数组）、properties（只对 value 中存在的键递归）、required、
/// items（对数组每项递归），忽略 description，遇到 SCHEMA_KEYWORDS 以外的关键字返回 Err；
/// 失败时只返回出错位置的 JSON 路径与类型名，不含取值
fn conforms(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let node = schema
        .as_object()
        .ok_or_else(|| format!("{path}: schema node is not an object"))?;
    if let Some(keyword) = node.keys().find(|k| !SCHEMA_KEYWORDS.contains(&k.as_str())) {
        return Err(format!("{path}: unsupported schema keyword {keyword}"));
    }
    if let Some(ty) = node.get("type") {
        let names: Vec<&str> = match ty {
            Value::String(name) => vec![name.as_str()],
            Value::Array(names) => names
                .iter()
                .map(|name| {
                    name.as_str()
                        .ok_or_else(|| format!("{path}: malformed type union {ty}"))
                })
                .collect::<Result<_, _>>()?,
            other => return Err(format!("{path}: malformed type keyword {other}")),
        };
        if !names.iter().any(|name| type_matches(name, value)) {
            return Err(format!("{path}: expected {ty}, got {}", type_name(value)));
        }
    }
    if let (Some(props), Some(obj)) = (
        node.get("properties").and_then(Value::as_object),
        value.as_object(),
    ) {
        for (key, sub) in props {
            if let Some(field) = obj.get(key) {
                conforms(sub, field, &format!("{path}.{key}"))?;
            }
        }
    }
    if let (Some(required), Some(obj)) = (
        node.get("required").and_then(Value::as_array),
        value.as_object(),
    ) {
        for key in required.iter().filter_map(Value::as_str) {
            if !obj.contains_key(key) {
                return Err(format!("{path}: missing required key {key}"));
            }
        }
    }
    if let (Some(items), Some(arr)) = (node.get("items"), value.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            conforms(items, item, &format!("{path}[{i}]"))?;
        }
    }
    Ok(())
}

/// 协商 2025-06-18 的 core 会话：initialize 回 2025-06-18；tools/list 中 7 个核心工具都带 outputSchema；
/// 7 个核心工具按 tools/list 顺序各调用一次，成功结果都带 structuredContent —— 在原始响应行上截取的
/// structuredContent 文本与 content[0].text 逐字节相同（帧的键序为 content、structuredContent、isError，
/// 不解析后再序列化），且 structuredContent 符合 tools/list 下发的该工具 outputSchema（conforms）；
/// 指向不存在文件的 cad_query 为 isError 结果，不带 structuredContent。
/// 断言消息不输出响应行（错误结果会回显临时路径）
#[test]
fn structured_content_conforms_to_output_schema_for_core_tools() {
    let tmp = hermetic_tempdir();
    let title = stage(tmp.path(), "title_block-iso.dwg");
    let rev_a = stage(tmp.path(), "sample_AC1014.dwg");
    let rev_b = stage(tmp.path(), "sample_AC1015.dwg");
    let file = path_str(&title);
    let render_out = tmp.path().join("structured.jpg");
    let review_out = tmp.path().join("structured-review.dxf");
    let missing = tmp.path().join("missing.dwg");

    let mut session = McpSession::spawn(Some("core"));
    let init = session.initialize_with(json!(1), "2025-06-18");
    assert_eq!(
        init.pointer("/result/protocolVersion"),
        Some(&json!("2025-06-18")),
        "initialize protocolVersion"
    );
    let list = session.call(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let tools = list
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .expect("tools/list result.tools is an array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t.get("name").and_then(Value::as_str).expect("tool entry has a string name"))
        .collect();
    assert_eq!(names, CORE, "tools/list names");

    let calls: [(&str, Value); 7] = [
        ("cad_inspect", json!({"file": file})),
        ("cad_query", json!({"file": file, "limit": 5})),
        ("cad_measure", json!({"file": file})),
        ("cad_render", json!({"file": file, "out": path_str(&render_out)})),
        ("cad_audit", json!({"file": file})),
        ("cad_diff", json!({"file_a": path_str(&rev_a), "file_b": path_str(&rev_b)})),
        (
            "cad_annotate",
            json!({
                "file": file,
                "out": path_str(&review_out),
                "notes": [{"x": 10, "y": 20, "message": "check"}]
            }),
        ),
    ];
    for ((tool, arguments), (id, entry)) in calls.into_iter().zip((3u64..).zip(tools)) {
        assert_eq!(entry.get("name"), Some(&json!(tool)), "calls follow the tools/list order");
        let entry = entry.as_object().expect("tool entry is an object");
        assert!(entry.contains_key("outputSchema"), "{tool}: tools/list entry lacks outputSchema");
        session.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        }));
        let line = session.recv_line();
        let resp: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("{tool}: response line is not JSON: {e}"));
        assert_eq!(resp.get("id"), Some(&json!(id)), "{tool}: response id");
        let result = resp
            .get("result")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{tool}: response has no result object"));
        assert_eq!(result.get("isError"), Some(&json!(false)), "{tool}: isError");
        assert!(result.contains_key("structuredContent"), "{tool}: structuredContent missing");
        let text = result
            .get("content")
            .and_then(|content| content.get(0))
            .and_then(|block| block.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{tool}: result.content[0].text is not a string"));
        let raw = line
            .split_once("],\"structuredContent\":")
            .and_then(|(_, rest)| rest.strip_suffix(",\"isError\":false}}"))
            .unwrap_or_else(|| {
                panic!("{tool}: frame is not content, structuredContent, isError false in order")
            });
        assert!(
            raw == text,
            "{tool}: structuredContent bytes differ from content[0].text ({} vs {} bytes)",
            raw.len(),
            text.len()
        );
        if let Err(e) = conforms(&entry["outputSchema"], &result["structuredContent"], "$") {
            panic!("{tool}: structuredContent violates its outputSchema: {e}");
        }
    }

    // 必然失败的调用：isError 结果只有 content，不带 structuredContent
    let resp = session.call(json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {"name": "cad_query", "arguments": {"file": path_str(&missing)}}
    }));
    let result = resp
        .get("result")
        .and_then(Value::as_object)
        .expect("cad_query on a missing file: response has a result object");
    assert_eq!(result.get("isError"), Some(&json!(true)), "cad_query on a missing file: isError");
    assert!(result.contains_key("content"), "cad_query on a missing file: content missing");
    assert!(
        !result.contains_key("structuredContent"),
        "cad_query on a missing file: structuredContent present"
    );
    let rest = session.finish();
    assert!(rest.is_empty(), "{} unexpected extra MCP output lines", rest.len());
}

/// 同分的圆按逆序写入，分页必须按去重后的全局顺序，而非输入顺序或逐页重新编号。
#[test]
fn symbol_query_pages_agree_across_cli_and_mcp() {
    let tmp = hermetic_tempdir();
    let drawing = tmp.path().join("symbols.dxf");
    let circles: String = [90, 50, 10]
        .into_iter()
        .map(|x| format!("0\nCIRCLE\n8\n0\n10\n{x}.0\n20\n10.0\n40\n3.0\n"))
        .collect();
    std::fs::write(&drawing, format!("{DXF_HEAD}{circles}{DXF_TAIL}")).unwrap();
    let file = path_str(&drawing);
    let args = ["query", file, "--layout", "Model", "--like-bbox", "5,5,15,15"];
    let cli = |extra: &[&str]| cli_stdout(&[&args[..], extra].concat(), tmp.path());
    let full = parse_json("all", &cli(&["--json", "--limit", "0"]));
    assert_eq!(full["total_matches"], 3);
    let mut session = McpSession::spawn(None);
    session.initialize(json!(0));
    for (id, (offset, limit, start, end)) in [
        (0, 1, 0, 1),
        (1, 1, 1, 2),
        (2, 1, 2, 3),
        (1, 0, 1, 3),
        (usize::MAX, usize::MAX, 3, 3),
    ]
    .into_iter()
    .enumerate()
    {
        let page = parse_json(
            "CLI symbol page",
            &cli(&["--json", "--offset", &offset.to_string(), "--limit", &limit.to_string()]),
        );
        let mcp = parse_json(
            "MCP symbol page",
            &session.call_tool(id as u64 + 1, "cad_query", json!({
                "file": file, "layout": "Model", "like_bbox": [5,5,15,15],
                "offset": offset, "limit": limit
            })),
        );
        for result in [&page, &mcp] {
            assert_eq!(result["matches"], json!(&full["matches"].as_array().unwrap()[start..end]));
            assert_eq!(result["total_matches"], 3);
            assert_eq!(result["offset"], start);
            assert_eq!(result["returned"], end - start);
            assert_eq!(result["truncated"], end < 3);
            assert_eq!(result.get("next_offset"), Some(&json!((end < 3).then_some(end))));
        }
    }
    let text = cli(&["--offset", "1", "--limit", "1"]);
    assert!(text.contains("# 2 center=(50.00, 10.00)"), "{text}");
    let legacy = parse_json("legacy match-symbol", &cli_stdout(
        &["match-symbol", file, "--layout", "Model", "--sample-bbox", "5,5,15,15", "--json"],
        tmp.path(),
    ));
    assert_eq!(legacy["matches"], full["matches"]);
    assert!(legacy.get("offset").is_none() && legacy.get("next_offset").is_none());
    let legacy_mcp = session.call_tool(6, "cad_match_symbol", json!({
        "file": file, "layout": "Model", "sample_bbox": [5,5,15,15]
    }));
    assert_eq!(parse_json("legacy cad_match_symbol", &legacy_mcp), legacy);
    assert!(session.finish().is_empty());
}

fn dxf_head_with_units(insunits: i16) -> String {
    format!(
        "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n{insunits}\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n2\n\
0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n\
0\nLAYER\n2\nWALL\n70\n0\n62\n7\n6\nCONTINUOUS\n\
0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n"
    )
}

fn dxf_line(layer: &str, x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    format!("0\nLINE\n8\n{layer}\n10\n{x0:.6}\n20\n{y0:.6}\n11\n{x1:.6}\n21\n{y1:.6}\n")
}

fn dxf_rect(layer: &str, x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    format!(
        "{}{}{}{}",
        dxf_line(layer, x0, y0, x1, y0),
        dxf_line(layer, x1, y0, x1, y1),
        dxf_line(layer, x1, y1, x0, y1),
        dxf_line(layer, x0, y1, x0, y0),
    )
}

fn dxf_vdim(x_anchor: f64, y0: f64, y1: f64, dim_line_x: f64) -> String {
    let ym = 0.5 * (y0 + y1);
    format!(
        "0\nDIMENSION\n8\n0\n70\n0\n10\n{dim_line_x:.6}\n20\n{y1:.6}\n\
11\n{dim_line_x:.6}\n21\n{ym:.6}\n13\n{x_anchor:.6}\n23\n{y0:.6}\n\
14\n{x_anchor:.6}\n24\n{y1:.6}\n50\n90.0\n"
    )
}

/// Clean synthetic drawing (no anchor drift, no chain gap/overlap), parameterized by `$INSUNITS`
/// and coordinate scale `k` (`1.0` for mm, `1e-3` for meters). Includes a sub-tolerance 1.5mm
/// anchor offset (<= 3.0mm snap_tol) and a margin-offset overall dimension to exercise negative
/// cases across both unit regimes.
fn write_dim_geom_clean_dxf(dir: &Path, name: &str, insunits: i16, k: f64) -> PathBuf {
    let mut ents = String::new();
    ents.push_str(&dxf_rect("WALL", 0.0, 0.0, 100.0 * k, 10000.0 * k));
    ents.push_str(&dxf_rect("WALL", 100.0 * k, 2000.0 * k, 600.0 * k, 2100.0 * k));
    // Sub-tolerance 1.5mm offset at y=2098.5*k stays within 3mm snap_tol and keeps chain closed.
    ents.push_str(&dxf_vdim(100.0 * k, 0.0, 2098.5 * k, -400.0 * k));
    ents.push_str(&dxf_vdim(100.0 * k, 2098.5 * k, 10000.0 * k, -400.0 * k));
    // Margin-offset overall dimension projecting onto the wall corners.
    ents.push_str(&dxf_vdim(-300.0 * k, 0.0, 10000.0 * k, -800.0 * k));
    let p = dir.join(name);
    std::fs::write(&p, format!("{}{ents}{DXF_TAIL}", dxf_head_with_units(insunits)))
        .unwrap_or_else(|e| panic!("write {name}: {e}"));
    p
}

/// Synthetic drawing containing both anchor anomalies (`anchor_snap_drift` + `anchor_orphaned`)
/// and chain anomalies (`chain_gap` + `chain_overlap`), parameterized by `$INSUNITS` and scale `k`.
fn write_dim_geom_anomalies_dxf(dir: &Path, name: &str, insunits: i16, k: f64) -> PathBuf {
    let mut ents = String::new();
    // Region A: vertical wall + horizontal partition + broken chain with 500mm internal gap
    ents.push_str(&dxf_rect("WALL", 0.0, 0.0, 75.0 * k, 10000.0 * k));
    ents.push_str(&dxf_rect("WALL", 75.0 * k, 1155.0 * k, 500.0 * k, 1230.0 * k));
    for y in [3000.0, 5500.0, 6000.0] {
        ents.push_str(&dxf_line("WALL", 75.0 * k, y * k, 500.0 * k, y * k));
    }
    // Mis-snapped anchor sliding along vertical wall x=75*k (+22.5mm drift to y=1230*k)
    ents.push_str(&dxf_vdim(75.0 * k, 0.0, 1207.5 * k, -200.0 * k));
    // Floating orphaned dimension in blank margin (both anchors orphaned)
    ents.push_str(&dxf_vdim(-400.0 * k, 4200.0 * k, 4800.0 * k, -500.0 * k));
    // Overall + broken sub-chain missing 5500..6000 (500mm internal_gap)
    ents.push_str(&dxf_vdim(75.0 * k, 0.0, 10000.0 * k, -1000.0 * k));
    ents.push_str(&dxf_vdim(75.0 * k, 0.0, 3000.0 * k, -750.0 * k));
    ents.push_str(&dxf_vdim(75.0 * k, 3000.0 * k, 5500.0 * k, -750.0 * k));
    ents.push_str(&dxf_vdim(75.0 * k, 6000.0 * k, 10000.0 * k, -750.0 * k));

    // Region B (well separated): overlapping sub-chain (0..6000 + 5000..10000 => 1000mm overlap)
    for y in [0.0, 5000.0, 6000.0, 10000.0] {
        ents.push_str(&dxf_line("WALL", 8000.0 * k, y * k, 9000.0 * k, y * k));
    }
    ents.push_str(&dxf_vdim(8000.0 * k, 0.0, 10000.0 * k, 7200.0 * k));
    ents.push_str(&dxf_vdim(8000.0 * k, 0.0, 6000.0 * k, 7600.0 * k));
    ents.push_str(&dxf_vdim(8000.0 * k, 5000.0 * k, 10000.0 * k, 7600.0 * k));

    let p = dir.join(name);
    std::fs::write(&p, format!("{}{ents}{DXF_TAIL}", dxf_head_with_units(insunits)))
        .unwrap_or_else(|e| panic!("write {name}: {e}"));
    p
}

/// Black-box CLI (`audit --json`) and MCP (`cad_audit`) parity for scale-adaptive dimension
/// anchor snap and chain closure checks: covers clean negative cases (mm & meters), positive
/// anchor drift/orphaned and chain gap/overlap cases (mm & meters), deterministic output, and
/// MCP `max_anomalies = 1` truncation metadata parity.
#[test]
fn cli_and_mcp_dim_anchor_and_chain_audit_agree() {
    let tmp = hermetic_tempdir();
    let mut session = McpSession::spawn(Some("core"));
    session.initialize(json!(0));
    let mut req_id = 1_u64;

    // 1. Clean negative cases in millimeters ($INSUNITS=4) and meters ($INSUNITS=6)
    for (name, insunits, k) in [
        ("dim_geom_clean_mm.dxf", 4_i16, 1.0_f64),
        ("dim_geom_clean_m.dxf", 6_i16, 1e-3_f64),
    ] {
        let dxf = write_dim_geom_clean_dxf(tmp.path(), name, insunits, k);
        let file = path_str(&dxf);
        let args = ["audit", file, "--json"];
        let first = cli_stdout(&args, tmp.path());
        let second = cli_stdout(&args, tmp.path());
        assert_eq!(first, second, "{name}: CLI audit stdout not deterministic");
        let cli = parse_json(name, &first);
        assert_eq!(cli["dim_anchor_anomalies"].as_array().map(Vec::len), Some(0), "{name}: anchors");
        assert_eq!(cli["dim_anchor_anomalies_total"].as_u64(), Some(0), "{name}: anchor total");
        assert_eq!(cli["dim_anchor_anomalies_truncated"].as_bool(), Some(false), "{name}: anchor trunc");
        assert_eq!(cli["dim_chain_anomalies"].as_array().map(Vec::len), Some(0), "{name}: chains");
        assert_eq!(cli["dim_chain_anomalies_total"].as_u64(), Some(0), "{name}: chain total");
        assert_eq!(cli["dim_chain_anomalies_truncated"].as_bool(), Some(false), "{name}: chain trunc");

        let text = session.call_tool(req_id, "cad_audit", json!({"file": file}));
        req_id += 1;
        let mcp = without_audit_truncation_keys(name, &cli, parse_json(name, &mask_tmp(&text, tmp.path())));
        if let Some(diff) = first_diff("$", &cli, &mcp) {
            panic!("CLI/MCP mismatch for {name}: {diff}");
        }
    }

    // 2. Positive cases in millimeters ($INSUNITS=4) and meters ($INSUNITS=6), plus truncation parity
    for (name, insunits, k) in [
        ("dim_geom_anomalies_mm.dxf", 4_i16, 1.0_f64),
        ("dim_geom_anomalies_m.dxf", 6_i16, 1e-3_f64),
    ] {
        let dxf = write_dim_geom_anomalies_dxf(tmp.path(), name, insunits, k);
        let file = path_str(&dxf);
        let args = ["audit", file, "--json"];
        let first = cli_stdout(&args, tmp.path());
        let second = cli_stdout(&args, tmp.path());
        assert_eq!(first, second, "{name}: CLI audit stdout not deterministic");
        let cli = parse_json(name, &first);

        let cli_anchors = cli["dim_anchor_anomalies"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: dim_anchor_anomalies is not an array"));
        let cli_chains = cli["dim_chain_anomalies"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: dim_chain_anomalies is not an array"));

        assert_eq!(cli_anchors.len(), 3, "{name}: expected 1 drift + 2 orphaned anchors, got {cli_anchors:?}");
        assert_eq!(cli["dim_anchor_anomalies_total"].as_u64(), Some(3));
        assert!(
            cli_anchors.iter().any(|a| {
                a["kind"] == "anchor_snap_drift"
                    && a["anchor_which"] == "defpoint2"
                    && a["axis_drift_mm"]
                        .as_f64()
                        .is_some_and(|d| (d - 22.5).abs() < 0.5)
            }),
            "{name}: missing +22.5mm anchor_snap_drift in {cli_anchors:?}"
        );
        assert_eq!(
            cli_anchors
                .iter()
                .filter(|a| a["kind"] == "anchor_orphaned")
                .count(),
            2,
            "{name}: expected 2 anchor_orphaned entries in {cli_anchors:?}"
        );

        assert_eq!(cli_chains.len(), 2, "{name}: expected 1 gap + 1 overlap chain, got {cli_chains:?}");
        assert_eq!(cli["dim_chain_anomalies_total"].as_u64(), Some(2));
        assert!(
            cli_chains.iter().any(|c| {
                c["kind"] == "chain_gap"
                    && c["geometric_diff_cad"]
                        .as_f64()
                        .is_some_and(|d| (d - 500.0 * k).abs() <= 1.0 * k)
            }),
            "{name}: missing 500mm chain_gap in {cli_chains:?}"
        );
        assert!(
            cli_chains.iter().any(|c| {
                c["kind"] == "chain_overlap"
                    && c["geometric_diff_cad"]
                        .as_f64()
                        .is_some_and(|d| (d + 1000.0 * k).abs() <= 1.0 * k)
            }),
            "{name}: missing 1000mm chain_overlap in {cli_chains:?}"
        );

        // Full CLI/MCP parity (including key order)
        let text = session.call_tool(req_id, "cad_audit", json!({"file": file}));
        req_id += 1;
        let mcp = without_audit_truncation_keys(name, &cli, parse_json(name, &mask_tmp(&text, tmp.path())));
        if let Some(diff) = first_diff("$", &cli, &mcp) {
            panic!("CLI/MCP mismatch for {name}: {diff}");
        }

        // MCP truncation path (`max_anomalies = 1`) must truncate both anchor & chain arrays
        // while preserving full `*_total` counts, setting `*_truncated = true`, and keeping `[0]` identical.
        let cut_text = session.call_tool(req_id, "cad_audit", json!({"file": file, "max_anomalies": 1}));
        req_id += 1;
        let cut = parse_json(name, &mask_tmp(&cut_text, tmp.path()));

        assert_eq!(cut["dim_anchor_anomalies_total"].as_u64(), Some(cli_anchors.len() as u64));
        assert_eq!(cut["dim_anchor_anomalies_truncated"].as_bool(), Some(true));
        let cut_anchors = cut["dim_anchor_anomalies"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} max_anomalies=1: dim_anchor_anomalies is not an array"));
        assert_eq!(cut_anchors.len(), 1);
        if let Some(diff) = first_diff("$.dim_anchor_anomalies[0]", &cli_anchors[0], &cut_anchors[0]) {
            panic!("{name} max_anomalies=1: kept anchor anomaly differs from CLI[0]: {diff}");
        }

        assert_eq!(cut["dim_chain_anomalies_total"].as_u64(), Some(cli_chains.len() as u64));
        assert_eq!(cut["dim_chain_anomalies_truncated"].as_bool(), Some(true));
        let cut_chains = cut["dim_chain_anomalies"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} max_anomalies=1: dim_chain_anomalies is not an array"));
        assert_eq!(cut_chains.len(), 1);
        if let Some(diff) = first_diff("$.dim_chain_anomalies[0]", &cli_chains[0], &cut_chains[0]) {
            panic!("{name} max_anomalies=1: kept chain anomaly differs from CLI[0]: {diff}");
        }
    }

    let rest = session.finish();
    assert!(rest.is_empty(), "unexpected extra MCP output lines: {rest:?}");
}

#[test]
fn mcp_audit_zero_anomaly_cap_keeps_totals_without_rows() {
    const ARRAYS: [&str; 3] = [
        "dim_anomalies",
        "dim_anchor_anomalies",
        "dim_chain_anomalies",
    ];
    let tmp = hermetic_tempdir();
    let overrides = write_dim_override_dxf(tmp.path());
    let geometry = write_dim_geom_anomalies_dxf(tmp.path(), "zero_cap_geom.dxf", 4, 1.0);
    let mut mcp = McpSession::spawn(Some("core"));
    mcp.initialize(json!(0));
    let mut id = 1;
    let mut covered = [false; 3];

    for file in [&overrides, &geometry] {
        for layout in ["Model", "all"] {
            let mut call = |cap: Option<usize>| {
                let mut args = json!({"file": path_str(file), "layout": layout});
                if let Some(cap) = cap {
                    args["max_anomalies"] = json!(cap);
                }
                let response = mcp.call_tool(id, "cad_audit", args);
                id += 1;
                parse_json("audit anomaly cap", &response)
            };
            let full = call(None);
            let one = call(Some(1));
            let zero = call(Some(0));

            let layers = |v: Value| -> Vec<Value> {
                if layout == "all" {
                    v["layouts_data"].as_array().expect("layouts_data").clone()
                } else {
                    vec![v]
                }
            };
            if layout == "all" {
                for key in ARRAYS {
                    let total_key = format!("{key}_total");
                    assert_eq!(zero[&total_key], full[&total_key], "{total_key} aggregate");
                }
            }
            let (full, one, zero) = (layers(full), layers(one), layers(zero));
            assert!(!full.is_empty());
            assert_eq!(full.len(), one.len());
            assert_eq!(full.len(), zero.len());
            for ((full, one), zero) in full.iter().zip(&one).zip(&zero) {
                for (i, key) in ARRAYS.iter().enumerate() {
                    let total_key = format!("{key}_total");
                    let trunc_key = format!("{key}_truncated");
                    let rows = full[*key].as_array().expect("full anomaly array");
                    covered[i] |= !rows.is_empty();
                    assert_eq!(zero[*key], json!([]), "{layout} {key} at zero");
                    assert_eq!(zero[&total_key], full[&total_key], "{total_key}");
                    assert_eq!(zero[&trunc_key], json!(!rows.is_empty()), "{trunc_key}");
                    assert_eq!(one[*key], json!(&rows[..rows.len().min(1)]), "{key} at one");
                    assert_eq!(one[&total_key], full[&total_key], "{total_key} at one");
                }
            }
        }
    }
    assert_eq!(covered, [true; 3], "fixtures must exercise every anomaly array");
    assert!(mcp.finish().is_empty());
}
