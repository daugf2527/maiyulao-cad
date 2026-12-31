//! degraded_hints.reason_code 封闭词表（cad_plugin_api::reason_codes）的注册表约束与 classify 映射。
//! 覆盖：码的命名规则与唯一性；family 属于 12 个封闭取值；FROZEN_V1 是 ALL 的前缀（append-only，
//! 末尾 4 个为保留码）；message 为不含路径、数字与非 ASCII 字符的静态短句；from_str 往返；
//! classify 对现有原始串模板（括号计数、冒号后缀、标识符内嵌序号 / EPSG、句子式资源上限与取消）
//! 的归类、对未知输入返回 unclassified；现役码须有发射文本，退役码须兼容历史日志。
//! 放置理由：本文件只调用兄弟 crate cad_plugin_api 的 pub API，但刻意放在 maiyulao-cad 包内。
//! (1) 文档化的快速循环 `cd rust/cadpeek_rs && cargo +1.98.0 test --no-default-features --features cli`
//! 只运行本包（workspace default-members = ["."]），放到 cad-plugin-api 的 tests/ 下快速循环跑不到；
//! (2) 发射点检查要扫描本包 src/ 与各兄弟 crate 的 src/ 源码，从本包按 CARGO_MANIFEST_DIR 定位最直接。
//! 生产调用点：读动词结果经 agent_hints 用 classify 把 degraded_reasons 逐条映射为 degraded_hints 的码。
//! FROZEN_V1_EXPECTED 是在本文件内独立写出的 v1 码快照（不引用 FROZEN_V1 或 ALL）：注册表中 FROZEN_V1 与 ALL
//! 被同时改名、重排或删改时由它发现；另以冻结快照列表 SNAPSHOTS 强制版本规则：REASON_CODES_VERSION 等于快照数，
//! 每个快照是下一个快照的前缀，ALL 等于最后一个快照（每次追加码都要新增 FROZEN_V{n} 并递增版本）。
//! rust/crates/cad-plugin-api/tests/plugin_api_suite.rs 不覆盖 reason_codes，两者没有重叠。

use cad_plugin_api::reason_codes::{
    classify, from_str, ReasonCode, ALL, FROZEN_V1, FROZEN_V2, FROZEN_V3, FROZEN_V4, FROZEN_V5, FROZEN_V6, FROZEN_V7,
    FROZEN_V8, FROZEN_V9, FROZEN_V10, FROZEN_V11, FROZEN_V12, REASON_CODES_VERSION,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 冻结快照列表：第 n 项是 REASON_CODES_VERSION 为 n 时的完整码表。注册表每在 ALL 末尾追加一批码，就同时
/// 递增 REASON_CODES_VERSION、新增 FROZEN_V{n}，并把它追加到这里
const SNAPSHOTS: [&[&str]; 12] = [
    FROZEN_V1, FROZEN_V2, FROZEN_V3, FROZEN_V4, FROZEN_V5, FROZEN_V6, FROZEN_V7, FROZEN_V8, FROZEN_V9, FROZEN_V10,
    FROZEN_V11, FROZEN_V12,
];

const RESERVED: [&str; 4] = [
    "output_too_large",
    "max_files_truncated",
    "project_graph_limit_reached",
    "unclassified",
];

const FAMILIES: [&str; 12] = [
    "parse",
    "budget",
    "unsupported",
    "font",
    "xref",
    "pagination",
    "other",
    "scale_units",
    "identity_cache",
    "topology",
    "semantic",
    "geo",
];

/// v1 码的独立快照：按 reason_codes.rs 中 FROZEN_V1 的顺序逐字写出 92 个码，不引用 FROZEN_V1 或 ALL，
/// 注册表两处被同时改动时由 frozen_v1_matches_independent_snapshot 发现
const FROZEN_V1_EXPECTED: [&str; 92] = [
    "spline_nonfinite",
    "spline_point_budget",
    "spline_work_budget",
    "spline_depth_budget",
    "missing_spline_controls",
    "spline_degree_exceeds_limit",
    "spline_invalid_knots",
    "spline_invalid_weights",
    "spline_invalid_fit",
    "spline_custom_parameterization",
    "spline_metric_world_fallback",
    "grid_tables_segment_budget_exhausted",
    "3d_solid_dominant",
    "ole2frame_unrendered",
    "tianzheng_suspected",
    "unknown_entities",
    "unextracted_proxy_entities",
    "proxy_class_banners_filtered",
    "acis_sab_3dsolid_unexploded",
    "invalid_coordinates",
    "block_depth_truncated",
    "minsert_cells_truncated",
    "table_non_finite_bbox",
    "block_cycle_refs",
    "missing_shx_fonts",
    "titleblock_pslg_budget_capped",
    "dwg_skipped_unknown_objects",
    "xref_blocked_by_sandbox",
    "minsert_grid_clamped",
    "frames_truncated",
    "sub_views_truncated",
    "sub_views_geom_budget_capped",
    "skipped_unreadable_dirs",
    "frame_detection_failed",
    "search_failed_files",
    "missing_xrefs",
    "scene_entity_limit_truncated",
    "invalid_plot_paper_units",
    "mline_projection_incomplete",
    "acis_projection_incomplete",
    "resource_limit_exceeded",
    "cancelled",
    "loop_view_unavailable",
    "loop_noding_budget_exceeded",
    "loop_cycle_step_limit_reached",
    "conic_overlay_point_budget",
    "layer_conic_overlay_point_budget",
    "non_plan_viewport",
    "perspective_viewport",
    "viewport_model_clip_unavailable",
    "viewport_model_loops_incomplete",
    "virtual_rooms_wall_layer_filter_applied",
    "virtual_rooms_segment_cap_applied",
    "virtual_rooms_door_openings_truncated",
    "virtual_rooms_column_faces_aborted",
    "virtual_rooms_island_faces_aborted",
    "virtual_rooms_face_extraction_aborted",
    "axis_lines_inferred_from_bubbles",
    "with_axes_unavailable",
    "with_axes_layout_unavailable",
    "project_graph_failed_files",
    "unitless_or_unknown_insunits",
    "pmi_harvested_from_other_layout",
    "ctb_unreadable",
    "font_unavailable",
    "svg_unsupported_entities",
    "pdf_layers_unavailable",
    "datum_transform_unavailable",
    "epsg_inferred_from_deg_bbox_heuristic",
    "geojson_feature_limit_reached",
    "geojson_segments_truncated",
    "tile_zoom_grid_budget_capped",
    "tile_max_tiles_capped",
    "frame_jpg_export_failed",
    "curve_geometry_unresolved",
    "overlay_alignment_failed",
    "dwg_version_upgrade",
    "dwg_omitted_custom_records",
    "dxf_proxy_format_substitutions",
    "dxf_version_upgrade",
    "dxf_omitted_custom_records",
    "dwg_write_diagnostics",
    "writeback_xref_resolution_changed",
    "writeback_metadata_changed",
    "empty_drawing",
    "hypothesis_cap_reached",
    "canonical_invalid_clip_parent",
    "canonical_unresolved_clip",
    "output_too_large",
    "max_files_truncated",
    "project_graph_limit_reached",
    "unclassified",
];

/// 收集目录下全部 .rs 文件（递归，按路径排序）。
fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn codes_match_naming_rule() {
    for code in ALL {
        let s = code.as_str();
        let bytes = s.as_bytes();
        assert!((2..=64).contains(&bytes.len()), "{s}: length");
        assert!(
            bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit(),
            "{s}: first character"
        );
        assert!(
            bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_'),
            "{s}: characters"
        );
    }
}

#[test]
fn codes_are_unique() {
    let strings: HashSet<&str> = ALL.iter().map(|c| c.as_str()).collect();
    let variants: HashSet<ReasonCode> = ALL.iter().copied().collect();
    assert_eq!(strings.len(), ALL.len());
    assert_eq!(variants.len(), ALL.len());
}

#[test]
fn families_are_closed() {
    for code in ALL {
        let family = code.family().as_str();
        assert!(FAMILIES.contains(&family), "{}: family {family}", code.as_str());
    }
    assert_eq!(ReasonCode::MissingXrefs.family().as_str(), "xref");
    assert_eq!(ReasonCode::WideDashCutBudget.family().as_str(), "budget");
    assert_eq!(ReasonCode::WideDashPatternUnresolved.family().as_str(), "unsupported");
    assert_eq!(ReasonCode::OutputTooLarge.family().as_str(), "budget");
    assert_eq!(ReasonCode::HatchPathLimit.family().as_str(), "budget");
    assert_eq!(ReasonCode::MaxFilesTruncated.family().as_str(), "pagination");
    assert_eq!(ReasonCode::CanonicalUnresolvedClip.family().as_str(), "topology");
    assert_eq!(ReasonCode::VirtualRoomsStep1BudgetExceeded.family().as_str(), "budget");
    assert_eq!(ReasonCode::VirtualRoomsFaceClipCapSkipped.family().as_str(), "budget");
    assert_eq!(ReasonCode::VirtualRoomsAmbiguousCompoundNames.family().as_str(), "semantic");
    assert_eq!(ReasonCode::VirtualRoomsGeometryContractInvalid.family().as_str(), "topology");
    assert_eq!(ReasonCode::VirtualRoomsUnprojectedTarchExcluded.family().as_str(), "unsupported");
    assert_eq!(ReasonCode::VirtualRoomsExtractionFailed.family().as_str(), "other");
    assert_eq!(ReasonCode::VirtualRoomsNamedFacesBelowMinPartArea.family().as_str(), "topology");
    assert_eq!(ReasonCode::Unclassified.family().as_str(), "other");
}

#[test]
fn frozen_v1_is_prefix_of_all() {
    assert_eq!(FROZEN_V1.len(), 92);
    for (i, frozen) in FROZEN_V1.iter().enumerate() {
        assert_eq!(ALL[i].as_str(), *frozen, "position {i}");
    }
    assert_eq!(FROZEN_V1[FROZEN_V1.len() - 4..], RESERVED);
}

#[test]
fn frozen_v1_matches_independent_snapshot() {
    assert_eq!(FROZEN_V1.len(), FROZEN_V1_EXPECTED.len());
    for (i, expected) in FROZEN_V1_EXPECTED.iter().enumerate() {
        assert_eq!(FROZEN_V1[i], *expected, "position {i}");
    }
}

/// 版本守卫：REASON_CODES_VERSION 等于冻结快照数；每个快照都是下一个快照的严格前缀；ALL 与最后一个快照逐项相等。
/// 在 ALL 末尾追加码却不新增快照、新增快照却不递增版本、递增版本却不新增快照，都会失败
#[test]
fn version_matches_frozen_snapshots() {
    assert_eq!(&FROZEN_V2[FROZEN_V1_EXPECTED.len()..], &["xref_cycle_truncated"]);
    assert_eq!(
        &FROZEN_V3[FROZEN_V2.len()..],
        &[
            "raster_only_pdf",
            "pdf_stroked_text_no_text_layer",
            "pdf_uncalibrated_scale",
            "pdf_nts_abstained",
            "pdf_pages_truncated",
            "pdf_entities_truncated",
        ]
    );
    assert_eq!(&FROZEN_V4[FROZEN_V3.len()..], &["missing_font_glyphs"]);
    assert_eq!(&FROZEN_V5[FROZEN_V4.len()..], &["acis_region_geometry_omitted"]);
    assert_eq!(
        REASON_CODES_VERSION as usize,
        SNAPSHOTS.len(),
        "REASON_CODES_VERSION must equal the number of frozen snapshots"
    );
    assert_eq!(
        &FROZEN_V6[FROZEN_V5.len()..],
        &[
            "loop_budget_exceeded",
            "layer_loop_budget_exceeded",
            "layer_stitch_incomplete",
            "layer_unresolved_curve_containment",
        ]
    );
    assert_eq!(&FROZEN_V7[FROZEN_V6.len()..], &["pdf_closed_shape_area_lossy"]);
    assert_eq!(&FROZEN_V8[FROZEN_V7.len()..], &["underlay_extent_unknown"]);
    assert_eq!(
        &FROZEN_V9[FROZEN_V8.len()..],
        &["wide_dash_cut_budget", "wide_dash_pattern_unresolved"]
    );
    assert_eq!(&FROZEN_V10[FROZEN_V9.len()..], &["skipped_scene_inputs"]);
    assert_eq!(&FROZEN_V11[FROZEN_V10.len()..], &["hatch_path_limit"]);
    assert_eq!(
        &FROZEN_V12[FROZEN_V11.len()..],
        &[
            "virtual_rooms_step1_budget_exceeded",
            "virtual_rooms_step2_budget_exceeded",
            "virtual_rooms_wall_strip_cap_reached",
            "virtual_rooms_column_segment_cap_applied",
            "virtual_rooms_island_segment_cap_applied",
            "virtual_rooms_graph_segment_cap_applied",
            "virtual_rooms_candidate_face_cap_applied",
            "virtual_rooms_containment_budget_exceeded",
            "virtual_rooms_overlay_budget_exceeded",
            "virtual_rooms_face_clip_cap_skipped",
            "virtual_rooms_ambiguous_compound_names",
            "virtual_rooms_geometry_contract_invalid",
            "virtual_rooms_unprojected_tarch_excluded",
            "virtual_rooms_extraction_failed",
            "virtual_rooms_named_faces_below_min_part_area",
        ]
    );
    for (i, pair) in SNAPSHOTS.windows(2).enumerate() {
        let (older, newer) = (pair[0], pair[1]);
        assert!(newer.len() > older.len(), "snapshot {} appends no code to snapshot {}", i + 2, i + 1);
        assert_eq!(&newer[..older.len()], older, "snapshot {} does not keep snapshot {} as its prefix", i + 2, i + 1);
    }
    let all: Vec<&str> = ALL.iter().map(|code| code.as_str()).collect();
    let newest = SNAPSHOTS[SNAPSHOTS.len() - 1];
    assert_eq!(all, newest, "ALL differs from the newest frozen snapshot");
}

#[test]
fn messages_are_static_and_pathless() {
    for code in ALL {
        let message = code.message();
        let s = code.as_str();
        assert!(!message.trim().is_empty(), "{s}: empty message");
        assert!(message.len() <= 120, "{s}: {} bytes", message.len());
        assert!(message.is_ascii(), "{s}: non-ASCII message");
        assert!(!message.contains('/') && !message.contains('\\'), "{s}: path separator");
        assert!(!message.contains(":\\"), "{s}: drive prefix");
        assert!(!message.bytes().any(|b| b.is_ascii_digit()), "{s}: numeric value");
        assert!(!message.contains('{') && !message.contains('}'), "{s}: placeholder");
    }
}

#[test]
fn from_str_round_trips() {
    for code in ALL {
        assert_eq!(from_str(code.as_str()), Some(*code));
    }
    assert_eq!(from_str(""), None);
    assert_eq!(from_str("ResourceLimitExceeded"), None);
    assert_eq!(from_str("missing_xrefs(2)"), None);
}

#[test]
fn classify_is_identity_on_codes() {
    for code in ALL {
        assert_eq!(classify(code.as_str()), *code, "{}", code.as_str());
    }
}

#[test]
fn classify_known_templates() {
    let cases: &[(&str, &str)] = &[
        ("spline_nonfinite", "spline_nonfinite"),
        ("spline_point_budget(3)", "spline_point_budget"),
        ("missing_xrefs(2)", "missing_xrefs"),
        ("xref_cycle_truncated(1)", "xref_cycle_truncated"),
        ("pmi_harvested_from_other_layout:Layout1", "pmi_harvested_from_other_layout"),
        (
            "datum_transform_unavailable_xian80_epsg_2383_used_without_helmert",
            "datum_transform_unavailable",
        ),
        (
            "datum_transform_unavailable_beijing54_epsg_4214_used_without_helmert",
            "datum_transform_unavailable",
        ),
        ("frame_3_jpg_export_failed(io)", "frame_jpg_export_failed"),
        ("frame_12_jpg_export_failed(disk full)", "frame_jpg_export_failed"),
        (
            "ResourceLimitExceeded: DXF file size (9 bytes) exceeds safety limit (1)",
            "resource_limit_exceeded",
        ),
        ("Cancelled: request cancelled", "cancelled"),
        ("cancelled", "cancelled"),
        ("canonical_unresolved_clip(3)", "canonical_unresolved_clip"),
        ("canonical_invalid_clip_parent(1)", "canonical_invalid_clip_parent"),
        (
            "virtual_rooms_face_extraction_aborted(loop_noding_budget_exceeded)",
            "virtual_rooms_face_extraction_aborted",
        ),
        ("grid_tables_segment_budget_exhausted", "grid_tables_segment_budget_exhausted"),
        ("segment_budget_exhausted", "grid_tables_segment_budget_exhausted"),
        ("3d_solid_dominant", "3d_solid_dominant"),
        ("3d_solid_dominant(12/20)", "3d_solid_dominant"),
        (
            "loop_noding_budget_exceeded(n_segments=4096, pair_limit=100000)",
            "loop_noding_budget_exceeded",
        ),
        ("conic_overlay_point_budget(total_limit=200000)", "conic_overlay_point_budget"),
        ("frames_truncated(kept=256,total=300)", "frames_truncated"),
        ("loop_budget_exceeded(work_limit=1)", "loop_budget_exceeded"),
        ("layer_loop_budget_exceeded(6)", "layer_loop_budget_exceeded"),
        ("pdf_closed_shape_area_lossy(2)", "pdf_closed_shape_area_lossy"),
        ("underlay_extent_unknown(3)", "underlay_extent_unknown"),
        ("wide_dash_cut_budget", "wide_dash_cut_budget"),
        ("wide_dash_pattern_unresolved", "wide_dash_pattern_unresolved"),
        ("hatch_path_limit(2)", "hatch_path_limit"),
        (
            "virtual_rooms_face_clip_cap_skipped(skipped=1,max_clips=140,cap=128)",
            "virtual_rooms_face_clip_cap_skipped",
        ),
        (
            "virtual_rooms_extraction_failed(layout Model: loop budget (a=1))",
            "virtual_rooms_extraction_failed",
        ),
        ("virtual_rooms_unprojected_tarch_excluded", "virtual_rooms_unprojected_tarch_excluded"),
        (
            "virtual_rooms_named_faces_below_min_part_area(count=1,min_room_area_m2=0.5)",
            "virtual_rooms_named_faces_below_min_part_area",
        ),
        ("dwg_version_upgrade(AC1015->AC1027)", "dwg_version_upgrade"),
        ("with_axes_layout_unavailable(Layout1: no grid)", "with_axes_layout_unavailable"),
        ("  unknown_entities(4)  ", "unknown_entities"),
    ];
    for (raw, expected) in cases {
        assert_eq!(classify(raw).as_str(), *expected, "{raw:?}");
    }
}

#[test]
fn classify_unknown_is_unclassified() {
    for raw in [
        "",
        "   ",
        "totally_new_reason",
        "Unknown: x",
        "frame__jpg_export_failed(io)",
        "frame_x_jpg_export_failed",
        "Missing_Xrefs(2)",
        "hatch_path_limit_extra(2)",
        "virtual_rooms_step1_budget_exceeded_extra(checks=1)",
        "virtual_rooms_extraction(failed)",
        "virtual_rooms_named_faces_below_min_part(count=1)",
        "virtual_rooms_named_faces_below_min_part_area_m2(count=1)",
        "Virtual_Rooms_Extraction_Failed(io)",
        "virtual_rooms_(1)",
        "top1_text_height",
    ] {
        assert_eq!(classify(raw), ReasonCode::Unclassified, "{raw:?}");
    }
}

#[test]
fn every_non_reserved_code_has_an_emitter() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_sources(&manifest.join("src"), &mut files);
    let crates = manifest.join("../crates");
    let mut crate_dirs: Vec<PathBuf> = std::fs::read_dir(&crates)
        .expect("crates directory")
        .map(|entry| entry.expect("crate entry").path().join("src"))
        .filter(|src| src.is_dir())
        .collect();
    crate_dirs.sort();
    for src in &crate_dirs {
        rust_sources(src, &mut files);
    }
    let plugins = manifest.join("../plugins/domains");
    if plugins.is_dir() {
        rust_sources(&plugins, &mut files);
    }
    let corpus: String = files
        .iter()
        .filter(|p| p.file_name().is_none_or(|name| name != "reason_codes.rs"))
        .map(|p| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(files.len() > 50, "scanned {} files", files.len());
    for code in ALL {
        let s = code.as_str();
        if *code == ReasonCode::VirtualRoomsDoorOpeningsTruncated {
            // The old width prefix was removed. Keep the frozen vocabulary readable.
            assert_eq!(classify("virtual_rooms_door_openings_truncated(kept=256,total=257)"), *code);
            assert!(!corpus.contains(s), "door truncation was reintroduced");
            continue;
        }
        if RESERVED.contains(&s) {
            let index = FROZEN_V1.iter().position(|f| f == &s).expect("reserved code is frozen");
            assert!(index >= FROZEN_V1.len() - 4, "{s} at {index}");
            continue;
        }
        let needle = match s {
            "resource_limit_exceeded" => "ResourceLimitExceeded",
            "cancelled" => "Cancelled: request cancelled",
            "frame_jpg_export_failed" => "_jpg_export_failed",
            other => other,
        };
        assert!(corpus.contains(needle), "{s}: no emitter text {needle:?}");
    }
}

#[test]
fn virtual_room_diagnostics_are_registered_in_both_directions() {
    let domains = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/domains");
    let mut files = Vec::new();
    rust_sources(&domains, &mut files);
    let mut emitted = HashSet::new();
    let literal = regex::Regex::new(r#""(virtual_rooms_[a-z0-9_]+)(?:\(|")"#).unwrap();
    for file in files {
        let source = std::fs::read_to_string(&file).expect("read domain source");
        // Only the production prefix can provide evidence of an emitter.
        let production = source.split_once("mod tests {").map_or(source.as_str(), |(code, _)| code);
        for captures in literal.captures_iter(production) {
            let stem = captures.get(1).unwrap().as_str();
            let code = from_str(stem).unwrap_or_else(|| panic!("unregistered room reason: {stem}"));
            assert_eq!(classify(stem), code);
            assert_eq!(classify(&format!("{stem}(count=3)")), code);
            emitted.insert(stem.to_owned());
        }
    }
    for &code in &FROZEN_V12[FROZEN_V11.len()..] {
        assert!(emitted.contains(code), "missing room diagnostic: {code}");
    }
    assert_eq!(classify("virtual_rooms_new_unknown(limit=1)"), ReasonCode::Unclassified);
}

/// 端到端：`degraded_hints` 对房间原因给出登记码与登记文案，未登记的同前缀原因仍落到兜底。
#[test]
fn virtual_room_reasons_surface_in_degraded_hints() {
    let reasons = [
        serde_json::json!("virtual_rooms_face_clip_cap_skipped(skipped=1,max_clips=140,cap=128)"),
        serde_json::json!("virtual_rooms_geometry_contract_invalid(rooms=2)"),
        serde_json::json!("virtual_rooms_named_faces_below_min_part_area(count=1,min_room_area_m2=0.5)"),
        serde_json::json!("virtual_rooms_new_unknown(limit=1)"),
    ];
    let hints = _rust_core::agent_hints::degraded_hints(&reasons);
    let expected = [
        ReasonCode::VirtualRoomsFaceClipCapSkipped,
        ReasonCode::VirtualRoomsGeometryContractInvalid,
        ReasonCode::VirtualRoomsNamedFacesBelowMinPartArea,
        ReasonCode::Unclassified,
    ];
    assert_eq!(hints.len(), expected.len());
    for (hint, code) in hints.iter().zip(expected) {
        assert_eq!(hint["reason_code"], code.as_str());
        assert_eq!(hint["message"], code.message());
    }
}
