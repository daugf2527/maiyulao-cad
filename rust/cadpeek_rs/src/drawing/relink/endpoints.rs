//! A split preserves the outer endpoints. Never silently turn a snapped
//! junction into a nearest-point reference when the junction disappears.
use super::{dim_links, Batch};
use acadrust::{
    entities::Dimension,
    objects::{AssociativeData, DimensionOsnap, ObjectType},
    CadDocument, EntityType, Handle,
};

pub(in crate::drawing) fn validate(doc: &CadDocument, id: Handle) -> Result<(), String> {
    let d = dim_links::data(doc, id).ok_or("broken DIMASSOC owner")?;
    let Some(EntityType::Dimension(dim)) = doc.get_entity(d.dimension) else {
        return Err("missing dimension".into());
    };
    let c = &dim.base().common;
    if !matches!(dim.as_ref(), Dimension::Linear(_) | Dimension::Aligned(_))
        || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
    {
        return Err("expected unlocked linear or aligned dimension".into());
    }
    let points = dim_links::witnesses(dim)?;
    let mut mask = 0;
    for (i, slot) in d.references.iter().enumerate() {
        if slot.is_empty() {
            continue;
        }
        mask |= 1 << i;
        let [r] = slot.as_slice() else {
            return Err("chained dimension reference".into());
        };
        let &[h] = r.xrefs.as_slice() else {
            return Err("expected one DIMASSOC support".into());
        };
        let e = doc.get_entity(h).ok_or("missing dimension support")?;
        if r.class_name != "AcDbOsnapPointRef"
            || r.osnap_point != acadrust::Vector3::new(0., 0., dim_links::joint::NO_POINT_Z)
            || r.has_last_point_reference
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
            || !r.intersection_objects.is_empty()
            || e.common().owner_handle != c.owner_handle
            || e.common().reactors.iter().filter(|&&a| a == id).count() != 1
            || ![
                DimensionOsnap::Start.osnap_type(),
                DimensionOsnap::End.osnap_type(),
            ]
            .contains(&r.osnap_type)
            || points.get(i) != Some(&dim_links::resolve(doc, r)?)
        {
            return Err("expected an exact reciprocal DIMASSOC endpoint".into());
        }
    }
    if mask != d.associativity {
        return Err("invalid DIMASSOC mask".into());
    }
    Ok(())
}

pub(super) struct Transfer {
    pub first: Handle,
    pub second: Handle,
    pub split: bool,
}

pub(super) fn remap(
    doc: &mut CadDocument,
    id: Handle,
    p: Transfer,
    batch: &mut Batch,
) -> Result<(), String> {
    let target = if p.split { p.second } else { p.first };
    let end_angle = match doc.get_entity(target) {
        Some(EntityType::Arc(arc)) => Some(dim_links::arc_end(arc)?),
        _ => None,
    };
    let Some(ObjectType::Associative(a)) = doc.objects.get_mut(&id) else {
        return Err("missing DIMASSOC".into());
    };
    let AssociativeData::DimensionAssociation(d) = &mut a.data else {
        return Err("invalid DIMASSOC".into());
    };
    for r in d.references.iter_mut().flatten() {
        let [h] = r.xrefs.as_mut_slice() else {
            return Err("expected one DIMASSOC target".into());
        };
        if *h != p.first && (p.split || *h != p.second) {
            continue;
        }
        batch.retired_links.insert((id, *h), "DIMASSOC");
        let end = r.osnap_type == DimensionOsnap::End.osnap_type();
        if !p.split && ((*h == p.first) == end) {
            return Err("cannot remove a dimensioned junction".into());
        }
        *h = if end { target } else { p.first };
        if let (true, Some(t)) = (end, end_angle) {
            r.osnap_distance = t;
        }
    }
    for h in [p.first, p.second] {
        if dim_links::references(doc, id, h) {
            doc.get_entity_mut(h)
                .ok_or("lost dimension support")?
                .common_mut()
                .reactors
                .push(id);
        }
    }
    validate(doc, id)
}
