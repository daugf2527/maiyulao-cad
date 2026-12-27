//! Explicit edits that can change more than the named support. All writes
//! are on the isolated working document until reference and DWG readback checks.
use super::{derive, handle, hatch_loop, hex, rebind, source, Batch, CadDocument, Handle, Links};
use acadrust::EntityType;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Movement {
    handle_hex: String,
    etype: String,
    delta: [f64; 2],
    #[serde(default)]
    continuation_handles: Vec<String>,
    #[serde(default)]
    stretch_neighbors: bool,
}

pub(in crate::drawing) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    mut raw: Value,
    single: bool,
) -> Result<(Value, Vec<Handle>, usize), String> {
    if !single {
        return Err("support reassignment requires a single edit".into());
    }
    match (raw["op"].as_str(), raw["on_association"].as_str()) {
        (Some("delete"), Some("rebind")) => return rebind::apply(doc, batch, raw),
        (Some("delete"), Some("merge_hatches")) => return super::merge::apply(doc, batch, raw),
        (Some("repair_hatch"), Some("repair")) => return super::repair::apply(doc, batch, raw),
        (Some("move"), Some("reconnect")) => {}
        _ => return Err("invalid support edit policy for this operation".into()),
    }
    let fields = raw.as_object_mut().ok_or("expected operation")?;
    fields.remove("op");
    fields.remove("on_association");
    let m: Movement = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if m.etype != "LINE" || m.delta == [0., 0.] || !m.delta.into_iter().all(f64::is_finite) {
        return Err("reconnect requires a nonzero LINE move".into());
    }
    let target = handle(&m.handle_hex)?;
    let mode = if m.stretch_neighbors {
        if !m.continuation_handles.is_empty() {
            return Err("stretch_neighbors requires a single driver".into());
        }
        Mode::Stretch
    } else {
        Mode::Intersect(&m.continuation_handles)
    };
    let receipt = if matches!(mode, Mode::Intersect([])) {
        super::plane::solve(doc, target, |doc| apply_move(doc, batch, target, m.delta, mode))?
    } else {
        apply_move(doc, batch, target, m.delta, mode)?
    };
    Ok((receipt, vec![target], 1))
}

pub(in crate::drawing) fn move_support(
    doc: &mut CadDocument,
    batch: &mut Batch,
    target: Handle,
    delta: [f64; 2],
    continuation: &[String],
) -> Result<Value, String> {
    apply_move(doc, batch, target, delta, Mode::Intersect(continuation))
}

enum Mode<'a> {
    Intersect(&'a [String]),
    Stretch,
}

fn apply_move(
    doc: &mut CadDocument,
    batch: &mut Batch,
    target: Handle,
    delta: [f64; 2],
    mode: Mode<'_>,
) -> Result<Value, String> {
    let (continuation, stretch_neighbors): (&[String], bool) = match mode {
        Mode::Intersect(handles) => (handles, false),
        Mode::Stretch if batch.endpoint_edit.is_some() => {
            return Err("cannot stretch during an endpoint edit".into());
        }
        Mode::Stretch => (&[], true),
    };
    let drivers = drivers(doc, target, continuation)?;
    let owners: BTreeSet<_> = drivers.keys().copied().collect();
    let mut connected = Connections::default();
    // Solve every loop against the same original LINEs. Each loop writes
    // only its own path until all proposals for shared endpoints agree.
    let mut proposals = BTreeMap::new();
    let mut proof = hatch_loop::Proof::default();
    for (&id, &target) in &drivers {
        crate::cache_version::check_cancelled().map_err(|e| e.to_string())?;
        let changes =
            hatch_loop::reconnect(doc, id, target, (delta, stretch_neighbors), &mut proof)
                .map_err(|e| format!("HATCH {id} driver {target} solve: {e}"))?;
        let mut local = BTreeSet::new();
        for (h, line) in changes {
            if !local.insert(h) {
                return Err(format!("duplicate support {h} in HATCH {id}"));
            }
            if let Some(old) = proposals.insert(h, line) {
                if old != line && (h != target || !continuation.is_empty() || !proof.shared_driver(h)) {
                    return Err(format!("conflicting HATCH support positions for {h} in HATCH {id}"));
                }
            }
            if h != target && !continuation.is_empty() {
                connected.walls.entry(h).or_default().insert(target);
            }
            batch.retired_links.insert((id, h), "HATCH boundary");
        }
        // The solver validates two neighbours per path. Explicit chains
        // additionally require one unambiguous pair per driver.
        if !local.contains(&target) || (!continuation.is_empty() && local.len() != 3) {
            return Err("expected the moved edge and its two neighbours".into());
        }
    }
    if continuation.is_empty() {
        proof.resolve_shared(doc, delta, &mut proposals).map_err(|e| e.to_string())?;
    }
    if proposals.keys().any(|h| proof.frozen(*h)) {
        return Err("cannot move overlapping HATCH supports".into());
    }
    connected.verify(doc, target, continuation.len())?;
    let inputs: Vec<_> = proposals.keys().copied().collect();
    // Trim/extend can reuse the wall solver, but still requires endpoint snaps.
    let mut links = Links::collect_incident(doc, &inputs, batch.endpoint_edit.is_none())?;
    if links.hatches != owners {
        return Err("neighbour drives an additional HATCH".into());
    }
    for (h, change) in proposals {
        if !batch.reconnected.insert(h) {
            return Err("shared or repeated HATCH support".into());
        }
        let next = changed_support(doc, h, change)?;
        derive::replace(doc, h, next)?;
        batch.modified.insert(h);
        links.lines.push(h);
    }
    for (&id, &target) in &drivers {
        hatch_loop::verify_reconnected(doc, id, target, &proof).map_err(|e| e.to_string())?;
        batch.modified.insert(id);
    }
    let mut receipt = json!({"op":"move","on_association":"reconnect","handle_hex":hex(target),
        "delta":delta,"associations":owners.iter().copied().map(hex).collect::<Vec<_>>(),
        "changed_supports":links.lines.iter().copied().map(hex).collect::<Vec<_>>()});
    if stretch_neighbors {
        receipt["stretch_neighbors"] = json!(true);
    }
    if !continuation.is_empty() {
        receipt["continuation_handles"] = json!(continuation);
    }
    if !links.dimensions.is_empty() {
        receipt["dimension_associations"] = json!(links
            .dimensions
            .iter()
            .copied()
            .map(hex)
            .collect::<Vec<_>>());
    }
    batch.relink = Some(links);
    batch.associations_updated = true;
    Ok(receipt)
}

fn owning_hatches(doc: &CadDocument, target: Handle) -> Result<BTreeSet<Handle>, String> {
    let line = doc.get_entity(target).ok_or("missing LINE")?;
    let hatches: BTreeSet<_> = line
        .common()
        .reactors
        .iter()
        .copied()
        .filter(|&id| matches!(doc.get_entity(id), Some(EntityType::Hatch(_))))
        .collect();
    if hatches.is_empty() {
        return Err("missing HATCH reactor".into());
    }
    Ok(hatches)
}

// A loop has one driving edge. Solve the full declared set against the same
// source geometry, without searching for more lines by proximity.
fn drivers(
    doc: &CadDocument,
    target: Handle,
    others: &[String],
) -> Result<BTreeMap<Handle, Handle>, String> {
    use crate::drawing::geometry::coords;
    use geo::{kernels::RobustKernel, Kernel, Orientation};
    let mut result = BTreeMap::new();
    for id in owning_hatches(doc, target)? {
        result.insert(id, target);
    }
    if others.is_empty() {
        return Ok(result);
    }
    let (_, base) = source(doc, target)?;
    for key in others {
        let h = handle(key)?;
        let (_, line) = source(doc, h)?;
        for p in [line.p0, line.p1] {
            if RobustKernel::orient2d(
                coords(base.p0).into(),
                coords(base.p1).into(),
                coords(p).into(),
            ) != Orientation::Collinear
            {
                return Err("expected collinear HATCH continuation".into());
            }
        }
        for id in owning_hatches(doc, h)? {
            if result.insert(id, h).is_some() {
                return Err("multiple driving edges for one HATCH".into());
            }
        }
    }
    Ok(result)
}

#[derive(Default)]
struct Connections {
    walls: BTreeMap<Handle, BTreeSet<Handle>>,
}

impl Connections {
    // Deduplicate repeated occurrences of a driver before deciding which
    // other driver it meets. Never let hatch enumeration choose a pairing.
    fn verify(&self, doc: &CadDocument, root: Handle, additional: usize) -> Result<(), String> {
        let mut neighbours = BTreeMap::<Handle, BTreeSet<Handle>>::new();
        let mut links = Vec::new();
        let mut edges = 0;
        for (&wall, drivers) in &self.walls {
            let mut ids = drivers.iter().copied();
            let (Some(a), Some(b)) = (ids.next(), ids.next()) else {
                continue;
            };
            if ids.next().is_some() {
                return Err("branching HATCH continuation at shared wall".into());
            }
            if neighbours.entry(a).or_default().insert(b) {
                edges += 1;
                neighbours.entry(b).or_default().insert(a);
            }
            links.push((wall, a, b));
        }
        let mut seen = BTreeSet::from([root]);
        let mut pending = vec![root];
        while let Some(h) = pending.pop() {
            for &next in neighbours.get(&h).into_iter().flatten() {
                if seen.insert(next) {
                    pending.push(next);
                }
            }
        }
        if seen.len() != additional + 1 {
            return Err("continuations must connect through shared HATCH supports".into());
        }
        // A connected simple graph is acyclic iff it has |V| - 1 edges.
        if edges != additional {
            return Err("cyclic HATCH continuation".into());
        }
        let mut ends = BTreeMap::new();
        for (wall, first, second) in links {
            crate::cache_version::check_cancelled().map_err(|e| e.to_string())?;
            let (_, a) = source(doc, first)?;
            let (_, b) = source(doc, second)?;
            let (_, side) = source(doc, wall)?;
            let point =
                crate::drawing::geometry::hit(a, b)?.ok_or("disconnected HATCH continuation")?;
            if ![side.p0, side.p1].contains(&point) {
                return Err("expected an exact shared wall endpoint".into());
            }
            for (id, line, other) in [(first, a, second), (second, b, first)] {
                if ![line.p0, line.p1].contains(&point) {
                    return Err("expected an exact driving edge endpoint".into());
                }
                if ends
                    .insert((id, line.p0 == point), other)
                    .is_some_and(|old| old != other)
                {
                    return Err("branching HATCH continuation at driver endpoint".into());
                }
            }
        }
        Ok(())
    }
}

fn changed_support(
    doc: &CadDocument,
    h: Handle,
    change: hatch_loop::SupportChange,
) -> Result<EntityType, String> {
    let old = doc.get_entity(h).ok_or("missing HATCH support")?;
    match change {
        hatch_loop::SupportChange::Straight(line) => {
            let (_, previous) = source(doc, h)?;
            if previous == line {
                return Err("reconnect did not change a support".into());
            }
            derive::segment(old, line)
        }
        hatch_loop::SupportChange::PolylineEnds { first, last } => {
            super::clean_support(doc, h)?;
            // Preserve the original reactors and per-vertex data. The cleaned
            // copy is only used for layer, owner and attachment validation.
            let EntityType::LwPolyline(mut poly) = old.clone() else {
                return Err("expected open LWPOLYLINE neighbour".into());
            };
            if poly.is_closed || !first.is_finite() || !last.is_finite()
                || !matches!(poly.common.reactors.as_slice(), [id]
                    if matches!(doc.get_entity(*id), Some(EntityType::Hatch(_))))
            {
                return Err("cannot change a constrained or invalid polyline".into());
            }
            let [a, _, .., b] = poly.vertices.as_mut_slice() else {
                return Err("expected a polyline chain".into());
            };
            for (vertex, p) in [(a, first), (b, last)] {
                let next = acadrust::Vector2::new(p.x, p.y);
                if vertex.location == next {
                    return Err("unchanged polyline endpoint".into());
                }
                vertex.location = next;
            }
            Ok(EntityType::LwPolyline(poly))
        }
        hatch_loop::SupportChange::ArcEndpoint { start, angle } => {
            super::clean_support(doc, h)?;
            if old
                .common()
                .reactors
                .iter()
                .any(|&id| !matches!(doc.get_entity(id), Some(EntityType::Hatch(_))))
            {
                return Err("cannot change a constrained ARC".into());
            }
            let EntityType::Arc(mut arc) = old.clone() else {
                return Err("expected ARC neighbour".into());
            };
            let field = if start {
                &mut arc.start_angle
            } else {
                &mut arc.end_angle
            };
            if *field == angle {
                return Err("unchanged ARC endpoint".into());
            }
            *field = angle;
            Ok(EntityType::Arc(arc))
        }
        hatch_loop::SupportChange::SplineControlDelta { start_delta, end_delta } => {
            super::clean_support(doc, h)?;
            if old
                .common()
                .reactors
                .iter()
                .any(|&id| !matches!(doc.get_entity(id), Some(EntityType::Hatch(_))))
            {
                return Err("cannot change a constrained SPLINE".into());
            }
            let EntityType::Spline(mut sp) = old.clone() else {
                return Err("expected SPLINE neighbour".into());
            };
            let n = sp.control_points.len();
            if let Some([dx, dy]) = start_delta {
                if let Some(p0) = sp.control_points.first_mut() {
                    p0.x += dx;
                    p0.y += dy;
                }
                if n >= 4 {
                    sp.control_points[1].x += dx;
                    sp.control_points[1].y += dy;
                }
                if let Some(fp) = sp.fit_points.first_mut() {
                    fp.x += dx;
                    fp.y += dy;
                }
            }
            if let Some([dx, dy]) = end_delta {
                if let Some(pl) = sp.control_points.last_mut() {
                    pl.x += dx;
                    pl.y += dy;
                }
                if n >= 4 {
                    sp.control_points[n - 2].x += dx;
                    sp.control_points[n - 2].y += dy;
                }
                if let Some(fp) = sp.fit_points.last_mut() {
                    fp.x += dx;
                    fp.y += dy;
                }
            }
            Ok(EntityType::Spline(sp))
        }
    }
}
