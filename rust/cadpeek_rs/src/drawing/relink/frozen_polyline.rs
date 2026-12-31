//! Single stationary subentity snaps. These proofs never grant a transfer
//! or a driven edit. frozen::verify checks the entire display and sources.
use super::{dim_links, geometry, CadDocument, EntityType, Handle};
use acadrust::{entities::Dimension, objects::DimensionOsnap, Vector3};

pub(super) fn support(doc: &CadDocument, id: Handle) -> Option<Handle> {
    let d = dim_links::data(doc, id)?;
    let slot = match d.associativity {
        1 => 0,
        2 => 1,
        _ => return None,
    };
    let [r] = d.references[slot].as_slice() else {
        return None;
    };
    let &[h] = r.xrefs.as_slice() else {
        return None;
    };
    let e @ EntityType::LwPolyline(_) = doc.get_entity(h)? else {
        return None;
    };
    let EntityType::Dimension(dim) = doc.get_entity(d.dimension)? else {
        return None;
    };
    let base = dim.base();
    let model = doc.block_records.get("*Model_Space")?.handle;
    if d.references
        .iter()
        .enumerate()
        .any(|(i, v)| i != slot && !v.is_empty())
        || r.class_name != "AcDbOsnapPointRef"
        || r.main_subent_type != dim_links::EDGE
        || r.has_last_point_reference
        || r.intersection_subent_type != 0
        || r.intersection_gs_marker != 0
        || !r.intersection_objects.is_empty()
        || !r.xref_paths.is_empty()
        || !r.intersection_xref_paths.is_empty()
        || e.common().owner_handle != model
        || base.common.owner_handle != model
        || e.common().reactors.iter().filter(|&&x| x == id).count() != 1
        || base.common.reactors != [id]
        || base.normal != Vector3::UNIT_Z
        || doc.layers.get(&base.common.layer)?.is_locked()
    {
        return None;
    }
    let path = crate::drawing::path::Path::new(e).ok()?;
    let index = usize::try_from(r.main_gs_marker).ok()?.checked_sub(1)?;
    let span = *path.spans.get(index)?;
    if let Dimension::Radius(radius) = dim.as_ref() {
        let arc = span.arc?;
        let center = Vector3::new(arc.center.x, arc.center.y, 0.);
        let point = radius.definition_point;
        let tol = geometry::EPS * span.length();
        let t = span.parameter(kurbo::Point::new(point.x, point.y));
        return (slot == 1
            && r.osnap_type == DimensionOsnap::Center.osnap_type()
            && r.osnap_distance == 0.
            && r.osnap_point == Vector3::ZERO
            && base.definition_point == point
            && point.z == 0.
            && radius.angle_vertex.z == 0.
            && radius.angle_vertex.distance(&center) <= tol
            && (radius.measurement() - arc.radii.x).abs() <= tol
            && (point.distance(&center) - arc.radii.x).abs() <= tol
            && (-geometry::EPS..=1. + geometry::EPS).contains(&t))
        .then_some(h);
    }
    if !matches!(dim.as_ref(), Dimension::Aligned(_) | Dimension::Linear(_))
        || r.osnap_point != Vector3::new(0., 0., dim_links::joint::NO_POINT_Z)
    {
        return None;
    }
    let end = r.osnap_type == DimensionOsnap::End.osnap_type();
    if !end && (index != 0 || r.osnap_type != DimensionOsnap::Start.osnap_type()) {
        return None;
    }
    let parameter = if end { 1. } else { 0. };
    let point = span.at(parameter);
    let witness = dim_links::witnesses(dim).ok()?[slot];
    if witness != Vector3::new(point.x, point.y, 0.) {
        return None;
    }
    // Native circular picks may encode the angle instead of a unit fraction.
    if r.osnap_distance != parameter {
        let arc = span.arc?;
        let angle =
            (arc.start_angle + parameter * arc.sweep_angle).rem_euclid(std::f64::consts::TAU);
        if !(angle.next_down()..=angle.next_up()).contains(&r.osnap_distance) {
            return None;
        }
    }
    Some(h)
}
