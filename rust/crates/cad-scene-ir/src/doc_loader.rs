use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, DxfReaderConfiguration, EntityType, Handle};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::error_classify::CadError;
use crate::geometry_core::dxftype_name;
use crate::text_decode::{
    entity_has_invalid_coords, maybe_trim_heap, DrawingScaleContext, DEFAULT_MAX_OLE_BYTES,
};
use crate::{
    build_layer_states, ensure_domain_hooks_bootstrapped, hatch_table, scene_ir, LayerState,
    MAX_BLOCK_DEPTH,
};

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

const PROBE_EXTRA_PREFIX: &str = "\0extra:";
const PROBE_DEGEN_SAMPLE_PREFIX: &str = "\0degen_sample:";

#[derive(Clone, Default)]
pub struct ProbeExtra {
    pub degenerate_entities_dropped: usize,
    pub degenerate_entity_samples: Vec<String>,
    pub unresolved_block_records: usize,
}

impl ProbeExtra {
    #[inline]
    fn is_empty(&self) -> bool {
        self.degenerate_entities_dropped == 0 && self.unresolved_block_records == 0
    }
}

#[derive(Clone, Default)]
pub struct ProbeInfo {
    pub version_code: Option<String>,
    pub tianzheng_suspected: bool,
    pub tianzheng_markers: Vec<String>,
    pub file_size_bytes: u64,
    pub skipped_records: usize,
    pub recovered_errors: usize,
    /// Raw auxiliary records retained by the reader, with no skipped geometry.
    pub preserved_auxiliary_records: Option<usize>,
    pub unknown_entities: usize,
    pub extended_entities: usize,
    pub diag_count: usize,
    pub invalid_entities: usize,
    pub invalid_entity_samples: Vec<String>,
    /// Number of MINSERT arrays whose row or column count exceeded `MAX_MINSERT_DIM` and was clamped.
    pub minsert_clamped_count: usize,
    /// True when preflight ASCII DXF scan saw a `0 / GEODATA` record (avoids redundant full-file scans).
    pub dxf_has_geodata_marker: bool,
    /// Vector PDF ingestion metadata (zero/false/None for DWG/DXF inputs).
    pub pdf_page_count: usize,
    pub pdf_raster_images: usize,
    pub pdf_raster_coverage_ratio: f64,
    pub pdf_has_raster_underlay: bool,
    pub pdf_is_raster_only: bool,
    pub pdf_stroked_text_suspected: bool,
    /// Page 2 onward when a book was loaded together. Projected before serialization.
    pub pdf_layout_scales: Arc<[crate::scale_consensus::PdfScaleResolution]>,
    pub pdf_scale_ratio: Option<f64>,
    pub pdf_scale_source: Option<&'static str>,
    pub pdf_is_nts: bool,
    pub pdf_truncated_pages: bool,
    pub pdf_truncated_entities: bool,
}

impl ProbeInfo {
    /// An all-pages cache entry can also satisfy single-page requests. Its primary scale
    /// describes Model, so use the selected sheet before reporting scale or degradation.
    pub fn for_layout(&self, layout: &str) -> std::borrow::Cow<'_, Self> {
        use std::borrow::Cow;
        match self.sheet_scale(layout) {
            Some(scale) => {
                let mut probe = self.clone();
                probe.apply_sheet_scale(scale);
                Cow::Owned(probe)
            }
            None => Cow::Borrowed(self),
        }
    }

    /// [`Self::for_layout`] for a probe the caller already owns, such as the clone
    /// `load_cached_doc` hands out. Rewrites the selected sheet's scale in place, so a DWG/DXF or
    /// single-sheet probe is left untouched and a PDF book never pays for a second clone.
    pub fn project_layout(&mut self, layout: &str) {
        if let Some(scale) = self.sheet_scale(layout) {
            self.apply_sheet_scale(scale);
        }
    }

    /// The later sheet `layout` addresses in a book loaded with all of its pages, if any.
    /// When page decoding was truncated before that sheet was scanned, return an uncalibrated
    /// scale rather than falling back to Page 1's scale/source/NTS flags.
    fn sheet_scale(&self, layout: &str) -> Option<crate::scale_consensus::PdfScaleResolution> {
        if self.pdf_layout_scales.is_empty() && !self.pdf_truncated_pages {
            return None;
        }
        let PdfLoadScope::SinglePage(index) = PdfLoadScope::from_layout_arg(layout) else {
            return None;
        };
        let slot = index.checked_sub(1)?;
        match self.pdf_layout_scales.get(slot) {
            Some(scale) => Some(scale.clone()),
            None if self.pdf_truncated_pages => Some(crate::scale_consensus::PdfScaleResolution {
                ratio: None,
                is_nts: false,
                source: "uncalibrated",
            }),
            None => None,
        }
    }

    fn apply_sheet_scale(&mut self, scale: crate::scale_consensus::PdfScaleResolution) {
        self.pdf_scale_ratio = scale.ratio;
        self.pdf_scale_source = Some(scale.source);
        self.pdf_is_nts = scale.is_nts;
    }

    pub fn attach_extra(&mut self, extra: ProbeExtra) {
        self.invalid_entity_samples
            .retain(|s| !s.starts_with('\0'));
        if extra.is_empty() {
            return;
        }
        for sample in &extra.degenerate_entity_samples {
            self.invalid_entity_samples
                .push(format!("{PROBE_DEGEN_SAMPLE_PREFIX}{sample}"));
        }
        self.invalid_entity_samples.push(format!(
            "{PROBE_EXTRA_PREFIX}{}:{}",
            extra.degenerate_entities_dropped, extra.unresolved_block_records
        ));
    }

    #[inline]
    fn parse_extra_counts(&self) -> (usize, usize) {
        for s in self.invalid_entity_samples.iter().rev() {
            if let Some(rest) = s.strip_prefix(PROBE_EXTRA_PREFIX) {
                if let Some((d, u)) = rest.split_once(':') {
                    let deg = d.parse::<usize>().unwrap_or(0);
                    let unr = u.parse::<usize>().unwrap_or(0);
                    return (deg, unr);
                }
            }
            if !s.starts_with('\0') {
                break;
            }
        }
        (0, 0)
    }

    #[inline]
    pub fn clean_invalid_entity_samples(&self) -> Vec<String> {
        self.invalid_entity_samples
            .iter()
            .filter(|s| !s.starts_with('\0'))
            .cloned()
            .collect()
    }

    #[inline]
    pub fn degenerate_entities_dropped(&self) -> usize {
        self.parse_extra_counts().0
    }

    #[inline]
    pub fn degenerate_entity_samples(&self) -> Vec<String> {
        self.invalid_entity_samples
            .iter()
            .filter_map(|s| s.strip_prefix(PROBE_DEGEN_SAMPLE_PREFIX).map(str::to_owned))
            .collect()
    }

    #[inline]
    pub fn unresolved_block_records(&self) -> usize {
        self.parse_extra_counts().1
    }
}

impl Serialize for ProbeInfo {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct ProbeInfoWire<'a> {
            version_code: &'a Option<String>,
            tianzheng_suspected: bool,
            tianzheng_markers: &'a [String],
            file_size_bytes: u64,
            skipped_records: usize,
            recovered_errors: usize,
            #[serde(skip_serializing_if = "Option::is_none")]
            preserved_auxiliary_records: &'a Option<usize>,
            unknown_entities: usize,
            extended_entities: usize,
            diag_count: usize,
            invalid_entities: usize,
            #[serde(skip_serializing_if = "<[String]>::is_empty")]
            invalid_entity_samples: &'a [String],
            #[serde(skip_serializing_if = "is_zero_usize")]
            minsert_clamped_count: usize,
            #[serde(skip_serializing_if = "is_zero_usize")]
            degenerate_entities_dropped: usize,
            #[serde(skip_serializing_if = "<[String]>::is_empty")]
            degenerate_entity_samples: &'a [String],
            #[serde(skip_serializing_if = "is_zero_usize")]
            unresolved_block_records: usize,
            #[serde(skip_serializing_if = "is_zero_usize")]
            pdf_page_count: usize,
            #[serde(skip_serializing_if = "is_zero_usize")]
            pdf_raster_images: usize,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            pdf_is_raster_only: bool,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            pdf_stroked_text_suspected: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            pdf_scale_ratio: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pdf_scale_source: Option<&'static str>,
        }
        let clean_invalid = self.clean_invalid_entity_samples();
        let (degen_cnt, unres_cnt) = self.parse_extra_counts();
        let degen_samples = if degen_cnt > 0 {
            self.degenerate_entity_samples()
        } else {
            Vec::new()
        };
        let wire = ProbeInfoWire {
            version_code: &self.version_code,
            tianzheng_suspected: self.tianzheng_suspected,
            tianzheng_markers: &self.tianzheng_markers,
            file_size_bytes: self.file_size_bytes,
            skipped_records: self.skipped_records,
            recovered_errors: self.recovered_errors,
            preserved_auxiliary_records: &self.preserved_auxiliary_records,
            unknown_entities: self.unknown_entities,
            extended_entities: self.extended_entities,
            diag_count: self.diag_count,
            invalid_entities: self.invalid_entities,
            invalid_entity_samples: &clean_invalid,
            minsert_clamped_count: self.minsert_clamped_count,
            degenerate_entities_dropped: degen_cnt,
            degenerate_entity_samples: &degen_samples,
            unresolved_block_records: unres_cnt,
            pdf_page_count: self.pdf_page_count,
            pdf_raster_images: self.pdf_raster_images,
            pdf_is_raster_only: self.pdf_is_raster_only,
            pdf_stroked_text_suspected: self.pdf_stroked_text_suspected,
            pdf_scale_ratio: self.pdf_scale_ratio,
            pdf_scale_source: self.pdf_scale_source,
        };
        wire.serialize(serializer)
    }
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
    ensure_domain_hooks_bootstrapped();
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
    ensure_domain_hooks_bootstrapped();
    DOC_PROBE_DOMAIN_HOOKS
        .get()
        .map(|h| (h.is_proprietary_class_name)(name))
        .unwrap_or(false)
}

pub fn is_plausible_dwg_magic(buf: &[u8]) -> bool {
    buf.len() >= 6
        && (buf.starts_with(b"AC10")
            || buf.starts_with(b"AC1.")
            || buf.starts_with(b"AC2.")
            || buf.starts_with(b"MC0."))
}

const MAX_FILE_HEADER_BYTES: usize = 262_144;

fn scan_file_header(path: &Path) -> (Option<String>, Vec<u8>, u64, bool) {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let cap = size.min(MAX_FILE_HEADER_BYTES as u64) as usize;
    let mut buf = Vec::with_capacity(cap);
    if let Ok(f) = File::open(path) {
        if let Err(err) = f.take(MAX_FILE_HEADER_BYTES as u64).read_to_end(&mut buf) {
            crate::cad_trace!("doc_loader.header_read_failed", "error" => err.to_string());
            buf.clear();
        }
    }
    let dwg_magic_ok = is_plausible_dwg_magic(&buf);
    let version_code = if buf.len() >= 6 && &buf[0..4] == b"AC10" {
        Some(String::from_utf8_lossy(&buf[0..6]).into_owned())
    } else {
        None
    };
    (version_code, buf, size, dwg_magic_ok)
}

/// Default ceiling on the number of entities that INSERT/MINSERT expansion may produce for a
/// single drawing. Real drawings stay orders of magnitude below this (largest public sample:
/// ~200k; largest observed private site plan: ~928k on 72.4 MiB); a few-KB nested-block
/// "decompression bomb" would otherwise drive every expansion pipeline to unbounded CPU/memory.
/// Override with `MAIYULAO_CAD_MAX_EXPANDED=<n>` (0 disables both cap and amplification guard).
pub const DEFAULT_MAX_EXPANDED_ENTITIES: u64 =
    cad_kernel::expander::DEFAULT_MAX_EXPANDED_ENTITIES as u64;

/// Activation floor for the file-size amplification guard: two full legal
/// `MAX_MINSERT_DIM x MAX_MINSERT_DIM` grids (80,000 entities), so small synthetic `MINSERT`
/// fixtures are never rejected (mirrors `libexpat`'s activation-threshold + ratio model).
const MIN_AMPLIFICATION_CHECK_ENTITIES: u64 =
    2 * (cad_kernel::MAX_MINSERT_DIM as u64) * (cad_kernel::MAX_MINSERT_DIM as u64);

/// Maximum expanded entities per input file byte above [`MIN_AMPLIFICATION_CHECK_ENTITIES`].
/// At >=100 B/entity materialized working set, 1 entity/byte matches `libexpat 2.4+`'s 100x
/// amplification cap; densest real corpus drawing observed is 0.063 entities/byte (16x below),
/// whereas a 2.1 KiB 20-level binary-tree DXF bomb reaches 747 entities/byte.
const MAX_EXPANDED_ENTITIES_PER_FILE_BYTE: u64 = 1;

pub fn max_expanded_entities() -> u64 {
    cad_runtime::runtime_config::RuntimeConfig::from_env()
        .max_expanded_entities
        .unwrap_or(DEFAULT_MAX_EXPANDED_ENTITIES)
}

/// Convert [`max_expanded_entities`] into a [`cad_kernel::expander::WalkOptions::max_entities`]
/// cap (`0` explicitly disables the cap).
pub fn walk_entity_cap() -> usize {
    let budget = max_expanded_entities();
    if budget == 0 {
        usize::MAX
    } else {
        usize::try_from(budget).unwrap_or(usize::MAX)
    }
}

/// Maximum cumulative flat single-leaf `MINSERT` instances exempted from the file-size
/// amplification ratio check (4 full `MAX_MINSERT_DIM x MAX_MINSERT_DIM` grids = 160,000),
/// covering legitimate multi-grid `array_page` fixtures while still blocking multi-dozen
/// `MINSERT` bombs (e.g. 49 x `200x200` = 1.96M entities from a 3.2 KiB DXF).
const MAX_EXEMPT_FLAT_GRID_ENTITIES: u64 =
    4 * (cad_kernel::MAX_MINSERT_DIM as u64) * (cad_kernel::MAX_MINSERT_DIM as u64);

/// Maximum cumulative amplification discount (`full expansion - charged cost`) shared by every
/// flat exemption in [`estimate_expanded_entities_breakdown`]: the single-leaf `MINSERT` grid
/// exemption (charged 1 per insert) and the depth-1 non-nested single-cell `INSERT` linear charge
/// ([`flat_linear_insert_amplification`]) draw on this one budget (same 160,000 as
/// [`MAX_EXEMPT_FLAT_GRID_ENTITIES`]), so the two cannot stack past it. The grid exemption is
/// booked first (as if no linear charge existed, so flat `INSERT`s earlier in the walk never
/// starve it); the linear candidates are then judged greedily in walk order: an insert whose
/// discount would overflow the *remaining* budget is charged its full expansion, while a later
/// insert with a smaller discount may still fit. The total discount therefore never exceeds this
/// budget, so a block of `M` leaves inserted `N` times cannot reach `N * M` entities from an
/// `O(N + M)`-byte file below the absolute cap
/// (e.g. ~1000 x 1000). Covers the #1829 parking-lot repro (~90k discount) with headroom.
const MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES: u64 = MAX_EXEMPT_FLAT_GRID_ENTITIES;

fn is_lightweight_single_leaf_insert(doc: &CadDocument, e: &EntityType) -> bool {
    cad_kernel::as_insert(e)
        .and_then(|ins| cad_kernel::resolve_insert_block(doc, ins))
        .is_some_and(|target| {
            target.entity_handles.len() == 1
                && doc.get_entity(target.entity_handles[0]).is_some_and(|ce| {
                    matches!(
                        ce,
                        EntityType::Line(_)
                            | EntityType::Point(_)
                            | EntityType::Circle(_)
                            | EntityType::Arc(_)
                    )
                })
        })
}

fn entity_blocked_for_estimate(
    e: &EntityType,
    layer_states: &HashMap<String, LayerState>,
    depth: usize,
) -> bool {
    let raw_ly = e.common().layer.as_str();
    let is_ins = cad_kernel::is_insert(e);
    if depth == 0 {
        return !entity_can_show(e, layer_states);
    }
    if raw_ly.is_empty() || raw_ly == "0" {
        return false;
    }
    get_ascii_ci(layer_states, raw_ly)
        .map(|ls| {
            if is_ins {
                cad_kernel::expander::layer_blocks_container(ls)
            } else {
                cad_kernel::expander::layer_hides_leaf(ls)
            }
        })
        .unwrap_or(false)
}
/// Upper-bound estimate of the entities produced by fully expanding every layout's INSERT /
/// MINSERT tree (memoized per block, cycle-safe, saturating, using the unified `check_block_expand`
/// depth & cycle guard and the same `MAX_MINSERT_DIM` clamping applied by every expansion pipeline).
/// Returns `(total_estimated_entities, non_pageable_model_expanded, clamped_minsert_count)`.
pub fn check_non_pageable_model_budget(doc: &CadDocument) -> Result<(), String> {
    // Pre-flight admission for full Model materialization (`SceneEntity` / `inspect` walk)
    // lives on scene and inspect entry points rather than `load_versioned_doc_inner`, so callers
    // that never build a `NormalizedScene` (`cad.open`, `summary`, `rawEntities`, `edit`) are not
    // charged for it. Drop immediately to match the admission probe contract without
    // double-charging `_building` or `_inspection`.
    let non_pageable_model_expanded = estimate_expanded_entities_with_clamped(doc).1;
    if non_pageable_model_expanded > 0 {
        let ws_bytes = usize::try_from(non_pageable_model_expanded)
            .unwrap_or(usize::MAX)
            .saturating_mul(768);
        let _ws_guard =
            crate::memory_budget::reserve_typed("expanded scene workspace", ws_bytes)
                .map_err(String::from)?;
    }
    Ok(())
}

pub fn estimate_expanded_entities_with_clamped(doc: &CadDocument) -> (u64, u64, usize) {
    let (total, non_pageable, clamped, _amp_est) = estimate_expanded_entities_breakdown(doc);
    (total, non_pageable, clamped)
}

/// Layout-scoped counterpart of [`estimate_expanded_entities_with_clamped`] for opening one
/// sheet: only the roots the active-layout walk can reach. Model Space walks its own entities; a
/// paper layout walks its own entities plus Model Space (any viewport may show any of it), never
/// the other paper layouts. Same per-block memoization, layer gating and `MAX_MINSERT_DIM`
/// clamping as the whole-document estimate. Returns `(total_estimated_entities, clamped_minsert_count)`.
pub fn estimate_expanded_entities_for_layout(doc: &CadDocument, layout_block: Handle) -> (u64, usize) {
    let mut est = ExpansionEstimator::new(doc);
    let model = crate::geometry_core::model_block_handle(doc);
    let mut roots = vec![layout_block];
    roots.extend(model.filter(|m| *m != layout_block));
    let mut total: u64 = 0;
    let mut clamped_total: usize = 0;
    for root in roots {
        for e in crate::geometry_core::layout_entities(doc, root) {
            if entity_blocked_for_estimate(e, &est.layer_states, 0) {
                continue;
            }
            let (c, cl, _) = est.entity_cost(e, 0, false);
            total = total.saturating_add(c);
            clamped_total = clamped_total.saturating_add(cl);
        }
    }
    (total, clamped_total)
}

struct ExpansionEstimator<'a> {
    doc: &'a CadDocument,
    layer_states: HashMap<String, LayerState>,
    memo: HashMap<(String, usize, bool), (u64, usize)>,
    stack: Vec<String>,
    steps: usize,
}

impl<'a> ExpansionEstimator<'a> {
    // Hard step cap on unmemoized block-expansion traversals (guards cyclic multi-branch DAGs
    // where local cycles prevent memoization, without penalizing flat top-level entity scans).
    const MAX_ESTIMATOR_STEPS: usize = 2_000_000;
    const SATURATED_ESTIMATE: u64 = u64::MAX / 4;

    fn new(doc: &'a CadDocument) -> Self {
        Self {
            doc,
            layer_states: build_layer_states(doc),
            memo: HashMap::new(),
            stack: Vec::with_capacity(MAX_BLOCK_DEPTH + 1),
            steps: 0,
        }
    }

    fn entity_cost(
        &mut self,
        e: &EntityType,
        depth: usize,
        parent_off: bool,
    ) -> (u64, usize, Option<usize>) {
        if e.common().invisible {
            return (0, 0, None);
        }
        let raw_ly = e.common().layer.as_str();
        let is_zero = raw_ly.is_empty() || raw_ly == "0";
        if let Some(ins) = cad_kernel::as_insert(e) {
            if depth == 0 {
                if entity_blocked_for_estimate(e, &self.layer_states, 0) {
                    return (0, 0, None);
                }
            } else if !is_zero
                && get_ascii_ci(&self.layer_states, raw_ly)
                    .is_some_and(cad_kernel::expander::layer_blocks_container)
            {
                return (0, 0, None);
            }
            // AutoCAD: child entities on layer `"0"` inherit the enclosing INSERT's OFF state,
            // while non-`"0"` children on ON layers continue to expand.
            let child_off = if depth > 0 && is_zero {
                parent_off
            } else {
                get_ascii_ci(&self.layer_states, raw_ly).is_some_and(|ls| ls.off)
            };
            let (rows, cols, clamped) =
                cad_kernel::minsert_grid_dims(ins, cad_kernel::MAX_MINSERT_DIM);
            let reps = (rows as u64).saturating_mul(cols as u64);
            let (per, inner_clamped, cycle_idx) =
                self.block_cost(&ins.block_name, depth, child_off);
            let cost = 1u64
                .saturating_add(reps.saturating_mul(per))
                .saturating_add(ins.attributes.len() as u64);
            let clamped_total = usize::from(clamped).saturating_add(inner_clamped);
            (cost, clamped_total, cycle_idx)
        } else {
            if depth > 0 && is_zero && parent_off {
                return (0, 0, None);
            }
            if entity_blocked_for_estimate(e, &self.layer_states, depth) {
                return (0, 0, None);
            }
            (1, 0, None)
        }
    }

    fn block_cost(
        &mut self,
        name: &str,
        depth: usize,
        parent_off: bool,
    ) -> (u64, usize, Option<usize>) {
        match cad_kernel::check_block_expand(depth, name, &self.stack) {
            cad_kernel::BlockExpandGuard::EmptyName => return (0, 0, None),
            cad_kernel::BlockExpandGuard::DepthExceeded => return (1, 0, None),
            cad_kernel::BlockExpandGuard::CycleDetected => {
                let cycle_idx = self.stack.iter().position(|s| s.eq_ignore_ascii_case(name));
                return (1, 0, cycle_idx);
            }
            cad_kernel::BlockExpandGuard::Allow => {}
        }
        let key = name.to_ascii_lowercase();
        let rem = MAX_BLOCK_DEPTH - depth;
        if let Some(&(v, c)) = self.memo.get(&(key.clone(), rem, parent_off)) {
            return (v, c, None);
        }
        if self.steps >= Self::MAX_ESTIMATOR_STEPS {
            return (Self::SATURATED_ESTIMATE, 0, None);
        }
        self.steps += 1;
        let my_idx = self.stack.len();
        self.stack.push(key.clone());
        let mut total: u64 = 0;
        let mut clamped_total: usize = 0;
        let mut min_cycle: Option<usize> = None;
        if let Some(br) = cad_kernel::resolve_block_record(self.doc, name) {
            for &h in &br.entity_handles {
                if self.steps >= Self::MAX_ESTIMATOR_STEPS {
                    total = total.saturating_add(Self::SATURATED_ESTIMATE);
                    break;
                }
                self.steps += 1;
                if let Some(be) = self.doc.get_entity(h) {
                    let (c, cl, cyc) = self.entity_cost(be, depth + 1, parent_off);
                    total = total.saturating_add(c);
                    clamped_total = clamped_total.saturating_add(cl);
                    if let Some(idx) = cyc {
                        min_cycle = Some(min_cycle.map_or(idx, |cur| cur.min(idx)));
                    }
                }
            }
        }
        self.stack.pop();
        if self.steps < Self::MAX_ESTIMATOR_STEPS && min_cycle.is_none_or(|idx| idx >= my_idx) {
            self.memo
                .insert((key, rem, parent_off), (total, clamped_total));
        }
        (total, clamped_total, min_cycle.filter(|&idx| idx < my_idx))
    }
}

/// Leaf-only verdict cached per resolved block name by [`flat_linear_insert_amplification`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FlatBlock {
    /// The block holds a nested `INSERT`/`MINSERT`: never charged linearly.
    Nested,
    /// Leaf-only block; `def_charged` once some insert's charge actually included the definition.
    LeafOnly { def_charged: bool },
}

/// Amplification-check charge (`<= full_cost`) of a top-level single-cell `INSERT` whose block
/// holds no nested `INSERT`/`MINSERT` (depth-1, non-nested), or `None` when `e` is not such an
/// insert. `full_cost` is the estimator's full expansion cost of this very insert.
///
/// Expanding such an insert costs one block-definition copy per `INSERT` record, so `N` records of
/// an `M`-entity block expand to `N * M` entities (the product of two stored counts, not a
/// nested-block tree). It is charged as `1 + attributes` for the insert record, plus the block
/// definition's stored entity count once per block, so compact encodings (DWG: ~50 B per
/// `INSERT`) are no longer compared 1:1 against the full expansion. The definition is booked only
/// on an insert whose `full_cost` really covers it (`>= 1 + attributes + M`): an insert whose
/// children are all hidden (e.g. layer-`"0"` children of an `INSERT` on an `OFF` layer, cost `1`)
/// is charged its own `full_cost` and leaves the definition for the next visible insert, so it
/// can never swallow the `M` and let every later insert through at `1`. The caller bounds the
/// cumulative discount by [`MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES`] and charges the full
/// expansion beyond it, so the amplification this grants is bounded by that budget rather than by
/// `N * M`. The full expansion stays charged to `DEFAULT_MAX_EXPANDED_ENTITIES` and the memory
/// admission; `MINSERT` grids (`rows * cols > 1`) and nested blocks keep their full cost.
fn flat_linear_insert_amplification(
    doc: &CadDocument,
    e: &EntityType,
    full_cost: u64,
    flat_blocks: &mut HashMap<String, FlatBlock>,
) -> Option<u64> {
    let ins = cad_kernel::as_insert(e)?;
    if cad_kernel::minsert_raw_cell_count(ins) != 1 {
        return None;
    }
    let target = cad_kernel::resolve_insert_block(doc, ins)?;
    let record = 1u64.saturating_add(ins.attributes.len() as u64);
    // Keyed by the resolved block record's own name (one record per block, whatever case the
    // INSERT spelled), so a cache hit costs no allocation; the key is only cloned on a miss.
    let state = match flat_blocks.get(target.name.as_str()) {
        Some(&s) => s,
        None => {
            let leaf_only = !target
                .entity_handles
                .iter()
                .any(|&h| doc.get_entity(h).is_some_and(cad_kernel::is_insert));
            let s = if leaf_only {
                FlatBlock::LeafOnly { def_charged: false }
            } else {
                FlatBlock::Nested
            };
            flat_blocks.insert(target.name.clone(), s);
            s
        }
    };
    match state {
        FlatBlock::Nested => None,
        FlatBlock::LeafOnly { def_charged: true } => Some(record.min(full_cost)),
        FlatBlock::LeafOnly { def_charged: false } => {
            let with_def = record.saturating_add(target.entity_handles.len() as u64);
            if full_cost >= with_def {
                flat_blocks.insert(target.name.clone(), FlatBlock::LeafOnly { def_charged: true });
                Some(with_def)
            } else {
                Some(full_cost)
            }
        }
    }
}

/// Same as [`estimate_expanded_entities_with_clamped`], plus an amplification-check count that
/// excludes flat top-level single-leaf `INSERT`/`MINSERT` arrays (already bounded by
/// `MAX_MINSERT_DIM` per insert and by `DEFAULT_MAX_EXPANDED_ENTITIES` overall) and charges
/// depth-1 non-nested single-cell `INSERT`s linearly (see [`flat_linear_insert_amplification`])
/// while the grid exemption and the linear discount together stay within one shared
/// [`MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES`] budget.
///
/// The grid exemption is decided exactly as before the linear charge existed (capped only by
/// [`MAX_EXEMPT_FLAT_GRID_ENTITIES`]), so its discount never depends on where flat `INSERT`s sit
/// in the walk order; the linear discount is settled after the walk and only gets what the grids
/// left of the shared budget. The amplification count is therefore never above the grid-only
/// count, whatever the entity order.
fn estimate_expanded_entities_breakdown(doc: &CadDocument) -> (u64, u64, usize, u64) {
    let mut est = ExpansionEstimator::new(doc);
    let mut total: u64 = 0;
    let mut model_total: u64 = 0;
    let mut model_has_entities = false;
    let mut model_all_single_child_inserts = true;
    let mut clamped_total: usize = 0;
    let mut amplification_total: u64 = 0;
    let mut exempt_flat_grid: u64 = 0;
    let mut grid_discount: u64 = 0;
    let mut flat_blocks: HashMap<String, FlatBlock> = HashMap::new();
    // `(full cost, linear charge)` of each linear-charge candidate, in walk order.
    let mut linear_candidates: Vec<(u64, u64)> = Vec::new();
    for br in doc.block_records.iter() {
        let up = br.name.to_ascii_uppercase();
        let is_model = up.starts_with("*MODEL_SPACE");
        if !(is_model || up.starts_with("*PAPER_SPACE")) {
            continue;
        }
        for &h in &br.entity_handles {
            if let Some(e) = doc.get_entity(h) {
                if entity_blocked_for_estimate(e, &est.layer_states, 0) {
                    continue;
                }
                let (c, cl, _) = est.entity_cost(e, 0, false);
                total = total.saturating_add(c);
                clamped_total = clamped_total.saturating_add(cl);
                let single_child_grid = is_lightweight_single_leaf_insert(doc, e);
                if single_child_grid
                    && exempt_flat_grid.saturating_add(c) <= MAX_EXEMPT_FLAT_GRID_ENTITIES
                {
                    exempt_flat_grid = exempt_flat_grid.saturating_add(c);
                    grid_discount = grid_discount.saturating_add(c.saturating_sub(1));
                    amplification_total = amplification_total.saturating_add(1);
                } else if let Some(linear) =
                    flat_linear_insert_amplification(doc, e, c, &mut flat_blocks)
                {
                    linear_candidates.push((c, linear.min(c)));
                } else {
                    amplification_total = amplification_total.saturating_add(c);
                }
                if is_model {
                    model_has_entities = true;
                    model_total = model_total.saturating_add(c);
                    if model_all_single_child_inserts && !single_child_grid {
                        model_all_single_child_inserts = false;
                    }
                }
            }
        }
    }
    // The grids' discount (< exempt_flat_grid <= MAX_EXEMPT_FLAT_GRID_ENTITIES) is booked first;
    // each linear candidate then takes its discount greedily in walk order while the shared budget
    // has room, otherwise it pays its full expansion.
    let mut flat_discount = grid_discount;
    for (c, charged) in linear_candidates {
        let discount = c - charged;
        if flat_discount.saturating_add(discount) <= MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES {
            flat_discount = flat_discount.saturating_add(discount);
            amplification_total = amplification_total.saturating_add(charged);
        } else {
            amplification_total = amplification_total.saturating_add(c);
        }
    }
    let non_pageable_model = if model_has_entities
        && model_all_single_child_inserts
        && model_total <= MAX_EXEMPT_FLAT_GRID_ENTITIES
    {
        0
    } else {
        model_total
    };
    (total, non_pageable_model, clamped_total, amplification_total)
}

/// Upper-bound estimate of the entities produced by fully expanding every layout's INSERT /
/// MINSERT tree (memoized per block, cycle-safe, saturating, using the unified `check_block_expand`
/// depth & cycle guard). Cost is O(entities + blocks), running before any geometry materialization.
pub fn estimate_expanded_entities(doc: &CadDocument) -> u64 {
    estimate_expanded_entities_with_clamped(doc).0
}

/// Check both the absolute expanded-entity ceiling and (when `file_size_bytes` is known) the
/// file-size amplification ceiling so tiny nested-block bombs below the absolute cap fail fast.
pub fn check_expansion_budget_for_file(
    est: u64,
    file_size_bytes: Option<u64>,
) -> Result<u64, CadError> {
    check_expansion_budget_with_amplification(est, est, file_size_bytes)
}

fn check_expansion_budget_with_amplification(
    est: u64,
    amplification_est: u64,
    file_size_bytes: Option<u64>,
) -> Result<u64, CadError> {
    let budget = max_expanded_entities();
    if budget == 0 {
        return Ok(est);
    }
    if est > budget {
        return Err(CadError::expansion_budget_exceeded(format!(
            "block (INSERT/MINSERT) expansion would produce ~{est} entities, \
             above the safety budget of {budget}; the file may be a nested-block bomb. \
             Set MAIYULAO_CAD_MAX_EXPANDED to raise or 0 to disable."
        )));
    }
    if let Some(size) = file_size_bytes {
        let ratio_limit = size.saturating_mul(MAX_EXPANDED_ENTITIES_PER_FILE_BYTE);
        if amplification_est > MIN_AMPLIFICATION_CHECK_ENTITIES && amplification_est > ratio_limit {
            return Err(CadError::expansion_budget_exceeded(format!(
                "block (INSERT/MINSERT) expansion amplification too high (~{amplification_est} entities from \
                 {size} bytes, limit {ratio_limit} above {MIN_AMPLIFICATION_CHECK_ENTITIES} floor); \
                 the file may be a nested-block bomb. \
                 Set MAIYULAO_CAD_MAX_EXPANDED to raise or 0 to disable."
            )));
        }
    }
    Ok(est)
}

/// Typed variant of [`check_expansion_budget`].
pub fn check_expansion_budget_typed(doc: &CadDocument) -> Result<u64, CadError> {
    check_expansion_budget_for_file(estimate_expanded_entities(doc), None)
}

/// Fail fast (before any pipeline expands blocks) when the expansion estimate exceeds the budget.
pub fn check_expansion_budget(doc: &CadDocument) -> Result<u64, String> {
    check_expansion_budget_typed(doc).map_err(String::from)
}

pub fn max_ole_bytes() -> usize {
    cad_runtime::runtime_config::RuntimeConfig::from_env()
        .max_ole_bytes
        .unwrap_or(DEFAULT_MAX_OLE_BYTES)
}

/// Typed variant of [`check_ole_budget`].
pub fn check_ole_budget_typed(doc: &CadDocument) -> Result<(), CadError> {
    let limit = max_ole_bytes();
    if limit == 0 {
        return Ok(());
    }
    for e in doc.entities() {
        if let EntityType::Ole2Frame(ole) = e {
            let n = ole.encoded_payload().len();
            if n > limit {
                return Err(CadError::resource_limit(format!(
                    "OLE2FRAME payload size ({n} bytes) exceeds safety budget ({limit} bytes). \
                     Set MAIYULAO_CAD_MAX_OLE_BYTES to raise or 0 to disable."
                )));
            }
        }
    }
    Ok(())
}

/// Fail fast when an embedded OLE2FRAME payload exceeds the safety byte budget.
pub fn check_ole_budget(doc: &CadDocument) -> Result<(), String> {
    check_ole_budget_typed(doc).map_err(String::from)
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
#[derive(Default)]
pub struct DxfPreflightInfo {
    pub saw_geodata: bool,
    pub dynamic_block_true_names: HashMap<u64, String>,
    pub entities_section_owners: Vec<(u64, u64)>,
    unused_class_name_spans: Vec<std::ops::Range<usize>>,
}

/// Collect only name fields of complete ASCII DXF CLASS records with one explicit zero
/// instance count. Keep ambiguous or incomplete records as raw signature evidence.
#[derive(Default)]
struct DxfClassHeaderSpans {
    names: [Option<std::ops::Range<usize>>; 3],
    seen_count: bool,
    zero_instances: bool,
    ambiguous: bool,
}

impl DxfClassHeaderSpans {
    fn record(&mut self, code: i32, val: &str, span: std::ops::Range<usize>) {
        match code {
            1..=3 => {
                let prior = self.names[(code - 1) as usize].replace(span);
                self.ambiguous |= prior.is_some() || val.is_empty();
            }
            91 => {
                self.ambiguous |= self.seen_count;
                self.seen_count = true;
                self.zero_instances = val.parse::<u32>() == Ok(0);
            }
            _ => {}
        }
    }

    fn finish(self, record_end: usize, spans: &mut Vec<std::ops::Range<usize>>) {
        if record_end <= MAX_FILE_HEADER_BYTES
            && self.zero_instances
            && !self.ambiguous
            && self.names.iter().all(Option::is_some)
        {
            spans.extend(self.names.into_iter().flatten());
        }
    }
}

#[cfg(test)]
pub fn check_dxf_preflight_limits(path: &Path) -> Result<bool, CadError> {
    scan_dxf_preflight(path).map(|info| info.saw_geodata)
}

pub fn scan_dxf_preflight(path: &Path) -> Result<DxfPreflightInfo, CadError> {
    use std::io::{BufRead, BufReader};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ScanSec {
        Other,
        AwaitSectionName,
        Tables,
        AwaitTableName,
        BlockRecordTable,
        Classes,
        Entities,
    }

    const MAX_LTYPE_ELEMS: i64 = 100_000;
    const MAX_DXF_FILE_BYTES: u64 = 512 * 1024 * 1024;
    let f = File::open(path).map_err(|e| CadError::dxf_read_error(format!("{e}")))?;
    if let Ok(meta) = f.metadata() {
        if meta.len() > MAX_DXF_FILE_BYTES {
            return Err(CadError::resource_limit(format!(
                "DXF file size ({} bytes) exceeds safety limit ({MAX_DXF_FILE_BYTES})",
                meta.len()
            )));
        }
    }

    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut code_buf = Vec::with_capacity(64);
    let n = reader.read_until(b'\n', &mut code_buf).unwrap_or(0);
    if n == 0 || code_buf.starts_with(b"AutoCAD Binary DXF") {
        return Ok(DxfPreflightInfo::default());
    }

    let ole_limit = max_ole_bytes();
    let mut info = DxfPreflightInfo::default();
    let mut sec = ScanSec::Other;
    let mut cur_kind = String::new();
    let mut cur_ole_bytes: usize = 0;
    let mut val_buf = Vec::with_capacity(256);
    let mut offset = n;
    let mut class_header = None::<DxfClassHeaderSpans>;
    let mut pending_class_spans = Vec::new();
    let mut malformed_classes = false;

    // Active BLOCK_RECORD tracking for R14 dynamic-block `ACDBDYNAMICBLOCKTRUENAME2` indirection.
    let mut br_active = false;
    let mut br_handle: u64 = 0;
    let mut br_in_truename_app = false;
    let mut br_true_name = String::new();

    // Active ENTITIES-section top-level entity `(5 handle, 330 owner_handle)` tracking.
    let mut ent_active = false;
    let mut ent_handle: u64 = 0;
    let mut ent_owner: u64 = 0;
    let mut in_102_group = false;

    let flush_br = |active: &mut bool,
                    h: &mut u64,
                    in_app: &mut bool,
                    tname: &mut String,
                    out: &mut HashMap<u64, String>| {
        if *active && *h != 0 && !tname.is_empty() {
            out.insert(*h, tname.clone());
        }
        *active = false;
        *h = 0;
        *in_app = false;
        tname.clear();
    };

    let flush_ent = |active: &mut bool,
                     eh: &mut u64,
                     oh: &mut u64,
                     in_102: &mut bool,
                     out: &mut Vec<(u64, u64)>| {
        if *active && *eh != 0 && *oh != 0 {
            out.push((*eh, *oh));
        }
        *active = false;
        *eh = 0;
        *oh = 0;
        *in_102 = false;
    };

    loop {
        val_buf.clear();
        let vn = match reader.read_until(b'\n', &mut val_buf) {
            Ok(v) => v,
            Err(_) => break,
        };
        if vn == 0 {
            break;
        }
        let value_start = offset;
        offset = offset.saturating_add(vn);
        let code_str = std::str::from_utf8(&code_buf).unwrap_or("").trim();
        if let Ok(code) = code_str.parse::<i32>() {
            let val_cow = String::from_utf8_lossy(&val_buf);
            let val = val_cow.trim();
            if code == 0 {
                if sec == ScanSec::Classes {
                    let is_class = val.eq_ignore_ascii_case("CLASS");
                    let is_end = val.eq_ignore_ascii_case("ENDSEC");
                    malformed_classes |= !is_class && !is_end;
                    if let Some(record) = class_header.take() {
                        if !malformed_classes {
                            record.finish(offset, &mut pending_class_spans);
                        }
                    }
                    if is_end && !malformed_classes {
                        info.unused_class_name_spans.append(&mut pending_class_spans);
                    }
                    if is_class && !malformed_classes && offset < MAX_FILE_HEADER_BYTES {
                        class_header = Some(DxfClassHeaderSpans::default());
                    }
                }
                flush_br(
                    &mut br_active,
                    &mut br_handle,
                    &mut br_in_truename_app,
                    &mut br_true_name,
                    &mut info.dynamic_block_true_names,
                );
                flush_ent(
                    &mut ent_active,
                    &mut ent_handle,
                    &mut ent_owner,
                    &mut in_102_group,
                    &mut info.entities_section_owners,
                );
                cur_kind.clear();
                cur_kind.push_str(&val.to_ascii_uppercase());
                cur_ole_bytes = 0;
                if cur_kind == "GEODATA" {
                    info.saw_geodata = true;
                }
                match cur_kind.as_str() {
                    "SECTION" => sec = ScanSec::AwaitSectionName,
                    "ENDSEC" => sec = ScanSec::Other,
                    "TABLE" if matches!(sec, ScanSec::Tables | ScanSec::BlockRecordTable) => {
                        sec = ScanSec::AwaitTableName;
                    }
                    "ENDTAB" if sec == ScanSec::BlockRecordTable => {
                        sec = ScanSec::Tables;
                    }
                    "BLOCK_RECORD" if sec == ScanSec::BlockRecordTable => {
                        br_active = true;
                    }
                    k if sec == ScanSec::Entities
                        && !matches!(
                            k,
                            "VERTEX" | "ATTRIB" | "SEQEND" | "BLOCK" | "ENDBLK"
                        ) =>
                    {
                        ent_active = true;
                    }
                    _ => {}
                }
            } else {
                if let Some(record) = class_header.as_mut() {
                    record.record(code, val, value_start..offset);
                }
                if sec == ScanSec::AwaitSectionName && code == 2 {
                    sec = if val.eq_ignore_ascii_case("TABLES") {
                        ScanSec::Tables
                    } else if val.eq_ignore_ascii_case("ENTITIES") {
                        ScanSec::Entities
                    } else if val.eq_ignore_ascii_case("CLASSES") {
                        pending_class_spans.clear();
                        malformed_classes = false;
                        ScanSec::Classes
                    } else {
                        ScanSec::Other
                    };
                } else if sec == ScanSec::AwaitTableName && code == 2 {
                    sec = if val.eq_ignore_ascii_case("BLOCK_RECORD") {
                        ScanSec::BlockRecordTable
                    } else {
                        ScanSec::Tables
                    };
                } else if br_active {
                    match code {
                        5 if br_handle == 0 => {
                            br_handle = u64::from_str_radix(val, 16).unwrap_or(0);
                        }
                        1001 => {
                            br_in_truename_app =
                                val.eq_ignore_ascii_case("ACDBDYNAMICBLOCKTRUENAME2")
                                    || val.eq_ignore_ascii_case("ACDBDYNAMICBLOCKTRUENAME");
                        }
                        1000 if br_in_truename_app && br_true_name.is_empty() && !val.is_empty() => {
                            br_true_name.push_str(val);
                        }
                        _ => {}
                    }
                } else if ent_active {
                    match code {
                        5 if ent_handle == 0 => {
                            ent_handle = u64::from_str_radix(val, 16).unwrap_or(0);
                        }
                        102 => {
                            if val.starts_with('{') {
                                in_102_group = true;
                            } else if val == "}" {
                                in_102_group = false;
                            }
                        }
                        330 if !in_102_group && ent_owner == 0 => {
                            ent_owner = u64::from_str_radix(val, 16).unwrap_or(0);
                        }
                        _ => {}
                    }
                }

                if cur_kind == "LTYPE" && code == 73 {
                    if let Ok(cnt) = val.parse::<i64>() {
                        if cnt < 0 {
                            return Err(CadError::dxf_read_error(format!(
                                "invalid negative LTYPE element count (group 73 = {cnt})"
                            )));
                        }
                        if cnt > MAX_LTYPE_ELEMS {
                            return Err(CadError::resource_limit(format!(
                                "declared LTYPE element count ({cnt}) exceeds safety limit ({MAX_LTYPE_ELEMS})"
                            )));
                        }
                    }
                } else if cur_kind == "OLE2FRAME" {
                    if ole_limit > 0 {
                        if code == 90 {
                            if let Ok(declared) = val.parse::<i64>() {
                                if declared < 0 || (declared as usize) > ole_limit {
                                    return Err(CadError::resource_limit(format!(
                                        "OLE2FRAME declared data length ({declared}) exceeds safety budget ({ole_limit} bytes)"
                                    )));
                                }
                            }
                        } else if code == 310 {
                            cur_ole_bytes = cur_ole_bytes.saturating_add(val.len() / 2);
                            if cur_ole_bytes > ole_limit {
                                return Err(CadError::resource_limit(format!(
                                    "OLE2FRAME hex payload exceeds safety budget ({ole_limit} bytes)"
                                )));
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
                            return Err(CadError::resource_limit(format!(
                                "{cur_kind} declared count ({cnt}) exceeds safety limit ({MAX_ASSOC_COUNT})"
                            )));
                        }
                    }
                }
            }
        } else if sec == ScanSec::Classes {
            malformed_classes = true;
        }
        code_buf.clear();
        match reader.read_until(b'\n', &mut code_buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => offset = offset.saturating_add(n),
        }
    }
    flush_br(
        &mut br_active,
        &mut br_handle,
        &mut br_in_truename_app,
        &mut br_true_name,
        &mut info.dynamic_block_true_names,
    );
    flush_ent(
        &mut ent_active,
        &mut ent_handle,
        &mut ent_owner,
        &mut in_102_group,
        &mut info.entities_section_owners,
    );
    Ok(info)
}

fn extract_dynamic_block_true_name(xdata: &acadrust::xdata::ExtendedData) -> Option<String> {
    for rec in xdata.records() {
        if rec.application_name.eq_ignore_ascii_case("ACDBDYNAMICBLOCKTRUENAME2")
            || rec.application_name.eq_ignore_ascii_case("ACDBDYNAMICBLOCKTRUENAME")
        {
            for v in &rec.values {
                if let acadrust::xdata::XDataValue::String(s) = v {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

fn dynamic_space_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("*Model_Space") {
        return Some("*Model_Space".to_owned());
    }
    let upper = trimmed.to_ascii_uppercase();
    let suffix = upper.strip_prefix("*PAPER_SPACE")?;
    suffix.bytes().all(|c| c.is_ascii_digit()).then(|| format!("*Paper_Space{suffix}"))
}

/// Returns `true` when an entity with finite coordinates represents degenerate conic geometry
/// (zero/negative-radius `CIRCLE`/`ARC`, zero-axis `ELLIPSE`, or an `ARC`/`ELLIPSE` whose
/// start/end parameters yield no sweep) that downstream projection pipelines silently drop.
///
/// The sweep test reuses [`cad_kernel::transform::positive_sweep`], the exact predicate the
/// projection layer (`place_axes`) applies, so this registry cannot drift from what is dropped.
pub fn entity_is_degenerate_dropped(e: &EntityType) -> bool {
    use cad_kernel::transform::positive_sweep;
    match e {
        EntityType::Circle(c) => c.radius <= 0.0,
        EntityType::Arc(a) => a.radius <= 0.0 || positive_sweep(a.start_angle, a.end_angle).is_none(),
        EntityType::Ellipse(el) => {
            if el.minor_axis_ratio <= 0.0
                || positive_sweep(el.start_parameter, el.end_parameter).is_none()
            {
                return true;
            }
            let maj_len = el
                .major_axis
                .x
                .hypot(el.major_axis.y)
                .hypot(el.major_axis.z);
            let n_len = el.normal.x.hypot(el.normal.y).hypot(el.normal.z);
            if maj_len <= 0.0 || n_len <= 0.0 {
                return true;
            }
            let cx = el.normal.y * el.major_axis.z - el.normal.z * el.major_axis.y;
            let cy = el.normal.z * el.major_axis.x - el.normal.x * el.major_axis.z;
            let cz = el.normal.x * el.major_axis.y - el.normal.y * el.major_axis.x;
            cx.hypot(cy).hypot(cz) <= 0.0
        }
        _ => false,
    }
}

/// Resolve R14/legacy dynamic-block `BLOCK_RECORD` owner indirection (`*U` carrying
/// `1001 ACDBDYNAMICBLOCKTRUENAME2 / 1000 *MODEL_SPACE` or `*PAPER_SPACE*`) so entities whose
/// `330` owner handle targets the indirect record are losslessly attached to their layout space.
/// Returns the count of entities that still failed to resolve into a valid space/block record.
fn reconcile_block_record_owners(
    doc: &mut CadDocument,
    dxf_preflight: Option<&DxfPreflightInfo>,
) -> usize {
    let mut raw_true_names: HashMap<Handle, String> = HashMap::new();
    if let Some(pf) = dxf_preflight {
        for (&h, name) in &pf.dynamic_block_true_names {
            if h != 0 {
                raw_true_names.insert(Handle::new(h), name.clone());
            }
        }
    }
    for (&h, xdata) in &doc.object_xdata {
        if !h.is_null() {
            if let Some(tname) = extract_dynamic_block_true_name(xdata) {
                raw_true_names.entry(h).or_insert(tname);
            }
        }
    }
    for br in doc.block_records.iter() {
        if !br.handle.is_null() && !br.block_entity_handle.is_null() {
            if let Some(EntityType::Block(blk)) = doc.get_entity(br.block_entity_handle) {
                if let Some(tname) = extract_dynamic_block_true_name(&blk.common.extended_data) {
                    raw_true_names.entry(br.handle).or_insert(tname);
                }
            }
        }
    }

    let mut indir_map: HashMap<Handle, String> = HashMap::new();
    for (src_h, raw_name) in raw_true_names {
        // An effective dynamic block name describes the authoring definition.
        // Moving an anonymous instance's members there empties live INSERTs.
        let Some(canon) = dynamic_space_name(&raw_name) else {
            continue;
        };
        if let Some(existing) = doc.block_records.get(&canon) {
            indir_map.insert(src_h, existing.name.clone());
        } else {
            let new_h = doc.allocate_handle();
            let mut br = acadrust::tables::BlockRecord::new(canon.clone());
            br.handle = new_h;
            if let Err(err) = doc.block_records.add(br) {
                crate::cad_trace!("doc_loader.block_record_add_failed", "block" => &canon, "error" => format!("{err}"));
            }
            indir_map.insert(src_h, canon);
        }
    }

    if !indir_map.is_empty() {
        let mut reroute: HashMap<Handle, String> = HashMap::new();
        if let Some(pf) = dxf_preflight {
            for &(eh, oh) in &pf.entities_section_owners {
                let ent_h = Handle::new(eh);
                let own_h = Handle::new(oh);
                if let Some(target_name) = indir_map.get(&own_h) {
                    if let Some(e) = doc.get_entity(ent_h) {
                        if !matches!(
                            e,
                            EntityType::AttributeEntity(_)
                                | EntityType::Block(_)
                                | EntityType::BlockEnd(_)
                        ) {
                            reroute.insert(ent_h, target_name.clone());
                        }
                    }
                }
            }
        }
        for e in doc.entities() {
            if matches!(
                e,
                EntityType::AttributeEntity(_) | EntityType::Block(_) | EntityType::BlockEnd(_)
            ) {
                continue;
            }
            let eh = e.common().handle;
            let oh = e.common().owner_handle;
            if !eh.is_null() {
                if let Some(target_name) = indir_map.get(&oh) {
                    reroute
                        .entry(eh)
                        .or_insert_with(|| target_name.clone());
                }
            }
        }
        for br in doc.block_records.iter() {
            if let Some(target_name) = indir_map.get(&br.handle) {
                if !br.name.eq_ignore_ascii_case(target_name) {
                    for &eh in &br.entity_handles {
                        reroute
                            .entry(eh)
                            .or_insert_with(|| target_name.clone());
                    }
                }
            }
        }

        if !reroute.is_empty() {
            let ordered_entities: Vec<(Handle, String)> = doc
                .entities()
                .filter_map(|e| {
                    let eh = e.common().handle;
                    reroute.get(&eh).map(|t| (eh, t.clone()))
                })
                .collect();

            for br in doc.block_records.iter_mut() {
                let br_name = br.name.clone();
                br.entity_handles.retain(|eh| {
                    reroute
                        .get(eh)
                        .is_none_or(|target| br_name.eq_ignore_ascii_case(target))
                });
            }

            let mut target_handles: HashMap<String, Handle> = HashMap::new();
            for (eh, target_name) in ordered_entities {
                let target_br_h = if let Some(br) = doc.block_records.get_mut(&target_name) {
                    if !br.entity_handles.contains(&eh) {
                        br.entity_handles.push(eh);
                    }
                    target_handles.insert(target_name.to_ascii_lowercase(), br.handle);
                    Some(br.handle)
                } else {
                    None
                };
                if let Some(th) = target_br_h {
                    let needs_owner_fix = doc
                        .get_entity(eh)
                        .is_some_and(|e| e.common().owner_handle != th);
                    if needs_owner_fix {
                        if let Some(ent_mut) = doc.get_entity_mut(eh) {
                            ent_mut.common_mut().owner_handle = th;
                        }
                    }
                }
            }
        }

        // Rewire any Layout object whose `block_record` still points to an indirect `*U` handle.
        let mut layout_updates: Vec<(Handle, String)> = Vec::new();
        for (&lh, obj) in &doc.objects {
            if let ObjectType::Layout(layout) = obj {
                if let Some(target_name) = indir_map.get(&layout.block_record) {
                    layout_updates.push((lh, target_name.clone()));
                }
            }
        }
        for (lh, target_name) in layout_updates {
            let target_br_h = doc.block_records.get(&target_name).map(|br| br.handle);
            if let Some(th) = target_br_h {
                if th != doc.objects.get(&lh).and_then(|o| match o {
                    ObjectType::Layout(l) => Some(l.block_record),
                    _ => None,
                }).unwrap_or(Handle::NULL)
                {
                    if let Some(ObjectType::Layout(layout)) = doc.objects.get_mut(&lh) {
                        layout.block_record = th;
                    }
                    if let Some(br) = doc.block_records.get_mut(&target_name) {
                        if br.layout.is_null() {
                            br.layout = lh;
                        }
                    }
                }
            }
        }
    }

    // Count top-level drawable entities that remain unattached to any BlockRecord, or DXF
    // ENTITIES-section space entities trapped inside a non-space anonymous/unresolved BlockRecord.
    let mut owned_in_any_br: HashSet<Handle> = HashSet::new();
    let mut owned_in_space_br: HashSet<Handle> = HashSet::new();
    for br in doc.block_records.iter() {
        let is_space = dynamic_space_name(&br.name).is_some();
        for &eh in &br.entity_handles {
            owned_in_any_br.insert(eh);
            if is_space {
                owned_in_space_br.insert(eh);
            }
        }
    }
    let mut unresolved_handles: HashSet<Handle> = HashSet::new();
    for e in doc.entities() {
        if matches!(
            e,
            EntityType::AttributeEntity(_) | EntityType::Block(_) | EntityType::BlockEnd(_)
        ) {
            continue;
        }
        let eh = e.common().handle;
        if !eh.is_null() && !owned_in_any_br.contains(&eh) {
            unresolved_handles.insert(eh);
        }
    }
    if let Some(pf) = dxf_preflight {
        for &(eh, _) in &pf.entities_section_owners {
            let h = Handle::new(eh);
            if let Some(e) = doc.get_entity(h) {
                if !matches!(
                    e,
                    EntityType::AttributeEntity(_)
                        | EntityType::Block(_)
                        | EntityType::BlockEnd(_)
                ) && !owned_in_space_br.contains(&h)
                {
                    unresolved_handles.insert(h);
                }
            }
        }
    }
    unresolved_handles.len()
}

pub fn load_cad_doc(path: &Path) -> Result<(CadDocument, ProbeInfo), String> {
    load_cad_doc_typed(path).map_err(String::from)
}

/// Controls whether PDF ingestion decodes only the requested page on demand or streams all pages
/// in parallel `rayon` batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PdfLoadScope {
    /// Decode only the single 0-based page index while still indexing the full page directory.
    SinglePage(usize),
    /// Decode all pages in streaming `rayon` parallel batches governed by repository budgets.
    AllPages,
}

impl PdfLoadScope {
    /// Resolve a CLI/MCP `--layout` argument into the minimal PDF decoding scope.
    pub fn from_layout_arg(layout: &str) -> Self {
        let trimmed = layout.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("auto")
            || trimmed.eq_ignore_ascii_case("model")
        {
            return Self::SinglePage(0);
        }
        if trimmed.eq_ignore_ascii_case("all") || trimmed == "*" {
            return Self::AllPages;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("page") {
            let digits = rest.trim_start_matches([' ', '_', '-']);
            if let Ok(n) = digits.parse::<usize>() {
                if n >= 1 {
                    return Self::SinglePage(n - 1);
                }
            }
        } else if let Ok(n) = lower.parse::<usize>() {
            if n >= 1 {
                return Self::SinglePage(n - 1);
            }
        }
        Self::SinglePage(0)
    }
}

/// Structured outcome from vector PDF ingestion (populated by `maiyulao-cad::pdf_ingest` hook).
#[derive(Debug)]
pub struct PdfIngestOutcome {
    pub doc: CadDocument,
    pub pdf_version: Option<String>,
    pub page_count: usize,
    pub vector_entities: usize,
    pub text_entities: usize,
    pub raster_images: usize,
    pub raster_coverage_ratio: f64,
    pub has_raster_underlay: bool,
    pub is_raster_only: bool,
    pub stroked_text_suspected: bool,
    pub layout_scales: Arc<[crate::scale_consensus::PdfScaleResolution]>,
    pub scale_ratio: Option<f64>,
    pub scale_source: &'static str,
    pub is_nts: bool,
    pub truncated_pages: bool,
    pub truncated_entities: bool,
}

pub type PdfIngestHook = fn(&Path, PdfLoadScope) -> Result<PdfIngestOutcome, CadError>;
static PDF_INGEST_HOOK: OnceLock<PdfIngestHook> = OnceLock::new();

/// Register the process-global vector PDF ingestion implementation (`hayro-interpret` backend).
pub fn register_pdf_ingest_hook(hook: PdfIngestHook) {
    let _ = PDF_INGEST_HOOK.set(hook);
}

pub fn load_cad_doc_typed_with_pdf_scope(
    path: &Path,
    pdf_scope: PdfLoadScope,
) -> Result<(CadDocument, ProbeInfo), CadError> {
    let is_pdf = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    if is_pdf {
        return load_pdf_cad_doc_typed(path, pdf_scope);
    }
    load_cad_doc_typed(path)
}

fn load_pdf_cad_doc_typed(
    path: &Path,
    pdf_scope: PdfLoadScope,
) -> Result<(CadDocument, ProbeInfo), CadError> {
    if !path.exists() {
        return Err(CadError::file_not_found(path.display().to_string()));
    }
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return Err(CadError::empty_drawing(path.display().to_string()));
    }
    if size > 256 * 1024 * 1024 {
        return Err(CadError::resource_memory_limit(format!(
            "PDF {} is {size} bytes, exceeding MAX_PDF_INGEST_BYTES (268435456)",
            path.display()
        )));
    }
    let _reading = crate::memory_budget::reading_pdf(size)?;
    ensure_domain_hooks_bootstrapped();
    let Some(&hook) = PDF_INGEST_HOOK.get() else {
        return Err(CadError::dwg_read_error(
            "PDF ingestion hook is not registered".to_string(),
        ));
    };
    let res = panic::catch_unwind(AssertUnwindSafe(|| hook(path, pdf_scope)));
    let outcome = match res {
        Err(p) => {
            let msg = if let Some(s) = p.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = p.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            return Err(CadError::dwg_read_error(format!(
                "internal panic while parsing {}: {}",
                path.display(),
                msg
            )));
        }
        Ok(Err(e)) => return Err(e),
        Ok(Ok(o)) => o,
    };
    let doc = outcome.doc;
    let mut invalid_entities = 0usize;
    let mut invalid_entity_samples = Vec::new();
    let mut degenerate_entities_dropped = 0usize;
    let mut degenerate_entity_samples = Vec::new();
    for e in doc.entities() {
        if entity_has_invalid_coords(e) {
            invalid_entities += 1;
            if invalid_entity_samples.len() < 16 {
                invalid_entity_samples.push(format!("{:X}:{}", e.common().handle.value(), dxftype_name(e)));
            }
        } else if entity_is_degenerate_dropped(e) {
            degenerate_entities_dropped += 1;
            if degenerate_entity_samples.len() < 16 {
                degenerate_entity_samples.push(format!("{:X}:{}", e.common().handle.value(), dxftype_name(e)));
            }
        }
    }
    let mut probe = ProbeInfo {
        version_code: outcome.pdf_version,
        file_size_bytes: size,
        invalid_entities,
        invalid_entity_samples,
        pdf_page_count: outcome.page_count,
        pdf_raster_images: outcome.raster_images,
        pdf_raster_coverage_ratio: outcome.raster_coverage_ratio,
        pdf_has_raster_underlay: outcome.has_raster_underlay,
        pdf_is_raster_only: outcome.is_raster_only,
        pdf_stroked_text_suspected: outcome.stroked_text_suspected,
        pdf_layout_scales: outcome.layout_scales,
        pdf_scale_ratio: outcome.scale_ratio,
        pdf_scale_source: Some(outcome.scale_source),
        pdf_is_nts: outcome.is_nts,
        pdf_truncated_pages: outcome.truncated_pages,
        pdf_truncated_entities: outcome.truncated_entities,
        ..Default::default()
    };
    probe.attach_extra(ProbeExtra {
        degenerate_entities_dropped,
        degenerate_entity_samples,
        unresolved_block_records: 0,
    });
    if size >= TRIM_EVICT_THRESHOLD_BYTES as u64 {
        crate::maybe_trim_heap(60_000);
    }
    Ok((doc, probe))
}

pub fn load_cad_doc_typed(path: &Path) -> Result<(CadDocument, ProbeInfo), CadError> {
    if !path.exists() {
        return Err(CadError::file_not_found(path.display().to_string()));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "pdf" {
        return load_pdf_cad_doc_typed(path, PdfLoadScope::AllPages);
    }
    let (ver, mut header, size, dwg_magic_ok) = scan_file_header(path);
    let header_markers = scan_header_markers_via_hook(&header);
    if size == 0 {
        return Err(CadError::empty_drawing(path.display().to_string()));
    }

    if ext == "dwg" && !dwg_magic_ok {
        return Err(CadError::dwg_read_error(
            "unrecognized or encrypted DWG header (expected AC10xx signature)",
        ));
    }

    let dxf_preflight = if ext == "dxf" {
        Some(scan_dxf_preflight(path)?)
    } else {
        None
    };
    let dxf_has_geodata_marker = dxf_preflight
        .as_ref()
        .is_some_and(|pf| pf.saw_geodata);

    let _reading = crate::memory_budget::reading(size, ext == "dwg")?;
    let mut preserved_auxiliary_records = None;
    let res = panic::catch_unwind(AssertUnwindSafe(|| -> Result<(CadDocument, usize, usize, usize), CadError> {
        if ext == "dwg" {
            let max_dwg_bytes =
                cad_runtime::runtime_config::RuntimeConfig::from_env().max_dwg_decompressed_bytes();
            let opts = acadrust::io::dwg::DwgReadOptions::failsafe()
                .with_max_decompressed_bytes(max_dwg_bytes);
            let mut r = DwgReader::from_file_with_options(path, opts)
                .map_err(|e| CadError::from_message(&format!("{e}")))?;
            let out = r
                .read_with_stats()
                .map_err(|e| CadError::from_message(&format!("{e}")))?;
            if out.stats.skipped_source_records > 0 || out.stats.recovered_errors > 0 {
                // Route damaged DWGs through `acadrust::io::recover::RecoverOutcome` so native
                // conservative database repair fixes broken handles, owners, and tables.
                let rec = acadrust::RecoverOutcome::from_read_outcome(out)
                    .map_err(|e| CadError::dwg_recovery_failed(format!("{e}")))?;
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
                .map_err(|e| CadError::from_message(&format!("{e}")))?
                .with_configuration(DxfReaderConfiguration {
                    failsafe: true,
                    ..Default::default()
                });
            let out = r
                .read_with_stats()
                .map_err(|e| CadError::from_message(&format!("{e}")))?;
            if out.stats.skipped_source_records > 0 || out.stats.recovered_errors > 0 {
                if let Ok(rec) = acadrust::RecoverOutcome::from_read_outcome(out) {
                    return Ok((
                        rec.document,
                        rec.stats.skipped_source_records,
                        rec.stats.recovered_errors.saturating_add(rec.repair.actions.len()),
                        rec.stats.diagnostics.len(),
                    ));
                }
                return Err(CadError::dxf_recovery_failed(
                    "no usable drawing data after recovery",
                ));
            }
            Ok((
                out.document,
                out.stats.skipped_source_records,
                out.stats.recovered_errors,
                out.stats.diagnostics.len(),
            ))
        } else {
            Err(CadError::unsupported_format(format!(
                "Unsupported extension: .{ext}"
            )))
        }
    }));

    match res {
        Err(_) => Err(CadError::upstream_panic(
            "acadrust panicked while reading CAD file",
        )),
        Ok(Err(e)) => Err(e),
        Ok(Ok((mut doc, skipped, recovered, diag_count))) => {
            let unresolved_block_records =
                reconcile_block_record_owners(&mut doc, dxf_preflight.as_ref());
            let mut markers = header_markers;
            // A class directory is not an active custom entity. Discard its zero-instance
            // name fields from signature evidence only after a complete, unambiguous ASCII
            // DXF read. In particular, keep the hint for legacy proxies whose subclass
            // may only be known through the class table, and preserve binary scanning.
            if let Some(pf) = dxf_preflight.as_ref().filter(|pf| {
                !markers.is_empty() && !pf.unused_class_name_spans.is_empty()
            }) {
                if skipped == 0
                    && recovered == 0
                    && diag_count == 0
                    && !doc.entities().any(|e| {
                        matches!(e, EntityType::Unknown(_) | EntityType::Extended(_))
                    })
                    && !doc.objects.values().any(|obj| {
                        obj.toolset_record().is_some()
                            || matches!(
                                obj,
                                ObjectType::ProxyObject(_)
                                    | ObjectType::Unknown { .. }
                                    | ObjectType::ClassObject(_)
                            )
                    })
                {
                    for range in &pf.unused_class_name_spans {
                        if let Some(value) = header.get_mut(range.clone()) {
                            value.fill(b' ');
                        }
                    }
                    markers = scan_header_markers_via_hook(&header);
                }
            }
            let mut tz = !markers.is_empty();
            let mut seen_markers: HashSet<String> = markers.iter().cloned().collect();
            let mut unknown_entities = 0usize;
            let mut extended_entities = 0usize;
            let mut invalid_entities = 0usize;
            let mut invalid_entity_samples: Vec<String> = Vec::new();
            let mut degenerate_entities_dropped = 0usize;
            let mut degenerate_entity_samples: Vec<String> = Vec::new();
            crate::cad_trace!(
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
                } else if entity_is_degenerate_dropped(e) {
                    degenerate_entities_dropped += 1;
                    if degenerate_entity_samples.len() < 16 {
                        degenerate_entity_samples.push(format!(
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
                            return Err(CadError::resource_limit("table exceeds cell budget"));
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
            let (est, _non_pageable_model_expanded, minsert_clamped_count, amp_est) =
                estimate_expanded_entities_breakdown(&doc);
            check_expansion_budget_with_amplification(est, amp_est, Some(size))?;
            let mut probe = ProbeInfo {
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
                ..Default::default()
            };
            probe.attach_extra(ProbeExtra {
                degenerate_entities_dropped,
                degenerate_entity_samples,
                unresolved_block_records,
            });
            check_ole_budget_typed(&doc)?;
            if size >= TRIM_EVICT_THRESHOLD_BYTES as u64 {
                crate::maybe_trim_heap(60_000);
            }
            Ok((doc, probe))
        }
    }
}

// ---------------------------------------------------------------------------
// Thread-safe 8-slot + byte-budgeted LRU CadDocument cache (keyed by path + mtime + size)
// ---------------------------------------------------------------------------
pub const TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct CachedCadDoc {
    pub doc: Arc<CadDocument>,
    pub probe: ProbeInfo,
    pub decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    pub layer_states: Arc<HashMap<String, LayerState>>,
    pub _mem_lease: Arc<crate::memory_budget::Lease>,
}

impl CachedCadDoc {
    /// Shared case-insensitive layer-state table built once per loaded document.
    #[inline]
    pub fn layer_states(&self) -> &HashMap<String, LayerState> {
        self.layer_states.as_ref()
    }
}

/// Document cache budget in bytes: `MAIYULAO_DOC_CACHE_MB` / `CADPEEK_DOC_CACHE_MB` (default 192).
pub fn doc_cache_budget_bytes() -> usize {
    cad_runtime::runtime_config::RuntimeConfig::from_env().doc_cache_bytes()
}

/// Structural resident-memory estimate for a loaded `CadDocument`.
/// Accounts for tables, entities, text/attribute strings, dense hatches, polyline vertices,
/// proxy/raw payloads, objects, and handle/stream indices without inflating large low-density DWGs by 20x.
pub fn estimate_doc_bytes_for_doc(file_size_bytes: u64, doc: &CadDocument) -> usize {
    estimate_doc_bytes_inner(file_size_bytes, doc, false)
}

pub fn estimate_doc_bytes_for_probe(probe: &ProbeInfo, doc: &CadDocument) -> usize {
    estimate_doc_bytes_inner(probe.file_size_bytes, doc, probe.pdf_page_count > 0)
}

fn estimate_doc_bytes_inner(file_size_bytes: u64, doc: &CadDocument, is_pdf: bool) -> usize {
    let is_dwg = doc.dwg_source_version.is_some();
    // PDF files are zero-copy mmap'd and decoded per-page on demand: the on-disk file size
    // (e.g. 234 MiB of embedded scan images) is not resident in `CadDocument`, so use pure
    // structural accounting with a lightweight 1 MiB floor.
    let by_file_floor = if is_pdf {
        1024 * 1024
    } else {
        usize::try_from(file_size_bytes)
            .unwrap_or(usize::MAX)
            .saturating_mul(if is_dwg { 3 } else { 2 })
    };
    let mut structural = doc
        .entities()
        .count()
        .saturating_mul(std::mem::size_of::<EntityType>() + 192)
        .saturating_add(doc.objects.len().saturating_mul(768))
        .saturating_add(doc.object_xdata.len().saturating_mul(160))
        .saturating_add(doc.block_records.len().saturating_mul(256))
        .saturating_add(doc.layers.len().saturating_mul(256))
        .saturating_add(doc.text_styles.len().saturating_mul(128))
        .saturating_add(doc.dim_styles.len().saturating_mul(256))
        .saturating_add(doc.line_types.len().saturating_mul(128));
    for e in doc.entities() {
        structural = structural.saturating_add(e.common().layer.capacity());
        if let Some(ref gd) = e.common().graphic_data {
            structural = structural.saturating_add(gd.len());
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            structural = structural
                .saturating_add(ins.block_name.capacity())
                .saturating_add(ins.attributes.len().saturating_mul(320));
            continue;
        }
        match e {
            EntityType::Hatch(h) => {
                structural = structural.saturating_add(h.paths.len().saturating_mul(256));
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
                        .saturating_add(sp.knots.len())
                        .saturating_mul(32),
                );
            }
            EntityType::Text(t) => {
                structural = structural.saturating_add(t.value.capacity());
            }
            EntityType::MText(m) => {
                structural = structural.saturating_add(m.value.capacity());
            }
            EntityType::Unknown(u) => {
                structural = structural.saturating_add(u.raw_dwg_data.as_ref().map_or(0, Vec::len));
            }
            EntityType::Extended(ex) => {
                if let Some((_, a)) = ex.data.toolset_record() {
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
            other => {
                if let Some((_, a)) = other.toolset_record() {
                    structural =
                        structural.saturating_add(a.raw_dwg_data.as_ref().map_or(0, Vec::len));
                }
            }
        }
    }
    by_file_floor.max(structural)
}

use crate::cache_version::{FileVersion, KeyLocks, MAX_LOAD_ATTEMPTS};

pub struct DocCacheEntry {
    pub canon_path: String,
    pub raw_path: String,
    pub version: FileVersion,
    pub pdf_scope: PdfLoadScope,
    pub est_bytes: usize,
    pub cached: Arc<CachedCadDoc>,
}

struct WeakDocSlot {
    canon_path: String,
    raw_path: String,
    version: FileVersion,
    pdf_scope: PdfLoadScope,
    weak: std::sync::Weak<CachedCadDoc>,
}

#[derive(Default)]
pub struct DocLruCache {
    strong: crate::cache_version::BudgetCache<DocCacheEntry>,
    live: Vec<WeakDocSlot>,
}

impl std::ops::Deref for DocLruCache {
    type Target = crate::cache_version::BudgetCache<DocCacheEntry>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.strong
    }
}

impl std::ops::DerefMut for DocLruCache {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.strong
    }
}

impl crate::cache_version::CacheEntry for DocCacheEntry {
    fn conflicts(&self, other: &Self) -> bool {
        let same_file = self.canon_path == other.canon_path || self.raw_path == other.raw_path;
        if !same_file {
            return false;
        }
        self.pdf_scope == other.pdf_scope
            || other.pdf_scope == PdfLoadScope::AllPages
    }

    fn estimated_bytes(&self) -> usize {
        self.est_bytes
    }
}

impl DocLruCache {
    pub fn new() -> Self {
        Self {
            strong: crate::cache_version::BudgetCache::new(),
            live: Vec::new(),
        }
    }

    fn prune_live(&mut self) {
        self.live.retain(|s| s.weak.strong_count() > 0);
    }

    pub fn known_version(&mut self, raw_path: &str, canon_path: &str) -> Option<FileVersion> {
        if let Some(v) = self
            .strong
            .entries
            .iter()
            .find(|e| e.canon_path == canon_path && e.raw_path == raw_path)
            .map(|e| e.version)
        {
            return Some(v);
        }
        self.prune_live();
        self.live
            .iter()
            .rev()
            .find(|s| s.canon_path == canon_path && s.raw_path == raw_path)
            .map(|s| s.version)
    }

    pub fn record_live(&mut self, entry: &DocCacheEntry) {
        self.prune_live();
        self.live.retain(|s| {
            let same_file = s.canon_path == entry.canon_path || s.raw_path == entry.raw_path;
            !(same_file && (s.pdf_scope == entry.pdf_scope || entry.pdf_scope == PdfLoadScope::AllPages))
        });
        self.live.push(WeakDocSlot {
            canon_path: entry.canon_path.clone(),
            raw_path: entry.raw_path.clone(),
            version: entry.version,
            pdf_scope: entry.pdf_scope,
            weak: Arc::downgrade(&entry.cached),
        });
    }

    pub fn insert_doc(&mut self, entry: DocCacheEntry, budget: usize) -> Vec<DocCacheEntry> {
        if budget > 0 {
            self.record_live(&entry);
        } else {
            self.live.clear();
        }
        self.strong.insert_with_budget(entry, budget)
    }

    pub fn get_matching(
        &mut self,
        raw_path: &str,
        canon_path: &str,
        version: FileVersion,
        pdf_scope: PdfLoadScope,
    ) -> Option<Arc<CachedCadDoc>> {
        // Decode context can depend on the directory used to open a symlink.
        if let Some(entry) = self.strong.promote(|e| {
            e.canon_path == canon_path
                && e.raw_path == raw_path
                && e.version.same_content(version)
                && (e.pdf_scope == pdf_scope || e.pdf_scope == PdfLoadScope::AllPages)
        }) {
            entry.version = version;
            return Some(Arc::clone(&entry.cached));
        }
        self.prune_live();
        let slot = self.live.iter_mut().rev().find(|s| {
            s.canon_path == canon_path
                && s.raw_path == raw_path
                && s.version.same_content(version)
                && (s.pdf_scope == pdf_scope || s.pdf_scope == PdfLoadScope::AllPages)
        })?;
        let hit = slot.weak.upgrade()?;
        slot.version = version;
        Some(hit)
    }
}

pub static CORE_DOC_CACHE: OnceLock<Mutex<DocLruCache>> = OnceLock::new();

static DOC_INFLIGHT_LOCKS: KeyLocks = KeyLocks::new();

fn lock_doc_cache(m: &Mutex<DocLruCache>) -> std::sync::MutexGuard<'_, DocLruCache> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(any(test, feature = "test-probes"))]
pub fn doc_cache_contains_path_for_test(path_str: &str) -> bool {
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

/// Pressure-triggered eviction: drop idle strong cache entries while preserving live `Weak`
/// handles so concurrent requests continue sharing already-allocated oversized documents.
pub fn evict_idle_cad_doc_cache() {
    let evicted = CORE_DOC_CACHE
        .get()
        .map(|m| {
            let mut lru = lock_doc_cache(m);
            lru.prune_live();
            lru.strong.evict_idle()
        })
        .unwrap_or_default();
    trim_evicted_doc_entries(evicted);
}

pub fn clear_cad_doc_cache() {
    let evicted = CORE_DOC_CACHE
        .get()
        .map(|m| {
            let mut lru = lock_doc_cache(m);
            lru.live.clear();
            lru.strong.clear()
        })
        .unwrap_or_default();
    trim_evicted_doc_entries(evicted);
}

pub fn load_cad_doc_cached_with_hit(path_str: &str) -> Result<(Arc<CachedCadDoc>, bool), String> {
    load_versioned_doc(path_str, None)
        .map(|(doc, hit, _)| (doc, hit))
        .map_err(String::from)
}

struct RequestSnapshot {
    path: String,
    pdf_scope: PdfLoadScope,
    loaded: Option<(Arc<CachedCadDoc>, FileVersion)>,
    /// Host version given by a caller that parses the drawing itself, bypassing the cache.
    version: Option<FileVersion>,
    identity: Option<RequestIdentity>,
    inspect_cache: HashMap<(String, bool, bool), Arc<dyn std::any::Any + Send + Sync>>,
    scene_cache: HashMap<(String, bool), Arc<scene_ir::NormalizedScene>>,
    /// Per-layout unrotated (`ucs_deg == 0`) in-memory scenes for the loaded host document,
    /// kept separate from `scene_cache` so `parent_path = None` builds never poison callers of
    /// `request_cached_scene` expecting XREF-tracked scenes.
    doc_scene_cache: HashMap<String, Arc<scene_ir::NormalizedScene>>,
}

struct RequestIdentity {
    doc_id: Box<str>,
    legacy_v1: Option<Box<str>>,
    /// XREF children seen by the first `derive_request_identity` of the request.
    children: Option<crate::fidelity_ext::XrefChildSnapshot>,
}

type DocSceneScopeEntry = (usize, HashMap<String, Arc<scene_ir::NormalizedScene>>);

static REQUEST_SNAPSHOT: cad_kernel::request_ctx::ScopedThreadSlot<RequestSnapshot> =
    cad_kernel::request_ctx::ScopedThreadSlot::new();
static ACTIVE_DOC_SCENES: cad_kernel::request_ctx::ScopedThreadSlot<DocSceneScopeEntry> =
    cad_kernel::request_ctx::ScopedThreadSlot::new();

/// Reuse one host document during synchronous layout selection, query, measurement and
/// result enrichment. XREFs and other requests retain normal LRU semantics.
pub fn with_request_snapshot<T>(path: &str, run: impl FnOnce() -> T) -> T {
    with_request_scope(path, None, PdfLoadScope::SinglePage(0), run)
}

/// Layout-aware variant of [`with_request_snapshot`] so multi-page PDF inputs decode only the
/// requested page on demand (`SinglePage`) or stream all pages in parallel (`--layout all`).
pub fn with_request_layout_snapshot<T>(path: &str, layout: &str, run: impl FnOnce() -> T) -> T {
    with_request_scope(
        path,
        None,
        PdfLoadScope::from_layout_arg(layout),
        run,
    )
}

/// Request scope for a drawing the caller parsed itself without the document cache:
/// `version` is the host version read before and re-checked after that parse.
pub fn with_request_version<T>(path: &str, version: FileVersion, run: impl FnOnce() -> T) -> T {
    with_request_scope(path, Some(version), PdfLoadScope::SinglePage(0), run)
}

fn with_request_scope<T>(
    path: &str,
    version: Option<FileVersion>,
    pdf_scope: PdfLoadScope,
    run: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<RequestSnapshot>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = REQUEST_SNAPSHOT.replace(self.0.take());
        }
    }
    let _restore = Restore(REQUEST_SNAPSHOT.replace(Some(RequestSnapshot {
        path: path.to_owned(),
        pdf_scope,
        loaded: None,
        version,
        identity: None,
        inspect_cache: HashMap::new(),
        scene_cache: HashMap::new(),
        doc_scene_cache: HashMap::new(),
    })));
    run()
}

/// Scope an in-memory per-layout unrotated `NormalizedScene` cache to the live borrow of `doc`.
/// Ensures `inspect_with_rows` builds at most one unrotated `NormalizedScene` per layout even
/// outside `with_request_snapshot` (e.g. `with_request_version` or standalone unit tests).
/// ACIS expansions of `doc` are shared for the same time ([`crate::explode::expand_shared`]).
pub fn with_doc_scene_scope<T>(doc: &CadDocument, run: impl FnOnce() -> T) -> T {
    let doc_ptr = std::ptr::from_ref(doc) as usize;
    let already_active = ACTIVE_DOC_SCENES
        .with(|slot| slot.is_some_and(|(p, _)| *p == doc_ptr));
    if already_active {
        return run();
    }
    struct Restore(Option<DocSceneScopeEntry>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = ACTIVE_DOC_SCENES.replace(self.0.take());
        }
    }
    let _restore = Restore(ACTIVE_DOC_SCENES.replace(Some((doc_ptr, HashMap::new()))));
    crate::explode::with_shared_expansions(doc, run)
}

/// Record the document identity derived for `path_str` in the current request. The slot
/// matches the caller's original path string exactly, like `load_versioned_doc`. Outside a
/// request, for another path string, or for the value already recorded this is a no-op;
/// a different value means the drawing changed mid-request.
pub fn record_request_identity(
    path_str: &str,
    doc_id: &str,
    legacy_v1: Option<&str>,
) -> Result<(), CadError> {
    REQUEST_SNAPSHOT.with_mut(|slot| {
        let Some(snapshot) = slot.filter(|s| s.path == path_str) else {
            return Ok(());
        };
        match &snapshot.identity {
            Some(known) if &*known.doc_id != doc_id => {
                Err(CadError::input_changed("drawing changed during request"))
            }
            Some(_) => Ok(()),
            None => {
                snapshot.identity = Some(RequestIdentity {
                    doc_id: doc_id.into(),
                    legacy_v1: legacy_v1.map(Into::into),
                    children: None,
                });
                Ok(())
            }
        }
    })
}

/// The `(doc_id, legacy_v1)` recorded for `path_str` in the current request, if any.
pub fn request_identity(path_str: &str) -> Option<(String, Option<String>)> {
    REQUEST_SNAPSHOT.with(|slot| {
        let identity = slot.filter(|s| s.path == path_str)?.identity.as_ref()?;
        Some((identity.doc_id.to_string(), identity.legacy_v1.as_deref().map(str::to_owned)))
    })
}

/// The `doc_id` recorded for `path_str` in the current request, if any.
pub fn request_doc_id(path_str: &str) -> Option<String> {
    request_identity(path_str).map(|(doc_id, _)| doc_id)
}

/// `(doc_id, legacy_v1)` for `path_str`, preferring the identity already recorded in the
/// current request; only an empty slot derives it from `deps` (once) and records it.
/// The XREF children of the first derivation are kept with the identity; a later call
/// whose `deps` saw different children means an XREF changed mid-request (`InputChanged`).
pub fn derive_request_identity(
    path_str: &str,
    host: FileVersion,
    deps: &crate::fidelity_ext::XrefDependencies,
    policy: &crate::fidelity_ext::XrefSandboxPolicy,
    host_path: &Path,
) -> Result<(String, Option<String>), String> {
    let children = deps.child_snapshot();
    if let Some(recorded) = recorded_identity_with_children(path_str, &children)? {
        return Ok(recorded);
    }
    let (doc_id, legacy) = deps.identity(host, policy, host_path);
    record_request_identity(path_str, &doc_id, legacy.as_deref())?;
    recorded_identity_with_children(path_str, &children)?;
    Ok((doc_id, legacy))
}

/// The identity recorded for `path_str` in the current request, checked against the XREF
/// `children` seen now: the first children seen become the baseline, a difference later is
/// `InputChanged`. `None` outside a request or before an identity is recorded.
fn recorded_identity_with_children(
    path_str: &str,
    children: &crate::fidelity_ext::XrefChildSnapshot,
) -> Result<Option<(String, Option<String>)>, CadError> {
    REQUEST_SNAPSHOT.with_mut(|slot| {
        let Some(identity) = slot
            .filter(|s| s.path == path_str)
            .and_then(|s| s.identity.as_mut())
        else {
            return Ok(None);
        };
        if *identity.children.get_or_insert_with(|| children.clone()) != *children {
            return Err(CadError::input_changed("attached XREF changed during request"));
        }
        Ok(Some((identity.doc_id.to_string(), identity.legacy_v1.as_deref().map(str::to_owned))))
    })
}

/// The host `CachedCadDoc` already loaded and version-verified in the current
/// `with_request_snapshot` scope, borrowed without re-hashing the file on disk.
pub fn request_loaded_doc(path_str: &str) -> Option<Arc<CachedCadDoc>> {
    REQUEST_SNAPSHOT.with(|slot| {
        slot.filter(|s| s.path == path_str)
            .and_then(|s| s.loaded.as_ref().map(|(doc, _)| Arc::clone(doc)))
    })
}

/// The host version the current request loaded for `path_str` (exact path string match,
/// like `load_versioned_doc`), else the version its scope was opened with by
/// `with_request_version`; `None` outside a request or before the host is loaded.
pub fn request_host_version(path_str: &str) -> Option<FileVersion> {
    REQUEST_SNAPSHOT.with(|slot| {
        let snapshot = slot.filter(|s| s.path == path_str)?;
        snapshot.loaded.as_ref().map(|(_, version)| *version).or(snapshot.version)
    })
}

/// Whether the current request is for `path_str` (exact path string match, like
/// `load_versioned_doc`) and has not recorded its identity yet. Outside a request nothing
/// reads the identity, so callers skip deriving it.
pub fn request_identity_pending(path_str: &str) -> bool {
    REQUEST_SNAPSHOT.with(|slot| {
        slot.is_some_and(|s| s.path == path_str && s.identity.is_none())
    })
}

#[inline]
fn normalize_request_layout_key(layout: &str) -> String {
    let trimmed = layout.trim();
    if trimmed.is_empty() {
        "auto".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Cache key for request-scoped inspect snapshots (`(layout, auto_rotate, include_occluded)`).
#[derive(Clone, Copy)]
pub struct RequestInspectKey<'a> {
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub include_occluded: bool,
}

/// Borrow a request-scoped typed inspect payload already computed for `key` within the active
/// `with_request_snapshot` scope (type-erased so `doc_loader` holds zero dependency on
/// `dimensions_scale::InspectOutput`).
pub fn request_cached_inspect_any<T: Send + Sync + 'static>(
    path_str: &str,
    key: RequestInspectKey<'_>,
) -> Option<Arc<T>> {
    let map_key = (
        normalize_request_layout_key(key.layout),
        key.auto_rotate,
        key.include_occluded,
    );
    REQUEST_SNAPSHOT.with(|slot| {
        slot.filter(|s| s.path == path_str)
            .and_then(|s| s.inspect_cache.get(&map_key))
            .and_then(|entry| Arc::downcast::<T>(Arc::clone(entry)).ok())
    })
}

/// Record a computed typed inspect payload in the active `with_request_snapshot` scope under
/// both the requested layout string and `resolved_layout`, the exact (raw DXF) name of the tab
/// it resolved to. Passing a decoded display name here would let a request for a literal tab
/// reuse the result of another tab that merely decodes to the same text.
pub fn record_request_inspect_any<T: Send + Sync + 'static>(
    path_str: &str,
    key: RequestInspectKey<'_>,
    resolved_layout: &str,
    inspect: &Arc<T>,
) {
    let req_key = (
        normalize_request_layout_key(key.layout),
        key.auto_rotate,
        key.include_occluded,
    );
    let active_key = (
        normalize_request_layout_key(resolved_layout),
        key.auto_rotate,
        key.include_occluded,
    );
    // Same guard as `record_request_scene`: a literal tab named `"auto"`/`""` must not
    // poison the selector `"auto"` (#1551).
    let active_collides = active_key.0 == "auto";
    let erased: Arc<dyn std::any::Any + Send + Sync> =
        Arc::clone(inspect) as Arc<dyn std::any::Any + Send + Sync>;
    REQUEST_SNAPSHOT.with_mut(|slot| {
        if let Some(snapshot) = slot.filter(|s| s.path == path_str) {
            if !(active_collides && req_key.0 == "auto") {
                snapshot.inspect_cache.insert(req_key, Arc::clone(&erased));
            }
            if !active_collides {
                snapshot.inspect_cache.insert(active_key, erased);
            }
        }
    });
}

/// Borrow a request-scoped `NormalizedScene` already built for `(path_str, layout, auto_rotate)`
/// within the active `with_request_snapshot` scope.
pub fn request_cached_scene(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Option<Arc<scene_ir::NormalizedScene>> {
    let key = (normalize_request_layout_key(layout), auto_rotate);
    REQUEST_SNAPSHOT.with(|slot| {
        slot.filter(|s| s.path == path_str)
            .and_then(|s| s.scene_cache.get(&key).map(Arc::clone))
    })
}

/// Record a built `NormalizedScene` in the active `with_request_snapshot` scope under both
/// the requested layout string and its resolved `active_layout` name.
pub fn record_request_scene(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    scene: &Arc<scene_ir::NormalizedScene>,
) {
    let req_key = (normalize_request_layout_key(layout), auto_rotate);
    let active_key = (normalize_request_layout_key(&scene.active_layout), auto_rotate);
    // Avoid poisoning selector `"auto"` with a literal paper tab named `"auto"`/`""` (#1551).
    let active_collides = active_key.0 == "auto";
    REQUEST_SNAPSHOT.with_mut(|slot| {
        if let Some(snapshot) = slot.filter(|s| s.path == path_str) {
            if !(active_collides && req_key.0 == "auto") {
                snapshot.scene_cache.insert(req_key, Arc::clone(scene));
            }
            if !active_collides {
                snapshot.scene_cache.insert(active_key, Arc::clone(scene));
            }
        }
    });
}

/// Record an unrotated (`ucs_deg.abs() <= 1.0`) `NormalizedScene` for `doc` in any matching
/// request snapshot or active [`with_doc_scene_scope`]. Does not overwrite
/// `REQUEST_SNAPSHOT.scene_cache`, keeping XREF-tracked scenes isolated from in-memory builds.
pub fn record_request_doc_scene(
    doc: &CadDocument,
    layout_name: &str,
    scene: &Arc<scene_ir::NormalizedScene>,
) {
    if scene.ucs_deg.abs() > 1.0 {
        return;
    }
    let req_key = normalize_request_layout_key(layout_name);
    let active_key = normalize_request_layout_key(&scene.active_layout);
    let doc_ptr = std::ptr::from_ref(doc) as usize;
    REQUEST_SNAPSHOT.with_mut(|slot| {
        if let Some(snapshot) = slot.filter(|s| {
            s.loaded
                .as_ref()
                .is_some_and(|(loaded, _)| std::ptr::eq(loaded.doc.as_ref(), doc))
        }) {
            snapshot
                .doc_scene_cache
                .insert(req_key.clone(), Arc::clone(scene));
            snapshot
                .doc_scene_cache
                .insert(active_key.clone(), Arc::clone(scene));
        }
    });
    ACTIVE_DOC_SCENES.with_mut(|slot| {
        if let Some((cur_ptr, map)) = slot {
            if *cur_ptr == doc_ptr {
                map.insert(req_key, Arc::clone(scene));
                map.insert(active_key, Arc::clone(scene));
            }
        }
    });
}

/// Borrow or lazily build-and-cache an unrotated (`ucs_deg == 0`) `NormalizedScene` for
/// `(doc, layout_name)`.
///
/// Reuses `REQUEST_SNAPSHOT.scene_cache` (from `request_cached_scene` / `load_scene_snapshot`)
/// first when `doc` matches the request host, then `REQUEST_SNAPSHOT.doc_scene_cache` /
/// [`with_doc_scene_scope`], avoiding duplicate `NormalizedScene` construction across inspect,
/// table/titleblock/angle/border/unit/diagonal-header passes.
pub fn request_or_build_unrotated_scene(
    doc: &CadDocument,
    layout_name: &str,
) -> Result<Arc<scene_ir::NormalizedScene>, String> {
    let key = normalize_request_layout_key(layout_name);
    let doc_ptr = std::ptr::from_ref(doc) as usize;
    if let Some(hit) = REQUEST_SNAPSHOT.with(|slot| {
        let snapshot = slot?;
        let matches_host = snapshot
            .loaded
            .as_ref()
            .is_some_and(|(loaded, _)| std::ptr::eq(loaded.doc.as_ref(), doc));
        if !matches_host {
            return None;
        }
        if let Some(sc) = snapshot.scene_cache.get(&(key.clone(), false)) {
            return Some(Arc::clone(sc));
        }
        if let Some(sc) = snapshot
            .scene_cache
            .get(&(key.clone(), true))
            .filter(|sc| sc.ucs_deg.abs() <= 1.0)
        {
            return Some(Arc::clone(sc));
        }
        snapshot.doc_scene_cache.get(&key).map(Arc::clone)
    }) {
        return Ok(hit);
    }
    if let Some(hit) = ACTIVE_DOC_SCENES.with(|slot| {
        slot.filter(|(p, _)| *p == doc_ptr)
            .and_then(|(_, map)| map.get(&key).map(Arc::clone))
    }) {
        return Ok(hit);
    }
    let scene = Arc::new(crate::scene_ir::build_normalized_scene_with_opts(
        doc,
        None,
        layout_name,
        false,
        &[],
    )?);
    record_request_doc_scene(doc, layout_name, &scene);
    Ok(scene)
}

pub fn load_versioned_doc(
    path_str: &str,
    known: Option<FileVersion>,
) -> Result<(Arc<CachedCadDoc>, bool, FileVersion), CadError> {
    let scoped = REQUEST_SNAPSHOT.with(|slot| {
        slot.filter(|s| s.path == path_str)
            .map(|s| (s.loaded.clone(), s.pdf_scope))
    });
    if let Some((Some((doc, version)), _)) = scoped {
        crate::cache_version::check_cancelled_typed()?;
        if !version.unchanged(Path::new(path_str)) {
            return Err(CadError::input_changed("drawing changed during request"));
        }
        crate::cad_flow_step!(
            "doc.load",
            crate::cad_trace::compact_path(path_str),
            format!(
                "hit,bytes={},ents={},layers={},blocks={}",
                doc.probe.file_size_bytes,
                doc.doc.entities().count(),
                doc.doc.layers.len(),
                doc.doc.block_records.len()
            )
        );
        return Ok((doc, true, version));
    }
    let is_pdf = Path::new(path_str)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let pdf_scope = if is_pdf {
        scoped
            .as_ref()
            .map(|(_, sc)| *sc)
            .unwrap_or(PdfLoadScope::SinglePage(0))
    } else {
        PdfLoadScope::AllPages
    };
    let result = load_versioned_doc_inner(path_str, known, pdf_scope)?;
    crate::cad_flow_step!(
        "doc.load",
        crate::cad_trace::compact_path(path_str),
        format!(
            "{},bytes={},ents={},layers={},blocks={}",
            if result.1 { "hit" } else { "parse" },
            result.0.probe.file_size_bytes,
            result.0.doc.entities().count(),
            result.0.doc.layers.len(),
            result.0.doc.block_records.len()
        )
    );
    if scoped.is_some() {
        REQUEST_SNAPSHOT.with_mut(|slot| {
            if let Some(s) = slot {
                s.loaded = Some((Arc::clone(&result.0), result.2));
            }
        });
    }
    Ok(result)
}

/// Load a versioned document with an explicit layout hint (used by `scene_ir` when invoked
/// outside an outer `with_request_layout_snapshot` scope so PDFs still decode only the requested
/// page on demand).
pub fn load_versioned_doc_for_layout(
    path_str: &str,
    layout: &str,
    known: Option<FileVersion>,
) -> Result<(Arc<CachedCadDoc>, bool, FileVersion), CadError> {
    let has_active_scope = REQUEST_SNAPSHOT
        .with(|slot| slot.is_some_and(|s| s.path == path_str));
    if has_active_scope {
        return load_versioned_doc(path_str, known);
    }
    let is_pdf = Path::new(path_str)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let pdf_scope = if is_pdf {
        PdfLoadScope::from_layout_arg(layout)
    } else {
        PdfLoadScope::AllPages
    };
    let result = load_versioned_doc_inner(path_str, known, pdf_scope)?;
    crate::cad_flow_step!(
        "doc.load",
        crate::cad_trace::compact_path(path_str),
        format!(
            "{},bytes={},ents={},layers={},blocks={}",
            if result.1 { "hit" } else { "parse" },
            result.0.probe.file_size_bytes,
            result.0.doc.entities().count(),
            result.0.doc.layers.len(),
            result.0.doc.block_records.len()
        )
    );
    Ok(result)
}

/// Load a cached document with an explicit layout hint (for direct/PyO3 callers outside a
/// [`with_request_layout_snapshot`] scope).
pub fn load_cad_doc_for_layout_cached(
    path_str: &str,
    layout: &str,
) -> Result<Arc<CachedCadDoc>, String> {
    load_versioned_doc_for_layout(path_str, layout, None)
        .map(|(c, _, _)| c)
        .map_err(String::from)
}

fn doc_cache() -> &'static Mutex<DocLruCache> {
    CORE_DOC_CACHE.get_or_init(|| {
        cad_runtime::memory_budget::register_cache_eviction_hook(evict_idle_cad_doc_cache);
        Mutex::new(DocLruCache::new())
    })
}

fn build_cached_cad_doc(
    path: &Path,
    doc: Arc<CadDocument>,
    probe: ProbeInfo,
) -> Result<(Arc<CachedCadDoc>, usize), CadError> {
    let est_bytes = estimate_doc_bytes_for_probe(&probe, &doc);
    let mem_lease = Arc::new(crate::memory_budget::reserve_shared("cached document", est_bytes)?);
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(path));
    let layer_states = Arc::new(build_layer_states(&doc));
    let cached = Arc::new(CachedCadDoc {
        doc,
        probe,
        decode_ctx,
        layer_states,
        _mem_lease: mem_lease,
    });
    Ok((cached, est_bytes))
}

fn trim_evicted_doc_entries(evicted: Vec<DocCacheEntry>) {
    let large_evicted = evicted.iter().any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        maybe_trim_heap(60_000);
    }
}

/// Inject an already-built `CadDocument` (for example right after an in-memory edit write)
/// into `CORE_DOC_CACHE` so subsequent reads hot-hit without re-parsing disk.
pub fn inject_cached_cad_doc(
    path: &Path,
    doc: Arc<CadDocument>,
    probe: ProbeInfo,
    version: FileVersion,
) -> Result<Arc<CachedCadDoc>, CadError> {
    let budget = doc_cache_budget_bytes();
    let cache = doc_cache();
    let canon_path = fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let raw_path = path.to_string_lossy().into_owned();
    let (cached, est_bytes) = build_cached_cad_doc(path, doc, probe)?;
    let evicted = lock_doc_cache(cache).insert_doc(
        DocCacheEntry {
            canon_path,
            raw_path,
            version,
            pdf_scope: PdfLoadScope::AllPages,
            est_bytes,
            cached: Arc::clone(&cached),
        },
        budget,
    );
    trim_evicted_doc_entries(evicted);
    Ok(cached)
}

fn load_versioned_doc_inner(
    path_str: &str,
    known: Option<FileVersion>,
    pdf_scope: PdfLoadScope,
) -> Result<(Arc<CachedCadDoc>, bool, FileVersion), CadError> {
    let path = Path::new(path_str);
    let budget = doc_cache_budget_bytes();
    let cache = doc_cache();
    let generation = lock_doc_cache(cache).generation;

    for _ in 0..MAX_LOAD_ATTEMPTS {
        let canonical = fs::canonicalize(path)
            .map_err(|_| CadError::file_not_found(path.display().to_string()))?;
        let canon_path = canonical.to_string_lossy().into_owned();
        let key_lock = DOC_INFLIGHT_LOCKS.acquire(&canon_path);
        let _guard = crate::cache_version::wait_for_key(&key_lock)?;
        if fs::canonicalize(path).ok().as_ref() != Some(&canonical) {
            continue;
        }
        let previous = lock_doc_cache(cache).known_version(path_str, &canon_path);
        let version = FileVersion::read(path, known.or(previous))?;
        if budget != 0 {
            let mut lru = lock_doc_cache(cache);
            if let Some(hit) = lru.get_matching(path_str, &canon_path, version, pdf_scope) {
                return Ok((hit, true, version));
            }
        }

        let loaded = load_cad_doc_typed_with_pdf_scope(path, pdf_scope);
        crate::cache_version::check_cancelled_typed()?;
        if !version.unchanged(path) || fs::canonicalize(path).ok().as_ref() != Some(&canonical) {
            continue;
        }
        let (doc, probe) = loaded?;
        let (cached, est_bytes) = build_cached_cad_doc(path, Arc::new(doc), probe)?;
        let evicted = {
            let entry = DocCacheEntry {
                canon_path,
                raw_path: path_str.to_owned(),
                version,
                pdf_scope,
                est_bytes,
                cached: Arc::clone(&cached),
            };
            let mut lru = lock_doc_cache(cache);
            if generation != lru.generation {
                // An explicit `clear_cad_doc_cache()` ran while loading: never resurrect into `live`.
                Vec::new()
            } else {
                lru.insert_doc(entry, budget)
            }
        };
        drop(_guard);
        trim_evicted_doc_entries(evicted);
        return Ok((cached, false, version));
    }
    Err(CadError::input_changed(
        "file changed repeatedly during CAD loading",
    ))
}

pub fn load_cad_doc_cached_typed(path: &str) -> Result<Arc<CachedCadDoc>, CadError> {
    load_versioned_doc(path, None).map(|(c, _, _)| c)
}

pub fn load_cached_doc(path: &Path) -> Result<(Arc<CadDocument>, ProbeInfo, bool), String> {
    let key_path = path.to_string_lossy();
    let (cached, hit) = load_cad_doc_cached_with_hit(&key_path)?;
    Ok((Arc::clone(&cached.doc), cached.probe.clone(), hit))
}

pub fn load_cad_doc_cached(path: &str) -> Result<Arc<CachedCadDoc>, String> {
    load_cad_doc_cached_typed(path).map_err(String::from)
}

// ---------------------------------------------------------------------------
// Layer states, layout resolution, UCS rotation & OCS helpers
// (LayerState & build_layer_states live in `cad_kernel::expander`.)
// ---------------------------------------------------------------------------

pub use cad_kernel::get_ascii_ci;

pub fn entity_is_visible(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> bool {
    let c = e.common();
    if c.invisible {
        return false;
    }
    get_ascii_ci(layer_states, &c.layer)
        .map(|ls| !cad_kernel::expander::layer_hides_leaf(ls))
        .unwrap_or(true)
}

/// AutoCAD container predicate: returns `true` only when `e` is explicitly invisible or on a
/// `FROZEN` layer. An `OFF` (unfrozen) `INSERT` MUST still be expanded for explicit non-`"0"` children.
pub fn entity_blocks_container(
    e: &EntityType,
    layer_states: &HashMap<String, LayerState>,
) -> bool {
    let c = e.common();
    if c.invisible {
        return true;
    }
    get_ascii_ci(layer_states, &c.layer)
        .is_some_and(cad_kernel::expander::layer_blocks_container)
}

/// AutoCAD visibility rule: an `INSERT` may still draw explicit non-`"0"` children when placed
/// on an `OFF` (unfrozen) layer, so only `invisible` or `FROZEN` blocks it; leaf entities use
/// [`entity_is_visible`].
pub fn entity_can_show(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> bool {
    if cad_kernel::is_insert(e) {
        !entity_blocks_container(e, layer_states)
    } else {
        entity_is_visible(e, layer_states)
    }
}

pub fn entity_aci_rs(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> u16 {
    let c = e.common();
    match c.color {
        Color::ByLayer => get_ascii_ci(layer_states, &c.layer)
            .map(|ls| cad_kernel::reported_aci(ls.aci, ls.true_color.map(|(r, g, b)| [r, g, b])))
            .unwrap_or(7),
        Color::ByBlock => 7,
        Color::Rgb { r, g, b } => cad_kernel::reported_aci(7, Some([r, g, b])),
        _ => c.color.index().unwrap_or(7),
    }
}

pub fn rot_xy(x: f64, y: f64, cos_a: f64, sin_a: f64) -> (f64, f64) {
    (x * cos_a - y * sin_a, x * sin_a + y * cos_a)
}

/// Compute scale-adaptive GD&T `TOLERANCE` (FCF) text height from `$DIMTXT * $DIMSCALE`
/// (falling back to `$INSUNITS`-scaled 2.5 mm without any hardcoded millimeter floor).
#[inline]
pub fn tolerance_text_height_world(doc: &CadDocument) -> f64 {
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
mod probe_layout_tests;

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
        assert_eq!(conflict.code(), crate::error_classify::CadErrorCode::InputChanged);
        assert!(conflict.to_string().starts_with("InputChanged"), "{conflict}");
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
    fn request_inspect_alias_uses_the_resolved_raw_tab_and_spares_the_auto_selector() {
        let key = |layout: &'static str| RequestInspectKey {
            layout,
            auto_rotate: false,
            include_occluded: false,
        };
        let get = |layout: &'static str| {
            request_cached_inspect_any::<&'static str>("a.dxf", key(layout))
        };
        let got = with_request_snapshot("a.dxf", || {
            // Raw `Tab%%065` decodes to `TabA`. Keyed by the raw name, it stays out of the way
            // of a later `TabA` request, which `--layout` resolves to a literal `TabA` first.
            record_request_inspect_any("a.dxf", key("Tab%%065"), "Tab%%065", &Arc::new("raw"));
            let literal_tab = get("TabA");
            // With no literal `TabA`, the request reaches the raw tab and aliases its name.
            record_request_inspect_any("a.dxf", key("TabA"), "Tab%%065", &Arc::new("alias"));
            let aliased = (get("TabA"), get("tab%%065"));
            // A literal tab named `auto` never lands on the selector key.
            record_request_inspect_any("a.dxf", key("Layout9"), "auto", &Arc::new("literal"));
            record_request_inspect_any("a.dxf", key("auto"), " AUTO ", &Arc::new("literal"));
            (literal_tab, aliased, get("auto"), get("layout9"))
        });
        let (literal_tab, aliased, auto, layout9) = got;
        assert_eq!(literal_tab, None);
        assert_eq!(aliased, (Some(Arc::new("alias")), Some(Arc::new("alias"))));
        assert_eq!(auto, None);
        assert_eq!(layout9, Some(Arc::new("literal")));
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

    #[test]
    fn dwg_magic_accepts_ac10_and_legacy_headers_and_rejects_opaque_containers() {
        assert!(is_plausible_dwg_magic(b"AC1015\x00\x00"));
        assert!(is_plausible_dwg_magic(b"AC1032\x00\x00"));
        assert!(is_plausible_dwg_magic(b"AC1.40\x00\x00"));
        assert!(is_plausible_dwg_magic(b"MC0.0\x00\x00\x00"));
        assert!(!is_plausible_dwg_magic(b"AC10"));
        assert!(!is_plausible_dwg_magic(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x01, 0x02]));
        assert!(!is_plausible_dwg_magic(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn non_pageable_model_expansion_exempts_pure_single_child_grids_only() {
        // 1. Pure single-child MINSERT grid: array_page can materialize a single page, so
        //    non_pageable_model_expanded must be 0 even when total expanded count is large.
        let grid_dxf = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nBLOCKS\n",
            "0\nBLOCK\n8\n0\n2\nCELL1\n70\n0\n10\n0\n20\n0\n30\n0\n3\nCELL1\n1\n\n",
            "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n",
            "0\nENDBLK\n8\n0\n",
            "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
            "0\nINSERT\n8\n0\n2\nCELL1\n10\n0\n20\n0\n30\n0\n70\n50\n71\n40\n44\n2\n45\n2\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let grid_path = dir.path().join("pure_grid.dxf");
        fs::write(&grid_path, grid_dxf).unwrap();
        let (grid_doc, _) = load_cad_doc(&grid_path).unwrap();
        let (total_g, non_pageable_g, _) = estimate_expanded_entities_with_clamped(&grid_doc);
        assert!(total_g >= 2000, "expected >=2000 expanded cells, got {total_g}");
        assert_eq!(non_pageable_g, 0, "pure single-child grid must remain pageable");

        // 2. Adding a non-grid top-level LINE disables pure array paging -> full model count charged.
        let mixed_dxf = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nBLOCKS\n",
            "0\nBLOCK\n8\n0\n2\nCELL1\n70\n0\n10\n0\n20\n0\n30\n0\n3\nCELL1\n1\n\n",
            "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n",
            "0\nENDBLK\n8\n0\n",
            "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
            "0\nINSERT\n8\n0\n2\nCELL1\n10\n0\n20\n0\n30\n0\n70\n50\n71\n40\n44\n2\n45\n2\n",
            "0\nLINE\n8\n0\n10\n0\n20\n5\n30\n0\n11\n10\n21\n5\n31\n0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        let mixed_path = dir.path().join("mixed_grid.dxf");
        fs::write(&mixed_path, mixed_dxf).unwrap();
        let (mixed_doc, _) = load_cad_doc(&mixed_path).unwrap();
        let (total_m, non_pageable_m, _) = estimate_expanded_entities_with_clamped(&mixed_doc);
        assert_eq!(non_pageable_m, total_m);
        assert!(non_pageable_m >= 2001);
    }

    #[test]
    fn expansion_estimator_inherits_parent_off_layer_for_zero_layer_children() {
        let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1027);
        let mut off_layer = acadrust::Layer::new("HIDDEN_INS");
        off_layer.flags.off = true;
        doc.layers.add(off_layer).unwrap();
        let on_layer = acadrust::Layer::new("VISIBLE_CHILD");
        doc.layers.add(on_layer).unwrap();

        let mut br = acadrust::tables::BlockRecord::new("MIXED_BLK");
        let h_zero = doc
            .add_entity(EntityType::Line(acadrust::entities::Line::from_coords(
                0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
            )))
            .unwrap();
        let mut on_line = acadrust::entities::Line::from_coords(0.0, 1.0, 0.0, 1.0, 1.0, 0.0);
        on_line.common.layer = "VISIBLE_CHILD".to_owned();
        let h_on = doc.add_entity(EntityType::Line(on_line)).unwrap();
        // Move handles from *Model_Space into MIXED_BLK.
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|h| *h != h_zero && *h != h_on);
        }
        br.entity_handles.push(h_zero);
        br.entity_handles.push(h_on);
        doc.block_records.add(br).unwrap();

        let mut ins_on = acadrust::entities::Insert::new("MIXED_BLK", acadrust::Vector3::ZERO);
        ins_on.common.layer = "VISIBLE_CHILD".to_owned();
        doc.add_entity(EntityType::Insert(Box::new(ins_on))).unwrap();

        let mut ins_off = acadrust::entities::Insert::new("MIXED_BLK", acadrust::Vector3::ZERO);
        ins_off.common.layer = "HIDDEN_INS".to_owned();
        doc.add_entity(EntityType::Insert(Box::new(ins_off))).unwrap();

        let (total, _, _) = estimate_expanded_entities_with_clamped(&doc);
        // ON insert: 1 (insert) + 2 (h_zero + h_on) = 3
        // OFF insert: 1 (insert) + 1 (h_on only; h_zero inherits OFF) = 2
        assert_eq!(total, 5, "memo must distinguish parent_off=false vs true");
    }

    #[test]
    fn block_expansion_estimate_preserves_case_folded_cycles_and_reuse() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::BlockRecord;
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("Cycle");
        let owner = doc.allocate_handle();
        block.handle = owner;
        doc.block_records.add(block).unwrap();

        let mut edge = Insert::new("cYcLe", Vector3::ZERO);
        edge.common.owner_handle = owner;
        doc.add_entity(EntityType::Insert(Box::new(edge))).unwrap();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 2.0, 0.0, 0.0);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap();

        for name in ["Cycle", "cYcLe"] {
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::ZERO))))
                .unwrap();
        }
        // Each root INSERT sees one line and a recursive child charged as INSERT + fallback.
        assert_eq!(estimate_expanded_entities_with_clamped(&doc), (8, 8, 0));
    }

    /// PR #1556 review: opening one sheet charges only the roots its walk reaches. Model never
    /// sees a paper sheet's clamped MINSERT; a paper sheet also carries Model Space (viewports).
    #[test]
    fn layout_scoped_estimate_keeps_a_paper_array_out_of_model() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::BlockRecord;
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("CELL");
        let owner = doc.allocate_handle();
        block.handle = owner;
        doc.block_records.add(block).unwrap();
        let mut leaf = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        leaf.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(leaf)).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0)))
            .unwrap();
        let mut wide = Insert::new("CELL", Vector3::ZERO);
        wide.column_count = (cad_kernel::MAX_MINSERT_DIM + 1) as _;
        wide.row_count = 2;
        wide.column_spacing = 2.0;
        wide.row_spacing = 2.0;
        doc.add_paper_space_entity(EntityType::Insert(Box::new(wide))).unwrap();

        let model = crate::geometry_core::model_block_handle(&doc).unwrap();
        let paper = doc.block_records.get("*Paper_Space").unwrap().handle;
        assert_ne!(model, paper);
        // Model alone: its one line, counted once, no clamp.
        assert_eq!(estimate_expanded_entities_for_layout(&doc, model), (1, 0));
        // Paper: the model line + the MINSERT itself + MAX_MINSERT_DIM x 2 clamped cells.
        let cells = u64::from(cad_kernel::MAX_MINSERT_DIM) * 2;
        assert_eq!(estimate_expanded_entities_for_layout(&doc, paper), (2 + cells, 1));
        // The whole-document estimate (other callers) is unchanged.
        let (total, _, clamped) = estimate_expanded_entities_with_clamped(&doc);
        assert_eq!((total, clamped), (2 + cells, 1));
    }

    #[test]
    fn deep_branching_block_dag_estimator_memoizes_past_max_block_depth() {
        let mut dxf = String::from(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n",
        );
        dxf.push_str(
            "0\nBLOCK\n8\n0\n2\nL0\n70\n0\n10\n0\n20\n0\n30\n0\n3\nL0\n1\n\n\
             0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n0\nENDBLK\n8\n0\n",
        );
        for i in 1..=70 {
            let prev = i - 1;
            dxf.push_str(&format!(
                "0\nBLOCK\n8\n0\n2\nL{i}\n70\n0\n10\n0\n20\n0\n30\n0\n3\nL{i}\n1\n\n\
                 0\nINSERT\n8\n0\n2\nL{prev}\n10\n0\n20\n0\n30\n0\n\
                 0\nINSERT\n8\n0\n2\nL{prev}\n10\n5\n20\n0\n30\n0\n\
                 0\nENDBLK\n8\n0\n"
            ));
        }
        dxf.push_str(
            "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
             0\nINSERT\n8\n0\n2\nL70\n10\n0\n20\n0\n30\n0\n\
             0\nENDSEC\n0\nEOF\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("neg_dag_d70_f2.dxf");
        fs::write(&p, dxf).unwrap();
        let t0 = std::time::Instant::now();
        let err = load_cad_doc(&p).err().expect("must fail expansion budget");
        assert!(
            t0.elapsed().as_millis() < 1000,
            "estimator took too long: {:?}",
            t0.elapsed()
        );
        assert!(err.contains("ExpansionBudgetExceeded"), "unexpected err: {err}");
    }

    #[test]
    fn binary_dxf_enforces_512mib_preflight_size_cap() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sparse_bomb_bin.dxf");
        let f = File::create(&p).unwrap();
        use std::io::Write;
        let mut f = f;
        f.write_all(b"AutoCAD Binary DXF\r\n\x1a\x00").unwrap();
        f.set_len(512 * 1024 * 1024 + 4096).unwrap();
        drop(f);
        let err = check_dxf_preflight_limits(&p)
            .err()
            .expect("oversized binary DXF must be rejected by preflight");
        assert_eq!(err.code(), crate::error_classify::CadErrorCode::ResourceLimit);
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("ResourceLimitExceeded") && err_msg.contains("DXF file size"),
            "unexpected preflight error: {err_msg}"
        );
    }

    #[test]
    fn dynamic_true_name_never_moves_members_to_an_authoring_definition() {
        use acadrust::tables::BlockRecord;
        for name in ["Door", "*Paper_SpaceExtra", "*Model_SpaceX"] {
            let mut doc = CadDocument::new();
            let mut record = BlockRecord::new("*U2");
            record.flags.anonymous = true;
            let owner = doc.allocate_handle();
            record.handle = owner;
            doc.block_records.add(record).unwrap();
            let mut circle = acadrust::entities::Circle::new();
            circle.common.owner_handle = owner;
            let member = doc.add_entity(EntityType::Circle(circle)).unwrap();
            let mut pf = DxfPreflightInfo::default();
            pf.dynamic_block_true_names.insert(owner.value(), name.into());
            reconcile_block_record_owners(&mut doc, Some(&pf));
            assert!(doc.block_records.get(name).is_none());
            assert_eq!(doc.get_entity(member).unwrap().common().owner_handle, owner);
            assert_eq!(doc.block_records.get("*U2").unwrap().entity_handles, vec![member]);
        }
        assert_eq!(dynamic_space_name("*PAPER_SPACE12").as_deref(), Some("*Paper_Space12"));
    }

    #[test]
    fn r14_dynamic_block_owner_indirection_recovers_entities_or_flags_unresolved() {
        let r14_ok = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1014\n0\nENDSEC\n",
            "0\nSECTION\n2\nTABLES\n",
            "0\nTABLE\n2\nBLOCK_RECORD\n5\n1\n100\nAcDbSymbolTable\n70\n2\n",
            "0\nBLOCK_RECORD\n5\n1B\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*U\n",
            "1001\nACDBDYNAMICBLOCKTRUENAME2\n1000\n*PAPER_SPACE\n",
            "0\nBLOCK_RECORD\n5\n1F\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*U\n",
            "1001\nACDBDYNAMICBLOCKTRUENAME2\n1000\n*MODEL_SPACE\n",
            "0\nENDTAB\n0\nENDSEC\n",
            "0\nSECTION\n2\nBLOCKS\n",
            "0\nBLOCK\n5\n20\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbBlockBegin\n2\n*U\n70\n0\n10\n0\n20\n0\n30\n0\n3\n*U\n1\n\n",
            "0\nENDBLK\n5\n21\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbBlockEnd\n",
            "0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nLINE\n5\n101\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n10\n21\n0\n31\n0\n",
            "0\nCIRCLE\n5\n102\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbCircle\n10\n5\n20\n5\n30\n0\n40\n2.5\n",
            "0\nLINE\n5\n103\n330\n1B\n100\nAcDbEntity\n67\n1\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n20\n21\n20\n31\n0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let ok_path = dir.path().join("r14_dyn_ok.dxf");
        fs::write(&ok_path, r14_ok).unwrap();
        let (doc_ok, probe_ok) = load_cad_doc(&ok_path).unwrap();
        assert_eq!(probe_ok.unresolved_block_records(), 0);
        assert_eq!(doc_ok.model_space_entities().count(), 2);
        assert_eq!(doc_ok.entities_in_block("*Paper_Space").count(), 1);

        // Negative case: `*U` owner record lacks ACDBDYNAMICBLOCKTRUENAME2 so entities cannot be
        // disambiguated into Model/Paper space -> must report `unresolved_block_records(2)`.
        let r14_unresolved = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1014\n0\nENDSEC\n",
            "0\nSECTION\n2\nTABLES\n",
            "0\nTABLE\n2\nBLOCK_RECORD\n5\n1\n100\nAcDbSymbolTable\n70\n1\n",
            "0\nBLOCK_RECORD\n5\n1F\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*U\n",
            "0\nENDTAB\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nLINE\n5\n101\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n10\n21\n0\n31\n0\n",
            "0\nLINE\n5\n102\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n5\n30\n0\n11\n10\n21\n5\n31\n0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        let bad_path = dir.path().join("r14_dyn_unresolved.dxf");
        fs::write(&bad_path, r14_unresolved).unwrap();
        let (_, probe_bad) = load_cad_doc(&bad_path).unwrap();
        assert_eq!(probe_bad.unresolved_block_records(), 2);
    }

    #[test]
    fn zero_and_negative_radius_conics_are_counted_as_degenerate_dropped() {
        let dxf = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nCIRCLE\n5\nA1\n8\n0\n10\n0\n20\n0\n30\n0\n40\n0.0\n",
            "0\nCIRCLE\n5\nA2\n8\n0\n10\n5\n20\n0\n30\n0\n40\n-2.0\n",
            "0\nARC\n5\nA3\n8\n0\n10\n0\n20\n5\n30\n0\n40\n0.0\n50\n0\n51\n90\n",
            "0\nCIRCLE\n5\nA4\n8\n0\n10\n10\n20\n10\n30\n0\n40\n5.0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("degen_conic.dxf");
        fs::write(&p, dxf).unwrap();
        let (_, probe) = load_cad_doc(&p).unwrap();
        assert_eq!(probe.invalid_entities, 0);
        assert_eq!(probe.degenerate_entities_dropped(), 3);
        assert_eq!(probe.degenerate_entity_samples().len(), 3);
    }

    /// Issue #1225: an `ARC`/`ELLIPSE` with a valid radius/axis but equal start/end parameters
    /// has no sweep, so `positive_sweep` drops it in projection; the probe must register it.
    /// Full turns, tiny-but-nonzero sweeps and wrap-around arcs stay representable.
    #[test]
    fn zero_sweep_arcs_and_ellipses_are_counted_as_degenerate_dropped() {
        let dxf = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            // Degenerate: equal start/end angle (30 == 30) and equal 0 == 0.
            "0\nARC\n5\nB1\n8\n0\n10\n50\n20\n50\n30\n0\n40\n10\n50\n30\n51\n30\n",
            "0\nARC\n5\nB2\n8\n0\n10\n0\n20\n0\n30\n0\n40\n5\n50\n0\n51\n0\n",
            // Degenerate: equal start/end parameter on a valid ellipse.
            "0\nELLIPSE\n5\nB3\n8\n0\n100\nAcDbEntity\n100\nAcDbEllipse\n",
            "10\n0\n20\n0\n30\n0\n11\n20\n21\n0\n31\n0\n40\n0.5\n41\n1.0\n42\n1.0\n",
            // Valid controls: full turn, wrap-around, tiny sweep, full ellipse, partial ellipse.
            "0\nARC\n5\nC1\n8\n0\n10\n0\n20\n0\n30\n0\n40\n5\n50\n0\n51\n360\n",
            "0\nARC\n5\nC2\n8\n0\n10\n0\n20\n0\n30\n0\n40\n5\n50\n350\n51\n10\n",
            "0\nARC\n5\nC3\n8\n0\n10\n0\n20\n0\n30\n0\n40\n5\n50\n30\n51\n30.001\n",
            "0\nELLIPSE\n5\nC4\n8\n0\n100\nAcDbEntity\n100\nAcDbEllipse\n",
            "10\n0\n20\n0\n30\n0\n11\n20\n21\n0\n31\n0\n40\n0.5\n41\n0.0\n42\n6.283185307179586\n",
            "0\nELLIPSE\n5\nC5\n8\n0\n100\nAcDbEntity\n100\nAcDbEllipse\n",
            "10\n0\n20\n0\n30\n0\n11\n20\n21\n0\n31\n0\n40\n0.5\n41\n1.0\n42\n2.0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("zero_sweep_conic.dxf");
        fs::write(&p, dxf).unwrap();
        let (doc, probe) = load_cad_doc(&p).unwrap();
        assert_eq!(probe.invalid_entities, 0);
        assert_eq!(probe.degenerate_entities_dropped(), 3);
        let mut samples = probe.degenerate_entity_samples();
        samples.sort();
        assert_eq!(samples, vec!["B1:ARC", "B2:ARC", "B3:ELLIPSE"]);
        // Registry must agree with the projection layer entity by entity.
        let ident = cad_kernel::transform::Mat4::IDENTITY;
        for e in doc.entities() {
            let dropped = cad_kernel::entity_geom::conic::extract_conic(e, &ident).is_none();
            assert_eq!(entity_is_degenerate_dropped(e), dropped, "{:X}", e.common().handle.value());
        }
    }

    #[test]
    fn flat_entities_above_250k_do_not_trigger_block_estimator_step_cap() {
        let mut doc = CadDocument::new();
        for i in 0..260_000usize {
            let x = (i % 1000) as f64 * 10.0;
            let y = (i / 1000) as f64 * 10.0;
            let line = acadrust::entities::Line::from_coords(x, y, 0.0, x + 3.0, y + 4.0, 0.0);
            doc.add_entity(EntityType::Line(line))
                .expect("add flat line");
        }
        let (total, non_pageable, clamped) = estimate_expanded_entities_with_clamped(&doc);
        assert_eq!(total, 260_000);
        assert_eq!(non_pageable, 260_000);
        assert_eq!(clamped, 0);
        assert_eq!(check_expansion_budget(&doc).unwrap(), 260_000);
    }

    #[test]
    fn request_context_propagates_cancel_and_memory_budget_across_rayon_workers() {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        let flag = Arc::new(AtomicBool::new(false));
        let ctx = crate::memory_budget::with_test_limit(64, || {
            cad_kernel::request_ctx::with_request(
                Some(Arc::clone(&flag)),
                cad_kernel::request_ctx::RequestContext::capture,
            )
        });

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .expect("build test rayon pool");

        let budget_hits: usize = pool.install(|| {
            (0..16usize)
                .into_par_iter()
                .map(|_| {
                    ctx.run(|| {
                        assert!(!cad_kernel::request_ctx::request_cancelled());
                        let denied = crate::memory_budget::reserve("rayon_test", 128).is_err();
                        usize::from(denied)
                    })
                })
                .sum()
        });
        assert_eq!(budget_hits, 16, "memory budget must propagate to every Rayon task");

        flag.store(true, Ordering::Release);
        let cancel_hits: usize = pool.install(|| {
            (0..16usize)
                .into_par_iter()
                .map(|_| {
                    ctx.run(|| {
                        let cancelled = cad_kernel::request_ctx::request_cancelled()
                            && crate::cache_version::check_cancelled_typed().is_err();
                        usize::from(cancelled)
                    })
                })
                .sum()
        });
        assert_eq!(cancel_hits, 16, "cancellation flag must propagate to every Rayon task");
    }

    fn binary_tree_block_bomb_dxf(levels: usize) -> String {
        let mut blocks = String::from(
            "0\nBLOCK\n2\nB0\n70\n0\n10\n0\n20\n0\n30\n0\n\
             0\nLINE\n8\n0\n10\n0\n20\n0\n11\n10\n21\n0\n0\nENDBLK\n",
        );
        for i in 1..levels {
            let prev = i - 1;
            blocks.push_str(&format!(
                "0\nBLOCK\n2\nB{i}\n70\n0\n10\n0\n20\n0\n30\n0\n\
                 0\nINSERT\n8\n0\n2\nB{prev}\n10\n0\n20\n0\n\
                 0\nINSERT\n8\n0\n2\nB{prev}\n10\n1\n20\n0\n0\nENDBLK\n"
            ));
        }
        let top = levels - 1;
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1018\n0\nENDSEC\n\
             0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n0\nINSERT\n8\n0\n2\nB{top}\n10\n0\n20\n0\n\
             0\nENDSEC\n0\nEOF\n"
        )
    }

    #[test]
    fn nested_block_bomb20_and_bomb16_rejected_under_500ms_by_amplification_guard() {
        let dir = tempfile::tempdir().unwrap();
        for levels in [16usize, 20usize] {
            let p = dir.path().join(format!("bomb{levels}.dxf"));
            fs::write(&p, binary_tree_block_bomb_dxf(levels)).unwrap();
            let t0 = std::time::Instant::now();
            let err = load_cad_doc(&p)
                .err()
                .expect("nested-block bomb must be rejected");
            assert!(
                t0.elapsed().as_millis() < 500,
                "bomb{levels} took {:?} (> 500ms)",
                t0.elapsed()
            );
            assert!(
                err.contains("ExpansionBudgetExceeded") && err.contains("amplification"),
                "unexpected error for bomb{levels}: {err}"
            );
        }
    }

    #[test]
    fn amplification_guard_preserves_large_real_drawings_and_single_minsert_floor() {
        assert_eq!(check_expansion_budget_for_file(928_334, Some(75_885_000)).unwrap(), 928_334);
        assert_eq!(check_expansion_budget_for_file(199_228, Some(3_166_000)).unwrap(), 199_228);
        assert_eq!(check_expansion_budget_for_file(93_877, Some(82_785_000)).unwrap(), 93_877);
        assert_eq!(check_expansion_budget_for_file(40_000, Some(512)).unwrap(), 40_000);
        assert_eq!(check_expansion_budget_for_file(80_000, Some(512)).unwrap(), 80_000);
        assert!(check_expansion_budget_for_file(98_303, Some(1_701)).is_err());
    }

    #[test]
    fn multi_minsert_bomb_and_heavy_leaf_block_cannot_bypass_amplification_or_memory_guard() {
        // 49 top-level 200x200 MINSERTs of a 1-line block (~1.96M entities from ~3.2 KiB DXF).
        let mut inserts = String::new();
        for i in 0..49usize {
            inserts.push_str(&format!(
                "0\nINSERT\n8\n0\n2\nL1\n10\n{i}\n20\n0\n70\n200\n71\n200\n44\n1\n45\n1\n"
            ));
        }
        let dxf = format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1018\n0\nENDSEC\n\
             0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n8\n0\n2\nL1\n70\n0\n10\n0\n20\n0\n\
             0\nLINE\n8\n0\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDBLK\n0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n{inserts}0\nENDSEC\n0\nEOF\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("minsert49.dxf");
        fs::write(&p, &dxf).unwrap();
        let (doc, _) = acadrust::DxfReader::from_file(&p).map(|r| (r.read().unwrap(), ())).unwrap();
        let (total, non_pageable, _, amp) = estimate_expanded_entities_breakdown(&doc);
        assert!(total > 1_900_000, "unexpected total={total}");
        assert!(non_pageable > 1_900_000, "memory admission bypassed: non_pageable={non_pageable}");
        assert!(amp > 1_700_000, "amplification bypassed: amp={amp}");
        let err = load_cad_doc(&p).err().expect("49-MINSERT bomb must be rejected");
        assert!(err.contains("ExpansionBudgetExceeded"), "unexpected error: {err}");

        // Heavy leaf entity (Spline) inside a single-child block must never qualify for exemption.
        let mut sdoc = CadDocument::new();
        let mut br = acadrust::tables::BlockRecord::new("SP");
        let sh = sdoc.add_entity(EntityType::Spline(Box::new(acadrust::entities::Spline::new()))).unwrap();
        br.entity_handles.push(sh);
        sdoc.block_records.add(br).unwrap();
        let ih = sdoc.add_entity(EntityType::Insert(Box::new(acadrust::entities::Insert::new("SP", acadrust::types::Vector3::ZERO)))).unwrap();
        assert!(!is_lightweight_single_leaf_insert(&sdoc, sdoc.get_entity(ih).unwrap()));
    }

    fn heavy_block_dxf(top_level: &str, extra_blocks: &str) -> String {
        // `CAR`: 100 LINEs, the depth-1 vehicle block of the #1829 parking-lot repro.
        let mut car = String::from("0\nBLOCK\n8\n0\n2\nCAR\n70\n0\n10\n0\n20\n0\n");
        for i in 0..100usize {
            car.push_str(&format!("0\nLINE\n8\n0\n10\n0\n20\n{i}\n11\n1\n21\n{i}\n"));
        }
        car.push_str("0\nENDBLK\n");
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1018\n0\nENDSEC\n\
             0\nSECTION\n2\nBLOCKS\n{car}{extra_blocks}0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n{top_level}0\nENDSEC\n0\nEOF\n"
        )
    }

    #[test]
    fn flat_depth1_inserts_are_charged_linearly_but_nested_and_minsert_grids_stay_amplified() {
        let dir = tempfile::tempdir().unwrap();

        // #1829: 900 single-level INSERTs of a 100-entity block. ~90.9k expanded entities from a
        // compact (~36 KB) file must open: the expansion grows linearly with stored records.
        let mut lot = String::new();
        for i in 0..900usize {
            lot.push_str(&format!("0\nINSERT\n8\n0\n2\nCAR\n10\n{}\n20\n{}\n", i % 30, i / 30));
        }
        let p = dir.path().join("lot.dxf");
        fs::write(&p, heavy_block_dxf(&lot, "")).unwrap();
        let size = fs::metadata(&p).unwrap().len();
        let doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
        let (total, _, _, amp) = estimate_expanded_entities_breakdown(&doc);
        assert_eq!(total, 900 * 101);
        assert!(
            total > MIN_AMPLIFICATION_CHECK_ENTITIES && total > size,
            "fixture must exceed the old 1:1 ratio: total={total} size={size}"
        );
        assert_eq!(amp, 900 + 100, "block definition once + one per INSERT record");
        assert_eq!(check_expansion_budget_with_amplification(total, amp, Some(size)).unwrap(), total);
        load_cad_doc(&p).expect("flat depth-1 INSERT drawing must open");
        // Same drawing at a DWG-like ~55 KB encoding (the #1829 repro's on-disk size).
        assert!(check_expansion_budget_with_amplification(total, amp, Some(54_791)).is_ok());
        // The absolute ceiling still backs the linear charge.
        assert!(check_expansion_budget_with_amplification(
            DEFAULT_MAX_EXPANDED_ENTITIES + 1,
            amp,
            Some(size)
        )
        .is_err());

        // Nested: 30 top-level INSERTs of ROW, each ROW holding 30 INSERTs of CAR. The product
        // is multiplicative, so the full expansion stays charged and the load is refused.
        let mut row = String::from("0\nBLOCK\n8\n0\n2\nROW\n70\n0\n10\n0\n20\n0\n");
        for i in 0..30usize {
            row.push_str(&format!("0\nINSERT\n8\n0\n2\nCAR\n10\n{i}\n20\n0\n"));
        }
        row.push_str("0\nENDBLK\n");
        let mut rows = String::new();
        for i in 0..30usize {
            rows.push_str(&format!("0\nINSERT\n8\n0\n2\nROW\n10\n0\n20\n{i}\n"));
        }
        let p = dir.path().join("nested.dxf");
        fs::write(&p, heavy_block_dxf(&rows, &row)).unwrap();
        let doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
        let (total, _, _, amp) = estimate_expanded_entities_breakdown(&doc);
        assert_eq!(total, 30 * (1 + 30 * 101));
        assert_eq!(amp, total, "nested INSERT trees keep their full amplification");
        let err = load_cad_doc(&p).err().expect("nested heavy block must stay refused");
        assert!(
            err.contains("ExpansionBudgetExceeded") && err.contains("amplification"),
            "unexpected error: {err}"
        );

        // MINSERT grid of the heavy block: one record, 900 copies, still amplified in full.
        let p = dir.path().join("minsert_heavy.dxf");
        let grid = "0\nINSERT\n8\n0\n2\nCAR\n10\n0\n20\n0\n70\n30\n71\n30\n44\n1\n45\n1\n";
        fs::write(&p, heavy_block_dxf(grid, "")).unwrap();
        let doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
        let (total, _, _, amp) = estimate_expanded_entities_breakdown(&doc);
        assert_eq!(total, 1 + 900 * 100);
        assert_eq!(amp, total, "MINSERT grids keep their full amplification");
        let err = load_cad_doc(&p).err().expect("heavy-block MINSERT grid must stay refused");
        assert!(err.contains("ExpansionBudgetExceeded"), "unexpected error: {err}");
    }

    #[test]
    fn wide_flat_insert_product_exhausts_linear_discount_and_stays_refused() {
        // N x M product of a flat block: 1000 top-level INSERTs of a 1000-LINE block expand to
        // ~1.0M entities (below the absolute cap) from a file that stores only N + M records.
        // The linear charge must stop once MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES is spent.
        const M: u64 = 1000;
        const N: u64 = 1000;
        let mut wide = String::from("0\nBLOCK\n8\n0\n2\nWIDE\n70\n0\n10\n0\n20\n0\n");
        for i in 0..M {
            wide.push_str(&format!("0\nLINE\n8\n0\n10\n0\n20\n{i}\n11\n1\n21\n{i}\n"));
        }
        wide.push_str("0\nENDBLK\n");
        let mut top = String::new();
        for i in 0..N {
            top.push_str(&format!("0\nINSERT\n8\n0\n2\nWIDE\n10\n{}\n20\n{}\n", i % 40, i / 40));
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wide.dxf");
        fs::write(&p, heavy_block_dxf(&top, &wide)).unwrap();
        let size = fs::metadata(&p).unwrap().len();
        let doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
        let (total, _, _, amp) = estimate_expanded_entities_breakdown(&doc);
        assert_eq!(total, N * (1 + M));
        assert!(total <= DEFAULT_MAX_EXPANDED_ENTITIES, "fixture must stay below the absolute cap");
        // First INSERT: record + block definition (no discount). Then one per INSERT while the
        // cumulative discount (M each) fits the budget; every later INSERT pays its full 1 + M.
        let discounted = MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES / M;
        assert_eq!(amp, (1 + M) + discounted + (N - 1 - discounted) * (1 + M));
        assert!(amp > size && amp > MIN_AMPLIFICATION_CHECK_ENTITIES, "amp={amp} size={size}");
        let err = load_cad_doc(&p).err().expect("wide flat N x M product must stay refused");
        assert!(
            err.contains("ExpansionBudgetExceeded") && err.contains("amplification"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn minsert_grid_exemption_and_linear_insert_discount_share_one_budget() {
        // 3 exempt 200x200 single-leaf MINSERT grids (~120k discount) + 1600 flat INSERTs of a
        // 100-LINE block (~160k linear discount). Each fits its own 160k on its own, but together
        // they must not stack past MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES (#1829 review).
        const M: u64 = 100;
        const N: u64 = 1600;
        let dot = "0\nBLOCK\n8\n0\n2\nDOT\n70\n0\n10\n0\n20\n0\n\
                   0\nLINE\n8\n0\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDBLK\n";
        let mut grids = String::new();
        for i in 0..3usize {
            grids.push_str(&format!(
                "0\nINSERT\n8\n0\n2\nDOT\n10\n{i}\n20\n0\n70\n200\n71\n200\n44\n1\n45\n1\n"
            ));
        }
        let mut cars = String::new();
        for i in 0..N {
            cars.push_str(&format!("0\nINSERT\n8\n0\n2\nCAR\n10\n{}\n20\n{}\n", i % 40, i / 40));
        }
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str, top: &str| {
            let p = dir.path().join(name);
            fs::write(&p, heavy_block_dxf(top, dot)).unwrap();
            let size = fs::metadata(&p).unwrap().len();
            let doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
            (p, size, estimate_expanded_entities_breakdown(&doc))
        };

        // Each exemption alone still opens.
        let (_, g_size, (g_total, _, _, g_amp)) = read("grids.dxf", grids.as_str());
        assert_eq!(g_amp, 3, "3 single-leaf grids are charged 1 each");
        assert!(check_expansion_budget_with_amplification(g_total, g_amp, Some(g_size)).is_ok());
        let (_, c_size, (c_total, _, _, c_amp)) = read("cars.dxf", cars.as_str());
        assert_eq!(c_amp, N + M, "block definition once + one per INSERT record");
        assert!(check_expansion_budget_with_amplification(c_total, c_amp, Some(c_size)).is_ok());

        // Together: the grids spend their discount first, the INSERTs only get what is left.
        let mixed = format!("{grids}{cars}");
        let (p, size, (total, _, _, amp)) = read("mixed.dxf", mixed.as_str());
        assert_eq!(total, g_total + c_total);
        let grid_discount = g_total - 3;
        let left = MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES - grid_discount;
        let discounted = left / M;
        assert!(discounted < N - 1, "fixture must exhaust the shared budget");
        assert_eq!(amp, 3 + (1 + M) + discounted + (N - 1 - discounted) * (1 + M));
        assert!(total - amp <= MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES);
        assert!(amp > size && amp > MIN_AMPLIFICATION_CHECK_ENTITIES, "amp={amp} size={size}");
        // Reverse walk order (flat INSERTs first) must not starve the grids: identical charge.
        let reversed = format!("{cars}{grids}");
        let (_, _, (r_total, _, _, r_amp)) = read("reversed.dxf", reversed.as_str());
        assert_eq!((r_total, r_amp), (total, amp), "grid exemption must not depend on walk order");
        let err = load_cad_doc(&p).err().expect("stacked flat exemptions must stay refused");
        assert!(
            err.contains("ExpansionBudgetExceeded") && err.contains("amplification"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn flat_inserts_before_minsert_grids_never_raise_amplification_above_grid_only_charge() {
        // #1829 review: 301 flat INSERTs of a 100-LINE block walked *before* 4 single-leaf
        // 195x200 MINSERT grids. The linear discount must not spend the budget the grids need:
        // every grid stays exempt, and the count is never above charging the INSERTs in full.
        const M: u64 = 100;
        const N: u64 = 301;
        const GRIDS: u64 = 4;
        let dot = "0\nBLOCK\n8\n0\n2\nDOT\n70\n0\n10\n0\n20\n0\n\
                   0\nLINE\n8\n0\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDBLK\n";
        let mut top = String::new();
        for i in 0..N {
            top.push_str(&format!("0\nINSERT\n8\n0\n2\nCAR\n10\n{}\n20\n{}\n", i % 40, i / 40));
        }
        for i in 0..GRIDS {
            top.push_str(&format!(
                "0\nINSERT\n8\n0\n2\nDOT\n10\n{i}\n20\n-5\n70\n195\n71\n200\n44\n1\n45\n1\n"
            ));
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("inserts_then_grids.dxf");
        fs::write(&p, heavy_block_dxf(&top, dot)).unwrap();
        let doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
        let (total, _, _, amp) = estimate_expanded_entities_breakdown(&doc);
        let grid_cost = 1 + 195 * 200;
        assert_eq!(total, N * (1 + M) + GRIDS * grid_cost);
        assert!(GRIDS * grid_cost <= MAX_EXEMPT_FLAT_GRID_ENTITIES, "every grid must be exemptable");
        // Grids exempt (1 each) regardless of order; the INSERTs share what the grids left.
        let grid_discount = GRIDS * (grid_cost - 1);
        let discounted = (MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES - grid_discount) / M;
        assert!(discounted < N - 1, "fixture must exhaust the shared budget");
        assert_eq!(amp, GRIDS + (1 + M) + discounted + (N - 1 - discounted) * (1 + M));
        assert!(amp <= GRIDS + N * (1 + M), "never above the grid-only (pre-#1829) charge");
        assert!(total - amp <= MAX_FLAT_AMPLIFICATION_DISCOUNT_ENTITIES);
    }

    #[test]
    fn hidden_first_flat_insert_does_not_swallow_the_block_definition_charge() {
        // #1829 review: the block definition's one-time charge must land on an insert whose
        // expansion really covers it. A first CAR INSERT on an OFF layer expands its layer-"0"
        // LINEs to nothing (cost 1); it must not mark CAR as charged, or the visible INSERTs
        // after it would all go through at 1 and the count would be M too low.
        const M: u64 = 100;
        const N: u64 = 900;
        let mut top = String::from("0\nINSERT\n8\nOFFL\n2\nCAR\n10\n0\n20\n-10\n");
        for i in 0..N {
            top.push_str(&format!("0\nINSERT\n8\n0\n2\nCAR\n10\n{}\n20\n{}\n", i % 30, i / 30));
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("off_first.dxf");
        fs::write(&p, heavy_block_dxf(&top, "")).unwrap();
        let mut doc = acadrust::DxfReader::from_file(&p).unwrap().read().unwrap();
        if doc.layers.get("OFFL").is_none() {
            doc.layers.add(acadrust::tables::Layer::new("OFFL")).unwrap();
        }
        doc.layers.get_mut("OFFL").unwrap().flags.off = true;
        let (total, _, _, amp) = estimate_expanded_entities_breakdown(&doc);
        assert_eq!(total, 1 + N * (1 + M), "the OFF INSERT keeps only its own record");
        assert_eq!(
            amp,
            1 + (1 + M) + (N - 1),
            "block definition charged once, on the first INSERT that expands it"
        );
    }

    #[test]
    fn inject_cached_cad_doc_hot_hits_and_falls_back_on_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edited.dxf");
        fs::write(&path, b"0\nEOF\n").unwrap();
        let version = FileVersion::read(&path, None).unwrap();

        let mut doc = CadDocument::new();
        let _ = doc.layers.add(acadrust::tables::Layer::new("INJECTED_HOT_LAYER"));
        let injected = inject_cached_cad_doc(&path, Arc::new(doc), ProbeInfo::default(), version).unwrap();

        let path_str = path.to_str().unwrap();
        assert!(doc_cache_contains_path_for_test(path_str));
        let (loaded, hit, loaded_ver) = load_versioned_doc(path_str, None).unwrap();
        assert!(hit);
        assert!(Arc::ptr_eq(&loaded, &injected));
        assert!(loaded.doc.layers.get("INJECTED_HOT_LAYER").is_some());
        assert!(loaded_ver.same_content(version));

        // Non-existent path falls back cleanly from canonicalize failure to the raw path.
        let missing = dir.path().join("missing_dir/ghost.dxf");
        let fallback = inject_cached_cad_doc(
            &missing,
            Arc::new(CadDocument::new()),
            ProbeInfo::default(),
            version,
        )
        .unwrap();
        assert!(Arc::strong_count(&fallback) >= 1);
        assert!(doc_cache_contains_path_for_test(missing.to_str().unwrap()));
    }

    #[test]
    fn doc_lru_cache_shares_live_weak_handle_when_entry_exceeds_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.dxf");
        fs::write(&path, b"0\nEOF\n").unwrap();
        let canon = fs::canonicalize(&path).unwrap().to_string_lossy().into_owned();
        let raw = path.to_string_lossy().into_owned();
        let version = FileVersion::read(&path, None).unwrap();
        let (cached, _) = build_cached_cad_doc(&path, Arc::new(CadDocument::new()), ProbeInfo::default()).unwrap();

        let mut lru = DocLruCache::new();
        let evicted = lru.insert_doc(
            DocCacheEntry {
                canon_path: canon.clone(),
                raw_path: raw.clone(),
                version,
                pdf_scope: PdfLoadScope::AllPages,
                est_bytes: 1024,
                cached: Arc::clone(&cached),
            },
            128,
        );
        assert_eq!(evicted.len(), 1);
        drop(evicted);
        assert!(lru.entries.is_empty(), "oversized entry must not stay in strong cache");
        assert_eq!(lru.known_version(&raw, &canon), Some(version));

        // Simulate pressure eviction clearing strong cache while caller still holds `cached`.
        lru.prune_live();
        let _ = lru.strong.clear();
        let hit = lru
            .get_matching(&raw, &canon, version, PdfLoadScope::AllPages)
            .expect("live Weak handle must be upgraded");
        assert!(Arc::ptr_eq(&hit, &cached));

        drop(hit);
        drop(cached);
        assert_eq!(lru.known_version(&raw, &canon), None);
        assert!(lru.live.is_empty());
    }
}
