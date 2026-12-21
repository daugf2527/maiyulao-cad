use cad_plugin_api::{
    diagnose_scene_ambiguities, diagnose_scene_ambiguities_with_pack,
    discover_context_for_drawing_bounded, find_command_spec, generate_cli_schema_json,
    generate_command_cli_schema_json, generate_mcp_tools_list, infer_unit_posteriors,
    save_or_merge_context_toml, validate_mcp_flat_schema, verify_cli_mcp_flag_parity,
    AnalyzerRegistry, AnonymousBlockStat, CalibratedDimStats, CanonicalPrimitiveDto,
    ComplianceRule, CustomDomainReport, CustomEntityRawView, CustomObjectEnabler,
    DomainAnalysisReport, DomainAnalyzer, ElicitationCollector,
    ElicitationOption, ElicitationQuestion, EnablerOutput, EnablerRegistry, FrameSummaryBrief,
    GapHistogramBucket, McpProfile, ProjectContext, ResolutionHint, RulePack, RulePackMeta,
    SceneSummaryView, SemanticLayerRule, VerbKind, ZeroLayerStyleCluster, COMMAND_SPECS,
    CONFIDENCE_CONTEXT_VERIFIED, CONTEXT_FILE_NAME, MAX_ELICITATION_QUESTIONS,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
static CWD_TEST_LOCK: Mutex<()> = Mutex::new(());

struct CurrentDirGuard {
    original: PathBuf,
}

impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original);
    }
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "cad_plugin_api_test_{}_{}_{}",
        label,
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

// ---------------------------------------------------------------------------
// B1 Tests: CustomObjectEnabler & EnablerRegistry
// ---------------------------------------------------------------------------

struct MockTarchWallEnabler;

impl CustomObjectEnabler for MockTarchWallEnabler {
    fn id(&self) -> &'static str {
        "enabler-tarch-wall"
    }

    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool {
        dxf_name.eq_ignore_ascii_case("TCH_WALL") || cpp_class_name.contains("TchWall")
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let mut props = BTreeMap::new();
        props.insert("wall_thickness_mm".to_string(), json!(240.0));
        props.insert("source_layer".to_string(), json!(raw.layer));
        EnablerOutput {
            primitives: vec![CanonicalPrimitiveDto::Polyline2D {
                points: vec![[0.0, 0.0], [5000.0, 0.0], [5000.0, 240.0], [0.0, 240.0]],
                bulges: vec![],
                closed: true,
                layer: Some(raw.layer.clone()),
                aci_color: Some(7),
                lineweight_mm: Some(0.35),
                linetype: Some("CONTINUOUS".to_string()),
            }],
            semantic_props: props,
            warnings: vec![],
        }
    }
}

#[test]
fn test_b1_enabler_registry_deterministic_lookup_and_batch_decode() {
    let mut reg = EnablerRegistry::new();
    assert!(reg.is_empty());
    reg.register(MockTarchWallEnabler);
    // Re-registering same ID replaces in-place without duplicating
    reg.register(MockTarchWallEnabler);
    assert_eq!(reg.len(), 1);
    assert_eq!(reg.ids(), vec!["enabler-tarch-wall"]);

    let matched = CustomEntityRawView {
        handle: 0x1A2B,
        dxf_name: "TCH_WALL".to_string(),
        cpp_class_name: "AcDbTchWall".to_string(),
        layer: "WALL".to_string(),
        raw_graphics_primitives: vec![],
        xdata: BTreeMap::new(),
        raw_bytes: vec![0xDE, 0xAD],
        ..Default::default()
    };
    let unmatched_with_proxy = CustomEntityRawView {
        handle: 0x1A2C,
        dxf_name: "UNKNOWN_CUSTOM".to_string(),
        cpp_class_name: "AcDbVendorFoo".to_string(),
        layer: "0".to_string(),
        raw_graphics_primitives: vec![CanonicalPrimitiveDto::Line {
            start: [0.0, 0.0],
            end: [100.0, 0.0],
            layer: Some("0".to_string()),
            aci_color: Some(7),
            lineweight_mm: None,
            linetype: None,
        }],
        xdata: BTreeMap::new(),
        raw_bytes: vec![],
        ..Default::default()
    };

    let records = reg.decode_batch(&[matched, unmatched_with_proxy]);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].enabler_id.as_deref(), Some("enabler-tarch-wall"));
    assert_eq!(records[0].output.primitives.len(), 1);
    assert_eq!(
        records[0].output.semantic_props.get("wall_thickness_mm"),
        Some(&json!(240.0))
    );

    assert_eq!(records[1].enabler_id, None);
    assert_eq!(records[1].output.primitives.len(), 1);
    assert!(!records[1].output.warnings.is_empty());
}

// ---------------------------------------------------------------------------
// B1 Tests: DomainAnalyzer & AnalyzerRegistry
// ---------------------------------------------------------------------------

struct MockAecAnalyzer;

impl DomainAnalyzer for MockAecAnalyzer {
    fn domain_id(&self) -> &'static str {
        "aec_arch"
    }

    fn auto_detect_score(&self, scene: &SceneSummaryView) -> f32 {
        if scene.custom_classes.iter().any(|c| c.starts_with("TCH_")) {
            0.96
        } else {
            0.40
        }
    }

    fn analyze(
        &self,
        scene: &SceneSummaryView,
        pack: &RulePack,
        elicit: &mut ElicitationCollector,
    ) -> DomainAnalysisReport {
        if pack.context.closure_policy.is_none() && !scene.gap_histogram.is_empty() {
            elicit.push(ElicitationQuestion {
                id: "closure_policy".to_string(),
                question_zh: "请确认房间闭合策略".to_string(),
                question_en: "Confirm room closure policy".to_string(),
                evidence_summary: "Detected parallel-wall openings".to_string(),
                recommended_option: ElicitationOption {
                    value: "aec_virtual_rooms".to_string(),
                    label: "aec_virtual_rooms (Recommended)".to_string(),
                    recommended: true,
                    posterior: Some(0.91),
                    evidence: None,
                },
                options: vec![ElicitationOption {
                    value: "strict_closed".to_string(),
                    label: "strict_closed".to_string(),
                    recommended: false,
                    posterior: None,
                    evidence: None,
                }],
                resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                priority_score: 95.0,
                requested_schema: json!({
                    "type": "object",
                    "properties": {
                        "closure_policy": {
                            "type": "string",
                            "enum": ["aec_virtual_rooms", "strict_closed"],
                            "default": "aec_virtual_rooms"
                        }
                    },
                    "required": ["closure_policy"]
                }),
            });
        }
        let mut metrics = BTreeMap::new();
        metrics.insert("frame_count".to_string(), json!(scene.detected_frame_count));
        metrics.insert(
            "unit_verified".to_string(),
            json!(pack.unit_conversion().is_some()),
        );
        DomainAnalysisReport::Custom(CustomDomainReport {
            domain: "aec_arch".to_string(),
            metrics,
        })
    }
}

#[test]
fn test_b1_domain_analyzer_registry_read_only_and_elicitation_collection() {
    let mut reg = AnalyzerRegistry::new();
    reg.register(MockAecAnalyzer);
    assert_eq!(reg.domain_ids(), vec!["aec_arch"]);

    let scene = SceneSummaryView {
        custom_classes: vec!["TCH_WALL".to_string()],
        detected_frame_count: 1,
        gap_histogram: vec![GapHistogramBucket {
            gap_min: 850.0,
            gap_max: 950.0,
            count: 6,
            between_parallel_lines_ratio: 0.9,
        }],
        ..SceneSummaryView::default()
    };

    let scores = reg.score_all(&scene);
    assert!(*scores.get("aec_arch").unwrap() > 0.90);

    let mut collector = ElicitationCollector::new(VerbKind::Measure);
    let out = reg
        .analyze_domain("aec_arch", &scene, &RulePack::default(), &mut collector)
        .expect("aec analyzer ran");
    assert_eq!(out.domain_id(), "aec_arch");
    let wire = serde_json::to_value(&out).expect("serialize custom domain report");
    assert_eq!(wire["domain"], "aec_arch");
    assert_eq!(wire["frame_count"], 1);
    let roundtrip: DomainAnalysisReport =
        serde_json::from_value(wire).expect("deserialize custom domain report");
    assert_eq!(roundtrip, out);

    let env = collector.finish().expect("elicitation produced");
    assert!(!env.blocking);
    assert_eq!(env.questions.len(), 1);
    assert_eq!(env.questions[0].id, "closure_policy");
    assert!(env.questions[0].options[0].recommended);
}

// ---------------------------------------------------------------------------
// B2 Tests: 4 Iron Laws + All 8 High-Entropy Elicitation Scenarios
// ---------------------------------------------------------------------------

#[test]
fn test_b2_iron_law_self_consistent_silence_and_render_never_asks_units() {
    // 1. Clean scene with $INSUNITS = 4 (mm) and high domain confidence -> silence on Measure & Audit
    let mut domain_scores = BTreeMap::new();
    domain_scores.insert("aec_arch".to_string(), 0.95);
    let clean_scene = SceneSummaryView {
        sheet_bbox: Some([0.0, 0.0, 84100.0, 59400.0]),
        insunits: 4,
        median_text_height: Some(300.0),
        domain_scores,
        detected_frame_count: 1,
        text_count: 120,
        ..SceneSummaryView::default()
    };
    let empty_ctx = ProjectContext::default();
    assert!(diagnose_scene_ambiguities(VerbKind::Measure, &clean_scene, &empty_ctx).is_none());
    assert!(diagnose_scene_ambiguities(VerbKind::Audit, &clean_scene, &empty_ctx).is_none());

    // 2. Unitless scene ($INSUNITS=0) on Render -> NEVER asks unit questions!
    let unitless_scene = SceneSummaryView {
        sheet_bbox: Some([0.0, 0.0, 84100.0, 59400.0]),
        insunits: 0,
        median_text_height: Some(300.0),
        detected_frame_count: 1,
        ..SceneSummaryView::default()
    };
    assert!(
        diagnose_scene_ambiguities(VerbKind::Render, &unitless_scene, &empty_ctx).is_none(),
        "Render must NEVER ask unit or domain questions"
    );
}

#[test]
fn test_b2_scenario_2_bayesian_unit_posteriors_mm_m_and_inch() {
    // ISO A1 at 1:100 in mm: 84100 x 59400 with text_h = 300 -> recommends "mm" with p >= 0.90
    let mm_report = infer_unit_posteriors(Some([0.0, 0.0, 84100.0, 59400.0]), Some(300.0));
    assert_eq!(mm_report.best_unit, "mm");
    assert!(
        mm_report.best_posterior >= 0.90,
        "expected mm posterior >= 0.90, got {:.4} ({})",
        mm_report.best_posterior,
        mm_report.evidence_summary
    );
    let sum_mm: f64 = mm_report.ranked.iter().map(|r| r.posterior).sum();
    assert!((sum_mm - 1.0).abs() < 1e-6);

    // ISO A1 at 1:100 in m: 84.1 x 59.4 with text_h = 0.3 -> recommends "m" with p >= 0.90
    let m_report = infer_unit_posteriors(Some([0.0, 0.0, 84.1, 59.4]), Some(0.3));
    assert_eq!(m_report.best_unit, "m");
    assert!(
        m_report.best_posterior >= 0.90,
        "expected m posterior >= 0.90, got {:.4} ({})",
        m_report.best_posterior,
        m_report.evidence_summary
    );

    // ANSI D at 1:1 in inches: 34.0 x 22.0 with text_h = 0.125 -> recommends "inch"
    // (note: 34ft at 1:12 is geometrically isomorphic to 34in at 1:1, so inch + foot dominate >= 0.95)
    let in_report = infer_unit_posteriors(Some([0.0, 0.0, 34.0, 22.0]), Some(0.125));
    assert_eq!(in_report.best_unit, "inch");
    assert!(in_report.best_posterior >= 0.60);
    let imperial_mass: f64 = in_report
        .ranked
        .iter()
        .filter(|r| r.unit == "inch" || r.unit == "foot")
        .map(|r| r.posterior)
        .sum();
    assert!(
        imperial_mass >= 0.95,
        "expected imperial posterior mass >= 0.95, got {:.4}",
        imperial_mass
    );
}

#[test]
fn test_b2_scenario_1_domain_and_scenario_2_base_unit_mcp_flat_schema() {
    let mut scores = BTreeMap::new();
    scores.insert("aec_arch".to_string(), 0.52);
    scores.insert("mcad_part".to_string(), 0.48);

    let scene = SceneSummaryView {
        sheet_bbox: Some([0.0, 0.0, 84100.0, 59400.0]),
        insunits: 0,
        median_text_height: Some(300.0),
        domain_scores: scores,
        detected_frame_count: 1,
        ..SceneSummaryView::default()
    };

    let env = diagnose_scene_ambiguities(VerbKind::Measure, &scene, &ProjectContext::default())
        .expect("should emit domain and base_unit questions");
    assert!(!env.blocking);
    let ids: Vec<&str> = env.questions.iter().map(|q| q.id.as_str()).collect();
    assert!(ids.contains(&"base_unit"));
    assert!(ids.contains(&"domain"));

    for q in &env.questions {
        validate_mcp_flat_schema(&q.requested_schema).expect("strictly flat MCP schema");
        assert!(q.recommended_option.recommended);
        assert_eq!(q.options[0].value, q.recommended_option.value);
        assert!(q.options[0].recommended);
    }

    let unit_q = env.questions.iter().find(|q| q.id == "base_unit").unwrap();
    assert_eq!(unit_q.recommended_option.value, "mm");
    assert!(unit_q.recommended_option.posterior.unwrap() >= 0.90);

    // Check MCP elicitation/create payload helper
    let mcp_payloads = env.to_mcp_elicitation_create_params();
    assert_eq!(mcp_payloads.len(), env.questions.len());
    for payload in &mcp_payloads {
        assert!(payload.get("message").and_then(Value::as_str).is_some());
        validate_mcp_flat_schema(&payload["requestedSchema"]).unwrap();
    }
}

#[test]
fn test_b2_scenario_3_zero_layer_style_clustering() {
    let mut layers = BTreeMap::new();
    layers.insert("0".to_string(), 870);
    layers.insert("Defpoints".to_string(), 130);

    let scene = SceneSummaryView {
        insunits: 4,
        layer_distribution: layers,
        zero_layer_style_histogram: vec![
            ZeroLayerStyleCluster {
                aci_color: 7,
                lineweight_bucket_mm: 0.35,
                linetype: "CONTINUOUS".to_string(),
                entity_count: 600,
                parallel_pair_ratio: 0.72,
                long_line_ratio: 0.10,
            },
            ZeroLayerStyleCluster {
                aci_color: 1,
                lineweight_bucket_mm: 0.18,
                linetype: "CENTER".to_string(),
                entity_count: 150,
                parallel_pair_ratio: 0.0,
                long_line_ratio: 0.85,
            },
            ZeroLayerStyleCluster {
                aci_color: 3,
                lineweight_bucket_mm: 0.13,
                linetype: "CONTINUOUS".to_string(),
                entity_count: 120,
                parallel_pair_ratio: 0.05,
                long_line_ratio: 0.05,
            },
        ],
        ..SceneSummaryView::default()
    };

    let env = diagnose_scene_ambiguities(VerbKind::Inspect, &scene, &ProjectContext::default())
        .expect("should emit layer_style_mapping");
    assert_eq!(env.questions.len(), 1);
    let q = &env.questions[0];
    assert_eq!(q.id, "layer_style_mapping");
    assert!(q.recommended_option.value.contains("cluster_0=wall"));
    assert!(q.recommended_option.value.contains("cluster_1=axis"));
    assert!(q.recommended_option.value.contains("cluster_2=dimension"));
    validate_mcp_flat_schema(&q.requested_schema).unwrap();

    // Once semantic_layers exist in RulePack, Scenario 3 goes silent!
    let mut pack = RulePack::default();
    pack.semantic_layers.insert(
        "wall".to_string(),
        vec![SemanticLayerRule {
            layer: Some("0".to_string()),
            aci_color: Some(7),
            min_lineweight_mm: Some(0.30),
            ..SemanticLayerRule::default()
        }],
    );
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Inspect, &scene, &pack).is_none());
}

#[test]
fn test_b2_scenario_4_closure_policy_micro_gaps_and_doorways() {
    let mut scores = BTreeMap::new();
    scores.insert("aec_arch".to_string(), 0.92);

    // Doorway peak 800..1000mm between parallel walls -> recommends aec_virtual_rooms
    let scene_doorways = SceneSummaryView {
        insunits: 4,
        domain_scores: scores.clone(),
        gap_histogram: vec![GapHistogramBucket {
            gap_min: 850.0,
            gap_max: 950.0,
            count: 14,
            between_parallel_lines_ratio: 0.85,
        }],
        ..SceneSummaryView::default()
    };
    let env_door =
        diagnose_scene_ambiguities(VerbKind::Measure, &scene_doorways, &ProjectContext::default())
            .expect("doorway closure question");
    assert_eq!(env_door.questions[0].id, "closure_policy");
    assert_eq!(env_door.questions[0].recommended_option.value, "aec_virtual_rooms");
    validate_mcp_flat_schema(&env_door.questions[0].requested_schema).unwrap();

    // Micro-gap peak 0.8mm -> recommends snap_micro_gaps
    let scene_micro = SceneSummaryView {
        insunits: 4,
        domain_scores: scores,
        gap_histogram: vec![GapHistogramBucket {
            gap_min: 0.2,
            gap_max: 1.2,
            count: 22,
            between_parallel_lines_ratio: 0.0,
        }],
        ..SceneSummaryView::default()
    };
    let env_micro =
        diagnose_scene_ambiguities(VerbKind::Measure, &scene_micro, &ProjectContext::default())
            .expect("micro-gap closure question");
    assert_eq!(env_micro.questions[0].recommended_option.value, "snap_micro_gaps");
}

#[test]
fn test_b2_scenario_5_general_standard_mcad_and_aec_struct() {
    // 5a: MCAD untoleranced dims without GB/T 1804 / ISO 2768 note
    let mut mcad_scores = BTreeMap::new();
    mcad_scores.insert("mcad_part".to_string(), 0.94);
    let mcad_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: mcad_scores,
        calibrating_dim_stats: CalibratedDimStats {
            total_dims: 38,
            has_untoleranced_dims: true,
            has_general_tolerance_note: false,
            ..CalibratedDimStats::default()
        },
        ..SceneSummaryView::default()
    };
    let env_mcad =
        diagnose_scene_ambiguities(VerbKind::Audit, &mcad_scene, &ProjectContext::default())
            .expect("mcad general_standard question");
    assert_eq!(env_mcad.questions[0].id, "general_standard");
    assert_eq!(env_mcad.questions[0].recommended_option.value, "GB/T 1804-m");
    validate_mcp_flat_schema(&env_mcad.questions[0].requested_schema).unwrap();

    // 5b: AEC Struct missing seismic grade
    let mut struct_scores = BTreeMap::new();
    struct_scores.insert("aec_struct".to_string(), 0.93);
    let struct_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: struct_scores,
        calibrating_dim_stats: CalibratedDimStats {
            has_seismic_grade_note: false,
            ..CalibratedDimStats::default()
        },
        ..SceneSummaryView::default()
    };
    let env_struct =
        diagnose_scene_ambiguities(VerbKind::Audit, &struct_scene, &ProjectContext::default())
            .expect("aec_struct seismic_grade question");
    assert_eq!(env_struct.questions[0].id, "seismic_grade");
    assert_eq!(env_struct.questions[0].recommended_option.value, "二级");
    validate_mcp_flat_schema(&env_struct.questions[0].requested_schema).unwrap();
}

#[test]
fn test_b2_scenario_6_anonymous_block_meaning() {
    let mut scores = BTreeMap::new();
    scores.insert("mep_water_hvac".to_string(), 0.91);
    let mut anon = BTreeMap::new();
    anon.insert(
        "A$C4F19B2".to_string(),
        AnonymousBlockStat {
            count: 86,
            matched_legend: false,
            bbox_size: Some([450.0, 450.0]),
            preview_path: Some("preview_A_C4F19B2.jpg".to_string()),
        },
    );
    anon.insert(
        "A$C_SMALL".to_string(),
        AnonymousBlockStat {
            count: 2, // below threshold of 5
            matched_legend: false,
            bbox_size: None,
            preview_path: None,
        },
    );

    let scene = SceneSummaryView {
        insunits: 4,
        domain_scores: scores,
        anonymous_block_frequency: anon,
        ..SceneSummaryView::default()
    };

    let env = diagnose_scene_ambiguities(VerbKind::Measure, &scene, &ProjectContext::default())
        .expect("anonymous block question");
    assert_eq!(env.questions.len(), 1);
    let q = &env.questions[0];
    assert_eq!(q.id, "anonymous_block_meaning");
    assert_eq!(q.resolution_hint, ResolutionHint::AskUser);
    assert!(q.evidence_summary.contains("A$C4F19B2"));
    assert!(!q.evidence_summary.contains("A$C_SMALL"));
    validate_mcp_flat_schema(&q.requested_schema).unwrap();
}

#[test]
fn test_b2_scenario_7_multi_frame_and_headerless_titleblock() {
    // 7a: Multi-frame drawing
    let multi_scene = SceneSummaryView {
        insunits: 4,
        detected_frame_count: 3,
        frames_brief: vec![
            FrameSummaryBrief {
                frame_id: "F01".to_string(),
                bbox: [0.0, 0.0, 84100.0, 59400.0],
                title_hint: Some("1F Plan".to_string()),
            },
            FrameSummaryBrief {
                frame_id: "F02".to_string(),
                bbox: [90000.0, 0.0, 174100.0, 59400.0],
                title_hint: Some("2F Plan".to_string()),
            },
        ],
        ..SceneSummaryView::default()
    };
    let env_mf =
        diagnose_scene_ambiguities(VerbKind::Inspect, &multi_scene, &ProjectContext::default())
            .expect("multi_frame_target question");
    assert_eq!(env_mf.questions[0].id, "multi_frame_target");
    assert_eq!(env_mf.questions[0].recommended_option.value, "all");
    validate_mcp_flat_schema(&env_mf.questions[0].requested_schema).unwrap();

    // 7b: Headerless 3-cell titleblock
    let tb_scene = SceneSummaryView {
        insunits: 4,
        detected_frame_count: 1,
        headerless_titleblock_cells: vec![
            "二层平面图".to_string(),
            "JS-02".to_string(),
            "2026.11".to_string(),
        ],
        ..SceneSummaryView::default()
    };
    let env_tb =
        diagnose_scene_ambiguities(VerbKind::Inspect, &tb_scene, &ProjectContext::default())
            .expect("headerless titleblock question");
    assert_eq!(env_tb.questions[0].id, "titleblock_slot_map");
    validate_mcp_flat_schema(&env_tb.questions[0].requested_schema).unwrap();
}

#[test]
fn test_b2_scenario_8_missing_assets_and_r14_encoding() {
    // 8a: Missing SHX + blocked XREF
    let asset_scene = SceneSummaryView {
        insunits: 4,
        missing_shx_fonts: vec!["tssdeng.shx".to_string()],
        blocked_xrefs: vec!["../shared/grid.dwg".to_string()],
        ..SceneSummaryView::default()
    };
    let env_assets =
        diagnose_scene_ambiguities(VerbKind::Render, &asset_scene, &ProjectContext::default())
            .expect("missing assets question even on Render");
    assert_eq!(env_assets.questions[0].id, "missing_assets_or_encoding");
    assert_eq!(env_assets.questions[0].resolution_hint, ResolutionHint::AskUser);
    assert!(env_assets.questions[0].evidence_summary.contains("tssdeng.shx"));
    validate_mcp_flat_schema(&env_assets.questions[0].requested_schema).unwrap();

    // 8b: R14 ANSI_1252 high-byte encoding ambiguity
    let enc_scene = SceneSummaryView {
        insunits: 4,
        dwg_codepage: Some("ANSI_1252".to_string()),
        r14_high_byte_suspicion: true,
        ..SceneSummaryView::default()
    };
    let env_enc =
        diagnose_scene_ambiguities(VerbKind::Inspect, &enc_scene, &ProjectContext::default())
            .expect("encoding question");
    assert_eq!(env_enc.questions[0].id, "missing_assets_or_encoding");
    assert_eq!(env_enc.questions[0].recommended_option.value, "GB18030");
    validate_mcp_flat_schema(&env_enc.questions[0].requested_schema).unwrap();
}

#[test]
fn test_b2_iron_law_information_gain_cap_at_3_and_flat_schema_rejection() {
    // Trigger 6+ simultaneous ambiguities on Measure
    let mut layers = BTreeMap::new();
    layers.insert("0".to_string(), 900);
    layers.insert("A".to_string(), 100);
    let mut anon = BTreeMap::new();
    anon.insert(
        "A$C9999".to_string(),
        AnonymousBlockStat {
            count: 25,
            matched_legend: false,
            bbox_size: Some([300.0, 300.0]),
            preview_path: None,
        },
    );
    let chaotic_scene = SceneSummaryView {
        sheet_bbox: Some([0.0, 0.0, 84100.0, 59400.0]),
        insunits: 0,
        median_text_height: Some(300.0),
        layer_distribution: layers,
        zero_layer_style_histogram: vec![
            ZeroLayerStyleCluster {
                aci_color: 7,
                lineweight_bucket_mm: 0.35,
                linetype: "CONTINUOUS".to_string(),
                entity_count: 500,
                parallel_pair_ratio: 0.8,
                long_line_ratio: 0.1,
            },
            ZeroLayerStyleCluster {
                aci_color: 1,
                lineweight_bucket_mm: 0.18,
                linetype: "CENTER".to_string(),
                entity_count: 200,
                parallel_pair_ratio: 0.0,
                long_line_ratio: 0.9,
            },
        ],
        gap_histogram: vec![GapHistogramBucket {
            gap_min: 800.0,
            gap_max: 1000.0,
            count: 10,
            between_parallel_lines_ratio: 0.8,
        }],
        anonymous_block_frequency: anon,
        detected_frame_count: 4,
        missing_shx_fonts: vec!["hztxt.shx".to_string()],
        ..SceneSummaryView::default()
    };

    let env = diagnose_scene_ambiguities(VerbKind::Measure, &chaotic_scene, &ProjectContext::default())
        .expect("must emit capped elicitation envelope");
    assert_eq!(env.questions.len(), MAX_ELICITATION_QUESTIONS);
    assert!(
        env.omitted_lower_priority_count >= 4,
        "expected >=4 omitted questions, got {}",
        env.omitted_lower_priority_count
    );
    // Strict priority descending order
    for win in env.questions.windows(2) {
        assert!(win[0].priority_score >= win[1].priority_score);
    }

    // Flat schema validator MUST reject nested object/array schemas
    let nested_bad = json!({
        "type": "object",
        "properties": {
            "nested": { "type": "object", "properties": { "a": { "type": "string" } } }
        }
    });
    assert!(validate_mcp_flat_schema(&nested_bad).is_err());
    let array_bad = json!({
        "type": "object",
        "properties": {
            "items": { "type": "array", "items": { "type": "string" } }
        }
    });
    assert!(validate_mcp_flat_schema(&array_bad).is_err());
}

// ---------------------------------------------------------------------------
// B3 Tests: .maiyulao-context.toml Persistence, Discovery & Virtual Layers
// ---------------------------------------------------------------------------

#[test]
fn test_b3_inline_json_and_context_verified_unit_conversion() {
    let pack = RulePack::from_cli_context_arg(
        r#"{"domain":"aec_arch","base_unit":"mm","closure_policy":"aec_virtual_rooms"}"#,
    )
    .expect("parse inline context json");
    assert_eq!(pack.context.domain.as_deref(), Some("aec_arch"));
    assert_eq!(pack.context.base_unit.as_deref(), Some("mm"));
    assert_eq!(
        pack.context.closure_policy.as_deref(),
        Some("aec_virtual_rooms")
    );

    let conv = pack.unit_conversion().expect("unit conversion present");
    assert_eq!(conv.unit, "mm");
    assert!((conv.len_to_m - 1e-3).abs() < 1e-12);
    assert!((conv.area_to_m2 - 1e-6).abs() < 1e-15);
    assert_eq!(conv.confidence, CONFIDENCE_CONTEXT_VERIFIED);
}

#[test]
fn test_b3_virtual_semantic_layer_rules_on_layer_zero() {
    let toml_src = r#"
[meta]
pack_name = "Dirty Layer-0 Institute Pack"

[semantic_layers]
wall = [
  { layer_regex = "(?i)^(A-)?WALL|墙" },
  { layer = "0", aci_color = 7, min_lineweight_mm = 0.30 }
]
axis = [
  { layer_regex = "(?i)AXIS|DOTE|轴" },
  { aci_color = 1, linetype_regex = "CENTER|DASH" }
]
door_window = [
  { block_regex = "(?i)^(M|C|FM|DOOR|WIN)\\d*" }
]

[[compliance_rules]]
id = "FIRE-DOOR-01"
target = "door_window"
assert_min_width_mm = 900.0
where_prop = { fire_rating = ["甲级", "乙级"] }
"#;
    let pack = RulePack::from_toml_str(toml_src).expect("parse toml rule pack");
    assert_eq!(
        pack.resolve_virtual_semantic_layer("0", Some(7), Some(0.35), Some("CONTINUOUS")),
        Some("wall")
    );
    assert_eq!(
        pack.resolve_virtual_semantic_layer("0", Some(1), Some(0.18), Some("CENTER2")),
        Some("axis")
    );
    assert_eq!(
        pack.resolve_virtual_semantic_layer("A-WALL-INT", Some(2), Some(0.15), Some("CONTINUOUS")),
        Some("wall")
    );
    assert_eq!(
        pack.resolve_virtual_semantic_layer("0", Some(7), Some(0.13), Some("CONTINUOUS")),
        None
    );
    assert_eq!(
        pack.resolve_virtual_semantic_layer_with_block(
            "0",
            Some(3),
            Some(0.18),
            Some("CONTINUOUS"),
            Some("FM1021")
        ),
        Some("door_window")
    );
    assert_eq!(pack.compliance_rules.len(), 1);
    assert_eq!(pack.compliance_rules[0].id, "FIRE-DOOR-01");
}

#[test]
fn test_b3_save_or_merge_preserves_rules_and_hierarchy_discovery_silences_next_drawing() {
    let root = fresh_temp_dir("b3_persist");
    let sub_dir = root.join("building_a").join("floor_2");
    fs::create_dir_all(&sub_dir).unwrap();

    // Pre-populate .maiyulao-context.toml with rich semantic_layers & compliance_rules
    let mut initial = RulePack {
        meta: RulePackMeta {
            pack_name: Some("Power Grid Pack v2".to_string()),
            inherits_dws: Some("./state_grid.dws".to_string()),
            ..RulePackMeta::default()
        },
        ..RulePack::default()
    };
    initial.semantic_layers.insert(
        "wall".to_string(),
        vec![SemanticLayerRule {
            layer: Some("0".to_string()),
            aci_color: Some(7),
            min_lineweight_mm: Some(0.30),
            ..SemanticLayerRule::default()
        }],
    );
    initial.compliance_rules.push(ComplianceRule {
        id: "FIRE-01".to_string(),
        target: "door_window".to_string(),
        where_prop: BTreeMap::new(),
        assert_min_width_mm: Some(900.0),
        assert_max_width_mm: None,
        assert_min_area_m2: None,
        description: None,
    });
    fs::write(
        root.join(CONTEXT_FILE_NAME),
        initial.to_toml_string().unwrap(),
    )
    .unwrap();

    // Atomic merge patch (--save-context) must NOT clobber semantic_layers or compliance_rules!
    let patch = ProjectContext {
        domain: Some("aec_arch".to_string()),
        base_unit: Some("mm".to_string()),
        closure_policy: Some("aec_virtual_rooms".to_string()),
        ..ProjectContext::default()
    };
    let saved_path = save_or_merge_context_toml(&root, &patch).expect("atomic merge save");
    assert_eq!(saved_path, root.join(CONTEXT_FILE_NAME));

    // Discover from nested sibling drawing path
    let drawing_2 = sub_dir.join("sheet_02.dwg");
    let (found_path, loaded_pack) =
        discover_context_for_drawing_bounded(&drawing_2, Some(&root))
            .expect("discovery succeeded")
            .expect("found ancestor .maiyulao-context.toml");
    assert_eq!(found_path, saved_path);
    assert_eq!(loaded_pack.meta.pack_name.as_deref(), Some("Power Grid Pack v2"));
    assert_eq!(loaded_pack.semantic_layers.len(), 1);
    assert_eq!(loaded_pack.compliance_rules.len(), 1);
    assert_eq!(
        loaded_pack.unit_conversion().unwrap().confidence,
        CONFIDENCE_CONTEXT_VERIFIED
    );

    // Second drawing with $INSUNITS=0 + gaps + low domain score is now 100% silent!
    let drawing2_scene = SceneSummaryView {
        sheet_bbox: Some([0.0, 0.0, 84100.0, 59400.0]),
        insunits: 0,
        median_text_height: Some(300.0),
        gap_histogram: vec![GapHistogramBucket {
            gap_min: 850.0,
            gap_max: 950.0,
            count: 5,
            between_parallel_lines_ratio: 0.9,
        }],
        ..SceneSummaryView::default()
    };
    assert!(
        diagnose_scene_ambiguities_with_pack(VerbKind::Measure, &drawing2_scene, &loaded_pack)
            .is_none(),
        "Persisted .maiyulao-context.toml must silence repeated questions on subsequent drawings"
    );

    let _ = fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// B4 Tests: Declarative CommandSpec Single Source of Truth
// ---------------------------------------------------------------------------

#[test]
fn test_b4_command_spec_zero_flag_drift_and_all_required_flags() {
    assert_eq!(COMMAND_SPECS.len(), 7);
    verify_cli_mcp_flag_parity().expect("CLI schema and MCP inputSchema must have 0% flag drift");

    let cli = generate_cli_schema_json();
    assert_eq!(cli["ok"], true);
    assert_eq!(cli["tool"], "maiyulao-cad");
    assert_eq!(cli["commands"].as_array().unwrap().len(), 11);
    let top_names: Vec<&str> = cli["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        top_names,
        vec![
            "inspect", "query", "measure", "render", "audit", "diff", "annotate", "doctor",
            "schema", "mcp", "eval",
        ]
    );
    assert_eq!(cli["legacy_aliases"].as_array().unwrap().len(), 16);
    assert!(!cli["agent_invariants"].as_array().unwrap().is_empty());

    // Verify all required spec flags appear across COMMAND_SPECS
    let all_cli_flags: BTreeSet<&str> = COMMAND_SPECS
        .iter()
        .flat_map(|c| c.args.iter())
        .filter_map(|a| a.cli_flag)
        .collect();

    for required_flag in [
        "--layout",
        "--bbox",
        "--norm",
        "--layer",
        "--no-rotate",
        "--include-occluded",
        "--allow-external-xrefs",
        "--gap-tol",
        "--standards",
        "--context",
        "--save-context",
        "--domain",
        "--with-axes",
        "--auto-align",
        "--tol",
        "--split-frames",
        "--tiles",
        "--note",
        "--no-vertices",
    ] {
        assert!(
            all_cli_flags.contains(required_flag),
            "Missing required flag {required_flag} in COMMAND_SPECS"
        );
    }

    // Every core verb supports --context and --save-context
    for spec in COMMAND_SPECS {
        let keys: BTreeSet<&str> = spec.args.iter().map(|a| a.name).collect();
        assert!(keys.contains("context"), "{} missing context", spec.name);
        assert!(
            keys.contains("save_context"),
            "{} missing save_context",
            spec.name
        );
    }

    // Single-command lookup across all 10 primary + 16 legacy subcommands
    for cmd in [
        "inspect",
        "query",
        "measure",
        "render",
        "audit",
        "diff",
        "annotate",
        "doctor",
        "schema",
        "mcp",
        "crop",
        "pdf",
        "svg",
        "tile",
        "search",
        "loops",
        "stats",
        "frames",
        "health",
        "batch",
        "catalog-search",
        "match-symbol",
        "axes",
        "cross-check",
        "overlay-check",
        "pmi",
    ] {
        let detail = generate_command_cli_schema_json(cmd)
            .unwrap_or_else(|e| panic!("missing CLI schema for '{cmd}': {e}"));
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["command"], cmd);
    }
    assert!(find_command_spec("measure").is_some());
    assert!(find_command_spec("cad_measure").is_some());
    assert!(generate_command_cli_schema_json("nonexistent").is_err());
}

#[test]
fn test_b4_mcp_profiles_core_aec_mcad_full() {
    assert_eq!(McpProfile::default(), McpProfile::Compiler);
    assert_eq!(McpProfile::parse(""), McpProfile::Compiler);
    assert_eq!(McpProfile::parse("compiler"), McpProfile::Compiler);
    assert_eq!(McpProfile::parse("core"), McpProfile::Core);

    let default_tools = generate_mcp_tools_list(McpProfile::default());
    let core = generate_mcp_tools_list(McpProfile::Core);
    let aec = generate_mcp_tools_list(McpProfile::Aec);
    let mcad = generate_mcp_tools_list(McpProfile::Mcad);
    let full = generate_mcp_tools_list(McpProfile::Full);
    let extended = generate_mcp_tools_list(McpProfile::Extended);
    let compiler = generate_mcp_tools_list(McpProfile::Compiler);
    assert_eq!(default_tools, compiler);

    let names = |v: &Value| -> BTreeSet<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };

    let core_names = names(&core);
    let aec_names = names(&aec);
    let mcad_names = names(&mcad);
    let full_names = names(&full);
    let ext_names = names(&extended);
    let compiler_names = names(&compiler);

    assert_eq!(core_names.len(), 7);
    assert_eq!(aec_names.len(), 10);
    assert_eq!(mcad_names.len(), 8);
    assert_eq!(full_names.len(), 17);
    assert_eq!(ext_names.len(), 21);
    assert_eq!(compiler_names, BTreeSet::from(["cad_eval".to_string()]));

    assert!(aec_names.is_superset(&core_names));
    assert!(aec_names.contains("cad_axes"));
    assert!(aec_names.contains("cad_cross_check"));
    assert!(aec_names.contains("cad_overlay_check"));
    assert!(mcad_names.is_superset(&core_names));
    assert!(mcad_names.contains("cad_pmi"));

    for expected_full in [
        "cad_inspect",
        "cad_query",
        "cad_measure",
        "cad_render",
        "cad_audit",
        "cad_diff",
        "cad_annotate",
        "cad_search",
        "cad_stats",
        "cad_loops",
        "cad_crop",
        "cad_svg",
        "cad_pdf",
        "cad_frames",
        "cad_health",
        "cad_tile",
        "cad_batch",
    ] {
        assert!(full_names.contains(expected_full), "full missing {expected_full}");
    }
    assert!(ext_names.is_superset(&full_names));
    assert!(ext_names.is_superset(&aec_names));
    assert!(ext_names.is_superset(&mcad_names));
}

#[test]
fn test_b4_mcp_cli_mapped_properties_match_regression_contracts() {
    let ext = generate_mcp_tools_list(McpProfile::Extended);
    let tools = ext.as_array().unwrap();
    let find_tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();

    let query_props = &find_tool("cad_query")["inputSchema"]["properties"];
    assert!(query_props.get("layers").is_some());
    assert!(query_props["types"]["description"]
        .as_str()
        .unwrap()
        .contains("ANY_TEXT"));
    assert!(query_props.get("block_name").is_some());
    assert!(query_props.get("include_occluded").is_some());

    let annotate_props = &find_tool("cad_annotate")["inputSchema"]["properties"];
    assert!(annotate_props.get("note").is_none());
    assert_eq!(annotate_props["notes"]["type"], "array");
    assert_eq!(annotate_props["notes"]["items"]["type"], "object");
    let note_item_props = &annotate_props["notes"]["items"]["properties"];
    for k in ["x", "y", "message", "radius", "severity"] {
        assert!(note_item_props.get(k).is_some(), "notes item missing {k}");
    }

    let render_props = &find_tool("cad_render")["inputSchema"]["properties"];
    assert_eq!(render_props["return_base64"]["type"], "boolean");
    assert_eq!(render_props["return_base64"]["default"], false);

    let audit_props = &find_tool("cad_audit")["inputSchema"]["properties"];
    assert_eq!(audit_props["max_anomalies"]["type"], "integer");
    assert_eq!(audit_props["max_anomalies"]["default"], 150);

    let measure_props = &find_tool("cad_measure")["inputSchema"]["properties"];
    assert!(measure_props.get("no_vertices").is_none());
    assert_eq!(measure_props["include_vertices"]["default"], true);
    assert!(measure_props.get("layers").is_some());
    assert!(measure_props.get("offset").is_some());

    let overlay_props = &find_tool("cad_overlay_check")["inputSchema"]["properties"];
    assert!(overlay_props.get("base_layers").is_some());
    assert!(overlay_props.get("other_layers").is_some());

    let crop_cli = generate_command_cli_schema_json("crop").unwrap();
    let crop_flags: BTreeSet<&str> = crop_cli["flags"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(crop_flags.contains("--labels-json"));
    assert!(crop_flags.contains("--split-frames"));
}

#[test]
fn test_b2_round_trip_flat_elicitation_replies_silence_all_8_scenarios() {
    // Scenario 1: Domain & Projection
    let mut scores_1 = BTreeMap::new();
    scores_1.insert("aec_arch".to_string(), 0.50);
    let s1_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: scores_1,
        ..SceneSummaryView::default()
    };
    let env1 = diagnose_scene_ambiguities(VerbKind::Audit, &s1_scene, &ProjectContext::default())
        .expect("scenario 1 fires");
    assert_eq!(env1.questions[0].id, "domain");
    let pack1 = RulePack::from_json_str(r#"{"domain":"aec_arch","projection":"plan_2d"}"#).unwrap();
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Audit, &s1_scene, &pack1).is_none());

    // Scenario 2: Base unit
    let mut high_scores = BTreeMap::new();
    high_scores.insert("aec_arch".to_string(), 0.95);
    let s2_scene = SceneSummaryView {
        sheet_bbox: Some([0.0, 0.0, 84100.0, 59400.0]),
        insunits: 0,
        median_text_height: Some(300.0),
        domain_scores: high_scores.clone(),
        ..SceneSummaryView::default()
    };
    let env2 =
        diagnose_scene_ambiguities(VerbKind::Measure, &s2_scene, &ProjectContext::default())
            .expect("scenario 2 fires");
    assert_eq!(env2.questions[0].id, "base_unit");
    let pack2 = RulePack::from_json_str(r#"{"base_unit":"mm"}"#).unwrap();
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Measure, &s2_scene, &pack2).is_none());

    // Scenario 3: Layer-0 style clusters (cluster_0, cluster_1)
    let mut layers_3 = BTreeMap::new();
    layers_3.insert("0".to_string(), 900);
    layers_3.insert("Defpoints".to_string(), 100);
    let s3_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: high_scores.clone(),
        layer_distribution: layers_3,
        zero_layer_style_histogram: vec![
            ZeroLayerStyleCluster {
                aci_color: 7,
                lineweight_bucket_mm: 0.35,
                linetype: "CONTINUOUS".to_string(),
                entity_count: 600,
                parallel_pair_ratio: 0.8,
                long_line_ratio: 0.1,
            },
            ZeroLayerStyleCluster {
                aci_color: 1,
                lineweight_bucket_mm: 0.18,
                linetype: "CENTER".to_string(),
                entity_count: 300,
                parallel_pair_ratio: 0.0,
                long_line_ratio: 0.9,
            },
        ],
        ..SceneSummaryView::default()
    };
    let env3 =
        diagnose_scene_ambiguities(VerbKind::Inspect, &s3_scene, &ProjectContext::default())
            .expect("scenario 3 fires");
    assert_eq!(env3.questions[0].id, "layer_style_mapping");
    let pack3 = RulePack::from_json_str(r#"{"cluster_0":"wall","cluster_1":"axis"}"#).unwrap();
    assert_eq!(
        pack3.context.layer_style_mapping.get("cluster_0").map(String::as_str),
        Some("wall")
    );
    assert_eq!(
        pack3.context.layer_style_mapping.get("cluster_1").map(String::as_str),
        Some("axis")
    );
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Inspect, &s3_scene, &pack3).is_none());

    // Scenario 4: Spatial closure policy
    let s4_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: high_scores.clone(),
        gap_histogram: vec![GapHistogramBucket {
            gap_min: 800.0,
            gap_max: 1000.0,
            count: 8,
            between_parallel_lines_ratio: 0.85,
        }],
        ..SceneSummaryView::default()
    };
    let env4 =
        diagnose_scene_ambiguities(VerbKind::Measure, &s4_scene, &ProjectContext::default())
            .expect("scenario 4 fires");
    assert_eq!(env4.questions[0].id, "closure_policy");
    let pack4 = RulePack::from_json_str(r#"{"closure_policy":"aec_virtual_rooms"}"#).unwrap();
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Measure, &s4_scene, &pack4).is_none());

    // Scenario 5: General standard
    let mut mcad_scores = BTreeMap::new();
    mcad_scores.insert("mcad_part".to_string(), 0.95);
    let s5_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: mcad_scores,
        calibrating_dim_stats: CalibratedDimStats {
            total_dims: 20,
            has_untoleranced_dims: true,
            has_general_tolerance_note: false,
            ..CalibratedDimStats::default()
        },
        ..SceneSummaryView::default()
    };
    let env5 = diagnose_scene_ambiguities(VerbKind::Audit, &s5_scene, &ProjectContext::default())
        .expect("scenario 5 fires");
    assert_eq!(env5.questions[0].id, "general_standard");
    let pack5 = RulePack::from_json_str(r#"{"general_standard":"GB/T 1804-m"}"#).unwrap();
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Audit, &s5_scene, &pack5).is_none());

    // Scenario 6: Anonymous blocks (both flat schema reply & anon_block_<name> silence it)
    let mut anon = BTreeMap::new();
    anon.insert(
        "A$C4F19B2".to_string(),
        AnonymousBlockStat {
            count: 15,
            matched_legend: false,
            bbox_size: Some([400.0, 400.0]),
            preview_path: None,
        },
    );
    let s6_scene = SceneSummaryView {
        insunits: 4,
        domain_scores: high_scores.clone(),
        anonymous_block_frequency: anon,
        ..SceneSummaryView::default()
    };
    let env6 =
        diagnose_scene_ambiguities(VerbKind::Measure, &s6_scene, &ProjectContext::default())
            .expect("scenario 6 fires");
    assert_eq!(env6.questions[0].id, "anonymous_block_meaning");
    let pack6a = RulePack::from_json_str(
        r#"{"anonymous_block_meaning":"fire_hydrant","custom_label":"消火栓 DN65"}"#,
    )
    .unwrap();
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Measure, &s6_scene, &pack6a).is_none());
    let pack6b = RulePack::from_json_str(r#"{"anon_block_A$C4F19B2":"消火栓 DN65"}"#).unwrap();
    assert_eq!(
        pack6b
            .context
            .anonymous_block_map
            .get("A$C4F19B2")
            .map(String::as_str),
        Some("消火栓 DN65")
    );
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Measure, &s6_scene, &pack6b).is_none());

    // Scenario 7a: Multi-frame target (`multi_frame_target` -> `target_frame`)
    let s7a_scene = SceneSummaryView {
        insunits: 4,
        detected_frame_count: 3,
        ..SceneSummaryView::default()
    };
    let env7a =
        diagnose_scene_ambiguities(VerbKind::Inspect, &s7a_scene, &ProjectContext::default())
            .expect("scenario 7a fires");
    assert_eq!(env7a.questions[0].id, "multi_frame_target");
    let pack7a = RulePack::from_json_str(r#"{"multi_frame_target":"all"}"#).unwrap();
    assert_eq!(pack7a.context.target_frame.as_deref(), Some("all"));
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Inspect, &s7a_scene, &pack7a).is_none());

    // Scenario 7b: Headerless titleblock (`cell_<idx>` -> `titleblock_slot_map`)
    let s7b_scene = SceneSummaryView {
        insunits: 4,
        detected_frame_count: 1,
        headerless_titleblock_cells: vec![
            "一层平面图".to_string(),
            "JS-01".to_string(),
            "1:100".to_string(),
        ],
        ..SceneSummaryView::default()
    };
    let env7b =
        diagnose_scene_ambiguities(VerbKind::Inspect, &s7b_scene, &ProjectContext::default())
            .expect("scenario 7b fires");
    assert_eq!(env7b.questions[0].id, "titleblock_slot_map");
    let pack7b = RulePack::from_json_str(
        r#"{"cell_0":"drawing_title","cell_1":"drawing_no","cell_2":"scale"}"#,
    )
    .unwrap();
    assert_eq!(pack7b.context.titleblock_slot_map.len(), 3);
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Inspect, &s7b_scene, &pack7b).is_none());

    // Scenario 8a: Missing SHX & blocked XREFs (`shx_dir`, `missing_assets_or_encoding`, `skip_missing_assets`, `ack`)
    let s8a_scene = SceneSummaryView {
        insunits: 4,
        missing_shx_fonts: vec!["tssdeng.shx".to_string()],
        blocked_xrefs: vec!["../shared/grid.dwg".to_string()],
        ..SceneSummaryView::default()
    };
    let env8a =
        diagnose_scene_ambiguities(VerbKind::Render, &s8a_scene, &ProjectContext::default())
            .expect("scenario 8a fires");
    assert_eq!(env8a.questions[0].id, "missing_assets_or_encoding");
    let pack8a = RulePack::from_json_str(
        r#"{"missing_assets_or_encoding":"continue_with_fallback","shx_dir":"/usr/share/shx"}"#,
    )
    .unwrap();
    assert_eq!(pack8a.context.shx_dirs, vec!["/usr/share/shx"]);
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Render, &s8a_scene, &pack8a).is_none());

    let pack8a_skip = RulePack::from_json_str(r#"{"skip_missing_assets":true}"#).unwrap();
    assert!(
        diagnose_scene_ambiguities_with_pack(VerbKind::Render, &s8a_scene, &pack8a_skip).is_none()
    );
    let pack8a_ack = RulePack::from_json_str(r#"{"ack":true}"#).unwrap();
    assert!(
        diagnose_scene_ambiguities_with_pack(VerbKind::Render, &s8a_scene, &pack8a_ack).is_none()
    );

    // Scenario 8b: Legacy R14 encoding (`encoding` / `missing_assets_or_encoding` -> `context.encoding`)
    let s8b_scene = SceneSummaryView {
        insunits: 4,
        dwg_codepage: Some("ANSI_1252".to_string()),
        r14_high_byte_suspicion: true,
        ..SceneSummaryView::default()
    };
    let env8b =
        diagnose_scene_ambiguities(VerbKind::Inspect, &s8b_scene, &ProjectContext::default())
            .expect("scenario 8b fires");
    assert_eq!(env8b.questions[0].id, "missing_assets_or_encoding");
    let pack8b = RulePack::from_json_str(r#"{"encoding":"gb18030"}"#).unwrap();
    assert_eq!(pack8b.context.encoding.as_deref(), Some("gb18030"));
    assert!(diagnose_scene_ambiguities_with_pack(VerbKind::Inspect, &s8b_scene, &pack8b).is_none());

    let pack8b_alt = RulePack::from_json_str(r#"{"missing_assets_or_encoding":"gbk"}"#).unwrap();
    assert_eq!(pack8b_alt.context.encoding.as_deref(), Some("gbk"));
    assert!(
        diagnose_scene_ambiguities_with_pack(VerbKind::Inspect, &s8b_scene, &pack8b_alt).is_none()
    );
}

#[test]
fn test_b3_relative_path_upward_discovery_from_subdirectory() {
    let _lock = CWD_TEST_LOCK.lock().unwrap();
    let guard = CurrentDirGuard {
        original: std::env::current_dir().expect("read original cwd"),
    };

    let root = fresh_temp_dir("b3_rel_discovery");
    let sheets_dir = root.join("sheets");
    fs::create_dir_all(&sheets_dir).unwrap();

    let patch = ProjectContext {
        domain: Some("aec_struct".to_string()),
        base_unit: Some("mm".to_string()),
        ..ProjectContext::default()
    };
    let saved_path = save_or_merge_context_toml(&root, &patch).expect("write root context");

    std::env::set_current_dir(&sheets_dir).expect("cd into sheets subdir");

    let (found_unbounded, loaded_unbounded) =
        discover_context_for_drawing_bounded(Path::new("plan.dwg"), None)
            .expect("discovery succeeds")
            .expect("should discover ../.maiyulao-context.toml from relative path");
    assert_eq!(found_unbounded, fs::canonicalize(&saved_path).unwrap());
    assert_eq!(loaded_unbounded.context.domain.as_deref(), Some("aec_struct"));

    let (found_bounded, loaded_bounded) =
        discover_context_for_drawing_bounded(Path::new("plan.dwg"), Some(Path::new("..")))
            .expect("bounded discovery succeeds")
            .expect("should discover ../.maiyulao-context.toml with relative workspace_root");
    assert_eq!(found_bounded, fs::canonicalize(&saved_path).unwrap());
    assert_eq!(loaded_bounded.context.base_unit.as_deref(), Some("mm"));

    drop(guard);
    let _ = fs::remove_dir_all(&root);
}
