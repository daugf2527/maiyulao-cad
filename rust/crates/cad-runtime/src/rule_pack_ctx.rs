//! Explicit RulePack & ProjectContext resolution, persistence, and stateless helpers.
//!
//! Replaces legacy thread-local rule-pack state so every caller passes
//! `&RulePack` / `Option<&RulePack>` or compiled `TitleBlockAliasMap` explicitly across
//! thread boundaries without TLS mutation or per-entity heap allocation.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cad_plugin_api::{
    discover_context_for_drawing, discover_context_for_drawing_bounded, save_or_merge_context_toml,
    ProjectContext, RulePack,
};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::error_classify::{validate_scale_typed, CadError};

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

/// Strongly-typed `"context_applied"` envelope payload emitted whenever `pack.context`
/// is non-empty, explicitly separating runtime-consumed `effective_fields` from
/// persisted-only `saved_only_fields`.
#[derive(Debug, Clone, Serialize)]
pub struct ContextAppliedOut {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
    pub context: ProjectContext,
    pub effective_fields: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved_only_fields: Vec<&'static str>,
}

/// Use confirmed project units first without copying the project's rule maps.
pub fn model_unit_mm(pack: Option<&RulePack>, insunits: i16) -> Option<f64> {
    pack.and_then(|p| p.context.unit_conversion())
        .map(|u| u.len_to_m * 1000.0)
        .or_else(|| cad_plugin_api::rule_pack::insertion_unit(insunits).map(|(_, _, m)| m * 1000.0))
}

/// Evaluate `[semantic_layers]` rules against an entity's raw layer + visual style
/// without TLS access or heap allocation on the hot path.
#[inline]
pub fn resolve_semantic_layer<'a>(
    pack: &'a RulePack,
    raw_layer: &str,
    aci_color: Option<i16>,
    lineweight_mm: Option<f64>,
    linetype: Option<&str>,
    block_name: Option<&str>,
) -> Option<&'a str> {
    if pack.semantic_layers.is_empty() {
        return None;
    }
    pack.resolve_virtual_semantic_layer_with_block(
        raw_layer,
        aci_color,
        lineweight_mm,
        linetype,
        block_name,
    )
}

fn canonical_tb_key_from_slot(slot_name: &str) -> Option<(&'static str, bool)> {
    match slot_name.trim().to_ascii_lowercase().as_str() {
        "drawing_title" | "title" => Some(("DRAWING TITLE", false)),
        "drawing_no" | "dwg_no" | "doc_no" => Some(("DRAWING NO", false)),
        "scale" => Some(("SCALE", false)),
        "date" | "issue_date" => Some(("DATE", true)),
        "project" | "project_name" => Some(("PROJECT", false)),
        "company" | "firm" | "design_institute" => Some(("COMPANY", false)),
        "author" | "drawn" | "designed" => Some(("DRAWN", false)),
        "revision" | "rev" => Some(("REVISION", false)),
        "sheet" | "sheet_no" => Some(("SHEET", false)),
        _ => None,
    }
}

/// Pre-compile `[titleblock_aliases]` from a [`RulePack`] into a zero-external-dependency
/// kernel [`TitleBlockAliasMap`], normalizing every alias once up front.
pub fn compile_titleblock_aliases(pack: &RulePack) -> TitleBlockAliasMap {
    if pack.titleblock_aliases.is_empty() {
        return TitleBlockAliasMap::default();
    }
    let mut entries = Vec::new();
    for (slot_key, aliases) in &pack.titleblock_aliases {
        let Some(canon) = canonical_tb_key_from_slot(slot_key) else {
            continue;
        };
        for alias in aliases {
            let alias_norm: String = alias
                .trim()
                .trim_end_matches([':', '：', ';', '；', '.'])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_uppercase();
            let alias_compact: String = alias_norm
                .chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：' | ';' | '；' | '.'))
                .collect();
            if !alias_norm.is_empty() || !alias_compact.is_empty() {
                entries.push((alias_norm, alias_compact, canon));
            }
        }
    }
    TitleBlockAliasMap::from_entries(entries)
}

/// Compile `[titleblock_aliases]` into an `Option<Arc<TitleBlockAliasMap>>`, returning `None`
/// when the pack defines no valid custom aliases.
pub fn compile_titleblock_aliases_arc(pack: &RulePack) -> Option<Arc<TitleBlockAliasMap>> {
    let map = compile_titleblock_aliases(pack);
    if map.is_empty() {
        None
    } else {
        Some(Arc::new(map))
    }
}

/// Read-only resolution of effective [`RulePack`] (discovers `.maiyulao-context.toml` and
/// merges optional `--context` without writing anything to disk). Call [`persist_rule_pack_context`]
/// only after argument validation and command execution succeed.
pub fn resolve_rule_pack_readonly(
    target_path: &Path,
    context_arg: Option<&str>,
) -> Result<(Option<PathBuf>, RulePack), CadError> {
    resolve_rule_pack_readonly_bounded(target_path, context_arg, None)
}

/// [`resolve_rule_pack_readonly`] confined to `workspace_root` when one is given: the drawing
/// and a `context` file path (relative ones against the root) must resolve inside it, symbolic
/// links included, and the upward `.maiyulao-context.toml` discovery stops at the root instead
/// of the nearest `.git`. Inline JSON (`{...}`) is never read from disk and passes unchanged.
pub fn resolve_rule_pack_readonly_bounded(
    target_path: &Path,
    context_arg: Option<&str>,
    workspace_root: Option<&Path>,
) -> Result<(Option<PathBuf>, RulePack), CadError> {
    let discovered = match workspace_root {
        None => discover_context_for_drawing(target_path)?,
        Some(ws) => {
            // A drawing outside the root would walk past it to the filesystem root.
            let target = crate::path_policy::resolve_within_root(ws, target_path)?;
            discover_context_for_drawing_bounded(&target, Some(ws))?
        }
    };
    let (mut source_file, mut pack) = match discovered {
        Some((p, discovered)) => {
            if let Some(ws) = workspace_root {
                let checked = crate::path_policy::resolve_within_root(ws, &p)?;
                (Some(checked), discovered)
            } else {
                (Some(p), discovered)
            }
        }
        None => (None, RulePack::default()),
    };

    if let Some(raw) = context_arg.map(str::trim).filter(|s| !s.is_empty()) {
        let overlay = if raw.starts_with('{') {
            RulePack::from_json_str(raw)?
        } else {
            let p = match workspace_root {
                Some(ws) => crate::path_policy::resolve_within_root(ws, Path::new(raw)).map_err(|e| {
                    CadError::invalid_args(format!("context file '{raw}' refused: {}", e.message()))
                })?,
                None => PathBuf::from(raw),
            };
            if !p.exists() {
                return Err(CadError::invalid_args(format!(
                    "context file '{}' does not exist (pass inline JSON '{{...}}' or an existing .toml/.json path)",
                    p.display()
                )));
            }
            let overlay = RulePack::from_file(&p)?;
            if source_file.is_none() {
                source_file = Some(p);
            }
            overlay
        };
        merge_rule_pack(&mut pack, &overlay);
    }

    Ok((source_file, pack))
}

/// Atomically merge & persist `pack.context` into `<target_dir>/.maiyulao-context.toml`.
pub fn persist_rule_pack_context(target_path: &Path, pack: &RulePack) -> Result<PathBuf, CadError> {
    let target_dir = if target_path.is_dir() {
        target_path
    } else {
        target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    };
    save_or_merge_context_toml(target_dir, &pack.context).map_err(CadError::from)
}

fn merge_rule_pack(base: &mut RulePack, overlay: &RulePack) {
    if overlay.meta.pack_name.is_some() {
        base.meta.pack_name = overlay.meta.pack_name.clone();
    }
    if overlay.meta.version.is_some() {
        base.meta.version = overlay.meta.version.clone();
    }
    if overlay.meta.inherits_dws.is_some() {
        base.meta.inherits_dws = overlay.meta.inherits_dws.clone();
    }
    if overlay.meta.description.is_some() {
        base.meta.description = overlay.meta.description.clone();
    }
    base.context.merge_from(&overlay.context);
    for (k, v) in &overlay.semantic_layers {
        base.semantic_layers.insert(k.clone(), v.clone());
    }
    for (k, v) in &overlay.titleblock_aliases {
        base.titleblock_aliases.insert(k.clone(), v.clone());
    }
    if !overlay.compliance_rules.is_empty() {
        base.compliance_rules = overlay.compliance_rules.clone();
    }
    if overlay.takeoff.room_closure.is_some() {
        base.takeoff.room_closure = overlay.takeoff.room_closure.clone();
    }
    if overlay.takeoff.room_labels.is_some() {
        base.takeoff.room_labels = overlay.takeoff.room_labels.clone();
    }
    if overlay.takeoff.symbol_takeoff.is_some() {
        base.takeoff.symbol_takeoff = overlay.takeoff.symbol_takeoff.clone();
    }
    if !overlay.takeoff.schedule_schemas.is_empty() {
        base.takeoff.schedule_schemas = overlay.takeoff.schedule_schemas.clone();
    }
    if !overlay.takeoff.counting_rules.is_empty() {
        base.takeoff.counting_rules = overlay.takeoff.counting_rules.clone();
    }
}

/// Extract an optional `--context`-equivalent string from MCP tool arguments where
/// `"context"` may be either a JSON object or a string (inline JSON or file path).
pub fn extract_mcp_context_arg(args: &Value) -> Result<Option<String>, CadError> {
    match args.get("context") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(Value::Object(_)) => serde_json::to_string(&args["context"])
            .map(Some)
            .map_err(|e| CadError::invalid_args(format!("failed serializing MCP context object: {e}"))),
        Some(_) => Err(CadError::invalid_args(
            "'context' must be a JSON object or path string",
        )),
    }
}

/// Build a strongly-typed [`ContextAppliedOut`] whenever `pack.context` is non-empty,
/// explicitly distinguishing runtime-consumed `effective_fields` from persisted-only
/// `saved_only_fields` so callers are never misled about which context keys affect computation.
pub fn build_context_applied(
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Option<ContextAppliedOut> {
    if pack.context.is_empty() {
        return None;
    }
    let mut effective_fields: Vec<&'static str> = Vec::new();
    let mut saved_only_fields: Vec<&'static str> = Vec::new();
    let c = &pack.context;
    if c.domain.is_some() {
        effective_fields.push("domain");
    }
    if c.base_unit.is_some() {
        effective_fields.push("base_unit");
    }
    if c.scale.is_some() {
        effective_fields.push("scale");
    }
    if c.general_standard.is_some() {
        effective_fields.push("general_standard");
    }
    if c.projection.is_some() {
        effective_fields.push("projection");
    }
    if c.closure_policy.is_some() {
        saved_only_fields.push("closure_policy");
    }
    if c.target_frame.is_some() {
        saved_only_fields.push("target_frame");
    }
    if !c.layer_style_mapping.is_empty() {
        saved_only_fields.push("layer_style_mapping");
    }
    if !c.titleblock_slot_map.is_empty() {
        saved_only_fields.push("titleblock_slot_map");
    }
    if !c.anonymous_block_map.is_empty() {
        saved_only_fields.push("anonymous_block_map");
    }
    if !c.shx_dirs.is_empty() {
        saved_only_fields.push("shx_dirs");
    }
    if !c.xref_map.is_empty() {
        saved_only_fields.push("xref_map");
    }
    if c.encoding.is_some() {
        saved_only_fields.push("encoding");
    }
    if c.seismic_grade.is_some() {
        saved_only_fields.push("seismic_grade");
    }
    Some(ContextAppliedOut {
        source_file: source_file.map(|p| p.display().to_string()),
        context: pack.context.clone(),
        effective_fields,
        saved_only_fields,
    })
}

/// Serialize [`build_context_applied`] to a JSON value when `pack.context` is non-empty.
pub fn build_context_applied_json(source_file: Option<&Path>, pack: &RulePack) -> Option<Value> {
    build_context_applied(source_file, pack).and_then(|out| serde_json::to_value(out).ok())
}

/// Determine effective unit override and linear scale for `measure` by consulting
/// explicit CLI/MCP args first and falling back to `pack.context` priors.
///
/// Returns `(effective_unit, effective_scale, unit_from_context)`.
pub fn resolve_measure_priors<'a>(
    explicit_unit: Option<&'a str>,
    explicit_scale: Option<f64>,
    pack: &'a RulePack,
) -> (Option<&'a str>, Option<f64>, bool) {
    // Empty and "auto" defer to the drawing even when saved in a project.
    // Keep other spellings for the unit parser to validate as usual.
    let specifies_unit = |raw: &str| {
        let unit = raw.trim();
        !unit.is_empty() && !unit.eq_ignore_ascii_case("auto")
    };

    let (eff_unit, unit_from_context) = if explicit_unit.is_some_and(specifies_unit) {
        (explicit_unit, false)
    } else if let Some(unit) = pack.context.base_unit.as_deref().filter(|u| specifies_unit(u)) {
        (Some(unit), true)
    } else {
        (explicit_unit, false)
    };

    let eff_scale = explicit_scale.or(pack.context.scale);
    (eff_unit, eff_scale, unit_from_context)
}

/// Unit and linear scale given for one `measure --rooms` / `--symbols` call.
/// The default gives neither, so the drawing context or the drawing itself decides.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MeasureUnits {
    /// Metres per given unit; `None` for no unit or `auto`.
    pub to_m: Option<f64>,
    pub scale: Option<f64>,
    /// `scale` was saved in the drawing context together with its unit, so it is
    /// part of that prior rather than a scale the caller gave.
    pub scale_from_context: bool,
    /// Metres per unit saved in the drawing context (`base_unit`), read only when the
    /// caller gave no unit of its own. It is parsed like `--unit`, exactly as `measure`
    /// and `--only` read the same saved unit, so every takeoff accepts and rejects the
    /// same spellings.
    pub context_to_m: Option<f64>,
}

impl MeasureUnits {
    pub fn new(unit: Option<&str>, scale: Option<f64>) -> Result<Self, CadError> {
        Ok(Self {
            to_m: cad_kernel::format_units::parse_explicit_unit_to_meters(unit)?,
            scale: validate_scale_typed(scale)?,
            scale_from_context: false,
            context_to_m: None,
        })
    }

    /// The caller's own unit and scale; without a unit, the unit saved in `ctx` is the
    /// prior, and without a scale, the saved scale applies and is marked as coming from
    /// the context (both as [`resolve_measure_priors`] does). A saved unit `--unit` would
    /// reject fails here, like an invalid saved scale, instead of being ignored.
    pub fn with_context(
        unit: Option<&str>,
        scale: Option<f64>,
        ctx: &ProjectContext,
    ) -> Result<Self, CadError> {
        let mut units = Self::new(unit, scale)?;
        if units.to_m.is_none() {
            units.context_to_m =
                cad_kernel::format_units::parse_explicit_unit_to_meters(ctx.base_unit.as_deref())?;
        }
        if units.scale.is_none() {
            units.scale = validate_scale_typed(ctx.scale)?;
            units.scale_from_context = units.scale.is_some();
        }
        Ok(units)
    }

    /// What a caller that gives no unit or scale of its own uses (`audit --domain aec`,
    /// the RulePack room API): the scale saved in `pack`'s context, marked as part of its
    /// saved unit, exactly as `measure --rooms` / `--symbols` resolve it without flags.
    pub fn from_saved(pack: Option<&RulePack>) -> Result<Self, CadError> {
        pack.map_or(Ok(Self::default()), |p| Self::with_context(None, None, &p.context))
    }
}

/// Mark `measure` output with `"units_source": "context_verified"` (and confidence tag)
/// when the active physical unit came from `ProjectContext`.
pub fn mark_measure_context_verified(obj: &mut Map<String, Value>, unit_from_context: bool) {
    if !unit_from_context {
        return;
    }
    obj.insert("units_source".into(), json!("context_verified"));
    if obj
        .get("total_net_area_m2")
        .is_some_and(|v| v.is_number())
    {
        obj.insert(
            "area_m2_confidence".into(),
            json!(cad_plugin_api::CONFIDENCE_CONTEXT_VERIFIED),
        );
    }
}

/// Determine effective audit domain (`"core"`, `"aec"`, or `"mcad"`), allowing
/// `pack.context.domain` to auto-select `"aec"` or `"mcad"` when the caller left
/// `--domain` at default `"core"` (or `"auto"`).
pub fn resolve_audit_domain<'a>(explicit_domain: &'a str, pack: &RulePack) -> &'a str {
    let norm = explicit_domain.trim();
    if norm.eq_ignore_ascii_case("core") || norm.eq_ignore_ascii_case("auto") {
        if let Some(ref ctx_dom) = pack.context.domain {
            let low = ctx_dom.trim().to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "aec" | "aec_arch" | "aec_struct" | "structural" | "mep" | "civil"
            ) {
                return "aec";
            }
            if matches!(low.as_str(), "mcad" | "mcad_part" | "mechanical") {
                return "mcad";
            }
        }
        return "core";
    }
    explicit_domain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_measure_priors_and_audit_domain() {
        let pack =
            RulePack::from_json_str(r#"{"base_unit":"mm","scale":50.0,"domain":"aec_arch"}"#)
                .expect("parse pack");
        let (u, s, from_ctx) = resolve_measure_priors(None, None, &pack);
        assert_eq!(u, Some("mm"));
        assert_eq!(s, Some(50.0));
        assert!(from_ctx);

        let (u2, s2, from_ctx2) = resolve_measure_priors(Some("m"), Some(10.0), &pack);
        assert_eq!(u2, Some("m"));
        assert_eq!(s2, Some(10.0));
        assert!(!from_ctx2);

        assert_eq!(resolve_measure_priors(Some("auto"), None, &pack), (Some("mm"), Some(50.0), true));
        let mut automatic = pack.clone();
        for raw in ["auto", " AuTo ", "", "  "] {
            automatic.context.base_unit = Some(raw.into());
            assert_eq!(resolve_measure_priors(None, None, &automatic), (None, Some(50.0), false));
        }

        assert_eq!(resolve_audit_domain("core", &pack), "aec");
        assert_eq!(resolve_audit_domain("mcad", &pack), "mcad");
    }

    #[test]
    fn test_compile_titleblock_aliases_and_resolve_semantic_layer_stateless() {
        let pack = RulePack::from_json_str(
            r#"{
                "titleblock_aliases": {
                    "drawing_no": ["卷册检索号", "ARCHIVE CODE"]
                },
                "semantic_layers": {
                    "wall": [{"layer": "0", "aci_color": 7, "min_lineweight_mm": 0.30}]
                }
            }"#,
        )
        .expect("parse custom rulepack");

        let aliases = compile_titleblock_aliases(&pack);
        assert_eq!(aliases.match_raw("卷册检索号"), Some(("DRAWING NO", false)));
        assert_eq!(aliases.match_raw("Archive Code:"), Some(("DRAWING NO", false)));
        assert_eq!(aliases.match_raw("UNKNOWN LABEL"), None);

        assert_eq!(
            resolve_semantic_layer(&pack, "0", Some(7), Some(0.35), Some("CONTINUOUS"), None),
            Some("wall")
        );
        assert!(
            resolve_semantic_layer(&pack, "0", Some(7), Some(0.13), Some("CONTINUOUS"), None)
                .is_none()
        );
    }

    #[test]
    fn test_model_unit_mm_prefers_explicit_pack_context() {
        let pack = RulePack::from_json_str(r#"{"base_unit":"m"}"#).expect("parse pack");
        assert_eq!(model_unit_mm(Some(&pack), 0), Some(1000.0));
        assert_eq!(model_unit_mm(None, 0), None);
        assert_eq!(model_unit_mm(None, 4), Some(1.0));
    }

    #[test]
    fn measure_units_mark_only_a_saved_scale_as_context() {
        let pack = RulePack::from_json_str(r#"{"base_unit":"mm","scale":100.0}"#).expect("parse pack");
        let saved = MeasureUnits::with_context(None, None, &pack.context).unwrap();
        assert_eq!((saved.to_m, saved.scale, saved.scale_from_context), (None, Some(100.0), true));
        assert_eq!(saved.context_to_m, Some(0.001));
        // A caller's scale wins and is never treated as part of the saved prior.
        let given = MeasureUnits::with_context(Some("m"), Some(100.0), &pack.context).unwrap();
        assert_eq!((given.to_m, given.scale, given.scale_from_context), (Some(1.0), Some(100.0), false));
        assert_eq!(given.context_to_m, None);
        let none = MeasureUnits::with_context(None, None, &ProjectContext::default()).unwrap();
        assert_eq!(none, MeasureUnits::default());
        assert!(MeasureUnits::with_context(None, Some(0.0), &pack.context).is_err());
    }

    #[test]
    fn saved_units_without_caller_flags_match_measure() {
        let pack = RulePack::from_json_str(r#"{"base_unit":"mm","scale":10.0}"#).expect("parse pack");
        let saved = MeasureUnits::from_saved(Some(&pack)).unwrap();
        assert_eq!(saved, MeasureUnits::with_context(None, None, &pack.context).unwrap());
        assert_eq!((saved.to_m, saved.scale, saved.scale_from_context), (None, Some(10.0), true));
        assert_eq!(MeasureUnits::from_saved(None).unwrap(), MeasureUnits::default());
        let unit_only = RulePack::from_json_str(r#"{"base_unit":"mm"}"#).expect("parse pack");
        assert_eq!(
            MeasureUnits::from_saved(Some(&unit_only)).unwrap(),
            MeasureUnits { context_to_m: Some(0.001), ..MeasureUnits::default() }
        );
        for bad in [0.0, -0.0, -2.0, f64::NAN, f64::INFINITY] {
            let mut p = pack.clone();
            p.context.scale = Some(bad);
            assert!(MeasureUnits::from_saved(Some(&p)).is_err(), "scale={bad}");
        }
    }

    /// Rooms and symbols read a saved unit with the same parser as `measure`, `--only`
    /// and the saved-unit check, so a spelling one takeoff accepts no other ignores.
    #[test]
    fn saved_unit_is_parsed_like_an_explicit_unit() {
        let with_unit = |u: &str| ProjectContext { base_unit: Some(u.into()), ..Default::default() };
        for (raw, want) in [
            ("mm", 0.001),
            ("millimetre", 0.001),
            ("\u{6beb}\u{7c73}", 0.001),
            ("CM", 0.01),
            ("\u{5398}\u{7c73}", 0.01),
            ("metres", 1.0),
            ("\u{7c73}", 1.0),
            (" inch ", 0.0254),
            ("\u{82f1}\u{5bf8}", 0.0254),
            ("feet", 0.3048),
            ("\u{82f1}\u{5c3a}", 0.3048),
        ] {
            let got = MeasureUnits::with_context(None, None, &with_unit(raw)).unwrap();
            assert_eq!(got.context_to_m, Some(want), "{raw:?}");
            assert_eq!(
                got.context_to_m,
                cad_kernel::format_units::parse_explicit_unit_to_meters(Some(raw)).unwrap(),
                "{raw:?}"
            );
        }
        // `auto` and an empty unit leave the decision to the drawing.
        for raw in ["auto", "", "  "] {
            assert_eq!(MeasureUnits::with_context(None, None, &with_unit(raw)).unwrap().context_to_m, None);
        }
        // `--unit` rejects these, so `measure` fails on them; rooms and symbols no longer
        // quietly drop (or, for `dm`, apply) a saved unit the other takeoffs refuse.
        for raw in ["dm", "km", "furlong"] {
            assert!(MeasureUnits::with_context(None, None, &with_unit(raw)).is_err(), "{raw:?}");
            assert!(MeasureUnits::with_context(Some("auto"), None, &with_unit(raw)).is_err(), "{raw:?}");
            // The caller's own unit goes first; the saved one is then never read.
            let given = MeasureUnits::with_context(Some("mm"), None, &with_unit(raw)).unwrap();
            assert_eq!((given.to_m, given.context_to_m), (Some(0.001), None), "{raw:?}");
        }
    }

    #[cfg(unix)]
    mod bounded {
        use super::super::*;
        use std::fs;
        use std::os::unix::fs::symlink;

        fn unit_toml(unit: &str) -> String {
            RulePack::from_json_str(&format!(r#"{{"base_unit":"{unit}"}}"#))
                .and_then(|p| p.to_toml_string())
                .expect("context toml")
        }

        /// `<tmp>/.maiyulao-context.toml` (outside), `<tmp>/ws/sub/plan.dxf` (inside).
        fn layout() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
            let dir = tempfile::tempdir().expect("tempdir");
            let top = fs::canonicalize(dir.path()).expect("canonical tempdir");
            let ws = top.join("ws");
            fs::create_dir_all(ws.join("sub")).unwrap();
            let drawing = ws.join("sub/plan.dxf");
            fs::write(&drawing, b"0\nEOF\n").unwrap();
            fs::write(top.join(".maiyulao-context.toml"), unit_toml("m")).unwrap();
            (dir, top, ws, drawing)
        }

        #[test]
        fn discovery_stops_at_the_workspace_root() {
            let (_dir, top, ws, drawing) = layout();
            // Unbounded discovery still climbs to the parent file (no `.git` in between).
            let (src, pack) = resolve_rule_pack_readonly(&drawing, None).unwrap();
            assert_eq!(src.as_deref(), Some(top.join(".maiyulao-context.toml").as_path()));
            assert_eq!(pack.context.base_unit.as_deref(), Some("m"));
            // Bounded, the file above the workspace is never read.
            let (src, pack) = resolve_rule_pack_readonly_bounded(&drawing, None, Some(ws.as_path())).unwrap();
            assert_eq!(src, None);
            assert_eq!(pack.context.base_unit, None);
            // A file at the workspace root itself is still discovered.
            fs::write(ws.join(".maiyulao-context.toml"), unit_toml("mm")).unwrap();
            let (src, pack) = resolve_rule_pack_readonly_bounded(&drawing, None, Some(ws.as_path())).unwrap();
            assert_eq!(src.as_deref(), Some(ws.join(".maiyulao-context.toml").as_path()));
            assert_eq!(pack.context.base_unit.as_deref(), Some("mm"));
        }

        #[test]
        fn a_drawing_outside_the_workspace_is_refused() {
            let (_dir, top, ws, _drawing) = layout();
            let outside = top.join("other.dxf");
            fs::write(&outside, b"0\nEOF\n").unwrap();
            let err = resolve_rule_pack_readonly_bounded(&outside, None, Some(ws.as_path())).unwrap_err();
            assert!(err.to_string().contains("escapes workspace boundary"), "{err}");
        }

        #[test]
        fn context_file_paths_must_stay_inside_the_workspace() {
            let (_dir, top, ws, drawing) = layout();
            let outside = top.join("outside.toml");
            fs::write(&outside, unit_toml("m")).unwrap();
            symlink(&outside, ws.join("link.toml")).unwrap();
            symlink(top.join("not_yet.toml"), ws.join("dangling.toml")).unwrap();
            for raw in [
                outside.to_string_lossy().into_owned(),
                "../outside.toml".to_owned(),
                "link.toml".to_owned(),
                "dangling.toml".to_owned(),
            ] {
                let err = resolve_rule_pack_readonly_bounded(&drawing, Some(raw.as_str()), Some(ws.as_path()))
                    .expect_err(&raw);
                assert_eq!(err.code(), crate::error_classify::CadErrorCode::InvalidArgs, "{raw}");
                let text = err.to_string();
                assert!(text.contains("escapes workspace boundary"), "{raw}: {text}");
            }
            // Unbounded callers (the CLI) keep reading any path they are given.
            let outside_raw = outside.to_string_lossy().into_owned();
            let (_, pack) = resolve_rule_pack_readonly(&drawing, Some(outside_raw.as_str())).unwrap();
            assert_eq!(pack.context.base_unit.as_deref(), Some("m"));
        }

        #[test]
        fn context_inside_the_workspace_and_inline_json_are_accepted() {
            let (_dir, _top, ws, drawing) = layout();
            fs::write(ws.join("sub/ctx.toml"), unit_toml("mm")).unwrap();
            for raw in ["sub/ctx.toml".to_owned(), ws.join("sub/ctx.toml").to_string_lossy().into_owned()] {
                let (src, pack) =
                    resolve_rule_pack_readonly_bounded(&drawing, Some(raw.as_str()), Some(ws.as_path()))
                        .unwrap();
                assert_eq!(src.as_deref(), Some(ws.join("sub/ctx.toml").as_path()), "{raw}");
                assert_eq!(pack.context.base_unit.as_deref(), Some("mm"), "{raw}");
            }
            let (src, pack) =
                resolve_rule_pack_readonly_bounded(&drawing, Some(r#"{"base_unit":"cm"}"#), Some(ws.as_path()))
                    .unwrap();
            assert_eq!(src, None);
            assert_eq!(pack.context.base_unit.as_deref(), Some("cm"));
        }

        #[test]
        fn discovered_context_symlinks_cannot_escape_the_workspace() {
            let (_dir, top, ws, drawing) = layout();
            let outside = top.join("outside.toml");
            fs::write(&outside, unit_toml("m")).unwrap();
            // Symlink at workspace root and in subdir pointing outside must be refused.
            for link_path in [ws.join(".maiyulao-context.toml"), ws.join("sub/.maiyulao-context.toml")] {
                let _ = fs::remove_file(&link_path);
                symlink(&outside, &link_path).unwrap();
                let err = resolve_rule_pack_readonly_bounded(&drawing, None, Some(ws.as_path()))
                    .expect_err(&link_path.display().to_string());
                assert_eq!(err.code(), crate::error_classify::CadErrorCode::InvalidArgs, "{link_path:?}: {err}");
                assert!(err.to_string().contains("escapes workspace boundary"), "{link_path:?}: {err}");
                fs::remove_file(&link_path).unwrap();
            }
            // Dangling symlink and self-loop must be refused instead of silently skipped or looping.
            let root_ctx = ws.join(".maiyulao-context.toml");
            symlink(top.join("missing.toml"), &root_ctx).unwrap();
            let err = resolve_rule_pack_readonly_bounded(&drawing, None, Some(ws.as_path())).unwrap_err();
            assert_eq!(err.code(), crate::error_classify::CadErrorCode::InvalidArgs, "{err}");
            assert!(err.to_string().contains("escapes workspace boundary"), "{err}");
            fs::remove_file(&root_ctx).unwrap();
            symlink(&root_ctx, &root_ctx).unwrap();
            let err = resolve_rule_pack_readonly_bounded(&drawing, None, Some(ws.as_path())).unwrap_err();
            assert_eq!(err.code(), crate::error_classify::CadErrorCode::InvalidArgs, "{err}");
            assert!(err.to_string().contains("escapes workspace boundary"), "{err}");
            fs::remove_file(&root_ctx).unwrap();
            // Symlink pointing to a context file inside the workspace remains allowed.
            let shared = ws.join("shared");
            fs::create_dir_all(&shared).unwrap();
            let inside = shared.join("ctx.toml");
            fs::write(&inside, unit_toml("cm")).unwrap();
            symlink(&inside, &root_ctx).unwrap();
            let (src, pack) =
                resolve_rule_pack_readonly_bounded(&drawing, None, Some(ws.as_path())).unwrap();
            assert_eq!(src.as_deref(), Some(inside.as_path()));
            assert_eq!(pack.context.base_unit.as_deref(), Some("cm"));
            // Direct bounded discovery refuses a drawing outside workspace_root without climbing.
            let outside_dwg = top.join("outside.dxf");
            fs::write(&outside_dwg, b"0\nEOF\n").unwrap();
            let err = discover_context_for_drawing_bounded(&outside_dwg, Some(ws.as_path())).unwrap_err();
            assert!(err.contains("escapes workspace boundary"), "{err}");
        }
    }
}
