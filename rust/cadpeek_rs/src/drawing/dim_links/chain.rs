//! Direct model-space LINEs only. A single associated second witness has
//! a perpendicular snap whose previous point is an apparent intersection.
//! In the XY plane this must be an actual crossing of finite segments.
use super::{
    data, geometry, witnesses, AssociativeData, BTreeSet, Batch, CadDocument, EntityType, Handle,
    ObjectType, Vector3,
};
use crate::drawing::relink::frozen::sources;
use kurbo::{Line, ParamCurve, ParamCurveNearest, Point};

struct Solution {
    foot: Vector3,
    parameters: [f64; 2],
}

// Line::nearest clamps outside projections. Exclude both endpoints so
// a clamped result can never be mistaken for a perpendicular foot.
fn interior(line: Line, p: Point) -> Result<f64, String> {
    let t = line.nearest(p, kurbo::DEFAULT_ACCURACY).t;
    if t > 0. && t < 1. {
        Ok(t)
    } else {
        Err("expected interior DIMASSOC chain parameter".into())
    }
}

fn resolve(doc: &CadDocument, [target, main, other]: [Handle; 3]) -> Result<Solution, String> {
    let line = |h| geometry::line(doc.get_entity(h).ok_or("lost chain support")?);
    let (target, main, other) = (line(target)?, line(main)?, line(other)?);
    let p = geometry::hit(main, other)?.ok_or("lost apparent intersection")?;
    let previous = interior(main, p)?;
    let second = interior(other, p)?;
    let t = interior(target, p)?;
    let foot = target.eval(t);
    if !p.is_finite()
        || !foot.is_finite()
        || foot == p
        || main.eval(previous) != p
        || other.eval(second) != p
        || (foot - p).dot(target.p1 - target.p0) != 0.
    {
        return Err("unverified DIMASSOC chain geometry".into());
    }
    Ok(Solution {
        foot: Vector3::new(foot.x, foot.y, 0.),
        parameters: [t, previous],
    })
}

pub(in crate::drawing) fn validate(doc: &CadDocument, id: Handle) -> Result<[Handle; 3], String> {
    let handles = sources(doc, id).ok_or("invalid DIMASSOC chain sources")?;
    let d = data(doc, id).ok_or("missing DIMASSOC chain")?;
    let Some(EntityType::Dimension(dim)) = doc.get_entity(d.dimension) else {
        return Err("missing chained dimension".into());
    };
    let solution = resolve(doc, handles)?;
    if doc
        .layers
        .get(&dim.base().common.layer)
        .is_none_or(|l| l.is_locked())
        || witnesses(dim)?.get(1) != Some(&solution.foot)
        || !d.references[1]
            .iter()
            .map(|r| r.osnap_distance)
            .eq(solution.parameters)
    {
        return Err("stale or locked DIMASSOC chain".into());
    }
    Ok(handles)
}

pub(super) fn solve(
    original: &CadDocument,
    doc: &mut CadDocument,
    batch: &Batch,
    id: Handle,
) -> Result<(Vec<Vector3>, BTreeSet<Handle>), String> {
    let handles = validate(original, id)?;
    if sources(doc, id) != Some(handles) || original.objects.get(&id) != doc.objects.get(&id) {
        return Err("changed DIMASSOC chain source".into());
    }
    let mut moved = BTreeSet::new();
    for h in handles {
        if batch.modified.contains(&h) {
            if !batch.reconnected.contains(&h)
                || batch.touch_count(h) != 1
                || batch.deleted.contains(&h)
            {
                return Err("expected a single reconnected chain support".into());
            }
            moved.insert(h);
        }
    }
    if moved.is_empty() || batch.endpoint_edit.is_some() {
        return Err("expected an explicit DIMASSOC chain reconnect".into());
    }
    let solution = resolve(doc, handles)?;
    let d = data(original, id).ok_or("missing DIMASSOC chain")?;
    let Some(EntityType::Dimension(dim)) = original.get_entity(d.dimension) else {
        return Err("missing chained dimension".into());
    };
    let mut points = witnesses(dim)?;
    *points.get_mut(1).ok_or("missing perpendicular witness")? = solution.foot;
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        return Err("lost DIMASSOC".into());
    };
    let AssociativeData::DimensionAssociation(d) = &mut obj.data else {
        return Err("lost DIMASSOC data".into());
    };
    for (r, t) in d.references[1].iter_mut().zip(solution.parameters) {
        r.osnap_distance = t;
    }
    Ok((points, moved))
}
