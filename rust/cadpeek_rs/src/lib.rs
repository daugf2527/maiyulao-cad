//! cadpeek._rust_core — Native Rust DWG/DXF parsing, extraction, geometry & stats engine.
//!
//! Uses `acadrust` for native binary DWG (AC1009..AC1032) and ASCII/binary DXF parsing,
//! memory-budgeted LRU caches, streaming zero-cache `batch`, and `malloc_trim(0)` on Linux PyO3
//! (the standalone `maiyulao-cad` CLI additionally uses `mimalloc` on Linux/macOS/Windows, and Bionic Scudo on Android).

pub mod advanced_tables;
pub mod batch_frames;
mod cache_version;
mod components;
pub(crate) use cad_runtime::curve_cache;
pub(crate) use cad_runtime::memory_budget;
pub mod cad_protocol;
pub use cad_runtime::cad_trace;
#[cfg(feature = "cli")]
pub mod cli_schema;
pub use cad_render_assets::ctb;
pub use cad_kernel::canonical_scene;
pub use cad_kernel::curves;
pub mod decode_ctx;
pub use cad_runtime::doc_identity;
pub use cad_runtime::agent_hints;
pub mod dim_audit;
pub mod domains;
pub(crate) mod entity_geom;
pub mod command_dispatch;
pub use cad_runtime::error_classify;
pub use cad_runtime::error_classify::{CadError, CadErrorCode};
pub use cad_kernel::expander;
pub mod fidelity_ext;
pub use cad_kernel::format_units;
pub(crate) mod hatch_table;
pub mod drawing;
mod writeback;
pub mod health_annotate;
pub mod json_projection;
pub use cad_render_assets::lazy_font;
pub mod mcp_stdio;
pub mod pdf_export;
pub(crate) mod pdf_ingest;
pub mod project_audit;
pub mod protocol;
pub(crate) use cad_runtime::presentation;
pub mod render;
pub mod response_envelope;
pub mod rich_ir;
pub use cad_runtime::rule_pack_ctx;
pub mod runtime_report;
pub(crate) mod scale_consensus;
pub mod scene_ir;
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

#[cfg(feature = "python")]
use pyo3::prelude::*;

pub use cad_kernel::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote, LayerState, MAX_BLOCK_DEPTH,
};

/// Register all process-level idle-cache eviction hooks into `cad_runtime::memory_budget`
/// so `memory_budget` holds zero upward imports into `scene_ir`, `doc_loader`, or `render`.
pub(crate) fn ensure_cache_eviction_hooks_registered() {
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

/// Register all domain-layer hooks once into pure-kernel modules (`decode_ctx`, `protocol`,
/// `render`, `batch_frames`, `cad_protocol`) so kernel modules hold zero `domains::*` imports.
pub(crate) fn ensure_domain_hooks_registered() {
    ensure_cache_eviction_hooks_registered();
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        crate::decode_ctx::register_private_pua_decoder(
            crate::domains::aec::decode_rebar_private_codes_hook,
        );
        crate::protocol::register_custom_outline(crate::domains::tarch::outline);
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
    });
}

include!(concat!(env!("OUT_DIR"), "/engine_versions.rs"));
pub const BUILD_GIT_HEAD: &str = env!("CADPEEK_GIT_HEAD");
pub const BUILD_SRC_HASH: &str = env!("CADPEEK_SRC_HASH");
pub const BUILD_ID: &str = env!("CADPEEK_BUILD_ID");


// ---------------------------------------------------------------------------
// Cohesive internal modules extracted from lib.rs (R1 Phase P2)
// ---------------------------------------------------------------------------
pub(crate) mod doc_loader;
pub(crate) mod text_decode;
pub(crate) use text_decode::*;
pub use cad_kernel::{domain_lexicons_disabled, CadUnits, DegradationMeta, PhysicalMm, ScaleContext};
pub use text_decode::{MAX_MINSERT_GRID, DrawingScaleContext, register_heap_collector, maybe_trim_heap, decode_cad_text_with_font_cp_rs, decode_cad_text_with_font_rs, decode_cad_text_rs, strip_mtext_formatting, strip_mtext_formatting_with_font, MAX_SAFE_COORD, DEFAULT_MAX_OLE_BYTES};
pub(crate) use doc_loader::*;
pub use doc_loader::{
    with_request_layout_snapshot, with_request_snapshot,
    with_request_snapshot as with_measure_snapshot,
};
pub use doc_loader::request_doc_id;
pub use doc_loader::{ProbeInfo, DEFAULT_MAX_EXPANDED_ENTITIES, estimate_expanded_entities, check_expansion_budget, check_ole_budget, load_cad_doc, CachedCadDoc, clear_cad_doc_cache, load_cad_doc_cached_with_hit, load_cad_doc_cached, entity_is_visible, entity_aci_rs, rot_xy};
pub use cache_version::{request_doc_id_or_derive, verify_file_snapshot_version, verify_request_snapshot_version};
pub(crate) mod geometry_core;
pub(crate) mod wcs_view;
pub(crate) use geometry_core::*;
pub use geometry_core::{ocs_xy, ocs_to_wcs_xy, dxftype_name, collect_layouts, layout_entities, list_target_layouts_for_all, list_target_layouts_for_all_file, resolve_active_layout, resolve_active_layout_with_reason, resolve_measure_layout_with_reason, detect_ucs_deg, eval_spline_2d, BBoxDict, LayoutSummary, TextItem};
pub(crate) mod dimensions_scale;
pub(crate) use dimensions_scale::*;
pub use dimensions_scale::{DimBoundTarget, DimItem, DimScaleSample, NativeTableItem, DesignNoteBlock, TitleCandidate, CalibratedScale, OtherLayoutHint, RejectedTitleField, TitleBlockInfo, VerticalLabelItem, CalloutClusterItem, TextRowItem, GridCellItem, GridTableItem, UnitMismatchWarning, detect_unit_mismatch_from_texts, ScaleZoneRow, detect_unit_mismatch_for_doc, DynamicFieldItem, PaperLayoutSummary, EntityRow, InspectOutput, BlockStatRow, LayerStatRow, StatsOutput, rule_telemetry};
pub use json_projection::{apply_token_budget, project_fields};
pub use response_envelope::{
    BlockInstancesPageBody, InspectBody, InspectCliEnvelope, InspectFramesSection,
    MultiLayoutInspectBody, MultiLayoutMeasureBody, QueryPageBody, ResponseEnvelope,
};
pub(crate) mod inspect_engine;
pub(crate) use inspect_engine::*;
pub use inspect_engine::{inspect_for_output, inspect_for_output_scoped, inspect_for_output_with_aliases, InspectOutputOpts, inspect_impl, inspect_impl_with_opts, inspect_doc_rs, inspect_doc_rs_with_opts, inspect_doc_rs_with_aliases, parse_fields_set, truncate_json_array, format_inspect_obj_value, attach_frames_to_inspect_obj, apply_inspect_token_budget, apply_multi_layout_inspect_token_budget};
pub(crate) mod titleblock_tables;
pub(crate) use titleblock_tables::*;
pub(crate) mod measure_search;
pub(crate) use measure_search::*;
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
