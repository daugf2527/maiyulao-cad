//! Attribute definitions live in block coordinates. Their values and positions
//! belong to individual INSERTs, with independent persistent child handles.
use super::{properties::check_text, transforms::validate_placement};
use crate::expander::{as_insert_mut, resolve_insert_block};
use acadrust::{
    entities::{AttributeEntity, Insert},
    CadDocument, EntityType, Handle, Vector3,
};
use std::collections::{BTreeMap, HashSet};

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
    let scale = Vector3::new(ins.x_scale(), ins.y_scale(), ins.z_scale());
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
        let mut attr = AttributeEntity::from_definition(d, values.remove(&key));
        let block_bp = cad_kernel::block_base_point(doc, &ins.block_name);
        attr.insertion_point = attr.insertion_point - block_bp;
        attr.alignment_point = attr.alignment_point - block_bp;
        attr.apply_insert_transform(ins.insert_point, scale, ins.rotation);
        if attr.horizontal_alignment.to_value() == 0 && attr.vertical_alignment.to_value() == 0 {
            attr.alignment_point = Vector3::ZERO;
        }
        attr.rotation = attr.rotation.rem_euclid(std::f64::consts::TAU);
        ins.attributes.push(attr);
    }
    complete(values)?;
    if ins.has_attributes() {
        fresh_identity(doc, ins);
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
