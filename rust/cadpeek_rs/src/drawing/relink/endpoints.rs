//! A split preserves the outer endpoints. Never silently turn a snapped
//! junction into a nearest-point reference when the junction disappears.
use super::{dim_links, Batch};
use acadrust::{
    entities::Dimension,
    objects::{AssocDimensionReference, AssociativeData, DimensionOsnap, ObjectType},
    CadDocument, EntityType, Handle,
};

// For explicit support edits only, accept the canonical vertex references
// emitted by associate_dimension_vertex. Never project a witness onto a chord.
fn endpoint(
    doc: &CadDocument,
    e: &EntityType,
    r: &AssocDimensionReference,
) -> Result<acadrust::Vector3, String> {
    if !matches!(e, EntityType::LwPolyline(_)) {
        return dim_links::resolve(doc, r);
    }
    let path = crate::drawing::path::Path::new(e)?;
    let marker = usize::try_from(r.main_gs_marker).map_err(|_| "negative vertex marker")?;
    if r.main_subent_type != dim_links::EDGE || path.closed || marker == 0 {
        return Err("invalid open polyline edge reference".into());
    }
    let span = path
        .spans
        .get(marker - 1)
        .ok_or("invalid polyline vertex marker")?;
    let p = if r.osnap_type == DimensionOsnap::Start.osnap_type()
        && marker == 1
        && r.osnap_distance == 0.
    {
        span.chord.p0
    } else if r.osnap_type == DimensionOsnap::End.osnap_type() && r.osnap_distance == 1. {
        span.chord.p1
    } else {
        return Err("invalid polyline vertex parameter".into());
    };
    Ok(acadrust::Vector3::new(p.x, p.y, 0.))
}

pub(in crate::drawing) fn validate(doc: &CadDocument, id: Handle) -> Result<(), String> {
    validate_snaps(doc, id, false)
}

// A Near snap stores a curve parameter (DXF 40). A reconnect may keep
// that parameter only on a translated LINE. dim_links::solve checks both
// endpoint displacements against the pre-edit geometry before propagation.
pub(super) fn validate_snaps(doc: &CadDocument, id: Handle, reconnect: bool) -> Result<(), String> {
    validate_points(doc, id, reconnect, false)
}

// Some legacy LINE snaps store the actual witness instead of a sentinel.
// Only accept these on a frozen dimension whose entire context is verified.
pub(super) fn cached(doc: &CadDocument, id: Handle) -> bool {
    validate_points(doc, id, false, true).is_ok()
}

fn validate_points(
    doc: &CadDocument,
    id: Handle,
    reconnect: bool,
    cached: bool,
) -> Result<(), String> {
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
    if cached
        && (d.associativity != 3
            || c.reactors != [id]
            || doc
                .block_records
                .get("*Model_Space")
                .is_none_or(|b| b.handle != c.owner_handle))
    {
        return Err("expected stationary two-point dimension".into());
    }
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
        if matches!(e, EntityType::LwPolyline(_)) && dim.base().normal != acadrust::Vector3::UNIT_Z {
            return Err("polyline witness requires a matching XY dimension plane".into());
        }
        let valid_snap = if reconnect && r.osnap_type == dim_links::NEAREST {
            matches!(e, EntityType::Line(_))
                && r.osnap_point == acadrust::Vector3::ZERO
                && r.intersection_subent_type == 0
                && r.intersection_gs_marker == 0
        } else {
            let stored = if cached {
                matches!(e, EntityType::Line(_))
                    && r.intersection_subent_type == 0
                    && r.intersection_gs_marker == 0
                    && points.get(i) == Some(&r.osnap_point)
            } else {
                r.osnap_point == acadrust::Vector3::new(0., 0., dim_links::joint::NO_POINT_Z)
            };
            stored
                && [
                    DimensionOsnap::Start.osnap_type(),
                    DimensionOsnap::End.osnap_type(),
                ]
                .contains(&r.osnap_type)
        };
        if r.class_name != "AcDbOsnapPointRef"
            || !valid_snap
            || r.has_last_point_reference
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
            || !r.intersection_objects.is_empty()
            || e.common().owner_handle != c.owner_handle
            || e.common().reactors.iter().filter(|&&a| a == id).count() != 1
            || points.get(i) != Some(&endpoint(doc, e, r)?)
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
    // Split: number of whole spans before the cut. Join: first path's length in spans.
    pub vertex_offset: Option<i32>,
}

pub(super) fn remap(
    doc: &mut CadDocument,
    id: Handle,
    p: &Transfer,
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
        if let Some(offset) = p.vertex_offset {
            if p.split {
                if end && r.main_gs_marker > offset {
                    *h = p.second;
                    r.main_gs_marker -= offset;
                }
            } else if *h == p.second {
                // The second path's start becomes the end of the incoming span.
                *h = p.first;
                let index = if end { r.main_gs_marker } else { 0 };
                r.main_gs_marker = offset.checked_add(index).ok_or("vertex marker overflow")?;
                r.osnap_type = DimensionOsnap::End.osnap_type();
                r.osnap_distance = 1.;
            }
            continue;
        }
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
