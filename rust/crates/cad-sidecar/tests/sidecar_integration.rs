use std::path::PathBuf;
use std::time::Duration;

use acadrust::entities::{
    Arc, Circle, Insert, Line, LwPolyline, LwVertex, MText, TableBuilder, Text,
};
use acadrust::sheet_set::{LayoutReference, SheetSetDatabase};
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::{Color, DxfVersion, Vector2, Vector3};
use acadrust::{CadDocument, DxfWriter, EntityType};

use cad_sidecar::accore_bridge::{
    build_accore_invocation, execute_accore_invocation, validate_plugin_path, AccoreBridgeConfig,
    AccoreBridgeError, HostKind, PluginKind,
};
use cad_sidecar::lisp_probe::{eval_autolisp, eval_autolisp_with_config, LispConfig, LispError, LispValue};
use cad_sidecar::project_graph::{ContradictionKind, ProjectGraph};
use cad_sidecar::stroke_ocr::{
    detect_exploded_stroke_text, StrokeOcrConfig, StrokeOcrError, StrokeOcrSidecarClient,
};

fn add_text(doc: &mut CadDocument, s: &str, x: f64, y: f64, height: f64, layer: &str) {
    let mut t = Text::new();
    t.value = s.to_string();
    t.insertion_point = Vector3::new(x, y, 0.0);
    t.height = height;
    t.common.layer = layer.to_string();
    doc.add_entity(EntityType::Text(t)).expect("add text");
}

fn add_line(doc: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64, layer: &str, color: Color) {
    let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
    l.common.layer = layer.to_string();
    l.common.color = color;
    doc.add_entity(EntityType::Line(l)).expect("add line");
}

fn add_circle(doc: &mut CadDocument, cx: f64, cy: f64, r: f64, layer: &str) {
    let mut c = Circle::new();
    c.center = Vector3::new(cx, cy, 0.0);
    c.radius = r;
    c.common.layer = layer.to_string();
    doc.add_entity(EntityType::Circle(c)).expect("add circle");
}

fn make_temp_dir(prefix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    std::fs::create_dir_all(&dir).expect("mkdir temp");
    dir
}

// ============================================================================
// 1. ProjectIR Multi-Sheet Join Tests
// ============================================================================

#[test]
fn test_project_graph_general_notes_and_schedules() {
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
    let mut doc = CadDocument::new();
    add_text(&mut doc, "Prominent heading", 0.0, 0.0, 50.0, "0");
    add_text(&mut doc, "DETAIL 9 / J-99", 0.0, 100.0, 4.0, "0");
    let mut duplicate = CadDocument::new();
    add_text(&mut duplicate, "DWG NO: J-99", 0.0, 0.0, 5.0, "0");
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
    // Plan sheet A-101 referencing:
    //  1) bubble "3" over "J-05" -> valid (J-05 exists & defines 详图3)
    //  2) inline "DETAIL 2 / A-201" -> dangling (A-201 exists, but lacks detail 2)
    //  3) inline "DETAIL 9 / J-99" -> dangling (J-99 missing from project)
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
    // Master Schedule & System sheet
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

    // 1F Plan: 3 x M1521 + T-101 800kVA (contradicts 630kVA!) + unscheduled M0921
    let mut plan_1f = CadDocument::new();
    add_text(&mut plan_1f, "图号: A-101", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan_1f, "图名: 1F平面图", 800.0, 40.0, 8.0, "TB");
    add_text(&mut plan_1f, "M1521", 100.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "M1521", 200.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "M1521", 300.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "M0921", 400.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_1f, "T-101 800kVA", 150.0, 250.0, 4.0, "ELEC");

    // 2F Plan: 3 more x M1521 (total 6 across 1F+2F vs 4 in schedule!)
    let mut plan_2f = CadDocument::new();
    add_text(&mut plan_2f, "图号: A-102", 800.0, 20.0, 5.0, "TB");
    add_text(&mut plan_2f, "图名: 2F平面图", 800.0, 40.0, 8.0, "TB");
    add_text(&mut plan_2f, "M1521", 100.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_2f, "M1521", 200.0, 100.0, 3.0, "DOOR");
    add_text(&mut plan_2f, "M1521", 300.0, 100.0, 3.0, "DOOR");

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
fn test_project_graph_from_directory_and_dst_sheet_set() {
    // Exercise a bare filename without changing the parallel test harness's cwd.
    if std::env::var_os("CAD_TEST_BARE_DST").is_some() {
        let graph = ProjectGraph::from_dst(std::path::Path::new("project.dst")).unwrap();
        assert_eq!(graph.sheets.len(), 2);
        assert!(graph.detail_callout_links[0].resolved);
        return;
    }
    let dir = make_temp_dir("cad_sidecar_proj");
    let dxf1 = dir.join("plan_1f.dxf");
    let dxf2 = dir.join("detail_j05.dxf");
    let dst_path = dir.join("project.dst");

    let mut doc1 = CadDocument::new();
    add_text(&mut doc1, "DETAIL 3 / J-05", 100.0, 100.0, 5.0, "CALLOUT");
    DxfWriter::new(&doc1).write_to_file(&dxf1).expect("write dxf1");

    let mut doc2 = CadDocument::new();
    add_text(&mut doc2, "详图3 防火封堵", 100.0, 100.0, 5.0, "DETAIL");
    DxfWriter::new(&doc2).write_to_file(&dxf2).expect("write dxf2");

    // Create an encrypted Autodesk .dst sheet set via acadrust::sheet_set::SheetSetDatabase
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

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "test_project_graph_from_directory_and_dst_sheet_set"])
        .env("CAD_TEST_BARE_DST", "1")
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(child.success());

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

    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 2. Dirty-CAD Stroke-OCR Detection & Stdio JSON-RPC Client Tests
// ============================================================================

/// Draw a synthetic exploded block-letter glyph (e.g. "H" / "E" / "A") at `(x0, y0)` with size `w x h`.
fn add_exploded_glyph(doc: &mut CadDocument, x0: f64, y0: f64, w: f64, h: f64) {
    // 4 connected/proximate strokes forming an "E"-like vector glyph
    add_line(doc, x0, y0, x0, y0 + h, "0", Color::ByLayer);
    add_line(doc, x0, y0 + h, x0 + w, y0 + h, "0", Color::ByLayer);
    add_line(doc, x0, y0 + h * 0.5, x0 + w * 0.8, y0 + h * 0.5, "0", Color::ByLayer);
    add_line(doc, x0, y0, x0 + w, y0, "0", Color::ByLayer);
}

#[test]
fn test_stroke_ocr_detects_exploded_text_when_text_count_zero() {
    let mut doc = CadDocument::new();
    // Large outer drawing border (400 x 300)
    add_line(&mut doc, 0.0, 0.0, 400.0, 0.0, "BORDER", Color::ByLayer);
    add_line(&mut doc, 400.0, 0.0, 400.0, 300.0, "BORDER", Color::ByLayer);
    add_line(&mut doc, 400.0, 300.0, 0.0, 300.0, "BORDER", Color::ByLayer);
    add_line(&mut doc, 0.0, 300.0, 0.0, 0.0, "BORDER", Color::ByLayer);

    // Horizontal reading line of 13 exploded vector glyphs (height=5, width=3.5, spacing=5.5) => 52 strokes >= 50
    for i in 0..13 {
        add_exploded_glyph(&mut doc, 50.0 + (i as f64) * 5.5, 120.0, 3.5, 5.0);
    }

    let diag = detect_exploded_stroke_text(&doc, &StrokeOcrConfig::default());
    assert!(diag.exploded_stroke_text_detected);
    assert_eq!(diag.text_entity_count, 0);
    assert_eq!(diag.total_short_strokes, 52);
    assert_eq!(diag.candidate_text_rois.len(), 1);
    let roi = &diag.candidate_text_rois[0];
    assert_eq!(roi.orientation, "horizontal");
    assert_eq!(roi.glyph_cluster_count, 13);
    assert!(roi.bbox[0] <= 50.1 && roi.bbox[2] >= 119.0);
}

#[test]
fn test_stroke_ocr_ignores_single_box_when_text_count_zero() {
    let mut doc = CadDocument::new();
    // Single 4-line 10x10 rectangle with 0 TEXT entities must NOT trigger false positive
    add_line(&mut doc, 0.0, 0.0, 10.0, 0.0, "0", Color::ByLayer);
    add_line(&mut doc, 10.0, 0.0, 10.0, 10.0, "0", Color::ByLayer);
    add_line(&mut doc, 10.0, 10.0, 0.0, 10.0, "0", Color::ByLayer);
    add_line(&mut doc, 0.0, 10.0, 0.0, 0.0, "0", Color::ByLayer);

    let diag = detect_exploded_stroke_text(&doc, &StrokeOcrConfig::default());
    assert!(!diag.exploded_stroke_text_detected);
    assert_eq!(diag.text_entity_count, 0);
    assert_eq!(diag.total_short_strokes, 4);
    assert!(diag.candidate_text_rois.is_empty());
}

#[test]
fn test_stroke_ocr_skips_clean_drawing_with_real_texts() {
    let mut doc = CadDocument::new();
    for i in 0..5 {
        add_text(&mut doc, &format!("LABEL {i}"), 10.0, (i as f64) * 10.0, 4.0, "TEXT");
    }
    for i in 0..10 {
        add_exploded_glyph(&mut doc, 100.0 + (i as f64) * 6.0, 50.0, 3.5, 5.0);
    }
    let diag = detect_exploded_stroke_text(&doc, &StrokeOcrConfig::default());
    assert!(!diag.exploded_stroke_text_detected);
    assert_eq!(diag.text_entity_count, 5);
    assert!(diag.candidate_text_rois.is_empty());
}

#[test]
fn test_stroke_ocr_triggers_when_low_text_and_many_short_strokes() {
    let mut doc = CadDocument::new();
    // Only 2 real texts (< 3) but 15 exploded glyphs = 60 short strokes (>= 50)
    add_text(&mut doc, "REV A", 10.0, 10.0, 4.0, "TEXT");
    add_text(&mut doc, "2026", 40.0, 10.0, 4.0, "TEXT");
    for i in 0..15 {
        add_exploded_glyph(&mut doc, 50.0 + (i as f64) * 5.5, 100.0, 3.5, 5.0);
    }
    let diag = detect_exploded_stroke_text(&doc, &StrokeOcrConfig::default());
    assert!(diag.exploded_stroke_text_detected);
    assert_eq!(diag.text_entity_count, 2);
    assert!(diag.total_short_strokes >= 50);
    assert!(!diag.candidate_text_rois.is_empty());
}

#[test]
fn test_stroke_ocr_sidecar_stdio_jsonrpc_roundtrip() {
    let mut doc = CadDocument::new();
    for i in 0..13 {
        add_exploded_glyph(&mut doc, 20.0 + (i as f64) * 5.5, 40.0, 3.5, 5.0);
    }
    let diag = detect_exploded_stroke_text(&doc, &StrokeOcrConfig::default());
    assert!(diag.exploded_stroke_text_detected);

    // Deterministic mock OCR sidecar using Python one-liner over stdio JSON-RPC
    let mock_script = r#"
import json, sys
req = json.loads(sys.stdin.readline())
assert req["method"] == "ocr_rois"
results = [
    {"roi_id": r["roi_id"], "text": "EXPLODED_TITLE_" + r["roi_id"], "confidence": 0.96, "bbox": r["bbox"]}
    for r in req["rois"]
]
print(json.dumps({"jsonrpc": "2.0", "id": req.get("id", 1), "results": results}), flush=True)
"#;
    let client = StrokeOcrSidecarClient::new(
        "python3",
        vec!["-c".to_string(), mock_script.to_string()],
        Duration::from_secs(5),
    );
    let recovered = client
        .recognize_rois(&diag.candidate_text_rois)
        .expect("ocr roundtrip");
    assert_eq!(recovered.len(), diag.candidate_text_rois.len());
    assert_eq!(recovered[0].roi_id, "roi-0001");
    assert_eq!(recovered[0].text, "EXPLODED_TITLE_roi-0001");
    assert!((recovered[0].confidence - 0.96).abs() < 1e-6);
}

#[test]
fn test_stroke_ocr_sidecar_timeout_kills_hung_process() {
    let mut doc = CadDocument::new();
    for i in 0..13 {
        add_exploded_glyph(&mut doc, 20.0 + (i as f64) * 5.5, 40.0, 3.5, 5.0);
    }
    let diag = detect_exploded_stroke_text(&doc, &StrokeOcrConfig::default());
    let client = StrokeOcrSidecarClient::new(
        "python3",
        vec!["-c".to_string(), "import time; time.sleep(10)".to_string()],
        Duration::from_millis(150),
    );
    let err = client
        .recognize_rois(&diag.candidate_text_rois)
        .expect_err("must time out");
    assert!(matches!(err, StrokeOcrError::Timeout(_)));
}

// ============================================================================
// 3. Headless accoreconsole / ZWCAD Bridge Tests
// ============================================================================

#[test]
fn test_accore_bridge_sandbox_isolation_and_scr_generation() {
    let dir = make_temp_dir("cad_sidecar_accore");
    let orig_dwg = dir.join("source.dwg");
    let orig_bytes = b"AC1032_DUMMY_DWG_PAYLOAD";
    std::fs::write(&orig_dwg, orig_bytes).expect("write dummy dwg");

    let sandbox_dir = dir.join("sandbox");
    let cfg = AccoreBridgeConfig::default();
    let plugins = vec![
        PathBuf::from(r"C:\Plugins\TArch.arx"),
        PathBuf::from(r"C:\Plugins\MyAudit.dll"),
        PathBuf::from(r"C:\Plugins\Takeoff.vlx"),
    ];
    let commands = vec!["MYAUDITDUMP \"{{OUTPUT_JSON}}\"".to_string()];

    let inv = build_accore_invocation(&cfg, &orig_dwg, &plugins, &commands, &sandbox_dir)
        .expect("build invocation");

    // Original DWG untouched; sandbox copy created separately
    assert_ne!(inv.sandbox_dwg, orig_dwg);
    assert_eq!(std::fs::read(&orig_dwg).expect("read orig"), orig_bytes);
    assert_eq!(std::fs::read(&inv.sandbox_dwg).expect("read copy"), orig_bytes);

    // Deterministic accoreconsole.exe argv
    assert_eq!(inv.args[0], "/i");
    assert_eq!(inv.args[2], "/s");
    assert_eq!(inv.args[4], "/l");
    assert_eq!(inv.args[5], "en-US");

    // Script contents include SECURELOAD, arxload, NETLOAD, load, PROXYGRAPHICS 1, QSAVE, QUIT
    assert!(inv.script_contents.contains("SECURELOAD 1"));
    assert!(inv.script_contents.contains("(arxload \"C:/Plugins/TArch.arx\")"));
    assert!(inv.script_contents.contains("NETLOAD\n\"C:/Plugins/MyAudit.dll\""));
    assert!(inv.script_contents.contains("(load \"C:/Plugins/Takeoff.vlx\")"));
    assert!(inv.script_contents.contains("PROXYGRAPHICS 1"));
    assert!(inv.script_contents.contains("QSAVE"));
    assert!(inv.script_contents.contains("QUIT"));

    // Verify ZWCAD batch mode argv as well
    let zw_cfg = AccoreBridgeConfig::zwcad("ZWCAD.exe");
    let zw_inv = build_accore_invocation(
        &zw_cfg,
        &orig_dwg,
        &[PathBuf::from("C:/Plugins/Check.lsp")],
        &[],
        &dir.join("sandbox_zw"),
    )
    .expect("build zwcad");
    assert_eq!(zw_inv.host_kind, HostKind::ZwcadBatch);
    assert_eq!(zw_inv.args[0], "/b");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_accore_bridge_validates_plugins_and_blocks_injection() {
    assert_eq!(
        validate_plugin_path(PathBuf::from("foo.arx").as_path()).expect("arx"),
        PluginKind::ObjectArx
    );
    assert_eq!(
        validate_plugin_path(PathBuf::from("foo.dbx").as_path()).expect("dbx"),
        PluginKind::ObjectDbx
    );
    assert_eq!(
        validate_plugin_path(PathBuf::from("foo.DLL").as_path()).expect("dll"),
        PluginKind::DotNetDll
    );
    assert_eq!(
        validate_plugin_path(PathBuf::from("foo.fas").as_path()).expect("fas"),
        PluginKind::CompiledLispFas
    );
    assert!(validate_plugin_path(PathBuf::from("malware.exe").as_path()).is_err());
    assert!(validate_plugin_path(PathBuf::from("bad\";(quit).arx").as_path()).is_err());
    assert!(validate_plugin_path(PathBuf::from("bad\nQUIT.lsp").as_path()).is_err());
}

#[test]
fn test_accore_bridge_execute_parses_json_and_enforces_timeout() {
    let dir = make_temp_dir("cad_sidecar_accore_exec");
    let orig_dwg = dir.join("in.dwg");
    std::fs::write(&orig_dwg, b"DUMMY").expect("write dummy");

    // Mock host that writes accore_dump.json into the sandbox directory
    let mock_host = dir.join("mock_accore.py");
    std::fs::write(
        &mock_host,
        r#"#!/usr/bin/env python3
import json, pathlib, sys
scr_idx = sys.argv.index("/s") + 1
sandbox = pathlib.Path(sys.argv[scr_idx]).parent
(sandbox / "accore_dump.json").write_text(json.dumps({"proxy_refreshed": True, "entities": 42}))
print("accore mock done")
"#,
    )
    .expect("write mock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock_host, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }

    let cfg = AccoreBridgeConfig {
        host_binary: mock_host,
        ..AccoreBridgeConfig::default()
    };
    let inv = build_accore_invocation(&cfg, &orig_dwg, &[], &[], &dir.join("sb1"))
        .expect("build");
    let res = execute_accore_invocation(&inv, Duration::from_secs(5)).expect("exec");
    assert_eq!(res.exit_code, Some(0));
    let dump = res.dump_json.expect("dump json");
    assert_eq!(dump["proxy_refreshed"], true);
    assert_eq!(dump["entities"], 42);

    // Timeout protection test
    let hang_host = dir.join("hang_accore.py");
    std::fs::write(&hang_host, "#!/usr/bin/env python3\nimport time; time.sleep(10)\n")
        .expect("write hang");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hang_host, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }
    let hang_cfg = AccoreBridgeConfig {
        host_binary: hang_host,
        ..AccoreBridgeConfig::default()
    };
    let hang_inv = build_accore_invocation(&hang_cfg, &orig_dwg, &[], &[], &dir.join("sb2"))
        .expect("build hang");
    let err = execute_accore_invocation(&hang_inv, Duration::from_millis(150))
        .expect_err("must timeout");
    assert!(
        matches!(err, AccoreBridgeError::Timeout(_)),
        "expected Timeout error, got: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 4. Pure-Rust Read-Only AutoLISP DXF-Group-Code Sandbox Tests
// ============================================================================

fn build_lisp_test_doc() -> CadDocument {
    let mut doc = CadDocument::with_version(DxfVersion::AC1027);
    doc.header.insertion_units = 4; // Millimeters
    doc.header.model_space_extents_min = Vector3::new(0.0, 0.0, 0.0);
    doc.header.model_space_extents_max = Vector3::new(1000.0, 500.0, 0.0);

    let mut wall_layer = Layer::new("WALL");
    wall_layer.color = Color::Index(7);
    let _ = doc.layers.add(wall_layer);

    let mut axis_layer = Layer::new("A-AXIS");
    axis_layer.color = Color::Index(1);
    let _ = doc.layers.add(axis_layer);

    let door_blk = BlockRecord::new("DOOR_900");
    let _ = doc.block_records.add(door_blk);

    // Two WALL lines: lengths 100.0 and 50.0 (total 150.0)
    add_line(&mut doc, 0.0, 0.0, 100.0, 0.0, "WALL", Color::ByLayer);
    add_line(&mut doc, 100.0, 0.0, 100.0, 50.0, "WALL", Color::Index(1));
    // One A-AXIS line: length 200.0
    add_line(&mut doc, 0.0, 20.0, 200.0, 20.0, "A-AXIS", Color::Index(1));

    // LWPOLYLINE
    let mut pl = LwPolyline::new();
    pl.common.layer = "WALL".to_string();
    pl.is_closed = true;
    pl.vertices.push(LwVertex::new(Vector2::new(0.0, 0.0)));
    pl.vertices.push(LwVertex::new(Vector2::new(10.0, 0.0)));
    pl.vertices.push(LwVertex::new(Vector2::new(10.0, 10.0)));
    doc.add_entity(EntityType::LwPolyline(pl)).expect("pl");

    // CIRCLE & ARC
    add_circle(&mut doc, 50.0, 50.0, 12.5, "A-COL");
    let mut arc = Arc::new();
    arc.center = Vector3::new(10.0, 20.0, 0.0);
    arc.radius = 5.0;
    arc.start_angle = 0.0;
    arc.end_angle = std::f64::consts::FRAC_PI_2;
    arc.common.layer = "DOOR".to_string();
    doc.add_entity(EntityType::Arc(arc)).expect("arc");

    // INSERT
    let mut ins = Insert::new("DOOR_900", Vector3::new(30.0, 40.0, 0.0));
    ins.common.layer = "DOOR".to_string();
    doc.add_entity(EntityType::Insert(ins)).expect("insert");

    // TEXT & MTEXT
    add_text(&mut doc, "ROOM 101", 15.0, 25.0, 3.5, "TEXT");
    let mut mt = MText::new();
    mt.value = "NOTES LINE".to_string();
    mt.insertion_point = Vector3::new(50.0, 60.0, 0.0);
    mt.height = 4.0;
    mt.common.layer = "TEXT".to_string();
    doc.add_entity(EntityType::MText(Box::new(mt))).expect("mtext");

    doc
}

#[test]
fn test_lisp_ssget_entget_assoc_wall_length_takeoff() {
    let doc = build_lisp_test_doc();
    let script = r#"
      (defun sum-wall-lines ( / ss i n e d p1 p2 total)
        (setq ss (ssget "X" '((0 . "LINE") (8 . "WALL"))))
        (setq total 0.0 i 0 n (sslength ss))
        (while (< i n)
          (setq e (ssname ss i))
          (setq d (entget e))
          (setq p1 (cdr (assoc 10 d)))
          (setq p2 (cdr (assoc 11 d)))
          (setq total (+ total (distance p1 p2)))
          (setq i (+ i 1))
        )
        (strcat "WALL=" (rtos total 2 1) " (" (itoa n) " lines)")
      )
      (sum-wall-lines)
    "#;
    let rep = eval_autolisp(&doc, script).expect("eval takeoff");
    assert_eq!(rep.value, LispValue::Str("WALL=150.0 (2 lines)".to_string()));
    assert!(rep.steps_used > 10 && rep.steps_used < 5000);
}

#[test]
fn test_lisp_ssget_or_wildcard_color_and_all_entity_types() {
    let doc = build_lisp_test_doc();
    // Test -4 <OR ... OR> + layer wildcard + ACI color filter + block name wildcard
    let script = r#"
      (let-none)
    "#;
    assert!(eval_autolisp(&doc, script).is_err());

    let query_or = r#"
      (setq ss1 (ssget "X" '((-4 . "<OR") (0 . "CIRCLE") (0 . "ARC") (-4 . "OR>"))))
      (setq ss2 (ssget "X" '((8 . "A-*"))))
      (setq ss3 (ssget "X" '((0 . "INSERT") (2 . "DOOR*"))))
      (setq ss4 (ssget "X" '((62 . 1))))
      (list (sslength ss1) (sslength ss2) (sslength ss3) (sslength ss4))
    "#;
    let rep = eval_autolisp(&doc, query_or).expect("eval filters");
    assert_eq!(
        rep.value.to_json(),
        serde_json::json!([2, 2, 1, 2])
    );

    // Verify entget returns expected DXF group codes for LWPOLYLINE, CIRCLE, ARC, INSERT, TEXT, MTEXT
    let inspect_all = r#"
      (setq pl (entget (ssname (ssget "X" '((0 . "LWPOLYLINE"))) 0)))
      (setq ci (entget (ssname (ssget "X" '((0 . "CIRCLE"))) 0)))
      (setq ar (entget (ssname (ssget "X" '((0 . "ARC"))) 0)))
      (setq in (entget (ssname (ssget "X" '((0 . "INSERT"))) 0)))
      (setq tx (entget (ssname (ssget "X" '((0 . "TEXT"))) 0)))
      (setq mt (entget (ssname (ssget "X" '((0 . "MTEXT"))) 0)))
      (list
        (cdr (assoc 90 pl))
        (cdr (assoc 70 pl))
        (cdr (assoc 40 ci))
        (cdr (assoc 40 ar))
        (cdr (assoc 2 in))
        (cdr (assoc 1 tx))
        (cdr (assoc 1 mt)))
    "#;
    let rep2 = eval_autolisp(&doc, inspect_all).expect("eval entget all");
    assert_eq!(
        rep2.value.to_json(),
        serde_json::json!([3, 1, 12.5, 5.0, "DOOR_900", "ROOM 101", "NOTES LINE"])
    );
}

#[test]
fn test_lisp_tblsearch_getvar_and_higher_order_functions() {
    let doc = build_lisp_test_doc();
    let script = r#"
      (setq lyr (tblsearch "LAYER" "wall"))
      (setq blk (tblsearch "BLOCK" "DOOR_900"))
      (setq miss (tblsearch "LAYER" "NO_SUCH_LAYER"))
      (setq doubled (mapcar (lambda (x) (* x 2)) '(1 2 3)))
      (setq acc 0)
      (foreach v doubled (setq acc (+ acc v)))
      (list
        (cdr (assoc 2 lyr))
        (cdr (assoc 2 blk))
        (null miss)
        (getvar "INSUNITS")
        (getvar "ACADVER")
        (nth 0 (getvar "EXTMAX"))
        acc)
    "#;
    let rep = eval_autolisp(&doc, script).expect("eval tblsearch & getvar");
    assert_eq!(
        rep.value.to_json(),
        serde_json::json!(["WALL", "DOOR_900", true, 4, "AC1027", 1000.0, 12])
    );
}

#[test]
fn test_lisp_step_budget_terminates_infinite_loop_and_blocks_io() {
    let doc = build_lisp_test_doc();
    let cfg = LispConfig {
        max_eval_steps: 500,
        max_call_depth: 32,
    };
    let err_loop = eval_autolisp_with_config(&doc, "(while T (setq x (+ 1 1)))", cfg)
        .expect_err("infinite loop must hit step budget");
    assert_eq!(err_loop, LispError::StepBudgetExceeded(500));

    let err_io = eval_autolisp(&doc, "(open \"/etc/passwd\" \"r\")")
        .expect_err("open must be blocked");
    assert!(matches!(err_io, LispError::ForbiddenOperation(_)));

    let err_mut = eval_autolisp(&doc, "(entdel nil)").expect_err("entdel must be blocked");
    assert!(matches!(err_mut, LispError::ForbiddenOperation(_)));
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

#[test]
fn test_lisp_overflow_vectors_and_uninserted_block_exclusion() {
    // 1. Uninserted BLOCK entities must NOT leak into LispSandbox ssget/entget
    let mut doc = build_lisp_test_doc();
    let mut hidden_line = Line::from_coords(0.0, 0.0, 0.0, 999.0, 0.0, 0.0);
    hidden_line.common.layer = "HIDDEN_BLOCK_LAYER".to_string();
    add_entity_to_uninserted_block(&mut doc, "UNINSERTED_TEMPLATE", EntityType::Line(hidden_line));

    let rep_hidden = eval_autolisp(&doc, r#"(ssget "X" '((8 . "HIDDEN_BLOCK_LAYER")))"#)
        .expect("ssget on hidden layer");
    assert_eq!(rep_hidden.value, LispValue::Nil);

    // 2. Vector A (Parser nesting): deep parens, quotes, and ssget -4 filter nesting
    let parens = "(".repeat(25_000);
    let err_parens = eval_autolisp(&doc, &parens).expect_err("deep parens must fail cleanly");
    assert_eq!(err_parens, LispError::CallDepthExceeded(256));

    let quotes = "'".repeat(25_000);
    let err_quotes = eval_autolisp(&doc, &quotes).expect_err("deep quotes must fail cleanly");
    assert_eq!(err_quotes, LispError::CallDepthExceeded(256));

    let deep_or = format!(
        "(ssget \"X\" '({}{}))",
        "(-4 . \"<OR\") ".repeat(300),
        "(-4 . \"OR>\") ".repeat(300)
    );
    let err_ssget = eval_autolisp(&doc, &deep_or).expect_err("deep ssget filter must fail cleanly");
    assert_eq!(err_ssget, LispError::CallDepthExceeded(256));

    // 3. Vector B (eval built-in nesting): 200-deep (+ 1 ...) hits CallDepthExceeded(128);
    //    15,000-deep (+ 1 ...) returns CallDepthExceeded cleanly without stack overflow.
    let mut expr_200 = "0".to_string();
    for _ in 0..200 {
        expr_200 = format!("(+ 1 {expr_200})");
    }
    let err_eval_200 = eval_autolisp(&doc, &expr_200).expect_err("200-deep eval must fail cleanly");
    assert_eq!(err_eval_200, LispError::CallDepthExceeded(128));

    let expr_15k = format!("{}0{}", "(+ 1 ".repeat(15_000), ")".repeat(15_000));
    let err_eval_15k = eval_autolisp(&doc, &expr_15k).expect_err("15k-deep eval must fail cleanly");
    assert!(matches!(err_eval_15k, LispError::CallDepthExceeded(_)));

    // 4. Vector C (LispValue::Cons iterative Drop/Clone/PartialEq/Display/Debug on 2MB stack)
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let doc_inner = build_lisp_test_doc();
            let cfg = LispConfig {
                max_eval_steps: 500_000,
                max_call_depth: 128,
            };
            let prog = r#"
                (setq x nil)
                (setq i 0)
                (while (< i 16000)
                  (setq x (cons 1 x))
                  (setq i (+ i 1))
                )
                (list (= x x) x)
            "#;
            let rep = eval_autolisp_with_config(&doc_inner, prog, cfg).expect("16k cons list");
            let pair = rep.value.to_vec().expect("pair vec");
            assert!(pair[0].is_truthy());
            let list_val = &pair[1];
            let cloned = list_val.clone();
            assert_eq!(list_val, &cloned);
            let disp = format!("{}", list_val);
            assert!(disp.starts_with("(1 1 "));
            let dbg = format!("{:?}", list_val);
            assert!(dbg.starts_with("Cons(Int(1)"));
            let js = list_val.to_json();
            assert_eq!(js.as_array().map(|a| a.len()), Some(16_000));
        })
        .expect("spawn 2MB stack thread");
    handle.join().expect("2MB stack thread must not overflow");
}

#[test]
fn test_project_graph_floor_plan_with_table_and_x_gap_and_uninserted_block() {
    // Schedule sheet defining M1021 qty = 2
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
    // Add an unrelated text 50m away at same Y in sched to ensure horizontal X-gap split works
    add_text(&mut sched, "M1521", 50.0, 300.0, 4.0, "SCHED");
    add_text(&mut sched, "1800x2400", 50_000.0, 300.0, 4.0, "SCHED");

    // Plan sheet A-02_floor1_plan.dxf with "一层平面图" + 2 M1021 doors + 1 native Table + uninserted block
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

#[test]
fn test_accore_bridge_rejects_bad_output_name_and_unlinks_symlink() {
    let dir = make_temp_dir("cad_sidecar_accore_sec");
    let orig_dwg = dir.join("orig.dwg");
    std::fs::write(&orig_dwg, b"ORIG_BYTES").expect("write orig");

    let sandbox_dir = dir.join("sb");
    std::fs::create_dir_all(&sandbox_dir).expect("mkdir sb");

    // 1. Reject unsafe output_json_name
    for bad_name in ["../evil.json", "sub/out.json", "sub\\out.json", "bad\0.json", ""] {
        let cfg = AccoreBridgeConfig {
            output_json_name: bad_name.to_string(),
            ..AccoreBridgeConfig::default()
        };
        let err = build_accore_invocation(&cfg, &orig_dwg, &[], &[], &sandbox_dir)
            .expect_err("must reject unsafe output_json_name");
        assert!(matches!(err, AccoreBridgeError::UnsafeInput(_)));
    }

    // 2. Pre-existing symlink at sandbox_dwg must be unlinked, never overwriting symlink target
    #[cfg(unix)]
    {
        let victim = dir.join("victim.dwg");
        std::fs::write(&victim, b"DO_NOT_TOUCH").expect("write victim");
        let pre_sandbox_dwg = sandbox_dir.join("orig_sandbox.dwg");
        std::os::unix::fs::symlink(&victim, &pre_sandbox_dwg).expect("plant symlink");

        let cfg = AccoreBridgeConfig::default();
        let inv = build_accore_invocation(&cfg, &orig_dwg, &[], &[], &sandbox_dir)
            .expect("build invocation");
        assert_eq!(std::fs::read(&victim).expect("read victim"), b"DO_NOT_TOUCH");
        assert_eq!(std::fs::read(&inv.sandbox_dwg).expect("read copy"), b"ORIG_BYTES");
        assert!(!std::fs::symlink_metadata(&inv.sandbox_dwg)
            .expect("meta")
            .file_type()
            .is_symlink());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_wave1b_lisp_oom_and_integer_overflow_safety() {
    let doc = CadDocument::new();

    // 1. Exponential string doubling bomb must fail cleanly with MemoryLimitExceeded (not OOM).
    let strcat_bomb = r#"
        (setq s "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
        (setq i 0)
        (while (< i 30)
          (setq s (strcat s s))
          (setq i (1+ i)))
        (strlen s)
    "#;
    let err = eval_autolisp(&doc, strcat_bomb).expect_err("strcat bomb must be rejected");
    assert!(
        matches!(err, LispError::MemoryLimitExceeded(_)),
        "expected MemoryLimitExceeded, got {err:?}"
    );

    // 2. Exponential binary-tree cons bomb must fail cleanly with MemoryLimitExceeded (not OOM).
    let cons_bomb = r#"
        (setq x '(1))
        (setq i 0)
        (while (< i 30)
          (setq x (cons x x))
          (setq i (1+ i)))
        x
    "#;
    let err = eval_autolisp(&doc, cons_bomb).expect_err("cons tree bomb must be rejected");
    assert!(
        matches!(err, LispError::MemoryLimitExceeded(_)),
        "expected MemoryLimitExceeded, got {err:?}"
    );

    // 2b. Exponential append doubling bomb must also fail cleanly with MemoryLimitExceeded (not OOM).
    let append_bomb = r#"
        (setq x '(1 2 3 4))
        (setq i 0)
        (while (< i 30)
          (setq x (append x x))
          (setq i (1+ i)))
        x
    "#;
    let err_app = eval_autolisp(&doc, append_bomb).expect_err("append bomb must be rejected");
    assert!(
        matches!(err_app, LispError::MemoryLimitExceeded(_)),
        "expected MemoryLimitExceeded for append bomb, got {err_app:?}"
    );

    // 3. i64::MIN / -1, (abs i64::MIN), (- i64::MIN), (1+ i64::MAX) must NOT panic!
    for expr in [
        "(/ -9223372036854775808 -1)",
        "(abs -9223372036854775808)",
        "(- -9223372036854775808)",
        "(1+ 9223372036854775807)",
        "(1- -9223372036854775808)",
        "(+ 9223372036854775807 1)",
    ] {
        let err = eval_autolisp(&doc, expr).expect_err("overflow must return Err");
        assert!(
            matches!(err, LispError::ArithmeticOverflow(_)),
            "expected ArithmeticOverflow for {expr}, got {err:?}"
        );
    }
}

#[test]
fn test_wave1b_project_graph_symlink_cycle_and_accore_run_scr_symlink() {
    #[cfg(unix)]
    {
        let dir = std::env::temp_dir().join(format!(
            "cad_sidecar_wave1b_sec_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();

        // Plant a self-referential symlink cycle inside proj/
        std::os::unix::fs::symlink(&proj, proj.join("loop_back")).unwrap();
        let g = ProjectGraph::from_directory(&proj).expect("symlink cycle must not loop/fail");
        assert_eq!(g.sheets.len(), 0);

        // Plant a symlink at sandbox/run.scr — build_accore_invocation must refuse it!
        let sb = dir.join("sb");
        std::fs::create_dir_all(&sb).unwrap();
        let orig_dwg = dir.join("a.dxf");
        std::fs::write(&orig_dwg, "0\nEOF\n").unwrap();
        let victim = dir.join("victim_scr.txt");
        std::fs::write(&victim, "KEEP_ME").unwrap();
        std::os::unix::fs::symlink(&victim, sb.join("run.scr")).unwrap();

        let cfg = AccoreBridgeConfig::default();
        let err = build_accore_invocation(&cfg, &orig_dwg, &[], &[], &sb)
            .expect_err("must refuse symlinked run.scr");
        assert!(matches!(err, AccoreBridgeError::UnsafeInput(_)));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "KEEP_ME");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
