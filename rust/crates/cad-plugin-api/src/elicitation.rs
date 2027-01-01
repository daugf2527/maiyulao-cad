//! B2: Bidirectional Epistemic Elicitation Engine (`elicitation.rs`).
//!
//! Implements the **Stateless Elicitation Envelope** compatible with both
//! **MCP `2025-11-25` (`elicitation/create` flat JSON Schema)** and headless CLI `--json`.
//!
//! Enforces 4 architectural iron laws in code:
//! 1. **Zero Stdin Blocking**: pure in-memory deterministic evaluation (`blocking = false`).
//! 2. **Self-Consistent Silence**: returns `None` when the drawing/context already resolves
//!    all priors required by the requested [`VerbKind`] (`render` NEVER asks unit questions).
//! 3. **Information-Gain Cap (`<= 3`)**: questions are sorted by descending `priority_score`
//!    and truncated to `MAX_ELICITATION_QUESTIONS = 3` (`omitted_lower_priority_count` recorded).
//! 4. **MCP Flat JSON Schema Compliance**: every `requested_schema` is strictly 1-level flat
//!    (`type: "object"` with scalar/enum properties only — zero nested objects or arrays).

use crate::analyzer::{SceneSummaryView, ZeroLayerStyleCluster};
use crate::rule_pack::{ProjectContext, RulePack};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Hard cap on questions per call (Information-Gain Cap iron law).
pub const MAX_ELICITATION_QUESTIONS: usize = 3;

/// MCP protocol version tag for flat JSON Schema elicitation payloads.
pub const MCP_ELICITATION_PROTOCOL: &str = "mcp-elicitation/2025-11-25";

/// The 7 orthogonal core verbs supported by `maiyulao-cad`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerbKind {
    Inspect,
    Query,
    Measure,
    Render,
    Audit,
    Diff,
    Annotate,
}

impl VerbKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerbKind::Inspect => "inspect",
            VerbKind::Query => "query",
            VerbKind::Measure => "measure",
            VerbKind::Render => "render",
            VerbKind::Audit => "audit",
            VerbKind::Diff => "diff",
            VerbKind::Annotate => "annotate",
        }
    }
}

/// Two-tier routing hint telling the AI Agent whether it should attempt self-resolution
/// first (e.g. from conversation context, design notes, or a rendered crop) before asking the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionHint {
    /// AI Agent should check user prompt, sibling general-notes docs, or a detail crop first.
    AgentCheckContextOrCrop,
    /// Requires external human/host input (e.g. missing proprietary asset paths or unnamed symbols).
    AskUser,
}

/// One candidate answer presented inside an [`ElicitationQuestion`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElicitationOption {
    pub value: String,
    pub label: String,
    pub recommended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posterior: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// One structured epistemic disambiguation question carrying concrete geometric evidence
/// and a strictly 1-level flat MCP JSON Schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElicitationQuestion {
    pub id: String,
    pub question_zh: String,
    pub question_en: String,
    pub evidence_summary: String,
    pub recommended_option: ElicitationOption,
    pub options: Vec<ElicitationOption>,
    pub resolution_hint: ResolutionHint,
    pub priority_score: f64,
    pub requested_schema: Value,
}

/// Stateless, non-blocking top-level elicitation payload returned alongside deterministic geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElicitationEnvelope {
    pub protocol: String,
    /// Always `false` — enforces the Zero Stdin Blocking iron law.
    pub blocking: bool,
    pub verb: VerbKind,
    pub questions: Vec<ElicitationQuestion>,
    pub omitted_lower_priority_count: usize,
    pub save_context_hint: String,
}

impl ElicitationEnvelope {
    /// Convert each question into a standard MCP `2025-11-25` `elicitation/create` params object.
    pub fn to_mcp_elicitation_create_params(&self) -> Vec<Value> {
        self.questions
            .iter()
            .map(|q| {
                json!({
                    "message": format!("{} ({})", q.question_en, q.evidence_summary),
                    "requestedSchema": q.requested_schema
                })
            })
            .collect()
    }
}

/// Strictly validate that `schema` obeys the MCP `2025-11-25` 1-level flat JSON Schema contract:
/// - Top level is `{"type": "object", "properties": {...}, ...}`
/// - Every property has a primitive `"type"` in `["string", "number", "integer", "boolean"]`
/// - ZERO nested `"object"` / `"array"` types, `"properties"`, or `"items"` inside properties.
pub fn validate_mcp_flat_schema(schema: &Value) -> Result<(), String> {
    let Some(obj) = schema.as_object() else {
        return Err("requested_schema must be a JSON object".to_string());
    };
    if obj.get("type").and_then(Value::as_str) != Some("object") {
        return Err("requested_schema.type must be \"object\"".to_string());
    }
    let Some(props) = obj.get("properties").and_then(Value::as_object) else {
        return Err("requested_schema.properties must be an object".to_string());
    };
    if props.is_empty() {
        return Err("requested_schema.properties must contain at least one field".to_string());
    }
    for (field, prop_val) in props {
        let Some(prop_obj) = prop_val.as_object() else {
            return Err(format!("property '{field}' must be an object"));
        };
        let Some(ty) = prop_obj.get("type").and_then(Value::as_str) else {
            return Err(format!("property '{field}' must declare a string 'type'"));
        };
        if !matches!(ty, "string" | "number" | "integer" | "boolean") {
            return Err(format!(
                "property '{field}' has non-flat type '{ty}' (MCP flat schema forbids nested objects/arrays)"
            ));
        }
        if prop_obj.contains_key("properties") || prop_obj.contains_key("items") {
            return Err(format!(
                "property '{field}' contains nested 'properties' or 'items'"
            ));
        }
    }
    Ok(())
}

/// Collector passed to core diagnostics and [`crate::analyzer::DomainAnalyzer`] plugins.
///
/// Deduplicates by question `id`, orders by descending `priority_score`, enforces the
/// `MAX_ELICITATION_QUESTIONS = 3` cap, and produces `None` when empty (Self-Consistent Silence).
#[derive(Debug, Clone)]
pub struct ElicitationCollector {
    verb: VerbKind,
    max_questions: usize,
    by_id: BTreeMap<String, ElicitationQuestion>,
}

impl ElicitationCollector {
    pub fn new(verb: VerbKind) -> Self {
        Self {
            verb,
            max_questions: MAX_ELICITATION_QUESTIONS,
            by_id: BTreeMap::new(),
        }
    }

    pub fn verb(&self) -> VerbKind {
        self.verb
    }

    /// Push a candidate question. If the same `id` already exists, keeps the higher `priority_score`.
    /// Enforces that `recommended_option` is first in `options` and `requested_schema` is MCP-flat.
    pub fn push(&mut self, mut question: ElicitationQuestion) {
        if validate_mcp_flat_schema(&question.requested_schema).is_err() {
            return;
        }
        // Guarantee recommended_option is marked recommended=true and placed first in options.
        question.recommended_option.recommended = true;
        if let Some(pos) = question
            .options
            .iter()
            .position(|o| o.value == question.recommended_option.value)
        {
            question.options.remove(pos);
        }
        for opt in &mut question.options {
            opt.recommended = false;
        }
        question
            .options
            .insert(0, question.recommended_option.clone());

        let replace = match self.by_id.get(&question.id) {
            None => true,
            Some(existing) => question.priority_score > existing.priority_score,
        };
        if replace {
            self.by_id.insert(question.id.clone(), question);
        }
    }

    /// Finalize into `Option<ElicitationEnvelope>`:
    /// - `None` when zero ambiguities apply (Self-Consistent Silence)
    /// - `Some(envelope)` with `<= 3` highest-priority questions and `blocking = false`.
    pub fn finish(self) -> Option<ElicitationEnvelope> {
        if self.by_id.is_empty() {
            return None;
        }
        let mut all: Vec<ElicitationQuestion> = self.by_id.into_values().collect();
        all.sort_by(|a, b| {
            b.priority_score
                .total_cmp(&a.priority_score)
                .then_with(|| a.id.cmp(&b.id))
        });

        let total = all.len();
        let cap = self.max_questions.min(MAX_ELICITATION_QUESTIONS);
        let omitted = total.saturating_sub(cap);
        all.truncate(cap);

        Some(ElicitationEnvelope {
            protocol: MCP_ELICITATION_PROTOCOL.to_string(),
            blocking: false,
            verb: self.verb,
            questions: all,
            omitted_lower_priority_count: omitted,
            save_context_hint: format!(
                "Pass --context '<JSON>' --save-context to persist answers into {}",
                crate::rule_pack::CONTEXT_FILE_NAME
            ),
        })
    }
}

// ---------------------------------------------------------------------------
// Bayesian / Geometric Unit Posterior Inference (Scenario 2)
// ---------------------------------------------------------------------------

/// Bayesian posterior entry for one candidate CAD length unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitPosterior {
    pub unit: String,
    pub posterior: f64,
    pub best_paper: String,
    pub best_scale: f64,
    pub plotted_text_mm: Option<f64>,
}

/// Complete Bayesian unit posterior breakdown across `["mm", "cm", "m", "inch", "foot"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitPosteriorReport {
    pub ranked: Vec<UnitPosterior>,
    pub best_unit: String,
    pub best_posterior: f64,
    pub evidence_summary: String,
}

#[derive(Clone, Copy)]
struct PaperSpec {
    name: &'static str,
    long_mm: f64,
    short_mm: f64,
    is_imperial: bool,
}

const STANDARD_PAPERS: &[PaperSpec] = &[
    PaperSpec { name: "ISO A0", long_mm: 1189.0, short_mm: 841.0, is_imperial: false },
    PaperSpec { name: "ISO A1", long_mm: 841.0, short_mm: 594.0, is_imperial: false },
    PaperSpec { name: "ISO A2", long_mm: 594.0, short_mm: 420.0, is_imperial: false },
    PaperSpec { name: "ISO A3", long_mm: 420.0, short_mm: 297.0, is_imperial: false },
    PaperSpec { name: "ISO A4", long_mm: 297.0, short_mm: 210.0, is_imperial: false },
    PaperSpec { name: "ANSI D", long_mm: 863.6, short_mm: 558.8, is_imperial: true },
    PaperSpec { name: "ARCH D", long_mm: 914.4, short_mm: 609.6, is_imperial: true },
    PaperSpec { name: "ANSI B", long_mm: 431.8, short_mm: 279.4, is_imperial: true },
    PaperSpec { name: "ANSI A", long_mm: 279.4, short_mm: 215.9, is_imperial: true },
];

const METRIC_SCALES: &[f64] = &[1.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0];
const IMPERIAL_SCALES: &[f64] = &[1.0, 4.0, 8.0, 12.0, 24.0, 48.0, 96.0, 100.0, 200.0];

fn scale_prior(scale: f64) -> f64 {
    match scale as i64 {
        100 => 1.00,
        50 => 0.92,
        1 => 0.85,
        200 => 0.82,
        20 => 0.78,
        10 => 0.75,
        500 => 0.55,
        1000 => 0.30,
        48 | 96 | 24 | 12 => 0.75,
        _ => 0.50,
    }
}

fn text_height_likelihood(plotted_text_mm: f64) -> f64 {
    if !plotted_text_mm.is_finite() || plotted_text_mm <= 0.0 {
        return 0.05;
    }
    // Standard ISO/GB engineering lettering height at plot scale is 2.5..5.0 mm.
    if (2.5..=5.0).contains(&plotted_text_mm) {
        1.0
    } else if (1.8..=7.0).contains(&plotted_text_mm) {
        let dist = if plotted_text_mm < 2.5 {
            2.5 - plotted_text_mm
        } else {
            plotted_text_mm - 5.0
        };
        (-0.5 * (dist / 1.5).powi(2)).exp().max(0.25)
    } else {
        // Log-ratio penalty outside normal plotted lettering range.
        let log_err = (plotted_text_mm / 3.5).ln().abs();
        (-1.8 * log_err * log_err).exp().max(1e-5)
    }
}

/// Compute Bayesian/geometric posterior probabilities over `["mm", "cm", "m", "inch", "foot"]`
/// by matching sheet aspect & diagonal against ISO `A0..A4` / ANSI sheets across common plot
/// scales and validating median plotted text height (`2.5..=5.0 mm`).
pub fn infer_unit_posteriors(
    sheet_bbox: Option<[f64; 4]>,
    median_text_height: Option<f64>,
) -> UnitPosteriorReport {
    struct UnitSpec {
        name: &'static str,
        to_mm: f64,
        prior: f64,
        is_imperial: bool,
    }

    const UNITS: &[UnitSpec] = &[
        UnitSpec { name: "mm", to_mm: 1.0, prior: 0.56, is_imperial: false },
        UnitSpec { name: "m", to_mm: 1000.0, prior: 0.34, is_imperial: false },
        UnitSpec { name: "inch", to_mm: 25.4, prior: 0.05, is_imperial: true },
        UnitSpec { name: "foot", to_mm: 304.8, prior: 0.03, is_imperial: true },
        UnitSpec { name: "cm", to_mm: 10.0, prior: 0.02, is_imperial: false },
    ];

    let dims = sheet_bbox.and_then(|[x0, y0, x1, y1]| {
        let w = (x1 - x0).abs();
        let h = (y1 - y0).abs();
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            Some((w.max(h), w.min(h), w, h))
        } else {
            None
        }
    });

    let mut raw_scores: Vec<(UnitPosterior, f64)> = Vec::with_capacity(UNITS.len());

    for u in UNITS {
        let scales = if u.is_imperial {
            IMPERIAL_SCALES
        } else {
            METRIC_SCALES
        };

        let mut best_likelihood = 1e-9_f64;
        let mut best_paper = "ISO A1";
        let mut best_scale = 100.0;
        let mut best_plotted_text: Option<f64> = None;

        if let Some((long_cad, short_cad, _, _)) = dims {
            let diag_cad = long_cad.hypot(short_cad);
            for &scale in scales {
                let long_mm = long_cad * u.to_mm / scale;
                let short_mm = short_cad * u.to_mm / scale;
                let diag_mm = diag_cad * u.to_mm / scale;

                let text_l = match median_text_height.filter(|h| h.is_finite() && *h > 0.0) {
                    Some(th) => {
                        let pt = th * u.to_mm / scale;
                        (text_height_likelihood(pt), Some(pt))
                    }
                    None => (1.0, None),
                };

                for paper in STANDARD_PAPERS {
                    // Penalize metric-unit / imperial-paper mismatch and vice versa.
                    let system_compat = if paper.is_imperial == u.is_imperial {
                        1.0
                    } else {
                        0.15
                    };
                    let paper_diag = paper.long_mm.hypot(paper.short_mm);
                    let err_long = ((long_mm - paper.long_mm) / paper.long_mm).abs();
                    let err_short = ((short_mm - paper.short_mm) / paper.short_mm).abs();
                    let err_diag = ((diag_mm - paper_diag) / paper_diag).abs();

                    // Sharp Gaussian around standard sheet dimensions (sigma = 3.5%):
                    // exact standard sheets (ISO A0..A4 / ANSI / ARCH) strongly dominate
                    // ~10%+ cross-system coincidences while still tolerating small margins.
                    let geom_err_sq = (err_long * err_long + err_short * err_short + err_diag * err_diag) / 3.0;
                    let sheet_l = (-geom_err_sq / (2.0 * 0.035 * 0.035)).exp();

                    let joint = u.prior * scale_prior(scale) * system_compat * sheet_l * text_l.0;
                    if joint > best_likelihood {
                        best_likelihood = joint;
                        best_paper = paper.name;
                        best_scale = scale;
                        best_plotted_text = text_l.1;
                    }
                }
            }
        } else if let Some(th) = median_text_height.filter(|h| h.is_finite() && *h > 0.0) {
            for &scale in scales {
                let pt = th * u.to_mm / scale;
                let joint = u.prior * scale_prior(scale) * text_height_likelihood(pt);
                if joint > best_likelihood {
                    best_likelihood = joint;
                    best_paper = "unbounded";
                    best_scale = scale;
                    best_plotted_text = Some(pt);
                }
            }
        } else {
            best_likelihood = u.prior;
        }

        raw_scores.push((
            UnitPosterior {
                unit: u.name.to_string(),
                posterior: 0.0,
                best_paper: best_paper.to_string(),
                best_scale,
                plotted_text_mm: best_plotted_text,
            },
            best_likelihood,
        ));
    }

    let sum: f64 = raw_scores.iter().map(|(_, s)| *s).sum::<f64>().max(1e-12);
    let mut ranked: Vec<UnitPosterior> = raw_scores
        .into_iter()
        .map(|(mut entry, score)| {
            entry.posterior = (score / sum).clamp(0.0, 1.0);
            entry
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.posterior
            .total_cmp(&a.posterior)
            .then_with(|| a.unit.cmp(&b.unit))
    });

    let best = &ranked[0];
    let evidence_summary = match dims {
        Some((_, _, w, h)) => {
            let text_clause = match (median_text_height, best.plotted_text_mm) {
                (Some(th), Some(pt)) => {
                    format!(", median text height {th:.2} -> {pt:.2}mm at plot scale")
                }
                _ => String::new(),
            };
            format!(
                "Sheet bbox {:.1}x{:.1} matches {} at 1:{} in {} (posterior p={:.2}{})",
                w, h, best.best_paper, best.best_scale as i64, best.unit, best.posterior, text_clause
            )
        }
        None => format!(
            "$INSUNITS=0 with no bounded sheet frame; best prior is {} (posterior p={:.2})",
            best.unit, best.posterior
        ),
    };

    UnitPosteriorReport {
        best_unit: best.unit.clone(),
        best_posterior: best.posterior,
        evidence_summary,
        ranked,
    }
}

// ---------------------------------------------------------------------------
// 8 High-Entropy Ambiguity Generators
// ---------------------------------------------------------------------------

fn build_flat_enum_schema(
    field_name: &str,
    enum_values: &[String],
    default_val: &str,
    description: &str,
) -> Value {
    let mut prop = Map::new();
    prop.insert("type".to_string(), json!("string"));
    prop.insert("enum".to_string(), json!(enum_values));
    prop.insert("default".to_string(), json!(default_val));
    prop.insert("description".to_string(), json!(description));

    let mut props = Map::new();
    props.insert(field_name.to_string(), Value::Object(prop));

    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": [field_name]
    })
}

fn infer_cluster_role(cluster: &ZeroLayerStyleCluster) -> &'static str {
    let lt_upper = cluster.linetype.to_ascii_uppercase();
    if lt_upper.contains("CENTER")
        || lt_upper.contains("AXIS")
        || lt_upper.contains("DASHDOT")
        || (cluster.aci_color == 1 && (lt_upper.contains("DASH") || cluster.long_line_ratio >= 0.35))
    {
        "axis"
    } else if cluster.parallel_pair_ratio >= 0.35
        || (cluster.aci_color == 7 && cluster.lineweight_bucket_mm >= 0.30)
    {
        "wall"
    } else if cluster.aci_color == 3 || cluster.lineweight_bucket_mm <= 0.18 {
        "dimension"
    } else {
        "annotation"
    }
}

fn is_anonymous_paste_block(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    upper.starts_with("A$C") || upper.starts_with("*U")
}

/// Diagnose all 8 high-entropy CAD ambiguity scenarios for the given [`VerbKind`]
/// and return a non-blocking, MCP-compliant [`ElicitationEnvelope`] (or `None`
/// when self-consistent silence holds).
pub fn diagnose_scene_ambiguities(
    verb: VerbKind,
    scene: &SceneSummaryView,
    context: &ProjectContext,
) -> Option<ElicitationEnvelope> {
    let pack = RulePack {
        context: context.clone(),
        ..RulePack::default()
    };
    diagnose_scene_ambiguities_with_pack(verb, scene, &pack)
}

/// Same as [`diagnose_scene_ambiguities`], additionally taking full [`RulePack`]
/// (e.g. so existing `[semantic_layers]` silence Scenario 3).
pub fn diagnose_scene_ambiguities_with_pack(
    verb: VerbKind,
    scene: &SceneSummaryView,
    pack: &RulePack,
) -> Option<ElicitationEnvelope> {
    let mut collector = ElicitationCollector::new(verb);
    collect_scene_ambiguities_into(verb, scene, pack, &mut collector);
    collector.finish()
}

/// Populate an [`ElicitationCollector`] with all applicable high-entropy ambiguities
/// from the 8 canonical scenarios (can be combined with plugin-emitted questions).
pub fn collect_scene_ambiguities_into(
    verb: VerbKind,
    scene: &SceneSummaryView,
    pack: &RulePack,
    collector: &mut ElicitationCollector,
) {
    let context = &pack.context;

    // -----------------------------------------------------------------------
    // Scenario 1: Professional Domain & Projection (`domain`)
    // Triggered on Audit / Measure when max domain auto_detect_score < 0.85
    // and context.domain is None.
    // -----------------------------------------------------------------------
    if matches!(verb, VerbKind::Measure | VerbKind::Audit) && context.domain.is_none() {
        // Map coarse domain-analyzer registry keys (`aec`, `mcad`, etc.) onto canonical
        // discipline option keys while ignoring auxiliary non-discipline analyzers (`titleblock`).
        let mut normalized_scores: std::collections::BTreeMap<&'static str, f32> =
            std::collections::BTreeMap::new();
        for (raw_k, &score) in &scene.domain_scores {
            let k_low = raw_k.trim().to_ascii_lowercase();
            if k_low == "titleblock" || k_low == "title_block" || k_low == "frame" {
                continue;
            }
            let canon: Option<&'static str> = match k_low.as_str() {
                "aec" | "aec_arch" | "arch" | "tarch" => Some("aec_arch"),
                "aec_struct" | "struct" | "structural" => Some("aec_struct"),
                "mep_water_hvac" | "mep" | "hvac" | "plumbing" | "water" => Some("mep_water_hvac"),
                "mep_elec" | "elec" | "electrical" => Some("mep_elec"),
                "civil_survey" | "civil" | "survey" | "gis" | "road" => Some("civil_survey"),
                "mcad" | "mcad_part" | "mechanical" | "pmi" => Some("mcad_part"),
                _ => None,
            };
            if let Some(ck) = canon {
                let entry = normalized_scores.entry(ck).or_insert(0.0);
                if score > *entry {
                    *entry = score;
                }
            }
        }
        let max_entry = normalized_scores
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)));
        let max_score = max_entry.map(|(_, s)| *s).unwrap_or(0.0);

        if max_score < 0.85 {
            let candidates = [
                ("aec_arch", "Architectural Plan (建筑平面)"),
                ("aec_struct", "Structural Drawing (结构施工图)"),
                ("mep_water_hvac", "MEP Plumbing/HVAC (给排水/暖通)"),
                ("mep_elec", "MEP Electrical (电气)"),
                ("civil_survey", "Civil / Survey (市政测绘)"),
                ("mcad_part", "Mechanical Part (机加工零件)"),
            ];
            let rec_val = max_entry
                .map(|(k, _)| *k)
                .filter(|k| candidates.iter().any(|(c, _)| c == k))
                .unwrap_or("aec_arch");
            let rec_posterior = (max_score as f64).clamp(0.20, 0.84);
            let rec_label = candidates
                .iter()
                .find(|(v, _)| *v == rec_val)
                .map(|(_, l)| *l)
                .unwrap_or("Architectural Plan (建筑平面)");

            let mut enum_vals: Vec<String> = Vec::with_capacity(candidates.len());
            enum_vals.push(rec_val.to_string());
            for (v, _) in &candidates {
                if *v != rec_val {
                    enum_vals.push((*v).to_string());
                }
            }

            let options: Vec<ElicitationOption> = candidates
                .iter()
                .map(|(v, l)| {
                    let is_rec = *v == rec_val;
                    let score = normalized_scores.get(*v).copied().map(f64::from);
                    ElicitationOption {
                        value: (*v).to_string(),
                        label: if is_rec {
                            format!("{l} (Recommended)")
                        } else {
                            (*l).to_string()
                        },
                        recommended: is_rec,
                        posterior: if is_rec { Some(rec_posterior) } else { score },
                        evidence: None,
                    }
                })
                .collect();

            let evidence_summary = format!(
                "Max domain auto_detect_score is {:.2} (< 0.85 threshold); custom classes: {:?}",
                max_score, scene.custom_classes
            );

            let mut props = Map::new();
            props.insert(
                "domain".to_string(),
                json!({
                    "type": "string",
                    "enum": enum_vals,
                    "default": rec_val,
                    "description": "Engineering discipline of this drawing"
                }),
            );
            props.insert(
                "projection".to_string(),
                json!({
                    "type": "string",
                    "enum": ["first_angle", "third_angle", "plan_2d"],
                    "default": if rec_val == "mcad_part" { "first_angle" } else { "plan_2d" },
                    "description": "Projection convention (first_angle GB/ISO, third_angle ASME/JIS, or plan_2d)"
                }),
            );
            let schema = json!({
                "type": "object",
                "properties": Value::Object(props),
                "required": ["domain"]
            });

            collector.push(ElicitationQuestion {
                id: "domain".to_string(),
                question_zh: "图纸缺少明确专业特征（最高自动识别置信度不足 0.85），请确认专业类型与投影制式：".to_string(),
                question_en: "Drawing lacks a high-confidence discipline signature (< 0.85). Please confirm the engineering domain:".to_string(),
                evidence_summary,
                recommended_option: ElicitationOption {
                    value: rec_val.to_string(),
                    label: format!("{rec_label} (Recommended)"),
                    recommended: true,
                    posterior: Some(rec_posterior),
                    evidence: None,
                },
                options,
                resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                priority_score: 92.0,
                requested_schema: schema,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Scenario 2: Unitless Drawing (`base_unit`)
    // Triggered ONLY on Measure / Audit (NEVER Render!) when $INSUNITS == 0,
    // uncalibrated, and the context names no unit (a saved `auto` names none).
    // -----------------------------------------------------------------------
    if matches!(verb, VerbKind::Measure | VerbKind::Audit)
        && scene.insunits == 0
        && scene.calibrating_dim_stats.calibrated_unit_hint.is_none()
        && context.specified_base_unit().is_none()
    {
        let report = infer_unit_posteriors(scene.sheet_bbox, scene.median_text_height);
        let enum_vals: Vec<String> = report.ranked.iter().map(|r| r.unit.clone()).collect();
        let options: Vec<ElicitationOption> = report
            .ranked
            .iter()
            .enumerate()
            .map(|(idx, r)| {
                let is_rec = idx == 0;
                ElicitationOption {
                    value: r.unit.clone(),
                    label: if is_rec {
                        format!("{} (Recommended, p={:.2})", r.unit, r.posterior)
                    } else {
                        format!("{} (p={:.2})", r.unit, r.posterior)
                    },
                    recommended: is_rec,
                    posterior: Some(r.posterior),
                    evidence: Some(format!(
                        "{} at 1:{}",
                        r.best_paper, r.best_scale as i64
                    )),
                }
            })
            .collect();

        let schema = build_flat_enum_schema(
            "base_unit",
            &enum_vals,
            &report.best_unit,
            "Base CAD length unit for physical meter / m2 conversion",
        );

        collector.push(ElicitationQuestion {
            id: "base_unit".to_string(),
            question_zh: format!(
                "图纸 $INSUNITS=0 且无校准尺寸，请确认 CAD 绘图基本单位（推荐 {}）：",
                report.best_unit
            ),
            question_en: format!(
                "Drawing has $INSUNITS=0 and no calibrated dimensions. Please confirm base length unit (recommended: {}):",
                report.best_unit
            ),
            evidence_summary: report.evidence_summary.clone(),
            recommended_option: options[0].clone(),
            options,
            resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
            priority_score: 100.0,
            requested_schema: schema,
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 3: Dirty Layer-0 Style Clustering (`layer_style_mapping`)
    // Triggered when >= 70% of entities sit on layer "0" and >= 2 distinct
    // style clusters exist, and neither context nor RulePack defines mappings.
    // -----------------------------------------------------------------------
    if matches!(
        verb,
        VerbKind::Inspect | VerbKind::Query | VerbKind::Measure | VerbKind::Audit
    ) && scene.zero_layer_ratio() >= 0.70
        && scene.zero_layer_style_histogram.len() >= 2
        && context.layer_style_mapping.is_empty()
        && pack.semantic_layers.is_empty()
    {
        let mut sorted_clusters = scene.zero_layer_style_histogram.clone();
        sorted_clusters.sort_by_key(|cluster| std::cmp::Reverse(cluster.entity_count));
        sorted_clusters.truncate(3);

        let mut summary_parts = Vec::new();
        let mut mapping_pairs = Vec::new();
        let mut props = Map::new();
        let mut required = Vec::new();

        for (idx, c) in sorted_clusters.iter().enumerate() {
            let role = infer_cluster_role(c);
            let field = format!("cluster_{idx}");
            summary_parts.push(format!(
                "#{idx}: ACI={} lw={:.2}mm lt={} (n={}, parallel={:.0}%) -> {role}",
                c.aci_color,
                c.lineweight_bucket_mm,
                c.linetype,
                c.entity_count,
                c.parallel_pair_ratio * 100.0
            ));
            mapping_pairs.push(format!("{field}={role}"));
            props.insert(
                field.clone(),
                json!({
                    "type": "string",
                    "enum": ["wall", "axis", "dimension", "door_window", "equipment", "annotation", "ignore"],
                    "default": role,
                    "description": format!(
                        "Semantic role for layer-0 cluster #{idx} (ACI={}, lw={:.2}mm, lt={})",
                        c.aci_color, c.lineweight_bucket_mm, c.linetype
                    )
                }),
            );
            required.push(field);
        }

        let rec_bundle = mapping_pairs.join(",");
        let evidence_summary = format!(
            "{:.1}% of entities are on layer \"0\" forming {} style clusters: {}",
            scene.zero_layer_ratio() * 100.0,
            scene.zero_layer_style_histogram.len(),
            summary_parts.join("; ")
        );

        let rec_opt = ElicitationOption {
            value: rec_bundle.clone(),
            label: format!("Apply inferred mapping [{rec_bundle}] (Recommended)"),
            recommended: true,
            posterior: Some(0.82),
            evidence: Some(evidence_summary.clone()),
        };
        let options = vec![
            rec_opt.clone(),
            ElicitationOption {
                value: "custom_mapping".to_string(),
                label: "Specify per-cluster semantic roles manually".to_string(),
                recommended: false,
                posterior: Some(0.18),
                evidence: None,
            },
        ];

        let schema = json!({
            "type": "object",
            "properties": Value::Object(props),
            "required": required
        });

        collector.push(ElicitationQuestion {
            id: "layer_style_mapping".to_string(),
            question_zh: "超过 70% 的图元集中在 0 图层，请确认各颜色/线宽/线型样式簇对应的虚拟语义层：".to_string(),
            question_en: "Over 70% of entities reside on layer \"0\". Confirm semantic layer bindings for the detected style clusters:".to_string(),
            evidence_summary,
            recommended_option: rec_opt,
            options,
            resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
            priority_score: 88.0,
            requested_schema: schema,
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 4: Spatial Closure Policy (`closure_policy`)
    // Triggered on Measure / Audit when open-segment gap histogram shows a
    // micro-gap peak (0 < gap <= 2.5mm) or doorway peak (600..=1500mm between
    // parallel lines) and context.closure_policy.is_none().
    // -----------------------------------------------------------------------
    if matches!(verb, VerbKind::Measure | VerbKind::Audit) && context.closure_policy.is_none() {
        let mut micro_gap_count: usize = 0;
        let mut doorway_gap_count: usize = 0;

        // `GapHistogramBucket::gap_min` / `gap_max` are already normalized into millimeters (mm)
        // by `v7_bridge::compute_open_gap_histogram`; do NOT multiply by `to_mm` a second time.
        for b in &scene.gap_histogram {
            if b.count == 0 {
                continue;
            }
            let min_mm = b.gap_min;
            let max_mm = b.gap_max;
            if max_mm > 0.0 && max_mm <= 2.5 {
                micro_gap_count += b.count;
            }
            if max_mm >= 600.0 && min_mm <= 1500.0 && b.between_parallel_lines_ratio >= 0.30 {
                doorway_gap_count += b.count;
            }
        }

        if micro_gap_count > 0 || doorway_gap_count > 0 {
            let is_mcad = context
                .domain
                .as_deref()
                .map(|d| d.contains("mcad"))
                .unwrap_or(false);
            let (rec_val, rec_post) = if is_mcad {
                ("strict_closed", 0.88)
            } else if doorway_gap_count > 0 {
                ("aec_virtual_rooms", 0.90)
            } else {
                ("snap_micro_gaps", 0.86)
            };

            let all_policies = [
                ("strict_closed", "Strict geometric closure only (严格几何闭合/机械截面)"),
                ("snap_micro_gaps", "Snap drafting micro-gaps <= 2.5mm (仅吸附画图微缝)"),
                (
                    "aec_virtual_rooms",
                    "Snap micro-gaps + virtually close 600-1500mm doorways for net room area (吸微缝+门洞虚拟封口算净面积)",
                ),
            ];

            let mut enum_vals = vec![rec_val.to_string()];
            for (v, _) in &all_policies {
                if *v != rec_val {
                    enum_vals.push((*v).to_string());
                }
            }
            let options: Vec<ElicitationOption> = all_policies
                .iter()
                .map(|(v, label)| {
                    let is_rec = *v == rec_val;
                    ElicitationOption {
                        value: (*v).to_string(),
                        label: if is_rec {
                            format!("{label} (Recommended)")
                        } else {
                            (*label).to_string()
                        },
                        recommended: is_rec,
                        posterior: if is_rec { Some(rec_post) } else { None },
                        evidence: None,
                    }
                })
                .collect();
            if let Some(rec_opt) = options.iter().find(|o| o.recommended).cloned() {
                let evidence_summary = format!(
                    "Open-segment gap histogram detected {micro_gap_count} micro-gaps (<=2.5mm) and {doorway_gap_count} parallel-wall doorway openings (600..1500mm)"
                );
                let schema = build_flat_enum_schema(
                    "closure_policy",
                    &enum_vals,
                    rec_val,
                    "Policy for closing open gaps/doorways when computing planar loop areas",
                );

                collector.push(ElicitationQuestion {
                    id: "closure_policy".to_string(),
                    question_zh: "检测到未闭合线段微缝或平行双线门洞缺口，请确认面积闭合统计口径：".to_string(),
                    question_en: "Open drafting micro-gaps or doorway openings detected. Select the loop closure policy:".to_string(),
                    evidence_summary,
                    recommended_option: rec_opt,
                    options,
                    resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                    priority_score: 95.0,
                    requested_schema: schema,
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Scenario 5: Missing General Engineering Standard (`general_standard`) or
    // Structural Seismic Fortification Grade (`seismic_grade`) (#5.26).
    // Checked independently so setting `seismic_grade` never suppresses MCAD
    // `general_standard` and vice versa.
    // -----------------------------------------------------------------------
    if verb == VerbKind::Audit && (context.general_standard.is_none() || context.seismic_grade.is_none()) {
        let inferred_domain = context.domain.as_deref().or_else(|| {
            scene
                .domain_scores
                .iter()
                .filter(|(k, v)| **v > 0.0 && !k.eq_ignore_ascii_case("titleblock"))
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(k, _)| k.as_str())
        });
        let domain_lower = inferred_domain.map(|d| d.to_ascii_lowercase());
        let is_explicit_aec = domain_lower.as_deref().is_some_and(|d| {
            d == "aec"
                || d.starts_with("aec_")
                || d.contains("arch")
                || d.contains("struct")
                || d.contains("mep")
                || d.contains("civil")
        });
        let is_struct = domain_lower
            .as_deref()
            .is_some_and(|d| d.contains("struct"))
            || (is_explicit_aec && scene.calibrating_dim_stats.has_concrete_grade_note);
        let is_explicit_mcad = domain_lower
            .as_deref()
            .is_some_and(|d| d == "mcad" || d.contains("mcad") || d.contains("mech"));
        // Only infer mechanical tolerance elicitation when the drawing is explicitly/highest-scored MCAD,
        // or when no domain signal exists at all (never hijack AEC/structural drawings!).
        let is_mcad = is_explicit_mcad
            || (domain_lower.is_none()
                && !is_explicit_aec
                && !scene.calibrating_dim_stats.has_concrete_grade_note
                && !scene.calibrating_dim_stats.has_seismic_grade_note
                && scene.calibrating_dim_stats.has_untoleranced_dims
                && !scene.calibrating_dim_stats.has_general_tolerance_note);

        if context.general_standard.is_none()
            && is_mcad
            && scene.calibrating_dim_stats.has_untoleranced_dims
            && !scene.calibrating_dim_stats.has_general_tolerance_note
        {
            let choices = [
                ("GB/T 1804-m", "GB/T 1804-m (Medium / 中等公差)"),
                ("GB/T 1804-f", "GB/T 1804-f (Fine / 精密公差)"),
                ("GB/T 1804-c", "GB/T 1804-c (Coarse / 粗糙公差)"),
                ("ISO 2768-mK", "ISO 2768-mK (Medium linear / K geometric)"),
                ("ISO 2768-fH", "ISO 2768-fH (Fine linear / H geometric)"),
            ];
            let enum_vals: Vec<String> = choices.iter().map(|(v, _)| (*v).to_string()).collect();
            let options: Vec<ElicitationOption> = choices
                .iter()
                .enumerate()
                .map(|(i, (v, l))| ElicitationOption {
                    value: (*v).to_string(),
                    label: if i == 0 {
                        format!("{l} (Recommended)")
                    } else {
                        (*l).to_string()
                    },
                    recommended: i == 0,
                    posterior: if i == 0 { Some(0.75) } else { None },
                    evidence: None,
                })
                .collect();
            let evidence_summary = format!(
                "{} dimensions detected with untoleranced features and no GB/T 1804 or ISO 2768 general tolerance note",
                scene.calibrating_dim_stats.total_dims
            );
            let schema = build_flat_enum_schema(
                "general_standard",
                &enum_vals,
                "GB/T 1804-m",
                "General tolerance class for untoleranced mechanical dimensions",
            );
            collector.push(ElicitationQuestion {
                id: "general_standard".to_string(),
                question_zh: "检测到未注公差尺寸且图面缺少 GB/T 1804 / ISO 2768 技术要求，请确认未注公差等级：".to_string(),
                question_en: "Untoleranced dimensions found without a GB/T 1804 or ISO 2768 general tolerance note. Confirm the applicable standard:".to_string(),
                evidence_summary,
                recommended_option: options[0].clone(),
                options,
                resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                priority_score: 80.0,
                requested_schema: schema,
            });
        }
        if is_struct
            && !scene.calibrating_dim_stats.has_seismic_grade_note
            && context.seismic_grade.is_none()
        {
            let choices = [
                ("二级", "Seismic Grade II (抗震等级二级)"),
                ("一级", "Seismic Grade I (抗震等级一级)"),
                ("三级", "Seismic Grade III (抗震等级三级)"),
                ("四级", "Seismic Grade IV (抗震等级四级)"),
            ];
            let enum_vals: Vec<String> = choices.iter().map(|(v, _)| (*v).to_string()).collect();
            let options: Vec<ElicitationOption> = choices
                .iter()
                .enumerate()
                .map(|(i, (v, l))| ElicitationOption {
                    value: (*v).to_string(),
                    label: if i == 0 {
                        format!("{l} (Recommended)")
                    } else {
                        (*l).to_string()
                    },
                    recommended: i == 0,
                    posterior: if i == 0 { Some(0.60) } else { None },
                    evidence: None,
                })
                .collect();
            let evidence_summary =
                "Structural drawing (aec_struct) lacks a seismic fortification grade note on this sheet"
                    .to_string();
            let schema = build_flat_enum_schema(
                "seismic_grade",
                &enum_vals,
                "二级",
                "Structural seismic fortification grade from general structural notes",
            );
            collector.push(ElicitationQuestion {
                id: "seismic_grade".to_string(),
                question_zh: "结构单图缺少抗震等级说明，请从《结构设计总说明》确认抗震等级：".to_string(),
                question_en: "Structural sheet lacks a seismic grade note. Confirm seismic fortification grade from project general notes:".to_string(),
                evidence_summary,
                recommended_option: options[0].clone(),
                options,
                resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                priority_score: 80.0,
                requested_schema: schema,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Scenario 6: Anonymous / Pasted Blocks (`anonymous_block_meaning`)
    // Triggered on Measure when A$C* or unresolved *U* blocks appear >= 5 times
    // without legend match and without context.anonymous_block_map entry.
    // -----------------------------------------------------------------------
    let anon_answered_via_extra = context
        .extra
        .get("anonymous_block_meaning")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if verb == VerbKind::Measure && !anon_answered_via_extra {
        let mut unresolved: Vec<(&String, &crate::analyzer::AnonymousBlockStat)> = scene
            .anonymous_block_frequency
            .iter()
            .filter(|(name, stat)| {
                is_anonymous_paste_block(name)
                    && stat.count >= 5
                    && !stat.matched_legend
                    && !context.anonymous_block_map.contains_key(*name)
            })
            .collect();
        unresolved.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(b.0)));

        if let Some((top_name, top_stat)) = unresolved.first() {
            let summary_list: Vec<String> = unresolved
                .iter()
                .take(3)
                .map(|(n, s)| {
                    let size_txt = s
                        .bbox_size
                        .map(|[w, h]| format!(", size={w:.1}x{h:.1}"))
                        .unwrap_or_default();
                    let prev_txt = s
                        .preview_path
                        .as_deref()
                        .map(|p| format!(", preview={p}"))
                        .unwrap_or_default();
                    format!("{n} (x{}{}{})", s.count, size_txt, prev_txt)
                })
                .collect();
            let evidence_summary = format!(
                "{} unresolved anonymous paste block group(s) with >=5 instances and no legend match: {}",
                unresolved.len(),
                summary_list.join("; ")
            );

            let choices = [
                ("keep_raw_block_name", "Keep raw anonymous block name in BOM (保留原块名)"),
                ("fire_hydrant", "Fire Hydrant / Fire-fighting Symbol (消火栓/消防构件)"),
                ("door_window_symbol", "Door / Window Symbol (门窗图块)"),
                ("mep_fixture", "MEP Fixture / Valve / Switch (机电灯具/阀门/插座)"),
                ("furniture_or_misc", "Furniture / Non-BOM Annotation (家具或非算量符号)"),
            ];
            let enum_vals: Vec<String> = choices.iter().map(|(v, _)| (*v).to_string()).collect();
            let options: Vec<ElicitationOption> = choices
                .iter()
                .enumerate()
                .map(|(i, (v, l))| ElicitationOption {
                    value: (*v).to_string(),
                    label: if i == 0 {
                        format!("{l} (Recommended)")
                    } else {
                        (*l).to_string()
                    },
                    recommended: i == 0,
                    posterior: if i == 0 { Some(0.55) } else { None },
                    evidence: None,
                })
                .collect();

            let mut props = Map::new();
            props.insert(
                "anonymous_block_meaning".to_string(),
                json!({
                    "type": "string",
                    "enum": enum_vals,
                    "default": "keep_raw_block_name",
                    "description": format!("Semantic component type for anonymous block '{}' (x{})", top_name, top_stat.count)
                }),
            );
            props.insert(
                "custom_label".to_string(),
                json!({
                    "type": "string",
                    "default": top_name,
                    "description": "Optional exact BOM label/spec (e.g. '消火栓 DN65')"
                }),
            );
            let schema = json!({
                "type": "object",
                "properties": Value::Object(props),
                "required": ["anonymous_block_meaning"]
            });

            collector.push(ElicitationQuestion {
                id: "anonymous_block_meaning".to_string(),
                question_zh: format!(
                    "算量中发现高频匿名粘贴块 '{}'（出现 {} 次且未匹配图例），请确认其真实构件名称与规格：",
                    top_name, top_stat.count
                ),
                question_en: format!(
                    "High-frequency anonymous pasted block '{}' ({} instances, no legend match) found in BOM. Confirm its real component meaning:",
                    top_name, top_stat.count
                ),
                evidence_summary,
                recommended_option: options[0].clone(),
                options,
                resolution_hint: ResolutionHint::AskUser,
                priority_score: 76.0,
                requested_schema: schema,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Scenario 7: Multi-Frame Target / Headerless Titleblock Slots (`multi_frame_target`)
    // Triggered when detected_frame_count >= 2 without target_frame, OR
    // 2..=4 headerless title-block cells exist without slot mapping.
    // -----------------------------------------------------------------------
    if matches!(
        verb,
        VerbKind::Inspect | VerbKind::Measure | VerbKind::Audit | VerbKind::Diff | VerbKind::Annotate
    ) {
        let multi_frame_trigger = scene.detected_frame_count >= 2 && context.target_frame.is_none();
        let headerless_tb_trigger = (2..=4).contains(&scene.headerless_titleblock_cells.len())
            && context.titleblock_slot_map.is_empty();

        if multi_frame_trigger {
            let mut enum_vals = vec!["all".to_string()];
            let mut options = vec![ElicitationOption {
                value: "all".to_string(),
                label: format!(
                    "Process all {} detected frames independently (Recommended)",
                    scene.detected_frame_count
                ),
                recommended: true,
                posterior: Some(0.85),
                evidence: None,
            }];

            if !scene.frames_brief.is_empty() {
                for f in scene.frames_brief.iter().take(12) {
                    enum_vals.push(f.frame_id.clone());
                    let title = f
                        .title_hint
                        .as_deref()
                        .map(|t| format!(" ({t})"))
                        .unwrap_or_default();
                    options.push(ElicitationOption {
                        value: f.frame_id.clone(),
                        label: format!("Frame {}{}", f.frame_id, title),
                        recommended: false,
                        posterior: None,
                        evidence: None,
                    });
                }
            } else {
                for idx in 0..scene.detected_frame_count.min(12) {
                    let fid = format!("frame_{idx}");
                    enum_vals.push(fid.clone());
                    options.push(ElicitationOption {
                        value: fid.clone(),
                        label: format!("Target sub-sheet {fid}"),
                        recommended: false,
                        posterior: None,
                        evidence: None,
                    });
                }
            }

            let evidence_summary = format!(
                "Detected {} distinct drawing frames in a single file without a target frame selector",
                scene.detected_frame_count
            );
            let schema = build_flat_enum_schema(
                "multi_frame_target",
                &enum_vals,
                "all",
                "Target frame ID to analyze or 'all' to split/batch-process every frame",
            );

            collector.push(ElicitationQuestion {
                id: "multi_frame_target".to_string(),
                question_zh: format!(
                    "单张 DWG 中检测到 {} 个子图框，请确认要处理全部图框还是指定目标子图框：",
                    scene.detected_frame_count
                ),
                question_en: format!(
                    "Detected {} sub-sheet frames in one file. Confirm whether to process all frames or a specific target frame:",
                    scene.detected_frame_count
                ),
                evidence_summary,
                recommended_option: options[0].clone(),
                options,
                resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                priority_score: 84.0,
                requested_schema: schema,
            });
        } else if headerless_tb_trigger {
            let default_slots = ["drawing_title", "drawing_no", "scale", "date"];
            let mut props = Map::new();
            let mut required = Vec::new();
            let mut pairs = Vec::new();

            for (idx, cell) in scene.headerless_titleblock_cells.iter().enumerate() {
                let field = format!("cell_{idx}");
                let def = default_slots.get(idx).copied().unwrap_or("ignore");
                pairs.push(format!("{field}({cell})={def}"));
                props.insert(
                    field.clone(),
                    json!({
                        "type": "string",
                        "enum": ["drawing_title", "drawing_no", "scale", "date", "author", "ignore"],
                        "default": def,
                        "description": format!("Semantic title-block field for headerless cell '{cell}'")
                    }),
                );
                required.push(field);
            }

            let rec_val = pairs.join(";");
            let evidence_summary = format!(
                "Found {} title-block cells with no recognized header labels: {:?}",
                scene.headerless_titleblock_cells.len(),
                scene.headerless_titleblock_cells
            );
            let rec_opt = ElicitationOption {
                value: rec_val.clone(),
                label: format!("Bind headerless slots [{rec_val}] (Recommended)"),
                recommended: true,
                posterior: Some(0.72),
                evidence: None,
            };
            let options = vec![
                rec_opt.clone(),
                ElicitationOption {
                    value: "keep_raw_cells".to_string(),
                    label: "Keep raw_cells only without field binding".to_string(),
                    recommended: false,
                    posterior: Some(0.28),
                    evidence: None,
                },
            ];
            let schema = json!({
                "type": "object",
                "properties": Value::Object(props),
                "required": required
            });

            collector.push(ElicitationQuestion {
                id: "titleblock_slot_map".to_string(),
                question_zh: "检测到无表头极简标题栏格子，请确认各格对应的语义字段（图名/图号/比例/日期）：".to_string(),
                question_en: "Minimal title block has headerless cells without explicit labels. Confirm slot bindings:".to_string(),
                evidence_summary,
                recommended_option: rec_opt,
                options,
                resolution_hint: ResolutionHint::AgentCheckContextOrCrop,
                priority_score: 74.0,
                requested_schema: schema,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Scenario 8: Missing Assets or Legacy R14 Encoding (`missing_assets_or_encoding`)
    // Triggered across verbs when critical .shx / XREF / Underlay is missing
    // OR R14 ANSI_1252 high-byte suspicion occurs.
    // -----------------------------------------------------------------------
    let extra_is_truthy = |key: &str| -> bool {
        match context.extra.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
            Some(Value::String(s)) => matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "y" | "ok" | "skip" | "ack"
            ),
            _ => false,
        }
    };
    let missing_assets_choice = context
        .extra
        .get("missing_assets_or_encoding")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let assets_acknowledged = extra_is_truthy("skip_missing_assets")
        || extra_is_truthy("ack")
        || matches!(
            missing_assets_choice.as_deref(),
            Some("skip_missing_assets" | "ack" | "continue_with_fallback" | "allow_external_xrefs")
        )
        || (missing_assets_choice.as_deref() == Some("provide_asset_paths")
            && (!context.shx_dirs.is_empty() || !context.xref_map.is_empty()));

    let has_missing_shx =
        !assets_acknowledged && !scene.missing_shx_fonts.is_empty() && context.shx_dirs.is_empty();
    let unresolved_xrefs: Vec<&String> = if assets_acknowledged {
        Vec::new()
    } else {
        scene
            .blocked_xrefs
            .iter()
            .filter(|x| !context.xref_map.contains_key(*x))
            .collect()
    };
    let unresolved_underlays: Vec<&String> = if assets_acknowledged {
        Vec::new()
    } else {
        scene
            .missing_underlays
            .iter()
            .filter(|x| !context.xref_map.contains_key(*x))
            .collect()
    };
    let has_encoding_suspicion = scene.r14_high_byte_suspicion && context.encoding.is_none();

    if has_missing_shx
        || !unresolved_xrefs.is_empty()
        || !unresolved_underlays.is_empty()
        || has_encoding_suspicion
    {
        let mut evidence_parts = Vec::new();
        if has_missing_shx {
            evidence_parts.push(format!("missing SHX fonts: {:?}", scene.missing_shx_fonts));
        }
        if !unresolved_xrefs.is_empty() {
            evidence_parts.push(format!("blocked/missing XREFs: {:?}", unresolved_xrefs));
        }
        if !unresolved_underlays.is_empty() {
            evidence_parts.push(format!("missing underlays: {:?}", unresolved_underlays));
        }
        if has_encoding_suspicion {
            evidence_parts.push(format!(
                "legacy R14 codepage {:?} contains high-byte non-ASCII text sequences",
                scene.dwg_codepage
            ));
        }
        let evidence_summary = evidence_parts.join("; ");

        let (rec_opt, options, schema) = if has_encoding_suspicion
            && !has_missing_shx
            && unresolved_xrefs.is_empty()
            && unresolved_underlays.is_empty()
        {
            let choices = [
                ("GB18030", "GB18030 / GBK (Simplified Chinese 简体中文)"),
                ("Big5", "Big5 (Traditional Chinese 繁体中文)"),
                ("Shift_JIS", "Shift_JIS (Japanese 日文)"),
                ("EUC-KR", "EUC-KR (Korean 韩文)"),
                ("Windows-1252", "Windows-1252 (Western European 西欧)"),
            ];
            let enum_vals: Vec<String> = choices.iter().map(|(v, _)| (*v).to_string()).collect();
            let opts: Vec<ElicitationOption> = choices
                .iter()
                .enumerate()
                .map(|(i, (v, l))| ElicitationOption {
                    value: (*v).to_string(),
                    label: if i == 0 {
                        format!("{l} (Recommended)")
                    } else {
                        (*l).to_string()
                    },
                    recommended: i == 0,
                    posterior: if i == 0 { Some(0.80) } else { None },
                    evidence: None,
                })
                .collect();
            let sch = build_flat_enum_schema(
                "encoding",
                &enum_vals,
                "GB18030",
                "Text codepage for decoding legacy R14 ANSI_1252 high-byte strings",
            );
            (opts[0].clone(), opts, sch)
        } else {
            let choices = [
                ("provide_asset_paths", "Supply --shx-dir / --xref-map paths (补充字体或外参路径)"),
                ("allow_external_xrefs", "Allow external XREF sandbox override (允许读取同目录外 XREF)"),
                ("continue_with_fallback", "Continue with built-in font/geometry fallback (使用降级回退)"),
            ];
            let enum_vals: Vec<String> = choices.iter().map(|(v, _)| (*v).to_string()).collect();
            let opts: Vec<ElicitationOption> = choices
                .iter()
                .enumerate()
                .map(|(i, (v, l))| ElicitationOption {
                    value: (*v).to_string(),
                    label: if i == 0 {
                        format!("{l} (Recommended)")
                    } else {
                        (*l).to_string()
                    },
                    recommended: i == 0,
                    posterior: if i == 0 { Some(0.78) } else { None },
                    evidence: None,
                })
                .collect();

            let mut props = Map::new();
            props.insert(
                "missing_assets_or_encoding".to_string(),
                json!({
                    "type": "string",
                    "enum": enum_vals,
                    "default": "provide_asset_paths",
                    "description": "How to resolve missing SHX fonts, blocked XREFs, or legacy encoding"
                }),
            );
            if has_missing_shx {
                props.insert(
                    "shx_dir".to_string(),
                    json!({
                        "type": "string",
                        "description": "Directory path containing missing .shx font files"
                    }),
                );
            }
            if has_encoding_suspicion {
                props.insert(
                    "encoding".to_string(),
                    json!({
                        "type": "string",
                        "enum": ["GB18030", "Big5", "Shift_JIS", "EUC-KR", "Windows-1252"],
                        "default": "GB18030",
                        "description": "Fallback text encoding for legacy R14 ANSI_1252 high bytes"
                    }),
                );
            }
            let sch = json!({
                "type": "object",
                "properties": Value::Object(props),
                "required": ["missing_assets_or_encoding"]
            });
            (opts[0].clone(), opts, sch)
        };

        collector.push(ElicitationQuestion {
            id: "missing_assets_or_encoding".to_string(),
            question_zh: format!(
                "检测到缺失外部资源或老版本编码歧义（{evidence_summary}），请补充搜索路径或确认编码："
            ),
            question_en: format!(
                "Missing external assets or legacy encoding ambiguity detected ({evidence_summary}). Please supply paths or confirm encoding:"
            ),
            evidence_summary,
            recommended_option: rec_opt,
            options,
            resolution_hint: ResolutionHint::AskUser,
            priority_score: 78.0,
            requested_schema: schema,
        });
    }
}

#[cfg(test)]
mod wave1_regression_tests {
    use super::*;
    use crate::analyzer::GapHistogramBucket;

    #[test]
    fn test_scenario1_normalizes_analyzer_keys_and_ignores_titleblock() {
        let mut domain_scores = BTreeMap::new();
        domain_scores.insert("titleblock".to_string(), 1.0);
        domain_scores.insert("aec".to_string(), 0.72);
        domain_scores.insert("mcad".to_string(), 0.15);

        let scene = SceneSummaryView {
            domain_scores,
            ..Default::default()
        };
        let env = diagnose_scene_ambiguities(VerbKind::Audit, &scene, &ProjectContext::default())
            .expect("discipline question should fire when aec=0.72 < 0.85");
        let q = env
            .questions
            .iter()
            .find(|q| q.id == "domain")
            .expect("domain question expected");
        assert_eq!(q.recommended_option.value, "aec_arch");
        assert!(
            (q.recommended_option.posterior.unwrap_or(0.0) - 0.72).abs() < 1e-4,
            "aec posterior must propagate to aec_arch, got {:?}",
            q.recommended_option.posterior
        );
    }

    #[test]
    fn test_scenario4_gap_histogram_mm_not_double_multiplied_for_meters() {
        let scene = SceneSummaryView {
            insunits: 6, // meters!
            gap_histogram: vec![GapHistogramBucket {
                gap_min: 0.5, // already in mm!
                gap_max: 2.0,
                count: 10,
                between_parallel_lines_ratio: 0.0,
            }],
            ..Default::default()
        };
        let env = diagnose_scene_ambiguities(VerbKind::Measure, &scene, &ProjectContext::default())
            .expect("closure_policy question should fire for 0.5..2.0mm micro-gaps even on meter drawings");
        let q = env
            .questions
            .iter()
            .find(|q| q.id == "closure_policy")
            .expect("closure_policy question expected");
        assert_eq!(q.recommended_option.value, "snap_micro_gaps");
    }
}
