#![cfg(feature = "cli")]
//! query 对纯 MINSERT 阵列的单页物化（只展开所请求的那一页单元格）在完全平局时与全量排序同序
//! —— CLI 黑盒测试
//!
//! 夹具：两个 MINSERT 引用同一个单 LINE 块、插入点相同；行距为 0，所以同一列的所有单元格锚点重合，
//! 且两个阵列的 LINE 句柄相同，形成跨阵列、跨行的完全平局。完全平局按场景次序（阵列的绘制次序，
//! 其后按行优先的单元格次序）排列；行数取 100：既让阵列足够大、触发单页物化（小阵列直接全量展开），
//! 又使按字符串比较实例路径（"[10,0]" 排在 "[2,0]" 前）与场景次序不同，任何回退到字符串次序的实现都会被
//! 拼接比较发现。
use serde_json::Value;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");
/// 单次调用的存活性上限（debug 构建实测远低于 1 秒）
const CALL_LIMIT: Duration = Duration::from_secs(60);

const ROWS: usize = 100;
const COLS: usize = 3;
const GRIDS: [&str; 2] = ["2C0", "2C1"];
const TOTAL: usize = ROWS * COLS * 2;
const PAGE_LIMIT: usize = 37;

/// 测试临时目录：根部放一个空的 .git 目录，阻止 CLI 向上加载祖先目录里的 .maiyulao-context.toml
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn tail(s: &str) -> &str {
    let mut start = s.len().saturating_sub(2000);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// 有界运行：stdout/stderr 写入 TempDir 内的文件，轮询 try_wait；超时先 kill + wait 回收再 panic
fn run_json(tmp: &Path, tag: &str, args: &[&str]) -> Value {
    let out_path = tmp.join(format!("{tag}.stdout.json"));
    let err_path = tmp.join(format!("{tag}.stderr.txt"));
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout file"))
        .stderr(File::create(&err_path).expect("create stderr file"))
        .spawn()
        .expect("spawn maiyulao-cad");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if started.elapsed() > CALL_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
            panic!("maiyulao-cad {args:?} exceeded {CALL_LIMIT:?}; stderr tail: {}", tail(&stderr));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    assert!(
        status.success(),
        "maiyulao-cad {args:?} failed with {:?}; stderr tail: {}",
        status.code(),
        tail(&stderr)
    );
    let stdout = std::fs::read(&out_path).expect("read stdout file");
    serde_json::from_slice(&stdout).unwrap_or_else(|e| {
        panic!("maiyulao-cad {args:?}: stdout is not JSON ({e}); stderr tail: {}", tail(&stderr))
    })
}

fn write_grid_dxf(dir: &Path) -> PathBuf {
    let mut s = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n9\n$HANDSEED\n5\n1000\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\nDASH\n70\n0\n10\n0.0\n20\n0.0\n\
0\nLINE\n5\n1A0\n8\n0\n10\n0.0\n20\n0.0\n11\n3.0\n21\n4.0\n0\nENDBLK\n\
0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
    );
    for handle in GRIDS {
        // 70 = 列数，71 = 行数，44 = 列距，45 = 行距（0：同一列各行重合）
        s.push_str(&format!(
            "0\nINSERT\n5\n{handle}\n8\n0\n2\nDASH\n10\n10.0\n20\n50.0\n70\n{COLS}\n71\n{ROWS}\n44\n10.0\n45\n0.0\n"
        ));
    }
    s.push_str("0\nENDSEC\n0\nEOF\n");
    let p = dir.join("grid.dxf");
    std::fs::write(&p, s).expect("write grid dxf");
    p
}

fn row_key(e: &Value) -> String {
    e["insert_handle_path"]
        .as_array()
        .expect("block entity carries insert_handle_path")
        .iter()
        .map(|v| v.as_str().expect("insert_handle_path element is a string"))
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn array_page_ties_follow_scene_order() {
    let tmp = hermetic_tempdir();
    let dxf = write_grid_dxf(tmp.path());
    let file = path_str(&dxf);

    let full = run_json(tmp.path(), "full", &["query", file, "--include-points", "--limit", "0", "--json"]);
    let full_rows = full["entities"].as_array().expect("entities array");
    assert_eq!(full_rows.len(), TOTAL, "full query row count");
    let full_keys: Vec<String> = full_rows.iter().map(row_key).collect();

    // 全序：列按 x 升序；同列完全平局按阵列绘制次序，其后按行号数值升序
    let expected: Vec<String> = (0..COLS)
        .flat_map(|c| {
            GRIDS
                .iter()
                .flat_map(move |g| (0..ROWS).map(move |r| format!("{g}[{r},{c}]")))
        })
        .collect();
    assert_eq!(full_keys, expected, "full order: (y desc, x asc, handle, scene order)");

    let mut concat = Vec::with_capacity(TOTAL);
    let mut offset = 0;
    while offset < TOTAL {
        let off = offset.to_string();
        let limit = PAGE_LIMIT.to_string();
        let page = run_json(
            tmp.path(),
            &format!("page{offset}"),
            &["query", file, "--include-points", "--offset", &off, "--limit", &limit, "--json"],
        );
        assert_eq!(page["total"].as_u64(), Some(TOTAL as u64), "page total at offset {offset}");
        let rows = page["entities"].as_array().expect("page entities array");
        assert!(!rows.is_empty(), "empty page at offset {offset}");
        concat.extend(rows.iter().map(row_key));
        offset += rows.len();
    }
    assert_eq!(concat, full_keys, "concatenated pages must equal the full order");
}
