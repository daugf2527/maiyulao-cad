//! Attribute definitions live in block coordinates. Their values and positions
//! belong to individual INSERTs, with independent persistent child handles.
use super::{properties::check_text, transforms::validate_placement};
use crate::expander::{as_insert_mut, resolve_insert_block};
use acadrust::{
    entities::{AttributeDefinition, AttributeEntity, Insert},
    objects::ObjectType,
    CadDocument, EntityType, Handle, Vector3,
};
use crate::geometry_core::{attrib_justification, AttribJustification, AttribPlacement};
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
mod tests;

pub(super) type Values = BTreeMap<String, String>;

fn checked(values: Values) -> Result<Values, String> {
    let mut normalized = Values::new();
    for (tag, value) in values {
        if !value.is_empty() {
            check_text(&value)?;
        }
        if normalized.insert(tag.to_uppercase(), value).is_some() {
            return Err(format!("duplicate attribute tag {tag}"));
        }
    }
    Ok(normalized)
}
fn complete(values: Values) -> Result<(), String> {
    if let Some(tag) = values.keys().next() {
        return Err(format!("unknown attribute tag {tag}"));
    }
    Ok(())
}

pub(super) fn fresh_identity(doc: &mut CadDocument, ins: &mut Insert) {
    ins.common.handle = doc.allocate_handle();
    for a in &mut ins.attributes {
        a.common.handle = doc.allocate_handle();
        a.common.owner_handle = ins.common.handle;
        a.common.raw_record = None;
    }
    ins.seqend_handle = ins.has_attributes().then(|| doc.allocate_handle());
}

/// The justification of an attribute whose start depends on its value: the
/// preview's own rule (`attrib_justification`), limited to group 11 anchors
/// with part of the advance before them. Center (72 = 1) and Middle (4) put
/// group 11 halfway along the text, Right (2) at its end. Left keeps its start
/// at any height, and Aligned (3) and Fit (5) change height or width factor
/// instead, so none of those has a start to shift when only the value changes.
fn anchor_fraction(attr: &AttributeEntity) -> Option<AttribJustification> {
    // The readers' own test (`AttribPlacement::anchors_at_alignment_point`): a group 11
    // they cannot use, a non-finite elevation included, leaves the text at group 10,
    // so the edit keeps that start rather than shift the text it draws.
    let placement = AttribPlacement::from(attr);
    let justification = placement.justification();
    (placement.anchors_at_alignment_point() && justification.align_x > 0.)
        .then_some(justification)
}

/// The width factor and height a CAD reader regenerates this ATTRIB with. Group
/// 41 and group 40 belong to the entity: AutoCAD copies the STYLE's width factor
/// and fixed height into them when the text is created and draws with them from
/// then on, and accepts any positive width factor (`AcDbText::setWidthFactor`;
/// DXF ATTRIB group 41, default 1). The point written here is persisted, so unlike
/// the preview's `resolve_wf_h` it neither clamps the factor to a display range
/// nor lets the STYLE override an explicit 1. The STYLE, then the DXF default,
/// stand in only for a value no CAD writer accepts: non-positive or non-finite.
fn regenerated_scale(
    style: Option<&acadrust::tables::TextStyle>,
    attr: &AttributeEntity,
) -> (f64, f64) {
    let positive = |v: f64| (v.is_finite() && v > 0.).then_some(v);
    let width_factor = positive(attr.width_factor)
        .or_else(|| style.and_then(|s| positive(s.width_factor)))
        .unwrap_or(1.);
    let height = positive(attr.height.abs())
        .or_else(|| style.and_then(|s| positive(s.height)))
        .unwrap_or(0.);
    (width_factor, height)
}

/// The advance of `value` in text heights at width factor 1. Use the same
/// deterministic relative advances as scene geometry: a STYLE may name a font
/// that is unavailable or substituted on the writing host.
fn relative_advance(
    decode: &crate::decode_ctx::DocDecodeCtx,
    style: Option<&acadrust::tables::TextStyle>,
    value: &str,
) -> f64 {
    let font = style.map_or("", |s| s.font_file.as_str());
    let text = decode.decode_text(value, font);
    cad_kernel::estimate_cad_text_width(&text, 1., 1.)
}

/// The advance, in the entity's own units, a reader regenerates `attr`'s value
/// with. When group 11 holds part of the advance before it, the stored offset
/// from group 10 carries the drawing's own font calibration, as in
/// `anchored_start`; otherwise the deterministic estimate at the entity's own
/// group 40 and group 41 (`regenerated_scale`). `None` when the advance does not
/// run along the baseline: a vertical STYLE or a multiline attribute.
fn regenerated_advance(doc: &CadDocument, attr: &AttributeEntity) -> Option<f64> {
    use crate::writeback::close;
    if attr.is_multiline || attr.embedded_mtext.is_some() {
        return None;
    }
    let style = doc.text_styles.get(&attr.text_style);
    if style.is_some_and(|s| s.is_vertical) {
        return None;
    }
    // Text generation flag 2 runs the advance backwards from group 10.
    let direction = if attr.text_generation_flags & 2 != 0 {
        -1.
    } else {
        1.
    };
    let (start, anchor) = (attr.insertion_point, attr.alignment_point);
    if let Some(justification) = anchor_fraction(attr) {
        let (sin, cos) = attr.rotation.sin_cos();
        let delta = anchor - start;
        let advance = direction * (delta.x * cos + delta.y * sin) / justification.align_x;
        // Coincident points and a purely vertical offset carry no advance.
        let coincident = close(start.x, anchor.x) && close(start.y, anchor.y);
        let vertical_only = close(delta.x * cos, -delta.y * sin);
        if !coincident && !vertical_only && advance.is_finite() && advance > 0. {
            return Some(advance);
        }
    }
    let (wf, height) = regenerated_scale(style, attr);
    let decode = crate::decode_ctx::DocDecodeCtx::from_code_page(&doc.header.code_page);
    let advance = relative_advance(&decode, style, &attr.value) * height * wf;
    (advance.is_finite() && advance >= 0.).then_some(advance)
}

/// Group 11 is the anchor, but a DWG reader may draw from the cached group 10
/// until the first edit. Replace the component along the text baseline, and
/// keep the one across it: the original offset carries the drawing's own font
/// scale and handedness. A start that coincides with group 11 carries neither,
/// so both come from the text box, with the same shares the preview uses.
fn anchored_start(doc: &CadDocument, attr: &AttributeEntity, old: &str, new: &str) -> Vector3 {
    let start = attr.insertion_point;
    let justification = match anchor_fraction(attr) {
        Some(j) if old != new && !attr.is_multiline && attr.embedded_mtext.is_none() => j,
        _ => return start,
    };
    let fraction = justification.align_x;
    let style = doc.text_styles.get(&attr.text_style);
    if style.is_some_and(|s| s.is_vertical) {
        return start;
    }
    let (sin, cos) = attr.rotation.sin_cos();
    let delta = attr.alignment_point - start;
    let offset = delta.x * cos + delta.y * sin;
    // Group 11 above group 10, across the baseline.
    let rise = delta.y * cos - delta.x * sin;
    let decode = crate::decode_ctx::DocDecodeCtx::from_code_page(&doc.header.code_page);
    let before = relative_advance(&decode, style, old);
    let after = relative_advance(&decode, style, new);
    // A purely vertical displacement may project to round-off at a rotated baseline.
    let vertical_only = crate::writeback::close(delta.x * cos, -delta.y * sin);
    // Writers such as ezdxf store the anchor in both groups. That start has
    // neither the advance nor the height of the box before group 11.
    let coincident = crate::writeback::close(start.x, attr.alignment_point.x)
        && crate::writeback::close(start.y, attr.alignment_point.y);
    let (anchor_offset, anchor_rise) = if before > 0. && !vertical_only {
        (offset * (after / before), rise)
    } else {
        // Empty defaults and coincident points have no usable width to scale.
        let (wf, height) = regenerated_scale(style, attr);
        // Text generation flags: 2 mirrors the advance, 4 the height.
        let direction = if attr.text_generation_flags & 2 != 0 {
            -1.
        } else {
            1.
        };
        let upward = if attr.text_generation_flags & 4 != 0 {
            -1.
        } else {
            1.
        };
        let anchor_rise = if coincident {
            upward * justification.align_y * height
        } else {
            // A drawing's own vertical offset carries its font's real metrics.
            rise
        };
        (direction * fraction * height * wf * after, anchor_rise)
    };
    let shift = offset - anchor_offset;
    let lift = rise - anchor_rise;
    let x = start.x + shift * cos - lift * sin;
    let y = start.y + shift * sin + lift * cos;
    if x.is_finite() && y.is_finite() {
        Vector3::new(x, y, start.z)
    } else {
        start
    }
}

/// The ATTRIB an INSERT of `doc` shows for `def`: `derived_attribute` off the
/// block's own base point, in `doc` itself, so a recovered start is compared
/// against exactly the child `attach` would write.
fn placed(
    doc: &CadDocument,
    ins: &Insert,
    def: &AttributeDefinition,
    value: Option<String>,
) -> Result<AttributeEntity, crate::CadError> {
    let base = cad_kernel::block_base_point(doc, &ins.block_name);
    derived_attribute(doc, def, value, base, ins)
}

/// A file written before #932 can still have the default start with a different
/// value. A cleared value also loses its width. Recover the original calibration
/// only for instances that still match the template placement.
fn template_starts(doc: &CadDocument, ins: &Insert, values: &Values) -> BTreeMap<String, Vector3> {
    use crate::writeback::{close, near};
    let mut starts = BTreeMap::new();
    let targets: BTreeMap<_, _> = ins
        .attributes
        .iter()
        .filter(|a| anchor_fraction(a).is_some())
        .filter_map(|a| {
            let tag = a.tag.to_uppercase();
            let new = values.get(&tag)?;
            (a.value != *new).then_some((tag, (a, new)))
        })
        .collect();
    if targets.is_empty() {
        return starts;
    }
    let Some(block) = resolve_insert_block(doc, ins) else {
        return starts;
    };
    let mut seen = HashSet::new();
    for &handle in &block.entity_handles {
        let Some(EntityType::AttributeDefinition(d)) = doc.get_entity(handle) else {
            continue;
        };
        let tag = d.tag.to_uppercase();
        let Some(&(a, new)) = targets.get(&tag) else {
            continue;
        };
        if !seen.insert(tag.clone()) {
            starts.remove(&tag);
            continue;
        }
        if d.is_constant()
            || d.is_multiline
            || d.embedded_mtext.is_some()
            || d.normal != Vector3::UNIT_Z
        {
            continue;
        }
        // A frame `attach` could not have written never matches an instance.
        let Ok(original) = placed(doc, ins, d, None) else {
            continue;
        };
        // Compare with the child `attach` writes, not with the raw definition:
        // `place_attribute` rescales group 40 and 41 and shears group 51 under a
        // non-uniform INSERT, and a mirrored one may flip the generation flags.
        if a.normal != original.normal
            || a.horizontal_alignment != original.horizontal_alignment
            || a.vertical_alignment != original.vertical_alignment
            || a.text_style != original.text_style
            || a.text_generation_flags != original.text_generation_flags
            || !near(original.alignment_point, a.alignment_point)
            || !close(original.height, a.height)
            || !close(original.width_factor, a.width_factor)
            || !close(original.oblique_angle, a.oblique_angle)
            || !close(original.rotation, a.rotation)
        {
            continue;
        }
        let start = |value: &String| {
            placed(doc, ins, d, Some(value.clone())).map(|p| p.insertion_point)
        };
        if near(original.insertion_point, a.insertion_point)
            || start(&a.value).is_ok_and(|p| near(p, a.insertion_point))
        {
            if let Ok(p) = start(new) {
                starts.insert(tag, p);
            }
        }
    }
    starts
}

fn replace_value(
    doc: &CadDocument,
    attr: &mut AttributeEntity,
    value: String,
    start: Option<Vector3>,
) {
    attr.insertion_point = start.unwrap_or_else(|| anchored_start(doc, attr, &attr.value, &value));
    attr.set_value(value);
    attr.common.raw_record = None;
}

pub(super) fn attach(
    doc: &mut CadDocument,
    ins: &mut Insert,
    values: Values,
) -> Result<(), String> {
    let mut values = checked(values)?;
    let block = resolve_insert_block(doc, ins).ok_or("missing block")?;
    if block.is_anonymous()
        || block.is_model_space()
        || crate::fidelity_ext::is_xref_block(block)
        || doc.is_dynamic_block(block.handle)
    {
        return Err("expected static local definition".into());
    }
    let mut seen = HashSet::new();
    for &handle in &block.entity_handles {
        let Some(EntityType::AttributeDefinition(d)) = doc.get_entity(handle) else {
            continue;
        };
        if d.is_constant() {
            continue;
        }
        let key = d.tag.to_uppercase();
        if !seen.insert(key.clone())
            || d.is_multiline
            || d.normal != Vector3::UNIT_Z
            || d.insertion_point.z != 0.
        {
            return Err("expected unique single-line XY attribute definitions".into());
        }
        let attr =
            placed(doc, ins, d, values.remove(&key)).map_err(|e| e.message().to_owned())?;
        ins.attributes.push(attr);
    }
    complete(values)?;
    if ins.has_attributes() {
        fresh_identity(doc, ins);
    }
    Ok(())
}

/// The ATTRIB `attach` derives from one definition for `ins` in `doc`: the
/// value's start is anchored in definition coordinates (`anchored_start`), the
/// definition is taken off the block base point, then placed along its own text
/// axes by the INSERT transform (`place_attribute`). `doc` supplies MIRRTEXT and
/// the text styles and code page the value's advance is regenerated with. An
/// error is the same refusal `attach` reports, so no child is created.
/// Decompile checks source instances against this same derivation in the
/// document replay creates, because replaying `d.insert(..., { attrs })` can
/// restore nothing else (#1013).
pub(crate) fn derived_attribute(
    doc: &CadDocument,
    d: &AttributeDefinition,
    value: Option<String>,
    block_bp: Vector3,
    ins: &Insert,
) -> Result<AttributeEntity, crate::CadError> {
    let mut attr = AttributeEntity::from_definition(d, value);
    // Adjust in definition coordinates, before the signed INSERT transform.
    attr.insertion_point = anchored_start(doc, &attr, &d.default_value, &attr.value) - block_bp;
    attr.alignment_point = attr.alignment_point - block_bp;
    place_attribute(&mut attr, ins, doc)?;
    if attr.horizontal_alignment.to_value() == 0 && attr.vertical_alignment.to_value() == 0 {
        attr.alignment_point = Vector3::ZERO;
    }
    attr.rotation = attr.rotation.rem_euclid(std::f64::consts::TAU);
    Ok(attr)
}

/// The document `cad.Drawing` creates before any decompiled code runs.
/// Decompile emits no MIRRTEXT, so replay attaches each ATTRIB of a mirrored
/// INSERT under this document's MIRRTEXT and regenerates its value with this
/// document's code page.
pub(crate) fn created_document() -> CadDocument {
    CadDocument::new()
}

/// MIRRTEXT of the document `cad.Drawing` creates.
#[cfg(test)]
pub(crate) fn created_mirror_text() -> bool {
    created_document().header.mirror_text
}

// Decompose the scaled text frame, before rotating it with the INSERT. The
// baseline stretches by |Su|. Only the perpendicular component of Sv contributes
// to height. The component along Su is shear, represented by the oblique angle.
fn scale_text(attr: &mut AttributeEntity, sx: f64, sy: f64) {
    if sx == sy {
        attr.height *= sx;
        return;
    }
    let (sin, cos) = attr.rotation.sin_cos();
    let (dx, dy) = (sx * cos, sy * sin);
    let along = dx.hypot(dy);
    let (ux, uy) = (dx / along, dy / along);
    let across = ux * (sy * cos) + uy * (sx * sin);
    let shear = uy * (sy * cos) - ux * (sx * sin);
    attr.height *= across;
    attr.width_factor *= along / across;
    attr.oblique_angle = (along * attr.oblique_angle.tan() + shear).atan2(across);
    attr.rotation = dy.atan2(dx);
}

/// Reflect one ATTRIB of `doc` by `mirror`. With MIRRTEXT 0 readable text
/// moves by its whole advance to cover the mirrored box: give it the advance
/// `anchored_start` and scene geometry use (`regenerated_advance`), not
/// acadrust's generic per-glyph estimate, or a justified start no longer sits
/// at its share of the advance from group 11. acadrust applies one width to
/// every ATTRIB of an INSERT, so each is reflected on its own. `attach`
/// reflects in the block frame and the MIRROR command in the world, so a
/// mirrored INSERT and the INSERT replay derives for it agree (#932, #1013).
pub(super) fn reflect_attribute(
    doc: &CadDocument,
    attr: &mut AttributeEntity,
    mirror: &acadrust::types::Transform,
) {
    use acadrust::entities::{Entity, MirrorOptions};
    let text_width = regenerated_advance(doc, attr);
    let (start, anchor) = (attr.insertion_point, attr.alignment_point);
    attr.apply_mirror_with_options(
        mirror,
        MirrorOptions {
            mirror_text: doc.header.mirror_text,
            text_width,
            ..Default::default()
        },
    );
    // Left text with a top, middle or bottom anchor hangs from group 11, so
    // group 11 follows the readable start along the baseline, as TEXT does
    // in the MIRROR operation. Otherwise the box is drawn on the far side.
    let justification = attrib_justification(attr.horizontal_alignment, attr.vertical_alignment);
    if justification.anchor_is_alignment_point && justification.align_x == 0. {
        attr.alignment_point = mirror.apply(anchor) + (attr.insertion_point - mirror.apply(start));
    }
}

fn place_attribute(
    attr: &mut AttributeEntity,
    ins: &Insert,
    doc: &CadDocument,
) -> Result<(), crate::CadError> {
    use acadrust::types::Transform;
    let (sx, sy) = (ins.x_scale(), ins.y_scale());
    let (x, y) = (sx.abs(), sy.abs());
    // Scale both anchors in the block frame. Apply the reflection before
    // INSERT rotation so MIRRTEXT uses the same axes as the definition.
    let scaled = |p: Vector3| Vector3::new(p.x * x, p.y * y, p.z * ins.z_scale());
    attr.insertion_point = scaled(attr.insertion_point);
    attr.alignment_point = scaled(attr.alignment_point);
    scale_text(attr, x, y);
    let mut rotation = ins.rotation;
    if sx < 0. && sy < 0. {
        rotation += std::f64::consts::PI;
    } else if sx < 0. || sy < 0. {
        let axis = if sx < 0. {
            Vector3::UNIT_Y
        } else {
            Vector3::UNIT_X
        };
        let mirror = Transform::from_mirror_line(Vector3::ZERO, axis);
        reflect_attribute(doc, attr, &mirror);
        attr.oblique_angle = -attr.oblique_angle;
    }
    attr.apply_insert_transform(ins.insert_point, Vector3::new(1., 1., 1.), rotation);
    let finite = |p: Vector3| p.x.is_finite() && p.y.is_finite() && p.z.is_finite();
    if !(attr.height.is_finite()
        && attr.height > 0.
        && attr.width_factor.is_finite()
        && attr.width_factor > 0.
        && attr.rotation.is_finite()
        && attr.oblique_angle.is_finite()
        && finite(attr.insertion_point)
        && finite(attr.alignment_point))
    {
        return Err(crate::CadError::invalid_args(
            "invalid scaled attribute text frame",
        ));
    }
    Ok(())
}

pub(super) fn placement(doc: &CadDocument, h: Handle) -> Result<&EntityType, String> {
    let entity = doc.get_entity(h).ok_or("unknown placement source")?;
    let ins = cad_kernel::as_insert(entity);
    validate_placement(
        doc,
        entity,
        entity.as_entity().entity_type(),
        ins.map(|i| i.block_name.as_str()),
    )?;
    if let Some(ins) = ins {
        for a in &ins.attributes {
            let c = &a.common;
            if a.is_multiline
                || a.embedded_mtext.is_some()
                || (c.owner_handle != h && c.owner_handle != ins.common.owner_handle)
                || c.handle.is_null()
                || c.xdictionary_handle.is_some()
                || !c.reactors.is_empty()
                || !c.extended_data.is_empty()
                || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
            {
                return Err("expected independent unlocked single-line attributes".into());
            }
        }
    }
    Ok(entity)
}

pub(super) fn updated(doc: &CadDocument, h: Handle, values: Values) -> Result<EntityType, String> {
    let mut values = checked(values)?;
    let mut next = placement(doc, h)?.clone();
    let ins = as_insert_mut(&mut next).ok_or("attributes require INSERT")?;
    let mut seen = HashSet::new();
    let mut changed = false;
    let starts = template_starts(doc, ins, &values);
    for a in &mut ins.attributes {
        let tag = a.tag.to_uppercase();
        if !seen.insert(tag.clone()) {
            return Err("ambiguous attribute tag".into());
        }
        if let Some(value) = values.remove(&tag) {
            if a.is_constant() {
                return Err("constant attribute".into());
            }
            if a.value != value {
                replace_value(doc, a, value, starts.get(&tag).copied());
                changed = true;
            }
        }
    }
    complete(values)?;
    if !changed {
        return Err("set requires a changed attribute".into());
    }
    Ok(next)
}

fn is_attrib_referenced_by_field(
    doc: &CadDocument,
    ins_handle: Handle,
    attr_handle: Handle,
    tag_upper: &str,
) -> bool {
    doc.objects.values().any(|obj| {
        let ObjectType::Field(f) = obj else {
            return false;
        };
        if f.referenced_objects.contains(&attr_handle) {
            return true;
        }
        f.referenced_objects.contains(&ins_handle)
            && !tag_upper.is_empty()
            && f.code.to_ascii_uppercase().contains(tag_upper)
    })
}

fn validate_in_place_insert(doc: &CadDocument, h: Handle) -> Result<&EntityType, crate::CadError> {
    let entity = doc
        .get_entity(h)
        .ok_or_else(|| crate::CadError::invalid_args("unknown edit target"))?;
    super::transforms::unlocked_on_layout(doc, entity)
        .map_err(crate::CadError::invalid_args)?;
    let ins = cad_kernel::as_insert(entity)
        .ok_or_else(|| crate::CadError::invalid_args("attributes require INSERT"))?;
    if ins.is_minsert() {
        return Err(crate::CadError::invalid_args(
            "expected single INSERT, not MINSERT grid",
        ));
    }
    let block = resolve_insert_block(doc, ins)
        .ok_or_else(|| crate::CadError::invalid_args("missing block definition"))?;
    if block.is_model_space()
        || block.flags.is_external
        || crate::fidelity_ext::is_xref_block(block)
    {
        return Err(crate::CadError::invalid_args(
            "external reference INSERT attributes cannot be edited",
        ));
    }
    if ins
        .common
        .layer_handle
        .is_some_and(|lh| doc.recomposed_layer_handles().contains(&lh))
    {
        return Err(crate::CadError::invalid_args(
            "annotative scale-layer INSERT attributes are protected",
        ));
    }
    if let Some(xid) = ins.common.xdictionary_handle {
        let ObjectType::Dictionary(dict) = doc.objects.get(&xid).ok_or_else(|| {
            crate::CadError::invalid_args(format!("missing extension dictionary {xid}"))
        })?
        else {
            return Err(crate::CadError::invalid_args(format!(
                "invalid extension dictionary {xid}"
            )));
        };
        if dict.handle != xid
            || dict.owner != h
            || dict.entries.iter().any(|(k, _)| k == "AcDbContextDataManager")
        {
            return Err(crate::CadError::invalid_args(format!(
                "protected extension dictionary {xid}"
            )));
        }
    }
    Ok(entity)
}

fn check_editable_attrib(
    doc: &CadDocument,
    ins_handle: Handle,
    ins_owner: Handle,
    attr: &AttributeEntity,
    new_value: &str,
) -> Result<(), crate::CadError> {
    if attr.is_constant() {
        return Err(crate::CadError::invalid_args("constant attribute"));
    }
    let c = &attr.common;
    if attr.is_multiline
        || attr.embedded_mtext.is_some()
        || (c.owner_handle != ins_handle && c.owner_handle != ins_owner)
        || c.handle.is_null()
        || !c.reactors.is_empty()
        || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
    {
        return Err(crate::CadError::invalid_args(
            "expected independent unlocked single-line attributes",
        ));
    }
    if let Some(xid) = c.xdictionary_handle {
        return Err(crate::CadError::invalid_args(format!(
            "protected extension dictionary {xid} on attribute {}",
            attr.tag
        )));
    }
    let tag_upper = attr.tag.to_ascii_uppercase();
    if new_value.contains("%<")
        || is_attrib_referenced_by_field(doc, ins_handle, c.handle, &tag_upper)
    {
        return Err(crate::CadError::invalid_args(format!(
            "attribute {} is bound to or contains a dynamic field",
            attr.tag
        )));
    }
    Ok(())
}

/// Update existing single-line `ATTRIB` text values in place without moving the `INSERT`
/// or altering dynamic block `AcDbBlockRepresentation` / `AcDbBlockRepETag` records.
pub(super) fn updated_in_place(
    doc: &CadDocument,
    h: Handle,
    values: Values,
) -> Result<EntityType, crate::CadError> {
    let mut values = checked(values).map_err(crate::CadError::invalid_args)?;
    let mut next = validate_in_place_insert(doc, h)?.clone();
    let ins = as_insert_mut(&mut next)
        .ok_or_else(|| crate::CadError::invalid_args("attributes require INSERT"))?;
    let ins_owner = ins.common.owner_handle;
    let mut seen = HashSet::new();
    let mut changed = false;
    let starts = template_starts(doc, ins, &values);
    for a in &mut ins.attributes {
        let tag = a.tag.to_uppercase();
        if !seen.insert(tag.clone()) {
            return Err(crate::CadError::invalid_args("ambiguous attribute tag"));
        }
        if let Some(value) = values.remove(&tag) {
            check_editable_attrib(doc, h, ins_owner, a, &value)?;
            if a.value != value {
                replace_value(doc, a, value, starts.get(&tag).copied());
                changed = true;
            }
        }
    }
    complete(values).map_err(crate::CadError::invalid_args)?;
    if !changed {
        return Err(crate::CadError::invalid_args(
            "set requires a changed attribute",
        ));
    }
    Ok(next)
}
