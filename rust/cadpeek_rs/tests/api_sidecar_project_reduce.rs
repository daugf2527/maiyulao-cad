//! cad_sidecar 项目图纯函数归约 API 的契约：编排方注入的权威图号（SheetMeta）原样进入 SheetRecord，
//! 权威图号缺失时输出 null + drawing_no_reason，永不回退 sidecar 自带的文字正则；.dst 条目经
//! ProjectGraph::from_summaries_with_dst 并入且不与已加载图纸重复；空图号在 JSON 中写作 null 并可往返。
//! 夹具为代码构造的内存 CadDocument（只含文字实体），不读写磁盘。每个测试先注册本包的项目图词表 hook
//! （生产路径经 ensure_domain_hooks_registered 注册；hook 是进程级 OnceLock，重复注册无副作用）。
//! 放置理由：本文件只调用兄弟 crate cad_sidecar 的 pub API，但刻意放在 maiyulao-cad 包内。(1) 本包的
//! 项目级编排（目录 / .dst 成员归约）是这些 API 的生产调用方，这里固定的是本包依赖的行为；(2) 文档化的
//! 快速循环 `cd rust/cadpeek_rs && cargo +1.98.0 test --no-default-features --features cli` 只运行本包
//! （workspace default-members = ["."]），迁到 cad-sidecar 的 tests/ 后快速循环跑不到；(3) 与
//! rust/crates/cad-sidecar/tests/sidecar_integration.rs 中 from_documents 的断言部分重叠是有意的，
//! 修改 cad-sidecar 时须同时运行本包测试。
//! 每个测试第一条语句是只读环境预检 assert_no_cadpeek_env()：残留 CADPEEK_*/MAIYULAO_* 变量直接失败。

use acadrust::entities::Text;
use acadrust::types::Vector3;
use acadrust::{CadDocument, EntityType};
use cad_sidecar::{DrawingNoSource, ProjectGraph, SheetMeta, SheetRecord, SheetSummary};
use serde_json::{json, Value};

/// 进程内调用直接读取本测试进程的环境变量（如 MAIYULAO_DISABLE_DOMAIN_LEXICONS 经 OnceLock 关闭词表
/// hook），残留开关会让 golden 断言误报回归。测试不修改进程环境，只做只读前置检查。
/// CADPEEK_GIT_HEAD / CADPEEK_SRC_HASH / CADPEEK_BUILD_ID 除外：它们由 build.rs 经 cargo:rustc-env 注入，
/// cargo test 运行测试时也会带入进程环境，生产代码只在编译期用 env! 读取。
fn assert_no_cadpeek_env() {
    const BUILD_ENV: [&str; 3] = ["CADPEEK_GIT_HEAD", "CADPEEK_SRC_HASH", "CADPEEK_BUILD_ID"];
    let set: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_"))
        .filter(|k| !BUILD_ENV.contains(&k.as_str()))
        .collect();
    assert!(
        set.is_empty(),
        "进程内测试要求环境中没有 CADPEEK_*/MAIYULAO_* 变量，请在未设置这些变量的环境中运行：{set:?}"
    );
}

fn add_text(doc: &mut CadDocument, s: &str, x: f64, y: f64) {
    let mut t = Text::new();
    t.value = s.to_string();
    t.insertion_point = Vector3::new(x, y, 0.0);
    t.height = 2.5;
    doc.add_entity(EntityType::Text(Box::new(t))).expect("add text");
}

/// 只含图号文字的文档：sidecar 旧正则能从中取出 "A-01"。
fn doc_with_text_drawing_no() -> CadDocument {
    let mut doc = CadDocument::new();
    add_text(&mut doc, "DWG NO: A-01", 0.0, 20.0);
    add_text(&mut doc, "图号: A-01", 0.0, 10.0);
    doc
}

fn sheet_json(graph: &ProjectGraph, idx: usize) -> Value {
    serde_json::to_value(&graph.sheets[idx]).expect("serialize sheet")
}

#[test]
fn meta_drawing_no_is_used_verbatim() {
    assert_no_cadpeek_env();
    _rust_core::domains::project_lexicon::install_hooks();
    let doc = doc_with_text_drawing_no();
    let meta = SheetMeta {
        drawing_no: Some("X-9".to_string()),
        drawing_no_source: Some(DrawingNoSource {
            kind: "title_block".to_string(),
            layout: Some("ISO A3".to_string()),
            frame_index: None,
        }),
        ..SheetMeta::default()
    };
    let graph = ProjectGraph::from_summaries(vec![SheetSummary::from_document_with_meta(
        "sheet.dxf",
        &doc,
        &meta,
    )]);
    assert_eq!(graph.sheets.len(), 1);
    assert_eq!(graph.sheets[0].drawing_no, "X-9");
    let v = sheet_json(&graph, 0);
    assert_eq!(v["drawing_no"], json!("X-9"));
    assert_eq!(
        v["drawing_no_source"],
        json!({"kind": "title_block", "layout": "ISO A3", "frame_index": null})
    );
    assert!(v.get("drawing_no_reason").is_none(), "unexpected drawing_no_reason: {v}");
}

#[test]
fn missing_meta_drawing_no_never_falls_back_to_text_regex() {
    assert_no_cadpeek_env();
    _rust_core::domains::project_lexicon::install_hooks();
    let doc = doc_with_text_drawing_no();
    let meta = SheetMeta {
        drawing_no_reason: Some("title_block_absent".to_string()),
        ..SheetMeta::default()
    };
    let graph = ProjectGraph::from_summaries(vec![SheetSummary::from_document_with_meta(
        "sheet.dxf",
        &doc,
        &meta,
    )]);
    let v = sheet_json(&graph, 0);
    assert_eq!(v["drawing_no"], Value::Null, "{v}");
    assert_eq!(v["drawing_no_reason"], json!("title_block_absent"));
    assert!(v.get("drawing_no_source").is_none(), "unexpected drawing_no_source: {v}");

    // 旧路径不变：同一文档经 from_documents 仍由文字正则得到图号。
    let legacy = ProjectGraph::from_documents(&[("sheet.dxf", &doc)]);
    assert_eq!(legacy.sheets[0].drawing_no, "A-01");
}

#[test]
fn summaries_with_dst_add_unloaded_sheet_set_entries() {
    assert_no_cadpeek_env();
    _rust_core::domains::project_lexicon::install_hooks();
    let doc = CadDocument::new();
    let meta = SheetMeta {
        drawing_no: Some("A-101".to_string()),
        ..SheetMeta::default()
    };
    let loaded = SheetSummary::from_document_with_meta("plan.dxf", &doc, &meta);
    let dst = [
        SheetRecord::dst_entry("J-05", "Details", "<missing>"),
        SheetRecord::dst_entry("A-101", "Plan", "plan.dxf"),
    ];
    let graph = ProjectGraph::from_summaries_with_dst(vec![loaded], &dst);
    assert_eq!(graph.sheets.len(), 2, "{:?}", graph.sheets);
    assert_eq!(
        graph.sheets.iter().filter(|s| s.drawing_no == "A-101").count(),
        1,
        "dst entry matching a loaded sheet must not be added twice"
    );
    let dst_idx = graph
        .sheets
        .iter()
        .position(|s| s.drawing_no == "J-05")
        .expect("unloaded dst entry present");
    assert_eq!(graph.sheets[dst_idx].role, "dst_entry");
    let v = sheet_json(&graph, dst_idx);
    assert_eq!(v["drawing_no_source"]["kind"], json!("sheet_set"));
    assert_eq!(v["file_path"], json!("<missing>"));
}

#[test]
fn legacy_empty_drawing_no_serializes_null() {
    assert_no_cadpeek_env();
    _rust_core::domains::project_lexicon::install_hooks();
    let doc = CadDocument::new();
    let graph = ProjectGraph::from_documents(&[("blank.dxf", &doc)]);
    assert_eq!(graph.sheets[0].drawing_no, "");
    let v = serde_json::to_value(&graph).expect("serialize graph");
    assert_eq!(v["sheets"][0]["drawing_no"], Value::Null, "{v}");
}

#[test]
fn sheet_record_null_drawing_no_round_trips() {
    assert_no_cadpeek_env();
    _rust_core::domains::project_lexicon::install_hooks();
    let v = json!({
        "drawing_no": null,
        "drawing_title": "Blank",
        "scale": null,
        "file_path": "blank.dxf",
        "discipline": "general",
        "role": "unknown",
    });
    let rec: SheetRecord = serde_json::from_value(v.clone()).expect("deserialize null drawing_no");
    assert_eq!(rec.drawing_no, "");
    assert_eq!(rec.drawing_no_reason, None);
    assert_eq!(rec.drawing_no_source, None);
    assert_eq!(serde_json::to_value(&rec).expect("serialize"), v);
}
