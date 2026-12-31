#![cfg(feature = "cli")]
//! 同一块在同一点插入两次时 inspect.texts 与 query --type ANY_TEXT 分页的次序对等 —— CLI 黑盒测试
//! 块 TAG 只含一条图层 0 的 TEXT "X"（图层 0 的块内实体继承插入的图层），在同一点插入两次，分别位于图层
//! L1、L2；两个 INSERT 的句柄位数不同（FF 与 100），按字符串比较与按数值比较的次序相反。两条文字的锚点与
//! 句柄完全相同，主序 (y desc, x asc, handle) 无法区分，平局次序必须在 inspect 与 query 之间一致：
//! inspect --full --fields texts --json 的 [(handle, text, layer)] 等于 query --type ANY_TEXT --offset k
//! --limit 1 逐页拼接的 [(handle_hex, text, layer)]。两个插入在文件中的先后次序两种都检查。
//! 夹具为手写 R12 DXF（$HANDLING = 1，组码 5 显式句柄），写入带空 .git 目录的 TempDir；二进制以绝对路径
//! 调用，子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，不传 --context / --save-context。
use serde_json::Value;
use std::path::{Path, PathBuf};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// 写入 name：块 TAG（一条图层 0 的 TEXT "X"，高 2.5，位于块原点），按 inserts 的次序在 (100, 200) 插入，
/// 每个插入为 (句柄, 图层)
fn write_fixture(tmp: &Path, name: &str, inserts: &[(&str, &str)]) -> PathBuf {
    let mut text = dxf(&[
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$HANDLING", "70", "1", "9",
        "$HANDSEED", "5", "200", "0", "ENDSEC",
    ]);
    text.push_str(&dxf(&[
        "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "TAG", "70", "0", "10", "0.0", "20", "0.0",
        "30", "0.0", "3", "TAG", "0", "TEXT", "5", "50", "8", "0", "10", "0.0", "20", "0.0", "30", "0.0", "40",
        "2.5", "1", "X", "0", "ENDBLK", "8", "0", "0", "ENDSEC",
    ]));
    text.push_str(&dxf(&["0", "SECTION", "2", "ENTITIES"]));
    for (handle, layer) in inserts {
        text.push_str(&dxf(&[
            "0", "INSERT", "5", handle, "8", layer, "2", "TAG", "10", "100.0", "20", "200.0", "30", "0.0",
        ]));
    }
    text.push_str(&dxf(&["0", "ENDSEC", "0", "EOF"]));
    let file = tmp.join(name);
    std::fs::write(&file, text).expect("write DXF");
    file
}

/// (handle, text, layer)
type Row = (String, String, String);

fn row(v: &Value, handle_key: &str, tag: &str) -> Row {
    let s = |key: &str| {
        v[key]
            .as_str()
            .unwrap_or_else(|| panic!("{tag}: {key} missing: {v}"))
            .to_string()
    };
    (s(handle_key), s("text"), s("layer"))
}

fn inspect_rows(tmp: &Path, file: &Path, tag: &str) -> Vec<Row> {
    let args = ["inspect", path_str(file), "--full", "--fields", "texts", "--json"];
    let v = run_json(&args, tmp, &format!("{tag}-inspect"));
    let texts = v["inspect"]["texts"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: inspect.texts missing"));
    texts.iter().map(|t| row(t, "handle", tag)).collect()
}

/// query --type ANY_TEXT --offset k --limit 1 逐页拼接，直到 next_offset 为 null
fn query_rows(tmp: &Path, file: &Path, tag: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut offset = 0usize;
    loop {
        let k = offset.to_string();
        let args = ["query", path_str(file), "--type", "ANY_TEXT", "--offset", &k, "--limit", "1", "--json"];
        let v = run_json(&args, tmp, &format!("{tag}-query-{k}"));
        let ents = v["entities"].as_array().unwrap_or_else(|| panic!("{tag}: page {k} entities missing"));
        assert_eq!(ents.len(), 1, "{tag}: page {k} has exactly one row");
        rows.push(row(&ents[0], "handle_hex", tag));
        match v["next_offset"].as_u64() {
            Some(next) => {
                assert_eq!(next as usize, offset + 1, "{tag}: next_offset after page {k}");
                offset += 1;
            }
            None => break,
        }
    }
    rows
}

#[test]
fn duplicate_insert_texts_keep_inspect_query_order_parity() {
    let tmp = hermetic_tempdir();
    // (文件名, 按文件次序的 (INSERT 句柄, 图层))
    let cases = [
        ("ff_then_100.dxf", [("FF", "L1"), ("100", "L2")]),
        ("100_then_ff.dxf", [("100", "L1"), ("FF", "L2")]),
    ];
    for (name, inserts) in cases {
        let file = write_fixture(tmp.path(), name, &inserts);
        let tag = name.trim_end_matches(".dxf");
        let inspected = inspect_rows(tmp.path(), &file, tag);
        let layers: Vec<&str> = inspected.iter().map(|(_, _, layer)| layer.as_str()).collect();
        let mut sorted = layers.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, ["L1", "L2"], "{tag}: one text per insert, layers inherited from the inserts");
        let queried = query_rows(tmp.path(), &file, tag);
        assert_eq!(inspected, queried, "{tag}: inspect.texts order differs from query ANY_TEXT pages");
    }
}
