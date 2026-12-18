#![cfg(feature = "cli")]
//! 并行 loop noding 的降级原因与 rayon 线程数无关 —— CLI 黑盒确定性门禁
//!
//! 这是公开行为上的 CLI 冒烟：同一张图在 RAYON_NUM_THREADS=1/2/8 下各跑 2 次 `measure --json`，
//! 根 `degraded_reasons` 必须逐字节一致。公开输入上 pair 预算通常在首条边就越界，单靠本测试不足以
//! 证明修复；修复的证明是 src/scene_ir/tests.rs 中构造输入的单元测试（两个预算同时越界时
//! 1/2/8 线程都报 pair_limit，只有 split 预算越界时都报 split_limit）。
use serde_json::Value;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 存活性上限（非性能断言）：实测每次 ≤ 1.6 s（debug 构建，2200 条 LINE），60 s ≥ 35×
const LIVENESS_LIMIT: Duration = Duration::from_secs(60);
/// 每个线程数的重复次数
const RUNS_PER_THREAD_COUNT: usize = 2;
/// 网格边长：GRID 条水平线 × GRID 条竖线，构成一个连通簇（n_segments = 2 × GRID ≥ 2048，走并行 gather）
const GRID: usize = 1100;

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 CADPEEK_NODING_BUDGET_MS / CADPEEK_XREF_ROOT）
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

/// 测试临时目录：根部放一个空的 .git 目录。CLI 会从图纸所在目录逐级向上查找
/// .maiyulao-context.toml，遇到含 .git 的目录即停止；没有这个边界时，系统临时目录的祖先
/// 目录（如 /tmp）里的规则包会被加载，改写或打断测试结果。
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

/// grid.dxf：GRID 条水平 LINE（y = 0..GRID，x 从 -1 到 GRID）与 GRID 条竖直 LINE（x = 0..GRID，
/// y 从 -1 到 GRID），全部在图层 0，两两真相交
fn write_grid_dxf(dir: &Path) -> PathBuf {
    let end = GRID as f64;
    let mut ents = String::new();
    for y in 0..GRID {
        let y = y as f64;
        ents.push_str(&format!(
            "0\nLINE\n8\n0\n10\n-1.0\n20\n{y:.1}\n11\n{end:.1}\n21\n{y:.1}\n"
        ));
    }
    for x in 0..GRID {
        let x = x as f64;
        ents.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x:.1}\n20\n-1.0\n11\n{x:.1}\n21\n{end:.1}\n"
        ));
    }
    let p = dir.join("grid.dxf");
    std::fs::write(&p, format!("{DXF_HEAD}{ents}{DXF_TAIL}")).expect("write synthetic dxf");
    p
}

/// 取 stderr 末尾约 2000 字节，供失败信息引用
fn stderr_tail(stderr: &[u8]) -> String {
    let start = stderr.len().saturating_sub(2000);
    String::from_utf8_lossy(&stderr[start..]).into_owned()
}

/// 有界等待：stdout/stderr 重定向到 TempDir 文件，try_wait 轮询；超过 limit 仍未退出则
/// kill + wait 回收，并在 panic 信息中附 stderr 末尾。只判断“是否终止”，不做任何耗时断言。
fn run_with_liveness_guard(
    cmd: &mut Command,
    limit: Duration,
    tmp: &Path,
    tag: &str,
) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut child = cmd
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"))
        .spawn()
        .expect("spawn maiyulao-cad");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll maiyulao-cad") {
            break status;
        }
        if start.elapsed() > limit {
            child.kill().expect("kill non-terminating maiyulao-cad");
            child.wait().expect("reap killed maiyulao-cad");
            let stderr = std::fs::read(&err_path).unwrap_or_default();
            panic!(
                "liveness failure (存活性检查，非性能断言): {tag} did not terminate within {limit:?}; \
                 stderr tail: {}",
                stderr_tail(&stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = std::fs::read(&out_path).expect("read stdout capture");
    let stderr = std::fs::read(&err_path).expect("read stderr capture");
    (status, stdout, stderr)
}

/// 以给定线程数跑一次 `measure <grid> --json`，返回序列化后的根 degraded_reasons
fn measure_reasons(tmp: &Path, dxf: &Path, threads: usize, run: usize) -> String {
    let tag = format!("measure_t{threads}_r{run}");
    let mut cmd = hermetic_cmd();
    cmd.arg("measure")
        .arg(dxf)
        .arg("--json")
        .env("RAYON_NUM_THREADS", threads.to_string())
        .env("CADPEEK_NODING_BUDGET_MS", "1");
    let (status, stdout, stderr) = run_with_liveness_guard(&mut cmd, LIVENESS_LIMIT, tmp, &tag);
    assert!(
        status.success(),
        "{tag}: exit {:?}; stderr tail: {}",
        status.code(),
        stderr_tail(&stderr)
    );
    let v: Value = serde_json::from_slice(&stdout).unwrap_or_else(|e| {
        panic!("{tag}: stdout is not JSON: {e}; stderr tail: {}", stderr_tail(&stderr))
    });
    let reasons = v
        .get("degraded_reasons")
        .unwrap_or_else(|| panic!("{tag}: root degraded_reasons missing"));
    assert!(reasons.is_array(), "{tag}: root degraded_reasons is not an array: {reasons}");
    serde_json::to_string(reasons).expect("serialize degraded_reasons")
}

#[test]
fn measure_noding_reason_is_byte_identical_across_thread_counts() {
    let tmp = hermetic_tempdir();
    let dxf = write_grid_dxf(tmp.path());
    let mut baseline: Option<String> = None;
    for threads in [1, 2, 8] {
        for run in 0..RUNS_PER_THREAD_COUNT {
            let reasons = measure_reasons(tmp.path(), &dxf, threads, run);
            match &baseline {
                None => baseline = Some(reasons),
                Some(first) => assert_eq!(
                    &reasons, first,
                    "threads={threads} run={run}: degraded_reasons differ from the first run"
                ),
            }
        }
    }
    let baseline = baseline.expect("at least one run");
    assert!(
        baseline.contains("pair_limit="),
        "expected a loop noding pair_limit reason, got {baseline}"
    );
}
