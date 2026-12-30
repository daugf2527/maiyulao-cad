//! `cad-scene-ir` — L2 unified CAD scene IR, geometry core, text decoding, XREF/proxy loaders,
//! and planar topology engine for `maiyulao-cad`.
//!
//! Strictly unidirectional: depends only on L0 (`cad-kernel`, `cad-plugin-api`, `cad-shx`) and
//! L1 (`cad-runtime`). Carries zero `cad-enablers`, `acadrust/render`, `acadrust/export`,
//! `tiny-skia`, `image`, `domains`, `render`, or `mcp_stdio` dependencies.

use std::sync::OnceLock;

pub mod cache_version;
pub mod components;
pub mod decode_ctx;
pub mod doc_loader;
pub mod entity_filter;
pub mod entity_geom;
pub mod explode;
pub mod fidelity_ext;
pub mod geometry_core;
pub mod hatch_table;
pub mod mtext_layout;
pub mod protocol;
pub mod scale_consensus;
pub mod scale_metrics;
pub mod scene_ir;
pub mod text_decode;
pub mod text_stitch;
pub mod underlay;
pub mod wcs_view;

// Re-export L0/L1 modules for clean internal paths across the extracted L2 layer.
pub use cad_kernel::canonical_scene;
pub use cad_kernel::curves;
pub use cad_kernel::expander;
pub use cad_kernel::format_units;
pub use cad_kernel::transform;
pub use cad_kernel::{
    build_layer_states, cad_char_em_advance, check_block_expand, clamp_cad_width_factor,
    detect_declared_unit_vote_from_texts, domain_lexicons_disabled, estimate_cad_text_width,
    parse_dimpost_unit_to_m, BlockExpandGuard, CadUnits, DeclaredUnitVote, DegradationMeta,
    LayerState, PhysicalMm, ScaleContext, MAX_BLOCK_DEPTH,
};
pub use cad_runtime::agent_hints;
pub use cad_runtime::block_defs;
pub use cad_runtime::cad_flow_step;
pub use cad_runtime::cad_trace;
pub use cad_runtime::curve_cache;
pub use cad_runtime::doc_identity;
pub use cad_runtime::error_classify;
pub use cad_runtime::error_classify::{CadError, CadErrorCode};
pub use cad_runtime::memory_budget;
pub use cad_runtime::presentation;
pub use cad_runtime::rule_pack_ctx;
pub use cad_shx as shx_font;

// Flat re-exports for internal and downstream ergonomics.
pub use cache_version::{
    request_doc_id_or_derive, verify_file_snapshot_version, verify_request_snapshot_version,
};
pub use doc_loader::with_request_snapshot as with_measure_snapshot;
pub use doc_loader::*;
pub use entity_filter::*;
pub use geometry_core::*;
pub use scale_metrics::*;
pub use text_decode::*;
pub use text_stitch::*;

// Process-global L5 domain-hooks bootstrap callback (registered by `maiyulao-cad`).
static DOMAIN_HOOKS_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Register the process-level L5 domain-hooks bootstrap function once.
pub fn register_domain_hooks_bootstrap(f: fn()) {
    let _ = DOMAIN_HOOKS_BOOTSTRAP.set(f);
}

/// Invoke the registered L5 domain-hooks bootstrap if present.
#[inline]
pub fn ensure_domain_hooks_bootstrapped() {
    if let Some(f) = DOMAIN_HOOKS_BOOTSTRAP.get() {
        f();
    }
}

/// Pure-data annotative visibility and placement-override result supplied via host hooks.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneAnnotativeEval {
    pub is_annotative: bool,
    pub visible: bool,
    pub override_location: Option<[f64; 3]>,
    pub override_rotation: Option<f64>,
    pub override_scale_factor: Option<[f64; 3]>,
}

impl Default for SceneAnnotativeEval {
    fn default() -> Self {
        Self {
            is_annotative: false,
            visible: true,
            override_location: None,
            override_rotation: None,
            override_scale_factor: None,
        }
    }
}

/// Host-registered L1 enabler hooks keeping `cad-scene-ir` free of `cad-enablers` coupling.
#[derive(Clone, Copy)]
pub struct SceneEnablerHooks {
    pub active_annotation_scale_name: fn(&acadrust::CadDocument) -> String,
    pub evaluate_field_handle:
        fn(&acadrust::CadDocument, acadrust::types::Handle, acadrust::types::Handle) -> Option<String>,
    pub evaluate_annotative:
        fn(&acadrust::CadDocument, &acadrust::entities::EntityCommon, &str) -> SceneAnnotativeEval,
    pub merge_legacy_multiline_attribs:
        fn(&[acadrust::entities::AttributeEntity], &acadrust::CadDocument) -> Vec<(String, String)>,
}

static SCENE_ENABLER_HOOKS: OnceLock<SceneEnablerHooks> = OnceLock::new();

/// Register host enabler hooks once during process bootstrap.
pub fn register_scene_enabler_hooks(hooks: SceneEnablerHooks) {
    let _ = SCENE_ENABLER_HOOKS.set(hooks);
}

fn scene_enabler_hooks() -> Option<&'static SceneEnablerHooks> {
    ensure_domain_hooks_bootstrapped();
    SCENE_ENABLER_HOOKS.get()
}

pub(crate) fn host_active_annotation_scale_name(doc: &acadrust::CadDocument) -> String {
    scene_enabler_hooks()
        .map(|h| (h.active_annotation_scale_name)(doc))
        .unwrap_or_else(|| "1:1".to_string())
}

pub(crate) fn host_evaluate_field_handle(
    doc: &acadrust::CadDocument,
    field_handle: acadrust::types::Handle,
    owner_handle: acadrust::types::Handle,
) -> Option<String> {
    scene_enabler_hooks().and_then(|h| (h.evaluate_field_handle)(doc, field_handle, owner_handle))
}

pub(crate) fn host_evaluate_annotative(
    doc: &acadrust::CadDocument,
    common: &acadrust::entities::EntityCommon,
    active_scale_name: &str,
) -> SceneAnnotativeEval {
    scene_enabler_hooks()
        .map(|h| (h.evaluate_annotative)(doc, common, active_scale_name))
        .unwrap_or_default()
}

pub(crate) fn host_merge_legacy_multiline_attribs(
    attribs: &[acadrust::entities::AttributeEntity],
    doc: &acadrust::CadDocument,
) -> Vec<(String, String)> {
    scene_enabler_hooks()
        .map(|h| (h.merge_legacy_multiline_attribs)(attribs, doc))
        .unwrap_or_default()
}
