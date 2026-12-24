//! Explicitly extend the last support of a named open chain to the first
//! support's free endpoint. No other vertex is inferred or displaced.
use super::{derive, handle, hatch_loop, hex, source, Batch, Links};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags as Flags, LineEdge},
    CadDocument, EntityType, Handle, Vector2,
};
use kurbo::{Line, Point};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repair {
    op: String,
    on_association: String,
    handle_hex: String,
    boundary_handles: Vec<String>,
}

fn supports(
    doc: &CadDocument,
    path: &BoundaryPath,
    id: Handle,
    order: &[Handle],
) -> Result<Vec<Line>, String> {
    let allowed = Flags::EXTERNAL.bits()
        | Flags::OUTERMOST.bits()
        | Flags::DERIVED.bits()
        | Flags::NOT_CLOSED.bits();
    if !path.flags.is_not_closed()
        || path.flags.bits() & !allowed != 0
        || order.len() < 3
        || order.len() != path.edges.len()
        || order.len() != path.boundary_handles.len()
    {
        return Err("expected all supports of one open straight HATCH path".into());
    }
    // The edge stream and the source handle stream may be permuted independently.
    // Prove their exact bijection before accepting the caller's traversal order.
    if !path
        .edges
        .iter()
        .all(|edge| matches!(edge, BoundaryEdge::Line(_)))
    {
        return Err("repair requires straight HATCH edges".into());
    }
    let edges = hatch_loop::segments(path).map_err(|e| e.to_string())?;
    let mut remaining: HashSet<_> = hatch_loop::ordered(doc, path, &edges, None)
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect();
    order
        .iter()
        .map(|&h| {
            if !remaining.remove(&h)
                || doc
                    .get_entity(h)
                    .is_none_or(|e| e.common().reactors != [id])
            {
                return Err("expected distinct and exclusive HATCH supports".into());
            }
            source(doc, h).map(|(_, line)| line)
        })
        .collect()
}

fn connect(lines: &mut [Line]) -> Result<Line, String> {
    let [first, second, ..] = lines else {
        return Err("incomplete HATCH chain".into());
    };
    if first.p0 == second.p0 || first.p0 == second.p1 {
        *first = first.reversed();
    }
    let start = first.p0;
    let mut joint = first.p1;
    let mut reverse = false;
    for line in lines.iter_mut().skip(1) {
        reverse = line.p1 == joint;
        if reverse {
            *line = line.reversed();
        }
        if line.p0 != joint {
            return Err("additional gap in declared LINE chain".into());
        }
        joint = line.p1;
    }
    let end = lines.last_mut().ok_or("missing closing LINE")?;
    let forward = (start - end.p1).dot(end.p1 - end.p0);
    if !forward.is_finite() || forward <= 0. || !crate::drawing::geometry::incident(*end, start) {
        return Err("closing LINE must extend along its axis to the first endpoint".into());
    }
    end.p1 = start;
    Ok(if reverse { end.reversed() } else { *end })
}

fn edge(line: &Line) -> BoundaryEdge {
    let xy = |p: Point| Vector2::new(p.x, p.y);
    BoundaryEdge::Line(LineEdge {
        start: xy(line.p0),
        end: xy(line.p1),
    })
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), String> {
    let spec: Repair = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if spec.op != "repair_hatch" || spec.on_association != "repair" {
        return Err("expected explicit HATCH repair".into());
    }
    let id = handle(&spec.handle_hex)?;
    let order = spec
        .boundary_handles
        .iter()
        .map(|h| handle(h))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err("missing HATCH".into());
    };
    let [path] = fill.paths.as_slice() else {
        return Err("repair requires one HATCH path".into());
    };
    let mut lines = supports(doc, path, id, &order)?;
    let mut links = Links::collect(doc, &order)?;
    let target = *order.last().ok_or("missing closing support")?;
    let closing = connect(&mut lines)?;
    let original = doc.get_entity(target).ok_or("missing closing LINE")?;
    let replacement = derive::segment(original, closing)?;
    derive::replace(doc, target, replacement)?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err("lost HATCH".into());
    };
    let path = fill.paths.first_mut().ok_or("lost HATCH path")?;
    path.edges = lines.iter().map(edge).collect();
    path.boundary_handles = order;
    path.flags = Flags::from_bits(path.flags.bits() & !Flags::NOT_CLOSED.bits());
    fill.common.raw_record = None;
    // Existing polygon validation rejects crossings, repeated spans and zero area.
    let closed = hatch_loop::verify_line_paths(doc, id, target).map_err(|e| e.to_string())?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err("lost repaired HATCH".into());
    };
    // There was no closed region before this explicit repair.
    hatch_loop::validate_seeds(None, &closed, &fill.seed_points, false).map_err(|e| e.to_string())?;
    links.lines.push(target);
    batch.modified.extend([id, target]);
    batch.retired_links.insert((id, target), "HATCH boundary");
    batch.relink = Some(links);
    batch.associations_updated = true;
    let receipt = json!({"op":"repair_hatch","on_association":"repair","handle_hex":hex(id),
        "boundary_handles":spec.boundary_handles,"changed_supports":[hex(target)],"associations":[hex(id)]});
    Ok((receipt, vec![id], 1))
}
