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
//! 房间原因码（`virtual_rooms_*`）的双向登记用 `syn` 语法树扫描全部发射点语料：跳过注释、`#[test]`、蕴含 `test` 的 cfg
//! 条目与 `#[cfg(test)]` 外置模块文件，展开宏 token 流，并拒绝动态拼接的码。

use cad_plugin_api::reason_codes::{
    classify, from_str, ReasonCode, ALL, FROZEN_V1, FROZEN_V2, FROZEN_V3, FROZEN_V4, FROZEN_V5, FROZEN_V6, FROZEN_V7,
    FROZEN_V8, FROZEN_V9, FROZEN_V10, FROZEN_V11, FROZEN_V12, FROZEN_V13, FROZEN_V14, FROZEN_V15,
    FROZEN_V16, FROZEN_V17, FROZEN_V18, REASON_CODES_VERSION,
};
use std::collections::HashSet;
use syn::visit::Visit;
use std::path::{Path, PathBuf};

/// 冻结快照列表：第 n 项是 REASON_CODES_VERSION 为 n 时的完整码表。注册表每在 ALL 末尾追加一批码，就同时
/// 递增 REASON_CODES_VERSION、新增 FROZEN_V{n}，并把它追加到这里
const SNAPSHOTS: [&[&str]; 18] = [
    FROZEN_V1, FROZEN_V2, FROZEN_V3, FROZEN_V4, FROZEN_V5, FROZEN_V6, FROZEN_V7, FROZEN_V8, FROZEN_V9, FROZEN_V10,
    FROZEN_V11, FROZEN_V12, FROZEN_V13, FROZEN_V14, FROZEN_V15, FROZEN_V16, FROZEN_V17, FROZEN_V18,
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
    assert_eq!(ReasonCode::DuplicateAttribTags.family().as_str(), "semantic");
    assert_eq!(ReasonCode::StaleTileOutputsNotPurged.family().as_str(), "other");
    assert_eq!(ReasonCode::MaxFilesTruncated.family().as_str(), "pagination");
    assert_eq!(ReasonCode::CanonicalUnresolvedClip.family().as_str(), "topology");
    assert_eq!(ReasonCode::VirtualRoomsStep1BudgetExceeded.family().as_str(), "budget");
    assert_eq!(ReasonCode::VirtualRoomsFaceClipCapSkipped.family().as_str(), "budget");
    assert_eq!(ReasonCode::VirtualRoomsAmbiguousCompoundNames.family().as_str(), "semantic");
    assert_eq!(ReasonCode::VirtualRoomsGeometryContractInvalid.family().as_str(), "topology");
    assert_eq!(ReasonCode::VirtualRoomsUnprojectedTarchExcluded.family().as_str(), "unsupported");
    assert_eq!(ReasonCode::VirtualRoomsExtractionFailed.family().as_str(), "other");
    assert_eq!(ReasonCode::VirtualRoomsNamedFacesBelowMinPartArea.family().as_str(), "topology");
    assert_eq!(ReasonCode::VirtualRoomsNamedPlanClosedNoRoom.family().as_str(), "topology");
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
    assert_eq!(&FROZEN_V12[FROZEN_V11.len()..], &["unresolved_block_refs"]);
    assert_eq!(&FROZEN_V13[FROZEN_V12.len()..], &["duplicate_attrib_tags"]);
    assert_eq!(&FROZEN_V14[FROZEN_V13.len()..], &["stale_tile_outputs_not_purged"]);
    assert_eq!(
        &FROZEN_V15[FROZEN_V14.len()..],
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
    assert_eq!(&FROZEN_V16[FROZEN_V15.len()..], &["unit_context_conflicts_with_calibration"]);
    assert_eq!(
        &FROZEN_V17[FROZEN_V16.len()..],
        &["canonical_fill_fallback", "canonical_fill_overlay_fallback"]
    );
    assert_eq!(&FROZEN_V18[FROZEN_V17.len()..], &["virtual_rooms_named_plan_closed_no_room"]);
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
        ("unresolved_block_refs(3)", "unresolved_block_refs"),
        ("duplicate_attrib_tags(12)", "duplicate_attrib_tags"),
        ("stale_tile_outputs_not_purged(3)", "stale_tile_outputs_not_purged"),
        (
            "stale_tile_outputs_not_purged(manifest_over_67108864_bytes)",
            "stale_tile_outputs_not_purged",
        ),
        (
            "stale_tile_outputs_not_purged(manifest_unreadable)",
            "stale_tile_outputs_not_purged",
        ),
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
        ("canonical_fill_fallback(3)", "canonical_fill_fallback"),
        ("canonical_fill_overlay_fallback(2)", "canonical_fill_overlay_fallback"),
        (
            "virtual_rooms_named_plan_closed_no_room(labels=3,wall_pairs=0)",
            "virtual_rooms_named_plan_closed_no_room",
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
        "duplicate_attrib_tags_extra(1)",
        "duplicate_attrib_tag(1)",
        "stale_tile_outputs_purged(3)",
        "virtual_rooms_step1_budget_exceeded_extra(checks=1)",
        "virtual_rooms_extraction(failed)",
        "virtual_rooms_named_faces_below_min_part(count=1)",
        "virtual_rooms_named_faces_below_min_part_area_m2(count=1)",
        "Virtual_Rooms_Extraction_Failed(io)",
        "virtual_rooms_(1)",
        "virtual_rooms_named_plan_closed(labels=1,wall_pairs=0)",
        "virtual_rooms_named_plan_closed_no_rooms(labels=1,wall_pairs=0)",
        "top1_text_height",
    ] {
        assert_eq!(classify(raw), ReasonCode::Unclassified, "{raw:?}");
    }
}

/// 发射点语料：本包 src/、各兄弟 crate 的 src/ 与 plugins/domains 下全部 .rs（排除注册表 reason_codes.rs 本身）。
fn emitter_sources() -> Vec<PathBuf> {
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
    files.retain(|p| p.file_name().is_none_or(|name| name != "reason_codes.rs"));
    files
}

#[test]
fn every_non_reserved_code_has_an_emitter() {
    let files = emitter_sources();
    let corpus: String = files
        .iter()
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
            // `.as_str()` on the variant would emit the same retired text.
            let variant = format!("{code:?}");
            assert!(!corpus.contains(&variant), "door truncation was reintroduced via {variant}");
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

/// 房间原因码前缀：发射点字面量必须以它开头（classify 同样按去空白后的开头取码干）。
const ROOM_PREFIX: &str = "virtual_rooms_";

/// 用 `syn` 语法树（而非文本切分）从生产代码中收集房间原因字面量。
#[derive(Default, Debug)]
struct RoomLiterals {
    /// (码干, 字面量原文)，码干按 classify 的分隔规则（`(` `:` `=` 空白）截取。
    emitted: Vec<(String, String)>,
    /// 以前缀开头、但码干被插值（`{..}`）或截断成前缀片段（`concat!`/`+` 拼接）的字面量。
    dynamic: Vec<String>,
    /// 被测试门控的模块对应的文件或目录（`#[cfg(test)] mod x;` 外置文件及其子模块目录）。
    test_modules: Vec<PathBuf>,
}

impl RoomLiterals {
    fn record(&mut self, value: &str) {
        let text = value.trim();
        if !text.starts_with(ROOM_PREFIX) {
            return;
        }
        let stem = text
            .split(|c: char| matches!(c, '(' | ':' | '=') || c.is_whitespace())
            .next()
            .unwrap_or_default();
        if stem.contains(['{', '}']) || stem.ends_with('_') {
            self.dynamic.push(text.to_owned());
        } else {
            self.emitted.push((stem.to_owned(), text.to_owned()));
        }
    }
}

/// 条目是否只在测试构建中存在：`#[test]` / `#[<runtime>::test]`，或 cfg 谓词蕴含 `test`。
fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let path = attr.path();
        if path.segments.last().is_some_and(|segment| segment.ident == "test") {
            return true;
        }
        path.is_ident("cfg") && attr.parse_args::<syn::Meta>().is_ok_and(|meta| cfg_requires_test(&meta))
    })
}

/// cfg 谓词在非测试构建中恒假：`test`、含 `test` 的 `all(..)`、每个分支都要求 `test` 的 `any(..)`。
/// `not(..)` 与其它谓词保守地视为生产代码。
fn cfg_requires_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            let parser = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
            let Ok(args) = list.parse_args_with(parser) else {
                return false;
            };
            if list.path.is_ident("all") {
                args.iter().any(cfg_requires_test)
            } else if list.path.is_ident("any") {
                !args.is_empty() && args.iter().all(cfg_requires_test)
            } else {
                false
            }
        }
        syn::Meta::NameValue(_) => false,
    }
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(i) => &i.attrs,
        syn::Item::Enum(i) => &i.attrs,
        syn::Item::ExternCrate(i) => &i.attrs,
        syn::Item::Fn(i) => &i.attrs,
        syn::Item::ForeignMod(i) => &i.attrs,
        syn::Item::Impl(i) => &i.attrs,
        syn::Item::Macro(i) => &i.attrs,
        syn::Item::Mod(i) => &i.attrs,
        syn::Item::Static(i) => &i.attrs,
        syn::Item::Struct(i) => &i.attrs,
        syn::Item::Trait(i) => &i.attrs,
        syn::Item::TraitAlias(i) => &i.attrs,
        syn::Item::Type(i) => &i.attrs,
        syn::Item::Union(i) => &i.attrs,
        syn::Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// 宏调用体是未解析的 token 流：递归遍历其中的字符串字面量（`format!`、`vec![format!(..)]` 等）。
fn scan_macro_tokens(found: &mut RoomLiterals, mut cursor: syn::buffer::Cursor<'_>) {
    while !cursor.eof() {
        if let Some((literal, next)) = cursor.literal() {
            if let syn::Lit::Str(text) = syn::Lit::new(literal) {
                found.record(&text.value());
            }
            cursor = next;
        } else if let Some((inner, _, _, next)) = cursor.any_group() {
            scan_macro_tokens(found, inner);
            cursor = next;
        } else if let Some((_, next)) = cursor.token_tree() {
            cursor = next;
        } else {
            break;
        }
    }
}

struct RoomScanner<'a> {
    file: &'a Path,
    /// 当前所在的内联模块路径（决定其外置子模块的目录）。
    inline: Vec<String>,
    found: &'a mut RoomLiterals,
}

impl RoomScanner<'_> {
    /// 当前位置声明的外置子模块所在目录（`mod.rs`/`lib.rs`/`main.rs` 用所在目录，其它文件用同名目录）。
    fn module_dir(&self) -> PathBuf {
        let parent = self.file.parent().unwrap_or(Path::new(""));
        let owns_dir = matches!(self.file.file_name().and_then(|n| n.to_str()), Some("mod.rs" | "lib.rs" | "main.rs"));
        let mut dir = if owns_dir { parent.to_path_buf() } else { parent.join(self.file.file_stem().unwrap_or_default()) };
        dir.extend(&self.inline);
        dir
    }

    fn exclude_module(&mut self, module: &syn::ItemMod) {
        let explicit = module.attrs.iter().find(|a| a.path().is_ident("path")).and_then(|a| match &a.meta {
            syn::Meta::NameValue(syn::MetaNameValue {
                value: syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. }),
                ..
            }) => Some(path.value()),
            _ => None,
        });
        let dir = self.module_dir();
        match explicit {
            Some(path) if self.inline.is_empty() => {
                self.found.test_modules.push(self.file.parent().unwrap_or(Path::new("")).join(path));
            }
            Some(path) => self.found.test_modules.push(dir.join(path)),
            None => {
                let name = module.ident.to_string();
                self.found.test_modules.push(dir.join(format!("{name}.rs")));
                self.found.test_modules.push(dir.join(name));
            }
        }
    }
}

impl<'ast> syn::visit::Visit<'ast> for RoomScanner<'_> {
    // 文档注释与属性参数不是发射点。
    fn visit_attribute(&mut self, _attr: &'ast syn::Attribute) {}

    fn visit_item(&mut self, item: &'ast syn::Item) {
        if is_test_only(item_attrs(item)) {
            if let syn::Item::Mod(module) = item {
                self.exclude_module(module);
            }
            return;
        }
        if let syn::Item::Mod(module) = item {
            if let Some((_, items)) = &module.content {
                self.inline.push(module.ident.to_string());
                for inner in items {
                    self.visit_item(inner);
                }
                self.inline.pop();
            }
            return;
        }
        syn::visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        let attrs: &[syn::Attribute] = match item {
            syn::ImplItem::Const(i) => &i.attrs,
            syn::ImplItem::Fn(i) => &i.attrs,
            syn::ImplItem::Type(i) => &i.attrs,
            syn::ImplItem::Macro(i) => &i.attrs,
            _ => &[],
        };
        if !is_test_only(attrs) {
            syn::visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        let attrs: &[syn::Attribute] = match item {
            syn::TraitItem::Const(i) => &i.attrs,
            syn::TraitItem::Fn(i) => &i.attrs,
            syn::TraitItem::Type(i) => &i.attrs,
            syn::TraitItem::Macro(i) => &i.attrs,
            _ => &[],
        };
        if !is_test_only(attrs) {
            syn::visit::visit_trait_item(self, item);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if !is_test_only(&local.attrs) {
            syn::visit::visit_local(self, local);
        }
    }

    fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
        if !is_test_only(&stmt.attrs) {
            syn::visit::visit_stmt_macro(self, stmt);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if !is_test_only(&arm.attrs) {
            syn::visit::visit_arm(self, arm);
        }
    }

    fn visit_lit_str(&mut self, lit: &'ast syn::LitStr) {
        self.found.record(&lit.value());
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let buffer = syn::buffer::TokenBuffer::new2(mac.tokens.clone());
        scan_macro_tokens(self.found, buffer.begin());
    }
}

fn scan_room_source(file: &Path, source: &str) -> syn::Result<RoomLiterals> {
    let ast = syn::parse_file(source)?;
    let mut found = RoomLiterals::default();
    if !is_test_only(&ast.attrs) {
        let mut scanner = RoomScanner { file, inline: Vec::new(), found: &mut found };
        scanner.visit_file(&ast);
    }
    Ok(found)
}

/// 扫描一组文件：剔除被 `#[cfg(test)]` 外置模块声明覆盖的文件，合并其余生产代码中的房间原因字面量。
/// `include!` 片段等非完整文件解析失败时，只要不含以前缀开头的字面量就与房间码无关；含则必须可解析。
fn scan_room_literals(files: &[PathBuf]) -> RoomLiterals {
    let quoted_prefix = format!("\"{ROOM_PREFIX}");
    let mut scanned = Vec::new();
    for file in files {
        let file = std::fs::canonicalize(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let source = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        match scan_room_source(&file, &source) {
            Ok(found) => scanned.push((file, found)),
            Err(e) => assert!(
                !source.contains(&quoted_prefix),
                "{}: cannot parse room reason emitter: {e}",
                file.display()
            ),
        }
    }
    let excluded: Vec<PathBuf> = scanned
        .iter()
        .flat_map(|(_, found)| found.test_modules.iter())
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut merged = RoomLiterals::default();
    for (file, found) in scanned {
        if excluded.iter().any(|ex| file.starts_with(ex)) {
            continue;
        }
        merged.emitted.extend(found.emitted);
        merged.dynamic.extend(found.dynamic);
    }
    merged
}

#[test]
fn room_literal_scan_follows_rust_syntax_not_text() {
    let source = r####"
//! "virtual_rooms_inner_doc(x)" in docs is not an emitter
/// "virtual_rooms_outer_doc(x)"
fn emit(out: &mut Vec<String>, n: usize, kind: &str) {
    out.push(format!("virtual_rooms_alpha(count={n})"));
    out.push("virtual_rooms_beta".to_owned());
    out.push(r#"  virtual_rooms_gamma: detail"#.to_owned());
    out.extend(vec![format!("virtual_rooms_delta(n={})", n)]);
    // "virtual_rooms_line_comment(x)"
    /* "virtual_rooms_block_comment(x)" */
    out.push(format!("virtual_rooms_{kind}(n={n})"));
    out.push(concat!("virtual_rooms_", "suffix").to_owned());
    out.push("layout Model: virtual_rooms_not_leading(1)".to_owned());
    #[cfg(test)]
    let _probe = "virtual_rooms_cfg_test_local(1)";
}
#[cfg(test)]
fn helper() -> &'static str { "virtual_rooms_cfg_test_fn(1)" }
#[test]
fn case() { let _ = "virtual_rooms_test_fn(1)"; }
#[tokio::test]
async fn async_case() { let _ = "virtual_rooms_tokio_test_fn(1)"; }
#[cfg(all(test, feature = "cli"))]
const GATED: &str = "virtual_rooms_cfg_all_test(1)";
#[cfg(any(test, feature = "cli"))]
const EITHER: &str = "virtual_rooms_cfg_any(1)";
#[cfg(not(test))]
const NOT_TEST: &str = "virtual_rooms_cfg_not_test(1)";
#[cfg(test)]
mod tests{
    const T: &str = "virtual_rooms_mod_tests_no_space(1)";
}
mod tests_but_production {
    pub const P: &str = "virtual_rooms_after_tests_module(1)";
}
struct S;
impl S {
    #[cfg(test)]
    fn probe(&self) -> &str { "virtual_rooms_cfg_test_method(1)" }
    fn live(&self) -> &str { "virtual_rooms_live_method(1)" }
}
"####;
    let found = scan_room_source(Path::new("src/sample.rs"), source).expect("sample parses");
    let stems: Vec<&str> = found.emitted.iter().map(|(stem, _)| stem.as_str()).collect();
    assert_eq!(
        stems,
        [
            "virtual_rooms_alpha",
            "virtual_rooms_beta",
            "virtual_rooms_gamma",
            "virtual_rooms_delta",
            "virtual_rooms_cfg_any",
            "virtual_rooms_cfg_not_test",
            "virtual_rooms_after_tests_module",
            "virtual_rooms_live_method",
        ]
    );
    assert_eq!(found.emitted[2].1, "virtual_rooms_gamma: detail");
    assert_eq!(found.dynamic, ["virtual_rooms_{kind}(n={n})", "virtual_rooms_"]);
    let mod_tests = Path::new("src/sample/tests");
    assert!(found.test_modules.iter().any(|p| p == mod_tests), "{:?}", found.test_modules);
}

#[test]
fn room_literal_scan_drops_test_only_module_files() {
    let root = tempfile::tempdir().expect("tempdir");
    let write = |rel: &str, body: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    };
    write(
        "lib.rs",
        "#[cfg(test)] mod probes;\nmod live;\n#[cfg(test)] mod inline { mod nested; }\n\
         #[cfg(test)] #[path = \"elsewhere/odd.rs\"] mod odd;\n",
    );
    write("probes.rs", "mod deep;\nconst A: &str = \"virtual_rooms_probe_file(1)\";\n");
    write("probes/deep.rs", "const B: &str = \"virtual_rooms_probe_child(1)\";\n");
    write("inline/nested.rs", "const C: &str = \"virtual_rooms_inline_child(1)\";\n");
    write("elsewhere/odd.rs", "const D: &str = \"virtual_rooms_path_attr(1)\";\n");
    write("live.rs", "#[cfg(test)]\nmod tests;\nmod gated;\npub const E: &str = \"virtual_rooms_live_file(1)\";\n");
    write("live/tests.rs", "const F: &str = \"virtual_rooms_live_tests_file(1)\";\n");
    write("live/gated.rs", "#![cfg(test)]\nconst G: &str = \"virtual_rooms_inner_cfg_file(1)\";\n");
    write("parts/fragment.inc.rs", "fn broken(&self, x: u8 -> { }\n");
    let mut files = Vec::new();
    rust_sources(root.path(), &mut files);
    let found = scan_room_literals(&files);
    let stems: Vec<&str> = found.emitted.iter().map(|(stem, _)| stem.as_str()).collect();
    assert_eq!(stems, ["virtual_rooms_live_file"]);
    assert!(found.dynamic.is_empty());
}

#[test]
#[should_panic(expected = "cannot parse room reason emitter")]
fn room_literal_scan_refuses_unparseable_emitter() {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("broken.rs"), "fn emit( { \"virtual_rooms_alpha(1)\" }\n").expect("write");
    let mut files = Vec::new();
    rust_sources(root.path(), &mut files);
    let _ = scan_room_literals(&files);
}

#[test]
fn virtual_room_diagnostics_are_registered_in_both_directions() {
    let found = scan_room_literals(&emitter_sources());
    assert!(found.dynamic.is_empty(), "room reasons must be whole static literals: {:?}", found.dynamic);
    let mut emitted = HashSet::new();
    for (stem, text) in &found.emitted {
        let code = from_str(stem).unwrap_or_else(|| panic!("unregistered room reason: {text:?}"));
        assert_eq!(classify(text), code, "{text:?}");
        assert_eq!(classify(&format!("{stem}(count=3)")), code);
        emitted.insert(stem.as_str());
    }
    for &code in &FROZEN_V15[FROZEN_V14.len()..] {
        assert!(emitted.contains(code), "missing room diagnostic: {code}");
    }
    for code in ALL {
        let s = code.as_str();
        if s.starts_with(ROOM_PREFIX) && *code != ReasonCode::VirtualRoomsDoorOpeningsTruncated {
            assert!(emitted.contains(s), "registered room reason without production emitter: {s}");
        }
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
        serde_json::json!("virtual_rooms_named_plan_closed_no_room(labels=3,wall_pairs=0)"),
        serde_json::json!("virtual_rooms_new_unknown(limit=1)"),
    ];
    let hints = _rust_core::agent_hints::degraded_hints(&reasons);
    let expected = [
        ReasonCode::VirtualRoomsFaceClipCapSkipped,
        ReasonCode::VirtualRoomsGeometryContractInvalid,
        ReasonCode::VirtualRoomsNamedFacesBelowMinPartArea,
        ReasonCode::VirtualRoomsNamedPlanClosedNoRoom,
        ReasonCode::Unclassified,
    ];
    assert_eq!(hints.len(), expected.len());
    for (hint, code) in hints.iter().zip(expected) {
        assert_eq!(hint["reason_code"], code.as_str());
        assert_eq!(hint["message"], code.message());
    }
}
