//! Native pure-Rust `WebCadBackend` host + `maiyulao-cad web` CLI runner (`#[cfg(feature = "web")]`).
//!
//! Keeps `CORE_DOC_CACHE`, `SCENE_CACHE`, and a bounded per-sheet `WebSheetIndex` LRU warm in
//! memory across HTTP requests (zero subprocess cold starts, zero intermediate JSON scraping).

use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use cad_kernel::request_ctx::request_cancelled;
use cad_runtime::runtime_config::RuntimeConfig;
use cad_scene_ir::cache_version::FileVersion;
use cad_scene_ir::scene_ir::{
    build_web_sheet_index, extract_web_layer_table, extract_web_sheet_properties_filtered,
    PageCursor, QueryCountsOpts, QueryExecOpts, QueryPage, SceneQueryFilter, WebSheetIndex,
};
use cad_web::{
    start_server, ShutdownTrigger, WebBinaryFile, WebCadBackend, WebDrawingSvg, WebExportKind,
    WebExportRequest, WebNoteText, WebServerConfig, WebServerHandle,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::batch_frames::{export_stats_csv_bytes, StatsCsvKind};
use crate::command_dispatch::measure::{MeasureRegion, MeasureRequest};
use crate::command_dispatch::query::QueryResponse;
use crate::command_dispatch::{
    self, AuditLayoutBuildOpts, ContextOpts, DiffRequest, InspectRequest, JsonOutput,
    LayoutMeasureRequest, MeasureFinalizeOpts, MeasureFlagSpec, QueryFinalizeOpts,
    DEFAULT_INSPECT_MAX_TEXTS, DEFAULT_QUERY_LIMIT, DEFAULT_SVG_MAX_PX,
};
use crate::elicitation_eval::{self, EnvelopeFinalizeOpts};
use crate::health_annotate::{
    annotate_review_bytes_typed, audit_with_health, AnnotateReviewOpts, ReviewAnnotation,
};
use crate::native_enablers_bridge::AuditNativeOpts;
use crate::pdf_export::{export_pdf_to_vec, PdfExportMemOpts};
use crate::render::{render_scene_to_png_bytes, RenderMemOpts};
use crate::render_vello::RenderBackend;
use crate::response_envelope::{
    AuditLayoutBody, AuditLayoutBodyOpts, InspectCliEnvelope, ResponseEnvelope, TypedAgentEnvelope,
};
use crate::svg_labels::{export_svg_to_vec, SvgExportMemOpts};
use crate::{
    doc_loader, drawing, list_target_layouts_for_all_file, request_doc_id_or_derive,
    rule_pack_ctx, stats_impl_with_all_opts, topology, with_request_layout_snapshot, CadError,
};

const MAX_WEB_SHEET_CACHE: usize = 8;
const MAX_PINNED_SCENE_ENTITIES: usize = 250_000;
/// Every answer the page reads is in WCS, never turned upright by the drawing's UCS: the page
/// sends the coordinates it was given back as edits and notes, and both are written in WCS.
/// Same rule as `--no-rotate` in the Node server's `sheetArgs`. Finished exports do not use it.
const PAGE_AUTO_ROTATE: bool = false;
const WEB_INFO_INSPECT_FIELDS: &str = "doc_id,active_layout,layouts,other_layouts,visible_entities,bbox,probe,texts,title_block,design_notes,native_tables,missing_shx_fonts,xrefs,needs_oda_fallback,oda_fallback_reason";

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static WEB_BACKENDS: OnceLock<Mutex<Vec<Weak<NativeWebBackend>>>> = OnceLock::new();

/// Set once the server has joined its workers and removed its work directory, so the Windows
/// console-close handler can hold the process open until cleanup has finished.
static SHUTDOWN_COMPLETE: AtomicBool = AtomicBool::new(false);

#[derive(Serialize)]
struct NoExtra {}

struct ValueJson;

impl JsonOutput for ValueJson {
    type Output = Value;
    const DEGRADE_AXES: bool = false;

    fn write(self, _label: &str, value: &impl Serialize) -> Result<Value, CadError> {
        serde_json::to_value(value).map_err(|e| CadError::runtime(format!("Serialize web JSON: {e}")))
    }
}

struct CachedSheetEntry {
    file: PathBuf,
    layout: String,
    version: FileVersion,
    index: Arc<WebSheetIndex>,
}

struct PinnedWebDoc {
    file: PathBuf,
    version: FileVersion,
    _doc: Arc<doc_loader::CachedCadDoc>,
}

/// Pure-Rust in-process [`WebCadBackend`] wired directly into L1..L5 CAD engines.
pub struct NativeWebBackend {
    sheet_cache: Mutex<VecDeque<CachedSheetEntry>>,
    sheet_locks: cad_scene_ir::cache_version::KeyLocks,
    active_doc: Mutex<Option<PinnedWebDoc>>,
    allow_external_xrefs: bool,
}

fn evict_idle_web_backends() {
    let Some(reg) = WEB_BACKENDS.get() else {
        return;
    };
    let live: Vec<Arc<NativeWebBackend>> = {
        let mut guard = reg.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|w| w.strong_count() > 0);
        guard.iter().filter_map(Weak::upgrade).collect()
    };
    let mut dropped_any = false;
    for backend in live {
        if backend.active_doc.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() {
            dropped_any = true;
        }
        let mut sheets = backend.sheet_cache.lock().unwrap_or_else(|e| e.into_inner());
        if !sheets.is_empty() {
            sheets.clear();
            dropped_any = true;
        }
    }
    if dropped_any {
        cad_scene_ir::maybe_trim_heap(60_000);
    }
}

impl NativeWebBackend {
    fn new(allow_external_xrefs: bool) -> Self {
        Self {
            sheet_cache: Mutex::new(VecDeque::with_capacity(MAX_WEB_SHEET_CACHE)),
            sheet_locks: cad_scene_ir::cache_version::KeyLocks::new(),
            active_doc: Mutex::new(None),
            allow_external_xrefs,
        }
    }

    fn with_xref_scope<T>(&self, f: impl FnOnce() -> T) -> T {
        let _xrefs = crate::fidelity_ext::enter_allow_external_xrefs(self.allow_external_xrefs);
        f()
    }

    fn evict_doc(&self, doc_path: &Path) {
        {
            let mut guard = self.active_doc.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_some_and(|cur| cur.file == doc_path) {
                guard.take();
            }
        }
        let mut sheets = self.sheet_cache.lock().unwrap_or_else(|e| e.into_inner());
        sheets.retain(|entry| entry.file != doc_path);
    }

    fn clear_all(&self) {
        self.active_doc.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.sheet_cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn new_shared() -> Arc<Self> {
        Self::with_allow_external_xrefs(false)
    }

    pub fn with_allow_external_xrefs(allow_external_xrefs: bool) -> Arc<Self> {
        let backend = Arc::new(Self::new(allow_external_xrefs));
        let reg = WEB_BACKENDS.get_or_init(|| {
            cad_runtime::memory_budget::register_cache_eviction_hook(evict_idle_web_backends);
            Mutex::new(Vec::new())
        });
        let mut guard = reg.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|w| w.strong_count() > 0);
        guard.push(Arc::downgrade(&backend));
        backend
    }

    fn pin_active_doc(
        &self,
        doc_path: &Path,
        version: FileVersion,
        doc: &Arc<doc_loader::CachedCadDoc>,
    ) {
        let mut guard = self.active_doc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = guard.as_ref() {
            if cur.file == doc_path && cur.version.same_content(version) {
                return;
            }
        }
        *guard = Some(PinnedWebDoc {
            file: doc_path.to_path_buf(),
            version,
            _doc: Arc::clone(doc),
        });
    }

    fn resolve_layout_version(&self, doc_path: &Path, layout: &str) -> Result<(String, FileVersion), CadError> {
        let file = path_str(doc_path)?;
        let (cached, _, version) = doc_loader::load_versioned_doc_for_layout(file, layout, None)?;
        self.pin_active_doc(doc_path, version, &cached);
        let (resolved, _, _, _) =
            cad_scene_ir::geometry_core::resolve_active_layout(&cached.doc, layout, cached.layer_states())
                .map_err(|e| CadError::from_message(&e))?;
        Ok((resolved, version))
    }

    fn lookup_sheet_cache(
        &self,
        doc_path: &Path,
        resolved: &str,
        version: FileVersion,
    ) -> Option<Arc<WebSheetIndex>> {
        let mut guard = self.sheet_cache.lock().unwrap_or_else(|e| e.into_inner());
        let pos = guard
            .iter()
            .position(|e| e.file == doc_path && e.layout == resolved && e.version.same_content(version))?;
        let hit = guard.remove(pos)?;
        let index = Arc::clone(&hit.index);
        guard.push_back(hit);
        Some(index)
    }

    fn sheet_index(&self, doc_path: &Path, layout: &str) -> Result<Arc<WebSheetIndex>, CadError> {
        ensure_not_cancelled()?;
        let file = path_str(doc_path)?;
        // Drop `cached` immediately before looking up `sheet_cache` or allocating a scene/index.
        let (resolved, version) = self.resolve_layout_version(doc_path, layout)?;
        if let Some(hit) = self.lookup_sheet_cache(doc_path, &resolved, version) {
            return Ok(hit);
        }
        let key_lock = self.sheet_locks.acquire(&format!("{}:{resolved}", doc_path.display()));
        let _guard = cad_scene_ir::cache_version::wait_for_key(&key_lock).map_err(CadError::from)?;
        if let Some(hit) = self.lookup_sheet_cache(doc_path, &resolved, version) {
            return Ok(hit);
        }
        ensure_not_cancelled()?;
        let scene = crate::scene_ir::load_or_build_scene_with_rotate(file, &resolved, PAGE_AUTO_ROTATE)
            .map_err(CadError::from)?;
        let index = build_web_sheet_index(&scene)?;
        let release_mega = scene.entities.len() > MAX_PINNED_SCENE_ENTITIES;
        drop(scene);
        {
            let mut guard = self.sheet_cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|e| !(e.file == doc_path && e.layout == resolved));
            if guard.len() >= MAX_WEB_SHEET_CACHE {
                guard.pop_front();
            }
            guard.push_back(CachedSheetEntry {
                file: doc_path.to_path_buf(),
                layout: resolved,
                version,
                index: Arc::clone(&index),
            });
        }
        if release_mega {
            cad_scene_ir::maybe_trim_heap(MAX_PINNED_SCENE_ENTITIES);
        }
        Ok(index)
    }
}

fn ensure_not_cancelled() -> Result<(), CadError> {
    if request_cancelled() {
        return Err(CadError::runtime("Cancelled: web request aborted"));
    }
    Ok(())
}

fn path_str(path: &Path) -> Result<&str, CadError> {
    path.to_str()
        .ok_or_else(|| CadError::invalid_args("path is not valid UTF-8"))
}

#[derive(Default)]
struct FastEntityStats {
    visible: usize,
    solid_3d: usize,
    ole2frame: usize,
    /// Every direct TEXT/MTEXT with a usable height, including those past the height sample.
    texts_total: usize,
    heights: Vec<f64>,
}

fn push_fast_leaf_stats(e: &acadrust::EntityType, out: &mut FastEntityStats) {
    out.visible = out.visible.saturating_add(1);
    match e {
        acadrust::EntityType::Solid3D(_)
        | acadrust::EntityType::Surface(_)
        | acadrust::EntityType::Mesh(_)
        | acadrust::EntityType::PolyfaceMesh(_)
        | acadrust::EntityType::PolygonMesh(_) => out.solid_3d = out.solid_3d.saturating_add(1),
        acadrust::EntityType::Ole2Frame(_) => out.ole2frame = out.ole2frame.saturating_add(1),
        _ => {}
    }
    let ht = match e {
        acadrust::EntityType::Text(t) => Some(t.height),
        acadrust::EntityType::MText(m) => Some(m.height),
        _ => None,
    };
    if let Some(v) = ht.filter(|v| v.is_finite() && *v > 0.0) {
        out.texts_total = out.texts_total.saturating_add(1);
        if out.heights.len() < DEFAULT_INSPECT_MAX_TEXTS {
            out.heights.push(v);
        }
    }
}

/// Completeness diagnostics every opening summary carries, whichever path built it: how many
/// texts the sheet has against the capped sample sent, and how many block references the
/// nesting-depth and cycle guards cut off. Same counters and caps as the shared inspect walker.
fn opening_limits(
    summary: &mut Value,
    texts_total: usize,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
) {
    if let Some(obj) = summary.as_object_mut() {
        obj.insert("texts_total".into(), json!(texts_total));
        obj.insert("texts_truncated".into(), json!(texts_total > DEFAULT_INSPECT_MAX_TEXTS));
        obj.insert("depth_truncated_count".into(), json!(depth_truncated_count));
        obj.insert("cycle_refs_count".into(), json!(cycle_refs_count));
    }
}

/// `expansion_deferred_reason` for a walker error the opening may degrade on, or `None` when
/// the error must still fail the opening. Only `ResourceLimit` refusals qualify; the working-set
/// (memory budget) admission is reported apart from the other hard caps (expansion budget,
/// entity/step limits) so the client can tell "this process is short on memory right now" from
/// "this drawing exceeds a fixed limit".
fn budget_refusal_reason(err: &CadError) -> Option<&'static str> {
    match err {
        CadError::ResourceLimit { memory_budget: true, .. } => Some("memory_budget"),
        CadError::ResourceLimit { memory_budget: false, .. } => Some("resource_limit"),
        _ => None,
    }
}

/// Preflight array expansion before requesting the normal inspect walker. The initial
/// view of a large drawing must still open without building its expanded scene (#991).
fn inspect_web_fast(backend: &NativeWebBackend, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (cached, _, version) = doc_loader::load_versioned_doc_for_layout(file, layout, None)?;
    backend.pin_active_doc(doc_path, version, &cached);
    let doc_id = crate::cache_version::verify_request_snapshot_version_typed(doc_path, None)?;
    let (raw_layout, layout_block, ents, layouts, _) =
        cad_scene_ir::geometry_core::resolve_active_layout_with_reason(
            &cached.doc,
            layout,
            cached.layer_states(),
        )
        .map_err(CadError::from)?;
    let active_layout = cached.decode_ctx.decode_text(&raw_layout, "");
    let other_layouts: Vec<Value> = layouts
        .iter()
        .filter(|l| l.raw_name != raw_layout && l.entities > 0)
        .map(|l| {
            json!({
                "name": l.name,
                "entities": l.entities,
                "texts": l.direct_texts,
                "direct_native_tables": l.direct_native_tables,
                "drawing_title": Value::Null,
                "hint": format!("Switch sheet to \"{}\"", l.name),
            })
        })
        .collect();
    // Scoped to what this sheet's walk reaches: Model alone, or a paper sheet plus the Model
    // Space its viewports show. A clamped array on another paper sheet must not degrade it.
    let (expanded, clamped) = doc_loader::estimate_expanded_entities_for_layout(&cached.doc, layout_block);
    ensure_not_cancelled()?;
    let mut deferred_reason = if clamped > 0 {
        Some("clamped_array")
    } else if expanded > MAX_PINNED_SCENE_ENTITIES as u64 || ents.len() > MAX_PINNED_SCENE_ENTITIES {
        Some("entity_budget")
    } else {
        None
    };
    let mut deferred_detail: Option<String> = None;
    if deferred_reason.is_none() {
        // Use the resolved tab rather than "auto": do not scan other paper layouts for
        // title blocks. Field projection skips frames, row retention and table extraction.
        match crate::inspect_engine::inspect_for_output(
            file, &cached, &raw_layout, PAGE_AUTO_ROTATE, false,
            Some("visible_entities,bbox,texts,needs_oda_fallback,oda_fallback_reason"), false,
        ) {
            Ok((info, _)) => {
                ensure_not_cancelled()?;
                return Ok(expanded_opening(doc_id, info, other_layouts, &cached));
            }
            Err(raw) => {
                // The entity count above is only a cheap pre-filter. Whether the walker fits is
                // decided by its own working-set admission (per expanded entity, plus the
                // inspection reservation) against the budget left in this process. A budget
                // refusal degrades to the deferred summary; every other error still fails.
                let err = CadError::from(raw);
                let Some(reason) = budget_refusal_reason(&err) else {
                    return Err(err);
                };
                deferred_reason = Some(reason);
                deferred_detail = Some(err.to_string());
            }
        }
        ensure_not_cancelled()?;
    }
    // Never interpret definition-space coordinates as placed geometry. For a deferred
    // sheet only top-level visible objects and their direct text samples are available.
    let mut totals = FastEntityStats::default();
    for e in &ents {
        if doc_loader::entity_is_visible(e, cached.layer_states()) {
            push_fast_leaf_stats(e, &mut totals);
        }
    }
    // Walks block definitions once each (memoized, step-bounded); no placement is expanded.
    let (depth_truncated_count, cycle_refs_count) =
        crate::inspect_engine::count_block_limits(&cached.doc, &ents, cached.layer_states());
    let texts_total = totals.texts_total;
    let text_heights: Vec<Value> = totals.heights.into_iter().map(|ht| json!({ "height": ht })).collect();
    let xrefs: Vec<String> = cached
        .doc
        .block_records
        .iter()
        .filter(|b| cad_scene_ir::fidelity_ext::is_xref_block(b))
        .map(|b| b.name.clone())
        .collect();
    let solid_3d = crate::inspect_engine::diagnostics::solid_3d_dominance_from_counts(
        totals.solid_3d,
        totals.visible,
        text_heights.len(),
    );
    let (needs_oda_fallback, oda_fallback_reason) = crate::inspect_engine::diagnostics::resolve_oda_fallback(
        &solid_3d,
        cached.probe.tianzheng_suspected,
        crate::inspect_engine::diagnostics::UnresolvedCounts {
            unrendered_ole: totals.ole2frame,
            unknown_entities: cached.probe.unknown_entities,
            unextracted_proxy: 0,
            proxy_banners: 0,
        },
    );
    let mut summary = json!({
        "doc_id": doc_id,
        "active_layout": active_layout,
        "layouts": layouts,
        "other_layouts": other_layouts,
        "visible_entities": totals.visible,
        "expansion_deferred": true,
        "expansion_deferred_reason": deferred_reason,
        "mega_sheet_entities": MAX_PINNED_SCENE_ENTITIES,
        "probe": cached.probe,
        "texts": text_heights,
        "missing_shx_fonts": [],
        "missing_shx_fonts_deferred": true,
        "xrefs": xrefs,
        "needs_oda_fallback": needs_oda_fallback,
        "oda_fallback_reason": oda_fallback_reason,
        "oda_fallback_provisional": true,
    });
    if let (Some(detail), Some(obj)) = (deferred_detail, summary.as_object_mut()) {
        obj.insert("expansion_deferred_detail".into(), json!(detail));
    }
    opening_limits(&mut summary, texts_total, depth_truncated_count, cycle_refs_count);
    Ok(json!({ "doc_id": doc_id, "snapshot_version": doc_id, "inspect": summary }))
}

/// Opening summary from the shared inspect walker, the same placement the detail view reads.
fn expanded_opening(
    doc_id: String,
    mut info: crate::InspectOutput,
    other_layouts: Vec<Value>,
    cached: &doc_loader::CachedCadDoc,
) -> Value {
    let texts_total = info.texts.len();
    info.texts.truncate(DEFAULT_INSPECT_MAX_TEXTS);
    let mut summary = json!({
        "doc_id": doc_id,
        "active_layout": info.active_layout,
        "layouts": info.layouts,
        "other_layouts": other_layouts,
        "visible_entities": info.visible_entities,
        "mega_sheet_entities": MAX_PINNED_SCENE_ENTITIES,
        "probe": cached.probe,
        "bbox": info.bbox,
        "extents_bbox": info.extents_bbox,
        "texts": info.texts,
        "missing_shx_fonts": [],
        "missing_shx_fonts_deferred": true,
        "xrefs": info.xrefs,
        "needs_oda_fallback": info.needs_oda_fallback,
        "oda_fallback_reason": info.oda_fallback_reason,
        "oda_fallback_provisional": true,
        "expansion_deferred": false,
        "expansion_deferred_reason": Value::Null,
    });
    opening_limits(&mut summary, texts_total, info.depth_truncated_count, info.cycle_refs_count);
    json!({ "doc_id": doc_id, "snapshot_version": doc_id, "inspect": summary })
}

fn inspect_in_request(doc_path: &Path, layout: &str) -> Result<Value, CadError> {
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(doc_path, None)?;
    let cached = doc_loader::load_cad_doc_cached_typed(file)?;
    let req = InspectRequest {
        file,
        layout,
        auto_rotate: PAGE_AUTO_ROTATE,
        fields: if layout.eq_ignore_ascii_case("all") {
            None
        } else {
            Some(WEB_INFO_INSPECT_FIELDS)
        },
        full: false,
        include_entities: false,
        include_occluded: false,
        max_texts: DEFAULT_INSPECT_MAX_TEXTS,
        budget_tokens: None,
        sheet_set: None,
        out: None,
        recursive: false,
        max_files: None,
        preview: None,
        max_kb: None,
        ctx: ContextOpts::default(),
    };
    if layout.eq_ignore_ascii_case("all") {
        let (res, top_inspect) = command_dispatch::inspect_all_layouts_enriched(
            &req,
            &cached,
            source_file.as_deref(),
            &pack,
            true,
        )?;
        let doc_id = res.doc_id.clone().or_else(|| request_doc_id_or_derive(file));
        let wrapped = TypedAgentEnvelope::with_doc_id(&top_inspect, doc_id.as_deref(), NoExtra {});
        let cli_env = InspectCliEnvelope {
            doc_id: doc_id.as_deref(),
            inspect: &wrapped,
            preview: None,
        };
        return serde_json::to_value(cli_env)
            .map_err(|e| CadError::runtime(format!("Failed serializing inspect envelope: {e}")));
    }
    let inspect_val = command_dispatch::inspect_single_layout_enriched(
        &req,
        &cached,
        layout,
        true,
        source_file.as_deref(),
        &pack,
    )?;
    let doc_id = inspect_val
        .get("doc_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| request_doc_id_or_derive(file));
    let cli_env = InspectCliEnvelope {
        doc_id: doc_id.as_deref(),
        inspect: &inspect_val,
        preview: None,
    };
    serde_json::to_value(cli_env)
        .map_err(|e| CadError::runtime(format!("Failed serializing inspect envelope: {e}")))
}

fn layers_in_request(doc_path: &Path, layout: &str) -> Result<Value, CadError> {
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(doc_path, None)?;
    let counts = QueryPage::counts_typed(
        file,
        layout,
        &QueryCountsOpts {
            auto_rotate: PAGE_AUTO_ROTATE,
            filter: SceneQueryFilter {
                bbox: None,
                layers: &[],
                etypes: &[],
                block_name: None,
                text_filter: None,
                include_occluded: false,
                include_hidden_layers: false,
            },
            instances: false,
            group_by: Some("layer"),
        },
    )?;
    let doc_id = crate::cache_version::verify_request_snapshot_version_typed(doc_path, None)?;
    let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
        target_path: doc_path,
        source_file: source_file.as_deref(),
        pack: &pack,
        save_context: false,
        fields_filter: None,
    })?;
    let wrapped = TypedAgentEnvelope::with_doc_id(&counts, Some(doc_id.as_str()), &envelope)
        .with_snapshot_version(Some(doc_id.as_str()));
    serde_json::to_value(wrapped)
        .map_err(|e| CadError::runtime(format!("Failed serializing layers count: {e}")))
}

enum WebMeasureMode<'a> {
    Stats { fast: bool },
    Rooms,
    Instances(&'a str),
}

fn measure_in_request(
    doc_path: &Path,
    layout: &str,
    mode: WebMeasureMode<'_>,
) -> Result<Value, CadError> {
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(doc_path, None)?;
    let (eff_unit, eff_scale, unit_from_context) =
        rule_pack_ctx::resolve_measure_priors(None, None, &pack);
    let (rooms, instances, block_opt, limit, fast) = match mode {
        WebMeasureMode::Stats { fast } => (false, false, None, DEFAULT_QUERY_LIMIT, fast),
        WebMeasureMode::Rooms => (true, false, None, 0, false),
        // Every placed block of a takeoff row: a capped page would highlight fewer than the row counts (#867).
        WebMeasureMode::Instances(blk) => (false, true, (!blk.is_empty()).then_some(blk), 0, false),
    };
    let request = MeasureRequest {
        flags: MeasureFlagSpec {
            layout,
            only: None,
            loops: false,
            rooms,
            symbols: false,
            instances,
            line_faces: false,
            mixed_faces: false,
            has_csv_dir: false,
            has_xlsx: false,
            has_gap_tol: false,
            has_block: block_opt.is_some(),
            has_source: false,
            unit: None,
            scale: None,
            gap_tol: None,
            min_area: Some(0.0),
        },
        options: LayoutMeasureRequest {
            file,
            auto_rotate: PAGE_AUTO_ROTATE,
            layers: &[],
            layer_csv: None,
            min_area: 0.0,
            include_vertices: rooms,
            limit,
            unit: eff_unit,
            scale: eff_scale,
            include_nonplot_layers: false,
            gap_tol: None,
            include_occluded: false,
            unit_from_context,
            scale_from_context: eff_scale.is_some(),
            skip_closed_loops: fast,
        },
        finalize: MeasureFinalizeOpts {
            file,
            active_layout: Some("all"),
            unit_name: None,
            calibrated_m_per_unit: None,
            region_bbox: None,
            skip_block_enrichments: true,
            unit_from_context,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
        },
        offset: 0,
        block: block_opt,
        csv_dir: None,
        xlsx: None,
        only: None,
    };
    // Same flag contract as CLI `measure` and `cad.measure`: rooms refuse `layout=all` (#1726).
    request.flags.validate()?;
    if layout.eq_ignore_ascii_case("all") {
        let layouts = list_target_layouts_for_all_file(file).map_err(CadError::from)?;
        return request.write_all(&layouts, |_| Ok(None), ValueJson);
    }
    let (active, reason) = command_dispatch::resolve_measure_norm_layout(file, layout)?;
    let region = MeasureRegion {
        layout: &active,
        reason: reason.as_deref(),
        bbox: None,
    };
    request.write_single(&region, |_| Ok(None), ValueJson)
}

fn audit_in_request(doc_path: &Path, layout: &str, spec: bool) -> Result<Value, CadError> {
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(doc_path, None)?;
    let eff_domain = rule_pack_ctx::resolve_audit_domain("core", &pack).to_string();
    let native_opts = AuditNativeOpts {
        dwg_path: Some(doc_path),
        layout: None,
        standards_path: None,
        layer_state_path: None,
        accore_plugin_path: None,
    };
    let env_opts = EnvelopeFinalizeOpts {
        target_path: doc_path,
        source_file: source_file.as_deref(),
        pack: &pack,
        save_context: false,
        fields_filter: None,
    };
    if layout.eq_ignore_ascii_case("all") {
        let (mut multi_body, signals, agg_metrics) = command_dispatch::audit_all_layouts(
            AuditLayoutBuildOpts {
                file,
                layout: "all",
                auto_rotate: PAGE_AUTO_ROTATE,
                domain: &eff_domain,
                bbox_filter: None,
                layers: &[],
                max_anomalies: None,
                pack: &pack,
            },
            None,
            false,
            true,
            |_| Ok(None),
        )?;
        let (native, envelope) = command_dispatch::build_audit_enablers_and_envelope(
            file,
            &signals,
            &agg_metrics,
            &native_opts,
            &env_opts,
            true,
        )?;
        let doc_id = request_doc_id_or_derive(file);
        multi_body.native = Some(&native);
        return serde_json::to_value(ResponseEnvelope::with_context(
            doc_id,
            command_dispatch::with_drawing_spec(multi_body, doc_path, spec)?,
            envelope.unwrap_or_default(),
        ))
        .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout audit: {e}")));
    }
    let (res, health) = audit_with_health(file, layout, PAGE_AUTO_ROTATE, None, &[], None)?;
    let eff_layout = res.active_layout.clone();
    let prepared = command_dispatch::prepare_audit_layout(
        &res,
        &AuditLayoutBuildOpts {
            file,
            layout: &eff_layout,
            auto_rotate: PAGE_AUTO_ROTATE,
            domain: &eff_domain,
            bbox_filter: None,
            layers: &[],
            max_anomalies: None,
            pack: &pack,
        },
    )?;
    let (native, envelope) = command_dispatch::build_audit_enablers_and_envelope(
        file,
        &prepared.signals,
        &prepared.metrics,
        &AuditNativeOpts {
            layout: Some(&eff_layout),
            ..native_opts
        },
        &env_opts,
        true,
    )?;
    let doc_id = request_doc_id_or_derive(file);
    let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
        res: &res,
        health: &health,
        domain: &eff_domain,
        domain_payload: &prepared.domain_result.payload,
        extra_degraded_reasons: &prepared.domain_result.extra_degraded_reasons,
        max_anomalies: None,
        item_axis_grid: None,
        axis_grid_summary: None,
        native: Some(&native),
        context: envelope.as_ref(),
        line_faces: None,
        spec_audit: None,
    });
    let checked = command_dispatch::with_drawing_spec(body, doc_path, spec)?;
    serde_json::to_value(ResponseEnvelope::new(doc_id, checked))
        .map_err(|e| CadError::runtime(format!("Failed serializing audit response: {e}")))
}

fn search_in_request(doc_path: &Path, layout: &str, raw_text: &str) -> Result<Value, CadError> {
    let cleaned: String = raw_text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let pattern = cleaned.trim();
    if pattern.is_empty() {
        return Ok(json!({ "total": 0, "hits": [] }));
    }
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(doc_path, None)?;
    let response = QueryResponse {
        finalize: QueryFinalizeOpts {
            file,
            layout,
            auto_rotate: PAGE_AUTO_ROTATE,
            instances: false,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
        },
        expected: None,
        with_axes: false,
        include_blocks: false,
    };
    let opts = QueryExecOpts {
        auto_rotate: PAGE_AUTO_ROTATE,
        filter: SceneQueryFilter {
            bbox: None,
            layers: &[],
            etypes: &[],
            block_name: None,
            text_filter: Some((pattern, false)),
            include_occluded: false,
            include_hidden_layers: false,
        },
        cursor: PageCursor::new(0, 40),
        include_points: false,
        include_raw_text: false,
        instances: false,
    };
    if layout.eq_ignore_ascii_case("all") {
        let (_count, val) = command_dispatch::query::query_all_layouts(file, &opts, |_| Ok(None))?;
        return QueryResponse {
            finalize: QueryFinalizeOpts {
                layout: "all",
                ..response.finalize
            },
            ..response
        }
        .write_map(val, ValueJson);
    }
    let page = response.load_page(&opts, false)?;
    response.write_page(&page, &opts, ValueJson)
}

fn export_binary_file(doc_path: &Path, req: &WebExportRequest) -> Result<WebBinaryFile, CadError> {
    ensure_not_cancelled()?;
    let file = path_str(doc_path)?;
    let (data, content_type) = match req.kind {
        WebExportKind::Drawing => {
            let bytes = fs::read(doc_path)
                .map_err(|e| CadError::io(format!("Failed reading drawing {}: {e}", doc_path.display()), &e))?;
            (bytes, "application/octet-stream")
        }
        WebExportKind::Dxf => {
            let (_out, bytes) = annotate_review_bytes_typed(
                file,
                false,
                &[],
                &AnnotateReviewOpts {
                    include_audit_anomalies: false,
                    layer_name: Some("0"),
                    layout: "Model",
                    auto_rotate: false,
                    allow_lossy_dwg: false,
                    strict_lossless: false,
                    overlay: false,
                },
            )?;
            (bytes, "application/octet-stream")
        }
        WebExportKind::Pdf | WebExportKind::PdfAll => {
            let layout_arg = if req.kind == WebExportKind::PdfAll { "all" } else { &req.layout };
            let (_out, bytes) = export_pdf_to_vec(&PdfExportMemOpts {
                path: file,
                layout: layout_arg,
                auto_rotate: true,
                theme: "color",
                bbox_opt: None,
                font_path: None,
                ctb_path: None,
                coord_grid: false,
                layers: None,
                physical: false,
                stb_layers: None,
                shx_dir: None,
            })?;
            (bytes, "application/pdf")
        }
        WebExportKind::Svg => {
            let (_out, bytes) = export_svg_to_vec(&SvgExportMemOpts {
                path: file,
                layout: &req.layout,
                auto_rotate: true,
                theme: "color",
                bbox_override: None,
                max_px: DEFAULT_SVG_MAX_PX,
                ctb_path: None,
                layers: None,
                font_path: None,
                shx_dir: None,
            })?;
            (bytes, "image/svg+xml; charset=utf-8")
        }
        WebExportKind::Png => {
            let (_out, bytes) = render_scene_to_png_bytes(&RenderMemOpts {
                path: file,
                layout: &req.layout,
                auto_rotate: true,
                theme: "color",
                bbox_override: None,
                max_px: 4096,
                font_path: None,
                ctb_path: None,
                coord_grid: false,
                revcloud_boxes: &[],
                shx_dir: None,
                layers: None,
                renderer: RenderBackend::default(),
            })?;
            (bytes, "image/png")
        }
        WebExportKind::CsvBlocks | WebExportKind::CsvLayers => {
            let stats = stats_impl_with_all_opts(
                file,
                &req.layout,
                true,
                None,
                None,
                None,
                None,
                false,
                None,
                false,
            )
            .map_err(CadError::from)?;
            let kind = if req.kind == WebExportKind::CsvBlocks {
                StatsCsvKind::Blocks
            } else {
                StatsCsvKind::Layers
            };
            let bytes = export_stats_csv_bytes(&stats, kind)?;
            (bytes, "text/csv; charset=utf-8")
        }
        WebExportKind::NotesDwg | WebExportKind::NotesDxf => {
            let notes = req
                .notes
                .iter()
                .map(|WebNoteText { x, y, message }| ReviewAnnotation {
                    x: *x,
                    y: *y,
                    message: message.clone(),
                    radius: None,
                    severity: None,
                })
                .collect::<Vec<_>>();
            let out_is_dwg = req.kind == WebExportKind::NotesDwg;
            let (_out, bytes) = annotate_review_bytes_typed(
                file,
                out_is_dwg,
                &notes,
                &AnnotateReviewOpts {
                    include_audit_anomalies: req.include_audit,
                    layer_name: Some("AI_REVIEW_NOTES"),
                    layout: &req.layout,
                    auto_rotate: false,
                    allow_lossy_dwg: false,
                    strict_lossless: false,
                    overlay: false,
                },
            )?;
            (bytes, "application/octet-stream")
        }
    };
    let stem = doc_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("drawing");
    let (ext, suffix) = req.kind.file_ext_and_suffix();
    let eff_ext = if req.kind == WebExportKind::Drawing {
        doc_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default()
    } else {
        ext.to_string()
    };
    Ok(WebBinaryFile {
        data,
        file_name: format!("{stem}{suffix}{eff_ext}"),
        content_type: content_type.to_string(),
    })
}

impl WebCadBackend for NativeWebBackend {
    fn inspect(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        self.inspect_with_detail(doc_path, layout, false)
    }

    fn inspect_with_detail(
        &self,
        doc_path: &Path,
        layout: &str,
        full_info: bool,
    ) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || {
                if !full_info && !layout.eq_ignore_ascii_case("all") {
                    inspect_web_fast(self, doc_path, layout)
                } else {
                    inspect_in_request(doc_path, layout)
                }
            })
        })
    }

    fn layers(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || {
                let (resolved, _) = self.resolve_layout_version(doc_path, layout)?;
                layers_in_request(doc_path, &resolved)
            })
        })
    }

    fn layer_table(&self, doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        ensure_not_cancelled()?;
        let file = path_str(doc_path)?;
        let cached = self.with_xref_scope(|| doc_loader::load_cad_doc_cached_typed(file))?;
        serde_json::to_value(extract_web_layer_table(&cached))
            .map_err(|e| CadError::runtime(format!("Failed serializing layer table: {e}")))
    }

    fn properties(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        self.properties_filtered(doc_path, layout, None)
    }

    fn properties_filtered(
        &self,
        doc_path: &Path,
        layout: &str,
        handles: Option<&[String]>,
    ) -> Result<Value, CadError> {
        ensure_not_cancelled()?;
        let file = path_str(doc_path)?;
        let (cached, _, _) =
            self.with_xref_scope(|| doc_loader::load_versioned_doc_for_layout(file, layout, None))?;
        serde_json::to_value(extract_web_sheet_properties_filtered(&cached, layout, handles)?)
            .map_err(|e| CadError::runtime(format!("Failed serializing properties: {e}")))
    }

    fn measure(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        self.measure_with_opts(doc_path, layout, false)
    }

    fn measure_with_opts(
        &self,
        doc_path: &Path,
        layout: &str,
        fast: bool,
    ) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || {
                measure_in_request(doc_path, layout, WebMeasureMode::Stats { fast })
            })
        })
    }

    fn rooms(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || {
                measure_in_request(doc_path, layout, WebMeasureMode::Rooms)
            })
        })
    }

    fn rooms_binary(&self, doc_path: &Path, layout: &str) -> Result<Option<Vec<u8>>, CadError> {
        let val = self.rooms(doc_path, layout)?;
        Ok(Some(crate::web_binary_panels::encode_rooms_binary_v1(&val)?))
    }

    fn audit(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        self.audit_with_spec(doc_path, layout, false)
    }

    fn audit_with_spec(&self, doc_path: &Path, layout: &str, spec: bool) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || audit_in_request(doc_path, layout, spec))
        })
    }

    fn instances(&self, doc_path: &Path, layout: &str, block: &str) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || {
                measure_in_request(doc_path, layout, WebMeasureMode::Instances(block))
            })
        })
    }

    fn instances_binary(
        &self,
        doc_path: &Path,
        layout: &str,
        block: &str,
    ) -> Result<Option<Vec<u8>>, CadError> {
        let val = self.instances(doc_path, layout, block)?;
        Ok(Some(crate::web_binary_panels::encode_instances_binary_v1(&val)?))
    }

    fn search(&self, doc_path: &Path, layout: &str, text: &str) -> Result<Value, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, layout, || search_in_request(doc_path, layout, text))
        })
    }

    fn pick_at(
        &self,
        doc_path: &Path,
        layout: &str,
        bbox: [f64; 4],
        limit: usize,
    ) -> Result<Value, CadError> {
        self.pick_at_query(doc_path, cad_web::WebPickQuery { layout, bbox, limit, inside_only: false })
    }

    fn pick_at_query(
        &self,
        doc_path: &Path,
        query: cad_web::WebPickQuery<'_>,
    ) -> Result<Value, CadError> {
        let index = self.with_xref_scope(|| self.sheet_index(doc_path, query.layout))?;
        let res = index.query_at_with_mode(query.bbox, query.limit, query.inside_only)?;
        serde_json::to_value(res)
            .map_err(|e| CadError::runtime(format!("Failed serializing picked entities: {e}")))
    }

    fn pick_handles(
        &self,
        doc_path: &Path,
        layout: &str,
        handles: &[String],
    ) -> Result<Value, CadError> {
        let index = self.with_xref_scope(|| self.sheet_index(doc_path, layout))?;
        let res = index.query_handles(handles)?;
        serde_json::to_value(res)
            .map_err(|e| CadError::runtime(format!("Failed serializing handle entities: {e}")))
    }

    fn pick_binary(&self, doc_path: &Path, layout: &str) -> Result<Option<cad_web::SharedBytes>, CadError> {
        let index = self.with_xref_scope(|| self.sheet_index(doc_path, layout))?;
        Ok(Some(index.pick_binary_shared()?))
    }

    fn snap_json(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        let index = self.with_xref_scope(|| self.sheet_index(doc_path, layout))?;
        serde_json::to_value(index.to_snap_json()?)
            .map_err(|e| CadError::runtime(format!("Failed serializing snap geometry: {e}")))
    }

    fn snap_binary(&self, doc_path: &Path, layout: &str) -> Result<cad_web::SharedBytes, CadError> {
        let index = self.with_xref_scope(|| self.sheet_index(doc_path, layout))?;
        Ok(index.snap_binary_shared())
    }

    fn render_svg(
        &self,
        doc_path: &Path,
        layout: &str,
        theme: &str,
    ) -> Result<WebDrawingSvg, CadError> {
        ensure_not_cancelled()?;
        let file = path_str(doc_path)?;
        match self.with_xref_scope(|| {
            export_svg_to_vec(&SvgExportMemOpts {
                path: file,
                layout,
                auto_rotate: PAGE_AUTO_ROTATE,
                theme,
                bbox_override: None,
                max_px: DEFAULT_SVG_MAX_PX,
                ctb_path: None,
                layers: None,
                font_path: None,
                shx_dir: None,
            })
        }) {
            Ok((outcome, svg_bytes)) => Ok(WebDrawingSvg {
                layout: outcome.layout,
                width: outcome.width,
                height: outcome.height,
                bbox: outcome.bbox,
                elements: outcome.elements_written,
                can_order: true,
                unseen: false,
                svg_bytes: svg_bytes.into(),
            }),
            Err(CadError::EmptyDrawing(msg)) => blank_model_svg_fallback(file, layout, msg),
            Err(err) => Err(err),
        }
    }

    fn render_binary(
        &self,
        doc_path: &Path,
        layout: &str,
        theme: &str,
    ) -> Result<Option<WebDrawingSvg>, CadError> {
        ensure_not_cancelled()?;
        let file = path_str(doc_path)?;
        match self.with_xref_scope(|| {
            crate::draw_binary::export_draw_binary_to_vec(&SvgExportMemOpts {
                path: file,
                layout,
                auto_rotate: PAGE_AUTO_ROTATE,
                theme,
                bbox_override: None,
                max_px: DEFAULT_SVG_MAX_PX,
                ctb_path: None,
                layers: None,
                font_path: None,
                shx_dir: None,
            })
        }) {
            Ok(Some((outcome, bytes))) => Ok(Some(WebDrawingSvg {
                layout: outcome.layout,
                width: outcome.width,
                height: outcome.height,
                bbox: outcome.bbox,
                elements: outcome.elements_written,
                can_order: true,
                unseen: false,
                svg_bytes: bytes.into(),
            })),
            Ok(None) => Ok(None),
            Err(CadError::EmptyDrawing(msg)) => {
                let _ = blank_model_svg_fallback(file, layout, msg)?;
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    fn diff(&self, before: &Path, after: &Path, layout: &str) -> Result<Value, CadError> {
        ensure_not_cancelled()?;
        let before_str = path_str(before)?;
        let after_str = path_str(after)?;
        let (_res, val) = self.with_xref_scope(|| {
            command_dispatch::execute_diff(DiffRequest {
                file_a: before_str,
                file_b: after_str,
                layout,
                auto_rotate: PAGE_AUTO_ROTATE,
                tol: None,
                auto_align: false,
                with_axes: false,
                out: None,
                pdf: None,
                jpg: None,
                theme: "color",
                ctx: ContextOpts::default(),
            })
        })?;
        Ok(val)
    }

    fn export(&self, doc_path: &Path, req: &WebExportRequest) -> Result<WebBinaryFile, CadError> {
        let file = path_str(doc_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(file, &req.layout, || export_binary_file(doc_path, req))
        })
    }

    fn export_redline_pdf(
        &self,
        before: &Path,
        after: &Path,
        layout: &str,
    ) -> Result<WebBinaryFile, CadError> {
        ensure_not_cancelled()?;
        let before_str = path_str(before)?;
        let after_str = path_str(after)?;
        let tmp_dir = tempfile::Builder::new()
            .prefix(".cad-redline-")
            .tempdir()
            .map_err(|e| CadError::runtime(format!("Failed creating redline tempdir: {e}")))?;
        let pdf_path = tmp_dir.path().join("redline.pdf");
        let pdf_str = path_str(&pdf_path)?;
        self.with_xref_scope(|| {
            with_request_layout_snapshot(after_str, layout, || -> Result<(), CadError> {
                topology::diff_impl_opts_with_theme(
                    before_str,
                    after_str,
                    layout,
                    true,
                    None,
                    Some(pdf_str),
                    None,
                    false,
                    "color",
                )
                .map_err(CadError::from)?;
                Ok(())
            })
        })?;
        let data = fs::read(&pdf_path)
            .map_err(|e| CadError::io(format!("Failed reading redline PDF: {e}"), &e))?;
        let stem = after
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("drawing");
        Ok(WebBinaryFile {
            data,
            file_name: format!("{stem}-changes.pdf"),
            content_type: "application/pdf".to_string(),
        })
    }

    fn create_new(&self, units: &str, out_path: &Path) -> Result<Value, CadError> {
        ensure_not_cancelled()?;
        let out_str = path_str(out_path)?;
        drawing::create_blank_web_drawing(units, out_str)
    }

    fn apply_edit_json(
        &self,
        doc_path: &Path,
        snapshot_version: &str,
        operations: &[Value],
        out_path: &Path,
    ) -> Result<Value, CadError> {
        ensure_not_cancelled()?;
        let before_str = path_str(doc_path)?;
        let out_str = path_str(out_path)?;
        let spec = json!({
            "snapshot_version": snapshot_version,
            "operations": operations,
        });
        drawing::edit_and_warm_cache_typed(before_str, &spec, out_str)
    }

    fn fingerprint(&self, doc_path: &Path) -> Result<String, CadError> {
        ensure_not_cancelled()?;
        let file = path_str(doc_path)?;
        with_request_layout_snapshot(file, "auto", || {
            crate::cache_version::verify_request_snapshot_version_typed(doc_path, None)
        })
    }

    fn on_doc_removed(&self, doc_path: &Path) {
        self.evict_doc(doc_path);
    }

    fn on_clear_docs(&self) {
        self.clear_all();
    }
}

fn blank_model_svg_fallback(
    file: &str,
    layout: &str,
    original_msg: String,
) -> Result<WebDrawingSvg, CadError> {
    let cached = doc_loader::load_cad_doc_cached_typed(file)?;
    let (resolved_layout, _, _, _) =
        cad_scene_ir::geometry_core::resolve_active_layout(&cached.doc, layout, cached.layer_states())
            .map_err(|_| CadError::EmptyDrawing(original_msg.clone()))?;
    if !resolved_layout.eq_ignore_ascii_case("Model") {
        return Err(CadError::EmptyDrawing(original_msg));
    }
    let units = cad_scene_ir::scene_ir::resolve_drawing_units(&cached.doc);
    let (w, h) = if matches!(units.insunits_code, 1 | 2) {
        let to_m = units
            .to_meters
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(if units.insunits_code == 1 { 0.0254 } else { 0.3048 });
        ((60.0 * 0.3048) / to_m, (40.0 * 0.3048) / to_m)
    } else {
        let to_m = units
            .to_meters
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.001);
        (20.0 / to_m, 12.0 / to_m)
    };
    let width: u32 = 1200;
    let height = ((f64::from(width) * h) / w)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32;
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\"/>"
    );
    Ok(WebDrawingSvg {
        layout: "Model".to_string(),
        width,
        height,
        bbox: [0.0, 0.0, w, h],
        elements: 0,
        can_order: true,
        unseen: cad_scene_ir::scene_ir::raw_model_has_entities(&cached.doc),
        svg_bytes: svg.into_bytes().into(),
    })
}

/// Configuration options for launching [`run_web_cli`].
#[derive(Debug, Clone)]
pub struct WebCliOptions {
    pub file: Option<String>,
    pub host: String,
    pub port: u16,
    pub open: bool,
    pub no_open: bool,
    pub ui_dir: Option<String>,
    pub samples_dir: Option<String>,
    pub dev_proxy: bool,
    pub json: bool,
    pub allow_external_xrefs: bool,
}

fn resolve_bind_addr(opts: &WebCliOptions, runtime: &RuntimeConfig) -> Result<SocketAddr, CadError> {
    let host_raw = if opts.host != "127.0.0.1" {
        opts.host.as_str()
    } else {
        runtime.web_host.as_deref().unwrap_or(&opts.host)
    };
    let port = if opts.port != 0 {
        opts.port
    } else {
        runtime.web_port.unwrap_or(0)
    };
    let ip: IpAddr = if host_raw.trim().eq_ignore_ascii_case("localhost") {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        host_raw.trim().parse::<IpAddr>().map_err(|_| {
            CadError::invalid_args(format!("web: invalid bind host address '{host_raw}'"))
        })?
    };
    Ok(SocketAddr::new(ip, port))
}

fn resolve_samples_dir(explicit: Option<&str>, runtime: &RuntimeConfig) -> Option<PathBuf> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    if let Some(raw) = runtime.web_samples_dir.as_deref() {
        return Some(PathBuf::from(raw));
    }
    let mut roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            roots.push(parent.to_path_buf());
        }
    }
    for root in roots {
        for ancestor in root.ancestors() {
            let candidate = ancestor.join("tests/fixtures/public_dwgs");
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
extern "C" fn handle_posix_signal(_sig: std::ffi::c_int) {
    STOP_REQUESTED.store(true, Ordering::Release);
}

/// Stop gracefully on `SIGINT`, `SIGTERM` and `SIGHUP`.
///
/// `SIGHUP` is what a desktop launcher's terminal (`Terminal=true` desktop entry, a macOS
/// `.command` in Terminal.app) delivers when its window is closed. Its default disposition kills
/// the process before the workers join and the temporary work directory is removed, so it is
/// routed through the same graceful shutdown. A `SIGHUP` / `SIGINT` disposition inherited as
/// ignored (`nohup`, a non-interactive `&` background job) is kept ignored, the POSIX convention
/// that lets such a server outlive its terminal on purpose.
#[cfg(unix)]
fn install_stop_signal_handlers() {
    extern "C" {
        fn signal(sig: std::ffi::c_int, handler: usize) -> usize;
    }
    const SIG_IGN: usize = 1;
    const SIGHUP: std::ffi::c_int = 1;
    const SIGINT: std::ffi::c_int = 2;
    const SIGTERM: std::ffi::c_int = 15;
    let handler = handle_posix_signal as extern "C" fn(std::ffi::c_int) as usize;
    for (sig, keep_inherited_ignore) in [(SIGHUP, true), (SIGINT, true), (SIGTERM, false)] {
        // SAFETY: Installs an async-signal-safe handler that only stores an atomic flag, and
        // restores `SIG_IGN` when that was the disposition inherited from the parent process.
        unsafe {
            let previous = signal(sig, handler);
            if keep_inherited_ignore && previous == SIG_IGN {
                signal(sig, SIG_IGN);
            }
        }
    }
}

/// Upper bound the console-close handler holds the process open for cleanup. Windows ends the
/// process as soon as the handler returns for `CTRL_CLOSE_EVENT` / `CTRL_LOGOFF_EVENT` /
/// `CTRL_SHUTDOWN_EVENT`, and force-kills it once the system timeout (5 s by default) elapses.
#[cfg(windows)]
const WIN_CLOSE_CLEANUP_BUDGET: Duration = Duration::from_millis(4_000);

#[cfg(windows)]
const WIN_CLEANUP_POLL_INTERVAL: Duration = Duration::from_millis(20);

#[cfg(windows)]
unsafe extern "system" fn handle_win_ctrl(ctrl_type: u32) -> i32 {
    const CTRL_CLOSE_EVENT: u32 = 2;
    const CTRL_LOGOFF_EVENT: u32 = 5;
    const CTRL_SHUTDOWN_EVENT: u32 = 6;
    STOP_REQUESTED.store(true, Ordering::Release);
    if matches!(ctrl_type, CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        // The handler runs on its own system thread: wait (bounded) until the main thread has
        // joined the workers and removed the work directory before letting Windows end us.
        let deadline = std::time::Instant::now() + WIN_CLOSE_CLEANUP_BUDGET;
        while !SHUTDOWN_COMPLETE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(WIN_CLEANUP_POLL_INTERVAL);
        }
    }
    1
}

#[cfg(windows)]
fn install_stop_signal_handlers() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    // SAFETY: Registers a static console control handler that sets an AtomicBool.
    unsafe {
        SetConsoleCtrlHandler(Some(handle_win_ctrl), 1);
    }
}

#[cfg(not(any(unix, windows)))]
fn install_stop_signal_handlers() {}

fn spawn_signal_watcher(trigger: ShutdownTrigger) -> Arc<AtomicBool> {
    let finished = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&finished);
    drop(
        std::thread::Builder::new()
            .name("cad-web-sigwatch".to_string())
            .spawn(move || {
                while !done.load(Ordering::Acquire) && !trigger.is_triggered() {
                    if STOP_REQUESTED.load(Ordering::Acquire) {
                        trigger.trigger();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }),
    );
    finished
}

#[cfg(target_os = "linux")]
fn browser_command(url: &str) -> Option<std::process::Command> {
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(url);
    Some(cmd)
}

#[cfg(target_os = "macos")]
fn browser_command(url: &str) -> Option<std::process::Command> {
    let mut cmd = std::process::Command::new("open");
    cmd.arg(url);
    Some(cmd)
}

#[cfg(target_os = "windows")]
fn browser_command(url: &str) -> Option<std::process::Command> {
    let mut cmd = std::process::Command::new("rundll32");
    cmd.args(["url.dll,FileProtocolHandler", url]);
    Some(cmd)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn browser_command(_url: &str) -> Option<std::process::Command> {
    None
}

/// Put the browser launcher in its own process group so the hangup a closing launcher terminal
/// sends to the viewer's (foreground) process group never reaches a browser it started.
#[cfg(unix)]
fn detach_from_console(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    cmd.process_group(0);
}

/// Start the browser launcher without the viewer's console, so closing the launcher window
/// (`CTRL_CLOSE_EVENT` goes to every process attached to it) never closes the browser.
#[cfg(windows)]
fn detach_from_console(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    cmd.creation_flags(DETACHED_PROCESS);
}

#[cfg(not(any(unix, windows)))]
fn detach_from_console(_cmd: &mut std::process::Command) {}

fn warn_open_manually(url: &str, reason: &str) {
    // The launcher terminal may already be gone; a failed diagnostic write must not panic.
    let _ = writeln!(
        std::io::stderr().lock(),
        "warning: could not launch browser ({reason}); open {url}"
    );
}

/// Wait for the short-lived launcher (`xdg-open` / `open` / `rundll32`) on a side thread so it
/// never lingers as a zombie for the server's lifetime, and report a launcher that failed.
fn reap_browser_launcher(mut child: std::process::Child, url: &str) {
    let url = url.to_owned();
    let spawned = std::thread::Builder::new()
        .name("cad-web-browser-reap".to_string())
        .spawn(move || match child.wait() {
            Ok(status) if !status.success() => {
                warn_open_manually(&url, &format!("launcher exited with {status}"));
            }
            Ok(_) => {}
            Err(err) => warn_open_manually(&url, &err.to_string()),
        });
    drop(spawned);
}

fn open_url_in_browser(url: &str) {
    let Some(mut cmd) = browser_command(url) else {
        warn_open_manually(url, "unsupported OS browser launch");
        return;
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    detach_from_console(&mut cmd);
    match cmd.spawn() {
        Ok(child) => reap_browser_launcher(child, url),
        Err(err) => warn_open_manually(url, &err.to_string()),
    }
}

fn emit_startup_banner(handle: &WebServerHandle, ui_source: &str, opts: &WebCliOptions) -> Result<(), CadError> {
    let bound = handle.bound_addr();
    if opts.json {
        let payload = json!({
            "ok": true,
            "url": handle.launch_url(),
            "origin": handle.url(),
            "token": handle.token(),
            "host": bound.ip().to_string(),
            "port": bound.port(),
            "file": handle.preloaded_doc().map(|d| d.name.as_str()),
            "ui_source": ui_source,
        });
        let line = serde_json::to_string(&payload)
            .map_err(|e| CadError::runtime(format!("Failed serializing startup JSON: {e}")))?;
        println!("{line}");
    } else {
        println!("Maiyulao CAD Web UI listening at {}", handle.launch_url());
        if let Some(doc) = handle.preloaded_doc() {
            println!("Opened drawing : {} ({} bytes)", doc.name, doc.bytes);
        }
        println!("Press Ctrl+C to stop.");
    }
    let _ = std::io::stdout().flush();
    Ok(())
}

/// Start the embedded local CAD web server and block until interrupted.
///
/// The server stops gracefully (workers joined, temporary work directory removed) on `SIGINT`,
/// `SIGTERM`, `SIGHUP` (the launcher terminal window closed) or a Windows console close /
/// logoff / shutdown, so a desktop launcher that keeps the viewer in a visible terminal leaves
/// nothing running or on disk once that window is closed.
///
/// `prepare` is the process setup the server needs first (the CLI's worker pool); it runs inside
/// the startup span, so its records and failure belong to that startup.
pub fn run_web_cli(
    opts: WebCliOptions,
    prepare: impl FnOnce() -> Result<(), CadError>,
) -> Result<(), CadError> {
    STOP_REQUESTED.store(false, Ordering::Release);
    SHUTDOWN_COMPLETE.store(false, Ordering::Release);
    install_stop_signal_handlers();

    // The server outlives its requests, so startup is its own span and closes before serving:
    // a bad host, a taken port or a failed preload ends it as failed with its error code.
    let handle = {
        let _startup = crate::cad_trace::IdentityTrace::begin("web", "startup");
        let started = prepare().and_then(|()| start_web_server(&opts));
        if let Err(err) = &started {
            crate::cad_trace::mark_outcome(false, err.code().as_str());
        }
        started?
    };

    if opts.open && !opts.no_open && !opts.json {
        open_url_in_browser(&handle.launch_url());
    }

    let watch_done = handle.shutdown_trigger().map(spawn_signal_watcher);
    handle.wait();
    SHUTDOWN_COMPLETE.store(true, Ordering::Release);
    if let Some(done) = watch_done {
        done.store(true, Ordering::Release);
    }
    Ok(())
}

/// Bind, preload and announce the server: everything `web` does before it serves.
fn start_web_server(opts: &WebCliOptions) -> Result<WebServerHandle, CadError> {
    let runtime = RuntimeConfig::from_env();
    let bind_addr = resolve_bind_addr(opts, &runtime)?;
    let mut config = WebServerConfig::from_runtime_config(bind_addr, &runtime);
    if let Some(ref ui_dir) = opts.ui_dir {
        config.ui_dir = Some(PathBuf::from(ui_dir));
    }
    if let Some(ref file) = opts.file {
        config.preloaded_file = Some(PathBuf::from(file));
    }
    config.samples_dir = resolve_samples_dir(opts.samples_dir.as_deref(), &runtime);
    if opts.dev_proxy {
        config.dev_proxy = true;
    }

    let ui_source = if config.dev_proxy {
        "dev-proxy"
    } else if config.ui_dir.is_some() {
        "ui-dir"
    } else if !cad_web::assets::EMBEDDED_ASSETS.is_empty() {
        "embedded"
    } else {
        "none"
    };

    let backend = NativeWebBackend::with_allow_external_xrefs(opts.allow_external_xrefs);
    let handle = start_server(config, backend)?;
    emit_startup_banner(&handle, ui_source, opts)?;
    Ok(handle)
}

#[cfg(test)]
mod budget_refusal_tests {
    use super::budget_refusal_reason;
    use crate::CadError;

    #[test]
    fn working_set_refusal_is_reported_as_memory_budget() {
        let err = CadError::resource_memory_limit("inspect working set 22119168 bytes");
        assert_eq!(budget_refusal_reason(&err), Some("memory_budget"));
        // The parsed form the walker actually returns keeps the same classification.
        let parsed = CadError::from_message("ResourceLimitExceeded: working set exceeds available budget");
        assert_eq!(budget_refusal_reason(&parsed), Some("memory_budget"));
    }

    #[test]
    fn other_hard_caps_keep_the_generic_reason() {
        for err in [
            CadError::expansion_budget_exceeded("too many expanded entities"),
            CadError::resource_limit("nested blocks"),
        ] {
            assert_eq!(budget_refusal_reason(&err), Some("resource_limit"), "{err:?}");
        }
    }

    #[test]
    fn non_budget_errors_are_not_degradable() {
        for err in [CadError::runtime("boom"), CadError::parse_error("bad header")] {
            assert_eq!(budget_refusal_reason(&err), None, "{err:?}");
        }
    }
}
