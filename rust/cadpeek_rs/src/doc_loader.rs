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
    advanced_tables, batch_frames, cad_protocol, cad_trace, ctb, curves, decode_ctx, domains,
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

#[derive(Serialize, Clone, Default)]
pub struct ProbeInfo {
    pub version_code: Option<String>,
    pub tianzheng_suspected: bool,
    pub tianzheng_markers: Vec<String>,
    pub file_size_bytes: u64,
    pub skipped_records: usize,
    pub recovered_errors: usize,
    pub unknown_entities: usize,
    pub extended_entities: usize,
    pub diag_count: usize,
    #[serde(default)]
    pub invalid_entities: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_entity_samples: Vec<String>,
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
    let markers = crate::domains::tarch::scan_tarch_header_markers(&buf);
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
/// depth & cycle guard). Cost is O(entities + blocks), running before any geometry materialization.
pub fn estimate_expanded_entities(doc: &CadDocument) -> u64 {
    fn entity_cost(
        doc: &CadDocument,
        e: &EntityType,
        depth: usize,
        memo: &mut HashMap<String, u64>,
        stack: &mut Vec<String>,
    ) -> (u64, bool) {
        match e {
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                let reps = cad_kernel::minsert_raw_cell_count(ins);
                let (per, hit_limit) = block_cost(doc, &ins.block_name, depth, memo, stack);
                let cost = 1u64
                    .saturating_add(reps.saturating_mul(per))
                    .saturating_add(ins.attributes.len() as u64);
                (cost, hit_limit)
            }
            _ => (1, false),
        }
    }
    fn block_cost(
        doc: &CadDocument,
        name: &str,
        depth: usize,
        memo: &mut HashMap<String, u64>,
        stack: &mut Vec<String>,
    ) -> (u64, bool) {
        match check_block_expand(depth, name, stack) {
            BlockExpandGuard::Allow => {}
            BlockExpandGuard::DepthExceeded | BlockExpandGuard::CycleDetected => {
                return (1, true);
            }
            BlockExpandGuard::EmptyName => return (0, false),
        }
        let key = name.to_ascii_lowercase();
        if let Some(&v) = memo.get(&key) {
            return (v, false);
        }
        stack.push(name.to_string());
        let mut total: u64 = 0;
        let mut any_limit = false;
        if let Some(br) = doc.block_records.get(name) {
            for &h in &br.entity_handles {
                if let Some(be) = doc.get_entity(h) {
                    let (c, lim) = entity_cost(doc, be, depth + 1, memo, stack);
                    total = total.saturating_add(c);
                    if lim {
                        any_limit = true;
                    }
                }
            }
        }
        stack.pop();
        if !any_limit {
            memo.insert(key, total);
        }
        (total, any_limit)
    }
    let mut memo: HashMap<String, u64> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let mut total: u64 = 0;
    for br in doc.block_records.iter() {
        let up = br.name.to_ascii_uppercase();
        if !(up.starts_with("*MODEL_SPACE") || up.starts_with("*PAPER_SPACE")) {
            continue;
        }
        for &h in &br.entity_handles {
            if let Some(e) = doc.get_entity(h) {
                let (c, _) = entity_cost(doc, e, 0, &mut memo, &mut stack);
                total = total.saturating_add(c);
            }
        }
    }
    total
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
pub(crate) fn check_dxf_preflight_limits(path: &Path) -> Result<(), String> {
    use std::io::{BufRead, BufReader};

    let f = File::open(path).map_err(|e| format!("DxfReadError: {e}"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line).unwrap_or(0);
    if n == 0 || first_line.starts_with("AutoCAD Binary DXF") {
        return Ok(());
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
    let mut code_line = first_line;
    let mut val_line = String::new();

    loop {
        val_line.clear();
        let vn = match reader.read_line(&mut val_line) {
            Ok(v) => v,
            Err(_) => break,
        };
        if vn == 0 {
            break;
        }
        if let Ok(code) = code_line.trim().parse::<i32>() {
            let val = val_line.trim();
            if code == 0 {
                cur_kind.clear();
                cur_kind.push_str(&val.to_ascii_uppercase());
                cur_ole_bytes = 0;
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
            } else if cur_kind.starts_with("ACDBASSOC") && code == 90 {
                // Guard against associative-network count bombs (e.g. 500M) without ever rejecting
                // legitimate `ACAD_TABLE` / `TABLECONTENT` integer cell values (group 91/92).
                const MAX_ASSOC_COUNT: i64 = 50_000_000;
                if let Ok(cnt) = val.parse::<i64>() {
                    if cnt > MAX_ASSOC_COUNT {
                        return Err(format!(
                            "ResourceLimitExceeded: {cur_kind} declared count ({cnt}) exceeds safety limit ({MAX_ASSOC_COUNT})"
                        ));
                    }
                }
            }
        }
        code_line.clear();
        match reader.read_line(&mut code_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(())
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

    if ext == "dxf" {
        check_dxf_preflight_limits(path)?;
    }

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
                    EntityType::Unknown(u) => {
                        unknown_entities += 1;
                        if crate::domains::tarch::is_tarch_class_name(&u.dxf_name) {
                            tz = true;
                            if seen_markers.insert(u.dxf_name.clone()) && markers.len() < 16 {
                                markers.push(u.dxf_name.clone());
                            }
                        }
                    }
                    EntityType::Extended(ext) => {
                        extended_entities += 1;
                        if let acadrust::entities::ExtendedEntityData::Proxy(ref p) = ext.data {
                            if crate::domains::tarch::is_tarch_class_name(&p.dxf_subclass) {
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
            let probe = ProbeInfo {
                version_code: ver,
                tianzheng_suspected: tz,
                tianzheng_markers: markers,
                file_size_bytes: size,
                skipped_records: skipped,
                recovered_errors: recovered,
                unknown_entities,
                extended_entities,
                diag_count,
                invalid_entities,
                invalid_entity_samples,
            };
            check_expansion_budget(&doc)?;
            check_ole_budget(&doc)?;
            Ok((doc, probe))
        }
    }
}

// ---------------------------------------------------------------------------
// Thread-safe 8-slot + byte-budgeted LRU CadDocument cache (keyed by path + mtime + size)
// ---------------------------------------------------------------------------
pub(crate) const DOC_CACHE_CAP: usize = 8;
pub(crate) const DEFAULT_DOC_CACHE_MB: usize = 192;
pub(crate) const TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct CachedCadDoc {
    pub doc: Arc<CadDocument>,
    pub probe: ProbeInfo,
    pub decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
}

pub(crate) fn parse_cache_budget_bytes(env_var: &str, default_mb: usize) -> usize {
    let mb = std::env::var(env_var)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default_mb);
    mb.saturating_mul(1024 * 1024)
}

#[inline]
pub(crate) fn estimate_doc_bytes(file_size_bytes: u64, entity_count: usize) -> usize {
    let by_file = usize::try_from(file_size_bytes)
        .unwrap_or(usize::MAX)
        .saturating_mul(10);
    let by_entities = entity_count.saturating_mul(400);
    by_file.max(by_entities)
}

pub(crate) fn file_cas_fingerprint(meta: &fs::Metadata) -> (u64, u64, u64, u128) {
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0u64, 0u64);
    (dev, ino, size, mtime_ns)
}

pub(crate) const FULL_CAS_HASH_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Streaming full-file 128-bit content hash via `xxhash-rust` (`XXH3-128`, reads EVERY byte).
/// Used as Level-2 CAS verification when `(dev, ino, mtime_ns)` changes with identical `size`
/// (e.g., `os.utime()` / `touch` without content change vs in-place same-size byte edits).
pub(crate) fn compute_full_file_cas_hash(path: &Path, size: u64) -> Option<[u64; 2]> {
    if size > FULL_CAS_HASH_MAX_BYTES {
        return None;
    }
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 65536];
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let mut total: u64 = 0;
    loop {
        let n = std::io::Read::read(&mut f, &mut buf).ok()?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    if total != size {
        return None;
    }
    let d128 = hasher.digest128();
    Some([d128 as u64, (d128 >> 64) as u64])
}

pub(crate) struct DocCacheEntry {
    pub(crate) canon_path: String,
    pub(crate) raw_path: String,
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) size: u64,
    pub(crate) mtime_ns: u128,
    pub(crate) content_hash: Option<[u64; 2]>,
    pub(crate) est_bytes: usize,
    pub(crate) cached: Arc<CachedCadDoc>,
}

pub(crate) struct DocLruCache {
    pub(crate) entries: Vec<DocCacheEntry>,
}

impl DocLruCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(DOC_CACHE_CAP),
        }
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.entries.iter().fold(0usize, |acc, e| acc.saturating_add(e.est_bytes))
    }

    fn probe_stat_or_cas_candidate(
        &mut self,
        raw_path: &str,
        canon_path: &str,
        dev: u64,
        ino: u64,
        size: u64,
        mtime_ns: u128,
    ) -> (Option<Arc<CachedCadDoc>>, Option<[u64; 2]>, Option<DocCacheEntry>) {
        let Some(idx) = self
            .entries
            .iter()
            .position(|e| e.canon_path == canon_path || e.raw_path == raw_path)
        else {
            return (None, None, None);
        };
        let stat_hit = {
            let e = &self.entries[idx];
            e.dev == dev && e.ino == ino && e.size == size && e.mtime_ns == mtime_ns
        };
        if stat_hit {
            let entry = self.entries.remove(idx);
            let out = Arc::clone(&entry.cached);
            self.entries.push(entry);
            return (Some(out), None, None);
        }
        // Size matches and we have a cached 128-bit CAS hash -> return expected hash so caller
        // hashes up to 64 MiB on disk OUTSIDE the global Mutex!
        if self.entries[idx].size == size {
            if let Some(cached_h) = self.entries[idx].content_hash {
                return (None, Some(cached_h), None);
            }
        }
        // Stale entry -> return it so the heavy `Arc<CachedCadDoc>` is dropped OUTSIDE the lock.
        let stale = self.entries.remove(idx);
        (None, None, Some(stale))
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_cas_hit(
        &mut self,
        raw_path: &str,
        canon_path: &str,
        dev: u64,
        ino: u64,
        size: u64,
        mtime_ns: u128,
        cur_hash: Option<[u64; 2]>,
    ) -> (Option<Arc<CachedCadDoc>>, Option<DocCacheEntry>) {
        let Some(idx) = self
            .entries
            .iter()
            .position(|e| e.canon_path == canon_path || e.raw_path == raw_path)
        else {
            return (None, None);
        };
        if self.entries[idx].size == size
            && cur_hash.is_some()
            && self.entries[idx].content_hash == cur_hash
        {
            let mut entry = self.entries.remove(idx);
            entry.dev = dev;
            entry.ino = ino;
            entry.mtime_ns = mtime_ns;
            let out = Arc::clone(&entry.cached);
            self.entries.push(entry);
            return (Some(out), None);
        }
        (None, Some(self.entries.remove(idx)))
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn get_matching(
        &mut self,
        path_str: &str,
        canon_path: &str,
        dev: u64,
        ino: u64,
        size: u64,
        mtime_ns: u128,
        probe_cas_hash: impl FnOnce() -> Option<[u64; 2]>,
    ) -> Option<Arc<CachedCadDoc>> {
        let (fast, cas_cand, _stale) =
            self.probe_stat_or_cas_candidate(path_str, canon_path, dev, ino, size, mtime_ns);
        if fast.is_some() {
            return fast;
        }
        if cas_cand.is_some() {
            let cur_h = probe_cas_hash();
            let (hit, _stale2) =
                self.verify_cas_hit(path_str, canon_path, dev, ino, size, mtime_ns, cur_h);
            return hit;
        }
        None
    }

    pub(crate) fn insert_with_budget(&mut self, entry: DocCacheEntry, budget_bytes: usize) -> Vec<DocCacheEntry> {
        let mut evicted = Vec::new();
        if let Some(old_idx) = self
            .entries
            .iter()
            .position(|e| e.canon_path == entry.canon_path || e.raw_path == entry.raw_path)
        {
            evicted.push(self.entries.remove(old_idx));
        }
        if budget_bytes == 0 {
            evicted.extend(self.entries.drain(..));
            return evicted;
        }
        // Refuse to pin an over-budget mega-drawing into the global cache.
        if entry.est_bytes > budget_bytes {
            evicted.push(entry);
            return evicted;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= DOC_CACHE_CAP
                || self.total_bytes().saturating_add(entry.est_bytes) > budget_bytes)
        {
            evicted.push(self.entries.remove(0));
        }
        self.entries.push(entry);
        evicted
    }
}

pub(crate) static CORE_DOC_CACHE: OnceLock<Mutex<DocLruCache>> = OnceLock::new();

static DOC_INFLIGHT_LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>> =
    OnceLock::new();

fn lock_doc_cache(m: &Mutex<DocLruCache>) -> std::sync::MutexGuard<'_, DocLruCache> {
    m.lock().unwrap_or_else(|e| {
        let mut g = e.into_inner();
        g.entries.clear();
        g
    })
}

fn acquire_doc_singleflight(key: &str) -> Arc<Mutex<()>> {
    let map = DOC_INFLIGHT_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| {
        let mut inner = e.into_inner();
        inner.clear();
        inner
    });
    if g.len() > 64 {
        g.retain(|_, w| w.strong_count() > 0);
    }
    if let Some(arc) = g.get(key).and_then(|w| w.upgrade()) {
        return arc;
    }
    let arc = Arc::new(Mutex::new(()));
    g.insert(key.to_string(), Arc::downgrade(&arc));
    arc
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
        .map(|m| {
            let mut g = lock_doc_cache(m);
            std::mem::take(&mut g.entries)
        })
        .unwrap_or_default();
    let large_evicted = evicted
        .iter()
        .any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        maybe_trim_heap(60_000);
    }
}

fn try_lookup_doc_cache(
    cell: &Mutex<DocLruCache>,
    path: &Path,
    path_str: &str,
    canon_path: &str,
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: u128,
    computed_hash: &mut Option<[u64; 2]>,
) -> Option<Arc<CachedCadDoc>> {
    let (fast_hit, cas_candidate, stale_first) = {
        let mut guard = lock_doc_cache(cell);
        guard.probe_stat_or_cas_candidate(path_str, canon_path, dev, ino, size, mtime_ns)
    };
    drop(stale_first);
    if let Some(hit) = fast_hit {
        return Some(hit);
    }
    if cas_candidate.is_some() {
        // Compute up to 64 MiB full-file CAS hash completely OUTSIDE the global cache mutex.
        let cur_h = (*computed_hash).or_else(|| {
            let h = compute_full_file_cas_hash(path, size);
            *computed_hash = h;
            h
        });
        let (cas_hit, stale_second) = {
            let mut guard = lock_doc_cache(cell);
            guard.verify_cas_hit(path_str, canon_path, dev, ino, size, mtime_ns, cur_h)
        };
        drop(stale_second);
        if let Some(hit) = cas_hit {
            return Some(hit);
        }
    }
    None
}

pub fn load_cad_doc_cached_with_hit(path_str: &str) -> Result<(Arc<CachedCadDoc>, bool), String> {
    let path = Path::new(path_str);
    let meta = fs::metadata(path).map_err(|_| format!("FileNotFound: {}", path.display()))?;
    let (dev, ino, size, mtime_ns) = file_cas_fingerprint(&meta);
    let canon_path = fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path_str.to_string());

    let budget_bytes = parse_cache_budget_bytes("CADPEEK_DOC_CACHE_MB", DEFAULT_DOC_CACHE_MB);
    let cell = CORE_DOC_CACHE.get_or_init(|| Mutex::new(DocLruCache::new()));
    let mut computed_hash: Option<[u64; 2]> = None;
    if budget_bytes > 0 {
        if let Some(hit) = try_lookup_doc_cache(
            cell,
            path,
            path_str,
            &canon_path,
            dev,
            ino,
            size,
            mtime_ns,
            &mut computed_hash,
        ) {
            return Ok((hit, true));
        }
    }

    // Per-file singleflight guard prevents thundering-herd N-way duplicate decoding of a large DWG.
    let sf_lock = acquire_doc_singleflight(&canon_path);
    let _sf_guard = sf_lock.lock().unwrap_or_else(|e| e.into_inner());
    if budget_bytes > 0 {
        if let Some(hit) = try_lookup_doc_cache(
            cell,
            path,
            path_str,
            &canon_path,
            dev,
            ino,
            size,
            mtime_ns,
            &mut computed_hash,
        ) {
            return Ok((hit, true));
        }
    }

    let (doc, probe) = load_cad_doc(path)?;
    let content_hash = computed_hash.or_else(|| compute_full_file_cas_hash(path, size));
    let est_bytes = estimate_doc_bytes(size, doc.entities().count());
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(path));
    let cached = Arc::new(CachedCadDoc {
        doc: Arc::new(doc),
        probe,
        decode_ctx,
    });
    let evicted = if budget_bytes == 0 {
        let mut guard = lock_doc_cache(cell);
        std::mem::take(&mut guard.entries)
    } else {
        let mut guard = lock_doc_cache(cell);
        guard.insert_with_budget(
            DocCacheEntry {
                canon_path,
                raw_path: path_str.to_string(),
                dev,
                ino,
                size,
                mtime_ns,
                content_hash,
                est_bytes,
                cached: Arc::clone(&cached),
            },
            budget_bytes,
        )
    };
    let large_evicted = evicted
        .iter()
        .any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        maybe_trim_heap(60_000);
    }
    Ok((cached, false))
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

