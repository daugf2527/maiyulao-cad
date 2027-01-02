//! cadpeek._rust_core — Native Rust DWG/DXF parsing, extraction, geometry & stats engine.
//!
//! Uses `acadrust` for native binary DWG (AC1009..AC1032) and ASCII/binary DXF parsing,
//! memory-budgeted LRU caches, streaming zero-cache `batch`, and `malloc_trim(0)` on Linux PyO3
//! (the standalone `maiyulao-cad` CLI additionally uses `mimalloc` on Linux/macOS/Windows, and Bionic Scudo on Android).

pub mod advanced_tables;
pub mod area_evidence;
pub mod batch_frames;
mod frame_viewports;
mod bbox_overlap;
pub use cad_scene_ir::cache_version;
pub use cad_scene_ir::components;
pub(crate) use cad_runtime::curve_cache;
pub(crate) use cad_runtime::memory_budget;
pub mod cad_protocol;
pub(crate) mod cad_recover;
pub use cad_runtime::cad_flow_step;
pub use cad_runtime::cad_trace;
#[cfg(feature = "agent-compiler")]
pub mod compiler_host;
pub use cad_render_assets::ctb;
pub use cad_kernel::canonical_scene;
pub use cad_kernel::curves;
pub use cad_scene_ir::decode_ctx;
pub use cad_runtime::doc_identity;
pub use cad_runtime::agent_hints;
pub mod dim_audit;
pub mod draw_binary;
#[cfg(feature = "domain-packs")]
#[path = "../../plugins/domains/mod.rs"]
pub mod domains;
pub mod plugin_host;
pub use cad_scene_ir::entity_geom;
pub mod command_dispatch;
pub use cad_runtime::error_classify;
pub use cad_runtime::error_classify::{BlockedObject, CadError, CadErrorCode};
pub use cad_kernel::expander;
pub use cad_scene_ir::fidelity_ext;
pub use cad_kernel::format_units;
pub use cad_scene_ir::hatch_table;
pub mod drawing;
mod writeback;
pub use writeback::spec_audit::{
    audit_dxf_spec, audit_dxf_spec_path, SpecAuditReport, SpecFinding, SpecSeverity,
};
pub mod health_annotate;
pub use cad_json_projection as json_projection;
pub use cad_render_assets::lazy_font;
pub mod mcp_stdio;
pub mod origin_index;
#[cfg(feature = "cli-core")]
pub mod trace_journal;
pub(crate) mod pdf_clip;
pub(crate) mod pdf_curves;
pub mod pdf_export;
pub(crate) mod pdf_guard;
pub(crate) mod pdf_images;
pub(crate) mod pdf_ingest;
pub(crate) mod pdf_patterns;
pub(crate) mod pdf_origin;
pub mod project_audit;
pub(crate) use cad_runtime::presentation;
pub mod render;
pub mod render_3d_zbuf;
pub mod render_vello;
pub mod response_envelope;
pub mod rich_ir;
pub use cad_runtime::rule_pack_ctx;
pub mod runtime_report;
pub use cad_scene_ir::scale_consensus;
pub use cad_shx as shx_font;
pub mod sidecar_accore;
pub mod svg_labels;
pub mod symbol_match;
pub mod symbol_takeoff;
pub mod tiles;
pub mod topology;
pub use cad_runtime::block_defs;
pub mod elicitation_eval;
pub mod native_enablers_bridge;
pub use cad_kernel::transform;
#[cfg(feature = "web")]
pub mod web_binary_panels;
#[cfg(feature = "web")]
pub mod web_host;
pub mod xlsx_export;

/// Unified L2 Scene IR facade re-exporting `cad_scene_ir::scene_ir` plus lazy domain-hook
/// registration and test-only cross-layer/render probes kept in `maiyulao-cad`.
pub mod scene_ir {
    pub mod source;
    pub use cad_scene_ir::scene_ir::*;

    pub fn build_normalized_scene(
        doc: &acadrust::CadDocument,
        layout_arg: &str,
        shx_dirs: &[std::path::PathBuf],
    ) -> Result<cad_scene_ir::scene_ir::NormalizedScene, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::build_normalized_scene(doc, layout_arg, shx_dirs)
    }

    pub fn build_normalized_scene_with_opts(
        doc: &acadrust::CadDocument,
        parent_path: Option<&std::path::Path>,
        layout_arg: &str,
        auto_rotate: bool,
        shx_dirs: &[std::path::PathBuf],
    ) -> Result<cad_scene_ir::scene_ir::NormalizedScene, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::build_normalized_scene_with_opts(
            doc,
            parent_path,
            layout_arg,
            auto_rotate,
            shx_dirs,
        )
    }

    pub fn load_or_build_scene(
        path_str: &str,
        layout: &str,
    ) -> Result<std::sync::Arc<cad_scene_ir::scene_ir::NormalizedScene>, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::load_or_build_scene(path_str, layout)
    }

    pub fn load_or_build_scene_with_rotate(
        path_str: &str,
        layout: &str,
        auto_rotate: bool,
    ) -> Result<std::sync::Arc<cad_scene_ir::scene_ir::NormalizedScene>, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::load_or_build_scene_with_rotate(path_str, layout, auto_rotate)
    }

    pub fn load_or_build_scene_exact_with_rotate(
        path_str: &str,
        raw_layout: &str,
        auto_rotate: bool,
    ) -> Result<std::sync::Arc<cad_scene_ir::scene_ir::NormalizedScene>, crate::CadError> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::load_or_build_scene_exact_with_rotate(
            path_str,
            raw_layout,
            auto_rotate,
        )
    }

    pub fn load_scene_with_hidden_layers(
        path_str: &str,
        layout: &str,
        auto_rotate: bool,
        include_hidden_layers: bool,
    ) -> Result<std::sync::Arc<cad_scene_ir::scene_ir::NormalizedScene>, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::load_scene_with_hidden_layers(
            path_str,
            layout,
            auto_rotate,
            include_hidden_layers,
        )
        .map_err(String::from)
    }

    pub fn load_scene_snapshot_with_hidden(
        path_str: &str,
        layout: &str,
        auto_rotate: bool,
        snapshot: Option<(
            &std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>,
            cad_scene_ir::cache_version::FileVersion,
        )>,
        include_hidden_layers: bool,
    ) -> Result<std::sync::Arc<cad_scene_ir::scene_ir::NormalizedScene>, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::load_scene_snapshot_with_hidden(
            path_str,
            layout,
            auto_rotate,
            snapshot,
            include_hidden_layers,
        )
        .map_err(String::from)
    }

    pub fn build_normalized_scene_with_hidden_layers(
        doc: &acadrust::CadDocument,
        parent_path: Option<&std::path::Path>,
        layout_arg: &str,
        auto_rotate: bool,
        shx_dirs: &[std::path::PathBuf],
        include_hidden_layers: bool,
    ) -> Result<cad_scene_ir::scene_ir::NormalizedScene, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::build_normalized_scene_with_hidden_layers(
            doc,
            parent_path,
            layout_arg,
            auto_rotate,
            shx_dirs,
            include_hidden_layers,
        )
        .map_err(String::from)
    }

    pub fn hidden_layer_summary_for_file(
        path_str: &str,
        layout: &str,
        auto_rotate: bool,
    ) -> Result<cad_scene_ir::scene_ir::HiddenLayerSummary, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::hidden_layer_summary_for_file(path_str, layout, auto_rotate)
            .map_err(String::from)
    }

    pub fn decode_cad_text_for_font(raw: &str, font_name: &str) -> String {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::scene_ir::decode_cad_text_for_font(raw, font_name)
    }

    #[cfg(test)]
    mod layer_probe;
    #[cfg(test)]
    mod mixed_gap_tests;
    #[cfg(test)]
    mod cross_layer_tests;
    #[cfg(test)]
    pub(crate) use cross_layer_tests::add_xclip_to_insert;
}

/// Custom-object protocol facade preserving lazy domain-hook registration for direct callers.
pub mod protocol {
    pub use cad_scene_ir::protocol::*;

    pub fn decode_single_custom_dxf_entity(
        ent: &acadrust::EntityType,
    ) -> Option<cad_scene_ir::protocol::DecodedCustomEntity> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::protocol::decode_single_custom_dxf_entity(ent)
    }

    pub fn decode_single_tarch_dxf_entity(
        ent: &acadrust::EntityType,
    ) -> Option<cad_scene_ir::protocol::DecodedCustomEntity> {
        decode_single_custom_dxf_entity(ent)
    }

    pub fn decode_single_custom_dxf_entity_scaled(
        ent: &acadrust::EntityType,
        dim_scale: f64,
    ) -> Option<cad_scene_ir::protocol::DecodedCustomEntity> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::protocol::decode_single_custom_dxf_entity_scaled(ent, dim_scale)
    }

    pub fn decode_single_tarch_dxf_entity_scaled(
        ent: &acadrust::EntityType,
        dim_scale: f64,
    ) -> Option<cad_scene_ir::protocol::DecodedCustomEntity> {
        decode_single_custom_dxf_entity_scaled(ent, dim_scale)
    }

    pub fn decode_single_custom_dxf_entity_in_doc(
        ent: &acadrust::EntityType,
        doc: &acadrust::CadDocument,
    ) -> Option<cad_scene_ir::protocol::DecodedCustomEntity> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::protocol::decode_single_custom_dxf_entity_in_doc(ent, doc)
    }

    pub fn decode_single_custom_dxf_entity_with_units(
        ent: &acadrust::EntityType,
        dim_scale: f64,
        unit_scale: Option<f64>,
    ) -> Option<cad_scene_ir::protocol::DecodedCustomEntity> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::protocol::decode_single_custom_dxf_entity_with_units(ent, dim_scale, unit_scale)
    }
}

/// Document loader facade preserving lazy domain-hook registration for direct callers.
pub mod doc_loader {
    pub use cad_scene_ir::doc_loader::*;

    pub fn load_cad_doc(
        path: &std::path::Path,
    ) -> Result<(acadrust::CadDocument, cad_scene_ir::doc_loader::ProbeInfo), String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc(path)
    }

    pub fn load_cad_doc_typed(
        path: &std::path::Path,
    ) -> Result<(acadrust::CadDocument, cad_scene_ir::doc_loader::ProbeInfo), crate::CadError> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc_typed(path)
    }

    pub fn load_cached_doc(
        path: &std::path::Path,
    ) -> Result<(std::sync::Arc<acadrust::CadDocument>, cad_scene_ir::doc_loader::ProbeInfo, bool), String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cached_doc(path)
    }

    pub fn load_cad_doc_cached_with_hit(
        path_str: &str,
    ) -> Result<(std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>, bool), String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc_cached_with_hit(path_str)
    }

    pub fn load_cad_doc_cached(
        path: &str,
    ) -> Result<std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc_cached(path)
    }

    pub fn load_cad_doc_for_layout_cached(
        path: &str,
        layout: &str,
    ) -> Result<std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>, String> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc_for_layout_cached(path, layout)
    }

    pub fn load_cad_doc_typed_with_pdf_scope(
        path: &std::path::Path,
        pdf_scope: cad_scene_ir::doc_loader::PdfLoadScope,
    ) -> Result<(acadrust::CadDocument, cad_scene_ir::doc_loader::ProbeInfo), crate::CadError> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc_typed_with_pdf_scope(path, pdf_scope)
    }

    pub fn load_cad_doc_cached_typed(
        path: &str,
    ) -> Result<std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>, crate::CadError> {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_cad_doc_cached_typed(path)
    }

    pub fn load_versioned_doc(
        path_str: &str,
        known: Option<cad_scene_ir::cache_version::FileVersion>,
    ) -> Result<
        (
            std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>,
            bool,
            cad_scene_ir::cache_version::FileVersion,
        ),
        crate::CadError,
    > {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_versioned_doc(path_str, known)
    }

    pub fn load_versioned_doc_for_layout(
        path_str: &str,
        layout: &str,
        known: Option<cad_scene_ir::cache_version::FileVersion>,
    ) -> Result<
        (
            std::sync::Arc<cad_scene_ir::doc_loader::CachedCadDoc>,
            bool,
            cad_scene_ir::cache_version::FileVersion,
        ),
        crate::CadError,
    > {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::doc_loader::load_versioned_doc_for_layout(path_str, layout, known)
    }
}

#[cfg(feature = "python")]
use pyo3::prelude::*;

pub use cad_kernel::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote, LayerState, MAX_BLOCK_DEPTH,
};

/// Inject `RuntimeConfig` into `cad-kernel` and `cad-shx`, which sit below `cad-runtime` and
/// never read the environment themselves (#283).
fn ensure_runtime_config_injected() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        use cad_runtime::runtime_config::RuntimeConfig;
        cad_kernel::register_ablation_source(|| {
            let cfg = RuntimeConfig::from_env();
            cad_kernel::AblationSwitches {
                domain_lexicons_disabled: cfg.domain_lexicons_disabled,
                project_consistency_disabled: cfg.project_consistency_disabled,
            }
        });
        cad_shx::register_shx_dir_source(RuntimeConfig::shx_dir_from_env);
        let cfg = RuntimeConfig::from_env();
        cad_shx::register_shx_cache_limits(cad_shx::CacheLimits {
            max_entries: cfg.shx_cache_entries,
            max_bytes: cfg.shx_cache_bytes(),
        });
    });
}

/// The domain-lexicon ablation switch. Code in this crate calls this wrapper instead of
/// `cad_kernel`'s query, so the switch is injected even when it is checked before any hook
/// registration.
#[inline]
pub fn domain_lexicons_disabled() -> bool {
    ensure_runtime_config_injected();
    cad_kernel::domain_lexicons_disabled()
}

/// Register all process-level idle-cache eviction hooks into `cad_runtime::memory_budget`
/// so `memory_budget` holds zero upward imports into `scene_ir`, `doc_loader`, or `render`.
pub(crate) fn ensure_cache_eviction_hooks_registered() {
    ensure_runtime_config_injected();
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        cad_runtime::memory_budget::register_cache_eviction_hook(
            crate::scene_ir::clear_scene_cache,
        );
        cad_runtime::memory_budget::register_cache_eviction_hook(
            crate::doc_loader::clear_cad_doc_cache,
        );
        cad_runtime::memory_budget::register_font_cache_clear_hook(
            crate::render::clear_font_caches,
        );
    });
}

fn scene_active_annotation_scale_name(doc: &acadrust::CadDocument) -> String {
    cad_enablers::document_annotation_scale(doc).name
}

fn scene_evaluate_annotative(
    doc: &acadrust::CadDocument,
    common: &acadrust::entities::EntityCommon,
    active_scale_name: &str,
) -> cad_scene_ir::SceneAnnotativeEval {
    let ev = cad_enablers::evaluate_annotative_visibility_and_transform(doc, common, active_scale_name);
    cad_scene_ir::SceneAnnotativeEval {
        is_annotative: ev.is_annotative,
        visible: ev.visible,
        override_location: ev.override_location,
        override_rotation: ev.override_rotation,
        override_scale_factor: ev.override_scale_factor,
    }
}

fn scene_merge_legacy_multiline_attribs(
    attribs: &[acadrust::entities::AttributeEntity],
    doc: &acadrust::CadDocument,
) -> Vec<(String, String)> {
    cad_enablers::merge_legacy_multiline_attribs(attribs, doc)
        .into_iter()
        .collect()
}

/// Register all domain-layer & L2b/L5 hooks once into pure-kernel modules (`cad-scene-ir`,
/// `render`, `batch_frames`, `cad_protocol`, `plugin_host`) so kernel modules hold zero
/// `domains::*` or `cad-enablers` imports.
pub fn ensure_domain_hooks_registered() {
    ensure_cache_eviction_hooks_registered();
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        cad_scene_ir::register_domain_hooks_bootstrap(ensure_domain_hooks_registered);
        cad_scene_ir::register_scene_enabler_hooks(cad_scene_ir::SceneEnablerHooks {
            active_annotation_scale_name: scene_active_annotation_scale_name,
            evaluate_field_handle: cad_enablers::evaluate_field_handle,
            evaluate_annotative: scene_evaluate_annotative,
            merge_legacy_multiline_attribs: scene_merge_legacy_multiline_attribs,
        });
        cad_scene_ir::explode::register_acis_render_compile_hook(
            crate::rich_ir::explode_bridge::acis_render_compile_stage3,
        );
        cad_scene_ir::doc_loader::register_pdf_ingest_hook(
            crate::pdf_ingest::load_pdf_as_cad_document_scoped,
        );
        #[cfg(feature = "domain-packs")]
        {
            crate::decode_ctx::register_private_pua_decoder(
                crate::domains::aec::decode_rebar_private_codes_hook,
            );
            crate::protocol::register_custom_outline(crate::domains::tarch::outline);
            crate::protocol::register_custom_renderable(crate::domains::tarch::renderable);
            crate::protocol::register_enabler_registry(crate::domains::default_enabler_registry());
            crate::render::register_linetype_name_fallback(
                crate::domains::titleblock::cjk_linetype_fallback,
            );
            crate::batch_frames::register_frame_domain_hooks(
                crate::domains::titleblock::is_cjk_border_name_hint,
                crate::domains::titleblock::extract_frame_tb_csv_roles,
            );
            crate::cad_protocol::register_titleblock_hooks_with_grid(
                crate::domains::titleblock::titleblock_domain_hooks(),
                crate::domains::titleblock::match_grid_tb_label,
            );
            crate::doc_loader::register_doc_probe_domain_hooks(
                crate::doc_loader::DocProbeDomainHooks {
                    scan_header_markers: crate::domains::tarch::scan_tarch_header_markers,
                    is_proprietary_class_name: crate::domains::tarch::is_tarch_class_name,
                },
            );
            crate::domains::project_lexicon::install_hooks();
            crate::domains::install_plugin_host();
        }
        #[cfg(not(feature = "domain-packs"))]
        crate::protocol::register_enabler_registry(cad_enablers::default_enabler_registry());
    });
}

include!(concat!(env!("OUT_DIR"), "/engine_versions.rs"));
pub const BUILD_GIT_HEAD: &str = env!("CADPEEK_GIT_HEAD");
pub const BUILD_SRC_HASH: &str = env!("CADPEEK_SRC_HASH");
pub const BUILD_ID: &str = env!("CADPEEK_BUILD_ID");

// ---------------------------------------------------------------------------
// Cohesive internal modules & L2 re-exports (R1 Phase P2 / Workspace Step 3A)
// ---------------------------------------------------------------------------
/// CAD text decoding facade preserving lazy domain-hook registration (PUA/rebar glyphs).
pub mod text_decode {
    pub use cad_scene_ir::text_decode::*;

    pub fn decode_cad_text_rs(raw: &str) -> String {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::text_decode::decode_cad_text_rs(raw)
    }

    pub fn decode_cad_text_with_font_rs(raw: &str, font_name: &str) -> String {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::text_decode::decode_cad_text_with_font_rs(raw, font_name)
    }

    pub fn decode_cad_text_with_font_cp_rs(
        raw: &str,
        font_name: &str,
        code_page: &str,
    ) -> (String, usize, bool) {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::text_decode::decode_cad_text_with_font_cp_rs(raw, font_name, code_page)
    }

    pub fn strip_mtext_formatting(raw: &str) -> String {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::text_decode::strip_mtext_formatting(raw)
    }

    pub fn strip_mtext_formatting_with_font(raw: &str, font_name: &str) -> String {
        crate::ensure_domain_hooks_registered();
        cad_scene_ir::text_decode::strip_mtext_formatting_with_font(raw, font_name)
    }
}
pub(crate) use text_decode::*;
pub use cad_kernel::{CadUnits, DegradationMeta, PhysicalMm, ScaleContext};
pub use text_decode::{
    decode_cad_text_rs, decode_cad_text_with_font_cp_rs, decode_cad_text_with_font_rs,
    maybe_trim_heap, register_heap_collector, strip_mtext_formatting,
    strip_mtext_formatting_with_font, DrawingScaleContext, DEFAULT_MAX_OLE_BYTES,
    MAX_MINSERT_GRID, MAX_SAFE_COORD,
};
pub(crate) use doc_loader::*;
pub use doc_loader::request_doc_id;
pub use doc_loader::{
    check_expansion_budget, check_ole_budget, clear_cad_doc_cache, entity_aci_rs,
    entity_is_visible, estimate_expanded_entities, load_cad_doc, load_cad_doc_cached,
    load_cad_doc_cached_with_hit, rot_xy, CachedCadDoc, ProbeInfo, DEFAULT_MAX_EXPANDED_ENTITIES,
};
pub use doc_loader::{
    with_request_layout_snapshot, with_request_snapshot,
    with_request_snapshot as with_measure_snapshot,
};
pub use cache_version::{
    request_doc_id_or_derive, verify_file_snapshot_version, verify_request_snapshot_version,
};
pub use cad_scene_ir::geometry_core;
pub use cad_scene_ir::wcs_view;
pub(crate) use geometry_core::*;
pub use geometry_core::{
    collect_layouts, detect_ucs_deg, dxftype_name, eval_spline_2d, layout_entities,
    list_target_layouts_for_all, list_target_layouts_for_all_file, ocs_to_wcs_xy, ocs_xy,
    resolve_active_layout, resolve_active_layout_with_reason, resolve_layout_with_selector,
    resolve_measure_layout_with_reason, BBoxDict, LayoutSelector, LayoutSummary, TextItem,
};
pub(crate) mod dimensions_scale;
pub(crate) use dimensions_scale::*;
pub use dimensions_scale::{
    detect_unit_mismatch_for_doc, detect_unit_mismatch_from_texts, rule_telemetry, BlockStatRow,
    CalibratedScale, CalloutClusterItem, DesignNoteBlock, DimBoundTarget, DimItem, DimScaleSample,
    DynamicFieldItem, EntityRow, GridCellItem, GridTableItem, InspectOutput, LayerStatRow,
    NativeTableItem, OtherLayoutHint, PaperLayoutSummary, RejectedTitleField, ScaleZoneRow,
    StatsOutput, TextRowItem, TitleBlockInfo, TitleCandidate, UnitMismatchWarning,
    VerticalLabelItem,
};
pub use json_projection::{
    apply_token_budget, apply_token_budget_with_context, project_fields, InspectRecoveryContext,
};
pub use response_envelope::{
    BlockInstancesPageBody, InspectBody, InspectCliEnvelope, InspectFramesSection,
    MultiLayoutInspectBody, MultiLayoutMeasureBody, QueryPageBody, ResponseEnvelope,
};
pub(crate) mod inspect_engine;
pub(crate) use inspect_engine::*;
pub use inspect_engine::{
    apply_inspect_token_budget, apply_multi_layout_inspect_token_budget,
    attach_frames_to_inspect_obj, format_inspect_obj_value, inspect_doc_rs,
    inspect_doc_rs_with_aliases, inspect_doc_rs_with_opts, inspect_for_output,
    inspect_for_output_scoped, inspect_for_output_with_aliases, inspect_impl,
    inspect_impl_with_opts, parse_fields_set, truncate_json_array, InspectOutputOpts,
};
pub(crate) mod titleblock_tables;
pub(crate) use titleblock_tables::*;
pub(crate) mod measure_search;
pub use measure_search::{
    measure_only, measure_only_typed, search_file_rs, search_file_rs_filtered_paged,
    search_file_rs_paged, search_file_rs_with_opts, search_inspect_output,
    search_inspect_output_paged, search_inspect_output_with_opts, stats_impl,
    stats_impl_with_all_opts, stats_impl_with_measure_opts, stats_impl_with_opts,
    MeasureOnlyDetail, MeasureOnlyLayerLengthRow, MeasureOnlyOpts, MeasureOnlyOutput,
    MeasureStatsOpts, SearchEntityItem, SearchFilterOpts, SearchHit, SearchOutput,
};

#[cfg(feature = "python")]
mod pyo3_bindings;

#[cfg(feature = "python")]
#[pymodule]
fn _rust_core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    pyo3_bindings::register(m)
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
