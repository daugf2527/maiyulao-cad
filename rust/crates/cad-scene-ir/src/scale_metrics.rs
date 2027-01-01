//! Pure scale-metrics, dimension display/override resolution, and structured degradation
//! reason DTOs shared between L2 (`cad-scene-ir`) and L3 (`dimensions_scale`, `cad_protocol`).

use crate::doc_loader::ProbeInfo;
use crate::{
    detect_declared_unit_vote_from_texts, fidelity_ext, parse_dimpost_unit_to_m, DeclaredUnitVote,
};
use acadrust::{CadDocument, EntityType};
use serde::Serialize;

/// Round a floating-point output metric to 12 significant digits (scale-invariant).
pub use cad_kernel::geom2d::round_sig12;

/// Single source of truth for DIMENSION measurement, DIMLFAC/DIMPOST/DIMLUNIT style overrides,
/// and rendered display text across `inspect`, `query`, `audit`, `diff`, and `render`.
#[derive(Clone, Debug)]
pub struct EffectiveDim {
    pub measured_cad: f64,
    pub dimlfac_eff: f64,
    pub dimpost_eff: String,
    pub dimpost_from_header: bool,
    pub shown_numeric: f64,
    pub shown_text: String,
    pub blk_shown: String,
    pub override_raw: String,
    pub override_clean: String,
    pub angular: bool,
    pub is_explicit_override: bool,
}

pub fn resolve_dim_style_overrides(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
) -> (Option<f64>, String, i16) {
    cad_kernel::entity_geom::dimension::resolve_dim_style_overrides(doc, d)
}

pub fn resolve_dim_style_overrides_with_source(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
) -> (Option<f64>, String, i16, bool) {
    cad_kernel::entity_geom::dimension::resolve_dim_style_overrides_with_source(doc, d)
}

pub fn resolve_dimlfac_rs(doc: &CadDocument, d: &acadrust::entities::Dimension) -> Option<f64> {
    cad_kernel::entity_geom::dimension::resolve_dimlfac(doc, d)
}

/// Extract raw finite CAD measurement from a [`acadrust::entities::Dimension`], returning
/// `f64::NAN` ("empty measurement") when defpoints are non-finite or when DXF group 42 carries
/// AutoCAD's negative unmeasured sentinel (`actual_measurement < 0.0`) with zero defpoint span.
fn raw_dimension_measurement(d: &acadrust::entities::Dimension) -> f64 {
    use acadrust::entities::Dimension;
    let base = d.base();
    if !base.actual_measurement.is_finite() {
        return f64::NAN;
    }
    if let Dimension::Linear(dl) = d {
        if !(dl.first_point.x.is_finite()
            && dl.first_point.y.is_finite()
            && dl.first_point.z.is_finite()
            && dl.second_point.x.is_finite()
            && dl.second_point.y.is_finite()
            && dl.second_point.z.is_finite()
            && dl.rotation.is_finite())
        {
            return f64::NAN;
        }
    }
    let m = d.measurement();
    if !m.is_finite() || (base.actual_measurement < 0.0 && m == 0.0) {
        f64::NAN
    } else {
        m
    }
}

/// Canonical numeric formatter for dimension measurements (`#48`):
/// rounds to 4 decimal places with trailing-zero / decimal-point stripping, snaps near-integers,
/// normalizes `-0`, and returns `""` for non-finite (empty) measurements.
///
/// This is a style-free number formatter. Display text of a block-less linear dimension comes
/// from its resolved `DimStyle` instead (see `effective_dim`, #1146).
pub fn format_dimension_number(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let r = (value * 10_000.0).round() / 10_000.0;
    let r = if r.abs() < 1e-12 { 0.0 } else { r };
    if (r - r.round()).abs() < 1e-9 && r.abs() < 1e15 {
        format!("{}", r.round() as i64)
    } else {
        let s = format!("{:.4}", r);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" || trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Canonical `<>` placeholder and `DIMPOST` interpolation (`#48`).
///
/// Empty/non-finite measurements produce `""` for `base_num` and replace every `<>` token with
/// `""` (never leaving literal `"<>"` or `"NaN"` in output).
pub fn resolve_dimension_override_text(
    override_clean: &str,
    shown_numeric: f64,
    dimpost_eff: &str,
) -> String {
    let base_num = format_dimension_number(shown_numeric);
    let post_clean = dimpost_eff.trim();
    let with_post = if !post_clean.is_empty() && post_clean != "." && !base_num.is_empty() {
        if post_clean.contains("<>") {
            post_clean.replace("<>", &base_num)
        } else {
            format!("{base_num}{post_clean}")
        }
    } else {
        base_num
    };
    if override_clean.is_empty() {
        with_post
    } else if override_clean.contains("<>") {
        override_clean.replace("<>", &with_post)
    } else {
        override_clean.to_string()
    }
}

/// Single canonical dimension display-text resolver (`#48`).
pub fn resolve_dimension_text(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    insert_scale: f64,
) -> String {
    effective_dim(doc, d, insert_scale).shown_text
}

#[derive(Clone, Copy, Default)]
struct DimZeros {
    feet: bool,
    inches: bool,
    leading: bool,
    trailing: bool,
}

fn dim_zeros(dimzin: i16) -> DimZeros {
    // DIMZIN low bits follow DXF group 78: 0 suppress neither, 1 suppress both,
    // 2 suppress inches, 3 suppress feet; bits 4 and 8 suppress leading/trailing zeros.
    let (feet, inches) = match dimzin & 3 {
        0 => (true, true),
        1 => (false, false),
        2 => (false, true),
        _ => (true, false),
    };
    DimZeros {
        feet,
        inches,
        leading: dimzin & 4 != 0,
        trailing: dimzin & 8 != 0,
    }
}

fn dim_signed(negative: bool, text: String) -> String {
    let rounds_to_zero = text.contains('0') && !text.contains(|c: char| matches!(c, '1'..='9'));
    if negative && !rounds_to_zero {
        format!("-{text}")
    } else {
        text
    }
}

fn dim_decimal_text(x: f64, prec: usize, z: DimZeros, ds: char) -> String {
    let m = 10f64.powi(prec as i32);
    let mut s = format!("{:.*}", prec, (x * m).round() / m);
    if z.trailing && s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if z.leading && s.starts_with("0.") {
        s.remove(0);
    }
    let (int, frac) = s.split_at(s.find('.').unwrap_or(s.len()));
    format!("{int}{}", frac.replacen('.', &ds.to_string(), 1))
}

fn dim_fraction(x: f64, prec: usize) -> Option<(i64, i64, i64)> {
    let den = 1i64 << prec.min(8);
    let scaled = (x * den as f64).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > i64::MAX as f64 {
        return None;
    }
    let n = scaled as i64;
    let (whole, mut num, mut den) = (n / den, n % den, den);
    while num != 0 && num % 2 == 0 {
        num /= 2;
        den /= 2;
    }
    Some((whole, num, den))
}

/// Format a non-angular length for the non-decimal `DIMLUNIT` families, mirroring the renderer's
/// `format_dimension_value` math (scientific=1, engineering=3, architectural=4, fractional=5).
/// Stacked fractions keep MTEXT `\S..;` syntax; the caller strips formatting to plain text.
fn format_dim_linear_units(
    v: f64,
    mode: i16,
    prec: usize,
    z: DimZeros,
    ds: char,
    frac_format: i16,
) -> String {
    let a = v.abs();
    let fmt_frac = |num: i64, den: i64| match frac_format {
        0 => format!("\\S{num}/{den};"),
        1 => format!("\\S{num}#{den};"),
        _ => format!("{num}/{den}"),
    };
    let text = match mode {
        1 => {
            let mut e = if a > 0.0 { a.log10().floor() as i32 } else { 0 };
            let scaled = |e: i32| {
                let k = prec as i32 - e;
                if k >= 0 {
                    (a * 10f64.powi(k)).round()
                } else {
                    (a / 10f64.powi(-k)).round()
                }
            };
            let mut n = scaled(e);
            if n >= 10f64.powi(prec as i32 + 1) {
                e += 1;
                n = scaled(e);
            }
            let digits = format!("{:0width$.0}", n, width = prec + 1);
            let m = if prec == 0 {
                digits
            } else {
                let mut chars = digits.chars();
                match chars.next() {
                    Some(first) => format!("{first}{ds}{}", chars.as_str()),
                    None => digits,
                }
            };
            format!("{m}E{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
        }
        3 => {
            let m = 10f64.powi(prec as i32);
            let total = (a * m).round() / m;
            let feet = (total / 12.0).trunc();
            let inches = total - feet * 12.0;
            if z.feet && feet == 0.0 {
                format!("{}\"", dim_decimal_text(inches, prec, z, ds))
            } else if z.inches && inches == 0.0 {
                format!("{feet}'")
            } else {
                format!("{feet}'-{}\"", dim_decimal_text(inches, prec, z, ds))
            }
        }
        4 => match dim_fraction(a, prec) {
            Some((inches, num, den)) => {
                let (feet, inch) = (inches / 12, inches % 12);
                let frac = if num != 0 {
                    fmt_frac(num, den)
                } else {
                    String::new()
                };
                let inch_text = |drop_zero: bool| match (inch, frac.is_empty()) {
                    (0, false) if drop_zero => frac.clone(),
                    (i, false) => format!("{i} {frac}"),
                    (i, true) => i.to_string(),
                };
                if z.feet && feet == 0 {
                    format!("{}\"", inch_text(true))
                } else if z.inches && inch == 0 && num == 0 {
                    format!("{feet}'")
                } else {
                    format!("{feet}'-{}\"", inch_text(false))
                }
            }
            None => dim_decimal_text(a, prec, z, ds),
        },
        5 => match dim_fraction(a, prec) {
            Some((whole, num, den)) => match (whole, num) {
                (w, 0) => format!("{w}"),
                (0, n) => fmt_frac(n, den),
                (w, n) => format!("{w} {}", fmt_frac(n, den)),
            },
            None => dim_decimal_text(a, prec, z, ds),
        },
        _ => dim_decimal_text(a, prec, z, ds),
    };
    dim_signed(v < 0.0, text)
}

/// Format a block-less non-angular dimension from its already-scaled numeric value and resolved
/// `DimStyle` (DIMLUNIT/DIMDEC/DIMFRAC/DIMZIN/DIMDSEP/DIMRND/DIMPOST), without constructing or
/// exploding a temporary `CadDocument`. Every `DIMLUNIT` family goes through here, the decimal
/// ones (2, 6) included, so `query`/`inspect` show the same value the renderer draws (#776, #1146).
/// An associative override (`A<>B`) wraps the formatted value the same way the renderer does.
fn format_blockless_dimension_text(
    shown_numeric: f64,
    style: &acadrust::tables::DimStyle,
    dimpost_eff: &str,
    override_clean: &str,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<String> {
    if !shown_numeric.is_finite() {
        return None;
    }
    let mut value = shown_numeric;
    if style.dimrnd.is_finite() && style.dimrnd > 0.0 {
        value = (value / style.dimrnd).round() * style.dimrnd;
    }
    let prec = style.dimdec.clamp(0, 12) as usize;
    let ds = if style.dimdsep == 44 { ',' } else { '.' };
    let mut text = format_dim_linear_units(
        value,
        style.dimlunit,
        prec,
        dim_zeros(style.dimzin),
        ds,
        style.dimfrac,
    );
    // Same DIMPOST rule as `resolve_dimension_override_text`. Radius/diameter glyph prefixes are
    // deliberately not added here, so non-decimal styles keep the same prefix behavior as the
    // default decimal path (#776 review).
    if !dimpost_eff.is_empty() {
        text = if dimpost_eff.contains("<>") {
            dimpost_eff.replace("<>", &text)
        } else {
            format!("{text}{dimpost_eff}")
        };
    }
    let plain = decode_ctx.strip_mtext(&text, "");
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(if override_clean.contains("<>") {
        override_clean.replace("<>", trimmed)
    } else {
        trimmed.to_string()
    })
}

/// Stretch of the local measurement axis under the accumulated 2D INSERT.
/// A linear dimension measures along its rotation even when the extension
/// points are offset. An aligned dimension measures along the span itself.
/// An ordinate measures along one local axis, independent of its leader.
pub fn dimension_insert_scale(
    d: &acadrust::entities::Dimension,
    mat: &cad_kernel::KernelMat2D,
) -> f64 {
    use acadrust::entities::Dimension;
    if mat.is_conformal() {
        return mat.scale_est();
    }
    let span_axis = |from: acadrust::Vector3, to: acadrust::Vector3| {
        let dx = to.x - from.x;
        let dy = to.y - from.y;
        let span = dx.hypot(dy);
        (span.is_finite() && span > 0.0).then(|| (dx / span, dy / span))
    };
    let axis = match d {
        Dimension::Linear(linear) => Some((linear.rotation.cos(), linear.rotation.sin())),
        Dimension::Ordinate(ordinate) => {
            let (x, y) = ordinate.local_axes();
            let axis = if ordinate.is_ordinate_type_x { x } else { y };
            Some((axis.x, axis.y))
        }
        Dimension::Aligned(a) => span_axis(a.first_point, a.second_point),
        // These measurements use the distance between two WCS points. A 2D
        // matrix only describes their full stretch when the span is planar.
        Dimension::Radius(r) if r.angle_vertex.z == r.definition_point.z => {
            span_axis(r.angle_vertex, r.definition_point)
        }
        Dimension::Diameter(d) if d.angle_vertex.z == d.definition_point.z => {
            span_axis(d.angle_vertex, d.definition_point)
        }
        _ => None,
    };
    let Some((ux, uy)) = axis else {
        return mat.scale_est();
    };
    let (wx, wy) = mat.apply_vec(ux, uy);
    let scale = wx.hypot(wy);
    if scale.is_finite() { scale } else { mat.scale_est() }
}

pub fn effective_dim(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    insert_scale: f64,
) -> EffectiveDim {
    let base = d.base();
    let angular = base.is_angular();
    let sc = insert_scale.abs().max(1e-12);
    // Note: acadrust `Dimension::measurement()` ALREADY returns degrees for angular dimensions.
    let raw_meas = raw_dimension_measurement(d);
    let measured_cad = if angular {
        raw_meas
    } else if raw_meas.is_finite() {
        raw_meas * sc
    } else {
        raw_meas
    };

    let (dimlfac_opt, dimpost_eff, _dimlunit_eff, dimpost_from_header) =
        resolve_dim_style_overrides_with_source(doc, d);
    let dimlfac_eff = if angular {
        1.0
    } else {
        dimlfac_opt.unwrap_or(1.0)
    };
    let shown_numeric = if angular {
        measured_cad
    } else {
        measured_cad * dimlfac_eff
    };

    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let override_raw = decode_ctx.decode_text(&base.text, "").trim().to_string();
    let override_clean = decode_ctx.strip_mtext(&base.text, "").trim().to_string();
    // `<>` is the measurement token as typed in the stored text or as the MTEXT shows it. The
    // plain-string decode in `override_raw` reads `\\U+003C>` (an escaped backslash, then text)
    // as `\<>`, so it never decides association.
    let has_assoc = base.text.contains("<>") || override_clean.contains("<>");
    let is_explicit_override = !override_clean.is_empty() && !has_assoc;

    let mut blk_shown = String::new();
    let bname = base.block_name.trim();
    if !bname.is_empty() {
        if let Some(dbr) = cad_kernel::resolve_block_record(doc, bname) {
            for &dh in &dbr.entity_handles {
                if let Some(de) = doc.get_entity(dh) {
                    match de {
                        EntityType::MText(m) => {
                            let s = decode_ctx.strip_mtext(&m.value, "");
                            if !s.is_empty() {
                                blk_shown = s;
                                break;
                            }
                        }
                        EntityType::Text(t) => {
                            let s = decode_ctx.decode_text(&t.value, "").trim().to_string();
                            if !s.is_empty() {
                                blk_shown = s;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let formatted_from_formula =
        resolve_dimension_override_text(&override_clean, shown_numeric, &dimpost_eff);

    // Non-angular block-less dimensions format from the resolved style (DIMRND, DIMDEC, DIMZIN,
    // DIMDSEP, DIMLUNIT, DIMFRAC) so the shown value matches what the renderer draws for the same
    // entity (#776, #1146). This covers every `DIMLUNIT`, the decimal families included, just as
    // the renderer's formatter does. Angular dimensions use `DIMADEC`/`DIMAZIN` instead and keep
    // the trimmed-number path below.
    let formatted_from_style = if !angular && blk_shown.is_empty() && !is_explicit_override {
        let style = cad_kernel::entity_geom::dimension::resolve_dim_style(doc, d);
        format_blockless_dimension_text(
            shown_numeric,
            &style,
            &dimpost_eff,
            &override_clean,
            &decode_ctx,
        )
    } else {
        None
    };

    let shown_text = if is_explicit_override {
        override_clean.clone()
    } else if !blk_shown.is_empty() && !blk_shown.contains("<>") {
        blk_shown.clone()
    } else if blk_shown.contains("<>") {
        resolve_dimension_override_text(&blk_shown, shown_numeric, &dimpost_eff)
    } else if let Some(formatted) = formatted_from_style {
        formatted
    } else {
        formatted_from_formula
    };

    EffectiveDim {
        measured_cad,
        dimlfac_eff,
        dimpost_eff,
        dimpost_from_header,
        shown_numeric,
        shown_text,
        blk_shown,
        override_raw,
        override_clean,
        angular,
        is_explicit_override,
    }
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

/// Parse a metric length expression (`mm`, `cm`, `m`, `km`) into millimeters.
pub fn parse_metric_length_to_mm(raw: &str) -> Option<f64> {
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

/// Parse an explicit physical length string that MUST carry an explicit unit suffix
/// (`10'-0"`, `1/2"`, `2000mm`, `12.5m`, `50cm`) into `(numeric_value, meters_per_unit)`.
/// Never guesses from unitless text or "first positive number" (eliminating `2X <>` bugs).
pub fn parse_explicit_dim_value_and_unit_m(raw: &str) -> Option<(f64, f64)> {
    let mut s = raw.trim();
    if s.is_empty() || s.contains('°') || s.to_ascii_lowercase().contains("%%d") {
        return None;
    }
    if let Some((lhs, rhs)) = s.split_once('=') {
        let lhs_t = lhs.trim();
        if !lhs_t.is_empty()
            && lhs_t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
            && lhs_t.chars().any(|c| c.is_ascii_alphabetic())
        {
            s = rhs.trim();
        }
    }
    if let Some(inches) = parse_imperial_feet_inches_to_inches(s) {
        if inches.is_finite() && inches > 0.0 {
            return Some((inches, 0.0254));
        }
    }
    if let Some(mm) = parse_metric_length_to_mm(s) {
        if mm.is_finite() && mm > 0.0 {
            return Some((mm, 0.001));
        }
    }
    None
}

/// Check whether a non-unity `DIMLFAC` matches a standard unit-conversion multiplier
/// (`10^k`, `25.4^{±1}`, `304.8^{±1}`, `12^{±1}`, `2.54^{±1}`), which is physically ambiguous
/// between drawing scale and display-unit conversion unless corroborated by independent evidence.
pub fn is_standard_unit_conversion_factor(f: f64) -> bool {
    if !f.is_finite() || f <= 0.0 || (f - 1.0).abs() <= 1e-3 {
        return false;
    }
    const FACTORS: &[f64] = &[
        1e-6,
        1e-3,
        1e-2,
        1e-1,
        10.0,
        100.0,
        1000.0,
        1e6,
        12.0,
        1.0 / 12.0,
        25.4,
        1.0 / 25.4,
        2.54,
        1.0 / 2.54,
        0.0254,
        1.0 / 0.0254,
        304.8,
        1.0 / 304.8,
        0.3048,
        1.0 / 0.3048,
    ];
    FACTORS
        .iter()
        .any(|&cand| (f - cand).abs() / cand <= 1e-3)
}

/// Protocol-derived dimension scale sample for dimensional-homogeneity `m_per_cad` resolution.
#[derive(Clone, Debug)]
pub struct DimScaleSample {
    pub bbox: [f64; 4],
    pub dimlfac: f64,
    pub dimpost_unit_to_m: Option<f64>,
    pub explicit_m_per_cad: Option<f64>,
}

pub fn extract_dim_scale_sample(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    bbox: [f64; 4],
    scale_est: f64,
) -> Option<DimScaleSample> {
    let eff = effective_dim(doc, d, scale_est);
    if eff.angular || !eff.measured_cad.is_finite() || eff.measured_cad.abs() <= 1e-12 {
        return None;
    }
    let meas = eff.measured_cad.abs();
    let dimpost_unit_to_m = if eff.dimpost_from_header {
        None
    } else {
        parse_dimpost_unit_to_m(&eff.dimpost_eff)
    };
    if eff.is_explicit_override {
        let (val, u_m) = parse_explicit_dim_value_and_unit_m(&eff.override_clean)?;
        let em = (val * u_m) / meas;
        return (em.is_finite() && em > 1e-9 && em < 1e6).then_some(DimScaleSample {
            bbox,
            dimlfac: eff.dimlfac_eff,
            dimpost_unit_to_m,
            explicit_m_per_cad: Some(em),
        });
    }
    let explicit_m_per_cad = (dimpost_unit_to_m.is_none() && !eff.blk_shown.is_empty())
        .then(|| parse_explicit_dim_value_and_unit_m(&eff.blk_shown))
        .flatten()
        .map(|(val, u_m)| (val * u_m) / meas)
        .filter(|&em| em.is_finite() && em > 1e-9 && em < 1e6);
    if !eff.dimlfac_eff.is_finite() || eff.dimlfac_eff <= 1e-6 || eff.dimlfac_eff >= 1e7 {
        return None;
    }
    Some(DimScaleSample {
        bbox,
        dimlfac: eff.dimlfac_eff,
        dimpost_unit_to_m,
        explicit_m_per_cad,
    })
}

pub fn dim_calibration_ratio(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    scale_est: f64,
) -> Option<f64> {
    extract_dim_scale_sample(doc, d, [0.0; 4], scale_est).map(|s| s.dimlfac)
}

#[derive(Serialize, Clone, Debug)]
pub struct CalibratedScale {
    pub value: f64,
    pub n_dims: usize,
    pub spread: f64,
    pub confidence: &'static str,
}

#[derive(Serialize, Clone, Debug)]
pub struct UnitMismatchWarning {
    pub header_insunits: i16,
    pub header_unit: String,
    pub declared_unit: String,
    pub header_scale_to_m: f64,
    pub declared_scale_to_m: f64,
    pub suggested_length_scale_to_m: f64,
    pub suggested_area_scale_to_m2: f64,
    pub area_ratio_vs_header: f64,
    pub evidence: String,
    pub message: String,
}

/// Extract an explicit drawing-level unit declaration from text notes, regardless of `$INSUNITS`.
pub fn detect_declared_unit_from_texts<'a>(
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<(i16, &'static str, f64, f64, String)> {
    match detect_declared_unit_vote_from_texts(texts, true) {
        DeclaredUnitVote::Verified {
            code,
            name,
            len_to_m,
            area_to_m2,
            evidence,
        } => Some((code, name, len_to_m, area_to_m2, evidence)),
        _ => None,
    }
}

pub fn detect_unit_mismatch_from_texts<'a>(
    header_insunits: i16,
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<UnitMismatchWarning> {
    let (decl_code, decl_name, decl_len_m, decl_area_m2, evidence) =
        detect_declared_unit_from_texts(texts)?;
    if decl_code == header_insunits {
        return None;
    }
    let (hdr_name, _, hdr_to_m) = cad_plugin_api::rule_pack::insertion_unit(header_insunits)?;
    let hdr_name = hdr_name.to_ascii_lowercase();
    let hdr_area_m2 = hdr_to_m * hdr_to_m;
    let ratio = decl_area_m2 / hdr_area_m2;
    let message = format!(
        "Drawing notes declare unit '{decl_name}', conflicting with header $INSUNITS={header_insunits} ({hdr_name}). Reported m² values using $INSUNITS differ by {ratio:.4}x; multiply length by {decl_len_m} and area by {decl_area_m2} for true meters/m²."
    );
    Some(UnitMismatchWarning {
        header_insunits,
        header_unit: hdr_name,
        declared_unit: decl_name.to_string(),
        header_scale_to_m: hdr_to_m,
        declared_scale_to_m: decl_len_m,
        suggested_length_scale_to_m: decl_len_m,
        suggested_area_scale_to_m2: decl_area_m2,
        area_ratio_vs_header: ratio,
        evidence,
        message,
    })
}

/// Compute protocol `DIMLFAC` summary `{value, n_dims, spread, confidence}` from linear samples.
pub fn compute_calibrated_scale_from_ratios(raw_ratios: &[f64]) -> Option<CalibratedScale> {
    let mut ratios: Vec<f64> = raw_ratios
        .iter()
        .copied()
        .filter(|&r| r.is_finite() && r > 1e-6 && r < 1e7)
        .collect();
    if ratios.is_empty() {
        return None;
    }
    ratios.sort_by(f64::total_cmp);
    let n = ratios.len();
    let median = if n % 2 == 1 {
        ratios[n / 2]
    } else {
        0.5 * (ratios[n / 2 - 1] + ratios[n / 2])
    };
    if !median.is_finite() || median <= 1e-12 {
        return None;
    }
    let mut rel_devs: Vec<f64> = ratios
        .iter()
        .map(|&r| (r - median).abs() / median)
        .collect();
    rel_devs.sort_by(f64::total_cmp);
    let spread = rel_devs[n - 1];
    let confidence = if spread <= 0.05 { "medium" } else { "low" };
    Some(CalibratedScale {
        value: round_sig12(median),
        n_dims: n,
        spread: round_sig12(spread),
        confidence,
    })
}

/// Per-zone scale partition emitted when ModelSpace mixes multiple `DIMLFAC` clusters (`V6-03`).
#[derive(Debug, Clone, Serialize)]
pub struct ScaleZoneRow {
    pub cluster_id: usize,
    pub bbox: [f64; 4],
    pub dimlfac: f64,
    pub dim_count: usize,
    pub net_area_cad: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_area_m2: Option<f64>,
}

/// Count distinct relative scale modes (5% clustering gap) in `ratios`.
pub fn count_distinct_scale_modes(ratios: &[f64]) -> usize {
    let mut vals: Vec<f64> = ratios
        .iter()
        .copied()
        .filter(|&r| r.is_finite() && r > 1e-6 && r < 1e7)
        .collect();
    if vals.is_empty() {
        return 0;
    }
    vals.sort_by(f64::total_cmp);
    let mut modes = 1usize;
    let mut prev = vals[0];
    for &v in vals.iter().skip(1) {
        if (v - prev) / prev.max(1e-12) > 0.05 {
            modes += 1;
            prev = v;
        }
    }
    modes
}

/// Partition multi-scale ModelSpace closed loops into `ScaleZoneRow`s by nearest `DIMLFAC` cluster.
pub fn compute_scale_zones_for_loops(
    samples: &[DimScaleSample],
    rows: &[crate::scene_ir::ClosedLoopRow],
    header_insunits: i16,
    header_to_m: Option<f64>,
    declared_unit_vote: &DeclaredUnitVote,
    scale_arg: Option<f64>,
) -> Vec<ScaleZoneRow> {
    let area_scale = scale_arg.map_or(1.0, |f| f * f);
    if samples.len() < 2 {
        return Vec::new();
    }
    let mut sorted_idx: Vec<usize> = (0..samples.len())
        .filter(|&i| samples[i].dimlfac.is_finite() && samples[i].dimlfac > 1e-6)
        .collect();
    sorted_idx.sort_by(|&a, &b| samples[a].dimlfac.total_cmp(&samples[b].dimlfac));
    if sorted_idx.is_empty() {
        return Vec::new();
    }
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    let mut current: Vec<usize> = vec![sorted_idx[0]];
    let mut prev_val = samples[sorted_idx[0]].dimlfac;
    for &idx in sorted_idx.iter().skip(1) {
        let cur_val = samples[idx].dimlfac;
        if (cur_val - prev_val) / prev_val.max(1e-12) > 0.05 {
            clusters.push(std::mem::replace(&mut current, vec![idx]));
        } else {
            current.push(idx);
        }
        prev_val = cur_val;
    }
    clusters.push(current);
    if clusters.len() < 2 {
        return Vec::new();
    }
    struct ClusterMeta<'a> {
        dimlfac: f64,
        dim_count: usize,
        dim_bbox: [f64; 4],
        display_bbox: [f64; 4],
        assigned_rows: Vec<&'a crate::scene_ir::ClosedLoopRow>,
    }
    let mut metas: Vec<ClusterMeta<'_>> = clusters
        .into_iter()
        .map(|idxs| {
            let mid = samples[idxs[idxs.len() / 2]].dimlfac;
            let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            for &i in &idxs {
                let sb = samples[i].bbox;
                bb[0] = bb[0].min(sb[0]);
                bb[1] = bb[1].min(sb[1]);
                bb[2] = bb[2].max(sb[2]);
                bb[3] = bb[3].max(sb[3]);
            }
            ClusterMeta {
                dimlfac: mid,
                dim_count: idxs.len(),
                dim_bbox: bb,
                display_bbox: bb,
                assigned_rows: Vec::new(),
            }
        })
        .collect();
    metas.sort_by(|a, b| {
        a.dim_bbox[0]
            .total_cmp(&b.dim_bbox[0])
            .then_with(|| a.dim_bbox[1].total_cmp(&b.dim_bbox[1]))
            .then_with(|| b.dim_count.cmp(&a.dim_count))
    });
    let box_dist = |a: [f64; 4], b: [f64; 4]| -> f64 {
        let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0.0);
        let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0.0);
        dx.hypot(dy)
    };
    let box_contains_center = |outer: [f64; 4], inner: [f64; 4]| -> bool {
        let cx = 0.5 * (inner[0] + inner[2]);
        let cy = 0.5 * (inner[1] + inner[3]);
        cx >= outer[0] && cx <= outer[2] && cy >= outer[1] && cy <= outer[3]
    };
    for row in rows {
        if !row.area.is_finite() || row.area <= 0.0 {
            continue;
        }
        let enclosed_clusters = metas
            .iter()
            .filter(|cm| box_contains_center(row.bbox, cm.dim_bbox))
            .count();
        if enclosed_clusters >= 2 {
            continue;
        }
        let mut best_c = 0usize;
        let mut best_d = f64::INFINITY;
        for (ci, cm) in metas.iter().enumerate() {
            let d = box_dist(row.bbox, cm.dim_bbox);
            if d < best_d {
                best_d = d;
                best_c = ci;
            }
        }
        metas[best_c].assigned_rows.push(row);
        metas[best_c].display_bbox[0] = metas[best_c].display_bbox[0].min(row.bbox[0]);
        metas[best_c].display_bbox[1] = metas[best_c].display_bbox[1].min(row.bbox[1]);
        metas[best_c].display_bbox[2] = metas[best_c].display_bbox[2].max(row.bbox[2]);
        metas[best_c].display_bbox[3] = metas[best_c].display_bbox[3].max(row.bbox[3]);
    }
    let base_to_m = match declared_unit_vote {
        DeclaredUnitVote::Conflicting(_) => None,
        DeclaredUnitVote::Verified { len_to_m, .. } => Some(*len_to_m),
        DeclaredUnitVote::Unspecified => {
            if header_insunits != 0 {
                header_to_m
            } else {
                None
            }
        }
    };
    metas
        .into_iter()
        .enumerate()
        .map(|(cid, cm)| {
            let net_cad = crate::scene_ir::compute_net_area_for_closed_loop_rows(&cm.assigned_rows)
                .map(|area| area * area_scale);
            // Zones are an independent DIMLFAC conversion and obey the same manual-scale
            // guard as the drawing-wide total.
            let eff_m = base_to_m
                .map(|bm| bm * cm.dimlfac)
                .filter(|&m| scale_arg.is_none_or(|f| !manual_scale_stacks(f, m, header_to_m)));
            let m2 = eff_m.zip(net_cad).map(|(m, net_cad)| round_sig12(net_cad * m * m));
            ScaleZoneRow {
                cluster_id: cid,
                bbox: [
                    round_sig12(cm.display_bbox[0]),
                    round_sig12(cm.display_bbox[1]),
                    round_sig12(cm.display_bbox[2]),
                    round_sig12(cm.display_bbox[3]),
                ],
                dimlfac: round_sig12(cm.dimlfac),
                dim_count: cm.dim_count,
                net_area_cad: net_cad.map(round_sig12),
                net_area_m2: m2,
            }
        })
        .collect()
}

pub fn median_f64(vals: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = vals.iter().copied().filter(|x| x.is_finite() && *x > 0.0).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        0.5 * (v[n / 2 - 1] + v[n / 2])
    })
}

/// Parameter bundle for [`resolve_m_per_cad`].
#[derive(Debug, Clone, Copy, Default)]
pub struct UnitResolveInput<'a> {
    pub explicit_to_m: Option<f64>,
    pub scale_arg: Option<f64>,
    pub header_insunits: i16,
    pub header_to_m: Option<f64>,
    pub raw_unit_mismatch: Option<&'a UnitMismatchWarning>,
    pub declared_note_to_m: Option<f64>,
    pub samples: &'a [DimScaleSample],
    pub fallback_calibrated: Option<&'a CalibratedScale>,
}

/// Physical law: `L_meters = L_cad * m_per_cad`, `A_m2 = A_cad * m_per_cad^2`.
/// Returns `(m_per_cad, refined_calibrated_scale, scale_source, unavailable_reason, emit_unit_warn)`.
pub fn resolve_m_per_cad(
    input: &UnitResolveInput<'_>,
) -> (
    Option<f64>,
    Option<CalibratedScale>,
    String,
    Option<String>,
    bool,
) {
    let vote = match input.declared_note_to_m {
        Some(len_to_m) => DeclaredUnitVote::Verified {
            code: 0,
            name: "note",
            len_to_m,
            area_to_m2: len_to_m * len_to_m,
            evidence: String::new(),
        },
        None => DeclaredUnitVote::Unspecified,
    };
    resolve_m_per_cad_with_vote(
        input.explicit_to_m,
        input.scale_arg,
        input.header_insunits,
        input.header_to_m,
        input.raw_unit_mismatch,
        &vote,
        input.samples,
        input.fallback_calibrated,
    )
}

/// Scope at which a degradation event applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradedScope {
    Document,
    Scene,
    Viewport,
}

/// Structured machine-readable classification of degradation causes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradedReasonKind {
    MissingXrefs,
    XrefBlockedBySandbox,
    XrefCycleTruncated,
    DwgSkippedUnknownObjects,
    UnresolvedBlockRecords,
    UnresolvedBlockRefs,
    /// Entities with non-finite or out-of-range (`> MAX_SAFE_COORD`) coordinates, radii,
    /// angles or bulges (`ProbeInfo.invalid_entities`). They carry no defined geometry, so
    /// every consumer excludes them and any total built without them is incomplete.
    InvalidCoordinates,
    MemoryBudgetExceeded,
    DegradedSplineGeometry,
    SceneTruncated,
    SkippedSceneInputs,
    LoopNodingBudgetExceeded,
    LoopCycleStepLimitReached,
    ConicOverlayPointBudget,
    UnresolvedCurveContainment,
    NonPlanViewport,
    PerspectiveViewport,
    Other,
}

impl DegradedReasonKind {
    pub fn classify(raw: &str) -> Self {
        if raw.starts_with("missing_xrefs(") {
            Self::MissingXrefs
        } else if raw.starts_with("xref_blocked_by_sandbox(") {
            Self::XrefBlockedBySandbox
        } else if raw.starts_with("xref_cycle_truncated(") {
            Self::XrefCycleTruncated
        } else if raw.starts_with("dwg_skipped_unknown_objects(") {
            Self::DwgSkippedUnknownObjects
        } else if raw.starts_with("unresolved_block_refs(") {
            Self::UnresolvedBlockRefs
        } else if raw.starts_with("unresolved_block_records(") {
            Self::UnresolvedBlockRecords
        } else if raw.starts_with("invalid_coordinates(") {
            Self::InvalidCoordinates
        } else if raw.contains("ResourceLimitExceeded") {
            Self::MemoryBudgetExceeded
        } else if raw.contains("spline") {
            Self::DegradedSplineGeometry
        } else if raw.starts_with("skipped_scene_inputs(") {
            Self::SkippedSceneInputs
        } else if raw.contains("scene_entity_limit_truncated")
            || raw.contains("block_depth_truncated")
            || raw.starts_with("block_cycle_refs(")
            || raw.starts_with("minsert_grid_clamped(")
        {
            Self::SceneTruncated
        } else if raw.contains("unresolved_curve_containment") {
            Self::UnresolvedCurveContainment
        } else if raw.contains("conic_overlay_point_budget") {
            Self::ConicOverlayPointBudget
        } else if raw.contains("loop_noding_budget_exceeded")
            || raw.contains("viewport_model_loops_incomplete")
        {
            Self::LoopNodingBudgetExceeded
        } else if raw.contains("loop_cycle") {
            Self::LoopCycleStepLimitReached
        } else if raw == "non_plan_viewport" {
            Self::NonPlanViewport
        } else if raw == "perspective_viewport" {
            Self::PerspectiveViewport
        } else {
            Self::Other
        }
    }

    #[inline]
    pub fn scope(self) -> DegradedScope {
        match self {
            Self::MissingXrefs
            | Self::XrefBlockedBySandbox
            | Self::XrefCycleTruncated
            | Self::DwgSkippedUnknownObjects
            | Self::UnresolvedBlockRecords
            | Self::InvalidCoordinates => DegradedScope::Document,
            Self::NonPlanViewport | Self::PerspectiveViewport => DegradedScope::Viewport,
            Self::MemoryBudgetExceeded
            | Self::DegradedSplineGeometry
            | Self::UnresolvedBlockRefs
            | Self::SceneTruncated
            | Self::SkippedSceneInputs
            | Self::LoopNodingBudgetExceeded
            | Self::LoopCycleStepLimitReached
            | Self::ConicOverlayPointBudget
            | Self::UnresolvedCurveContainment
            | Self::Other => DegradedScope::Scene,
        }
    }

    /// Document-wide input defects, independent of the walked scene. Scene-scope defects such as
    /// `UnresolvedBlockRefs` and `SceneTruncated` are counted per walk and already withdraw net,
    /// gross and closed areas through the area engine's scene input degradations.
    #[inline]
    pub fn is_doc_completeness(self) -> bool {
        matches!(
            self,
            Self::MissingXrefs
                | Self::XrefBlockedBySandbox
                | Self::XrefCycleTruncated
                | Self::DwgSkippedUnknownObjects
                | Self::UnresolvedBlockRecords
                | Self::InvalidCoordinates
        )
    }

    #[inline]
    pub fn m2_unavailable_code(self) -> Option<&'static str> {
        match self {
            Self::MissingXrefs => Some("missing_xrefs"),
            Self::XrefBlockedBySandbox => Some("xref_blocked_by_sandbox"),
            Self::XrefCycleTruncated => Some("xref_cycle_truncated"),
            Self::DwgSkippedUnknownObjects => Some("dwg_skipped_unknown_objects"),
            Self::UnresolvedBlockRecords => Some("unresolved_block_records"),
            Self::UnresolvedBlockRefs => Some("unresolved_block_refs"),
            Self::InvalidCoordinates => Some("invalid_coordinates"),
            Self::MemoryBudgetExceeded => Some("memory_budget_exceeded"),
            Self::DegradedSplineGeometry => Some("degraded_spline_geometry"),
            Self::SceneTruncated => Some("scene_truncated"),
            Self::SkippedSceneInputs => Some("skipped_scene_inputs"),
            Self::LoopNodingBudgetExceeded => Some("loop_noding_budget_exceeded"),
            Self::LoopCycleStepLimitReached => Some("loop_cycle_step_limit_reached"),
            Self::ConicOverlayPointBudget => Some("conic_overlay_point_budget"),
            Self::UnresolvedCurveContainment => Some("unresolved_curve_containment"),
            Self::NonPlanViewport | Self::PerspectiveViewport | Self::Other => None,
        }
    }

    #[inline]
    pub fn m2_priority(self) -> u8 {
        match self {
            Self::MissingXrefs => 0,
            Self::XrefBlockedBySandbox => 1,
            Self::XrefCycleTruncated => 1,
            Self::DwgSkippedUnknownObjects
            | Self::UnresolvedBlockRecords
            | Self::InvalidCoordinates => 2,
            Self::MemoryBudgetExceeded => 3,
            Self::DegradedSplineGeometry => 4,
            Self::SceneTruncated | Self::SkippedSceneInputs | Self::UnresolvedBlockRefs => 5,
            Self::LoopNodingBudgetExceeded => 6,
            Self::LoopCycleStepLimitReached => 7,
            Self::ConicOverlayPointBudget => 8,
            Self::UnresolvedCurveContainment => 9,
            Self::NonPlanViewport | Self::PerspectiveViewport | Self::Other => 255,
        }
    }

    pub fn format_with_count(self, count: usize) -> String {
        match self {
            Self::MissingXrefs => format!("missing_xrefs({count})"),
            Self::XrefBlockedBySandbox => format!("xref_blocked_by_sandbox({count})"),
            Self::XrefCycleTruncated => format!("xref_cycle_truncated({count})"),
            Self::DwgSkippedUnknownObjects => format!("dwg_skipped_unknown_objects({count})"),
            Self::UnresolvedBlockRecords => format!("unresolved_block_records({count})"),
            Self::UnresolvedBlockRefs => format!("unresolved_block_refs({count})"),
            Self::InvalidCoordinates => format!("invalid_coordinates({count})"),
            Self::SceneTruncated => format!("block_depth_truncated({count})"),
            Self::SkippedSceneInputs => format!("skipped_scene_inputs({count})"),
            Self::NonPlanViewport => "non_plan_viewport".to_string(),
            Self::PerspectiveViewport => "perspective_viewport".to_string(),
            Self::LoopNodingBudgetExceeded => "loop_noding_budget_exceeded".to_string(),
            Self::LoopCycleStepLimitReached => "loop_cycle_step_limit_reached".to_string(),
            Self::ConicOverlayPointBudget => "conic_overlay_point_budget".to_string(),
            Self::UnresolvedCurveContainment => "unresolved_curve_containment".to_string(),
            Self::MemoryBudgetExceeded => "ResourceLimitExceeded".to_string(),
            Self::DegradedSplineGeometry => "degraded_spline_geometry".to_string(),
            Self::Other => "degraded".to_string(),
        }
    }
}

/// Append canonical DWG failsafe-recovery and XREF sandbox-block degradation reasons (`P1-12`).
pub fn append_doc_degraded_reasons(
    reasons: &mut Vec<String>,
    probe: &ProbeInfo,
    xref_status: &[fidelity_ext::XrefStatusItem],
) {
    let skipped_total = probe.skipped_records + probe.recovered_errors;
    if skipped_total > 0 {
        let tag = DegradedReasonKind::DwgSkippedUnknownObjects.format_with_count(skipped_total);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let blocked_xrefs = xref_status.iter().filter(|x| x.blocked_by_sandbox).count();
    if blocked_xrefs > 0 {
        let tag = DegradedReasonKind::XrefBlockedBySandbox.format_with_count(blocked_xrefs);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if probe.minsert_clamped_count > 0 {
        let tag = format!("minsert_grid_clamped({})", probe.minsert_clamped_count);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let unresolved_br = probe.unresolved_block_records();
    if unresolved_br > 0 {
        let tag = DegradedReasonKind::UnresolvedBlockRecords.format_with_count(unresolved_br);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if probe.invalid_entities > 0 {
        let tag = DegradedReasonKind::InvalidCoordinates.format_with_count(probe.invalid_entities);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    append_pdf_degraded_reasons(reasons, probe);
}

pub fn append_pdf_degraded_reasons(reasons: &mut Vec<String>, probe: &ProbeInfo) {
    if probe.pdf_page_count == 0 {
        return;
    }
    let mut push_unique = |tag: String| {
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    };
    if probe.pdf_is_raster_only {
        push_unique(format!("raster_only_pdf({})", probe.pdf_raster_images));
    } else if probe.pdf_is_nts {
        push_unique("pdf_nts_abstained".to_string());
    } else {
        if probe.pdf_stroked_text_suspected {
            push_unique("pdf_stroked_text_no_text_layer".to_string());
        }
        if probe.pdf_scale_ratio.is_none() {
            push_unique("pdf_uncalibrated_scale".to_string());
        }
    }
    if probe.pdf_truncated_pages {
        push_unique(format!("pdf_pages_truncated({})", probe.pdf_page_count));
    }
    if probe.pdf_truncated_entities {
        push_unique("pdf_entities_truncated".to_string());
    }
}

/// Append document-level DWG failsafe-recovery and active-scene XREF sandbox-block
/// degradation reasons.
pub fn append_scene_doc_degraded_reasons(
    reasons: &mut Vec<String>,
    probe: &ProbeInfo,
    blocked_active: usize,
    model_space: bool,
) {
    let recovered = if model_space
        && probe.preserved_auxiliary_records == Some(probe.recovered_errors)
    {
        0
    } else {
        probe.recovered_errors
    };
    let skipped_total = probe.skipped_records + recovered;
    if skipped_total > 0 {
        let tag = DegradedReasonKind::DwgSkippedUnknownObjects.format_with_count(skipped_total);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if blocked_active > 0 {
        let tag = DegradedReasonKind::XrefBlockedBySandbox.format_with_count(blocked_active);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if probe.minsert_clamped_count > 0 {
        let tag = format!("minsert_grid_clamped({})", probe.minsert_clamped_count);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let unresolved_br = probe.unresolved_block_records();
    if unresolved_br > 0 {
        let tag = DegradedReasonKind::UnresolvedBlockRecords.format_with_count(unresolved_br);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    // Same loader probe that `render` and `inspect` report: `measure`, `measure --loops`,
    // `audit` and `query` share this scene path and must not call a total exact while the
    // document holds entities whose geometry is undefined (NaN/Inf/out-of-range).
    if probe.invalid_entities > 0 {
        let tag = DegradedReasonKind::InvalidCoordinates.format_with_count(probe.invalid_entities);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let degen_dropped = probe.degenerate_entities_dropped();
    if degen_dropped > 0 {
        let tag = format!("degenerate_entities_dropped({degen_dropped})");
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    append_pdf_degraded_reasons(reasons, probe);
}

/// True when `reasons` contains a document/input completeness defect.
pub fn has_doc_completeness_degradation(reasons: &[String]) -> bool {
    reasons
        .iter()
        .any(|r| DegradedReasonKind::classify(r).is_doc_completeness())
}

/// Derive a truthful `area_m2_unavailable_reason` from structured `DegradedReasonKind`.
pub fn derive_area_m2_unavailable_reason(
    degraded_reasons: &[String],
    existing_reason: Option<String>,
) -> String {
    degraded_reasons
        .iter()
        .map(|r| DegradedReasonKind::classify(r))
        .filter_map(|k| k.m2_unavailable_code().map(|code| (k.m2_priority(), code)))
        .min_by_key(|&(prio, _)| prio)
        .map(|(_, code)| code.to_string())
        .or(existing_reason)
        .unwrap_or_else(|| "net_area_unavailable".to_string())
}

/// Scale source used when a non-identity `--scale` factor scales geometry against an
/// unverified non-zero `$INSUNITS` header without calibrating dimensions or `--unit`.
pub const SCALE_SOURCE_MANUAL_HEADER_UNVERIFIED: &str = "manual_scale_header_unverified";

/// Unified `area_m2_confidence` label shared across `measure` and `measure --loops`.
#[inline]
pub fn area_m2_confidence_label(
    total_net_area_m2: Option<f64>,
    header_insunits_area_m2: Option<f64>,
) -> String {
    area_m2_confidence_for_source(total_net_area_m2, header_insunits_area_m2, "")
}

/// Like [`area_m2_confidence_label`], but never claims `"verified"` when `--scale`
/// merely scaled an unverified `$INSUNITS` header without calibrating dimensions or `--unit`.
#[inline]
pub fn area_m2_confidence_for_source(
    total_net_area_m2: Option<f64>,
    header_insunits_area_m2: Option<f64>,
    scale_source: &str,
) -> String {
    if total_net_area_m2.is_some() {
        if scale_source == SCALE_SOURCE_MANUAL_HEADER_UNVERIFIED {
            "header_declared_unverified".to_string()
        } else {
            "verified".to_string()
        }
    } else if header_insunits_area_m2.is_some() {
        "header_declared_unverified".to_string()
    } else {
        "unavailable".to_string()
    }
}

pub(crate) type ScaleResolution = (
    Option<f64>,
    Option<CalibratedScale>,
    String,
    Option<String>,
    bool,
);

/// A non-identity manual factor already scales geometry. Applying it on top of any
/// conversion other than the declared header (DIMLFAC zones, notes, scale bars)
/// would count the drawing scale twice, so such a conversion needs `--unit`.
pub(crate) fn manual_scale_stacks(factor: f64, to_m: f64, header: Option<f64>) -> bool {
    factor != 1.0 && header.is_none_or(|h| (to_m - h).abs() > h * (16.0 * f64::EPSILON))
}

// The caller already scales geometry. Resolve all unit evidence first, then decide
// whether the resulting conversion can safely be used on the scaled coordinates.
pub fn with_manual_scale(
    baseline: ScaleResolution,
    factor: f64,
    header: Option<f64>,
    mismatch: Option<&UnitMismatchWarning>,
    vote: &DeclaredUnitVote,
) -> ScaleResolution {
    let (resolved, cal, source, reason, warn) = baseline;
    if reason.as_deref() == Some("no_calibrating_dimensions") {
        if mismatch.is_some()
            || matches!((header, vote.verified_len_to_m()), (Some(h), Some(n)) if (n - h).abs() / h > 0.02)
        {
            return (
                None, cal, "uncalibrated".into(),
                Some("unit_note_conflicts_with_insunits".into()), true,
            );
        }
        // A dimensionless identity factor (`--scale 1`) adds no unit evidence; never
        // escalate an uncalibrated drawing's declared header to verified confidence.
        if factor == 1.0 {
            return (resolved, cal, source, reason, warn);
        }
        // A non-identity factor scales geometry against the declared header without
        // proving the header itself is correct; keep confidence unverified until `--unit`.
        let reason = header.is_none().then(|| "unitless_header_requires_explicit_unit".into());
        return (header, cal, SCALE_SOURCE_MANUAL_HEADER_UNVERIFIED.into(), reason, false);
    }
    if resolved.is_some_and(|m| manual_scale_stacks(factor, m, header)) {
        return (
            None, cal, "uncalibrated".into(),
            Some("manual_scale_requires_explicit_unit".into()), false,
        );
    }
    (resolved, cal, source, reason, warn)
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_m_per_cad_with_vote(
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
    header_insunits: i16,
    header_to_m: Option<f64>,
    raw_unit_mismatch: Option<&UnitMismatchWarning>,
    declared_unit_vote: &DeclaredUnitVote,
    samples: &[DimScaleSample],
    fallback_calibrated: Option<&CalibratedScale>,
) -> ScaleResolution {
    if let (None, Some(factor)) = (explicit_to_m, scale_arg) {
        let baseline = resolve_m_per_cad_with_vote(
            None, None, header_insunits, header_to_m, raw_unit_mismatch, declared_unit_vote,
            samples, fallback_calibrated,
        );
        return with_manual_scale(baseline, factor, header_to_m, raw_unit_mismatch, declared_unit_vote);
    }
    let dimlfac_vals: Vec<f64> = samples.iter().map(|s| s.dimlfac).collect();
    let mut cal_opt = if !dimlfac_vals.is_empty() {
        compute_calibrated_scale_from_ratios(&dimlfac_vals)
    } else {
        fallback_calibrated.cloned()
    };

    if explicit_to_m.is_some() {
        return (explicit_to_m, cal_opt, "explicit_override".into(), None, false);
    }

    if let Some(conflict_reason) = declared_unit_vote.conflict_reason() {
        if let Some(ref mut cal) = cal_opt {
            cal.confidence = "low";
        }
        crate::cad_trace!(
            "scale.calibration",
            "status" => "rejected",
            "reason" => conflict_reason,
            "insunits" => header_insunits
        );
        return (
            None,
            cal_opt,
            "uncalibrated".to_string(),
            Some(conflict_reason.to_string()),
            true,
        );
    }

    let declared_to_m = raw_unit_mismatch.map(|w| w.declared_scale_to_m);
    let note_m = declared_unit_vote.verified_len_to_m().or(declared_to_m);
    let hdr_valid_to_m = if header_insunits != 0 {
        header_to_m
    } else {
        None
    };
    let mut suffixes = samples.iter().filter_map(|s| s.dimpost_unit_to_m);
    let dimpost_m = suffixes.next();
    if suffixes.any(|m| Some(m) != dimpost_m) {
        if let Some(cal) = &mut cal_opt {
            cal.confidence = "low";
        }
        return (
            None,
            cal_opt,
            "conflict".into(),
            Some("mixed_dimpost_units".into()),
            true,
        );
    }
    let explicit_em = median_f64(
        &samples
            .iter()
            .filter_map(|s| s.explicit_m_per_cad)
            .collect::<Vec<_>>(),
    );

    let Some(ref mut cal) = cal_opt else {
        return (
            None,
            None,
            "uncalibrated".to_string(),
            Some("no_calibrating_dimensions".to_string()),
            false,
        );
    };

    if cal.n_dims >= 2 && cal.spread > 0.05 {
        let spread_pct = cal.spread * 100.0;
        let n_modes = count_distinct_scale_modes(&dimlfac_vals);
        cal.confidence = "low";
        let warn = raw_unit_mismatch.is_some();
        let reason = if n_modes >= 2 {
            "multi_scale_modelspace".to_string()
        } else if cal.spread > 0.10 {
            format!("dim_scale_spread_gt_10pct({:.1}%)", spread_pct)
        } else {
            format!("dim_scale_spread_gt_5pct({:.1}%)", spread_pct)
        };
        crate::cad_trace!("scale.calibration", "status" => "rejected", "reason" => &reason, "n_modes" => n_modes, "spread" => cal.spread);
        return (None, cal_opt, "uncalibrated".to_string(), Some(reason), warn);
    }

    let dimlfac = cal.value;
    let dimlfac_is_unity = (dimlfac - 1.0).abs() <= 0.01;

    // Case A: Valid $INSUNITS + DIMLFAC_eff ≈ 1
    if let Some(hm) = hdr_valid_to_m {
        if dimlfac_is_unity {
            if let Some(pm) = dimpost_m {
                if (pm - hm).abs() / hm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dimpost_conflicts_with_insunits".to_string()),
                        true,
                    );
                }
                if let Some(nm) = note_m {
                    if (nm - pm).abs() / pm > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dimpost_conflicts_with_unit_note".to_string()),
                            true,
                        );
                    }
                }
                if let Some(em) = explicit_em {
                    if (em - pm).abs() / pm > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dim_unit_conflicts_with_insunits".to_string()),
                            true,
                        );
                    }
                }
                cal.confidence = "high";
                crate::cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
                return (Some(hm), cal_opt, "insunits".to_string(), None, false);
            }
            if let Some(nm) = note_m {
                if (nm - hm).abs() / hm <= 0.02 {
                    if let Some(em) = explicit_em {
                        if (em - hm).abs() / hm > 0.02 {
                            cal.confidence = "low";
                            return (
                                None,
                                cal_opt,
                                "uncalibrated".to_string(),
                                Some("dim_unit_conflicts_with_insunits".to_string()),
                                true,
                            );
                        }
                    }
                    cal.confidence = "high";
                    crate::cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
                    return (Some(hm), cal_opt, "insunits".to_string(), None, false);
                }
                if let Some(em) = explicit_em {
                    if (em - nm).abs() / nm <= 0.02 {
                        cal.confidence = "high";
                        crate::cad_trace!("scale.calibration", "status" => "verified", "source" => "note", "m_per_cad" => nm);
                        return (Some(nm), cal_opt, "note".to_string(), None, false);
                    }
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dim_unit_conflicts_with_unit_note".to_string()),
                        true,
                    );
                }
                cal.confidence = "medium";
                crate::cad_trace!("scale.calibration", "status" => "verified", "source" => "note", "m_per_cad" => nm);
                return (Some(nm), cal_opt, "note".to_string(), None, false);
            }
            if let Some(em) = explicit_em {
                if (em - hm).abs() / hm <= 0.02 {
                    cal.confidence = "high";
                    crate::cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
                    return (Some(hm), cal_opt, "insunits".to_string(), None, false);
                }
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dim_unit_conflicts_with_insunits".to_string()),
                    true,
                );
            }
            cal.confidence = "medium";
            crate::cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
            return (Some(hm), cal_opt, "insunits".to_string(), None, false);
        }

        // Case B: Valid $INSUNITS + DIMLFAC_eff != 1 and DIMLFAC is a standard unit-conversion factor.
        if is_standard_unit_conversion_factor(dimlfac) {
            if let Some(pm) = dimpost_m {
                let m = dimlfac * pm;
                if (m - hm).abs() / hm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dimpost_conflicts_with_insunits".to_string()),
                        true,
                    );
                }
                let note_corroborates = if let Some(nm) = note_m {
                    if (nm - pm).abs() / pm > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dimpost_conflicts_with_unit_note".to_string()),
                            true,
                        );
                    }
                    true
                } else {
                    false
                };
                let explicit_corroborates = if let Some(em) = explicit_em {
                    if (em - m).abs() / m > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dim_unit_conflicts_with_dimpost".to_string()),
                            true,
                        );
                    }
                    true
                } else {
                    false
                };
                cal.confidence = if note_corroborates || explicit_corroborates {
                    "high"
                } else {
                    "medium"
                };
                return (Some(m), cal_opt, "dimpost".to_string(), None, false);
            }
            if let Some(em) = explicit_em {
                if (em - hm).abs() / hm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dim_unit_conflicts_with_insunits".to_string()),
                        true,
                    );
                }
                let note_corroborates = if let Some(nm) = note_m {
                    let expected_disp = em / dimlfac;
                    if (nm - expected_disp).abs() / expected_disp > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dim_unit_conflicts_with_unit_note".to_string()),
                            true,
                        );
                    }
                    true
                } else {
                    false
                };
                cal.confidence = if note_corroborates { "high" } else { "medium" };
                return (
                    Some(hm),
                    cal_opt,
                    "insunits+dimlfac_evidence".to_string(),
                    None,
                    false,
                );
            }
            cal.confidence = "low";
            return (
                None,
                cal_opt,
                "uncalibrated".to_string(),
                Some("dimlfac_scale_or_unit_ambiguous".to_string()),
                false,
            );
        }

        // Case C: Valid $INSUNITS + non-unit-conversion DIMLFAC
        if let Some(pm) = dimpost_m {
            if (pm - hm).abs() / hm > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dimpost_conflicts_with_insunits".to_string()),
                    true,
                );
            }
            if let Some(nm) = note_m {
                if (nm - pm).abs() / pm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dimpost_conflicts_with_unit_note".to_string()),
                        true,
                    );
                }
            }
        }
        if let Some(nm) = dimpost_m.or(note_m) {
            if let Some(em) = explicit_em {
                let denom = (dimlfac * nm).max(1e-12);
                if (em - dimlfac * nm).abs() / denom > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "conflict".to_string(),
                        Some("dim_unit_conflicts_with_unit_note".to_string()),
                        true,
                    );
                }
            }
        } else if let Some(em) = explicit_em {
            let denom = (dimlfac * hm).max(1e-12);
            if (em - dimlfac * hm).abs() / denom > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "conflict".to_string(),
                    Some("dim_unit_conflicts_with_insunits".to_string()),
                    true,
                );
            }
        }
        let (base_m, scale_source, confidence) = if let Some(pm) = dimpost_m {
            (pm, "insunits×dimlfac_local".to_string(), "high")
        } else if let Some(nm) = note_m {
            if (nm - hm).abs() / hm <= 0.02 {
                (hm, "insunits×dimlfac_local".to_string(), "high")
            } else {
                let conf = if explicit_em.is_some() {
                    "high"
                } else {
                    "medium"
                };
                (nm, "note×dimlfac_local".to_string(), conf)
            }
        } else if explicit_em.is_some() {
            (hm, "insunits×dimlfac_local".to_string(), "high")
        } else {
            (hm, "insunits×dimlfac_local".to_string(), "medium")
        };
        cal.confidence = confidence;
        return (Some(base_m * dimlfac), cal_opt, scale_source, None, false);
    }

    // Case D: $INSUNITS == 0 (unitless header)
    if let Some(pm) = dimpost_m {
        let m = dimlfac * pm;
        let note_corroborates = if let Some(nm) = note_m {
            if (nm - pm).abs() / pm > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dimpost_conflicts_with_unit_note".to_string()),
                    true,
                );
            }
            true
        } else {
            false
        };
        let explicit_corroborates = if let Some(em) = explicit_em {
            if (em - m).abs() / m > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dim_unit_conflicts_with_dimpost".to_string()),
                    true,
                );
            }
            true
        } else {
            false
        };
        cal.confidence = if note_corroborates || explicit_corroborates {
            "high"
        } else {
            "medium"
        };
        return (Some(m), cal_opt, "dimpost".to_string(), None, false);
    }
    if is_standard_unit_conversion_factor(dimlfac) && explicit_em.is_none() {
        cal.confidence = "low";
        return (
            None,
            cal_opt,
            "uncalibrated".to_string(),
            Some("dimlfac_scale_or_unit_ambiguous".to_string()),
            false,
        );
    }
    if let Some(nm) = note_m {
        if let Some(em) = explicit_em {
            let denom = (dimlfac * nm).max(1e-12);
            if (em - dimlfac * nm).abs() / denom > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "conflict".to_string(),
                    Some("dim_unit_conflicts_with_unit_note".to_string()),
                    true,
                );
            }
            cal.confidence = "high";
        } else {
            cal.confidence = "medium";
        }
        return (Some(dimlfac * nm), cal_opt, "note".to_string(), None, false);
    }
    if explicit_em.is_some() {
        cal.confidence = "low";
        return (
            None,
            cal_opt,
            "uncalibrated".into(),
            Some("dimension_text_requires_explicit_unit".into()),
            false,
        );
    }
    cal.confidence = "low";
    (
        None,
        cal_opt,
        "uncalibrated".to_string(),
        Some("unitless_header_and_no_unit_note".to_string()),
        false,
    )
}

/// Backward-compatible wrapper delegating directly to `resolve_m_per_cad`.
pub fn resolve_area_m2_calibration(
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
    header_insunits: i16,
    header_to_m: Option<f64>,
    raw_unit_mismatch: Option<&UnitMismatchWarning>,
    calibrated: Option<&CalibratedScale>,
) -> (Option<f64>, String, Option<String>, bool) {
    let (m, _cal, src, rsn, warn) = resolve_m_per_cad(&UnitResolveInput {
        explicit_to_m,
        scale_arg,
        header_insunits,
        header_to_m,
        raw_unit_mismatch,
        declared_note_to_m: raw_unit_mismatch.map(|w| w.declared_scale_to_m),
        samples: &[],
        fallback_calibrated: calibrated,
    });
    (m, src, rsn, warn)
}

#[derive(Serialize, Clone, Debug)]
pub struct DynamicFieldItem {
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_handle: Option<String>,
    pub evaluator_id: String,
    pub code: String,
    pub format: String,
    pub value: String,
    #[serde(default)]
    pub referenced_handles: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Dimension, DimensionLinear};
    use acadrust::types::Vector3;

    fn linear_with_text(text: &str) -> (CadDocument, Dimension) {
        let mut dim = DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(80.0, 0.0, 0.0));
        dim.base.definition_point = Vector3::new(80.0, -15.0, 0.0);
        dim.base.text_middle_point = Vector3::new(40.0, -15.0, 0.0);
        dim.base.text = text.to_string();
        (CadDocument::new(), Dimension::Linear(dim))
    }

    /// `<>` typed in the override, or shown by its MTEXT, keeps the dimension associative; an
    /// escaped backslash followed by the text `U+003C>` is a literal override (#1032).
    #[test]
    fn override_association_reads_the_token_as_typed_or_shown() {
        for (text, associative) in [
            ("<>", true),
            ("<> mm", true),
            (r"{\H2x;<>}", true),
            (r"\\<>", true),
            (r"\U+003C>", true),
            (r"\\U+003C>", false),
            ("R5", false),
        ] {
            let (doc, dim) = linear_with_text(text);
            let eff = effective_dim(&doc, &dim, 1.0);
            assert_eq!(eff.is_explicit_override, !associative, "{text:?}: {eff:?}");
        }
    }
}
