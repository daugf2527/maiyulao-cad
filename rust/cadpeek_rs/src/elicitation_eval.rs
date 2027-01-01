//! Strongly-typed scene summary, epistemic elicitation, and context-envelope finalization.
//!
//! Replaces the legacy JSON-scraping bridge (`summary_inputs(&Value)` /
//! `attach_elicitation_and_context(&mut Map)`) with strictly typed [`SceneSummarySignals`],
//! [`ContextEnvelope`], and [`CachedQueryEnrich`]. Never reads or mutates `serde_json::Value`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use acadrust::CadDocument;
use cad_plugin_api::{
    diagnose_scene_ambiguities_with_pack, AnonymousBlockStat, CalibratedDimStats,
    ElicitationEnvelope, FrameSummaryBrief, GapHistogramBucket, RulePack, SceneSummaryView,
    VerbKind, ZeroLayerStyleCluster,
};
use cad_sidecar::{detect_exploded_stroke_text, StrokeOcrConfig};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;

use crate::batch_frames::FramesOutput;
use crate::rule_pack_ctx::{self, ContextAppliedOut};
use crate::scene_ir::{ClosedLoopsResult, NormalizedScene};
use crate::topology::AuditOutcome;
use crate::{InspectOutput, StatsOutput, TitleBlockInfo};

/// Strongly-typed upstream signals forwarded into [`build_scene_summary`] and
/// [`evaluate_elicitation`] without reverse-scraping serialized JSON payloads.
#[derive(Debug, Clone, Default)]
pub struct SceneSummarySignals {
    pub file_path: Option<PathBuf>,
    pub active_layout: Option<String>,
    pub sheet_bbox: Option<[f64; 4]>,
    pub missing_shx_fonts: Vec<String>,
    pub blocked_xrefs: Vec<String>,
    pub overridden_dims: usize,
    pub calibrated_unit_hint: Option<String>,
    pub median_dim_ratio: Option<f64>,
    pub frames_brief: Vec<FrameSummaryBrief>,
    pub headerless_titleblock_cells: Vec<String>,
}

impl SceneSummarySignals {
    /// Minimal signals carrying only the drawing path (for `render`, `diff`, `annotate`, etc.).
    pub fn from_file(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: Some(file_path.as_ref().to_path_buf()),
            ..Self::default()
        }
    }

    /// Signals carrying the drawing path and an optional active layout name.
    pub fn from_file_and_layout(
        file_path: Option<&Path>,
        active_layout: Option<&str>,
    ) -> Self {
        Self {
            file_path: file_path.map(Path::to_path_buf),
            active_layout: active_layout
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            ..Self::default()
        }
    }

    /// Build [`FrameSummaryBrief`] rows directly from a typed [`FramesOutput`].
    pub fn frames_brief_from_output(frames: &FramesOutput) -> Vec<FrameSummaryBrief> {
        frames
            .frames
            .iter()
            .enumerate()
            .map(|(i, f)| FrameSummaryBrief {
                frame_id: f
                    .drawing_no
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("frame_{}", i + 1)),
                bbox: f.bbox,
                title_hint: f
                    .drawing_title
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string),
            })
            .collect()
    }

    /// Extract all scene summary signals directly from a typed [`InspectOutput`] and
    /// optional [`FramesOutput`]. Shared by CLI single-layout, CLI `--layout all` (first
    /// layout), MCP `cad_inspect`, and PyO3 `inspect_file`.
    pub fn from_inspect(
        file_path: Option<&Path>,
        res: &InspectOutput,
        frames: Option<&FramesOutput>,
    ) -> Self {
        let resolved_file = file_path.map(Path::to_path_buf);
        let sheet_bbox = res.sheet_bbox.as_ref().or(res.bbox.as_ref()).and_then(|b| {
            if b.xmin.is_finite()
                && b.ymin.is_finite()
                && b.xmax.is_finite()
                && b.ymax.is_finite()
            {
                Some([b.xmin, b.ymin, b.xmax, b.ymax])
            } else {
                None
            }
        });
        let missing_shx_fonts = res
            .missing_shx_fonts
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .collect();
        let blocked_xrefs = res
            .xref_status
            .iter()
            .filter(|item| !item.found || item.blocked_by_sandbox)
            .filter_map(|item| {
                if !item.block_name.trim().is_empty() {
                    Some(item.block_name.clone())
                } else if !item.raw_xref_path.trim().is_empty() {
                    Some(item.raw_xref_path.clone())
                } else {
                    None
                }
            })
            .collect();
        let median_dim_ratio = res
            .calibrated_scale
            .as_ref()
            .map(|cs| cs.value)
            .filter(|v| v.is_finite() && *v > 0.0);
        let frames_brief = frames.map(Self::frames_brief_from_output).unwrap_or_default();
        let headerless_titleblock_cells = res
            .title_block
            .as_ref()
            .map(extract_headerless_titleblock_cells)
            .unwrap_or_default();

        Self {
            file_path: resolved_file,
            active_layout: Some(res.active_layout.clone()),
            sheet_bbox,
            missing_shx_fonts,
            blocked_xrefs,
            overridden_dims: 0,
            calibrated_unit_hint: None,
            median_dim_ratio,
            frames_brief,
            headerless_titleblock_cells,
        }
    }

    /// Extract signals from a typed [`AuditOutcome`].
    pub fn from_audit(file_path: Option<&Path>, res: &AuditOutcome) -> Self {
        Self {
            file_path: file_path.map(Path::to_path_buf),
            active_layout: Some(res.active_layout.clone()),
            overridden_dims: res.dim_anomalies.len(),
            ..Self::default()
        }
    }

    /// Extract signals from a typed [`StatsOutput`].
    pub fn from_stats(file_path: Option<&Path>, res: &StatsOutput) -> Self {
        Self::from_measure_units(
            file_path,
            Some(&res.active_layout),
            Some(&res.units.name),
            res.meters_per_scaled_unit,
        )
    }

    /// Extract signals from a typed [`ClosedLoopsResult`].
    pub fn from_loops(file_path: Option<&Path>, res: &ClosedLoopsResult) -> Self {
        Self::from_measure_units(
            file_path,
            Some(&res.active_layout),
            Some(&res.units.name),
            res.meters_per_scaled_unit,
        )
    }

    /// Extract signals from a measure layout, its header unit name, and the metres per CAD
    /// unit the measure itself resolved (e.g. `measure --only`, instances, rooms, loops, stats).
    ///
    /// A `$INSUNITS = 0` drawing has no header unit, but the measure may still have calibrated
    /// its scale from drawing evidence (`DIMLFAC` corroborated by an area label, a scale bar, or
    /// a unit note). That calibration is the drawing's base unit, so it fills the hint too and
    /// the `base_unit` question does not claim the drawing has no calibrated dimensions.
    pub fn from_measure_units(
        file_path: Option<&Path>,
        active_layout: Option<&str>,
        unit_name: Option<&str>,
        calibrated_m_per_unit: Option<f64>,
    ) -> Self {
        let calibrated_unit_hint = unit_name
            .map(str::trim)
            .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("unitless"))
            .map(str::to_string)
            .or_else(|| calibrated_m_per_unit.and_then(calibrated_unit_label));
        Self {
            file_path: file_path.map(Path::to_path_buf),
            active_layout: active_layout
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            calibrated_unit_hint,
            ..Self::default()
        }
    }
}

/// Whether `m_per_unit` is a usable calibrated scale (metres per CAD unit): finite and positive.
pub(crate) fn is_usable_m_per_unit(m_per_unit: f64) -> bool {
    m_per_unit.is_finite() && m_per_unit > 0.0
}

/// Metres per CAD unit a takeoff (rooms, symbols) calibrated from drawing evidence, or `None`
/// when it only inferred the unit or the scale is unusable. Feeds `calibrated_m_per_unit` so a
/// `$INSUNITS = 0` drawing with a calibrated scale is not asked for its base unit.
pub(crate) fn takeoff_calibrated_m_per_unit(unit_to_mm: f64, unit_inferred: bool) -> Option<f64> {
    (!unit_inferred)
        .then_some(unit_to_mm / 1000.0)
        .filter(|m| is_usable_m_per_unit(*m))
}

/// Name a scale the measure calibrated from drawing evidence (metres per CAD unit): the
/// canonical unit whose exact length it is, otherwise the scale itself (`0.05 m/unit`).
fn calibrated_unit_label(m_per_unit: f64) -> Option<String> {
    if !is_usable_m_per_unit(m_per_unit) {
        return None;
    }
    let m = crate::round_sig12(m_per_unit);
    let unit = cad_plugin_api::CANONICAL_LENGTH_UNITS.into_iter().find(|u| {
        cad_plugin_api::unit_conversion_for(u, "")
            .is_some_and(|c| crate::round_sig12(c.len_to_m) == m)
    });
    Some(unit.map_or_else(|| format!("{m} m/unit"), str::to_string))
}

fn extract_headerless_titleblock_cells(tb: &TitleBlockInfo) -> Vec<String> {
    let any_structured = [
        tb.drawing_title.as_deref(),
        tb.drawing_no.as_deref(),
        tb.scale.as_deref(),
        tb.date.as_deref(),
        tb.author.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|s| !s.trim().is_empty());
    if any_structured {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (k, v) in &tb.title_block_raw_cells {
        let kt = k.trim();
        let vt = v.trim();
        let cell = match (kt.is_empty(), vt.is_empty()) {
            (false, false) => format!("{kt}: {vt}"),
            (false, true) => kt.to_string(),
            (true, false) => vt.to_string(),
            (true, true) => continue,
        };
        out.push(cell);
        if out.len() >= 4 {
            break;
        }
    }
    out
}

/// Strongly-typed context & elicitation envelope serialized cleanly via `#[serde(flatten)]`.
///
/// Always built AFTER optional `save_context` persistence so `context_applied.source_file`
/// carries the final written path upfront without any post-serialization JSON patching.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ContextEnvelope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_applied: Option<ContextAppliedOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<ElicitationEnvelope>,
}

impl ContextEnvelope {
    pub fn is_empty(&self) -> bool {
        self.context_applied.is_none() && self.elicitation.is_none()
    }
}

/// Parameters for [`finalize_context_and_envelope`], [`finalize_query_envelope_from_cache`],
/// and [`finalize_context_only`].
#[derive(Debug, Clone, Copy)]
pub struct EnvelopeFinalizeOpts<'a> {
    pub target_path: &'a Path,
    pub source_file: Option<&'a Path>,
    pub pack: &'a RulePack,
    pub save_context: bool,
    pub fields_filter: Option<&'a HashSet<String>>,
}

/// Persist `save_context` (when requested and after command execution has succeeded) BEFORE
/// constructing [`ContextEnvelope`], then build `context_applied` and optional `elicitation`
/// strictly respecting `fields_filter`.
pub fn finalize_context_and_envelope(
    verb: Option<VerbKind>,
    doc: Option<&CadDocument>,
    signals: Option<&SceneSummarySignals>,
    opts: &EnvelopeFinalizeOpts<'_>,
) -> Result<ContextEnvelope, String> {
    let saved_path = if opts.save_context {
        Some(rule_pack_ctx::persist_rule_pack_context(
            opts.target_path,
            opts.pack,
        )?)
    } else {
        None
    };
    let eff_source = saved_path.as_deref().or(opts.source_file);
    let wants = |k: &str| opts.fields_filter.map_or(true, |set| set.contains(k));

    let context_applied = if wants("context_applied") {
        rule_pack_ctx::build_context_applied(eff_source, opts.pack)
    } else {
        None
    };
    let elicitation = if wants("elicitation") {
        match (verb, doc) {
            (Some(v), Some(d)) => {
                let default_signals;
                let sig = match signals {
                    Some(s) => s,
                    None => {
                        default_signals = SceneSummarySignals::from_file(opts.target_path);
                        &default_signals
                    }
                };
                evaluate_elicitation(v, d, sig, opts.pack)
            }
            _ => None,
        }
    } else {
        None
    };

    Ok(ContextEnvelope {
        context_applied,
        elicitation,
    })
}

/// Persist `save_context` (when requested) and construct [`ContextEnvelope`] without running
/// `scene_summary` (for aggregate/source/directory/`.dst` paths).
pub fn finalize_context_only(opts: &EnvelopeFinalizeOpts<'_>) -> Result<ContextEnvelope, String> {
    finalize_context_and_envelope(None, None, None, opts)
}

/// Lazily materialized document-level query enrichment payload cached on
/// [`crate::scene_ir::NormalizedScene`] so paginated `query` requests never re-parse large
/// drawings after a scene-cache hit, while non-enriching commands (`query --count-only`,
/// `measure`, `audit`, `loops`) pay zero upfront cost during scene construction.
#[derive(Clone)]
pub struct CachedQueryEnrich {
    pub query_summary: SceneSummaryView,
}

impl CachedQueryEnrich {
    pub fn from_doc(doc: &CadDocument) -> Self {
        Self::from_doc_for_layout(doc, None, None)
    }

    /// `file_path` is the host drawing; relative underlay paths resolve against its directory.
    pub fn from_doc_for_layout(
        doc: &CadDocument,
        file_path: Option<&Path>,
        active_layout: Option<&str>,
    ) -> Self {
        let signals = SceneSummarySignals::from_file_and_layout(file_path, active_layout);
        let query_summary = build_scene_summary(doc, &signals, Some(VerbKind::Query), None);
        Self { query_summary }
    }

    /// Build query enrichment directly from an already-constructed [`NormalizedScene`],
    /// avoiding redundant scene construction when invoked from `SCENE_CACHE`.
    pub fn from_scene(
        doc: &CadDocument,
        scene: &NormalizedScene,
        file_path: Option<&Path>,
    ) -> Self {
        let signals = SceneSummarySignals::from_file_and_layout(
            file_path,
            Some(scene.active_layout.as_str()),
        );
        let query_summary =
            build_scene_summary_from_scene(Some(doc), scene, &signals, Some(VerbKind::Query), None);
        Self { query_summary }
    }

    /// Evaluate query-verb elicitation from the cached summary plus any page-reported
    /// missing SHX fonts without reloading `CadDocument`.
    pub fn evaluate_query_elicitation(
        &self,
        extra_missing_shx_fonts: &[String],
        pack: &RulePack,
    ) -> Option<ElicitationEnvelope> {
        let mut summary = self.query_summary.clone();
        for font in extra_missing_shx_fonts {
            let trimmed = font.trim();
            if !trimmed.is_empty() && !summary.missing_shx_fonts.iter().any(|x| x == font) {
                summary.missing_shx_fonts.push(font.clone());
            }
        }
        diagnose_scene_ambiguities_with_pack(VerbKind::Query, &summary, pack)
            .filter(|env| !env.questions.is_empty())
    }
}

/// Non-building lookup of [`CachedQueryEnrich`] from `SCENE_CACHE` (delegating to the
/// type-erased slot on [`NormalizedScene`] so `scene_ir` holds zero dependency on `elicitation_eval`).
pub fn peek_cached_query_enrich(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Option<Arc<CachedQueryEnrich>> {
    crate::scene_ir::peek_cached_query_enrich_any::<CachedQueryEnrich>(
        path_str,
        layout,
        auto_rotate,
    )
}

/// Non-building lookup matching any cached scene slot for `path_str`.
pub fn peek_cached_query_enrich_for_file(path_str: &str) -> Option<Arc<CachedQueryEnrich>> {
    crate::scene_ir::peek_cached_query_enrich_for_file_any::<CachedQueryEnrich>(path_str)
}

/// Lazily compute and memoize [`CachedQueryEnrich`] on a matching `SCENE_CACHE` slot.
pub fn get_or_init_cached_query_enrich(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Option<Arc<CachedQueryEnrich>> {
    crate::scene_ir::get_or_init_cached_query_enrich_any(
        path_str,
        layout,
        auto_rotate,
        CachedQueryEnrich::from_scene,
    )
}

/// Lazily compute and memoize [`CachedQueryEnrich`] on any matching `SCENE_CACHE` slot for `path_str`.
pub fn get_or_init_cached_query_enrich_for_file(path_str: &str) -> Option<Arc<CachedQueryEnrich>> {
    crate::scene_ir::get_or_init_cached_query_enrich_for_file_any(
        path_str,
        CachedQueryEnrich::from_scene,
    )
}

/// Persist `save_context` (when requested) and build a query [`ContextEnvelope`] from a
/// scene-cached [`CachedQueryEnrich`] without reloading or re-walking `CadDocument`.
pub fn finalize_query_envelope_from_cache(
    cached: &CachedQueryEnrich,
    extra_missing_shx_fonts: &[String],
    opts: &EnvelopeFinalizeOpts<'_>,
) -> Result<ContextEnvelope, String> {
    let saved_path = if opts.save_context {
        Some(rule_pack_ctx::persist_rule_pack_context(
            opts.target_path,
            opts.pack,
        )?)
    } else {
        None
    };
    let eff_source = saved_path.as_deref().or(opts.source_file);
    let wants = |k: &str| opts.fields_filter.map_or(true, |set| set.contains(k));
    let context_applied = if wants("context_applied") {
        rule_pack_ctx::build_context_applied(eff_source, opts.pack)
    } else {
        None
    };
    let elicitation = if wants("elicitation") {
        cached.evaluate_query_elicitation(extra_missing_shx_fonts, opts.pack)
    } else {
        None
    };
    Ok(ContextEnvelope {
        context_applied,
        elicitation,
    })
}

/// Evaluate epistemic ambiguities for a given verb, document, typed signals, and active
/// [`RulePack`]. Returns `Some(envelope)` strictly when `!envelope.questions.is_empty()`.
pub fn evaluate_elicitation(
    verb: VerbKind,
    doc: &CadDocument,
    signals: &SceneSummarySignals,
    pack: &RulePack,
) -> Option<ElicitationEnvelope> {
    let summary = build_scene_summary(doc, signals, Some(verb), Some(pack));
    diagnose_scene_ambiguities_with_pack(verb, &summary, pack)
        .filter(|env| !env.questions.is_empty())
}

fn resolve_summary_layout_arg(signals: &SceneSummarySignals) -> &str {
    signals
        .active_layout
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .unwrap_or("auto")
}

fn compute_scene_quick_bbox(scene: &NormalizedScene) -> Option<[f64; 4]> {
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for ent in &scene.entities {
        if ent.occluded_by_wipeout {
            continue;
        }
        let [x0, y0, x1, y1] = ent.bbox;
        if x0.is_finite()
            && y0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
            && x0.abs() < 1e12
            && y0.abs() < 1e12
            && x1.abs() < 1e12
            && y1.abs() < 1e12
        {
            if x0 < xmin {
                xmin = x0;
            }
            if y0 < ymin {
                ymin = y0;
            }
            if x1 > xmax {
                xmax = x1;
            }
            if y1 > ymax {
                ymax = y1;
            }
        }
    }
    if xmin.is_finite() && xmax > xmin && ymax > ymin {
        Some([xmin, ymin, xmax, ymax])
    } else {
        None
    }
}

/// Compute real `parallel_pair_ratio` and `long_line_ratio` for a set of 2D segments
/// using an R*-Tree spatial index (deterministic, zero hardcoded stubs).
fn compute_cluster_segment_ratios(
    segs: &[([f64; 2], [f64; 2])],
    sheet_diag: f64,
    med_h: f64,
) -> (f64, f64) {
    let segs_owned: Vec<([f64; 2], [f64; 2])>;
    let segs = if segs.len() > 1500 {
        let stride = (segs.len() / 1500).max(1);
        segs_owned = segs.iter().step_by(stride).take(1500).copied().collect();
        segs_owned.as_slice()
    } else {
        segs
    };
    let n = segs.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let long_thresh = (0.25 * sheet_diag).max(1e-9);
    let min_sep = (0.5 * med_h).max(1e-9);
    let max_sep = (8.0 * med_h).max(min_sep * 2.0);

    let mut long_count = 0usize;
    let mut lengths = Vec::with_capacity(n);
    let mut dirs = Vec::with_capacity(n);
    let mut rtree_items = Vec::with_capacity(n);

    for (i, &(a, b)) in segs.iter().enumerate() {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        lengths.push(len);
        if len >= long_thresh {
            long_count += 1;
        }
        if len > 1e-6 {
            dirs.push([dx / len, dy / len]);
            rtree_items.push(GeomWithData::new(
                Rectangle::from_corners(
                    [a[0].min(b[0]), a[1].min(b[1])],
                    [a[0].max(b[0]), a[1].max(b[1])],
                ),
                i,
            ));
        } else {
            dirs.push([0.0, 0.0]);
        }
    }

    let tree = RTree::bulk_load(rtree_items);
    let mut has_pair = vec![false; n];
    let cos_5deg = 5.0_f64.to_radians().cos();

    for (i, &(a, b)) in segs.iter().enumerate() {
        let li = lengths[i];
        if li <= 1e-6 {
            continue;
        }
        let ui = dirs[i];
        let ni = [-ui[1], ui[0]];
        let env = AABB::from_corners(
            [a[0].min(b[0]) - max_sep, a[1].min(b[1]) - max_sep],
            [a[0].max(b[0]) + max_sep, a[1].max(b[1]) + max_sep],
        );
        for hit in tree.locate_in_envelope_intersecting(env) {
            let j = hit.data;
            if j <= i {
                continue;
            }
            let lj = lengths[j];
            if lj <= 1e-6 {
                continue;
            }
            let uj = dirs[j];
            if (ui[0] * uj[0] + ui[1] * uj[1]).abs() < cos_5deg {
                continue;
            }
            let (ja, jb) = segs[j];
            let mx = 0.5 * (ja[0] + jb[0]) - a[0];
            let my = 0.5 * (ja[1] + jb[1]) - a[1];
            let perp = (mx * ni[0] + my * ni[1]).abs();
            if perp < min_sep || perp > max_sep {
                continue;
            }
            let ta0 = 0.0_f64;
            let ta1 = li;
            let tb0 = (ja[0] - a[0]) * ui[0] + (ja[1] - a[1]) * ui[1];
            let tb1 = (jb[0] - a[0]) * ui[0] + (jb[1] - a[1]) * ui[1];
            let lo = ta0.max(tb0.min(tb1));
            let hi = ta1.min(tb0.max(tb1));
            let overlap = (hi - lo).max(0.0);
            if overlap >= 0.60 * li.min(lj) {
                has_pair[i] = true;
                has_pair[j] = true;
            }
        }
    }

    let pair_count = has_pair.iter().filter(|&&v| v).count();
    (pair_count as f64 / n as f64, long_count as f64 / n as f64)
}

/// Build an open-segment dangling-endpoint gap histogram using an R*-Tree.
fn compute_open_gap_histogram(
    segs: &[([f64; 2], [f64; 2])],
    unit_to_mm: f64,
) -> Vec<GapHistogramBucket> {
    if segs.len() < 2 {
        return Vec::new();
    }
    if !unit_to_mm.is_finite() || unit_to_mm <= 0.0 {
        return Vec::new();
    }
    let scale = unit_to_mm;
    let q_eps = 0.04 / scale;
    let q_key = |p: [f64; 2]| -> (i64, i64) {
        ((p[0] / q_eps).round() as i64, (p[1] / q_eps).round() as i64)
    };

    let mut deg: HashMap<(i64, i64), usize> = HashMap::with_capacity(segs.len() * 2);
    for &(a, b) in segs {
        *deg.entry(q_key(a)).or_insert(0) += 1;
        *deg.entry(q_key(b)).or_insert(0) += 1;
    }

    #[derive(Clone, Copy)]
    struct DanglingEp {
        pt: [f64; 2],
        dir: [f64; 2],
        seg_idx: usize,
    }

    let mut dangles: Vec<DanglingEp> = Vec::new();
    for (idx, &(a, b)) in segs.iter().enumerate() {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 0.0 {
            continue;
        }
        let u = [dx / len, dy / len];
        if deg.get(&q_key(a)).copied().unwrap_or(0) == 1 {
            dangles.push(DanglingEp {
                pt: a,
                dir: [-u[0], -u[1]],
                seg_idx: idx,
            });
        }
        if deg.get(&q_key(b)).copied().unwrap_or(0) == 1 {
            dangles.push(DanglingEp {
                pt: b,
                dir: u,
                seg_idx: idx,
            });
        }
    }
    if dangles.len() < 2 {
        return Vec::new();
    }
    if dangles.len() > 2_000 {
        let stride = (dangles.len() / 2_000).max(1);
        dangles = dangles.into_iter().step_by(stride).take(2_000).collect();
    }

    let items: Vec<GeomWithData<[f64; 2], usize>> = dangles
        .iter()
        .enumerate()
        .map(|(i, d)| GeomWithData::new(d.pt, i))
        .collect();
    let tree = RTree::bulk_load(items);

    const BINS: &[(f64, f64)] = &[
        (0.05, 2.5),
        (2.5, 25.0),
        (25.0, 200.0),
        (200.0, 600.0),
        (600.0, 1500.0),
    ];
    let max_search_cad = 1500.0 / scale;
    let mut counts = [0usize; 5];
    let mut parallel_hits = [0usize; 5];
    let mut visited_pairs: HashSet<(usize, usize)> = HashSet::new();
    let cos_10deg = 10.0_f64.to_radians().cos();

    for (i, d) in dangles.iter().enumerate() {
        let env = AABB::from_corners(
            [d.pt[0] - max_search_cad, d.pt[1] - max_search_cad],
            [d.pt[0] + max_search_cad, d.pt[1] + max_search_cad],
        );
        let mut best_j: Option<(usize, f64, bool)> = None;
        for hit in tree.locate_in_envelope(env) {
            let j = hit.data;
            if j == i || dangles[j].seg_idx == d.seg_idx {
                continue;
            }
            let dist_cad = (dangles[j].pt[0] - d.pt[0]).hypot(dangles[j].pt[1] - d.pt[1]);
            let dist_mm = dist_cad * scale;
            if dist_mm < 0.05 || dist_mm > 1500.0 {
                continue;
            }
            let aligned =
                (d.dir[0] * dangles[j].dir[0] + d.dir[1] * dangles[j].dir[1]).abs() >= cos_10deg;
            if best_j.map(|(_, bd, _)| dist_mm < bd).unwrap_or(true) {
                best_j = Some((j, dist_mm, aligned));
            }
        }
        if let Some((j, dist_mm, aligned)) = best_j {
            let pair = if i < j { (i, j) } else { (j, i) };
            if visited_pairs.insert(pair) {
                for (bi, &(lo, hi)) in BINS.iter().enumerate() {
                    if dist_mm >= lo && dist_mm <= hi {
                        counts[bi] += 1;
                        if aligned {
                            parallel_hits[bi] += 1;
                        }
                        break;
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for (bi, &(lo, hi)) in BINS.iter().enumerate() {
        if counts[bi] > 0 {
            out.push(GapHistogramBucket {
                gap_min: lo,
                gap_max: hi,
                count: counts[bi],
                between_parallel_lines_ratio: parallel_hits[bi] as f64 / counts[bi] as f64,
            });
        }
    }
    out
}

fn dim_text_has_tolerance(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let up = s.to_ascii_uppercase();
    if s.contains('±')
        || up.contains("%%P")
        || up.contains("\\S")
        || up.contains("+/-")
        || up.contains("+0.")
        || up.contains("-0.")
        || cad_kernel::contains_ascii_alpha_token(&up, "MIN")
        || cad_kernel::contains_ascii_alpha_token(&up, "MAX")
    {
        return true;
    }
    let bytes = s.as_bytes();
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i - 1].is_ascii_digit()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1].is_ascii_digit()
        {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct StyleSamples {
    count: usize,
    segments: Vec<([f64; 2], [f64; 2])>,
}

type StyleBuckets = BTreeMap<(i16, i32, String), StyleSamples>;

struct OpenSamples {
    count: usize,
    segments: Option<Vec<([f64; 2], [f64; 2])>>,
}

struct SummaryWalkState {
    layer_distribution: BTreeMap<String, usize>,
    text_heights: Vec<f64>,
    styles: StyleBuckets,
    open: OpenSamples,
    anonymous_block_frequency: BTreeMap<String, AnonymousBlockStat>,
    text_count: usize,
    dim_count: usize,
    dim_ratios: Vec<f64>,
    has_untoleranced_dims: bool,
    has_general_tolerance_note: bool,
    has_seismic_grade_note: bool,
    has_concrete_grade_note: bool,
}

impl SummaryWalkState {
    fn new(collect_open_segments: bool) -> Self {
        Self {
            layer_distribution: BTreeMap::new(),
            text_heights: Vec::new(),
            styles: StyleBuckets::new(),
            open: OpenSamples {
                count: 0,
                segments: collect_open_segments.then(Vec::new),
            },
            anonymous_block_frequency: BTreeMap::new(),
            text_count: 0,
            dim_count: 0,
            dim_ratios: Vec::new(),
            has_untoleranced_dims: false,
            has_general_tolerance_note: false,
            has_seismic_grade_note: false,
            has_concrete_grade_note: false,
        }
    }

    fn check_note_text(&mut self, raw: &str) {
        let up = raw.to_ascii_uppercase();
        if up.contains("GB/T 1804") || up.contains("GBT1804") || up.contains("ISO 2768") {
            self.has_general_tolerance_note = true;
        }
        if crate::cad_protocol::is_seismic_grade_note_via_hook(raw) {
            self.has_seismic_grade_note = true;
        }
        if up.contains("C25")
            || up.contains("C30")
            || up.contains("C35")
            || up.contains("C40")
            || up.contains("C45")
            || up.contains("C50")
        {
            self.has_concrete_grade_note = true;
        }
    }
}

const MAX_COLLECT_SEGS: usize = 24_000;

fn emit_scene_polyline_segments(
    points: &[[f64; 2]],
    closed: bool,
    mut emit: impl FnMut([f64; 2], [f64; 2], bool),
) {
    if points.len() < 2 {
        return;
    }
    for pair in points.windows(2) {
        emit(pair[0], pair[1], !closed);
    }
    if closed && points.len() >= 3 {
        if let (Some(&last), Some(&first)) = (points.last(), points.first()) {
            emit(last, first, false);
        }
    }
}

fn collect_scene_summary_state(
    scene: &NormalizedScene,
    collect_open_segments: bool,
) -> SummaryWalkState {
    let mut state = SummaryWalkState::new(collect_open_segments);

    for ent in &scene.entities {
        if ent.occluded_by_wipeout {
            continue;
        }
        let layer_name = if ent.layer.is_empty() {
            "0"
        } else {
            ent.layer.as_str()
        };
        if ent.block_path.is_empty() && ent.sub_id.is_none() {
            *state
                .layer_distribution
                .entry(layer_name.to_string())
                .or_insert(0) += 1;
        }

        let zero_key = if layer_name == "0" && ent.sub_id.is_none() {
            let aci = if ent.aci == 0 { 7i16 } else { ent.aci as i16 };
            let lw_mm = ent.lineweight_mm.unwrap_or(0.25);
            let lw_bucket_100 = (lw_mm * 100.0).round() as i32;
            let lt = ent
                .linetype
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_uppercase)
                .unwrap_or_else(|| "CONTINUOUS".to_string());
            Some((aci, lw_bucket_100, lt))
        } else {
            None
        };

        {
            let mut style = zero_key.map(|key| {
                let samples = state.styles.entry(key).or_default();
                samples.count += 1;
                samples
            });
            let open = &mut state.open;
            let mut push_seg = |a: [f64; 2], b: [f64; 2], is_open: bool| {
                if !(a[0].is_finite()
                    && a[1].is_finite()
                    && b[0].is_finite()
                    && b[1].is_finite())
                {
                    return;
                }
                if a == b {
                    return;
                }
                if is_open && open.count < MAX_COLLECT_SEGS {
                    open.count += 1;
                    if let Some(segments) = &mut open.segments {
                        segments.push((a, b));
                    }
                }
                if let Some(samples) = &mut style {
                    if samples.segments.len() < 4000 {
                        samples.segments.push((a, b));
                    }
                }
            };

            match ent.etype.as_str() {
                "LINE" => {
                    if ent.points.len() >= 2 {
                        push_seg(ent.points[0], ent.points[1], true);
                    }
                }
                "LWPOLYLINE" | "POLYLINE2D" | "POLYLINE" | "POLYLINE3D" => {
                    emit_scene_polyline_segments(&ent.points, ent.closed, push_seg);
                }
                _ => {}
            }
        }

        if matches!(ent.etype.as_str(), "TEXT" | "MTEXT" | "ATTRIB") || ent.custom_decoded_text {
            if let Some(txt) = ent.text.as_deref() {
                if !txt.trim().is_empty() {
                    state.text_count += 1;
                    state.check_note_text(txt);
                }
            }
            if let Some(raw) = ent.raw_text.as_deref() {
                if !raw.trim().is_empty() {
                    state.check_note_text(raw);
                }
            }
            let h = ent.height;
            if h.is_finite() && h > 1e-6 && h < 1e7 {
                state.text_heights.push(h);
            }
        } else if matches!(ent.etype.as_str(), "MULTILEADER" | "ACAD_TABLE_CELL") {
            if let Some(txt) = ent.text.as_deref() {
                if !txt.trim().is_empty() {
                    state.check_note_text(txt);
                }
            }
        } else if ent.etype == "DIMENSION" {
            state.dim_count += 1;
            let dim_geom = ent.dimension.as_deref();
            let is_angular =
                dim_geom.is_some_and(|dg| dg.dimension_type.starts_with("angular"));
            if !is_angular {
                let measured = dim_geom
                    .and_then(|dg| dg.measured_cad)
                    .unwrap_or(ent.length);
                let ratio = dim_geom.and_then(|dg| dg.dimlfac).unwrap_or(1.0);
                if measured > 1e-6 && ratio.is_finite() && ratio > 1e-4 && ratio < 1e5 {
                    state.dim_ratios.push(ratio);
                }
                let shown_text = ent.text.as_deref().unwrap_or("");
                let override_raw = dim_geom
                    .and_then(|dg| dg.override_text.as_deref())
                    .unwrap_or("");
                if !dim_text_has_tolerance(shown_text)
                    && !dim_text_has_tolerance(override_raw)
                {
                    state.has_untoleranced_dims = true;
                }
            }
        }
    }

    let mut seen_top_inserts: HashSet<(usize, u64)> = HashSet::new();
    for blk in &scene.block_instances {
        if blk.insert_handle_path.len() <= 1 {
            if seen_top_inserts.insert((blk.source_document_id, blk.handle)) {
                let ly = if blk.layer.is_empty() {
                    "0"
                } else {
                    blk.layer.as_str()
                };
                *state.layer_distribution.entry(ly.to_string()).or_insert(0) += 1;
            }
            let bn = if blk.block_name.is_empty() {
                blk.raw_block_name.as_str()
            } else {
                blk.block_name.as_str()
            };
            let bn_up = bn.to_ascii_uppercase();
            if bn_up.starts_with("A$C") || bn_up.starts_with("*U") {
                let entry = state
                    .anonymous_block_frequency
                    .entry(bn.to_string())
                    .or_default();
                entry.count += 1;
            }
        }
    }

    state
}

/// Build a [`SceneSummaryView`] directly from an already-constructed [`NormalizedScene`]
/// and strongly-typed [`SceneSummarySignals`], consuming canonical scene geometry,
/// `doc_meta`, and `degraded_reasons` with zero legacy DAG walking.
pub fn build_scene_summary_from_scene(
    doc: Option<&CadDocument>,
    scene: &NormalizedScene,
    signals: &SceneSummarySignals,
    questions: Option<VerbKind>,
    pack: Option<&RulePack>,
) -> SceneSummaryView {
    let need_domain = matches!(questions, None | Some(VerbKind::Measure | VerbKind::Audit));
    let sheet_bbox = signals
        .sheet_bbox
        .or_else(|| compute_scene_quick_bbox(scene));

    let insunits = doc
        .map(|d| d.header.insertion_units)
        .unwrap_or(scene.units.insunits_code);
    let gap_unit = rule_pack_ctx::model_unit_mm(pack, insunits);
    let mut state = collect_scene_summary_state(scene, need_domain && gap_unit.is_some());

    let median_text_height = if !state.text_heights.is_empty() {
        state.text_heights.sort_by(|a, b| a.total_cmp(b));
        Some(state.text_heights[state.text_heights.len() / 2])
    } else {
        None
    };

    let sheet_diag = sheet_bbox
        .map(|b| (b[2] - b[0]).hypot(b[3] - b[1]))
        .filter(|d| d.is_finite() && *d > 1e-12)
        .unwrap_or_else(|| {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for samples in state.styles.values() {
                for &(a, b) in &samples.segments {
                    x0 = x0.min(a[0]).min(b[0]);
                    y0 = y0.min(a[1]).min(b[1]);
                    x1 = x1.max(a[0]).max(b[0]);
                    y1 = y1.max(a[1]).max(b[1]);
                }
            }
            let d = if x0.is_finite() && x1 >= x0 && y1 >= y0 {
                (x1 - x0).hypot(y1 - y0)
            } else {
                0.0
            };
            if d.is_finite() && d > 1e-12 {
                d
            } else {
                median_text_height.map(|h| h * 200.0).unwrap_or(1.0)
            }
        });
    let eff_med_h = median_text_height
        .filter(|&h| h.is_finite() && h > 1e-12)
        .unwrap_or_else(|| (sheet_diag * 0.005).max(1e-9));

    let total_layered_ents: usize = state.layer_distribution.values().sum();
    let zero_layer_ents = state.layer_distribution.get("0").copied().unwrap_or(0);
    let zero_layer_ratio = if total_layered_ents == 0 {
        0.0
    } else {
        (zero_layer_ents as f64) / (total_layered_ents as f64)
    };
    let mut ranked_styles: Vec<((i16, i32, String), StyleSamples)> =
        state.styles.into_iter().collect();
    ranked_styles.sort_by(|a, b| b.1.count.cmp(&a.1.count));
    ranked_styles.truncate(16);
    let need_cluster_ratios =
        questions.is_none() || (zero_layer_ratio >= 0.70 && ranked_styles.len() >= 2);
    let zero_layer_style_histogram: Vec<ZeroLayerStyleCluster> = ranked_styles
        .into_iter()
        .map(|((aci_color, lw_100, linetype), samples)| {
            let entity_count = samples.count;
            let (parallel_pair_ratio, long_line_ratio) = if need_cluster_ratios {
                compute_cluster_segment_ratios(&samples.segments, sheet_diag, eff_med_h)
            } else {
                (0.0, 0.0)
            };
            ZeroLayerStyleCluster {
                aci_color,
                lineweight_bucket_mm: (lw_100 as f64) / 100.0,
                linetype,
                entity_count,
                parallel_pair_ratio,
                long_line_ratio,
            }
        })
        .collect();

    let median_dim_ratio = signals.median_dim_ratio.or_else(|| {
        if state.dim_ratios.is_empty() {
            None
        } else {
            state.dim_ratios.sort_by(|a, b| a.total_cmp(b));
            Some(state.dim_ratios[state.dim_ratios.len() / 2])
        }
    });

    let gap_histogram = state
        .open
        .segments
        .as_deref()
        .zip(gap_unit)
        .map(|(segments, scale)| compute_open_gap_histogram(segments, scale))
        .unwrap_or_default();

    let frames_brief = signals.frames_brief.clone();
    let detected_frame_count = frames_brief.len();

    let custom_classes: Vec<String> = if let Some(d) = doc {
        collect_proxy_custom_classes(d)
    } else {
        let enabler_reg = crate::plugin_host::default_enabler_registry();
        scene
            .doc_meta
            .custom_classes
            .iter()
            .filter(|name| {
                enabler_reg.lookup(name, name).is_some()
                    || name.to_ascii_uppercase().contains("PROXY")
            })
            .cloned()
            .take(32)
            .collect()
    };

    let dwg_codepage = scene.doc_meta.code_page.clone();

    // Missing underlays (PDF/DWF/DGN) resolved from scene.doc_meta.underlay_paths
    // relative to the host drawing directory.
    let missing_underlays =
        resolve_missing_underlays(&scene.doc_meta.underlay_paths, signals.file_path.as_deref());

    let r14_high_byte_suspicion = scene.doc_meta.r14_high_byte_suspicion;
    let degraded_reasons = scene.degraded_reasons();

    let mut view = SceneSummaryView {
        sheet_bbox,
        insunits,
        calibrating_dim_stats: CalibratedDimStats {
            total_dims: state.dim_count,
            overridden_dims: signals.overridden_dims,
            median_dim_ratio,
            calibrated_unit_hint: signals.calibrated_unit_hint.clone(),
            has_untoleranced_dims: state.has_untoleranced_dims,
            has_general_tolerance_note: state.has_general_tolerance_note,
            has_seismic_grade_note: state.has_seismic_grade_note,
            has_concrete_grade_note: state.has_concrete_grade_note,
        },
        median_text_height,
        layer_distribution: state.layer_distribution,
        zero_layer_style_histogram,
        gap_histogram,
        anonymous_block_frequency: state.anonymous_block_frequency,
        missing_shx_fonts: signals.missing_shx_fonts.clone(),
        blocked_xrefs: signals.blocked_xrefs.clone(),
        missing_underlays,
        dwg_codepage,
        r14_high_byte_suspicion,
        detected_frame_count,
        frames_brief,
        headerless_titleblock_cells: signals.headerless_titleblock_cells.clone(),
        text_count: state.text_count,
        stroke_cluster_count: match (doc, questions.is_none() && state.text_count <= 3) {
            (Some(d), true) => detect_exploded_stroke_text(d, &StrokeOcrConfig::default())
                .candidate_text_rois
                .len(),
            _ => 0,
        },
        domain_scores: BTreeMap::new(),
        custom_classes,
        degraded_reasons,
    };
    if need_domain {
        view.domain_scores = crate::plugin_host::default_domain_analyzer_registry().score_all(&view);
    }
    view
}

fn collect_proxy_custom_classes(doc: &CadDocument) -> Vec<String> {
    let enabler_reg = crate::plugin_host::default_enabler_registry();
    doc.classes
        .iter()
        .filter(|c| {
            enabler_reg.lookup(&c.dxf_name, &c.cpp_class_name).is_some()
                || c.dxf_name.to_ascii_uppercase().contains("PROXY")
        })
        .map(|c| c.dxf_name.clone())
        .take(32)
        .collect()
}

fn resolve_missing_underlays(underlay_paths: &[String], file_path: Option<&Path>) -> Vec<String> {
    let mut missing = Vec::new();
    let host_dir = file_path.and_then(|p| p.parent());
    for raw in underlay_paths {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let p = Path::new(raw);
        let exists = p.is_file()
            || host_dir.is_some_and(|dir| {
                dir.join(raw).is_file()
                    || raw
                        .replace('\\', "/")
                        .rsplit('/')
                        .find(|seg| !seg.is_empty())
                        .is_some_and(|bn| {
                            dir.join(bn).is_file()
                                || ["underlays", "pdf", "assets", "xrefs"]
                                    .iter()
                                    .any(|sub| dir.join(sub).join(bn).is_file())
                        })
            });
        if !exists && !missing.iter().any(|x| x == raw) {
            missing.push(raw.to_string());
        }
    }
    missing
}

/// Lightweight [`SceneSummaryView`] backed directly by `CadDocument` metadata without expanding
/// blocks or running spatial/wipeout passes (`VerbKind::Render` only triggers Scenario 8).
fn build_light_diagnostic_summary(
    doc: &CadDocument,
    signals: &SceneSummarySignals,
    need_domain: bool,
) -> SceneSummaryView {
    let meta = crate::scene_ir::DocDiagnosticMeta::from_doc_raw(doc);
    let missing_underlays =
        resolve_missing_underlays(&meta.underlay_paths, signals.file_path.as_deref());
    let custom_classes = collect_proxy_custom_classes(doc);
    let frames_brief = signals.frames_brief.clone();
    let detected_frame_count = frames_brief.len();
    let mut view = SceneSummaryView {
        sheet_bbox: signals.sheet_bbox,
        insunits: doc.header.insertion_units,
        calibrating_dim_stats: CalibratedDimStats {
            overridden_dims: signals.overridden_dims,
            median_dim_ratio: signals.median_dim_ratio,
            calibrated_unit_hint: signals.calibrated_unit_hint.clone(),
            ..CalibratedDimStats::default()
        },
        missing_shx_fonts: signals.missing_shx_fonts.clone(),
        blocked_xrefs: signals.blocked_xrefs.clone(),
        missing_underlays,
        dwg_codepage: meta.code_page,
        r14_high_byte_suspicion: meta.r14_high_byte_suspicion,
        detected_frame_count,
        frames_brief,
        headerless_titleblock_cells: signals.headerless_titleblock_cells.clone(),
        custom_classes,
        ..SceneSummaryView::default()
    };
    if need_domain {
        view.domain_scores = crate::plugin_host::default_domain_analyzer_registry().score_all(&view);
    }
    view
}

/// Build a [`SceneSummaryView`] from `doc` and strongly-typed [`SceneSummarySignals`],
/// reusing any request-scoped [`NormalizedScene`] or constructing one for the active layout.
pub fn build_scene_summary(
    doc: &CadDocument,
    signals: &SceneSummarySignals,
    questions: Option<VerbKind>,
    pack: Option<&RulePack>,
) -> SceneSummaryView {
    let layout_arg = resolve_summary_layout_arg(signals);
    if let Some(scene) = signals
        .file_path
        .as_deref()
        .and_then(Path::to_str)
        .and_then(|path_str| {
            crate::doc_loader::request_cached_scene(path_str, layout_arg, true)
                .or_else(|| crate::doc_loader::request_cached_scene(path_str, layout_arg, false))
        })
    {
        return build_scene_summary_from_scene(Some(doc), &scene, signals, questions, pack);
    }

    // `VerbKind::Render` elicitation only evaluates Scenario 8 (`missing_assets_or_encoding`);
    // bypass the expensive full `NormalizedScene` construction when not already cached.
    if matches!(questions, Some(VerbKind::Render)) {
        return build_light_diagnostic_summary(doc, signals, false);
    }

    // Reuse any unrotated scene already cached in `REQUEST_SNAPSHOT.doc_scene_cache` or
    // `ACTIVE_DOC_SCENES` (and build purely in-memory with `parent_path: None` on miss so
    // callers like `diff` never trigger duplicate disk XREF child parses).
    let built_scene = crate::doc_loader::request_or_build_unrotated_scene(doc, layout_arg).or_else(
        |_| {
            if layout_arg.eq_ignore_ascii_case("auto") {
                Err(String::new())
            } else {
                crate::doc_loader::request_or_build_unrotated_scene(doc, "auto")
            }
        },
    );

    if let Ok(scene) = built_scene {
        return build_scene_summary_from_scene(Some(doc), &scene, signals, questions, pack);
    }

    let need_domain = matches!(questions, None | Some(VerbKind::Measure | VerbKind::Audit));
    build_light_diagnostic_summary(doc, signals, need_domain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::EntityType;

    #[test]
    fn measure_calibration_names_the_base_unit_of_a_unitless_drawing() {
        let hint = |unit: Option<&str>, m: Option<f64>| {
            SceneSummarySignals::from_measure_units(None, Some("Model"), unit, m).calibrated_unit_hint
        };
        assert_eq!(hint(Some("Unitless"), Some(0.01)).as_deref(), Some("cm"));
        assert_eq!(hint(Some("Unitless"), Some(0.001)).as_deref(), Some("mm"));
        assert_eq!(hint(Some("Unitless"), Some(0.0254)).as_deref(), Some("inch"));
        assert_eq!(hint(None, Some(0.05)).as_deref(), Some("0.05 m/unit"));
        assert_eq!(hint(Some("Millimeters"), Some(0.05)).as_deref(), Some("Millimeters"));
        for uncalibrated in [None, Some(0.0), Some(-0.01), Some(f64::NAN), Some(f64::INFINITY)] {
            assert_eq!(hint(Some("Unitless"), uncalibrated), None, "{uncalibrated:?}");
        }
    }

    #[test]
    fn takeoff_calibration_is_dropped_when_inferred_or_unusable() {
        assert_eq!(takeoff_calibrated_m_per_unit(10.0, false), Some(0.01));
        assert_eq!(takeoff_calibrated_m_per_unit(1.0, false), Some(0.001));
        assert_eq!(takeoff_calibrated_m_per_unit(10.0, true), None, "an inferred unit is no calibration");
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(takeoff_calibrated_m_per_unit(bad, false), None, "{bad:?}");
        }
    }

    #[test]
    fn calibrated_unitless_measure_is_not_asked_for_its_base_unit() {
        use acadrust::entities::Line;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 0;
        for (a, b, c, d) in [
            (0.0, 0.0, 600.0, 0.0),
            (600.0, 0.0, 600.0, 400.0),
            (600.0, 400.0, 0.0, 400.0),
            (0.0, 400.0, 0.0, 0.0),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(a, b, 0.0, c, d, 0.0)))
                .unwrap();
        }
        let pack = RulePack::default();
        let asks_base_unit = |m: Option<f64>| {
            let signals =
                SceneSummarySignals::from_measure_units(None, Some("Model"), Some("Unitless"), m);
            evaluate_elicitation(VerbKind::Measure, &doc, &signals, &pack)
                .is_some_and(|out| out.questions.iter().any(|q| q.id == "base_unit"))
        };
        assert!(asks_base_unit(None), "an uncalibrated unitless drawing still needs its base unit");
        assert!(!asks_base_unit(Some(0.01)), "a calibrated scale already answers base_unit");
    }

    #[test]
    fn question_summaries_match_full_plugin_view_for_all_verbs() {
        use acadrust::entities::Line;
        use acadrust::types::Color;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 0;
        for i in 0..13 {
            let x = 50.0 + f64::from(i) * 5.5;
            for (a, b, c, d) in [
                (x, 120.0, x, 125.0),
                (x, 125.0, x + 3.5, 125.0),
                (x, 122.5, x + 2.8, 122.5),
                (x, 120.0, x + 3.5, 120.0),
            ] {
                let mut line = Line::from_coords(a, b, 0.0, c, d, 0.0);
                line.common.color = Color::from_index(1 + i % 2);
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
        }
        let signals = SceneSummarySignals {
            missing_shx_fonts: vec!["unavailable.shx".into()],
            frames_brief: vec![
                FrameSummaryBrief {
                    frame_id: "frame_1".into(),
                    bbox: [0.0, 0.0, 10.0, 10.0],
                    title_hint: None,
                },
                FrameSummaryBrief {
                    frame_id: "frame_2".into(),
                    bbox: [12.0, 0.0, 22.0, 10.0],
                    title_hint: None,
                },
            ],
            ..SceneSummarySignals::default()
        };
        let pack = RulePack::default();
        let full = build_scene_summary(&doc, &signals, None, Some(&pack));
        assert_eq!(full.stroke_cluster_count, 1);
        assert_eq!(full.zero_layer_style_histogram.len(), 2);
        assert!(!full.domain_scores.is_empty());
        for verb in [
            VerbKind::Inspect,
            VerbKind::Query,
            VerbKind::Measure,
            VerbKind::Render,
            VerbKind::Audit,
            VerbKind::Diff,
            VerbKind::Annotate,
        ] {
            let view = build_scene_summary(&doc, &signals, Some(verb), Some(&pack));
            assert_eq!(view.stroke_cluster_count, 0);
            if matches!(verb, VerbKind::Measure | VerbKind::Audit) {
                assert_eq!(view.gap_histogram, full.gap_histogram);
                assert_eq!(view.domain_scores, full.domain_scores);
            } else {
                assert!(view.gap_histogram.is_empty() && view.domain_scores.is_empty());
            }
            let expected = diagnose_scene_ambiguities_with_pack(verb, &full, &pack);
            assert!(expected.is_some(), "{verb:?}");
            assert_eq!(
                evaluate_elicitation(verb, &doc, &signals, &pack),
                expected,
                "{verb:?}"
            );
        }
    }

    #[test]
    fn gap_buckets_keep_physical_size_and_reject_unverified_hints() {
        use acadrust::entities::Line;
        for code in (1..=24).chain([0, -1, 25]) {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = code;
            let factor = crate::DrawingScaleContext::insunits_scale_to_mm(code);
            let scale = factor.unwrap_or(1.0);
            for (a, b) in [(-3000.0, 0.0), (0.8, 3000.0), (3900.0, 8000.0)] {
                let line = Line::from_coords(a / scale, 0.0, 0.0, b / scale, 0.0, 0.0);
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
            let signals = SceneSummarySignals {
                calibrated_unit_hint: Some("mm".into()),
                ..SceneSummarySignals::default()
            };
            let view = build_scene_summary(&doc, &signals, None, None);
            let gaps: Vec<_> = view
                .gap_histogram
                .iter()
                .map(|b| (b.gap_min, b.count))
                .collect();
            if factor.is_some() {
                assert_eq!(gaps, [(0.05, 1), (600.0, 1)], "unit {code}");
            } else {
                assert!(gaps.is_empty(), "unit {code}");
            }
        }
    }

    #[test]
    fn test_p1_real_layer0_ratios_gap_histogram_and_dim_stats() {
        use acadrust::entities::{Dimension, DimensionAligned, Line, Text};
        use acadrust::types::{Color, LineWeight, Vector3};

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm

        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 2000.0, 0.0),
            (0.0, 200.0, 2000.0, 200.0),
            (2900.0, 0.0, 5000.0, 0.0),
            (2900.0, 200.0, 5000.0, 200.0),
            (0.0, 3000.0, 5000.0, 3000.0),
            (0.0, 3200.0, 5000.0, 3200.0),
        ] {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = "0".into();
            l.common.color = Color::from_index(7);
            l.common.line_weight = LineWeight::W0_35;
            l.common.linetype = "CONTINUOUS".into();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
        for (x0, y0, x1, y1) in [
            (100.0, 1000.0, 500.0, 1000.0),
            (501.2, 1000.0, 900.0, 1000.0),
        ] {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = "0".into();
            l.common.color = Color::from_index(7);
            l.common.line_weight = LineWeight::W0_35;
            l.common.linetype = "CONTINUOUS".into();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
        for y in [500.0, 1500.0, 2500.0] {
            let mut l = Line::from_coords(-200.0, y, 0.0, 5200.0, y, 0.0);
            l.common.layer = "0".into();
            l.common.color = Color::from_index(1);
            l.common.line_weight = LineWeight::W0_15;
            l.common.linetype = "CENTER".into();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }

        let mut t = Text::default();
        t.value = "ROOM A".into();
        t.height = 200.0;
        t.insertion_point = Vector3::new(1000.0, 1500.0, 0.0);
        doc.add_entity(EntityType::Text(t)).unwrap();

        let mut da = DimensionAligned::default();
        da.base.definition_point = Vector3::new(1000.0, 0.0, 0.0);
        da.first_point = Vector3::new(0.0, 0.0, 0.0);
        da.second_point = Vector3::new(1000.0, 0.0, 0.0);
        da.base.actual_measurement = 1000.0;
        da.base.text = "1000".into();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(da))))
            .unwrap();

        let view = build_scene_summary(&doc, &SceneSummarySignals::default(), None, None);

        let white_cluster = view
            .zero_layer_style_histogram
            .iter()
            .find(|c| c.aci_color == 7)
            .expect("white layer-0 cluster");
        assert!(
            white_cluster.parallel_pair_ratio >= 0.70,
            "expected white wall parallel_pair_ratio >= 0.70, got {}",
            white_cluster.parallel_pair_ratio
        );

        let red_cluster = view
            .zero_layer_style_histogram
            .iter()
            .find(|c| c.aci_color == 1)
            .expect("red layer-0 cluster");
        assert!(
            red_cluster.long_line_ratio >= 0.90,
            "expected red axis long_line_ratio >= 0.90, got {}",
            red_cluster.long_line_ratio
        );

        assert!(
            view.gap_histogram
                .iter()
                .any(|b| b.gap_max <= 2.5 && b.count >= 1),
            "expected micro-gap bucket in gap_histogram: {:?}",
            view.gap_histogram
        );
        assert!(
            view.gap_histogram
                .iter()
                .any(|b| b.gap_min >= 600.0 && b.count >= 1),
            "expected doorway-gap bucket in gap_histogram: {:?}",
            view.gap_histogram
        );
        assert!(view.calibrating_dim_stats.has_untoleranced_dims);
        assert!(
            view.calibrating_dim_stats
                .median_dim_ratio
                .map(|r| (r - 1.0).abs() < 1e-3)
                .unwrap_or(false),
            "expected median_dim_ratio ~= 1.0, got {:?}",
            view.calibrating_dim_stats.median_dim_ratio
        );
    }

    #[cfg(feature = "domain-packs")]
    #[test]
    fn test_p1_domain_analyzers_and_diesel_field_decode_ctx_wiring() {
        use acadrust::entities::Text;
        use acadrust::objects::{Dictionary, Field, ObjectType};
        use acadrust::types::Vector3;

        let reg = crate::domains::default_domain_analyzer_registry();
        assert_eq!(reg.len(), 3);
        let mut aec_view = SceneSummaryView::default();
        aec_view.custom_classes.push("TCH_WALL".into());
        aec_view.layer_distribution.insert("A-WALL".into(), 120);
        let scores = reg.score_all(&aec_view);
        assert!(scores["aec"] >= 0.80, "expected high AEC score: {scores:?}");
        let mut elicit = cad_plugin_api::ElicitationCollector::new(VerbKind::Audit);
        let aec_out = reg
            .analyze_domain("aec", &aec_view, &RulePack::default(), &mut elicit)
            .expect("aec analyzer output");
        assert_eq!(aec_out.domain_id(), "aec");
        let aec_wire = serde_json::to_value(&aec_out).expect("serialize aec report");
        assert_eq!(aec_wire["domain"], "aec");

        let mut doc = CadDocument::new();
        let mut txt = Text::default();
        txt.value = "####".into();
        txt.height = 5.0;
        txt.insertion_point = Vector3::new(10.0, 20.0, 0.0);
        let txt_h = doc.add_entity(EntityType::Text(txt)).unwrap();

        let field_h = doc.allocate_handle();
        let xdict_h = doc.allocate_handle();

        let mut field = Field::default();
        field.handle = field_h;
        field.owner = xdict_h;
        field.evaluator_id = "AcDiesel".into();
        field.code = r#"%<\AcDiesel $(upper,"pump room")>%"#.into();
        field.value_string = "####".into();
        doc.objects
            .insert(field_h, ObjectType::Field(Box::new(field)));

        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.owner = txt_h;
        xdict.entries.push(("ACAD_FIELD".into(), field_h));
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

        if let Some(EntityType::Text(t)) = doc.get_entity_mut(txt_h) {
            t.common.xdictionary_handle = Some(xdict_h);
        }

        crate::ensure_domain_hooks_registered();
        let ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
        let resolved = ctx.resolve_entity_field_text(
            &doc,
            Some(xdict_h),
            "",
            crate::decode_ctx::HostTextSyntax::SingleLine,
        );
        assert_eq!(
            resolved.as_deref(),
            Some("PUMP ROOM"),
            "DIESEL field must evaluate live and override stale #### cache"
        );
    }

    #[test]
    fn finalize_context_and_envelope_persists_before_serializing_source_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(tmp.path().join(".git")).expect("git boundary");
        let dwg = tmp.path().join("plan.dxf");
        std::fs::write(&dwg, "0\nEOF\n").expect("write dummy dxf");

        let pack = RulePack::from_json_str(r#"{"base_unit":"mm"}"#).expect("pack");
        let env = finalize_context_only(&EnvelopeFinalizeOpts {
            target_path: &dwg,
            source_file: None,
            pack: &pack,
            save_context: true,
            fields_filter: None,
        })
        .expect("finalize");

        let ca = env.context_applied.expect("context_applied present");
        let expected_path = tmp.path().join(".maiyulao-context.toml");
        assert!(expected_path.is_file(), "context toml must exist on disk");
        assert_eq!(
            ca.source_file.as_deref(),
            Some(expected_path.to_string_lossy().as_ref())
        );
        assert!(env.elicitation.is_none());
    }

    #[test]
    fn minsert_400_cells_expands_without_64_cap_and_oversized_propagates_degraded_reasons() {
        use acadrust::entities::{Insert, Line, Text};
        use acadrust::tables::BlockRecord;
        use acadrust::types::Vector3;

        // 1. 20x20 = 400 MINSERT cells: must expand all 400 cells (no legacy 64-cell truncation)
        //    and keep `degraded_reasons` empty (omitted from JSON).
        let mut doc_400 = CadDocument::new();
        doc_400.header.insertion_units = 4;
        let mut br = BlockRecord::new("GRID_CELL");
        let br_h = doc_400.allocate_handle();
        br.handle = br_h;
        doc_400.block_records.add(br).unwrap();

        let mut ln = Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        ln.common.owner_handle = br_h;
        doc_400.add_entity(EntityType::Line(ln)).unwrap();

        let mut txt = Text::default();
        txt.value = "COL".into();
        txt.height = 2.5;
        txt.insertion_point = Vector3::new(1.0, 1.0, 0.0);
        txt.common.owner_handle = br_h;
        doc_400.add_entity(EntityType::Text(txt)).unwrap();

        let mut ins = Insert::new("GRID_CELL", Vector3::new(0.0, 0.0, 0.0));
        ins.row_count = 20;
        ins.column_count = 20;
        ins.row_spacing = 10.0;
        ins.column_spacing = 10.0;
        doc_400.add_entity(EntityType::Insert(ins)).unwrap();

        let view_400 = build_scene_summary(&doc_400, &SceneSummarySignals::default(), None, None);
        assert_eq!(
            view_400.text_count, 400,
            "20x20 MINSERT must expand all 400 text cells without legacy 64-cell silent cap"
        );
        assert!(
            view_400.degraded_reasons.is_empty(),
            "in-bounds 20x20 MINSERT must not report degradation: {:?}",
            view_400.degraded_reasons
        );
        let wire_400 = serde_json::to_value(&view_400).expect("serialize clean summary");
        assert!(
            wire_400.get("degraded_reasons").is_none(),
            "empty degraded_reasons must be omitted via skip_serializing_if"
        );

        // 2. 205x2 = 410 MINSERT cells (> MAX_MINSERT_DIM = 200): clamps rows to 200 (400 cells)
        //    and MUST propagate `scene_entity_limit_truncated` into `SceneSummaryView.degraded_reasons`.
        let mut doc_over = CadDocument::new();
        doc_over.header.insertion_units = 4;
        let mut br_over = BlockRecord::new("OVER_CELL");
        let br_over_h = doc_over.allocate_handle();
        br_over.handle = br_over_h;
        doc_over.block_records.add(br_over).unwrap();

        let mut txt_over = Text::default();
        txt_over.value = "TAG".into();
        txt_over.height = 2.0;
        txt_over.insertion_point = Vector3::new(0.5, 0.5, 0.0);
        txt_over.common.owner_handle = br_over_h;
        doc_over.add_entity(EntityType::Text(txt_over)).unwrap();

        let mut ins_over = Insert::new("OVER_CELL", Vector3::new(0.0, 0.0, 0.0));
        ins_over.row_count = 205;
        ins_over.column_count = 2;
        ins_over.row_spacing = 10.0;
        ins_over.column_spacing = 10.0;
        doc_over.add_entity(EntityType::Insert(ins_over)).unwrap();

        let view_over = build_scene_summary(&doc_over, &SceneSummarySignals::default(), None, None);
        assert_eq!(
            view_over.text_count, 400,
            "205x2 MINSERT should expand up to MAX_MINSERT_DIM*2=400 cells (not 64)"
        );
        assert!(
            view_over
                .degraded_reasons
                .iter()
                .any(|r| r == "scene_entity_limit_truncated"),
            "oversized MINSERT must propagate truncation reason: {:?}",
            view_over.degraded_reasons
        );
        let wire_over = serde_json::to_value(&view_over).expect("serialize degraded summary");
        assert!(
            wire_over["degraded_reasons"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "scene_entity_limit_truncated")),
            "degraded_reasons must serialize into SceneSummaryView JSON: {wire_over}"
        );

        // 3. Self-referential block cycle MUST propagate `block_cycle_refs(1)`.
        let mut cyc_doc = CadDocument::new();
        let mut cyc_br = BlockRecord::new("SELF_LOOP");
        let cyc_h = cyc_doc.allocate_handle();
        cyc_br.handle = cyc_h;
        cyc_doc.block_records.add(cyc_br).unwrap();
        let mut self_ins = Insert::new("SELF_LOOP", Vector3::new(0.0, 0.0, 0.0));
        self_ins.common.owner_handle = cyc_h;
        cyc_doc.add_entity(EntityType::Insert(self_ins)).unwrap();
        cyc_doc
            .add_entity(EntityType::Insert(Insert::new(
                "SELF_LOOP",
                Vector3::new(0.0, 0.0, 0.0),
            )))
            .unwrap();
        let view_cyc = build_scene_summary(&cyc_doc, &SceneSummarySignals::default(), None, None);
        assert!(
            view_cyc
                .degraded_reasons
                .iter()
                .any(|r| r.starts_with("block_cycle_refs(")),
            "cyclic block must propagate block_cycle_refs reason: {:?}",
            view_cyc.degraded_reasons
        );
    }

    #[test]
    fn wipeout_occluded_text_excluded_from_scene_summary() {
        use acadrust::entities::{Text, Wipeout};
        use acadrust::types::{Vector2, Vector3};

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;

        let mut hidden_txt = Text::default();
        hidden_txt.value = "C30 OLD".into();
        hidden_txt.height = 2.0;
        hidden_txt.insertion_point = Vector3::new(10.0, 10.0, 0.0);
        doc.add_entity(EntityType::Text(hidden_txt)).unwrap();

        let mask = [
            Vector2::new(0.0, 0.0),
            Vector2::new(40.0, 0.0),
            Vector2::new(40.0, 40.0),
            Vector2::new(0.0, 40.0),
            Vector2::new(0.0, 0.0),
        ];
        doc.add_entity(EntityType::Wipeout(Wipeout::polygonal(&mask, 0.0)))
            .unwrap();

        let mut live_txt = Text::default();
        live_txt.value = "LIVE NOTE".into();
        live_txt.height = 2.0;
        live_txt.insertion_point = Vector3::new(100.0, 10.0, 0.0);
        doc.add_entity(EntityType::Text(live_txt)).unwrap();

        let view = build_scene_summary(&doc, &SceneSummarySignals::default(), None, None);
        assert_eq!(
            view.text_count, 1,
            "WIPEOUT-occluded text must be excluded from SceneSummaryView.text_count"
        );
        assert!(
            !view.calibrating_dim_stats.has_concrete_grade_note,
            "occluded C30 note must not pollute concrete grade detection"
        );
    }

    #[test]
    fn dim_text_has_tolerance_requires_word_boundaries_for_min_max() {
        for pos in ["10 ± 0.1", "20%%P0.05", "10 MIN", "10.5 MAX.", "MIN/MAX 50", "10MIN", "H7/g6 20H7"] {
            assert!(dim_text_has_tolerance(pos), "expected tolerance match for {pos:?}");
        }
        for neg in ["", "ALUMINUM", "ADMIN", "NOMINAL", "MINERAL WOOL", "CLIMAX", "MAXIMUM 20", "100"] {
            assert!(!dim_text_has_tolerance(neg), "unexpected false positive for {neg:?}");
        }
    }

    #[test]
    fn render_elicitation_skips_full_scene_build_and_preserves_scenario_8() {
        use acadrust::entities::{Text, UnderlayType};
        use acadrust::objects::{ObjectType, UnderlayDefinition};
        use acadrust::DxfVersion;

        let mut doc = CadDocument::new();
        doc.version = DxfVersion::AC1014;
        doc.header.code_page = "ANSI_1252".into();

        let def_h = doc.allocate_handle();
        let mut def = UnderlayDefinition::new(UnderlayType::Pdf);
        def.handle = def_h;
        def.file_path = "missing_site_plan.pdf".into();
        doc.objects.insert(def_h, ObjectType::UnderlayDefinition(def));

        for (i, txt) in ["\u{00C4}\u{00D6}A", "\u{00DC}\u{00DF}B"].iter().enumerate() {
            let mut t = Text::default();
            t.value = (*txt).into();
            t.height = 5.0;
            t.insertion_point = acadrust::types::Vector3::new((i as f64) * 20.0, 0.0, 0.0);
            doc.add_entity(EntityType::Text(t)).unwrap();
        }

        let signals = SceneSummarySignals {
            missing_shx_fonts: vec!["hztxt.shx".into()],
            blocked_xrefs: vec!["missing_xref.dwg".into()],
            ..SceneSummarySignals::default()
        };
        let pack = RulePack::default();
        let full = build_scene_summary(&doc, &signals, None, Some(&pack));
        let fast_render = build_scene_summary(&doc, &signals, Some(VerbKind::Render), Some(&pack));

        assert_eq!(fast_render.missing_underlays, full.missing_underlays);
        assert_eq!(fast_render.dwg_codepage, full.dwg_codepage);
        assert_eq!(fast_render.r14_high_byte_suspicion, full.r14_high_byte_suspicion);
        assert_eq!(fast_render.missing_shx_fonts, full.missing_shx_fonts);
        assert_eq!(fast_render.blocked_xrefs, full.blocked_xrefs);

        let expected = diagnose_scene_ambiguities_with_pack(VerbKind::Render, &full, &pack);
        let actual = evaluate_elicitation(VerbKind::Render, &doc, &signals, &pack);
        assert_eq!(actual, expected);
        assert!(actual.is_some());
    }
}
