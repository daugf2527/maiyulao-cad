#![allow(unused_imports)]
use acadrust::entities::{AttachmentPoint, Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, DxfReaderConfiguration, EntityType, Handle};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::{
    advanced_tables, batch_frames, cad_protocol, cad_trace, ctb, curves, decode_ctx,
    expander, fidelity_ext, format_units, hatch_table, health_annotate, mcp_stdio, pdf_export,
    protocol, render, rich_ir, scene_ir, shx_font, svg_labels, symbol_match, tiles, topology,
    transform, v7_bridge,
};

use crate::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    ensure_domain_hooks_registered, parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote,
    LayerState, BUILD_GIT_HEAD, BUILD_ID, BUILD_SRC_HASH, CORE_VERSION, MAX_BLOCK_DEPTH,
};
use crate::text_decode::*;
use crate::geometry_core::*;
use crate::dimensions_scale::*;
use crate::inspect_engine::*;
use crate::titleblock_tables::*;
use crate::measure_search::*;

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Serialize, Clone, Default)]
pub struct ProbeInfo {
    pub version_code: Option<String>,
    pub tianzheng_suspected: bool,
    pub tianzheng_markers: Vec<String>,
    pub file_size_bytes: u64,
    pub skipped_records: usize,
    pub recovered_errors: usize,
    /// Raw auxiliary records retained by the reader, with no skipped geometry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_auxiliary_records: Option<usize>,
    pub unknown_entities: usize,
    pub extended_entities: usize,
    pub diag_count: usize,
    #[serde(default)]
    pub invalid_entities: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_entity_samples: Vec<String>,
    /// Number of MINSERT arrays whose row or column count exceeded `MAX_MINSERT_DIM` and was clamped.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub minsert_clamped_count: usize,
    /// True when preflight ASCII DXF scan saw a `0 / GEODATA` record (avoids redundant full-file scans).
    #[serde(skip)]
    pub dxf_has_geodata_marker: bool,
}

/// Domain-registered header & custom-class probe hooks so `doc_loader` stays pure-kernel
/// with zero `domains::*` reverse imports.
#[derive(Clone, Copy)]
pub struct DocProbeDomainHooks {
    pub scan_header_markers: fn(&[u8]) -> Vec<String>,
    pub is_proprietary_class_name: fn(&str) -> bool,
}

static DOC_PROBE_DOMAIN_HOOKS: OnceLock<DocProbeDomainHooks> = OnceLock::new();

pub fn register_doc_probe_domain_hooks(hooks: DocProbeDomainHooks) {
    let _ = DOC_PROBE_DOMAIN_HOOKS.set(hooks);
}

#[inline]
fn scan_header_markers_via_hook(buf: &[u8]) -> Vec<String> {
    if cad_kernel::domain_lexicons_disabled() {
        return Vec::new();
    }
    ensure_domain_hooks_registered();
    DOC_PROBE_DOMAIN_HOOKS
        .get()
        .map(|h| (h.scan_header_markers)(buf))
        .unwrap_or_default()
}

#[inline]
fn is_proprietary_class_name_via_hook(name: &str) -> bool {
    if cad_kernel::domain_lexicons_disabled() {
        return false;
    }
    ensure_domain_hooks_registered();
    DOC_PROBE_DOMAIN_HOOKS
        .get()
        .map(|h| (h.is_proprietary_class_name)(name))
        .unwrap_or(false)
}

pub(crate) fn scan_file_header(path: &Path) -> (Option<String>, bool, Vec<String>, u64) {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut buf = vec![0u8; size.min(262_144) as usize];
    if let Ok(mut f) = File::open(path) {
        let _ = f.read_exact(&mut buf);
    }
    let version_code = if buf.len() >= 6 && &buf[0..4] == b"AC10" {
        Some(String::from_utf8_lossy(&buf[0..6]).into_owned())
    } else {
        None
    };
    let markers = scan_header_markers_via_hook(&buf);
    let tz = !markers.is_empty();
    (version_code, tz, markers, size)
}

/// Default ceiling on the number of entities that INSERT/MINSERT expansion may produce for a
/// single drawing. Real drawings stay orders of magnitude below this (largest public sample:
/// ~43k expanded entities); a few-KB nested-block "decompression bomb" (e.g. 4 inserts per block,
/// 12 levels = 16.7M leaves) would otherwise drive every expansion pipeline to unbounded memory.
/// Override with `MAIYULAO_CAD_MAX_EXPANDED=<n>` (0 disables the guard).
pub const DEFAULT_MAX_EXPANDED_ENTITIES: u64 = 2_000_000;

pub(crate) fn max_expanded_entities() -> u64 {
    std::env::var("MAIYULAO_CAD_MAX_EXPANDED")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MAX_EXPANDED_ENTITIES)
}

/// Upper-bound estimate of the entities produced by fully expanding every layout's INSERT /
/// MINSERT tree (memoized per block, cycle-safe, saturating, using the unified `check_block_expand`
/// depth & cycle guard and the same `MAX_MINSERT_DIM` clamping applied by every expansion pipeline).
/// Returns `(estimated_entities, clamped_minsert_count)`.
pub(crate) fn estimate_expanded_entities_with_clamped(doc: &CadDocument) -> (u64, usize) {
    fn entity_cost(
        doc: &CadDocument,
        e: &EntityType,
        depth: usize,
        memo: &mut HashMap<String, (u64, usize)>,
        stack: &mut Vec<String>,
    ) -> (u64, usize, bool) {
        match e {
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                let (rows, cols, clamped) =
                    cad_kernel::minsert_grid_dims(ins, cad_kernel::MAX_MINSERT_DIM);
                let reps = (rows as u64).saturating_mul(cols as u64);
                let (per, inner_clamped, hit_limit) =
                    block_cost(doc, &ins.block_name, depth, memo, stack);
                let cost = 1u64
                    .saturating_add(reps.saturating_mul(per))
                    .saturating_add(ins.attributes.len() as u64);
                let clamped_total = usize::from(clamped).saturating_add(inner_clamped);
                (cost, clamped_total, hit_limit)
            }
            _ => (1, 0, false),
        }
    }
    fn block_cost(
        doc: &CadDocument,
        name: &str,
        depth: usize,
        memo: &mut HashMap<String, (u64, usize)>,
        stack: &mut Vec<String>,
    ) -> (u64, usize, bool) {
        match check_block_expand(depth, name, stack) {
            BlockExpandGuard::Allow => {}
            BlockExpandGuard::DepthExceeded | BlockExpandGuard::CycleDetected => {
                return (1, 0, true);
            }
            BlockExpandGuard::EmptyName => return (0, 0, false),
        }
        let key = name.to_ascii_lowercase();
        if let Some(&(v, c)) = memo.get(&key) {
            return (v, c, false);
        }
        stack.push(name.to_string());
        let mut total: u64 = 0;
        let mut clamped_total: usize = 0;
        let mut any_limit = false;
        if let Some(br) = doc.block_records.get(name) {
            for &h in &br.entity_handles {
                if let Some(be) = doc.get_entity(h) {
                    let (c, cl, lim) = entity_cost(doc, be, depth + 1, memo, stack);
                    total = total.saturating_add(c);
                    clamped_total = clamped_total.saturating_add(cl);
                    if lim {
                        any_limit = true;
                    }
                }
            }
        }
        stack.pop();
        if !any_limit {
            memo.insert(key, (total, clamped_total));
        }
        (total, clamped_total, any_limit)
    }
    let mut memo: HashMap<String, (u64, usize)> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let mut total: u64 = 0;
    let mut clamped_total: usize = 0;
    for br in doc.block_records.iter() {
        let up = br.name.to_ascii_uppercase();
        if !(up.starts_with("*MODEL_SPACE") || up.starts_with("*PAPER_SPACE")) {
            continue;
        }
        for &h in &br.entity_handles {
            if let Some(e) = doc.get_entity(h) {
                let (c, cl, _) = entity_cost(doc, e, 0, &mut memo, &mut stack);
                total = total.saturating_add(c);
                clamped_total = clamped_total.saturating_add(cl);
            }
        }
    }
    (total, clamped_total)
}

/// Upper-bound estimate of the entities produced by fully expanding every layout's INSERT /
/// MINSERT tree (memoized per block, cycle-safe, saturating, using the unified `check_block_expand`
/// depth & cycle guard). Cost is O(entities + blocks), running before any geometry materialization.
pub fn estimate_expanded_entities(doc: &CadDocument) -> u64 {
    estimate_expanded_entities_with_clamped(doc).0
}

/// Fail fast (before any pipeline expands blocks) when the expansion estimate exceeds the budget.
pub fn check_expansion_budget(doc: &CadDocument) -> Result<u64, String> {
    let est = estimate_expanded_entities(doc);
    let budget = max_expanded_entities();
    if budget > 0 && est > budget {
        return Err(format!(
            "ExpansionBudgetExceeded: block (INSERT/MINSERT) expansion would produce ~{est} entities, \
             above the safety budget of {budget}; the file may be a nested-block bomb. \
             Set MAIYULAO_CAD_MAX_EXPANDED to raise or 0 to disable."
        ));
    }
    Ok(est)
}

pub(crate) fn max_ole_bytes() -> usize {
    std::env::var("MAIYULAO_CAD_MAX_OLE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAX_OLE_BYTES)
}

/// Fail fast when an embedded OLE2FRAME payload exceeds the safety byte budget.
pub fn check_ole_budget(doc: &CadDocument) -> Result<(), String> {
    let limit = max_ole_bytes();
    if limit == 0 {
        return Ok(());
    }
    for e in doc.entities() {
        if let EntityType::Ole2Frame(ole) = e {
            let n = ole.encoded_payload().len();
            if n > limit {
                return Err(format!(
                    "ResourceLimitExceeded: OLE2FRAME payload size ({n} bytes) exceeds safety budget ({limit} bytes). \
                     Set MAIYULAO_CAD_MAX_OLE_BYTES to raise or 0 to disable."
                ));
            }
        }
    }
    Ok(())
}

/// Fast pre-flight scan of ASCII DXF files to block known upstream `acadrust-0.6.9` crashers /
/// allocation bombs before handing the file to `DxfReader`:
/// - Negative LTYPE group 73 (#864 panic via `i16 as usize` capacity overflow)
/// - Absurd declared counts on LTYPE / ACAD_TABLE / TABLECONTENT / ACDBASSOC* (#862 / #866)
/// - Oversized OLE2FRAME declared lengths or hex payloads (#980 / #1047)
///
/// Uses byte-based `read_until(b'\n')` so legacy non-UTF-8 (e.g. GBK) DXF lines never truncate
/// the scan, and returns `Ok(saw_geodata)` so downstream callers skip full-file GEODATA scans
/// on ordinary DXF drawings.
pub(crate) fn check_dxf_preflight_limits(path: &Path) -> Result<bool, String> {
    use std::io::{BufRead, BufReader};

    let f = File::open(path).map_err(|e| format!("DxfReadError: {e}"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut code_buf = Vec::with_capacity(64);
    let n = reader.read_until(b'\n', &mut code_buf).unwrap_or(0);
    if n == 0 || code_buf.starts_with(b"AutoCAD Binary DXF") {
        return Ok(false);
    }

    let ole_limit = max_ole_bytes();
    const MAX_LTYPE_ELEMS: i64 = 100_000;
    const MAX_DXF_FILE_BYTES: u64 = 512 * 1024 * 1024;
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() > MAX_DXF_FILE_BYTES {
            return Err(format!(
                "ResourceLimitExceeded: DXF file size ({} bytes) exceeds safety limit ({MAX_DXF_FILE_BYTES})",
                meta.len()
            ));
        }
    }

    let mut cur_kind = String::new();
    let mut cur_ole_bytes: usize = 0;
    let mut saw_geodata = false;
    let mut val_buf = Vec::with_capacity(256);

    loop {
        val_buf.clear();
        let vn = match reader.read_until(b'\n', &mut val_buf) {
            Ok(v) => v,
            Err(_) => break,
        };
        if vn == 0 {
            break;
        }
        let code_str = std::str::from_utf8(&code_buf).unwrap_or("").trim();
        if let Ok(code) = code_str.parse::<i32>() {
            let val_cow = String::from_utf8_lossy(&val_buf);
            let val = val_cow.trim();
            if code == 0 {
                cur_kind.clear();
                cur_kind.push_str(&val.to_ascii_uppercase());
                cur_ole_bytes = 0;
                if cur_kind == "GEODATA" {
                    saw_geodata = true;
                }
            } else if cur_kind == "LTYPE" && code == 73 {
                if let Ok(cnt) = val.parse::<i64>() {
                    if cnt < 0 {
                        return Err(format!(
                            "DxfReadError: invalid negative LTYPE element count (group 73 = {cnt})"
                        ));
                    }
                    if cnt > MAX_LTYPE_ELEMS {
                        return Err(format!(
                            "ResourceLimitExceeded: declared LTYPE element count ({cnt}) exceeds safety limit ({MAX_LTYPE_ELEMS})"
                        ));
                    }
                }
            } else if cur_kind == "OLE2FRAME" {
                if ole_limit > 0 {
                    if code == 90 {
                        if let Ok(declared) = val.parse::<i64>() {
                            if declared < 0 || (declared as usize) > ole_limit {
                                return Err(format!(
                                    "ResourceLimitExceeded: OLE2FRAME declared data length ({declared}) exceeds safety budget ({ole_limit} bytes)"
                                ));
                            }
                        }
                    } else if code == 310 {
                        cur_ole_bytes = cur_ole_bytes.saturating_add(val.len() / 2);
                        if cur_ole_bytes > ole_limit {
                            return Err(format!(
                                "ResourceLimitExceeded: OLE2FRAME hex payload exceeds safety budget ({ole_limit} bytes)"
                            ));
                        }
                    }
                }
            } else if cur_kind.starts_with("ACDBASSOC")
                && cur_kind != "ACDBASSOCPERSSUBENTMANAGER"
                && code == 90
            {
                // Guard against associative-network count bombs (e.g. 500M) without ever rejecting
                // legitimate `ACAD_TABLE` / `TABLECONTENT` integer cell values (group 91/92),
                // AutoCAD's `ACDBASSOCPERSSUBENTMANAGER` base subentity-ID sentinel (10^9), or
                // `AcDbAssocDependency::order` default sentinel (`i32::MAX` = 2147483647).
                const MAX_ASSOC_COUNT: i64 = 50_000_000;
                if let Ok(cnt) = val.parse::<i64>() {
                    let is_dep_order_sentinel =
                        cur_kind.ends_with("DEPENDENCY") && cnt == i32::MAX as i64;
                    if cnt > MAX_ASSOC_COUNT && !is_dep_order_sentinel {
                        return Err(format!(
                            "ResourceLimitExceeded: {cur_kind} declared count ({cnt}) exceeds safety limit ({MAX_ASSOC_COUNT})"
                        ));
                    }
                }
            }
        }
        code_buf.clear();
        match reader.read_until(b'\n', &mut code_buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(saw_geodata)
}

pub fn load_cad_doc(path: &Path) -> Result<(CadDocument, ProbeInfo), String> {
    if !path.exists() {
        return Err(format!("FileNotFound: {}", path.display()));
    }
    let (ver, tz, markers, size) = scan_file_header(path);
    if size == 0 {
        return Err(format!("EmptyFile: {}", path.display()));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let dxf_has_geodata_marker = if ext == "dxf" {
        check_dxf_preflight_limits(path)?
    } else {
        false
    };

    let _reading = crate::memory_budget::reading(size, ext == "dwg")?;
    let mut preserved_auxiliary_records = None;
    let res = panic::catch_unwind(AssertUnwindSafe(|| -> Result<(CadDocument, usize, usize, usize), String> {
        if ext == "dwg" {
            let max_dwg_bytes = parse_cache_budget_bytes("CADPEEK_MAX_DWG_DECOMPRESSED_MB", 512);
            let opts = acadrust::io::dwg::DwgReadOptions::failsafe()
                .with_max_decompressed_bytes(max_dwg_bytes);
            let mut r = DwgReader::from_file_with_options(path, opts).map_err(|e| format!("{e}"))?;
            let out = r.read_with_stats().map_err(|e| format!("{e}"))?;
            if out.stats.skipped_source_records > 0 || out.stats.recovered_errors > 0 {
                // Route damaged DWGs through `acadrust::io::recover::RecoverOutcome` so native
                // conservative database repair fixes broken handles, owners, and tables.
                let rec = acadrust::RecoverOutcome::from_read_outcome(out).map_err(|e| {
                    format!("DwgRecoveryFailed: {e}")
                })?;
                let stats = &rec.stats;
                if stats.stream_completed
                    && stats.record_stream_read
                    && stats.skipped_source_records == 0
                    && stats.recovered_errors > 0
                    && rec.repair.actions.is_empty()
                    && stats.recovered_errors == stats.diagnostics.len()
                    && stats.diagnostics.iter().all(|d| {
                        d.code == "auxiliary-object-preserved"
                            && matches!(d.record_type.as_deref(), Some(
                                "ACDBVIEWREP" | "ACDBVIEWREPMODELSPACESOURCE" | "ACDBASSOCEDGEACTIONPARAM"
                            ))
                    })
                {
                    preserved_auxiliary_records = Some(stats.recovered_errors);
                }
                Ok((
                    rec.document,
                    rec.stats.skipped_source_records,
                    rec.stats.recovered_errors.saturating_add(rec.repair.actions.len()),
                    rec.stats.diagnostics.len(),
                ))
            } else {
                Ok((
                    out.document,
                    out.stats.skipped_source_records,
                    out.stats.recovered_errors,
                    out.stats.diagnostics.len(),
                ))
            }
        } else if ext == "dxf" {
            let r = DxfReader::from_file(path)
                .map_err(|e| format!("{e}"))?
                .with_configuration(DxfReaderConfiguration {
                    failsafe: true,
                    ..Default::default()
                });
            let out = r.read_with_stats().map_err(|e| format!("{e}"))?;
            if out.stats.skipped_source_records > 0 || out.stats.recovered_errors > 0 {
                if let Ok(rec) = acadrust::RecoverOutcome::from_read_outcome(out) {
                    return Ok((
                        rec.document,
                        rec.stats.skipped_source_records,
                        rec.stats.recovered_errors.saturating_add(rec.repair.actions.len()),
                        rec.stats.diagnostics.len(),
                    ));
                }
                return Err("DxfRecoveryFailed: no usable drawing data after recovery".to_string());
            }
            Ok((
                out.document,
                out.stats.skipped_source_records,
                out.stats.recovered_errors,
                out.stats.diagnostics.len(),
            ))
        } else {
            Err(format!("Unsupported extension: .{ext}"))
        }
    }));

    match res {
        Err(_) => Err("acadrust panicked while reading CAD file".to_string()),
        Ok(Err(e)) => Err(e),
        Ok(Ok((doc, skipped, recovered, diag_count))) => {
            let mut tz = tz;
            let mut markers = markers;
            let mut seen_markers: HashSet<String> = markers.iter().cloned().collect();
            let mut unknown_entities = 0usize;
            let mut extended_entities = 0usize;
            let mut invalid_entities = 0usize;
            let mut invalid_entity_samples: Vec<String> = Vec::new();
            cad_trace!(
                "dwg.recover",
                "ext" => &ext,
                "skipped_records" => skipped,
                "recovered_errors" => recovered,
                "diagnostics" => diag_count
            );
            for e in doc.entities() {
                if entity_has_invalid_coords(e) {
                    invalid_entities += 1;
                    if invalid_entity_samples.len() < 16 {
                        invalid_entity_samples.push(format!(
                            "{:X}:{}",
                            e.common().handle.value(),
                            dxftype_name(e)
                        ));
                    }
                }
                match e {
                    EntityType::Table(table) => {
                        let columns = table.rows.iter().map(|r| r.cells.len()).max()
                            .unwrap_or(0).max(table.columns.len());
                        if table.rows.len().saturating_mul(columns) > hatch_table::MAX_TABLE_LAYOUT_CELLS {
                            return Err("ResourceLimitExceeded: table exceeds cell budget".into());
                        }
                    }
                    EntityType::Unknown(u) => {
                        unknown_entities += 1;
                        if is_proprietary_class_name_via_hook(&u.dxf_name) {
                            tz = true;
                            if seen_markers.insert(u.dxf_name.clone()) && markers.len() < 16 {
                                markers.push(u.dxf_name.clone());
                            }
                        }
                    }
                    EntityType::Extended(ext) => {
                        extended_entities += 1;
                        if let acadrust::entities::ExtendedEntityData::Proxy(ref p) = ext.data {
                            if is_proprietary_class_name_via_hook(&p.dxf_subclass) {
                                tz = true;
                                if seen_markers.insert(p.dxf_subclass.clone()) && markers.len() < 16 {
                                    markers.push(p.dxf_subclass.clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let (est, minsert_clamped_count) = estimate_expanded_entities_with_clamped(&doc);
            let budget = max_expanded_entities();
            if budget > 0 && est > budget {
                return Err(format!(
                    "ExpansionBudgetExceeded: block (INSERT/MINSERT) expansion would produce ~{est} entities, \
                     above the safety budget of {budget}; the file may be a nested-block bomb. \
                     Set MAIYULAO_CAD_MAX_EXPANDED to raise or 0 to disable."
                ));
            }
            let probe = ProbeInfo {
                version_code: ver,
                tianzheng_suspected: tz,
                tianzheng_markers: markers,
                file_size_bytes: size,
                skipped_records: skipped,
                recovered_errors: recovered,
                preserved_auxiliary_records,
                unknown_entities,
                extended_entities,
                diag_count,
                invalid_entities,
                invalid_entity_samples,
                minsert_clamped_count,
                dxf_has_geodata_marker,
            };
            check_ole_budget(&doc)?;
            Ok((doc, probe))
        }
    }
}

// ---------------------------------------------------------------------------
// Thread-safe 8-slot + byte-budgeted LRU CadDocument cache (keyed by path + mtime + size)
// ---------------------------------------------------------------------------
pub(crate) const DEFAULT_DOC_CACHE_MB: usize = 192;
pub(crate) const TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct CachedCadDoc {
    pub doc: Arc<CadDocument>,
    pub probe: ProbeInfo,
    pub decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    pub(crate) _mem_lease: Arc<crate::memory_budget::Lease>,
}

pub(crate) fn parse_cache_budget_bytes(env_var: &str, default_mb: usize) -> usize {
    let mb = std::env::var(env_var)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default_mb);
    mb.saturating_mul(1024 * 1024)
}

/// Document cache budget in bytes: `CADPEEK_DOC_CACHE_MB` in whole MiB (default 192).
pub(crate) fn doc_cache_budget_bytes() -> usize {
    parse_cache_budget_bytes("CADPEEK_DOC_CACHE_MB", DEFAULT_DOC_CACHE_MB)
}

/// Structural resident-memory estimate for a loaded `CadDocument`.
/// Accounts for dense hatches, polyline vertices, proxy/raw payloads, objects, and compressed DWG expansion.
pub(crate) fn estimate_doc_bytes_for_doc(file_size_bytes: u64, doc: &CadDocument) -> usize {
    let is_dwg = doc.dwg_source_version.is_some();
    let by_file = usize::try_from(file_size_bytes)
        .unwrap_or(usize::MAX)
        .saturating_mul(if is_dwg { 20 } else { 10 });
    let mut structural = doc
        .entities()
        .count()
        .saturating_mul(std::mem::size_of::<EntityType>() + 192)
        .saturating_add(doc.objects.len().saturating_mul(512))
        .saturating_add(doc.object_xdata.len().saturating_mul(160));
    for e in doc.entities() {
        if let Some(ref gd) = e.common().graphic_data {
            structural = structural.saturating_add(gd.len());
        }
        match e {
            EntityType::Hatch(h) => {
                structural = structural.saturating_add(h.paths.len().saturating_mul(160));
            }
            EntityType::LwPolyline(lp) => {
                structural = structural.saturating_add(lp.vertices.len().saturating_mul(40));
            }
            EntityType::Polyline2D(p) => {
                structural = structural.saturating_add(p.vertices.len().saturating_mul(48));
            }
            EntityType::Polyline3D(p) => {
                structural = structural.saturating_add(p.vertices.len().saturating_mul(48));
            }
            EntityType::Spline(sp) => {
                structural = structural.saturating_add(
                    sp.control_points
                        .len()
                        .saturating_add(sp.fit_points.len())
                        .saturating_mul(32),
                );
            }
            EntityType::Unknown(u) => {
                structural = structural.saturating_add(u.raw_dwg_data.as_ref().map_or(0, Vec::len));
            }
            EntityType::Extended(ex) => {
                if let acadrust::entities::ExtendedEntityData::Arch(a) = &ex.data {
                    structural =
                        structural.saturating_add(a.raw_dwg_data.as_ref().map_or(0, Vec::len));
                }
            }
            _ => {}
        }
    }
    for o in doc.objects.values() {
        match o {
            acadrust::objects::ObjectType::Unknown { raw_dwg_data, .. } => {
                structural = structural.saturating_add(raw_dwg_data.as_ref().map_or(0, Vec::len));
            }
            acadrust::objects::ObjectType::Arch(a) => {
                structural = structural.saturating_add(a.raw_dwg_data.as_ref().map_or(0, Vec::len));
            }
            _ => {}
        }
    }
    by_file.max(structural)
}

use crate::cache_version::{FileVersion, KeyLocks, MAX_LOAD_ATTEMPTS};

pub(crate) struct DocCacheEntry {
    pub(crate) canon_path: String,
    pub(crate) raw_path: String,
    pub(crate) version: FileVersion,
    pub(crate) est_bytes: usize,
    pub(crate) cached: Arc<CachedCadDoc>,
}

pub(crate) type DocLruCache = crate::cache_version::BudgetCache<DocCacheEntry>;

impl crate::cache_version::CacheEntry for DocCacheEntry {
    fn conflicts(&self, other: &Self) -> bool {
        self.canon_path == other.canon_path || self.raw_path == other.raw_path
    }

    fn estimated_bytes(&self) -> usize {
        self.est_bytes
    }
}

impl DocLruCache {
    pub(crate) fn get_matching(
        &mut self,
        raw_path: &str,
        canon_path: &str,
        version: FileVersion,
    ) -> Option<Arc<CachedCadDoc>> {
        // Decode context can depend on the directory used to open a symlink.
        let entry = self.promote(|e| {
            e.canon_path == canon_path && e.raw_path == raw_path && e.version.same_content(version)
        })?;
        entry.version = version;
        Some(Arc::clone(&entry.cached))
    }
}

pub(crate) static CORE_DOC_CACHE: OnceLock<Mutex<DocLruCache>> = OnceLock::new();

static DOC_INFLIGHT_LOCKS: KeyLocks = KeyLocks::new();

fn lock_doc_cache(m: &Mutex<DocLruCache>) -> std::sync::MutexGuard<'_, DocLruCache> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn doc_cache_contains_path_for_test(path_str: &str) -> bool {
    let canon = fs::canonicalize(path_str)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path_str.to_string());
    CORE_DOC_CACHE
        .get()
        .map(|m| {
            let g = lock_doc_cache(m);
            g.entries
                .iter()
                .any(|e| e.raw_path == path_str || e.canon_path == canon)
        })
        .unwrap_or(false)
}

pub fn clear_cad_doc_cache() {
    let evicted = CORE_DOC_CACHE
        .get()
        .map(|m| lock_doc_cache(m).clear())
        .unwrap_or_default();
    let large_evicted = evicted
        .iter()
        .any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        maybe_trim_heap(60_000);
    }
}

pub fn load_cad_doc_cached_with_hit(path_str: &str) -> Result<(Arc<CachedCadDoc>, bool), String> {
    load_versioned_doc(path_str, None).map(|(doc, hit, _)| (doc, hit))
}

struct RequestSnapshot {
    path: String,
    loaded: Option<(Arc<CachedCadDoc>, FileVersion)>,
    /// Host version given by a caller that parses the drawing itself, bypassing the cache.
    version: Option<FileVersion>,
    identity: Option<RequestIdentity>,
}

struct RequestIdentity {
    doc_id: Box<str>,
    legacy_v1: Option<Box<str>>,
}

thread_local! {
    static REQUEST_SNAPSHOT: std::cell::RefCell<Option<RequestSnapshot>> = const { std::cell::RefCell::new(None) };
}

/// Reuse one host document during synchronous layout selection, query, measurement and
/// result enrichment. XREFs and other requests retain normal LRU semantics.
pub fn with_request_snapshot<T>(path: &str, run: impl FnOnce() -> T) -> T {
    with_request_scope(path, None, run)
}

/// Request scope for a drawing the caller parsed itself without the document cache:
/// `version` is the host version read before and re-checked after that parse.
pub(crate) fn with_request_version<T>(path: &str, version: FileVersion, run: impl FnOnce() -> T) -> T {
    with_request_scope(path, Some(version), run)
}

fn with_request_scope<T>(path: &str, version: Option<FileVersion>, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<RequestSnapshot>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REQUEST_SNAPSHOT.replace(self.0.take());
        }
    }
    let _restore = Restore(REQUEST_SNAPSHOT.replace(Some(RequestSnapshot {
        path: path.to_owned(),
        loaded: None,
        version,
        identity: None,
    })));
    run()
}

/// Record the document identity derived for `path_str` in the current request. The slot
/// matches the caller's original path string exactly, like `load_versioned_doc`. Outside a
/// request, for another path string, or for the value already recorded this is a no-op;
/// a different value means the drawing changed mid-request.
pub(crate) fn record_request_identity(
    path_str: &str,
    doc_id: &str,
    legacy_v1: Option<&str>,
) -> Result<(), String> {
    REQUEST_SNAPSHOT.with_borrow_mut(|slot| {
        let Some(snapshot) = slot.as_mut().filter(|s| s.path == path_str) else {
            return Ok(());
        };
        match &snapshot.identity {
            Some(known) if &*known.doc_id != doc_id => {
                Err("InputChanged: drawing changed during request".into())
            }
            Some(_) => Ok(()),
            None => {
                snapshot.identity = Some(RequestIdentity {
                    doc_id: doc_id.into(),
                    legacy_v1: legacy_v1.map(Into::into),
                });
                Ok(())
            }
        }
    })
}

/// The `(doc_id, legacy_v1)` recorded for `path_str` in the current request, if any.
pub(crate) fn request_identity(path_str: &str) -> Option<(String, Option<String>)> {
    REQUEST_SNAPSHOT.with_borrow(|slot| {
        let identity = slot.as_ref().filter(|s| s.path == path_str)?.identity.as_ref()?;
        Some((identity.doc_id.to_string(), identity.legacy_v1.as_deref().map(str::to_owned)))
    })
}

/// The `doc_id` recorded for `path_str` in the current request, if any.
pub fn request_doc_id(path_str: &str) -> Option<String> {
    request_identity(path_str).map(|(doc_id, _)| doc_id)
}

/// `(doc_id, legacy_v1)` for `path_str`, preferring the identity already recorded in the
/// current request; only an empty slot derives it from `deps` (once) and records it.
pub(crate) fn derive_request_identity(
    path_str: &str,
    host: FileVersion,
    deps: &crate::fidelity_ext::XrefDependencies,
    policy: &crate::fidelity_ext::XrefSandboxPolicy,
    host_path: &Path,
) -> Result<(String, Option<String>), String> {
    if let Some(recorded) = request_identity(path_str) {
        return Ok(recorded);
    }
    let (doc_id, legacy) = deps.identity(host, policy, host_path);
    record_request_identity(path_str, &doc_id, legacy.as_deref())?;
    Ok((doc_id, legacy))
}

/// The host version the current request loaded for `path_str` (exact path string match,
/// like `load_versioned_doc`), else the version its scope was opened with by
/// `with_request_version`; `None` outside a request or before the host is loaded.
pub(crate) fn request_host_version(path_str: &str) -> Option<FileVersion> {
    REQUEST_SNAPSHOT.with_borrow(|slot| {
        let snapshot = slot.as_ref().filter(|s| s.path == path_str)?;
        snapshot.loaded.as_ref().map(|(_, version)| *version).or(snapshot.version)
    })
}

/// Whether the current request is for `path_str` (exact path string, like
/// `load_versioned_doc`) and has not recorded its identity yet. Outside a request nothing
/// reads the identity, so callers skip deriving it.
pub(crate) fn request_identity_pending(path_str: &str) -> bool {
    REQUEST_SNAPSHOT.with_borrow(|slot| {
        slot.as_ref()
            .is_some_and(|s| s.path == path_str && s.identity.is_none())
    })
}

pub(crate) fn load_versioned_doc(
    path_str: &str,
    known: Option<FileVersion>,
) -> Result<(Arc<CachedCadDoc>, bool, FileVersion), String> {
    let scoped = REQUEST_SNAPSHOT.with_borrow(|slot| {
        slot.as_ref().filter(|s| s.path == path_str).map(|s| s.loaded.clone())
    });
    if let Some(Some((doc, version))) = scoped {
        crate::cache_version::check_cancelled()?;
        if !version.unchanged(Path::new(path_str)) {
            return Err("InputChanged: drawing changed during request".into());
        }
        return Ok((doc, true, version));
    }
    let result = load_versioned_doc_inner(path_str, known)?;
    if scoped.is_some() {
        REQUEST_SNAPSHOT.with_borrow_mut(|slot| {
            if let Some(s) = slot {
                s.loaded = Some((Arc::clone(&result.0), result.2));
            }
        });
    }
    Ok(result)
}

fn load_versioned_doc_inner(
    path_str: &str,
    known: Option<FileVersion>,
) -> Result<(Arc<CachedCadDoc>, bool, FileVersion), String> {
    let path = Path::new(path_str);
    let budget = doc_cache_budget_bytes();
    let cache = CORE_DOC_CACHE.get_or_init(|| Mutex::new(DocLruCache::new()));
    let generation = lock_doc_cache(cache).generation;

    for _ in 0..MAX_LOAD_ATTEMPTS {
        let canonical = fs::canonicalize(path)
            .map_err(|_| format!("FileNotFound: {}", path.display()))?;
        let canon_path = canonical.to_string_lossy().into_owned();
        let key_lock = DOC_INFLIGHT_LOCKS.acquire(&canon_path);
        let _guard = crate::cache_version::wait_for_key(&key_lock)?;
        if fs::canonicalize(path).ok().as_ref() != Some(&canonical) {
            continue;
        }
        let previous = lock_doc_cache(cache).entries.iter()
            .find(|e| e.canon_path == canon_path && e.raw_path == path_str)
            .map(|e| e.version);
        let version = FileVersion::read(path, known.or(previous))?;
        if budget != 0 {
            let mut lru = lock_doc_cache(cache);
            if let Some(hit) = lru.get_matching(path_str, &canon_path, version) {
                return Ok((hit, true, version));
            }
        }

        let loaded = load_cad_doc(path);
        crate::cache_version::check_cancelled()?;
        if !version.unchanged(path) || fs::canonicalize(path).ok().as_ref() != Some(&canonical) {
            continue;
        }
        let (doc, probe) = loaded?;
        let est_bytes = estimate_doc_bytes_for_doc(probe.file_size_bytes, &doc);
        let mem_lease = Arc::new(crate::memory_budget::reserve_shared("cached document", est_bytes)?);
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(path));
        let cached = Arc::new(CachedCadDoc {
            doc: Arc::new(doc),
            probe,
            decode_ctx,
            _mem_lease: mem_lease,
        });
        let evicted = {
            let mut lru = lock_doc_cache(cache);
            if generation != lru.generation {
                Vec::new()
            } else {
                lru.insert_with_budget(DocCacheEntry {
                    canon_path,
                    raw_path: path_str.to_owned(),
                    version,
                    est_bytes,
                    cached: Arc::clone(&cached),
                }, budget)
            }
        };
        drop(_guard);
        let large_evicted = evicted.iter().any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
        drop(evicted);
        if large_evicted {
            maybe_trim_heap(60_000);
        }
        return Ok((cached, false, version));
    }
    Err("InputChanged: file changed repeatedly during CAD loading".to_owned())
}

pub fn load_cad_doc_cached(path: &str) -> Result<Arc<CachedCadDoc>, String> {
    load_cad_doc_cached_with_hit(path).map(|(c, _)| c)
}

// ---------------------------------------------------------------------------
// Layer states, layout resolution, UCS rotation & OCS helpers
// (LayerState & build_layer_states live in `cad_kernel::expander`.)
// ---------------------------------------------------------------------------

/// Zero-alloc stack-buffer ASCII case-insensitive lookup in a lowercase-keyed `HashMap`.
#[inline]
pub(crate) fn get_ascii_ci<'a, V>(map: &'a HashMap<String, V>, key: &str) -> Option<&'a V> {
    if key.len() <= 128 && key.is_ascii() {
        let mut buf = [0u8; 128];
        for (dst, &src) in buf.iter_mut().zip(key.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        // SAFETY: ASCII lowercase transformation preserves valid UTF-8.
        let low = unsafe { std::str::from_utf8_unchecked(&buf[..key.len()]) };
        map.get(low)
    } else if !key.bytes().any(|b| b.is_ascii_uppercase()) {
        map.get(key)
    } else {
        map.get(&key.to_ascii_lowercase())
    }
}

pub fn entity_is_visible(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> bool {
    let c = e.common();
    if c.invisible {
        return false;
    }
    get_ascii_ci(layer_states, &c.layer)
        .map(|ls| ls.visible)
        .unwrap_or(true)
}

pub fn entity_aci_rs(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> u16 {
    let c = e.common();
    match c.color {
        Color::ByLayer => get_ascii_ci(layer_states, &c.layer)
            .map(|ls| ls.aci)
            .unwrap_or(7),
        Color::ByBlock => 7,
        _ => c.color.index().unwrap_or(7),
    }
}

pub fn rot_xy(x: f64, y: f64, cos_a: f64, sin_a: f64) -> (f64, f64) {
    (x * cos_a - y * sin_a, x * sin_a + y * cos_a)
}

/// Canonical 2D affine matrix composition for an `Insert` entity inside a parent `[a, b, c, d, tx, ty]`
/// frame, delegated directly to the single SE(3) `transform::Mat4` chain.
#[inline]
pub(crate) fn compose_insert_mat_2d(
    parent: [f64; 6],
    ins: &acadrust::entities::Insert,
    br: &acadrust::tables::BlockRecord,
) -> [f64; 6] {
    crate::transform::Mat4::from_affine2d(parent)
        .child_insert_matrix(ins, br.base_point, 0, 0, None)
        .to_affine2d()
}

/// Compute scale-adaptive GD&T `TOLERANCE` (FCF) text height from `$DIMTXT * $DIMSCALE`
/// (falling back to `$INSUNITS`-scaled 2.5 mm without any hardcoded millimeter floor).
#[inline]
pub(crate) fn tolerance_text_height_world(doc: &CadDocument) -> f64 {
    let raw_txt = doc.header.dim_text_height.abs();
    let raw_scale = doc.header.dim_scale.abs();
    let dim_scale = if raw_scale.is_finite() && raw_scale > 1e-9 {
        raw_scale
    } else {
        1.0
    };
    if raw_txt.is_finite() && raw_txt > 1e-6 {
        return (raw_txt * dim_scale).max(1e-5);
    }
    let unit_default = DrawingScaleContext::insunits_scale_to_mm(doc.header.insertion_units)
        .map(|mm_per_unit| 2.5 / mm_per_unit)
        .unwrap_or(2.5);
    (unit_default * dim_scale).max(1e-5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cad_trace::{enter_identity_stats, IdentityCounter, IdentityStats};

    #[test]
    fn record_request_identity_does_not_count() {
        let stats = Arc::new(IdentityStats::default());
        let _scope = enter_identity_stats(Some(stats.clone()));
        let (conflict, recorded) = with_request_snapshot("drawing.dxf", || {
            record_request_identity("drawing.dxf", "v2:first", Some("legacy")).unwrap();
            record_request_identity("drawing.dxf", "v2:first", Some("legacy")).unwrap();
            (
                record_request_identity("drawing.dxf", "v2:second", None),
                request_identity("drawing.dxf"),
            )
        });
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 0);
        let conflict = conflict.unwrap_err();
        assert!(conflict.starts_with("InputChanged"), "{conflict}");
        assert_eq!(recorded, Some(("v2:first".to_owned(), Some("legacy".to_owned()))));
        // Outside a request nothing is recorded.
        assert_eq!(record_request_identity("drawing.dxf", "v2:second", None), Ok(()));
        assert_eq!(request_doc_id("drawing.dxf"), None);
    }

    #[test]
    fn derive_request_identity_prefers_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drawing.dxf");
        fs::write(&path, b"0\nEOF\n").unwrap();
        let path_str = path.to_str().unwrap();
        let version = FileVersion::read(&path, None).unwrap();
        let deps = crate::fidelity_ext::XrefDependencies::default();
        let policy = crate::fidelity_ext::current_xref_sandbox_policy(&path);
        let derive = || derive_request_identity(path_str, version, &deps, &policy, &path).unwrap();

        let stats = Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        let (first, second) = with_request_snapshot(path_str, || (derive(), derive()));
        assert_eq!(first, (version.token(), None));
        assert_eq!(second, first);
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);
        drop(scope);

        let stats = Arc::new(IdentityStats::default());
        let _scope = enter_identity_stats(Some(stats.clone()));
        assert_eq!(derive(), first);
        assert_eq!(derive(), first);
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 2);
    }

    #[test]
    fn request_identity_pending_needs_scope_path_and_empty_slot() {
        // Outside a request no identity is pending.
        assert!(!request_identity_pending("a.dxf"));
        let (fresh, other, recorded) = with_request_snapshot("a.dxf", || {
            let fresh = request_identity_pending("a.dxf");
            let other = request_identity_pending("b.dxf");
            record_request_identity("a.dxf", "x", None).unwrap();
            (fresh, other, request_identity_pending("a.dxf"))
        });
        assert!(fresh, "the request path with an empty slot is pending");
        assert!(!other, "another path string is not the request's");
        assert!(!recorded, "a recorded identity is no longer pending");
        assert!(!request_identity_pending("a.dxf"), "the request scope has ended");
    }

    #[test]
    fn request_host_version_reads_request_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let path = dir.path().join("drawing.dxf");
        acadrust::DxfWriter::new(&CadDocument::new()).write_to_file(&path).unwrap();
        let path_str = path.to_str().unwrap();
        // Another spelling of the same file is a different request slot.
        let spelled = dir.path().join("sub").join("..").join("drawing.dxf");
        let spelled_str = spelled.to_str().unwrap();
        assert_eq!(request_host_version(path_str), None);
        let (before, loaded, other) = with_request_snapshot(path_str, || {
            let before = request_host_version(path_str);
            load_cad_doc_cached_with_hit(path_str).unwrap();
            (before, request_host_version(path_str), request_host_version(spelled_str))
        });
        assert_eq!(before, None);
        assert_eq!(other, None);
        let expected = FileVersion::read(Path::new(path_str), None).unwrap().token();
        assert_eq!(loaded.map(FileVersion::token), Some(expected));
        assert_eq!(request_host_version(path_str), None);
    }

    #[test]
    fn request_host_version_falls_back_to_scope_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drawing.dxf");
        acadrust::DxfWriter::new(&CadDocument::new()).write_to_file(&path).unwrap();
        let path_str = path.to_str().unwrap();
        let other = dir.path().join("other.dxf");
        let other_str = other.to_str().unwrap();
        // A stand-in version that no real read of the file can produce.
        let opened = FileVersion::sample(7);
        let (before, elsewhere, nested, loaded) = with_request_version(path_str, opened, || {
            let before = request_host_version(path_str);
            let elsewhere = request_host_version(other_str);
            // A nested request scope for another path hides this one until it ends.
            let nested = with_request_snapshot(other_str, || request_host_version(path_str));
            load_cad_doc_cached_with_hit(path_str).unwrap();
            (before, elsewhere, nested, request_host_version(path_str))
        });
        assert_eq!(before.map(FileVersion::token), Some(opened.token()));
        assert_eq!(elsewhere, None);
        assert_eq!(nested, None);
        // The version the request loaded the host at takes precedence over the scope version.
        let expected = FileVersion::read(&path, None).unwrap().token();
        assert_ne!(expected, opened.token());
        assert_eq!(loaded.map(FileVersion::token), Some(expected));
        assert_eq!(request_host_version(path_str), None);
    }
}
