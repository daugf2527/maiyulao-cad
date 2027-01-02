//! B3: `.maiyulao-context.toml` Directory-Level Persistence, `ProjectContext`,
//! `RulePack`, Virtual Semantic Layer Evaluation & `context_verified` Unit Conversion.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Canonical per-directory context persistence filename ("ask once, reuse across 100 drawings").
pub const CONTEXT_FILE_NAME: &str = ".maiyulao-context.toml";

/// Confidence tag emitted whenever a physical unit or engineering prior is backed
/// by an explicitly provided or persisted [`ProjectContext`].
pub const CONFIDENCE_CONTEXT_VERIFIED: &str = "context_verified";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolved linear/area conversion factors to SI meters / square meters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitConversion {
    /// Canonical unit code (`"mm"`, `"cm"`, `"m"`, `"inch"`, `"foot"`).
    pub unit: String,
    /// Multiply CAD linear length by `len_to_m` to obtain meters.
    pub len_to_m: f64,
    /// Multiply CAD squared area by `area_to_m2` to obtain square meters (`len_to_m^2`).
    pub area_to_m2: f64,
    /// Provenance tag (e.g. `"context_verified"`, `"insunits_header"`, `"inferred"`).
    pub confidence: String,
}

/// Canonical base CAD length units, the single source of truth for every unit code
/// [`normalize_unit_name`] returns and [`unit_conversion_for`] converts.
pub const CANONICAL_LENGTH_UNITS: [&str; 5] = ["mm", "cm", "m", "inch", "foot"];

/// Normalize user/CLI/TOML unit strings to one of [`CANONICAL_LENGTH_UNITS`].
pub fn normalize_unit_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" | "毫米" => Some("mm"),
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" | "厘米" => Some("cm"),
        "m" | "meter" | "meters" | "metre" | "metres" | "米" => Some("m"),
        "in" | "inch" | "inches" | "英寸" => Some("inch"),
        "ft" | "foot" | "feet" | "英尺" => Some("foot"),
        _ => None,
    }
}

/// Compute exact SI conversion factors for a canonical unit string with the given confidence tag.
pub fn unit_conversion_for(unit_str: &str, confidence: &str) -> Option<UnitConversion> {
    let canonical = normalize_unit_name(unit_str)?;
    let code = match canonical {
        "inch" => 1,
        "foot" => 2,
        "mm" => 4,
        "cm" => 5,
        "m" => 6,
        _ => return None,
    };
    let (_, _, len_to_m) = insertion_unit(code)?;
    Some(UnitConversion {
        unit: canonical.to_string(),
        len_to_m,
        area_to_m2: len_to_m * len_to_m,
        confidence: confidence.to_string(),
    })
}

/// DXF insertion unit, display name, canonical symbol and SI metres per drawing unit.
/// Unknown and unitless drawings carry no implicit physical scale.
pub fn insertion_unit(code: i16) -> Option<(&'static str, &'static str, f64)> {
    Some(match code {
        1 => ("Inches", "inch", 0.0254),
        2 => ("Feet", "foot", 0.3048),
        3 => ("Miles", "mi", 1609.344),
        4 => ("Millimeters", "mm", 0.001),
        5 => ("Centimeters", "cm", 0.01),
        6 => ("Meters", "m", 1.0),
        7 => ("Kilometers", "km", 1000.0),
        8 => ("Microinches", "uin", 2.54e-8),
        9 => ("Mils", "mil", 2.54e-5),
        10 => ("Yards", "yd", 0.9144),
        11 => ("Angstroms", "angstrom", 1e-10),
        12 => ("Nanometers", "nm", 1e-9),
        13 => ("Microns", "um", 1e-6),
        14 => ("Decimeters", "dm", 0.1),
        15 => ("Decameters", "dam", 10.0),
        16 => ("Hectometers", "hm", 100.0),
        17 => ("Gigameters", "Gm", 1e9),
        18 => ("Astronomical Units", "au", 1.495978707e11),
        19 => ("Light Years", "ly", 9.4607304725808e15),
        20 => ("Parsecs", "pc", 3.085677581491367e16),
        21 => ("US Survey Feet", "ft_us", 1200.0 / 3937.0),
        22 => ("US Survey Inches", "in_us", 100.0 / 3937.0),
        23 => ("US Survey Yards", "yd_us", 3600.0 / 3937.0),
        24 => ("US Survey Miles", "mi_us", 6336000.0 / 3937.0),
        _ => return None,
    })
}

/// Drawing units per millimetre for a DXF `$INSUNITS` code: `1.0` for millimetres, `0.001`
/// for metres, `1 / 25.4` for inches. `None` for unknown and unitless drawings, which carry no
/// implicit physical scale.
pub fn mm_to_drawing_units_from_insunits(insunits: i16) -> Option<f64> {
    insertion_unit(insunits).map(|(_, _, len_to_m)| 0.001 / len_to_m)
}

pub fn unit_conversion_from_insunits(insunits: i16) -> Option<UnitConversion> {
    let (_, unit, len_to_m) = insertion_unit(insunits)?;
    Some(UnitConversion {
        unit: unit.to_owned(),
        len_to_m,
        area_to_m2: len_to_m * len_to_m,
        confidence: "insunits_header".to_owned(),
    })
}

/// Confirmed project-level priors answered via `--context` or persisted in `.maiyulao-context.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProjectContext {
    /// Confirmed engineering discipline (e.g. `"aec_arch"`, `"aec_struct"`, `"mcad_part"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Confirmed projection standard (e.g. `"first_angle"`, `"third_angle"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<String>,
    /// Confirmed base CAD length unit (`"mm"`, `"cm"`, `"m"`, `"inch"`, `"foot"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_unit: Option<String>,
    /// Optional explicit linear plot scale factor (e.g. `100.0` for `1:100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// Spatial loop closure policy (`"strict_closed"`, `"snap_micro_gaps"`, `"aec_virtual_rooms"`).
    #[serde(
        default,
        alias = "closure",
        skip_serializing_if = "Option::is_none"
    )]
    pub closure_policy: Option<String>,
    /// General engineering standard (e.g. `"GB/T 1804-m"`, `"ISO 2768-mK"`, `"seismic_grade_2"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general_standard: Option<String>,
    /// Structural seismic fortification grade (e.g. `"一级"`, `"二级"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seismic_grade: Option<String>,
    /// Legacy encoding disambiguation for R14/ANSI_1252 drawings (e.g. `"GB18030"`, `"Big5"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Target frame selector for multi-frame drawings (`"all"` or specific `frame_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_frame: Option<String>,
    /// Additional search directories for `.shx` vector fonts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shx_dirs: Vec<String>,
    /// External XREF/underlay path overrides (`missing_name -> resolved_path`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub xref_map: BTreeMap<String, String>,
    /// Confirmed meaning for anonymous/pasted blocks (`"A$C4F19B2" -> "Fire Hydrant DN65"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub anonymous_block_map: BTreeMap<String, String>,
    /// Confirmed slot mapping for headerless title blocks (`"cell_0" -> "drawing_title"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub titleblock_slot_map: BTreeMap<String, String>,
    /// Confirmed style-cluster to virtual semantic layer mapping (`"cluster_0" -> "wall"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub layer_style_mapping: BTreeMap<String, String>,
    /// Forward-compatible extra key/value context fields.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Returns `true` when `raw` matches a known legacy/CJK text encoding choice.
fn is_known_encoding_choice(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "gbk"
            | "gb18030"
            | "gb2312"
            | "big5"
            | "shift_jis"
            | "shift-jis"
            | "sjis"
            | "euc-kr"
            | "euc_kr"
            | "euckr"
            | "utf-8"
            | "utf8"
            | "windows-1252"
            | "cp1252"
            | "iso-8859-1"
            | "cp936"
            | "cp950"
            | "cp932"
            | "cp949"
            | "ansi_936"
            | "ansi_1252"
    )
}

impl ProjectContext {
    /// Fold flat MCP elicitation reply keys (`multi_frame_target`, `shx_dir`,
    /// `cluster_<idx>`, `cell_<idx>`, `anon_block_<name>`, `anonymous_block_meaning`,
    /// `custom_label`, `missing_assets_or_encoding`, `encoding`, `skip_missing_assets`,
    /// `ack`) into canonical [`ProjectContext`] fields.
    pub fn apply_flat_json_map(&mut self, obj: &Map<String, Value>) {
        fn non_empty_str(v: &Value) -> Option<&str> {
            v.as_str().map(str::trim).filter(|s| !s.is_empty())
        }

        for (key, val) in obj {
            match key.as_str() {
                "meta"
                | "context"
                | "semantic_layers"
                | "titleblock_aliases"
                | "compliance_rules"
                | "takeoff"
                | "extra" => {}
                "multi_frame_target" => {
                    if let Some(s) = non_empty_str(val) {
                        if self.target_frame.is_none() {
                            self.target_frame = Some(s.to_string());
                        }
                    }
                }
                "shx_dir" => {
                    if let Some(s) = non_empty_str(val) {
                        if !self.shx_dirs.iter().any(|d| d == s) {
                            self.shx_dirs.push(s.to_string());
                        }
                    }
                }
                "encoding" => {
                    if let Some(s) = non_empty_str(val) {
                        if self.encoding.is_none() {
                            self.encoding = Some(s.to_string());
                        }
                    }
                }
                "anonymous_block_meaning" => {
                    if let Some(s) = non_empty_str(val) {
                        self.extra
                            .insert("anonymous_block_meaning".to_string(), Value::String(s.to_string()));
                    }
                }
                "custom_label" => {
                    if let Some(s) = non_empty_str(val) {
                        self.extra
                            .insert("custom_label".to_string(), Value::String(s.to_string()));
                    }
                }
                "missing_assets_or_encoding" => {
                    if let Some(s) = non_empty_str(val) {
                        if is_known_encoding_choice(s) && self.encoding.is_none() {
                            self.encoding = Some(s.to_string());
                        }
                        if matches!(
                            s.to_ascii_lowercase().as_str(),
                            "skip_missing_assets"
                                | "ack"
                                | "continue_with_fallback"
                                | "allow_external_xrefs"
                        ) {
                            self.extra
                                .insert("skip_missing_assets".to_string(), Value::Bool(true));
                        }
                        self.extra.insert(
                            "missing_assets_or_encoding".to_string(),
                            Value::String(s.to_string()),
                        );
                    }
                }
                "skip_missing_assets" | "ack" => {
                    if !val.is_null() {
                        self.extra.insert(key.clone(), val.clone());
                    }
                }
                _ => {
                    if let Some(suffix) = key.strip_prefix("cluster_") {
                        if !suffix.is_empty() {
                            if let Some(s) = non_empty_str(val) {
                                self.layer_style_mapping
                                    .insert(key.clone(), s.to_string());
                            }
                        }
                    } else if let Some(suffix) = key.strip_prefix("cell_") {
                        if !suffix.is_empty() {
                            if let Some(s) = non_empty_str(val) {
                                self.titleblock_slot_map
                                    .insert(key.clone(), s.to_string());
                            }
                        }
                    } else if let Some(block_name) = key.strip_prefix("anon_block_") {
                        if !block_name.is_empty() {
                            if let Some(s) = non_empty_str(val) {
                                self.anonymous_block_map
                                    .insert(block_name.to_string(), s.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    /// Normalize canonical fields (such as `base_unit`, `encoding`, `shx_dirs`)
    /// and promote any flat elicitation keys stored inside `self.extra`.
    pub fn normalize_flat_keys(&mut self) {
        if let Some(raw_unit) = self.base_unit.take() {
            if let Some(norm) = normalize_unit_name(&raw_unit) {
                self.base_unit = Some(norm.to_string());
            } else if !raw_unit.trim().is_empty() {
                self.base_unit = Some(raw_unit.trim().to_string());
            }
        }
        if let Some(raw_enc) = self.encoding.take() {
            let trimmed = raw_enc.trim();
            if !trimmed.is_empty() {
                self.encoding = Some(trimmed.to_string());
            }
        }
        if let Some(raw_tf) = self.target_frame.take() {
            let trimmed = raw_tf.trim();
            if !trimmed.is_empty() {
                self.target_frame = Some(trimmed.to_string());
            }
        }
        let mut deduped_shx = Vec::with_capacity(self.shx_dirs.len());
        for dir in self.shx_dirs.drain(..) {
            let trimmed = dir.trim();
            if !trimmed.is_empty() && !deduped_shx.iter().any(|d| d == trimmed) {
                deduped_shx.push(trimmed.to_string());
            }
        }
        self.shx_dirs = deduped_shx;

        if !self.extra.is_empty() {
            let extra_map: Map<String, Value> = self
                .extra
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            self.apply_flat_json_map(&extra_map);
            self.extra.retain(|k, _| {
                k != "multi_frame_target"
                    && k != "shx_dir"
                    && !k.starts_with("cluster_")
                    && !k.starts_with("cell_")
                    && !k.starts_with("anon_block_")
            });
        }
    }

    /// Merge non-empty fields from `patch` into `self` without erasing unrelated keys.
    pub fn merge_from(&mut self, patch: &ProjectContext) {
        if let Some(ref v) = patch.domain {
            if !v.trim().is_empty() {
                self.domain = Some(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.projection {
            if !v.trim().is_empty() {
                self.projection = Some(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.base_unit {
            if let Some(norm) = normalize_unit_name(v) {
                self.base_unit = Some(norm.to_string());
            } else if !v.trim().is_empty() {
                self.base_unit = Some(v.trim().to_string());
            }
        }
        if let Some(s) = patch.scale {
            if s.is_finite() && s > 0.0 {
                self.scale = Some(s);
            }
        }
        if let Some(ref v) = patch.closure_policy {
            if !v.trim().is_empty() {
                self.closure_policy = Some(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.general_standard {
            if !v.trim().is_empty() {
                self.general_standard = Some(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.seismic_grade {
            if !v.trim().is_empty() {
                self.seismic_grade = Some(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.encoding {
            if !v.trim().is_empty() {
                self.encoding = Some(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.target_frame {
            if !v.trim().is_empty() {
                self.target_frame = Some(v.trim().to_string());
            }
        }
        for dir in &patch.shx_dirs {
            let trimmed = dir.trim();
            if !trimmed.is_empty() && !self.shx_dirs.iter().any(|d| d == trimmed) {
                self.shx_dirs.push(trimmed.to_string());
            }
        }
        for (k, v) in &patch.xref_map {
            self.xref_map.insert(k.clone(), v.clone());
        }
        for (k, v) in &patch.anonymous_block_map {
            self.anonymous_block_map.insert(k.clone(), v.clone());
        }
        for (k, v) in &patch.titleblock_slot_map {
            self.titleblock_slot_map.insert(k.clone(), v.clone());
        }
        for (k, v) in &patch.layer_style_mapping {
            self.layer_style_mapping.insert(k.clone(), v.clone());
        }
        for (k, v) in &patch.extra {
            self.extra.insert(k.clone(), v.clone());
        }
        self.normalize_flat_keys();
    }

    /// Resolve exact SI unit conversion factors with `confidence = "context_verified"`
    /// whenever `base_unit` is configured on this context.
    pub fn unit_conversion(&self) -> Option<UnitConversion> {
        let raw = self.base_unit.as_deref()?;
        unit_conversion_for(raw, CONFIDENCE_CONTEXT_VERIFIED)
    }

    /// Resolve unit conversion from `ProjectContext` first (`"context_verified"`),
    /// falling back to `$INSUNITS` (`"insunits_header"`).
    pub fn resolve_unit_with_insunits(&self, insunits: i16) -> Option<UnitConversion> {
        self.unit_conversion()
            .or_else(|| unit_conversion_from_insunits(insunits))
    }

    /// Returns `true` if no context priors are set.
    pub fn is_empty(&self) -> bool {
        self.domain.is_none()
            && self.projection.is_none()
            && self.base_unit.is_none()
            && self.scale.is_none()
            && self.closure_policy.is_none()
            && self.general_standard.is_none()
            && self.seismic_grade.is_none()
            && self.encoding.is_none()
            && self.target_frame.is_none()
            && self.shx_dirs.is_empty()
            && self.xref_map.is_empty()
            && self.anonymous_block_map.is_empty()
            && self.titleblock_slot_map.is_empty()
            && self.layer_style_mapping.is_empty()
            && self.extra.is_empty()
    }
}

/// Metadata header of a [`RulePack`] (`[meta]` table in `.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RulePackMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits_dws: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Predicate matching a raw CAD entity (including layer `"0"` dirty drawings) to a virtual semantic layer.
///
/// Every non-`None` predicate on a rule MUST match (logical AND). A rule with all
/// fields `None` never matches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SemanticLayerRule {
    /// Exact case-insensitive layer name match (e.g. `"0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Regular expression matched against the entity's raw layer name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_regex: Option<String>,
    /// Exact AutoCAD Color Index (ACI) match (e.g. `7` = white/black, `1` = red).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aci_color: Option<i16>,
    /// Inclusive minimum lineweight in millimeters (e.g. `0.30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_lineweight_mm: Option<f64>,
    /// Inclusive maximum lineweight in millimeters (e.g. `0.25`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lineweight_mm: Option<f64>,
    /// Regular expression matched against linetype name (e.g. `"CENTER|DASH"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linetype_regex: Option<String>,
    /// Optional regular expression matched against block name (for INSERT-based rules).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_regex: Option<String>,
}

impl SemanticLayerRule {
    fn predicate_count(&self) -> usize {
        usize::from(self.layer.is_some())
            + usize::from(self.layer_regex.is_some())
            + usize::from(self.aci_color.is_some())
            + usize::from(self.min_lineweight_mm.is_some())
            + usize::from(self.max_lineweight_mm.is_some())
            + usize::from(self.linetype_regex.is_some())
            + usize::from(self.block_regex.is_some())
    }

    fn matches(
        &self,
        raw_layer: &str,
        aci_color: Option<i16>,
        lineweight_mm: Option<f64>,
        linetype: Option<&str>,
        block_name: Option<&str>,
    ) -> bool {
        if self.predicate_count() == 0 {
            return false;
        }
        if let Some(ref exact_layer) = self.layer {
            if !raw_layer.eq_ignore_ascii_case(exact_layer.trim()) {
                return false;
            }
        }
        if let Some(ref pat) = self.layer_regex {
            if !cached_regex_is_match(pat, raw_layer) {
                return false;
            }
        }
        if let Some(expected_aci) = self.aci_color {
            if aci_color != Some(expected_aci) {
                return false;
            }
        }
        if let Some(min_lw) = self.min_lineweight_mm {
            let Some(lw) = lineweight_mm else {
                return false;
            };
            if !lw.is_finite() || lw + 1e-9 < min_lw {
                return false;
            }
        }
        if let Some(max_lw) = self.max_lineweight_mm {
            let Some(lw) = lineweight_mm else {
                return false;
            };
            if !lw.is_finite() || lw - 1e-9 > max_lw {
                return false;
            }
        }
        if let Some(ref pat) = self.linetype_regex {
            let Some(lt) = linetype else {
                return false;
            };
            if !cached_regex_is_match(pat, lt) {
                return false;
            }
        }
        if let Some(ref pat) = self.block_regex {
            let Some(bn) = block_name else {
                return false;
            };
            if !cached_regex_is_match(pat, bn) {
                return false;
            }
        }
        true
    }
}

fn cached_regex_is_match(pat: &str, haystack: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    if pat.len() > 2048 {
        return false;
    }
    static RE_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<Regex>>>>> = OnceLock::new();
    let lock = RE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let compiled = {
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.get(pat).cloned()
    };
    let re_opt = match compiled {
        Some(v) => v,
        None => {
            let built = regex::RegexBuilder::new(pat)
                .size_limit(2 * 1024 * 1024)
                .dfa_size_limit(2 * 1024 * 1024)
                .build()
                .ok()
                .map(Arc::new);
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            if g.len() >= 256 {
                g.clear();
            }
            g.insert(pat.to_string(), built.clone());
            built
        }
    };
    re_opt.is_some_and(|re| re.is_match(haystack))
}

/// Declarative compliance rule evaluated by domain standards checkers (`[[compliance_rules]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceRule {
    pub id: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub where_prop: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assert_min_width_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assert_max_width_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assert_min_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn default_wall_min_mm() -> f64 { 60.0 }
fn default_wall_max_mm() -> f64 { 500.0 }
fn default_door_min_mm() -> f64 { 500.0 }
fn default_door_max_mm() -> f64 { 2600.0 }
fn default_column_pocket_max_mm() -> f64 { 350.0 }
fn default_drafting_gap_max_mm() -> f64 { 175.0 }
fn default_min_room_area_m2() -> f64 { 0.45 }
fn default_min_island_area_m2() -> f64 { 0.02 }
fn default_max_island_area_m2() -> f64 { 4.0 }
fn default_door_facing_angle_deg() -> f64 { 15.0 }
fn default_min_single_line_wall_mm() -> f64 { 150.0 }
fn default_area_tight_tol_pct() -> f64 { 2.0 }
fn default_area_pass_tol_pct() -> f64 { 5.0 }
fn default_ignore_door_swings() -> bool { true }

/// Physical & geometric parameters for semantic room closure (`[takeoff.room_closure]`).
///
/// Every length is expressed in physical millimeters (`mm`) so room topology remains
/// scale-invariant across mm / cm / m / inch / foot drawings via the unified drawing scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomClosureRules {
    #[serde(default = "default_wall_min_mm")]
    pub wall_min_mm: f64,
    #[serde(default = "default_wall_max_mm")]
    pub wall_max_mm: f64,
    #[serde(default = "default_door_min_mm")]
    pub door_min_mm: f64,
    #[serde(default = "default_door_max_mm")]
    pub door_max_mm: f64,
    #[serde(default = "default_column_pocket_max_mm")]
    pub column_pocket_max_mm: f64,
    #[serde(default = "default_drafting_gap_max_mm")]
    pub drafting_gap_max_mm: f64,
    #[serde(default = "default_min_room_area_m2")]
    pub min_room_area_m2: f64,
    #[serde(default = "default_min_island_area_m2")]
    pub min_island_area_m2: f64,
    #[serde(default = "default_max_island_area_m2")]
    pub max_island_area_m2: f64,
    #[serde(default = "default_door_facing_angle_deg")]
    pub door_facing_angle_deg: f64,
    #[serde(default = "default_min_single_line_wall_mm")]
    pub min_single_line_wall_mm: f64,
    #[serde(default = "default_area_tight_tol_pct")]
    pub area_tight_tol_pct: f64,
    #[serde(default = "default_area_pass_tol_pct")]
    pub area_pass_tol_pct: f64,
    /// Exclude door-swing arc samples and door-leaf LINEs from room boundary candidates (#1117).
    #[serde(default = "default_ignore_door_swings")]
    pub ignore_door_swings: bool,
}

impl Default for RoomClosureRules {
    fn default() -> Self {
        Self {
            wall_min_mm: default_wall_min_mm(),
            wall_max_mm: default_wall_max_mm(),
            door_min_mm: default_door_min_mm(),
            door_max_mm: default_door_max_mm(),
            column_pocket_max_mm: default_column_pocket_max_mm(),
            drafting_gap_max_mm: default_drafting_gap_max_mm(),
            min_room_area_m2: default_min_room_area_m2(),
            min_island_area_m2: default_min_island_area_m2(),
            max_island_area_m2: default_max_island_area_m2(),
            door_facing_angle_deg: default_door_facing_angle_deg(),
            min_single_line_wall_mm: default_min_single_line_wall_mm(),
            area_tight_tol_pct: default_area_tight_tol_pct(),
            area_pass_tol_pct: default_area_pass_tol_pct(),
            ignore_door_swings: default_ignore_door_swings(),
        }
    }
}

/// Declarative column-header schema for room-area & capacity schedule tables
/// (`[[takeoff.schedule_schemas]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ScheduleSchemaRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub name_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capacity_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summary_row_tokens: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_capacity_suffixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_capacity_prefixes: Vec<String>,
}

/// Declarative rule classifying CAD blocks/layers into a semantic quantity category
/// (e.g. `"seat"`, `"smoke_detector"`, `"downlight"`) (`[[takeoff.counting_rules]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CountingRule {
    pub category: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_block_tokens: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_block_tokens: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_regex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_regex: Option<String>,
}

impl CountingRule {
    /// Evaluate whether a block placement (`block_name`, optional `canonical_block`, `layer`)
    /// belongs to this counting rule.
    pub fn matches(&self, block_name: &str, canonical_block: Option<&str>, layer: &str) -> bool {
        let names = [canonical_block.unwrap_or(""), block_name];
        for raw in names {
            let t = raw.trim();
            if t.is_empty() {
                continue;
            }
            let lo = t.to_ascii_lowercase();
            if self
                .exclude_block_tokens
                .iter()
                .any(|ex| !ex.is_empty() && lo.contains(&ex.to_ascii_lowercase()))
            {
                return false;
            }
        }
        if let Some(ref lre) = self.layer_regex {
            if !lre.is_empty() && !cached_regex_is_match(lre, layer) {
                return false;
            }
        }
        if let Some(ref bre) = self.block_regex {
            if !bre.is_empty()
                && names
                    .iter()
                    .filter(|s| !s.trim().is_empty())
                    .any(|s| cached_regex_is_match(bre, s))
            {
                return true;
            }
        }
        for raw in names {
            let t = raw.trim();
            if t.is_empty() {
                continue;
            }
            let lo = t.to_ascii_lowercase();
            if self
                .include_block_tokens
                .iter()
                .any(|inc| !inc.is_empty() && lo.contains(&inc.to_ascii_lowercase()))
            {
                return true;
            }
        }
        false
    }
}

fn default_sym_min_score() -> f64 {
    0.85
}
fn default_sym_size_band_min() -> f64 {
    0.55
}
fn default_sym_size_band_max() -> f64 {
    1.80
}
fn default_sym_min_mm() -> f64 {
    30.0
}
fn default_sym_max_mm() -> f64 {
    1800.0
}
fn default_sym_min_cluster_count() -> usize {
    2
}
fn default_true_flag() -> bool {
    true
}

/// Declarative exploded-symbol takeoff parameters (`[takeoff.symbol_takeoff]`).
///
/// Governs legend-guided template matching and unsupervised 0-layer exploded-symbol
/// clustering across rotations, mirrors, and bounded scale bands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolTakeoffRules {
    #[serde(default = "default_sym_min_score")]
    pub min_score: f64,
    #[serde(default = "default_sym_size_band_min")]
    pub size_band_min: f64,
    #[serde(default = "default_sym_size_band_max")]
    pub size_band_max: f64,
    #[serde(default = "default_sym_min_mm")]
    pub min_symbol_mm: f64,
    #[serde(default = "default_sym_max_mm")]
    pub max_symbol_mm: f64,
    #[serde(default = "default_true_flag")]
    pub allow_scale: bool,
    #[serde(default = "default_true_flag")]
    pub allow_mirror: bool,
    #[serde(default = "default_true_flag")]
    pub exclude_legend_tables: bool,
    #[serde(default = "default_true_flag")]
    pub discover_unlabeled: bool,
    #[serde(default = "default_sym_min_cluster_count")]
    pub min_cluster_count: usize,
}

impl Default for SymbolTakeoffRules {
    fn default() -> Self {
        Self {
            min_score: default_sym_min_score(),
            size_band_min: default_sym_size_band_min(),
            size_band_max: default_sym_size_band_max(),
            min_symbol_mm: default_sym_min_mm(),
            max_symbol_mm: default_sym_max_mm(),
            allow_scale: true,
            allow_mirror: true,
            exclude_legend_tables: true,
            discover_unlabeled: true,
            min_cluster_count: default_sym_min_cluster_count(),
        }
    }
}

/// Optional project-specific room name selection. The geometry and the full
/// label list are independent of these regexes. Use anchors for exact values.
/// A matching rule decides the name score before the built-in text heuristics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RoomLabelRules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_regex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_regex: Option<String>,
}

impl RoomLabelRules {
    /// An explicit exclusion takes priority over a preference.
    pub fn name_preference(&self, label: &str) -> Option<bool> {
        let matches = |pat: &str| !pat.is_empty() && cached_regex_is_match(pat, label);
        if self.exclude_regex.as_deref().is_some_and(matches) {
            Some(false)
        } else if self.prefer_regex.as_deref().is_some_and(matches) {
            Some(true)
        } else {
            None
        }
    }
}

/// Declarative quantity-takeoff rules section on [`RulePack`] (`[takeoff]`).
///
/// Open-source engines consume this strictly as typed configuration; domain packs and
/// vertical industry plugins override thresholds, schedules, and counting rules via TOML/JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TakeoffRules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_closure: Option<RoomClosureRules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_labels: Option<RoomLabelRules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_takeoff: Option<SymbolTakeoffRules>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedule_schemas: Vec<ScheduleSchemaRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counting_rules: Vec<CountingRule>,
}

impl TakeoffRules {
    pub fn is_empty(&self) -> bool {
        self.room_closure.is_none()
            && self.room_labels.is_none()
            && self.symbol_takeoff.is_none()
            && self.schedule_schemas.is_empty()
            && self.counting_rules.is_empty()
    }
}

/// Unified declarative rule pack + project context stored in `.maiyulao-context.toml`
/// or external institute `.toml` / `.json` standards packs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RulePack {
    #[serde(default)]
    pub meta: RulePackMeta,
    #[serde(default)]
    pub context: ProjectContext,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub semantic_layers: BTreeMap<String, Vec<SemanticLayerRule>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub titleblock_aliases: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compliance_rules: Vec<ComplianceRule>,
    #[serde(default, skip_serializing_if = "TakeoffRules::is_empty")]
    pub takeoff: TakeoffRules,
}

impl RulePack {
    /// Parse a `RulePack` from TOML text.
    ///
    /// Supports both structured `[context]` tables and convenience top-level context keys
    /// (`domain`, `base_unit`, `closure_policy`, etc.).
    pub fn from_toml_str(toml_str: &str) -> Result<Self, String> {
        let raw_val: toml::Value =
            toml::from_str(toml_str).map_err(|e| format!("Invalid TOML rule pack: {e}"))?;
        let mut pack: RulePack = toml::from_str(toml_str)
            .map_err(|e| format!("Failed decoding RulePack from TOML: {e}"))?;
        // Also accept top-level flat context keys if `[context]` was omitted.
        if let Some(table) = raw_val.as_table() {
            if !table.contains_key("context") {
                if let Ok(flat_ctx) = raw_val.clone().try_into::<ProjectContext>() {
                    if !flat_ctx.is_empty() {
                        pack.context.merge_from(&flat_ctx);
                    }
                }
            }
            if let Ok(Value::Object(top_obj)) = serde_json::to_value(&raw_val) {
                if let Some(ctx_obj) = top_obj.get("context").and_then(Value::as_object) {
                    pack.context.apply_flat_json_map(ctx_obj);
                }
                if !top_obj.contains_key("context") {
                    pack.context.apply_flat_json_map(&top_obj);
                }
            }
        }
        pack.context.normalize_flat_keys();
        pack.validate_regexes()?;
        Ok(pack)
    }

    /// Validate all `[semantic_layers]` regular expressions eagerly so invalid or oversized
    /// patterns never silently degrade into always-false matches.
    pub fn validate_regexes(&self) -> Result<(), String> {
        const MAX_PAT_BYTES: usize = 2048;
        for (semantic_name, rules) in &self.semantic_layers {
            for (idx, rule) in rules.iter().enumerate() {
                for (field, pat_opt) in [
                    ("layer_regex", rule.layer_regex.as_deref()),
                    ("linetype_regex", rule.linetype_regex.as_deref()),
                    ("block_regex", rule.block_regex.as_deref()),
                ] {
                    if let Some(pat) = pat_opt.filter(|s| !s.is_empty()) {
                        if pat.len() > MAX_PAT_BYTES {
                            return Err(format!(
                                "InvalidArgs: semantic_layers.{semantic_name}[{idx}].{field} exceeds maximum regex length of {MAX_PAT_BYTES} bytes"
                            ));
                        }
                        regex::RegexBuilder::new(pat)
                            .size_limit(2 * 1024 * 1024)
                            .dfa_size_limit(2 * 1024 * 1024)
                            .build()
                            .map_err(|e| {
                                format!(
                                    "InvalidArgs: semantic_layers.{semantic_name}[{idx}].{field} invalid regex: {e}"
                                )
                            })?;
                    }
                }
            }
        }
        let check = |field: &str, value: &Option<String>| {
            if let Some(pat) = value.as_deref().filter(|s| !s.is_empty()) {
                if pat.len() > MAX_PAT_BYTES {
                    return Err(format!(
                        "InvalidArgs: takeoff.{field} exceeds maximum regex length of {MAX_PAT_BYTES} bytes"
                    ));
                }
                regex::RegexBuilder::new(pat)
                    .size_limit(2 * 1024 * 1024)
                    .dfa_size_limit(2 * 1024 * 1024)
                    .build()
                    .map_err(|e| format!("InvalidArgs: takeoff.{field} invalid regex: {e}"))?;
            }
            Ok(())
        };
        for (idx, rule) in self.takeoff.counting_rules.iter().enumerate() {
            check(&format!("counting_rules[{idx}].block_regex"), &rule.block_regex)?;
            check(&format!("counting_rules[{idx}].layer_regex"), &rule.layer_regex)?;
        }
        if let Some(rules) = &self.takeoff.room_labels {
            check("room_labels.exclude_regex", &rules.exclude_regex)?;
            check("room_labels.prefer_regex", &rules.prefer_regex)?;
        }
        Ok(())
    }

    /// Serialize this `RulePack` into deterministic pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, String> {
        toml::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing RulePack to TOML: {e}"))
    }

    /// Parse a `RulePack` from a JSON string.
    ///
    /// Accepts EITHER a full `RulePack` JSON object (with `context`, `semantic_layers`, etc.)
    /// OR a flat [`ProjectContext`] / MCP elicitation reply JSON object such as
    /// `{"domain":"aec_arch","base_unit":"mm","closure_policy":"aec_virtual_rooms"}`.
    pub fn from_json_str(json_str: &str) -> Result<Self, String> {
        let val: Value = serde_json::from_str(json_str)
            .map_err(|e| format!("InvalidArgs: invalid JSON context: {e}"))?;
        let Some(obj) = val.as_object() else {
            return Err("InvalidArgs: invalid JSON context: expected a JSON object".to_string());
        };
        let has_pack_envelope = obj.contains_key("meta")
            || obj.contains_key("context")
            || obj.contains_key("semantic_layers")
            || obj.contains_key("titleblock_aliases")
            || obj.contains_key("compliance_rules")
            || obj.contains_key("takeoff");
        if has_pack_envelope {
            let mut pack: RulePack = serde_json::from_value(val.clone())
                .map_err(|e| format!("Failed decoding RulePack JSON: {e}"))?;
            if let Some(ctx_obj) = obj.get("context").and_then(Value::as_object) {
                pack.context.apply_flat_json_map(ctx_obj);
            }
            // If someone mixed flat keys alongside `semantic_layers` without `context`, merge them too.
            if !obj.contains_key("context") {
                if let Ok(flat_ctx) = serde_json::from_value::<ProjectContext>(val.clone()) {
                    pack.context.merge_from(&flat_ctx);
                }
                pack.context.apply_flat_json_map(obj);
            }
            pack.context.normalize_flat_keys();
            pack.validate_regexes()?;
            Ok(pack)
        } else {
            let mut ctx: ProjectContext = serde_json::from_value(val.clone())
                .map_err(|e| format!("Failed decoding ProjectContext JSON: {e}"))?;
            ctx.apply_flat_json_map(obj);
            ctx.normalize_flat_keys();
            Ok(RulePack {
                context: ctx,
                ..RulePack::default()
            })
        }
    }

    /// Load a `RulePack` from an explicit `.toml` or `.json` file on disk.
    /// Always embeds the rule pack file path and `RulePackError:` prefix in any parse/validation
    /// error so auto-discovered ancestor `.maiyulao-context.toml` errors are immediately actionable (#5.29).
    pub fn from_file(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        const MAX_RULE_PACK_BYTES: u64 = 1024 * 1024;
        let file = fs::File::open(path).map_err(|e| {
            format!(
                "RulePackError: failed reading context file '{}': {e}",
                path.display()
            )
        })?;
        let mut buf = Vec::new();
        file.take(MAX_RULE_PACK_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| {
                format!(
                    "RulePackError: failed reading context file '{}': {e}",
                    path.display()
                )
            })?;
        if buf.len() as u64 > MAX_RULE_PACK_BYTES {
            return Err(format!(
                "RulePackError: context file '{}' exceeds 1 MiB limit",
                path.display()
            ));
        }
        let content = String::from_utf8(buf).map_err(|e| {
            format!(
                "RulePackError: context file '{}' is not valid UTF-8: {e}",
                path.display()
            )
        })?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        let res = match ext.as_deref() {
            Some("json") => Self::from_json_str(&content),
            Some("toml") => Self::from_toml_str(&content),
            _ => {
                let trimmed = content.trim_start();
                if trimmed.starts_with('{') {
                    Self::from_json_str(&content)
                } else {
                    Self::from_toml_str(&content)
                }
            }
        };
        res.map_err(|e| format!("RulePackError in '{}': {e}", path.display()))
    }

    /// Load a `RulePack` from a CLI `--context <JSON|PATH>` argument.
    ///
    /// 1. Inline JSON string starting with `{`
    /// 2. Explicit `.toml` / `.json` file path on disk
    pub fn from_cli_context_arg(arg: &str) -> Result<Self, String> {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err("Empty --context argument".to_string());
        }
        if trimmed.starts_with('{') {
            Self::from_json_str(trimmed)
        } else {
            let path = Path::new(trimmed);
            if !path.exists() {
                return Err(format!(
                    "Context file '{}' does not exist (pass inline JSON '{{...}}' or an existing .toml/.json path)",
                    path.display()
                ));
            }
            Self::from_file(path)
        }
    }

    /// Resolve virtual semantic layer name from raw layer + entity style attributes.
    ///
    /// Enables non-standard `"0"`-layer drawings to map e.g. white `0.35mm` lines
    /// to `"wall"` and red `CENTER` lines to `"axis"`.
    /// When multiple rules match, the most specific rule (highest predicate count) wins,
    /// with deterministic lexicographical tie-breaking by semantic layer name.
    pub fn resolve_virtual_semantic_layer(
        &self,
        raw_layer: &str,
        aci_color: Option<i16>,
        lineweight_mm: Option<f64>,
        linetype: Option<&str>,
    ) -> Option<&str> {
        self.resolve_virtual_semantic_layer_with_block(
            raw_layer,
            aci_color,
            lineweight_mm,
            linetype,
            None,
        )
    }

    /// Same as [`Self::resolve_virtual_semantic_layer`], additionally accepting an optional block name
    /// for `block_regex` rules (e.g. door/window block matching).
    pub fn resolve_virtual_semantic_layer_with_block(
        &self,
        raw_layer: &str,
        aci_color: Option<i16>,
        lineweight_mm: Option<f64>,
        linetype: Option<&str>,
        block_name: Option<&str>,
    ) -> Option<&str> {
        let mut best: Option<(&str, usize)> = None;
        for (semantic_name, rules) in &self.semantic_layers {
            for rule in rules {
                if rule.matches(raw_layer, aci_color, lineweight_mm, linetype, block_name) {
                    let score = rule.predicate_count();
                    let should_replace = match best {
                        None => true,
                        Some((_, best_score)) => score > best_score,
                    };
                    if should_replace {
                        best = Some((semantic_name.as_str(), score));
                    }
                }
            }
        }
        best.map(|(name, _)| name)
    }

    /// Resolve exact SI unit conversion from `self.context.base_unit` (`confidence = "context_verified"`).
    pub fn unit_conversion(&self) -> Option<UnitConversion> {
        self.context.unit_conversion()
    }
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn resolve_abs_and_canonicalize_prefix(path: &Path) -> Result<PathBuf, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed resolving current directory: {e}"))?
            .join(path)
    };
    let clean = lexical_normalize_path(&abs);
    if let Ok(canon) = fs::canonicalize(&clean) {
        return Ok(canon);
    }

    // Walk upward until an existing directory prefix can be canonicalized,
    // then re-append any non-existent trailing path components.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = clean.as_path();
    while let Some(name) = probe.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            break;
        };
        if let Ok(mut canon) = fs::canonicalize(parent) {
            for part in tail.iter().rev() {
                canon.push(part);
            }
            return Ok(canon);
        }
        probe = parent;
    }

    Ok(clean)
}

/// Walk upward from `drawing_path`'s directory to discover the nearest `.maiyulao-context.toml`.
///
/// Stops at the nearest workspace boundary (a directory containing `.git` or `Cargo.toml`,
/// after checking that boundary directory itself) or the filesystem root.
pub fn discover_context_for_drawing(drawing_path: &Path) -> Result<Option<(PathBuf, RulePack)>, String> {
    discover_context_for_drawing_bounded(drawing_path, None)
}

/// Same as [`discover_context_for_drawing`], with an optional explicit `workspace_root` boundary.
pub fn discover_context_for_drawing_bounded(
    drawing_path: &Path,
    workspace_root: Option<&Path>,
) -> Result<Option<(PathBuf, RulePack)>, String> {
    let abs_drawing = resolve_abs_and_canonicalize_prefix(drawing_path)?;
    let start_dir = if abs_drawing.is_dir() {
        abs_drawing
    } else {
        abs_drawing
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or(abs_drawing)
    };

    let stop_boundary = match workspace_root {
        Some(stop) => Some(resolve_abs_and_canonicalize_prefix(stop)?),
        None => None,
    };
    if let Some(ref stop) = stop_boundary {
        if !start_dir.starts_with(stop) {
            return Err(format!(
                "InvalidArgs: path '{}' escapes workspace boundary '{}'",
                drawing_path.display(),
                stop.display()
            ));
        }
    }
    let mut current: Option<&Path> = Some(start_dir.as_path());

    while let Some(dir) = current {
        let candidate = dir.join(CONTEXT_FILE_NAME);
        if let Some(ref stop) = stop_boundary {
            if let Ok(meta) = fs::symlink_metadata(&candidate) {
                if meta.file_type().is_symlink() || meta.is_file() {
                    let canon = fs::canonicalize(&candidate).map_err(|_| {
                        format!(
                            "InvalidArgs: context file '{}' escapes workspace boundary '{}' (dangling or looping symbolic link)",
                            candidate.display(),
                            stop.display()
                        )
                    })?;
                    if !canon.starts_with(stop) {
                        return Err(format!(
                            "InvalidArgs: context file '{}' escapes workspace boundary '{}'",
                            candidate.display(),
                            stop.display()
                        ));
                    }
                    if canon.is_file() {
                        let pack = RulePack::from_file(&canon)?;
                        return Ok(Some((canon, pack)));
                    }
                }
            }
            if dir == stop.as_path() {
                break;
            }
        } else {
            if candidate.is_file() {
                let pack = RulePack::from_file(&candidate)?;
                return Ok(Some((candidate, pack)));
            }
            if dir.join(".git").exists() {
                // Reached repository/workspace root without finding `.maiyulao-context.toml`.
                break;
            }
        }
        current = dir.parent();
    }
    Ok(None)
}

/// Atomically merge `patch` into `<dir_path>/.maiyulao-context.toml` (`--save-context`).
///
/// Preserves existing `[meta]`, `[semantic_layers]`, `[titleblock_aliases]`,
/// `[[compliance_rules]]`, and previously confirmed context keys not overwritten by `patch`.
pub fn save_or_merge_context_toml(
    dir_path: &Path,
    patch: &ProjectContext,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir_path).map_err(|e| {
        format!(
            "Failed creating directory '{}' for {}: {e}",
            dir_path.display(),
            CONTEXT_FILE_NAME
        )
    })?;

    static CONTEXT_SAVE_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _ctx_guard = CONTEXT_SAVE_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let target_path = dir_path.join(CONTEXT_FILE_NAME);
    let mut pack = if target_path.is_file() {
        RulePack::from_file(&target_path)?
    } else {
        RulePack::default()
    };

    pack.context.merge_from(patch);
    let serialized = pack.to_toml_string()?;

    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}.tmp.{}.{}",
        CONTEXT_FILE_NAME,
        std::process::id(),
        seq
    );
    let tmp_path = dir_path.join(tmp_name);

    let cleanup = |message: String| match fs::remove_file(&tmp_path) {
        Ok(()) => message,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => message,
        Err(e) => format!("{message} (failed to remove '{}': {e})", tmp_path.display()),
    };
    fs::write(&tmp_path, serialized.as_bytes()).map_err(|e| {
        cleanup(format!(
            "Failed writing temporary context file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    fs::rename(&tmp_path, &target_path).map_err(|e| {
        cleanup(format!(
            "Failed atomically replacing '{}': {e}",
            target_path.display()
        ))
    })?;

    Ok(target_path)
}
