//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
#![allow(clippy::all)]
use super::*;

// ===========================================================================
// 4. $INSUNITS Unit Resolver
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DrawingUnits {
    pub insunits_code: i16,
    pub name: String,
    pub to_meters: Option<f64>,
    pub to_mm: Option<f64>,
    /// Authority for these units: `"insunits"` (ModelSpace `$INSUNITS`) or `"plot_settings"`
    /// (PaperSpace `Layout.PlotSettings.paper_units`).
    #[serde(default)]
    pub units_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_unavailable_reason: Option<String>,
}

/// Resolve an AutoCAD `$INSUNITS` code (`0..=24`) to exact scale factors (`None` when unitless/unknown).
pub fn drawing_units_from_code(code: i16) -> DrawingUnits {
    let (name, to_meters) = match cad_plugin_api::rule_pack::insertion_unit(code) {
        Some((name, _, m)) => (name.to_owned(), Some(m)),
        None if code == 0 => ("Unitless".to_owned(), None),
        None => (format!("Unknown({code})"), None),
    };
    DrawingUnits {
        insunits_code: code,
        name,
        to_meters,
        to_mm: to_meters.map(|m| m * 1000.0),
        units_source: "insunits".to_string(),
        units_unavailable_reason: None,
    }
}

pub fn resolve_drawing_units(doc: &CadDocument) -> DrawingUnits {
    drawing_units_from_code(doc.header.insertion_units)
}

/// Space-aware unit authority (`v5 §2`):
/// - ModelSpace: `$INSUNITS` (`units_source = "insunits"`).
/// - PaperSpace: only a layout supplies paper units. $MEASUREMENT selects
///   drawing conventions and cannot establish a physical paper scale.
pub fn resolve_space_units(doc: &CadDocument, raw_layout: &str) -> DrawingUnits {
    if raw_layout.eq_ignore_ascii_case("Model") {
        return resolve_drawing_units(doc);
    }
    let Some(paper) = crate::cad_protocol::layout_paper_units(doc, raw_layout) else {
        let mut units = drawing_units_from_code(0);
        units.name = "Unknown".to_owned();
        units.units_source = "missing_plot_settings".to_owned();
        units.units_unavailable_reason = Some("missing_plot_settings".to_owned());
        return units;
    };
    let mut units = drawing_units_from_code(match paper {
        0 => 1,
        1 => 4,
        _ => 0,
    });
    if paper == 2 {
        units.name = "Pixels".to_owned();
        units.units_source = "plot_settings".to_owned();
        units.units_unavailable_reason = Some("plot_paper_units_pixels".to_owned());
    } else if !matches!(paper, 0 | 1) {
        units.name = format!("Unknown({paper})");
        units.units_source = "invalid_plot_paper_units".to_owned();
        units.units_unavailable_reason = Some(format!("invalid_plot_paper_units({paper})"));
    } else {
        units.units_source = "plot_settings".to_owned();
    }
    units
}

// ===========================================================================
// 5. Font-Aware Text Decoding, <> Substitution & Missing SHX Telemetry
// ===========================================================================

/// Decode AutoCAD escapes (`%%c/d/p`, `%%130..134`, `\M+5XXXX`, `\U+XXXX`) with font-aware rebar byte decoding.
///
/// Delegates directly to `crate::decode_cad_text_with_font_rs` (single source of truth across all pipelines).
pub fn decode_cad_text_for_font(raw: &str, font_name: &str) -> String {
    crate::decode_cad_text_with_font_rs(raw, font_name)
}

/// Strip MTEXT control codes while decoding CAD escapes using `font_name`.
/// Delegates to `crate::strip_mtext_formatting_with_font` as the single source of truth so
/// `inspect` and `query` agree on `\P` line breaks, `\S` stacked tolerances, and lowercase codes.
pub fn strip_mtext_formatting_for_font(raw: &str, font_name: &str) -> String {
    crate::strip_mtext_formatting_with_font(raw, font_name)
}

pub(crate) fn format_cad_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < super::tol::INT_DISPLAY_SNAP_EPS && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{:.4}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Replace every `<>` placeholder in a dimension override string with `actual_measurement`,
/// decoding `$DWGCODEPAGE` and SHX rebar escapes via the supplied `DocDecodeCtx`.
/// When `override_text` is empty, returns the formatted measurement directly.
pub fn substitute_dim_measurement_with_ctx(
    override_text: &str,
    actual_measurement: f64,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> String {
    let meas_str = format_cad_num(actual_measurement);
    let trimmed = override_text.trim();
    if trimmed.is_empty() {
        return meas_str;
    }
    let decoded = decode_ctx.decode_text(trimmed, "");
    if decoded.contains("<>") {
        decoded.replace("<>", &meas_str)
    } else {
        decoded
    }
}

/// Replace every `<>` placeholder in a dimension override string with `actual_measurement`.
/// When `override_text` is empty, returns the formatted measurement directly.
pub fn substitute_dim_measurement(override_text: &str, actual_measurement: f64) -> String {
    substitute_dim_measurement_with_ctx(
        override_text,
        actual_measurement,
        &crate::decode_ctx::DocDecodeCtx::default_western(),
    )
}

pub fn default_shx_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(&home).join(".local/share/cadpeek/shx"));
        dirs.push(PathBuf::from(&home).join(".local/share/fonts/shx"));
    }
    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/usr/share/cadpeek/shx"));
        dirs.push(PathBuf::from("/usr/local/share/cadpeek/shx"));
        dirs.push(PathBuf::from("/usr/share/librecad/fonts"));
        dirs.push(PathBuf::from("/opt/autodesk/autocad/Fonts"));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from(
            "/Applications/Autodesk/AutoCAD/AutoCAD.app/Contents/Resources/Fonts/shx",
        ));
        dirs.push(PathBuf::from("/Library/Fonts/shx"));
    }
    #[cfg(target_os = "windows")]
    {
        for ver in [
            "AutoCAD 2025",
            "AutoCAD 2024",
            "AutoCAD 2023",
            "AutoCAD 2022",
            "AutoCAD 2020",
        ] {
            dirs.push(PathBuf::from(format!(
                "C:\\Program Files\\Autodesk\\{ver}\\Fonts"
            )));
        }
    }
    dirs
}

pub(crate) fn canonical_shx_filename(raw: &str, is_bigfont: bool, has_ttf_override: bool) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    if base.is_empty() {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    if lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf") {
        return None;
    }
    if !is_bigfont && has_ttf_override && !lower.ends_with(".shx") {
        return None;
    }
    if lower.ends_with(".shx") {
        Some(lower)
    } else {
        Some(format!("{lower}.shx"))
    }
}

/// Inspect all `TextStyle` primary & bigfont `.shx` references against `shx_dirs`
/// and return sorted unique missing `.shx` filenames.
pub fn collect_missing_shx_fonts(doc: &CadDocument, shx_dirs: &[PathBuf]) -> Vec<String> {
    let mut available: HashSet<String> = HashSet::new();
    for dir in shx_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".shx") {
                available.insert(name);
            }
        }
    }

    let mut missing: HashSet<String> = HashSet::new();
    for st in doc.text_styles.iter() {
        let has_ttf = !st.true_type_font.trim().is_empty();
        if let Some(fname) = canonical_shx_filename(&st.font_file, false, has_ttf) {
            if !available.contains(&fname) {
                missing.insert(fname);
            }
        }
        if let Some(bname) = canonical_shx_filename(&st.big_font_file, true, false) {
            if !available.contains(&bname) {
                missing.insert(bname);
            }
        }
    }

    let mut out: Vec<String> = missing.into_iter().collect();
    out.sort();
    out
}

