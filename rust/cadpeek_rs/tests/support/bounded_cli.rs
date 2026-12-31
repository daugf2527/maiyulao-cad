use serde_json::Value;
use std::fs::File;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

const LIVENESS: Duration = Duration::from_secs(60);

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
pub(super) fn hermetic_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    dir
}

pub(super) fn path_str(p: &Path) -> &str {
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

/// 有界等待地运行一次 CLI：stdout/stderr 重定向到 TempDir 文件，每 20 ms 轮询 try_wait；超过 LIVENESS 仍未
/// 退出则 kill + wait 回收后 panic（附 stderr 尾部）。返回 (退出状态, stdout, stderr)
fn run_bounded(args: &[&str], tmp: &Path, tag: &str) -> (ExitStatus, Vec<u8>, String) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut child = hermetic_cmd()
        .args(args)
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"))
        .spawn()
        .expect("spawn maiyulao-cad");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll maiyulao-cad") {
            break status;
        }
        if start.elapsed() > LIVENESS {
            child.kill().expect("kill non-terminating maiyulao-cad");
            child.wait().expect("reap killed maiyulao-cad");
            let stderr = String::from_utf8_lossy(&std::fs::read(&err_path).unwrap_or_default()).into_owned();
            panic!(
                "liveness failure (存活性检查，非性能断言): {tag} did not terminate within {LIVENESS:?}; stderr tail: {}",
                tail(&stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = std::fs::read(&out_path).expect("read stdout capture");
    let stderr = std::fs::read(&err_path).expect("read stderr capture");
    (status, stdout, String::from_utf8_lossy(&stderr).into_owned())
}

/// 运行 CLI，断言退出码 0 并把 stdout 解析为 JSON
pub(super) fn run_json(args: &[&str], tmp: &Path, tag: &str) -> Value {
    let (status, stdout, stderr) = run_bounded(args, tmp, tag);
    assert!(status.success(), "{tag}: exit {:?}; stderr tail: {}", status.code(), tail(&stderr));
    serde_json::from_slice(&stdout).unwrap_or_else(|e| panic!("{tag}: stdout is not JSON: {e}"))
}
