#![cfg(feature = "cli")]
//! query 游标分页在部分排序分支与大量 tie 下无损且稳定、--regex 模式 2048 字节上限与病态模式在存活性上限内终止
//! —— CLI 黑盒测试
//!
//! 已知缺陷避让：分页只做 query 对 query 的同入口拼接比较，不经 inspect（inspect.texts 与 query --type ANY_TEXT
//! 的排序不一致，且 inspect 对 MINSERT 只展开前 2500 个单元格）；TEXT 用默认对齐（无 72/73 组码），不用块属性
//! 实体（顶层 INSERT 的 ATTRIB 不检查图层冻结/关闭与不可见标志）；
//! 用法错误只断言“非零退出 + 错误信息子串”，不固化具体退出码与错误分类（当前多类用法错误被归为
//! RUNTIME_ERROR 并以 exit 1 退出，而约定应为 exit 2）；
//! 目录入口不传 --limit/--offset（当前目录模式把 --limit 0 当作 1，并忽略 --offset）。
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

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

/// 测试临时目录：根部放一个空的 .git 目录。CLI 与 MCP 会从图纸所在目录逐级向上查找
/// .maiyulao-context.toml，遇到含 .git 的目录即停止；没有这个边界时，系统临时目录的祖先
/// 目录（如 /tmp）里的规则包会被加载，改写或打断测试结果。
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn run(args: &[&str]) -> Output {
    hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad")
}

fn parse_json(label: &str, stdout: &[u8]) -> Value {
    serde_json::from_slice(stdout).unwrap_or_else(|e| {
        panic!(
            "{label}: stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(stdout)
        )
    })
}

fn run_json(args: &[&str]) -> Value {
    let out = run(args);
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&format!("maiyulao-cad {args:?}"), &out.stdout)
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

fn write_dxf(dir: &Path, name: &str, entities: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("{DXF_HEAD}{entities}{DXF_TAIL}")).expect("write synthetic dxf");
    p
}

// ---------------------------------------------------------------------------------------------
// 游标分页拼接 == 全序（部分排序分支）
// ---------------------------------------------------------------------------------------------

/// 分页夹具（显式 5 组码 handle，使 tie-break 期望可直接写出；TEXT 均 h=2、默认对齐）：
/// - BLOCK CELL：TEXT 1A0 "C" @(0,0)；BLOCK TWIN：TEXT 1B0 "T" @(0,0)
/// - MINSERT 2C0：CELL @(100,100)，10 列 × 20 行，列距 10、行距 8 → 200 个单元（第 r 行 y = 100 + 8r，第 19 行 y = 252）
/// - INSERT 2D2、2D1：TWIN 同点 @(150,252)（文件中 2D2 先写）
/// - TEXT 3E5..3E0（"S5".."S0"）同点 @(130,252)，由 write_paging_dxf 按文件逆序追加
const PAGING_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n9\n$HANDSEED\n5\n1000\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\nCELL\n70\n0\n10\n0.0\n20\n0.0\n0\nTEXT\n5\n1A0\n8\n0\n10\n0.0\n20\n0.0\n40\n2.0\n1\nC\n0\nENDBLK\n\
0\nBLOCK\n8\n0\n2\nTWIN\n70\n0\n10\n0.0\n20\n0.0\n0\nTEXT\n5\n1B0\n8\n0\n10\n0.0\n20\n0.0\n40\n2.0\n1\nT\n0\nENDBLK\n\
0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
0\nINSERT\n5\n2C0\n8\n0\n2\nCELL\n10\n100.0\n20\n100.0\n70\n10\n71\n20\n44\n10.0\n45\n8.0\n\
0\nINSERT\n5\n2D2\n8\n0\n2\nTWIN\n10\n150.0\n20\n252.0\n\
0\nINSERT\n5\n2D1\n8\n0\n2\nTWIN\n10\n150.0\n20\n252.0\n";

/// 200 个 MINSERT 单元 + 2 个同点 TWIN 插入 + 6 个同点 TEXT
const PAGING_TOTAL: usize = 208;
const PAGE_LIMIT: usize = 5;

/// 全序前 18 行的 (handle_hex, insert_handle_path) 期望：y=252 一行按 x 升序；(130,252) 处 tie 按 handle
/// 1A0 < 3E0 < … < 3E5（文件中按 3E5..3E0 逆序写入，排除“按文件顺序”偶然正确）；(150,252) 处 tie 按 handle
/// 1A0 < 1B0，同一 handle 的完全平局保持场景（绘制）遍历次序 2D2、2D1（文件中 2D2 先写），与 inspect.texts
/// 的次序一致
const HEAD_KEYS: [(&str, &str); 18] = [
    ("1A0", "2C0[19,0]"),
    ("1A0", "2C0[19,1]"),
    ("1A0", "2C0[19,2]"),
    ("1A0", "2C0[19,3]"),
    ("3E0", ""),
    ("3E1", ""),
    ("3E2", ""),
    ("3E3", ""),
    ("3E4", ""),
    ("3E5", ""),
    ("1A0", "2C0[19,4]"),
    ("1A0", "2C0[19,5]"),
    ("1B0", "2D2"),
    ("1B0", "2D1"),
    ("1A0", "2C0[19,6]"),
    ("1A0", "2C0[19,7]"),
    ("1A0", "2C0[19,8]"),
    ("1A0", "2C0[19,9]"),
];

fn write_paging_dxf(dir: &Path) -> PathBuf {
    let mut s = String::from(PAGING_HEAD);
    for i in (0..6).rev() {
        s.push_str(&format!(
            "0\nTEXT\n5\n3E{i}\n8\n0\n10\n130.0\n20\n252.0\n40\n2.0\n1\nS{i}\n"
        ));
    }
    s.push_str(DXF_TAIL);
    let p = dir.join("paging.dxf");
    std::fs::write(&p, s).expect("write paging dxf");
    p
}

/// 行唯一键：(handle_hex, insert_handle_path 以 '/' 连接；顶层实体无该字段时为空串)
fn row_key(e: &Value) -> (String, String) {
    let handle = e["handle_hex"]
        .as_str()
        .unwrap_or_else(|| panic!("row without handle_hex: {e}"))
        .to_string();
    let path = e
        .get("insert_handle_path")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| s.as_str().expect("insert_handle_path element is a string"))
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    (handle, path)
}

fn bbox_min_xy(e: &Value) -> (f64, f64) {
    let x = e["bbox"][0].as_f64();
    let y = e["bbox"][1].as_f64();
    match (x, y) {
        (Some(x), Some(y)) => (x, y),
        _ => panic!("row without numeric bbox: {e}"),
    }
}

#[test]
fn query_cursor_pages_concat_equal_full_order_partial_sort() {
    let tmp = hermetic_tempdir();
    let dxf = write_paging_dxf(tmp.path());
    let f = path_str(&dxf);

    // 全序基线：--limit 0 不限条数 → need_prefix = total，走整体排序分支
    let full = run_json(&["query", f, "--offset", "0", "--limit", "0", "--json"]);
    assert_eq!(full["total"].as_u64(), Some(PAGING_TOTAL as u64), "full: total");
    assert_eq!(full["returned"].as_u64(), Some(PAGING_TOTAL as u64), "full: returned");
    assert!(
        full.get("next_offset").is_some_and(Value::is_null),
        "full: next_offset must be null, got {:?}",
        full.get("next_offset")
    );
    let rows = full["entities"].as_array().expect("full: entities array");
    assert_eq!(rows.len(), PAGING_TOTAL, "full: entities length");
    let full_keys: Vec<(String, String)> = rows.iter().map(row_key).collect();
    let distinct: BTreeSet<&(String, String)> = full_keys.iter().collect();
    assert_eq!(
        distinct.len(),
        PAGING_TOTAL,
        "full: (handle_hex, insert_handle_path) keys must be pairwise distinct"
    );
    let head: Vec<(&str, &str)> = full_keys[..HEAD_KEYS.len()]
        .iter()
        .map(|(h, p)| (h.as_str(), p.as_str()))
        .collect();
    assert_eq!(head, HEAD_KEYS, "full: head order (y desc, x asc, handle_hex, scene order)");
    // TEXT 默认对齐时 bbox 左下角即插入点（排序锚点）；两侧同源序列化值，直接比较、无需容差
    for (i, pair) in rows.windows(2).enumerate() {
        let (x0, y0) = bbox_min_xy(&pair[0]);
        let (x1, y1) = bbox_min_xy(&pair[1]);
        assert!(y1 <= y0, "full rows {i}->{}: bbox[1] must be non-increasing ({y0} -> {y1})", i + 1);
        if y1 == y0 {
            assert!(x1 >= x0, "full rows {i}->{}: same y, bbox[0] must be non-decreasing ({x0} -> {x1})", i + 1);
        }
    }

    // 沿 next_offset 游标逐页拉取（每页 PAGE_LIMIT 行）。部分排序分支条件：need_prefix = offset + cap < total / 4 = 52。
    // offset ∈ {0, 5, …, 45} 的 10 页 need_prefix ∈ [5, 50] → select_nth_unstable_by + 前缀排序；offset ≥ 50 走整体排序。
    // (130,252) 处 tie 组位于全序下标 3..=9（跨第 1/2 页页界、止于第 2 页末），(150,252) 处 tie 组位于 11..=13，
    // 全部落在部分排序页内。CLI 输出看不出实际走了哪个分支，因此只用编译期断言固定这一划分：
    // offset 45 的页走部分排序、offset 50 的页走整体排序，且覆盖 HEAD_KEYS 的各页都在部分排序区间内
    const _: () = assert!(45 + PAGE_LIMIT < PAGING_TOTAL / 4 && 50 + PAGE_LIMIT >= PAGING_TOTAL / 4);
    const _: () = assert!(HEAD_KEYS.len().div_ceil(PAGE_LIMIT) * PAGE_LIMIT < PAGING_TOTAL / 4);
    let limit = PAGE_LIMIT.to_string();
    let mut concat: Vec<(String, String)> = Vec::with_capacity(PAGING_TOTAL);
    let mut offset = 0usize;
    let mut pages = 0usize;
    loop {
        let off = offset.to_string();
        let page = run_json(&["query", f, "--offset", off.as_str(), "--limit", limit.as_str(), "--json"]);
        let expect_returned = PAGE_LIMIT.min(PAGING_TOTAL - offset);
        let expect_next =
            (offset + expect_returned < PAGING_TOTAL).then_some(offset + expect_returned);
        assert_eq!(page["total"].as_u64(), Some(PAGING_TOTAL as u64), "page @{offset}: total");
        assert_eq!(page["offset"].as_u64(), Some(offset as u64), "page @{offset}: offset");
        assert_eq!(
            page["returned"].as_u64(),
            Some(expect_returned as u64),
            "page @{offset}: returned"
        );
        // next_offset 键必须存在：末页为显式 null，而不是省略该键
        assert_eq!(
            page.get("next_offset"),
            Some(&expect_next.map_or(Value::Null, Value::from)),
            "page @{offset}: next_offset (an explicit null on the last page, never omitted)"
        );
        assert_eq!(
            page["truncated"].as_bool(),
            Some(expect_next.is_some()),
            "page @{offset}: truncated"
        );
        let rows = page["entities"].as_array().expect("page: entities array");
        assert_eq!(rows.len(), expect_returned, "page @{offset}: entities length");
        concat.extend(rows.iter().map(row_key));
        pages += 1;
        match page["next_offset"].as_u64() {
            Some(next) => offset = next as usize,
            None => break,
        }
    }
    assert_eq!(concat, full_keys, "concatenated pages != full order");
    assert_eq!(
        pages,
        PAGING_TOTAL.div_ceil(PAGE_LIMIT),
        "page count for {PAGING_TOTAL} rows at --limit {PAGE_LIMIT}"
    );
}

// ---------------------------------------------------------------------------------------------
// --regex 字节长度上限（三入口）与病态模式终止性（存活性检查，不测耗时）
// ---------------------------------------------------------------------------------------------

const REGEX_LIMIT_MSG: &str = "exceeds maximum length of 2048 bytes";
/// 回溯型引擎在 "a"×200+"!" 上指数级爆炸的模式；regex crate 为有限自动机实现，应线性完成且语义正确
const PATHOLOGICAL: &str = "(a+)+$";
/// 存活性上限（非性能断言）：实测每次 ≤ 0.02 s（debug 构建），60 s ≥ 100×
const LIVENESS_LIMIT: Duration = Duration::from_secs(60);

/// rx.dxf：TEXT "a"×200+"!" @(0,100)、TEXT "a"×40 @(0,50)（h=10，默认对齐）+ 5 条短 LINE；
/// 另建 docs/ 仅含 rx.dxf 副本，`inspect docs -o cat` 生成目录索引。返回 (rx.dxf, cat)
fn write_rx_fixture(tmp: &Path) -> (PathBuf, PathBuf) {
    let mut ents = format!(
        "0\nTEXT\n8\n0\n10\n0.0\n20\n100.0\n40\n10.0\n1\n{}!\n",
        "a".repeat(200)
    );
    ents.push_str(&format!(
        "0\nTEXT\n8\n0\n10\n0.0\n20\n50.0\n40\n10.0\n1\n{}\n",
        "a".repeat(40)
    ));
    for i in 0..5 {
        let x = 10 * i;
        ents.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x}.0\n20\n0.0\n11\n{}.0\n21\n1.0\n",
            x + 1
        ));
    }
    let dxf = write_dxf(tmp, "rx.dxf", &ents);
    let docs = tmp.join("docs");
    std::fs::create_dir_all(&docs).expect("create docs dir");
    std::fs::copy(&dxf, docs.join("rx.dxf")).expect("copy rx.dxf into docs");
    let cat = tmp.join("cat");
    run_json(&["inspect", path_str(&docs), "-o", path_str(&cat), "--json"]);
    // 前置条件：E3 必须命中目录索引搜索，而不是回退为逐图直搜（已知缺陷：没有目录索引时的逐图直搜会吞掉
    // 请求级正则错误，超长正则也返回 exit 0、ok = true 与 0 命中，超限断言将失去意义）
    assert!(
        cat.join("catalog_search.jsonl").is_file(),
        "inspect <dir> -o <cat> did not produce catalog_search.jsonl"
    );
    (dxf, cat)
}

/// 三条 query 正则入口：E1 文件 `--text`、E2 场景 `--type ANY_TEXT --text`、E3 目录索引（不传 --limit/--offset）
fn regex_entries<'a>(dxf: &'a str, cat: &'a str, pat: &'a str) -> [(&'static str, Vec<&'a str>); 3] {
    [
        (
            "E1 query <file> --text --regex",
            vec!["query", dxf, "--text", pat, "--regex", "--json"],
        ),
        (
            "E2 query <file> --type ANY_TEXT --text --regex",
            vec!["query", dxf, "--type", "ANY_TEXT", "--text", pat, "--regex", "--json"],
        ),
        (
            "E3 query <catalog> --text --regex",
            vec!["query", cat, "--text", pat, "--regex", "--json"],
        ),
    ]
}

#[test]
fn regex_pattern_over_2048_bytes_rejected() {
    let tmp = hermetic_tempdir();
    let (dxf, cat) = write_rx_fixture(tmp.path());
    let (f, c) = (path_str(&dxf), path_str(&cat));

    // 上限按字节计：ASCII 2049 字节；"中" 为 3 字节 UTF-8，683 个 = 2049 字节（按字符计只有 683，会被误放行）
    for pat in ["a".repeat(2049), "中".repeat(683)] {
        for (name, args) in regex_entries(f, c, &pat) {
            let label = format!("{name} [{} bytes]", pat.len());
            let out = run(&args);
            assert!(
                !out.status.success(),
                "{label}: over-limit regex must be rejected, got exit {:?}",
                out.status.code()
            );
            let v = parse_json(&label, &out.stdout);
            assert_eq!(v["ok"].as_bool(), Some(false), "{label}: ok");
            let msg = v["message"]
                .as_str()
                .unwrap_or_else(|| panic!("{label}: message missing: {v}"));
            assert!(msg.contains(REGEX_LIMIT_MSG), "{label}: message {msg:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains(REGEX_LIMIT_MSG), "{label}: stderr {stderr:?}");
        }
    }

    // 边界可用（三个入口，含目录索引 E3）：ASCII 恰 2048 字节；"中"×682 = 2046 字节（≤ 2048 的最大 3 字节整倍数）
    for pat in ["a".repeat(2048), "中".repeat(682)] {
        for (name, args) in regex_entries(f, c, &pat) {
            let label = format!("{name} [{} bytes]", pat.len());
            let out = run(&args);
            assert!(
                out.status.success(),
                "{label}: within-limit regex must be accepted, got exit {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(parse_json(&label, &out.stdout)["ok"].as_bool(), Some(true), "{label}: ok");
        }
    }
}

/// 存活性 hang guard（仅用于病态正则的终止性检查）：stdout/stderr 重定向到 TempDir 文件，try_wait 轮询；
/// 超过 limit 仍未退出则 kill + wait 回收并 panic。只判断“是否终止”，不做任何耗时/性能断言。
fn run_with_liveness_guard(
    args: &[&str],
    limit: Duration,
    tmp: &Path,
    tag: &str,
) -> (ExitStatus, Vec<u8>, String) {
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
        if start.elapsed() > limit {
            child.kill().expect("kill non-terminating maiyulao-cad");
            child.wait().expect("reap killed maiyulao-cad");
            panic!(
                "liveness failure (存活性检查，非性能断言): {tag} did not terminate within {limit:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = std::fs::read(&out_path).expect("read stdout capture");
    let stderr = std::fs::read(&err_path).expect("read stderr capture");
    (status, stdout, String::from_utf8_lossy(&stderr).into_owned())
}

fn guarded_json(tmp: &Path, tag: &str, entry: &(&str, Vec<&str>)) -> Value {
    let (name, args) = entry;
    let (status, stdout, stderr) = run_with_liveness_guard(args, LIVENESS_LIMIT, tmp, tag);
    assert!(
        status.success(),
        "{name}: exit {:?}: {stderr}",
        status.code()
    );
    parse_json(name, &stdout)
}

/// 病态正则 (a+)+$ 在三个入口上都终止且语义正确。regex crate（有限自动机实现）对匹配有线性时间的
/// 设计保证；本测试只做存活性检查（hang guard 内终止）与结果检查，不测量耗时
#[test]
fn pathological_regex_terminates() {
    let tmp = hermetic_tempdir();
    let (dxf, cat) = write_rx_fixture(tmp.path());
    let [e1, e2, e3] = regex_entries(path_str(&dxf), path_str(&cat), PATHOLOGICAL);
    let forty_a = "a".repeat(40);

    // 语义正确：只有 "a"×40 整行匹配；"a"×200+"!" 以 '!' 结尾不匹配
    let v1 = guarded_json(tmp.path(), "e1", &e1);
    assert_eq!(v1["total"].as_u64(), Some(1), "{}: total", e1.0);
    assert_eq!(
        v1["entities"][0]["text"].as_str(),
        Some(forty_a.as_str()),
        "{}: matched text",
        e1.0
    );

    let v2 = guarded_json(tmp.path(), "e2", &e2);
    assert_eq!(v2["total"].as_u64(), Some(1), "{}: total", e2.0);

    let v3 = guarded_json(tmp.path(), "e3", &e3);
    assert_eq!(v3["total_hits"].as_u64(), Some(1), "{}: total_hits", e3.0);
}
