use std::path::PathBuf;
use std::time::Duration;

use acadrust::entities::{Line, Text};
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, EntityType};

use cad_sidecar::accore_bridge::{
    build_accore_invocation, execute_accore_invocation, validate_plugin_path, AccoreBridgeConfig,
    AccoreBridgeError, HostKind, PluginKind,
};
use cad_sidecar::project_graph::ProjectGraph;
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

/// Without registered lexicon hooks (the domain layer registers them in the maiyulao-cad package),
/// the sidecar reduces sheets to structure only.
#[test]
fn project_graph_without_registered_lexicon_is_structure_only() {
    let mut notes = CadDocument::new();
    add_text(&mut notes, "图号: S-01", 800.0, 20.0, 5.0, "TB");
    add_text(&mut notes, "图名: 结构设计总说明", 800.0, 40.0, 8.0, "TB");
    add_text(&mut notes, "比例: 1:100", 800.0, 10.0, 4.0, "TB");
    add_text(&mut notes, "1. 主体结构混凝土强度等级采用 C35，基础垫层 C20。", 20.0, 500.0, 4.0, "NOTE");
    add_text(&mut notes, "2. 受力钢筋采用 HRB400E，构造筋采用 HPB300。", 20.0, 485.0, 4.0, "NOTE");
    add_text(&mut notes, "3. 本工程框架抗震等级：二级。", 20.0, 470.0, 4.0, "NOTE");
    add_text(&mut notes, "4. 预埋件未注公差按 GB/T 1804-m 执行。", 20.0, 455.0, 4.0, "NOTE");
    add_text(&mut notes, "DETAIL 3 / J-05", 20.0, 440.0, 4.0, "NOTE");
    add_text(&mut notes, "M1021", 20.0, 425.0, 4.0, "NOTE");

    let graph = ProjectGraph::from_documents(&[("S-01.dxf", &notes)]);
    assert_eq!(graph.sheets.len(), 1);
    assert!(graph.global_design_params.is_empty(), "{:?}", graph.global_design_params);
    assert!(graph.schedule_definitions.is_empty(), "{:?}", graph.schedule_definitions);
    assert!(graph.detail_callout_links.is_empty(), "{:?}", graph.detail_callout_links);
    assert!(graph.cross_sheet_contradictions.is_empty(), "{:?}", graph.cross_sheet_contradictions);
    assert!(graph.plan_tag_counts.is_empty(), "{:?}", graph.plan_tag_counts);
    for sheet in &graph.sheets {
        assert_eq!(sheet.role, "unknown");
        assert_eq!(sheet.discipline, "general");
        assert!(sheet.drawing_no.is_empty() && sheet.drawing_title.is_empty() && sheet.scale.is_none());
    }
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
