//! Resolve DIMASSOC once per object against the final batch. Only the exact
//! edges solved here are exemptions from the incoming-reference guard.
mod display;
mod ink;
pub(super) mod joint;
use super::{associative::Similarity, batch::Batch, dimensions::label_association, snap};
use crate::{writeback::near, CadError};
use acadrust::{
    entities::Dimension,
    objects::{
        AssocDimensionAssociation, AssocDimensionReference, AssociativeData, DimensionOsnap,
        ObjectType,
    },
    CadDocument, EntityType, Handle, Vector3,
};
use kurbo::ParamCurve;
use std::collections::BTreeSet;

pub(super) fn data(doc: &CadDocument, id: Handle) -> Option<&AssocDimensionAssociation> {
    raw_data(doc, id).filter(|d| label_association(doc, d.dimension) == Some(id))
}

fn raw_data(doc: &CadDocument, id: Handle) -> Option<&AssocDimensionAssociation> {
    let ObjectType::Associative(obj) = doc.objects.get(&id)? else {
        return None;
    };
    let AssociativeData::DimensionAssociation(d) = &obj.data else {
        return None;
    };
    (obj.dxf_name == "DIMASSOC"
        && obj.reactors == [obj.owner]
        && obj.xdictionary_handle.is_none()
        && !d.trans_space
        && d.rotated_type == 0
        && crate::drawing::dimensions::association_entry(doc, d.dimension) == Some(id))
    .then_some(d)
}

fn supports(r: &AssocDimensionReference) -> impl Iterator<Item = Handle> + '_ {
    r.xrefs.iter().chain(&r.intersection_objects).copied()
}

pub(super) fn references(doc: &CadDocument, id: Handle, h: Handle) -> bool {
    data(doc, id).is_some_and(|d| {
        d.references
            .iter()
            .flatten()
            .flat_map(supports)
            .any(|s| s == h)
    })
}

// DXF group 72. Start and End are defined by the acadrust API.
const INTERSECTION: u8 = 6;
const NEAREST: u8 = 10;
const MIDPOINT: u8 = 2;
const EDGE: i32 = 2;

pub(super) fn resolve(doc: &CadDocument, r: &AssocDimensionReference) -> Result<Vector3, String> {
    let [h] = r.xrefs.as_slice() else {
        return Err("nested or missing snap".into());
    };
    let segment = |id| snap::line(doc.get_entity(id).ok_or("missing DIMASSOC support")?);
    let line = segment(*h)?;
    let t = r.osnap_distance;
    if r.main_gs_marker != 0 || r.main_subent_type != EDGE || !t.is_finite() {
        return Err("unsupported LINE subentity".into());
    }
    let p = match (r.osnap_type, r.intersection_objects.as_slice()) {
        (k, []) if k == DimensionOsnap::Start.osnap_type() && t == 0. => line.p0,
        (k, []) if k == DimensionOsnap::End.osnap_type() && t == 1. => line.p1,
        (MIDPOINT, []) => line.midpoint(),
        (NEAREST, []) if (0.0..=1.).contains(&t) => line.eval(t),
        (INTERSECTION, [other])
            if r.intersection_subent_type == EDGE && r.intersection_gs_marker == 0 =>
        {
            snap::hit(line, segment(*other)?)?.ok_or("lost DIMASSOC intersection")?
        }
        _ => return Err("unsupported DIMASSOC snap".into()),
    };
    Ok(Vector3::new(p.x, p.y, 0.))
}

pub(super) fn witnesses(dim: &Dimension) -> Result<Vec<Vector3>, String> {
    match dim {
        Dimension::Linear(d) if d.ext_line_rotation == 0. => {
            Ok(vec![d.first_point, d.second_point])
        }
        Dimension::Aligned(d) if d.ext_line_rotation == 0. => {
            Ok(vec![d.first_point, d.second_point])
        }
        Dimension::Angular2Ln(d) => Ok(vec![
            d.first_point,
            d.second_point,
            d.angle_vertex,
            d.definition_point,
        ]),
        _ => Err("unsupported DIMASSOC dimension".into()),
    }
}

// A reconnected LINE has already passed the same direct-endpoint guard
// as a trim/extend. Unlike a translation, its two ends can move differently.
fn endpoint_change(batch: &Batch, h: Handle) -> bool {
    batch.endpoint_edit == Some(h) || batch.reconnected.contains(&h)
}

fn solve(
    original: &CadDocument,
    doc: &CadDocument,
    batch: &Batch,
    id: Handle,
) -> Result<(Vec<Vector3>, BTreeSet<Handle>), String> {
    let d = data(original, id).ok_or("invalid DIMASSOC")?;
    let Some(EntityType::Dimension(dim)) = original.get_entity(d.dimension) else {
        return Err("missing dimension".into());
    };
    let mut points = witnesses(dim)?;
    let mut changed = BTreeSet::new();
    let mut mask = 0;
    let owner = dim.base().common.owner_handle;
    for (i, slot) in d.references.iter().enumerate() {
        if slot.is_empty() {
            continue;
        }
        mask |= 1 << i;
        let [r] = slot.as_slice() else {
            return Err("chained DIMASSOC".into());
        };
        let p = points.get_mut(i).ok_or("unexpected DIMASSOC slot")?;
        if r.class_name != "AcDbOsnapPointRef"
            || r.has_last_point_reference
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
        {
            return Err("external or chained DIMASSOC".into());
        }
        let mut moved = false;
        for h in supports(r) {
            let e = original.get_entity(h).ok_or("missing DIMASSOC source")?;
            if e.common().owner_handle != owner
                || !e.common().reactors.contains(&id)
                || batch.deleted.contains(&h)
            {
                return Err("broken DIMASSOC backlink".into());
            }
            if batch.modified.contains(&h) {
                if batch.touch_count(h) != 1
                    || (!endpoint_change(batch, h)
                        && !matches!(batch.similarities.get(&h), Some(Similarity::Translate(_))))
                {
                    return Err("expected one LINE move or validated endpoint edit".into());
                }
                changed.insert(h);
                moved = true;
            }
        }
        if moved {
            if !near(*p, resolve(original, r)?) {
                return Err(format!("stale DIMASSOC slot {i}"));
            }
            *p = resolve(doc, r)?;
        }
    }
    if mask != d.associativity || changed.is_empty() {
        return Err("invalid DIMASSOC mask or reactor".into());
    }
    Ok((points, changed))
}

pub(super) fn propagate(
    original: &CadDocument,
    doc: &mut CadDocument,
    batch: &mut Batch,
) -> Result<(), CadError> {
    let mut ids = BTreeSet::new();
    let mut joints = BTreeSet::new();
    // Collect by association, not by support. Both witnesses can be driven
    // by different edges in the same loop. Resolve them once on the final shape.
    for &h in batch
        .similarities
        .keys()
        .chain(batch.endpoint_edit.iter())
        .chain(&batch.reconnected)
    {
        if let Some(link) = joint::link(original, h) {
            joints.insert(link);
        }
        if let Some(EntityType::Line(l)) = original.get_entity(h) {
            ids.extend(
                l.common
                    .reactors
                    .iter()
                    .copied()
                    .filter(|&id| references(original, id, h)),
            );
        }
    }
    if ids.is_empty() && joints.is_empty() {
        return Ok(());
    }
    // A private display block must have exactly one reference. Index once
    // even when many driven dimensions share the same supporting line.
    let mut uses = std::collections::HashMap::new();
    for e in doc.entities() {
        let name = match e {
            EntityType::Dimension(d) => Some(&d.base().block_name),
            _ => cad_kernel::as_insert(e).map(|v| &v.block_name),
        };
        if let Some(name) = name.filter(|n| n.starts_with('*')) {
            *uses.entry(name.to_ascii_uppercase()).or_insert(0_usize) += 1;
        }
    }
    for link in joints {
        link.propagate(original, doc, batch, &uses)?;
    }
    let fonts = cad_runtime::runtime_config::RuntimeConfig::dimension_fonts_from_env();
    for id in ids {
        crate::cache_version::check_cancelled()?;
        let d = data(original, id).ok_or_else(|| CadError::invalid_args("lost DIMASSOC"))?;
        let err = |why: String| {
            CadError::invalid_args(format!("DIMASSOC {id} dimension {}: {why}", d.dimension))
        };
        let (points, moved) = solve(original, doc, batch, id).map_err(err)?;
        let h = d.dimension;
        if batch.modified.contains(&h) && !batch.dimension_edges.contains(&(id, h)) {
            return Err(err("conflicting dimension edit".into()));
        }
        let Some(EntityType::Dimension(dim)) = doc.get_entity(h) else {
            return Err(err("missing dimension".into()));
        };
        if uses.get(&dim.base().block_name.to_ascii_uppercase()) != Some(&1) {
            return Err(err("shared dimension block".into()));
        }
        // A dimension may reference only the fixed end. Do not regenerate
        // its display, or report a write to an unchanged dimension.
        if moved.iter().any(|&s| endpoint_change(batch, s))
            && witnesses(dim).map_err(err)? == points
        {
            batch
                .dimension_edges
                .extend(moved.into_iter().map(|s| (id, s)));
            batch.associations_updated = true;
            continue;
        }
        display::refresh(doc, batch, h, &points, &fonts).map_err(err)?;
        if let Some(EntityType::Dimension(dim)) = doc.get_entity(h) {
            batch
                .driven_measurements
                .insert(h, dim.base().actual_measurement);
        }
        batch.dimension_edges.insert((id, h));
        batch
            .dimension_edges
            .extend(moved.into_iter().map(|s| (id, s)));
        batch.associations_updated = true;
    }
    Ok(())
}

pub(super) fn verify(
    original: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), CadError> {
    for (&h, &value) in &batch.driven_measurements {
        let invalid = || CadError::lossy_write_refused(format!("stale DIMASSOC readback at {h}"));
        let Some(EntityType::Dimension(dim)) = read.get_entity(h) else {
            return Err(invalid());
        };
        let id = label_association(read, h).ok_or_else(invalid)?;
        let d = data(read, id).ok_or_else(invalid)?;
        let points = witnesses(dim).map_err(|_| invalid())?;
        if !crate::writeback::close(value, dim.base().actual_measurement) {
            return Err(invalid());
        }
        for (slot, p) in d.references.iter().zip(points) {
            for r in slot {
                for support in supports(r) {
                    if !read
                        .get_entity(support)
                        .is_some_and(|e| e.common().reactors.contains(&id))
                    {
                        return Err(invalid());
                    }
                    if batch.dimension_edges.contains(&(id, support))
                        && !near(p, resolve(read, r).map_err(|_| invalid())?)
                    {
                        return Err(invalid());
                    }
                }
            }
        }
    }
    for &(id, h) in &batch.dimension_edges {
        if let Some(link) = joint::link(original, h).filter(|link| link.dim == h) {
            link.verify(original, read, batch)?;
        }
        if endpoint_change(batch, h) {
            super::relink::endpoints::validate(read, id).map_err(CadError::lossy_write_refused)?;
        }
        let unchanged = original.objects.get(&id) == read.objects.get(&id);
        let linked = joint::link(read, h).is_some_and(|link| link.id == id)
            || label_association(read, h) == Some(id)
            || references(read, id, h)
                && read
                    .get_entity(h)
                    .is_some_and(|e| e.common().reactors.contains(&id));
        if !unchanged || !linked {
            return Err(CadError::lossy_write_refused(format!(
                "dimension association changed at {h}"
            )));
        }
    }
    Ok(())
}
