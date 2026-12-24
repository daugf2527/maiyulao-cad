#![cfg(feature = "cli")]
//! 3-End Contract Parity Tests (Wave 2 PR-2C/2D):
//! Verifies complete elimination of B4 drifts 1..7 across CLI (`maiyulao-cad`),
//! MCP (`handle_mcp_message_with_config`), and PyO3 core builders
//! (`command_dispatch::pyo3_*_json`), plus strongly-typed `SceneSummarySignals`,
//! `BlockDefinitionOut`, and pre-serialization `save_context` finalization.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use acadrust::entities::{
    AttributeDefinition, AttributeEntity, Circle, Dimension, DimensionAligned, Insert, Line, LwPolyline,
    Text, Underlay, UnderlayType,
};
use acadrust::objects::{ObjectType, UnderlayDefinition};
use acadrust::tables::BlockRecord;
use acadrust::types::{Color, LineWeight, Vector2, Vector3};
use acadrust::{CadDocument, DxfWriter, EntityType};
use serde_json::{json, Value};

use _rust_core::command_dispatch::{
    self, ContextOpts, DiffRequest, Pyo3BlockInstancesOpts, Pyo3QueryOpts, Pyo3StatsOpts,
    QueryFinalizeOpts,
};
use _rust_core::mcp_stdio::{handle_mcp_message_with_config, McpServerConfig};
use _rust_core::{clear_cad_doc_cache, elicitation_eval, scene_ir};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir};

fn run_cli_json(args: &[&str]) -> (i32, Value) {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "CLI {args:?} (exit={code}) did not emit JSON: {e}\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, parsed)
}

fn run_mcp_tool(tool: &str, arguments: Value, workspace: &Path) -> (bool, Value) {
    let cfg = McpServerConfig {
        profile: "full".to_string(),
        workspace: Some(workspace.to_path_buf()),
        allow_external_output: false,
        allow_external_xrefs: false,
        ..Default::default()
    };
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": arguments
        }
    });
    let resp_raw =
        handle_mcp_message_with_config(&req.to_string(), &cfg).expect("tools/call must reply");
    let resp: Value = serde_json::from_str(&resp_raw).expect("valid json-rpc response");
    assert!(
        resp.get("error").is_none(),
        "unexpected json-rpc protocol error for {tool}: {resp}"
    );
    let result = &resp["result"];
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing text payload in MCP result: {result}"));
    let body: Value = serde_json::from_str(text)
        .unwrap_or_else(|e| panic!("MCP text payload is not JSON ({e}): {text}"));
    (is_error, body)
}

fn build_parity_dxf(path: &Path) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 0; // unitless so context base_unit takes visible effect

    // Closed 1000 x 1000 square on layer WALL
    for (x0, y0, x1, y1) in [
        (0.0, 0.0, 1000.0, 0.0),
        (1000.0, 0.0, 1000.0, 1000.0),
        (1000.0, 1000.0, 0.0, 1000.0),
        (0.0, 1000.0, 0.0, 0.0),
    ] {
        let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
        l.common.layer = "A-WALL".into();
        doc.add_entity(EntityType::Line(l)).unwrap();
    }

    // Overridden aligned dimension so dim_anomalies is non-empty
    let mut da = DimensionAligned::default();
    da.base.definition_point = Vector3::new(1000.0, -100.0, 0.0);
    da.first_point = Vector3::new(0.0, 0.0, 0.0);
    da.second_point = Vector3::new(1000.0, 0.0, 0.0);
    da.base.actual_measurement = 1000.0;
    da.base.text = "1500".into();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(da))))
        .unwrap();

    // Block definition with ATTDEF + circle, inserted once with ATTRIB
    let mut br = BlockRecord::new("DOOR_SYM");
    br.handle = doc.allocate_handle();
    doc.block_records.add(br).unwrap();
    let circle = Circle::from_coords(0.0, 0.0, 0.0, 50.0);
    let circle_h = doc.add_entity(EntityType::Circle(circle)).unwrap();
    let mut attdef = AttributeDefinition::default();
    attdef.tag = "MARK".into();
    attdef.prompt = "Door mark".into();
    attdef.default_value = "D01".into();
    attdef.height = 25.0;
    let attdef_h = doc
        .add_entity(EntityType::AttributeDefinition(attdef))
        .unwrap();
    if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
        ms.entity_handles.retain(|&h| h != circle_h && h != attdef_h);
    }
    let door_rec = doc.block_records.get_mut("DOOR_SYM").unwrap();
    door_rec.entity_handles.push(circle_h);
    door_rec.entity_handles.push(attdef_h);

    let mut ins = Insert::new("DOOR_SYM", Vector3::new(500.0, 500.0, 0.0));
    ins.common.layer = "A-DOOR".into();
    let mut att = AttributeEntity::new("MARK".into(), "D09".into());
    att.height = 25.0;
    att.common.handle = doc.allocate_handle();
    ins.attributes.push(att);
    doc.add_entity(EntityType::Insert(ins)).unwrap();

    let mut t = Text::default();
    t.value = "OFFICE".into();
    t.height = 100.0;
    t.insertion_point = Vector3::new(300.0, 400.0, 0.0);
    doc.add_entity(EntityType::Text(t)).unwrap();

    // Also add one PaperSpace entity so --layout all inspects multiple layouts
    let ps_line = Line::from_coords(0.0, 0.0, 0.0, 297.0, 210.0, 0.0);
    doc.add_paper_space_entity(EntityType::Line(ps_line))
        .unwrap();

    DxfWriter::new(&doc).write_to_file(path).expect("write parity dxf");
}

#[test]
fn drift1_three_end_parity_with_context_toml_discovery() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("parity_plan.dxf");
    build_parity_dxf(&dxf);

    let ctx_toml = tmp.path().join(".maiyulao-context.toml");
    std::fs::write(
        &ctx_toml,
        r#"
[context]
base_unit = "mm"
scale = 2.0
domain = "aec"
"#,
    )
    .expect("write .maiyulao-context.toml");
    let file = dxf.to_str().unwrap();

    // 1. Inspect: CLI vs MCP vs PyO3 all apply context_applied
    let (rc_cli_ins, cli_ins_wrap) = run_cli_json(&["inspect", file, "--json"]);
    assert_eq!(rc_cli_ins, 0);
    let cli_ins = &cli_ins_wrap["inspect"];
    let (err_mcp_ins, mcp_ins) = run_mcp_tool("cad_inspect", json!({"file": file}), tmp.path());
    assert!(!err_mcp_ins, "mcp inspect failed: {mcp_ins}");
    let (py_ins_s, _) = command_dispatch::pyo3_inspect_json(file, "auto", true, false)
        .expect("pyo3 inspect");
    let py_ins: Value = serde_json::from_str(&py_ins_s).expect("parse py inspect");

    for (tag, v) in [("cli", cli_ins), ("mcp", &mcp_ins), ("pyo3", &py_ins)] {
        assert_eq!(
            v["context_applied"]["context"]["base_unit"].as_str(),
            Some("mm"),
            "{tag} inspect missing context_applied.context.base_unit: {v}"
        );
        assert_eq!(
            v["context_applied"]["source_file"].as_str(),
            Some(ctx_toml.to_str().unwrap()),
            "{tag} inspect wrong source_file"
        );
    }

    // 2. Measure / Stats: CLI vs MCP vs PyO3 all apply base_unit + scale + context_verified
    let (rc_cli_m, cli_m) = run_cli_json(&["measure", file, "--json"]);
    assert_eq!(rc_cli_m, 0);
    let (err_mcp_m, mcp_m) = run_mcp_tool("cad_measure", json!({"file": file}), tmp.path());
    assert!(!err_mcp_m, "mcp measure failed: {mcp_m}");
    let (py_m_s, _) = command_dispatch::pyo3_stats_json(&Pyo3StatsOpts {
        path: file,
        layout: "auto",
        auto_rotate: true,
        layer_filter: None,
        region_bbox: None,
        unit: None,
        scale: None,
        include_nonplot_layers: false,
        gap_tol: None,
        include_occluded: false,
        source: None,
    })
    .expect("pyo3 stats");
    let py_m: Value = serde_json::from_str(&py_m_s).expect("parse py stats");

    for (tag, v) in [("cli", &cli_m), ("mcp", &mcp_m), ("pyo3", &py_m)] {
        assert_eq!(
            v["units_source"].as_str(),
            Some("context_verified"),
            "{tag} measure units_source mismatch: {v}"
        );
        assert!(
            v.get("overlapping_block_duplicates_count").is_some(),
            "{tag} measure missing overlapping_block_duplicates_count"
        );
        assert_eq!(
            v["context_applied"]["context"]["scale"].as_f64(),
            Some(2.0),
            "{tag} measure missing context_applied.context.scale"
        );
    }
    assert_eq!(cli_m["total_net_area_m2"], mcp_m["total_net_area_m2"]);
    assert_eq!(cli_m["total_net_area_m2"], py_m["total_net_area_m2"]);

    // 3. Query (instances + include_blocks): CLI vs MCP vs PyO3 all emit typed `blocks` + `context_applied`
    let (rc_cli_q, cli_q) =
        run_cli_json(&["query", file, "--instances", "--include-blocks", "--json"]);
    assert_eq!(rc_cli_q, 0);
    let (err_mcp_q, mcp_q) = run_mcp_tool(
        "cad_query",
        json!({"file": file, "instances": true, "include_blocks": true}),
        tmp.path(),
    );
    assert!(!err_mcp_q, "mcp query failed: {mcp_q}");
    let py_q_s = command_dispatch::pyo3_query_json(&Pyo3QueryOpts {
        path: file,
        layout: "auto",
        bbox: None,
        layers: &[],
        types: &["INSERT".to_string()],
        block_name: None,
        include_points: false,
        limit: 200,
        auto_rotate: true,
        offset: 0,
        include_occluded: false,
        source: None,
        count_only: false,
        group_by: None,
        suggest_links: None,
        dependencies: None,
        include_blocks: true,
        include_properties: false,
    })
    .expect("pyo3 query instances");
    let py_q: Value = serde_json::from_str(&py_q_s).expect("parse py query");

    for (tag, v) in [("cli", &cli_q), ("mcp", &mcp_q), ("pyo3", &py_q)] {
        let blocks = v["blocks"].as_array().unwrap_or_else(|| {
            panic!("{tag} query instances missing blocks array: {v}")
        });
        assert_eq!(blocks.len(), 1, "{tag} expected 1 block def");
        assert_eq!(blocks[0]["name"], "DOOR_SYM");
        assert_eq!(blocks[0]["attdefs"][0]["tag"], "MARK");
        assert_eq!(
            v["context_applied"]["context"]["base_unit"].as_str(),
            Some("mm"),
            "{tag} query missing context_applied"
        );
    }

    // 4. PyO3 block_instances_file also picks up .maiyulao-context.toml
    let py_bi_s = command_dispatch::pyo3_block_instances_json(&Pyo3BlockInstancesOpts {
        path: file,
        layout: "auto",
        auto_rotate: true,
        block_filter: None,
        bbox: None,
        layer_filter: None,
        offset: 0,
        limit: 200,
    })
    .expect("pyo3 block_instances");
    let py_bi: Value = serde_json::from_str(&py_bi_s).expect("parse py block_instances");
    assert_eq!(py_bi["context_applied"]["context"]["base_unit"], "mm");

    // 5. Audit: CLI vs MCP vs PyO3 all auto-select domain="aec", emit dim_anomalies_total/truncated & db_integrity
    let (rc_cli_a, cli_a) = run_cli_json(&["audit", file, "--json"]);
    assert_eq!(rc_cli_a, 0);
    let (err_mcp_a, mcp_a) = run_mcp_tool("cad_audit", json!({"file": file}), tmp.path());
    assert!(!err_mcp_a, "mcp audit failed: {mcp_a}");
    let py_a_s = command_dispatch::pyo3_audit_json(file, "auto", true, None).expect("pyo3 audit");
    let py_a: Value = serde_json::from_str(&py_a_s).expect("parse py audit");

    for (tag, v) in [("cli", &cli_a), ("mcp", &mcp_a), ("pyo3", &py_a)] {
        assert_eq!(v["domain"], "aec", "{tag} audit domain mismatch");
        assert_eq!(v["dim_anomalies_total"].as_u64(), Some(1), "{tag} dim_anomalies_total");
        assert_eq!(v["dim_anomalies_truncated"].as_bool(), Some(false), "{tag} dim_anomalies_truncated");
        assert!(v.get("db_integrity").is_some(), "{tag} missing db_integrity");
        assert!(v.get("overlapping_block_duplicates").is_some(), "{tag} missing overlapping_block_duplicates");
        assert_eq!(v["context_applied"]["context"]["domain"], "aec", "{tag} missing context_applied");
    }
}

#[test]
fn drift2_query_aggregate_and_source_apply_context_without_scene_summary_slow_path() {
    clear_cad_doc_cache();
    scene_ir::clear_scene_cache();

    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("agg_source.dxf");
    build_parity_dxf(&dxf);
    let file = dxf.to_str().unwrap();

    // Verify PyO3 count_only + group_by + source attach context_applied AND leave query_enrich unmaterialized
    let ctx_toml = tmp.path().join(".maiyulao-context.toml");
    std::fs::write(&ctx_toml, "[context]\nbase_unit = \"mm\"\n").unwrap();

    let py_cnt: Value = serde_json::from_str(
        &command_dispatch::pyo3_query_json(&Pyo3QueryOpts {
            path: file,
            layout: "Model",
            bbox: None,
            layers: &[],
            types: &[],
            block_name: None,
            include_points: false,
            limit: 200,
            auto_rotate: true,
            offset: 0,
            include_occluded: false,
            source: None,
            count_only: true,
            group_by: None,
            suggest_links: None,
            dependencies: None,
            include_blocks: false,
            include_properties: false,
        })
        .expect("pyo3 count_only"),
    )
    .unwrap();
    assert_eq!(py_cnt["context_applied"]["context"]["base_unit"], "mm");
    assert!(
        elicitation_eval::peek_cached_query_enrich(file, "Model", true).is_none(),
        "count_only MUST NOT materialize slow scene_summary query_enrich"
    );

    // CLI count-only, group-by, and source all carry context_applied matching MCP
    let (rc_cnt, cli_cnt) = run_cli_json(&["query", file, "--layout", "Model", "--count-only"]);
    assert_eq!(rc_cnt, 0);
    let (err_cnt, mcp_cnt) = run_mcp_tool(
        "cad_query",
        json!({"file": file, "layout": "Model", "count_only": true}),
        tmp.path(),
    );
    assert!(!err_cnt);
    assert_eq!(cli_cnt["context_applied"], mcp_cnt["context_applied"]);
    assert_eq!(cli_cnt["context_applied"]["context"]["base_unit"], "mm");

    let (rc_grp, cli_grp) =
        run_cli_json(&["query", file, "--layout", "Model", "--group-by", "layer"]);
    assert_eq!(rc_grp, 0);
    let (err_grp, mcp_grp) = run_mcp_tool(
        "cad_query",
        json!({"file": file, "layout": "Model", "group_by": "layer"}),
        tmp.path(),
    );
    assert!(!err_grp);
    assert_eq!(cli_grp["context_applied"], mcp_grp["context_applied"]);

    // Grab an entity handle for --source
    let (rc_q1, q1) = run_cli_json(&["query", file, "--layout", "Model", "--limit", "1", "--json"]);
    assert_eq!(rc_q1, 0);
    let handle = q1["entities"][0]["handle_hex"].as_str().expect("handle_hex");

    let (rc_src, cli_src) =
        run_cli_json(&["query", file, "--layout", "Model", "--source", handle]);
    assert_eq!(rc_src, 0);
    let (err_src, mcp_src) = run_mcp_tool(
        "cad_query",
        json!({"file": file, "layout": "Model", "source": handle}),
        tmp.path(),
    );
    assert!(!err_src);
    assert_eq!(cli_src["context_applied"], mcp_src["context_applied"]);
    assert_eq!(cli_src["context_applied"]["context"]["base_unit"], "mm");
    assert!(cli_src.get("elicitation").is_none());
    assert!(mcp_src.get("elicitation").is_none());

    // Verify CLI --count-only --save-context persists .maiyulao-context.toml before serialization
    let tmp2 = hermetic_tempdir();
    let dxf2 = tmp2.path().join("save_agg.dxf");
    build_parity_dxf(&dxf2);
    let file2 = dxf2.to_str().unwrap();
    let (rc_save, cli_save) = run_cli_json(&[
        "query",
        file2,
        "--count-only",
        "--context",
        r#"{"base_unit":"m"}"#,
        "--save-context",
    ]);
    assert_eq!(rc_save, 0);
    let saved_toml = tmp2.path().join(".maiyulao-context.toml");
    assert!(saved_toml.is_file(), "count-only --save-context must write toml");
    assert_eq!(
        cli_save["context_applied"]["source_file"].as_str(),
        Some(saved_toml.to_str().unwrap())
    );
}

#[test]
fn drift3_and_4_cli_inspect_single_and_all_layouts_preserve_full_signals() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("underlay_signals.dxf");
    let pdf_neighbor = tmp.path().join("site_bg.pdf");
    std::fs::write(&pdf_neighbor, b"%PDF-1.4\n%%EOF\n").unwrap();

    // Build a DXF referencing a relative underlay (`site_bg.pdf`) that EXISTS next to the DXF,
    // plus a second layout so `--layout all` runs multi-layout inspect.
    // Previously (Drift 3), CLI single-layout omitted `file` so `host_dir` was None and it falsely
    // reported `site_bg.pdf` as missing; and (Drift 4) CLI `--layout all` passed the outer shell
    // so all first-layout signals were lost.
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 0;
    for i in 0..4 {
        let x = f64::from(i) * 100.0;
        let mut l = Line::from_coords(x, 0.0, 0.0, x + 50.0, 0.0, 0.0);
        l.common.layer = "0".into();
        l.common.color = Color::from_index(7);
        l.common.line_weight = LineWeight::W0_35;
        doc.add_entity(EntityType::Line(l)).unwrap();
    }
    let def_h = doc.allocate_handle();
    let mut udef = UnderlayDefinition::new(UnderlayType::Pdf);
    udef.handle = def_h;
    udef.file_path = "site_bg.pdf".into();
    doc.objects
        .insert(def_h, ObjectType::UnderlayDefinition(udef));
    let mut ul = Underlay::new(UnderlayType::Pdf);
    ul.definition_handle = def_h;
    doc.add_entity(EntityType::Underlay(ul)).unwrap();
    doc.add_paper_space_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 100.0, 100.0, 0.0)))
        .unwrap();
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
    let file = dxf.to_str().unwrap();

    // Single layout parity (Drift 3): neither CLI nor MCP falsely flags existing sibling underlay
    let (rc_single, cli_single_wrap) = run_cli_json(&["inspect", file, "--json"]);
    assert_eq!(rc_single, 0);
    let (err_single, mcp_single) = run_mcp_tool("cad_inspect", json!({"file": file}), tmp.path());
    assert!(!err_single);
    assert_eq!(
        cli_single_wrap["inspect"].get("elicitation"),
        mcp_single.get("elicitation"),
        "Drift 3: CLI vs MCP single-layout inspect elicitation mismatch"
    );

    // All layouts parity (Drift 4): CLI `--layout all` extracts signals from first layout like MCP
    let (rc_all, cli_all_wrap) = run_cli_json(&["inspect", file, "--layout", "all", "--json"]);
    assert_eq!(rc_all, 0);
    let (err_all, mcp_all) = run_mcp_tool(
        "cad_inspect",
        json!({"file": file, "layout": "all"}),
        tmp.path(),
    );
    assert!(!err_all);
    assert_eq!(
        cli_all_wrap["inspect"].get("elicitation"),
        mcp_all.get("elicitation"),
        "Drift 4: CLI vs MCP --layout all inspect elicitation mismatch"
    );
}

#[test]
fn drift5_query_enrich_cache_key_is_exact_per_layout_and_rotation() {
    clear_cad_doc_cache();
    scene_ir::clear_scene_cache();

    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("multi_layout_cache.dxf");
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for i in 0..5 {
        let mut l = Line::from_coords(f64::from(i) * 10.0, 0.0, 0.0, f64::from(i) * 10.0 + 5.0, 0.0, 0.0);
        l.common.layer = "MODEL_ONLY".into();
        doc.add_entity(EntityType::Line(l)).unwrap();
    }
    let mut ps = Line::from_coords(0.0, 0.0, 0.0, 50.0, 50.0, 0.0);
    ps.common.layer = "PAPER_ONLY".into();
    doc.add_paper_space_entity(EntityType::Line(ps)).unwrap();
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
    let file = dxf.to_str().unwrap();

    // Populate BOTH Model and Layout1 scenes in SCENE_CACHE
    let _ = scene_ir::load_or_build_scene_with_rotate(file, "Model", true).expect("Model scene");
    let _ = scene_ir::load_or_build_scene_with_rotate(file, "Layout1", true).expect("Layout1 scene");
    assert!(elicitation_eval::peek_cached_query_enrich(file, "Model", true).is_none());
    assert!(elicitation_eval::peek_cached_query_enrich(file, "Layout1", true).is_none());

    // Finalize query enrichment specifically for Layout1
    let pack = cad_plugin_api::RulePack::default();
    let _ = command_dispatch::finalize_query_context_and_enrich(
        &[],
        &QueryFinalizeOpts {
            file,
            layout: "Layout1",
            auto_rotate: true,
            instances: false,
            source_file: None,
            pack: &pack,
            save_context: false,
        },
    )
    .expect("finalize Layout1 query enrich");

    let ps_qe = elicitation_eval::peek_cached_query_enrich(file, "Layout1", true)
        .expect("Layout1 query_enrich must be cached");
    assert_eq!(
        ps_qe.query_summary.layer_distribution.get("PAPER_ONLY").copied(),
        Some(1)
    );
    assert!(
        !ps_qe.query_summary.layer_distribution.contains_key("MODEL_ONLY"),
        "Layout1 query_enrich must NOT alias Model slot"
    );
    assert!(
        elicitation_eval::peek_cached_query_enrich(file, "Model", true).is_none(),
        "Model query_enrich slot must remain untouched when querying Layout1"
    );
}

#[test]
fn drift6_audit_dim_anomalies_metadata_and_error_parity_single_and_all() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("audit_parity.dxf");
    build_parity_dxf(&dxf);
    let file = dxf.to_str().unwrap();

    // --layout all parity on per-layout dim_anomalies_total / dim_anomalies_truncated
    let (rc_cli, cli_all) = run_cli_json(&["audit", file, "--layout", "all", "--json"]);
    assert_eq!(rc_cli, 0);
    let (err_mcp, mcp_all) = run_mcp_tool(
        "cad_audit",
        json!({"file": file, "layout": "all"}),
        tmp.path(),
    );
    assert!(!err_mcp);
    assert_eq!(cli_all["dim_anomalies_total"], mcp_all["dim_anomalies_total"]);
    let cli_lays = cli_all["layouts_data"].as_array().expect("cli layouts_data");
    let mcp_lays = mcp_all["layouts_data"].as_array().expect("mcp layouts_data");
    assert_eq!(cli_lays.len(), mcp_lays.len());
    for (c, m) in cli_lays.iter().zip(mcp_lays.iter()) {
        assert_eq!(c["dim_anomalies_total"], m["dim_anomalies_total"]);
        assert_eq!(c["dim_anomalies_truncated"], m["dim_anomalies_truncated"]);
    }

    // Invalid domain fails identically on CLI and MCP (even on directory target)
    let dir = tmp.path().to_str().unwrap();
    let (rc_bad_cli, bad_cli) = run_cli_json(&["audit", dir, "--domain", "bogus", "--json"]);
    assert_ne!(rc_bad_cli, 0);
    let (bad_mcp_err, bad_mcp) = run_mcp_tool(
        "cad_audit",
        json!({"file": dir, "domain": "bogus"}),
        tmp.path(),
    );
    assert!(bad_mcp_err);
    assert_eq!(bad_cli["error"]["code"], bad_mcp["error"]["code"]);
}

#[test]
fn drift7_render_save_context_timing_and_measure_only_output_parity() {
    let tmp_cli = hermetic_tempdir();
    let dxf_cli = tmp_cli.path().join("r_cli.dxf");
    build_parity_dxf(&dxf_cli);
    let out_cli = tmp_cli.path().join("out.jpg");
    let (rc_r_cli, cli_r) = run_cli_json(&[
        "render",
        dxf_cli.to_str().unwrap(),
        "-o",
        out_cli.to_str().unwrap(),
        "--context",
        r#"{"base_unit":"mm"}"#,
        "--save-context",
        "--json",
    ]);
    assert_eq!(rc_r_cli, 0);
    let saved_cli = tmp_cli.path().join(".maiyulao-context.toml");
    assert!(saved_cli.is_file());
    assert_eq!(
        cli_r["context_applied"]["source_file"].as_str(),
        Some(saved_cli.to_str().unwrap())
    );

    let tmp_mcp = hermetic_tempdir();
    let dxf_mcp = tmp_mcp.path().join("r_mcp.dxf");
    build_parity_dxf(&dxf_mcp);
    let out_mcp = tmp_mcp.path().join("out.jpg");
    let (err_r_mcp, mcp_r) = run_mcp_tool(
        "cad_render",
        json!({
            "file": dxf_mcp.to_str().unwrap(),
            "out": out_mcp.to_str().unwrap(),
            "context": {"base_unit": "mm"},
            "save_context": true
        }),
        tmp_mcp.path(),
    );
    assert!(!err_r_mcp, "mcp render failed: {mcp_r}");
    let saved_mcp = tmp_mcp.path().join(".maiyulao-context.toml");
    assert!(saved_mcp.is_file());
    assert_eq!(
        mcp_r["context_applied"]["source_file"].as_str(),
        Some(saved_mcp.to_str().unwrap())
    );

    // Drift 7b: measure --only blocks (both WITH and WITHOUT --json) matches MCP cad_measure(only="blocks")
    let file_cli = dxf_cli.to_str().unwrap();
    let (rc_no_json, cli_only_no_json) =
        run_cli_json(&["measure", file_cli, "--layout", "Model", "--only", "blocks"]);
    assert_eq!(rc_no_json, 0);
    let (rc_with_json, cli_only_json) = run_cli_json(&[
        "measure",
        file_cli,
        "--layout",
        "Model",
        "--only",
        "blocks",
        "--json",
    ]);
    assert_eq!(rc_with_json, 0);
    let (err_mcp_only, mcp_only) = run_mcp_tool(
        "cad_measure",
        json!({"file": file_cli, "layout": "Model", "only": "blocks"}),
        tmp_cli.path(),
    );
    assert!(!err_mcp_only);
    assert_eq!(cli_only_no_json, cli_only_json);
    assert_eq!(cli_only_json, mcp_only);
    assert_eq!(cli_only_json["units_source"], "context_verified");
    assert!(cli_only_json.get("overlapping_block_duplicates_count").is_some());
    assert_eq!(cli_only_json["context_applied"]["context"]["base_unit"], "mm");

    // measure --only lengths skips block enrichments identically on CLI and MCP
    let (rc_len, cli_len) = run_cli_json(&[
        "measure",
        file_cli,
        "--layout",
        "Model",
        "--only",
        "lengths",
        "--json",
    ]);
    assert_eq!(rc_len, 0);
    let (err_len, mcp_len) = run_mcp_tool(
        "cad_measure",
        json!({"file": file_cli, "layout": "Model", "only": "lengths"}),
        tmp_cli.path(),
    );
    assert!(!err_len);
    assert_eq!(cli_len, mcp_len);
    assert!(cli_len.get("overlapping_block_duplicates_count").is_none());
}

/// Top-level `inspect` fields CLI and MCP return and PyO3 does not: they describe the CLI/MCP
/// summary truncation (`--max-texts` / `--full` / `--include-entities`), while PyO3 returns the
/// full arrays.
const INSPECT_SUMMARY_FIELDS: &[&str] = &[
    "callout_clusters_total",
    "callout_clusters_truncated",
    "dims_total",
    "dims_truncated",
    "entity_rows_omitted",
    "entity_rows_total",
    "hint",
    "summary_mode",
    "texts_total",
    "texts_truncated",
];

fn top_level_fields(v: &Value) -> BTreeSet<&str> {
    let obj = v.as_object().unwrap_or_else(|| panic!("response is not an object: {v}"));
    obj.keys().map(String::as_str).collect()
}

/// PyO3 returns exactly the CLI / MCP top-level fields minus `not_in_pyo3`. A listed field that
/// PyO3 starts to return fails too, so the list above cannot go stale.
fn assert_field_sets(verb: &str, cli: &Value, mcp: &Value, py: &Value, not_in_pyo3: &[&str]) {
    let declared: BTreeSet<&str> = not_in_pyo3.iter().copied().collect();
    let py_fields = top_level_fields(py);
    for (tag, other) in [("cli", cli), ("mcp", mcp)] {
        let fields = top_level_fields(other);
        let missing: BTreeSet<&str> = fields.difference(&py_fields).copied().collect();
        let extra: BTreeSet<&str> = py_fields.difference(&fields).copied().collect();
        assert_eq!(missing, declared, "{verb}: {tag} fields missing from pyo3");
        assert!(extra.is_empty(), "{verb}: pyo3 fields missing from {tag}: {extra:?}");
        assert!(py["doc_id"].is_string(), "{verb}: pyo3 doc_id is not a string: {py}");
        assert_eq!(py["doc_id"], other["doc_id"], "{verb}: doc_id differs from {tag}");
        assert_eq!(
            py.get("degraded_hints"),
            other.get("degraded_hints"),
            "{verb}: degraded_hints differ from {tag}"
        );
    }
    let keys: Vec<&String> = py.as_object().unwrap().keys().collect();
    let ok = keys.iter().position(|k| *k == "ok").expect("ok");
    assert_eq!(keys[ok + 1], "doc_id", "{verb}: pyo3 doc_id must follow ok");
}

fn parse_py(result: Result<String, _rust_core::error_classify::CadError>) -> Value {
    serde_json::from_str(&result.expect("pyo3 builder")).expect("pyo3 JSON")
}

fn inspect_three_ends(file: &str, workspace: &Path) -> [Value; 3] {
    let (rc, mut cli) = run_cli_json(&["inspect", file, "--json"]);
    assert_eq!(rc, 0);
    let (err, mcp) = run_mcp_tool("cad_inspect", json!({"file": file}), workspace);
    assert!(!err, "mcp inspect failed: {mcp}");
    let py = command_dispatch::pyo3_inspect_json(file, "auto", true, false).map(|(s, _)| s);
    [cli["inspect"].take(), mcp, parse_py(py)]
}

fn assert_measure_audit_diff_field_sets(file: &str, workspace: &Path) {
    let (rc, cli) = run_cli_json(&["measure", file, "--json"]);
    assert_eq!(rc, 0);
    let (err, mcp) = run_mcp_tool("cad_measure", json!({"file": file}), workspace);
    assert!(!err, "mcp measure failed: {mcp}");
    let py = command_dispatch::pyo3_stats_json(&Pyo3StatsOpts {
        path: file,
        layout: "auto",
        auto_rotate: true,
        layer_filter: None,
        region_bbox: None,
        unit: None,
        scale: None,
        include_nonplot_layers: false,
        gap_tol: None,
        include_occluded: false,
        source: None,
    });
    assert_field_sets("measure", &cli, &mcp, &parse_py(py.map(|(s, _)| s)), &[]);

    let (rc, cli) = run_cli_json(&["audit", file, "--json"]);
    assert_eq!(rc, 0);
    let (err, mcp) = run_mcp_tool("cad_audit", json!({"file": file}), workspace);
    assert!(!err, "mcp audit failed: {mcp}");
    let py = command_dispatch::pyo3_audit_json(file, "auto", true, None);
    assert_field_sets("audit", &cli, &mcp, &parse_py(py), &[]);

    // PyO3 `diff_files` returns the `execute_diff` value as is.
    let (rc, cli) = run_cli_json(&["diff", file, file, "--json"]);
    assert_eq!(rc, 0);
    let (err, mcp) = run_mcp_tool("cad_diff", json!({"file_a": file, "file_b": file}), workspace);
    assert!(!err, "mcp diff failed: {mcp}");
    let (_, py) = command_dispatch::execute_diff(DiffRequest {
        file_a: file,
        file_b: file,
        layout: "auto",
        auto_rotate: true,
        tol: None,
        auto_align: false,
        with_axes: false,
        out: None,
        pdf: None,
        jpg: None,
        theme: "color",
        ctx: ContextOpts::default(),
    })
    .expect("pyo3 diff");
    assert_field_sets("diff", &cli, &mcp, &py, &[]);
}

fn assert_query_field_sets(file: &str, workspace: &Path) {
    let insert = ["INSERT".to_string()];
    let base = Pyo3QueryOpts {
        path: file,
        layout: "auto",
        bbox: None,
        layers: &[],
        types: &[],
        block_name: None,
        include_points: false,
        limit: 5,
        auto_rotate: true,
        offset: 0,
        include_occluded: false,
        source: None,
        count_only: false,
        group_by: None,
        suggest_links: None,
        dependencies: None,
        include_blocks: false,
        include_properties: false,
    };
    let cases: [(&str, &[&str], Value, Pyo3QueryOpts<'_>); 6] = [
        ("query", &["--limit", "5"], json!({"limit": 5}), base),
        (
            "query instances",
            &["--limit", "5", "--type", "INSERT", "--include-blocks"],
            json!({"limit": 5, "types": ["INSERT"], "include_blocks": true}),
            Pyo3QueryOpts { types: &insert, include_blocks: true, ..base },
        ),
        (
            "query properties",
            &["--limit", "5", "--include-properties"],
            json!({"limit": 5, "include_properties": true}),
            Pyo3QueryOpts { include_properties: true, ..base },
        ),
        (
            "query instance properties",
            &["--limit", "5", "--type", "INSERT", "--include-properties"],
            json!({"limit": 5, "types": ["INSERT"], "include_properties": true}),
            Pyo3QueryOpts { types: &insert, include_properties: true, ..base },
        ),
        (
            "query count",
            &["--count-only"],
            json!({"count_only": true}),
            Pyo3QueryOpts { count_only: true, ..base },
        ),
        (
            "query group",
            &["--group-by", "layer"],
            json!({"group_by": "layer"}),
            Pyo3QueryOpts { group_by: Some("layer"), ..base },
        ),
    ];
    for (verb, flags, mut args, opts) in cases {
        let (rc, cli) = run_cli_json(&[&["query", file, "--json"], flags].concat());
        assert_eq!(rc, 0, "{verb}: {cli}");
        args["file"] = json!(file);
        let (err, mcp) = run_mcp_tool("cad_query", args, workspace);
        assert!(!err, "mcp {verb} failed: {mcp}");
        assert_field_sets(verb, &cli, &mcp, &parse_py(command_dispatch::pyo3_query_json(&opts)), &[]);
    }
}

#[test]
fn top_level_field_sets_match_across_three_ends() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("fields.dxf");
    build_parity_dxf(&dxf);
    let dwg = tmp.path().join("blocks_and_tables.dwg");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg"),
        &dwg,
    )
    .expect("copy public DWG");

    for path in [&dxf, &dwg] {
        let file = path.to_str().unwrap();
        let [cli, mcp, py] = inspect_three_ends(file, tmp.path());
        assert_field_sets("inspect", &cli, &mcp, &py, INSPECT_SUMMARY_FIELDS);
        assert!(py["frames"].is_object(), "pyo3 inspect frames: {py}");
        assert_eq!(py["frames"], cli["frames"]);
        assert_eq!(py["multi_frame"], cli["multi_frame"]);
        assert_measure_audit_diff_field_sets(file, tmp.path());
        assert_query_field_sets(file, tmp.path());
    }
}

#[test]
fn multi_frame_inspect_reports_frames_without_changing_pyo3_elicitation() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("two_sheets.dxf");
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for x in [0.0, 600.0] {
        let mut border = LwPolyline::from_points(vec![
            Vector2::new(x, 0.0),
            Vector2::new(x + 420.0, 0.0),
            Vector2::new(x + 420.0, 297.0),
            Vector2::new(x, 297.0),
        ]);
        border.is_closed = true;
        border.common.layer = "FRAME".into();
        doc.add_entity(EntityType::LwPolyline(border)).unwrap();
        for (value, y) in [("PLAN", 100.0), ("ROOM A", 150.0), ("ROOM B", 200.0)] {
            let mut t = Text::default();
            t.value = value.into();
            t.height = 5.0;
            t.insertion_point = Vector3::new(x + 200.0, y, 0.0);
            doc.add_entity(EntityType::Text(t)).unwrap();
        }
    }
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    let [cli, mcp, py] = inspect_three_ends(dxf.to_str().unwrap(), tmp.path());
    assert_eq!(cli["multi_frame"], true, "{cli}");
    assert_field_sets("inspect", &cli, &mcp, &py, INSPECT_SUMMARY_FIELDS);
    assert_eq!(py["frames"], cli["frames"]);
    assert_eq!(py["multi_frame"], true);

    // Declared value difference: CLI and MCP also ask which frame to target. PyO3 reports the
    // frames but does not feed them into `elicitation`, whose content predates both fields.
    let question_ids = |v: &Value| -> BTreeSet<String> {
        let questions = v["elicitation"]["questions"].as_array().expect("elicitation questions");
        questions.iter().map(|q| q["id"].as_str().expect("id").to_string()).collect()
    };
    let (cli_ids, py_ids) = (question_ids(&cli), question_ids(&py));
    assert_eq!(cli_ids, question_ids(&mcp));
    let cli_only: Vec<&String> = cli_ids.difference(&py_ids).collect();
    assert_eq!(cli_only, ["multi_frame_target"]);
    assert!(py_ids.is_subset(&cli_ids));
}

#[test]
fn v7_bridge_is_physically_absent() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(
        !manifest_dir.join("src/v7_bridge.rs").exists(),
        "src/v7_bridge.rs must be physically deleted"
    );
}
