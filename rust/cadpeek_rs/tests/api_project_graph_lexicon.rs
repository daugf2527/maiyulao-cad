//! 项目图词表（domains::project_lexicon，经 cad_sidecar::project_graph::register_project_lexicon_hooks
//! 注入）在进程内 API 上的行为：图号 / 图名 / 比例标签、专业、图纸角色、设计总说明参数、门窗与设备表、
//! 设备规格矛盾、详图索引（含圆圈索引）与平面门窗编号计数。
//! default_project_graph_json_is_unchanged_by_lexicon_move 固定注册词表后的项目图 JSON：期望值是词表仍内嵌在
//! cad_sidecar 中时由同一组夹具逐字节捕获的输出。
//! 夹具为代码构造的内存 CadDocument；图纸集用例在临时目录写 DXF 与 .dst，并在本测试二进制的子进程中以
//! 裸文件名调用 ProjectGraph::from_dst（子进程有界等待）。
//! 放置理由：本文件调用兄弟 crate cad_sidecar 的 pub API，但词表实现与注册都在本包（_rust_core）中，
//! 只有在这里才能装上词表 hook；生产调用点是 src/project_audit.rs 的 reduce_member / audit_project_value /
//! dst_project_graph（经 ensure_domain_hooks_registered 注册）。每个测试先调用 install_hooks()（hook 是进程级
//! OnceLock，重复注册无副作用）。与 rust/crates/cad-sidecar/tests/sidecar_integration.rs 的重叠是有意的：
//! 那里只保留未注册词表时的纯结构输出，修改 cad-sidecar 时须同时运行本包测试。
//! 每个测试第一条语句是只读环境预检 assert_no_cadpeek_env()：残留 CADPEEK_*/MAIYULAO_* 变量直接失败。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use _rust_core::domains::project_lexicon::install_hooks;
use acadrust::entities::{Circle, TableBuilder, Text};
use acadrust::sheet_set::{LayoutReference, SheetSetDatabase};
use acadrust::tables::BlockRecord;
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfWriter, EntityType};
use cad_sidecar::project_graph::{
    ContradictionKind, ProjectGraph, SheetMeta, SheetRecord, SheetSummary,
};

/// 子进程（本测试二进制以 --exact 重跑单个用例）的存活性上限（存活性检查，非性能断言）：
/// 实测该子进程约 0.1 s（debug 构建），60 s 远超 15×
const LIVENESS: Duration = Duration::from_secs(60);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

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

fn add_text(doc: &mut CadDocument, s: &str, x: f64, y: f64, height: f64, layer: &str) {
    let mut t = Text::new();
    t.value = s.to_string();
    t.insertion_point = Vector3::new(x, y, 0.0);
    t.height = height;
    t.common.layer = layer.to_string();
    doc.add_entity(EntityType::Text(t)).expect("add text");
}

fn add_circle(doc: &mut CadDocument, cx: f64, cy: f64, r: f64, layer: &str) {
    let mut c = Circle::new();
    c.center = Vector3::new(cx, cy, 0.0);
    c.radius = r;
    c.common.layer = layer.to_string();
    doc.add_entity(EntityType::Circle(c)).expect("add circle");
}

fn add_entity_to_uninserted_block(doc: &mut CadDocument, block_name: &str, ent: EntityType) {
    if doc.block_records.get(block_name).is_none() {
        let _ = doc.block_records.add(BlockRecord::new(block_name));
    }
    let h = doc.add_entity(ent).expect("add entity");
    if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
        ms.entity_handles.retain(|x| *x != h);
    }
    if let Some(br) = doc.block_records.get_mut(block_name) {
        br.entity_handles.push(h);
    }
}

/// 设计总说明（S-01）与含原生表格的门窗表 / 设备表（A-02）
fn notes_and_schedule_docs() -> (CadDocument, CadDocument) {
    let mut notes = CadDocument::new();
    add_text(&mut notes, "图号: S-01", 800.0, 20.0, 5.0, "TB");
    add_text(&mut notes, "图名: 结构设计总说明", 800.0, 40.0, 8.0, "TB");
    add_text(&mut notes, "比例: 1:100", 800.0, 10.0, 4.0, "TB");
    add_text(&mut notes, "1. 主体结构混凝土强度等级采用 C35，基础垫层 C20。", 20.0, 500.0, 4.0, "NOTE");
    add_text(&mut notes, "2. 受力钢筋采用 HRB400E，构造筋采用 HPB300。", 20.0, 485.0, 4.0, "NOTE");
    add_text(&mut notes, "3. 本工程框架抗震等级：二级。", 20.0, 470.0, 4.0, "NOTE");
    add_text(&mut notes, "4. 预埋件未注公差按 GB/T 1804-m 执行。", 20.0, 455.0, 4.0, "NOTE");

    let mut sched = CadDocument::new();
    add_text(&mut sched, "图号: A-02", 800.0, 20.0, 5.0, "TB");
    add_text(&mut sched, "图名: 门窗表与设备表", 800.0, 40.0, 8.0, "TB");
    let tbl = TableBuilder::new(3, 5)
        .cell_text(0, 0, "编号")
        .cell_text(0, 1, "洞口尺寸")
        .cell_text(0, 2, "防火等级")
        .cell_text(0, 3, "数量")
        .cell_text(0, 4, "备注")
        .cell_text(1, 0, "M1021")
        .cell_text(1, 1, "1000x2100")
        .cell_text(1, 2, "乙级")
        .cell_text(1, 3, "4")
        .cell_text(1, 4, "防盗防火门")
        .cell_text(2, 0, "1#TR")
        .cell_text(2, 1, "干式变压器")
        .cell_text(2, 2, "630kVA")
        .cell_text(2, 3, "1")
        .cell_text(2, 4, "配电室")
        .build();
    sched.add_entity(EntityType::Table(Box::new(tbl))).expect("add table");
    (notes, sched)
}

/// 两张图纸互为同号（J-99），另一张无图号的图纸以 DETAIL 9 / J-99 引用它们
fn ambiguous_target_docs() -> (CadDocument, CadDocument) {
    let mut doc = CadDocument::new();
    add_text(&mut doc, "Prominent heading", 0.0, 0.0, 50.0, "0");
    add_text(&mut doc, "DETAIL 9 / J-99", 0.0, 100.0, 4.0, "0");
    let mut duplicate = CadDocument::new();
    add_text(&mut duplicate, "DWG NO: J-99", 0.0, 0.0, 5.0, "0");
    (doc, duplicate)
}

/// 平面 A-101 的三个索引：圆圈 3 / J-05（有效）、DETAIL 2 / A-201（目标缺详图）、DETAIL 9 / J-99（目标缺图）
fn callout_docs() -> (CadDocument, CadDocument, CadDocument) {
    let mut plan = CadDocument::new();
    add_text(&mut plan, "DWG NO: A-101", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan, "TITLE: 1F FLOOR PLAN", 800.0, 40.0, 8.0, "TB");
    add_circle(&mut plan, 200.0, 200.0, 15.0, "CALLOUT");
    add_text(&mut plan, "3", 200.0, 205.0, 4.0, "CALLOUT");
    add_text(&mut plan, "J-05", 200.0, 193.0, 4.0, "CALLOUT");
    add_text(&mut plan, "DETAIL 2 / A-201", 350.0, 200.0, 4.0, "CALLOUT");
    add_text(&mut plan, "DETAIL 9 / J-99", 500.0, 200.0, 4.0, "CALLOUT");

    let mut j05 = CadDocument::new();
    add_text(&mut j05, "图号: J-05", 800.0, 20.0, 5.0, "TB");
    add_text(&mut j05, "图名: 节点详图集", 800.0, 40.0, 8.0, "TB");
    add_text(&mut j05, "详图3 女儿墙防水节点", 100.0, 300.0, 6.0, "DETAIL");

    let mut a201 = CadDocument::new();
    add_text(&mut a201, "DWG NO: A-201", 800.0, 20.0, 5.0, "TB");
    add_text(&mut a201, "TITLE: STAIR DETAILS", 800.0, 40.0, 8.0, "TB");
    add_text(&mut a201, "DETAIL 1 HANDRAIL", 100.0, 300.0, 6.0, "DETAIL");
    (plan, j05, a201)
}

/// 门窗表与配电系统图（A-01）+ 两层平面（A-101 / A-102）：设备规格矛盾、门数量矛盾与未列表的门
fn equipment_and_door_docs() -> (CadDocument, CadDocument, CadDocument) {
    let mut sched = CadDocument::new();
    add_text(&mut sched, "图号: A-01", 800.0, 20.0, 5.0, "TB");
    add_text(&mut sched, "图名: 门窗表与配电系统图", 800.0, 40.0, 8.0, "TB");
    add_text(&mut sched, "编号", 50.0, 400.0, 4.0, "SCHED");
    add_text(&mut sched, "规格", 150.0, 400.0, 4.0, "SCHED");
    add_text(&mut sched, "数量", 250.0, 400.0, 4.0, "SCHED");
    add_text(&mut sched, "M1521", 50.0, 380.0, 4.0, "SCHED");
    add_text(&mut sched, "1500x2100", 150.0, 380.0, 4.0, "SCHED");
    add_text(&mut sched, "4", 250.0, 380.0, 4.0, "SCHED");
    add_text(&mut sched, "T-101 630kVA", 50.0, 340.0, 4.0, "SCHED");

    let mut plan_1f = CadDocument::new();
    add_text(&mut plan_1f, "图号: A-101", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan_1f, "图名: 1F平面图", 800.0, 40.0, 8.0, "TB");
    add_text(&mut plan_1f, "M1521", 100.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "M1521", 200.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "M1521", 300.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "M0921", 400.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "T-101 800kVA", 150.0, 250.0, 4.0, "ELEC");

    let mut plan_2f = CadDocument::new();
    add_text(&mut plan_2f, "图号: A-102", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan_2f, "图名: 2F平面图", 800.0, 40.0, 8.0, "TB");
    add_text(&mut plan_2f, "M1521", 100.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_2f, "M1521", 200.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_2f, "M1521", 300.0, 100.0, 3.0, "DOOR");
    (sched, plan_1f, plan_2f)
}

/// 门窗表（A-01，M1021 数量 2，另有同一 Y 上相距 50 m 的无关文字）与含图例表格、未插入块的一层平面（A-02）
fn floor_plan_docs() -> (CadDocument, CadDocument) {
    let mut sched = CadDocument::new();
    add_text(&mut sched, "图号: A-01", 800.0, 20.0, 5.0, "TB");
    add_text(&mut sched, "图名: 门窗表", 800.0, 40.0, 8.0, "TB");
    let sched_tbl = TableBuilder::new(2, 3)
        .cell_text(0, 0, "编号")
        .cell_text(0, 1, "洞口尺寸")
        .cell_text(0, 2, "数量")
        .cell_text(1, 0, "M1021")
        .cell_text(1, 1, "1000x2100")
        .cell_text(1, 2, "2")
        .build();
    sched
        .add_entity(EntityType::Table(Box::new(sched_tbl)))
        .expect("sched table");
    add_text(&mut sched, "M1521", 50.0, 300.0, 4.0, "SCHED");
    add_text(&mut sched, "1800x2400", 50_000.0, 300.0, 4.0, "SCHED");

    let mut plan = CadDocument::new();
    add_text(&mut plan, "图号: A-02", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan, "图名: 一层平面图", 800.0, 40.0, 8.0, "TB");
    add_text(&mut plan, "M1021", 100.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan, "M1021", 200.0, 100.0, 3.0, "DOOR");
    let small_tbl = TableBuilder::new(2, 2)
        .cell_text(0, 0, "图例")
        .cell_text(0, 1, "说明")
        .cell_text(1, 0, "防火区")
        .cell_text(1, 1, "一区")
        .build();
    plan.add_entity(EntityType::Table(Box::new(small_tbl)))
        .expect("plan small table");

    let mut ghost_door = Text::new();
    ghost_door.value = "M1021".to_string();
    ghost_door.insertion_point = Vector3::new(0.0, 0.0, 0.0);
    ghost_door.height = 3.0;
    add_entity_to_uninserted_block(&mut plan, "UNUSED_DOOR_TEMPLATE", EntityType::Text(ghost_door));
    (sched, plan)
}

fn graph_json(graph: &ProjectGraph) -> String {
    serde_json::to_string(graph).expect("serialize project graph")
}

/// 词表迁移前（词表仍内嵌在 cad_sidecar 中）由同一组夹具序列化得到的项目图 JSON；迁移后注册词表时必须逐字节一致
const GOLDEN: [&str; 6] = [
    r##"{"sheets":[{"drawing_no":"A-02","drawing_title":"门窗表与设备表","scale":null,"file_path":"A-02.dxf","discipline":"architecture","role":"schedule"},{"drawing_no":"S-01","drawing_title":"结构设计总说明","scale":"1:100","file_path":"S-01.dxf","discipline":"structure","role":"general_notes"}],"global_design_params":[{"category":"concrete_grade","name":"concrete_strength","value":"C35","source_sheet":"S-01","raw_text":"1. 主体结构混凝土强度等级采用 C35，基础垫层 C20。"},{"category":"concrete_grade","name":"concrete_strength","value":"C20","source_sheet":"S-01","raw_text":"1. 主体结构混凝土强度等级采用 C35，基础垫层 C20。"},{"category":"rebar_grade","name":"rebar_grade","value":"HRB400E","source_sheet":"S-01","raw_text":"2. 受力钢筋采用 HRB400E，构造筋采用 HPB300。"},{"category":"rebar_grade","name":"rebar_grade","value":"HPB300","source_sheet":"S-01","raw_text":"2. 受力钢筋采用 HRB400E，构造筋采用 HPB300。"},{"category":"seismic_grade","name":"seismic_grade","value":"二级","source_sheet":"S-01","raw_text":"3. 本工程框架抗震等级：二级。"},{"category":"general_tolerance","name":"general_tolerance","value":"GB/T1804-m","source_sheet":"S-01","raw_text":"4. 预埋件未注公差按 GB/T 1804-m 执行。"}],"schedule_definitions":[{"tag":"M1021","kind":"door","spec":"M1021 1000x2100 乙级 4 防盗防火门","width_mm":1000.0,"height_mm":2100.0,"fire_rating":"乙级","quantity":4,"source_sheet":"A-02","attributes":{"fire_rating":"乙级","quantity":"4"}},{"tag":"1#TR","kind":"equipment","spec":"630kVA","width_mm":null,"height_mm":null,"fire_rating":null,"quantity":null,"source_sheet":"A-02","attributes":{"rating":"630kVA"}}],"detail_callout_links":[],"dangling_callout_refs":[],"cross_sheet_contradictions":[],"plan_tag_counts":{},"degraded":false}"##,
    r##"{"sheets":[{"drawing_no":null,"drawing_title":"","scale":null,"file_path":"A-123.dxf","discipline":"general","role":"detail"},{"drawing_no":"J-99","drawing_title":"","scale":null,"file_path":"one/detail.dxf","discipline":"architecture","role":"unknown"},{"drawing_no":"J-99","drawing_title":"","scale":null,"file_path":"two/detail.dxf","discipline":"architecture","role":"unknown"}],"global_design_params":[],"schedule_definitions":[],"detail_callout_links":[{"source_sheet":"","detail_label":"9","target_drawing_no":"J-99","raw_text":"DETAIL 9 / J-99","location":[0.0,100.0],"resolved":false,"target_file_path":null,"target_detail_found":false}],"dangling_callout_refs":[{"source_sheet":"","detail_label":"9","target_drawing_no":"J-99","reason":"ambiguous_target_sheet","raw_text":"DETAIL 9 / J-99","location":[0.0,100.0]}],"cross_sheet_contradictions":[],"plan_tag_counts":{},"degraded":false}"##,
    r##"{"sheets":[{"drawing_no":"A-101","drawing_title":"1F FLOOR PLAN","scale":null,"file_path":"A-101.dxf","discipline":"architecture","role":"plan"},{"drawing_no":"A-201","drawing_title":"STAIR DETAILS","scale":null,"file_path":"A-201.dxf","discipline":"architecture","role":"detail"},{"drawing_no":"J-05","drawing_title":"节点详图集","scale":null,"file_path":"J-05.dxf","discipline":"architecture","role":"detail"}],"global_design_params":[],"schedule_definitions":[],"detail_callout_links":[{"source_sheet":"A-101","detail_label":"2","target_drawing_no":"A-201","raw_text":"DETAIL 2 / A-201","location":[350.0,200.0],"resolved":false,"target_file_path":"A-201.dxf","target_detail_found":false},{"source_sheet":"A-101","detail_label":"9","target_drawing_no":"J-99","raw_text":"DETAIL 9 / J-99","location":[500.0,200.0],"resolved":false,"target_file_path":null,"target_detail_found":false},{"source_sheet":"A-101","detail_label":"3","target_drawing_no":"J-05","raw_text":"3 / J-05","location":[200.0,200.0],"resolved":true,"target_file_path":"J-05.dxf","target_detail_found":true}],"dangling_callout_refs":[{"source_sheet":"A-101","detail_label":"2","target_drawing_no":"A-201","reason":"missing_target_detail","raw_text":"DETAIL 2 / A-201","location":[350.0,200.0]},{"source_sheet":"A-101","detail_label":"9","target_drawing_no":"J-99","reason":"missing_target_sheet","raw_text":"DETAIL 9 / J-99","location":[500.0,200.0]}],"cross_sheet_contradictions":[],"plan_tag_counts":{},"degraded":false}"##,
    r##"{"sheets":[{"drawing_no":"A-01","drawing_title":"门窗表与配电系统图","scale":null,"file_path":"A-01_sched.dxf","discipline":"architecture","role":"schedule"},{"drawing_no":"A-101","drawing_title":"1F平面图","scale":null,"file_path":"A-101_1F.dxf","discipline":"architecture","role":"plan"},{"drawing_no":"A-102","drawing_title":"2F平面图","scale":null,"file_path":"A-102_2F.dxf","discipline":"architecture","role":"plan"}],"global_design_params":[],"schedule_definitions":[{"tag":"M1521","kind":"door","spec":"M1521 1500x2100 4","width_mm":1500.0,"height_mm":2100.0,"fire_rating":null,"quantity":4,"source_sheet":"A-01","attributes":{"quantity":"4"}},{"tag":"T-101","kind":"equipment","spec":"630kVA","width_mm":null,"height_mm":null,"fire_rating":null,"quantity":null,"source_sheet":"A-01","attributes":{"rating":"630kVA"}}],"detail_callout_links":[],"dangling_callout_refs":[],"cross_sheet_contradictions":[{"kind":"schedule_plan_count_mismatch","tag":"M1521","expected":"schedule_qty=4","observed":"plan_count=6","source_sheets":["A-01","A-101","A-102"],"detail":"Tag M1521 appears 6 time(s) on plan sheets, but schedule on A-01 lists quantity 4"},{"kind":"schedule_missing_tag","tag":"M0921","expected":"present_in_schedule","observed":"missing_in_schedule (plan_count=1)","source_sheets":["A-101"],"detail":"Tag M0921 appears 1 time(s) on plan sheets but is missing from door/window schedule"},{"kind":"equipment_parameter_mismatch","tag":"T-101","expected":"630kVA","observed":"800kVA","source_sheets":["A-01","A-101"],"detail":"Equipment T-101 has spec '630kVA' on A-01 vs '800kVA' on A-101"}],"plan_tag_counts":{"M0921":1,"M1521":6},"degraded":false}"##,
    r##"{"sheets":[{"drawing_no":"A-01","drawing_title":"门窗表","scale":null,"file_path":"A-01_schedule.dxf","discipline":"architecture","role":"schedule"},{"drawing_no":"A-02","drawing_title":"一层平面图","scale":null,"file_path":"A-02_floor1_plan.dxf","discipline":"architecture","role":"plan"}],"global_design_params":[],"schedule_definitions":[{"tag":"M1021","kind":"door","spec":"M1021 1000x2100 2","width_mm":1000.0,"height_mm":2100.0,"fire_rating":null,"quantity":2,"source_sheet":"A-01","attributes":{"quantity":"2"}},{"tag":"M1521","kind":"door","spec":"M1521","width_mm":1500.0,"height_mm":2100.0,"fire_rating":null,"quantity":null,"source_sheet":"A-01","attributes":{}}],"detail_callout_links":[],"dangling_callout_refs":[],"cross_sheet_contradictions":[],"plan_tag_counts":{"M1021":2},"degraded":false}"##,
    r##"{"sheets":[{"drawing_no":null,"drawing_title":"门窗表与设备表","scale":null,"file_path":"A-02.dxf","discipline":"general","role":"schedule","drawing_no_reason":"title_block_absent"},{"drawing_no":"S-01","drawing_title":"结构设计总说明","scale":"1:100","file_path":"S-01.dxf","discipline":"structure","role":"general_notes"},{"drawing_no":"E-05","drawing_title":"配电系统图","scale":null,"file_path":"<missing>","discipline":"electrical","role":"dst_entry","drawing_no_source":{"kind":"sheet_set","layout":null,"frame_index":null}}],"global_design_params":[{"category":"concrete_grade","name":"concrete_strength","value":"C35","source_sheet":"S-01","raw_text":"1. 主体结构混凝土强度等级采用 C35，基础垫层 C20。"},{"category":"concrete_grade","name":"concrete_strength","value":"C20","source_sheet":"S-01","raw_text":"1. 主体结构混凝土强度等级采用 C35，基础垫层 C20。"},{"category":"rebar_grade","name":"rebar_grade","value":"HRB400E","source_sheet":"S-01","raw_text":"2. 受力钢筋采用 HRB400E，构造筋采用 HPB300。"},{"category":"rebar_grade","name":"rebar_grade","value":"HPB300","source_sheet":"S-01","raw_text":"2. 受力钢筋采用 HRB400E，构造筋采用 HPB300。"},{"category":"seismic_grade","name":"seismic_grade","value":"二级","source_sheet":"S-01","raw_text":"3. 本工程框架抗震等级：二级。"},{"category":"general_tolerance","name":"general_tolerance","value":"GB/T1804-m","source_sheet":"S-01","raw_text":"4. 预埋件未注公差按 GB/T 1804-m 执行。"}],"schedule_definitions":[{"tag":"M1021","kind":"door","spec":"M1021 1000x2100 乙级 4 防盗防火门","width_mm":1000.0,"height_mm":2100.0,"fire_rating":"乙级","quantity":4,"source_sheet":"","attributes":{"fire_rating":"乙级","quantity":"4"}},{"tag":"1#TR","kind":"equipment","spec":"630kVA","width_mm":null,"height_mm":null,"fire_rating":null,"quantity":null,"source_sheet":"","attributes":{"rating":"630kVA"}}],"detail_callout_links":[],"dangling_callout_refs":[],"cross_sheet_contradictions":[],"plan_tag_counts":{},"degraded":false}"##,
];

#[test]
fn default_project_graph_json_is_unchanged_by_lexicon_move() {
    assert_no_cadpeek_env();
    install_hooks();
    let (notes, sched) = notes_and_schedule_docs();
    let (heading, duplicate) = ambiguous_target_docs();
    let (plan, j05, a201) = callout_docs();
    let (eq_sched, plan_1f, plan_2f) = equipment_and_door_docs();
    let (fp_sched, fp_plan) = floor_plan_docs();
    let notes_meta = SheetMeta { drawing_no: Some("S-01".to_string()), ..SheetMeta::default() };
    let notes_absent = SheetMeta {
        drawing_no_reason: Some("title_block_absent".to_string()),
        ..SheetMeta::default()
    };
    let actual = [
        graph_json(&ProjectGraph::from_documents(&[("S-01.dxf", &notes), ("A-02.dxf", &sched)])),
        graph_json(&ProjectGraph::from_documents(&[
            ("A-123.dxf", &heading), ("one/detail.dxf", &duplicate), ("two/detail.dxf", &duplicate),
        ])),
        graph_json(&ProjectGraph::from_documents(&[
            ("A-101.dxf", &plan), ("J-05.dxf", &j05), ("A-201.dxf", &a201),
        ])),
        graph_json(&ProjectGraph::from_documents(&[
            ("A-01_sched.dxf", &eq_sched), ("A-101_1F.dxf", &plan_1f), ("A-102_2F.dxf", &plan_2f),
        ])),
        graph_json(&ProjectGraph::from_documents(&[
            ("A-01_schedule.dxf", &fp_sched), ("A-02_floor1_plan.dxf", &fp_plan),
        ])),
        graph_json(&ProjectGraph::from_summaries_with_dst(
            vec![
                SheetSummary::from_document_with_meta("S-01.dxf", &notes, &notes_meta),
                SheetSummary::from_document_with_meta("A-02.dxf", &sched, &notes_absent),
            ],
            &[
                SheetRecord::dst_entry("S-01", "结构设计总说明", "S-01.dxf"),
                SheetRecord::dst_entry("E-05", "配电系统图", "<missing>"),
            ],
        )),
    ];
    assert_eq!(actual.len(), GOLDEN.len());
    for (i, (a, expected)) in actual.iter().zip(GOLDEN).enumerate() {
        assert_eq!(a, expected, "project graph JSON #{i} changed");
    }
}

#[test]
fn test_project_graph_general_notes_and_schedules() {
    assert_no_cadpeek_env();
    install_hooks();
    let (notes, sched) = notes_and_schedule_docs();
    let graph = ProjectGraph::from_documents(&[("S-01.dxf", &notes), ("A-02.dxf", &sched)]);
    assert_eq!(graph.sheets.len(), 2);

    let vals: Vec<(&str, &str)> = graph
        .global_design_params
        .iter()
        .map(|p| (p.category.as_str(), p.value.as_str()))
        .collect();
    assert!(vals.contains(&("concrete_grade", "C35")));
    assert!(vals.contains(&("rebar_grade", "HRB400E")));
    assert!(vals.contains(&("seismic_grade", "二级")));
    assert!(vals.contains(&("general_tolerance", "GB/T1804-m")));

    let door = graph
        .schedule_definitions
        .iter()
        .find(|d| d.tag == "M1021")
        .expect("M1021 schedule def");
    assert_eq!(door.width_mm, Some(1000.0));
    assert_eq!(door.height_mm, Some(2100.0));
    assert_eq!(door.fire_rating.as_deref(), Some("乙级"));
    assert_eq!(door.quantity, Some(4));

    let tr = graph
        .schedule_definitions
        .iter()
        .find(|d| d.tag == "1#TR")
        .expect("1#TR equipment def");
    assert_eq!(tr.kind, "equipment");
    assert_eq!(tr.spec, "630kVA");
}

#[test]
fn graph_uses_only_explicit_sheet_metadata_and_rejects_ambiguous_links() {
    assert_no_cadpeek_env();
    install_hooks();
    let (doc, duplicate) = ambiguous_target_docs();
    let graph = ProjectGraph::from_documents(&[
        ("A-123.dxf", &doc), ("one/detail.dxf", &duplicate), ("two/detail.dxf", &duplicate),
    ]);
    assert_eq!(graph.sheets.len(), 3);
    assert!(graph.sheets[0].drawing_no.is_empty());
    assert!(graph.sheets[0].drawing_title.is_empty());
    assert!(graph.dangling_callout_refs.iter().any(|r| r.reason == "ambiguous_target_sheet"));
}

#[test]
fn test_project_graph_detail_callout_join_and_dangling_refs() {
    assert_no_cadpeek_env();
    install_hooks();
    let (plan, j05, a201) = callout_docs();
    let graph = ProjectGraph::from_documents(&[
        ("A-101.dxf", &plan),
        ("J-05.dxf", &j05),
        ("A-201.dxf", &a201),
    ]);

    assert_eq!(graph.detail_callout_links.len(), 3);
    let link_j05 = graph
        .detail_callout_links
        .iter()
        .find(|l| l.target_drawing_no == "J-05")
        .expect("J-05 link");
    assert!(link_j05.resolved);
    assert!(link_j05.target_detail_found);

    assert_eq!(graph.dangling_callout_refs.len(), 2);
    assert!(graph
        .dangling_callout_refs
        .iter()
        .any(|d| d.target_drawing_no == "J-99" && d.reason == "missing_target_sheet"));
    assert!(graph
        .dangling_callout_refs
        .iter()
        .any(|d| d.target_drawing_no == "A-201"
            && d.detail_label == "2"
            && d.reason == "missing_target_detail"));
}

#[test]
fn test_project_graph_cross_sheet_equipment_and_door_count_contradictions() {
    assert_no_cadpeek_env();
    install_hooks();
    let (sched, plan_1f, plan_2f) = equipment_and_door_docs();
    let graph = ProjectGraph::from_documents(&[
        ("A-01_sched.dxf", &sched),
        ("A-101_1F.dxf", &plan_1f),
        ("A-102_2F.dxf", &plan_2f),
    ]);

    assert_eq!(graph.plan_tag_counts.get("M1521"), Some(&6));
    assert_eq!(graph.plan_tag_counts.get("M0921"), Some(&1));

    assert!(graph.cross_sheet_contradictions.iter().any(|c| {
        c.kind == ContradictionKind::EquipmentParameterMismatch
            && c.tag == "T-101"
            && c.expected == "630kVA"
            && c.observed == "800kVA"
    }));
    assert!(graph.cross_sheet_contradictions.iter().any(|c| {
        c.kind == ContradictionKind::SchedulePlanCountMismatch && c.tag == "M1521"
    }));
    assert!(graph.cross_sheet_contradictions.iter().any(|c| {
        c.kind == ContradictionKind::ScheduleMissingTag && c.tag == "M0921"
    }));
}

#[test]
fn test_project_graph_floor_plan_with_table_and_x_gap_and_uninserted_block() {
    assert_no_cadpeek_env();
    install_hooks();
    let (sched, plan) = floor_plan_docs();
    let graph = ProjectGraph::from_documents(&[
        ("A-01_schedule.dxf", &sched),
        ("A-02_floor1_plan.dxf", &plan),
    ]);
    let plan_rec = graph
        .sheets
        .iter()
        .find(|s| s.drawing_no == "A-02")
        .expect("A-02 sheet");
    assert_eq!(plan_rec.role, "plan");
    assert_eq!(graph.plan_tag_counts.get("M1021"), Some(&2));
    assert!(
        !graph
            .schedule_definitions
            .iter()
            .any(|d| d.tag == "M1521" && d.width_mm == Some(1800.0)),
        "X-gap > 25*median_height must split unrelated row texts"
    );
    assert!(
        !graph
            .cross_sheet_contradictions
            .iter()
            .any(|c| c.tag == "M1021"),
        "2 doors on plan matching qty=2 in schedule must produce zero contradictions"
    );
}

/// 有界运行本测试二进制中的单个用例（cwd 为 dir，额外设置一个环境变量）：stdout / stderr 重定向到 dir 下的
/// 文件，每 20 ms 轮询 try_wait；超过 LIVENESS 先 kill + wait 回收再 panic，失败消息附 stderr 尾部
fn run_self_test_bounded(dir: &Path, test_name: &str, env_key: &str) {
    let out_path = dir.join(format!("{test_name}.stdout"));
    let err_path = dir.join(format!("{test_name}.stderr"));
    let mut child = Command::new(std::env::current_exe().expect("current test binary"))
        .args(["--exact", test_name])
        .env(env_key, "1")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"))
        .spawn()
        .expect("spawn test binary");
    let stderr_tail = || {
        let bytes = std::fs::read(&err_path).unwrap_or_default();
        let start = bytes.len().saturating_sub(STDERR_TAIL_BYTES);
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    };
    let deadline = Instant::now() + LIVENESS;
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("poll test binary") {
            break exit;
        }
        if Instant::now() > deadline {
            child.kill().expect("kill non-terminating test binary");
            child.wait().expect("reap killed test binary");
            panic!(
                "{test_name}: child did not terminate within {LIVENESS:?} (存活性检查，非性能断言); stderr tail: {}",
                stderr_tail()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.success(), "{test_name}: child exited with {:?}; stderr tail: {}", exit.code(), stderr_tail());
}

fn make_temp_dir() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("tempdir")
}

#[test]
fn test_project_graph_from_directory_and_dst_sheet_set() {
    assert_no_cadpeek_env();
    install_hooks();
    // Exercise a bare filename without changing the parallel test harness's cwd.
    if std::env::var_os("CAD_TEST_BARE_DST").is_some() {
        let graph = ProjectGraph::from_dst(Path::new("project.dst")).unwrap();
        assert_eq!(graph.sheets.len(), 2);
        assert!(graph.detail_callout_links[0].resolved);
        return;
    }
    let tmp = make_temp_dir();
    let dir: PathBuf = tmp.path().join("proj");
    std::fs::create_dir(&dir).expect("mkdir proj");
    let dxf1 = dir.join("plan_1f.dxf");
    let dxf2 = dir.join("detail_j05.dxf");
    let dst_path = dir.join("project.dst");

    let mut doc1 = CadDocument::new();
    add_text(&mut doc1, "DETAIL 3 / J-05", 100.0, 100.0, 5.0, "CALLOUT");
    DxfWriter::new(&doc1).write_to_file(&dxf1).expect("write dxf1");

    let mut doc2 = CadDocument::new();
    add_text(&mut doc2, "详图3 防火封堵", 100.0, 100.0, 5.0, "DETAIL");
    DxfWriter::new(&doc2).write_to_file(&dxf2).expect("write dxf2");

    let mut db = SheetSetDatabase::new("TestProject", "Integration test sheet set");
    let root_id = db.sheet_set().id().to_string();
    let s1 = db
        .add_sheet(&root_id, "A-101", "First Floor Plan", "")
        .expect("add s1");
    db.set_layout_reference(
        &s1,
        "Layout",
        &LayoutReference {
            file_name: dxf1.to_string_lossy().into_owned(),
            name: "Model".to_string(),
            handle: String::new(),
        },
    );
    let s2 = db
        .add_sheet(&root_id, "J-05", "Firestop Details", "")
        .expect("add s2");
    db.set_layout_reference(
        &s2,
        "Layout",
        &LayoutReference {
            file_name: dxf2.to_string_lossy().into_owned(),
            name: "Model".to_string(),
            handle: String::new(),
        },
    );
    db.write(dst_path.to_str().expect("utf8"))
        .expect("write dst");

    run_self_test_bounded(&dir, "test_project_graph_from_directory_and_dst_sheet_set", "CAD_TEST_BARE_DST");

    let graph = ProjectGraph::from_dst(&dst_path).expect("from_dst");
    assert_eq!(graph.sheets.len(), 2);
    assert!(graph.sheets.iter().any(|s| s.drawing_no == "A-101"));
    assert!(graph.sheets.iter().any(|s| s.drawing_no == "J-05"));
    assert_eq!(graph.detail_callout_links.len(), 1);
    assert!(graph.detail_callout_links[0].resolved);
    assert!(graph.dangling_callout_refs.is_empty());

    let dir_graph = ProjectGraph::from_directory(&dir).expect("from_directory");
    assert_eq!(dir_graph.sheets.len(), 2);
    assert!(dir_graph.dangling_callout_refs.is_empty());
}

#[test]
fn sheet_level_fraction_callout_resolves_without_target_detail_labels() {
    assert_no_cadpeek_env();
    install_hooks();

    let mut plan_a101 = CadDocument::new();
    add_text(&mut plan_a101, "DWG NO: A-101", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan_a101, "TITLE: GROUND FLOOR PLAN", 800.0, 40.0, 8.0, "TB");
    add_text(&mut plan_a101, "3/A-102", 200.0, 400.0, 3.5, "0");

    let mut plan_a102 = CadDocument::new();
    add_text(&mut plan_a102, "DWG NO: A-102", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan_a102, "TITLE: LEVEL 1 PLAN", 800.0, 40.0, 8.0, "TB");

    let clean_graph = ProjectGraph::from_documents(&[
        ("10_a101.dxf", &plan_a101),
        ("11_a102.dxf", &plan_a102),
    ]);
    assert!(
        clean_graph.dangling_callout_refs.is_empty(),
        "expected no dangling callouts on clean set, got {:?}",
        clean_graph.dangling_callout_refs
    );
    assert_eq!(clean_graph.detail_callout_links.len(), 1);
    let link = &clean_graph.detail_callout_links[0];
    assert_eq!(link.source_sheet, "A-101");
    assert_eq!(link.detail_label, "3");
    assert_eq!(link.target_drawing_no, "A-102");
    assert_eq!(link.raw_text, "3/A-102");
    assert!(link.resolved);
    assert_eq!(link.target_file_path.as_deref(), Some("11_a102.dxf"));
    assert!(!link.target_detail_found);

    add_text(&mut plan_a101, "3/A-999", 300.0, 400.0, 3.5, "0");
    let dangling_graph = ProjectGraph::from_documents(&[
        ("10_a101.dxf", &plan_a101),
        ("11_a102.dxf", &plan_a102),
    ]);
    assert_eq!(dangling_graph.dangling_callout_refs.len(), 1);
    let dangling = &dangling_graph.dangling_callout_refs[0];
    assert_eq!(dangling.source_sheet, "A-101");
    assert_eq!(dangling.detail_label, "3");
    assert_eq!(dangling.target_drawing_no, "A-999");
    assert_eq!(dangling.reason, "missing_target_sheet");
    assert_eq!(dangling.raw_text, "3/A-999");
}

/// 中文图纸里标号、比例、设备规格常与汉字紧邻，不留空格
#[test]
fn test_tokens_adjacent_to_cjk_text_are_recognized() {
    assert_no_cadpeek_env();
    install_hooks();
    let mut notes = CadDocument::new();
    add_text(&mut notes, "图号: S-01", 800.0, 20.0, 5.0, "TB");
    add_text(&mut notes, "图名: 结构设计总说明", 800.0, 40.0, 8.0, "TB");
    add_text(&mut notes, "比例1:100", 800.0, 10.0, 4.0, "TB");
    add_text(&mut notes, "主体结构采用C35混凝土", 20.0, 500.0, 4.0, "NOTE");
    add_text(&mut notes, "垫层混凝土强度等级为C20", 20.0, 485.0, 4.0, "NOTE");
    add_text(&mut notes, "受力钢筋采用HRB400E级", 20.0, 470.0, 4.0, "NOTE");
    add_text(&mut notes, "未注公差按GB/T 1804-m执行", 20.0, 455.0, 4.0, "NOTE");
    // 较长的 ASCII 编号里不能截出标号
    add_text(&mut notes, "混凝土试块编号AC30、C3012、C25B", 20.0, 440.0, 4.0, "NOTE");
    add_text(&mut notes, "配电室设1#TR变压器630kVA一台", 20.0, 425.0, 4.0, "NOTE");
    let graph = ProjectGraph::from_documents(&[("S-01.dxf", &notes)]);

    assert_eq!(graph.sheets[0].scale.as_deref(), Some("1:100"));
    let grades: Vec<&str> = graph
        .global_design_params
        .iter()
        .filter(|p| p.category != "seismic_grade")
        .map(|p| p.value.as_str())
        .collect();
    assert_eq!(grades, ["C35", "C20", "HRB400E", "GB/T1804-m"]);
}
