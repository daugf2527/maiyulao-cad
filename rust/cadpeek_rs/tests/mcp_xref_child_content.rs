#![cfg(feature = "cli")]
//! 同一 MCP 会话内只改写 XREF 子图时 measure 的内容跟随变化 —— MCP 黑盒测试
//! 合成 R12 闭包：host.dxf 的块 CHILD 为外参（70 = 4，组码 1 引用同目录 child.dxf），在原点插入一次，宿主
//! 自身没有其他实体；child.dxf 是 4 条 LINE 围成的 0..10 正方形（面积 100）。在一个 `maiyulao-cad mcp`
//! 会话中先调用 cad_measure，再只把 child.dxf 改写为 0..20 正方形（面积 400）后调用一次，最后写回原字节再调用
//! 一次：total_net_area 依次为 100、400、100，宿主文件始终不变。cad_measure 与 cad_measure {loops: true}
//! 各用一个测试、各开一个会话。
//! 测试卫生：夹具写入带空 .git 目录的 TempDir；二进制以绝对路径调用，子进程清除所有 CADPEEK_* / MAIYULAO_*
//! 变量（因此不启用 measure 磁盘缓存），不传 --context / --save-context；服务端 stderr 重定向到 TempDir
//! 中的文件，失败消息附其尾部。
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// MCP 读取与退出等待的存活性上限（存活性检查，非性能断言）：实测最慢一次 tools/call 约 0.02 s
/// （cad_measure，debug 构建），60 s >= 15x
const LIVENESS: Duration = Duration::from_secs(60);

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量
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

/// 测试临时目录：根部放一个空的 .git 目录，作为上下文文件向上查找的边界
fn hermetic_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    dir
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 最后约 2000 字节（按字符边界截取）
fn tail(text: &str) -> &str {
    let mut start = text.len().saturating_sub(2000);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 文件头：$ACADVER AC1009、$INSUNITS 4（毫米）
fn r12_header() -> String {
    dxf(&["0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70", "4", "0", "ENDSEC"])
}

/// 4 条 LINE 围成的 0..side 正方形
fn r12_square(side: &str) -> String {
    let corners = [["0", "0"], [side, "0"], [side, side], ["0", side]];
    let mut text = r12_header() + dxf(&["0", "SECTION", "2", "ENTITIES"]).as_str();
    for i in 0..4 {
        let ([x0, y0], [x1, y1]) = (corners[i], corners[(i + 1) % 4]);
        text.push_str(&dxf(&["0", "LINE", "8", "0", "10", x0, "20", y0, "30", "0", "11", x1, "21", y1, "31", "0"]));
    }
    text + dxf(&["0", "ENDSEC", "0", "EOF"]).as_str()
}

/// 在 dir 写入 host.dxf（外参块 CHILD -> child.dxf，原点插入一次）与 child.dxf（0..10 正方形），返回二者路径
fn write_closure(dir: &Path) -> (PathBuf, PathBuf) {
    let host = r12_header()
        + dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10", "0.0", "20",
            "0.0", "30", "0.0", "3", "CHILD", "1", "child.dxf", "0", "ENDBLK", "8", "0", "0", "ENDSEC",
        ])
        .as_str()
        + dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0.0", "20", "0.0", "30",
            "0.0", "0", "ENDSEC", "0", "EOF",
        ])
        .as_str();
    let (host_path, child_path) = (dir.join("host.dxf"), dir.join("child.dxf"));
    std::fs::write(&host_path, host).expect("write host.dxf");
    std::fs::write(&child_path, r12_square("10")).expect("write child.dxf");
    (host_path, child_path)
}

/// 一个 `maiyulao-cad mcp` 会话：读线程把 stdout 按行送入通道，recv_timeout 作存活性守卫；
/// stderr 写入 TempDir 中的文件，失败消息附其尾部；Drop 时 kill + wait 回收子进程
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
    stderr_path: PathBuf,
}

impl McpSession {
    fn spawn(tmp: &Path) -> Self {
        let stderr_path = tmp.join("mcp.stderr");
        let mut child = hermetic_cmd()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr_path).expect("create MCP stderr capture"))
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
            stderr_path,
        }
    }

    /// 服务端 stderr 的最后约 2000 字节
    fn stderr_tail(&self) -> String {
        let bytes = std::fs::read(&self.stderr_path).unwrap_or_default();
        tail(&String::from_utf8_lossy(&bytes)).to_string()
    }

    /// 一次只发一个请求：写一行纯 JSON，再读取输出直到出现同一 id 的响应（跳过不带该 id 的行，如通知）
    fn call(&mut self, req: Value) -> Value {
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        if let Err(e) = writeln!(stdin, "{req}").and_then(|()| stdin.flush()) {
            panic!("write MCP request failed ({e}); stderr tail: {}", self.stderr_tail());
        }
        loop {
            let line = match self.lines.recv_timeout(LIVENESS) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => panic!("read MCP stdout failed ({e}); stderr tail: {}", self.stderr_tail()),
                Err(RecvTimeoutError::Timeout) => panic!(
                    "MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言); stderr tail: {}",
                    self.stderr_tail()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "MCP server closed stdout before responding; stderr tail: {}",
                    self.stderr_tail()
                ),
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
                "clientInfo": {"name": "mcp_xref_child_content", "version": "0"}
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

    /// 关闭 stdin（EOF）→ 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 且没有多余的输出行
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + LIVENESS;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("try_wait maiyulao-cad mcp") {
                break status;
            }
            if Instant::now() >= deadline {
                panic!(
                    "MCP server still running {LIVENESS:?} after stdin EOF (存活性检查，非性能断言); stderr tail: {}",
                    self.stderr_tail()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "MCP server exited with {status}; stderr tail: {}", self.stderr_tail());
        let mut extra = 0usize;
        loop {
            match self.lines.recv_timeout(LIVENESS) {
                Ok(_) => extra += 1,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!(
                    "MCP stdout still open {LIVENESS:?} after exit (存活性检查，非性能断言); stderr tail: {}",
                    self.stderr_tail()
                ),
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

/// 在同一会话中依次测量：原始闭包、只改写 child.dxf 为 0..20 正方形之后、写回原字节之后；
/// extra 为 cad_measure 的额外参数（file 由此函数填入）。返回三个 total_net_area
fn areas_across_child_rewrite(extra: Value) -> [f64; 3] {
    let tmp = hermetic_tempdir();
    let (host, child) = write_closure(tmp.path());
    let host_bytes = std::fs::read(&host).expect("read host.dxf");
    let original = std::fs::read(&child).expect("read child.dxf");
    let mut arguments = extra;
    arguments["file"] = json!(path_str(&host));

    let mut session = McpSession::spawn(tmp.path());
    session.initialize();
    let mut ids = 1u64..;
    let mut net_area = |state: &str| -> f64 {
        let v = session.call_tool(ids.next().expect("request id"), "cad_measure", arguments.clone());
        v["total_net_area"]
            .as_f64()
            .unwrap_or_else(|| panic!("cad_measure {arguments} ({state}): total_net_area missing"))
    };
    let area_original = net_area("original");
    std::fs::write(&child, r12_square("20")).expect("rewrite child.dxf");
    let area_edited = net_area("child rewritten");
    std::fs::write(&child, &original).expect("restore child.dxf");
    let area_restored = net_area("child restored");
    session.finish();
    assert_eq!(std::fs::read(&host).expect("read host.dxf"), host_bytes, "host.dxf must stay untouched");
    [area_original, area_edited, area_restored]
}

fn assert_follows_child([original, edited, restored]: [f64; 3], tag: &str) {
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs());
    assert!(close(original, 100.0), "{tag}: original closure area {original}");
    assert!(close(edited, 400.0), "{tag}: area after rewriting only the child {edited}");
    assert!(!close(edited, original), "{tag}: area unchanged after rewriting only the child");
    assert!(close(restored, original), "{tag}: area {restored} not restored to {original} after writing the child back");
}

#[test]
fn same_session_measure_follows_xref_child_rewrite() {
    assert_follows_child(areas_across_child_rewrite(json!({})), "cad_measure");
}

#[test]
fn same_session_loops_follow_xref_child_rewrite() {
    assert_follows_child(areas_across_child_rewrite(json!({"loops": true})), "cad_measure loops");
}
