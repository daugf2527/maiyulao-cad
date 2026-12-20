//! Native CAD Protocol Schema Layer & Mathematical First-Principles Extractors (v3).
//!
//! Directly consumes `acadrust-0.6.9` official DWG/DXF protocol structures:
//! 1. `doc.classes: DxfClassCollection` -> `ProxyBannerRegistry` (exact Zombie proxy banner filter)
//! 2. `INSERT.attributes` JOIN `BlockRecord.ATTDEF(tag, prompt, default_value, flags.constant)`
//!    + `ObjectType::Field` (`ACAD_FIELD`) + `doc.summary_info` (`DWGPROPS`)
//! 3. `Layout` embedded `PlotSettings` (`paper_size`, `paper_width`, `paper_height`, `plot_rotation`)
//! 4. PSLG Planar Arrangement 2-Cell Face Topology + Directed Cell Adjacency Matching
//! 5. BNF Scale & Date Grammars (dimensionless ratios, imperial `A" = B'-C"`, exact tokens, ISO/EN/ZH dates)

use std::collections::{BTreeMap, HashMap, HashSet};

use acadrust::entities::AttributeDefinition;
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, EntityType, Handle};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

use crate::transform::Mat4;
use crate::{
    resolve_field_object_text, rot_xy, BBoxDict, LayerState,
    NativeTableItem, RejectedTitleField, TextItem, TitleBlockInfo, TitleCandidate,
};

/// Canonical structured title-block field slot (language-agnostic enum).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanonicalTbSlot {
    Company,
    Project,
    DrawingTitle,
    DrawingNo,
    Scale,
    Date,
    Author,
}

/// Optional domain-registered hook table keeping `cad_protocol.rs` and `titleblock_tables.rs`
/// strictly zero-lexicon and zero-import from `domains::*`.
///
/// Ablation (`MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`) is enforced centrally inside [`registered_tb_hooks()`]
/// so individual provider functions never scatter ablation checks and cannot forget to honor it.
#[derive(Clone, Copy)]
pub struct TitleBlockDomainHooks {
    pub classify_attrib_slot: fn(&str, &str) -> AttribSlot,
    pub is_label: fn(&str) -> bool,
    pub is_explicit_title_label: fn(&str) -> bool,
    pub boilerplate_reason: fn(&str) -> Option<&'static str>,
    pub match_canonical_label: fn(&str) -> Option<(&'static str, bool)>,
    pub match_inline_prefix: fn(&str) -> Option<(&'static str, bool, String)>,
    pub strip_scale_prefix: for<'a> fn(&'a str) -> Option<&'a str>,
    pub strip_title_prefix: for<'a> fn(&'a str) -> Option<&'a str>,
    pub is_non_numeric_scale_token: fn(&str) -> bool,
    pub is_localized_date: fn(&str) -> bool,
    pub lookup_canonical_field: fn(&BTreeMap<String, String>, CanonicalTbSlot) -> Option<String>,
    pub is_title_key: fn(&str) -> bool,
    pub is_table_title_keyword: fn(&str) -> bool,
    pub is_plain_note_heading: fn(&str) -> bool,
    pub is_seismic_grade_note: fn(&str) -> bool,
}

pub(crate) type TbLabelLookup = fn(&str) -> Option<(&'static str, bool)>;
static TB_DOMAIN_HOOKS: std::sync::OnceLock<(TitleBlockDomainHooks, TbLabelLookup)> =
    std::sync::OnceLock::new();

pub fn register_titleblock_domain_hooks(hooks: TitleBlockDomainHooks) {
    // Preserve the public hook bundle and existing providers' canonical matching.
    register_titleblock_hooks_with_grid(hooks, hooks.match_canonical_label);
}

pub(crate) fn register_titleblock_hooks_with_grid(hooks: TitleBlockDomainHooks, grid: TbLabelLookup) {
    let _ = TB_DOMAIN_HOOKS.set((hooks, grid));
}

#[inline]
fn registered_tb_hooks() -> Option<&'static (TitleBlockDomainHooks, TbLabelLookup)> {
    if cad_kernel::domain_lexicons_disabled() {
        return None;
    }
    crate::ensure_domain_hooks_registered();
    TB_DOMAIN_HOOKS.get()
}

#[inline]
pub(crate) fn tb_hooks() -> Option<&'static TitleBlockDomainHooks> {
    registered_tb_hooks().map(|(hooks, _)| hooks)
}

#[inline]
pub(crate) fn tb_ablated() -> bool {
    cad_kernel::domain_lexicons_disabled()
}

#[inline]
pub(crate) fn tb_boilerplate_reason(s: &str) -> Option<&'static str> {
    if s.trim().is_empty() {
        return Some("empty");
    }
    tb_hooks().and_then(|h| (h.boilerplate_reason)(s))
}

#[inline]
pub(crate) fn tb_is_boilerplate(s: &str) -> bool {
    tb_boilerplate_reason(s).is_some()
}

#[inline]
pub(crate) fn tb_is_title_key(k: &str) -> bool {
    tb_hooks().is_some_and(|h| (h.is_title_key)(k))
}

#[inline]
pub(crate) fn tb_lookup_slot(fields: &BTreeMap<String, String>, slot: CanonicalTbSlot) -> Option<String> {
    tb_hooks().and_then(|h| (h.lookup_canonical_field)(fields, slot))
}

#[inline]
pub(crate) fn tb_is_table_title_keyword(s: &str) -> bool {
    tb_hooks().is_some_and(|h| (h.is_table_title_keyword)(s))
}

#[inline]
pub(crate) fn tb_is_plain_note_heading(s: &str) -> bool {
    let t = s.trim();
    t.ends_with(':') || t.ends_with('：') || tb_hooks().is_some_and(|h| (h.is_plain_note_heading)(t))
}

#[inline]
pub(crate) fn is_seismic_grade_note_via_hook(raw: &str) -> bool {
    tb_hooks().is_some_and(|h| (h.is_seismic_grade_note)(raw))
}

/// Pre-normalized custom title-block label aliases compiled from a `RulePack`
/// (zero-external-dependency value type passed explicitly instead of TLS).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleBlockAliasMap {
    /// `(alias_norm_upper, alias_compact_upper, (canonical_key, is_date_field))`
    entries: Vec<(String, String, (&'static str, bool))>,
}

impl TitleBlockAliasMap {
    pub fn from_entries(entries: Vec<(String, String, (&'static str, bool))>) -> Self {
        Self { entries }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Match a raw title-block cell label against pre-normalized alias entries.
    pub fn match_raw(&self, raw: &str) -> Option<(&'static str, bool)> {
        if self.entries.is_empty() {
            return None;
        }
        let norm_upper: String = raw
            .trim()
            .trim_end_matches([':', '：', ';', '；', '.'])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase();
        if norm_upper.is_empty() {
            return None;
        }
        let compact: String = norm_upper
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：' | ';' | '；' | '.'))
            .collect();
        if compact.is_empty() {
            return None;
        }
        for (alias_norm, alias_compact, canon) in &self.entries {
            if (!alias_norm.is_empty() && norm_upper == *alias_norm)
                || (!alias_compact.is_empty() && compact == *alias_compact)
            {
                return Some(*canon);
            }
        }
        None
    }
}

/// Count title-block label hits across cell texts via the registered domain hook
/// and optional explicit [`TitleBlockAliasMap`] (returns `0` for built-in lexicons under ablation).
pub(crate) fn count_tb_label_hits_via_hook_with_aliases<'a>(
    cells: impl IntoIterator<Item = &'a str>,
    aliases: Option<&TitleBlockAliasMap>,
) -> usize {
    let hooks = tb_hooks();
    if hooks.is_none() && aliases.is_none_or(TitleBlockAliasMap::is_empty) {
        return 0;
    }
    let mut hits = 0usize;
    for raw in cells {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if aliases.and_then(|m| m.match_raw(trimmed)).is_some() {
            crate::rule_telemetry::record_hit("titleblock.custom_rulepack_alias");
            hits += 1;
            continue;
        }
        if let Some(h) = hooks {
            if (h.match_canonical_label)(trimmed).is_some()
                || (h.is_label)(trimmed)
                || (h.match_inline_prefix)(trimmed).is_some()
            {
                hits += 1;
                continue;
            }
        }
        if let Some((lhs, _)) = trimmed.split_once([':', '：', ';', '；']) {
            if aliases.and_then(|m| m.match_raw(lhs)).is_some() {
                crate::rule_telemetry::record_hit("titleblock.custom_rulepack_alias");
                hits += 1;
            } else if let Some(h) = hooks {
                if (h.match_canonical_label)(lhs).is_some() || (h.is_label)(lhs) {
                    hits += 1;
                }
            }
        }
    }
    hits
}

// ===========================================================================
// 1. `doc.classes` Registry: Exact Zombie Proxy Diagnostic Banner Filter
// ===========================================================================

/// Registry of class diagnostic banners derived strictly from `doc.classes: DxfClassCollection`.
///
/// When an Object Enabler is absent, AutoCAD AcGi writes fallback placeholder banners such as
/// `"{cpp_class_name} ({application_name})"` (e.g. `"AecDbWall (AecArchBase70)"`). Matching
/// strictly against `doc.classes` achieves zero false positives and zero regex heuristics.
#[derive(Clone, Debug, Default)]
pub struct ProxyBannerRegistry {
    exact_banners_lower: HashSet<String>,
    class_names_lower: HashSet<String>,
    app_names_lower: HashSet<String>,
}

impl ProxyBannerRegistry {
    pub fn from_doc(doc: &CadDocument) -> Self {
        let mut reg = Self::default();
        for cls in doc.classes.iter() {
            let cpp = cls.cpp_class_name.trim();
            let dxf = cls.dxf_name.trim();
            let app_raw = cls.application_name.trim();
            let app_mod = app_raw.split('|').next().unwrap_or("").trim();

            if !cpp.is_empty() {
                let cl = cpp.to_ascii_lowercase();
                reg.class_names_lower.insert(cl.clone());
                if !app_raw.is_empty() {
                    reg.exact_banners_lower
                        .insert(format!("{cl} ({})", app_raw.to_ascii_lowercase()));
                }
                if !app_mod.is_empty() {
                    reg.exact_banners_lower
                        .insert(format!("{cl} ({})", app_mod.to_ascii_lowercase()));
                }
            }
            if !dxf.is_empty() {
                let dl = dxf.to_ascii_lowercase();
                reg.class_names_lower.insert(dl.clone());
                if !app_raw.is_empty() {
                    reg.exact_banners_lower
                        .insert(format!("{dl} ({})", app_raw.to_ascii_lowercase()));
                }
                if !app_mod.is_empty() {
                    reg.exact_banners_lower
                        .insert(format!("{dl} ({})", app_mod.to_ascii_lowercase()));
                }
            }
            if !app_raw.is_empty() {
                reg.app_names_lower.insert(app_raw.to_ascii_lowercase());
            }
            if !app_mod.is_empty() {
                reg.app_names_lower.insert(app_mod.to_ascii_lowercase());
            }
        }
        reg
    }

    /// True iff `text` emitted by an AcGi proxy fallback stream is a registered Object Enabler
    /// class-name diagnostic banner rather than real drawing annotation text.
    pub fn is_proxy_banner(&self, text: &str, entity_class_name: &str) -> bool {
        let norm = text
            .trim()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if norm.is_empty() {
            return false;
        }
        if self.exact_banners_lower.contains(&norm) || norm == "acdbproxyentity" {
            return true;
        }
        let ent_cls = entity_class_name.trim().to_ascii_lowercase();
        if !ent_cls.is_empty() && norm == ent_cls {
            return true;
        }
        // Check exact `"{class} ({app})"` structural pair where BOTH class and app belong to `doc.classes`
        if let Some(open) = norm.find('(') {
            if norm.ends_with(')') && open > 0 {
                let lhs = norm[..open].trim();
                let rhs = norm[open + 1..norm.len() - 1].trim();
                let lhs_known = self.class_names_lower.contains(lhs)
                    || (!ent_cls.is_empty() && lhs == ent_cls);
                let rhs_known = !rhs.is_empty()
                    && (self.app_names_lower.contains(rhs)
                        || self
                            .app_names_lower
                            .iter()
                            .any(|a| a.starts_with(rhs) || rhs.starts_with(a.as_str())));
                if lhs_known && rhs_known {
                    return true;
                }
            }
        }
        false
    }
}

// ===========================================================================
// 2. `Layout` Embedded `PlotSettings` Authority
// ===========================================================================

#[derive(Clone, Debug)]
pub struct LayoutPlotInfo {
    pub paper_size: String,
    pub paper_width: f64,
    pub paper_height: f64,
    pub plot_paper_units: i16,
    pub plot_rotation_deg: f64,
    pub scale_numerator: f64,
    pub scale_denominator: f64,
}

impl LayoutPlotInfo {
    /// Physical paper dimensions converted to active sheet units (inches if `plot_paper_units == 0`,
    /// millimeters if `1`). Note: `Layout.paper_width`/`paper_height` are stored in mm per DXF spec.
    pub fn sheet_dimensions_in_paper_units(&self) -> Option<(f64, f64)> {
        if !self.paper_width.is_finite()
            || !self.paper_height.is_finite()
            || self.paper_width <= 1e-6
            || self.paper_height <= 1e-6
        {
            return None;
        }
        let scale = match self.plot_paper_units {
            0 => 1.0 / 25.4,
            1 => 1.0,
            _ => return None,
        };
        Some((self.paper_width * scale, self.paper_height * scale))
    }
}

fn layout_for_plot<'a>(doc: &'a CadDocument, raw_layout_name: &str) -> Option<&'a acadrust::objects::Layout> {
    // Match the first handle of the deterministic traversal without sorting all objects.
    doc.objects.iter().filter_map(|(handle, obj)| match obj {
        ObjectType::Layout(lay) if lay.name.eq_ignore_ascii_case(raw_layout_name) => {
            Some((handle.value(), lay.as_ref()))
        }
        _ => None,
    }).min_by_key(|(handle, _)| *handle).map(|(_, lay)| lay)
}

pub(crate) fn layout_paper_units(doc: &CadDocument, raw_layout_name: &str) -> Option<i16> {
    layout_for_plot(doc, raw_layout_name).map(|layout| layout.plot_paper_units)
}

/// Extract authoritative `PlotSettings` embedded inside the `Layout` object for `raw_layout_name`.
pub fn extract_layout_plot_info(
    doc: &CadDocument,
    raw_layout_name: &str,
) -> Option<LayoutPlotInfo> {
    let lay = layout_for_plot(doc, raw_layout_name)?;
    let plot_rotation_deg = match lay.plot_rotation {
        1 => 90.0,
        2 => 180.0,
        3 => 270.0,
        _ => 0.0,
    };
    Some(LayoutPlotInfo {
        paper_size: lay.paper_size.clone(),
        paper_width: lay.paper_width,
        paper_height: lay.paper_height,
        plot_paper_units: lay.plot_paper_units,
        plot_rotation_deg,
        scale_numerator: lay.plot_scale_numerator,
        scale_denominator: lay.plot_scale_denominator,
    })
}

// ===========================================================================
// 3. BNF Grammars for Scale, Imperial Feet-Inches, Pitch Equations, and Dates
// ===========================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedScale {
    /// Dimensionless ratio `drawing_unit / real_unit` (e.g., `1:100` -> `0.01`, `3" = 1'-0"` -> `0.25`),
    /// or `None` for explicit non-numeric scale tokens (`NTS`, `AS SHOWN`, `VARIES`).
    pub factor: Option<f64>,
}

/// Parse an unsigned decimal or mixed fraction (e.g. `"3"`, `"0.25"`, `"1/4"`, `"1 1/2"`, `"1-1/2"`).
fn parse_fraction_or_decimal(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(v) = t.parse::<f64>() {
        return (v.is_finite() && v >= 0.0).then_some(v);
    }
    // Mixed fraction: "1 1/2" or "1-1/2"
    let parts: Vec<&str> = t.split_whitespace().collect();
    if parts.len() == 2 {
        let whole = parts[0].parse::<f64>().ok()?;
        let frac = parse_simple_fraction(parts[1])?;
        let val = whole + frac;
        return (whole >= 0.0 && val.is_finite()).then_some(val);
    }
    if parts.len() == 1 {
        if let Some((whole_s, frac_s)) = t.split_once('-') {
            if frac_s.contains('/') {
                let whole = whole_s.trim().parse::<f64>().ok()?;
                let frac = parse_simple_fraction(frac_s.trim())?;
                let val = whole + frac;
                return (whole >= 0.0 && val.is_finite()).then_some(val);
            }
        }
        return parse_simple_fraction(t);
    }
    None
}

fn parse_simple_fraction(s: &str) -> Option<f64> {
    let (num_s, den_s) = s.split_once('/')?;
    let num = num_s.trim().parse::<f64>().ok()?;
    let den = den_s.trim().parse::<f64>().ok()?;
    if num.is_finite() && den.is_finite() && num >= 0.0 && den > 1e-12 {
        Some(num / den)
    } else {
        None
    }
}

/// Parse an imperial architectural feet/inches expression into total inches:
/// supports `50'-0"`, `12'-6 1/2"`, `1'-0"`, `20'`, `6"`, `3 1/4"`, `1/4"`, `0'-6"`.
pub fn parse_imperial_feet_inches_to_inches(raw: &str) -> Option<f64> {
    let s = raw
        .trim()
        .replace('′', "'")
        .replace('″', "\"")
        .replace("''", "\"");
    if !s.contains('\'') && !s.contains('"') {
        return None;
    }
    if let Some((ft_part, rest)) = s.split_once('\'') {
        let feet = parse_fraction_or_decimal(ft_part.trim())?;
        let rest_clean = rest.trim().trim_start_matches('-').trim();
        if rest_clean.is_empty() {
            return Some(feet * 12.0);
        }
        let in_part = rest_clean.strip_suffix('"').unwrap_or(rest_clean).trim();
        let inches = if in_part.is_empty() {
            0.0
        } else {
            parse_fraction_or_decimal(in_part)?
        };
        return Some(feet * 12.0 + inches);
    }
    if let Some(in_part) = s.strip_suffix('"') {
        let inches = parse_fraction_or_decimal(in_part.trim())?;
        return Some(inches);
    }
    None
}

/// Parse a metric length expression (`mm`, `cm`, `m`) into millimeters.
pub(crate) fn parse_metric_length_to_mm(raw: &str) -> Option<f64> {
    let up = raw.trim().to_ascii_uppercase();
    let (num_s, mul) = if let Some(s) = up.strip_suffix("MM") {
        (s, 1.0)
    } else if let Some(s) = up.strip_suffix("CM") {
        (s, 10.0)
    } else if let Some(s) = up.strip_suffix("KM") {
        (s, 1_000_000.0)
    } else if let Some(s) = up.strip_suffix('M') {
        (s, 1000.0)
    } else {
        return None;
    };
    let v = parse_fraction_or_decimal(num_s.trim())?;
    (v > 0.0).then_some(v * mul)
}

/// Strict BNF scale parser supporting:
/// - Dimensionless ratios (`1:100`, `1 : 500`, `2:1`, `1/50`)
/// - Imperial architectural equalities (`3" = 1'-0"`, `1/4" = 1'-0"`, `1" = 20'`)
/// - Metric equalities (`1CM = 1M`, `10MM = 1M`)
/// - Exact whole-token scale keywords (`NTS`, `NOT TO SCALE`, `AS SHOWN`, `VARIES`, `NONE`, `N/A`, `不按比例`)
///
/// Rejects arbitrary words such as `"TINA"` (never uses substring `.contains("NA")`).
pub fn parse_scale_bnf(raw: &str) -> Option<ParsedScale> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    // Strip symmetric enclosing parentheses: "(NTS)" -> "NTS", "（1:100）" -> "1:100"
    loop {
        if let Some(inner) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            trimmed = inner.trim();
        } else if let Some(inner) = trimmed.strip_prefix('（').and_then(|s| s.strip_suffix('）')) {
            trimmed = inner.trim();
        } else {
            break;
        }
    }
    if trimmed.is_empty() {
        return None;
    }
    // Support comma/semicolon-separated multi-scale lists such as "1:50, 1:100".
    // Only return as a multi-scale list when EVERY split part parses as a valid scale;
    // otherwise fall through to single-scale parsing so thousands separators like "1:1,000"
    // reach the single-ratio branch (#4.8).
    if trimmed.contains([',', '，', ';', '；']) {
        let parts: Vec<&str> = trimmed
            .split([',', '，', ';', '；'])
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 2 && parts.len() <= 6 {
            let mut first_factor: Option<f64> = None;
            let mut all_ok = true;
            for p in &parts {
                if let Some(parsed) = parse_scale_bnf(p) {
                    if first_factor.is_none() {
                        first_factor = parsed.factor;
                    }
                } else {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                return Some(ParsedScale {
                    factor: first_factor,
                });
            }
        }
    }
    // Strip optional leading localized scale prefix (via domain hook) or ASCII "SCALE:" / "SCALE "
    let mut body = trimmed
        .trim_start_matches(|c: char| c.is_whitespace())
        .trim_end_matches(|c: char| matches!(c, '.' | ';' | '；'));
    if let Some(rest) = tb_hooks().and_then(|h| (h.strip_scale_prefix)(body)) {
        body = rest;
    }
    {
        let up_check = body.to_ascii_uppercase();
        if up_check.starts_with("SCALE") && body.len() > 5 {
            let tail = &body[5..];
            if tail.starts_with(|c: char| matches!(c, ':' | '：' | '=' | ' ' | '\t')) {
                let r = tail.trim_start_matches(|c: char| matches!(c, ':' | '：' | '=' | ' ' | '\t')).trim();
                if !r.is_empty() {
                    body = r;
                }
            }
        }
    }
    let up_spaced = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    let up_nodot = up_spaced.replace('.', "");
    let up_compact_nodot: String = up_nodot.chars().filter(|c| !c.is_whitespace()).collect();
    let compact_cjk: String = body
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{3000}')
        .collect();

    // 1. Exact whole-token non-numeric scale enumerations (typography-whitespace normalized, `V6-05`).
    // The English words are a lexicon too, so they honor `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`.
    let en_non_numeric = !tb_ablated()
        && (matches!(
            up_nodot.as_str(),
            "NTS"
                | "N T S"
                | "NOT TO SCALE"
                | "AS SHOWN"
                | "AS NOTED"
                | "VARIES"
                | "NONE"
                | "N/A"
                | "NA"
                | "FULL"
                | "FULL SIZE"
                | "FULL SCALE"
        ) || matches!(
            up_compact_nodot.as_str(),
            "NTS" | "NOTTOSCALE" | "ASSHOWN" | "ASNOTED" | "N/A"
        ));
    if en_non_numeric || tb_hooks().is_some_and(|h| (h.is_non_numeric_scale_token)(&compact_cjk))
    {
        return Some(ParsedScale { factor: None });
    }

    // 2. Dimensionless ratio: `<pos_num> (':' | '：' | '/') <pos_num>`
    let ratio_norm = up_spaced.replace('：', ":");
    let sep = if ratio_norm.contains(':') {
        Some(':')
    } else if ratio_norm.contains('/') && !ratio_norm.contains('=') {
        Some('/')
    } else {
        None
    };
    if let Some(ch) = sep {
        let mut parts = ratio_norm.split(ch);
        if let (Some(ls), Some(rs), None) = (parts.next(), parts.next(), parts.next()) {
            let lclean = ls.trim().replace(',', "");
            let rclean = rs.trim().replace(',', "");
            if let (Ok(lv), Ok(rv)) = (lclean.parse::<f64>(), rclean.parse::<f64>()) {
                if lv.is_finite() && rv.is_finite() && lv > 0.0 && rv > 0.0 {
                    return Some(ParsedScale {
                        factor: Some(lv / rv),
                    });
                }
            }
        }
    }

    // 3. Equality scale: `<lhs> = <rhs>` (imperial `3" = 1'-0"`, `1/4" = 1'-0"`, `1" = 20'`, or metric `1CM = 1M`)
    if let Some((lhs, rhs)) = body.split_once('=') {
        if let (Some(lin), Some(rin)) = (
            parse_imperial_feet_inches_to_inches(lhs),
            parse_imperial_feet_inches_to_inches(rhs),
        ) {
            if lin > 0.0 && rin > 0.0 {
                return Some(ParsedScale {
                    factor: Some(lin / rin),
                });
            }
        }
        if let (Some(lmm), Some(rmm)) = (
            parse_metric_length_to_mm(lhs),
            parse_metric_length_to_mm(rhs),
        ) {
            if lmm > 0.0 && rmm > 0.0 {
                return Some(ParsedScale {
                    factor: Some(lmm / rmm),
                });
            }
        }
    }

    None
}

/// Validate a title-block scale value using the BNF scale grammar (`None` = valid, `Some(reason)` = invalid).
pub fn validate_scale_bnf(raw: &str) -> Option<&'static str> {
    if raw.trim().is_empty() {
        return Some("empty");
    }
    if parse_scale_bnf(raw).is_some() {
        None
    } else {
        Some("invalid_scale_format")
    }
}

/// English month names are a lexicon: disabled under `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`.
fn parse_en_month(tok: &str) -> Option<u32> {
    if tb_ablated() {
        return None;
    }
    let clean = tok
        .trim()
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':'))
        .to_ascii_uppercase();
    match clean.as_str() {
        "JAN" | "JANUARY" => Some(1),
        "FEB" | "FEBRUARY" => Some(2),
        "MAR" | "MARCH" => Some(3),
        "APR" | "APRIL" => Some(4),
        "MAY" => Some(5),
        "JUN" | "JUNE" => Some(6),
        "JUL" | "JULY" => Some(7),
        "AUG" | "AUGUST" => Some(8),
        "SEP" | "SEPT" | "SEPTEMBER" => Some(9),
        "OCT" | "OCTOBER" => Some(10),
        "NOV" | "NOVEMBER" => Some(11),
        "DEC" | "DECEMBER" => Some(12),
        _ => None,
    }
}

fn parse_year_token(tok: &str) -> Option<u32> {
    let clean = tok.trim().trim_matches(|c: char| matches!(c, '.' | ',' | ';'));
    if clean.len() == 4 && clean.bytes().all(|b| b.is_ascii_digit()) {
        let y: u32 = clean.parse().ok()?;
        return (1900..=2100).contains(&y).then_some(y);
    }
    if clean.len() == 2 && clean.bytes().all(|b| b.is_ascii_digit()) {
        let y: u32 = clean.parse().ok()?;
        return Some(if y >= 50 { 1900 + y } else { 2000 + y });
    }
    None
}

fn parse_day_token(tok: &str) -> Option<u32> {
    let clean = tok
        .trim()
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';'))
        .trim_end_matches("ST")
        .trim_end_matches("ND")
        .trim_end_matches("RD")
        .trim_end_matches("TH");
    if (1..=2).contains(&clean.len()) && clean.bytes().all(|b| b.is_ascii_digit()) {
        let d: u32 = clean.parse().ok()?;
        return (1..=31).contains(&d).then_some(d);
    }
    None
}

/// Strict BNF date validator covering ISO/numeric dates, Chinese `YYYY年MM月DD日`,
/// and English month formats (`12 Sep 2022`, `JAN. 2003`, `Sep 12, 2022`, `2003 JAN`).
pub fn is_valid_date_bnf(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || t.len() > 36 {
        return false;
    }
    // 1. Localized date grammar (via domain hook)
    if tb_hooks().is_some_and(|h| (h.is_localized_date)(t)) {
        return true;
    }
    // 2. Pure 8-digit YYYYMMDD
    if t.len() == 8 && t.bytes().all(|b| b.is_ascii_digit()) {
        if let (Ok(y), Ok(m), Ok(d)) = (
            t[0..4].parse::<u32>(),
            t[4..6].parse::<u32>(),
            t[6..8].parse::<u32>(),
        ) {
            if (1900..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
                return true;
            }
        }
    }
    // 3. Delimited numeric date: YYYY[-./]MM([-./]DD)? or DD[-./]MM[-./]YYYY or MM[-./]DD[-./]YYYY
    let num_parts: Vec<&str> = t
        .split(['-', '.', '/', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if (2..=3).contains(&num_parts.len())
        && num_parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        if num_parts.len() == 3 {
            let a: u32 = num_parts[0].parse().unwrap_or(0);
            let b: u32 = num_parts[1].parse().unwrap_or(0);
            let c: u32 = num_parts[2].parse().unwrap_or(0);
            // YYYY-MM-DD
            if num_parts[0].len() == 4
                && (1900..=2100).contains(&a)
                && (1..=12).contains(&b)
                && (1..=31).contains(&c)
            {
                return true;
            }
            // DD/MM/YYYY or MM/DD/YYYY (or 2-digit year)
            if (num_parts[2].len() == 4 && (1900..=2100).contains(&c) || num_parts[2].len() == 2)
                && ((1..=12).contains(&a) && (1..=31).contains(&b)
                    || (1..=31).contains(&a) && (1..=12).contains(&b))
            {
                return true;
            }
        } else {
            let a: u32 = num_parts[0].parse().unwrap_or(0);
            let b: u32 = num_parts[1].parse().unwrap_or(0);
            // YYYY.MM
            if num_parts[0].len() == 4 && (1900..=2100).contains(&a) && (1..=12).contains(&b) {
                return true;
            }
            // MM/YYYY
            if num_parts[1].len() == 4 && (1900..=2100).contains(&b) && (1..=12).contains(&a) {
                return true;
            }
        }
    }
    // 4. English named-month date: "12 Sep 2022", "JAN. 2003", "Sep 12, 2022", "12-Sep-2022"
    let toks: Vec<String> = t
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '/' | ','))
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    if toks.len() == 2 {
        // MON YYYY or YYYY MON
        if (parse_en_month(&toks[0]).is_some() && parse_year_token(&toks[1]).is_some())
            || (parse_year_token(&toks[0]).is_some() && parse_en_month(&toks[1]).is_some())
        {
            return true;
        }
    } else if toks.len() == 3 {
        // DD MON YYYY | MON DD YYYY | YYYY MON DD
        if (parse_day_token(&toks[0]).is_some()
            && parse_en_month(&toks[1]).is_some()
            && parse_year_token(&toks[2]).is_some())
            || (parse_en_month(&toks[0]).is_some()
                && parse_day_token(&toks[1]).is_some()
                && parse_year_token(&toks[2]).is_some())
            || (parse_year_token(&toks[0]).is_some()
                && parse_en_month(&toks[1]).is_some()
                && parse_day_token(&toks[2]).is_some())
        {
            return true;
        }
    }
    false
}

/// Parse an engineering dimension string into its physical numeric value in drawing units:
/// 1. Equal-pitch product equation: `N x P = L_total` (e.g. `4x500=2000`, `4×500=2000`, `4@500=2000`),
///    verifying `|N * P - L_total| / L_total <= 0.02` and returning `L_total`.
/// 2. Parametric constraint equation: `varName = expr` (e.g. `bldDEPTH=50'-0"`, `bldWALL=6"`),
///    recursively evaluating the RHS.
/// 3. Imperial architectural feet-inches (`50'-0"` -> `600.0`, `12'-6 1/2"` -> `150.5`, `6"` -> `6.0`).
/// 4. Plain leading positive number (fallback).
pub fn parse_dim_physical_value(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. Equation form `LHS = RHS`
    if let Some((lhs, rhs)) = trimmed.split_once('=') {
        let lhs_t = lhs.trim();
        let rhs_t = rhs.trim();
        // 1a. Equal-pitch product: `4x500=2000` / `4*500=2000` / `4×500=2000` / `4@500=2000`
        if let Some((n_val, p_val)) = parse_pitch_product(lhs_t) {
            if let Some(total) = parse_imperial_feet_inches_to_inches(rhs_t)
                .or_else(|| parse_first_pos_number_simple(rhs_t))
            {
                let expected = n_val * p_val;
                if total > 0.0 && (expected - total).abs() <= total * 0.02 + 1e-6 {
                    return Some(total);
                }
            }
        }
        // 1b. Parametric constraint label: `bldDEPTH=50'-0"`, `Room1=12'-0"`, `bldWALL=6"`
        if !lhs_t.is_empty()
            && lhs_t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
        {
            if let Some(v) = parse_imperial_feet_inches_to_inches(rhs_t)
                .or_else(|| parse_first_pos_number_simple(rhs_t))
            {
                return Some(v);
            }
        }
    }
    // 2. Imperial feet-inches expression directly (e.g. `12'-6"`, `50'-0"`, `6"`)
    if let Some(v) = parse_imperial_feet_inches_to_inches(trimmed) {
        if v > 0.0 {
            return Some(v);
        }
    }
    // 3. Fallback: first positive decimal number
    parse_first_pos_number_simple(trimmed)
}

fn parse_pitch_product(lhs: &str) -> Option<(f64, f64)> {
    let norm = lhs
        .replace(['×', '✕', '✖', '*', '@', 'X'], "x");
    let (a_s, b_s) = norm.split_once('x')?;
    let a = parse_first_pos_number_simple(a_s.trim())?;
    let b = parse_imperial_feet_inches_to_inches(b_s.trim())
        .or_else(|| parse_first_pos_number_simple(b_s.trim()))?;
    if a > 0.0 && b > 0.0 {
        Some((a, b))
    } else {
        None
    }
}

fn parse_first_pos_number_simple(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut seen_dot = false;
            while i < bytes.len() {
                if bytes[i].is_ascii_digit() {
                    i += 1;
                } else if bytes[i] == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if let Ok(v) = s[start..i].parse::<f64>() {
                if v.is_finite() && v > 0.0 {
                    return Some(v);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

// ===========================================================================
// 4. Level 1 Protocol Extractor: `INSERT.attributes` JOIN `BlockRecord.ATTDEF`
//    + `ObjectType::Field` + `doc.summary_info`
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttribSlot {
    DrawingTitle,
    DrawingNo,
    Scale,
    Date,
    Project,
    Company,
    AuthorRole,
    Revision,
    AddressOrContact,
    RevisionLog,
    Other,
}

#[derive(Clone, Debug)]
struct JoinedAttrib {
    tag: String,
    prompt: String,
    value: String,
    slot: AttribSlot,
    xy: (f64, f64),
    height: f64,
}

fn inspect_entity_field_code_and_val(
    doc: &CadDocument,
    xdic: Option<Handle>,
) -> (Option<String>, Option<String>) {
    let Some(xd_h) = xdic else {
        return (None, None);
    };
    let Some(ObjectType::Dictionary(root)) = doc.objects.get(&xd_h) else {
        return (None, None);
    };
    let Some((_, acad_field_h)) = root
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_FIELD"))
    else {
        return (None, None);
    };
    let Some(ObjectType::Dictionary(fdict)) = doc.objects.get(acad_field_h) else {
        return (None, None);
    };
    for (_, fh) in &fdict.entries {
        if let Some(ObjectType::Field(f)) = doc.objects.get(fh) {
            let code = if !f.code.trim().is_empty() {
                Some(f.code.clone())
            } else {
                f.child_fields.iter().find_map(|ch| {
                    if let Some(ObjectType::Field(cf)) = doc.objects.get(ch) {
                        (!cf.code.trim().is_empty()).then(|| cf.code.clone())
                    } else {
                        None
                    }
                })
            };
            let val = resolve_field_object_text(doc, *fh, 0);
            let val_opt = (!val.trim().is_empty()).then_some(val);
            if code.is_some() || val_opt.is_some() {
                return (code, val_opt);
            }
        }
    }
    (None, None)
}

fn classify_attrib_slot(tag: &str, prompt: &str, field_code: Option<&str>) -> AttribSlot {
    // 1. Dynamic Field protocol code has highest authority (`%<\AcSm Sheet.Title>%`, etc.)
    // Pure AutoCAD protocol opcodes (NOT natural-language lexicons).
    if let Some(fc) = field_code {
        let fcu = fc.to_ascii_uppercase();
        if fcu.contains("SHEET.TITLE") || fcu.contains("SUMMARYINFO.TITLE") {
            return AttribSlot::DrawingTitle;
        }
        if fcu.contains("SHEET.NUMBER") || fcu.contains("SHEETNUMBER") {
            return AttribSlot::DrawingNo;
        }
        if fcu.contains("PLOTDATE") || fcu.contains("SAVEDATE") || fcu.contains("CREATEDATE") {
            return AttribSlot::Date;
        }
        if fcu.contains("PROJECTNAME") || fcu.contains("SHEETSET.NAME") {
            return AttribSlot::Project;
        }
    }

    // 2. Delegate ALL natural-language ATTRIB tag/prompt lexicons via registered domain hook.
    tb_hooks().map_or(AttribSlot::Other, |h| (h.classify_attrib_slot)(tag, prompt))
}

/// Strict formal BNF ratio check (`N:M`, e.g. `1:25`, `1:100`, `2:1`) — 100% lexicon-free,
/// preserved even when `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` (`P1-F`, `ADV61-10`).
pub(crate) fn is_strict_ratio_scale_bnf(v: &str) -> bool {
    let t = v.trim();
    let Some((lhs, rhs)) = t.split_once(':').or_else(|| t.split_once('：')) else {
        return false;
    };
    let a = lhs.trim();
    let b = rhs.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let Ok(av) = a.parse::<f64>() else {
        return false;
    };
    let Ok(bv) = b.parse::<f64>() else {
        return false;
    };
    av.is_finite() && bv.is_finite() && av > 0.0 && bv > 0.0 && av <= 100_000.0 && bv <= 1_000_000.0
}

/// Structured title-block cell forwarded directly into unified candidate scoring.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TitleBlockGridCell {
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub area_ratio: f64,
    pub max_height: f64,
    pub text: String,
}

struct TitleBlockScoreInputs<'a> {
    grid: &'a [Vec<String>],
    cells: &'a [TitleBlockGridCell],
    n_rows: usize,
    n_cols: usize,
    tb_bbox: [f64; 4],
    texts: &'a [TextItem],
    captured_non_title: &'a HashSet<String>,
    use_domain_exclusions: bool,
}

fn score_title_block_cells(input: &TitleBlockScoreInputs<'_>) -> Option<TitleCandidate> {
    crate::score_title_block_candidate_unified(
        input.grid,
        None,
        Some((input.cells, input.n_rows, input.n_cols)),
        input.tb_bbox,
        input.texts,
        input.captured_non_title,
        input.use_domain_exclusions,
    )
}

/// Extract an authoritative `TitleBlockInfo` directly from Level 1 (`INSERT.attributes` JOIN
/// `BlockRecord.ATTDEF` + constant `ATTDEF` + `ObjectType::Field`) and `doc.summary_info`.
#[allow(clippy::too_many_arguments)]
pub fn extract_protocol_title_block(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    text_style_fonts: &HashMap<String, (String, String)>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    sheet_bbox: Option<&BBoxDict>,
) -> Option<TitleBlockInfo> {
    let norm = crate::inspect_engine::norm_coord;

    struct CandidateBlock {
        attribute_bbox: [f64; 4],
        score: f64,
        bbox: [f64; 4],
        attribs: Vec<JoinedAttrib>,
    }

    let mut best_cand: Option<CandidateBlock> = None;

    for &e in ents {
        let Some(ins) = cad_kernel::as_insert(e) else {
            continue;
        };
        if !crate::entity_is_visible(e, layer_states) {
            continue;
        }
        let Some(br) = cad_kernel::resolve_insert_block(doc, ins) else {
            continue;
        };

        // Index ATTDEFs inside BlockRecord by Handle (primary) and uppercase tag (secondary)
        let mut attdef_by_handle: HashMap<Handle, &AttributeDefinition> = HashMap::new();
        let mut attdef_by_tag: HashMap<String, &AttributeDefinition> = HashMap::new();
        let mut const_attdefs: Vec<&AttributeDefinition> = Vec::new();
        for &bh in &br.entity_handles {
            if let Some(EntityType::AttributeDefinition(ad)) = doc.get_entity(bh) {
                if !ad.common.handle.is_null() {
                    attdef_by_handle.insert(ad.common.handle, ad);
                }
                let tk = ad.tag.trim().to_ascii_uppercase();
                if !tk.is_empty() {
                    attdef_by_tag.entry(tk).or_insert(ad);
                }
                if ad.flags.constant && !ad.flags.invisible {
                    const_attdefs.push(ad);
                }
            }
        }
        if ins.attributes.is_empty() && const_attdefs.is_empty() {
            continue;
        }

        let mut joined: Vec<JoinedAttrib> = Vec::new();
        let mut seen_tags_lower: HashSet<String> = HashSet::new();

        // 1. Relational join: INSERT.attributes JOIN BlockRecord.ATTDEF
        for att in &ins.attributes {
            let layer = cad_kernel::effective_child_layer(&att.common.layer, &ins.common.layer, 1);
            if att.flags.invisible || att.common.invisible
                || layer_states.get(&layer.to_ascii_lowercase()).is_some_and(|s| !s.visible) {
                continue;
            }
            let font =
                crate::inspect_engine::resolve_primary_style_font(text_style_fonts, &att.text_style);
            let mut val = decode_ctx
                .extract_attrib_text(doc, att, font)
                .trim()
                .to_string();
            let (field_code, field_val) =
                inspect_entity_field_code_and_val(doc, att.common.xdictionary_handle);
            if val.is_empty() {
                if let Some(fv) = field_val {
                    val = decode_ctx.strip_mtext(&fv, font).trim().to_string();
                }
            }
            let attdef = (!att.attdef_handle.is_null())
                .then(|| attdef_by_handle.get(&att.attdef_handle).copied())
                .flatten()
                .or_else(|| attdef_by_tag.get(&att.tag.trim().to_ascii_uppercase()).copied());
            let tag = if !att.tag.trim().is_empty() {
                att.tag.trim().to_string()
            } else {
                attdef.map(|a| a.tag.trim().to_string()).unwrap_or_default()
            };
            let prompt = attdef
                .map(|a| decode_ctx.decode_text(&a.prompt, font).trim().to_string())
                .unwrap_or_default();
            if val.is_empty() {
                if let Some(ad) = attdef {
                    let dv = decode_ctx
                        .extract_attdef_text(doc, ad, font, &ad.default_value)
                        .trim()
                        .to_string();
                    if !dv.is_empty() {
                        val = dv;
                    }
                }
            }
            if val.is_empty() {
                continue;
            }
            let (ox, oy) = crate::transform::ocs_to_wcs_2d(
                att.normal,
                att.insertion_point.x,
                att.insertion_point.y,
                att.insertion_point.z,
            );
            let xy = if do_rot { rot_xy(ox, oy, cos_a, sin_a) } else { (ox, oy) };
            let slot = classify_attrib_slot(&tag, &prompt, field_code.as_deref());
            seen_tags_lower.insert(tag.to_ascii_uppercase());
            joined.push(JoinedAttrib {
                tag,
                prompt,
                value: val,
                slot,
                xy,
                height: att.height.abs(),
            });
        }

        // 2. Include constant ATTDEFs defined in BlockRecord (transformed via Mat4::from_insert_cell)
        if !const_attdefs.is_empty() {
            let child_mat = Mat4::from_insert_cell(
                ins,
                cad_kernel::block_base_point(doc, &ins.block_name),
                0,
                0,
                None,
            );
            for ad in const_attdefs {
                let tag = ad.tag.trim().to_string();
                if seen_tags_lower.contains(&tag.to_ascii_uppercase()) {
                    continue;
                }
                let font = crate::inspect_engine::resolve_primary_style_font(
                    text_style_fonts,
                    &ad.text_style,
                );
                let val = decode_ctx
                    .extract_attdef_text(doc, ad, font, &ad.default_value)
                    .trim()
                    .to_string();
                if val.is_empty() {
                    continue;
                }
                let prompt = decode_ctx.decode_text(&ad.prompt, font)
                    .trim()
                    .to_string();
                let (wx, wy) = child_mat.apply_ocs_xy(
                    ad.normal,
                    ad.insertion_point.x,
                    ad.insertion_point.y,
                    ad.insertion_point.z,
                );
                let xy = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                let slot = classify_attrib_slot(&tag, &prompt, None);
                joined.push(JoinedAttrib {
                    tag,
                    prompt,
                    value: val,
                    slot,
                    xy,
                    height: (ad.height * ins.y_scale().abs().max(ins.x_scale().abs()).max(1e-6)).abs(),
                });
            }
        }

        // Attribute positions already include OCS and the layout's UCS rotation.
        if let Some(sheet) = sheet_bbox {
            let n = joined.len() as f64;
            let x = joined.iter().map(|a| a.xy.0).sum::<f64>() / n;
            let y = joined.iter().map(|a| a.xy.1).sum::<f64>() / n;
            if !(sheet.xmin <= x && x <= sheet.xmax && sheet.ymin <= y && y <= sheet.ymax) {
                continue;
            }
        }
        // Count distinct canonical title-block slots populated in this INSERT
        let ablated = tb_ablated();
        let mut distinct_slots: HashSet<u8> = HashSet::new();
        let mut has_title_or_no = false;
        for ja in &joined {
            let mut slot_eff = ja.slot;
            // Pure formal grammar BNF recognition (`1:N` scale, `YYYY-MM-DD` date) stays active
            // even under lexicon ablation (`MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`, `P1-F`, `ADV61-10`).
            if ablated && matches!(slot_eff, AttribSlot::Other) {
                if is_strict_ratio_scale_bnf(&ja.value) {
                    slot_eff = AttribSlot::Scale;
                } else if is_valid_date_bnf(&ja.value) {
                    slot_eff = AttribSlot::Date;
                }
            }
            let code = match slot_eff {
                AttribSlot::DrawingTitle => {
                    has_title_or_no = true;
                    1
                }
                AttribSlot::DrawingNo => {
                    has_title_or_no = true;
                    2
                }
                AttribSlot::Scale => 3,
                AttribSlot::Date => 4,
                AttribSlot::Project => 5,
                AttribSlot::Company => 6,
                AttribSlot::AuthorRole => 7,
                AttribSlot::Revision => 8,
                _ => 0,
            };
            if code != 0 {
                distinct_slots.insert(code);
            }
        }
        // Require >= 3 distinct title-block slots, or >= 2 when title/drawing_no is present.
        // Under lexicon ablation, allow structural attributed blocks (>= 2 attribs + BNF slot or perimeter/frame).
        if ablated {
            if joined.len() < 2 {
                continue;
            }
            let near_perim = sheet_bbox.is_none_or(|sb| {
                let cx = joined.iter().map(|j| j.xy.0).sum::<f64>() / (joined.len() as f64);
                let cy = joined.iter().map(|j| j.xy.1).sum::<f64>() / (joined.len() as f64);
                let in_center = cx > sb.xmin + sb.width * 0.28
                    && cx < sb.xmax - sb.width * 0.28
                    && cy > sb.ymin + sb.height * 0.28
                    && cy < sb.ymax - sb.height * 0.28;
                !in_center
            });
            if distinct_slots.is_empty() && !near_perim {
                continue;
            }
        } else if distinct_slots.len() < 2 || (!has_title_or_no && distinct_slots.len() < 3) {
            continue;
        }

        // Compute world bbox of this attributed block (from its attributes + block extents)
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for ja in &joined {
            x0 = x0.min(ja.xy.0);
            y0 = y0.min(ja.xy.1);
            x1 = x1.max(ja.xy.0);
            y1 = y1.max(ja.xy.1);
        }
        let attribute_bbox = [norm(x0), norm(y0), norm(x1), norm(y1)];
        let ins_area_ratio = if let Some(&(bx0, by0, bx1, by1)) = blk_bboxes.get(&ins.block_name) {
            let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
            let m = Mat4::from_insert_cell(ins, base_pt, 0, 0, None);
            let mut ix0 = f64::INFINITY;
            let mut iy0 = f64::INFINITY;
            let mut ix1 = f64::NEG_INFINITY;
            let mut iy1 = f64::NEG_INFINITY;
            for (lx, ly) in [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)] {
                let (wx, wy) = m.apply_xy(lx, ly);
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                ix0 = ix0.min(rx);
                iy0 = iy0.min(ry);
                ix1 = ix1.max(rx);
                iy1 = iy1.max(ry);
            }
            // Union transformed block extents into title-block bbox so left-aligned attributes
            // never yield a degenerate zero-width box (#4.6).
            if ix0.is_finite() && iy0.is_finite() && ix1.is_finite() && iy1.is_finite() {
                x0 = x0.min(ix0);
                y0 = y0.min(iy0);
                x1 = x1.max(ix1);
                y1 = y1.max(iy1);
            }
            if let Some(sb) = sheet_bbox {
                let sa = (sb.width * sb.height)
                    .max(cad_kernel::ScaleContext::area_zero_eps([sb.xmin, sb.ymin, sb.xmax, sb.ymax]));
                ((ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0) / sa).min(2.0)
            } else {
                0.0
            }
        } else {
            0.0
        };

        let score = (distinct_slots.len() as f64) * 2.0
            + (joined.len().min(20) as f64) * 0.15
            + ins_area_ratio * 3.0
            + if has_title_or_no { 1.5 } else { 0.0 };

        let bbox = [norm(x0), norm(y0), norm(x1), norm(y1)];
        if best_cand.as_ref().is_none_or(|b| score > b.score) {
            best_cand = Some(CandidateBlock {
                attribute_bbox,
                score,
                bbox,
                attribs: joined,
            });
        }
    }

    let cand = best_cand?;
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_cells: Vec<(String, String)> = Vec::new();
    let mut raw_rows: Vec<String> = Vec::new();
    let mut grid: Vec<Vec<String>> = Vec::new();
    let mut fields_rejected: Vec<RejectedTitleField> = Vec::new();

    let mut title_parts: Vec<(String, String)> = Vec::new();
    let mut drawing_no: Option<String> = None;
    let mut scale: Option<String> = None;
    let mut date: Option<String> = None;
    let mut project: Option<String> = None;
    let mut company: Option<String> = None;

    let ablated = tb_ablated();
    for ja in &cand.attribs {
        let key = if !ja.tag.is_empty() {
            ja.tag.clone()
        } else {
            ja.prompt.clone()
        };
        if !key.is_empty() {
            fields.entry(key.clone()).or_insert_with(|| ja.value.clone());
            raw_cells.push((key.clone(), ja.value.clone()));
            raw_rows.push(format!("{key}  |  {}", ja.value));
            grid.push(vec![key.clone(), ja.value.clone()]);
        }
        let eff_slot = if ablated && matches!(ja.slot, AttribSlot::Other) {
            if is_strict_ratio_scale_bnf(&ja.value) {
                AttribSlot::Scale
            } else if is_valid_date_bnf(&ja.value) {
                AttribSlot::Date
            } else {
                ja.slot
            }
        } else {
            ja.slot
        };
        match eff_slot {
            AttribSlot::DrawingTitle => {
                if let Some(reason) = tb_boilerplate_reason(&ja.value) {
                    fields_rejected.push(RejectedTitleField {
                        field: "drawing_title".to_string(),
                        value: ja.value.clone(),
                        reason,
                    });
                } else {
                    title_parts.push((ja.tag.to_ascii_uppercase(), ja.value.clone()));
                }
            }
            AttribSlot::DrawingNo => {
                if drawing_no.is_none() {
                    if let Some(reason) = crate::validate_title_drawing_no(
                        &ja.value,
                        crate::is_strict_calendar_date,
                        tb_boilerplate_reason,
                    ) {
                        fields_rejected.push(RejectedTitleField {
                            field: "drawing_no".to_string(),
                            value: ja.value.clone(),
                            reason,
                        });
                    } else {
                        drawing_no = Some(ja.value.clone());
                    }
                }
            }
            AttribSlot::Scale => {
                if scale.is_none() {
                    if let Some(reason) = validate_scale_bnf(&ja.value) {
                        fields_rejected.push(RejectedTitleField {
                            field: "scale".to_string(),
                            value: ja.value.clone(),
                            reason,
                        });
                    } else {
                        scale = Some(ja.value.clone());
                    }
                }
            }
            AttribSlot::Date => {
                if date.is_none() {
                    if is_valid_date_bnf(&ja.value) {
                        date = Some(ja.value.clone());
                    } else {
                        fields_rejected.push(RejectedTitleField {
                            field: "date".to_string(),
                            value: ja.value.clone(),
                            reason: "invalid_date_format",
                        });
                    }
                }
            }
            AttribSlot::Project => {
                if project.is_none() {
                    project = Some(ja.value.clone());
                }
            }
            AttribSlot::Company => {
                if company.is_none() {
                    company = Some(ja.value.clone());
                }
            }
            _ => {}
        }
    }

    // Order multi-line title attributes (e.g. SHEET_CONTENT1, SHEET_CONTENT2) deterministically
    title_parts.sort_by(|a, b| a.0.cmp(&b.0));
    let drawing_title = if !title_parts.is_empty() {
        let mut uniq: Vec<String> = Vec::new();
        for (_, v) in title_parts {
            let clean = v.split_whitespace().collect::<Vec<_>>().join(" ");
            if !clean.is_empty() && !uniq.iter().any(|u| u.eq_ignore_ascii_case(&clean)) {
                uniq.push(clean);
            }
        }
        (!uniq.is_empty()).then(|| uniq.join(" "))
    } else {
        None
    };

    // Document-level SummaryInfo (`DWGPROPS`) is exposed ONLY under `SUMMARY_*` fields and
    // as a low-priority candidate (never populating structured `drawing_title`/`project`, #4.9).
    let summary_title_cand = {
        let st = doc.summary_info.title.trim();
        if !st.is_empty() {
            fields
                .entry("SUMMARY_TITLE".to_string())
                .or_insert_with(|| st.to_string());
            (!tb_is_boilerplate(st)).then(|| TitleCandidate {
                text: st.to_string(),
                cell: [0, 0],
                score: 3.0,
                reasons: vec!["dwgprops_summary".to_string()],
            })
        } else {
            None
        }
    };
    if !doc.summary_info.subject.trim().is_empty() {
        fields
            .entry("SUMMARY_SUBJECT".to_string())
            .or_insert_with(|| doc.summary_info.subject.trim().to_string());
    }
    if !doc.summary_info.author.trim().is_empty() {
        fields
            .entry("SUMMARY_AUTHOR".to_string())
            .or_insert_with(|| doc.summary_info.author.trim().to_string());
    }
    if !doc.summary_info.revision_number.trim().is_empty() {
        fields
            .entry("SUMMARY_REVISION".to_string())
            .or_insert_with(|| doc.summary_info.revision_number.trim().to_string());
    }
    for (k, v) in &doc.summary_info.custom_properties {
        if !k.trim().is_empty() && !v.trim().is_empty() {
            fields
                .entry(k.trim().to_string())
                .or_insert_with(|| v.trim().to_string());
        }
    }

    let mut captured_non_title: HashSet<String> = HashSet::new();
    for (k, v) in &fields {
        if !tb_is_title_key(k) {
            let comp: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            if !comp.is_empty() {
                captured_non_title.insert(comp);
            }
        }
    }
    let attrib_cells: Vec<TitleBlockGridCell> = cand
        .attribs
        .iter()
        .enumerate()
        .filter(|(_, ja)| !ja.value.trim().is_empty())
        .map(|(i, ja)| TitleBlockGridCell {
            row: i,
            col: 0,
            rowspan: 1,
            colspan: 1,
            area_ratio: 0.0,
            max_height: ja.height.abs(),
            text: ja.value.clone(),
        })
        .collect();
    let drawing_title_candidate = drawing_title
        .as_ref()
        .map(|t| TitleCandidate {
            text: t.clone(),
            cell: [0, 0],
            score: 10.0,
            reasons: vec!["native_attrib_attdef_schema".to_string()],
        })
        .or(summary_title_cand)
        .or_else(|| {
            score_title_block_cells(&TitleBlockScoreInputs {
                grid: &grid,
                cells: &attrib_cells,
                n_rows: grid.len().max(1),
                n_cols: 1,
                tb_bbox: cand.bbox,
                texts: &[],
                captured_non_title: &captured_non_title,
                use_domain_exclusions: !ablated,
            })
        });

    crate::cad_trace!(
        "titleblock.anchor",
        "method" => "attrib_attdef_schema",
        "fields" => fields.len(),
        "has_title" => drawing_title.is_some(),
        "has_scale" => scale.is_some()
    );
    let author = if ablated {
        None
    } else {
        tb_lookup_slot(&fields, CanonicalTbSlot::Author)
    };

    Some(TitleBlockInfo {
        attribute_bbox: Some(cand.attribute_bbox),
        source: "attrib_attdef_schema",
        bbox: cand.bbox,
        company,
        project,
        drawing_title,
        drawing_title_candidate,
        drawing_no,
        scale,
        date,
        author,
        fields,
        fields_rejected,
        raw_rows,
        title_block_raw_cells: raw_cells,
        grid,
    })
}

/// Level 2: Extract a title block directly from a native `AcDbTable` (`EntityType::Table`)
/// located in the sheet's title-block corner region.
pub fn extract_native_table_title_block(
    native_tables: &[NativeTableItem],
    texts: &[TextItem],
    sheet_bbox: Option<&BBoxDict>,
) -> Option<TitleBlockInfo> {
    extract_native_table_title_block_with_aliases(native_tables, texts, sheet_bbox, None)
}

/// Variant of [`extract_native_table_title_block`] consulting an explicit [`TitleBlockAliasMap`].
pub fn extract_native_table_title_block_with_aliases(
    native_tables: &[NativeTableItem],
    texts: &[TextItem],
    sheet_bbox: Option<&BBoxDict>,
    aliases: Option<&TitleBlockAliasMap>,
) -> Option<TitleBlockInfo> {
    let bb = sheet_bbox?;
    let ablated = tb_ablated();
    let label_lookup = |s: &str| exact_tb_label_with_aliases(s, aliases);
    let grid_label_lookup = |s: &str| exact_grid_tb_label_with_aliases(s, aliases);
    let mut best: Option<(&NativeTableItem, usize)> = None;
    for nt in native_tables {
        if nt.grid.is_empty() {
            continue;
        }
        let structure = classify_grid_structure(&nt.grid, None, grid_label_lookup);
        if structure.is_pure_columnar_record_table {
            continue;
        }
        let cx = 0.5 * (nt.bbox[0] + nt.bbox[2]);
        let cy = 0.5 * (nt.bbox[1] + nt.bbox[3]);
        let covers_sheet = (nt.bbox[2] - nt.bbox[0]) >= bb.width * 0.70
            && (nt.bbox[3] - nt.bbox[1]) >= bb.height * 0.70;
        // 4-corner + perimeter strips (`P1-11`): exclude only strictly central interior tables
        let in_center_only = cx > bb.xmin + bb.width * 0.28
            && cx < bb.xmax - bb.width * 0.28
            && cy > bb.ymin + bb.height * 0.28
            && cy < bb.ymax - bb.height * 0.28;
        if !covers_sheet && in_center_only {
            continue;
        }
        let mut kw_hits = 0usize;
        let mut non_empty_cells = 0usize;
        let mut bnf_hits = 0usize;
        for row in &nt.grid {
            for cell in row {
                let ct = cell.trim();
                if !ct.is_empty() {
                    non_empty_cells += 1;
                    if label_lookup(ct).is_some() {
                        kw_hits += 1;
                    }
                    if is_strict_ratio_scale_bnf(ct) || is_valid_date_bnf(ct) {
                        bnf_hits += 1;
                    }
                }
            }
        }
        let is_br = cx >= bb.xmin + bb.width * 0.50 && cy <= bb.ymin + bb.height * 0.45;
        let score = if ablated {
            if bnf_hits >= 1 || covers_sheet {
                non_empty_cells + bnf_hits * 20 + if is_br { 15 } else { 0 }
            } else {
                0
            }
        } else if kw_hits >= 2 {
            kw_hits
        } else {
            0
        };
        if score > 0 && best.is_none_or(|(_, s)| score > s) {
            best = Some((nt, score));
        }
    }
    let (nt, _) = best?;
    let nt_structure = classify_grid_structure(&nt.grid, None, grid_label_lookup);
    let mut fields = BTreeMap::new();
    let mut raw_cells = Vec::new();
    let mut bnf_scale: Option<String> = None;
    let mut bnf_date: Option<String> = None;
    for r in 0..nt.grid.len() {
        if nt_structure.row_in_columnar_band(r) {
            continue;
        }
        let row = &nt.grid[r];
        for c in 0..row.len() {
            let cell = row[c].trim();
            if cell.is_empty() {
                continue;
            }
            if bnf_scale.is_none() && is_strict_ratio_scale_bnf(cell) {
                bnf_scale = Some(cell.to_string());
            }
            if bnf_date.is_none() && is_valid_date_bnf(cell) {
                bnf_date = Some(cell.to_string());
            }
            if let Some((kl, is_dt)) = label_lookup(cell) {
                // Right-adjacent cell in same row (reject known grid labels and single-row
                // stacked header pairs whose right cell heads a typed value below it).
                let mut matched = false;
                for nc in (c + 1)..row.len() {
                    let v = row[nc].trim();
                    if v.is_empty() {
                        continue;
                    }
                    if grid_label_lookup(v).is_some() {
                        break;
                    }
                    if is_stacked_grid_header_pair(&nt.grid, r, c, nc, grid_label_lookup) {
                        break;
                    }
                    if !is_dt || is_valid_date_bnf(v) {
                        fields.entry(kl.to_string()).or_insert_with(|| v.to_string());
                        raw_cells.push((kl.to_string(), v.to_string()));
                        matched = true;
                    }
                    break;
                }
                // Bottom-adjacent cell `(r + 1, c)` — skip if the row below belongs to a
                // multi-row columnar record band.
                if !matched
                    && r + 1 < nt.grid.len()
                    && c < nt.grid[r + 1].len()
                    && !nt_structure.row_in_columnar_band(r + 1)
                {
                    let v = nt.grid[r + 1][c].trim();
                    if !v.is_empty()
                        && grid_label_lookup(v).is_none()
                        && (!is_dt || is_valid_date_bnf(v))
                    {
                        fields.entry(kl.to_string()).or_insert_with(|| v.to_string());
                        raw_cells.push((kl.to_string(), v.to_string()));
                    }
                }
            } else if let Some((k_part, v_part)) = cell.split_once([':', '：', ';', '；']) {
                let vp = v_part.trim();
                if !vp.is_empty() {
                    if let Some((kl, is_dt)) = label_lookup(k_part) {
                        if !is_dt || is_valid_date_bnf(vp) {
                            fields.entry(kl.to_string()).or_insert_with(|| vp.to_string());
                            raw_cells.push((kl.to_string(), vp.to_string()));
                        }
                    }
                }
            }
        }
    }
    if ablated {
        if let Some(sc) = bnf_scale {
            fields.entry("SCALE".to_string()).or_insert(sc);
        }
        if let Some(dt) = bnf_date {
            fields.entry("DATE".to_string()).or_insert(dt);
        }
    } else if fields.is_empty() {
        return None;
    }
    let mut captured_non_title: HashSet<String> = HashSet::new();
    for (k, v) in &fields {
        if !tb_is_title_key(k) {
            let comp: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            if !comp.is_empty() {
                captured_non_title.insert(comp);
            }
        }
    }
    let nt_candidate = crate::score_title_block_candidate_unified(
        &nt.grid,
        None,
        None,
        nt.bbox,
        texts,
        &captured_non_title,
        !ablated,
    );
    crate::cad_trace!(
        "titleblock.anchor",
        "method" => "native_table",
        "fields" => fields.len()
    );
    build_tb_from_fields(
        "native_table",
        nt.bbox,
        fields,
        raw_cells,
        nt.rows.clone(),
        nt.grid.clone(),
        nt_candidate,
    )
}

// ===========================================================================
// 5. Level 3: PSLG Planar Arrangement 2-Cell Face Topology + Directed Adjacency
// ===========================================================================

/// Delegate canonical title-block label classification via an explicit [`TitleBlockAliasMap`]
/// first, then the registered domain hook, keeping the core kernel strictly zero-lexicon.
pub fn exact_tb_label_with_aliases(
    raw: &str,
    aliases: Option<&TitleBlockAliasMap>,
) -> Option<(&'static str, bool)> {
    if let Some(hit) = aliases.and_then(|m| m.match_raw(raw)) {
        crate::rule_telemetry::record_hit("titleblock.custom_rulepack_alias");
        return Some(hit);
    }
    tb_hooks().and_then(|h| (h.match_canonical_label)(raw))
}

/// Delegate canonical title-block label classification via the registered domain hook,
/// keeping the core kernel strictly zero-lexicon.
pub(crate) fn exact_tb_label(raw: &str) -> Option<(&'static str, bool)> {
    exact_tb_label_with_aliases(raw, None)
}

/// Used only after a linework title block wins selection. Native tables and
/// candidate scoring must not treat revision-history headings as extra hits.
pub(crate) fn exact_grid_tb_label_with_aliases(
    raw: &str,
    aliases: Option<&TitleBlockAliasMap>,
) -> Option<(&'static str, bool)> {
    if let Some(hit) = aliases.and_then(|m| m.match_raw(raw)) {
        crate::rule_telemetry::record_hit("titleblock.custom_rulepack_alias");
        return Some(hit);
    }
    registered_tb_hooks().and_then(|(_, lookup)| lookup(raw))
}

/// Used only after a linework title block wins selection. Native tables and
/// candidate scoring must not treat revision-history headings as extra hits.
pub(crate) fn exact_grid_tb_label(raw: &str) -> Option<(&'static str, bool)> {
    exact_grid_tb_label_with_aliases(raw, None)
}

/// Purely geometric/structural predicate for an unlisted short label cell (enables
/// lexicon-free topological key->value pairing for any custom label such as `施工单位`,
/// `监理单位`, `审定人`, or foreign-language fields).
fn looks_like_topological_label_cell(
    raw: &str,
    label_bbox: [f64; 4],
    val_bbox: [f64; 4],
) -> Option<String> {
    let clean = raw
        .trim()
        .trim_end_matches([':', '：', ';', '；', '.'])
        .trim();
    let char_cnt = clean.chars().filter(|c| !c.is_whitespace()).count();
    if !(2..=12).contains(&char_cnt) {
        return None;
    }
    if parse_scale_bnf(clean).is_some()
        || is_valid_date_bnf(clean)
        || clean.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '/' | ':'))
    {
        return None;
    }
    let raw_lw = (label_bbox[2] - label_bbox[0]).abs();
    let raw_vw = (val_bbox[2] - val_bbox[0]).abs();
    let w_eps = cad_kernel::ScaleContext::relative_span_eps(raw_lw.max(raw_vw), 1e-6)
        .max(f64::MIN_POSITIVE);
    let lw = raw_lw.max(w_eps);
    let vw = raw_vw.max(w_eps);
    // Label column is typically narrower than (or comparable to) its adjacent value column.
    if lw <= vw * 1.15 {
        Some(clean.to_string())
    } else {
        None
    }
}

/// Coarse syntactic token class for 2D table-structure classification.
/// Language-agnostic and free of character-length or CJK-vs-ASCII magic thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellValueKind {
    Empty,
    /// Trailing-delimiter prompt (`Client:`, `设计单位：`) or recognized canonical/grid label.
    Label,
    /// Typed data token: scale ratio, date, single-character mark (`A`, `1`),
    /// or token carrying an ASCII digit (`水施-01`, `A2+1/2`, `120`, `DN50`).
    StructuredData,
    /// Plain non-numeric text (column header, description, company name, or custom unlisted label).
    PlainText,
}

fn classify_cell_value_kind<F>(raw: &str, lookup: F) -> CellValueKind
where
    F: Fn(&str) -> Option<(&'static str, bool)> + Copy,
{
    let t = raw.trim();
    if t.is_empty() {
        return CellValueKind::Empty;
    }
    if is_label_or_kv(t, lookup) {
        return CellValueKind::Label;
    }
    let clean = t.trim_end_matches([':', '：', ';', '；', '.']).trim();
    let non_ws_cnt = clean.chars().filter(|c| !c.is_whitespace()).count();
    if non_ws_cnt <= 1
        || parse_scale_bnf(clean).is_some()
        || is_valid_date_bnf(clean)
        || clean.chars().any(|c| c.is_ascii_digit())
    {
        CellValueKind::StructuredData
    } else {
        CellValueKind::PlainText
    }
}

/// Normalized cell descriptor for pure-structural 2D table layout classification.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StructuralRowCell<'a> {
    pub text: &'a str,
    pub x_span: Option<[f64; 2]>,
    pub y_span: Option<[f64; 2]>,
    pub merged: bool,
}

/// Pure-structural 2D layout classification of a table or PSLG face complex.
/// Distinguishes homogeneous multi-row columnar record tables/bands (drawing index,
/// equipment schedule, BOM, revision history) from heterogeneous key-value title-block forms.
#[derive(Debug, Clone)]
pub(crate) struct TableStructureProfile {
    pub columnar_header_rows: Vec<bool>,
    pub columnar_body_rows: Vec<bool>,
    pub is_pure_columnar_record_table: bool,
}

impl TableStructureProfile {
    #[inline]
    pub(crate) fn row_in_columnar_band(&self, r: usize) -> bool {
        self.columnar_header_rows.get(r).copied().unwrap_or(false)
            || self.columnar_body_rows.get(r).copied().unwrap_or(false)
    }
}

fn rows_share_column_partition(
    header: &[StructuralRowCell<'_>],
    candidate: &[StructuralRowCell<'_>],
    prev_row: &[StructuralRowCell<'_>],
    x_tol: f64,
    y_tol: f64,
) -> bool {
    if header.len() != candidate.len() || header.len() < 2 {
        return false;
    }
    if candidate.iter().any(|c| c.merged) {
        return false;
    }
    if let (Some(prev_y), Some(cur_y)) = (
        prev_row.first().and_then(|c| c.y_span),
        candidate.first().and_then(|c| c.y_span),
    ) {
        // Consecutive rows in a columnar band must touch vertically (prev_y0 ~= cur_y1).
        if (prev_y[0] - cur_y[1]).abs() > y_tol {
            return false;
        }
    }
    for (hc, bc) in header.iter().zip(candidate.iter()) {
        if let (Some(hx), Some(bx)) = (hc.x_span, bc.x_span) {
            if (hx[0] - bx[0]).abs() > x_tol || (hx[1] - bx[1]).abs() > x_tol {
                return false;
            }
        }
    }
    true
}

/// Classify every row of a 2D table / PSLG face complex into columnar record bands vs. form rows.
///
/// A row `r` is classified as a columnar record header over `k >= 2` consecutive aligned body rows
/// directly beneath it when:
/// 1. Row `r` has `>= 2` non-empty cells, no merged spans, and zero `StructuredData` cells.
/// 2. At least `2` consecutive aligned rows directly below `r` each have `>= 2` non-empty cells
///    and zero `Label` cells (so stacked KV forms never trigger).
/// 3. At least one column `c` shows Header-to-Body typed data contrast: `(r, c)` is non-empty text
///    while `>= 2` body rows in column `c` hold `StructuredData`.
/// 4. Even-column `[Key | Value | Key | Value]` safeguard: when `cols` is even and EVERY
///    contrasting column is an odd index (`1, 3, ...`), require that Row `r` contains an adjacent
///    `(2j, 2j+1)` pair where both cells are `Label` cells (e.g. `图名 | 图号`), preventing
///    unlisted or ablated 2-/4-column KV forms from being misclassified as record tables.
pub(crate) fn classify_table_structure<F>(
    rows: &[Vec<StructuralRowCell<'_>>],
    x_tol: f64,
    y_tol: f64,
    lookup: F,
) -> TableStructureProfile
where
    F: Fn(&str) -> Option<(&'static str, bool)> + Copy,
{
    let n_rows = rows.len();
    let mut columnar_header_rows = vec![false; n_rows];
    let mut columnar_body_rows = vec![false; n_rows];
    if n_rows < 3 {
        return TableStructureProfile {
            columnar_header_rows,
            columnar_body_rows,
            is_pure_columnar_record_table: false,
        };
    }

    let kinds: Vec<Vec<CellValueKind>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|c| classify_cell_value_kind(c.text, lookup))
                .collect()
        })
        .collect();

    let mut r = 0usize;
    while r + 2 < n_rows {
        let hrow = &rows[r];
        let hkinds = &kinds[r];
        let ncols = hrow.len();
        let h_non_empty = hkinds.iter().filter(|&&k| k != CellValueKind::Empty).count();
        let h_has_structured = hkinds.iter().any(|&k| k == CellValueKind::StructuredData);
        let h_has_merge = hrow.iter().any(|c| c.merged);

        if ncols >= 2 && h_non_empty >= 2 && !h_has_structured && !h_has_merge {
            let mut body_end = r + 1;
            let mut body_rows: Vec<usize> = Vec::new();
            while body_end < n_rows {
                let prev_idx = if body_end == r + 1 { r } else { body_end - 1 };
                if !rows_share_column_partition(hrow, &rows[body_end], &rows[prev_idx], x_tol, y_tol)
                {
                    break;
                }
                let bkinds = &kinds[body_end];
                let b_non_empty = bkinds.iter().filter(|&&k| k != CellValueKind::Empty).count();
                if b_non_empty == 0 {
                    // Empty trailing grid row inside the same band does not start a new form.
                    body_end += 1;
                    continue;
                }
                if b_non_empty < 2 || bkinds.iter().any(|&k| k == CellValueKind::Label) {
                    break;
                }
                body_rows.push(body_end);
                body_end += 1;
            }

            if body_rows.len() >= 2 {
                let mut contrasting_cols: Vec<usize> = Vec::new();
                for c in 0..ncols {
                    if hkinds[c] == CellValueKind::Empty {
                        continue;
                    }
                    let structured_cnt = body_rows
                        .iter()
                        .filter(|&&br| kinds[br][c] == CellValueKind::StructuredData)
                        .count();
                    if structured_cnt >= 2 {
                        contrasting_cols.push(c);
                    }
                }

                let is_columnar = if contrasting_cols.is_empty() {
                    false
                } else if ncols % 2 == 1 || contrasting_cols.iter().any(|&c| c % 2 == 0) {
                    true
                } else {
                    // Even column count where only odd columns hold typed data: distinguish
                    // `[Key | Value]` forms from `[Label | Label]` headers like `图名 | 图号`.
                    (0..(ncols / 2)).any(|pair| {
                        hkinds[pair * 2] == CellValueKind::Label
                            && hkinds[pair * 2 + 1] == CellValueKind::Label
                    })
                };

                if is_columnar {
                    columnar_header_rows[r] = true;
                    for &br in &body_rows {
                        columnar_body_rows[br] = true;
                    }
                    r = body_end;
                    continue;
                }
            }
        }
        r += 1;
    }

    let first_non_empty = kinds
        .iter()
        .position(|rk| rk.iter().any(|&k| k != CellValueKind::Empty));
    let is_pure_columnar_record_table = first_non_empty.is_some_and(|first_r| {
        columnar_header_rows[first_r]
            && kinds.iter().enumerate().all(|(idx, rk)| {
                let empty = rk.iter().all(|&k| k == CellValueKind::Empty);
                empty || columnar_header_rows[idx] || columnar_body_rows[idx]
            })
    });

    TableStructureProfile {
        columnar_header_rows,
        columnar_body_rows,
        is_pure_columnar_record_table,
    }
}

/// Grid/NativeTable adapter for `classify_table_structure`.
/// When `cells` metadata is supplied, rows carrying merged cells (`rowspan > 1 || colspan > 1`)
/// are explicitly marked so heterogeneous title blocks never look like uniform columnar lists.
pub(crate) fn classify_grid_structure<F>(
    grid: &[Vec<String>],
    cells: Option<&[crate::GridCellItem]>,
    lookup: F,
) -> TableStructureProfile
where
    F: Fn(&str) -> Option<(&'static str, bool)> + Copy,
{
    let mut merged_rows: HashSet<usize> = HashSet::new();
    if let Some(cell_items) = cells {
        for cm in cell_items {
            if cm.rowspan > 1 || cm.colspan > 1 {
                for rr in cm.r0..(cm.r0 + cm.rowspan.max(1)) {
                    merged_rows.insert(rr);
                }
            }
        }
    }
    let rows: Vec<Vec<StructuralRowCell<'_>>> = grid
        .iter()
        .enumerate()
        .map(|(r, row)| {
            let row_merged = merged_rows.contains(&r);
            row.iter()
                .map(|cell| StructuralRowCell {
                    text: cell.as_str(),
                    x_span: None,
                    y_span: None,
                    merged: row_merged,
                })
                .collect()
        })
        .collect();
    classify_table_structure(&rows, 0.0, 0.0, lookup)
}

/// Pure-structural single-row stacked-header check for a 2-row form (`DRAWING TITLE | SHEET SIZE`
/// directly above `Ground Floor Plan | A2`): true when `(r, nc)` is plain text (not typed data)
/// sitting directly above a typed `StructuredData` cell in the same aligned column while `(r+1, c)`
/// holds a distinct non-label value and row `r+1` has no label cells.
pub(crate) fn is_stacked_row_header_pair<F>(
    rows: &[Vec<StructuralRowCell<'_>>],
    r: usize,
    c: usize,
    nc: usize,
    x_tol: f64,
    y_tol: f64,
    lookup: F,
) -> bool
where
    F: Fn(&str) -> Option<(&'static str, bool)> + Copy,
{
    if r + 1 >= rows.len() || c >= rows[r].len() || nc >= rows[r].len() {
        return false;
    }
    if !rows_share_column_partition(&rows[r], &rows[r + 1], &rows[r], x_tol, y_tol) {
        return false;
    }
    let right_kind = classify_cell_value_kind(rows[r][nc].text, lookup);
    if right_kind == CellValueKind::StructuredData || right_kind == CellValueKind::Empty {
        return false;
    }
    // Row below must be a pure value row (no canonical labels) with distinct aligned cells,
    // and the column under `nc` must hold a typed data value (e.g. `A2`, `1:100`, `2026-01-01`).
    if rows[r + 1]
        .iter()
        .any(|cell| classify_cell_value_kind(cell.text, lookup) == CellValueKind::Label)
    {
        return false;
    }
    let below_c = classify_cell_value_kind(rows[r + 1][c].text, lookup);
    let below_nc = classify_cell_value_kind(rows[r + 1][nc].text, lookup);
    below_c != CellValueKind::Empty
        && below_nc == CellValueKind::StructuredData
        && rows[r + 1][c].text.trim() != rows[r + 1][nc].text.trim()
}

pub(crate) fn is_stacked_grid_header_pair<F>(
    grid: &[Vec<String>],
    r: usize,
    c: usize,
    nc: usize,
    lookup: F,
) -> bool
where
    F: Fn(&str) -> Option<(&'static str, bool)> + Copy,
{
    let rows: Vec<Vec<StructuralRowCell<'_>>> = grid
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| StructuralRowCell {
                    text: cell.as_str(),
                    x_span: None,
                    y_span: None,
                    merged: false,
                })
                .collect()
        })
        .collect();
    is_stacked_row_header_pair(&rows, r, c, nc, 0.0, 0.0, lookup)
}

fn is_label_or_kv<F>(raw: &str, lookup: F) -> bool
where
    F: Fn(&str) -> Option<(&'static str, bool)> + Copy,
{
    let trimmed = raw.trim();
    // Structural form-prompt marker (language-agnostic): a cell ending in a trailing colon
    // (e.g. "Client:", "Company (Logo):", "Drawing Title:", "施工单位：") is an empty field
    // prompt/label, never a field value or a drawing title candidate.
    if trimmed.ends_with(':') || trimmed.ends_with('：') {
        return true;
    }
    if lookup(trimmed).is_some() {
        return true;
    }
    if let Some((lhs, _)) = trimmed.split_once([':', '：', ';', '；']) {
        if lookup(lhs).is_some() {
            return true;
        }
    }
    false
}

// Single-source-of-truth point-in-polygon lives in `crate::scene_ir::point_in_polygon`.
use crate::scene_ir::point_in_polygon;

/// Bundled inputs for [`extract_pslg_title_block_with_aliases`].
pub(crate) struct PslgTitleBlockInput<'a> {
    pub doc: &'a CadDocument,
    pub ents: &'a [&'a EntityType],
    pub layer_states: &'a HashMap<String, LayerState>,
    pub texts: &'a [TextItem],
    pub do_rot: bool,
    pub cos_a: f64,
    pub sin_a: f64,
    pub sheet_bbox: Option<&'a BBoxDict>,
}

/// Level 3 fallback: construct exact PSLG planar arrangement 2-cells from raw linework in the
/// title-block zone, assign texts by Point-in-Polygon, and extract label-value pairs over
/// directed right/bottom adjacent faces and stacked top-label -> bottom-value cells.
#[allow(clippy::too_many_arguments)]
pub fn extract_pslg_title_block(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    sheet_bbox: Option<&BBoxDict>,
    pslg_budget_capped: &mut bool,
) -> Option<TitleBlockInfo> {
    extract_pslg_title_block_with_aliases(
        &PslgTitleBlockInput {
            doc,
            ents,
            layer_states,
            texts,
            do_rot,
            cos_a,
            sin_a,
            sheet_bbox,
        },
        None,
        pslg_budget_capped,
    )
}

pub(crate) fn extract_pslg_title_block_with_aliases(
    input: &PslgTitleBlockInput<'_>,
    aliases: Option<&TitleBlockAliasMap>,
    pslg_budget_capped: &mut bool,
) -> Option<TitleBlockInfo> {
    let PslgTitleBlockInput {
        doc,
        ents,
        layer_states,
        texts,
        do_rot,
        cos_a,
        sin_a,
        sheet_bbox,
    } = *input;
    let label_lookup = |s: &str| exact_tb_label_with_aliases(s, aliases);
    let grid_label_lookup = |s: &str| exact_grid_tb_label_with_aliases(s, aliases);
    let bb = sheet_bbox?;
    let dim_floor = f64::MIN_POSITIVE * 1e16;
    if bb.width <= dim_floor || bb.height <= dim_floor || texts.len() < 3 {
        return None;
    }

    // Collect orthogonal straight segments in the active coordinate frame via `NormalizedScene`
    // (`entity_rtree` query over current frame `bb`), with a `SceneWalker` fallback for detached
    // synthetic entity slices not registered in `doc`.
    // 4-corner + perimeter-strip PSLG search (`V6-18a`, `P0-2`, `P1-G`):
    //   1. Strictly orthogonal segments only (<= 2 deg from sheet axes) — eliminates oblique terrain/hatching.
    //   2. Clip strictly to current frame `bb` (with 2% pad) so sibling frames on multi-frame mosaics
    //      never exhaust the 12,000 `grid_segs` budget, and exclude the central 50% x 50% drawing area.
    //   3. Text-anchored R*-tree pre-filtering + connected-component clustering + purely deterministic
    //      step/split budgets (ZERO wall-clock `Instant::now()` cutoffs).
    let sheet_max = bb.width.max(bb.height);
    let outer_pad = sheet_max * 0.02;
    let outer_x0 = bb.xmin - outer_pad;
    let outer_x1 = bb.xmax + outer_pad;
    let outer_y0 = bb.ymin - outer_pad;
    let outer_y1 = bb.ymax + outer_pad;
    let inner_x0 = bb.xmin + bb.width * 0.25;
    let inner_x1 = bb.xmax - bb.width * 0.25;
    let inner_y0 = bb.ymin + bb.height * 0.25;
    let inner_y1 = bb.ymax - bb.height * 0.25;

    let init_sctx = cad_kernel::ScaleContext::from_span_and_text_h(bb.width, bb.height, 0.0);
    let init_eps = init_sctx.geom_eps();
    let mut perim_text_pts: Vec<GeomWithData<[f64; 2], usize>> = Vec::new();
    let mut text_heights: Vec<f64> = Vec::new();
    for (ti, t) in texts.iter().enumerate() {
        if t.text.trim().is_empty() || t.etype == "ACAD_TABLE_CELL" {
            continue;
        }
        if t.cx < outer_x0 || t.cx > outer_x1 || t.cy < outer_y0 || t.cy > outer_y1 {
            continue;
        }
        if t.height.is_finite() && t.height.abs() > init_eps {
            text_heights.push(t.height.abs());
        }
        let in_center =
            t.cx > inner_x0 && t.cx < inner_x1 && t.cy > inner_y0 && t.cy < inner_y1;
        if !in_center {
            perim_text_pts.push(GeomWithData::new([t.cx, t.cy], ti));
        }
    }
    if perim_text_pts.len() < 2 {
        return None;
    }
    text_heights.sort_by(|a, b| a.total_cmp(b));
    let med_th = if text_heights.is_empty() {
        (bb.width.min(bb.height) * 0.01).max(init_eps)
    } else {
        text_heights[text_heights.len() / 2]
    };
    let sctx = cad_kernel::ScaleContext::from_span_and_text_h(bb.width, bb.height, med_th);
    let geom_eps = sctx.geom_eps();
    let col_tol = sctx.collinear_tol();
    let text_tree = RTree::bulk_load(perim_text_pts);
    let border_eps = (sheet_max * 0.015).max(med_th * 0.5);

    struct PslgSegCollector {
        grid_segs: Vec<((f64, f64), (f64, f64))>,
        border_segs: Vec<((f64, f64), (f64, f64))>,
        grid_segs_capped: bool,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        geom_eps: f64,
        outer_x0: f64,
        outer_x1: f64,
        outer_y0: f64,
        outer_y1: f64,
        inner_x0: f64,
        inner_x1: f64,
        inner_y0: f64,
        inner_y1: f64,
        bb_w: f64,
        bb_h: f64,
    }
    impl PslgSegCollector {
        #[inline]
        fn xf(&self, x: f64, y: f64) -> (f64, f64) {
            if self.do_rot {
                rot_xy(x, y, self.cos_a, self.sin_a)
            } else {
                (x, y)
            }
        }

        fn push_seg(&mut self, a: (f64, f64), b: (f64, f64)) {
            let p0 = self.xf(a.0, a.1);
            let p1 = self.xf(b.0, b.1);
            if !p0.0.is_finite() || !p0.1.is_finite() || !p1.0.is_finite() || !p1.1.is_finite() {
                return;
            }
            let dx = (p1.0 - p0.0).abs();
            let dy = (p1.1 - p0.1).abs();
            let len = dx.hypot(dy);
            if len <= self.geom_eps {
                return;
            }
            // Strictly orthogonal filter: within 2 deg (sin(2 deg) ~= 0.0349) of horizontal or vertical.
            if dx > len * 0.035 && dy > len * 0.035 {
                return;
            }
            let s_x0 = p0.0.min(p1.0);
            let s_x1 = p0.0.max(p1.0);
            let s_y0 = p0.1.min(p1.1);
            let s_y1 = p0.1.max(p1.1);
            // Clip segments completely outside the current frame bbox (+2% pad) so sibling frames on
            // multi-frame sheets never exhaust the local PSLG segment budget.
            if s_x1 < self.outer_x0
                || s_x0 > self.outer_x1
                || s_y1 < self.outer_y0
                || s_y0 > self.outer_y1
            {
                return;
            }
            let strictly_center = s_x0 > self.inner_x0
                && s_x1 < self.inner_x1
                && s_y0 > self.inner_y0
                && s_y1 < self.inner_y1;
            if strictly_center {
                return;
            }
            // Classify ANY full-span orthogonal line (>70% sheet width or height) as a border candidate
            // so inner neatline borders (e.g. 10mm margin inside A3) don't merge into the title-block
            // cluster and trigger the 65%x65% full-frame rejection (#4.15).
            let on_outer_h = dy <= len * 0.035 && len > self.bb_w * 0.70;
            let on_outer_v = dx <= len * 0.035 && len > self.bb_h * 0.70;
            if on_outer_h || on_outer_v {
                if self.border_segs.len() < 128 {
                    self.border_segs.push((p0, p1));
                }
                return;
            }
            // Filter by text after clustering so wide cells keep their outer edges.
            if self.grid_segs.len() < 12_000 {
                self.grid_segs.push((p0, p1));
            } else {
                self.grid_segs_capped = true;
            }
        }
    }
    impl<'a> cad_kernel::expander::SceneSink<'a> for PslgSegCollector {
        fn on_entity(
            &mut self,
            visit: &cad_kernel::expander::EntityVisit<'a, '_>,
        ) -> cad_kernel::WalkControl {
            crate::dimensions_scale::emit_entity_straight_segs(
                visit.entity,
                &visit.world_mat,
                1e-3,
                None,
                |a, b| self.push_seg(a, b),
            );
            cad_kernel::WalkControl::Continue
        }
    }

    let mut collector = PslgSegCollector {
        grid_segs: Vec::new(),
        border_segs: Vec::new(),
        grid_segs_capped: false,
        do_rot,
        cos_a,
        sin_a,
        geom_eps,
        outer_x0,
        outer_x1,
        outer_y0,
        outer_y1,
        inner_x0,
        inner_x1,
        inner_y0,
        inner_y1,
        bb_w: bb.width,
        bb_h: bb.height,
    };

    let scene_opt = crate::dimensions_scale::infer_layout_name_for_ents(doc, ents).and_then(
        |layout_name| {
            crate::scene_ir::build_normalized_scene_with_opts(doc, None, &layout_name, false, &[])
                .ok()
        },
    );

    let dag_truncated = if let Some(scene) = scene_opt {
        let scene_query_env = if do_rot {
            let corners = [
                rot_xy(outer_x0, outer_y0, cos_a, -sin_a),
                rot_xy(outer_x1, outer_y0, cos_a, -sin_a),
                rot_xy(outer_x1, outer_y1, cos_a, -sin_a),
                rot_xy(outer_x0, outer_y1, cos_a, -sin_a),
            ];
            let mut qx0 = f64::INFINITY;
            let mut qy0 = f64::INFINITY;
            let mut qx1 = f64::NEG_INFINITY;
            let mut qy1 = f64::NEG_INFINITY;
            for (cx, cy) in corners {
                qx0 = qx0.min(cx);
                qy0 = qy0.min(cy);
                qx1 = qx1.max(cx);
                qy1 = qy1.max(cy);
            }
            AABB::from_corners([qx0, qy0], [qx1, qy1])
        } else {
            AABB::from_corners([outer_x0, outer_y0], [outer_x1, outer_y1])
        };
        let mut hit_idxs: Vec<usize> = scene
            .entity_rtree
            .locate_in_envelope_intersecting(scene_query_env)
            .map(|h| h.data)
            .collect();
        hit_idxs.sort_unstable();
        hit_idxs.dedup();
        for idx in hit_idxs {
            let ent = &scene.entities[idx];
            crate::dimensions_scale::for_each_scene_straight_seg(ent, None, |a, b| {
                collector.push_seg((a[0], a[1]), (b[0], b[1]));
            });
        }
        scene.truncated
    } else {
        // Pre-filter top-level entities strictly outside the current frame or strictly inside the
        // sheet center band so sibling frames and dense interior linework cannot exhaust the
        // entity budget before perimeter title-block geometry (detached synthetic `ents` fallback).
        let xf = |x: f64, y: f64| -> (f64, f64) {
            if do_rot {
                rot_xy(x, y, cos_a, sin_a)
            } else {
                (x, y)
            }
        };
        let perim_ents: Vec<&EntityType> = ents
            .iter()
            .copied()
            .filter(|e| match e {
                EntityType::Line(ln) => {
                    let p0 = xf(ln.start.x, ln.start.y);
                    let p1 = xf(ln.end.x, ln.end.y);
                    let s_x0 = p0.0.min(p1.0);
                    let s_x1 = p0.0.max(p1.0);
                    let s_y0 = p0.1.min(p1.1);
                    let s_y1 = p0.1.max(p1.1);
                    let outside_frame =
                        s_x1 < outer_x0 || s_x0 > outer_x1 || s_y1 < outer_y0 || s_y0 > outer_y1;
                    let strictly_center =
                        s_x0 > inner_x0 && s_x1 < inner_x1 && s_y0 > inner_y0 && s_y1 < inner_y1;
                    !outside_frame && !strictly_center
                }
                EntityType::LwPolyline(lp) => {
                    if lp.vertices.is_empty() {
                        false
                    } else {
                        let (mut x0, mut y0, mut x1, mut y1) = (
                            f64::INFINITY,
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::NEG_INFINITY,
                        );
                        for v in &lp.vertices {
                            let w = Mat4::IDENTITY.apply_ocs_xy(
                                lp.normal,
                                v.location.x,
                                v.location.y,
                                lp.elevation,
                            );
                            let p = xf(w.0, w.1);
                            x0 = x0.min(p.0);
                            y0 = y0.min(p.1);
                            x1 = x1.max(p.0);
                            y1 = y1.max(p.1);
                        }
                        let outside_frame =
                            x1 < outer_x0 || x0 > outer_x1 || y1 < outer_y0 || y0 > outer_y1;
                        let strictly_center =
                            x0 > inner_x0 && x1 < inner_x1 && y0 > inner_y0 && y1 < inner_y1;
                        !outside_frame && !strictly_center
                    }
                }
                EntityType::Polyline2D(p2) => {
                    if p2.vertices.is_empty() {
                        false
                    } else {
                        let (mut x0, mut y0, mut x1, mut y1) = (
                            f64::INFINITY,
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::NEG_INFINITY,
                        );
                        for v in &p2.vertices {
                            let w = Mat4::IDENTITY.apply_ocs_xy(
                                p2.normal,
                                v.location.x,
                                v.location.y,
                                p2.elevation,
                            );
                            let p = xf(w.0, w.1);
                            x0 = x0.min(p.0);
                            y0 = y0.min(p.1);
                            x1 = x1.max(p.0);
                            y1 = y1.max(p.1);
                        }
                        let outside_frame =
                            x1 < outer_x0 || x0 > outer_x1 || y1 < outer_y0 || y0 > outer_y1;
                        let strictly_center =
                            x0 > inner_x0 && x1 < inner_x1 && y0 > inner_y0 && y1 < inner_y1;
                        !outside_frame && !strictly_center
                    }
                }
                other => cad_kernel::is_insert(other),
            })
            .collect();
        let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
            max_depth: 6,
            max_entities: 40_000,
            track_paths: false,
            emit_attribs_on_skip_children: false,
            ..Default::default()
        });
        let mut hooks = cad_kernel::expander::DefaultWalkHooks;
        let outcome = walker.walk_entities(
            doc,
            Handle::NULL,
            &perim_ents,
            layer_states,
            Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut collector,
        );
        outcome.truncated
    };
    let grid_segs = collector.grid_segs;
    let border_segs = collector.border_segs;
    let grid_segs_capped = collector.grid_segs_capped;
    if dag_truncated || grid_segs_capped {
        *pslg_budget_capped = true;
    }

    if grid_segs.len() < 2 {
        return None;
    }

    let snap_tol = (sheet_max * 5e-4).min(med_th * 0.4).max(sheet_max * 1e-10);
    let join_tol = (snap_tol * 4.0).max(med_th * 0.4);

    // Partition `grid_segs` into spatial connected components via R*-tree + Union-Find so dense
    // drawing sub-grids never pollute title-block corner extraction.
    let ng = grid_segs.len();
    let seg_rects: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = grid_segs
        .iter()
        .enumerate()
        .map(|(i, &(a, b))| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [a.0.min(b.0), a.1.min(b.1)],
                    [a.0.max(b.0), a.1.max(b.1)],
                ),
                i,
            )
        })
        .collect();
    let seg_tree = RTree::bulk_load(seg_rects);
    const MAX_CLUSTER_SEGS: usize = 1_200;
    let mut sets = crate::components::UnionFind::new(ng);
    let mut comp_size: Vec<usize> = vec![1; ng];
    for (i, &(a, b)) in grid_segs.iter().enumerate() {
        let mut ri = sets.find_mut(i);
        // Any component already exceeding MAX_CLUSTER_SEGS will be discarded below; skip its
        // R-Tree scan immediately. Because the scan checks all `j != i`, any still-small vertex
        // touching an oversized component merges into it and breaks on its first oversized hit.
        if comp_size[ri] > MAX_CLUSTER_SEGS {
            continue;
        }
        let env = AABB::from_corners(
            [a.0.min(b.0) - join_tol, a.1.min(b.1) - join_tol],
            [a.0.max(b.0) + join_tol, a.1.max(b.1) + join_tol],
        );
        for cand in seg_tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j == i {
                continue;
            }
            let rj = sets.find_mut(j);
            if ri != rj {
                let size = comp_size[ri] + comp_size[rj];
                sets.union(ri, rj);
                ri = sets.find_mut(ri);
                comp_size[ri] = size;
                if comp_size[ri] > MAX_CLUSTER_SEGS {
                    break;
                }
            }
        }
    }
    let mut comp_map = BTreeMap::<usize, Vec<usize>>::new();
    for i in 0..ng {
        let r = sets.find_mut(i);
        if comp_size[r] > MAX_CLUSTER_SEGS {
            continue;
        }
        comp_map.entry(r).or_default().push(i);
    }

    struct ClusterCand {
        idxs: Vec<usize>,
        bbox: [f64; 4],
        near_corner: bool,
        text_cnt: usize,
    }
    let mut clusters: Vec<ClusterCand> = Vec::new();
    for (_r, idxs) in comp_map {
        if idxs.len() < 2 || idxs.len() > MAX_CLUSTER_SEGS {
            continue;
        }
        let mut cx0 = f64::INFINITY;
        let mut cy0 = f64::INFINITY;
        let mut cx1 = f64::NEG_INFINITY;
        let mut cy1 = f64::NEG_INFINITY;
        for &i in &idxs {
            let (a, b) = grid_segs[i];
            cx0 = cx0.min(a.0).min(b.0);
            cy0 = cy0.min(a.1).min(b.1);
            cx1 = cx1.max(a.0).max(b.0);
            cy1 = cy1.max(a.1).max(b.1);
        }
        if (cx1 - cx0) > bb.width * 0.65 && (cy1 - cy0) > bb.height * 0.65 {
            continue;
        }
        let env = AABB::from_corners(
            [cx0 - join_tol, cy0 - join_tol],
            [cx1 + join_tol, cy1 + join_tol],
        );
        let text_cnt = text_tree.locate_in_envelope_intersecting(env).count();
        if text_cnt < 2 {
            continue;
        }
        let dx_edge = (cx0 - bb.xmin).abs().min((bb.xmax - cx1).abs());
        let dy_edge = (cy0 - bb.ymin).abs().min((bb.ymax - cy1).abs());
        let near_corner = dx_edge <= bb.width * 0.15 && dy_edge <= bb.height * 0.15;
        clusters.push(ClusterCand {
            idxs,
            bbox: [cx0, cy0, cx1, cy1],
            near_corner,
            text_cnt,
        });
    }
    clusters.sort_by(|a, b| {
        b.near_corner
            .cmp(&a.near_corner)
            .then_with(|| b.text_cnt.cmp(&a.text_cnt))
            .then_with(|| a.idxs.len().cmp(&b.idxs.len()))
    });

    let mut raw_faces: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut clusters_evaluated = 0usize;
    let mut hit_budget = false;
    if clusters.len() > 8 {
        hit_budget = true;
    }
    for cl in clusters.iter().take(8) {
        if raw_faces.len() >= 1_000 {
            hit_budget = true;
            break;
        }
        let mut cl_segs: Vec<((f64, f64), (f64, f64))> =
            cl.idxs.iter().map(|&i| grid_segs[i]).collect();
        // Clip outer sheet-frame border lines into this cluster's slightly padded bbox so title blocks
        // sharing edges with the sheet frame still form closed cells.
        let pad_b = join_tol.max(border_eps);
        let bx0 = cl.bbox[0] - pad_b;
        let by0 = cl.bbox[1] - pad_b;
        let bx1 = cl.bbox[2] + pad_b;
        let by1 = cl.bbox[3] + pad_b;
        for &(a, b) in &border_segs {
            let sx0 = a.0.min(b.0);
            let sx1 = a.0.max(b.0);
            let sy0 = a.1.min(b.1);
            let sy1 = a.1.max(b.1);
            if sx1 < bx0 || sx0 > bx1 || sy1 < by0 || sy0 > by1 {
                continue;
            }
            if (b.1 - a.1).abs() <= (b.0 - a.0).abs() {
                let y = 0.5 * (a.1 + b.1);
                let cx_a = sx0.max(bx0);
                let cx_b = sx1.min(bx1);
                if cx_b - cx_a > snap_tol {
                    cl_segs.push(((cx_a, y), (cx_b, y)));
                }
            } else {
                let x = 0.5 * (a.0 + b.0);
                let cy_a = sy0.max(by0);
                let cy_b = sy1.min(by1);
                if cy_b - cy_a > snap_tol {
                    cl_segs.push(((x, cy_a), (x, cy_b)));
                }
            }
        }
        if cl_segs.len() < 4 {
            continue;
        }
        clusters_evaluated += 1;
        let (cl_faces, capped) = crate::scene_ir::extract_cycles_from_point_segments_deterministic(
            &cl_segs, snap_tol, 50_000, 200_000,
        );
        if capped {
            hit_budget = true;
        }
        raw_faces.extend(cl_faces);
    }
    if hit_budget {
        *pslg_budget_capped = true;
    }
    crate::cad_trace!(
        "titleblock.anchor",
        "method" => "pslg_ortho_clustered",
        "ortho_grid_segs" => grid_segs.len(),
        "border_segs" => border_segs.len(),
        "clusters_total" => clusters.len(),
        "clusters_evaluated" => clusters_evaluated,
        "raw_faces" => raw_faces.len(),
        "budget_capped" => hit_budget
    );
    if raw_faces.len() < 2 {
        return None;
    }

    #[derive(Clone)]
    struct PslgFace {
        poly: Vec<[f64; 2]>,
        bbox: [f64; 4],
        area: f64,
        texts: Vec<TextItem>,
        lines: Vec<String>,
        full_text: String,
        max_h: f64,
    }

    let sheet_area_eps =
        cad_kernel::ScaleContext::area_zero_eps([bb.xmin, bb.ymin, bb.xmax, bb.ymax]);
    let sheet_area = (bb.width * bb.height).max(sheet_area_eps);
    let mut faces: Vec<PslgFace> = Vec::new();
    for poly in raw_faces {
        if poly.len() < 3 {
            continue;
        }
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for &[px, py] in &poly {
            x0 = x0.min(px);
            y0 = y0.min(py);
            x1 = x1.max(px);
            y1 = y1.max(py);
        }
        let area = crate::scene_ir::contour_signed_area(&poly).abs();
        // Exclude full-sheet outer border face
        if area <= sheet_area_eps || area >= sheet_area * 0.45 {
            continue;
        }
        // Keep faces in ANY of the 4 sheet corner/perimeter bands (exclude only the central interior)
        let cx = 0.5 * (x0 + x1);
        let cy = 0.5 * (y0 + y1);
        let in_center_only = cx > bb.xmin + bb.width * 0.28
            && cx < bb.xmax - bb.width * 0.28
            && cy > bb.ymin + bb.height * 0.28
            && cy < bb.ymax - bb.height * 0.28;
        if in_center_only {
            continue;
        }
        faces.push(PslgFace {
            poly,
            bbox: [x0, y0, x1, y1],
            area,
            texts: Vec::new(),
            lines: Vec::new(),
            full_text: String::new(),
            max_h: 0.0,
        });
    }
    if faces.len() < 2 {
        return None;
    }

    // Remove enclosing super-faces whose interior contains centroids of >= 2 smaller faces (R*-Tree O(F log F))
    let n_raw = faces.len();
    let mut keep = vec![true; n_raw];
    {
        use rstar::primitives::{GeomWithData, Rectangle};
        use rstar::{RTree, AABB};
        let cent_tree = RTree::bulk_load(
            faces
                .iter()
                .enumerate()
                .map(|(j, f)| {
                    GeomWithData::new([0.5 * (f.bbox[0] + f.bbox[2]), 0.5 * (f.bbox[1] + f.bbox[3])], j)
                })
                .collect::<Vec<_>>(),
        );
        for i in 0..n_raw {
            let fi = &faces[i];
            let env = AABB::from_corners([fi.bbox[0], fi.bbox[1]], [fi.bbox[2], fi.bbox[3]]);
            let mut inside_cnt = 0usize;
            for nb in cent_tree.locate_in_envelope_intersecting(env) {
                let j = nb.data;
                if i == j || faces[j].area >= fi.area * 0.95 {
                    continue;
                }
                let c = *nb.geom();
                if point_in_polygon(c[0], c[1], &fi.poly) {
                    inside_cnt += 1;
                    if inside_cnt >= 2 {
                        keep[i] = false;
                        break;
                    }
                }
            }
        }
        let _ = Rectangle::from_corners([0.0_f64, 0.0], [0.0, 0.0]);
    }
    let mut faces: Vec<PslgFace> = faces
        .into_iter()
        .enumerate()
        .filter(|(i, _)| keep[*i])
        .map(|(_, f)| f)
        .collect();
    if faces.len() < 2 {
        return None;
    }

    // Point-in-Polygon assignment of each TextItem to its smallest enclosing minimal 2-cell (R*-Tree O(T log F))
    {
        use rstar::primitives::{GeomWithData, Rectangle};
        use rstar::{RTree, AABB};
        let face_tree = RTree::bulk_load(
            faces
                .iter()
                .enumerate()
                .map(|(fi, f)| {
                    let eps = ((f.bbox[2] - f.bbox[0]).min(f.bbox[3] - f.bbox[1]) * 0.05).max(col_tol);
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [f.bbox[0] - eps, f.bbox[1] - eps],
                            [f.bbox[2] + eps, f.bbox[3] + eps],
                        ),
                        fi,
                    )
                })
                .collect::<Vec<_>>(),
        );
        for t in texts {
            if t.text.trim().is_empty() || t.etype == "ACAD_TABLE_CELL" {
                continue;
            }
            let env = AABB::from_corners(
                [t.cx.min(t.x), t.cy.min(t.y)],
                [t.cx.max(t.x), t.cy.max(t.y)],
            );
            let mut best_face: Option<(usize, f64)> = None;
            for nb in face_tree.locate_in_envelope_intersecting(env) {
                let fi = nb.data;
                let f = &faces[fi];
                let eps = ((f.bbox[2] - f.bbox[0]).min(f.bbox[3] - f.bbox[1]) * 0.05).max(col_tol);
                if t.cx < f.bbox[0] - eps
                    || t.cx > f.bbox[2] + eps
                    || t.cy < f.bbox[1] - eps
                    || t.cy > f.bbox[3] + eps
                {
                    continue;
                }
                if point_in_polygon(t.cx, t.cy, &f.poly) || point_in_polygon(t.x, t.y, &f.poly) {
                    if best_face.is_none_or(|(_, a)| f.area < a) {
                        best_face = Some((fi, f.area));
                    }
                }
            }
            if let Some((fi, _)) = best_face {
                faces[fi].texts.push(t.clone());
            }
        }
    }

    // Group each face's texts into top-to-bottom visual lines
    for f in &mut faces {
        if f.texts.is_empty() {
            continue;
        }
        f.max_h = f
            .texts
            .iter()
            .map(|t| t.height.abs())
            .fold(0.0_f64, f64::max);
        f.texts
            .sort_by(|a, b| b.cy.total_cmp(&a.cy).then_with(|| a.cx.total_cmp(&b.cx)));
        let mut line_groups: Vec<(f64, f64, Vec<&TextItem>)> = Vec::new();
        for t in &f.texts {
            let th = t.height.abs().max(f.max_h * 0.5).max(geom_eps);
            if let Some(last) = line_groups
                .iter_mut()
                .find(|(ly, lh, _)| (*ly - t.cy).abs() <= lh.max(th) * 0.55)
            {
                last.2.push(t);
            } else {
                line_groups.push((t.cy, th, vec![t]));
            }
        }
        line_groups.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, _, mut grp) in line_groups {
            grp.sort_by(|a, b| a.cx.total_cmp(&b.cx));
            let s = grp
                .into_iter()
                .map(|t| t.text.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !s.is_empty() {
                f.lines.push(s);
            }
        }
        f.full_text = f.lines.join("\n");
    }

    // Build connected components of faces sharing an edge via R*-Tree (O(F log F))
    let nf = faces.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nf];
    {
        use rstar::primitives::{GeomWithData, Rectangle};
        use rstar::{RTree, AABB};
        let adj_tree = RTree::bulk_load(
            faces
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let a = f.bbox;
                    let pad = ((a[2] - a[0]).max(a[3] - a[1]) * 0.04).max(snap_tol * 4.0);
                    GeomWithData::new(
                        Rectangle::from_corners([a[0] - pad, a[1] - pad], [a[2] + pad, a[3] + pad]),
                        i,
                    )
                })
                .collect::<Vec<_>>(),
        );
        for i in 0..nf {
            let a = faces[i].bbox;
            let pad = ((a[2] - a[0]).max(a[3] - a[1]) * 0.04).max(snap_tol * 4.0);
            let env = AABB::from_corners([a[0] - pad, a[1] - pad], [a[2] + pad, a[3] + pad]);
            for nb in adj_tree.locate_in_envelope_intersecting(env) {
                let j = nb.data;
                if j <= i {
                    continue;
                }
                let b = faces[j].bbox;
                let tol = ((a[2] - a[0])
                    .max(a[3] - a[1])
                    .max(b[2] - b[0])
                    .max(b[3] - b[1])
                    * 0.04)
                    .max(snap_tol * 4.0);
                let h_ov = a[2].min(b[2]) - a[0].max(b[0]);
                let v_ov = a[3].min(b[3]) - a[1].max(b[1]);
                let share_v =
                    ((a[2] - b[0]).abs() <= tol || (b[2] - a[0]).abs() <= tol) && v_ov > tol;
                let share_h =
                    ((a[1] - b[3]).abs() <= tol || (b[1] - a[3]).abs() <= tol) && h_ov > tol;
                if share_v || share_h {
                    adj[i].push(j);
                    adj[j].push(i);
                }
            }
        }
        for list in &mut adj {
            list.sort_unstable();
        }
    }

    // Pure-geometric helper: group all faces of a PSLG connected component (including empty
    // faces so trailing blank columns stay aligned) into top-to-bottom horizontal bands and
    // classify the 2D table structure into columnar record bands vs. form rows.
    let analyze_pslg_component = |comp_faces: &[usize], comp_w: f64, comp_h: f64| -> (
        Vec<Vec<usize>>,
        Vec<Vec<String>>,
        TableStructureProfile,
        f64,
        f64,
    ) {
        let x_tol = (comp_w * 0.015).max(snap_tol * 4.0);
        let y_tol = (comp_h * 0.015).max(snap_tol * 4.0);
        let mut bands: Vec<(f64, f64, Vec<usize>)> = Vec::new();
        for &fi in comp_faces {
            let fb = faces[fi].bbox;
            if let Some(b) = bands
                .iter_mut()
                .find(|(y0, y1, _)| (*y0 - fb[1]).abs() <= y_tol && (*y1 - fb[3]).abs() <= y_tol)
            {
                b.2.push(fi);
            } else {
                bands.push((fb[1], fb[3], vec![fi]));
            }
        }
        bands.sort_by(|a, b| (0.5 * (b.0 + b.1)).total_cmp(&(0.5 * (a.0 + a.1))));
        let row_faces: Vec<Vec<usize>> = bands
            .into_iter()
            .map(|(_, _, mut row)| {
                row.sort_by(|&a, &b| faces[a].bbox[0].total_cmp(&faces[b].bbox[0]));
                row
            })
            .collect();
        let row_texts: Vec<Vec<String>> = row_faces
            .iter()
            .map(|row| {
                row.iter()
                    .map(|&fi| faces[fi].lines.join(" ").trim().to_string())
                    .collect()
            })
            .collect();
        let struct_rows: Vec<Vec<StructuralRowCell<'_>>> = row_faces
            .iter()
            .zip(row_texts.iter())
            .map(|(rf, rt)| {
                rf.iter()
                    .zip(rt.iter())
                    .map(|(&fi, txt)| {
                        let fb = faces[fi].bbox;
                        StructuralRowCell {
                            text: txt.as_str(),
                            x_span: Some([fb[0], fb[2]]),
                            y_span: Some([fb[1], fb[3]]),
                            merged: false,
                        }
                    })
                    .collect()
            })
            .collect();
        let profile = classify_table_structure(&struct_rows, x_tol, y_tol, grid_label_lookup);
        (row_faces, row_texts, profile, x_tol, y_tol)
    };

    let mut visited = vec![false; nf];
    let mut best_comp: Option<(Vec<usize>, usize)> = None;
    for i in 0..nf {
        if visited[i] {
            continue;
        }
        let mut comp = Vec::new();
        let mut q = vec![i];
        visited[i] = true;
        while let Some(u) = q.pop() {
            comp.push(u);
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    q.push(v);
                }
            }
        }
        let label_hits: usize = comp
            .iter()
            .filter(|&&idx| {
                let f = &faces[idx];
                if f.lines.iter().any(|l| is_label_or_kv(l, label_lookup)) {
                    return true;
                }
                // Vertical single-character column cells (h/w >= 2.2) joined top-to-bottom
                let fw = (f.bbox[2] - f.bbox[0]).abs().max(geom_eps);
                let fh = (f.bbox[3] - f.bbox[1]).abs().max(geom_eps);
                if fh / fw >= 2.2 && f.lines.len() >= 2 && f.lines.len() <= 8 {
                    let joined: String = f.lines.iter().map(|s| s.trim()).collect();
                    return is_label_or_kv(&joined, label_lookup);
                }
                false
            })
            .count();
        let ablated = tb_ablated();
        let bnf_hits = if ablated {
            comp.iter()
                .filter(|&&idx| {
                    faces[idx]
                        .lines
                        .iter()
                        .any(|l| parse_scale_bnf(l.trim()).is_some() || is_valid_date_bnf(l.trim()))
                })
                .count()
        } else {
            0
        };
        if label_hits >= 1 || ablated {
            // Rank components by label evidence + outer-border corner/edge anchoring (`V6-18a`),
            // with a tiebreak favoring bottom-right when two corners have equal evidence.
            let mut bx0 = f64::INFINITY;
            let mut by0 = f64::INFINITY;
            let mut bx1 = f64::NEG_INFINITY;
            let mut by1 = f64::NEG_INFINITY;
            for &idx in &comp {
                bx0 = bx0.min(faces[idx].bbox[0]);
                by0 = by0.min(faces[idx].bbox[1]);
                bx1 = bx1.max(faces[idx].bbox[2]);
                by1 = by1.max(faces[idx].bbox[3]);
            }
            let comp_w = (bx1 - bx0).abs();
            let comp_h = (by1 - by0).abs();
            // Reject standalone homogeneous columnar record tables (drawing index, BOM, schedule,
            // revision history) purely from 2D table structure; composite components that attach
            // a revision band to a title block remain eligible and filter out only the record band.
            let (_, _, comp_structure, _, _) = analyze_pslg_component(&comp, comp_w, comp_h);
            if comp_structure.is_pure_columnar_record_table {
                continue;
            }
            let edge_tol_x = (bb.width * 0.06).max(snap_tol * 4.0);
            let edge_tol_y = (bb.height * 0.06).max(snap_tol * 4.0);
            let touches_edges = usize::from((bx0 - bb.xmin).abs() <= edge_tol_x)
                + usize::from((bb.xmax - bx1).abs() <= edge_tol_x)
                + usize::from((by0 - bb.ymin).abs() <= edge_tol_y)
                + usize::from((bb.ymax - by1).abs() <= edge_tol_y);
            let text_faces = comp.iter().filter(|&&idx| !faces[idx].lines.is_empty()).count();
            let comp_cx = 0.5 * (bx0 + bx1);
            let comp_cy = 0.5 * (by0 + by1);
            let is_br = comp_cx >= bb.xmin + bb.width * 0.45 && comp_cy <= bb.ymin + bb.height * 0.55;
            let _ = (comp_w, comp_h);
            if label_hits >= 1 {
                if label_hits < 2 && !(touches_edges >= 2 && comp.len() >= 3) {
                    continue;
                }
            } else {
                // Pure-geometric ablation selection: perimeter/corner multi-cell PSLG grid
                let geom_ok = (bnf_hits >= 1 && text_faces >= 3)
                    || (text_faces >= 4 && comp.len() >= 4 && (is_br || touches_edges >= 1));
                if !geom_ok {
                    continue;
                }
            }
            let comp_score = (label_hits + bnf_hits) * 100
                + touches_edges * 25
                + if is_br { 40 } else { 0 }
                + if ablated { text_faces.min(30) } else { 0 };
            if best_comp.as_ref().is_none_or(|(_, s)| comp_score > *s) {
                best_comp = Some((comp, comp_score));
            }
        }
    }

    let (comp_idxs, _) = best_comp?;
    let comp_set: HashSet<usize> = comp_idxs.iter().copied().collect();

    // Compute complex bbox
    let norm = crate::inspect_engine::norm_coord;
    let mut cx0 = f64::INFINITY;
    let mut cy0 = f64::INFINITY;
    let mut cx1 = f64::NEG_INFINITY;
    let mut cy1 = f64::NEG_INFINITY;
    for &idx in &comp_idxs {
        cx0 = cx0.min(faces[idx].bbox[0]);
        cy0 = cy0.min(faces[idx].bbox[1]);
        cx1 = cx1.max(faces[idx].bbox[2]);
        cy1 = cy1.max(faces[idx].bbox[3]);
    }
    let tb_bbox = [norm(cx0), norm(cy0), norm(cx1), norm(cy1)];
    let complex_area = ((cx1 - cx0) * (cy1 - cy0))
        .max(cad_kernel::ScaleContext::area_zero_eps([cx0, cy0, cx1, cy1]));

    // Directed adjacency helpers: right-neighbor and bottom-neighbor inside the same complex
    let find_right_neighbor = |src: usize| -> Option<usize> {
        let a = faces[src].bbox;
        let ah = (a[3] - a[1]).max(geom_eps);
        let tol = ((a[2] - a[0]).max(ah) * 0.08).max(snap_tol * 4.0);
        let mut best: Option<(usize, f64)> = None;
        for &j in &adj[src] {
            if !comp_set.contains(&j) {
                continue;
            }
            let b = faces[j].bbox;
            if (b[0] - a[2]).abs() <= tol {
                let bh = (b[3] - b[1]).max(geom_eps);
                let v_ov = a[3].min(b[3]) - a[1].max(b[1]);
                if v_ov >= ah.min(bh) * 0.40 {
                    if best.is_none_or(|(_, ov)| v_ov > ov) {
                        best = Some((j, v_ov));
                    }
                }
            }
        }
        best.map(|(j, _)| j)
    };
    let find_bottom_neighbor = |src: usize| -> Option<usize> {
        let a = faces[src].bbox;
        let aw = (a[2] - a[0]).max(geom_eps);
        let tol = ((a[3] - a[1]).max(aw) * 0.08).max(snap_tol * 4.0);
        let mut best: Option<(usize, f64)> = None;
        for &j in &adj[src] {
            if !comp_set.contains(&j) {
                continue;
            }
            let b = faces[j].bbox;
            if (a[1] - b[3]).abs() <= tol {
                let bw = (b[2] - b[0]).max(geom_eps);
                let h_ov = a[2].min(b[2]) - a[0].max(b[0]);
                if h_ov >= aw.min(bw) * 0.40 {
                    if best.is_none_or(|(_, ov)| h_ov > ov) {
                        best = Some((j, h_ov));
                    }
                }
            }
        }
        best.map(|(j, _)| j)
    };

    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_cells: Vec<(String, String)> = Vec::new();
    let mut used_as_kv_face: HashSet<usize> = HashSet::new();

    // Sort faces top-to-bottom, left-to-right for deterministic extraction
    let mut ordered = comp_idxs.clone();
    ordered.sort_by(|&a, &b| {
        let ay = 0.5 * (faces[a].bbox[1] + faces[a].bbox[3]);
        let by = 0.5 * (faces[b].bbox[1] + faces[b].bbox[3]);
        let ax = faces[a].bbox[0];
        let bx = faces[b].bbox[0];
        by.total_cmp(&ay).then_with(|| ax.total_cmp(&bx))
    });

    let is_grid_label_or_kv = |raw: &str| is_label_or_kv(raw, grid_label_lookup);
    let (comp_row_faces, comp_row_texts, comp_structure, comp_x_tol, comp_y_tol) =
        analyze_pslg_component(&comp_idxs, (cx1 - cx0).abs(), (cy1 - cy0).abs());
    let mut columnar_band_faces: HashSet<usize> = HashSet::new();
    let mut face_row_col: HashMap<usize, (usize, usize)> = HashMap::new();
    for (r_idx, rf) in comp_row_faces.iter().enumerate() {
        let in_band = comp_structure.row_in_columnar_band(r_idx);
        for (c_idx, &fi) in rf.iter().enumerate() {
            face_row_col.insert(fi, (r_idx, c_idx));
            if in_band {
                columnar_band_faces.insert(fi);
            }
        }
    }
    let comp_struct_rows: Vec<Vec<StructuralRowCell<'_>>> = comp_row_faces
        .iter()
        .zip(comp_row_texts.iter())
        .map(|(rf, rt)| {
            rf.iter()
                .zip(rt.iter())
                .map(|(&fi, txt)| {
                    let fb = faces[fi].bbox;
                    StructuralRowCell {
                        text: txt.as_str(),
                        x_span: Some([fb[0], fb[2]]),
                        y_span: Some([fb[1], fb[3]]),
                        merged: false,
                    }
                })
                .collect()
        })
        .collect();
    let is_pslg_stacked_header_pair = |left_fi: usize, right_fi: usize| -> bool {
        if columnar_band_faces.contains(&left_fi) || columnar_band_faces.contains(&right_fi) {
            return true;
        }
        let (Some(&(lr, lc)), Some(&(rr, rc))) =
            (face_row_col.get(&left_fi), face_row_col.get(&right_fi))
        else {
            return false;
        };
        lr == rr
            && rc > lc
            && is_stacked_row_header_pair(
                &comp_struct_rows,
                lr,
                lc,
                rc,
                comp_x_tol,
                comp_y_tol,
                grid_label_lookup,
            )
    };
    for &fi in &ordered {
        if columnar_band_faces.contains(&fi) {
            continue;
        }
        let f = &faces[fi];
        if f.lines.is_empty() {
            continue;
        }
        // Case A: Single-line label face -> match right-adjacent or bottom-adjacent face
        if f.lines.len() == 1 {
            let line = f.lines[0].trim();
            if let Some((kl, is_dt)) = grid_label_lookup(line) {
                used_as_kv_face.insert(fi);
                let mut matched_right = false;
                let mut rejected_as_header_pair = false;
                if let Some(rj) = find_right_neighbor(fi) {
                    let v = faces[rj].lines.join(" ").trim().to_string();
                    if is_pslg_stacked_header_pair(fi, rj) {
                        rejected_as_header_pair = true;
                    } else if !v.is_empty()
                        && !is_grid_label_or_kv(&v)
                        && (!is_dt || is_valid_date_bnf(&v))
                    {
                        fields.entry(kl.to_string()).or_insert_with(|| v.clone());
                        raw_cells.push((kl.to_string(), v));
                        used_as_kv_face.insert(rj);
                        matched_right = true;
                    }
                }
                if !matched_right
                    && label_lookup(line).is_some()
                    && (find_right_neighbor(fi).is_none() || rejected_as_header_pair)
                {
                    if let Some(bj) = find_bottom_neighbor(fi) {
                        if !columnar_band_faces.contains(&bj) {
                            let v = faces[bj].lines.join(" ").trim().to_string();
                            if !v.is_empty()
                                && !is_grid_label_or_kv(&v)
                                && (!is_dt || is_valid_date_bnf(&v))
                            {
                                fields.entry(kl.to_string()).or_insert_with(|| v.clone());
                                raw_cells.push((kl.to_string(), v));
                                used_as_kv_face.insert(bj);
                            }
                        }
                    }
                }
                continue;
            }
            // Case B: Inline explicit delimiter `KEY: VALUE` / `KEY; VALUE` OR space-prefixed inline
            // label such as `SCALE 1:100` / `比例 1:100` (#4.16). Never split numeric ratios/times
            // (`1:100`, `SCALE 1:100`) into pseudo-KV pairs like `SCALE 1 -> 100`.
            let mut matched_inline_b = false;
            if let Some((kp, vp)) = line.split_once([':', '：', ';', '；']) {
                let kp_t = kp.trim();
                let vp_t = vp.trim();
                if !vp_t.is_empty() {
                    if let Some((kl, is_dt)) = grid_label_lookup(kp_t) {
                        if !is_dt || is_valid_date_bnf(vp_t) {
                            fields.entry(kl.to_string()).or_insert_with(|| vp_t.to_string());
                            raw_cells.push((kl.to_string(), vp_t.to_string()));
                            used_as_kv_face.insert(fi);
                            matched_inline_b = true;
                        }
                    }
                }
            }
            if !matched_inline_b {
                if let Some((kl, is_dt, val)) =
                    tb_hooks().and_then(|h| (h.match_inline_prefix)(line))
                {
                    if !is_dt || is_valid_date_bnf(&val) {
                        fields.entry(kl.to_string()).or_insert_with(|| val.clone());
                        raw_cells.push((kl.to_string(), val));
                        used_as_kv_face.insert(fi);
                        matched_inline_b = true;
                    }
                }
            }
            if !matched_inline_b {
                if let Some((kp, vp)) = line.split_once([':', '：', ';', '；']) {
                    let kp_t = kp.trim();
                    let vp_t = vp.trim();
                    let looks_like_ratio_or_time = kp_t
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_digit())
                        && vp_t.chars().next().is_some_and(|c| c.is_ascii_digit());
                    if !vp_t.is_empty()
                        && !looks_like_ratio_or_time
                        && kp_t.chars().count() >= 2
                        && kp_t.chars().count() <= 12
                    {
                        let key_str = kp_t.to_string();
                        fields.entry(key_str.clone()).or_insert_with(|| vp_t.to_string());
                        raw_cells.push((key_str, vp_t.to_string()));
                        used_as_kv_face.insert(fi);
                        matched_inline_b = true;
                    }
                }
            }
            if matched_inline_b {
                continue;
            }
            // Case B2 (Lexicon-free topological adjacency): unlisted short label face directly
            // left of an unused value face (e.g. `施工单位`, `监理单位`, `审定人`, custom headers).
            if !used_as_kv_face.contains(&fi) {
                if let Some(rj) = find_right_neighbor(fi) {
                    if !used_as_kv_face.contains(&rj) && !faces[rj].lines.is_empty() {
                        if let Some(key_str) =
                            looks_like_topological_label_cell(line, f.bbox, faces[rj].bbox)
                        {
                            let v = faces[rj].lines.join(" ").trim().to_string();
                            // Table-header-row rejection (#55): in a revision/record table the
                            // header row (`No. | Description | Date`) mimics label->value
                            // adjacency, but unlike a genuine label->value row both cells sit
                            // directly above data rows in their own columns. Require both
                            // bottom-neighbors to be data-shaped before rejecting, so stacked
                            // label columns (`SCALE` over `DATE`) never false-trigger.
                            let header_row = is_pslg_stacked_header_pair(fi, rj);
                            if !v.is_empty() && !is_grid_label_or_kv(&v) && !header_row {
                                fields.entry(key_str.clone()).or_insert_with(|| v.clone());
                                raw_cells.push((key_str, v));
                                used_as_kv_face.insert(fi);
                                used_as_kv_face.insert(rj);
                                continue;
                            }
                        }
                    }
                }
            }
        } else {
            // Vertical single-character label cell (h/w >= 2.2) -> join top-to-bottom and pair adjacent face
            let fw = (f.bbox[2] - f.bbox[0]).abs().max(geom_eps);
            let fh = (f.bbox[3] - f.bbox[1]).abs().max(geom_eps);
            let vert_joined: Option<String> =
                if fh / fw >= 2.2 && f.lines.len() >= 2 && f.lines.len() <= 8 {
                    let s: String = f.lines.iter().map(|l| l.trim()).collect();
                    Some(s)
                } else {
                    None
                };
            if let Some((kl, is_dt)) = vert_joined.as_deref().and_then(label_lookup) {
                used_as_kv_face.insert(fi);
                if let Some(rj) = find_right_neighbor(fi) {
                    let v = faces[rj].lines.join(" ").trim().to_string();
                    if !v.is_empty() && !is_grid_label_or_kv(&v) && (!is_dt || is_valid_date_bnf(&v)) {
                        fields.entry(kl.to_string()).or_insert_with(|| v.clone());
                        raw_cells.push((kl.to_string(), v));
                        used_as_kv_face.insert(rj);
                    }
                } else {
                    if let Some(bj) = find_bottom_neighbor(fi) {
                        let v = faces[bj].lines.join(" ").trim().to_string();
                        if !v.is_empty()
                            && !is_grid_label_or_kv(&v)
                            && (!is_dt || is_valid_date_bnf(&v))
                        {
                            fields.entry(kl.to_string()).or_insert_with(|| v.clone());
                            raw_cells.push((kl.to_string(), v));
                            used_as_kv_face.insert(bj);
                        }
                    }
                }
            } else if let Some((kl, is_dt)) = label_lookup(&f.lines[0]) {
                // Case C: Multi-line cell whose top line is an exact label (e.g. "drawing no." above "A-05")
                let v = f.lines[1..].join(" ").trim().to_string();
                if !v.is_empty() && !is_grid_label_or_kv(&v) && (!is_dt || is_valid_date_bnf(&v)) {
                    fields.entry(kl.to_string()).or_insert_with(|| v.clone());
                    raw_cells.push((kl.to_string(), v));
                    used_as_kv_face.insert(fi);
                }
            } else {
                // Check individual lines for explicit inline delimiters
                for line in &f.lines {
                    if let Some((kp, vp)) = line.split_once([':', '：', ';', '；']) {
                        let vp = vp.trim();
                        if !vp.is_empty() {
                            if let Some((kl, is_dt)) = grid_label_lookup(kp) {
                                if !is_dt || is_valid_date_bnf(vp) {
                                    fields.entry(kl.to_string()).or_insert_with(|| vp.to_string());
                                    raw_cells.push((kl.to_string(), vp.to_string()));
                                    used_as_kv_face.insert(fi);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Under lexicon ablation (`MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`), retain pure structural `grid`
    // plus BNF-validated `SCALE` / `DATE` values without any natural-language label matching (`P1-11`).
    let ablated = tb_ablated();
    if fields.is_empty() && ablated {
        for &fi in &ordered {
            for line in &faces[fi].lines {
                let s = line.trim();
                if is_strict_ratio_scale_bnf(s) {
                    fields.entry("SCALE".to_string()).or_insert_with(|| s.to_string());
                } else if is_valid_date_bnf(s) {
                    fields.entry("DATE".to_string()).or_insert_with(|| s.to_string());
                }
            }
        }
    }
    if fields.is_empty() && !ablated {
        return None;
    }

    // Derive exact topological grid lines (xs, ys) from PSLG face coordinates so every face
    // carries its true `(rowspan, colspan)` into the orientation-agnostic geometric scorer.
    let cluster_coords = |mut vals: Vec<f64>, tol: f64| -> Vec<f64> {
        vals.sort_by(|a, b| a.total_cmp(b));
        let mut out: Vec<f64> = Vec::new();
        for v in vals {
            if let Some(last) = out.last_mut() {
                if (v - *last).abs() <= tol {
                    continue;
                }
            }
            out.push(v);
        }
        out
    };
    let grid_tol_x = ((cx1 - cx0) * 0.015).max(snap_tol * 4.0);
    let grid_tol_y = ((cy1 - cy0) * 0.015).max(snap_tol * 4.0);
    let mut raw_xs: Vec<f64> = Vec::with_capacity(comp_idxs.len() * 2);
    let mut raw_ys: Vec<f64> = Vec::with_capacity(comp_idxs.len() * 2);
    for &idx in &comp_idxs {
        raw_xs.push(faces[idx].bbox[0]);
        raw_xs.push(faces[idx].bbox[2]);
        raw_ys.push(faces[idx].bbox[1]);
        raw_ys.push(faces[idx].bbox[3]);
    }
    let grid_xs = cluster_coords(raw_xs, grid_tol_x);
    let grid_ys = cluster_coords(raw_ys, grid_tol_y);
    let n_grid_rows = grid_ys.len().saturating_sub(1).max(1);
    let n_grid_cols = grid_xs.len().saturating_sub(1).max(1);
    let nearest_idx = |coords: &[f64], v: f64| -> usize {
        coords
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| (**a - v).abs().total_cmp(&(**b - v).abs()))
            .map(|(i, _)| i)
            .unwrap_or(0)
    };

    // Build rows/grid grouped by face y-bands
    let mut row_bands: Vec<(f64, Vec<usize>)> = Vec::new();
    for &fi in &ordered {
        if faces[fi].lines.is_empty() {
            continue;
        }
        let yc = 0.5 * (faces[fi].bbox[1] + faces[fi].bbox[3]);
        let fh = (faces[fi].bbox[3] - faces[fi].bbox[1]).max(geom_eps);
        if let Some(band) = row_bands.iter_mut().find(|(by, _)| (*by - yc).abs() <= fh * 0.45) {
            band.1.push(fi);
        } else {
            row_bands.push((yc, vec![fi]));
        }
    }
    row_bands.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut grid: Vec<Vec<String>> = Vec::new();
    let mut raw_rows: Vec<String> = Vec::new();
    let mut pslg_cells: Vec<TitleBlockGridCell> = Vec::new();
    for (r_idx, (_, mut idxs)) in row_bands.into_iter().enumerate() {
        idxs.sort_by(|&a, &b| faces[a].bbox[0].total_cmp(&faces[b].bbox[0]));
        let mut row: Vec<String> = Vec::with_capacity(idxs.len());
        for (c_idx, fi) in idxs.into_iter().enumerate() {
            let txt = faces[fi].lines.join(" ").trim().to_string();
            let fb = faces[fi].bbox;
            let x0i = nearest_idx(&grid_xs, fb[0]);
            let x1i = nearest_idx(&grid_xs, fb[2]);
            let y0i = nearest_idx(&grid_ys, fb[1]);
            let y1i = nearest_idx(&grid_ys, fb[3]);
            let cs = x1i.saturating_sub(x0i).max(1);
            let rs = y1i.saturating_sub(y0i).max(1);
            let ar = faces[fi].area / complex_area;
            if !columnar_band_faces.contains(&fi) {
                pslg_cells.push(TitleBlockGridCell {
                    row: r_idx,
                    col: c_idx,
                    rowspan: rs,
                    colspan: cs,
                    area_ratio: ar,
                    max_height: faces[fi].max_h,
                    text: txt.clone(),
                });
            }
            row.push(txt);
        }
        raw_rows.push(row.join("  |  "));
        grid.push(row);
    }
    if grid.is_empty() {
        return None;
    }

    // Exclude ONLY canonical non-title field values (never arbitrary unlisted Case-B2 pairs)
    // and route candidate scoring through the single unified pure-geometric scorer (`P0-1`).
    let mut captured_non_title: HashSet<String> = HashSet::new();
    for (k, v) in &fields {
        let is_canon_non_title = !tb_is_title_key(k)
            && (label_lookup(k).is_some()
                || matches!(k.as_str(), "SCALE" | "DATE"));
        if is_canon_non_title {
            let comp: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            if !comp.is_empty() {
                captured_non_title.insert(comp);
            }
        }
    }
    let unified_candidate = score_title_block_cells(&TitleBlockScoreInputs {
        grid: &grid,
        cells: &pslg_cells,
        n_rows: n_grid_rows,
        n_cols: n_grid_cols,
        tb_bbox,
        texts,
        captured_non_title: &captured_non_title,
        use_domain_exclusions: !ablated,
    });

    build_tb_from_fields(
        "pslg_2cell",
        tb_bbox,
        fields,
        raw_cells,
        raw_rows,
        grid,
        unified_candidate,
    )
}

fn build_tb_from_fields(
    source: &'static str,
    bbox: [f64; 4],
    fields: BTreeMap<String, String>,
    raw_cells: Vec<(String, String)>,
    raw_rows: Vec<String>,
    grid: Vec<Vec<String>>,
    pslg_candidate: Option<TitleCandidate>,
) -> Option<TitleBlockInfo> {
    let first_field = |keys: &[&str]| -> Option<String> {
        for &k in keys {
            if let Some(v) = fields.get(k) {
                if !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    };

    let ablated = tb_ablated();
    let mut fields_rejected: Vec<RejectedTitleField> = Vec::new();
    let company = if ablated {
        None
    } else {
        tb_lookup_slot(&fields, CanonicalTbSlot::Company)
    };
    let project = if ablated {
        None
    } else {
        tb_lookup_slot(&fields, CanonicalTbSlot::Project)
    };
    let drawing_title = if ablated {
        None
    } else {
        match tb_lookup_slot(&fields, CanonicalTbSlot::DrawingTitle) {
            Some(v) => {
                if let Some(reason) = tb_boilerplate_reason(&v) {
                    crate::rule_telemetry::record_hit("titleblock.reject_title_boilerplate");
                    fields_rejected.push(RejectedTitleField {
                        field: "drawing_title".to_string(),
                        value: v,
                        reason,
                    });
                    None
                } else {
                    Some(v)
                }
            }
            None => None,
        }
    };
    let drawing_no = if ablated {
        None
    } else {
        match tb_lookup_slot(&fields, CanonicalTbSlot::DrawingNo) {
            Some(v) => {
                if let Some(reason) = crate::validate_title_drawing_no(
                    &v,
                    crate::is_strict_calendar_date,
                    tb_boilerplate_reason,
                ) {
                    crate::rule_telemetry::record_hit("titleblock.reject_drawing_no");
                    fields_rejected.push(RejectedTitleField {
                        field: "drawing_no".to_string(),
                        value: v,
                        reason,
                    });
                    None
                } else {
                    Some(v)
                }
            }
            None => None,
        }
    };
    let scale = match if ablated {
        first_field(&["SCALE"])
    } else {
        tb_lookup_slot(&fields, CanonicalTbSlot::Scale)
    } {
        Some(v) => {
            if let Some(reason) = validate_scale_bnf(&v) {
                crate::rule_telemetry::record_hit("titleblock.reject_scale");
                fields_rejected.push(RejectedTitleField {
                    field: "scale".to_string(),
                    value: v,
                    reason,
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };
    let date = match tb_lookup_slot(&fields, CanonicalTbSlot::Date) {
        Some(v) => {
            if !is_valid_date_bnf(&v) {
                crate::rule_telemetry::record_hit("titleblock.reject_date");
                fields_rejected.push(RejectedTitleField {
                    field: "date".to_string(),
                    value: v,
                    reason: "invalid_date_format",
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };

    let drawing_title_candidate = drawing_title
        .as_ref()
        .map(|t| TitleCandidate {
            text: t.clone(),
            cell: [0, 0],
            score: 9.0,
            reasons: vec!["explicit_title_field".to_string()],
        })
        .or(pslg_candidate);

    let author = if ablated {
        None
    } else {
        tb_lookup_slot(&fields, CanonicalTbSlot::Author)
    };

    Some(TitleBlockInfo {
        attribute_bbox: None,
        source,
        bbox,
        company,
        project,
        drawing_title,
        drawing_title_candidate,
        drawing_no,
        scale,
        date,
        author,
        fields,
        fields_rejected,
        raw_rows,
        title_block_raw_cells: raw_cells,
        grid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_scale_requires_a_physical_layout_unit() {
        use crate::scene_ir::resolve_space_units;
        let mut doc = CadDocument::new();
        for measurement in [0, 1] {
            doc.header.measurement = measurement;
            let units = resolve_space_units(&doc, "missing");
            assert_eq!(units.units_source, "missing_plot_settings");
            assert!(units.to_meters.is_none());
        }
        for (code, name, width) in [(0, "Inches", Some(10.)), (1, "Millimeters", Some(254.)),
            (2, "Pixels", None), (9, "Unknown(9)", None)] {
            let handle = doc.allocate_handle();
            let mut layout = acadrust::objects::Layout::new(format!("Sheet{code}"));
            layout.plot_paper_units = code;
            layout.paper_width = 254.;
            layout.paper_height = 127.;
            doc.objects.insert(handle, ObjectType::Layout(Box::new(layout)));
            let sheet = format!("sheet{code}");
            let units = resolve_space_units(&doc, &sheet);
            assert_eq!(units.name, name);
            assert_eq!(units.to_mm.is_some(), width.is_some());
            let dims = extract_layout_plot_info(&doc, &sheet).unwrap().sheet_dimensions_in_paper_units();
            assert_eq!(dims.map(|(w, _)| w), width);
        }
    }

    #[test]
    fn test_bnf_scale_and_date_and_dim_grammars() {
        // Scale BNF
        assert_eq!(parse_scale_bnf("1:100").unwrap().factor, Some(0.01));
        assert!((parse_scale_bnf(r#"3" = 1'-0""#).unwrap().factor.unwrap() - 0.25).abs() < 1e-9);
        assert!(
            (parse_scale_bnf(r#"1/4" = 1'-0""#).unwrap().factor.unwrap() - (1.0 / 48.0)).abs()
                < 1e-9
        );
        assert!(parse_scale_bnf("NTS").is_some());
        assert!(parse_scale_bnf("TINA").is_none());
        assert!(validate_scale_bnf("TINA").is_some());
        assert!(validate_scale_bnf(r#"3" = 1'-0""#).is_none());

        // Date BNF
        assert!(is_valid_date_bnf("12 Sep 2022"));
        assert!(is_valid_date_bnf("JAN.  2003"));
        assert!(is_valid_date_bnf("2026-12-10"));
        assert!(is_valid_date_bnf("2022年09月12日"));
        assert!(!is_valid_date_bnf("EL-PA-101"));

        // Dim physical value parser (pitch equation & imperial feet-inches)
        assert_eq!(parse_dim_physical_value("4x500=2000"), Some(2000.0));
        assert_eq!(parse_dim_physical_value("4×500=2000"), Some(2000.0));
        assert_eq!(parse_dim_physical_value(r#"bldDEPTH=50'-0""#), Some(600.0));
        assert_eq!(parse_dim_physical_value(r#"Room1=12'-0""#), Some(144.0));
        assert_eq!(parse_dim_physical_value(r#"bldWALL=6""#), Some(6.0));
        assert_eq!(parse_dim_physical_value(r#"12'-6 1/2""#), Some(150.5));
    }

    #[test]
    fn english_scale_and_month_words_follow_lexicon_ablation() {
        // NTS / AS SHOWN and JAN..DEC are lexicons, so they must stop
        // matching under `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`; numeric grammars stay on.
        // The switch is cached per process: also run this test once with it on.
        if !cad_kernel::domain_lexicons_disabled() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "cad_protocol::tests::english_scale_and_month_words_follow_lexicon_ablation"])
                .env("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        }
        let ablated = tb_ablated();
        for word in ["NTS", "N.T.S.", "AS SHOWN", "Not To Scale", "VARIES"] {
            assert_eq!(parse_scale_bnf(word).is_none(), ablated, "{word}");
        }
        assert_eq!(parse_en_month("Sep").is_none(), ablated);
        assert_eq!(is_valid_date_bnf("12 Sep 2022"), !ablated);
        assert_eq!(parse_scale_bnf("1:100").unwrap().factor, Some(0.01));
        assert!(is_valid_date_bnf("2026-12-10"));
    }

    #[test]
    fn test_proxy_banner_registry_from_dxf_classes() {
        let mut doc = CadDocument::new();
        let mut cls = acadrust::classes::DxfClass::new_entity("AEC_WALL", "AecDbWall");
        cls.application_name = "AecArchBase70".to_string();
        cls.was_zombie = true;
        doc.classes.add_or_update(cls);

        let reg = ProxyBannerRegistry::from_doc(&doc);
        assert!(reg.is_proxy_banner("AecDbWall (AecArchBase70)", "AecDbWall"));
        assert!(reg.is_proxy_banner("AEC_WALL (AecArchBase70)", "AecDbWall"));
        assert!(!reg.is_proxy_banner("ROOM 101 CONFERENCE", "AecDbWall"));
        assert!(!reg.is_proxy_banner("W1 (200mm)", "AecDbWall"));
    }

    #[test]
    fn test_attrib_slot_excludes_address_without_zip_regex() {
        assert_eq!(
            classify_attrib_slot("CLIENT_CITY", "Client City, State, ZIP", None),
            AttribSlot::AddressOrContact
        );
        assert_eq!(
            classify_attrib_slot("SHEET_CONTENT1", "Sheet Content 1:", None),
            AttribSlot::DrawingTitle
        );
        assert_eq!(
            classify_attrib_slot("DATE", "Date:", None),
            AttribSlot::Date
        );
        assert_eq!(
            classify_attrib_slot("PROJECT_NAME", "Project Name:", None),
            AttribSlot::Project
        );
    }

    #[test]
    fn test_title_block_grid_cell_unified_scoring() {
        let cells = vec![
            TitleBlockGridCell {
                row: 0,
                col: 0,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.1,
                max_height: 2.5,
                text: "A-101".to_string(),
            },
            TitleBlockGridCell {
                row: 2,
                col: 1,
                rowspan: 3,
                colspan: 4,
                area_ratio: 0.25,
                max_height: 5.5,
                text: "MAIN FLOOR PLAN".to_string(),
            },
        ];
        let grid = vec![
            vec!["A-101".to_string()],
            vec!["".to_string()],
            vec!["".to_string(), "MAIN FLOOR PLAN".to_string()],
        ];
        let empty = HashSet::new();
        let cand = score_title_block_cells(&TitleBlockScoreInputs {
            grid: &grid,
            cells: &cells,
            n_rows: 5,
            n_cols: 5,
            tb_bbox: [0.0, 0.0, 100.0, 50.0],
            texts: &[],
            captured_non_title: &empty,
            use_domain_exclusions: false,
        });
        let cand = cand.expect("expected prominent title block cell candidate");
        assert_eq!(cand.text, "MAIN FLOOR PLAN");
        assert_eq!(cand.cell, [2, 1]);
    }

    #[test]
    fn test_protocol_title_block_uses_primary_font_for_attrib_rebar_and_cjk() {
        let mut doc = CadDocument::new();
        doc.header.code_page = "ANSI_936".to_string();

        let mut ts = acadrust::tables::TextStyle::new("TB_REBAR");
        ts.font_file = "tssdeng.shx".to_string();
        ts.big_font_file = "hztxt.shx".to_string();
        let _ = doc.text_styles.add(ts);

        let mut br = acadrust::tables::BlockRecord::new("TB_BLK");
        br.handle = doc.allocate_handle();
        let _ = doc.block_records.add(br);

        let mut ins = acadrust::entities::Insert::new("TB_BLK", acadrust::types::Vector3::ZERO);
        ins.common.handle = doc.allocate_handle();
        ins.common.layer = "0".to_string();

        let mut att_title = acadrust::entities::AttributeEntity::default();
        att_title.common.handle = doc.allocate_handle();
        att_title.common.layer = "0".to_string();
        att_title.tag = "DRAWING_TITLE".to_string();
        att_title.value = "%%13012 \\U+6881\\U+914D\\U+7B4B\\U+56FE".to_string();
        att_title.text_style = "TB_REBAR".to_string();
        att_title.height = 5.0;
        att_title.insertion_point = acadrust::types::Vector3::new(10.0, 10.0, 0.0);

        let mut att_no = acadrust::entities::AttributeEntity::default();
        att_no.common.handle = doc.allocate_handle();
        att_no.common.layer = "0".to_string();
        att_no.tag = "DRAWING_NO".to_string();
        att_no.value = "S-101".to_string();
        att_no.text_style = "TB_REBAR".to_string();
        att_no.height = 3.5;
        att_no.insertion_point = acadrust::types::Vector3::new(10.0, 4.0, 0.0);

        ins.attributes.push(att_title);
        ins.attributes.push(att_no);
        let ent = EntityType::Insert(ins);

        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
        let layer_states = crate::build_layer_states(&doc);
        let text_style_fonts = crate::render::build_text_style_font_map(&doc);
        let blk_bboxes = HashMap::new();
        let ents = vec![&ent];

        let tb = extract_protocol_title_block(
            &doc,
            &decode_ctx,
            &ents,
            &layer_states,
            &text_style_fonts,
            &blk_bboxes,
            false,
            1.0,
            0.0,
            None,
        )
        .expect("expected protocol title block from INSERT ATTRIBs");
        let title = tb.drawing_title.as_deref().unwrap_or("");
        assert!(title.contains("Φ(Ⅰ)12"), "expected rebar glyph via primary font, got: {title}");
        assert!(title.contains("梁配筋图"), "expected CJK text via codepage, got: {title}");
        assert_eq!(tb.drawing_no.as_deref(), Some("S-101"));
    }

    #[test]
    fn pslg_clips_external_frame_segments_before_grid_budget() {
        let mut doc = CadDocument::new();
        let mut owned_ents: Vec<EntityType> = Vec::new();
        let mk_line = |doc: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64| -> EntityType {
            let mut ln = acadrust::entities::Line::default();
            ln.common.handle = doc.allocate_handle();
            ln.common.layer = "0".to_string();
            ln.start = acadrust::types::Vector3::new(x0, y0, 0.0);
            ln.end = acadrust::types::Vector3::new(x1, y1, 0.0);
            EntityType::Line(ln)
        };
        // 15,000 orthogonal segments outside the current frame [0..841, 0..594]
        // (simulating dense linework in 8 sibling frames of a multi-frame mosaic).
        for i in 0..15_000usize {
            let x = 1_500.0 + (i % 150) as f64 * 20.0;
            let y = (i / 150) as f64 * 15.0;
            owned_ents.push(mk_line(&mut doc, x, y, x + 12.0, y));
        }
        // Current frame outer border [0..841, 0..594] + 2x2 title block at bottom-right [641..841, 0..60].
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 841.0, 0.0),
            (841.0, 0.0, 841.0, 594.0),
            (841.0, 594.0, 0.0, 594.0),
            (0.0, 594.0, 0.0, 0.0),
            (641.0, 0.0, 841.0, 0.0),
            (641.0, 30.0, 841.0, 30.0),
            (641.0, 60.0, 841.0, 60.0),
            (641.0, 0.0, 641.0, 60.0),
            (711.0, 0.0, 711.0, 60.0),
            (841.0, 0.0, 841.0, 60.0),
        ] {
            owned_ents.push(mk_line(&mut doc, x0, y0, x1, y1));
        }
        let mk_txt = |x: f64, y: f64, h: f64, s: &str| TextItem {
            x,
            y,
            cx: x,
            cy: y,
            text: s.to_string(),
            etype: "TEXT".to_string(),
            layer: "0".to_string(),
            aci: 7,
            rgb: None,
            height: h,
            handle: None,
            visual_bbox: None,
        };
        let texts = vec![
            mk_txt(660.0, 45.0, 3.5, "DWG NO"),
            mk_txt(760.0, 45.0, 3.5, "A-101"),
            mk_txt(660.0, 15.0, 3.5, "SCALE"),
            mk_txt(760.0, 15.0, 3.5, "1:100"),
        ];
        let layer_states = crate::build_layer_states(&doc);
        let ent_refs: Vec<&EntityType> = owned_ents.iter().collect();
        let bb = BBoxDict {
            xmin: 0.0,
            ymin: 0.0,
            xmax: 841.0,
            ymax: 594.0,
            width: 841.0,
            height: 594.0,
        };
        let mut capped = false;
        let tb = extract_pslg_title_block_with_aliases(
            &PslgTitleBlockInput {
                doc: &doc,
                ents: &ent_refs,
                layer_states: &layer_states,
                texts: &texts,
                do_rot: false,
                cos_a: 1.0,
                sin_a: 0.0,
                sheet_bbox: Some(&bb),
            },
            None,
            &mut capped,
        )
        .expect("title block inside current frame must survive 15,000 external segments");
        assert!(
            !capped,
            "external sibling-frame segments must be clipped before hitting the 12,000 PSLG budget"
        );
        assert_eq!(tb.drawing_no.as_deref(), Some("A-101"));
        assert_eq!(tb.scale.as_deref(), Some("1:100"));
    }

    #[test]
    fn pslg_extracts_title_block_across_micro_and_gis_scales() {
        for &k in &[1e-4_f64, 1.0, 1e3, 1e7] {
            let mut doc = CadDocument::new();
            let mut owned_ents: Vec<EntityType> = Vec::new();
            let mk_line = |doc: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64| -> EntityType {
                let mut ln = acadrust::entities::Line::default();
                ln.common.handle = doc.allocate_handle();
                ln.common.layer = "0".to_string();
                ln.start = acadrust::types::Vector3::new(x0 * k, y0 * k, 0.0);
                ln.end = acadrust::types::Vector3::new(x1 * k, y1 * k, 0.0);
                EntityType::Line(ln)
            };
            for (x0, y0, x1, y1) in [
                (0.0, 0.0, 100.0, 0.0),
                (100.0, 0.0, 100.0, 70.0),
                (100.0, 70.0, 0.0, 70.0),
                (0.0, 70.0, 0.0, 0.0),
                (70.0, 0.0, 100.0, 0.0),
                (70.0, 10.0, 100.0, 10.0),
                (70.0, 20.0, 100.0, 20.0),
                (70.0, 0.0, 70.0, 20.0),
                (82.0, 0.0, 82.0, 20.0),
                (100.0, 0.0, 100.0, 20.0),
            ] {
                owned_ents.push(mk_line(&mut doc, x0, y0, x1, y1));
            }
            let mk_txt = |x: f64, y: f64, h: f64, s: &str| TextItem {
                x: x * k,
                y: y * k,
                cx: x * k,
                cy: y * k,
                text: s.to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                rgb: None,
                height: h * k,
                handle: None,
                visual_bbox: None,
            };
            let texts = vec![
                mk_txt(76.0, 15.0, 1.0, "DWG NO"),
                mk_txt(91.0, 15.0, 1.0, "M-01"),
                mk_txt(76.0, 5.0, 1.0, "SCALE"),
                mk_txt(91.0, 5.0, 1.0, "1:50"),
            ];
            let layer_states = crate::build_layer_states(&doc);
            let ent_refs: Vec<&EntityType> = owned_ents.iter().collect();
            let bb = BBoxDict {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 100.0 * k,
                ymax: 70.0 * k,
                width: 100.0 * k,
                height: 70.0 * k,
            };
            let mut capped = false;
            let tb = extract_pslg_title_block_with_aliases(
                &PslgTitleBlockInput {
                    doc: &doc,
                    ents: &ent_refs,
                    layer_states: &layer_states,
                    texts: &texts,
                    do_rot: false,
                    cos_a: 1.0,
                    sin_a: 0.0,
                    sheet_bbox: Some(&bb),
                },
                None,
                &mut capped,
            )
            .unwrap_or_else(|| panic!("PSLG title block failed at scale k={k}"));
            assert_eq!(tb.drawing_no.as_deref(), Some("M-01"), "k={k}");
            assert_eq!(tb.scale.as_deref(), Some("1:50"), "k={k}");
        }
    }
}
