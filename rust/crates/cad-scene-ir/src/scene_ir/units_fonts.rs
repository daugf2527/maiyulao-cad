//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;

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

pub fn layout_for_plot<'a>(
    doc: &'a CadDocument,
    raw_layout_name: &str,
) -> Option<&'a acadrust::objects::Layout> {
    // Match the first handle of the deterministic traversal without sorting all objects.
    doc.objects
        .iter()
        .filter_map(|(handle, obj)| match obj {
            ObjectType::Layout(lay) if lay.name.eq_ignore_ascii_case(raw_layout_name) => {
                Some((handle.value(), lay.as_ref()))
            }
            _ => None,
        })
        .min_by_key(|(handle, _)| *handle)
        .map(|(_, lay)| lay)
}

pub fn layout_paper_units(doc: &CadDocument, raw_layout_name: &str) -> Option<i16> {
    layout_for_plot(doc, raw_layout_name).map(|layout| layout.plot_paper_units)
}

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

/// Read authoritative PDF scale provenance (`MAIYULAO_SCALE_PROVENANCE`) persisted in the root
/// named-objects dictionary when a vector PDF page was calibrated into metric millimetres.
pub(super) fn read_pdf_scale_provenance_xrecord(doc: &CadDocument) -> Option<crate::CalibratedScale> {
    if doc.header.insertion_units == 0 {
        return None;
    }
    let root = doc.named_objects_dictionary()?;
    let xr_handle = root.get("MAIYULAO_SCALE_PROVENANCE")?;
    let acadrust::objects::ObjectType::XRecord(xr) = doc.objects.get(&xr_handle)? else {
        return None;
    };
    let has_valid_ratio = xr.entries.iter().any(|e| {
        e.code == 40
            && matches!(e.value, acadrust::objects::XRecordValue::Double(v) if v.is_finite() && v > 0.0)
    });
    has_valid_ratio.then(calibrated_pdf_mm)
}

// Ingestion already scaled the coordinates, so the remaining multiplier is one.
pub(super) fn calibrated_pdf_mm() -> crate::CalibratedScale {
    crate::CalibratedScale {
        value: 1.0,
        confidence: "high",
        n_dims: 1,
        spread: 0.0,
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
    if crate::is_model_layout(doc, raw_layout) {
        return resolve_drawing_units(doc);
    }
    let Some(paper) = layout_paper_units(doc, raw_layout) else {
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

pub fn format_cad_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-6 && v.abs() < 1e15 {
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
    if let Some(home) = cad_runtime::runtime_config::RuntimeConfig::from_env().home_dir {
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

pub fn canonical_shx_filename(raw: &str, is_bigfont: bool, has_ttf_override: bool) -> Option<String> {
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
/// and return sorted unique missing `.shx` filenames. This filename inventory
/// includes unused styles. Scene diagnostics use the drawing's registry instead.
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

