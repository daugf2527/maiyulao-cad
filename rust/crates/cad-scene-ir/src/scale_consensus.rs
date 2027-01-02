//! Multi-source physical scale consensus & engineering sanity checks (Issue #212).
//!
//! Layers deterministic, multi-witness evidence from `SceneEntity` on top of
//! `resolve_m_per_cad_with_vote` without weakening any V5/V6 fail-closed safety guardrails:
//!
//! 1. **NTS abstention**: explicit `NTS` / `NOT TO SCALE` / `无比例` with no dimensions or
//!    scale bar fails closed (`Hallucination Rate == 0%`).
//! 2. **Fake `$INSUNITS` physical sanity override**: detects metric millimeter drawings authored
//!    on a mismatched `$INSUNITS` header (`Inches`, `Feet`, `Centimeters`, `Meters`) via
//!    `doorWidthCheck` on 90° door-swing arcs (filtering out dense small MEP/duct elbow arcs)
//!    plus metric corroboration cues.
//! 3. **Directional Case-B disambiguation**: resolves standard `DIMLFAC` (e.g. `10.0`) when an
//!    explicit drawing unit note runs in the *opposite* direction of a header→note conversion
//!    (`header=mm, note=cm, DIMLFAC=10` cannot convert mm→cm, so `DIMLFAC` is a drawing scale).
//! 4. **Unitless Case-D corroboration**: resolves `$INSUNITS=0 + DIMLFAC=10/100` when a second
//!    independent physical witness (explicit unit note, enclosed claimed-area label `24.0m²`,
//!    or graphic scale bar) agrees within ±3%.
//! 5. **Graphic scale bar reader**: extracts `m_per_cad` from collinear numeric scale bars
//!    (`0 — 50 — 100 — 150 — 200m`) requiring ≥3 linear ticks and an explicit physical unit.
//! 6. **Consistent bare-numeric override witness**: recovers scale on drawings whose dimensions
//!    all carry bare numeric overrides (e.g. PDF-imported or block-scaled CAD sheets) by
//!    requiring an explicit unit note, filtering out equal-length elevation/level tags, and
//!    demanding ≥3 agreeing overrides across ≥2 distinct lengths with ≥2× runner-up dominance
//!    (inspired by `ajflow/pdf2takeoff`, Apache-2.0).

mod scale_lex;


use crate::scene_ir::SceneEntity;
use crate::{
    round_sig12, CalibratedScale, DeclaredUnitVote, DimScaleSample, UnitMismatchWarning,
};

/// Relative band within which two independently derived linear conversions are the same
/// physical value (e.g. printed overrides in `detect_override_dim_consensus`, or a saved
/// project unit against the drawing calibration).
pub const SAME_VALUE_REL_BAND: f64 = 0.02;

/// Plausible physical door leaf width range in meters (`doorWidthCheck`).
const DOOR_MIN_M: f64 = 0.55;
const DOOR_MAX_M: f64 = 1.35;
/// Above this implied door leaf width (m) under a suspect `$INSUNITS` header, the header is suspect.
const DOOR_IMPLAUSIBLE_HEADER_M: f64 = 2.5;

/// Standard enlargement factors (`< 1`, e.g. `2:1` detail = `0.5`, `10:1` = `0.1`).
pub const STANDARD_ENLARGEMENTS: &[f64] = &[0.001, 0.01, 0.1, 0.5];

/// Unified relative tolerance for grouping snapped dimension scale ratios (`batch_frames` &
/// `topology` share this exact value so `60/500` and `61.22/500` group while `60/500` and
/// `61.5/500` stay separate per #1626).
pub const DIMENSION_SCALE_CLUSTER_TOL: f64 = 0.02;

/// ISO 5455 preferred metric & common AEC/imperial scale denominators (`1:N`).
pub const PREFERRED_SCALE_DENOMS: &[f64] = &[
    1.0, 2.0, 4.0, 5.0, 8.0, 10.0, 12.0, 16.0, 20.0, 24.0, 25.0, 48.0, 50.0, 64.0, 75.0, 96.0,
    100.0, 120.0, 128.0, 150.0, 192.0, 200.0, 240.0, 250.0, 300.0, 360.0, 400.0, 480.0, 500.0,
    600.0, 750.0, 1000.0, 1200.0, 1250.0, 1500.0, 2000.0, 2500.0, 5000.0,
];

/// Relative half-width of the standard scale snap band (2.5%, both endpoints inclusive).
pub const STANDARD_SCALE_SNAP_TOL: f64 = 0.025;

/// Whether a raw dimension ratio lies in the inclusive snap band around `scale`.
///
/// This is the single band shared by [`snap_dimension_scale_ratio`] and the audit's
/// override-vs-valid-scale checks, so a ratio that snaps to `scale` is never also reported as
/// mismatching it. `f64::EPSILON` absorbs the round-off of decimal endpoints such as
/// `4.875 / 500` against `0.01` or `1.95` against `2` (relative error `0.025000000000000022`).
/// Pass the raw ratio: rounding it first to absolute decimals breaks enlargements (`0.0145`
/// rounds to `0.01`, and every ratio near `0.001` rounds to `0.0`). Non-finite inputs and a
/// non-positive `scale` never match.
pub fn within_standard_snap_band(ratio: f64, scale: f64) -> bool {
    ratio.is_finite()
        && scale.is_finite()
        && scale > 0.0
        && (ratio - scale).abs() / scale <= STANDARD_SCALE_SNAP_TOL + f64::EPSILON
}

/// Snap a finite positive dimension ratio (`shown / measured_cad`) to the nearest standard
/// enlargement or reduction scale within [`within_standard_snap_band`]; otherwise preserve
/// precision with `round_sig12`. Returns `None` for non-finite or non-positive inputs.
pub fn snap_dimension_scale_ratio(ratio: f64) -> Option<f64> {
    if !ratio.is_finite() || ratio <= 0.0 {
        return None;
    }
    let rel_err = |s: f64| (ratio - s).abs() / s;
    let snapped = STANDARD_ENLARGEMENTS
        .iter()
        .chain(PREFERRED_SCALE_DENOMS)
        .copied()
        .filter(|&s| within_standard_snap_band(ratio, s))
        .min_by(|&a, &b| rel_err(a).total_cmp(&rel_err(b)))
        .unwrap_or_else(|| round_sig12(ratio));
    Some(snapped)
}

/// Cluster raw dimension scale ratios deterministically (order-independent).
///
/// Snapped values are sorted ascending before grouping, and pairwise membership uses the
/// symmetric denominator `max(|sn|, |rep|, 1e-6)` against [`DIMENSION_SCALE_CLUSTER_TOL`] so
/// swapping two dimensions can never change the cluster assignment or winning scale (#1626).
/// Diameter-bounded greedy assignment around the sorted seed is intentional: single-linkage
/// transitive chaining would collapse distinct scales (`1.00`, `1.019`, `1.038`, ...) into one
/// cluster. Vote ties break by ascending representative scale.
pub fn cluster_scale_ratios(ratios: &[f64]) -> Vec<(f64, usize)> {
    let mut snapped: Vec<f64> = ratios
        .iter()
        .copied()
        .filter_map(snap_dimension_scale_ratio)
        .collect();
    snapped.sort_by(f64::total_cmp);
    let mut clusters: Vec<(f64, usize)> = Vec::new();
    for sn in snapped {
        if let Some(entry) = clusters.iter_mut().find(|(rep, _)| {
            let denom = sn.abs().max(rep.abs()).max(1e-6);
            (sn - *rep).abs() / denom <= DIMENSION_SCALE_CLUSTER_TOL
        }) {
            entry.1 += 1;
        } else {
            clusters.push((sn, 1));
        }
    }
    clusters.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.total_cmp(&b.0)));
    clusters
}

#[derive(Debug, Clone)]
pub struct GraphicScaleBarVote {
    pub m_per_cad: f64,
    pub tick_count: usize,
    pub max_dev: f64,
}

#[derive(Debug, Clone)]
pub struct OverrideDimConsensus {
    pub ratio: f64,
    pub support: usize,
    pub spread: f64,
}

#[derive(Debug, Clone, Default)]
pub struct SceneScaleEvidence {
    pub is_nts: bool,
    pub graphic_scale_bar: Option<GraphicScaleBarVote>,
    pub override_dim_consensus: Option<OverrideDimConsensus>,
    pub printed_scale_ratios: Vec<f64>,
    /// `(claimed_area_m2, enclosing_closed_entity_area_cad)`. The area is in squared drawing
    /// units: viewport finalize (`finalize_viewport_suffix`) already restores `SceneEntity::area`
    /// of projected geometry, so it is read as is and never divided again.
    pub area_label_witnesses: Vec<(f64, f64)>,
    /// Radii of circular quarter-turn door swings in drawing units. Geometry projected through
    /// a viewport is divided by its scale, like every other length in this struct.
    pub door_arc_radii_cad: Vec<f64>,
    pub has_cjk_text: bool,
    pub has_imperial_dim_format: bool,
    pub has_metric_range_dims: bool,
    /// Positive finite heights of native/decoded text entities in drawing units.
    pub text_heights_cad: Vec<f64>,
    /// Positive finite lengths of decoded proxy dimension chains in drawing units. Viewport
    /// finalize already restores the length of every row that is not a native DIMENSION.
    pub decoded_dim_lengths_cad: Vec<f64>,
    /// Optional physical door-leaf width range `(min_m, max_m)` injected from `RulePack`
    /// (`takeoff.room_closure.{door_min_mm, door_max_mm}`) so industrial wide doors (`2.5..6 m`)
    /// are not falsely judged against default residential single-leaf bounds (`0.55..1.35 m`).
    pub door_width_range_m: Option<(f64, f64)>,
}

impl SceneScaleEvidence {
    /// Override the physical door-leaf width sanity bounds from an explicit `RulePack`.
    pub fn with_rule_pack(mut self, pack: Option<&cad_plugin_api::RulePack>) -> Self {
        if let Some(rc) = pack.and_then(|p| p.takeoff.room_closure.as_ref()) {
            let lo = rc.door_min_mm * 0.001;
            let hi = rc.door_max_mm * 0.001;
            if lo.is_finite() && hi.is_finite() && lo > 0.0 && hi > lo {
                self.door_width_range_m = Some((lo, hi));
            }
        }
        self
    }

    #[inline]
    pub fn effective_door_width_range_m(&self) -> (f64, f64) {
        self.door_width_range_m
            .filter(|&(lo, hi)| lo.is_finite() && hi.is_finite() && lo > 0.0 && hi > lo)
            .unwrap_or((DOOR_MIN_M, DOOR_MAX_M))
    }
}

#[derive(Debug, Clone)]
struct ScaleTickToken {
    value: f64,
    unit_to_m: Option<f64>,
    cx: f64,
    cy: f64,
    height: f64,
}

#[derive(Debug, Clone)]
struct StandaloneUnitToken {
    unit_to_m: f64,
    cx: f64,
    cy: f64,
}

fn unit_str_to_m(u: &str) -> Option<f64> {
    match u.trim().to_ascii_lowercase().as_str() {
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" | "毫米" => Some(1e-3),
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" | "厘米" => Some(1e-2),
        "dm" | "分米" => Some(1e-1),
        "m" | "meter" | "meters" | "metre" | "metres" | "米" => Some(1.0),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" | "千米" | "公里" => {
            Some(1000.0)
        }
        "ft" | "foot" | "feet" | "'" => Some(0.3048),
        "in" | "inch" | "inches" | "\"" => Some(0.0254),
        _ => None,
    }
}

fn parse_scale_tick_token(raw: &str) -> Option<(f64, Option<f64>)> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 20 {
        return None;
    }
    const TICK_UNITS: [&str; 12] =
        ["mm", "cm", "dm", "km", "m", "ft", "毫米", "厘米", "分米", "千米", "公里", "米"];
    let (number, unit) = scale_lex::scale_tick(s, &TICK_UNITS)?;
    let val: f64 = number.parse().ok()?;
    if !val.is_finite() || val < 0.0 || val > 100_000.0 {
        return None;
    }
    let unit = unit.and_then(unit_str_to_m);
    Some((val, unit))
}

fn parse_pure_positive_number(raw: &str) -> Option<f64> {
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '{' | '}' | ' ' | '\t'));
    // Strip leading MText formatting prefixes such as `\A1;` or `\f...;`
    let s = if let Some(idx) = cleaned.rfind(';') {
        cleaned[idx + 1..].trim()
    } else {
        cleaned
    };
    if s.is_empty() || s.len() > 16 {
        return None;
    }
    if !s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b',')) {
        return None;
    }
    let norm = if s.contains(',') && !s.contains('.') {
        // Reject ambiguous decimals unless standard thousands grouping `1,200`
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() >= 2 && parts[1..].iter().all(|p| p.len() == 3) {
            s.replace(',', "")
        } else {
            return None;
        }
    } else {
        s.replace(',', "")
    };
    let v: f64 = norm.parse().ok()?;
    (v.is_finite() && v > 0.0 && v < 1e7).then_some(v)
}

fn parse_nts_cue(raw: &str) -> bool {
    raw.contains("无比例") || raw.contains("不按比例") || scale_lex::has_nts_cue(raw)
}

/// ISO 216 A-series sheets `A0..=A4` as `(short, long)` side in millimetres.
const ISO_A_SHEETS_MM: [(f64, f64); 5] =
    [(841.0, 1189.0), (594.0, 841.0), (420.0, 594.0), (297.0, 420.0), (210.0, 297.0)];

/// One printed-scale vote of a text line. `votable` marks whether it passes
/// `PREFERRED_SCALE_DENOMS` (checked only after sheet-bound alternatives verify consistency and
/// pick the current page's sheet).
struct RatioVote {
    ratio: f64,
    votable: bool,
    sheet: scale_lex::SheetQualifier,
}

fn extract_printed_scale_ratios(raw: &str, out: &mut Vec<f64>) {
    // Drawing-text evidence keeps every preferred, sheet-bound alternative: it only needs one to fit.
    let mut votes = Vec::new();
    let _ = printed_ratio_votes(raw, false, &mut votes);
    out.extend(votes.into_iter().filter(|v| v.votable).map(|v| v.ratio));
}

/// Pushes every printed-scale vote of `raw` into `out`. Returns `true` when `raw` also states a
/// `1:N` / `N:1` ratio (or a directly tagged / comma-listed non-unit ratio such as
/// `SCALE 1:100 SCALE 20:10` or `SCALE 1:50,20:10`) that cannot vote. Preferred-list filtering
/// for sheet-bound alternatives is deferred to [`choose_sheet_votes`] so `1:100 @ A1 / 1:141 @ A2`
/// can still validate consistency and vote `1:100` on an A1 page.
fn printed_ratio_votes(raw: &str, allow_enlargement: bool, out: &mut Vec<RatioVote>) -> bool {
    let mut unresolved = false;
    // A full-width `１` still marks a scale (`比例 １:１００`); its fragment then cannot vote.
    let one = |side: &str| side == "1" || side == "\u{ff11}";
    for r in scale_lex::printed_ratios(raw) {
        let directly_tagged = scale_lex::ends_with_scale_tag(r.before)
            || r.before
                .trim_end()
                .trim_end_matches([':', '\u{ff1a}', '-'])
                .trim_end()
                .ends_with("比例");
        if !one(r.left) && !one(r.right.as_ref()) {
            if directly_tagged || (allow_enlargement && r.comma_listed) {
                unresolved = true;
            }
            continue;
        }
        let parse_pos = |side: &str| side.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0);
        let vote = if r.fragment {
            None
        } else if r.left == "1" {
            let right: &str = &r.right;
            parse_pos(right).map(|n| (n, PREFERRED_SCALE_DENOMS.contains(&n)))
        } else if allow_enlargement {
            parse_pos(r.left).map(|n| (n.recip(), PREFERRED_SCALE_DENOMS.contains(&n)))
        } else {
            continue;
        };
        match vote {
            Some((ratio, votable)) => out.push(RatioVote { ratio, votable, sheet: r.sheet }),
            None => unresolved = true,
        }
    }

    // Imperial architectural (`1/8" = 1'-0"`, `1-1/2" = 1'-0"`, `3" = 1'-0"`) and
    // engineering (`1" = 20'`, `1" = 100'-0"`) printed scale notations.
    for (whole, num, den, feet) in scale_lex::imperial_scales(raw) {
        let whole = whole.and_then(|m| m.parse::<f64>().ok()).unwrap_or(0.0);
        let num: f64 = match num.parse::<f64>().ok() {
            Some(v) if v > 0.0 => v,
            _ => continue,
        };
        let inches_on_paper = match den.and_then(|m| m.parse::<f64>().ok()) {
            Some(den) if den > 0.0 => whole + num / den,
            None => whole + num,
            _ => continue,
        };
        let feet_real: f64 = match feet.parse::<f64>().ok() {
            Some(v) if v > 0.0 => v,
            _ => continue,
        };
        let denom = (feet_real * 12.0) / inches_on_paper;
        if denom.is_finite() && denom >= 1.0 && denom <= 10_000.0 {
            if let Some(&snapped) = PREFERRED_SCALE_DENOMS
                .iter()
                .find(|&&p| (denom - p).abs() / p <= 1e-4)
            {
                out.push(RatioVote {
                    ratio: snapped,
                    votable: true,
                    sheet: scale_lex::SheetQualifier::Absent,
                });
            } else {
                out.push(RatioVote {
                    ratio: denom,
                    votable: true,
                    sheet: scale_lex::SheetQualifier::Absent,
                });
            }
        }
    }
    unresolved
}

/// What one line's sheet-bound alternatives left to vote on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SheetChoice {
    /// Every vote went out: the line has no alternatives, or the page picked one of them.
    Voted,
    /// The alternatives agree, but the page is none of their sheets or its size is unknown.
    Unbound,
    /// The alternatives contradict each other (`1:100 @ A1 / 1:50 @ A3`).
    Conflict,
}

/// ISO 216 dimensional tolerance (mm) for trimmed A-series paper sizes:
/// ±1.5 mm up to 150 mm, ±2.0 mm above 150 mm up to 600 mm, ±3.0 mm above 600 mm.
fn iso_216_tol_mm(dim_mm: f64) -> f64 {
    if dim_mm <= 150.0 {
        1.5
    } else if dim_mm <= 600.0 {
        2.0
    } else {
        3.0
    }
}

/// ISO A size of a page in either orientation within ISO 216 tolerances.
fn iso_a_sheet(width_mm: f64, height_mm: f64) -> Option<u8> {
    let (short, long) = (width_mm.min(height_mm), width_mm.max(height_mm));
    let i = ISO_A_SHEETS_MM.iter().position(|&(s, l)| {
        (short - s).abs() <= iso_216_tol_mm(s) && (long - l).abs() <= iso_216_tol_mm(l)
    })?;
    u8::try_from(i).ok()
}

/// `SCALE 1:100 @ A1` and `SCALE 1:100 @ A1 / 1:200 @ A3` bind each ratio to its named ISO 216
/// sheet size. An unsupported sheet qualifier (`@ A5`, `@ A10`, `@ A1X`) abstains rather than
/// falling through as a free vote. Multiple sheet-bound votes must describe the same real-world
/// long side within ISO 216 dimensional tolerance intervals before preferred-list filtering is
/// applied to the vote selected for the current page.
fn choose_sheet_votes(
    votes: Vec<RatioVote>,
    sheet_mm: Option<(f64, f64)>,
    out: &mut Vec<f64>,
) -> SheetChoice {
    use scale_lex::SheetQualifier;
    let mut free_unvotable = false;
    let mut has_unsupported = false;
    let mut bound: Vec<(RatioVote, u8)> = Vec::new();
    for v in votes {
        match v.sheet {
            SheetQualifier::Absent => {
                if v.votable {
                    out.push(v.ratio);
                } else {
                    free_unvotable = true;
                }
            }
            SheetQualifier::Known(size) => bound.push((v, size)),
            SheetQualifier::Unsupported => has_unsupported = true,
        }
    }
    if has_unsupported {
        return SheetChoice::Unbound;
    }
    if bound.is_empty() {
        return if free_unvotable {
            SheetChoice::Unbound
        } else {
            SheetChoice::Voted
        };
    }
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    for &(ref v, size) in &bound {
        let Some(&(_, long)) = ISO_A_SHEETS_MM.get(usize::from(size)) else {
            return SheetChoice::Unbound;
        };
        let tol = iso_216_tol_mm(long);
        lo = lo.max(v.ratio * (long - tol));
        hi = hi.min(v.ratio * (long + tol));
    }
    if lo > hi {
        return SheetChoice::Conflict;
    }
    let page = sheet_mm.and_then(|(w, h)| iso_a_sheet(w, h));
    match bound.iter().find(|&&(_, size)| page == Some(size)) {
        Some((v, _)) if v.votable => {
            out.push(v.ratio);
            if free_unvotable {
                SheetChoice::Unbound
            } else {
                SheetChoice::Voted
            }
        }
        _ => SheetChoice::Unbound,
    }
}

fn bbox_intersects_filter(bbox: [f64; 4], filter: [f64; 4]) -> bool {
    bbox[2] >= filter[0] && bbox[0] <= filter[2] && bbox[3] >= filter[1] && bbox[1] <= filter[3]
}

/// Tick positions and heights arrive in drawing units (`extract_with_space_scale` undoes the
/// viewport scale), so the absolute row floors `height.max(1.0)` and `(h * 1.25).max(2.0)` are drawing
/// units too. A metre drawing seen through a viewport bands exactly as it does in model space;
/// the floors are wide for such drawings in both spaces alike, not a viewport regression.
fn detect_graphic_scale_bar(
    ticks: &[ScaleTickToken],
    unit_tokens: &[StandaloneUnitToken],
) -> Option<GraphicScaleBarVote> {
    if ticks.len() < 3 {
        return None;
    }

    let mut candidates: Vec<GraphicScaleBarVote> = Vec::new();
    for horizontal in [true, false] {
        // Group tokens by alignment on the transverse axis.
        let mut indexed: Vec<(usize, f64, f64)> = ticks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                if horizontal {
                    (i, t.cy, t.cx)
                } else {
                    (i, t.cx, t.cy)
                }
            })
            .collect();
        indexed.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)));

        let mut band_start = 0usize;
        while band_start < indexed.len() {
            let anchor_t = indexed[band_start].1;
            let anchor_h = ticks[indexed[band_start].0].height.abs().max(1.0);
            let tol = (anchor_h * 1.25).max(2.0);
            let mut band_end = band_start + 1;
            while band_end < indexed.len() && (indexed[band_end].1 - anchor_t).abs() <= tol {
                band_end += 1;
            }
            if band_end - band_start >= 3 {
                let mut row: Vec<&ScaleTickToken> = indexed[band_start..band_end]
                    .iter()
                    .map(|&(idx, _, _)| &ticks[idx])
                    .collect();
                row.sort_by(|a, b| {
                    let pa = if horizontal { a.cx } else { a.cy };
                    let pb = if horizontal { b.cx } else { b.cy };
                    pa.total_cmp(&pb)
                });

                // Try every `0` token in this band as the left/bottom origin of a scale bar.
                for start in 0..row.len() {
                    if row[start].value.abs() > 1e-9 {
                        continue;
                    }
                    let p0 = if horizontal { row[start].cx } else { row[start].cy };
                    let mut seq: Vec<&ScaleTickToken> = vec![row[start]];
                    for cand in row.iter().skip(start + 1) {
                        let pc = if horizontal { cand.cx } else { cand.cy };
                        let Some(&prev) = seq.last() else {
                            continue;
                        };
                        let pp = if horizontal { prev.cx } else { prev.cy };
                        if cand.value <= prev.value + 1e-9 || pc <= pp + 1e-6 {
                            continue;
                        }
                        if seq.len() == 1 {
                            seq.push(cand);
                        } else {
                            let first_dv = seq[1].value - seq[0].value;
                            let first_dp =
                                (if horizontal { seq[1].cx } else { seq[1].cy }) - p0;
                            let slope = first_dp / first_dv;
                            let cur_slope = (pc - p0) / (cand.value - seq[0].value);
                            if (cur_slope - slope).abs() / slope.max(1e-12) <= 0.14 {
                                seq.push(cand);
                            } else if seq.len() >= 3 {
                                break;
                            }
                        }
                        if seq.len() >= 10 {
                            break;
                        }
                    }
                    if seq.len() < 3 {
                        continue;
                    }
                    // Determine explicit physical unit from ticks or an adjacent unit token.
                    let mut units: Vec<f64> = seq.iter().filter_map(|t| t.unit_to_m).collect();
                    let Some(&last) = seq.last() else {
                        continue;
                    };
                    if units.is_empty() {
                        let first = row[start];
                        let bar_span = (last.cx - first.cx).hypot(last.cy - first.cy);
                        let reach = (last.height.abs() * 4.5).max(bar_span * 0.25);
                        let dx = last.cx - first.cx;
                        let dy = last.cy - first.cy;
                        let len2 = dx * dx + dy * dy;
                        for ut in unit_tokens {
                            let t = if len2 > 1e-12 {
                                (((ut.cx - first.cx) * dx + (ut.cy - first.cy) * dy) / len2)
                                    .clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let px = first.cx + t * dx;
                            let py = first.cy + t * dy;
                            let d = (ut.cx - px).hypot(ut.cy - py);
                            if d <= reach {
                                units.push(ut.unit_to_m);
                                break;
                            }
                        }
                    }
                    let Some(&u_m) = units.first() else {
                        continue;
                    };
                    if units.iter().any(|&u| (u - u_m).abs() / u_m > 0.01) {
                        continue;
                    }
                    let span_cad = (if horizontal { last.cx } else { last.cy }) - p0;
                    let span_val = last.value - seq[0].value;
                    if span_cad <= 1e-6 || span_val <= 1e-6 {
                        continue;
                    }
                    let slope = span_cad / span_val;
                    let mut max_dev = 0.0f64;
                    let mut linear_ok = true;
                    for tk in seq.iter().skip(1) {
                        let dp = (if horizontal { tk.cx } else { tk.cy }) - p0;
                        let dv = tk.value - seq[0].value;
                        let dev = ((dp / dv) - slope).abs() / slope;
                        max_dev = max_dev.max(dev);
                        if dev > 0.12 {
                            linear_ok = false;
                            break;
                        }
                    }
                    if !linear_ok {
                        continue;
                    }
                    let m_per_cad = (span_val * u_m) / span_cad;
                    if m_per_cad.is_finite() && m_per_cad > 1e-6 && m_per_cad < 1e4 {
                        candidates.push(GraphicScaleBarVote {
                            m_per_cad,
                            tick_count: seq.len(),
                            max_dev,
                        });
                    }
                }
            }
            band_start = band_end;
        }
    }

    if candidates.is_empty() {
        return None;
    }
    // Prefer the bar with the most ticks (and lowest linearity deviation); reject if two bars disagree > 5%.
    candidates.sort_by(|a, b| {
        b.tick_count
            .cmp(&a.tick_count)
            .then_with(|| a.max_dev.total_cmp(&b.max_dev))
    });
    let best = candidates[0].clone();
    if candidates
        .iter()
        .skip(1)
        .any(|c| (c.m_per_cad - best.m_per_cad).abs() / best.m_per_cad > 0.05)
    {
        return None;
    }
    Some(best)
}

/// Consensus over bare-numeric overridden dimensions (`override_val / measured_cad`).
/// Mirrors `pdf2takeoff::dimensions.ts::dimensionScale` with order-independent 1D mode finding:
///   - Drops level/elevation tags (same drawn length with different printed values);
///   - Finds the densest `±5%` relative window (completely invariant to entity ordering);
///   - Requires `support >= 3`, `>= 2` distinct lengths (`max/min >= 1.15`), and
///     `support >= 2 * runner_up_support`.
fn detect_override_dim_consensus(raw_pairs: &[(f64, f64)]) -> Option<OverrideDimConsensus> {
    if raw_pairs.len() < 3 {
        return None;
    }
    // Filter out level/ceiling tags that share the same line length for different printed numbers.
    let mut filtered: Vec<(f64, f64, f64)> = raw_pairs
        .iter()
        .copied()
        .filter(|&(val, meas)| {
            !raw_pairs.iter().any(|&(ov, om)| {
                (val - ov).abs() / val.max(ov).max(1e-12) > SAME_VALUE_REL_BAND
                    && (meas - om).abs() / meas.max(om).max(1e-12) < 0.01
            })
        })
        .map(|(val, meas)| (val, meas, val / meas))
        .filter(|&(_, _, r)| r.is_finite() && r > 1e-4 && r < 1e6)
        .collect();

    if filtered.len() < 3 {
        return None;
    }
    filtered.sort_by(|a, b| a.2.total_cmp(&b.2));

    // Order-independent sliding-window mode search: pick the `±5%` band with maximum support
    // (tie-break: tighter relative spread).
    let find_best_band = |items: &[(f64, f64, f64)]| -> Option<(usize, usize)> {
        if items.is_empty() {
            return None;
        }
        let mut best: Option<(usize, usize, f64)> = None;
        let mut right = 0usize;
        for left in 0..items.len() {
            let lo = items[left].2;
            // Band `[lo, hi]` fits within ±5% of its midpoint iff `hi / lo <= 1.05 / 0.95`.
            let max_hi = lo * (1.05 / 0.95);
            while right < items.len() && items[right].2 <= max_hi {
                right += 1;
            }
            let count = right - left;
            let spread = (items[right - 1].2 - lo) / lo.max(1e-12);
            let better = match best {
                None => true,
                Some((bl, br, bs)) => {
                    let bc = br - bl;
                    count > bc || (count == bc && spread < bs)
                }
            };
            if better {
                best = Some((left, right, spread));
            }
        }
        best.map(|(l, r, _)| (l, r))
    };

    let (top_l, top_r) = find_best_band(&filtered)?;
    let top_members = &filtered[top_l..top_r];
    let support = top_members.len();

    // Find largest rival mode strictly outside the winning band.
    let mut remainder: Vec<(f64, f64, f64)> = Vec::with_capacity(filtered.len() - support);
    remainder.extend_from_slice(&filtered[..top_l]);
    remainder.extend_from_slice(&filtered[top_r..]);
    let runner_up = find_best_band(&remainder)
        .map(|(l, r)| r - l)
        .unwrap_or(0);

    if support < 3 || (runner_up > 0 && support < 2 * runner_up) {
        return None;
    }
    // Require genuinely distinct drawn lengths (prevents constant repeated fake overrides).
    let mut min_m = f64::INFINITY;
    let mut max_m = 0.0f64;
    for &(_, meas, _) in top_members {
        min_m = min_m.min(meas);
        max_m = max_m.max(meas);
    }
    if !(min_m > 0.0 && max_m / min_m >= 1.15) {
        return None;
    }
    let med = if support % 2 == 1 {
        top_members[support / 2].2
    } else {
        0.5 * (top_members[support / 2 - 1].2 + top_members[support / 2].2)
    };
    let spread = top_members
        .iter()
        .map(|m| (m.2 - med).abs() / med.max(1e-12))
        .fold(0.0f64, f64::max);
    Some(OverrideDimConsensus {
        ratio: med,
        support,
        spread,
    })
}

/// Relative circularity tolerance for door evidence. A float32 block scale such as
/// `yscale = 0.99999994` is about 6e-8 from uniform, while a door block stretched on
/// purpose is off by percent. The radius error admitted here is negligible.
const DOOR_ARC_CIRCLE_REL_TOL: f64 = 1e-6;

/// Only a complete circular projection can supply a door radius. Tilted or
/// non-uniformly scaled arcs can project to ellipses, and clipped fragments
/// no longer carry the source conic. Near-uniform round-off still counts as a circle.
fn projected_door_radius(e: &SceneEntity) -> Option<f64> {
    if e.etype != "ARC" || !e.length.is_finite() || e.length <= 0.0 {
        return None;
    }
    let arc = e.projected_arc.as_deref()?;
    // Keep the existing length/radius band, which is the sweep in radians.
    if !(1.30..=1.85).contains(&arc.sweep.abs()) {
        return None;
    }
    crate::scene_ir::projected_circle_radius(*arc).or_else(|| {
        let (ru, rv) = (arc.u.0.hypot(arc.u.1), arc.v.0.hypot(arc.v.1));
        let dot = arc.u.0 * arc.v.0 + arc.u.1 * arc.v.1;
        let tol = DOOR_ARC_CIRCLE_REL_TOL * ru.max(rv);
        (ru.is_finite() && rv.is_finite() && ru.min(rv) > 0.0
            && (ru - rv).abs() <= tol && dot.abs() <= tol * ru.max(rv))
            .then(|| 0.5 * (ru + rv))
    })
}

/// `SceneEntity::length` of a row in drawing units. `finalize_viewport_suffix` divides the
/// length of every viewport row by the viewport scale except a native DIMENSION, whose
/// measurement comes from `effective_dim(raw × insert_scale)` with the viewport matrix in the
/// insert scale and so stays in scene (paper) units. Mirror that rule instead of dividing twice.
fn row_length_in_drawing_units(e: &SceneEntity, unit: f64) -> f64 {
    if e.etype == "DIMENSION" { e.length / unit } else { e.length }
}

impl SceneScaleEvidence {
    pub fn extract(
        entities: &[SceneEntity],
        norm_bbox: Option<[f64; 4]>,
        include_occluded: bool,
        host_only: bool,
    ) -> Self {
        Self::extract_with_space_scale(entities, norm_bbox, include_occluded, host_only, |_| 1.0)
    }

    pub(crate) fn extract_with_space_scale(
        entities: &[SceneEntity],
        norm_bbox: Option<[f64; 4]>,
        include_occluded: bool,
        host_only: bool,
        space_scale: impl Fn(&str) -> f64,
    ) -> Self {
        let mut ev = Self::default();
        let mut ticks: Vec<ScaleTickToken> = Vec::new();
        let mut unit_tokens: Vec<StandaloneUnitToken> = Vec::new();
        let mut override_pairs: Vec<(f64, f64)> = Vec::new();
        let mut closed_polys: Vec<([f64; 4], f64)> = Vec::new();
        let mut area_texts: Vec<(f64, f64, f64)> = Vec::new(); // (cx, cy, claimed_m2)
        let mut metric_dim_count = 0usize;
        let mut last_space: Option<(&str, f64)> = None;

        for e in entities {
            if host_only && e.source_document_id != 0 {
                continue;
            }
            if !include_occluded && e.occluded_by_wipeout {
                continue;
            }
            if let Some(nb) = norm_bbox {
                if !bbox_intersects_filter(e.bbox, nb) {
                    continue;
                }
            }
            let cx = 0.5 * (e.bbox[0] + e.bbox[2]);
            let cy = 0.5 * (e.bbox[1] + e.bbox[3]);
            // Scene coordinates of viewport geometry (bbox, text height, projected arc axes and
            // DIMENSION measurements) are drawing units times the viewport scale, while viewport
            // finalize has already restored `area` and non-DIMENSION `length`. Report every
            // witness in drawing units so they vote together.
            let unit = match last_space.filter(|&(space, _)| space == e.space) {
                Some((_, unit)) => unit,
                None => {
                    let unit = space_scale(&e.space);
                    last_space = Some((e.space.as_str(), unit));
                    unit
                }
            };

            // 1. Collect closed entity areas for area-label cross-check witness.
            if e.closed && e.area.is_finite() && e.area > 1e-6 {
                closed_polys.push((e.bbox, e.area));
            }

            // 2. Collect text heights, decoded lengths and door-swing radii.
            if (matches!(e.etype.as_str(), "TEXT" | "MTEXT") || e.custom_decoded_text)
                && e.height.is_finite()
                && e.height > 0.0
            {
                ev.text_heights_cad.push(e.height / unit);
            }
            if e.representation == crate::scene_ir::spatial::Representation::DecodedProxy
                && !e.closed
                && e.height.is_finite()
                && e.height > 0.0
                && e.length.is_finite()
                && e.length > 0.0
            {
                ev.decoded_dim_lengths_cad.push(row_length_in_drawing_units(e, unit));
            }
            if let Some(radius) = projected_door_radius(e) {
                // Axes are in scene coordinates. Undo the viewport scale directly:
                // dividing summed arc lengths by the sweep can move a width past a limit.
                ev.door_arc_radii_cad.push(radius / unit);
            }

            // 3. Inspect DIMENSION entities (override witness + imperial/metric format cues).
            // Only length-bearing subtypes may witness a linear scale (fail closed).
            if let Some(ref dim) = e.dimension {
                if dim.bears_length() {
                    if let Some(ref shown) = e.text {
                        if shown.contains('\'') || shown.contains('"') {
                            ev.has_imperial_dim_format = true;
                        } else if let Some(v) = parse_pure_positive_number(shown) {
                            if (500.0..=60_000.0).contains(&v) {
                                metric_dim_count += 1;
                            }
                        }
                    }
                    if let (Some(ref ov), Some(meas)) = (&dim.override_text, dim.measured_cad) {
                        let ov_t = ov.trim();
                        if !ov_t.is_empty() && !ov_t.contains("<>") && meas.is_finite() && meas > 1e-6
                        {
                            if let Some(val) = parse_pure_positive_number(ov_t) {
                                // `measured_cad` includes the viewport scale (finalize skips
                                // DIMENSION), so bring it to drawing units like the other witnesses.
                                override_pairs.push((val, meas.abs() / unit));
                            }
                        }
                    }
                }
            }

            // 4. Inspect text entities for NTS, scale notes, CJK, graphic scale bar, and area labels.
            if let Some(ref txt) = e.text {
                let s = txt.trim();
                if s.is_empty() {
                    continue;
                }
                if !ev.has_cjk_text
                    && s.chars()
                        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                {
                    ev.has_cjk_text = true;
                }
                if parse_nts_cue(s) {
                    ev.is_nts = true;
                }
                extract_printed_scale_ratios(s, &mut ev.printed_scale_ratios);

                if matches!(e.etype.as_str(), "TEXT" | "MTEXT") {
                    if let Some((val, unit_to_m)) = parse_scale_tick_token(s) {
                        // Bar spacing becomes metres per drawing unit, as for the other witnesses.
                        ticks.push(ScaleTickToken {
                            value: val,
                            unit_to_m,
                            cx: cx / unit,
                            cy: cy / unit,
                            height: e.height.abs().max((e.bbox[3] - e.bbox[1]).abs()) / unit,
                        });
                    } else if s.len() <= 8 {
                        if let Some(u_m) = unit_str_to_m(s) {
                            unit_tokens.push(StandaloneUnitToken {
                                unit_to_m: u_m,
                                cx: cx / unit,
                                cy: cy / unit,
                            });
                        }
                    }
                    if s.len() <= 32 {
                        if let Some(area_m2) = cad_kernel::format_units::parse_claimed_area_m2(s) {
                            if area_m2.is_finite() && area_m2 > 0.05 && area_m2 < 1e7 {
                                area_texts.push((cx, cy, area_m2));
                            }
                        }
                    }
                }
            }
        }

        ev.has_metric_range_dims = metric_dim_count >= 2;
        ev.graphic_scale_bar = detect_graphic_scale_bar(&ticks, &unit_tokens);
        ev.override_dim_consensus = detect_override_dim_consensus(&override_pairs);

        // Pair each claimed-area label with its smallest enclosing closed polygon (never an outer frame).
        for (ax, ay, area_m2) in area_texts {
            let best_poly = closed_polys
                .iter()
                .filter(|&&(bb, _)| ax >= bb[0] && ax <= bb[2] && ay >= bb[1] && ay <= bb[3])
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some(&(_, poly_area_cad)) = best_poly {
                ev.area_label_witnesses.push((area_m2, poly_area_cad));
            }
        }

        ev
    }
}

/// `$INSUNITS` codes a template often leaves on millimetre drawings: the header's metres per
/// unit, the source tag, how many millimetre door arcs it takes, and whether cues must be strict.
const FAKE_HEADER_RULES: &[(i16, f64, &str, usize, bool)] = &[
    (1, 0.0254, "physical_sanity_fake_inches_to_mm", 1, false),
    (2, 0.3048, "physical_sanity_fake_feet_to_mm", 3, true),
    (5, 0.01, "physical_sanity_fake_cm_to_mm", 3, true),
    (6, 1.0, "physical_sanity_fake_meters_to_mm", 3, true),
];

/// Whether the physical-sanity rule can read this header as a template on a millimetre drawing.
/// Any other header is final, so callers need no scene evidence for it.
pub fn header_may_be_fake_mm(header_insunits: i16) -> bool {
    FAKE_HEADER_RULES.iter().any(|rule| rule.0 == header_insunits)
}

/// Whether a resolver source is the physical-sanity verdict that the header was a template.
pub fn is_fake_header_mm_source(source: &str) -> bool {
    FAKE_HEADER_RULES.iter().any(|rule| rule.2 == source)
}

fn detect_fake_header_mm_override(
    header_insunits: i16,
    evidence: &SceneScaleEvidence,
) -> Option<&'static str> {
    let &(_, hdr_m, source_tag, min_mm_door_arcs, require_strict_cues) =
        FAKE_HEADER_RULES.iter().find(|rule| rule.0 == header_insunits)?;

    let (door_min_m, door_max_m) = evidence.effective_door_width_range_m();
    let implausible_header_m = (door_max_m * 1.85).max(DOOR_IMPLAUSIBLE_HEADER_M);

    // Filter to 90-degree arcs whose radii are plausible millimeter door leaves,
    // preventing dense small MEP duct/pipe elbow arcs (e.g. r=10..200 mm) from pulling the global
    // arc median below `door_min_m`.
    let mut mm_door_arcs: Vec<f64> = evidence
        .door_arc_radii_cad
        .iter()
        .copied()
        .filter(|&r| (door_min_m..=door_max_m).contains(&(r * 0.001)))
        .collect();
    if mm_door_arcs.len() < min_mm_door_arcs {
        return None;
    }

    // Never override if the drawing already carries a comparable or larger set of plausible door
    // arcs in the declared header unit (protects genuine Inches/Feet/cm/Meters drawings and
    // industrial wide doors configured via RulePack).
    let hdr_door_arcs = evidence
        .door_arc_radii_cad
        .iter()
        .filter(|&&r| (door_min_m..=door_max_m).contains(&(r * hdr_m)))
        .count();
    if hdr_door_arcs > 0 && mm_door_arcs.len() < 2 * hdr_door_arcs {
        return None;
    }

    mm_door_arcs.sort_by(f64::total_cmp);
    let med_r = *mm_door_arcs.get(mm_door_arcs.len() / 2)?;
    let implied_header_m = med_r * hdr_m;
    let implied_mm_m = med_r * 0.001;
    let has_metric_cues = if require_strict_cues {
        evidence.has_metric_range_dims
            && (evidence.has_cjk_text || !evidence.printed_scale_ratios.is_empty())
    } else {
        evidence.has_cjk_text
            || !evidence.printed_scale_ratios.is_empty()
            || evidence.has_metric_range_dims
    };

    if implied_header_m > implausible_header_m
        && (door_min_m..=door_max_m).contains(&implied_mm_m)
        && has_metric_cues
    {
        Some(source_tag)
    } else {
        None
    }
}

/// Multi-source scale resolver layering `SceneScaleEvidence` onto `resolve_m_per_cad_with_vote`.
/// Preserves every V5/V6 fail-closed guardrail while recovering real-world Chinese & international
/// drawings via independent physical corroboration.
#[allow(clippy::too_many_arguments)]
pub fn resolve_m_per_cad_with_scene_evidence(
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
    header_insunits: i16,
    header_to_m: Option<f64>,
    raw_unit_mismatch: Option<&UnitMismatchWarning>,
    declared_unit_vote: &DeclaredUnitVote,
    samples: &[DimScaleSample],
    fallback_calibrated: Option<&CalibratedScale>,
    evidence: &SceneScaleEvidence,
) -> crate::scale_metrics::ScaleResolution {
    // Include scene-only evidence (NTS, graphic bars and overrides) before applying the guard.
    if let (None, Some(factor)) = (explicit_to_m, scale_arg) {
        let baseline = resolve_m_per_cad_with_scene_evidence(
            None, None, header_insunits, header_to_m, raw_unit_mismatch, declared_unit_vote,
            samples, fallback_calibrated, evidence,
        );
        return crate::scale_metrics::with_manual_scale(
            baseline, factor, header_to_m, raw_unit_mismatch, declared_unit_vote,
        );
    }
    // Rule 0: Explicit NTS sheet with zero calibrating dims & no graphic scale bar abstains cleanly.
    if explicit_to_m.is_none()
        && evidence.is_nts
        && samples.is_empty()
        && evidence.graphic_scale_bar.is_none()
        && evidence.override_dim_consensus.is_none()
    {
        return (
            None,
            None,
            "uncalibrated".to_string(),
            Some("not_to_scale".to_string()),
            false,
        );
    }

    let (resolved, mut cal_opt, source, reason, emit_warn) =
        crate::resolve_m_per_cad_with_vote(
            explicit_to_m,
            scale_arg,
            header_insunits,
            header_to_m,
            raw_unit_mismatch,
            declared_unit_vote,
            samples,
            fallback_calibrated,
        );

    if explicit_to_m.is_some() {
        return (resolved, cal_opt, source, reason, emit_warn);
    }

    // Never bypass explicit conflicting unit declarations (`P0-6` / `BOMB-7`).
    if declared_unit_vote.conflict_reason().is_some() {
        return (resolved, cal_opt, source, reason, emit_warn);
    }

    let note_m = declared_unit_vote
        .verified_len_to_m()
        .or_else(|| raw_unit_mismatch.map(|w| w.declared_scale_to_m));
    let has_dimpost = samples.iter().any(|s| s.dimpost_unit_to_m.is_some());
    let has_explicit_em = samples.iter().any(|s| s.explicit_m_per_cad.is_some());

    // Rule 1: Physical sanity override (`doorWidthCheck`) for fake `$INSUNITS` templates
    // (`Inches`, `Feet`, `Centimeters`, `Meters`) on un-noted metric millimeter drawings
    // (filtering out small MEP elbow arcs while sparing genuine drawings in those units).
    if resolved.is_some()
        && source == "insunits"
        && note_m.is_none()
        && !has_dimpost
        && !has_explicit_em
        && !evidence.has_imperial_dim_format
        && !evidence.door_arc_radii_cad.is_empty()
    {
        if let Some(override_source) = detect_fake_header_mm_override(header_insunits, evidence) {
            if let Some(ref mut cal) = cal_opt {
                cal.confidence = "medium";
            }
            return (
                Some(0.001),
                cal_opt,
                override_source.to_string(),
                None,
                true,
            );
        }
    }

    // Rule 2: Directional Case-B disambiguation (e.g. `$INSUNITS=4 (mm)`, `DIMLFAC=10.0`,
    // explicit unit note `"以cm计"` -> `hm/nm = 0.1 != 10.0`, so `DIMLFAC=10` CANNOT be a
    // header->note unit conversion; it is unambiguously a drawing scale in `nm`).
    // Strictly preserves `test_v5_plan_gates.py` where `cm(0.01) -> mm(0.001)` has `hm/nm == 10.0 == dimlfac`.
    if resolved.is_none()
        && reason.as_deref() == Some("dimlfac_scale_or_unit_ambiguous")
        && !has_dimpost
        && !has_explicit_em
    {
        if let (Some(ref mut cal), Some(hm), Some(nm)) =
            (cal_opt.as_mut(), (header_insunits != 0).then_some(header_to_m).flatten(), note_m)
        {
            let dimlfac = cal.value;
            let conv_ratio = hm / nm;
            let matches_header_to_note_conv =
                (dimlfac - conv_ratio).abs() / conv_ratio.max(1e-12) <= 0.05;
            if !matches_header_to_note_conv && cal.n_dims >= 3 && cal.spread <= 0.02 {
                let m_per_cad = round_sig12(dimlfac * nm);
                cal.confidence = "medium";
                return (
                    Some(m_per_cad),
                    cal_opt,
                    "note×dimlfac_scale".to_string(),
                    None,
                    false,
                );
            }
        }
    }

    // Rule 3: Unitless Case-D (`$INSUNITS == 0` + standard `DIMLFAC`) corroboration via:
    //   (a) explicit unit note (no header unit exists to convert from),
    //   (b) enclosed claimed-area label (`24.0m²` vs `loop_area_cad`), or
    //   (c) graphic scale bar agreement.
    if resolved.is_none()
        && reason.as_deref() == Some("dimlfac_scale_or_unit_ambiguous")
        && header_insunits == 0
        && !has_dimpost
        && !has_explicit_em
    {
        if let Some(ref mut cal) = cal_opt {
            let dimlfac = cal.value;
            if cal.n_dims >= 3 && cal.spread <= 0.02 {
                if let Some(nm) = note_m {
                    let m_per_cad = round_sig12(dimlfac * nm);
                    cal.confidence = "medium";
                    return (
                        Some(m_per_cad),
                        cal_opt,
                        "note×dimlfac_unitless".to_string(),
                        None,
                        false,
                    );
                }
                // Check standard metric display units `[mm, cm, m]` against independent physical witnesses.
                const METRIC_UNITS: &[f64] = &[0.001, 0.01, 1.0];
                if let Some(ref bar) = evidence.graphic_scale_bar {
                    let matches: Vec<f64> = METRIC_UNITS
                        .iter()
                        .copied()
                        .filter(|&u| ((dimlfac * u) - bar.m_per_cad).abs() / bar.m_per_cad <= 0.05)
                        .collect();
                    if matches.len() == 1 {
                        let m_per_cad = round_sig12(dimlfac * matches[0]);
                        cal.confidence = "high";
                        return (
                            Some(m_per_cad),
                            cal_opt,
                            "dimlfac×scale_bar_corroborated".to_string(),
                            None,
                            false,
                        );
                    }
                }
                if !evidence.area_label_witnesses.is_empty() {
                    let matches: Vec<f64> = METRIC_UNITS
                        .iter()
                        .copied()
                        .filter(|&u| {
                            let cand = dimlfac * u;
                            evidence.area_label_witnesses.iter().any(|&(a_m2, a_cad)| {
                                let w_m = (a_m2 / a_cad).sqrt();
                                (cand - w_m).abs() / w_m.max(1e-12) <= 0.03
                            })
                        })
                        .collect();
                    if matches.len() == 1 {
                        let m_per_cad = round_sig12(dimlfac * matches[0]);
                        cal.confidence = "medium";
                        return (
                            Some(m_per_cad),
                            cal_opt,
                            "dimlfac×area_label_corroborated".to_string(),
                            None,
                            false,
                        );
                    }
                }
            }
        }
    }

    // Rules 4-6: No calibrating native dimensions (graphic scale bar, overridden dim consensus,
    // or geometrically corroborated unambiguous declared unit note on unitless sheets).
    if resolved.is_none() && reason.as_deref() == Some("no_calibrating_dimensions") {
        let unitless_note_m = (header_insunits == 0 && !emit_warn)
            .then(|| declared_unit_vote.verified_len_to_m())
            .flatten();
        if let Some(out) = resolve_no_dim_fallbacks(header_to_m, note_m, unitless_note_m, evidence)
        {
            return out;
        }
    }

    (resolved, cal_opt, source, reason, emit_warn)
}

fn sorted_median_positive(vals: &[f64]) -> Option<f64> {
    let mut clean: Vec<f64> = vals
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if clean.is_empty() {
        return None;
    }
    clean.sort_by(f64::total_cmp);
    let mid = clean.len() / 2;
    Some(if clean.len() % 2 == 1 {
        clean[mid]
    } else {
        0.5 * (clean[mid - 1] + clean[mid])
    })
}

/// Geometrically corroborate an unambiguous declared unit note (`nm` m/CAD) on a unitless
/// (`$INSUNITS == 0`), native-dimension-free sheet. Fails closed (`None`) on conflicting
/// witnesses or when zero independent architectural cues corroborate `nm`.
fn corroborate_unitless_declared_note(nm: f64, evidence: &SceneScaleEvidence) -> Option<usize> {
    if !nm.is_finite() || nm <= 0.0 {
        return None;
    }
    const METRIC_UNITS: &[f64] = &[0.001, 0.01, 1.0];
    if evidence.has_imperial_dim_format
        && METRIC_UNITS.iter().any(|&u| (nm - u).abs() / u <= 0.02)
    {
        return None;
    }
    let (door_min_m, door_max_m) = evidence.effective_door_width_range_m();
    let count_door_hits = |u: f64| {
        evidence
            .door_arc_radii_cad
            .iter()
            .filter(|&&r| r.is_finite() && (door_min_m..=door_max_m).contains(&(r * u)))
            .count()
    };
    let nm_door_hits = count_door_hits(nm);
    let max_rival_hits = METRIC_UNITS
        .iter()
        .copied()
        .filter(|&u| (u - nm).abs() / nm > 0.05)
        .map(count_door_hits)
        .max()
        .unwrap_or(0);
    if max_rival_hits > 0 && (nm_door_hits == 0 || nm_door_hits < max_rival_hits) {
        return None;
    }
    let door_ok = nm_door_hits >= 1 && (max_rival_hits == 0 || nm_door_hits >= 2 * max_rival_hits);

    let dim_ok = evidence.decoded_dim_lengths_cad.len() >= 2
        && sorted_median_positive(&evidence.decoded_dim_lengths_cad).is_some_and(|med| {
            let in_range = evidence
                .decoded_dim_lengths_cad
                .iter()
                .filter(|&&l| l.is_finite() && (0.3..=500.0).contains(&(l * nm)))
                .count();
            (0.5..=250.0).contains(&(med * nm))
                && in_range * 10 >= evidence.decoded_dim_lengths_cad.len() * 7
        });

    let mut text_ok = false;
    let mut text_conflict = false;
    if evidence.text_heights_cad.len() >= 3 {
        if let Some(med_h) = sorted_median_positive(&evidence.text_heights_cad) {
            let h_mm = med_h * nm * 1000.0;
            let scales: Vec<f64> = evidence
                .printed_scale_ratios
                .iter()
                .copied()
                .filter(|&s| s.is_finite() && (1.0..=5000.0).contains(&s))
                .collect();
            if !scales.is_empty() {
                if scales.iter().any(|&s| (1.5..=10.0).contains(&(h_mm / s))) {
                    text_ok = true;
                } else if !scales.iter().any(|&s| (1.0..=15.0).contains(&(h_mm / s))) {
                    text_conflict = true;
                }
            } else if (80.0..=1500.0).contains(&h_mm) {
                text_ok = true;
            } else if !(10.0..=5000.0).contains(&h_mm) {
                text_conflict = true;
            }
        }
    }
    if text_conflict {
        return None;
    }
    let witnesses = usize::from(door_ok) + usize::from(dim_ok) + usize::from(text_ok);
    (witnesses > 0).then_some(witnesses)
}

fn resolve_no_dim_fallbacks(
    header_to_m: Option<f64>,
    note_m: Option<f64>,
    unitless_note_m: Option<f64>,
    evidence: &SceneScaleEvidence,
) -> Option<(
    Option<f64>,
    Option<CalibratedScale>,
    String,
    Option<String>,
    bool,
)> {
    // Rule 4: Graphic scale bar fallback when zero associative dimensions exist (`CN-DWG-03`).
    if let Some(ref bar) = evidence.graphic_scale_bar {
        let m_per_cad = match header_to_m {
            Some(hm) if hm > 0.0 && (bar.m_per_cad - hm).abs() / hm <= 0.015 => hm,
            _ => round_sig12(bar.m_per_cad),
        };
        return Some((
            Some(m_per_cad),
            Some(CalibratedScale {
                value: round_sig12(bar.m_per_cad / header_to_m.unwrap_or(1.0)),
                n_dims: bar.tick_count,
                spread: round_sig12(bar.max_dev),
                confidence: "medium",
            }),
            "graphic_scale_bar".to_string(),
            None,
            false,
        ));
    }
    // Rule 5: Consistent bare-numeric overridden dimensions + verified unit note (`CN-DWG-05/06`).
    if let (Some(nm), Some(ref ov)) = (note_m, &evidence.override_dim_consensus) {
        return Some((
            Some(round_sig12(ov.ratio * nm)),
            Some(CalibratedScale {
                value: round_sig12(ov.ratio),
                n_dims: ov.support,
                spread: round_sig12(ov.spread),
                confidence: "medium",
            }),
            "note×override_dim_consensus".to_string(),
            None,
            false,
        ));
    }
    // Rule 6: Unambiguous declared unit note on a unitless, native-dimension-free sheet,
    // accepted only when corroborated by independent architectural geometry.
    if let Some(nm) = unitless_note_m {
        if let Some(witnesses) = corroborate_unitless_declared_note(nm, evidence) {
            return Some((
                Some(round_sig12(nm)),
                Some(CalibratedScale {
                    value: 1.0,
                    n_dims: witnesses,
                    spread: 0.0,
                    confidence: "medium",
                }),
                "note_unit_corroborated".to_string(),
                None,
                false,
            ));
        }
    }
    None
}

/// Text token in PDF paper-millimetre coordinates used for unified sheet scale calibration.
#[derive(Debug, Clone, Copy)]
pub struct PdfScaleText<'a> {
    pub text: &'a str,
    pub cx_mm: f64,
    pub cy_mm: f64,
    pub height_mm: f64,
}

/// Result of calibrating a vector PDF sheet from paper millimetres to real-world millimetres.
#[derive(Debug, Clone)]
pub struct PdfScaleResolution {
    /// Scale denominator `N` in `1:N` (real-world mm per paper mm). `None` when uncalibrated or NTS.
    pub ratio: Option<f64>,
    pub is_nts: bool,
    pub source: &'static str,
}

/// Resolve the physical scale ratio (`1:N`, real-world mm per paper mm) of a vector PDF sheet
/// using the exact same graphic-scale-bar, NTS abstention, and printed-ratio primitives as DWG/DXF.
pub fn resolve_pdf_paper_scale(texts: &[PdfScaleText<'_>]) -> PdfScaleResolution {
    resolve_pdf_paper_scale_on_sheet(texts, None)
}

/// [`resolve_pdf_paper_scale`] on a page of known size `(width_mm, height_mm)`, which picks the
/// ratio of sheet-bound alternatives such as `SCALE 1:100 @ A1 / 1:200 @ A3`.
pub fn resolve_pdf_paper_scale_on_sheet(
    texts: &[PdfScaleText<'_>],
    sheet_mm: Option<(f64, f64)>,
) -> PdfScaleResolution {
    let mut is_nts = false;
    let mut ticks: Vec<ScaleTickToken> = Vec::new();
    let mut unit_tokens: Vec<StandaloneUnitToken> = Vec::new();
    let mut tagged_ratios: Vec<f64> = Vec::new();
    let mut untagged_ratios: Vec<f64> = Vec::new();
    let mut tagged_unresolved = false;
    let mut sheet_conflict = false;

    for t in texts {
        let s = t.text.trim();
        if s.is_empty() {
            continue;
        }
        if parse_nts_cue(s) {
            is_nts = true;
        }
        if let Some((val, unit_to_m)) = parse_scale_tick_token(s) {
            ticks.push(ScaleTickToken {
                value: val,
                unit_to_m,
                cx: t.cx_mm,
                cy: t.cy_mm,
                height: t.height_mm.max(0.5),
            });
        } else if let Some(u_m) = unit_str_to_m(s) {
            unit_tokens.push(StandaloneUnitToken {
                unit_to_m: u_m,
                cx: t.cx_mm,
                cy: t.cy_mm,
            });
        }
        let tagged = scale_lex::has_scale_tag(s) || s.contains("比例");
        let mut votes = Vec::new();
        let unvotable = printed_ratio_votes(s, tagged, &mut votes);
        let out = if tagged { &mut tagged_ratios } else { &mut untagged_ratios };
        let choice = choose_sheet_votes(votes, sheet_mm, out);
        if tagged {
            tagged_unresolved |= unvotable || choice == SheetChoice::Unbound;
            sheet_conflict |= choice == SheetChoice::Conflict;
        }
    }

    // Priority 1: Direct geometric witness on the sheet — graphic scale bar (`0 — 5 — 10 METRES`).
    if let Some(bar) = detect_graphic_scale_bar(&ticks, &unit_tokens) {
        let raw_ratio = bar.m_per_cad * 1000.0;
        if raw_ratio.is_finite() && raw_ratio >= 0.5 && raw_ratio <= 100_000.0 {
            let ratio = PREFERRED_SCALE_DENOMS
                .iter()
                .copied()
                .find(|&p| (raw_ratio - p).abs() / p <= 0.02)
                .unwrap_or_else(|| round_sig12(raw_ratio));
            return PdfScaleResolution {
                ratio: Some(ratio),
                is_nts: false,
                source: "graphic_scale_bar",
            };
        }
    }

    // Priority 2: Explicit NTS / NOT TO SCALE fails closed with zero hallucination.
    if is_nts {
        return PdfScaleResolution {
            ratio: None,
            is_nts: true,
            source: "nts_abstained",
        };
    }

    // Priority 3: Printed scale ratio (`SCALE 1:100`, `SCALE: 1/8" = 1'-0"`).
    // Prefer explicitly scale-tagged lines; for untagged bare `1:N` text, ignore small
    // slope/batter ratios (`N <= 5`, e.g. `1:1` / `1:2` civil excavation slopes) unless
    // explicitly tagged with `SCALE` / `比例`.
    let pick_consensus = |ratios: &[f64]| -> Option<f64> {
        let &first = ratios.first()?;
        if ratios
            .iter()
            .all(|&r| (r - first).abs() / first.max(1e-9) <= 0.02)
        {
            Some(first)
        } else {
            None
        }
    };
    // Never let the slope filter remove one side of an explicit conflict. In particular
    // 1:100 + 1:5 and 20:1 + an imperial 1:48 sheet must not scale the whole page, and neither
    // may a tagged ratio that cannot vote (`SCALE 1:37`, `SCALE 1/2:1`) be outvoted silently.
    untagged_ratios.retain(|&r| r > 5.0);
    let multi_scale = PdfScaleResolution {
        ratio: None,
        is_nts: false,
        source: "multi_scale_pdf_uncalibrated",
    };
    if sheet_conflict {
        return multi_scale;
    }
    let ratio = if tagged_unresolved {
        if !tagged_ratios.is_empty() || !untagged_ratios.is_empty() {
            return multi_scale;
        }
        None
    } else if tagged_ratios.is_empty() {
        pick_consensus(&untagged_ratios)
    } else {
        let Some(agreed) = pick_consensus(&tagged_ratios) else {
            return multi_scale;
        };
        Some(agreed)
    };
    if let Some(r) = ratio {
        return PdfScaleResolution {
            ratio: Some(r),
            is_nts: false,
            source: "printed_scale",
        };
    }

    PdfScaleResolution {
        ratio: None,
        is_nts: false,
        source: "uncalibrated",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_tick(val: f64, unit: Option<f64>, cx: f64, cy: f64) -> ScaleTickToken {
        ScaleTickToken {
            value: val,
            unit_to_m: unit,
            cx,
            cy,
            height: 5.0,
        }
    }

    #[test]
    fn graphic_scale_bar_resolves_200m_bar_and_rejects_unitless_axis_numbers() {
        // Real-world `0 50 100 150 200m` bar spanning 200 CAD units -> 1.0 m/CAD
        let ticks = vec![
            mk_tick(0.0, None, 100.0, 50.0),
            mk_tick(50.0, None, 151.0, 50.0),
            mk_tick(100.0, None, 200.5, 50.0),
            mk_tick(150.0, None, 249.8, 50.0),
            mk_tick(200.0, Some(1.0), 300.2, 50.0),
        ];
        let bar = detect_graphic_scale_bar(&ticks, &[]).expect("should detect scale bar");
        assert!((bar.m_per_cad - 1.0).abs() < 0.01);
        assert_eq!(bar.tick_count, 5);

        // Same sequence WITHOUT any physical unit suffix -> must NOT fire (rejects grid numbers)
        let unitless: Vec<ScaleTickToken> = ticks
            .into_iter()
            .map(|mut t| {
                t.unit_to_m = None;
                t
            })
            .collect();
        assert!(detect_graphic_scale_bar(&unitless, &[]).is_none());
    }

    #[test]
    fn override_dim_consensus_filters_level_tags_and_recovers_dominant_scale() {
        // 5 proportional overrides at ratio ~53.42 + 2 equal-length elevation tags + 1 outlier
        let pairs = vec![
            (1200.0, 22.464),
            (783.0, 14.656),
            (2830.0, 52.978),
            (15183.0, 284.226),
            (939.0, 17.578),
            // Two elevation tags on identical 10.0-unit line -> dropped by level-tag filter
            (2930.0, 10.0),
            (3150.0, 10.0),
            // One detail outlier
            (4700.0, 74.74),
        ];
        let ov = detect_override_dim_consensus(&pairs).expect("consensus expected");
        assert!((ov.ratio - 53.42).abs() < 0.05);
        assert_eq!(ov.support, 5);

        // Constant repeated length (distinct lengths fail) -> rejected
        let constant = vec![(1200.0, 20.0), (1200.0, 20.0), (1200.0, 20.0)];
        assert!(detect_override_dim_consensus(&constant).is_none());

        // Order-invariance test: a jittered main mode (~519) must not split when an extreme
        // member (~492 or ~534) arrives first, while a 50/50 multi-scale sheet still rejects.
        let jittered = vec![
            (7000.0, 14.225), // 492.09 (low edge)
            (6000.0, 11.329), // 529.61 (high edge)
            (9000.0, 17.347), // 518.82
            (7000.0, 13.492), // 518.83
            (9000.0, 17.461), // 515.43
            (9000.0, 17.672), // 509.28
            (4700.0, 74.740), // 62.88 (detail outlier)
        ];
        let mut reversed = jittered.clone();
        reversed.reverse();
        let ov_a = detect_override_dim_consensus(&jittered).expect("order-invariant mode");
        let ov_b = detect_override_dim_consensus(&reversed).expect("reversed order mode");
        assert!((ov_a.ratio - ov_b.ratio).abs() < 1e-9);
        assert_eq!(ov_a.support, ov_b.support);
        assert!(ov_a.support >= 5);

        // 50/50 split multi-scale overrides -> rejected (support < 2 * runner_up)
        let split = vec![
            (1000.0, 10.0), (2000.0, 20.0), (3000.0, 30.0),
            (1000.0, 50.0), (2000.0, 100.0), (3000.0, 150.0),
        ];
        assert!(detect_override_dim_consensus(&split).is_none());
    }

    #[test]
    fn manual_scale_respects_dimension_and_scene_evidence() {
        let vote = DeclaredUnitVote::Unspecified;
        let dim = |m| DimScaleSample {
            bbox: [0.0; 4],
            dimlfac: 1.0,
            dimpost_unit_to_m: Some(m),
            explicit_m_per_cad: None,
        };
        let samples = [dim(0.001), dim(0.01)];
        let (m, _, _, reason, warn) = crate::resolve_m_per_cad_with_vote(
            None, Some(1.0), 5, Some(0.01), None, &vote, &samples, None,
        );
        assert!(m.is_none() && warn);
        assert_eq!(reason.as_deref(), Some("mixed_dimpost_units"));

        let bar = SceneScaleEvidence {
            graphic_scale_bar: Some(GraphicScaleBarVote {
                m_per_cad: 0.001, tick_count: 5, max_dev: 0.0,
            }),
            ..Default::default()
        };
        let resolve = |scale| resolve_m_per_cad_with_scene_evidence(
            None, Some(scale), 5, Some(0.01), None, &vote, &[], None, &bar,
        );
        let (m, _, source, _, _) = resolve(1.0);
        assert_eq!(m, Some(0.001));
        assert_eq!(source, "graphic_scale_bar");
        let (m, _, _, reason, _) = resolve(2.0);
        assert!(m.is_none());
        assert_eq!(reason.as_deref(), Some("manual_scale_requires_explicit_unit"));
    }

    #[test]
    fn manual_scale_guard_allows_only_identity_or_the_header() {
        use crate::scale_metrics::manual_scale_stacks;
        let mm = Some(0.001);
        // Identity never stacks, whatever the competing conversion is.
        assert!(!manual_scale_stacks(1.0, 0.05, mm));
        // The declared header is the base the factor multiplies.
        assert!(!manual_scale_stacks(2.0, 0.001, mm));
        // A DIMLFAC=50 zone or a cm note would apply the drawing scale twice.
        assert!(manual_scale_stacks(2.0, 0.05, mm));
        assert!(manual_scale_stacks(0.5, 0.01, mm));
        // Without a header every conversion is independent of the factor.
        assert!(manual_scale_stacks(2.0, 0.001, None));
    }

    #[test]
    fn manual_scale_keeps_identity_and_header_but_not_caller_guards() {
        use crate::scale_metrics::with_manual_scale;
        let vote = DeclaredUnitVote::Unspecified;
        let mm = Some(0.001);
        let calibrated = || -> crate::scale_metrics::ScaleResolution {
            (Some(0.05), None, "insunits×dimlfac_local".to_string(), None, false)
        };
        // Identity keeps a DIMLFAC conversion and its source; a real factor would stack.
        let (m, _, src, rsn, _) = with_manual_scale(calibrated(), 1.0, mm, None, &vote);
        assert_eq!((m, src.as_str(), rsn), (Some(0.05), "insunits×dimlfac_local", None));
        let (m, _, _, rsn, _) = with_manual_scale(calibrated(), 2.0, mm, None, &vote);
        assert!(m.is_none());
        assert_eq!(rsn.as_deref(), Some("manual_scale_requires_explicit_unit"));
        // An identity factor adds zero unit evidence; a non-identity factor scales
        // against the declared header without pretending the header is verified.
        let bare = |reason: &str| -> crate::scale_metrics::ScaleResolution {
            (None, None, "uncalibrated".to_string(), Some(reason.to_string()), false)
        };
        let (m, _, src, rsn, _) =
            with_manual_scale(bare("no_calibrating_dimensions"), 1.0, mm, None, &vote);
        assert_eq!((m, src.as_str(), rsn.as_deref()), (None, "uncalibrated", Some("no_calibrating_dimensions")));
        let (m, _, src, rsn, _) =
            with_manual_scale(bare("no_calibrating_dimensions"), 2.0, mm, None, &vote);
        assert_eq!((m, src.as_str(), rsn), (mm, crate::scale_metrics::SCALE_SOURCE_MANUAL_HEADER_UNVERIFIED, None));
        assert_eq!(
            crate::scale_metrics::area_m2_confidence_for_source(Some(10.0), None, &src),
            "header_declared_unverified"
        );
        let (m, _, _, rsn, _) = with_manual_scale(bare("no_calibrating_dimensions"), 2.0, None, None, &vote);
        assert!(m.is_none());
        assert_eq!(rsn.as_deref(), Some("unitless_header_requires_explicit_unit"));
        // A guard a caller already raised (e.g. unisolated dimensions) is not reopened.
        for factor in [1.0, 2.0] {
            let (m, _, src, rsn, _) =
                with_manual_scale(bare("dimension_evidence_not_isolated"), factor, mm, None, &vote);
            assert!(m.is_none());
            assert_eq!(src, "uncalibrated");
            assert_eq!(rsn.as_deref(), Some("dimension_evidence_not_isolated"));
        }
    }

    #[test]
    fn directional_case_b_preserves_v5_guardrail_and_unlocks_cm_note_on_mm_header() {
        let samples = vec![
            DimScaleSample {
                bbox: [0.0; 4],
                dimlfac: 10.0,
                dimpost_unit_to_m: None,
                explicit_m_per_cad: None,
            };
            5
        ];
        let ev = SceneScaleEvidence::default();

        // V5 guardrail: $INSUNITS=5 (cm, 0.01) + DIMLFAC=10 + note=mm (0.001) -> hm/nm == 10.0 -> MUST stay ambiguous!
        let vote_mm = DeclaredUnitVote::Verified {
            code: 4,
            name: "millimeters",
            len_to_m: 0.001,
            area_to_m2: 1e-6,
            evidence: "单位以mm计".into(),
        };
        let (m_v5, _, _, rsn_v5, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            5,
            Some(0.01),
            None,
            &vote_mm,
            &samples,
            None,
            &ev,
        );
        assert!(m_v5.is_none());
        assert_eq!(rsn_v5.as_deref(), Some("dimlfac_scale_or_unit_ambiguous"));

        // Opposite direction: $INSUNITS=4 (mm, 0.001) + DIMLFAC=10 + note=cm (0.01) -> hm/nm = 0.1 != 10 -> 0.10 m/CAD
        let vote_cm = DeclaredUnitVote::Verified {
            code: 5,
            name: "centimeters",
            len_to_m: 0.01,
            area_to_m2: 1e-4,
            evidence: "图中单位尺寸以cm计".into(),
        };
        let (m_ok, _, src_ok, rsn_ok, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            4,
            Some(0.001),
            None,
            &vote_cm,
            &samples,
            None,
            &ev,
        );
        assert!((m_ok.unwrap() - 0.10).abs() < 1e-9);
        assert_eq!(src_ok, "note×dimlfac_scale");
        assert!(rsn_ok.is_none());
    }

    #[test]
    fn door_arc_evidence_uses_the_placed_circle_and_viewport_scale() {
        use acadrust::{entities::Arc, CadDocument, EntityType};

        let mut doc = CadDocument::new();
        let arc = Arc::from_coords(0., 0., 0., 900., 315_f64.to_radians(), 45_f64.to_radians());
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        let mut scene = crate::scene_ir::build_normalized_scene_with_opts(
            &doc, None, "Model", false, &[],
        ).unwrap();
        let evidence = scene.host_scale_evidence(None, false);
        assert_eq!(evidence.door_arc_radii_cad.len(), 1);
        assert_eq!(round_sig12(evidence.door_arc_radii_cad[0]), 900.);

        // A 36-unit door viewed at 25:1 has a paper radius of 900.
        let row = scene.entities.iter_mut().find(|e| e.etype == "ARC").unwrap();
        row.space = "Sheet:VP2".into();
        scene.space_scales.insert(row.space.clone(), 25.);
        row.length /= 25.;
        let arc = row.projected_arc.as_deref_mut().unwrap();
        arc.sweep = -arc.sweep;
        let radii = scene.host_scale_evidence(None, false).door_arc_radii_cad;
        assert_eq!(radii.into_iter().map(round_sig12).collect::<Vec<_>>(), vec![36.]);

        let row = scene.entities.iter_mut().find(|e| e.etype == "ARC").unwrap();
        row.projected_arc.as_deref_mut().unwrap().sweep = std::f64::consts::PI;
        assert_eq!(projected_door_radius(row), None);
        row.projected_arc = None;
        assert_eq!(projected_door_radius(row), None);
    }

    #[test]
    fn door_arc_evidence_survives_float32_scale_noise_but_not_stretched_doors() {
        use std::f64::consts::FRAC_PI_2;
        let (sin, cos) = 30_f64.to_radians().sin_cos();
        // A rotated 900 leaf whose second axis is scaled by `yscale` and sheared by `shear`.
        let door = |yscale: f64, shear: f64| SceneEntity {
            etype: "ARC".into(),
            length: 900. * FRAC_PI_2,
            projected_arc: Some(Box::new(crate::transform::ProjectedArc {
                center: (0., 0.),
                u: (900. * cos, 900. * sin),
                v: (
                    900. * (shear * cos - yscale * sin),
                    900. * (shear * sin + yscale * cos),
                ),
                start: 0.,
                sweep: FRAC_PI_2,
            })),
            ..Default::default()
        };
        // `yscale = 0.99999994` is what a uniform scale becomes after a float32 round trip.
        let noisy = f64::from(1.0_f32 - f32::EPSILON / 2.0);
        assert!(noisy < 1.0);
        let radius = projected_door_radius(&door(noisy, 0.)).unwrap();
        assert!((radius - 900.).abs() < 1e-3, "{radius}");
        assert_eq!(projected_door_radius(&door(0.95, 0.)), None);
        assert_eq!(projected_door_radius(&door(1., 0.01)), None);
    }

    #[test]
    fn viewport_witnesses_are_reported_in_drawing_units() {
        use crate::scene_ir::spatial::Representation;
        // Rows as `finalize_viewport_suffix` leaves them for a 20:1 viewport: bbox, text height
        // and DIMENSION measurements are in paper units, while `area` and non-DIMENSION `length`
        // are already restored to drawing units.
        let space = "Sheet:VP2";
        let label = SceneEntity {
            etype: "TEXT".into(),
            space: space.into(),
            height: 10.,
            text: Some("12 m²".into()),
            bbox: [40., 40., 60., 50.],
            ..Default::default()
        };
        // A 100 x 100 paper square is 5 x 5 drawing units.
        let room = SceneEntity {
            etype: "LWPOLYLINE".into(),
            space: space.into(),
            closed: true,
            area: 25.,
            bbox: [0., 0., 100., 100.],
            ..Default::default()
        };
        // A 100-unit paper chain, already 5 drawing units after finalize.
        let chain = SceneEntity {
            etype: "LINE".into(),
            space: space.into(),
            representation: Representation::DecodedProxy,
            height: 2.5,
            length: 5.,
            ..Default::default()
        };
        let mut rows = vec![label, room, chain.clone(), chain];
        // Overridden dimensions measure 100/150/200 on paper, so 5/7.5/10 drawing units.
        for (shown, paper) in [("200", 100.), ("300", 150.), ("400", 200.)] {
            let mut dim = scale_dim("linear", shown, shown, paper);
            dim.space = space.into();
            dim.length = paper;
            rows.push(dim);
        }
        let evidence = SceneScaleEvidence::extract_with_space_scale(
            &rows, None, false, true,
            |s| if s == space { 20. } else { 1. },
        );
        // Door radii are divided by the same viewport scale; see the test above.
        assert_eq!(evidence.text_heights_cad, vec![0.5]);
        assert_eq!(evidence.decoded_dim_lengths_cad, vec![5., 5.]);
        assert_eq!(evidence.area_label_witnesses, vec![(12., 25.)]);
        let ov = evidence.override_dim_consensus.expect("overrides vote in drawing units");
        assert_eq!(ov.support, 3);
        assert!((ov.ratio - 40.).abs() < 1e-9, "{}", ov.ratio);
    }

    /// The same model seen in model space and through a 1:100 viewport must give the same
    /// witnesses. This walks the real viewport pipeline, so it pins what finalize has already
    /// rescaled (area) and what it leaves in paper units (text height, DIMENSION measurement).
    #[test]
    fn viewport_and_model_space_report_the_same_witnesses() {
        use acadrust::entities::{Dimension, DimensionLinear, LwPolyline, LwVertex, Text, Viewport};
        use acadrust::types::{Vector2, Vector3};
        use acadrust::{CadDocument, EntityType};

        let mut doc = CadDocument::new();
        // A 4 m x 3 m room drawn in millimetres, labelled with its area.
        let mut room = LwPolyline::new();
        room.is_closed = true;
        room.vertices = [[0., 0.], [4_000., 0.], [4_000., 3_000.], [0., 3_000.]]
            .map(|[x, y]| LwVertex::new(Vector2::new(x, y)))
            .to_vec();
        doc.add_entity(EntityType::LwPolyline(room)).unwrap();
        let label = Text::with_value("12 m²", Vector3::new(1_800., 1_400., 0.)).with_height(250.);
        doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
        // Bare-number overrides that read twice the measured length.
        for (i, len) in [1_000., 1_500., 2_000.].into_iter().enumerate() {
            let y = 500. + 400. * i as f64;
            let mut dim = DimensionLinear::new(Vector3::new(500., y, 0.), Vector3::new(500. + len, y, 0.));
            dim.base.definition_point = Vector3::new(500. + len, y + 200., 0.);
            dim.base.text_middle_point = Vector3::new(500. + len / 2., y + 200., 0.);
            dim.base.text = format!("{}", 2. * len);
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();
        }
        // 60 x 40 paper units showing 6000 x 4000 model units: scale 0.01.
        let mut vp = Viewport::new();
        (vp.id, vp.width, vp.height, vp.view_height) = (2, 60., 40., 4_000.);
        vp.center = Vector3::new(50., 50., 0.);
        vp.view_center = Vector3::new(2_000., 1_500., 0.);
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();

        let model = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .unwrap()
            .host_scale_evidence(None, false);
        let paper = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[])
            .unwrap();
        assert!(paper.space_scales.values().any(|&s| (s - 0.01).abs() < 1e-12), "{:?}", paper.space_scales);
        let paper = paper.host_scale_evidence(None, false);

        let rounded = |v: &[(f64, f64)]| -> Vec<(f64, f64)> {
            v.iter().map(|&(a, b)| (round_sig12(a), round_sig12(b))).collect()
        };
        assert_eq!(rounded(&model.area_label_witnesses[..]), vec![(12., 12e6)]);
        assert_eq!(rounded(&paper.area_label_witnesses[..]), rounded(&model.area_label_witnesses[..]));
        // Dimension text may add heights of its own; the label's must be there in both spaces.
        let heights = |v: &[f64]| {
            let mut h = v.iter().copied().map(round_sig12).collect::<Vec<_>>();
            h.sort_by(f64::total_cmp);
            h
        };
        assert!(heights(&model.text_heights_cad[..]).contains(&250.), "{:?}", model.text_heights_cad);
        assert_eq!(heights(&paper.text_heights_cad[..]), heights(&model.text_heights_cad[..]));
        let ratio = |ev: &SceneScaleEvidence| {
            let ov = ev.override_dim_consensus.as_ref().expect("override consensus");
            (ov.support, round_sig12(ov.ratio))
        };
        assert_eq!(ratio(&model), (3, 2.));
        assert_eq!(ratio(&paper), ratio(&model));
    }

    #[test]
    fn fake_inches_door_width_check_overrides_mm_and_spares_real_imperial() {
        let samples = vec![
            DimScaleSample {
                bbox: [0.0; 4],
                dimlfac: 1.0,
                dimpost_unit_to_m: None,
                explicit_m_per_cad: None,
            };
            4
        ];
        // Fake Inches Chinese metric drawing: 900mm door arc + CJK + 1:100
        let fake_ev = SceneScaleEvidence {
            door_arc_radii_cad: vec![900.0],
            has_cjk_text: true,
            printed_scale_ratios: vec![100.0],
            has_metric_range_dims: true,
            has_imperial_dim_format: false,
            ..Default::default()
        };
        let (m_fix, _, src_fix, _, warn_fix) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            1,
            Some(0.0254),
            None,
            &DeclaredUnitVote::Unspecified,
            &samples,
            None,
            &fake_ev,
        );
        assert!((m_fix.unwrap() - 0.001).abs() < 1e-9);
        assert_eq!(src_fix, "physical_sanity_fake_inches_to_mm");
        assert!(warn_fix);

        // Real US imperial drawing: 36" door arc + 12'-0" dim format -> stays 0.0254!
        let real_imp = SceneScaleEvidence {
            door_arc_radii_cad: vec![36.0],
            has_imperial_dim_format: true,
            ..Default::default()
        };
        let (m_imp, _, src_imp, _, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            1,
            Some(0.0254),
            None,
            &DeclaredUnitVote::Unspecified,
            &samples,
            None,
            &real_imp,
        );
        assert!((m_imp.unwrap() - 0.0254).abs() < 1e-9);
        assert_eq!(src_imp, "insunits");
    }

    #[test]
    fn fake_meters_and_mep_elbow_noise_override_to_mm_while_sparing_real_meters() {
        let samples = vec![
            DimScaleSample {
                bbox: [0.0; 4],
                dimlfac: 1.0,
                dimpost_unit_to_m: None,
                explicit_m_per_cad: None,
            };
            4
        ];

        // Realistic Chinese HVAC/MEP drawing authored in mm with erroneous `$INSUNITS=6 (Meters)`:
        // 150 small duct/valve 90° elbow arcs (r=10..200 mm) outnumber 6 real door arcs (r=866..962 mm).
        let mut mep_arcs = vec![150.0; 100];
        mep_arcs.extend(vec![200.0; 50]);
        mep_arcs.extend([866.1, 866.1, 866.1, 900.0, 962.3, 962.3]);
        let fake_meters_mep = SceneScaleEvidence {
            door_arc_radii_cad: mep_arcs.clone(),
            has_cjk_text: true,
            has_metric_range_dims: true,
            ..Default::default()
        };
        let (m_fix, _, src_fix, _, warn_fix) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            6,
            Some(1.0),
            None,
            &DeclaredUnitVote::Unspecified,
            &samples,
            None,
            &fake_meters_mep,
        );
        assert!((m_fix.unwrap() - 0.001).abs() < 1e-9);
        assert_eq!(src_fix, "physical_sanity_fake_meters_to_mm");
        assert!(warn_fix);

        // Same MEP elbow-heavy drawing with fake `$INSUNITS=1 (Inches)` must also recover mm.
        let (m_in_fix, _, src_in_fix, _, warn_in_fix) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            1,
            Some(0.0254),
            None,
            &DeclaredUnitVote::Unspecified,
            &samples,
            None,
            &fake_meters_mep,
        );
        assert!((m_in_fix.unwrap() - 0.001).abs() < 1e-9);
        assert_eq!(src_in_fix, "physical_sanity_fake_inches_to_mm");
        assert!(warn_in_fix);

        // Genuine Meters architectural drawing (r=0.9m doors) -> must stay 1.0 m/CAD!
        let real_meters = SceneScaleEvidence {
            door_arc_radii_cad: vec![0.85, 0.9, 0.9, 1.0],
            has_cjk_text: true,
            has_metric_range_dims: false,
            ..Default::default()
        };
        let (m_real, _, src_real, _, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            6,
            Some(1.0),
            None,
            &DeclaredUnitVote::Unspecified,
            &samples,
            None,
            &real_meters,
        );
        assert!((m_real.unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(src_real, "insunits");

        // Genuine Meters civil/site plan with only 2 isolated 800m road curves -> must stay 1.0!
        let site_curves = SceneScaleEvidence {
            door_arc_radii_cad: vec![800.0, 850.0],
            has_cjk_text: true,
            has_metric_range_dims: true,
            ..Default::default()
        };
        let (m_site, _, src_site, _, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            6,
            Some(1.0),
            None,
            &DeclaredUnitVote::Unspecified,
            &samples,
            None,
            &site_curves,
        );
        assert!((m_site.unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(src_site, "insunits");

        // Explicit unit note declaring Meters must never be overridden by physical sanity check.
        let note_meters = DeclaredUnitVote::Verified {
            code: 6,
            name: "meters",
            len_to_m: 1.0,
            area_to_m2: 1.0,
            evidence: "图中尺寸均以米计".into(),
        };
        let (m_noted, _, src_noted, _, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            6,
            Some(1.0),
            None,
            &note_meters,
            &samples,
            None,
            &fake_meters_mep,
        );
        assert!((m_noted.unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(src_noted, "insunits");
    }

    #[test]
    fn nts_uncalibrated_sheet_strictly_abstains() {
        let ev = SceneScaleEvidence {
            is_nts: true,
            ..Default::default()
        };
        let (m, _, src, rsn, _) = resolve_m_per_cad_with_scene_evidence(
            None,
            None,
            0,
            None,
            None,
            &DeclaredUnitVote::Unspecified,
            &[],
            None,
            &ev,
        );
        assert!(m.is_none());
        assert_eq!(src, "uncalibrated");
        assert_eq!(rsn.as_deref(), Some("not_to_scale"));
    }

    #[test]
    fn imperial_and_centered_metres_pdf_scales_resolve_and_nts_abstains() {
        let mut ratios = Vec::new();
        extract_printed_scale_ratios(r#"SCALE: 1/8" = 1'-0""#, &mut ratios);
        extract_printed_scale_ratios(r#"1/4" = 1'-0""#, &mut ratios);
        extract_printed_scale_ratios(r#"1" = 20'"#, &mut ratios);
        assert_eq!(ratios, vec![96.0, 48.0, 240.0]);

        // Graphic scale bar with centered `METRES` label below the bar (25 mm = 5 m -> 1:200).
        let bar_texts = [
            PdfScaleText { text: "0", cx_mm: 100.0, cy_mm: 50.0, height_mm: 2.5 },
            PdfScaleText { text: "5", cx_mm: 125.0, cy_mm: 50.0, height_mm: 2.5 },
            PdfScaleText { text: "10", cx_mm: 150.0, cy_mm: 50.0, height_mm: 2.5 },
            PdfScaleText { text: "METRES", cx_mm: 125.0, cy_mm: 43.0, height_mm: 2.5 },
            PdfScaleText { text: "SEE GRAPHIC SCALE", cx_mm: 100.0, cy_mm: 20.0, height_mm: 3.0 },
        ];
        let bar_res = resolve_pdf_paper_scale(&bar_texts);
        assert_eq!(bar_res.ratio, Some(200.0));
        assert_eq!(bar_res.source, "graphic_scale_bar");

        // NTS abstains even if stray numbers exist.
        let nts_texts = [
            PdfScaleText { text: "SCALE: N.T.S.", cx_mm: 20.0, cy_mm: 10.0, height_mm: 3.0 },
            PdfScaleText { text: "4800", cx_mm: 50.0, cy_mm: 50.0, height_mm: 2.5 },
        ];
        let nts_res = resolve_pdf_paper_scale(&nts_texts);
        assert!(nts_res.is_nts);
        assert_eq!(nts_res.ratio, None);

        // Untagged bare `1:1` slope gradients must not falsely calibrate as 1:1 drawing scale,
        // while explicitly tagged `SCALE 1:1` still calibrates cleanly.
        let slope_texts = [PdfScaleText { text: "1:1", cx_mm: 50.0, cy_mm: 50.0, height_mm: 2.5 }];
        assert_eq!(resolve_pdf_paper_scale(&slope_texts).ratio, None);
        let tagged_1to1 = [PdfScaleText { text: "SCALE 1:1", cx_mm: 50.0, cy_mm: 50.0, height_mm: 2.5 }];
        assert_eq!(resolve_pdf_paper_scale(&tagged_1to1).ratio, Some(1.0));
    }

    #[test]
    fn pdf_scale_tag_needs_word_boundary_and_unvotable_tagged_ratios_conflict() {
        let resolve = |lines: &[&str]| {
            let texts: Vec<PdfScaleText<'_>> = lines
                .iter()
                .map(|&text| PdfScaleText { text, cx_mm: 50.0, cy_mm: 50.0, height_mm: 2.5 })
                .collect();
            let r = resolve_pdf_paper_scale(&texts);
            (r.ratio, r.source)
        };
        let multi = (None, "multi_scale_pdf_uncalibrated");
        let none = (None, "uncalibrated");
        // Tag keyword: a whole word, case-insensitive, may run straight into digits or a colon.
        assert!(scale_lex::has_scale_tag("Scale: 1:50"));
        assert!(scale_lex::has_scale_tag("SCALE1:100"));
        for text in ["GRAYSCALE 20:1", "UPSCALE 2:1", "SCALED 2:1", "SCALES_A 2:1", "GREYSCALE"] {
            assert!(!scale_lex::has_scale_tag(text), "{text}");
            assert_eq!(resolve(&[text]), none, "{text}");
        }
        // Words that only contain `scale` keep bare 1:N text on the untagged path.
        assert_eq!(resolve(&["GRAYSCALE 20:1", "1:100"]), (Some(100.0), "printed_scale"));
        // Fraction / decimal / chained fragments never vote, and on a tagged line they block
        // calibration from any other vote instead of being skipped.
        for text in ["SCALE 1/2:1", "SCALE 1:2/3", "SCALE 2.5:1", "SCALE 20:1:50", "SCALE 1:37"] {
            assert_eq!(resolve(&[text]), none, "{text}");
            assert_eq!(resolve(&[text, "1:100"]), multi, "{text} + untagged 1:100");
            assert_eq!(resolve(&[text, "SCALE 1:100"]), multi, "{text} + SCALE 1:100");
        }
        assert_eq!(resolve(&["SCALE 1:100 1/2:1"]), multi);
        assert_eq!(resolve(&["SCALE 1:100", "SCALE 3:1"]), multi);
        assert_eq!(resolve(&["SCALE 1:50, 1:100"]), multi);
        // Legitimate tagged scales still calibrate.
        assert_eq!(resolve(&["SCALE1:100"]), (Some(100.0), "printed_scale"));
        assert_eq!(resolve(&["SCALE:1:50"]), (Some(50.0), "printed_scale"));
        assert_eq!(resolve(&["比例 1：100"]), (Some(100.0), "printed_scale"));
        assert_eq!(resolve(&["图纸比例 5:1"]), (Some(0.2), "printed_scale"));
        let a1_timestamp = [PdfScaleText {
            text: "SCALE 1:50 @ A1 12:30",
            cx_mm: 50.0,
            cy_mm: 50.0,
            height_mm: 2.5,
        }];
        assert_eq!(resolve_pdf_paper_scale_on_sheet(&a1_timestamp, Some((841.0, 594.0))).ratio, Some(50.0));
        assert_eq!(resolve(&["SCALE 1:50 @ A1 12:30"]), none);
        // DWG/DXF bare-ratio extraction ignores the same fragments.
        let mut ratios = Vec::new();
        extract_printed_scale_ratios("1:100 1/2:1 1:2/3 GRAYSCALE 20:1", &mut ratios);
        assert_eq!(ratios, vec![100.0]);
    }

    #[test]
    fn pdf_scale_lists_handle_spacing_and_full_width_commas() {
        let resolve = |text: &str| {
            let vote = resolve_pdf_paper_scale(&[PdfScaleText {
                text,
                cx_mm: 50.0,
                cy_mm: 10.0,
                height_mm: 3.0,
            }]);
            (vote.ratio, vote.source)
        };
        for separator in [",", " ,", " , ", "，", " ， ", "\u{a0},\u{a0}"] {
            let mixed = format!("比例 1：50{separator}20：10");
            assert_eq!(resolve(&mixed), (None, "multi_scale_pdf_uncalibrated"), "{mixed}");
            let same = format!("比例 1：50{separator}1：50");
            assert_eq!(resolve(&same), (Some(50.0), "printed_scale"), "{same}");
        }
        for label in ["SCALE 1,2:1", "SCALE 1:1,000", "SCALE 1:50.20:10"] {
            assert_eq!(resolve(label), (None, "uncalibrated"), "{label}");
        }
        assert_eq!(resolve("比例 1:50   日期，12:30"), (Some(50.0), "printed_scale"));
        // A time listed after the scale with a comma joins the tagged list, so the PDF path
        // abstains instead of calibrating. Full-width `，` behaves like the ASCII `, ` that main
        // already treated this way (on main `比例 1:50，12:30` still calibrated to 1:50); only a
        // plain space keeps the time out of the list.
        for text in ["比例 1:50，12:30", "比例 1:50 ， 12:30", "比例 1:50, 12:30", "比例 1:50,12:30"] {
            assert_eq!(resolve(text), (None, "multi_scale_pdf_uncalibrated"), "{text}");
        }
        assert_eq!(resolve("比例 1:50 12:30"), (Some(50.0), "printed_scale"));
        // Only a whole ratio token continues a list: a label value before the comma (`REV:2`)
        // keeps the time out, while a thousands-grouped denominator still carries the tag on.
        for text in ["SCALE 1:50 REV:2 ，12:30", "SCALE 1:50 REV:2, 12:30", "SCALE 1:50 REV:2,12:30"]
        {
            assert_eq!(resolve(text), (Some(50.0), "printed_scale"), "{text}");
        }
        for sep in ["\u{202f}", "\u{a0}", "\u{2009}"] {
            let mixed = format!("SCALE 1:1{sep}000 , 20:10");
            assert_eq!(resolve(&mixed), (None, "multi_scale_pdf_uncalibrated"), "{mixed:?}");
            let same = format!("SCALE 1:1{sep}000 , 1:1{sep}000");
            assert_eq!(resolve(&same), (Some(1000.0), "printed_scale"), "{same:?}");
        }
        // Drawing-text evidence never reads enlargements, so the listed time stays out there.
        let mut ratios = Vec::new();
        extract_printed_scale_ratios("比例 1:50，12:30", &mut ratios);
        assert_eq!(ratios, vec![50.0]);
    }

    #[test]
    fn pdf_sheet_bound_alternatives_thousands_groups_and_hyphenated_labels() {
        let resolve = |lines: &[&str], sheet: Option<(f64, f64)>| {
            let texts: Vec<PdfScaleText<'_>> = lines
                .iter()
                .map(|&text| PdfScaleText { text, cx_mm: 50.0, cy_mm: 50.0, height_mm: 2.5 })
                .collect();
            let r = resolve_pdf_paper_scale_on_sheet(&texts, sheet);
            (r.ratio, r.source)
        };
        let printed = |ratio: f64| (Some(ratio), "printed_scale");
        let multi = (None, "multi_scale_pdf_uncalibrated");
        let none = (None, "uncalibrated");
        let (a1, a3, a4) = (Some((841.0, 594.0)), Some((297.0, 420.0)), Some((210.0, 297.0)));
        // One drawing listed per plot size: the page picks its own ratio, whatever the spacing.
        for line in [
            "SCALE 1:100 @ A1 / 1:200 @ A3",
            "SCALE 1:100 @A1/1:200 @A3",
            "比例 1:100@A1 1:200@A3",
            "1:100 @ A1 / 1:200 @ A3",
        ] {
            assert_eq!(resolve(&[line], a1), printed(100.0), "{line} on A1");
            assert_eq!(resolve(&[line], a3), printed(200.0), "{line} on A3");
        }
        // The picked ratio still has to agree with every other tagged vote.
        let tagged = "SCALE 1:100 @ A1 / 1:200 @ A3";
        assert_eq!(resolve(&[tagged, "SCALE 1:100"], a1), printed(100.0));
        assert_eq!(resolve(&[tagged, "SCALE 1:100"], a3), multi);
        // A page that is none of the listed sheets, or of unknown size, cannot pick one.
        assert_eq!(resolve(&[tagged], a4), none);
        assert_eq!(resolve(&[tagged], None), none);
        assert_eq!(resolve(&[tagged, "SCALE 1:100"], None), multi);
        let no_page = [PdfScaleText { text: tagged, cx_mm: 0.0, cy_mm: 0.0, height_mm: 2.5 }];
        assert_eq!(resolve_pdf_paper_scale(&no_page).source, "uncalibrated");
        // Alternatives that describe different drawings contradict each other.
        assert_eq!(resolve(&["SCALE 1:100 @ A1 / 1:50 @ A3"], a1), multi);
        assert_eq!(resolve(&["SCALE 1:100 @ A1 / 1:50 @ A3"], None), multi);
        // A single sheet-bound ratio still binds to its named sheet and never votes on another
        // or unknown page size; drawing-text evidence keeps every vote.
        assert_eq!(resolve(&["SCALE 1:50 @ A1"], a1), printed(50.0));
        assert_eq!(resolve(&["SCALE 1:100 @ A1"], a3), none);
        assert_eq!(resolve(&["SCALE 1:100 @ A1"], None), none);
        assert_eq!(resolve(&["SCALE 1:100 @ A1", "SCALE 1:100"], a3), multi);
        let mut ratios = Vec::new();
        extract_printed_scale_ratios("1:100 @A1/1:200 @A3", &mut ratios);
        assert_eq!(ratios, vec![100.0, 200.0]);
        // Non-unit ratios directly tagged by SCALE/比例 or inside a tagged comma list conflict
        // instead of being skipped; a dot between digits is never treated as a list separator.
        assert_eq!(resolve(&["SCALE 1:100 SCALE 20:10"], None), multi);
        assert_eq!(resolve(&["SCALE 20:10"], None), none);
        assert_eq!(resolve(&["SCALE 1:100 SCALE 2:1"], None), multi);
        assert_eq!(resolve(&["比例 1:100 比例 20:10"], None), multi);
        assert_eq!(resolve(&["SCALE 1:50,20:10"], None), multi);
        assert_eq!(resolve(&["SCALE 1:50, 20:10"], None), multi);
        assert_eq!(resolve(&["SCALE 1:50.20:10"], None), none);
        // Unsupported sheet qualifiers abstain instead of degrading into free votes.
        for line in [
            "SCALE 1:100 @ A5",
            "SCALE 1:100 @ A10",
            "SCALE 1:100 @ A1X",
            "SCALE 1:100 @ A1.5",
            "SCALE 1:100 @ A1..5",
            "SCALE 1:100 @ A1+",
            "SCALE 1:100 @ A1-ext",
            "SCALE 1:100 @ Letter",
        ] {
            assert_eq!(resolve(&[line], a1), none, "{line}");
            assert_eq!(resolve(&[line, "SCALE 1:100"], a1), multi, "{line} + 1:100");
        }
        assert_eq!(resolve(&["SCALE 1:100 @ A1."], a1), printed(100.0));
        // Deferred preferred-list check: A1×100 [83800, 84400] overlaps A2×141 [83472, 84036].
        let a2 = Some((420.0, 594.0));
        assert_eq!(resolve(&["SCALE 1:100 @ A1 / 1:141 @ A2"], a1), printed(100.0));
        assert_eq!(resolve(&["SCALE 1:100 @ A1 / 1:141 @ A2"], a2), none);
        assert_eq!(resolve(&["SCALE 1:100 @ A1 / 1:141 @ A2"], a3), none);
        // ISO 216 sheet tolerance rejects pages well outside standard tolerances (e.g. 1.5% off A1).
        assert_eq!(iso_a_sheet(841.0, 594.0), Some(1));
        assert_eq!(iso_a_sheet(854.0, 594.0), None);
        assert_eq!(iso_a_sheet(420.16, 297.04), Some(3));
        assert_eq!(resolve(&["SCALE 1:100 @ A1 / 1:50 @ A1"], a1), multi);

        // ISO 80000-1 §7.2.1: thin/non-breaking spaces join thousands groups cleanly.
        for line in [
            "SCALE 1:1\u{202f}000",
            "SCALE 1:1\u{a0}000",
            "SCALE 1:1\u{2009}000",
            "比例 1：1\u{a0}000",
        ] {
            assert_eq!(resolve(&[line], None), printed(1000.0), "{line}");
        }
        // ISO 80000-1 §7.2.2: both `.` and `,` are decimal markers across locales, so `1:2.500`
        // and `1:1,000` abstain instead of guessing 2500/1000 or truncating to 1:1/1:2.
        for line in [
            "SCALE 1:2.500",
            "SCALE 1:1,000",
            "SCALE 1:1,5",
            "SCALE 1:1,00",
            "SCALE 1:1,0000",
            "SCALE 1:1 000,000",
            "SCALE 1,2:1",
            "SCALE 1.2:1",
            "SCALE 1,000:1",
            "SCALE .5:1",
            "SCALE ,5:1",
        ] {
            assert_eq!(resolve(&[line], None), none, "{line}");
            assert_eq!(resolve(&[line, "SCALE 1:1000"], None), multi, "{line} + 1:1000");
        }
        assert_eq!(resolve(&["1:1,000"], None), none);
        // An ordinary space also ends a ratio before the next number, so three digits after it
        // read both ways (`1:1 250` is `1:1` or `1:1250`, `1:50 100` is `1:50` or `50100`).
        // The ratio cannot vote, and on a tagged line it blocks every other vote.
        for line in ["SCALE 1:1 000", "SCALE 1:1 250", "SCALE 1:50 100", "比例 1：1 000", "SCALE 1:1 250 @ A1"] {
            assert_eq!(resolve(&[line], None), none, "{line}");
            assert_eq!(resolve(&[line, "SCALE 1:1250"], None), multi, "{line} + 1:1250");
            assert_eq!(resolve(&[line, "1:100"], None), multi, "{line} + untagged 1:100");
        }
        // Digits that are no three-digit number of their own leave the ratio alone.
        for line in ["SCALE 1:100 250mm", "SCALE 1:100 2F PLAN", "SCALE 1:100 2000", "SCALE 1:100 12:30"] {
            assert_eq!(resolve(&[line], None), printed(100.0), "{line}");
        }
        // Three digits that open the next ratio are not a group, nor is a comma-separated list.
        assert_eq!(resolve(&["SCALE 1:5 100:1"], None), multi);
        assert_eq!(resolve(&["SCALE 1:50, 1:50"], None), printed(50.0));
        assert_eq!(resolve(&["SCALE 1:50,1:50"], None), printed(50.0));
        assert_eq!(resolve(&["SCALE,1:50"], None), printed(50.0));
        assert_eq!(resolve(&["No.1:50"], None), printed(50.0));
        let mut ratios = Vec::new();
        extract_printed_scale_ratios("1:1\u{a0}000 1:1,000 1:1 000 1:2.500 1:1 250", &mut ratios);
        assert_eq!(ratios, vec![1000.0]);

        // Full-width digits are recognised as a ratio that cannot vote: a tagged `比例 １:１００`
        // abstains and blocks other votes instead of being skipped silently.
        for line in ["比例 １:１００", "比例 １：１００", "SCALE 1:１００", "SCALE １:100", "比例 １２:３０"] {
            assert_eq!(resolve(&[line], None), none, "{line}");
            assert_eq!(resolve(&[line, "1:100"], None), multi, "{line} + untagged 1:100");
        }
        let mut ratios = Vec::new();
        extract_printed_scale_ratios("１:１００ 1:50", &mut ratios);
        assert_eq!(ratios, vec![50.0]);

        // A hyphen after a letter joins a label; after a digit or on its own it is a sign.
        let mut ratios = Vec::new();
        extract_printed_scale_ratios("DETAIL A-1:50", &mut ratios);
        extract_printed_scale_ratios("SECTION b-1:20", &mut ratios);
        assert_eq!(ratios, vec![50.0, 20.0]);
        assert_eq!(resolve(&["SCALE-1:50"], None), printed(50.0));
        assert_eq!(resolve(&["DETAIL A-1:50 SCALE"], None), printed(50.0));
        for line in ["SCALE -1:50", "SCALE 2-1:50", "SCALE +1:50"] {
            assert_eq!(resolve(&[line], None), none, "{line}");
        }
    }

    #[test]
    fn rule_pack_industrial_wide_door_range_spares_genuine_meters_factory() {
        let mut pack = cad_plugin_api::RulePack::default();
        pack.takeoff.room_closure = Some(cad_plugin_api::RoomClosureRules {
            door_min_mm: 2500.0,
            door_max_mm: 6000.0,
            ..Default::default()
        });
        // Genuine industrial plant in meters with 4.0 m sliding doors + stray 3000 mm machinery arcs.
        let ev = SceneScaleEvidence {
            door_arc_radii_cad: vec![4.0, 4.2, 3.8, 3000.0, 3200.0, 3500.0],
            has_cjk_text: true,
            has_metric_range_dims: true,
            ..Default::default()
        }
        .with_rule_pack(Some(&pack));
        assert_eq!(ev.effective_door_width_range_m(), (2.5, 6.0));
        // Because genuine 3.8..4.2 m doors match the header unit (Meters) under the industrial RulePack,
        // the fake-meters heuristic must abstain instead of forcing millimeters.
        assert_eq!(detect_fake_header_mm_override(6, &ev), None);
    }

    #[test]
    fn unitless_declared_note_corroborated_vs_fail_closed() {
        let vote_mm = DeclaredUnitVote::Verified {
            code: 4,
            name: "millimeters",
            len_to_m: 0.001,
            area_to_m2: 1e-6,
            evidence: "本图尺寸均以毫米计".into(),
        };

        // Positive 1: corroborated by text heights, decoded dim chains, and door arc.
        let ok_full = SceneScaleEvidence {
            door_arc_radii_cad: vec![900.0],
            decoded_dim_lengths_cad: vec![3600.0, 4800.0],
            text_heights_cad: vec![250.0, 300.0, 350.0],
            ..Default::default()
        };
        let (m, cal, src, rsn, warn) = resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &ok_full,
        );
        assert_eq!(m, Some(0.001));
        assert_eq!(src, "note_unit_corroborated");
        assert!(rsn.is_none());
        assert!(!warn);
        assert_eq!(cal.unwrap().n_dims, 3);

        // Positive 2: corroborated without door arcs (decoded dims + text heights).
        let ok_no_doors = SceneScaleEvidence {
            decoded_dim_lengths_cad: vec![4200.0, 8400.0],
            text_heights_cad: vec![300.0, 350.0, 500.0],
            ..Default::default()
        };
        let (m2, _, src2, _, _) = resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &ok_no_doors,
        );
        assert_eq!(m2, Some(0.001));
        assert_eq!(src2, "note_unit_corroborated");

        // Negative 1: uncorroborated note-only sheet fails closed.
        let empty = SceneScaleEvidence::default();
        let (m_empty, _, _, rsn_empty, _) = resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &empty,
        );
        assert!(m_empty.is_none());
        assert_eq!(rsn_empty.as_deref(), Some("no_calibrating_dimensions"));

        // Negative 2: meter-scale text heights contradict mm note -> fails closed.
        let bad_text = SceneScaleEvidence {
            text_heights_cad: vec![0.25, 0.30, 0.35],
            decoded_dim_lengths_cad: vec![3600.0, 4800.0],
            ..Default::default()
        };
        assert!(resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &bad_text,
        ).0.is_none());

        // Negative 3: meter-scale door arc contradicts mm note -> fails closed.
        let bad_door = SceneScaleEvidence {
            door_arc_radii_cad: vec![0.9],
            decoded_dim_lengths_cad: vec![3600.0, 4800.0],
            text_heights_cad: vec![250.0, 300.0, 350.0],
            ..Default::default()
        };
        assert!(resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &bad_door,
        ).0.is_none());

        // Negative 4: imperial dim format contradicts metric note -> fails closed.
        let bad_imp = SceneScaleEvidence {
            has_imperial_dim_format: true,
            door_arc_radii_cad: vec![900.0],
            text_heights_cad: vec![250.0, 300.0, 350.0],
            ..Default::default()
        };
        assert!(resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &bad_imp,
        ).0.is_none());

        // Negative 5: printed scale 1:100 with meter-scale text heights -> fails closed.
        let bad_paper = SceneScaleEvidence {
            printed_scale_ratios: vec![100.0],
            text_heights_cad: vec![3.0, 3.5, 4.0],
            ..Default::default()
        };
        assert!(resolve_m_per_cad_with_scene_evidence(
            None, None, 0, None, None, &vote_mm, &[], None, &bad_paper,
        ).0.is_none());
    }

    #[test]
    fn standard_snap_band_is_inclusive_and_shared_with_snapping() {
        // Both endpoints are inside, even where the decimal ratio rounds just past 2.5%.
        assert!(within_standard_snap_band(1.95, 2.0)); // rel_err 0.025000000000000022
        assert!(within_standard_snap_band(2.05, 2.0));
        assert!(within_standard_snap_band(3.9, 4.0));
        assert!(within_standard_snap_band(4.875 / 500.0, 0.01));
        assert!(within_standard_snap_band(5.125 / 500.0, 0.01));
        assert!(within_standard_snap_band(1.0, 1.0));
        // Just outside either endpoint.
        assert!(!within_standard_snap_band(1.9499, 2.0));
        assert!(!within_standard_snap_band(2.0501, 2.0));
        assert!(!within_standard_snap_band(4.874_999 / 500.0, 0.01));
        assert!(!within_standard_snap_band(5.125_001 / 500.0, 0.01));
        // Enlargements compare on the raw ratio, at any magnitude.
        assert!(!within_standard_snap_band(0.0145, 0.01));
        assert!(within_standard_snap_band(0.001, 0.001));
        assert!(within_standard_snap_band(0.000_975, 0.001));
        assert!(!within_standard_snap_band(0.0, 0.001));
        assert!(!within_standard_snap_band(-0.001, 0.001));
        assert!(!within_standard_snap_band(-0.0, 0.001));
        // Degenerate inputs never match.
        for (r, s) in [
            (f64::NAN, 1.0),
            (1.0, f64::NAN),
            (f64::INFINITY, 1.0),
            (1.0, f64::INFINITY),
            (0.0, 0.0),
            (-0.0, 0.0),
            (1.0, -1.0),
        ] {
            assert!(!within_standard_snap_band(r, s), "r={r:?} s={s:?}");
        }
        // Wherever snapping lands on a standard scale, the shared band agrees with it, including
        // at the band edges of every standard scale for typical spans.
        let standards: Vec<f64> = STANDARD_ENLARGEMENTS
            .iter()
            .chain(PREFERRED_SCALE_DENOMS)
            .copied()
            .collect();
        for &s in &standards {
            for span in [10.0_f64, 100.0, 500.0, 1000.0] {
                for k in [0.975_f64, 1.025, 0.974_9, 1.025_1, 1.0] {
                    let r = (s * k * span) / span;
                    let snapped = snap_dimension_scale_ratio(r).unwrap();
                    if standards.contains(&snapped) {
                        assert!(
                            within_standard_snap_band(r, snapped),
                            "r={r} snapped to {snapped} outside the shared band"
                        );
                    }
                    if (k - 0.975).abs() < 1e-12 || (k - 1.025).abs() < 1e-12 {
                        assert!(within_standard_snap_band(r, s), "edge r={r} s={s} span={span}");
                    }
                }
            }
        }
    }

    #[test]
    fn fake_header_queries_follow_the_rule_table() {
        for code in [1, 2, 5, 6] {
            assert!(header_may_be_fake_mm(code), "{code}");
        }
        // Millimetres, unitless, miles, decimetres and garbage are never re-read.
        for code in [0, 3, 4, 14, 24, -1, i16::MAX] {
            assert!(!header_may_be_fake_mm(code), "{code}");
        }
        for tag in [
            "physical_sanity_fake_inches_to_mm",
            "physical_sanity_fake_feet_to_mm",
            "physical_sanity_fake_cm_to_mm",
            "physical_sanity_fake_meters_to_mm",
        ] {
            assert!(is_fake_header_mm_source(tag), "{tag}");
        }
        for tag in ["insunits", "dimension_consensus", "physical_sanity_fake", ""] {
            assert!(!is_fake_header_mm_source(tag), "{tag}");
        }
    }

    #[test]
    fn cluster_scale_ratios_is_order_independent_1626() {
        // #1626: 500/500 = 1.0, 60/500 = 0.12, 61.22/500 = 0.12244.
        // Symmetric diff = 0.00244 / 0.12244 = 0.01993 <= 0.02 -> grouped in every order.
        let perms = [
            [1.0, 0.12, 0.12244],
            [1.0, 0.12244, 0.12],
            [0.12, 1.0, 0.12244],
            [0.12, 0.12244, 1.0],
            [0.12244, 1.0, 0.12],
            [0.12244, 0.12, 1.0],
        ];
        for p in perms {
            let clusters = cluster_scale_ratios(&p);
            assert_eq!(clusters.first(), Some(&(0.12, 2)), "perm={p:?} got={clusters:?}");
        }
        // Control 1: 60 and 61 group together.
        assert_eq!(cluster_scale_ratios(&[60.0 / 500.0, 61.0 / 500.0]), vec![(0.12, 2)]);
        // Control 2: 60 and 61.5 stay separate (0.003 / 0.123 = 0.0244 > 0.02), deterministic tie-break.
        assert_eq!(
            cluster_scale_ratios(&[61.5 / 500.0, 60.0 / 500.0]),
            vec![(0.12, 1), (0.123, 1)]
        );
        // Enlargements preserve precision instead of rounding to 0.0.
        assert_eq!(snap_dimension_scale_ratio(0.002), Some(0.002));
        // Non-finite, zero, and negative inputs are rejected at the public API boundary.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            assert_eq!(snap_dimension_scale_ratio(bad), None, "bad={bad:?}");
        }
        assert!(cluster_scale_ratios(&[f64::NAN, 0.0, -5.0, f64::INFINITY]).is_empty());
        assert_eq!(snap_dimension_scale_ratio(49.0), Some(50.0)); // 49 is 2.0% from 50 vs 2.08% from 48
        assert_eq!(snap_dimension_scale_ratio(1e12), Some(1e12));
        // Diameter-bounded clustering: chain 1.00 / 1.019 / 1.038 does not transitively collapse;
        // note 1.00 and 1.019 snap to 1.0 (within 2.5%), while 1.038 stays distinct.
        assert_eq!(cluster_scale_ratios(&[1.038, 1.0, 1.019]), vec![(1.0, 2), (1.038, 1)]);
        // Outside snap range: 0.12 / 0.1224 / 0.12485 -> 0.12 & 0.1224 group, 0.12485 stays distinct.
        assert_eq!(
            cluster_scale_ratios(&[0.12485, 0.12, 0.1224]),
            vec![(0.12, 2), (0.12485, 1)]
        );
    }

    fn scale_dim(dim_type: &'static str, shown: &str, over: &str, measured: f64) -> SceneEntity {
        SceneEntity {
            etype: "DIMENSION".to_string(),
            text: Some(shown.to_string()),
            dimension: Some(Box::new(
                crate::entity_geom::dimension::DimensionGeometry {
                    dimension_type: dim_type,
                    defpoint1: None,
                    defpoint2: None,
                    angle_vertex: None,
                    defpoint3: None,
                    dim_line_point: None,
                    text_middle_point: Some([0.0, 0.0]),
                    direction: None,
                    angle_deg: None,
                    measured_cad: Some(measured),
                    override_text: Some(over.to_string()),
                    dimlfac: None,
                    style_name: None,
                    graphics: None,
                },
            )),
            ..Default::default()
        }
    }

    #[test]
    fn angular_dimensions_never_enter_override_pairs_1713() {
        for subtype in ["angular_3pt", "angular_2ln"] {
            let mut ents = vec![SceneEntity {
                etype: "TEXT".to_string(),
                text: Some("NOT TO SCALE".to_string()),
                ..Default::default()
            }];
            for (shown, measured) in [("30", 30.0), ("60", 60.0), ("90", 90.0)] {
                ents.push(scale_dim(subtype, shown, shown, measured));
            }
            let ev = SceneScaleEvidence::extract(&ents, None, true, false);
            assert!(ev.is_nts);
            assert!(
                ev.override_dim_consensus.is_none(),
                "{subtype} dims voted: {:?}",
                ev.override_dim_consensus
            );
            assert!(!ev.has_metric_range_dims, "{subtype} counted as metric dim");
        }

        // Positive control: length-bearing overrides still form consensus.
        for subtype in ["linear", "aligned"] {
            let linear: Vec<SceneEntity> = [("200", 100.0), ("300", 150.0), ("400", 200.0)]
                .into_iter()
                .map(|(ov, meas)| scale_dim(subtype, ov, ov, meas))
                .collect();
            let ev = SceneScaleEvidence::extract(&linear, None, true, false);
            let ov = ev.override_dim_consensus.expect("length overrides must still vote");
            assert_eq!(ov.support, 3, "{subtype}");
            assert!((ov.ratio - 2.0).abs() < 1e-9, "{subtype}");
        }
    }
}
