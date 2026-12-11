//! Zero-code AutoCAD `.dws` / `.dwt` standards importer, `.toml` rule-pack
//! loader (with `inherits_dws` + `[semantic_layers]` + `[[compliance_rules]]`),
//! and `CHECKSTANDARDS`-equivalent compliance engine.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use acadrust::{
    CadDocument, Color, DwgReadOptions, DwgReader, DxfReader, DxfReaderConfiguration, Entity,
    EntityType,
};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::StandardsError;

/// Canonical layer specification extracted from a `.dws` / `.dwt` standards file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalLayer {
    pub name: String,
    pub aci_color: i16,
    pub true_color_rgb: Option<[u8; 3]>,
    pub lineweight_value: i16,
    pub lineweight_mm: Option<f64>,
    pub linetype_name: String,
    pub is_plottable: bool,
}

/// Canonical text style specification extracted from a `.dws` / `.dwt` standards file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalTextStyle {
    pub name: String,
    pub font_file: String,
    pub big_font_file: String,
    pub fixed_height: f64,
    pub width_factor: f64,
}

/// Canonical dimension style specification extracted from a `.dws` / `.dwt` standards file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalDimStyle {
    pub name: String,
    pub dimtxt: f64,
    pub dimasz: f64,
    pub dimlfac: f64,
    pub dimscale: f64,
    pub dimdec: i16,
}

/// One ordered `ATTDEF` entry inside a block definition (typically a title block).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TitleBlockAttDef {
    pub tag: String,
    pub prompt: String,
    pub default_value: String,
}

/// Declarative matcher for `[semantic_layers]` (supports both layer regexes and
/// virtual `0`-layer rules by color, lineweight, linetype, or block name).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SemanticLayerMatcher {
    #[serde(default)]
    pub layer_regex: Option<String>,
    #[serde(default)]
    pub layer: Option<String>,
    #[serde(default)]
    pub aci_color: Option<i16>,
    #[serde(default)]
    pub min_lineweight_mm: Option<f64>,
    #[serde(default)]
    pub max_lineweight_mm: Option<f64>,
    #[serde(default)]
    pub linetype_regex: Option<String>,
    #[serde(default)]
    pub block_regex: Option<String>,
}

/// Declarative engineering compliance rule loaded from `[[compliance_rules]]` in `.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ComplianceRule {
    pub id: String,
    pub target: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub where_prop: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub assert_min_width_mm: Option<f64>,
    #[serde(default)]
    pub assert_max_width_mm: Option<f64>,
    #[serde(default)]
    pub required_layer_regex: Option<String>,
}

/// Complete CAD standards profile extracted from `.dws` / `.dwt` and/or `.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CadStandardsProfile {
    pub profile_name: String,
    pub source_path: Option<String>,
    pub layers: Vec<CanonicalLayer>,
    pub text_styles: Vec<CanonicalTextStyle>,
    pub dim_styles: Vec<CanonicalDimStyle>,
    pub titleblock_attdefs: BTreeMap<String, Vec<TitleBlockAttDef>>,
    #[serde(default)]
    pub semantic_layers: BTreeMap<String, Vec<SemanticLayerMatcher>>,
    #[serde(default)]
    pub titleblock_aliases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub compliance_rules: Vec<ComplianceRule>,
}

#[derive(Debug, Deserialize, Default)]
struct TomlMetaSection {
    #[serde(default)]
    pack_name: Option<String>,
    #[serde(default)]
    inherits_dws: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct TomlStandardsPack {
    #[serde(default)]
    meta: TomlMetaSection,
    #[serde(default)]
    inherits_dws: Option<String>,
    #[serde(default)]
    pack_name: Option<String>,
    #[serde(default)]
    semantic_layers: BTreeMap<String, Vec<SemanticLayerMatcher>>,
    #[serde(default)]
    titleblock_aliases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    compliance_rules: Vec<ComplianceRule>,
    #[serde(default)]
    layers: Vec<CanonicalLayer>,
    #[serde(default)]
    text_styles: Vec<CanonicalTextStyle>,
    #[serde(default)]
    dim_styles: Vec<CanonicalDimStyle>,
}

/// One property mismatch on a standard layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerPropertyViolation {
    pub layer_name: String,
    pub property: String,
    pub expected: String,
    pub actual: String,
}

/// One property mismatch on a standard text style.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyleViolation {
    pub style_name: String,
    pub property: String,
    pub expected: String,
    pub actual: String,
}

/// One property mismatch on a standard dimension style.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimStyleViolation {
    pub style_name: String,
    pub property: String,
    pub expected: String,
    pub actual: String,
}

/// Result of classifying a model-space entity against `[semantic_layers]` rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticLayerMatchResult {
    pub semantic_class: String,
    pub entity_handle: String,
    pub entity_type: String,
    pub layer: String,
    pub resolved_aci_color: i16,
    pub resolved_lineweight_mm: Option<f64>,
}

/// Full `CHECKSTANDARDS` compliance audit report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandardsAuditReport {
    pub profile_name: String,
    pub non_standard_layers: Vec<String>,
    pub layer_property_violations: Vec<LayerPropertyViolation>,
    pub text_style_violations: Vec<TextStyleViolation>,
    pub dim_style_violations: Vec<DimStyleViolation>,
    pub semantic_layer_assignments: BTreeMap<String, usize>,
    pub total_checked_items: usize,
    pub total_violations: usize,
    pub compliance_score: f64,
}

/// Extract a [`CadStandardsProfile`] directly from an in-memory [`CadDocument`].
pub fn load_standards_from_document(
    doc: &CadDocument,
    profile_name: Option<&str>,
) -> CadStandardsProfile {
    let mut layers: Vec<CanonicalLayer> = doc
        .layers
        .iter()
        .filter(|l| !l.name.contains('|'))
        .map(|l| CanonicalLayer {
            name: l.name.clone(),
            aci_color: l.color.approximate_index(),
            true_color_rgb: l.color.true_color_rgb().map(|(r, g, b)| [r, g, b]),
            lineweight_value: l.line_weight.value(),
            lineweight_mm: l.line_weight.millimeters(),
            linetype_name: l.line_type.clone(),
            is_plottable: l.is_plottable,
        })
        .collect();
    layers.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    let mut text_styles: Vec<CanonicalTextStyle> = doc
        .text_styles
        .iter()
        .filter(|s| !s.xref_dependent && !s.name.is_empty())
        .map(|s| CanonicalTextStyle {
            name: s.name.clone(),
            font_file: if !s.font_file.is_empty() {
                s.font_file.clone()
            } else {
                s.true_type_font.clone()
            },
            big_font_file: s.big_font_file.clone(),
            fixed_height: s.height,
            width_factor: s.width_factor,
        })
        .collect();
    text_styles.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    let mut dim_styles: Vec<CanonicalDimStyle> = doc
        .dim_styles
        .iter()
        .filter(|d| !d.xref_dependent && !d.name.is_empty())
        .map(|d| CanonicalDimStyle {
            name: d.name.clone(),
            dimtxt: d.dimtxt,
            dimasz: d.dimasz,
            dimlfac: d.dimlfac,
            dimscale: d.dimscale,
            dimdec: d.dimdec,
        })
        .collect();
    dim_styles.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    let mut titleblock_attdefs: BTreeMap<String, Vec<TitleBlockAttDef>> = BTreeMap::new();
    for br in doc.block_records.iter() {
        if br.name.starts_with('*') || br.flags.anonymous || br.flags.is_xref {
            continue;
        }
        let mut attdefs = Vec::new();
        for entity in doc.entities_in_block(&br.name) {
            if let EntityType::AttributeDefinition(att) = entity {
                attdefs.push(TitleBlockAttDef {
                    tag: att.tag.clone(),
                    prompt: att.prompt.clone(),
                    default_value: att.default_value.clone(),
                });
            }
        }
        if !attdefs.is_empty() {
            titleblock_attdefs.insert(br.name.clone(), attdefs);
        }
    }

    let resolved_name = profile_name
        .map(str::to_string)
        .or_else(|| {
            doc.source_path.as_deref().and_then(|p| {
                Path::new(p)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
        })
        .unwrap_or_else(|| "UnnamedStandards".to_string());

    CadStandardsProfile {
        profile_name: resolved_name,
        source_path: doc.source_path.clone(),
        layers,
        text_styles,
        dim_styles,
        titleblock_attdefs,
        semantic_layers: BTreeMap::new(),
        titleblock_aliases: BTreeMap::new(),
        compliance_rules: Vec::new(),
    }
}

/// Load a [`CadStandardsProfile`] from any `.dws`, `.dwt`, `.dwg`, `.dxf`, or `.toml` file.
///
/// Binary `.dws`/`.dwt`/`.dwg` files are decoded via
/// `DwgReader::from_file_with_options(..., DwgReadOptions::failsafe())`;
/// ASCII DXF-formatted `.dwt`/`.dws`/`.dxf` files are decoded via `DxfReader`.
pub fn load_standards_from_file(
    path: impl AsRef<Path>,
) -> Result<CadStandardsProfile, StandardsError> {
    let path = path.as_ref();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "toml" {
        return load_standards_from_toml_file(path);
    }

    let header_bytes = read_prefix_bytes(path, 32)?;
    let is_dwg_binary = header_bytes.starts_with(b"AC10");

    let doc = if is_dwg_binary {
        let mut reader = DwgReader::from_file_with_options(path, DwgReadOptions::failsafe())?;
        reader.read()?
    } else {
        let config = DxfReaderConfiguration {
            failsafe: true,
            ..Default::default()
        };
        DxfReader::from_file(path)?
            .with_configuration(config)
            .read()?
    };

    let stem = path.file_stem().and_then(|s| s.to_str());
    let mut profile = load_standards_from_document(&doc, stem);
    profile.source_path = Some(path.to_string_lossy().into_owned());
    Ok(profile)
}

/// Load a `.toml` standards pack file (automatically resolving `inherits_dws` relative
/// to the TOML file's directory).
pub fn load_standards_from_toml_file(
    path: impl AsRef<Path>,
) -> Result<CadStandardsProfile, StandardsError> {
    let path = path.as_ref();
    let content = std::fs::read_to_string(path)?;
    let mut profile = load_standards_from_toml_str(&content, path.parent())?;
    profile.source_path = Some(path.to_string_lossy().into_owned());
    if profile.profile_name == "TomlStandards" {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            profile.profile_name = stem.to_string();
        }
    }
    Ok(profile)
}

/// Parse a `.toml` standards pack from string, optionally resolving `inherits_dws`
/// relative to `base_dir`.
pub fn load_standards_from_toml_str(
    toml_str: &str,
    base_dir: Option<&Path>,
) -> Result<CadStandardsProfile, StandardsError> {
    let pack: TomlStandardsPack = toml::from_str(toml_str)?;
    let inherits = pack.meta.inherits_dws.or(pack.inherits_dws);

    let mut profile = if let Some(rel_or_abs) = inherits {
        let base_path = Path::new(&rel_or_abs);
        let resolved = if base_path.is_absolute() {
            base_path.to_path_buf()
        } else if let Some(dir) = base_dir {
            dir.join(base_path)
        } else {
            base_path.to_path_buf()
        };
        load_standards_from_file(&resolved)?
    } else {
        CadStandardsProfile {
            profile_name: "TomlStandards".to_string(),
            ..Default::default()
        }
    };

    if let Some(name) = pack.meta.pack_name.or(pack.pack_name) {
        if !name.trim().is_empty() {
            profile.profile_name = name;
        }
    }

    // Overlay any explicit layer / text_style / dim_style definitions from TOML
    for layer in pack.layers {
        if let Some(existing) = profile
            .layers
            .iter_mut()
            .find(|l| l.name.eq_ignore_ascii_case(&layer.name))
        {
            *existing = layer;
        } else {
            profile.layers.push(layer);
        }
    }
    for ts in pack.text_styles {
        if let Some(existing) = profile
            .text_styles
            .iter_mut()
            .find(|s| s.name.eq_ignore_ascii_case(&ts.name))
        {
            *existing = ts;
        } else {
            profile.text_styles.push(ts);
        }
    }
    for ds in pack.dim_styles {
        if let Some(existing) = profile
            .dim_styles
            .iter_mut()
            .find(|d| d.name.eq_ignore_ascii_case(&ds.name))
        {
            *existing = ds;
        } else {
            profile.dim_styles.push(ds);
        }
    }

    for (k, v) in pack.semantic_layers {
        profile.semantic_layers.insert(k, v);
    }
    for (k, v) in pack.titleblock_aliases {
        profile.titleblock_aliases.insert(k, v);
    }
    profile.compliance_rules.extend(pack.compliance_rules);

    Ok(profile)
}

/// Check `target_doc` against `profile` (equivalent to AutoCAD `CHECKSTANDARDS`),
/// reporting non-standard layers, layer/text-style/dim-style property violations,
/// virtual semantic-layer assignments, and a deterministic `0.0..=100.0` compliance score.
pub fn check_document_against_standards(
    target_doc: &CadDocument,
    profile: &CadStandardsProfile,
) -> StandardsAuditReport {
    let std_layers: HashMap<String, &CanonicalLayer> = profile
        .layers
        .iter()
        .map(|l| (l.name.to_ascii_lowercase(), l))
        .collect();
    let std_text_styles: HashMap<String, &CanonicalTextStyle> = profile
        .text_styles
        .iter()
        .map(|s| (s.name.to_ascii_lowercase(), s))
        .collect();
    let std_dim_styles: HashMap<String, &CanonicalDimStyle> = profile
        .dim_styles
        .iter()
        .map(|d| (d.name.to_ascii_lowercase(), d))
        .collect();

    let mut non_standard_layers = Vec::new();
    let mut layer_property_violations = Vec::new();
    let mut text_style_violations = Vec::new();
    let mut dim_style_violations = Vec::new();

    let mut total_checks = 0usize;
    let mut failed_checks = 0usize;

    // 1. Layer checks
    if !std_layers.is_empty() {
        for layer in target_doc.layers.iter() {
            // Skip xref-dependent layers ("xref|layer") and AutoCAD system Defpoints unless defined
            if layer.name.contains('|') {
                continue;
            }
            let key = layer.name.to_ascii_lowercase();
            if key == "defpoints" && !std_layers.contains_key(&key) {
                continue;
            }

            let Some(expected) = std_layers.get(&key) else {
                total_checks += 1;
                failed_checks += 1;
                non_standard_layers.push(layer.name.clone());
                continue;
            };

            // Color check (4 properties checked per standard layer: color, lineweight, linetype, plottable)
            total_checks += 4;
            let actual_aci = layer.color.approximate_index();
            let actual_rgb = layer.color.true_color_rgb().map(|(r, g, b)| [r, g, b]);
            let color_matches = if let Some(exp_rgb) = expected.true_color_rgb {
                actual_rgb == Some(exp_rgb)
            } else {
                actual_rgb.is_none() && actual_aci == expected.aci_color
            };
            if !color_matches {
                failed_checks += 1;
                layer_property_violations.push(LayerPropertyViolation {
                    layer_name: layer.name.clone(),
                    property: "color".to_string(),
                    expected: format_color(expected.aci_color, expected.true_color_rgb),
                    actual: format_color(actual_aci, actual_rgb),
                });
            }

            // Lineweight check
            if layer.line_weight.value() != expected.lineweight_value {
                failed_checks += 1;
                layer_property_violations.push(LayerPropertyViolation {
                    layer_name: layer.name.clone(),
                    property: "lineweight".to_string(),
                    expected: expected.lineweight_value.to_string(),
                    actual: layer.line_weight.value().to_string(),
                });
            }

            // Linetype check
            if !layer.line_type.eq_ignore_ascii_case(&expected.linetype_name) {
                failed_checks += 1;
                layer_property_violations.push(LayerPropertyViolation {
                    layer_name: layer.name.clone(),
                    property: "linetype".to_string(),
                    expected: expected.linetype_name.clone(),
                    actual: layer.line_type.clone(),
                });
            }

            // Plottable check
            if layer.is_plottable != expected.is_plottable {
                failed_checks += 1;
                layer_property_violations.push(LayerPropertyViolation {
                    layer_name: layer.name.clone(),
                    property: "is_plottable".to_string(),
                    expected: expected.is_plottable.to_string(),
                    actual: layer.is_plottable.to_string(),
                });
            }
        }
    }

    // 2. Text style checks
    if !std_text_styles.is_empty() {
        for style in target_doc.text_styles.iter() {
            if style.xref_dependent || style.name.is_empty() {
                continue;
            }
            let key = style.name.to_ascii_lowercase();
            let Some(expected) = std_text_styles.get(&key) else {
                continue;
            };

            total_checks += 4;
            let actual_font = if !style.font_file.is_empty() {
                style.font_file.as_str()
            } else {
                style.true_type_font.as_str()
            };
            if !actual_font.eq_ignore_ascii_case(&expected.font_file) {
                failed_checks += 1;
                text_style_violations.push(TextStyleViolation {
                    style_name: style.name.clone(),
                    property: "font_file".to_string(),
                    expected: expected.font_file.clone(),
                    actual: actual_font.to_string(),
                });
            }
            if !style
                .big_font_file
                .eq_ignore_ascii_case(&expected.big_font_file)
            {
                failed_checks += 1;
                text_style_violations.push(TextStyleViolation {
                    style_name: style.name.clone(),
                    property: "big_font_file".to_string(),
                    expected: expected.big_font_file.clone(),
                    actual: style.big_font_file.clone(),
                });
            }
            if (style.height - expected.fixed_height).abs() > 1e-6 {
                failed_checks += 1;
                text_style_violations.push(TextStyleViolation {
                    style_name: style.name.clone(),
                    property: "fixed_height".to_string(),
                    expected: format!("{:.4}", expected.fixed_height),
                    actual: format!("{:.4}", style.height),
                });
            }
            if (style.width_factor - expected.width_factor).abs() > 1e-4 {
                failed_checks += 1;
                text_style_violations.push(TextStyleViolation {
                    style_name: style.name.clone(),
                    property: "width_factor".to_string(),
                    expected: format!("{:.4}", expected.width_factor),
                    actual: format!("{:.4}", style.width_factor),
                });
            }
        }
    }

    // 3. Dim style checks
    if !std_dim_styles.is_empty() {
        for dim in target_doc.dim_styles.iter() {
            if dim.xref_dependent || dim.name.is_empty() {
                continue;
            }
            let key = dim.name.to_ascii_lowercase();
            let Some(expected) = std_dim_styles.get(&key) else {
                continue;
            };

            total_checks += 5;
            check_dim_f64(
                &dim.name,
                "dimtxt",
                expected.dimtxt,
                dim.dimtxt,
                &mut failed_checks,
                &mut dim_style_violations,
            );
            check_dim_f64(
                &dim.name,
                "dimasz",
                expected.dimasz,
                dim.dimasz,
                &mut failed_checks,
                &mut dim_style_violations,
            );
            check_dim_f64(
                &dim.name,
                "dimlfac",
                expected.dimlfac,
                dim.dimlfac,
                &mut failed_checks,
                &mut dim_style_violations,
            );
            check_dim_f64(
                &dim.name,
                "dimscale",
                expected.dimscale,
                dim.dimscale,
                &mut failed_checks,
                &mut dim_style_violations,
            );
            if dim.dimdec != expected.dimdec {
                failed_checks += 1;
                dim_style_violations.push(DimStyleViolation {
                    style_name: dim.name.clone(),
                    property: "dimdec".to_string(),
                    expected: expected.dimdec.to_string(),
                    actual: dim.dimdec.to_string(),
                });
            }
        }
    }

    // 4. Virtual semantic layer classification summary
    let semantic_matches = classify_entity_semantic_layers(target_doc, profile);
    let mut semantic_layer_assignments: BTreeMap<String, usize> = BTreeMap::new();
    for m in semantic_matches {
        *semantic_layer_assignments
            .entry(m.semantic_class)
            .or_insert(0) += 1;
    }

    non_standard_layers.sort();
    let total_violations = non_standard_layers.len()
        + layer_property_violations.len()
        + text_style_violations.len()
        + dim_style_violations.len();

    let compliance_score = if total_checks == 0 {
        100.0
    } else {
        let ratio = 1.0 - (failed_checks as f64 / total_checks as f64).clamp(0.0, 1.0);
        (ratio * 10_000.0).round() / 100.0
    };

    StandardsAuditReport {
        profile_name: profile.profile_name.clone(),
        non_standard_layers,
        layer_property_violations,
        text_style_violations,
        dim_style_violations,
        semantic_layer_assignments,
        total_checked_items: total_checks,
        total_violations,
        compliance_score,
    }
}

/// Classify model-space entities against `[semantic_layers]` matchers (including
/// virtual `0`-layer color/lineweight/linetype rules and block-name regexes).
pub fn classify_entity_semantic_layers(
    doc: &CadDocument,
    profile: &CadStandardsProfile,
) -> Vec<SemanticLayerMatchResult> {
    if profile.semantic_layers.is_empty() {
        return Vec::new();
    }

    let mut results = Vec::new();
    for entity in doc.model_space_entities() {
        let common = entity.common();
        let layer_rec = doc.layers.get(&common.layer);

        let resolved_color = if common.color == Color::ByLayer {
            layer_rec.map(|l| l.color).unwrap_or(Color::WHITE)
        } else {
            common.color
        };
        let resolved_aci = resolved_color.approximate_index();

        let resolved_lw_mm = common
            .line_weight
            .millimeters()
            .or_else(|| layer_rec.and_then(|l| l.line_weight.millimeters()));

        let resolved_lt = if common.linetype.is_empty()
            || common.linetype.eq_ignore_ascii_case("ByLayer")
        {
            layer_rec
                .map(|l| l.line_type.as_str())
                .unwrap_or("Continuous")
        } else {
            common.linetype.as_str()
        };

        let block_name = match entity {
            EntityType::Insert(ins) => Some(ins.block_name.as_str()),
            _ => None,
        };

        for (semantic_class, matchers) in &profile.semantic_layers {
            if matchers.iter().any(|m| {
                matcher_matches_entity(
                    m,
                    &common.layer,
                    resolved_aci,
                    resolved_lw_mm,
                    resolved_lt,
                    block_name,
                )
            }) {
                results.push(SemanticLayerMatchResult {
                    semantic_class: semantic_class.clone(),
                    entity_handle: format!("{:X}", common.handle.value()),
                    entity_type: entity.entity_type().to_string(),
                    layer: common.layer.clone(),
                    resolved_aci_color: resolved_aci,
                    resolved_lineweight_mm: resolved_lw_mm,
                });
                break;
            }
        }
    }
    results
}

fn matcher_matches_entity(
    m: &SemanticLayerMatcher,
    layer: &str,
    aci_color: i16,
    lineweight_mm: Option<f64>,
    linetype: &str,
    block_name: Option<&str>,
) -> bool {
    let mut has_criterion = false;

    if let Some(exact_layer) = &m.layer {
        has_criterion = true;
        if !layer.eq_ignore_ascii_case(exact_layer) {
            return false;
        }
    }
    if let Some(pat) = &m.layer_regex {
        has_criterion = true;
        match Regex::new(pat) {
            Ok(re) if re.is_match(layer) => {}
            _ => return false,
        }
    }
    if let Some(expected_aci) = m.aci_color {
        has_criterion = true;
        if aci_color != expected_aci {
            return false;
        }
    }
    if let Some(min_lw) = m.min_lineweight_mm {
        has_criterion = true;
        match lineweight_mm {
            Some(lw) if lw + 1e-6 >= min_lw => {}
            _ => return false,
        }
    }
    if let Some(max_lw) = m.max_lineweight_mm {
        has_criterion = true;
        match lineweight_mm {
            Some(lw) if lw <= max_lw + 1e-6 => {}
            _ => return false,
        }
    }
    if let Some(lt_pat) = &m.linetype_regex {
        has_criterion = true;
        match Regex::new(lt_pat) {
            Ok(re) if re.is_match(linetype) => {}
            _ => return false,
        }
    }
    if let Some(blk_pat) = &m.block_regex {
        has_criterion = true;
        match (block_name, Regex::new(blk_pat)) {
            (Some(name), Ok(re)) if re.is_match(name) => {}
            _ => return false,
        }
    }

    has_criterion
}

fn check_dim_f64(
    style_name: &str,
    prop: &str,
    expected: f64,
    actual: f64,
    failed_checks: &mut usize,
    violations: &mut Vec<DimStyleViolation>,
) {
    if (actual - expected).abs() > 1e-6 {
        *failed_checks += 1;
        violations.push(DimStyleViolation {
            style_name: style_name.to_string(),
            property: prop.to_string(),
            expected: format!("{expected:.4}"),
            actual: format!("{actual:.4}"),
        });
    }
}

fn format_color(aci: i16, rgb: Option<[u8; 3]>) -> String {
    if let Some([r, g, b]) = rgb {
        format!("RGB({r},{g},{b})")
    } else {
        format!("ACI {aci}")
    }
}

fn read_prefix_bytes(path: &Path, count: usize) -> Result<Vec<u8>, StandardsError> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; count];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}
