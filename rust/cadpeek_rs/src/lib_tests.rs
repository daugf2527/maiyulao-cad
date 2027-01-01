#![allow(unused_imports)]
use acadrust::entities::{AttachmentPoint, Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, EntityType, Handle};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use super::*;
use acadrust::entities::{MText, Text};
use acadrust::Vector3;

fn fanout_dxf(fan: usize, levels: usize) -> String {
    let mut blocks = String::new();
    for i in 0..=levels {
        let mut body = String::new();
        if i < levels {
            for k in 0..fan {
                body.push_str(&format!("0\nINSERT\n8\n0\n2\nF{}\n10\n{}\n20\n0\n30\n0\n", i + 1, k));
            }
        } else {
            body.push_str("0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n");
        }
        blocks.push_str(&format!(
            "0\nBLOCK\n8\n0\n2\nF{i}\n70\n0\n10\n0\n20\n0\n30\n0\n3\nF{i}\n1\n\n{body}0\nENDBLK\n8\n0\n"
        ));
    }
    format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n0\nINSERT\n8\n0\n2\nF0\n10\n0\n20\n0\n30\n0\n0\nENDSEC\n0\nEOF\n"
    )
}

#[test]
fn test_expansion_budget_rejects_nested_block_bomb_and_accepts_normal_nesting() {
    let dir = std::env::temp_dir().join(format!("cadpeek_budget_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 4^12 = 16.7M leaf entities from a ~2.5 KB file: must fail fast, not allocate.
    let bomb = dir.join("bomb.dxf");
    std::fs::write(&bomb, fanout_dxf(4, 12)).unwrap();
    let t0 = std::time::Instant::now();
    let err = load_cad_doc(&bomb).err().expect("bomb must be rejected");
    assert!(err.contains("ExpansionBudgetExceeded"), "{err}");
    assert!(t0.elapsed().as_secs_f64() < 5.0, "guard must be cheap");
    // 4^5 = 1024 leaves: legitimate nesting must still load.
    let ok = dir.join("ok.dxf");
    std::fs::write(&ok, fanout_dxf(4, 5)).unwrap();
    let (doc, _) = load_cad_doc(&ok).expect("normal nesting loads");
    let est = estimate_expanded_entities(&doc);
    assert!(est >= 1024 && est < 5_000, "estimate {est}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_phase1_consistency_determinism_stitch_depth_and_instances() {
    let dir = std::env::temp_dir().join(format!("cadpeek_phase1_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    // 1. Repeated block insertions -> distinct insert_handle_path, plus multiline MTEXT parity
    let blk_dxf = dir.join("instances_and_mtext.dxf");
    let dxf_body = concat!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
        "0\nSECTION\n2\nBLOCKS\n",
        "0\nBLOCK\n8\n0\n2\nUNIT_BLK\n70\n0\n10\n0\n20\n0\n30\n0\n3\nUNIT_BLK\n1\n\n",
        "0\nTEXT\n8\n0\n10\n1\n20\n1\n30\n0\n40\n2.5\n1\nPUMP\n",
        "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n10\n21\n0\n31\n0\n",
        "0\nENDBLK\n8\n0\n",
        "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
        "0\nINSERT\n8\n0\n2\nUNIT_BLK\n10\n0\n20\n0\n30\n0\n",
        "0\nINSERT\n8\n0\n2\nUNIT_BLK\n10\n50\n20\n0\n30\n0\n",
        "0\nMTEXT\n8\n0\n10\n0\n20\n30\n30\n0\n40\n3.0\n1\nLineA\\PLineB\n",
        // Two overlapping identical TEXTs (distinct handles) must remain lossless in both inspect & query
        "0\nTEXT\n8\n0\n10\n20\n20\n20\n30\n0\n40\n2.5\n1\nDUP_LABEL\n",
        "0\nTEXT\n8\n0\n10\n20\n20\n20\n30\n0\n40\n2.5\n1\nDUP_LABEL\n",
        // Collinear DIMENSION entities (6, 5, 5) must NOT be fabricated into STITCHED_TOKEN "655"
        "0\nDIMENSION\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n10\n31\n0\n70\n32\n1\n6\n13\n0\n23\n0\n33\n0\n14\n6\n24\n0\n34\n0\n",
        "0\nDIMENSION\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n13\n31\n0\n70\n32\n1\n5\n13\n0\n23\n0\n33\n0\n14\n5\n24\n0\n34\n0\n",
        "0\nDIMENSION\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n16\n31\n0\n70\n32\n1\n5\n13\n0\n23\n0\n33\n0\n14\n5\n24\n0\n34\n0\n",
        // Top-level ATTDEF template must NOT pollute physical inspect.texts / query ANY_TEXT
        "0\nATTDEF\n8\n0\n10\n0\n20\n60\n30\n0\n40\n2.5\n1\nTEMPLATE_VAL\n3\nPROMPT\n2\nTMPL_TAG\n70\n0\n",
        // Collinear single-char numeric TEXTs ('7','8','4') stitch into STITCHED_TOKEN "784":
        // counted in stitched_tokens_total and queryable via --type STITCHED_TOKEN, NOT mixed into physical ANY_TEXT
        "0\nTEXT\n8\n0\n10\n40\n20\n40\n30\n0\n40\n3.0\n1\n7\n",
        "0\nTEXT\n8\n0\n10\n42\n20\n40\n30\n0\n40\n3.0\n1\n8\n",
        "0\nTEXT\n8\n0\n10\n44\n20\n40\n30\n0\n40\n3.0\n1\n4\n",
        "0\nENDSEC\n0\nEOF\n",
    );
    std::fs::write(&blk_dxf, dxf_body).unwrap();
    let p_str = blk_dxf.to_string_lossy().to_string();

    let ins = inspect_impl(&p_str, "Model", false).unwrap();
    let any_text_types = ["ANY_TEXT".to_string()];
    let q = crate::scene_ir::query_scene_entities_with_opts(
        &p_str,
        "Model",
        &crate::scene_ir::QueryExecOpts {
            auto_rotate: false,
            filter: crate::scene_ir::SceneQueryFilter {
                etypes: &any_text_types,
                ..Default::default()
            },
            cursor: crate::scene_ir::PageCursor::new(0, 1000),
            ..Default::default()
        },
    )
    .unwrap();

    // Physical texts only: 2 PUMP + 1 MTEXT + 2 DUP_LABEL + 3 single-char TEXT ('7','8','4') = 8
    // (ATTDEF template & synthetic STITCHED_TOKEN excluded from physical texts_total / ANY_TEXT)
    assert_eq!(ins.texts.len(), q.total, "inspect.texts vs query ANY_TEXT total mismatch");
    assert_eq!(q.total, 8);
    assert_eq!(ins.stitched_tokens_total, 1);
    assert!(!ins.texts.iter().any(|t| t.etype == "STITCHED_TOKEN" || t.etype == "ATTDEF"));
    assert!(!q.entities.iter().any(|e| e.etype == "STITCHED_TOKEN" || e.etype == "ATTDEF"));
    // Explicit queries still retrieve derived STITCHED_TOKEN and template ATTDEF
    let st_types = ["STITCHED_TOKEN".to_string()];
    let q_st = crate::scene_ir::query_scene_entities_with_opts(
        &p_str,
        "Model",
        &crate::scene_ir::QueryExecOpts {
            auto_rotate: false,
            filter: crate::scene_ir::SceneQueryFilter {
                etypes: &st_types,
                ..Default::default()
            },
            cursor: crate::scene_ir::PageCursor::new(0, 100),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(q_st.total, 1);
    assert_eq!(q_st.entities[0].text.as_deref(), Some("784"));
    let ad_types = ["ATTDEF".to_string()];
    let q_ad = crate::scene_ir::query_scene_entities_with_opts(
        &p_str,
        "Model",
        &crate::scene_ir::QueryExecOpts {
            auto_rotate: false,
            filter: crate::scene_ir::SceneQueryFilter {
                etypes: &ad_types,
                ..Default::default()
            },
            cursor: crate::scene_ir::PageCursor::new(0, 100),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(q_ad.total, 1);
    assert_eq!(q_ad.entities[0].text.as_deref(), Some("TEMPLATE_VAL"));
    // Multiline MTEXT preserves '\n' identically in inspect and query
    assert!(ins.texts.iter().any(|t| t.text == "LineA\nLineB"));
    assert!(q.entities.iter().any(|e| e.text.as_deref() == Some("LineA\nLineB")));
    // Repeated block instances have distinct insert_handle_path
    let pump_paths: HashSet<_> = q
        .entities
        .iter()
        .filter(|e| e.text.as_deref() == Some("PUMP"))
        .map(|e| e.insert_handle_path.clone())
        .collect();
    assert_eq!(pump_paths.len(), 2, "repeated INSERTs must yield distinct insert_handle_path");
    assert!(pump_paths.iter().all(|p| p.len() == 1 && !p[0].is_empty()));

    // 2. Measure serialization is byte-for-byte deterministic across runs
    let s1 = serde_json::to_string(&stats_impl(&p_str, "Model", false, None, None).unwrap()).unwrap();
    let s2 = serde_json::to_string(&stats_impl(&p_str, "Model", false, None, None).unwrap()).unwrap();
    assert_eq!(s1, s2);

    // 3. Deep block nesting (200 levels) agrees across inspect.bbox, query, and measure (all 64 levels)
    let mut blocks = String::new();
    for i in 0..200usize {
        let next = if i < 199 {
            format!("0\nINSERT\n8\n0\n2\nN{}\n10\n0.1\n20\n0\n30\n0\n", i + 1)
        } else {
            String::new()
        };
        blocks.push_str(&format!(
            "0\nBLOCK\n8\n0\n2\nN{i}\n70\n0\n10\n0\n20\n0\n30\n0\n3\nN{i}\n1\n\n\
             0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n{next}0\nENDBLK\n8\n0\n"
        ));
    }
    let deep_dxf = dir.join("deep200.dxf");
    std::fs::write(
        &deep_dxf,
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n\
             0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n0\nINSERT\n8\n0\n2\nN0\n10\n0\n20\n0\n30\n0\n0\nENDSEC\n0\nEOF\n"
        ),
    )
    .unwrap();
    let dp = deep_dxf.to_string_lossy().to_string();
    let dins = inspect_impl(&dp, "Model", false).unwrap();
    let dq = crate::scene_ir::query_scene_entities_with_opts(
        &dp,
        "Model",
        &crate::scene_ir::QueryExecOpts {
            auto_rotate: false,
            cursor: crate::scene_ir::PageCursor::new(0, 1000),
            ..Default::default()
        },
    )
    .unwrap();
    let dstat = stats_impl(&dp, "Model", false, None, None).unwrap();
    assert_eq!(dq.total, MAX_BLOCK_DEPTH);
    assert!((dstat.total_linear_length - (MAX_BLOCK_DEPTH as f64)).abs() < 1e-3);
    let expected_w = (MAX_BLOCK_DEPTH - 1) as f64 * 0.1 + 1.0; // 6.3 + 1.0 = 7.3
    let bb = dins.bbox.expect("deep bbox");
    assert!(
        (bb.width - expected_w).abs() < 1e-3,
        "inspect.bbox width {} != expected 64-level width {}",
        bb.width,
        expected_w
    );
    assert_eq!(dins.depth_truncated_count, 1);
    assert_eq!(dq.depth_truncated_count, 1);
    assert_eq!(dstat.depth_truncated_count, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_single_text_and_mtext_visual_bbox() {
    let doc = CadDocument::new();
    let blk_bboxes = HashMap::new();

    let mut t = Text::default();
    t.value = "SHX_TITLE_123".to_string();
    t.insertion_point = Vector3::new(100.0, 200.0, 0.0);
    t.height = 10.0;
    t.width_factor = 0.85;
    t.rotation = 0.0;
    let te = EntityType::Text(t.clone());
    let tb = entity_bbox_rotated(&doc, &te, &blk_bboxes, 1.0, 0.0, false).unwrap();
    assert!(tb.2 - tb.0 > 40.0, "expected non-zero text width, got {:?}", tb);
    assert!((tb.3 - tb.1 - 10.0).abs() < 1e-6, "expected height 10, got {:?}", tb);

    // Rotated 90 deg: width becomes Y span, height becomes X span
    t.rotation = std::f64::consts::FRAC_PI_2;
    let te_rot = EntityType::Text(t);
    let tb_rot = entity_bbox_rotated(&doc, &te_rot, &blk_bboxes, 1.0, 0.0, false).unwrap();
    assert!(tb_rot.3 - tb_rot.1 > 40.0, "expected rotated Y span > 40, got {:?}", tb_rot);
    assert!((tb_rot.2 - tb_rot.0 - 10.0).abs() < 1e-6, "expected rotated X span == 10, got {:?}", tb_rot);

    // Single-TEXT smart bbox must not collapse to zero area
    let sb = compute_smart_bbox_rs(&[tb]).unwrap();
    assert!(sb.width > 40.0 && sb.height >= 10.0);

    let mut m = MText::default();
    m.value = "LINE1\\PLINE2".to_string();
    m.insertion_point = Vector3::new(10.0, 20.0, 0.0);
    m.height = 5.0;
    m.rectangle_width = 0.0;
    let me = EntityType::MText(Box::new(m));
    let mb = entity_bbox_rotated(&doc, &me, &blk_bboxes, 1.0, 0.0, false).unwrap();
    assert!(mb.2 - mb.0 > 10.0 && mb.3 - mb.1 >= 5.0, "expected non-zero mtext box, got {:?}", mb);
}

#[test]
fn test_decode_cad_text_with_font_and_mtext_strip() {
    assert_eq!(decode_cad_text_with_font_rs("\u{0082}12", "tssdeng.shx"), "Φ(Ⅰ)12");
    assert_eq!(decode_cad_text_with_font_rs("%%13012", "tssdeng.shx"), "Φ(Ⅰ)12");
    assert_eq!(decode_cad_text_with_font_rs("%%13216", "tssdeng.shx"), "Φ(Ⅲ)16");
    // General GB font without rebar SHX file on disk must NOT silently map to rebar
    assert_eq!(decode_cad_text_with_font_rs("%%13216", "gbenor.shx"), "„16");
    // Windows-1252 default code page decodes %%131 -> 'ƒ', %%132 -> '„', %%233 -> 'é' (zero C1 controls)
    assert_eq!(decode_cad_text_with_font_rs("%%131", "Standard"), "ƒ");
    assert_eq!(decode_cad_text_with_font_rs("E%%13216", "Standard"), "E„16");
    assert_eq!(decode_cad_text_with_font_rs("%%233", "Standard"), "é");
    // Raw C1 control chars on non-rebar fonts are stripped globally
    assert_eq!(decode_cad_text_with_font_rs("\u{0082}12", "arial.ttf"), "12");
    // Multi-byte ANSI_936 preserves literal %%132 and increments undecodable count
    let (s_gbk, undec_gbk, _) = decode_cad_text_with_font_cp_rs("E%%13216", "Standard", "ANSI_936");
    assert_eq!(s_gbk, "E%%13216");
    assert_eq!(undec_gbk, 1);
    assert_eq!(decode_cad_text_rs("%%c25%%p0.1%%d90"), "Ø25±0.1°90");

    let stripped = strip_mtext_formatting(r"{\H0.7x;\W1.2;\T0.5;\Q15;\A1;\S3^ ;LINE1\PLINE2}");
    assert!(stripped.contains("³LINE1\nLINE2"), "got {stripped:?}");
    let col = strip_mtext_formatting(r"COL1\NCOL2 TAIL");
    assert_eq!(col, "COL1\nCOL2 TAIL");
    let dim_x = strip_mtext_formatting(r"ABOVE\XBELOW");
    assert_eq!(dim_x, "ABOVE\nBELOW");
}

#[test]
fn test_mirrored_arc_bbox_no_double_negation() {
    use acadrust::entities::Arc;
    let doc = CadDocument::new();
    let blk_bboxes = HashMap::new();
    let mut a = Arc::default();
    a.center = Vector3::new(100.0, 20.0, 0.0);
    a.radius = 10.0;
    a.start_angle = 0.0;
    a.end_angle = std::f64::consts::PI;
    a.normal = Vector3::new(0.0, 0.0, -1.0);
    let ae = EntityType::Arc(a);
    let bb = entity_bbox_rotated(&doc, &ae, &blk_bboxes, 1.0, 0.0, true).unwrap();
    // With normal.z = -1, center OCS (100, 20) maps to WCS (-100, 20); arc radius 10 spans [-110, -90].
    assert!(bb.0 <= -109.0 && bb.2 >= -91.0 && bb.2 <= -89.0, "unexpected arc bbox: {:?}", bb);
}

#[test]
fn test_dim_override_and_multilingual_title_block() {
    assert_eq!(format_dim_override_text("L=<>mm", 125.0), "L=125mm");
    assert_eq!(format_dim_override_text("Ø<>", 24.5), "Ø24.5");
    assert_eq!(format_dim_override_text("<> (TYP)", 10.0), "10 (TYP)");

    let gt = GridTableItem {
        source: "line_grid",
        table_title: None,
        bbox: [600.0, 0.0, 840.0, 120.0],
        row_count: 7,
        col_count: 2,
        cell_count: 14,
        rows: vec![
            "PROJECT  |  Alpha Substation".to_string(),
            "TITLE  |  General Arrangement".to_string(),
            "DWG NO  |  E-101".to_string(),
            "SCALE  |  1:50".to_string(),
            "DATE  |  2026-12-01".to_string(),
            "REVISION No.  |  A".to_string(),
            "SHEET SIZE  |  A1".to_string(),
        ],
        grid: vec![
            vec!["PROJECT".to_string(), "Alpha Substation".to_string()],
            vec!["TITLE".to_string(), "General Arrangement".to_string()],
            vec!["DWG NO".to_string(), "E-101".to_string()],
            vec!["SCALE".to_string(), "1:50".to_string()],
            vec!["DATE".to_string(), "2026-12-01".to_string()],
            vec!["REVISION No.".to_string(), "A".to_string()],
            vec!["SHEET SIZE".to_string(), "A1".to_string()],
        ],
        cells: Vec::new(),
        handle: None,
        space: None,
        angle_deg: None,
        table_style: None,
    };
    let sheet_bb = BBoxDict::from_bounds(0.0, 0.0, 840.0, 594.0);
    let tb = extract_title_block_rs(&[], &[gt], Some(&sheet_bb)).expect("English title block");
    assert_eq!(tb.drawing_no.as_deref(), Some("E-101"));
    assert_eq!(tb.drawing_title.as_deref(), Some("General Arrangement"));
    assert_eq!(tb.project.as_deref(), Some("Alpha Substation"));
    assert_eq!(tb.scale.as_deref(), Some("1:50"));
    assert_eq!(tb.date.as_deref(), Some("2026-12-01"));
    assert_eq!(tb.source, "grid_table");
    assert_eq!(tb.fields["REVISION"], "A");
    assert_eq!(tb.fields["SIZE"], "A1");
    assert!(!tb.fields.contains_key("SHEET"));
    assert!(!tb.title_block_raw_cells.is_empty());
}

#[test]
fn test_revision_history_header_does_not_promote_a_native_table() {
    let history = NativeTableItem {
        source: "native_table",
        layer: "0".into(),
        table_title: None,
        bbox: [600.0, 0.0, 840.0, 120.0],
        row_count: 2,
        col_count: 3,
        cell_count: 6,
        rows: vec!["REVISION No. | Description | Date".into(), "A | Draft | 31-10-2026".into()],
        grid: vec![
            vec!["REVISION No.".into(), "Description".into(), "Date".into()],
            vec!["A".into(), "Draft".into(), "31-10-2026".into()],
        ],
        cells: vec![],
        handle: None,
        space: None,
    };
    let bb = BBoxDict::from_bounds(0.0, 0.0, 840.0, 594.0);
    assert!(cad_protocol::extract_native_table_title_block(&[history], &[], Some(&bb)).is_none());
}

#[test]
fn test_search_inspect_output_returns_all_table_rows_and_handles() {
    let probe = ProbeInfo {
        version_code: Some("AC1024".to_string()),
        tianzheng_suspected: false,
        tianzheng_markers: Vec::new(),
        file_size_bytes: 128,
        skipped_records: 0,
        recovered_errors: 0,
        preserved_auxiliary_records: None,
        unknown_entities: 0,
        extended_entities: 0,
        diag_count: 0,
        invalid_entities: 0,
        invalid_entity_samples: Vec::new(),
        minsert_clamped_count: 0,
        dxf_has_geodata_marker: false,
        ..Default::default()
    };
    let out = InspectOutput {
        ok: true,
        doc_id: None,
        probe,
        active_layout: "Model".to_string(),
        raw_layout: "Model".to_string(),
        layout_selection_reason: "tilemode_1_model".to_string(),
        ucs_deg: 0.0,
        visible_entities: 5,
        bbox: Some(BBoxDict::from_bounds(0.0, 0.0, 500.0, 500.0)),
        sheet_bbox: Some(BBoxDict::from_bounds(0.0, 0.0, 500.0, 500.0)),
        extents_bbox: Some(BBoxDict::from_bounds(0.0, 0.0, 500.0, 500.0)),
        bbox_outliers_excluded: 0,
        excluded_outlier_clusters: 0,
        layouts: Vec::new(),
        rich_other_layouts: Vec::new(),
        other_layouts: Vec::new(),
        entity_types: BTreeMap::new(),
        layers_counts: BTreeMap::new(),
        aci_counts: BTreeMap::new(),
        linetype_counts: BTreeMap::new(),
        texts: vec![TextItem {
            x: 10.0,
            y: 20.0,
            cx: 10.0,
            cy: 20.0,
            text: "M10 BOLT".to_string(),
            etype: "TEXT".to_string(),
            layer: "A-DETAIL".to_string(),
            aci: 7,
            rgb: None,
            height: 3.0,
            handle: Some("1A".to_string()),
            visual_bbox: None,
        }],
        text_rows: Vec::new(),
        vertical_labels: Vec::new(),
        callout_clusters: Vec::new(),
        dims: vec![DimItem {
            x: 50.0,
            y: 60.0,
            shown: "M10 x 40".to_string(),
            override_txt: String::new(),
            measured_cad: Some(40.0),
            layer: "A-DIM".to_string(),
            aci: 3,
            handle: Some("2B".to_string()),
            ..Default::default()
        }],
        native_tables: vec![NativeTableItem {
            source: "ACAD_TABLE",
            layer: "A-SCHED".to_string(),
            table_title: Some("FASTENER SCHEDULE".to_string()),
            bbox: [100.0, 100.0, 200.0, 200.0],
            row_count: 3,
            col_count: 2,
            cell_count: 6,
            rows: vec![
                "ITEM | SPEC".to_string(),
                "B1 | M10 HEX".to_string(),
                "B2 | M10 SOCKET".to_string(),
            ],
            grid: Vec::new(),
            cells: Vec::new(),
            handle: Some("3C".to_string()),
            space: Some("Model".to_string()),
        }],
        grid_tables: vec![GridTableItem {
            source: "line_grid",
            table_title: Some("PIPE SCHEDULE".to_string()),
            bbox: [220.0, 100.0, 320.0, 200.0],
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec!["P1 | M10 FLANGE".to_string(), "P2 | M10 GASKET".to_string()],
            grid: Vec::new(),
            cells: Vec::new(),
            handle: Some("4D".to_string()),
            space: Some("Model".to_string()),
            angle_deg: None,
            table_style: None,
        }],
        grid_tables_total: 1,
        grid_tables_truncated: false,
        grid_tables_skipped_reason: None,
        design_notes: vec![DesignNoteBlock {
            header: "NOTES".to_string(),
            bbox: [350.0, 100.0, 450.0, 200.0],
            line_count: 2,
            lines: vec![
                "1. Use M10 stainless fasteners.".to_string(),
                "2. Torque M10 bolts to 45 Nm.".to_string(),
            ],
            text: String::new(),
            space: Some("Model".to_string()),
        }],
        title_block: None,
        xrefs: Vec::new(),
        has_3d: BTreeMap::new(),
        needs_oda_fallback: false,
        oda_fallback_reason: None,
        degraded: false,
        degraded_reasons: Vec::new(),
        degraded_hints: Vec::new(),
        calibrated_scale: None,
        warning_counts: BTreeMap::new(),
        warning_samples: BTreeMap::new(),
        entity_rows: Vec::new(),
        entity_rows_total: 0,
        geodata: None,
        diagonal_headers: Vec::new(),
        stitched_tables: Vec::new(),
        ole_tables: Vec::new(),
        xref_status: Vec::new(),
        missing_shx_fonts: Vec::new(),
        rebar_font_inferred_by_name: false,
        undecodable_percent_codes: 0,
        unit_mismatch_warning: None,
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        stitched_tokens_total: 0,
        occluded_entities_count: 0,
        paper_layouts_summary: Vec::new(),
        dynamic_fields: Vec::new(),
        layout_rot_rad: 0.0,
        layout_canon_bbox: None,
        layout_canon_grid_bboxes: Vec::new(),
        layout_canon_note_bboxes: Vec::new(),
        layout_canon_tb_bbox: None,
    };

    let full = search_inspect_output(&out, "M10", false, 100).unwrap();
    // 1 TEXT + 1 DIM + 2 NATIVE_TABLE rows + 2 GRID_TABLE rows + 2 DESIGN_NOTE lines = 8
    assert_eq!(full.hit_count, 8);
    assert_eq!(full.returned_hits, 8);
    assert!(!full.truncated);
    assert_eq!(full.hits[0].handle.as_deref(), Some("1A"));
    assert_eq!(full.hits[1].handle.as_deref(), Some("2B"));
    assert_eq!(full.hits[2].handle.as_deref(), Some("3C"));
    assert_eq!(full.hits[4].handle.as_deref(), Some("4D"));

    let capped = search_inspect_output(&out, "M10", false, 3).unwrap();
    assert_eq!(capped.hit_count, 8);
    assert_eq!(capped.returned_hits, 3);
    assert!(capped.truncated);
    assert_eq!(capped.hits.len(), 3);
}

#[test]
fn test_sparse_sheet_and_outer_border_grid_table_filtering() {
    use acadrust::entities::Line;

    // 1. Sparse sheet: clipped smart_bbox matches only the corner title block while raw lines span 841x594
    let mut doc = CadDocument::new();
    // Outer sheet border [0..841, 0..594]
    for (x0, y0, x1, y1) in [
        (0.0, 0.0, 841.0, 0.0),
        (841.0, 0.0, 841.0, 594.0),
        (841.0, 594.0, 0.0, 594.0),
        (0.0, 594.0, 0.0, 0.0),
    ] {
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .unwrap();
    }
    // Dense title block in bottom-right [720..841, 0..210] (3 cols x 4 rows)
    for &y in &[0.0, 50.0, 100.0, 150.0, 210.0] {
        doc.add_entity(EntityType::Line(Line::from_coords(720.0, y, 0.0, 841.0, y, 0.0)))
            .unwrap();
    }
    for &x in &[720.0, 760.0, 800.0, 841.0] {
        doc.add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 210.0, 0.0)))
            .unwrap();
    }
    let mk_t = |x: f64, y: f64, text: &str| TextItem {
        x,
        y,
        cx: x,
        cy: y,
        text: text.to_string(),
        etype: "TEXT".to_string(),
        layer: "0".to_string(),
        aci: 7,
        rgb: None,
        height: 3.0,
        handle: None,
        visual_bbox: None,
    };
    let texts = vec![
        mk_t(740.0, 180.0, "NO."),
        mk_t(780.0, 180.0, "TITLE"),
        mk_t(820.0, 180.0, "DATE"),
        mk_t(740.0, 125.0, "DWG NO"),
        mk_t(780.0, 125.0, "ISO-01"),
        mk_t(740.0, 25.0, "SCALE"),
        mk_t(780.0, 25.0, "1:100"),
    ];

    let layer_states = build_layer_states(&doc);
    let (_, _, ents, _) = resolve_active_layout(&doc, "Model", &layer_states).unwrap();
    // Simulate compute_smart_bbox_rs clipping to the title block region [720..841, 0..210]
    let clipped_smart_bbox = BBoxDict::from_bounds(720.0, 0.0, 841.0, 210.0);
    let (tables, _, _, _) = extract_grid_tables_rs(
        &doc,
        &ents,
        &layer_states,
        &texts,
        &[],
        Some(&clipped_smart_bbox),
        false,
        1.0,
        0.0,
    );
    assert_eq!(tables.len(), 1, "clipped sparse-sheet title block must NOT be discarded");
    assert!(tables[0].bbox[0] >= 719.0 && tables[0].bbox[2] <= 842.0);
    assert!(tables[0].bbox[3] <= 211.0, "outer sheet border must still be stripped");

    let tb = extract_title_block_rs(&texts, &tables, Some(&clipped_smart_bbox))
        .expect("title block extracted even when smart_bbox clipped to title block");
    assert_eq!(tb.drawing_no.as_deref(), Some("ISO-01"));
    assert_eq!(tb.scale.as_deref(), Some("1:100"));

    // 2. Standalone schedule spanning 100% of sheet with NO outer border must be kept
    let mut solo_doc = CadDocument::new();
    for &y in &[0.0, 25.0, 50.0, 75.0, 100.0] {
        solo_doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 300.0, y, 0.0)))
            .unwrap();
    }
    for &x in &[0.0, 100.0, 200.0, 300.0] {
        solo_doc
            .add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 100.0, 0.0)))
            .unwrap();
    }
    let solo_texts = vec![
        mk_t(50.0, 88.0, "ITEM"),
        mk_t(150.0, 88.0, "SPEC"),
        mk_t(50.0, 62.0, "P1"),
        mk_t(150.0, 62.0, "DN100"),
        mk_t(50.0, 37.0, "P2"),
    ];
    let solo_ls = build_layer_states(&solo_doc);
    let (_, _, solo_ents, _) = resolve_active_layout(&solo_doc, "Model", &solo_ls).unwrap();
    let solo_bb = BBoxDict::from_bounds(0.0, 0.0, 300.0, 100.0);
    let (solo_tables, _, _, _) = extract_grid_tables_rs(
        &solo_doc,
        &solo_ents,
        &solo_ls,
        &solo_texts,
        &[],
        Some(&solo_bb),
        false,
        1.0,
        0.0,
    );
    assert_eq!(solo_tables.len(), 1, "standalone 100%-sheet schedule must be kept");
}

#[test]
fn test_doc_cache_byte_budget_lru_eviction() {
    let make_entry = |name: &str, est_bytes: usize| -> DocCacheEntry {
        let probe = ProbeInfo {
            version_code: None,
            tianzheng_suspected: false,
            tianzheng_markers: Vec::new(),
            file_size_bytes: 100,
            skipped_records: 0,
            recovered_errors: 0,
            preserved_auxiliary_records: None,
            unknown_entities: 0,
            extended_entities: 0,
            diag_count: 0,
            invalid_entities: 0,
            invalid_entity_samples: Vec::new(),
            minsert_clamped_count: 0,
            dxf_has_geodata_marker: false,
            ..Default::default()
        };
        DocCacheEntry {
            canon_path: name.to_string(),
            raw_path: name.to_string(),
            version: crate::cache_version::FileVersion::sample(42),
            pdf_scope: crate::pdf_ingest::PdfLoadScope::AllPages,
            est_bytes,
            cached: Arc::new(CachedCadDoc {
                doc: Arc::new(CadDocument::new()),
                probe,
                decode_ctx: decode_ctx::DocDecodeCtx::default_western(),
                layer_states: Arc::new(std::collections::HashMap::new()),
                _mem_lease: Arc::new(crate::memory_budget::Lease::zero()),
            }),
        }
    };

    let budget = 100;
    let mut cache = DocLruCache::new();
    assert!(cache.insert_with_budget(make_entry("a", 40), budget).is_empty());
    assert!(cache.insert_with_budget(make_entry("b", 40), budget).is_empty());
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.total_bytes(), 80);

    // Inserting 40 bytes exceeds 100-byte budget -> evicts oldest ("a")
    let evicted = cache.insert_with_budget(make_entry("c", 40), budget);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].canon_path, "a");
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.total_bytes(), 80);

    // Single mega entry exceeding budget (150 > 100) must NOT reside in the global cache
    let evicted_mega = cache.insert_with_budget(make_entry("mega", 150), budget);
    assert_eq!(evicted_mega.len(), 1);
    assert_eq!(evicted_mega[0].canon_path, "mega");
    assert_eq!(cache.entries.len(), 2);
    assert!(cache.total_bytes() <= budget);

    // L1 stat hit, L2 CAS utime immunity (matching full hash), and L2 content-change invalidation
    let version = crate::cache_version::FileVersion::sample;
    let all_pages = crate::pdf_ingest::PdfLoadScope::AllPages;
    assert!(cache.get_matching("b", "b", version(42), all_pages).is_some());
    assert!(cache.get_matching("b", "b", version(43), all_pages).is_none());

    // Zero budget disables caching and drains existing entries
    let evicted_zero = cache.insert_with_budget(make_entry("z", 10), 0);
    assert_eq!(evicted_zero.iter().map(|e| e.raw_path.as_str()).collect::<Vec<_>>(), ["c", "b", "z"]);
    assert!(cache.entries.is_empty());

    let mut alias = make_entry("old", 20);
    alias.raw_path = "link".into();
    cache.insert_with_budget(alias, budget);
    cache.insert_with_budget(make_entry("target", 30), budget);
    let mut moved = make_entry("target", 40);
    moved.raw_path = "link".into();
    let discarded = cache.insert_with_budget(moved, budget);
    assert_eq!(discarded.len(), 2);
    assert_eq!(cache.total_bytes(), 40);
    assert!(cache.get_matching("link", "old", version(42), all_pages).is_none());
    assert!(cache.get_matching("target", "target", version(42), all_pages).is_none());
    assert!(cache.get_matching("link", "target", version(42), all_pages).is_some());
    assert_eq!(cache.clear().len(), 1);
    assert_eq!(cache.generation, 1);

    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        assert!(cache.insert_with_budget(make_entry(name, 1), budget).is_empty());
    }
    assert!(cache.get_matching("a", "a", version(42), all_pages).is_some());
    let discarded = cache.insert_with_budget(make_entry("i", 1), budget);
    assert_eq!(discarded.len(), 1);
    assert_eq!(discarded[0].raw_path, "b");
}

#[test]
fn test_generic_callout_clusters_tight_stack_leader_bar_and_exclusions() {
    let mk = |x: f64, y: f64, cx: f64, cy: f64, h: f64, etype: &str, layer: &str, text: &str| TextItem {
        x,
        y,
        cx,
        cy,
        text: text.to_string(),
        etype: etype.to_string(),
        layer: layer.to_string(),
        aci: 7,
        rgb: None,
        height: h,
        handle: None,
        visual_bbox: None,
    };
    let texts = vec![
        // 1. Direct tight stack (dy = 1.58 * h) across two layers
        mk(100.0, 200.0, 110.0, 201.25, 2.5, "TEXT", "0", "7#Unit"),
        mk(100.3, 196.05, 110.0, 197.30, 2.5, "TEXT", "ANNO", "(630KVA)"),
        // 2. Leader-bar stack (dy = 2.68 * h) with MULTILEADER + TEXT
        mk(400.0, 200.0, 385.0, 200.0, 10.0, "MULTILEADER", "0", "10#Unit"),
        mk(365.0, 173.2, 385.0, 173.2, 10.0, "TEXT", "ANNO", "1000kVA"),
        // 3. Unbarred wide legend pair (dy = 2.25 * h) -> must NOT merge
        mk(700.0, 200.0, 720.0, 200.0, 10.0, "TEXT", "LEGEND", "Legend Item A"),
        mk(700.0, 177.5, 720.0, 177.5, 10.0, "TEXT", "LEGEND", "Legend Item B"),
        // 4. Long vertical unbarred list (5 rows at dy = 1.4 * h) -> must NOT merge
        mk(900.0, 200.0, 910.0, 200.0, 5.0, "TEXT", "LIST", "Row 01"),
        mk(900.0, 193.0, 910.0, 193.0, 5.0, "TEXT", "LIST", "Row 02"),
        mk(900.0, 186.0, 910.0, 186.0, 5.0, "TEXT", "LIST", "Row 03"),
        mk(900.0, 179.0, 910.0, 179.0, 5.0, "TEXT", "LIST", "Row 04"),
        mk(900.0, 172.0, 910.0, 172.0, 5.0, "TEXT", "LIST", "Row 05"),
        // 5. Inside excluded table bbox -> must NOT merge
        mk(10.0, 20.0, 20.0, 20.0, 3.0, "TEXT", "TBL", "Cell Top"),
        mk(10.0, 15.5, 20.0, 15.5, 3.0, "TEXT", "TBL", "Cell Bot"),
    ];
    let tables = vec![NativeTableItem {
        source: "ACAD_TABLE",
        layer: "TBL".to_string(),
        table_title: None,
        bbox: [0.0, 0.0, 60.0, 40.0],
        row_count: 2,
        col_count: 1,
        cell_count: 2,
        rows: vec!["Cell Top".to_string(), "Cell Bot".to_string()],
        grid: vec![],
        cells: vec![],
        handle: None,
        space: None,
    }];
    let clusters = extract_callout_clusters_from_parts(&texts, &[], &tables, &[], None, &[]);
    assert_eq!(clusters.len(), 2, "expected exactly 2 valid callout clusters, got {:?}", clusters.iter().map(|c| &c.text).collect::<Vec<_>>());
    assert!(clusters.iter().any(|c| c.text == "7#Unit (630KVA)" && !c.has_leader_bar && c.layers.len() == 2));
    assert!(clusters.iter().any(|c| c.text == "10#Unit 1000kVA" && c.has_leader_bar));
}

#[test]
fn test_gb_title_block_rejects_sheet_count_and_detects_unit_mismatch() {
    let w = detect_unit_mismatch_from_texts(
        4,
        ["说明：1、图中高程以m计，其余尺寸均以cm计。"],
    )
    .expect("should detect cm vs mm mismatch");
    assert_eq!(w.header_insunits, 4);
    assert_eq!(w.declared_unit, "centimeters");
    assert!((w.area_ratio_vs_header - 100.0).abs() < 1e-6);
    assert!(detect_unit_mismatch_from_texts(5, ["图中尺寸均以cm计"]).is_none());

    // Unlabeled title block must return drawing_title = None while exposing complete 2D grid
    let gt = GridTableItem {
        source: "line_grid",
        bbox: [200.0, 0.0, 420.0, 60.0],
        table_title: None,
        row_count: 3,
        col_count: 3,
        cell_count: 9,
        rows: vec![
            "制图  |  张三  |  低速轴".to_string(),
            "比例  |  1:1  |  45钢".to_string(),
            "日期  |  2024.05  |  共   张     第   张".to_string(),
        ],
        grid: vec![
            vec!["制图".into(), "张三".into(), "低速轴".into()],
            vec!["比例".into(), "1:1".into(), "45钢".into()],
            vec!["日期".into(), "2024.05".into(), "共   张     第   张".into()],
        ],
        cells: vec![],
        handle: None,
        space: None,
        angle_deg: None,
        table_style: None,
    };
    let bb = BBoxDict::from_bounds(0.0, 0.0, 420.0, 297.0);
    let tb = extract_title_block_rs(&[], &[gt], Some(&bb)).expect("title block");
    assert!(tb.drawing_title.is_none(), "unlabeled cell must not guess drawing_title: {:?}", tb.drawing_title);
    assert_eq!(tb.grid.len(), 3);
    assert_eq!(tb.grid[0][2], "低速轴");

    // Adversarial Case 1: English 2-row unlabeled title block -> drawing_title == None + grid retained
    let en_unlabeled = GridTableItem {
        source: "line_grid",
        bbox: [600.0, 0.0, 840.0, 80.0],
        table_title: None,
        row_count: 2,
        col_count: 2,
        cell_count: 4,
        rows: vec![
            "ACME HYDROPOWER STATION  |  REV A".to_string(),
            "GENERAL ARRANGEMENT PLAN  |  SHEET 1 OF 2".to_string(),
        ],
        grid: vec![
            vec!["ACME HYDROPOWER STATION".into(), "REV A".into()],
            vec!["GENERAL ARRANGEMENT PLAN".into(), "SHEET 1 OF 2".into()],
        ],
        cells: vec![],
        handle: None,
        space: None,
        angle_deg: None,
        table_style: None,
    };
    let bb2 = BBoxDict::from_bounds(0.0, 0.0, 840.0, 594.0);
    let tb2 = extract_title_block_rs(&[], &[en_unlabeled], Some(&bb2)).expect("english unlabeled");
    assert!(tb2.drawing_title.is_none());
    assert_eq!(tb2.grid.len(), 2);
    assert_eq!(tb2.grid[1][0], "GENERAL ARRANGEMENT PLAN");
}

#[test]
fn test_rotated_35deg_sparse_frame_not_clipped_by_smart_bbox() {
    use acadrust::entities::{Line, Text};
    use acadrust::types::Vector3;
    let mut doc = CadDocument::new();
    let theta = 35.0_f64.to_radians();
    let (ct, st) = (theta.cos(), theta.sin());
    let rot = |x: f64, y: f64| -> (f64, f64) { (x * ct - y * st, x * st + y * ct) };

    // Wide title-block sheet [0..1000, 0..700] with geometry dense only on right edge [780..980]
    // rotated 35 deg and evaluated with auto_rotate=false (--no-rotate)
    let corners = [rot(0.0, 0.0), rot(1000.0, 0.0), rot(1000.0, 700.0), rot(0.0, 700.0)];
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        doc.add_entity(EntityType::Line(Line::from_coords(a.0, a.1, 0.0, b.0, b.1, 0.0)))
            .unwrap();
    }
    // 15 dense cells at right bottom corner
    for k in 0..15 {
        let (x0, y0) = rot(800.0, (k as f64) * 12.0);
        let (x1, y1) = rot(980.0, (k as f64) * 12.0);
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .unwrap();
        let (tx, ty) = rot(820.0, (k as f64) * 12.0 + 3.0);
        doc.add_entity(EntityType::Text(
            Text::with_value(format!("ROW-{k}"), Vector3::new(tx, ty, 0.0)).with_height(4.0),
        ))
        .unwrap();
    }

    let probe = ProbeInfo::default();
    let out = inspect_doc_rs("rotated_tb_35.dxf", &doc, probe, "Model", false).expect("inspect");
    let bb = out.bbox.expect("bbox");
    let exp_xmin = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let exp_xmax = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let exp_ymin = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let exp_ymax = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    assert!(
        bb.xmin <= exp_xmin + 1.0 && bb.xmax >= exp_xmax - 1.0 && bb.ymin <= exp_ymin + 1.0 && bb.ymax >= exp_ymax - 1.0,
        "rotated 35deg border was clipped! got={bb:?} expected=[{exp_xmin}, {exp_ymin}, {exp_xmax}, {exp_ymax}]"
    );
}

#[test]
fn test_collinear_elevation_stitching_and_row_column_gap_split() {
    let mk = |x: f64, y: f64, h: f64, layer: &str, text: &str| TextItem {
        x,
        y,
        cx: x,
        cy: y,
        text: text.to_string(),
        etype: "TEXT".to_string(),
        layer: layer.to_string(),
        aci: 7,
        rgb: None,
        height: h,
        handle: None,
        visual_bbox: None,
    };
    // Horizontal fragmented elevation '421.00' + 45-degree rotated '784.000'
    let mut texts = vec![
        mk(100.0, 50.0, 2.5, "ELEV", "4"),
        mk(102.0, 50.0, 2.5, "ELEV", "2"),
        mk(104.0, 50.0, 2.5, "ELEV", "1"),
        mk(105.8, 50.0, 2.5, "ELEV", "."),
        mk(107.6, 50.0, 2.5, "ELEV", "0"),
        mk(109.6, 50.0, 2.5, "ELEV", "0"),
    ];
    let step = 2.0 * std::f64::consts::FRAC_1_SQRT_2;
    for (idx, ch) in ["7", "8", "4", ".", "0", "0", "0"].iter().enumerate() {
        let d = idx as f64 * step;
        texts.push(mk(300.0 + d, 200.0 + d, 2.5, "ELEV_ROT", ch));
    }
    stitch_collinear_numeric_tokens(&mut texts);
    assert!(texts.iter().any(|t| t.text == "421.00"), "missing 421.00 in {:?}", texts.iter().map(|t| &t.text).collect::<Vec<_>>());
    assert!(texts.iter().any(|t| t.text == "784.000"), "missing 784.000 in {:?}", texts.iter().map(|t| &t.text).collect::<Vec<_>>());

    // Horizontal column-gap split in build_text_rows_rs (same Y, 200 units apart at height 2.5 -> gap 200 > col_break_gap)
    let row_items = vec![
        mk(10.0, 100.0, 2.5, "0", "LeftCol"),
        mk(250.0, 100.0, 2.5, "0", "RightCol"),
    ];
    let rows = build_text_rows_rs(&row_items);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].line, "LeftCol");
    assert_eq!(rows[1].line, "RightCol");
}

#[test]
fn test_tarch_dxf_probe_and_conservation_identities_a_b_c() {
    let tmp_dir = std::env::temp_dir().join(format!("cadpeek_conserve_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    // 1. Minimal DXF containing a TCH_WALL unknown entity -> probe must flag tianzheng_suspected
    let tarch_dxf_path = tmp_dir.join("tarch_probe.dxf");
    let tarch_dxf = "\
0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n\
0\nTCH_WALL\n8\nWALL\n10\n0.0\n20\n0.0\n11\n100.0\n21\n100.0\n\
0\nENDSEC\n0\nEOF\n";
    std::fs::write(&tarch_dxf_path, tarch_dxf).unwrap();
    let (_tz_doc, tz_probe) = load_cad_doc(&tarch_dxf_path).expect("load tarch dxf");
    assert!(
        tz_probe.tianzheng_suspected || tz_probe.skipped_records >= 1,
        "TCH_WALL must be flagged or counted: {:?}",
        (tz_probe.tianzheng_suspected, tz_probe.unknown_entities, tz_probe.skipped_records)
    );

    // 2. Multi-block + overlapping nested polyline DXF for Conservation Identities A, B, C:
    // - Outer closed LWPOLYLINE [0..100, 0..80] (area = 8000)
    // - Inner nested LWPOLYLINE [20..40, 20..40] (area = 400): NonZero union deduplicates overlap -> 8000 (not 8400!)
    // - INSERT of UNIT_SQ ([0..10, 0..10], area=100) scaled (sx=2, sy=3) at (120, 10) -> [120..140, 10..40] (net area = 600)
    // Total union/net area across all pipelines = 8600.0; exact bbox = [0, 0, 140, 80]
    let cons_dxf_path = tmp_dir.join("conserve_multi.dxf");
    let cons_dxf = "\
0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\nUNIT_SQ\n70\n0\n10\n0.0\n20\n0.0\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n0.0\n20\n0.0\n10\n10.0\n20\n0.0\n10\n10.0\n20\n10.0\n10\n0.0\n20\n10.0\n\
0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n0.0\n20\n0.0\n10\n100.0\n20\n0.0\n10\n100.0\n20\n80.0\n10\n0.0\n20\n80.0\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n20.0\n20\n20.0\n10\n20.0\n20\n40.0\n10\n40.0\n20\n40.0\n10\n40.0\n20\n20.0\n\
0\nINSERT\n8\n0\n2\nUNIT_SQ\n10\n120.0\n20\n10.0\n41\n2.0\n42\n3.0\n\
0\nENDSEC\n0\nEOF\n";
    std::fs::write(&cons_dxf_path, cons_dxf).unwrap();
    let cons_str = cons_dxf_path.to_str().unwrap();

    let (cons_doc, cons_probe) = load_cad_doc(&cons_dxf_path).expect("load cons_dxf");
    let ins = inspect_doc_rs(cons_str, &cons_doc, cons_probe, "Model", false)
        .expect("inspect_doc_rs");
    let ib = ins.bbox.as_ref().expect("inspect bbox");

    let jpg_out = tmp_dir.join("out.jpg");
    let pdf_out = tmp_dir.join("out.pdf");
    let ren = crate::render::render_file_impl(
        cons_str,
        jpg_out.to_str().unwrap(),
        "Model",
        false,
        "light",
        None,
        400,
        100,
        None,
    )
    .expect("render_file_impl");
    let pdf = crate::pdf_export::export_pdf_impl(
        cons_str,
        pdf_out.to_str().unwrap(),
        "Model",
        false,
        "light",
        None,
        None,
        None,
        false,
    )
    .expect("export_pdf_impl");

    // Identity A: inspect.bbox == render.bbox == pdf.bbox
    let ib_arr = [ib.xmin, ib.ymin, ib.xmax, ib.ymax];
    for i in 0..4 {
        assert!((ib_arr[i] - ren.bbox[i]).abs() <= 1e-3, "render bbox mismatch at {i}: {:?} vs {:?}", ib_arr, ren.bbox);
        assert!((ib_arr[i] - pdf.pages[0].bbox[i]).abs() <= 1e-3, "pdf bbox mismatch at {i}: {:?} vs {:?}", ib_arr, pdf.pages[0].bbox);
    }

    // Identity B: query with exact bbox returns all flattened polylines
    let q = crate::scene_ir::query_scene_entities_rs(
        cons_str,
        "Model",
        &crate::scene_ir::SceneQueryFilter {
            bbox: Some(ib_arr),
            ..Default::default()
        },
        false,
        100,
    )
    .expect("query_scene_entities_rs");
    assert_eq!(q.total, 3, "expected 3 expanded polylines in full bbox");

    // Identity C (v11 D2 Even-Odd hole subtraction):
    // Outer [0..100,0..80] (8000) minus inner hole [20..40,20..40] (400) + external [120..140,10..40] (600)
    // => net = 8200.0, gross = 8600.0 across all 3 pipelines (measure == loops == audit)
    let st = stats_impl(cons_str, "Model", false, None, None).expect("stats_impl");
    let lp = crate::scene_ir::extract_closed_loops_with_opts(
        cons_str,
        "Model",
        &crate::scene_ir::LoopExtractOpts {
            auto_rotate: false,
            limit: 100,
            ..Default::default()
        },
    )
    .expect("extract_closed_loops_with_opts");
    let aud = crate::topology::audit_doc_filtered(&cons_doc, "Model", false, None, None, &[])
        .expect("audit_doc_filtered");
    assert!((st.total_closed_area.unwrap() - 8200.0).abs() < 1e-3, "stats area={:?}", st.total_closed_area);
    assert!((st.total_net_area.unwrap() - 8200.0).abs() < 1e-3, "stats net_area={:?}", st.total_net_area);
    assert!((st.total_gross_area.unwrap() - 8600.0).abs() < 1e-3, "stats gross_area={:?}", st.total_gross_area);
    assert!((lp.total_net_area.unwrap() - 8200.0).abs() < 1e-3, "loops net_area={:?}", lp.total_net_area);
    assert!((lp.total_gross_area.unwrap() - 8600.0).abs() < 1e-3, "loops gross_area={:?}", lp.total_gross_area);
    assert!((aud.total_net_area_cad.unwrap() - 8200.0).abs() < 1e-3, "audit net_area={:?}", aud.total_net_area_cad);
    assert!((aud.total_gross_area_cad.unwrap() - 8600.0).abs() < 1e-3, "audit gross_area={:?}", aud.total_gross_area_cad);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_dim_anchors_dimlfac_and_bound_targets() {
    use acadrust::entities::{Dimension, DimensionLinear, Line, LwPolyline, LwVertex};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;
    use acadrust::xdata::{ExtendedDataRecord, XDataValue};

    let mut doc = CadDocument::new();
    let mut ds = DimStyle::new("MY_5X".to_string());
    ds.dimlfac = 5.0;
    let _ = doc.dim_styles.add(ds);

    // Two distinct boundary layers measured at defpoint1=(100,200) and defpoint2=(945,200)
    let mut poly_outer = LwPolyline::new();
    poly_outer.common.layer = "EXCAV_OUTER".to_string();
    poly_outer.vertices = vec![
        LwVertex::from_coords(100.0, 0.0),
        LwVertex::from_coords(100.0, 400.0),
    ];
    let outer_h = doc.add_entity(EntityType::LwPolyline(poly_outer)).unwrap();

    let mut line_center = Line::from_coords(945.0, 0.0, 0.0, 945.0, 400.0, 0.0);
    line_center.common.layer = "CENTERLINE".to_string();
    let center_h = doc.add_entity(EntityType::Line(line_center)).unwrap();

    let mut dim = DimensionLinear::horizontal(
        Vector3::new(100.0, 200.0, 0.0),
        Vector3::new(945.0, 200.0, 0.0),
    );
    dim.definition_point = Vector3::new(945.0, 260.0, 0.0);
    dim.base.text_middle_point = Vector3::new(522.5, 270.0, 0.0);
    dim.base.style_name = "MY_5X".to_string();
    // Also verify XDATA DSTYLE 144 per-entity override takes precedence over DimStyle
    let mut rec = ExtendedDataRecord::new("ACAD");
    rec.add_value(XDataValue::String("DSTYLE".to_string()));
    rec.add_value(XDataValue::ControlString("{".to_string()));
    rec.add_value(XDataValue::Integer16(144));
    rec.add_value(XDataValue::Real(2.5));
    rec.add_value(XDataValue::ControlString("}".to_string()));
    dim.base.common.extended_data.add_record(rec);
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();

    let probe = ProbeInfo::default();
    let out = inspect_doc_rs("synthetic_dims.dxf", &doc, probe, "Model", false).expect("inspect");
    assert_eq!(out.dims.len(), 1);
    let d = &out.dims[0];
    assert_eq!(d.dim_type.as_deref(), Some("linear"));
    assert_eq!(d.defpoint1, Some([100.0, 200.0]));
    assert_eq!(d.defpoint2, Some([945.0, 200.0]));
    assert_eq!(d.dim_line_point, Some([945.0, 260.0]));
    assert_eq!(d.direction, Some([1.0, 0.0]));
    assert_eq!(d.angle_deg, Some(0.0));
    assert_eq!(d.dimlfac, Some(2.5));
    let outer_hex = format!("{:X}", outer_h.value());
    let center_hex = format!("{:X}", center_h.value());
    assert!(
        d.bound_targets.iter().any(|t| t.anchor == "defpoint1" && t.handle == outer_hex && t.layer == "EXCAV_OUTER"),
        "missing defpoint1 target: {:?}",
        d.bound_targets.iter().map(|t| (&t.handle, &t.layer, t.anchor, t.match_kind)).collect::<Vec<_>>()
    );
    assert!(
        d.bound_targets.iter().any(|t| t.anchor == "defpoint2" && t.handle == center_hex && t.layer == "CENTERLINE"),
        "missing defpoint2 target: {:?}",
        d.bound_targets.iter().map(|t| (&t.handle, &t.layer, t.anchor, t.match_kind)).collect::<Vec<_>>()
    );
}

#[test]
fn test_dynamic_block_name_recovery_acad_field_and_rotated_grid_table() {
    use acadrust::entities::{Insert, Line, Text};
    use acadrust::objects::{Dictionary, Field, XRecord};
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;
    use acadrust::DxfWriter;

    let mut doc = CadDocument::new();

    // 1. Dynamic block definition "Door_Single" referenced by anonymous block "*U12" via
    // INSERT's extension dictionary -> AcDbBlockRepresentation -> block_representations
    let mut dyn_def = BlockRecord::new("Door_Single");
    let dyn_def_h = doc.allocate_handle();
    dyn_def.handle = dyn_def_h;
    doc.block_records.add(dyn_def).unwrap();

    let mut anon_br = BlockRecord::new("*U12");
    let anon_h = doc.allocate_handle();
    anon_br.handle = anon_h;
    doc.block_records.add(anon_br).unwrap();
    let door_line = Line::from_coords(0.0, 0.0, 0.0, 900.0, 0.0, 0.0);
    let dl_h = doc.add_entity(EntityType::Line(door_line)).unwrap();
    doc.block_records
        .get_mut("*U12")
        .unwrap()
        .entity_handles
        .push(dl_h);

    let mut ins = Insert::new("*U12", Vector3::new(1000.0, 1000.0, 0.0));
    let xdict_h = doc.allocate_handle();
    let rep_h = doc.allocate_handle();
    ins.common.xdictionary_handle = Some(xdict_h);
    let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();

    let mut xdict = Dictionary::default();
    xdict.handle = xdict_h;
    xdict.owner = ins_h;
    xdict.entries.push(("AcDbBlockRepresentation".to_string(), rep_h));
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

    let mut xrec = XRecord::default();
    xrec.handle = rep_h;
    xrec.owner = xdict_h;
    doc.objects.insert(rep_h, ObjectType::XRecord(xrec));
    doc.block_representations.insert(rep_h, dyn_def_h);

    // 2. ACAD_FIELD object in doc.objects
    let mut fld = Field::default();
    fld.handle = doc.allocate_handle();
    fld.code = "%<\\AcObjProp Object(%<\\_ObjId 42>%).Area>%".to_string();
    fld.evaluator_id = "AcObjProp".to_string();
    fld.format = "%lu2%pr2".to_string();
    fld.value_string = "36.50".to_string();
    fld.referenced_objects.push(dyn_def_h);
    doc.objects
        .insert(fld.handle, ObjectType::Field(Box::new(fld)));

    // Verify direct dynamic-block name recovery + field extraction on in-memory CadDocument
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
    assert_eq!(scene.block_instances.len(), 1);
    assert_eq!(scene.block_instances[0].block_name, "Door_Single");
    assert_eq!(scene.block_instances[0].raw_block_name, "*U12");
    assert!(scene.block_instances[0].is_dynamic_block);
    let insts = crate::scene_ir::list_block_instances_in_scene(&scene, Some("*U12"), None, None, 0);
    assert_eq!(insts.instances.len(), 1);
    assert_eq!(insts.instances[0].block_name, "Door_Single");
    let fields = collect_dynamic_fields_rs(&doc);
    assert!(
        fields
            .iter()
            .any(|f| f.value == "36.50" && f.evaluator_id == "AcObjProp" && f.referenced_handles.len() == 1),
        "missing dynamic_fields: {:?}",
        fields
    );

    // 3. 2x2 grid table rotated by 22.5 degrees (no orthogonal segments at 0 deg) via DXF roundtrip
    let theta = 22.5_f64.to_radians();
    let (ct, st) = (theta.cos(), theta.sin());
    let rot_pt = |lx: f64, ly: f64| -> (f64, f64) {
        (5000.0 + lx * ct - ly * st, 2000.0 + lx * st + ly * ct)
    };
    for y in [0.0_f64, 50.0, 100.0] {
        let (x0, y0) = rot_pt(0.0, y);
        let (x1, y1) = rot_pt(200.0, y);
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .unwrap();
    }
    for x in [0.0_f64, 100.0, 200.0] {
        let (x0, y0) = rot_pt(x, 0.0);
        let (x1, y1) = rot_pt(x, 100.0);
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .unwrap();
    }
    for (txt, lx, ly) in [
        ("ITEM", 50.0, 75.0),
        ("QTY", 150.0, 75.0),
        ("BOLT", 50.0, 25.0),
        ("24", 150.0, 25.0),
    ] {
        let (tx, ty) = rot_pt(lx, ly);
        doc.add_entity(EntityType::Text(
            Text::with_value(txt.to_string(), Vector3::new(tx, ty, 0.0)).with_height(8.0),
        ))
        .unwrap();
    }

    let dir = std::env::temp_dir().join(format!("cadpeek_v10_s3_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let p = dir.join("dyn_field_rot.dxf");
    DxfWriter::new(&doc).write_to_file(&p).unwrap();

    let out = inspect_impl(p.to_str().unwrap(), "Model", false).expect("inspect");
    assert!(
        out.grid_tables
            .iter()
            .any(|t| t.row_count == 2
                && t.col_count == 2
                && t.rows.iter().any(|r| r.contains("BOLT") && r.contains("24"))
                && t.angle_deg.is_some_and(|a| (a - 22.5).abs() < 0.5)),
        "missing 22.5-deg rotated grid_table: {:?}",
        out.grid_tables
            .iter()
            .map(|t| (&t.rows, t.angle_deg))
            .collect::<Vec<_>>()
    );

    let st_out = stats_impl(p.to_str().unwrap(), "Model", false, None, None).expect("stats");
    assert!(st_out.by_block.iter().any(|b| b.count == 1 && b.dynamic_count == 1));

    // Explicit --unit m & --scale 20 unit/scale differential test on 2m x 2m structure
    let dir2 = std::env::temp_dir().join(format!("cadpeek_v10_unit_scale_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir2);
    let up = dir2.join("small_2x2m.dxf");
    let mut udoc = CadDocument::new();
    udoc.header.insertion_units = 4; // header mistakenly left as mm
    let mut pl = acadrust::entities::LwPolyline::new();
    pl.is_closed = true;
    pl.vertices = vec![
        acadrust::entities::LwVertex::from_coords(0.0, 0.0),
        acadrust::entities::LwVertex::from_coords(2.0, 0.0),
        acadrust::entities::LwVertex::from_coords(2.0, 2.0),
        acadrust::entities::LwVertex::from_coords(0.0, 2.0),
    ];
    udoc.add_entity(EntityType::LwPolyline(pl)).unwrap();
    DxfWriter::new(&udoc).write_to_file(&up).unwrap();

    let auto_st = stats_impl_with_measure_opts(up.to_str().unwrap(), "Model", false, None, None, None, None).unwrap();
    let m_st = stats_impl_with_measure_opts(up.to_str().unwrap(), "Model", false, None, None, Some("m"), None).unwrap();
    let sc_st = stats_impl_with_measure_opts(up.to_str().unwrap(), "Model", false, None, None, Some("m"), Some(20.0)).unwrap();
    assert!((auto_st.total_net_area_m2.unwrap_or(0.0) - 0.0).abs() < 1e-6);
    assert!((m_st.total_net_area_m2.unwrap_or(0.0) - 4.0).abs() < 1e-3);
    assert!((sc_st.total_net_area.unwrap() - 1600.0).abs() < 1e-3);
    assert!((sc_st.total_net_area_m2.unwrap_or(0.0) - 1600.0).abs() < 1e-3);

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn test_oracle_fixes_hatch_acis_nested_ocs_proxy_and_text_bbox() {
    use acadrust::entities::{
        BoundaryEdge, BoundaryPath, CircularArcEdge, EntityCommon, ExtendedEntity,
        ExtendedEntityData, Hatch, Insert, Line, LwPolyline, LwVertex, ProxyEntityData, Region,
        Solid3D, Text,
    };
    use acadrust::objects::ProxyPayload;
    use acadrust::tables::BlockRecord;
    use acadrust::types::{Vector2, Vector3};

    // 1. Partial circular arc HATCH with huge radius must NOT inflate to full circle
    let mut h = Hatch::new();
    let mut path = BoundaryPath::new();
    path.edges.push(BoundaryEdge::CircularArc(CircularArcEdge {
        center: Vector2::new(-50_000.0, 100.0),
        radius: 50_100.0,
        start_angle: -0.001,
        end_angle: 0.001,
        counter_clockwise: true,
    }));
    h.paths.push(path);
    let h_bb = entity_raw_bbox_2d(&EntityType::Hatch(Box::new(h))).expect("hatch bbox");
    assert!(
        h_bb.0 > 50.0 && h_bb.2 < 150.0 && h_bb.1 > 40.0 && h_bb.3 < 160.0,
        "partial circular arc hatch inflated to full circle: {h_bb:?}"
    );

    // 2. Empty-wire Solid3D & Region must return None (never (0,0,0,0) sentinel)
    assert!(entity_raw_bbox_2d(&EntityType::Solid3D(Solid3D::new())).is_none());
    assert!(entity_raw_bbox_2d(&EntityType::Region(Region::new())).is_none());

    // 3. Recursive compute_block_bboxes on nested INSERT + empty-wire REGION inside block
    let mut doc = CadDocument::new();
    let child_br = BlockRecord::new("CHILD_OFFSET");
    let _ = doc.block_records.add(child_br);
    let h_line = doc
        .add_entity(EntityType::Line(Line::from_coords(
            100_000.0, 500.0, 0.0, 100_050.0, 520.0, 0.0,
        )))
        .unwrap();
    let h_reg = doc.add_entity(EntityType::Region(Region::new())).unwrap();
    if let Some(br) = doc.block_records.get_mut("CHILD_OFFSET") {
        br.entity_handles.push(h_line);
        br.entity_handles.push(h_reg);
    }
    let mut parent_br = BlockRecord::new("PARENT_WRAP");
    parent_br.base_point = Vector3::ZERO;
    let _ = doc.block_records.add(parent_br);
    let nested_ins = Insert::new("CHILD_OFFSET", Vector3::new(-99_900.0, -400.0, 0.0));
    let h_ins = doc.add_entity(EntityType::Insert(nested_ins)).unwrap();
    if let Some(br) = doc.block_records.get_mut("PARENT_WRAP") {
        br.entity_handles.push(h_ins);
    }

    let ls = build_layer_states(&doc);
    let blk_bb = compute_block_bboxes(&doc, &ls);
    let pbb = blk_bb.get("PARENT_WRAP").copied().expect("parent block bbox");
    assert!(
        (pbb.0 - 100.0).abs() < 1e-3 && (pbb.2 - 150.0).abs() < 1e-3,
        "nested insert / empty region polluted block bbox: {pbb:?}"
    );

    // 4. 3D vertical LWPOLYLINE Arbitrary Axis OCS -> WCS
    let mut vpl = LwPolyline::new();
    vpl.normal = Vector3::new(-0.819686779574583, -0.5728119965491724, 0.0);
    vpl.elevation = -2_241_911.525783664;
    vpl.vertices = vec![
        LwVertex::from_coords(-2_313_954.130805902, 2132.0),
        LwVertex::from_coords(-2_314_022.830805901, 2132.0),
    ];
    let vbb = entity_raw_bbox_2d(&EntityType::LwPolyline(vpl)).expect("3d ocs lwpoly bbox");
    assert!(
        vbb.0 > 512_000.0 && vbb.2 < 512_300.0 && vbb.1 > 3_180_800.0 && vbb.3 < 3_181_100.0,
        "3D vertical LWPOLYLINE OCS->WCS wrong: {vbb:?}"
    );

    // 5. AcGi proxy text fallback + unextracted proxy warning + sheet_bbox/extents_bbox + TEXT non-zero bbox
    let dir = std::env::temp_dir().join(format!("cadpeek_oracle_fixes_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let mut tdoc = CadDocument::new();
    // Dense main cluster (10 lines in [100..200, 100..200]) + 1 tiny far outlier at (50000, 50000)
    for i in 0..10 {
        let y = 100.0 + (i as f64) * 10.0;
        tdoc.add_entity(EntityType::Line(Line::from_coords(
            100.0, y, 0.0, 200.0, y, 0.0,
        )))
        .unwrap();
    }
    tdoc.add_entity(EntityType::Line(Line::from_coords(
        50_000.0, 50_000.0, 0.0, 50_000.1, 50_000.1, 0.0,
    )))
    .unwrap();
    let mut tx = Text::new();
    tx.value = "Pump Station A1".to_string();
    tx.insertion_point = Vector3::new(110.0, 150.0, 0.0);
    tx.height = 5.0;
    tx.width_factor = 1.0;
    tdoc.add_entity(EntityType::Text(tx)).unwrap();

    // Build an AcGi UnicodeText (rec_type 36) proxy payload
    let mut stream = Vec::new();
    let mut rec = Vec::new();
    // pos (120, 160, 0)
    for v in [120.0_f64, 160.0, 0.0] {
        rec.extend_from_slice(&v.to_le_bytes());
    }
    // normal + direction (48 bytes)
    rec.extend_from_slice(&[0u8; 48]);
    // height at offset 72
    rec.extend_from_slice(&4.0_f64.to_le_bytes());
    // pad to offset 96 (16 bytes)
    rec.extend_from_slice(&[0u8; 16]);
    for u in "JTP1.6 Winch".encode_utf16() {
        rec.extend_from_slice(&u.to_le_bytes());
    }
    rec.extend_from_slice(&[0u8, 0u8]);
    while rec.len() % 4 != 0 {
        rec.push(0);
    }
    let rec_size = (8 + rec.len()) as u32;
    let total_size = 8 + rec_size;
    stream.extend_from_slice(&total_size.to_le_bytes());
    stream.extend_from_slice(&1u32.to_le_bytes());
    stream.extend_from_slice(&rec_size.to_le_bytes());
    stream.extend_from_slice(&36u32.to_le_bytes());
    stream.extend_from_slice(&rec);

    let proxy_good = EntityType::Extended(Box::new(ExtendedEntity {
        common: EntityCommon::new(),
        data: ExtendedEntityData::Proxy(ProxyEntityData {
            proxy_id: 498,
            class_id: 500,
            dxf_subclass: "AcDbMLeader".to_string(),
            version: 0,
            dwg_version: 21,
            maintenance_version: 0,
            from_dxf: false,
            graphics: ProxyPayload::from_bytes(&stream),
            payload: ProxyPayload::default(),
            text_payload: ProxyPayload::default(),
            object_ids: Vec::new(),
            dxf_data: Vec::new(),
        }),
    }));
    let proxy_empty = EntityType::Extended(Box::new(ExtendedEntity {
        common: EntityCommon::new(),
        data: ExtendedEntityData::Proxy(ProxyEntityData {
            proxy_id: 498,
            class_id: 501,
            dxf_subclass: "AcDbOpaqueCustom".to_string(),
            version: 0,
            dwg_version: 21,
            maintenance_version: 0,
            from_dxf: false,
            graphics: ProxyPayload::default(),
            payload: ProxyPayload::default(),
            text_payload: ProxyPayload::default(),
            object_ids: Vec::new(),
            dxf_data: Vec::new(),
        }),
    }));
    tdoc.add_entity(proxy_good).unwrap();
    tdoc.add_entity(proxy_empty).unwrap();

    let p_dwg = dir.join("oracle_fixes.dwg");
    acadrust::DwgWriter::write_to_file(&p_dwg, &tdoc).unwrap();

    let ins = inspect_impl(p_dwg.to_str().unwrap(), "Model", false).expect("inspect dwg");
    assert!(
        ins.texts.iter().any(|t| t.text.contains("JTP1.6 Winch")),
        "inspect missed AcGi proxy text: {:?}",
        ins.texts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    assert_eq!(ins.warning_counts.get("ACAD_PROXY_FALLBACK").copied(), Some(1));
    assert_eq!(ins.warning_counts.get("ACAD_PROXY_UNEXTRACTED").copied(), Some(1));
    assert!(ins.needs_oda_fallback, "unextracted proxy must trigger needs_oda_fallback");
    assert_eq!(ins.bbox_outliers_excluded, 1);
    let sb = ins.sheet_bbox.as_ref().unwrap();
    let eb = ins.extents_bbox.as_ref().unwrap();
    assert!(sb.xmax < 300.0 && eb.xmax > 49_000.0, "sheet={sb:?}, extents={eb:?}");

    let any_text_types = ["ANY_TEXT".to_string()];
    let q = scene_ir::query_scene_entities_rs(
        p_dwg.to_str().unwrap(),
        "Model",
        &scene_ir::SceneQueryFilter {
            etypes: &any_text_types,
            ..Default::default()
        },
        false,
        100,
    )
    .expect("query ANY_TEXT");
    assert!(q.entities.iter().any(|e| e.text.as_deref() == Some("JTP1.6 Winch")));
    let pump = q
        .entities
        .iter()
        .find(|e| e.text.as_deref() == Some("Pump Station A1"))
        .expect("pump text in query");
    assert!(
        (pump.bbox[2] - pump.bbox[0]) > 10.0 && (pump.bbox[3] - pump.bbox[1]) >= 4.0,
        "TEXT bbox in query must have real width and height, got {:?}",
        pump.bbox
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_phase2_clip_missing_glyphs_bad_coords_cycles_and_preflight() {
    let dir = std::env::temp_dir().join(format!("cadpeek_phase2_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);

    // 2.1: Exact f64 Liang-Barsky clipping preserves slope 0.3 at far = 1e7
    let clipped = render::clip_segment_f64((0.0, 0.0), (1e7, 3e6), [-10.0, -10.0, 110.0, 110.0])
        .expect("clipped segment");
    let dx = clipped.1.0 - clipped.0.0;
    let dy = clipped.1.1 - clipped.0.1;
    assert!(dx > 100.0 && ((dy / dx) - 0.3).abs() < 1e-9, "clipped={clipped:?}");

    // 2.2: Missing-glyph report when rendering CJK text with Latin-only font
    let latin_font = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    if Path::new(latin_font).is_file() {
        let cjk_dxf = dir.join("cjk_missing.dxf");
        let cjk_body = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n",
            "0\nTEXT\n8\n0\n10\n10\n20\n10\n30\n0\n40\n5\n1\n总平面布置图\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        fs::write(&cjk_dxf, cjk_body).unwrap();
        let jpg_p = dir.join("cjk_missing.jpg");
        let pdf_p = dir.join("cjk_missing.pdf");
        let ro = render::render_file_impl(
            cjk_dxf.to_str().unwrap(),
            jpg_p.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            400,
            100,
            Some(latin_font),
        )
        .expect("render jpg");
        let mg_jpg = ro.missing_glyphs.expect("jpg must report missing CJK glyphs");
        assert_eq!(mg_jpg.count, 6);
        assert_eq!(mg_jpg.unique_chars, 6);

        let po = pdf_export::export_pdf_impl(
            cjk_dxf.to_str().unwrap(),
            pdf_p.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            Some(latin_font),
            None,
            false,
        )
        .expect("render pdf");
        let mg_pdf = po.missing_glyphs.expect("pdf must report missing CJK glyphs");
        assert_eq!(mg_pdf.count, 6);
    }

    // 2.3: Bad coords (1e308, NaN) + giant_text_height=1e9
    let bad_dxf = dir.join("bad_coords.dxf");
    let bad_body = concat!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
        "0\nSECTION\n2\nENTITIES\n",
        "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n",
        "0\nLINE\n8\n0\n10\n100\n20\n0\n30\n0\n11\n100\n21\n50\n31\n0\n",
        "0\nLINE\n8\n0\n10\n1e308\n20\n0\n30\n0\n11\n-1e308\n21\n10\n31\n0\n",
        "0\nLINE\n8\n0\n10\nnan\n20\n0\n30\n0\n11\n10\n21\n10\n31\n0\n",
        "0\nTEXT\n8\n0\n10\n0\n20\n0\n30\n0\n40\n1e9\n1\nHUGE\n",
        "0\nENDSEC\n0\nEOF\n",
    );
    fs::write(&bad_dxf, bad_body).unwrap();
    let ins = inspect_impl(bad_dxf.to_str().unwrap(), "Model", false).expect("inspect bad");
    assert_eq!(ins.probe.invalid_entities, 2);
    assert_eq!(ins.warning_counts.get("invalid_coordinates").copied(), Some(2));
    assert_eq!(ins.bbox_outliers_excluded, 1);
    let sb = ins.sheet_bbox.as_ref().unwrap();
    assert!(sb.xmax <= 101.0 && sb.ymax <= 51.0, "sheet_bbox inflated: {sb:?}");
    let st = stats_impl(bad_dxf.to_str().unwrap(), "Model", false, None, None)
        .expect("stats bad");
    assert!((st.total_linear_length - 150.0).abs() < 1e-3, "len={}", st.total_linear_length);

    // 2.4: Mutual recursion cycle_refs_count >= 1
    let cyc_dxf = dir.join("mutual_cycle.dxf");
    let cyc_body = concat!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
        "0\nSECTION\n2\nBLOCKS\n",
        "0\nBLOCK\n8\n0\n2\nA\n70\n0\n10\n0\n20\n0\n30\n0\n3\nA\n1\n\n",
        "0\nINSERT\n8\n0\n2\nB\n10\n1\n20\n0\n30\n0\n0\nENDBLK\n8\n0\n",
        "0\nBLOCK\n8\n0\n2\nB\n70\n0\n10\n0\n20\n0\n30\n0\n3\nB\n1\n\n",
        "0\nINSERT\n8\n0\n2\nA\n10\n0\n20\n1\n30\n0\n0\nENDBLK\n8\n0\n",
        "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
        "0\nINSERT\n8\n0\n2\nA\n10\n0\n20\n0\n30\n0\n",
        "0\nENDSEC\n0\nEOF\n",
    );
    fs::write(&cyc_dxf, cyc_body).unwrap();
    let cins = inspect_impl(cyc_dxf.to_str().unwrap(), "Model", false).expect("inspect cycle");
    assert!(cins.cycle_refs_count >= 1);
    assert_eq!(cins.warning_counts.get("block_cycle_refs").copied(), Some(cins.cycle_refs_count));
    let cq = scene_ir::query_scene_entities_rs(
        cyc_dxf.to_str().unwrap(),
        "Model",
        &scene_ir::SceneQueryFilter::default(),
        false,
        50,
    )
    .expect("query cycle");
    assert!(cq.cycle_refs_count >= 1);
    let cs = stats_impl(cyc_dxf.to_str().unwrap(), "Model", false, None, None)
        .expect("stats cycle");
    assert!(cs.cycle_refs_count >= 1);

    // 2.5: Pre-flight guards against negative LTYPE 73, DXF count bomb, OLE bomb
    let neg73 = dir.join("neg73.dxf");
    fs::write(
        &neg73,
        "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLTYPE\n0\nLTYPE\n2\nBAD\n73\n-5\n0\nENDTAB\n0\nENDSEC\n0\nEOF\n",
    )
    .unwrap();
    let e1 = load_cad_doc(&neg73).err().expect("neg73 must fail cleanly");
    assert!(e1.contains("DxfReadError"), "err={e1}");

    let cnt_bomb = dir.join("cnt_bomb.dxf");
    fs::write(
        &cnt_bomb,
        "0\nSECTION\n2\nOBJECTS\n0\nACDBASSOCNETWORK\n90\n500000000\n0\nENDSEC\n0\nEOF\n",
    )
    .unwrap();
    let e2 = load_cad_doc(&cnt_bomb).err().expect("count bomb must fail");
    assert!(e2.contains("ResourceLimitExceeded"), "err={e2}");

    let ole_bomb = dir.join("ole_bomb.dxf");
    fs::write(
        &ole_bomb,
        "0\nSECTION\n2\nENTITIES\n0\nOLE2FRAME\n8\n0\n90\n500000000\n0\nENDSEC\n0\nEOF\n",
    )
    .unwrap();
    let e3 = load_cad_doc(&ole_bomb).err().expect("ole bomb must fail");
    assert!(e3.contains("ResourceLimitExceeded"), "err={e3}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_phase3_semantics_v11() {
    use acadrust::entities::{
        AttributeDefinition, Dimension, DimensionLinear, Ellipse, EntityType, LwPolyline,
        LwVertex,
    };
    use acadrust::types::{DxfVersion, Vector3};
    use acadrust::{CadDocument, DxfWriter};
    use std::fs;

    let dir = std::env::temp_dir().join(format!("cadpeek_p3_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 3.1: Partial ELLIPSE arc bbox matches SceneIR query union (not acadrust full-radius box)
    {
        let extents_and_query = |p: &std::path::Path| {
            let ins = inspect_impl(p.to_str().unwrap(), "Model", false).expect("inspect p31");
            let q = scene_ir::query_scene_entities_rs(
                p.to_str().unwrap(),
                "Model",
                &scene_ir::SceneQueryFilter::default(),
                false,
                100,
            )
            .expect("query p31");
            (ins.extents_bbox.expect("extents_bbox"), q.entities)
        };
        let close = |eb: &BBoxDict, qb: [f64; 4]| {
            (eb.xmin - qb[0]).abs() < 0.05
                && (eb.ymin - qb[1]).abs() < 0.05
                && (eb.xmax - qb[2]).abs() < 0.05
                && (eb.ymax - qb[3]).abs() < 0.05
        };

        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        let mut el = Ellipse::new();
        el.center = Vector3::new(100.0, 100.0, 0.0);
        el.major_axis = Vector3::new(40.0, 0.0, 0.0);
        el.minor_axis_ratio = 0.5;
        // Small arc near bottom (t in [4.5, 4.9], y around 80)
        el.start_parameter = 4.5;
        el.end_parameter = 4.9;
        doc.add_entity(EntityType::Ellipse(el)).unwrap();
        // An invisible standalone ATTDEF draws nothing, so it must not pollute extents.
        let mut hidden = AttributeDefinition::new(
            "HIDDEN_TAG".to_string(),
            "PROMPT".to_string(),
            "SHOULD_NOT_POLLUTE".to_string(),
        );
        hidden.insertion_point = Vector3::new(-5000.0, -5000.0, 0.0);
        hidden.height = 5.0;
        hidden.flags.invisible = true;
        doc.add_entity(EntityType::AttributeDefinition(hidden)).unwrap();
        let p = dir.join("p31_ellipse.dxf");
        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let (eb, ents) = extents_and_query(p.as_path());
        let ents: Vec<_> = ents
            .iter()
            .filter(|e| !matches!(e.etype.as_str(), "STITCHED_TOKEN" | "RAY" | "XLINE"))
            .collect();
        assert_eq!(ents.len(), 1, "hidden ATTDEF must not reach query: {ents:?}");
        assert_eq!(ents[0].etype, "ELLIPSE");
        let qb = ents[0].bbox;
        assert!(close(&eb, qb), "3.1 partial ellipse mismatch: extents={eb:?} vs query={qb:?}");
        assert!(eb.ymax < 90.0, "partial ellipse must not expand to center+major_r (140): {eb:?}");

        // A visible standalone ATTDEF draws its value, so extents must grow exactly as query does.
        let mut shown = AttributeDefinition::new(
            "STANDALONE_TAG".to_string(),
            "PROMPT".to_string(),
            "VISIBLE_DEFAULT".to_string(),
        );
        shown.insertion_point = Vector3::new(5000.0, 5000.0, 0.0);
        shown.height = 5.0;
        doc.add_entity(EntityType::AttributeDefinition(shown)).unwrap();
        let p = dir.join("p31_ellipse_attdef.dxf");
        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let (eb, ents) = extents_and_query(p.as_path());
        let attdef = ents
            .iter()
            .find(|e| e.etype == "ATTDEF")
            .unwrap_or_else(|| panic!("standalone ATTDEF missing from query: {ents:?}"));
        assert_eq!(attdef.text.as_deref(), Some("VISIBLE_DEFAULT"));
        let ab = attdef.bbox;
        assert!(ab[0] >= 5000.0 && ab[2] > ab[0] && ab[3] > ab[1], "bad ATTDEF box: {ab:?}");
        let union = [qb[0].min(ab[0]), qb[1].min(ab[1]), qb[2].max(ab[2]), qb[3].max(ab[3])];
        assert!(
            close(&eb, union),
            "3.1 standalone ATTDEF extents mismatch: extents={eb:?} vs query union={union:?}"
        );
    }

    // 3.2: Even-Odd hole + island subtraction & duplicate-contour non-cancellation across measure/loops/audit
    {
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| -> LwPolyline {
            let mut p = LwPolyline::new();
            p.is_closed = true;
            for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                p.vertices.push(LwVertex::from_coords(x, y));
            }
            p
        };
        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        // Outer 100x100 (10000), duplicated to ensure no self-cancellation
        doc.add_entity(EntityType::LwPolyline(rect(0.0, 0.0, 100.0, 100.0))).unwrap();
        doc.add_entity(EntityType::LwPolyline(rect(0.0, 0.0, 100.0, 100.0))).unwrap();
        // Hole 60x60 (-3600)
        doc.add_entity(EntityType::LwPolyline(rect(20.0, 20.0, 80.0, 80.0))).unwrap();
        // Island 20x20 (+400) -> net = 6800, gross = 10000
        doc.add_entity(EntityType::LwPolyline(rect(40.0, 40.0, 60.0, 60.0))).unwrap();
        let p = dir.join("p32_evenodd.dxf");
        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let st = stats_impl(p.to_str().unwrap(), "Model", false, None, None).expect("stats p32");
        let lp = scene_ir::extract_closed_loops_rs(
            p.to_str().unwrap(),
            "Model",
            &[],
            None,
            0.0,
            false,
            50,
        )
        .expect("loops p32");
        let au = topology::audit_impl(p.to_str().unwrap(), "Model", false).expect("audit p32");
        assert!((st.total_net_area.unwrap() - 6800.0).abs() < 1e-2, "net={:?}", st.total_net_area);
        assert!((st.total_gross_area.unwrap() - 10000.0).abs() < 1e-2, "gross={:?}", st.total_gross_area);
        assert!((lp.total_net_area.unwrap() - 6800.0).abs() < 1e-2);
        assert!((lp.total_gross_area.unwrap() - 10000.0).abs() < 1e-2);
        assert!((au.total_net_area_cad.unwrap() - 6800.0).abs() < 1e-2);
        assert!((au.total_gross_area_cad.unwrap() - 10000.0).abs() < 1e-2);
    }

    // 3.3: Bilingual titleblock domain helpers + end-to-end structural title candidate
    #[cfg(feature = "domain-packs")]
    {
        assert!(domains::titleblock::is_titleblock_label("DRAWN BY"));
        assert!(domains::titleblock::is_titleblock_label("校核"));
        assert!(domains::titleblock::is_explicit_title_label("DRAWING TITLE"));
        assert!(domains::titleblock::is_titleblock_boilerplate("SHEET 1 OF 3"));
        assert!(domains::titleblock::is_titleblock_boilerplate("PROJECT NAME AND ADDRESS"));
        assert!(!domains::titleblock::is_titleblock_boilerplate("PIER 4 PILE CAP REINFORCEMENT"));

        // Minimal ASME-style grid title block in bottom-right of 841x594 frame
        let mut dxf = String::from(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
        );
        // Outer frame
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 841.0, 0.0),
            (841.0, 0.0, 841.0, 594.0),
            (841.0, 594.0, 0.0, 594.0),
            (0.0, 594.0, 0.0, 0.0),
            // Title block horizontal grid lines (x: 641..841, y: 0..100)
            (641.0, 0.0, 841.0, 0.0),
            (641.0, 25.0, 841.0, 25.0),
            (641.0, 50.0, 841.0, 50.0),
            (641.0, 75.0, 841.0, 75.0),
            (641.0, 100.0, 841.0, 100.0),
            // Vertical grid lines
            (641.0, 0.0, 641.0, 100.0),
            (700.0, 0.0, 700.0, 50.0),
            (841.0, 0.0, 841.0, 100.0),
        ] {
            dxf.push_str(&format!(
                "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
            ));
        }
        for (x, y, h, s) in [
            (650.0, 84.0, 4.5, "ACME STRUCTURAL CONSULTING CO."),
            (650.0, 58.0, 8.0, "PIER 4 PILE CAP REINFORCEMENT"),
            (650.0, 34.0, 3.5, "DRAWN"),
            (710.0, 34.0, 3.5, "J. DOE"),
            (650.0, 10.0, 3.5, "SCALE"),
            (710.0, 10.0, 3.5, "1:50"),
        ] {
            dxf.push_str(&format!(
                "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n1\n{s}\n"
            ));
        }
        dxf.push_str("0\nENDSEC\n0\nEOF\n");
        let p = dir.join("p33_asme.dxf");
        fs::write(&p, dxf).unwrap();
        let ins = inspect_impl(p.to_str().unwrap(), "Model", false).expect("inspect p33");
        let tb = ins.title_block.expect("title_block detected");
        assert!(tb.drawing_title.is_none(), "no explicit TITLE label -> drawing_title stays null");
        let cand = tb.drawing_title_candidate.expect("drawing_title_candidate present");
        assert_eq!(cand.text, "PIER 4 PILE CAP REINFORCEMENT");
    }

    // 3.4: resolve_area_m2_calibration safety & unit_mismatch_warning suppression
    {
        let warn_cm_vs_mm =
            detect_unit_mismatch_from_texts(4, ["图中尺寸单位均以cm计"]).expect("raw warn");
        // Zero dims -> m2 = None, no spurious "$INSUNITS m2 mismatch" warning
        let (m0, src0, rsn0, emit0) =
            resolve_area_m2_calibration(None, None, 4, Some(0.001), Some(&warn_cm_vs_mm), None);
        assert!(m0.is_none());
        assert_eq!(src0, "uncalibrated");
        assert_eq!(rsn0.as_deref(), Some("no_calibrating_dimensions"));
        assert!(!emit0);

        // Consistent dims + note -> calibrated_dims_and_note, no warning
        let good_cal = CalibratedScale {
            value: 1.0,
            n_dims: 5,
            spread: 0.005,
            confidence: "high",
        };
        let (m1, src1, rsn1, emit1) = resolve_area_m2_calibration(
            None,
            None,
            4,
            Some(0.001),
            Some(&warn_cm_vs_mm),
            Some(&good_cal),
        );
        assert!((m1.unwrap() - 0.01).abs() < 1e-9);
        assert_eq!(src1, "note");
        assert!(rsn1.is_none());
        assert!(!emit1);

        // Ambiguous DIMLFAC=1000 on meter drawing without independent evidence -> MUST return None
        let ambig_cal = CalibratedScale {
            value: 1000.0,
            n_dims: 3,
            spread: 0.0,
            confidence: "medium",
        };
        let (ma, srca, rsna, _) = resolve_area_m2_calibration(
            None,
            None,
            6,
            Some(1.0),
            None,
            Some(&ambig_cal),
        );
        assert!(ma.is_none(), "ambiguous DIMLFAC=1000 must not produce 1e8 m2");
        assert_eq!(srca, "uncalibrated");
        assert_eq!(rsna.as_deref(), Some("dimlfac_scale_or_unit_ambiguous"));

        // Non-unit-conversion DIMLFAC=0.2 (5x enlarged detail) on mm drawing -> local scale 0.0002 m/cad
        let detail_cal = CalibratedScale {
            value: 0.2,
            n_dims: 3,
            spread: 0.0,
            confidence: "medium",
        };
        let (md, srcd, rsnd, _) = resolve_area_m2_calibration(
            None,
            None,
            4,
            Some(0.001),
            None,
            Some(&detail_cal),
        );
        assert!((md.unwrap() - 0.0002).abs() < 1e-9);
        assert_eq!(srcd, "insunits×dimlfac_local");
        assert!(rsnd.is_none());

        // High-spread dims (>10%) + conflicting note/$INSUNITS -> m2 = None AND emit warning
        let bad_cal = CalibratedScale {
            value: 1.0,
            n_dims: 6,
            spread: 0.45,
            confidence: "low",
        };
        let (m2, src2, rsn2, emit2) = resolve_area_m2_calibration(
            None,
            None,
            4,
            Some(0.001),
            Some(&warn_cm_vs_mm),
            Some(&bad_cal),
        );
        assert!(m2.is_none());
        assert_eq!(src2, "uncalibrated");
        assert!(rsn2
            .as_deref()
            .unwrap_or("")
            .starts_with("dim_scale_spread_gt_10pct"));
        assert!(emit2);

        // End-to-end DXF with linear dimension verifying calibrated_scale
        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        doc.header.insertion_units = 4; // millimeters
        let mut lp = LwPolyline::new();
        lp.is_closed = true;
        for (x, y) in [(0.0, 0.0), (1000.0, 0.0), (1000.0, 1000.0), (0.0, 1000.0)] {
            lp.vertices.push(LwVertex::from_coords(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        let mut dim = DimensionLinear::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1000.0, 0.0, 0.0),
        );
        dim.base.definition_point = Vector3::new(1000.0, -100.0, 0.0);
        dim.base.text_middle_point = Vector3::new(500.0, -100.0, 0.0);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();
        let p = dir.join("p34_cal.dxf");
        DxfWriter::new(&doc).write_to_file(&p).unwrap();
        let st = stats_impl(p.to_str().unwrap(), "Model", false, None, None).expect("stats p34");
        assert_eq!(st.scale_source, "insunits");
        assert!((st.total_net_area_m2.unwrap() - 1.0).abs() < 1e-3);
    }

    // 3.5: degraded + deprecated needs_oda_fallback preserved + budget pruning + retrieval_hints
    {
        let mut big_texts = Vec::new();
        for i in 0..120 {
            big_texts.push(serde_json::json!({
                "x": i as f64, "y": 10.0, "text": format!("SAMPLE_TEXT_ENTRY_{i:04}_PADDING_PAYLOAD"),
                "type": "TEXT", "layer": "0", "aci": 7, "height": 3.0
            }));
        }
        let mut val = serde_json::json!({
            "ok": true,
            "active_layout": "Model",
            "title_block": {"drawing_title": "TEST SHEET", "grid": []},
            "texts": big_texts,
            "texts_total": 120,
            "texts_truncated": false,
            "dims": [],
            "dims_total": 0,
            "dims_truncated": false,
            "degraded": false,
            "needs_oda_fallback": false,
        });
        let before = serde_json::to_string(&val).unwrap().len();
        apply_inspect_token_budget(val.as_object_mut().unwrap(), 400, "sample.dwg");
        let after = serde_json::to_string(&val).unwrap().len();
        assert!(after < before, "budget must shrink payload: before={before} after={after}");
        assert!(after <= 400 * 4 + 512, "after={after}");
        assert_eq!(val["title_block"]["drawing_title"], "TEST SHEET");
        assert!(val["budget_pruned"].as_array().map(|a| !a.is_empty()).unwrap_or(false));
        assert!(val["retrieval_hints"].as_object().map(|o| !o.is_empty()).unwrap_or(false));
        // Default fields keep backward compatibility
        assert!(val.get("needs_oda_fallback").is_some());
        assert!(val.get("degraded").is_some());
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_phase4_anti_overfitting_and_generalization() {
    use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, LineEdge};
    use acadrust::entities::{EntityType, Hatch};
    use acadrust::types::Vector2;
    use std::fs;

    let dir = std::env::temp_dir().join(format!("cadpeek_p4_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 4.1a: MTEXT soft-wrap CR/LF vs explicit \P
    assert_eq!(strip_mtext_formatting("分块长\r\n度在施工时"), "分块长\n度在施工时");
    assert_eq!(strip_mtext_formatting("hello\r\nworld"), "hello\nworld");
    assert_eq!(strip_mtext_formatting("Line1\\PLine2"), "Line1\nLine2");

    // 4.1b: Degenerate (0,0)->(0,0) HATCH placeholder path skipped when real paths exist
    {
        let mut h = Hatch::new();
        let mut real_path = BoundaryPath::new();
        for ((x0, y0), (x1, y1)) in [
            ((1000.0, 2000.0), (1050.0, 2000.0)),
            ((1050.0, 2000.0), (1050.0, 2040.0)),
            ((1050.0, 2040.0), (1000.0, 2040.0)),
            ((1000.0, 2040.0), (1000.0, 2000.0)),
        ] {
            real_path.edges.push(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(x0, y0),
                end: Vector2::new(x1, y1),
            }));
        }
        let mut degen_path = BoundaryPath::new();
        for _ in 0..4 {
            degen_path.edges.push(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(0.0, 0.0),
                end: Vector2::new(0.0, 0.0),
            }));
        }
        h.paths.push(real_path);
        h.paths.push(degen_path);
        let bb = entity_raw_bbox_2d(&EntityType::Hatch(Box::new(h))).expect("hatch bbox");
        assert!(bb.0 >= 999.0 && bb.1 >= 1999.0, "degenerate (0,0) loop leaked into bbox: {bb:?}");
    }

    // Helper: build an engineering sheet (border + grid title block + design notes) rotated by `deg` and scaled by `sc`
    let build_sheet_dxf = |deg: f64, sc: f64, draw_no_val: &str, scale_val: &str| -> String {
        let rad = deg.to_radians();
        let (c, s) = (rad.cos(), rad.sin());
        let xf = |x: f64, y: f64| -> (f64, f64) {
            let sx = x * sc;
            let sy = y * sc;
            (sx * c - sy * s, sx * s + sy * c)
        };
        let mut dxf = String::from(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
        );
        let lines = [
            // Outer border 841x594
            (0.0, 0.0, 841.0, 0.0),
            (841.0, 0.0, 841.0, 594.0),
            (841.0, 594.0, 0.0, 594.0),
            (0.0, 594.0, 0.0, 0.0),
            // Title block grid in bottom-right [641..841, 0..100]
            (641.0, 0.0, 841.0, 0.0),
            (641.0, 25.0, 841.0, 25.0),
            (641.0, 50.0, 841.0, 50.0),
            (641.0, 75.0, 841.0, 75.0),
            (641.0, 100.0, 841.0, 100.0),
            (641.0, 0.0, 641.0, 100.0),
            (700.0, 0.0, 700.0, 50.0),
            (841.0, 0.0, 841.0, 100.0),
        ];
        for (x0, y0, x1, y1) in lines {
            let (ax, ay) = xf(x0, y0);
            let (bx, by) = xf(x1, y1);
            dxf.push_str(&format!(
                "0\nLINE\n8\n0\n10\n{ax}\n20\n{ay}\n30\n0\n11\n{bx}\n21\n{by}\n31\n0\n"
            ));
        }
        let texts = [
            (650.0, 84.0, 4.5, "ACME STRUCTURAL CONSULTING CO."),
            (650.0, 58.0, 8.0, "PIER 4 PILE CAP REINFORCEMENT"),
            (650.0, 34.0, 3.5, "DWG NO"),
            (710.0, 34.0, 3.5, draw_no_val),
            (650.0, 10.0, 3.5, "SCALE"),
            (710.0, 10.0, 3.5, scale_val),
            // Design notes block on top-left (4 aligned lines)
            (40.0, 520.0, 4.5, "GENERAL NOTES:"),
            (40.0, 510.0, 4.0, "1. ALL DIMENSIONS ARE IN MILLIMETERS UNLESS NOTED."),
            (40.0, 500.0, 4.0, "2. CONCRETE GRADE SHALL BE C35 PER SPEC."),
            (40.0, 490.0, 4.0, "3. REINFORCEMENT COVER SHALL BE 50MM MINIMUM."),
        ];
        for (x, y, h, txt) in texts {
            let (tx, ty) = xf(x, y);
            let th = h * sc;
            dxf.push_str(&format!(
                "0\nTEXT\n8\n0\n10\n{tx}\n20\n{ty}\n30\n0\n40\n{th}\n50\n{deg}\n1\n{txt}\n"
            ));
        }
        dxf.push_str("0\nENDSEC\n0\nEOF\n");
        dxf
    };

    // 4.2 + 4.3: Upright (0 deg, 1x), Meter-scale (0 deg, 0.001x), Rotated 30 deg, Rotated 90 deg
    let p0 = dir.join("sheet_0.dxf");
    let p_m = dir.join("sheet_meter.dxf");
    let p30 = dir.join("sheet_30.dxf");
    let p90 = dir.join("sheet_90.dxf");
    fs::write(&p0, build_sheet_dxf(0.0, 1.0, "S1-04", "1:50")).unwrap();
    fs::write(&p_m, build_sheet_dxf(0.0, 0.001, "S1-04", "1:50")).unwrap();
    fs::write(&p30, build_sheet_dxf(30.0, 1.0, "S1-04", "1:50")).unwrap();
    fs::write(&p90, build_sheet_dxf(90.0, 1.0, "S1-04", "1:50")).unwrap();

    let i0 = inspect_impl(p0.to_str().unwrap(), "Model", false).expect("inspect 0");
    assert_eq!(i0.layout_rot_rad, 0.0);
    let im = inspect_impl(p_m.to_str().unwrap(), "Model", false).expect("inspect meter");
    let i30 = inspect_impl(p30.to_str().unwrap(), "Model", false).expect("inspect 30");
    let i90 = inspect_impl(p90.to_str().unwrap(), "Model", false).expect("inspect 90");

    for (tag, ins) in [("0deg", &i0), ("meter_0.001x", &im), ("rot30", &i30), ("rot90", &i90)] {
        let tb = ins.title_block.as_ref().unwrap_or_else(|| panic!("{tag}: missing title_block"));
        assert_eq!(tb.drawing_no.as_deref(), Some("S1-04"), "{tag}: drawing_no");
        assert_eq!(tb.scale.as_deref(), Some("1:50"), "{tag}: scale");
        assert_eq!(
            tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
            Some("PIER 4 PILE CAP REINFORCEMENT"),
            "{tag}: title candidate"
        );
        assert!(
            !ins.design_notes.is_empty(),
            "{tag}: design_notes lost under transform"
        );
        assert_eq!(ins.grid_tables.len(), i0.grid_tables.len(), "{tag}: grid_tables count");
    }
    assert!((i30.layout_rot_rad.to_degrees() - 30.0).abs() < 1.0);
    assert!((i90.layout_rot_rad.to_degrees() - 90.0).abs() < 1.0);

    // 4.4 + 4.5: Reject date in drawing_no & invalid scale into fields_rejected,
    // while NEVER falsely rejecting dotted/dashed drawing numbers like "11-19" or "7.5.2-2".
    for valid_no in ["11-19", "7.5.2-2", "8.2.2-7"] {
        let pv = dir.join(format!("sheet_ok_{valid_no}.dxf"));
        fs::write(&pv, build_sheet_dxf(0.0, 1.0, valid_no, "NTS")).unwrap();
        let iv = inspect_impl(pv.to_str().unwrap(), "Model", false).expect("inspect valid no");
        let tbv = iv.title_block.as_ref().expect("tb valid");
        assert_eq!(tbv.drawing_no.as_deref(), Some(valid_no), "valid drawing_no rejected: {valid_no}");
        assert_eq!(tbv.scale.as_deref(), Some("NTS"));
        assert!(tbv.fields_rejected.is_empty());
    }
    let p_bad = dir.join("sheet_bad_fields.dxf");
    fs::write(&p_bad, build_sheet_dxf(0.0, 1.0, "2022年9月12日", "张三")).unwrap();
    let ib = inspect_impl(p_bad.to_str().unwrap(), "Model", false).expect("inspect bad fields");
    let tb_b = ib.title_block.as_ref().expect("tb bad");
    assert!(tb_b.drawing_no.is_none(), "date must be rejected from drawing_no");
    assert!(tb_b.scale.is_none(), "person name must be rejected from scale");
    assert!(
        tb_b.fields_rejected.iter().any(|r| r.field == "drawing_no" && r.reason == "matches_date_format"),
        "missing drawing_no rejection: {:?}", tb_b.fields_rejected
    );
    assert!(
        tb_b.fields_rejected.iter().any(|r| r.field == "scale" && r.reason == "invalid_scale_format"),
        "missing scale rejection: {:?}", tb_b.fields_rejected
    );
    #[cfg(debug_assertions)]
    {
        let snap = rule_telemetry::snapshot();
        assert!(snap.get("titleblock.reject_drawing_no").copied().unwrap_or(0) >= 1);
        assert!(snap.get("layout.rotation_normalized").copied().unwrap_or(0) >= 2);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_fixes_scale_date_horizontal_tb_upright_guard_and_geometry_invariance() {
    use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, LineEdge, Spline};
    use acadrust::types::Vector3;
    use std::time::{SystemTime, UNIX_EPOCH};

    // 1. Audit #1: validate_title_scale MUST reject stray words/names containing "NA" / "无" / "NONE" / "FULL"
    for bad in ["TINA", "MANAGER", "DRAINAGE", "无锡分公司", "NONELECTRICAL", "FULLERTON", "张三"] {
        assert_eq!(
            validate_title_scale(bad),
            Some("invalid_scale_format"),
            "validate_title_scale falsely accepted {bad:?}"
        );
    }
    for good in ["1:100", "1:50, 1:100", "2/1", "NTS", "N/A", "(NTS)", "无", "见图", "示意", "FULL"] {
        assert_eq!(
            validate_title_scale(good),
            None,
            "validate_title_scale falsely rejected {good:?}"
        );
    }

    // 2. Audit #4: Date validation split (strict calendar date vs DATE field validator)
    for strict_ok in [
        "2022年9月12日",
        "2022.09.12",
        "2022-09",
        "20220912",
        "12 Sep 2022",
        "10-DEC-2026",
        "Sep 12, 2022",
        "2022-DEC-10",
        "September 2022",
    ] {
        assert!(is_strict_calendar_date(strict_ok), "strict missed {strict_ok:?}");
        assert!(is_valid_date_field(strict_ok), "date field missed {strict_ok:?}");
    }
    for not_strict_drawing_no in ["11-19", "7.5.2-2", "8.2.2-7", "S1-04", "DEC-01", "22.09.12"] {
        assert!(
            !is_strict_calendar_date(not_strict_drawing_no),
            "strict falsely matched {not_strict_drawing_no:?}"
        );
    }
    for date_field_ok in ["22.09.12", "22-09-12", "09/12/22", "12-Sep-22", "10 DEC 26", "Sep-22", "22.09"] {
        assert!(is_valid_date_field(date_field_ok), "date field rejected {date_field_ok:?}");
    }
    for bad_date in ["张三", "1:100", "A-101", "施工图", "TBD"] {
        assert!(!is_valid_date_field(bad_date), "date field accepted {bad_date:?}");
    }

    // 3. Audit #3B & #3C: SPLINE bbox invariance (do_rot=false vs do_rot=true @ 0°) &
    //    HATCH zero-extent degenerate path dropped anywhere (not only at origin (0,0)).
    let mut sp = Spline::new();
    sp.degree = 3;
    sp.control_points = vec![
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(10.0, 100.0, 0.0),
        Vector3::new(90.0, 100.0, 0.0),
        Vector3::new(100.0, 0.0, 0.0),
    ];
    sp.knots = vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    let sp_ent = EntityType::Spline(sp);
    let doc_empty = CadDocument::new();
    let blk_empty = HashMap::new();
    let bb_norot = entity_bbox_rotated_indexed(&doc_empty, &sp_ent, &blk_empty, None, 1.0, 0.0, false)
        .expect("spline bbox !do_rot");
    let bb_rot0 = entity_bbox_rotated_indexed(&doc_empty, &sp_ent, &blk_empty, None, 1.0, 0.0, true)
        .expect("spline bbox do_rot");
    assert!((bb_norot.0 - bb_rot0.0).abs() < 1e-9);
    assert!((bb_norot.1 - bb_rot0.1).abs() < 1e-9);
    assert!((bb_norot.2 - bb_rot0.2).abs() < 1e-9);
    assert!((bb_norot.3 - bb_rot0.3).abs() < 1e-9);
    // Cubic Bezier peak is at y = 75.0, strictly below control-point hull y = 100.0
    assert!(bb_norot.3 < 80.0, "spline bbox fell back to control points: {bb_norot:?}");

    let mut h = Hatch::new();
    let mut p_degen = BoundaryPath::new();
    p_degen.edges.push(BoundaryEdge::Line(LineEdge {
        start: acadrust::types::Vector2::new(5000.0, 3000.0),
        end: acadrust::types::Vector2::new(5000.0, 3000.0),
    }));
    h.paths.push(p_degen);
    assert!(
        hatch_boundary_points_2d(&h).next().is_none(),
        "zero-extent hatch loop at non-origin (5000,3000) must be dropped"
    );

    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("cadpeek_audit_fixes_{ts}"));
    fs::create_dir_all(&dir).unwrap();

    // 4. Audit #2: Horizontal ISO/AIA title block where row 0 right column holds a short
    //    English title ("ROOF") or a title containing "ADDRESS" ("PUBLIC ADDRESS SYSTEM DIAGRAM")
    for expected_title in ["ROOF", "SITE", "INDEX", "PUBLIC ADDRESS SYSTEM DIAGRAM"] {
        let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");
        // Sheet border [0..841, 0..594] + horizontal 3-row title block [341..841, 0..90]
        // Left columns [341..560]: metadata (DRAWN / DWG NO / DATE);
        // Right column [560..841]: Row 0 [30..90] tall merged title cell, Row 1 [0..30] SCALE/SHEET
        let lines = [
            (0.0, 0.0, 841.0, 0.0),
            (841.0, 0.0, 841.0, 594.0),
            (841.0, 594.0, 0.0, 594.0),
            (0.0, 594.0, 0.0, 0.0),
            // Horizontal TB outer & internal grid
            (341.0, 0.0, 841.0, 0.0),
            (341.0, 30.0, 841.0, 30.0),
            (341.0, 60.0, 560.0, 60.0),
            (341.0, 90.0, 841.0, 90.0),
            (341.0, 0.0, 341.0, 90.0),
            (430.0, 0.0, 430.0, 90.0),
            (560.0, 0.0, 560.0, 90.0),
            (680.0, 0.0, 680.0, 30.0),
            (841.0, 0.0, 841.0, 90.0),
        ];
        for (x0, y0, x1, y1) in lines {
            dxf.push_str(&format!(
                "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
            ));
        }
        let texts = [
            (350.0, 70.0, 3.5, "DWG NO"),
            (440.0, 70.0, 3.5, "A-101"),
            (350.0, 40.0, 3.5, "DATE"),
            (440.0, 40.0, 3.5, "12 Sep 2022"),
            (350.0, 10.0, 3.5, "SCALE"),
            (440.0, 10.0, 3.5, "1:100"),
            (575.0, 52.0, 8.5, expected_title),
            (575.0, 10.0, 3.5, "REV"),
            (695.0, 10.0, 3.5, "SHEET 1 OF 4"),
        ];
        for (x, y, h, txt) in texts {
            dxf.push_str(&format!(
                "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n50\n0\n1\n{txt}\n"
            ));
        }
        dxf.push_str("0\nENDSEC\n0\nEOF\n");
        let fp = dir.join(format!("horiz_{}.dxf", expected_title.replace(' ', "_")));
        fs::write(&fp, dxf).unwrap();
        let ins = inspect_impl(fp.to_str().unwrap(), "Model", false).unwrap();
        let tb = ins.title_block.as_ref().expect("horizontal title_block");
        assert_eq!(tb.date.as_deref(), Some("12 Sep 2022"), "EN date in horizontal TB");
        assert_eq!(
            tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
            Some(expected_title),
            "horizontal row-0 title candidate failed for {expected_title:?}: {:?}",
            tb.drawing_title_candidate
        );
    }

    // 5. Audit #3A: Upright 0° outer border & upright 0° title block + 37° tilted route main
    //    view holding >75% of all sheet characters -> MUST NOT rotate the upright title block!
    let mut dxf_mix = String::from("0\nSECTION\n2\nENTITIES\n");
    let mix_lines = [
        (0.0, 0.0, 841.0, 0.0),
        (841.0, 0.0, 841.0, 594.0),
        (841.0, 594.0, 0.0, 594.0),
        (0.0, 594.0, 0.0, 0.0),
        (641.0, 0.0, 841.0, 0.0),
        (641.0, 25.0, 841.0, 25.0),
        (641.0, 50.0, 841.0, 50.0),
        (641.0, 75.0, 841.0, 75.0),
        (641.0, 100.0, 841.0, 100.0),
        (641.0, 0.0, 641.0, 100.0),
        (700.0, 0.0, 700.0, 50.0),
        (841.0, 0.0, 841.0, 100.0),
    ];
    for (x0, y0, x1, y1) in mix_lines {
        dxf_mix.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
        ));
    }
    // Upright 0° title block (~65 chars)
    let tb_texts = [
        (650.0, 84.0, 4.5, "ACME CONSULTING CO."),
        (650.0, 58.0, 8.0, "ROUTE ALIGNMENT PLAN"),
        (650.0, 34.0, 3.5, "DWG NO"),
        (710.0, 34.0, 3.5, "R-01"),
        (650.0, 10.0, 3.5, "DATE"),
        (710.0, 10.0, 3.5, "22.09.12"),
    ];
    for (x, y, h, txt) in tb_texts {
        dxf_mix.push_str(&format!(
            "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n50\n0\n1\n{txt}\n"
        ));
    }
    // 37° tilted route corridor labels (~400 chars = >80% of all text on sheet!)
    for i in 0..16 {
        let x = 80.0 + (i as f64) * 32.0;
        let y = 180.0 + (i as f64) * 22.0;
        dxf_mix.push_str(&format!(
            "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n4.0\n50\n37\n1\nSTATION K{i}+250.00 ALIGNMENT\n"
        ));
    }
    dxf_mix.push_str("0\nENDSEC\n0\nEOF\n");
    let fp_mix = dir.join("upright_frame_tilted_route.dxf");
    fs::write(&fp_mix, dxf_mix).unwrap();
    let ins_mix = inspect_impl(fp_mix.to_str().unwrap(), "Model", false).unwrap();
    assert_eq!(
        ins_mix.layout_rot_rad, 0.0,
        "upright 0° border + title block MUST NOT be rotated by 37° route labels!"
    );
    let tb_mix = ins_mix.title_block.as_ref().expect("mixed title_block preserved");
    assert_eq!(tb_mix.drawing_no.as_deref(), Some("R-01"));
    assert_eq!(tb_mix.date.as_deref(), Some("22.09.12"));
    assert_eq!(
        tb_mix.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
        Some("ROUTE ALIGNMENT PLAN")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_dimpost_recall_and_negative_guardrails_v5() {
    // 1. parse_dimpost_unit_to_m: suffix-only protocol rules
    assert_eq!(parse_dimpost_unit_to_m("<>mm"), Some(0.001));
    assert_eq!(parse_dimpost_unit_to_m("L=<>mm"), Some(0.001));
    assert_eq!(parse_dimpost_unit_to_m("<> m"), Some(1.0));
    assert_eq!(parse_dimpost_unit_to_m("<>\""), Some(0.0254));
    assert_eq!(parse_dimpost_unit_to_m("<>ft"), Some(0.3048));
    assert_eq!(parse_dimpost_unit_to_m("mm"), Some(0.001));
    // Prefix-only templates MUST return None (never mistake `M<>` for meters!)
    assert_eq!(parse_dimpost_unit_to_m("M<>"), None);
    assert_eq!(parse_dimpost_unit_to_m("L=<>"), None);
    assert_eq!(parse_dimpost_unit_to_m("Ø<>"), None);
    assert_eq!(parse_dimpost_unit_to_m("TYP. <>"), None);
    assert_eq!(parse_dimpost_unit_to_m("<> TYP"), None);
    assert_eq!(parse_dimpost_unit_to_m("."), None);

    let mk_sample = |dimlfac: f64, dimpost: &str, explicit_em: Option<f64>| DimScaleSample {
        bbox: [0.0, 0.0, 10.0, 10.0],
        dimlfac,
        dimpost_unit_to_m: parse_dimpost_unit_to_m(dimpost),
        explicit_m_per_cad: explicit_em,
    };

    // 2. cm drawing ($INSUNITS=5, 0.01 m/cad) with DIMLFAC=10:
    //    (a) No DIMPOST -> None (dimlfac_scale_or_unit_ambiguous)
    let s_none = vec![mk_sample(10.0, "", None); 3];
    let (m, cal, src, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 5,
        header_to_m: Some(0.01),
        samples: &s_none,
        ..Default::default()
    });
    assert!(m.is_none());
    assert_eq!(src, "uncalibrated");
    assert_eq!(rsn.as_deref(), Some("dimlfac_scale_or_unit_ambiguous"));
    assert_eq!(cal.unwrap().confidence, "low");

    //    (b) Unit note ALONE (no DIMPOST) -> still None (note cannot decide alone!)
    let warn_mm = detect_unit_mismatch_from_texts(5, ["图中尺寸单位均以mm计"]);
    let (m, cal, _, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 5,
        header_to_m: Some(0.01),
        raw_unit_mismatch: warn_mm.as_ref(),
        declared_note_to_m: Some(0.001),
        samples: &s_none,
        ..Default::default()
    });
    assert!(m.is_none());
    assert_eq!(rsn.as_deref(), Some("dimlfac_scale_or_unit_ambiguous"));
    assert_eq!(cal.unwrap().confidence, "low");

    //    (c) DIMPOST="<>mm" alone -> resolved (0.01 m/cad), scale_source="dimpost", confidence="medium"
    let s_mm = vec![mk_sample(10.0, "<>mm", None); 3];
    let (m, cal, src, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 5,
        header_to_m: Some(0.01),
        samples: &s_mm,
        ..Default::default()
    });
    assert!((m.unwrap() - 0.01).abs() < 1e-12);
    assert_eq!(src, "dimpost");
    assert!(rsn.is_none());
    assert_eq!(cal.unwrap().confidence, "medium");

    //    (d) DIMPOST="<>mm" + corroborating unit note ("图中尺寸单位均以mm计") -> confidence="high"
    let (m, cal, src, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 5,
        header_to_m: Some(0.01),
        raw_unit_mismatch: warn_mm.as_ref(),
        declared_note_to_m: Some(0.001),
        samples: &s_mm,
        ..Default::default()
    });
    assert!((m.unwrap() - 0.01).abs() < 1e-12);
    assert_eq!(src, "dimpost");
    assert!(rsn.is_none());
    assert_eq!(cal.unwrap().confidence, "high");

    // 3. inch drawing ($INSUNITS=1, 0.0254 m/cad) with DIMLFAC=1/12 + DIMPOST="<>ft"
    let s_ft = vec![mk_sample(1.0 / 12.0, "<>ft", None); 3];
    let (m, cal, src, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 1,
        header_to_m: Some(0.0254),
        samples: &s_ft,
        ..Default::default()
    });
    assert!((m.unwrap() - 0.0254).abs() < 1e-12);
    assert_eq!(src, "dimpost");
    assert!(rsn.is_none());
    assert_eq!(cal.unwrap().confidence, "medium");

    // 4. Negative Guardrail #1: DIMPOST contradicts $INSUNITS
    //    (a) $INSUNITS=4 (mm), DIMLFAC=10, DIMPOST="<>mm" -> 10*0.001=0.01 != 0.001 -> None
    let (m, cal, _, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 4,
        header_to_m: Some(0.001),
        samples: &s_mm,
        ..Default::default()
    });
    assert!(m.is_none());
    assert_eq!(rsn.as_deref(), Some("dimpost_conflicts_with_insunits"));
    assert_eq!(cal.unwrap().confidence, "low");
    //    (b) $INSUNITS=6 (m), DIMLFAC=1, DIMPOST="<>mm" -> 0.001 != 1.0 -> None
    let s_mm_unity = vec![mk_sample(1.0, "<>mm", None); 3];
    let (m, cal, _, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 6,
        header_to_m: Some(1.0),
        samples: &s_mm_unity,
        ..Default::default()
    });
    assert!(m.is_none());
    assert_eq!(rsn.as_deref(), Some("dimpost_conflicts_with_insunits"));
    assert_eq!(cal.unwrap().confidence, "low");

    // 5. Negative Guardrail #2: DIMPOST prefix-only (`M<>`, `L=<>`) with DIMLFAC=10 -> None
    let s_pref = vec![mk_sample(10.0, "M<>", None); 3];
    let (m, cal, _, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 5,
        header_to_m: Some(0.01),
        samples: &s_pref,
        ..Default::default()
    });
    assert!(m.is_none());
    assert_eq!(rsn.as_deref(), Some("dimlfac_scale_or_unit_ambiguous"));
    assert_eq!(cal.unwrap().confidence, "low");

    // 6. Negative Guardrail #3: Unit note contradicts DIMPOST ($INSUNITS=5 cm, DIMLFAC=10, DIMPOST="<>mm", note="单位：m")
    let warn_m = detect_unit_mismatch_from_texts(5, ["图中尺寸单位均以m计"]);
    let (m, cal, _, rsn, _) = resolve_m_per_cad(&UnitResolveInput {
        header_insunits: 5,
        header_to_m: Some(0.01),
        raw_unit_mismatch: warn_m.as_ref(),
        declared_note_to_m: Some(1.0),
        samples: &s_mm,
        ..Default::default()
    });
    assert!(m.is_none());
    assert_eq!(rsn.as_deref(), Some("dimpost_conflicts_with_unit_note"));
    assert_eq!(cal.unwrap().confidence, "low");
}

#[test]
fn test_cut2_xref_texts_cross_pipeline_parity_inspect_query_rich_ir() {
    use acadrust::entities::{EntityType, Insert, Line, MText, Text};
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};
    use std::fs;

    let dir = std::env::temp_dir().join(format!(
        "cadpeek_cut2_xref_parity_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let child_dxf = dir.join("child_arch.dxf");
    let parent_dxf = dir.join("parent_plan.dxf");

    // Child XREF drawing containing TEXT + MTEXT
    let mut cdoc = CadDocument::new();
    let mut ctxt = Text::default();
    ctxt.value = "XREF_ROOM_A101".to_string();
    ctxt.insertion_point = Vector3::new(15.0, 25.0, 0.0);
    ctxt.height = 3.5;
    cdoc.add_entity(EntityType::Text(ctxt)).unwrap();

    let mut cmtxt = MText::default();
    cmtxt.value = "XREF_NOTE_ELEVATION_12M".to_string();
    cmtxt.insertion_point = Vector3::new(40.0, 60.0, 0.0);
    cmtxt.height = 3.0;
    cmtxt.rectangle_width = 200.0;
    cdoc.add_entity(EntityType::MText(Box::new(cmtxt))).unwrap();
    DxfWriter::new(&cdoc).write_to_file(&child_dxf).unwrap();

    // Parent drawing referencing child_arch.dxf via XREF INSERT at (100, 200)
    let mut pdoc = CadDocument::new();
    let mut br = BlockRecord::new("CHILD_ARCH");
    br.flags.is_xref = true;
    br.xref_path = "child_arch.dxf".to_string();
    pdoc.block_records.add(br).unwrap();

    let mut line = Line::default();
    line.start = Vector3::new(0.0, 0.0, 0.0);
    line.end = Vector3::new(200.0, 0.0, 0.0);
    pdoc.add_entity(EntityType::Line(line)).unwrap();

    let mut ptxt = Text::default();
    ptxt.value = "PARENT_SHEET_TITLE".to_string();
    ptxt.insertion_point = Vector3::new(10.0, 10.0, 0.0);
    ptxt.height = 5.0;
    pdoc.add_entity(EntityType::Text(ptxt)).unwrap();

    let ins = Insert::new("CHILD_ARCH", Vector3::new(100.0, 200.0, 0.0));
    pdoc.add_entity(EntityType::Insert(ins)).unwrap();
    DxfWriter::new(&pdoc).write_to_file(&parent_dxf).unwrap();

    let pstr = parent_dxf.to_str().unwrap();

    // 1. inspect_impl must see BOTH parent text AND all XREF child texts at transformed WCS coords
    let ins_out = inspect_impl(pstr, "Model", false).expect("inspect parent with xref");
    let mut ins_texts: Vec<String> = ins_out.texts.iter().map(|t| t.text.clone()).collect();
    ins_texts.sort();
    assert!(
        ins_texts.contains(&"PARENT_SHEET_TITLE".to_string()),
        "inspect missing parent text: {ins_texts:?}"
    );
    assert!(
        ins_texts.contains(&"XREF_ROOM_A101".to_string()),
        "inspect missing XREF TEXT (Cut 2): {ins_texts:?}"
    );
    assert!(
        ins_texts.contains(&"XREF_NOTE_ELEVATION_12M".to_string()),
        "inspect missing XREF MTEXT (Cut 2): {ins_texts:?}"
    );
    let xref_t = ins_out
        .texts
        .iter()
        .find(|t| t.text == "XREF_ROOM_A101")
        .unwrap();
    assert!(
        (xref_t.x - 115.0).abs() < 1.0 && (xref_t.y - 225.0).abs() < 1.0,
        "XREF text WCS coords wrong: ({}, {})",
        xref_t.x,
        xref_t.y
    );

    // 2. query --type ANY_TEXT (NormalizedScene) must have 100% parity with inspect.texts
    let any_text_types = ["ANY_TEXT".to_string()];
    let q_out = scene_ir::query_scene_entities_rs(
        pstr,
        "Model",
        &scene_ir::SceneQueryFilter {
            etypes: &any_text_types,
            ..Default::default()
        },
        false,
        100,
    )
    .expect("query ANY_TEXT");
    let mut q_texts: Vec<String> = q_out
        .entities
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    q_texts.sort();
    assert_eq!(
        ins_texts, q_texts,
        "inspect.texts vs query ANY_TEXT parity broken on XREF drawing"
    );

    // 3. RichSceneIR (and its CanonicalScene projection) must also see the exact same 3 text labels
    let (loaded_doc, _) = load_cad_doc(&parent_dxf).expect("load parent");
    let rich = rich_ir::normalize::build_rich_scene_ir(
        &loaded_doc,
        &parent_dxf,
        "Model",
        false,
        None,
    )
    .expect("build rich_ir");
    let rich_canon = rich.to_canonical_scene();
    let rich_text_vals: Vec<String> = rich_canon
        .entities
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    for expected in ["PARENT_SHEET_TITLE", "XREF_ROOM_A101", "XREF_NOTE_ELEVATION_12M"] {
        assert!(
            rich_text_vals.iter().any(|s| s.contains(expected)),
            "RichSceneIR missing `{expected}`: {rich_text_vals:?}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_xref_model_space_attdef_templates_stay_out_of_extents() {
    use acadrust::entities::{AttributeDefinition, EntityType, Insert, Line};
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};
    use std::fs;

    let dir = std::env::temp_dir().join(format!("cadpeek_xref_attdef_extents_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let attdef = |tag: &str, default: &str, at: (f64, f64), constant: bool, invisible: bool| {
        let mut def = AttributeDefinition::new(tag.to_string(), "PROMPT".to_string(), default.to_string());
        def.insertion_point = Vector3::new(at.0, at.1, 0.0);
        def.height = 5.0;
        def.flags.constant = constant;
        def.flags.invisible = invisible;
        EntityType::AttributeDefinition(def)
    };
    // Fresh file names per case keep any path-keyed document cache out of the comparison.
    let write_pair = |with_const: bool| {
        let mut cdoc = CadDocument::new();
        cdoc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0))).unwrap();
        cdoc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 0.0, 10.0, 0.0))).unwrap();
        // Templates inside an XREF instance draw nothing in SceneIR, so their TAG or
        // prompt default must not reach any extents branch either.
        cdoc.add_entity(attdef("VAR_TAG_FAR_AWAY", "", (5000.0, 5000.0), false, false)).unwrap();
        cdoc.add_entity(attdef("VAR_WITH_DEFAULT", "VARDEFAULT", (-3000.0, -3000.0), false, false)).unwrap();
        cdoc.add_entity(attdef("CONST_EMPTY_TAG", "", (4000.0, -4000.0), true, false)).unwrap();
        cdoc.add_entity(attdef("CONST_BLANK_TAG", "   ", (-4000.0, 4000.0), true, false)).unwrap();
        cdoc.add_entity(attdef("CONST_HIDDEN_TAG", "HIDDENVAL", (6000.0, -6000.0), true, true)).unwrap();
        if with_const {
            // A visible constant default is real instance text and must still grow extents.
            cdoc.add_entity(attdef("CONST_TAG", "XCONST", (20.0, 30.0), true, false)).unwrap();
        }
        let child_name = format!("child_attdefs_{with_const}.dxf");
        DxfWriter::new(&cdoc).write_to_file(&dir.join(&child_name)).unwrap();
        let mut pdoc = CadDocument::new();
        let mut br = BlockRecord::new("CHILD_ATTDEFS");
        br.flags.is_xref = true;
        br.xref_path = child_name;
        pdoc.block_records.add(br).unwrap();
        pdoc.add_entity(EntityType::Insert(Insert::new("CHILD_ATTDEFS", Vector3::new(100.0, 200.0, 0.0))))
            .unwrap();
        let parent_dxf = dir.join(format!("parent_attdefs_{with_const}.dxf"));
        DxfWriter::new(&pdoc).write_to_file(&parent_dxf).unwrap();
        parent_dxf
    };

    for with_const in [false, true] {
        let parent_dxf = write_pair(with_const);
        let pstr = parent_dxf.to_str().unwrap();
        let ins = inspect_impl(pstr, "Model", false).expect("inspect xref attdefs");
        let q = scene_ir::query_scene_entities_rs(pstr, "Model", &scene_ir::SceneQueryFilter::default(), false, 100)
            .expect("query xref attdefs");
        let texts: Vec<_> = q.entities.iter().filter_map(|e| e.text.as_deref()).collect();
        assert_eq!(texts, if with_const { vec!["XCONST"] } else { vec![] }, "{:?}", q.entities);
        let union = q
            .entities
            .iter()
            .filter(|e| !matches!(e.etype.as_str(), "STITCHED_TOKEN" | "RAY" | "XLINE"))
            .fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |u, e| {
                [u[0].min(e.bbox[0]), u[1].min(e.bbox[1]), u[2].max(e.bbox[2]), u[3].max(e.bbox[3])]
            });
        for (name, b) in [("extents_bbox", ins.extents_bbox.as_ref()), ("bbox", ins.bbox.as_ref())] {
            let b = b.unwrap_or_else(|| panic!("{name} missing"));
            assert!(
                (b.xmin - union[0]).abs() < 0.05
                    && (b.ymin - union[1]).abs() < 0.05
                    && (b.xmax - union[2]).abs() < 0.05
                    && (b.ymax - union[3]).abs() < 0.05,
                "with_const={with_const}: {name}={b:?} vs query union={union:?}"
            );
        }
        let eb = ins.extents_bbox.as_ref().unwrap();
        assert!(eb.xmin >= 100.0 - 0.05 && eb.ymin >= 200.0 - 0.05, "template leaked: {eb:?}");
        if with_const {
            assert!(eb.xmax > 120.0 && eb.ymax >= 235.0 - 0.05, "constant default dropped: {eb:?}");
        } else {
            assert!((eb.xmax - 110.0).abs() < 0.05 && (eb.ymax - 210.0).abs() < 0.05, "{eb:?}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_wave1_to_wave4_surgical_truth_regressions() {
    use acadrust::entities::{Dimension, DimensionAligned, Line, Viewport};
    use acadrust::tables::Layer;
    use acadrust::types::{Color, Vector3};

    // 1. Wave 1: DXF $INSUNITS Decimeters MUST be code 14 (13 is Microns)
    let (code, name, _, _, _) =
        crate::detect_declared_unit_from_texts(["图中尺寸均以分米为单位"])
            .expect("decimeters unit detected");
    assert_eq!(code, 14, "Decimeters must map to DXF INSUNITS=14, not 13 (Microns)");
    assert_eq!(name, "decimeters");

    // 2. Wave 1: ByLayer 24-bit TrueColor MUST be preserved in RichSceneIR
    let mut doc_rgb = CadDocument::new();
    let mut tc_layer = Layer::new("TC_LAYER");
    tc_layer.color = Color::Rgb { r: 12, g: 180, b: 240 };
    doc_rgb.layers.add(tc_layer).unwrap();
    let mut ln = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    ln.common.layer = "TC_LAYER".to_string();
    ln.common.color = Color::ByLayer;
    doc_rgb.add_entity(EntityType::Line(ln)).unwrap();
    let rich_rgb = rich_ir::normalize::build_rich_scene_ir(
        &doc_rgb,
        std::path::Path::new("in_memory.dxf"),
        "Model",
        false,
        None,
    )
    .expect("build rich_ir for truecolor layer");
    assert!(
        rich_rgb
            .styles
            .iter()
            .any(|s| s.color == rich_ir::ResolvedColor::Rgb([12, 180, 240])),
        "ByLayer 24-bit TrueColor was degraded to ACI!"
    );

    // 3. Wave 1: AEC structural drawing with untoleranced dims MUST ask seismic grade, NOT ISO 2768
    let mut aec_scores = std::collections::BTreeMap::new();
    aec_scores.insert("aec".to_string(), 0.85);
    let aec_scene = cad_plugin_api::SceneSummaryView {
        insunits: 4,
        domain_scores: aec_scores,
        calibrating_dim_stats: cad_plugin_api::CalibratedDimStats {
            total_dims: 24,
            has_untoleranced_dims: true,
            has_general_tolerance_note: false,
            has_concrete_grade_note: true,
            has_seismic_grade_note: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let env = cad_plugin_api::diagnose_scene_ambiguities(
        cad_plugin_api::VerbKind::Audit,
        &aec_scene,
        &cad_plugin_api::ProjectContext::default(),
    )
    .expect("structural drawing should trigger seismic elicitation");
    assert_eq!(env.questions.len(), 1);
    assert_eq!(env.questions[0].recommended_option.value, "二级");

    // 4. Wave 1: ISO 286 j/J transition fits & composite GD&T 2nd row preservation
    #[cfg(feature = "domain-packs")]
    {
        let j6 = crate::domains::mcad::solve_iso286_zone(25.0, "j6").expect("25j6");
        assert!((j6.lower_dev_mm - (-0.004)).abs() < 1e-6);
        assert!((j6.upper_dev_mm - 0.009).abs() < 1e-6);
        let big_j7 = crate::domains::mcad::solve_iso286_zone(25.0, "J7").expect("25J7");
        assert!((big_j7.upper_dev_mm - 0.012).abs() < 1e-6);
        assert!((big_j7.lower_dev_mm - (-0.009)).abs() < 1e-6);
    }
    let gdt_rows =
        crate::protocol::parse_gdt_tolerance_text(r"{\Fgdt;j}%%v%%c0.2%%vA%%vB\P%%v%%c0.05%%vA");
    assert_eq!(gdt_rows.len(), 2, "composite GD&T second row must be preserved");
    assert_eq!(gdt_rows[0].characteristic, gdt_rows[1].characteristic);
    assert_eq!(gdt_rows[1].tolerance_value, Some(0.05));

    // 5. Wave 2: Rotated PaperSpace viewport separates WCS view_target from DCS view_center
    let mut vp = Viewport::default();
    vp.center = Vector3::new(100.0, 200.0, 0.0);
    vp.height = 50.0;
    vp.view_height = 50.0;
    vp.view_target = Vector3::new(10.0, 0.0, 0.0);
    vp.view_center = Vector3::new(5.0, 0.0, 0.0);
    vp.twist_angle = std::f64::consts::FRAC_PI_2;
    let m = crate::scene_ir::viewport_model_to_paper_mat(&vp);
    let (px, py) = m.apply(10.0, 0.0);
    assert!((px - 95.0).abs() < 1e-6 && (py - 200.0).abs() < 1e-6, "got ({px}, {py})");

    // 7. Wave 3: Shared image::codecs::jpeg encoder (no jpeg-encoder crate)
    let rgb = vec![128u8; 16 * 16 * 3];
    let jpg = crate::render::encode_rgb_jpeg(&rgb, 16, 16, 80).expect("jpeg encode");
    assert!(jpg.starts_with(&[0xFF, 0xD8]) && jpg.ends_with(&[0xFF, 0xD9]));
}

#[test]
fn test_phase5_proxy_extents_and_proxy_polygon_never_contribute_net_area() {
    use acadrust::entities::{
        EntityCommon, ExtendedEntity, ExtendedEntityData, LwPolyline, LwVertex, ProxyEntityData,
        UnknownEntity,
    };
    use acadrust::objects::ProxyPayload;
    use acadrust::types::Vector2;

    fn acgi_records(records: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (rtype, payload) in records {
            let rec_size = (8 + payload.len()) as u32;
            body.extend_from_slice(&rec_size.to_le_bytes());
            body.extend_from_slice(&rtype.to_le_bytes());
            body.extend_from_slice(payload);
        }
        let total_size = (8 + body.len()) as u32;
        let rec_count = records.len() as u32;
        let mut out = Vec::with_capacity(total_size as usize);
        out.extend_from_slice(&total_size.to_le_bytes());
        out.extend_from_slice(&rec_count.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    let mut ext_payload = Vec::new();
    for v in [0.0_f64, 0.0, 0.0, 200.0, 100.0, 0.0] {
        ext_payload.extend_from_slice(&v.to_le_bytes());
    }
    let mut poly_payload = Vec::new();
    poly_payload.extend_from_slice(&4u32.to_le_bytes());
    for (x, y) in [(0.0_f64, 0.0_f64), (200.0, 0.0), (200.0, 100.0), (0.0, 100.0)] {
        poly_payload.extend_from_slice(&x.to_le_bytes());
        poly_payload.extend_from_slice(&y.to_le_bytes());
        poly_payload.extend_from_slice(&0.0_f64.to_le_bytes());
    }

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;

    // 1. Extents-only proxy placeholder (200x100 bounding box)
    doc.add_entity(EntityType::Extended(Box::new(ExtendedEntity {
        common: EntityCommon::default(),
        data: ExtendedEntityData::Proxy(ProxyEntityData {
            proxy_id: 498,
            class_id: 500,
            dxf_subclass: "TDbWall".into(),
            version: 0,
            dwg_version: 0,
            maintenance_version: 0,
            from_dxf: false,
            graphics: ProxyPayload::from_bytes(&acgi_records(&[(1, ext_payload.clone())])),
            payload: ProxyPayload::default(),
            text_payload: ProxyPayload::default(),
            object_ids: Vec::new(),
            dxf_data: Vec::new(),
        }),
    })))
    .unwrap();

    // 2. Proxy entity carrying a closed 200x100 AcGi Polygon + Extents
    doc.add_entity(EntityType::Extended(Box::new(ExtendedEntity {
        common: EntityCommon::default(),
        data: ExtendedEntityData::Proxy(ProxyEntityData {
            proxy_id: 498,
            class_id: 501,
            dxf_subclass: "VENDOR_BOX_PROXY".into(),
            version: 0,
            dwg_version: 0,
            maintenance_version: 0,
            from_dxf: false,
            graphics: ProxyPayload::from_bytes(&acgi_records(&[
                (1, ext_payload),
                (7, poly_payload),
            ])),
            payload: ProxyPayload::default(),
            text_payload: ProxyPayload::default(),
            object_ids: Vec::new(),
            dxf_data: Vec::new(),
        }),
    })))
    .unwrap();

    // 3. TCH_WALL DXF unknown custom entity with wall geometry group codes
    let mut twall = UnknownEntity::new("TCH_WALL");
    twall.raw_dxf_codes = Some(vec![
        (10, "0.0".into()),
        (20, "0.0".into()),
        (11, "1000.0".into()),
        (21, "0.0".into()),
        (40, "200.0".into()),
    ]);
    doc.add_entity(EntityType::Unknown(twall)).unwrap();

    // Proxy bounding boxes, proxy polygons, and unverified custom walls MUST contribute 0 net area
    let scene_proxy_only = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
    let loops_proxy_only = scene_proxy_only.closed_loops_all();
    assert_eq!(loops_proxy_only.total_net_area, Some(0.0));
    assert!(loops_proxy_only.rows.is_empty());

    // Add a real native 100x50 closed LWPOLYLINE (area = 5000.0) -> exact 5000.0 with zero proxy leakage
    let mut native_rect = LwPolyline::new();
    native_rect.is_closed = true;
    for (x, y) in [(500.0, 500.0), (600.0, 500.0), (600.0, 550.0), (500.0, 550.0)] {
        native_rect.vertices.push(LwVertex::new(Vector2::new(x, y)));
    }
    doc.add_entity(EntityType::LwPolyline(native_rect)).unwrap();

    let scene_mixed = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
    let loops_mixed = scene_mixed.closed_loops_all();
    assert!(
        (loops_mixed.total_net_area.unwrap() - 5000.0).abs() < 1e-6,
        "proxy geometry leaked into net area: {:?}",
        loops_mixed.total_net_area
    );
    assert_eq!(loops_mixed.rows.len(), 1);
}

#[test]
fn test_issue117_index_table_header_not_promoted_to_drawing_title() {
    use acadrust::entities::{EntityType, Line, Text};
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};
    use std::fs;

    let index_grid: Vec<Vec<String>> = vec![
        vec!["序号".into(), "图号".into(), "图名".into(), "图纸规格".into(), "备注".into()],
        vec!["1".into(), "水施-01".into(), "给排水设计总说明".into(), "A2+1/2".into(), "".into()],
        vec!["2".into(), "水施-02".into(), "一层给排水平面图".into(), "A2+1/2".into(), "".into()],
        vec!["3".into(), "水施-03".into(), "二层给排水平面图".into(), "A2+1/2".into(), "".into()],
    ];
    let sheet_bb = BBoxDict {
        xmin: 0.0,
        ymin: 0.0,
        xmax: 1000.0,
        ymax: 700.0,
        width: 1000.0,
        height: 700.0,
    };

    // 1. GridTable path: column header "图纸规格" must NEVER become drawing_title or candidate
    let gt = GridTableItem {
        source: "line_grid",
        table_title: Some("给排水施工图图纸目录".to_string()),
        row_count: index_grid.len(),
        col_count: 5,
        cell_count: 20,
        bbox: [100.0, 100.0, 900.0, 600.0],
        rows: index_grid.iter().map(|r| r.join("  |  ")).collect(),
        grid: index_grid.clone(),
        cells: Vec::new(),
        handle: None,
        space: None,
        angle_deg: None,
        table_style: None,
    };
    if let Some(tb) = extract_title_block_rs(&[], &[gt], Some(&sheet_bb)) {
        assert_ne!(
            tb.drawing_title.as_deref(),
            Some("图纸规格"),
            "grid_table promoted adjacent column header as drawing_title: {:?}",
            tb.fields
        );
        assert_ne!(
            tb.drawing_title.as_deref(),
            Some("给排水设计总说明"),
            "grid_table promoted row 1 of directory list as drawing_title: {:?}",
            tb.fields
        );
        assert_ne!(
            tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
            Some("图纸规格"),
            "column header must not win drawing_title_candidate: {:?}",
            tb.drawing_title_candidate
        );
    }

    // 2. NativeTable path: same directory table must not emit "图纸规格" as drawing_title
    let nt = NativeTableItem {
        source: "native_table",
        handle: Some("T1".to_string()),
        layer: "0".to_string(),
        table_title: Some("给排水施工图图纸目录".to_string()),
        row_count: index_grid.len(),
        col_count: 5,
        cell_count: 20,
        bbox: [100.0, 100.0, 900.0, 600.0],
        rows: index_grid.iter().map(|r| r.join("  |  ")).collect(),
        grid: index_grid.clone(),
        cells: Vec::new(),
        space: None,
    };
    if let Some(tb) = cad_protocol::extract_native_table_title_block(&[nt], &[], Some(&sheet_bb)) {
        assert_ne!(tb.drawing_title.as_deref(), Some("图纸规格"));
        assert_ne!(tb.drawing_title.as_deref(), Some("给排水设计总说明"));
        assert_ne!(
            tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
            Some("图纸规格")
        );
    }

    // 3. End-to-end PSLG + GridTable DXF drawing containing a drawing-index table + giant heading
    let dir = std::env::temp_dir().join(format!("cadpeek_issue117_idx_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dxf_path = dir.join("index_sheet.dxf");
    let mut doc = CadDocument::new();
    let add_line = |d: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64| {
        let mut l = Line::default();
        l.start = Vector3::new(x0, y0, 0.0);
        l.end = Vector3::new(x1, y1, 0.0);
        d.add_entity(EntityType::Line(l)).unwrap();
    };
    let add_text = |d: &mut CadDocument, x: f64, y: f64, h: f64, s: &str| {
        let mut t = Text::default();
        t.value = s.to_string();
        t.insertion_point = Vector3::new(x, y, 0.0);
        t.height = h;
        d.add_entity(EntityType::Text(t)).unwrap();
    };
    // Outer border (0..1000 x 0..700)
    add_line(&mut doc, 0.0, 0.0, 1000.0, 0.0);
    add_line(&mut doc, 1000.0, 0.0, 1000.0, 700.0);
    add_line(&mut doc, 1000.0, 700.0, 0.0, 700.0);
    add_line(&mut doc, 0.0, 700.0, 0.0, 0.0);
    // Top large heading
    add_text(&mut doc, 320.0, 630.0, 35.0, "给排水施工图图纸目录");
    // 4-row x 5-col directory table in x=[80..920], y=[220..580]
    let xs = [80.0, 180.0, 340.0, 660.0, 800.0, 920.0];
    let ys = [580.0, 490.0, 400.0, 310.0, 220.0];
    for &y in &ys {
        add_line(&mut doc, xs[0], y, xs[5], y);
    }
    for &x in &xs {
        add_line(&mut doc, x, ys[4], x, ys[0]);
    }
    for (r, row) in index_grid.iter().enumerate() {
        let cy = 0.5 * (ys[r] + ys[r + 1]);
        for (c, cell) in row.iter().enumerate() {
            if !cell.is_empty() {
                add_text(&mut doc, xs[c] + 10.0, cy - 5.0, 12.0, cell);
            }
        }
    }
    DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
    let ins = inspect_impl(dxf_path.to_str().unwrap(), "Model", false).expect("inspect index");
    if let Some(ref tb) = ins.title_block {
        assert_ne!(
            tb.drawing_title.as_deref(),
            Some("图纸规格"),
            "PSLG/inspect promoted column header 图纸规格 as drawing_title: {:?}",
            tb.fields
        );
        assert_ne!(
            tb.drawing_title.as_deref(),
            Some("给排水设计总说明"),
            "PSLG/inspect promoted directory row 1 as drawing_title: {:?}",
            tb.fields
        );
    }
    let _ = fs::remove_dir_all(&dir);

    // 4. Positive control: standard horizontal title block must still extract drawing_title & drawing_no
    let normal_grid = vec![
        vec!["图名".into(), "某小学一层给排水平面图".into()],
        vec!["图号".into(), "水施-02".into()],
        vec!["比例".into(), "1:100".into()],
    ];
    let normal_gt = GridTableItem {
        source: "line_grid",
        table_title: None,
        row_count: normal_grid.len(),
        col_count: 2,
        cell_count: 6,
        bbox: [700.0, 0.0, 1000.0, 180.0],
        rows: normal_grid.iter().map(|r| r.join("  |  ")).collect(),
        grid: normal_grid,
        cells: Vec::new(),
        handle: None,
        space: None,
        angle_deg: None,
        table_style: None,
    };
    let normal_tb = extract_title_block_rs(&[], &[normal_gt], Some(&sheet_bb))
        .expect("normal horizontal title block");
    assert_eq!(
        normal_tb.drawing_title.as_deref(),
        Some("某小学一层给排水平面图")
    );
    assert_eq!(normal_tb.drawing_no.as_deref(), Some("水施-02"));

    // 5. Positive control: single-row stacked header title block (`DRAWING TITLE | SHEET SIZE` over 1 value row)
    let stacked_nt = NativeTableItem {
        source: "native_table",
        handle: Some("T2".to_string()),
        layer: "0".to_string(),
        table_title: None,
        row_count: 2,
        col_count: 2,
        cell_count: 4,
        bbox: [650.0, 0.0, 1000.0, 120.0],
        rows: vec![
            "DRAWING TITLE  |  SHEET SIZE".to_string(),
            "Ground Floor Plan  |  A2".to_string(),
        ],
        grid: vec![
            vec!["DRAWING TITLE".into(), "SHEET SIZE".into()],
            vec!["Ground Floor Plan".into(), "A2".into()],
        ],
        cells: Vec::new(),
        space: None,
    };
    let stacked_tb = cad_protocol::extract_native_table_title_block(&[stacked_nt], &[], Some(&sheet_bb));
    if let Some(tb) = stacked_tb {
        assert_ne!(tb.drawing_title.as_deref(), Some("SHEET SIZE"));
        assert_eq!(tb.drawing_title.as_deref(), Some("Ground Floor Plan"));
    }
}

#[test]
fn test_2d_table_structure_classifier_general_invariants() {
    let no_lexicon: cad_protocol::TbLabelLookup = |_| None;

    // 1. Short 4-char CJK drawing names ("总平面图", "大样详图") & 1-word English titles ("PLAN", "ROOF")
    //    must still be classified as pure columnar record tables WITHOUT character-length heuristics.
    let short_cjk_index: Vec<Vec<String>> = vec![
        vec!["序号".into(), "图号".into(), "图名".into(), "图纸规格".into()],
        vec!["1".into(), "水施-01".into(), "总平面图".into(), "A2".into()],
        vec!["2".into(), "水施-02".into(), "大样详图".into(), "A2".into()],
    ];
    let p_cjk = cad_protocol::classify_grid_structure(
        &short_cjk_index,
        None,
        cad_protocol::exact_grid_tb_label,
    );
    assert!(p_cjk.is_pure_columnar_record_table, "4-char CJK index must be columnar");
    assert!(p_cjk.columnar_header_rows[0] && p_cjk.columnar_body_rows[1] && p_cjk.columnar_body_rows[2]);
    // Same classification must hold even under lexicon ablation!
    assert!(
        cad_protocol::classify_grid_structure(&short_cjk_index, None, no_lexicon)
            .is_pure_columnar_record_table,
        "4-char CJK index must remain columnar even under zero-lexicon ablation"
    );

    let short_en_index: Vec<Vec<String>> = vec![
        vec!["NO.".into(), "DWG NO".into(), "TITLE".into(), "SIZE".into(), "REMARKS".into()],
        vec!["1".into(), "A-01".into(), "PLAN".into(), "A1".into(), "".into()],
        vec!["2".into(), "A-02".into(), "ROOF".into(), "A1".into(), "".into()],
    ];
    assert!(
        cad_protocol::classify_grid_structure(&short_en_index, None, no_lexicon)
            .is_pure_columnar_record_table,
        "short 1-word English index must be columnar"
    );

    // 2. Even-column alternating KV form (2-col and 4-col, even under zero-lexicon ablation)
    //    must NOT be misclassified as a columnar record table.
    let kv_2col_unlisted: Vec<Vec<String>> = vec![
        vec!["施工图审查".into(), "中建一局".into()],
        vec!["工程总承包单位".into(), "华东监理".into()],
        vec!["合同编号".into(), "HT-2026-01".into()],
        vec!["建筑面积".into(), "12500m2".into()],
    ];
    assert!(
        !cad_protocol::classify_grid_structure(&kv_2col_unlisted, None, no_lexicon)
            .is_pure_columnar_record_table,
        "2-col unlisted KV form must never be classified as columnar record table"
    );

    let kv_4col_ablated: Vec<Vec<String>> = vec![
        vec!["PROJECT".into(), "Alpha".into(), "CLIENT".into(), "Beta".into()],
        vec!["DWG NO".into(), "E-101".into(), "REV".into(), "A".into()],
        vec!["SCALE".into(), "1:100".into(), "DATE".into(), "2026-01-01".into()],
    ];
    assert!(
        !cad_protocol::classify_grid_structure(&kv_4col_ablated, None, no_lexicon)
            .is_pure_columnar_record_table,
        "4-col alternating KV form under ablation must remain a form, not a record table"
    );

    // 3. 4-col GB signature grid (all plain text, no typed-column contrast) must remain a form.
    let sig_grid: Vec<Vec<String>> = vec![
        vec!["给排水".into(), "张三".into(), "暖通".into(), "李四".into()],
        vec!["电气".into(), "王五".into(), "结构".into(), "赵六".into()],
        vec!["建筑".into(), "陈七".into(), "景观".into(), "刘八".into()],
    ];
    assert!(
        !cad_protocol::classify_grid_structure(&sig_grid, None, no_lexicon)
            .is_pure_columnar_record_table,
        "4-col signature grid must not be misclassified as columnar record table"
    );

    // 4. Composite table (revision band stacked directly above title-block form):
    //    NOT pure columnar, ONLY the revision band rows are flagged as columnar.
    let composite: Vec<Vec<String>> = vec![
        vec!["No.".into(), "Description".into(), "Date".into()],
        vec!["A".into(), "ISSUED FOR REVIEW".into(), "12-05-2024".into()],
        vec!["B".into(), "ISSUED FOR CONSTRUCTION".into(), "20-06-2024".into()],
        vec!["DWG NO".into(), "A-101".into(), "1:100".into()],
    ];
    let p_comp = cad_protocol::classify_grid_structure(
        &composite,
        None,
        cad_protocol::exact_grid_tb_label,
    );
    assert!(!p_comp.is_pure_columnar_record_table);
    assert!(p_comp.columnar_header_rows[0]);
    assert!(p_comp.columnar_body_rows[1] && p_comp.columnar_body_rows[2]);
    assert!(!p_comp.row_in_columnar_band(3));
}

#[test]
fn test_issue117_frameless_corner_drawing_no_cross_validated_by_index_table() {
    use acadrust::entities::{EntityType, Line, Text};
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};
    use std::fs;

    let dir = std::env::temp_dir().join(format!("cadpeek_issue117_frames_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dxf_path = dir.join("multi_sheet_no_tb.dxf");

    let mut doc = CadDocument::new();
    let add_rect = |d: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64| {
        for &(ax, ay, bx, by) in &[
            (x0, y0, x1, y0),
            (x1, y0, x1, y1),
            (x1, y1, x0, y1),
            (x0, y1, x0, y0),
        ] {
            let mut l = Line::default();
            l.start = Vector3::new(ax, ay, 0.0);
            l.end = Vector3::new(bx, by, 0.0);
            d.add_entity(EntityType::Line(l)).unwrap();
        }
    };
    let add_line = |d: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64| {
        let mut l = Line::default();
        l.start = Vector3::new(x0, y0, 0.0);
        l.end = Vector3::new(x1, y1, 0.0);
        d.add_entity(EntityType::Line(l)).unwrap();
    };
    let add_text = |d: &mut CadDocument, x: f64, y: f64, h: f64, s: &str| {
        let mut t = Text::default();
        t.value = s.to_string();
        t.insertion_point = Vector3::new(x, y, 0.0);
        t.height = h;
        d.add_entity(EntityType::Text(t)).unwrap();
    };

    // Frame 1 (x=0..1000, y=0..700): Drawing index sheet with 4-row grid table
    add_rect(&mut doc, 0.0, 0.0, 1000.0, 700.0);
    add_text(&mut doc, 300.0, 620.0, 32.0, "给排水施工图图纸目录");
    let xs = [80.0, 180.0, 340.0, 660.0, 820.0];
    let ys = [560.0, 470.0, 380.0, 290.0];
    for &y in &ys {
        add_line(&mut doc, xs[0], y, xs[4], y);
    }
    for &x in &xs {
        add_line(&mut doc, x, ys[3], x, ys[0]);
    }
    let rows = [
        ["序号", "图号", "图名", "图纸规格"],
        ["1", "水施-01", "给排水设计总说明", "A2+1/2"],
        ["2", "水施-02", "一层给排水平面图", "A2+1/2"],
    ];
    for (r, row) in rows.iter().enumerate() {
        let cy = 0.5 * (ys[r] + ys[r + 1]);
        for (c, cell) in row.iter().enumerate() {
            add_text(&mut doc, xs[c] + 10.0, cy - 5.0, 12.0, cell);
        }
    }

    // Frame 2 (x=1200..2200, y=0..700): No bordered title block; isolated corner code 水施-01 + repeated size A2+1/2
    add_rect(&mut doc, 1200.0, 0.0, 2200.0, 700.0);
    add_text(&mut doc, 1300.0, 500.0, 16.0, "一、设计依据与给排水说明");
    add_text(&mut doc, 1300.0, 420.0, 12.0, "1. 管材选用镀锌钢管");
    add_text(&mut doc, 1300.0, 360.0, 12.0, "2. 管道试验压力 0.6MPa");
    add_text(&mut doc, 2020.0, 60.0, 20.0, "水施-01");
    add_text(&mut doc, 1920.0, 60.0, 14.0, "A2+1/2");

    // Frame 3 (x=2400..3400, y=0..700): No bordered title block; isolated corner code 水施-02
    add_rect(&mut doc, 2400.0, 0.0, 3400.0, 700.0);
    add_text(&mut doc, 2500.0, 500.0, 16.0, "一层给排水平面图");
    add_text(&mut doc, 2500.0, 420.0, 12.0, "生活给水干管 DN50");
    add_text(&mut doc, 2500.0, 360.0, 12.0, "污水立管 WL-1");
    add_text(&mut doc, 3220.0, 60.0, 20.0, "水施-02");

    DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();

    let out = batch_frames::detect_frames_rs(dxf_path.to_str().unwrap(), "Model", false)
        .expect("detect frames");
    assert_eq!(out.frames.len(), 3, "expected 3 frames, got {}", out.frames.len());

    // Frame 1: directory page must NOT have "图纸规格" as drawing_title
    assert_ne!(out.frames[0].drawing_title.as_deref(), Some("图纸规格"));

    // Frame 2 & 3: corner drawing_no cross-validated against index table, marked low confidence
    assert_eq!(out.frames[1].drawing_no.as_deref(), Some("水施-01"));
    assert_eq!(
        out.frames[1].drawing_no_source,
        Some("corner_text_index_cross_validated")
    );
    assert_eq!(out.frames[1].drawing_no_confidence, Some("low"));
    assert!(out.frames[1].title_block.is_none());

    assert_eq!(out.frames[2].drawing_no.as_deref(), Some("水施-02"));
    assert_eq!(
        out.frames[2].drawing_no_source,
        Some("corner_text_index_cross_validated")
    );
    assert_eq!(out.frames[2].drawing_no_confidence, Some("low"));
    assert!(out.frames[2].title_block.is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_issue76_canonical_block_expand_parity_across_pipelines() {
    use acadrust::entities::{EntityType, Insert, Line, Text};
    use acadrust::tables::{BlockRecord, Layer};
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};
    use std::collections::BTreeSet;
    use std::fs;

    let dir = std::env::temp_dir().join(format!("cadpeek_issue76_parity_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dxf_path = dir.join("deep_cycle_frozen.dxf");

    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN_LY");
    frozen.flags.frozen = true;
    doc.layers.add(frozen).unwrap();

    // 1. 66-level nested chain B_0 -> B_1 -> ... -> B_65 (exceeds MAX_BLOCK_DEPTH = 64)
    let depth_levels = MAX_BLOCK_DEPTH + 2;
    let mut blk_handles = Vec::with_capacity(depth_levels);
    for i in 0..depth_levels {
        let mut br = BlockRecord::new(format!("CHAIN_{i}"));
        br.handle = doc.allocate_handle();
        let h = br.handle;
        doc.block_records.add(br).unwrap();
        blk_handles.push(h);
    }
    for i in 0..depth_levels {
        let mut txt = Text::default();
        txt.value = format!("LVL_{i}");
        txt.insertion_point = Vector3::new(i as f64 * 10.0, 0.0, 0.0);
        txt.height = 3.0;
        txt.common.owner_handle = blk_handles[i];
        doc.add_entity(EntityType::Text(txt)).unwrap();

        let mut ln = Line::default();
        ln.start = Vector3::new(i as f64 * 10.0, 5.0, 0.0);
        ln.end = Vector3::new(i as f64 * 10.0 + 1.0, 5.0, 0.0);
        ln.common.owner_handle = blk_handles[i];
        doc.add_entity(EntityType::Line(ln)).unwrap();

        if i + 1 < depth_levels {
            let mut sub = Insert::new(format!("CHAIN_{}", i + 1), Vector3::ZERO);
            sub.common.owner_handle = blk_handles[i];
            doc.add_entity(EntityType::Insert(sub)).unwrap();
        }
    }
    doc.add_entity(EntityType::Insert(Insert::new("CHAIN_0", Vector3::ZERO)))
        .unwrap();

    // 2. Mutual 2-block cycle CYC_A <-> CYC_B
    let mut cyc_a = BlockRecord::new("CYC_A");
    cyc_a.handle = doc.allocate_handle();
    let cyc_a_h = cyc_a.handle;
    doc.block_records.add(cyc_a).unwrap();
    let mut cyc_b = BlockRecord::new("CYC_B");
    cyc_b.handle = doc.allocate_handle();
    let cyc_b_h = cyc_b.handle;
    doc.block_records.add(cyc_b).unwrap();

    let mut ct = Text::default();
    ct.value = "CYC_TEXT".to_string();
    ct.insertion_point = Vector3::new(0.0, 100.0, 0.0);
    ct.height = 3.0;
    ct.common.owner_handle = cyc_a_h;
    doc.add_entity(EntityType::Text(ct)).unwrap();
    let mut a_to_b = Insert::new("CYC_B", Vector3::ZERO);
    a_to_b.common.owner_handle = cyc_a_h;
    doc.add_entity(EntityType::Insert(a_to_b)).unwrap();
    let mut b_to_a = Insert::new("CYC_A", Vector3::ZERO);
    b_to_a.common.owner_handle = cyc_b_h;
    doc.add_entity(EntityType::Insert(b_to_a)).unwrap();
    doc.add_entity(EntityType::Insert(Insert::new("CYC_A", Vector3::ZERO)))
        .unwrap();

    // 3. Frozen-layer INSERT must be excluded identically across pipelines
    let mut fblk = BlockRecord::new("FROZEN_BLK");
    fblk.handle = doc.allocate_handle();
    let fblk_h = fblk.handle;
    doc.block_records.add(fblk).unwrap();
    let mut ft = Text::default();
    ft.value = "HIDDEN_FROZEN_TEXT".to_string();
    ft.insertion_point = Vector3::new(0.0, 200.0, 0.0);
    ft.height = 3.0;
    ft.common.owner_handle = fblk_h;
    doc.add_entity(EntityType::Text(ft)).unwrap();
    let mut fins = Insert::new("FROZEN_BLK", Vector3::ZERO);
    fins.common.layer = "FROZEN_LY".to_string();
    doc.add_entity(EntityType::Insert(fins)).unwrap();

    DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
    let pstr = dxf_path.to_str().unwrap();

    // inspect_impl vs scene_ir query MUST agree 100% on expanded levels, cycles, and frozen exclusions
    let ins = inspect_impl(pstr, "Model", false).expect("inspect deep+cycle+frozen");
    assert!(ins.depth_truncated_count >= 1, "expected depth truncation in inspect");
    assert!(ins.cycle_refs_count >= 1, "expected cycle detection in inspect");
    let ins_lvl: BTreeSet<String> = ins
        .texts
        .iter()
        .filter(|t| t.text.starts_with("LVL_"))
        .map(|t| t.text.clone())
        .collect();
    assert_eq!(
        ins_lvl.len(),
        MAX_BLOCK_DEPTH,
        "inspect must expand exactly MAX_BLOCK_DEPTH ({MAX_BLOCK_DEPTH}) nested levels, got {}",
        ins_lvl.len()
    );
    assert!(!ins.texts.iter().any(|t| t.text == "HIDDEN_FROZEN_TEXT"));
    assert!(ins.texts.iter().any(|t| t.text == "CYC_TEXT"));

    let any_text_types = ["ANY_TEXT".to_string()];
    let q = scene_ir::query_scene_entities_rs(
        pstr,
        "Model",
        &scene_ir::SceneQueryFilter {
            etypes: &any_text_types,
            ..Default::default()
        },
        false,
        500,
    )
    .expect("query ANY_TEXT deep+cycle+frozen");
    let q_lvl: BTreeSet<String> = q
        .entities
        .iter()
        .filter_map(|e| e.text.clone())
        .filter(|s| s.starts_with("LVL_"))
        .collect();
    assert_eq!(
        ins_lvl, q_lvl,
        "inspect and query diverged on MAX_BLOCK_DEPTH boundary (#76)"
    );
    assert!(!q
        .entities
        .iter()
        .any(|e| e.text.as_deref() == Some("HIDDEN_FROZEN_TEXT")));

    // doc_loader estimator must also remain bounded and deterministic
    let (est, _, _) = doc_loader::estimate_expanded_entities_with_clamped(&doc);
    assert!(est >= MAX_BLOCK_DEPTH as u64 && est < 10_000, "unexpected estimate {est}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_issue75_scene_ir_scale_invariance_micro_to_macro() {
    use acadrust::entities::{EntityType, LwPolyline, LwVertex, Wipeout};
    use acadrust::types::Vector2;
    use acadrust::CadDocument;

    // Test across 10 orders of magnitude: micro (1e-4), meters (1.0), mm (1e3), GIS/macro (1e6)
    for &s in &[1e-4_f64, 1.0, 1e3, 1e6] {
        // 1. Scale-relative point_in_polygon: square [0, s] x [0, s]
        let poly = [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]];
        assert!(
            scene_ir::point_in_polygon(0.5 * s, 0.5 * s, &poly),
            "scale {s}: center must be inside"
        );
        assert!(
            !scene_ir::point_in_polygon(1.01 * s, 0.5 * s, &poly),
            "scale {s}: point 1% outside must NOT be inside"
        );
        // Point outside by 2e-3 * s (which at s=1e-4 is 2e-7 < old hardcoded 1e-6!) MUST be outside
        assert!(
            !scene_ir::point_in_polygon(1.002 * s, 0.5 * s, &poly),
            "scale {s}: point 0.2% outside must NOT be swallowed by absolute 1e-6 tolerance"
        );

        // 2. Disjoint bbox partitioning at micro & macro scales: two squares separated by 0.05 * s
        let boxes = vec![
            [0.0, 0.0, s, s],
            [1.05 * s, 0.0, 2.05 * s, s],
        ];
        let groups = scene_ir::partition_disjoint_bbox_components(&boxes, 1e-4);
        assert_eq!(
            groups.len(),
            2,
            "scale {s}: disjoint squares must stay in 2 separate components"
        );

        // 3. Full NormalizedScene + WIPEOUT occlusion + closed-loop area conservation across scales
        let mut doc = CadDocument::new();
        // Bottom square [0, 10s] x [0, 10s], area = 100 * s^2 (will be occluded by wipeout)
        let mut hidden_sq = LwPolyline::new();
        hidden_sq.is_closed = true;
        for (x, y) in [
            (0.0, 0.0),
            (10.0 * s, 0.0),
            (10.0 * s, 10.0 * s),
            (0.0, 10.0 * s),
        ] {
            hidden_sq.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(hidden_sq)).unwrap();

        // Higher-draw-order WIPEOUT covering [-s, 11s] x [-s, 11s]
        let ring = [
            Vector2::new(-s, -s),
            Vector2::new(11.0 * s, -s),
            Vector2::new(11.0 * s, 11.0 * s),
            Vector2::new(-s, 11.0 * s),
            Vector2::new(-s, -s),
        ];
        doc.add_entity(EntityType::Wipeout(Wipeout::polygonal(&ring, 0.0)))
            .unwrap();

        // Visible unoccluded square [30s, 40s] x [0, 10s], area = 100 * s^2
        let mut vis_sq = LwPolyline::new();
        vis_sq.is_closed = true;
        for (x, y) in [
            (30.0 * s, 0.0),
            (40.0 * s, 0.0),
            (40.0 * s, 10.0 * s),
            (30.0 * s, 10.0 * s),
        ] {
            vis_sq.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(vis_sq)).unwrap();

        let scene = scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
        assert_eq!(
            scene.occluded_entities_count, 1,
            "scale {s}: WIPEOUT must occlude exactly 1 entity across micro/macro scales"
        );
        let loops = scene.closed_loops_all();
        let net = loops.total_net_area.expect("net area");
        let norm_area = net / (s * s);
        assert!(
            (norm_area - 100.0).abs() < 1e-3,
            "scale {s}: expected normalized net area 100.0, got {norm_area}"
        );
    }
}

/// `measure`'s `dynamic_bom_variants` groups exactly the placements `by_block` counts
/// (#1423): the shared scope follows layers, the region, nesting and the `--instances` filter.
#[test]
fn measure_insert_handles_follow_the_counted_block_scope() {
    let line = "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n10\n21\n10\n31\n0\n";
    let insert = |layer: &str, name: &str, x: f64| {
        format!("0\nINSERT\n8\n{layer}\n2\n{name}\n10\n{x}\n20\n0\n30\n0\n")
    };
    let block = |name: &str, body: &str| {
        format!(
            "0\nBLOCK\n8\n0\n2\n{name}\n70\n0\n10\n0\n20\n0\n30\n0\n3\n{name}\n1\n\n{body}0\nENDBLK\n8\n0\n"
        )
    };
    let blocks = block("DOOR", line) + &block("ROOM", &insert("0", "DOOR", 0.0));
    let entities =
        insert("A", "DOOR", 0.0) + &insert("B", "DOOR", 100.0) + &insert("A", "ROOM", 200.0);
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n{entities}0\nENDSEC\n0\nEOF\n"
    );
    let dir = std::env::temp_dir().join(format!("cadpeek_1423_scope_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("doors.dxf");
    fs::write(&path, dxf).unwrap();
    let p = path.to_str().unwrap();

    let handles = |layers: &[&str],
                   bbox: Option<(f64, f64, f64, f64)>,
                   instances: bool,
                   block: Option<&str>| {
        let layers: Vec<String> = layers.iter().map(|s| (*s).to_string()).collect();
        crate::measure_search::measure_insert_handles(
            p,
            &crate::measure_search::MeasureInsertScope {
                layout: "Model",
                auto_rotate: false,
                layers: &layers,
                bbox,
                instances,
                block,
            },
        )
        .expect("insert scope")
    };
    let counted = |layer: Option<&str>, bbox: Option<(f64, f64, f64, f64)>| {
        stats_impl(p, "Model", false, layer, bbox).expect("stats").total_inserts
    };

    // Whole drawing: three top-level placements plus the DOOR nested in ROOM.
    let all = handles(&[], None, false, None);
    assert_eq!(all.len(), 4);
    assert_eq!(all.len(), counted(None, None));
    // Positive: one layer (case-insensitive) and one region select what `by_block` counts.
    assert_eq!(handles(&["b"], None, false, None).len(), 1);
    assert_eq!(counted(Some("B"), None), 1);
    let window = Some((95.0, -5.0, 115.0, 15.0));
    assert_eq!(handles(&[], window, false, None).len(), 1);
    assert_eq!(counted(None, window), 1);
    // Negative: an unused layer or an empty region selects nothing, never the whole drawing.
    assert!(handles(&["NO_SUCH_LAYER"], None, false, None).is_empty());
    assert_eq!(counted(Some("NO_SUCH_LAYER"), None), 0);
    assert!(handles(&[], Some((5000.0, 5000.0, 6000.0, 6000.0)), false, None).is_empty());
    // `--instances` pages keep their own block filter (nested DOOR included).
    assert_eq!(handles(&[], None, true, Some("door")).len(), 3);
    assert!(handles(&[], None, true, Some("NO_SUCH_BLOCK")).is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// #1614: an anonymous `*U...` instance must report one canonical parent block name across
/// scene IR, `query --instances`, `measure` by_block and the dynamic-block enablers, whichever
/// source holds the parent relationship (INSERT extension dictionary Representation, INSERT
/// XData `AcDbBlockRepBTag`, or the native representation map when the block name index misses).
/// Unresolved anonymous instances keep `canonical_block = None` and static blocks stay static.
#[test]
fn test_issue1614_anonymous_dynamic_block_canonical_name_parity() {
    use acadrust::entities::{EntityType, Insert};
    use acadrust::objects::{
        BlockRepresentationData, Dictionary, DynamicBlockData, DynamicBlockObject, XRecord,
    };
    use acadrust::tables::{AppId, BlockRecord};
    use acadrust::types::Vector3;
    use acadrust::xdata::{ExtendedDataRecord, XDataValue};
    use acadrust::DxfWriter;

    const PARENT: &str = "DOOR_DYN";

    fn add_block(doc: &mut CadDocument, name: &str, anonymous: bool) -> Handle {
        let handle = doc.allocate_handle();
        let mut rec = BlockRecord::new(name);
        rec.handle = handle;
        rec.flags.anonymous = anonymous;
        doc.block_records.add(rec).unwrap();
        handle
    }

    /// Dynamic definition: block record + extension dictionary carrying an evaluation graph.
    fn add_dynamic_parent(doc: &mut CadDocument) -> Handle {
        let def = add_block(doc, PARENT, false);
        let dict_h = doc.allocate_handle();
        let graph_h = doc.allocate_handle();
        let mut dict = Dictionary::new();
        dict.handle = dict_h;
        dict.owner = def;
        dict.add_entry("ACAD_ENHANCEDBLOCK", graph_h);
        doc.objects.insert(dict_h, ObjectType::Dictionary(dict));
        doc.objects.insert(
            graph_h,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: graph_h,
                owner: dict_h,
                dxf_name: "ACAD_EVALUATION_GRAPH".to_string(),
                cpp_class_name: "AcDbEvalGraph".to_string(),
                data: DynamicBlockData::EvaluationGraph(Default::default()),
                ..Default::default()
            }),
        );
        def
    }

    /// Parent only in the INSERT extension dictionary's `DynamicBlockData::Representation`.
    fn with_xdict_representation() -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let parent = add_dynamic_parent(&mut doc);
        add_block(&mut doc, "*U1", true);
        let xdict_h = doc.allocate_handle();
        let rep_h = doc.allocate_handle();
        let mut ins = Insert::new("*U1", Vector3::ZERO);
        ins.common.xdictionary_handle = Some(xdict_h);
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.owner = ins_h;
        xdict.add_entry("AcDbBlockRepresentation", rep_h);
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
        doc.objects.insert(
            rep_h,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: rep_h,
                owner: xdict_h,
                dxf_name: "ACDB_BLOCKREPRESENTATION_DATA".to_string(),
                cpp_class_name: "AcDbBlockRepresentationData".to_string(),
                data: DynamicBlockData::Representation(BlockRepresentationData {
                    flags: 0,
                    block: parent,
                }),
                ..Default::default()
            }),
        );
        (doc, ins_h)
    }

    /// Parent only in the INSERT's own `AcDbBlockRepBTag` XData record.
    fn with_insert_xdata_tag() -> (CadDocument, Handle) {
        with_insert_xdata_tag_on("*U2")
    }

    /// Same, on an anonymous variant record named `raw`; `*B...` spellings (the real annotation
    /// sheet's `Drawing Title` variants) are anonymous records too, not named static blocks.
    fn with_insert_xdata_tag_on(raw: &str) -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let parent = add_dynamic_parent(&mut doc);
        add_block(&mut doc, raw, true);
        let mut app = AppId::new("AcDbBlockRepBTag");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let mut ins = Insert::new(raw, Vector3::ZERO);
        ins.common.extended_data.add_record(ExtendedDataRecord {
            application_name: "AcDbBlockRepBTag".to_string(),
            values: vec![XDataValue::Handle(parent)],
        });
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        (doc, ins_h)
    }

    /// Parent only through the native representation map (`block_representations`), which the
    /// INSERT reaches by handle rather than by a typed Representation object.
    fn with_native_representation_by_handle() -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let parent = add_dynamic_parent(&mut doc);
        add_block(&mut doc, "*U3", true);
        let xdict_h = doc.allocate_handle();
        let rep_h = doc.allocate_handle();
        let mut ins = Insert::new("*U3", Vector3::ZERO);
        ins.common.xdictionary_handle = Some(xdict_h);
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.owner = ins_h;
        xdict.add_entry("AcDbBlockRepresentation", rep_h);
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
        let mut xrec = XRecord::default();
        xrec.handle = rep_h;
        xrec.owner = xdict_h;
        doc.objects.insert(rep_h, ObjectType::XRecord(xrec));
        doc.block_representations.insert(rep_h, parent);
        (doc, ins_h)
    }

    /// Plain anonymous `*U4` with no representation or tag anywhere.
    fn with_unresolved_anonymous() -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        add_block(&mut doc, "*U4", true);
        let ins_h = doc
            .add_entity(EntityType::Insert(Insert::new("*U4", Vector3::ZERO)))
            .unwrap();
        (doc, ins_h)
    }

    fn with_static_block() -> (CadDocument, Handle) {
        with_static_block_spelled("STATIC_BLK")
    }

    /// Static block inserted under `spelling`; the block-record name index is case-insensitive,
    /// so a different-case spelling still resolves to the same (non-dynamic) `STATIC_BLK` record.
    fn with_static_block_spelled(spelling: &str) -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        add_block(&mut doc, "STATIC_BLK", false);
        let ins_h = doc
            .add_entity(EntityType::Insert(Insert::new(spelling, Vector3::ZERO)))
            .unwrap();
        (doc, ins_h)
    }

    let dir = std::env::temp_dir().join(format!("cadpeek_1614_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // The native `block_representations` map is in-memory only (it is not DXF round-tripped),
    // so only the two DXF-persisted sources are also checked through `measure` on disk.
    let positives = [
        ("xdict representation", with_xdict_representation(), "*U1", true),
        ("insert xdata tag", with_insert_xdata_tag(), "*U2", true),
        ("native rep by handle", with_native_representation_by_handle(), "*U3", false),
        ("*B variant xdata tag", with_insert_xdata_tag_on("*B9"), "*B9", true),
    ];
    for (i, (label, (doc, ins_h), raw, file_roundtrip)) in positives.into_iter().enumerate() {
        // Scene IR block instances.
        let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
        assert_eq!(scene.block_instances.len(), 1, "{label}: one placement");
        let row = &scene.block_instances[0];
        assert_eq!(row.block_name, PARENT, "{label}: scene block_name");
        assert_eq!(row.canonical_block.as_deref(), Some(PARENT), "{label}: scene canonical_block");
        assert_eq!(row.raw_block_name, raw, "{label}: scene raw_block_name");
        assert!(row.is_dynamic_block, "{label}: scene is_dynamic_block");

        // `query --instances` view of the same rows.
        let page = crate::scene_ir::list_block_instances_in_scene(&scene, None, None, None, 0);
        assert_eq!(page.instances.len(), 1, "{label}: query rows");
        assert_eq!(page.instances[0].block_name, PARENT, "{label}: query block_name");
        assert_eq!(page.instances[0].canonical_block.as_deref(), Some(PARENT), "{label}: query canonical_block");

        // Dynamic-block enablers see the same canonical name.
        let Some(EntityType::Insert(insert)) = doc.get_entity(ins_h) else {
            panic!("{label}: insert missing");
        };
        let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
        assert_eq!(info.canonical_block_name, PARENT, "{label}: enablers canonical_block_name");
        assert!(info.is_dynamic, "{label}: enablers is_dynamic");

        // `measure` by_block groups the placement under the parent name.
        if file_roundtrip {
            let path = dir.join(format!("positive_{i}.dxf"));
            DxfWriter::new(&doc).write_to_file(&path).unwrap();
            let st = stats_impl(path.to_str().unwrap(), "Model", false, None, None).expect("stats");
            let b = st
                .by_block
                .iter()
                .find(|b| b.block == PARENT)
                .unwrap_or_else(|| panic!("{label}: no by_block row for {PARENT}: {:?}", st.by_block));
            assert_eq!(b.canonical_block.as_deref(), Some(PARENT), "{label}: measure canonical_block");
            assert_eq!(b.dynamic_count, 1, "{label}: measure dynamic_count");
            assert_eq!(b.count, 1, "{label}: measure count");
        }
    }

    // Negative: an unresolved anonymous instance keeps the raw name and no canonical block.
    let (doc, _) = with_unresolved_anonymous();
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
    let row = &scene.block_instances[0];
    assert_eq!(row.block_name, "*U4");
    assert_eq!(row.canonical_block, None, "unresolved *U must not be a canonical name");
    assert!(row.is_dynamic_block);
    let page = crate::scene_ir::list_block_instances_in_scene(&scene, None, None, None, 0);
    assert_eq!(page.instances[0].canonical_block, None);
    let path = dir.join("negative_anon.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let st = stats_impl(path.to_str().unwrap(), "Model", false, None, None).expect("stats");
    let b = st.by_block.iter().find(|b| b.block == "*U4").expect("unresolved row");
    assert_eq!(b.canonical_block, None);

    // Negative: a static block is never reported as dynamic.
    let (doc, ins_h) = with_static_block();
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
    let row = &scene.block_instances[0];
    assert_eq!(row.block_name, "STATIC_BLK");
    assert_eq!(row.canonical_block, None);
    assert!(!row.is_dynamic_block, "static block must not be marked dynamic");
    let Some(EntityType::Insert(insert)) = doc.get_entity(ins_h) else {
        panic!("static insert missing");
    };
    let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
    assert!(!info.is_dynamic, "enablers must not mark a static block dynamic");
    let path = dir.join("negative_static.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let st = stats_impl(path.to_str().unwrap(), "Model", false, None, None).expect("stats");
    let b = st.by_block.iter().find(|b| b.block == "STATIC_BLK").expect("static row");
    assert_eq!(b.canonical_block, None);
    assert_eq!(b.dynamic_count, 0);

    // Negative: a static INSERT whose name differs from its record only by case resolves to the
    // same record handle, so it is neither dynamic nor given a canonical name in any pipeline.
    let (doc, ins_h) = with_static_block_spelled("static_blk");
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
    let row = &scene.block_instances[0];
    assert_eq!(row.block_name, "static_blk", "static case-variant keeps the raw spelling");
    assert_eq!(row.canonical_block, None, "static case-variant has no canonical block");
    assert!(!row.is_dynamic_block, "static case-variant must not be marked dynamic");
    let Some(EntityType::Insert(insert)) = doc.get_entity(ins_h) else {
        panic!("static case-variant insert missing");
    };
    let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
    assert!(!info.is_dynamic, "enablers must not mark a static case-variant dynamic");
    let path = dir.join("negative_static_case.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let st = stats_impl(path.to_str().unwrap(), "Model", false, None, None).expect("stats");
    let b = st
        .by_block
        .iter()
        .find(|b| b.block.eq_ignore_ascii_case("STATIC_BLK"))
        .expect("static case-variant row");
    assert_eq!(b.canonical_block, None);
    assert_eq!(b.dynamic_count, 0);

    /// `*U5` whose `AcDbBlockRepBTag` points at another anonymous record. The target is spelled
    /// `*u6` so the case-insensitive anonymous-name test is exercised on the recovered side too.
    fn with_tag_to_other_anonymous() -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let other = add_block(&mut doc, "*u6", true);
        add_block(&mut doc, "*U5", true);
        let mut app = AppId::new("AcDbBlockRepBTag");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let mut ins = Insert::new("*U5", Vector3::ZERO);
        ins.common.extended_data.add_record(ExtendedDataRecord {
            application_name: "AcDbBlockRepBTag".to_string(),
            values: vec![XDataValue::Handle(other)],
        });
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        (doc, ins_h)
    }

    // Negative: a definition handle naming another anonymous `*U...` record is not a recovered
    // parent. Scene IR and the enablers both keep the raw name (no `*u6`, no canonical block).
    let (doc, ins_h) = with_tag_to_other_anonymous();
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
    let row = &scene.block_instances[0];
    assert_eq!(row.block_name, "*U5", "scene must not adopt another anonymous record");
    assert_eq!(row.canonical_block, None, "anonymous target is not a canonical block");
    assert!(row.is_dynamic_block);
    let Some(EntityType::Insert(insert)) = doc.get_entity(ins_h) else {
        panic!("tagged anonymous insert missing");
    };
    let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
    assert_eq!(
        info.canonical_block_name, "*U5",
        "enablers must not adopt another anonymous record"
    );

    // Negative: a lower-case `*u8` spelling of an unresolved anonymous instance is still an
    // anonymous dynamic instance (block names are case-insensitive) with no canonical block.
    let mut doc = CadDocument::new();
    add_block(&mut doc, "*U8", true);
    doc.add_entity(EntityType::Insert(Insert::new("*u8", Vector3::ZERO)))
        .unwrap();
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
    let row = &scene.block_instances[0];
    assert_eq!(row.block_name, "*u8");
    assert_eq!(row.canonical_block, None, "lower-case unresolved *u is not canonical");
    assert!(row.is_dynamic_block, "lower-case *u is anonymous like *U");
    let path = dir.join("negative_anon_lower.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let st = stats_impl(path.to_str().unwrap(), "Model", false, None, None).expect("stats");
    let b = st
        .by_block
        .iter()
        .find(|b| b.block.eq_ignore_ascii_case("*U8"))
        .expect("lower-case anonymous row");
    assert_eq!(b.canonical_block, None, "measure: lower-case *u is not canonical");
    assert_eq!(b.dynamic_count, 1, "measure: lower-case *u counts as dynamic");

    /// Named static `STATIC_BLK` INSERT carrying a stale `AcDbBlockRepBTag` that points at another
    /// non-anonymous record: the dynamic `DOOR_DYN` definition, or a plain static `OTHER_BLK`.
    fn with_stale_tag_on_static(tag_dynamic: bool) -> (CadDocument, Handle, &'static str) {
        let mut doc = CadDocument::new();
        let (target, target_name) = if tag_dynamic {
            (add_dynamic_parent(&mut doc), PARENT)
        } else {
            (add_block(&mut doc, "OTHER_BLK", false), "OTHER_BLK")
        };
        add_block(&mut doc, "STATIC_BLK", false);
        let mut app = AppId::new("AcDbBlockRepBTag");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let mut ins = Insert::new("STATIC_BLK", Vector3::ZERO);
        ins.common.extended_data.add_record(ExtendedDataRecord {
            application_name: "AcDbBlockRepBTag".to_string(),
            values: vec![XDataValue::Handle(target)],
        });
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        (doc, ins_h, target_name)
    }

    // Negative: a stale tag on a named static INSERT never renames it or marks it dynamic, in
    // scene IR, `query --instances`, topology/geometry_audit (`resolve_effective_block_name_rs`),
    // the enablers, or `measure` after a DXF round trip (the INSERT XData tag is persisted).
    for tag_dynamic in [true, false] {
        let (doc, ins_h, target_name) = with_stale_tag_on_static(tag_dynamic);
        let label = format!("stale tag -> {target_name}");
        let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
        let row = &scene.block_instances[0];
        assert_eq!(row.block_name, "STATIC_BLK", "{label}: scene block_name");
        assert_eq!(row.raw_block_name, "STATIC_BLK", "{label}: scene raw_block_name");
        assert_eq!(row.canonical_block, None, "{label}: scene canonical_block");
        assert!(!row.is_dynamic_block, "{label}: scene must stay static");
        let page = crate::scene_ir::list_block_instances_in_scene(&scene, None, None, None, 0);
        assert_eq!(page.instances[0].block_name, "STATIC_BLK", "{label}: query block_name");
        assert_eq!(page.instances[0].canonical_block, None, "{label}: query canonical_block");
        let Some(EntityType::Insert(insert)) = doc.get_entity(ins_h) else {
            panic!("{label}: insert missing");
        };
        assert_eq!(
            crate::resolve_effective_block_name_rs(&doc, insert),
            ("STATIC_BLK".to_string(), false),
            "{label}: effective name"
        );
        let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
        assert_eq!(info.canonical_block_name, "STATIC_BLK", "{label}: enablers canonical_block_name");
        assert!(!info.is_dynamic, "{label}: enablers must stay static");
        let path = dir.join(format!("negative_stale_tag_{tag_dynamic}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let st = stats_impl(path.to_str().unwrap(), "Model", false, None, None).expect("stats");
        let b = st
            .by_block
            .iter()
            .find(|b| b.block == "STATIC_BLK")
            .unwrap_or_else(|| panic!("{label}: no STATIC_BLK row: {:?}", st.by_block));
        assert_eq!(b.canonical_block, None, "{label}: measure canonical_block");
        assert_eq!(b.dynamic_count, 0, "{label}: measure dynamic_count");
        assert_eq!(b.count, 1, "{label}: measure count");
        assert!(
            !st.by_block.iter().any(|b| b.block == target_name),
            "{label}: measure must not group under the tag target"
        );
    }

    // Positive: a named dynamic INSERT spelled in another case (`door_dyn` for record
    // `DOOR_DYN`) resolves to its own record handle and reports the record's spelling as the
    // canonical name everywhere, with the INSERT's own spelling kept as the raw name.
    let mut doc = CadDocument::new();
    add_dynamic_parent(&mut doc);
    let ins_h = doc
        .add_entity(EntityType::Insert(Insert::new("door_dyn", Vector3::ZERO)))
        .unwrap();
    let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene");
    let row = &scene.block_instances[0];
    assert_eq!(row.block_name, PARENT, "dynamic case-variant: scene block_name");
    assert_eq!(row.raw_block_name, "door_dyn", "dynamic case-variant: scene raw_block_name");
    assert_eq!(row.canonical_block.as_deref(), Some(PARENT), "dynamic case-variant: scene canonical_block");
    assert!(row.is_dynamic_block, "dynamic case-variant: scene is_dynamic_block");
    let page = crate::scene_ir::list_block_instances_in_scene(&scene, None, None, None, 0);
    assert_eq!(page.instances[0].block_name, PARENT, "dynamic case-variant: query block_name");
    assert_eq!(
        page.instances[0].canonical_block.as_deref(),
        Some(PARENT),
        "dynamic case-variant: query canonical_block"
    );
    let Some(EntityType::Insert(insert)) = doc.get_entity(ins_h) else {
        panic!("dynamic case-variant insert missing");
    };
    assert_eq!(
        crate::resolve_effective_block_name_rs(&doc, insert),
        (PARENT.to_string(), true),
        "dynamic case-variant: effective name"
    );
    let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
    assert_eq!(info.canonical_block_name, PARENT, "dynamic case-variant: enablers canonical_block_name");
    assert!(info.is_dynamic, "dynamic case-variant: enablers is_dynamic");

    let _ = fs::remove_dir_all(&dir);
}
