#![cfg(feature = "cli")]
//! source_ref 迁移验收 —— CLI 黑盒测试
//! source_ref 的哈希输入含 doc_id：无外参图纸的 doc_id 仍是宿主文件内容 token，引用与接入文档身份之前相同
//! （逐字节黄金值由 cli_doc_id_compat 的 no_xref_source_ref_golden 固定，这里只验证 query 取得的引用能解析）；
//! 含外参图纸的 doc_id 改为与位置无关的 `v2:` 身份，旧版本按旧身份发出的引用因此哈希失配。本文件不构造旧版本
//! 发出的引用，篡改用例只验证任意哈希段失配都返回 STALE_SOURCE。
//! 外参闭包整体复制到深度不同的两个目录后，两份副本的全部原生 source_ref 集合相等（子图文档编号随之不变），
//! 在一份副本取得的引用能在另一份副本解析。
//! 样本：公开样本 blocks_and_tables_-_metric.dwg（无外参，视口内的 LINE 带 source_ref）；运行时生成的 R12
//! 合成闭包（host.dxf 经组码 1 引用同目录 c1.dxf 与子目录 sub/c2.dxf，三者各含 LINE，全部 ASCII）。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，临时目录根建空 .git 边界，不使用 --context / --save-context。
//! 只用跨平台 API（不用 Unix 专有接口、符号链接或写死的临时目录），Windows 上同样以 debug 构建运行。
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 无外参的公开样本：`query --type LINE --limit 1` 的首行是视口内的 LINE，带 source_ref
const NO_XREF_FIXTURE: &str = "blocks_and_tables_-_metric.dwg";

/// 合成闭包中各文档的 LINE 数（按 source_document_id）：宿主 1 条，两个外参子图各 3 条
const CLOSURE_LINES_PER_DOCUMENT: [(u64, usize); 3] = [(0, 1), (1, 3), (2, 3)];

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

/// 测试临时目录：根部放一个空的 .git 目录，作为 .maiyulao-context.toml 向上查找的边界
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 把公开样本 name 复制进 dir，返回副本路径
fn stage_public(dir: &Path, name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(name);
    let dst = dir.join(name);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("stage {name}: {e}"));
    dst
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

/// 合成 R12 闭包：host.dxf 的块 CHILD1、CHILD2 为外参（70 = 4），经组码 1 分别引用同目录 c1.dxf 与子目录
/// sub/c2.dxf，各插入一次，另有一条自身的 LINE；c1.dxf 与 sub/c2.dxf 各含 3 条 LINE。返回宿主路径
fn write_closure(dir: &Path) -> PathBuf {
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
    dir.join("host.dxf")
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

/// 合成闭包写在 <root>/a/，再整体复制到更深的 <root>/b/deeper/nested/；返回两份宿主路径
fn closure_copies(root: &Path) -> (PathBuf, PathBuf) {
    let near_dir = root.join("a");
    let far_dir = root.join("b").join("deeper").join("nested");
    let near = write_closure(&near_dir);
    copy_dir(&near_dir, &far_dir);
    (near, far_dir.join("host.dxf"))
}

/// 运行一次 CLI，断言是否成功退出等于 success，返回解析后的 stdout JSON（失败时为 --json 错误包络）
fn cli_json(args: &[&str], success: bool) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert_eq!(
        out.status.success(),
        success,
        "maiyulao-cad {args:?} exited with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

/// 取对象的字段（先确认键存在，避免缺键时得到 Null）
fn field<'a>(tag: &str, value: &'a Value, key: &str) -> &'a Value {
    let obj = value
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: not a JSON object: {value}"));
    assert!(obj.contains_key(key), "{tag}: no {key} key: {value}");
    &obj[key]
}

fn str_field(tag: &str, value: &Value, key: &str) -> String {
    field(tag, value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{tag}: {key} is not a string: {value}"))
        .to_owned()
}

fn entities<'a>(tag: &str, value: &'a Value) -> &'a [Value] {
    field(tag, value, "entities")
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: entities is not an array"))
}

/// 断言 `query --source <ref>` 的响应 ok 为 true，且解析出的实体正是该引用所指的实体（返回同一 source_ref）
fn assert_resolves(tag: &str, resp: &Value, source_ref: &str) -> Value {
    assert_eq!(field(tag, resp, "ok"), &Value::Bool(true), "{tag}: ok is not true");
    let entity = field(tag, resp, "entity");
    assert_eq!(str_field(tag, entity, "source_ref"), source_ref, "{tag}: resolved a different source_ref");
    entity.clone()
}

/// source_ref 的哈希段：最后一个 `.` 之后的 32 位小写十六进制（原生与视口两种形式相同）
fn hash_segment(source_ref: &str) -> &str {
    let (_, hash) = source_ref
        .rsplit_once('.')
        .unwrap_or_else(|| panic!("source_ref has no hash segment: {source_ref}"));
    assert!(
        hash.len() == 32 && hash.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "hash segment is not 32 lowercase hex digits: {source_ref}"
    );
    hash
}

/// 把哈希段的最后一位十六进制换成另一个值（加一，f 回绕为 0），其余字符不变
fn tamper_last_hex(source_ref: &str) -> String {
    let hash = hash_segment(source_ref);
    let last = hash.chars().last().expect("non-empty hash segment");
    let digit = last.to_digit(16).expect("hex digit");
    let replaced = char::from_digit((digit + 1) % 16, 16).expect("hex digit");
    format!("{}{replaced}", &source_ref[..source_ref.len() - 1])
}

/// 宿主图纸的全部原生 source_ref → source_document_id：先 query 列出全部实体，再按每个句柄
/// `query --source <句柄>` 列出原生实例。每个实体恰有一条引用，且引用两两不同
fn native_source_refs(host: &Path) -> BTreeMap<String, u64> {
    let file = path_str(host);
    let page = cli_json(&["query", file, "--limit", "0", "--json"], true);
    assert_eq!(field("query page", &page, "truncated"), &Value::Bool(false), "query page is truncated");
    let rows = entities("query page", &page);
    let handles: BTreeSet<String> = rows.iter().map(|row| str_field("query row", row, "handle_hex")).collect();
    let mut refs = BTreeMap::new();
    for handle in &handles {
        let tag = format!("query --source {handle}");
        let listed = cli_json(&["query", file, "--source", handle, "--json"], true);
        for row in entities(&tag, &listed) {
            let source_ref = str_field(&tag, row, "source_ref");
            hash_segment(&source_ref);
            let document = field(&tag, row, "source_document_id")
                .as_u64()
                .unwrap_or_else(|| panic!("{tag}: source_document_id is not an integer: {row}"));
            assert!(refs.insert(source_ref, document).is_none(), "{tag}: duplicate source_ref: {row}");
        }
    }
    assert_eq!(refs.len(), rows.len(), "every entity has exactly one native source_ref");
    refs
}

/// 断言引用覆盖宿主与两个外参子图，每个文档的引用数等于其 LINE 数（外参都已解析，测试不空转）
fn assert_closure_coverage(tag: &str, refs: &BTreeMap<String, u64>) {
    let mut per_document = BTreeMap::new();
    for document in refs.values() {
        *per_document.entry(*document).or_insert(0usize) += 1;
    }
    assert_eq!(
        per_document,
        BTreeMap::from(CLOSURE_LINES_PER_DOCUMENT),
        "{tag}: source_ref count per source_document_id"
    );
}

/// 无外参公开样本：query 返回的视口 source_ref 经 `query --source` 解析成功，指向同一实体
#[test]
fn no_xref_source_ref_round_trips() {
    let tmp = hermetic_tempdir();
    let host = stage_public(tmp.path(), NO_XREF_FIXTURE);
    let file = path_str(&host);
    let page = cli_json(&["query", file, "--type", "LINE", "--limit", "1", "--json"], true);
    let rows = entities("query LINE", &page);
    assert_eq!(rows.len(), 1, "query --limit 1 returns one entity");
    let source_ref = str_field("query LINE", &rows[0], "source_ref");
    let resolved = cli_json(&["query", file, "--source", &source_ref, "--json"], true);
    let entity = assert_resolves("query --source", &resolved, &source_ref);
    assert_eq!(
        str_field("query --source", &entity, "handle_hex"),
        str_field("query LINE", &rows[0], "handle_hex"),
        "resolved entity has a different handle"
    );
}

/// 合成闭包整体复制到深度不同的两个目录：两份副本的全部原生 source_ref 集合相等，覆盖宿主与两个外参子图
/// （source_ref 的哈希含 doc_id 与 source_document_id，子图文档编号在同根整体搬迁时不变）
#[test]
fn xref_source_refs_stable_across_relocation() {
    let tmp = hermetic_tempdir();
    let (near, far) = closure_copies(tmp.path());
    let at_near = native_source_refs(&near);
    let at_far = native_source_refs(&far);
    assert_closure_coverage("near copy", &at_near);
    assert_closure_coverage("far copy", &at_far);
    assert_eq!(at_near, at_far, "source_ref set changed after relocating the closure");
}

/// 在副本 a 取得的每条原生 source_ref（宿主与两个外参子图）对深度不同的副本 b 执行 `query --source` 都成功，
/// 解析出的实体属于同一文档编号
#[test]
fn xref_source_ref_resolves_in_relocated_copy() {
    let tmp = hermetic_tempdir();
    let (near, far) = closure_copies(tmp.path());
    let refs = native_source_refs(&near);
    assert_closure_coverage("near copy", &refs);
    let far_file = path_str(&far);
    for (source_ref, document) in &refs {
        let tag = format!("far copy query --source {source_ref}");
        let resolved = cli_json(&["query", far_file, "--source", source_ref, "--json"], true);
        let entity = assert_resolves(&tag, &resolved, source_ref);
        assert_eq!(
            field(&tag, &entity, "source_document_id").as_u64(),
            Some(*document),
            "{tag}: resolved entity belongs to another document"
        );
    }
}

/// 合法 source_ref 的哈希段最后一位改成另一值（任意哈希失配，不是旧版本发出的真实引用）：CLI --json 返回
/// ok == false、error_code == "STALE_SOURCE"；同一条引用改动之前在同一副本中解析成功
#[test]
fn tampered_source_ref_reports_stale_source() {
    let tmp = hermetic_tempdir();
    let host = write_closure(&tmp.path().join("closure"));
    let file = path_str(&host);
    let refs = native_source_refs(&host);
    assert_closure_coverage("closure", &refs);
    for source_ref in refs.keys() {
        let resolved = cli_json(&["query", file, "--source", source_ref, "--json"], true);
        assert_resolves(&format!("query --source {source_ref}"), &resolved, source_ref);
        let tampered = tamper_last_hex(source_ref);
        assert_ne!(&tampered, source_ref, "tampering must change the reference");
        let tag = format!("query --source {tampered}");
        let err = cli_json(&["query", file, "--source", &tampered, "--json"], false);
        assert_eq!(field(&tag, &err, "ok"), &Value::Bool(false), "{tag}: ok is not false");
        assert_eq!(str_field(&tag, &err, "error_code"), "STALE_SOURCE", "{tag}: error_code");
    }
}
