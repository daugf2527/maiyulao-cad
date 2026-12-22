use super::{LIVENESS, POLL, STDERR_TAIL_BYTES};
use super::support::{hermetic_cmd, path_str};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Instant;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// 读取 stderr 捕获文件的末尾约 STDERR_TAIL_BYTES 字节，临时目录绝对路径替换为 <tmp>
pub(super) fn stderr_tail(path: &Path, tmp: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(STDERR_TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
        .replace(path_str(tmp), "<tmp>")
}

/// 组码与值各占一行的 DXF 片段
pub(super) fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 图纸：$ACADVER AC1009、$INSUNITS 4（毫米），ENTITIES 中一条从 (0,0) 到 (len,len) 的 LINE
pub(super) fn write_line_dxf(path: &Path, len: &str) {
    let body = [
        dxf(&[
            "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70",
            "4", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0",
            "11", len, "21", len, "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    std::fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// 根对象 degraded_reasons（缺省视为空）
pub(super) fn reasons(v: &Value) -> Vec<&str> {
    v["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().map(|r| r.as_str().expect("reason is a string")).collect())
        .unwrap_or_default()
}

/// `maiyulao-cad mcp --profile core` 子进程：stdin 逐行写 JSON-RPC，stdout 由读线程逐行送入 mpsc，
/// stderr 重定向到临时目录内的文件；一次只发一个请求，下一行响应的 id 必须与之相同
pub(super) struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
    tmp: PathBuf,
    stderr_path: PathBuf,
}

impl McpSession {
    pub(super) fn spawn(tmp: &Path) -> Self {
        let stderr_path = tmp.join("mcp.stderr");
        // 输入目录与输出目录都在临时目录内，用 --workspace 放行
        let mut child = hermetic_cmd()
            .args(["mcp", "--profile", "core", "--workspace"])
            .arg(tmp)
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
            tmp: tmp.to_path_buf(),
            stderr_path,
        }
    }

    /// 先 kill + wait 回收子进程，再带 stderr 尾部 panic
    fn fail(&mut self, msg: &str) -> ! {
        let _ = self.child.kill();
        let _ = self.child.wait();
        panic!("{msg}; MCP stderr tail: {}", stderr_tail(&self.stderr_path, &self.tmp))
    }

    /// 读取下一行输出并解析为 JSON；recv_timeout 只作存活性守卫
    fn recv(&mut self) -> Value {
        let line = match self.lines.recv_timeout(LIVENESS) {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => self.fail(&format!("MCP stdout read failed: {e}")),
            Err(RecvTimeoutError::Timeout) => {
                self.fail(&format!("MCP server sent no line within {LIVENESS:?} (存活性检查，非性能断言)"))
            }
            Err(RecvTimeoutError::Disconnected) => self.fail("MCP server closed stdout before responding"),
        };
        match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => self.fail(&format!("MCP output line is not JSON: {e}")),
        }
    }

    /// 发送一行纯 JSON 请求并读取响应，响应 id 必须与请求一致
    pub(super) fn call(&mut self, req: Value) -> Value {
        let written = match self.stdin.as_mut() {
            Some(stdin) => writeln!(stdin, "{req}").and_then(|()| stdin.flush()),
            None => self.fail("MCP stdin is closed"),
        };
        if let Err(e) = written {
            self.fail(&format!("write MCP request failed: {e}"));
        }
        let resp = self.recv();
        assert_eq!(resp["id"], req["id"], "MCP response id does not match {} request", req["method"]);
        resp
    }

    pub(super) fn initialize(&mut self) {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": env!("CARGO_CRATE_NAME"), "version": "0"}
            }
        }));
        assert_eq!(resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION, "negotiated protocol version");
    }

    /// tools/call：断言 isError == false，content[0].text 解析为 JSON 返回
    pub(super) fn call_tool(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let resp = self.call(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        let Some(text) = resp["result"]["content"][0]["text"].as_str() else {
            self.fail(&format!("{name}: no content[0].text"))
        };
        if resp["result"]["isError"] != false {
            let head: String = text.chars().take(200).collect();
            self.fail(&format!("{name} failed: {}", head.replace(path_str(&self.tmp), "<tmp>")));
        }
        match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => self.fail(&format!("{name}: content[0].text is not JSON: {e}")),
        }
    }

    /// 关闭 stdin（EOF）→ 轮询等待退出（存活性上限 LIVENESS）→ 断言退出码 0 且没有多余输出行
    pub(super) fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + LIVENESS;
        let exit = loop {
            if let Some(exit) = self.child.try_wait().expect("try_wait maiyulao-cad mcp") {
                break exit;
            }
            if Instant::now() > deadline {
                self.fail(&format!(
                    "MCP server still running {LIVENESS:?} after stdin EOF (存活性检查，非性能断言)"
                ));
            }
            std::thread::sleep(POLL);
        };
        if !exit.success() {
            self.fail(&format!("MCP server exited with {exit}"));
        }
        let mut extra = 0usize;
        loop {
            match self.lines.recv_timeout(LIVENESS) {
                Ok(_) => extra += 1,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => self.fail(&format!(
                    "MCP stdout still open {LIVENESS:?} after exit (存活性检查，非性能断言)"
                )),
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

/// 测试中途 panic 时也回收 MCP 子进程。drop 中不能再 panic，故忽略结果；
/// finish() 之后子进程已回收，此时 kill / wait 均为无操作
impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
