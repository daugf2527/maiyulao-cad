//! B1: L1 -> L2 Read-Only Semantic Domain Analyzer Trait (`DomainAnalyzer`)
//! and read-only scene summary DTOs (`SceneSummaryView`).
//!
//! Domain analyzers borrow an immutable [`SceneSummaryView`] and [`RulePack`],
//! emit structured JSON domain enrichments, and may push domain-specific
//! [`crate::elicitation::ElicitationQuestion`] items into an
//! [`ElicitationCollector`] without ever mutating kernel geometry.

use crate::elicitation::ElicitationCollector;
use crate::rule_pack::RulePack;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Calibrated dimension & engineering-standard note statistics observed in a scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CalibratedDimStats {
    pub total_dims: usize,
    pub overridden_dims: usize,
    /// Median ratio of `measured_text_value / geometric_cad_length`, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_dim_ratio: Option<f64>,
    /// Explicit unit inferred from calibrated dimensions or explicit unit suffixes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_unit_hint: Option<String>,
    /// True if untoleranced mechanical dimensions were observed.
    #[serde(default)]
    pub has_untoleranced_dims: bool,
    /// True if a `GB/T 1804` or `ISO 2768` general tolerance note was found.
    #[serde(default)]
    pub has_general_tolerance_note: bool,
    /// True if an architectural/structural seismic grade note was found.
    #[serde(default)]
    pub has_seismic_grade_note: bool,
    /// True if a concrete strength grade (e.g. C30) note was found.
    #[serde(default)]
    pub has_concrete_grade_note: bool,
}

/// One style cluster detected on layer `"0"` (for dirty drawings where all entities sit on layer 0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZeroLayerStyleCluster {
    pub aci_color: i16,
    /// Quantized lineweight bucket in millimeters (e.g. `0.13`, `0.25`, `0.35`, `0.50`).
    pub lineweight_bucket_mm: f64,
    pub linetype: String,
    pub entity_count: usize,
    /// Fraction `[0.0..=1.0]` of segments in this cluster forming parallel double-line pairs.
    pub parallel_pair_ratio: f64,
    /// Optional fraction `[0.0..=1.0]` of long spanning lines (useful for axis grid detection).
    #[serde(default)]
    pub long_line_ratio: f64,
}

/// One bucket in the open-segment endpoint gap histogram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GapHistogramBucket {
    /// Lower bound of gap size in CAD units (or mm if normalized).
    pub gap_min: f64,
    /// Upper bound of gap size in CAD units (or mm if normalized).
    pub gap_max: f64,
    pub count: usize,
    /// Fraction `[0.0..=1.0]` of gaps occurring between parallel double-line walls (e.g. doorway openings).
    #[serde(default)]
    pub between_parallel_lines_ratio: f64,
}

/// Frequency & metadata for an anonymous/pasted block (`A$C*` or unresolved `*U*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AnonymousBlockStat {
    pub count: usize,
    /// Whether this block name/geometry already matched a legend entry.
    #[serde(default)]
    pub matched_legend: bool,
    /// Optional `[width, height]` in CAD world units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox_size: Option<[f64; 2]>,
    /// Optional path to a rendered mini-icon preview image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
}

/// Compact summary of one detected sheet frame in a multi-frame drawing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameSummaryBrief {
    pub frame_id: String,
    pub bbox: [f64; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_hint: Option<String>,
}

/// Read-only geometric & structural summary of a canonical CAD scene.
///
/// Consumed by [`DomainAnalyzer`] plugins and the epistemic elicitation engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SceneSummaryView {
    /// Sheet bounding box `[xmin, ymin, xmax, ymax]` in CAD world units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_bbox: Option<[f64; 4]>,
    /// Raw `$INSUNITS` DXF header code (`0` = unitless, `1` = inch, `2` = foot, `4` = mm, `5` = cm, `6` = m).
    #[serde(default)]
    pub insunits: i16,
    /// Calibrated dimension & note statistics.
    #[serde(default)]
    pub calibrating_dim_stats: CalibratedDimStats,
    /// Median physical text height in CAD world units (used in Bayesian unit posterior).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_text_height: Option<f64>,
    /// Entity counts keyed by layer name.
    #[serde(default)]
    pub layer_distribution: BTreeMap<String, usize>,
    /// Style clusters discovered on layer `"0"`.
    #[serde(default)]
    pub zero_layer_style_histogram: Vec<ZeroLayerStyleCluster>,
    /// Open-segment gap histogram (in effective mm when unit known/inferred, or CAD units).
    #[serde(default)]
    pub gap_histogram: Vec<GapHistogramBucket>,
    /// Frequency stats for anonymous blocks (`A$C*`, `*U*`, etc.).
    #[serde(default)]
    pub anonymous_block_frequency: BTreeMap<String, AnonymousBlockStat>,
    /// Missing `.shx` vector font filenames referenced by styles.
    #[serde(default)]
    pub missing_shx_fonts: Vec<String>,
    /// External XREFs blocked by sandbox or missing on disk.
    #[serde(default)]
    pub blocked_xrefs: Vec<String>,
    /// Missing PDF/DGN/DWF underlays.
    #[serde(default)]
    pub missing_underlays: Vec<String>,
    /// Raw `$DWGCODEPAGE` header string (e.g. `"ANSI_1252"`, `"ANSI_936"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwg_codepage: Option<String>,
    /// True if legacy R14/R2000 drawing with `ANSI_1252` contains high-byte sequences (`>= 0x80`).
    #[serde(default)]
    pub r14_high_byte_suspicion: bool,
    /// Number of detected drawing frames.
    #[serde(default)]
    pub detected_frame_count: usize,
    /// Optional brief index of detected frames.
    #[serde(default)]
    pub frames_brief: Vec<FrameSummaryBrief>,
    /// Raw cell texts found in a minimal title block lacking recognized header keywords.
    #[serde(default)]
    pub headerless_titleblock_cells: Vec<String>,
    /// Total number of native text entities (`TEXT` / `MTEXT` / `ATTRIB`).
    #[serde(default)]
    pub text_count: usize,
    /// Count of dense short-stroke clusters (indicator of exploded stroke-font text when `text_count == 0`).
    #[serde(default)]
    pub stroke_cluster_count: usize,
    /// Optional pre-scored domain posterior probabilities keyed by domain ID.
    #[serde(default)]
    pub domain_scores: BTreeMap<String, f32>,
    /// Custom DXF/C++ class names present in the drawing (e.g. `TCH_WALL`, `AECC_TIN_SURFACE`).
    #[serde(default)]
    pub custom_classes: Vec<String>,
    /// Upstream scene degradation reasons propagated verbatim from `NormalizedScene`
    /// (e.g. MINSERT truncation, block depth/cycle limits, missing XREFs, spline/projection errors).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
}

impl SceneSummaryView {
    /// Total entity count across all layers in `layer_distribution`.
    pub fn total_layer_entities(&self) -> usize {
        self.layer_distribution.values().copied().sum()
    }

    /// Fraction `[0.0..=1.0]` of entities placed on layer `"0"`.
    pub fn zero_layer_ratio(&self) -> f64 {
        let total = self.total_layer_entities();
        if total == 0 {
            return 0.0;
        }
        let zero_count = self.layer_distribution.get("0").copied().unwrap_or(0);
        zero_count as f64 / total as f64
    }

    /// Width and height `(w, h)` of `sheet_bbox` if finite and positive.
    pub fn sheet_dimensions(&self) -> Option<(f64, f64)> {
        let [x0, y0, x1, y1] = self.sheet_bbox?;
        let w = (x1 - x0).abs();
        let h = (y1 - y0).abs();
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            Some((w, h))
        } else {
            None
        }
    }
}

/// Strict evidence specificity tier for deterministic domain auto-detection (`#278`).
///
/// Confidence is mapped monotonically from `(top_tier, corroboration)` rather than summing
/// ad-hoc floating-point magic weights, guaranteeing that no combination of weaker metadata
/// signals can outvote a higher-specificity structural cue:
///   - `AuxiliaryMetadata` (Tier 3): `0.25` (1 cue) .. `0.35` (2+ cues)
///   - `GeometricAnnotation` (Tier 2): `0.60` (1 cue) .. `0.75` (corroborated)
///   - `StrongStructural` (Tier 1): `0.85` (1 cue) .. `0.95` (1 lower tier) .. `1.00` (both lower tiers)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTier {
    AuxiliaryMetadata = 1,
    GeometricAnnotation = 2,
    StrongStructural = 3,
}

/// Explainable, deterministic tiered domain detection result (`#278`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TieredDetection {
    pub top_tier: Option<EvidenceTier>,
    pub matched_signals: Vec<&'static str>,
    tier1_hits: usize,
    tier2_hits: usize,
    tier3_hits: usize,
}

impl TieredDetection {
    /// Evaluate an ordered slice of `(tier, signal_id, matched)` evidence predicates.
    pub fn from_signals(signals: &[(EvidenceTier, &'static str, bool)]) -> Self {
        let mut top_tier: Option<EvidenceTier> = None;
        let mut matched_signals = Vec::new();
        let (mut tier1_hits, mut tier2_hits, mut tier3_hits) = (0usize, 0usize, 0usize);
        for &(tier, id, matched) in signals {
            if !matched {
                continue;
            }
            matched_signals.push(id);
            top_tier = Some(match top_tier {
                Some(prev) if prev >= tier => prev,
                _ => tier,
            });
            match tier {
                EvidenceTier::StrongStructural => tier1_hits += 1,
                EvidenceTier::GeometricAnnotation => tier2_hits += 1,
                EvidenceTier::AuxiliaryMetadata => tier3_hits += 1,
            }
        }
        Self {
            top_tier,
            matched_signals,
            tier1_hits,
            tier2_hits,
            tier3_hits,
        }
    }

    /// Deterministic non-overlapping tier-to-confidence mapping in `[0.0, 1.0]`.
    pub fn confidence(&self) -> f32 {
        match self.top_tier {
            None => 0.0,
            Some(EvidenceTier::AuxiliaryMetadata) => {
                if self.tier3_hits >= 2 { 0.35 } else { 0.25 }
            }
            Some(EvidenceTier::GeometricAnnotation) => {
                if self.tier2_hits >= 2 || self.tier3_hits >= 1 {
                    0.75
                } else {
                    0.60
                }
            }
            Some(EvidenceTier::StrongStructural) => {
                match (self.tier2_hits > 0, self.tier3_hits > 0, self.tier1_hits >= 2) {
                    (true, true, _) | (_, _, true) => 1.00,
                    (true, false, false) | (false, true, false) => 0.95,
                    (false, false, false) => 0.85,
                }
            }
        }
    }

    /// Owned string copy of `matched_signals` for serialized analysis reports.
    pub fn signal_names(&self) -> Vec<String> {
        self.matched_signals.iter().map(|s| (*s).to_string()).collect()
    }
}

/// Structured read-only report emitted by the title-block domain analyzer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TitleblockAnalysisReport {
    pub detected_frame_count: usize,
    pub headerless_cells_count: usize,
    pub custom_alias_slots: Vec<String>,
    pub lexicon_ablation_enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_signals: Vec<String>,
}

/// Structured read-only report emitted by the AEC domain analyzer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AecAnalysisReport {
    pub score: f32,
    pub has_seismic_grade_note: bool,
    pub has_concrete_grade_note: bool,
    pub semantic_layers_configured: Vec<String>,
    pub zero_layer_ratio: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_signals: Vec<String>,
}

/// Structured read-only report emitted by the MCAD domain analyzer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McadAnalysisReport {
    pub score: f32,
    pub has_general_tolerance_note: bool,
    pub has_untoleranced_dims: bool,
    pub general_standard_context: Option<String>,
    pub projection_context: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_signals: Vec<String>,
}

/// Extensible report payload for third-party / custom [`DomainAnalyzer`] plugins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomDomainReport {
    pub domain: String,
    #[serde(default, flatten)]
    pub metrics: BTreeMap<String, Value>,
}

/// Object-safe strongly-typed output union for all [`DomainAnalyzer`] plugins.
///
/// Serializes with an internal `"domain"` tag matching the wire format of every built-in
/// domain analyzer while allowing third-party plugins to return [`CustomDomainReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "domain", rename_all = "lowercase")]
pub enum DomainAnalysisReport {
    Titleblock(TitleblockAnalysisReport),
    Aec(AecAnalysisReport),
    Mcad(McadAnalysisReport),
    #[serde(untagged)]
    Custom(CustomDomainReport),
}

impl DomainAnalysisReport {
    /// Return the stable domain identifier tag carried by this report.
    pub fn domain_id(&self) -> &str {
        match self {
            Self::Titleblock(_) => "titleblock",
            Self::Aec(_) => "aec",
            Self::Mcad(_) => "mcad",
            Self::Custom(report) => report.domain.as_str(),
        }
    }
}

/// Compile-time zero-copy read-only semantic analyzer plugin trait (L1 -> L2).
pub trait DomainAnalyzer: Send + Sync {
    /// Stable domain identifier (e.g. `"aec_arch"`, `"aec_struct"`, `"mcad_part"`, `"titleblock"`).
    fn domain_id(&self) -> &'static str;

    /// Compute geometric posterior confidence in `[0.0, 1.0]` that this domain applies.
    fn auto_detect_score(&self, scene: &SceneSummaryView) -> f32;

    /// Produce a strongly-typed read-only domain analysis report and optionally push
    /// ambiguities into `elicit`.
    fn analyze(
        &self,
        scene: &SceneSummaryView,
        pack: &RulePack,
        elicit: &mut ElicitationCollector,
    ) -> DomainAnalysisReport;
}

/// Deterministic registry of [`DomainAnalyzer`] plugins.
#[derive(Default)]
pub struct AnalyzerRegistry {
    analyzers: Vec<Box<dyn DomainAnalyzer>>,
}

impl AnalyzerRegistry {
    pub fn new() -> Self {
        Self {
            analyzers: Vec::new(),
        }
    }

    /// Register a domain analyzer deterministically (replaces existing entry with same `domain_id()`).
    pub fn register<A>(&mut self, analyzer: A)
    where
        A: DomainAnalyzer + 'static,
    {
        self.register_boxed(Box::new(analyzer));
    }

    /// Register a boxed domain analyzer.
    pub fn register_boxed(&mut self, analyzer: Box<dyn DomainAnalyzer>) {
        let id = analyzer.domain_id();
        if let Some(slot) = self
            .analyzers
            .iter_mut()
            .find(|existing| existing.domain_id() == id)
        {
            *slot = analyzer;
        } else {
            self.analyzers.push(analyzer);
        }
    }

    pub fn len(&self) -> usize {
        self.analyzers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.analyzers.is_empty()
    }

    pub fn domain_ids(&self) -> Vec<&'static str> {
        self.analyzers.iter().map(|a| a.domain_id()).collect()
    }

    /// Evaluate `auto_detect_score` for every registered analyzer, clamped to `[0.0, 1.0]`.
    pub fn score_all(&self, scene: &SceneSummaryView) -> BTreeMap<String, f32> {
        let mut scores = BTreeMap::new();
        for analyzer in &self.analyzers {
            let raw = analyzer.auto_detect_score(scene);
            let clamped = if raw.is_finite() {
                raw.clamp(0.0, 1.0)
            } else {
                0.0
            };
            scores.insert(analyzer.domain_id().to_string(), clamped);
        }
        scores
    }

    /// Look up an analyzer by `domain_id`.
    pub fn get(&self, domain_id: &str) -> Option<&dyn DomainAnalyzer> {
        self.analyzers
            .iter()
            .find(|a| a.domain_id().eq_ignore_ascii_case(domain_id))
            .map(|a| a.as_ref())
    }

    /// Execute a specific domain analyzer if registered.
    pub fn analyze_domain(
        &self,
        domain_id: &str,
        scene: &SceneSummaryView,
        pack: &RulePack,
        elicit: &mut ElicitationCollector,
    ) -> Option<DomainAnalysisReport> {
        self.get(domain_id)
            .map(|analyzer| analyzer.analyze(scene, pack, elicit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiered_detection_enforces_strict_tier_dominance() {
        // Even stacking EVERY Tier 2 + Tier 3 signal must stay strictly below a single Tier 1 cue.
        let stacked_lower = TieredDetection::from_signals(&[
            (EvidenceTier::StrongStructural, "t1.a", false),
            (EvidenceTier::GeometricAnnotation, "t2.a", true),
            (EvidenceTier::GeometricAnnotation, "t2.b", true),
            (EvidenceTier::GeometricAnnotation, "t2.c", true),
            (EvidenceTier::AuxiliaryMetadata, "t3.a", true),
            (EvidenceTier::AuxiliaryMetadata, "t3.b", true),
        ]);
        let single_strong = TieredDetection::from_signals(&[
            (EvidenceTier::StrongStructural, "t1.a", true),
        ]);
        assert!(
            stacked_lower.confidence() < single_strong.confidence(),
            "lower tiers ({}) must never outvote single Tier 1 cue ({})",
            stacked_lower.confidence(),
            single_strong.confidence()
        );
        assert!(single_strong.confidence() >= 0.85);
        assert_eq!(single_strong.matched_signals, vec!["t1.a"]);

        // Stacking multiple Tier 3 metadata cues must stay strictly below a single Tier 2 cue.
        let stacked_meta = TieredDetection::from_signals(&[
            (EvidenceTier::AuxiliaryMetadata, "t3.a", true),
            (EvidenceTier::AuxiliaryMetadata, "t3.b", true),
            (EvidenceTier::AuxiliaryMetadata, "t3.c", true),
        ]);
        let single_geom = TieredDetection::from_signals(&[
            (EvidenceTier::GeometricAnnotation, "t2.a", true),
        ]);
        assert!(
            stacked_meta.confidence() < single_geom.confidence(),
            "metadata-only ({}) must never outvote geometric cue ({})",
            stacked_meta.confidence(),
            single_geom.confidence()
        );
        assert_eq!(TieredDetection::from_signals(&[]).confidence(), 0.0);
    }
}
