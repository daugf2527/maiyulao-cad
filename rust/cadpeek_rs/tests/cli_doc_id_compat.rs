#![cfg(feature = "cli")]
//! 无外参图纸的文档身份兼容黄金值 —— CLI / MCP 黑盒测试
//! 无外参时 snapshot_version 就是宿主文件内容 token（xxh3-128 的 32 位小写十六进制 + "-" + 字节数），
//! 与接入文档身份之前逐字节相同；视口路径 source_ref 以该 token 为哈希输入，其字面量取自接入之前的实现。
//! 样本：公开样本 blocks_and_tables_-_metric.dwg（无外参），复制进带 .git 边界的临时目录后以绝对路径调用；
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，不使用 --context / --save-context。
//! 只用跨平台 API（不用 Unix 专有接口、符号链接或写死的临时目录），Windows 上同样以 debug 构建运行。
use serde_json::Value;
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// 无外参的公开样本
const FIXTURE: &str = "blocks_and_tables_-_metric.dwg";

/// 接入文档身份之前，该样本 `query --type LINE --limit 1` 首条结果（ISO A1 布局视口内的 LINE）的 source_ref
const GOLDEN_SOURCE_REF: &str = "357F.v84.a836fc3311bd834b1ad7c363a992518c";

/// 把公开样本复制进临时目录，返回副本路径
fn stage_fixture(tmp: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(FIXTURE);
    let dst = tmp.join(FIXTURE);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage {FIXTURE}: {e}"));
    dst
}

/// 文件内容 token：xxh3-128 的 32 位小写十六进制 + "-" + 字节数
fn file_token(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read staged fixture");
    format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len())
}

/// 运行 CLI，断言成功退出，返回解析后的 stdout JSON
fn cli_json(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

/// 取顶层 snapshot_version（先确认键存在，避免缺键时得到 Null）
fn snapshot_version(tag: &str, value: &Value) -> String {
    let obj = value.as_object().unwrap_or_else(|| panic!("{tag}: output is not a JSON object"));
    assert!(obj.contains_key("snapshot_version"), "{tag}: no snapshot_version key");
    obj["snapshot_version"]
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: snapshot_version is not a string"))
        .to_owned()
}

/// CLI query 的 snapshot_version 等于宿主文件内容 token
#[test]
fn no_xref_snapshot_version_equals_file_token() {
    let tmp = hermetic_tempdir();
    let host = stage_fixture(tmp.path());
    let out = cli_json(&["query", path_str(&host), "--limit", "1", "--json"]);
    assert_eq!(snapshot_version("cli query", &out), file_token(&host));
}

/// 视口路径 source_ref 与接入文档身份之前的字面量逐字节相同
#[test]
fn no_xref_source_ref_golden() {
    let tmp = hermetic_tempdir();
    let host = stage_fixture(tmp.path());
    let out = cli_json(&["query", path_str(&host), "--type", "LINE", "--limit", "1", "--json"]);
    let entities = out["entities"].as_array().expect("entities is an array");
    assert_eq!(entities.len(), 1, "query --limit 1 returns one entity");
    let first = entities[0].as_object().expect("entity is an object");
    assert!(first.contains_key("source_ref"), "first LINE carries a viewport source_ref: {first:?}");
    assert_eq!(first["source_ref"], GOLDEN_SOURCE_REF);
}
