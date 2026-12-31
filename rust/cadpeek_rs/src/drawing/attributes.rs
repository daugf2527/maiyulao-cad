//! Attribute definitions live in block coordinates. Their values and positions
//! belong to individual INSERTs, with independent persistent child handles.
use super::{properties::check_text, transforms::validate_placement};
use crate::decode_ctx::DocDecodeCtx;
use crate::expander::{as_insert_mut, resolve_insert_block};
use crate::geometry_core::TextSource;
use acadrust::{
    entities::{
        AttributeDefinition, AttributeEntity, Entity, HorizontalAlignment, Insert, MirrorOptions,
        VerticalAlignment,
    },
    objects::ObjectType,
    types::Transform,
    CadDocument, EntityType, Handle, Vector3,
};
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
    let block_bp = cad_kernel::block_base_point(doc, &ins.block_name);
    let decode = DocDecodeCtx::from_doc(doc, None);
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
        let attr = derived_attribute(
            d,
            values.remove(&key),
            block_bp,
            ins,
            doc.header.mirror_text,
            TextSource { doc: &*doc, decode: &decode },
        )
        .map_err(|e| e.message().to_owned())?;
        ins.attributes.push(attr);
    }
    complete(values)?;
    if ins.has_attributes() {
        fresh_identity(doc, ins);
    }
    Ok(())
}

/// The ATTRIB `attach` derives from one definition for `ins` in a document
/// whose MIRRTEXT is `mirror_text`: the definition is taken off the block base
/// point, then placed along its own text axes by the INSERT transform. An
/// error is the same refusal `attach` reports, so no child is created.
/// Decompile checks source instances against this same derivation, because
/// replaying `d.insert(..., { attrs })` can restore nothing else (#1013).
/// `text` holds the styles and the decoder of the document receiving the ATTRIB,
/// which reads its value as `query` does, since a readable reflection moves the
/// text by its measured advance (#1331).
pub(crate) fn derived_attribute(
    d: &AttributeDefinition,
    value: Option<String>,
    block_bp: Vector3,
    ins: &Insert,
    mirror_text: bool,
    text: TextSource<'_>,
) -> Result<AttributeEntity, crate::CadError> {
    let mut attr = AttributeEntity::from_definition(d, value);
    attr.insertion_point = attr.insertion_point - block_bp;
    attr.alignment_point = attr.alignment_point - block_bp;
    place_attribute(&mut attr, ins, mirror_text, text)?;
    if attr.horizontal_alignment.to_value() == 0 && attr.vertical_alignment.to_value() == 0 {
        attr.alignment_point = Vector3::ZERO;
    }
    attr.rotation = attr.rotation.rem_euclid(std::f64::consts::TAU);
    Ok(attr)
}

/// MIRRTEXT of a document `cad.Drawing` creates. Decompile emits no MIRRTEXT,
/// so replay attaches every ATTRIB of a mirrored INSERT under this value.
pub(crate) fn created_mirror_text() -> bool {
    CadDocument::new().header.mirror_text
}

/// The text styles and the decoder of a document `cad.Drawing` creates, for the
/// ATTRIBs replay attaches.
pub(crate) struct CreatedText {
    doc: CadDocument,
    decode: std::sync::Arc<DocDecodeCtx>,
}

impl CreatedText {
    pub(crate) fn source(&self) -> TextSource<'_> {
        TextSource { doc: &self.doc, decode: &self.decode }
    }
}

pub(crate) fn created_text() -> CreatedText {
    let doc = CadDocument::new();
    let decode = DocDecodeCtx::from_doc(&doc, None);
    CreatedText { doc, decode }
}

/// The advance `query` reports for the ATTRIB: its value decoded with the font of
/// its style, as `query` decodes it. A hidden value still keeps its place, so it
/// is measured as if shown.
fn readable_width(attr: &AttributeEntity, text: TextSource<'_>) -> Option<f64> {
    let corners = if attr.flags.invisible {
        let mut shown = attr.clone();
        shown.flags.invisible = false;
        crate::geometry_core::attribute_corners_2d(&shown, text)
    } else {
        crate::geometry_core::attribute_corners_2d(attr, text)
    }?;
    let [a, b, ..] = corners;
    Some((b.0 - a.0).hypot(b.1 - a.1))
}

/// Reflects one ATTRIB under MIRRTEXT `mirror_text`. Readable text swaps its start
/// and end, so it moves by its own measured advance, as a TEXT of the same value
/// does (#1331): the ATTRIBs of one INSERT differ in width, so they never share one.
pub(super) fn mirror_attribute(
    attr: &mut AttributeEntity,
    transform: &Transform,
    mirror_text: bool,
    text: TextSource<'_>,
) {
    let (insertion, alignment) = (attr.insertion_point, attr.alignment_point);
    let options = MirrorOptions {
        mirror_text,
        text_width: readable_width(attr, text),
        ..MirrorOptions::default()
    };
    attr.apply_mirror_with_options(transform, options);
    // Left-aligned text with a top, middle or bottom anchor hangs from the alignment
    // point. The reflection moves only the insertion point by the width, so move the
    // anchor along with it.
    if attr.horizontal_alignment == HorizontalAlignment::Left
        && attr.vertical_alignment != VerticalAlignment::Baseline
    {
        let shift = attr.insertion_point - transform.apply(insertion);
        attr.alignment_point = transform.apply(alignment) + shift;
    }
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

fn place_attribute(
    attr: &mut AttributeEntity,
    ins: &Insert,
    mirror_text: bool,
    text: TextSource<'_>,
) -> Result<(), crate::CadError> {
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
        mirror_attribute(
            attr,
            &Transform::from_mirror_line(Vector3::ZERO, axis),
            mirror_text,
            text,
        );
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
                a.set_value(value);
                a.common.raw_record = None;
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
    for a in &mut ins.attributes {
        let tag = a.tag.to_uppercase();
        if !seen.insert(tag.clone()) {
            return Err(crate::CadError::invalid_args("ambiguous attribute tag"));
        }
        if let Some(value) = values.remove(&tag) {
            check_editable_attrib(doc, h, ins_owner, a, &value)?;
            if a.value != value {
                a.set_value(value);
                a.common.raw_record = None;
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
