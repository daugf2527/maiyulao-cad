//! Annotative multi-scale visibility and placement transform evaluator
//! backed directly by `acadrust`'s `object_context_data` (`ObjectContextData`,
//! `ObjectContextKind`, `Scale`) and `ACDB_ANNOTATIONSCALES` extension dictionaries.

use acadrust::entities::EntityCommon;
use acadrust::objects::{
    ClassObject, ClassObjectData, ObjectContextData, ObjectContextKind, ObjectType, Scale,
};
use acadrust::types::Handle;
use acadrust::CadDocument;
use serde::{Deserialize, Serialize};

/// Target annotation scale specified by name (e.g. `"1:100"`), numeric ratio
/// (paper / drawing, e.g. `0.01`), or the document's active `$CANNOSCALE`.
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotativeScaleTarget {
    NameOrRatio(String),
    Ratio(f64),
    DocumentCurrent,
}

impl From<&str> for AnnotativeScaleTarget {
    fn from(value: &str) -> Self {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            Self::DocumentCurrent
        } else {
            Self::NameOrRatio(trimmed.to_string())
        }
    }
}

impl From<String> for AnnotativeScaleTarget {
    fn from(value: String) -> Self {
        Self::from(value.as_str())
    }
}

impl From<f64> for AnnotativeScaleTarget {
    fn from(value: f64) -> Self {
        Self::Ratio(value)
    }
}

/// Summary of an `AcDbScale` entry in `ACAD_SCALELIST`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotativeScaleInfo {
    pub handle: String,
    pub name: String,
    pub paper_units: f64,
    pub drawing_units: f64,
    pub factor: f64,
}

/// Result of evaluating an entity's annotative scale visibility and placement overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotativeEval {
    pub is_annotative: bool,
    pub visible: bool,
    pub anno_all_visible_fallback: bool,
    /// True when `ANNOALLVISIBLE` was absent in the drawing and AutoCAD's default (`1`)
    /// was applied for fallback visibility rather than an explicit `ANNOALLVISIBLE=1`.
    #[serde(default)]
    pub anno_all_visible_defaulted: bool,
    pub scale_matched: Option<String>,
    pub matched_scale_factor: Option<f64>,
    pub available_scales: Vec<String>,
    pub override_location: Option<[f64; 3]>,
    pub override_rotation: Option<f64>,
    pub override_scale_factor: Option<[f64; 3]>,
    pub context_class_name: Option<String>,
}

/// List every `Scale` (`AcDbScale`) object registered in `ACAD_SCALELIST` or `doc.objects`.
pub fn list_document_scales(doc: &CadDocument) -> Vec<AnnotativeScaleInfo> {
    let mut scales = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // Prefer ordered entries from ACAD_SCALELIST dictionary
    if let Some(root) = doc.named_objects_dictionary() {
        if let Some(list_handle) = root.get("ACAD_SCALELIST") {
            if let Some(ObjectType::Dictionary(scale_dict)) = doc.objects.get(&list_handle) {
                for (_, h) in &scale_dict.entries {
                    if let Some(ObjectType::Scale(s)) = doc.objects.get(h) {
                        if seen.insert(*h) {
                            scales.push(scale_to_info(*h, s));
                        }
                    }
                }
            }
        }
    }

    // Include any standalone Scale objects not linked under ACAD_SCALELIST
    let mut extra: Vec<(Handle, &Scale)> = doc
        .objects
        .iter()
        .filter_map(|(h, obj)| match obj {
            ObjectType::Scale(s) if !seen.contains(h) => Some((*h, s)),
            _ => None,
        })
        .collect();
    extra.sort_by_key(|(h, _)| h.value());
    for (h, s) in extra {
        scales.push(scale_to_info(h, s));
    }

    scales
}

/// Read the document's active `$CANNOSCALE` / `$CANNOSCALEVALUE`.
pub fn document_annotation_scale(doc: &CadDocument) -> AnnotativeScaleInfo {
    let raw_name = doc
        .drawing_variable("CANNOSCALE")
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            if doc.header.current_annotation_scale.trim().is_empty() {
                None
            } else {
                Some(doc.header.current_annotation_scale.clone())
            }
        })
        .unwrap_or_else(|| "1:1".to_string());

    // Look up matching AcDbScale in ACAD_SCALELIST
    if let Some(found) = list_document_scales(doc)
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(&raw_name))
    {
        return found;
    }

    let factor = if doc.header.annotation_scale_value > 0.0
        && doc.header.annotation_scale_value.is_finite()
    {
        doc.header.annotation_scale_value
    } else {
        parse_scale_ratio(&raw_name).unwrap_or(1.0)
    };
    let (paper_units, drawing_units) = if factor >= 1.0 {
        (factor, 1.0)
    } else if factor > 0.0 {
        (1.0, 1.0 / factor)
    } else {
        (1.0, 1.0)
    };

    AnnotativeScaleInfo {
        handle: "0".to_string(),
        name: raw_name,
        paper_units,
        drawing_units,
        factor,
    }
}

/// Read the explicit `ANNOALLVISIBLE` setting from `AcDbVariableDictionary` or header custom
/// properties. Returns `None` when the variable is absent in the document.
pub fn document_anno_all_visible_opt(doc: &CadDocument) -> Option<bool> {
    if let Some(val) = doc.drawing_variable("ANNOALLVISIBLE") {
        return Some(parse_cad_bool(val));
    }
    if let Some((_, val)) = doc
        .summary_info
        .custom_properties
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ANNOALLVISIBLE"))
    {
        return Some(parse_cad_bool(val));
    }
    None
}

/// Read the effective `ANNOALLVISIBLE` setting, defaulting to `true` (AutoCAD initial value `1`)
/// when the variable is not stored in the document.
pub fn document_anno_all_visible(doc: &CadDocument) -> bool {
    document_anno_all_visible_opt(doc).unwrap_or(true)
}

/// Evaluate whether an entity is visible at `target_scale_name_or_ratio` and
/// return any per-scale placement overrides decoded from `object_context_data`
/// (`ACDB_ANNOTATIONSCALES` → `ObjectContextData`).
///
/// Honors `ANNOALLVISIBLE` when no representation matches the target scale.
pub fn evaluate_annotative_visibility_and_transform(
    doc: &CadDocument,
    entity_common: &EntityCommon,
    target_scale_name_or_ratio: impl Into<AnnotativeScaleTarget>,
) -> AnnotativeEval {
    let target = target_scale_name_or_ratio.into();
    let leaves = collect_annotative_context_leaves(doc, entity_common);

    // Non-annotative entities have no ACDB_ANNOTATIONSCALES leaves and remain visible.
    if leaves.is_empty() {
        return AnnotativeEval {
            is_annotative: false,
            visible: true,
            anno_all_visible_fallback: false,
            anno_all_visible_defaulted: false,
            scale_matched: None,
            matched_scale_factor: None,
            available_scales: Vec::new(),
            override_location: None,
            override_rotation: None,
            override_scale_factor: None,
            context_class_name: None,
        };
    }

    let (target_name, target_ratio) = resolve_target_scale(doc, &target);

    let mut available_scales = Vec::new();
    let mut matched_leaf: Option<(&ContextLeaf<'_>, Option<AnnotativeScaleInfo>)> = None;
    let mut default_leaf: Option<(&ContextLeaf<'_>, Option<AnnotativeScaleInfo>)> = None;

    for leaf in &leaves {
        let scale_info = resolve_scale_handle(doc, leaf.scale_handle);
        if let Some(info) = &scale_info {
            available_scales.push(info.name.clone());
        } else {
            available_scales.push(format!("handle:{:X}", leaf.scale_handle.value()));
        }

        if leaf.is_default && default_leaf.is_none() {
            default_leaf = Some((leaf, scale_info.clone()));
        }

        if matched_leaf.is_none() && scale_matches(scale_info.as_ref(), target_name.as_deref(), target_ratio) {
            matched_leaf = Some((leaf, scale_info));
        }
    }

    if let Some((leaf, scale_info)) = matched_leaf {
        let (loc, rot, sf, class_name) = extract_context_transform(leaf.data);
        return AnnotativeEval {
            is_annotative: true,
            visible: true,
            anno_all_visible_fallback: false,
            anno_all_visible_defaulted: false,
            scale_matched: scale_info
                .as_ref()
                .map(|s| s.name.clone())
                .or(target_name),
            matched_scale_factor: scale_info.as_ref().map(|s| s.factor).or(target_ratio),
            available_scales,
            override_location: loc,
            override_rotation: rot,
            override_scale_factor: sf,
            context_class_name: class_name,
        };
    }

    // Target scale not present on this annotative entity: honor ANNOALLVISIBLE fallback.
    // Distinguish explicit `0` (hide) from missing (AutoCAD default `1`, visible + defaulted flag).
    let explicit_anno_all_visible = document_anno_all_visible_opt(doc);
    let effective_anno_all_visible = explicit_anno_all_visible.unwrap_or(true);
    if effective_anno_all_visible {
        let fallback = default_leaf.or_else(|| {
            leaves
                .first()
                .map(|l| (l, resolve_scale_handle(doc, l.scale_handle)))
        });
        let (loc, rot, sf, class_name, matched_name, matched_factor) = match fallback {
            Some((leaf, info)) => {
                let (loc, rot, sf, cls) = extract_context_transform(leaf.data);
                (
                    loc,
                    rot,
                    sf,
                    cls,
                    info.as_ref().map(|s| s.name.clone()),
                    info.as_ref().map(|s| s.factor),
                )
            }
            None => (None, None, None, None, None, None),
        };
        return AnnotativeEval {
            is_annotative: true,
            visible: true,
            anno_all_visible_fallback: true,
            anno_all_visible_defaulted: explicit_anno_all_visible.is_none(),
            scale_matched: matched_name,
            matched_scale_factor: matched_factor,
            available_scales,
            override_location: loc,
            override_rotation: rot,
            override_scale_factor: sf,
            context_class_name: class_name,
        };
    }

    AnnotativeEval {
        is_annotative: true,
        visible: false,
        anno_all_visible_fallback: false,
        anno_all_visible_defaulted: false,
        scale_matched: None,
        matched_scale_factor: None,
        available_scales,
        override_location: None,
        override_rotation: None,
        override_scale_factor: None,
        context_class_name: None,
    }
}

struct ContextLeaf<'a> {
    scale_handle: Handle,
    is_default: bool,
    data: Option<&'a ObjectContextData>,
}

fn collect_annotative_context_leaves<'a>(
    doc: &'a CadDocument,
    entity_common: &EntityCommon,
) -> Vec<ContextLeaf<'a>> {
    let Some(xdict_handle) = entity_common
        .xdictionary_handle
        .or_else(|| doc.extension_dictionary_handle(entity_common.handle))
    else {
        return Vec::new();
    };

    let Some(ObjectType::Dictionary(xdict)) = doc.objects.get(&xdict_handle) else {
        return Vec::new();
    };

    let mut leaf_handles = Vec::new();

    // Standard chain: xdict -> "AcDbContextDataManager" -> "ACDB_ANNOTATIONSCALES" -> "*An"
    if let Some(mgr_handle) = xdict.get("AcDbContextDataManager") {
        match doc.objects.get(&mgr_handle) {
            Some(ObjectType::Dictionary(mgr_dict)) => {
                if let Some(scales_handle) = mgr_dict.get("ACDB_ANNOTATIONSCALES") {
                    if let Some(ObjectType::Dictionary(scales_dict)) = doc.objects.get(&scales_handle)
                    {
                        leaf_handles.extend(scales_dict.values());
                    }
                }
            }
            Some(ObjectType::ClassObject(ClassObject {
                data: ClassObjectData::ContextDataManager(mgr),
                ..
            })) => {
                for sub in &mgr.sub_managers {
                    for entry in &sub.entries {
                        leaf_handles.push(entry.item);
                    }
                }
            }
            _ => {}
        }
    }

    // Direct ACDB_ANNOTATIONSCALES shortcut if attached straight to xdict
    if leaf_handles.is_empty() {
        if let Some(scales_handle) = xdict.get("ACDB_ANNOTATIONSCALES") {
            if let Some(ObjectType::Dictionary(scales_dict)) = doc.objects.get(&scales_handle) {
                leaf_handles.extend(scales_dict.values());
            }
        }
    }

    let mut leaves = Vec::new();
    for leaf_h in leaf_handles {
        match doc.objects.get(&leaf_h) {
            Some(ObjectType::ObjectContextData(ctx)) => {
                leaves.push(ContextLeaf {
                    scale_handle: ctx.scale,
                    is_default: ctx.is_default,
                    data: Some(ctx),
                });
            }
            _ => {
                // Fallback to `CadDocument::context_scales` side-view for opaque leaves
                if let Some(&scale_h) = doc.context_scales.get(&leaf_h) {
                    leaves.push(ContextLeaf {
                        scale_handle: scale_h,
                        is_default: false,
                        data: None,
                    });
                }
            }
        }
    }
    leaves
}

fn extract_context_transform(
    data: Option<&ObjectContextData>,
) -> (
    Option<[f64; 3]>,
    Option<f64>,
    Option<[f64; 3]>,
    Option<String>,
) {
    let Some(ctx) = data else {
        return (None, None, None, None);
    };
    let class_name = Some(ctx.class_name().to_string());
    match &ctx.kind {
        ObjectContextKind::MText(m) => {
            let rot = if m.x_axis_dir.x.abs() > 1e-12 || m.x_axis_dir.y.abs() > 1e-12 {
                Some(m.x_axis_dir.y.atan2(m.x_axis_dir.x))
            } else {
                Some(0.0)
            };
            (
                Some([m.insertion.x, m.insertion.y, m.insertion.z]),
                rot,
                None,
                class_name,
            )
        }
        ObjectContextKind::Text {
            insertion,
            rotation,
            ..
        } => (
            Some([insertion.x, insertion.y, 0.0]),
            Some(*rotation),
            None,
            class_name,
        ),
        ObjectContextKind::BlkRef {
            insertion,
            rotation,
            scale_factor,
        } => (
            Some([insertion.x, insertion.y, insertion.z]),
            Some(*rotation),
            Some([scale_factor.x, scale_factor.y, scale_factor.z]),
            class_name,
        ),
        ObjectContextKind::MTextAttribute(ma) => {
            if ma.enable_context {
                if let Some(emb) = &ma.context {
                    let rot = emb.mtext.x_axis_dir.y.atan2(emb.mtext.x_axis_dir.x);
                    return (
                        Some([
                            emb.mtext.insertion.x,
                            emb.mtext.insertion.y,
                            emb.mtext.insertion.z,
                        ]),
                        Some(rot),
                        None,
                        class_name,
                    );
                }
            }
            (
                Some([ma.insertion.x, ma.insertion.y, 0.0]),
                Some(ma.rotation),
                None,
                class_name,
            )
        }
        ObjectContextKind::Dim(d) => (
            Some([d.def_pt.x, d.def_pt.y, 0.0]),
            Some(d.text_rotation),
            None,
            class_name,
        ),
        ObjectContextKind::Fcf {
            location,
            horizontal_direction,
        } => (
            Some([location.x, location.y, location.z]),
            Some(horizontal_direction.y.atan2(horizontal_direction.x)),
            None,
            class_name,
        ),
        ObjectContextKind::Leader(l) => (
            l.points.first().map(|p| [p.x, p.y, p.z]),
            Some(l.x_direction.y.atan2(l.x_direction.x)),
            None,
            class_name,
        ),
        ObjectContextKind::MLeader(ml) => (
            Some([ml.base_point.x, ml.base_point.y, ml.base_point.z]),
            None,
            None,
            class_name,
        ),
        ObjectContextKind::AnnotScale
        | ObjectContextKind::HatchScale(_)
        | ObjectContextKind::HatchView(_)
        | ObjectContextKind::Opaque => (None, None, None, class_name),
    }
}

fn resolve_scale_handle(doc: &CadDocument, handle: Handle) -> Option<AnnotativeScaleInfo> {
    match doc.objects.get(&handle) {
        Some(ObjectType::Scale(s)) => Some(scale_to_info(handle, s)),
        _ => None,
    }
}

fn scale_to_info(handle: Handle, s: &Scale) -> AnnotativeScaleInfo {
    AnnotativeScaleInfo {
        handle: format!("{:X}", handle.value()),
        name: s.name.clone(),
        paper_units: s.paper_units,
        drawing_units: s.drawing_units,
        factor: s.factor(),
    }
}

fn resolve_target_scale(
    doc: &CadDocument,
    target: &AnnotativeScaleTarget,
) -> (Option<String>, Option<f64>) {
    match target {
        AnnotativeScaleTarget::DocumentCurrent => {
            let cur = document_annotation_scale(doc);
            (Some(cur.name), Some(cur.factor))
        }
        AnnotativeScaleTarget::Ratio(r) => (None, Some(*r)),
        AnnotativeScaleTarget::NameOrRatio(s) => {
            let ratio = parse_scale_ratio(s);
            (Some(s.clone()), ratio)
        }
    }
}

fn scale_matches(
    scale: Option<&AnnotativeScaleInfo>,
    target_name: Option<&str>,
    target_ratio: Option<f64>,
) -> bool {
    let Some(scale) = scale else {
        return false;
    };
    if let Some(name) = target_name {
        if scale.name.eq_ignore_ascii_case(name) {
            return true;
        }
    }
    if let Some(ratio) = target_ratio {
        let tol = 1e-6 * ratio.abs().max(scale.factor.abs()).max(1e-9);
        if (scale.factor - ratio).abs() <= tol {
            return true;
        }
    }
    false
}

fn parse_scale_ratio(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if let Some((lhs, rhs)) = trimmed.split_once(':') {
        let a = lhs.trim().parse::<f64>().ok()?;
        let b = rhs.trim().parse::<f64>().ok()?;
        if b.abs() > 1e-12 {
            return Some(a / b);
        }
    }
    trimmed.parse::<f64>().ok().filter(|v| *v > 0.0 && v.is_finite())
}

fn parse_cad_bool(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}
