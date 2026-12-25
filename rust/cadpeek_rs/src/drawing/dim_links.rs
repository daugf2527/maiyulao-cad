//! Resolve DIMASSOC once per object against the final batch. Only the exact
//! edges solved here are exemptions from the incoming-reference guard.
pub(super) mod chain;
mod display;
mod ink;
pub(super) mod joint;
use super::{associative::Similarity, batch::Batch, dimensions::label_association, geometry};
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

pub(super) fn supports(r: &AssocDimensionReference) -> impl Iterator<Item = Handle> + '_ {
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
pub(super) const NEAREST: u8 = 10;
const MIDPOINT: u8 = 2;
pub(super) const EDGE: i32 = 2;

pub(super) fn arc_end(a: &acadrust::entities::Arc) -> Result<f64, String> {
    use std::f64::consts::TAU;
    if !(0. ..=TAU).contains(&a.start_angle) || !(0. ..=TAU).contains(&a.end_angle)
        || !(0. ..TAU).contains(&a.sweep_angle()) || a.sweep_angle() == 0.
    {
        return Err("expected a single nonempty ARC sweep".into());
    }
    Ok(if a.end_angle > a.start_angle { a.end_angle } else { a.end_angle + TAU })
}

pub(super) fn resolve(doc: &CadDocument, r: &AssocDimensionReference) -> Result<Vector3, String> {
    let [h] = r.xrefs.as_slice() else {
        return Err("nested or missing snap".into());
    };
    let segment = |id| geometry::line(doc.get_entity(id).ok_or("missing DIMASSOC support")?);
    let t = r.osnap_distance;
    if r.main_subent_type != EDGE || !t.is_finite() {
        return Err("unsupported LINE subentity".into());
    }
    if let Some(e @ EntityType::Arc(a)) = doc.get_entity(*h) {
        super::path::Path::new(e)?;
        let end = arc_end(a)?;
        return match (r.osnap_type, r.main_gs_marker, r.intersection_objects.as_slice()) {
            (k, 0, []) if k == DimensionOsnap::Start.osnap_type() && t == a.start_angle => Ok(a.start_point()),
            (k, 0, []) if k == DimensionOsnap::End.osnap_type() && t == end => Ok(a.end_point()),
            _ => Err("invalid ARC DIMASSOC endpoint".into()),
        };
    }
    // A single open LWPOLYLINE segment has one unambiguous edge.
    // Only accept its direct endpoints, never a chord of a curved span.
    let line = match (doc.get_entity(*h), r.main_gs_marker) {
        (Some(e @ EntityType::LwPolyline(_)), 1)
            if r.intersection_objects.is_empty()
                && [
                    DimensionOsnap::Start.osnap_type(),
                    DimensionOsnap::End.osnap_type(),
                ]
                .contains(&r.osnap_type) =>
        {
            let path = super::path::Path::new(e)?;
            let [span] = path.spans.as_slice() else {
                return Err("ambiguous DIMASSOC polyline segment".into());
            };
            if path.closed || span.arc.is_some() {
                return Err("expected a straight DIMASSOC polyline segment".into());
            }
            span.chord
        }
        (_, 0) => segment(*h)?,
        _ => return Err("unsupported DIMASSOC edge marker".into()),
    };
    let p = match (r.osnap_type, r.intersection_objects.as_slice()) {
        (k, []) if k == DimensionOsnap::Start.osnap_type() && t == 0. => line.p0,
        (k, []) if k == DimensionOsnap::End.osnap_type() && t == 1. => line.p1,
        (MIDPOINT, []) => line.midpoint(),
        (NEAREST, []) if (0.0..=1.).contains(&t) => line.eval(t),
        (INTERSECTION, [other])
            if r.intersection_subent_type == EDGE && r.intersection_gs_marker == 0 =>
        {
            geometry::hit(line, segment(*other)?)?.ok_or("lost DIMASSOC intersection")?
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
    doc: &mut CadDocument,
    batch: &Batch,
    id: Handle,
) -> Result<(Vec<Vector3>, BTreeSet<Handle>), String> {
    if batch.relink.as_ref().is_some_and(|links| links.drives_chain(id)) {
        return chain::solve(original, doc, batch, id);
    }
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
                || e.common().reactors.iter().filter(|&&r| r == id).count() != 1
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
                if r.osnap_type == NEAREST && batch.reconnected.contains(&h) {
                    let before = geometry::line(e)?;
                    let after = geometry::line(doc.get_entity(h).ok_or("lost NEAREST support")?)?;
                    if after.p0 - before.p0 != after.p1 - before.p1 {
                        return Err("NEAREST reconnect requires a translated LINE".into());
                    }
                }
                changed.insert(h);
                moved = true;
            }
        }
        // An untouched witness can be stale too. Never regenerate a label
        // from one live endpoint and one unrelated cached coordinate.
        if !near(*p, resolve(original, r)?) {
            return Err(format!("stale DIMASSOC slot {i}"));
        }
        if moved {
            *p = resolve(doc, r)?;
        }
    }
    if mask != d.associativity || changed.is_empty() {
        return Err("invalid DIMASSOC mask or reactor".into());
    }
    Ok((points, changed))
}

// Checking only the slots cannot detect an additional reactor from a
// third entity. Scan once for all driven objects, including fixed endpoints.
pub(super) fn verify_sources(doc: &CadDocument, ids: &BTreeSet<Handle>) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    // CadDocument::entities omits BLOCK/ENDBLK. Imported delimiters and
    // nested ATTRIBs also carry reactors and cannot be direct LINE sources.
    let markers = doc.block_records.iter()
        .flat_map(|b| [b.block_entity_handle, b.block_end_handle])
        .filter_map(|h| doc.get_entity(h));
    for e in doc.entities().chain(markers) {
        if let Some(insert) = cad_kernel::as_insert(e) {
            for attr in &insert.attributes {
                if let Some(id) = attr.common.reactors.iter().find(|&r| ids.contains(r)) {
                    return Err(format!("unexpected DIMASSOC reactor {id} on {}", attr.common.handle));
                }
            }
        }
        let c = e.common();
        for &id in &c.reactors {
            if ids.contains(&id)
                && !data(doc, id).is_some_and(|d| d.dimension == c.handle)
                && !references(doc, id, c.handle)
            {
                return Err(format!("unexpected DIMASSOC reactor {id} on {}", c.handle));
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Plan {
    ids: BTreeSet<Handle>,
    joints: BTreeSet<joint::Link>,
}

impl Plan {
    pub(super) fn collect(original: &CadDocument, batch: &Batch) -> Result<Self, CadError> {
        let mut plan = Self::default();
        // Collect by association, not by support. Both witnesses can be driven
        // by different edges in the same loop. Resolve them once on the final shape.
        for &h in batch
            .similarities
            .keys()
            .chain(batch.endpoint_edit.iter())
            .chain(&batch.reconnected)
        {
            if let Some(link) = joint::link(original, h) {
                plan.joints.insert(link);
            }
            if let Some(EntityType::Line(l)) = original.get_entity(h) {
                plan.ids.extend(
                    l.common
                        .reactors
                        .iter()
                        .copied()
                        .filter(|&id| references(original, id, h)),
                );
            }
        }
        verify_sources(original, &plan.ids).map_err(CadError::invalid_args)?;
        for &id in &plan.ids {
            let d = data(original, id).ok_or_else(|| CadError::invalid_args("lost DIMASSOC"))?;
            if batch.modified.contains(&d.dimension)
                && !batch.dimension_edges.contains(&(id, d.dimension))
            {
                return Err(CadError::invalid_args(format!(
                    "DIMASSOC {id}: conflicting dimension edit"
                )));
            }
        }
        Ok(plan)
    }

    pub(super) fn propagate(
        self,
        original: &CadDocument,
        doc: &mut CadDocument,
        batch: &mut Batch,
    ) -> Result<(), CadError> {
        let Self { ids, joints } = self;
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
            let Some(EntityType::Dimension(dim)) = doc.get_entity(h) else {
                return Err(err("missing dimension".into()));
            };
            if uses.get(&dim.base().block_name.to_ascii_uppercase()) != Some(&1) {
                return Err(err("shared dimension block".into()));
            }
            batch.driven_dimensions.insert(id);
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
            batch.dimension_edges.insert((id, h));
            batch
                .dimension_edges
                .extend(moved.into_iter().map(|s| (id, s)));
            batch.associations_updated = true;
        }
        Ok(())
    }
}

// Strict association checks also run when the general writer is in lossy
// mode. Verify the fixed-end case as well as the regenerated graphics.
fn verify_driven(working: &CadDocument, read: &CadDocument, id: Handle) -> Result<(), CadError> {
    let bad = || CadError::lossy_write_refused(format!("stale DIMASSOC readback at {id}"));
    let d = data(read, id).ok_or_else(bad)?;
    let h = d.dimension;
    let Some(EntityType::Dimension(dim)) = read.get_entity(h) else {
        return Err(bad());
    };
    let Some(EntityType::Dimension(expected)) = working.get_entity(h) else {
        return Err(bad());
    };
    let base = dim.base();
    let name = &base.block_name;
    let block = read.block_records.get(name).ok_or_else(bad)?;
    if name != &expected.base().block_name
        || !crate::writeback::close(expected.base().actual_measurement, base.actual_measurement)
        || working
            .block_records
            .get(name)
            .is_none_or(|b| b.entity_handles != block.entity_handles || b.handle != block.handle)
    {
        return Err(bad());
    }
    for &member in block.entity_handles.iter().chain([&h]) {
        let a = working.get_entity(member).ok_or_else(bad)?;
        let b = read.get_entity(member).ok_or_else(bad)?;
        if !crate::writeback::same_common(a.common(), b.common())
            || !crate::writeback::same_geometry_payload(a, b)
        {
            return Err(bad());
        }
    }
    if d.references.iter().any(|slot| slot.len() > 1) {
        chain::validate(read, id).map_err(|_| bad())?;
        return Ok(());
    }
    let points = witnesses(dim).map_err(|_| bad())?;
    for (slot, p) in d.references.iter().zip(points) {
        for r in slot {
            if !near(p, resolve(read, r).map_err(|_| bad())?) {
                return Err(bad());
            }
            for support in supports(r) {
                let e = read.get_entity(support).ok_or_else(bad)?;
                if e.common().owner_handle != base.common.owner_handle
                    || e.common().reactors.iter().filter(|&&r| r == id).count() != 1
                {
                    return Err(bad());
                }
            }
        }
    }
    Ok(())
}

pub(super) fn verify(
    original: &CadDocument,
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), CadError> {
    verify_sources(read, &batch.driven_dimensions).map_err(CadError::lossy_write_refused)?;
    for &id in &batch.driven_dimensions {
        verify_driven(working, read, id)?;
        // Reconnect validates all endpoints together with the new HATCH
        // index. An independent trim/extend needs the same exact guard.
        if batch.endpoint_edit.is_some() || !batch.sequence_cuts.is_empty() {
            super::relink::endpoints::validate(read, id).map_err(CadError::lossy_write_refused)?;
        }
    }
    for &(id, h) in &batch.dimension_edges {
        if let Some(link) = joint::link(original, h).filter(|link| link.dim == h) {
            link.verify(original, read, batch)?;
        }
        // Links::verify checks every slot and the reciprocal reactors of
        // these exact DIMASSOCs against the final staged document.
        if working.objects.get(&id) != original.objects.get(&id)
            && !batch.relink.as_ref().is_some_and(|links| links.verifies_dimension(id))
        {
            return Err(CadError::lossy_write_refused("unverified DIMASSOC migration"));
        }
        let unchanged = working.objects.get(&id) == read.objects.get(&id);
        let linked = joint::link(read, h).is_some_and(|link| link.id == id)
            || label_association(read, h) == Some(id)
            || references(read, id, h)
                && read
                    .get_entity(h)
                    .is_some_and(|e| e.common().reactors.contains(&id));
        let retired = batch.retired_links.get(&(id, h)) == Some(&"DIMASSOC")
            && !references(read, id, h)
            && read.get_entity(h).is_none_or(|e| !e.common().reactors.contains(&id));
        if !unchanged || !(linked || retired) {
            return Err(CadError::lossy_write_refused(format!(
                "dimension association changed at {h}"
            )));
        }
    }
    Ok(())
}
