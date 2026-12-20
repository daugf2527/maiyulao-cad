//! Zero-code AutoCAD `.dws` / `.dwt` standards importer, `.toml` rule-pack
//! loader (with `inherits_dws` + `[semantic_layers]` + `[[compliance_rules]]`),
//! and `CHECKSTANDARDS`-equivalent compliance engine.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use acadrust::{
    CadDocument, Color, DwgReadOptions, DwgReader, DxfReader, DxfReaderConfiguration, Entity,
    EntityType,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, OnceLock};

use crate::StandardsError;

fn compile_bounded_rule_regex(pat: &str) -> Result<Arc<Regex>, String> {
    if pat.len() > 2048 {
        return Err("Regex pattern exceeds maximum length of 2048 bytes".to_string());
    }
    static CACHE: OnceLock<Mutex<HashMap<String, Result<Arc<Regex>, String>>>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = lock.lock().unwrap_or_else(|e| e.into_inner()).get(pat).cloned() {
        return cached;
    }
    let compiled = regex::RegexBuilder::new(pat)
        .size_limit(2 * 1024 * 1024)
        .dfa_size_limit(2 * 1024 * 1024)
        .build()
        .map(Arc::new)
        .map_err(|e| e.to_string());
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 256 {
        g.clear();
    }
    g.insert(pat.to_string(), compiled.clone());
    compiled
}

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
    pub severity: Option<String>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_scalar")]
    pub equals: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub where_prop: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub assert_min_width_mm: Option<f64>,
    #[serde(default)]
    pub assert_max_width_mm: Option<f64>,
    #[serde(default)]
    pub assert_min_area_m2: Option<f64>,
    #[serde(default)]
    pub assert_max_area_m2: Option<f64>,
    #[serde(default)]
    pub required_layer_regex: Option<String>,
}

impl ComplianceRule {
    fn effective_min(&self) -> Option<f64> {
        self.min
            .or(self.assert_min_width_mm)
            .or(self.assert_min_area_m2)
    }

    fn effective_max(&self) -> Option<f64> {
        self.max
            .or(self.assert_max_width_mm)
            .or(self.assert_max_area_m2)
    }

    fn effective_severity(&self) -> String {
        self.severity
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("error")
            .to_string()
    }
}

fn deserialize_opt_string_or_scalar<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ScalarOrString {
        Str(String),
        Int(i64),
        Float(f64),
        Bool(bool),
    }

    let opt = Option::<ScalarOrString>::deserialize(deserializer)?;
    Ok(opt.map(|v| match v {
        ScalarOrString::Str(s) => s,
        ScalarOrString::Int(i) => i.to_string(),
        ScalarOrString::Float(f) => format_metric_number(f),
        ScalarOrString::Bool(b) => b.to_string(),
    }))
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
    name: Option<String>,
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
    name: Option<String>,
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

/// Evaluation outcome for one declarative `[[compliance_rules]]` entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceRuleResult {
    pub id: String,
    pub target: String,
    pub severity: String,
    pub status: String,
    pub observed_number: Option<f64>,
    pub observed_text: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub equals: Option<String>,
    pub detail: String,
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
    #[serde(default)]
    pub compliance_rule_results: Vec<ComplianceRuleResult>,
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

const MAX_INHERIT_DEPTH: usize = 8;

/// Load a [`CadStandardsProfile`] from any `.dws`, `.dwt`, `.dwg`, `.dxf`, or `.toml` file.
///
/// Binary `.dws`/`.dwt`/`.dwg` files are decoded via
/// `DwgReader::from_file_with_options(..., DwgReadOptions::failsafe())`;
/// ASCII DXF-formatted `.dwt`/`.dws`/`.dxf` files are decoded via `DxfReader`.
pub fn load_standards_from_file(
    path: impl AsRef<Path>,
) -> Result<CadStandardsProfile, StandardsError> {
    let path = path.as_ref();
    let sandbox_root = path.parent().and_then(|p| p.canonicalize().ok());
    let mut visited = std::collections::HashSet::new();
    load_standards_from_file_inner(path, sandbox_root.as_deref(), &mut visited, 0)
}

fn load_standards_from_file_inner(
    path: &Path,
    sandbox_root: Option<&Path>,
    visited: &mut std::collections::HashSet<PathBuf>,
    depth: usize,
) -> Result<CadStandardsProfile, StandardsError> {
    if depth > MAX_INHERIT_DEPTH {
        return Err(StandardsError::Parse(format!(
            "inherits_dws recursion depth exceeded maximum ({MAX_INHERIT_DEPTH})"
        )));
    }
    let canon = path.canonicalize().map_err(StandardsError::Io)?;
    if let Some(root) = sandbox_root {
        if !canon.starts_with(root) {
            return Err(StandardsError::Parse(format!(
                "path '{}' escapes standards sandbox directory '{}'",
                path.display(),
                root.display()
            )));
        }
    }
    if !visited.insert(canon.clone()) {
        return Err(StandardsError::Parse(format!(
            "circular inherits_dws reference detected at '{}'",
            path.display()
        )));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "toml" {
        return load_standards_from_toml_file_inner(path, sandbox_root, visited, depth);
    }

    const MAX_STANDARDS_CAD_FILE_BYTES: u64 = 512 * 1024 * 1024;
    let file_len = std::fs::metadata(path).map_err(StandardsError::Io)?.len();
    if file_len > MAX_STANDARDS_CAD_FILE_BYTES {
        return Err(StandardsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "standards file '{}' exceeds 512 MiB safety limit ({file_len} bytes)",
                path.display()
            ),
        )));
    }

    let header_bytes = read_prefix_bytes(path, 32)?;
    let is_dwg_binary = header_bytes.starts_with(b"AC10");

    let doc = if is_dwg_binary {
        let opts = DwgReadOptions::failsafe().with_max_decompressed_bytes(512 * 1024 * 1024);
        let mut reader = DwgReader::from_file_with_options(path, opts)?;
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
    let sandbox_root = path.parent().and_then(|p| p.canonicalize().ok());
    let mut visited = std::collections::HashSet::new();
    let canon = path.canonicalize().map_err(StandardsError::Io)?;
    visited.insert(canon);
    load_standards_from_toml_file_inner(path, sandbox_root.as_deref(), &mut visited, 0)
}

fn load_standards_from_toml_file_inner(
    path: &Path,
    sandbox_root: Option<&Path>,
    visited: &mut std::collections::HashSet<PathBuf>,
    depth: usize,
) -> Result<CadStandardsProfile, StandardsError> {
    let content = String::from_utf8(crate::read_side_file(path)?)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut profile =
        load_standards_from_toml_str_inner(&content, path.parent(), sandbox_root, visited, depth)?;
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
    let sandbox_root = base_dir.and_then(|d| d.canonicalize().ok());
    let mut visited = std::collections::HashSet::new();
    load_standards_from_toml_str_inner(toml_str, base_dir, sandbox_root.as_deref(), &mut visited, 0)
}

fn load_standards_from_toml_str_inner(
    toml_str: &str,
    base_dir: Option<&Path>,
    sandbox_root: Option<&Path>,
    visited: &mut std::collections::HashSet<PathBuf>,
    depth: usize,
) -> Result<CadStandardsProfile, StandardsError> {
    let pack: TomlStandardsPack = toml::from_str(toml_str)?;
    let inherits = pack.meta.inherits_dws.or(pack.inherits_dws);

    let mut profile = if let Some(rel_or_abs) = inherits {
        let trimmed = rel_or_abs.trim();
        let base_path = Path::new(trimmed);
        if base_path.is_absolute() {
            return Err(StandardsError::Parse(format!(
                "inherits_dws must be a relative path within standards directory, got absolute path '{trimmed}'"
            )));
        }
        for comp in base_path.components() {
            if matches!(comp, std::path::Component::ParentDir | std::path::Component::Prefix(_)) {
                return Err(StandardsError::Parse(format!(
                    "inherits_dws path traversal ('..') is forbidden: '{trimmed}'"
                )));
            }
        }
        let dir = base_dir.ok_or_else(|| {
            StandardsError::Parse(format!(
                "inherits_dws '{trimmed}' cannot be resolved without a base directory"
            ))
        })?;
        let resolved = dir.join(base_path);
        let eff_root = sandbox_root
            .map(Path::to_path_buf)
            .or_else(|| dir.canonicalize().ok());
        load_standards_from_file_inner(&resolved, eff_root.as_deref(), visited, depth + 1)?
    } else {
        CadStandardsProfile {
            profile_name: "TomlStandards".to_string(),
            ..Default::default()
        }
    };

    if let Some(name) = pack
        .meta
        .pack_name
        .or(pack.meta.name)
        .or(pack.pack_name)
        .or(pack.name)
    {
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
/// virtual semantic-layer assignments, evaluated `[[compliance_rules]]`,
/// and a deterministic `0.0..=100.0` compliance score.
pub fn check_document_against_standards(
    target_doc: &CadDocument,
    profile: &CadStandardsProfile,
) -> StandardsAuditReport {
    check_document_against_standards_with_metrics(target_doc, profile, &BTreeMap::new())
}

/// Check `target_doc` against `profile` while supplying optional domain-computed metrics
/// (such as `"door_min_clear_width_mm"`) for `[[compliance_rules]]` evaluation.
///
/// Built-in document metrics (`non_standard_layers_count`, `layer_property_violations_count`,
/// `non_standard_dimstyles_count`, `non_standard_textstyles_count`, `zero_layer_entity_count`,
/// `total_entities_checked`) are populated automatically; rules targeting domain metrics not
/// present in `extra_metrics` deterministically emit `status = "pending_domain_metrics"`.
pub fn check_document_against_standards_with_metrics(
    target_doc: &CadDocument,
    profile: &CadStandardsProfile,
    extra_metrics: &BTreeMap<String, f64>,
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
    let mut non_standard_textstyles_count = 0usize;
    let mut non_standard_dimstyles_count = 0usize;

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
                non_standard_textstyles_count += 1;
                total_checks += 1;
                failed_checks += 1;
                text_style_violations.push(TextStyleViolation {
                    style_name: style.name.clone(),
                    property: "standard_membership".to_string(),
                    expected: "defined_in_standards".to_string(),
                    actual: "non_standard".to_string(),
                });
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
                non_standard_dimstyles_count += 1;
                total_checks += 1;
                failed_checks += 1;
                dim_style_violations.push(DimStyleViolation {
                    style_name: dim.name.clone(),
                    property: "standard_membership".to_string(),
                    expected: "defined_in_standards".to_string(),
                    actual: "non_standard".to_string(),
                });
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

    // 5. Evaluate declarative `[[compliance_rules]]` against built-in + extra metrics
    let mut total_entities_checked = 0usize;
    let mut zero_layer_entity_count = 0usize;
    for entity in target_doc.model_space_entities() {
        total_entities_checked += 1;
        if entity.common().layer.trim().eq_ignore_ascii_case("0") {
            zero_layer_entity_count += 1;
        }
    }

    let mut builtin_metrics: BTreeMap<String, f64> = BTreeMap::new();
    builtin_metrics.insert(
        "non_standard_layers_count".to_string(),
        non_standard_layers.len() as f64,
    );
    builtin_metrics.insert(
        "layer_property_violations_count".to_string(),
        layer_property_violations.len() as f64,
    );
    builtin_metrics.insert(
        "non_standard_dimstyles_count".to_string(),
        non_standard_dimstyles_count as f64,
    );
    builtin_metrics.insert(
        "non_standard_textstyles_count".to_string(),
        non_standard_textstyles_count as f64,
    );
    builtin_metrics.insert(
        "text_style_violations_count".to_string(),
        text_style_violations.len() as f64,
    );
    builtin_metrics.insert(
        "dim_style_violations_count".to_string(),
        dim_style_violations.len() as f64,
    );
    builtin_metrics.insert(
        "zero_layer_entity_count".to_string(),
        zero_layer_entity_count as f64,
    );
    builtin_metrics.insert(
        "total_entities_checked".to_string(),
        total_entities_checked as f64,
    );

    let mut compliance_rule_results = Vec::with_capacity(profile.compliance_rules.len());
    let mut rule_violations_count = 0usize;

    for rule in &profile.compliance_rules {
        let res = evaluate_single_compliance_rule(
            target_doc,
            rule,
            &builtin_metrics,
            extra_metrics,
        );
        match res.status.as_str() {
            "passed" => {
                total_checks += 1;
            }
            "violated" => {
                total_checks += 1;
                failed_checks += 1;
                rule_violations_count += 1;
            }
            _ => {}
        }
        compliance_rule_results.push(res);
    }

    let total_violations = non_standard_layers.len()
        + layer_property_violations.len()
        + text_style_violations.len()
        + dim_style_violations.len()
        + rule_violations_count;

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
        compliance_rule_results,
        total_checked_items: total_checks,
        total_violations,
        compliance_score,
    }
}

fn entity_matches_where_prop(
    ent: &acadrust::EntityType,
    where_prop: &BTreeMap<String, Vec<String>>,
) -> bool {
    let common = ent.common();
    for (k, allowed) in where_prop {
        if allowed.is_empty() {
            continue;
        }
        let kl = k.trim().to_ascii_lowercase();
        match kl.as_str() {
            "layer" => {
                let actual = common.layer.trim();
                if !allowed.iter().any(|v| v.trim().eq_ignore_ascii_case(actual)) {
                    return false;
                }
            }
            "linetype" => {
                let actual = common.linetype.trim();
                if !allowed.iter().any(|v| v.trim().eq_ignore_ascii_case(actual)) {
                    return false;
                }
            }
            "entity_type" | "type" => {
                // Match canonical DXF type name via `entity_type()` (O(1), zero Debug formatting,
                // matches POLYLINE / ATTDEF / 3DFACE / ACAD_TABLE cleanly; #5.15).
                let dxf_ty = ent.entity_type();
                if !allowed.iter().any(|v| v.trim().eq_ignore_ascii_case(dxf_ty)) {
                    return false;
                }
            }
            "color" | "aci" => {
                let actual: String = match common.color {
                    acadrust::types::Color::Index(i) => i.to_string(),
                    acadrust::types::Color::ByLayer => "bylayer".to_string(),
                    acadrust::types::Color::ByBlock => "byblock".to_string(),
                    _ => "other".to_string(),
                };
                if !allowed
                    .iter()
                    .any(|v| v.trim().eq_ignore_ascii_case(actual.as_str()))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn lookup_metric_value(map: &BTreeMap<String, f64>, target: &str) -> Option<f64> {
    if let Some(&v) = map.get(target) {
        return Some(v);
    }
    let trimmed = target.trim();
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
        .map(|(_, &v)| v)
}

fn evaluate_single_compliance_rule(
    target_doc: &CadDocument,
    rule: &ComplianceRule,
    builtin_metrics: &BTreeMap<String, f64>,
    extra_metrics: &BTreeMap<String, f64>,
) -> ComplianceRuleResult {
    let effective_min = rule.effective_min();
    let effective_max = rule.effective_max();
    let effective_equals = rule.equals.clone();
    let severity = rule.effective_severity();

    let mut metric_opt = lookup_metric_value(extra_metrics, &rule.target)
        .or_else(|| lookup_metric_value(builtin_metrics, &rule.target));

    // Evaluate declarative `where_prop` filters against document entities when no external metric
    // was supplied and the rule checks entity-level counts/presence (not external geometric widths/areas).
    if metric_opt.is_none()
        && !rule.where_prop.is_empty()
        && rule.assert_min_width_mm.is_none()
        && rule.assert_max_width_mm.is_none()
        && rule.assert_min_area_m2.is_none()
        && rule.assert_max_area_m2.is_none()
    {
        let matched = target_doc
            .model_space_entities()
            .filter(|ent| entity_matches_where_prop(ent, &rule.where_prop))
            .count();
        metric_opt = Some(matched as f64);
    }

    if let Some(obs_num) = metric_opt {
        let obs_str = format_metric_number(obs_num);
        let mut violations = Vec::new();

        if let Some(min_v) = effective_min {
            if !obs_num.is_finite() || obs_num + 1e-9 < min_v {
                violations.push(format!(
                    "observed {} < min {}",
                    obs_str,
                    format_metric_number(min_v)
                ));
            }
        }
        if let Some(max_v) = effective_max {
            if !obs_num.is_finite() || obs_num - 1e-9 > max_v {
                violations.push(format!(
                    "observed {} > max {}",
                    obs_str,
                    format_metric_number(max_v)
                ));
            }
        }
        if let Some(eq_s) = &effective_equals {
            let eq_trimmed = eq_s.trim();
            if let Ok(eq_num) = eq_trimmed.parse::<f64>() {
                if !obs_num.is_finite() || (obs_num - eq_num).abs() > 1e-6 {
                    violations.push(format!("observed {obs_str} != equals {eq_trimmed}"));
                }
            } else if !obs_str.eq_ignore_ascii_case(eq_trimmed) {
                violations.push(format!("observed '{obs_str}' != equals '{eq_trimmed}'"));
            }
        }
        if let Some(pat) = &rule.required_layer_regex {
            let matched = compile_bounded_rule_regex(pat).is_ok_and(|re| {
                target_doc
                    .layers
                    .iter()
                    .any(|l| !l.name.contains('|') && re.is_match(&l.name))
            });
            if !matched {
                violations.push(format!(
                    "no document layer matched required_layer_regex '{pat}'"
                ));
            }
        }

        let (status, detail) = if violations.is_empty() {
            (
                "passed".to_string(),
                format!("{} = {} satisfies rule {}", rule.target, obs_str, rule.id),
            )
        } else {
            (
                "violated".to_string(),
                format!(
                    "Rule {} ({}) violated: {}",
                    rule.id,
                    rule.target,
                    violations.join("; ")
                ),
            )
        };

        return ComplianceRuleResult {
            id: rule.id.clone(),
            target: rule.target.clone(),
            severity,
            status,
            observed_number: Some(obs_num),
            observed_text: effective_equals.as_ref().map(|_| obs_str),
            min: effective_min,
            max: effective_max,
            equals: effective_equals,
            detail,
        };
    }

    // Pure required_layer_regex rule without numeric/string metric threshold
    if let Some(pat) = &rule.required_layer_regex {
        if effective_min.is_none() && effective_max.is_none() && effective_equals.is_none() {
            match compile_bounded_rule_regex(pat) {
                Ok(re) => {
                    let matched_layer = target_doc
                        .layers
                        .iter()
                        .find(|l| !l.name.contains('|') && re.is_match(&l.name))
                        .map(|l| l.name.clone());
                    return if let Some(layer_name) = matched_layer {
                        ComplianceRuleResult {
                            id: rule.id.clone(),
                            target: rule.target.clone(),
                            severity,
                            status: "passed".to_string(),
                            observed_number: Some(1.0),
                            observed_text: Some(layer_name.clone()),
                            min: None,
                            max: None,
                            equals: None,
                            detail: format!(
                                "Layer '{layer_name}' matched required_layer_regex '{pat}'"
                            ),
                        }
                    } else {
                        ComplianceRuleResult {
                            id: rule.id.clone(),
                            target: rule.target.clone(),
                            severity,
                            status: "violated".to_string(),
                            observed_number: Some(0.0),
                            observed_text: None,
                            min: None,
                            max: None,
                            equals: None,
                            detail: format!(
                                "No document layer matched required_layer_regex '{pat}'"
                            ),
                        }
                    };
                }
                Err(err) => {
                    return ComplianceRuleResult {
                        id: rule.id.clone(),
                        target: rule.target.clone(),
                        severity,
                        status: "violated".to_string(),
                        observed_number: None,
                        observed_text: None,
                        min: None,
                        max: None,
                        equals: None,
                        detail: format!("Invalid required_layer_regex '{pat}': {err}"),
                    };
                }
            }
        }
    }

    ComplianceRuleResult {
        id: rule.id.clone(),
        target: rule.target.clone(),
        severity,
        status: "pending_domain_metrics".to_string(),
        observed_number: None,
        observed_text: None,
        min: effective_min,
        max: effective_max,
        equals: effective_equals,
        detail: format!(
            "Domain metric '{}' not yet supplied; pass domain measurements via check_document_against_standards_with_metrics",
            rule.target
        ),
    }
}

fn format_metric_number(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    let rounded = (v * 10_000.0).round() / 10_000.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

struct CompiledSemanticMatcher<'a> {
    raw: &'a SemanticLayerMatcher,
    layer_re: Option<Option<Regex>>,
    linetype_re: Option<Option<Regex>>,
    block_re: Option<Option<Regex>>,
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

    // Precompile all regex patterns once before scanning entities.
    let compiled_classes: Vec<(&str, Vec<CompiledSemanticMatcher<'_>>)> = profile
        .semantic_layers
        .iter()
        .map(|(semantic_class, matchers)| {
            let compiled = matchers
                .iter()
                .map(|m| CompiledSemanticMatcher {
                    raw: m,
                    layer_re: m.layer_regex.as_deref().map(|pat| Regex::new(pat).ok()),
                    linetype_re: m.linetype_regex.as_deref().map(|pat| Regex::new(pat).ok()),
                    block_re: m.block_regex.as_deref().map(|pat| Regex::new(pat).ok()),
                })
                .collect();
            (semantic_class.as_str(), compiled)
        })
        .collect();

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

        for (semantic_class, matchers) in &compiled_classes {
            if matchers.iter().any(|cm| {
                compiled_matcher_matches_entity(
                    cm,
                    &common.layer,
                    resolved_aci,
                    resolved_lw_mm,
                    resolved_lt,
                    block_name,
                )
            }) {
                results.push(SemanticLayerMatchResult {
                    semantic_class: (*semantic_class).to_string(),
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

fn compiled_matcher_matches_entity(
    cm: &CompiledSemanticMatcher<'_>,
    layer: &str,
    aci_color: i16,
    lineweight_mm: Option<f64>,
    linetype: &str,
    block_name: Option<&str>,
) -> bool {
    let m = cm.raw;
    let mut has_criterion = false;

    if let Some(exact_layer) = &m.layer {
        has_criterion = true;
        if !layer.eq_ignore_ascii_case(exact_layer) {
            return false;
        }
    }
    if let Some(re_opt) = &cm.layer_re {
        has_criterion = true;
        match re_opt {
            Some(re) if re.is_match(layer) => {}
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
    if let Some(re_opt) = &cm.linetype_re {
        has_criterion = true;
        match re_opt {
            Some(re) if re.is_match(linetype) => {}
            _ => return false,
        }
    }
    if let Some(re_opt) = &cm.block_re {
        has_criterion = true;
        match (block_name, re_opt) {
            (Some(name), Some(re)) if re.is_match(name) => {}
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

#[cfg(test)]
mod wave1b_security_tests {
    use super::*;

    #[test]
    fn test_inherits_dws_rejects_path_traversal_and_cycles() {
        let dir = std::env::temp_dir().join(format!(
            "cad_standards_wave1b_sec_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Reject `..` path traversal
        let trav = dir.join("trav.toml");
        std::fs::write(&trav, "inherits_dws = \"../../etc/passwd\"\n").unwrap();
        let err = load_standards_from_file(&trav).expect_err("must reject .. traversal");
        assert!(err.to_string().contains("traversal"), "unexpected error: {err}");

        // 2. Reject absolute path
        let abs = dir.join("abs.toml");
        std::fs::write(&abs, "inherits_dws = \"/etc/passwd\"\n").unwrap();
        let err = load_standards_from_file(&abs).expect_err("must reject absolute inherits_dws");
        assert!(err.to_string().contains("relative"), "unexpected error: {err}");

        // 3. Reject circular inherits_dws (a.toml -> b.toml -> a.toml)
        let a = dir.join("a.toml");
        let b = dir.join("b.toml");
        std::fs::write(&a, "inherits_dws = \"b.toml\"\n").unwrap();
        std::fs::write(&b, "inherits_dws = \"a.toml\"\n").unwrap();
        let err = load_standards_from_file(&a).expect_err("must reject circular inherits_dws");
        assert!(err.to_string().contains("circular"), "unexpected error: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
