#![cfg(feature = "cli")]
//! Wave 5C2 end-to-end adversarial convergence tests.
//!
//! Verifies that all CLI pipelines (`inspect`, `audit --domain mcad`) share the single
//! authoritative `SceneWalker` / `NormalizedScene` truth across:
//! 1. `XCLIP` (`SpatialFilter`) spatial clipping — outside PMI and decoy rooms never leak.
//! 2. `WIPEOUT` draw-order occlusion — occluded PMI and texts are suppressed while live ones survive.
//! 3. PaperSpace `Viewport` 1:100 projection — ModelSpace geometry/texts project into `Layout1`
//!    and off-viewport ModelSpace noise stays clipped.
//! 4. `MINSERT` grid expansion — 20x20=400 cells expand without legacy 64/256 silent truncation,
//!    while oversized (> `MAX_MINSERT_DIM`) grids honestly report structured `degraded_reasons`.

use acadrust::entities::{Insert, LwPolyline, LwVertex, Text, Viewport, Wipeout};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DxfWriter, EntityType, Handle, Vector2, Vector3};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_tempdir() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // Bound upward workspace/rule-pack discovery inside the isolated temp directory.
    std::fs::create_dir(dir.path().join(".git")).expect("create .git boundary");
    dir
}

fn pstr(path: &Path) -> &str {
    path.to_str().expect("utf8 path")
}

fn run_json(args: &[&str]) -> Value {
    let mut cmd = Command::new(BIN);
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        if ks.starts_with("CADPEEK_") || ks.starts_with("MAIYULAO_") {
            cmd.env_remove(&k);
        }
    }
    let out = cmd.args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let json: Value = serde_json::from_slice(&out.stdout).expect("valid JSON stdout");
    let ok = if args.first() == Some(&"inspect") {
        json["inspect"]["ok"].as_bool() == Some(true)
    } else {
        json["ok"].as_bool() == Some(true)
    };
    assert!(ok, "command returned ok!=true: {json}");
    json
}

fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut blk = BlockRecord::new(name);
    let bh = doc.allocate_handle();
    blk.handle = bh;
    blk.block_entity_handle = doc.allocate_handle();
    blk.block_end_handle = doc.allocate_handle();
    doc.block_records.add(blk).expect("add block record");
    bh
}

#[allow(clippy::too_many_arguments)]
fn add_rect(
    doc: &mut CadDocument,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    layer: &str,
    owner: Option<Handle>,
    paper_space: bool,
) {
    let mut lp = LwPolyline::new();
    lp.common.layer = layer.to_string();
    lp.is_closed = true;
    lp.vertices = vec![
        LwVertex::new(Vector2::new(x0, y0)),
        LwVertex::new(Vector2::new(x1, y0)),
        LwVertex::new(Vector2::new(x1, y1)),
        LwVertex::new(Vector2::new(x0, y1)),
    ];
    if paper_space {
        doc.add_paper_space_entity(EntityType::LwPolyline(lp))
            .expect("add paper rect");
    } else {
        if let Some(bh) = owner {
            lp.common.owner_handle = bh;
        }
        doc.add_entity(EntityType::LwPolyline(lp))
            .expect("add model/block rect");
    }
}

fn add_text(
    doc: &mut CadDocument,
    value: &str,
    x: f64,
    y: f64,
    height: f64,
    owner: Option<Handle>,
    paper_space: bool,
) {
    let mut t = Text::with_value(value.to_string(), Vector3::new(x, y, 0.0)).with_height(height);
    if paper_space {
        doc.add_paper_space_entity(EntityType::Text(Box::new(t)))
            .expect("add paper text");
    } else {
        if let Some(bh) = owner {
            t.common.owner_handle = bh;
        }
        doc.add_entity(EntityType::Text(Box::new(t)))
            .expect("add model/block text");
    }
}

fn attach_xclip(doc: &mut CadDocument, ins_handle: Handle, pts: Vec<Vector2>) {
    let sf_h = doc.allocate_handle();
    let mut sf = SpatialFilter::new();
    sf.handle = sf_h;
    sf.boundary_points = pts;
    sf.display_enabled = true;

    let filter_h = doc.allocate_handle();
    let mut filter_dic = Dictionary::new();
    filter_dic.handle = filter_h;
    filter_dic.add_entry("SPATIAL", sf_h);

    let root_h = doc.allocate_handle();
    let mut root_dic = Dictionary::new();
    root_dic.handle = root_h;
    root_dic.owner = ins_handle;
    root_dic.add_entry("ACAD_FILTER", filter_h);

    sf.owner = filter_h;
    filter_dic.owner = root_h;

    if let Some(ent) = doc.get_entity_mut(ins_handle) {
        ent.common_mut().xdictionary_handle = Some(root_h);
    }

    doc.objects
        .insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
    doc.objects
        .insert(filter_h, ObjectType::Dictionary(filter_dic));
    doc.objects
        .insert(root_h, ObjectType::Dictionary(root_dic));
}

fn inspect_text_values(inspect_resp: &Value) -> Vec<&str> {
    inspect_resp["inspect"]["texts"]
        .as_array()
        .expect("inspect.texts array")
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect()
}

fn mcad_thread_designations(audit_resp: &Value) -> Vec<&str> {
    audit_resp["mcad"]["pmi"]["threads"]
        .as_array()
        .expect("mcad.pmi.threads array")
        .iter()
        .filter_map(|item| item["designation"].as_str())
        .collect()
}

fn degraded_reason_list(obj: &Value) -> Vec<&str> {
    obj.get("degraded_reasons")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|s| s.as_str()).collect())
        .unwrap_or_default()
}

#[test]
fn wave5_adversarial_xclip_blocks_outside_pmi_and_rooms() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("xclip_pmi_and_rooms.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // mm
    let bh = add_block(&mut doc, "XCLIP_UNIT");

    // Inside XCLIP [0..5000, 0..5000]: 4m x 3m room + live PMI (M10, %%c20H7 -> Ø20H7)
    add_rect(&mut doc, 500.0, 500.0, 4500.0, 3500.0, "WALL", Some(bh), false);
    add_text(&mut doc, "ROOM_IN", 2000.0, 2000.0, 200.0, Some(bh), false);
    add_text(&mut doc, "M10", 1000.0, 1000.0, 100.0, Some(bh), false);
    add_text(&mut doc, "%%c20H7", 1500.0, 2500.0, 100.0, Some(bh), false);

    // Outside XCLIP [0..5000, 0..5000]: decoy room + decoy PMI (M24, Ra 3.2)
    add_rect(&mut doc, 12000.0, 500.0, 16000.0, 3500.0, "WALL", Some(bh), false);
    add_text(&mut doc, "ROOM_OUT_CLIPPED", 13500.0, 2000.0, 200.0, Some(bh), false);
    add_text(&mut doc, "M24", 12500.0, 1000.0, 100.0, Some(bh), false);
    add_text(&mut doc, "Ra 3.2", 13000.0, 1500.0, 100.0, Some(bh), false);

    let ins = Insert::new("XCLIP_UNIT", Vector3::new(0.0, 0.0, 0.0));
    let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).expect("add insert");
    attach_xclip(
        &mut doc,
        ins_h,
        vec![Vector2::new(0.0, 0.0), Vector2::new(5000.0, 5000.0)],
    );

    DxfWriter::new(&doc).write_to_file(&dxf).expect("write xclip dxf");

    let audit = run_json(&["audit", pstr(&dxf), "--layout", "Model", "--domain", "mcad", "--json"]);
    let pmi = &audit["mcad"]["pmi"];
    let threads = mcad_thread_designations(&audit);
    assert_eq!(pmi["thread_count"], 1, "pmi={pmi}");
    assert!(threads.contains(&"M10"), "in-clip M10 missing: {threads:?}");
    assert!(!threads.contains(&"M24"), "clipped-out M24 leaked: {threads:?}");
    assert_eq!(pmi["iso286_count"], 1, "pmi={pmi}");
    assert_eq!(pmi["roughness_count"], 0, "clipped-out Ra 3.2 leaked: {pmi}");
    assert_eq!(
        audit["closed_loops_count"], 1,
        "decoy room outside XCLIP must not leak into closed_loops_count: {audit}"
    );
    let net_area = audit["total_net_area_cad"].as_f64().expect("total_net_area_cad");
    assert!(
        (net_area - 12_000_000.0).abs() < 1.0,
        "expected only inside 4000x3000 room area, got {net_area}"
    );

    let insp = run_json(&["inspect", pstr(&dxf), "--layout", "Model", "--full", "--json"]);
    let texts = inspect_text_values(&insp);
    assert!(texts.contains(&"M10"), "inspect missing in-clip M10: {texts:?}");
    assert!(texts.contains(&"ROOM_IN"), "inspect missing in-clip ROOM_IN: {texts:?}");
    assert!(!texts.contains(&"M24"), "inspect leaked clipped-out M24: {texts:?}");
    assert!(
        !texts.contains(&"ROOM_OUT_CLIPPED"),
        "inspect leaked clipped-out ROOM_OUT_CLIPPED: {texts:?}"
    );
    assert!(!texts.contains(&"Ra 3.2"), "inspect leaked clipped-out Ra 3.2: {texts:?}");
}

#[test]
fn wave5_adversarial_wipeout_blocks_occluded_pmi_and_texts() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("wipeout_pmi_and_texts.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // mm

    // Live PMI outside WIPEOUT
    add_text(&mut doc, "M12", 10.0, 10.0, 3.5, None, false);

    // Dead PMI covered by higher-draw-order WIPEOUT added after these texts
    add_text(&mut doc, "M20", 210.0, 15.0, 3.5, None, false);
    add_text(&mut doc, "%%c40H7", 215.0, 22.0, 3.5, None, false);
    add_text(&mut doc, "Ra 1.6", 220.0, 8.0, 3.5, None, false);

    let wipe_ring = [
        Vector2::new(195.0, -5.0),
        Vector2::new(275.0, -5.0),
        Vector2::new(275.0, 40.0),
        Vector2::new(195.0, 40.0),
    ];
    doc.add_entity(EntityType::Wipeout(Box::new(Wipeout::polygonal(&wipe_ring, 0.0))))
        .expect("add wipeout");

    DxfWriter::new(&doc).write_to_file(&dxf).expect("write wipeout dxf");

    let audit = run_json(&["audit", pstr(&dxf), "--layout", "Model", "--domain", "mcad", "--json"]);
    let pmi = &audit["mcad"]["pmi"];
    let threads = mcad_thread_designations(&audit);
    assert_eq!(pmi["thread_count"], 1, "pmi={pmi}");
    assert!(threads.contains(&"M12"), "live M12 missing: {threads:?}");
    assert!(!threads.contains(&"M20"), "occluded M20 leaked: {threads:?}");
    assert_eq!(pmi["iso286_count"], 0, "occluded Ø40H7 leaked: {pmi}");
    assert_eq!(pmi["roughness_count"], 0, "occluded Ra 1.6 leaked: {pmi}");

    let insp = run_json(&["inspect", pstr(&dxf), "--layout", "Model", "--full", "--json"]);
    let texts = inspect_text_values(&insp);
    assert!(texts.contains(&"M12"), "inspect missing live M12: {texts:?}");
    assert!(!texts.contains(&"M20"), "inspect leaked occluded M20: {texts:?}");
    assert!(
        !texts.iter().any(|t| t.contains("40H7")),
        "inspect leaked occluded 40H7: {texts:?}"
    );
    assert!(!texts.contains(&"Ra 1.6"), "inspect leaked occluded Ra 1.6: {texts:?}");
}

#[test]
fn wave5_adversarial_paperspace_viewport_projects_model_geometry() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("paperspace_vp_1_100.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // mm

    // ModelSpace: 8m x 8m room [1000..9000, 1000..9000] + room/table texts + far noise
    add_rect(&mut doc, 1000.0, 1000.0, 9000.0, 9000.0, "WALL", None, false);
    add_text(&mut doc, "ROOM_A101", 5000.0, 5000.0, 300.0, None, false);
    add_text(&mut doc, "TBL_AREA_64M2", 5000.0, 3500.0, 250.0, None, false);
    add_text(&mut doc, "OUTSIDE_VP_NOISE", 50000.0, 50000.0, 300.0, None, false);

    // PaperSpace Layout1: sheet border + title + 1:100 viewport over [0..10000, 0..10000]
    add_rect(&mut doc, 0.0, 0.0, 200.0, 200.0, "0", None, true);
    add_text(&mut doc, "SHEET_L1_HDR", 20.0, 180.0, 5.0, None, true);

    let mut vp = Viewport::new();
    vp.id = 2;
    vp.center = Vector3::new(100.0, 100.0, 0.0);
    vp.width = 100.0;
    vp.height = 100.0;
    vp.view_center = Vector3::new(5000.0, 5000.0, 0.0);
    vp.view_target = Vector3::ZERO;
    vp.view_direction = Vector3::UNIT_Z;
    vp.view_height = 10000.0; // scale = 100 / 10000 = 1:100
    vp.status.is_off = false;
    vp.off_screen = false;
    vp.dxf_status = Some(1);
    doc.add_paper_space_entity(EntityType::Viewport(Box::new(vp)))
        .expect("add viewport");

    DxfWriter::new(&doc).write_to_file(&dxf).expect("write paperspace dxf");

    let insp = run_json(&["inspect", pstr(&dxf), "--layout", "Layout1", "--full", "--json"]);
    let body = &insp["inspect"];
    assert_eq!(body["active_layout"], "Layout1", "body={body}");
    assert!(
        body["texts_total"].as_u64().unwrap_or(0) >= 3,
        "Layout1 viewport must project ModelSpace texts rather than returning empty: {body}"
    );
    let query_ps = run_json(&[
        "query",
        pstr(&dxf),
        "--layout",
        "Layout1",
        "--limit",
        "0",
        "--json",
    ]);
    assert!(
        query_ps["total"].as_u64().unwrap_or(0) >= 4,
        "Layout1 viewport query must include projected ModelSpace geometry beyond PaperSpace-only entities: {query_ps}"
    );

    let texts = inspect_text_values(&insp);
    assert!(texts.contains(&"SHEET_L1_HDR"), "missing PaperSpace header: {texts:?}");
    assert!(texts.contains(&"ROOM_A101"), "missing projected ModelSpace ROOM_A101: {texts:?}");
    assert!(
        texts.contains(&"TBL_AREA_64M2"),
        "missing projected ModelSpace TBL_AREA_64M2: {texts:?}"
    );
    assert!(
        !texts.contains(&"OUTSIDE_VP_NOISE"),
        "off-viewport ModelSpace text leaked into Layout1: {texts:?}"
    );

    // Verify 1:100 projection coordinates: Model (5000, 5000) -> Paper (100, 100).
    let room_item = body["texts"]
        .as_array()
        .expect("texts")
        .iter()
        .find(|t| t["text"] == "ROOM_A101")
        .expect("ROOM_A101 item");
    let px = room_item["x"].as_f64().expect("ROOM_A101 x");
    let py = room_item["y"].as_f64().expect("ROOM_A101 y");
    assert!(
        (px - 100.0).abs() < 20.0 && (py - 100.0).abs() < 20.0,
        "expected ROOM_A101 projected near Paper (100, 100) at 1:100, got ({px}, {py})"
    );
}

#[test]
fn wave5_adversarial_minsert_400_cells_no_silent_truncation() {
    let tmp = hermetic_tempdir();

    // 1. Exact 20 x 20 = 400 cells (> legacy 64/256 silent truncation ceilings, <= MAX_MINSERT_DIM=200)
    let dxf_400 = tmp.path().join("minsert_400_cells.dxf");
    {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        let bh = add_block(&mut doc, "M8_CELL");
        add_text(&mut doc, "M8", 0.0, 0.0, 2.5, Some(bh), false);

        let mut ins = Insert::new("M8_CELL", Vector3::new(0.0, 0.0, 0.0));
        ins.row_count = 20;
        ins.column_count = 20;
        ins.row_spacing = 20.0;
        ins.column_spacing = 20.0;
        doc.add_entity(EntityType::Insert(Box::new(ins))).expect("add 20x20 minsert");

        DxfWriter::new(&doc)
            .write_to_file(&dxf_400)
            .expect("write 400-cell minsert dxf");
    }

    let audit_400 = run_json(&[
        "audit",
        pstr(&dxf_400),
        "--layout",
        "Model",
        "--domain",
        "mcad",
        "--json",
    ]);
    let pmi_400 = &audit_400["mcad"]["pmi"];
    assert_eq!(
        pmi_400["thread_count"], 400,
        "20x20 MINSERT must expand all 400 cells without 64/256 truncation: {pmi_400}"
    );
    assert_eq!(pmi_400["degraded"], false, "unexpected PMI degradation: {pmi_400}");
    assert_eq!(audit_400["degraded"], false, "unexpected audit degradation: {audit_400}");

    let insp_400 = run_json(&["inspect", pstr(&dxf_400), "--layout", "Model", "--full", "--json"]);
    let body_400 = &insp_400["inspect"];
    assert_eq!(
        body_400["texts_total"], 400,
        "inspect must expand all 400 MINSERT cells: {body_400}"
    );
    assert_eq!(inspect_text_values(&insp_400).len(), 400);
    let insp_400_reasons = degraded_reason_list(body_400);
    assert!(
        !insp_400_reasons.iter().any(|r| {
            let rl = r.to_ascii_lowercase();
            rl.contains("minsert")
                || rl.contains("truncat")
                || rl.contains("limit")
                || rl.contains("depth")
        }),
        "400-cell MINSERT inspect must not report any truncation/limit degradation: {insp_400_reasons:?}"
    );

    // 2. Oversized 205 x 2 MINSERT (exceeds MAX_MINSERT_DIM = 200) must honestly report degraded_reasons
    let dxf_over = tmp.path().join("minsert_oversized_205x2.dxf");
    {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        let bh = add_block(&mut doc, "M8_OVER_CELL");
        add_text(&mut doc, "M8", 0.0, 0.0, 2.5, Some(bh), false);

        let mut ins = Insert::new("M8_OVER_CELL", Vector3::new(0.0, 0.0, 0.0));
        ins.row_count = 205;
        ins.column_count = 2;
        ins.row_spacing = 20.0;
        ins.column_spacing = 20.0;
        doc.add_entity(EntityType::Insert(Box::new(ins)))
            .expect("add oversized minsert");

        DxfWriter::new(&doc)
            .write_to_file(&dxf_over)
            .expect("write oversized minsert dxf");
    }

    let audit_over = run_json(&[
        "audit",
        pstr(&dxf_over),
        "--layout",
        "Model",
        "--domain",
        "mcad",
        "--json",
    ]);
    let audit_reasons = degraded_reason_list(&audit_over);
    assert_eq!(audit_over["degraded"], true, "oversized MINSERT must mark audit degraded");
    assert!(
        audit_reasons.iter().any(|r| r.starts_with("minsert_grid_clamped")),
        "audit degraded_reasons must report minsert_grid_clamped, got {audit_reasons:?}"
    );
    let pmi_over = &audit_over["mcad"]["pmi"];
    assert_eq!(pmi_over["degraded"], true, "oversized MINSERT must mark PMI degraded: {pmi_over}");
    assert!(
        !degraded_reason_list(pmi_over).is_empty(),
        "oversized MINSERT must populate PMI degraded_reasons: {pmi_over}"
    );
    assert_eq!(pmi_over["thread_count"], 400, "205x2 clamped to 200x2=400: {pmi_over}");

    let insp_over = run_json(&["inspect", pstr(&dxf_over), "--layout", "Model", "--full", "--json"]);
    let body_over = &insp_over["inspect"];
    let insp_reasons = degraded_reason_list(body_over);
    assert_eq!(body_over["degraded"], true, "oversized MINSERT must mark inspect degraded");
    assert!(
        insp_reasons.iter().any(|r| r.starts_with("minsert_grid_clamped")),
        "inspect degraded_reasons must report minsert_grid_clamped, got {insp_reasons:?}"
    );
}
