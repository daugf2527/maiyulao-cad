//! Validate the shared topology of perpendicular/apparent-intersection chains.
//! Stationary chains retain their complete inputs and display unchanged.
//! Explicitly driven chains also require geometric validation in dim_links::chain.
use super::{
    dim_links, geometry, BTreeSet, CadDocument, CadError, EntityType, Handle, HashSet, Links,
};
use acadrust::{entities::Dimension, objects::DimensionOsnap, Vector3};
use kurbo::{ParamCurve, ParamCurveNearest};

// DXF DIMASSOC group 72.
const PERPENDICULAR: u8 = 8;
const APPARENT_INTERSECTION: u8 = 11;

pub(in crate::drawing) fn sources(doc: &CadDocument, id: Handle) -> Option<[Handle; 3]> {
    // Driven chains only support a fixed, unassociated first witness.
    if dim_links::data(doc, id)?.associativity != 1 << 1 {
        return None;
    }
    apparent_sources(doc, id)
}

fn apparent_sources(doc: &CadDocument, id: Handle) -> Option<[Handle; 3]> {
    let data = dim_links::data(doc, id)?;
    let [first, second, a, b] = &data.references;
    let [foot, previous] = second.as_slice() else {
        return None;
    };
    let EntityType::Dimension(dim) = doc.get_entity(data.dimension)? else {
        return None;
    };
    let base = dim.base();
    if !a.is_empty()
        || !b.is_empty()
        || !matches!(dim.as_ref(), Dimension::Linear(_) | Dimension::Aligned(_))
        || base.common.reactors != [id]
        || base.common.owner_handle != doc.block_records.get("*Model_Space")?.handle
        || foot.osnap_type != PERPENDICULAR
        || !foot.has_last_point_reference
        || !foot.intersection_objects.is_empty()
        || foot.intersection_subent_type != 0
        || foot.intersection_gs_marker != 0
        || previous.osnap_type != APPARENT_INTERSECTION
        || previous.has_last_point_reference
        || previous.intersection_subent_type != dim_links::EDGE
        || previous.intersection_gs_marker != 0
    {
        return None;
    }
    for r in second {
        if r.class_name != "AcDbOsnapPointRef"
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
            || r.main_subent_type != dim_links::EDGE
            || r.main_gs_marker != 0
            || r.osnap_point != Vector3::ZERO
            || !r.osnap_distance.is_finite()
        {
            return None;
        }
    }
    let ([x], [y], [z]) = (
        foot.xrefs.as_slice(),
        previous.xrefs.as_slice(),
        previous.intersection_objects.as_slice(),
    ) else {
        return None;
    };
    if x == y || x == z || y == z {
        return None;
    }
    let handles = [*x, *y, *z];
    for h in handles {
        let line = doc.get_entity(h)?;
        geometry::line(line).ok()?;
        let c = line.common();
        if c.owner_handle != base.common.owner_handle
            || c.reactors.iter().filter(|&&other| other == id).count() != 1
        {
            return None;
        }
    }
    match (data.associativity, first.as_slice()) {
        (2, []) => Some(handles),
        (3, [snap]) if snap == previous => {
            let line = |h| geometry::line(doc.get_entity(h)?).ok();
            let (main, other) = (line(*y)?, line(*z)?);
            let p = geometry::hit(main, other).ok()??;
            // In the two-slot form the intersection is itself a witness.
            // Require an interior crossing, not an extension or a clamped end.
            if !p.is_finite()
                || [main.p0, main.p1, other.p0, other.p1].contains(&p)
                || !(previous.osnap_distance > 0. && previous.osnap_distance < 1.)
                || main.eval(previous.osnap_distance) != p
            {
                return None;
            }
            projection(
                dim,
                Vector3::new(p.x, p.y, 0.),
                line(*x)?,
                foot.osnap_distance,
            )?;
            Some(handles)
        }
        _ => None,
    }
}

// The first witness is a single polyline segment's endpoint, repeated
// as the previous point of a perpendicular snap. This topology can only
// be retained unchanged. The driven solver still calls sources directly.
fn endpoint_projection(doc: &CadDocument, id: Handle) -> Option<[Handle; 2]> {
    let data = dim_links::data(doc, id)?;
    let [first, second, a, b] = &data.references;
    let ([end], [foot, previous]) = (first.as_slice(), second.as_slice()) else {
        return None;
    };
    let EntityType::Dimension(dim) = doc.get_entity(data.dimension)? else {
        return None;
    };
    let owner = dim.base().common.owner_handle;
    if data.associativity != 3
        || !a.is_empty()
        || !b.is_empty()
        || owner != doc.block_records.get("*Model_Space")?.handle
        || dim.base().common.reactors != [id]
        || end != previous
        || end.has_last_point_reference
        || end.osnap_type != DimensionOsnap::End.osnap_type()
        || end.main_gs_marker != 1
        // acadrust::associate_dimension_vertex stores the parameter alone.
        || end.osnap_point != Vector3::new(0., 0., dim_links::joint::NO_POINT_Z)
        || foot.osnap_type != PERPENDICULAR
        || !foot.has_last_point_reference
        || foot.main_gs_marker != 0
        || foot.osnap_point != Vector3::ZERO
    {
        return None;
    }
    let ([source], [target]) = (end.xrefs.as_slice(), foot.xrefs.as_slice()) else {
        return None;
    };
    for (r, h) in [(end, *source), (foot, *target)] {
        let c = doc.get_entity(h)?.common();
        if c.owner_handle != owner
            || c.reactors.iter().filter(|&&other| other == id).count() != 1
            || r.class_name != "AcDbOsnapPointRef"
            || !r.xref_paths.is_empty()
            || !r.intersection_xref_paths.is_empty()
            || !r.intersection_objects.is_empty()
            || r.intersection_subent_type != 0
            || r.intersection_gs_marker != 0
            || r.main_subent_type != dim_links::EDGE
        {
            return None;
        }
    }
    let start = dim_links::resolve(doc, end).ok()?;
    let line = geometry::line(doc.get_entity(*target)?).ok()?;
    projection(dim, start, line, foot.osnap_distance)?;
    Some([*source, *target])
}

fn projection(dim: &Dimension, start: Vector3, line: kurbo::Line, stored: f64) -> Option<()> {
    let t = line.nearest(geometry::xy(start), kurbo::DEFAULT_ACCURACY).t;
    let p = line.eval(t);
    // Reject clamping. The stored parameter may be computed from the
    // rounded witness, but both projections must yield that exact point.
    let interior = |t: f64| t > 0. && t < 1.;
    let point = Vector3::new(p.x, p.y, 0.);
    if !interior(t)
        || !interior(stored)
        || !p.is_finite()
        || p == line.p0
        || p == line.p1
        || start == point
        || line.eval(stored) != p
        || dim_links::witnesses(dim).ok()? != [start, point]
    {
        return None;
    }
    Some(())
}

// A radial dimension may refer to the centre of a stationary circle.
// DIMLFAC can scale the displayed value, so compare the physical radius
// and definition point instead. verify() freezes the entire display.
pub(super) fn radial(doc: &CadDocument, id: Handle) -> Option<Handle> {
    let data = dim_links::data(doc, id)?;
    let [a, slot, b, c] = &data.references;
    let [r] = slot.as_slice() else { return None };
    let &[h] = r.xrefs.as_slice() else {
        return None;
    };
    let EntityType::Circle(circle) = doc.get_entity(h)? else {
        return None;
    };
    let EntityType::Dimension(dim) = doc.get_entity(data.dimension)? else {
        return None;
    };
    let Dimension::Radius(radial) = dim.as_ref() else {
        return None;
    };
    let base = &radial.base;
    let model = doc.block_records.get("*Model_Space")?.handle;
    if data.associativity != 2
        || !a.is_empty()
        || !b.is_empty()
        || !c.is_empty()
        || r.class_name != "AcDbOsnapPointRef"
        || r.osnap_type != DimensionOsnap::Center.osnap_type()
        || r.main_subent_type != dim_links::EDGE
        || r.main_gs_marker != 0
        || r.intersection_subent_type != 0
        || r.intersection_gs_marker != 0
        || r.has_last_point_reference
        || !r.xref_paths.is_empty()
        || !r.intersection_objects.is_empty()
        || !r.intersection_xref_paths.is_empty()
        || r.osnap_distance != 0.
        || r.osnap_point != Vector3::ZERO
        || circle.common.owner_handle != model
        || base.common.owner_handle != model
        || circle.common.reactors.iter().filter(|&&x| x == id).count() != 1
        || base.common.reactors != [id]
        || base.normal != Vector3::UNIT_Z
        || base.definition_point != radial.definition_point
        || radial.definition_point.z != 0.
        || radial.angle_vertex.z != 0.
        || !crate::writeback::near(radial.angle_vertex, circle.center)
    {
        return None;
    }
    crate::drawing::path::Path::new(doc.get_entity(h)?).ok()?;
    let scale = circle
        .center
        .x
        .abs()
        .max(circle.center.y.abs())
        .max(circle.radius);
    let precision = geometry::EPS * scale;
    (circle.radius > precision
        && (radial.measurement() - circle.radius).abs() <= precision
        && (radial.definition_point.distance(&circle.center) - circle.radius).abs() <= precision)
        .then_some(h)
}

pub(super) fn add_snaps(
    doc: &CadDocument,
    chains: &BTreeSet<Handle>,
    snaps: &mut HashSet<(Handle, Handle)>,
) -> Result<(), String> {
    if chains.is_empty() {
        return Ok(());
    }
    for &id in chains {
        if let Some(edges) = apparent_sources(doc, id) {
            snaps.extend(edges.map(|h| (id, h)));
        } else if let Some(edges) = endpoint_projection(doc, id) {
            snaps.extend(edges.map(|h| (id, h)));
        } else if let Some(h) = radial(doc, id).or_else(|| super::frozen_polyline::support(doc, id)) {
            snaps.insert((id, h));
        } else {
            if !super::endpoints::cached(doc, id) {
                return Err(format!("invalid stationary DIMASSOC {id}"));
            }
            let data = dim_links::data(doc, id).ok_or("lost stationary DIMASSOC")?;
            snaps.extend(
                data.references
                    .iter()
                    .flatten()
                    .flat_map(dim_links::supports)
                    .map(|h| (id, h)),
            );
        }
    }
    dim_links::verify_sources(doc, chains)
}

pub(super) fn verify(
    links: &Links,
    original: &CadDocument,
    work: &CadDocument,
    read: &CadDocument,
) -> Result<(), CadError> {
    if links.chains.is_empty() {
        return Ok(());
    }
    let bad = || CadError::lossy_write_refused("frozen DIMASSOC or display changed");
    for doc in [original, work] {
        add_snaps(doc, &links.chains, &mut HashSet::new()).map_err(|_| bad())?;
    }
    // The readback index also runs add_snaps, including the reverse scan.
    let changed: HashSet<_> = links.lines.iter().copied().collect();
    for &id in &links.chains {
        let d = dim_links::data(original, id).ok_or_else(bad)?;
        let Some(EntityType::Dimension(dim)) = original.get_entity(d.dimension) else {
            return Err(bad());
        };
        let name = &dim.base().block_name;
        let dict = dim.base().common.xdictionary_handle.ok_or_else(bad)?;
        let block = original.block_records.get(name).ok_or_else(bad)?;
        if links.dimensions.contains(&id)
            || !block.is_anonymous()
            || !name.starts_with("*D")
            || block.entity_handles.is_empty()
            || [work, read].iter().any(|doc| {
                doc.objects.get(&id) != original.objects.get(&id)
                    || doc.objects.get(&dict) != original.objects.get(&dict)
                    || doc.block_records.get(name) != Some(block)
            })
        {
            return Err(bad());
        }
        let mut members = HashSet::new();
        for &h in &block.entity_handles {
            if !members.insert(h)
                || original
                    .get_entity(h)
                    .ok_or_else(bad)?
                    .common()
                    .owner_handle
                    != block.handle
            {
                return Err(bad());
            }
        }
        members.insert(d.dimension);
        members.extend(d.references.iter().flatten().flat_map(dim_links::supports));
        for h in members {
            let e = original.get_entity(h).ok_or_else(bad)?;
            if changed.contains(&h)
                || work.get_entity(h) != Some(e)
                || read.get_entity(h) != Some(e)
            {
                return Err(bad());
            }
        }
    }
    Ok(())
}
