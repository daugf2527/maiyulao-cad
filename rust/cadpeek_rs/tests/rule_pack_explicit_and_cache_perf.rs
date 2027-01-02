//! Verification tests for Wave 1 PR-2A/2B:
//! 1. Explicit `RulePack` & `TitleBlockAliasMap` isolation across parallel Rayon workers (zero TLS bleed).
//! 2. B9 fix: `load_or_build_scene` / `QueryPage::counts` MUST NOT eagerly materialize `query_enrich`;
//!    `peek_cached_query_enrich` remains `None` until explicitly requested via `get_or_init_cached_query_enrich`.
//! 3. PaperSpace-scoped `CachedQueryEnrich::from_doc_for_layout` avoids scanning inactive `Model` space.

use std::sync::Arc;

use acadrust::entities::{Dimension, DimensionAligned, Line, Text, Underlay, UnderlayDefinition};
use acadrust::objects::ObjectType;
use acadrust::types::{Color, LineWeight, Vector3};
use acadrust::{CadDocument, DxfWriter, EntityType};
use cad_plugin_api::RulePack;
use rayon::prelude::*;

use _rust_core::{
    cad_protocol, clear_cad_doc_cache, domains, elicitation_eval, inspect_doc_rs_with_aliases,
    rule_pack_ctx, scene_ir, ProbeInfo,
};

fn build_temp_dxf_with_model_and_layout() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dxf_path = tmp.path().join("lazy_cache_test.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // mm

    // Populate Model space with lines and a text entity
    for i in 0..40 {
        let x = f64::from(i) * 100.0;
        let mut l = Line::from_coords(x, 0.0, 0.0, x + 80.0, 0.0, 0.0);
        l.common.layer = "MODEL_WALL".into();
        doc.add_entity(EntityType::Line(l)).expect("add model line");
    }
    let mut t = Text::default();
    t.value = "ROOM 101".into();
    t.height = 250.0;
    t.insertion_point = Vector3::new(200.0, 200.0, 0.0);
    t.common.layer = "MODEL_TEXT".into();
    doc.add_entity(EntityType::Text(Box::new(t))).expect("add model text");

    let writer = DxfWriter::new(&doc);
    writer.write_to_file(&dxf_path).expect("write dxf");
    (tmp, dxf_path)
}

fn build_pmi_doc_with_untoleranced_dim() -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 0; // unitless so pack.context.base_unit drives unit conversion

    let mut da = DimensionAligned::default();
    da.base.definition_point = Vector3::new(100.0, 0.0, 0.0);
    da.first_point = Vector3::new(0.0, 0.0, 0.0);
    da.second_point = Vector3::new(100.0, 0.0, 0.0);
    da.base.actual_measurement = 100.0;
    da.base.text = "100".into();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(da))))
        .expect("add aligned dim");

    let mut t = Text::default();
    t.value = "SHAFT BODY".into();
    t.height = 5.0;
    t.insertion_point = Vector3::new(50.0, 20.0, 0.0);
    doc.add_entity(EntityType::Text(Box::new(t))).expect("add text");
    doc
}

fn build_tb_grid_doc(custom_label: &str, drawing_no_val: &str) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;

    // Outer sheet border: [0, 0] -> [420, 297]
    for (x0, y0, x1, y1) in [
        (0.0, 0.0, 420.0, 0.0),
        (420.0, 0.0, 420.0, 297.0),
        (420.0, 297.0, 0.0, 297.0),
        (0.0, 297.0, 0.0, 0.0),
    ] {
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .expect("border line");
    }

    // Bottom-right 2x2 title block grid: x in [260, 340, 420], y in [0, 20, 40]
    for (x0, y0, x1, y1) in [
        (260.0, 0.0, 420.0, 0.0),
        (260.0, 20.0, 420.0, 20.0),
        (260.0, 40.0, 420.0, 40.0),
        (260.0, 0.0, 260.0, 40.0),
        (340.0, 0.0, 340.0, 40.0),
        (420.0, 0.0, 420.0, 40.0),
    ] {
        doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
            .expect("tb line");
    }

    for (x, y, val) in [
        (270.0, 28.0, custom_label),
        (350.0, 28.0, drawing_no_val),
        (270.0, 8.0, "SCALE"),
        (350.0, 8.0, "1:100"),
    ] {
        let mut txt = Text::default();
        txt.value = val.into();
        txt.height = 4.0;
        txt.insertion_point = Vector3::new(x, y, 0.0);
        doc.add_entity(EntityType::Text(Box::new(txt))).expect("tb text");
    }
    doc
}

#[test]
fn explicit_rule_packs_do_not_bleed_across_parallel_rayon_threads() {
    let pack_a = RulePack::from_json_str(
        r#"{
            "base_unit": "mm",
            "general_standard": "GB/T 1804-m",
            "titleblock_aliases": {
                "drawing_no": ["ARCHIVE REF ALPHA"]
            },
            "semantic_layers": {
                "wall": [{"layer": "0", "aci_color": 7, "min_lineweight_mm": 0.30}]
            }
        }"#,
    )
    .expect("parse pack_a");

    let pack_b = RulePack::from_json_str(
        r#"{
            "base_unit": "m",
            "general_standard": "ISO 2768-c",
            "titleblock_aliases": {
                "drawing_no": ["ARCHIVE REF BETA"]
            },
            "semantic_layers": {
                "axis": [{"layer": "0", "aci_color": 1, "linetype": "CENTER"}]
            }
        }"#,
    )
    .expect("parse pack_b");

    let aliases_a = rule_pack_ctx::compile_titleblock_aliases_arc(&pack_a).expect("aliases_a");
    let aliases_b = rule_pack_ctx::compile_titleblock_aliases_arc(&pack_b).expect("aliases_b");
    let pmi_doc = build_pmi_doc_with_untoleranced_dim();
    let tb_doc_a = build_tb_grid_doc("ARCHIVE REF ALPHA", "ALPHA-001");
    let tb_doc_b = build_tb_grid_doc("ARCHIVE REF BETA", "BETA-002");

    // Force work-stealing and thread reuse across a small Rayon thread pool.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .expect("build rayon pool");

    pool.install(|| {
        (0..48usize).into_par_iter().for_each(|i| match i % 3 {
            0 => {
                // Pack A: ALPHA matches, BETA does not; wall matches, axis does not; GB/T 1804-m
                assert_eq!(
                    cad_protocol::exact_tb_label_with_aliases(
                        "Archive Ref Alpha:",
                        Some(aliases_a.as_ref()),
                    ),
                    Some(("DRAWING NO", false))
                );
                assert!(
                    cad_protocol::exact_tb_label_with_aliases(
                        "ARCHIVE REF BETA",
                        Some(aliases_a.as_ref()),
                    )
                    .is_none()
                );
                assert_eq!(
                    rule_pack_ctx::resolve_semantic_layer(
                        &pack_a,
                        "0",
                        Some(7),
                        Some(0.35),
                        Some("CONTINUOUS"),
                        None,
                    ),
                    Some("wall")
                );
                assert!(
                    rule_pack_ctx::resolve_semantic_layer(
                        &pack_a,
                        "0",
                        Some(1),
                        Some(0.15),
                        Some("CENTER"),
                        None,
                    )
                    .is_none()
                );
                assert_eq!(rule_pack_ctx::model_unit_mm(Some(&pack_a), 0), Some(1.0));

                let ins = inspect_doc_rs_with_aliases(
                    "alpha.dxf",
                    &tb_doc_a,
                    ProbeInfo::default(),
                    "Model",
                    false,
                    false,
                    Some(Arc::clone(&aliases_a)),
                )
                .expect("inspect alpha");
                let tb = ins.title_block.expect("alpha title block");
                assert_eq!(tb.drawing_no.as_deref(), Some("ALPHA-001"));

                let pmi = domains::mcad::extract_pmi_from_doc_with_pack(
                    &pmi_doc,
                    "pmi_a.dxf",
                    "Model",
                    false,
                    Some(&pack_a),
                )
                .expect("pmi_a");
                assert_eq!(
                    pmi.general_tolerance_spec
                        .as_ref()
                        .map(|g| g.designation.as_str()),
                    Some("GB/T 1804-m")
                );
            }
            1 => {
                // Pack B: BETA matches, ALPHA does not; axis matches, wall does not; ISO 2768-c
                assert_eq!(
                    cad_protocol::exact_tb_label_with_aliases(
                        "Archive Ref Beta:",
                        Some(aliases_b.as_ref()),
                    ),
                    Some(("DRAWING NO", false))
                );
                assert!(
                    cad_protocol::exact_tb_label_with_aliases(
                        "ARCHIVE REF ALPHA",
                        Some(aliases_b.as_ref()),
                    )
                    .is_none()
                );
                assert_eq!(
                    rule_pack_ctx::resolve_semantic_layer(
                        &pack_b,
                        "0",
                        Some(1),
                        Some(0.15),
                        Some("CENTER"),
                        None,
                    ),
                    Some("axis")
                );
                assert!(
                    rule_pack_ctx::resolve_semantic_layer(
                        &pack_b,
                        "0",
                        Some(7),
                        Some(0.35),
                        Some("CONTINUOUS"),
                        None,
                    )
                    .is_none()
                );
                assert_eq!(rule_pack_ctx::model_unit_mm(Some(&pack_b), 0), Some(1000.0));

                let ins = inspect_doc_rs_with_aliases(
                    "beta.dxf",
                    &tb_doc_b,
                    ProbeInfo::default(),
                    "Model",
                    false,
                    false,
                    Some(Arc::clone(&aliases_b)),
                )
                .expect("inspect beta");
                let tb = ins.title_block.expect("beta title block");
                assert_eq!(tb.drawing_no.as_deref(), Some("BETA-002"));

                let pmi = domains::mcad::extract_pmi_from_doc_with_pack(
                    &pmi_doc,
                    "pmi_b.dxf",
                    "Model",
                    false,
                    Some(&pack_b),
                )
                .expect("pmi_b");
                assert_eq!(
                    pmi.general_tolerance_spec
                        .as_ref()
                        .map(|g| g.designation.as_str()),
                    Some("ISO 2768-c")
                );
            }
            _ => {
                // No pack: neither custom alias nor general standard leaks from sibling threads
                assert!(cad_protocol::exact_tb_label_with_aliases("ARCHIVE REF ALPHA", None).is_none());
                assert!(cad_protocol::exact_tb_label_with_aliases("ARCHIVE REF BETA", None).is_none());
                assert_eq!(rule_pack_ctx::model_unit_mm(None, 0), None);

                let pmi = domains::mcad::extract_pmi_from_doc_with_pack(
                    &pmi_doc,
                    "pmi_none.dxf",
                    "Model",
                    false,
                    None,
                )
                .expect("pmi_none");
                assert!(pmi.general_tolerance_spec.is_none());
            }
        });
    });
}

#[test]
fn explicit_joint_does_not_split_rooms_or_hide_other_layer_zero_walls() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // mm
    let mut line = |x1, y1, x2, y2, color| {
        let mut edge = Line::from_coords(x1, y1, 0., x2, y2, 0.);
        edge.common.layer = "0".into();
        edge.common.color = Color::Index(color);
        doc.add_entity(EntityType::Line(edge)).expect("add edge");
    };
    // 12 x 6 m interior, 200 mm outer walls and partition, 100 mm expansion joint.
    for pad in [0., 200.] {
        let (lo, right, top) = (-pad, 12000. + pad, 6000. + pad);
        for y in [lo, top] {
            line(lo, y, right, y, 7);
        }
        for x in [lo, right] {
            line(x, lo, x, top, 7);
        }
    }
    for (x, color) in [(3900., 1), (4000., 1), (7900., 7), (8100., 7)] {
        line(x, 0., x, 6000., color);
    }

    let areas = |pack| {
        let report = domains::aec_rooms::extract_virtual_rooms_from_doc_with_pack(
            &doc, "joint.dxf", "Model", false, None, pack,
        )
        .expect("measure rooms");
        assert!(!report.degradation.degraded, "{:?}", report.degradation);
        let mut areas: Vec<_> = report
            .virtual_rooms
            .iter()
            .map(|room| room.area_m2.expect("known millimetre units"))
            .collect();
        areas.sort_by(f64::total_cmp);
        areas
    };
    let joint = RulePack::from_toml_str(
        r#"[[semantic_layers.joint]]
layer = "0"
aci_color = 1"#,
    )
    .expect("joint rule");
    assert_eq!(areas(None), [23.4, 23.4, 23.4]);
    assert_eq!(areas(Some(&joint)), [23.4, 47.4]);
    assert_eq!(areas(None), [23.4, 23.4, 23.4]);
}

#[test]
fn load_or_build_scene_and_count_only_do_not_eagerly_materialize_query_enrich() {
    let (_tmp, dxf_path) = build_temp_dxf_with_model_and_layout();
    let path_str = dxf_path.to_str().expect("utf8 path");

    scene_ir::clear_scene_cache();
    clear_cad_doc_cache();

    // 1. Building NormalizedScene must NOT eagerly build CachedQueryEnrich (B9 fix).
    let scene = scene_ir::load_or_build_scene(path_str, "Model").expect("load_or_build_scene");
    assert!(scene.entities.len() >= 40);
    assert!(
        elicitation_eval::peek_cached_query_enrich(path_str, "Model", true).is_none(),
        "query_enrich MUST remain None immediately after load_or_build_scene"
    );
    assert!(
        elicitation_eval::peek_cached_query_enrich_for_file(path_str).is_none(),
        "peek_cached_query_enrich_for_file MUST remain None immediately after load_or_build_scene"
    );

    // 2. Running count-only query MUST also leave query_enrich unmaterialized.
    let counts = scene_ir::QueryPage::counts(
        path_str,
        "Model",
        true,
        None,
        &[],
        &[],
        None,
        false,
        false,
        None,
    )
    .expect("count-only query");
    assert!(counts["total"].as_u64().unwrap_or(0) >= 40);
    assert!(
        elicitation_eval::peek_cached_query_enrich(path_str, "Model", true).is_none(),
        "query --count-only MUST NOT trigger CachedQueryEnrich computation"
    );

    // 3. Only when query enrichment is actually requested does the OnceLock lazily fill.
    let qe1 = elicitation_eval::get_or_init_cached_query_enrich(path_str, "Model", true)
        .expect("lazy query_enrich init");
    assert!(
        qe1.query_summary.layer_distribution.contains_key("MODEL_WALL"),
        "lazy query_enrich summary should contain MODEL_WALL: {:?}",
        qe1.query_summary.layer_distribution
    );

    // 4. Subsequent peeks and calls return the exact same memoized Arc without recomputation.
    let qe2 = elicitation_eval::peek_cached_query_enrich(path_str, "Model", true)
        .expect("peek after lazy init");
    let qe3 = elicitation_eval::peek_cached_query_enrich_for_file(path_str)
        .expect("peek_for_file after lazy init");
    let qe4 = elicitation_eval::get_or_init_cached_query_enrich(path_str, "Model", true)
        .expect("second get_or_init");
    assert!(Arc::ptr_eq(&qe1, &qe2));
    assert!(Arc::ptr_eq(&qe1, &qe3));
    assert!(Arc::ptr_eq(&qe1, &qe4));
}

#[test]
fn paperspace_query_enrich_avoids_scanning_inactive_model_space() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;

    // Put heavy geometry on Model space layer "0"
    for i in 0..80 {
        let y = f64::from(i) * 10.0;
        let mut l = Line::from_coords(0.0, y, 0.0, 5000.0, y, 0.0);
        l.common.layer = "0".into();
        l.common.color = Color::from_index(7);
        l.common.line_weight = LineWeight::W0_35;
        doc.add_entity(EntityType::Line(l)).expect("add model line");
    }

    // Put 2 entities in default PaperSpace ("Layout1")
    for i in 0..2 {
        let mut l = Line::from_coords(0.0, f64::from(i) * 10.0, 0.0, 200.0, f64::from(i) * 10.0, 0.0);
        l.common.layer = "PS_TITLE".into();
        doc.add_paper_space_entity(EntityType::Line(l))
            .expect("add paperspace line");
    }

    let ps_enrich = elicitation_eval::CachedQueryEnrich::from_doc_for_layout(&doc, None, Some("Layout1"));
    assert_eq!(
        ps_enrich.query_summary.layer_distribution.get("PS_TITLE").copied(),
        Some(2),
        "PaperSpace summary should inspect Layout1 entities: {:?}",
        ps_enrich.query_summary.layer_distribution
    );
    assert!(
        !ps_enrich.query_summary.layer_distribution.contains_key("0"),
        "PaperSpace summary MUST NOT scan inactive Model space layer 0: {:?}",
        ps_enrich.query_summary.layer_distribution
    );
}

#[test]
fn query_enrich_resolves_underlays_next_to_the_host_drawing() {
    // The query path built its summary without the drawing path, so an underlay stored next
    // to the drawing was looked up relative to the process working directory and reported
    // missing.
    let tmp = tempfile::tempdir().expect("tempdir");
    let pdf = "query_enrich_host_dir_underlay.pdf";
    std::fs::write(tmp.path().join(pdf), b"%PDF-1.4\n").expect("write underlay");
    let mut doc = CadDocument::new();
    let definition = doc.allocate_handle();
    let mut def = UnderlayDefinition::pdf(pdf, "1");
    def.handle = definition;
    doc.objects.insert(definition, ObjectType::UnderlayDefinition(def));
    let mut underlay = Underlay::pdf();
    underlay.definition_handle = definition;
    doc.add_entity(EntityType::Underlay(Box::new(underlay))).expect("add underlay");

    let host = tmp.path().join("host.dxf");
    let with_host =
        elicitation_eval::CachedQueryEnrich::from_doc_for_layout(&doc, Some(&host), None);
    assert!(
        with_host.query_summary.missing_underlays.is_empty(),
        "underlay next to the host drawing reported missing: {:?}",
        with_host.query_summary.missing_underlays
    );
    let without_host = elicitation_eval::CachedQueryEnrich::from_doc_for_layout(&doc, None, None);
    assert_eq!(without_host.query_summary.missing_underlays, [pdf]);
}
