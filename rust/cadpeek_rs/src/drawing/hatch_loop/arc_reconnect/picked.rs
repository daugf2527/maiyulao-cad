//! A picked polyline can use several spans from the same LWPOLYLINE,
//! including clipped circular spans. The original bulges stay untouched.
use super::super::{identity, polyline::on_segment, reconnect::shifted};
use super::{
    check_pairs, corners, invalid, oriented, pairs, signature, BoundaryEdge, CadDocument, CadError,
    Check, Edge, EntityType, Handle, Line, Path, Span, SupportChange, Vector2, EPS,
};
use crate::drawing::geometry::{coords, xy};
use kurbo::Vec2;
use std::{collections::BTreeSet, f64::consts::TAU};

pub(super) fn applies(doc: &CadDocument, id: Handle) -> bool {
    matches!(doc.get_entity(id), Some(EntityType::Hatch(fill))
        if matches!(fill.paths.as_slice(), [path] if super::picked(path)))
}

// Coincident circles alone do not identify a finite arc. The directed
// parameter interval must also fit without crossing either endpoint.
pub(super) fn covers(source: Span, part: Span) -> bool {
    let l = part.chord;
    match (source.arc, part.arc) {
        (None, None) => on_segment(source.chord, l.p0) && on_segment(source.chord, l.p1),
        (Some(a), Some(b)) => {
            let r = a.radii.x;
            let eps = EPS * r.max(a.center.x.abs()).max(a.center.y.abs());
            if !eps.is_finite()
                || r <= eps
                || a.center.distance(b.center) > eps
                || (r - b.radii.x).abs() > eps
                || [l.p0, l.p1]
                    .iter()
                    .any(|p| (a.center.distance(*p) - r).abs() > eps)
            {
                return false;
            }
            if a.sweep_angle.abs() == TAU {
                return true;
            }
            let t = |p| {
                if identity::adjacent(source.chord.p0, p) {
                    0.
                } else if identity::adjacent(source.chord.p1, p) {
                    1.
                } else {
                    source.parameter(p)
                }
            };
            let (u, v) = (t(l.p0), t(l.p1));
            (0. ..=1.).contains(&u)
                && (0. ..=1.).contains(&v)
                && ((v - u) * a.sweep_angle - b.sweep_angle).abs() * r <= eps
        }
        _ => false,
    }
}

pub(super) fn stored_span(a: acadrust::Vector3, b: acadrust::Vector3) -> Check<Span> {
    let chord = Line::new(xy(a), xy(b));
    let arc = if a.z == 0. {
        None
    } else {
        Some(
            cad_kernel::curves::bulge_arc(coords(chord.p0), coords(chord.p1), a.z)
                .ok_or_else(|| invalid("invalid picked circular span"))?,
        )
    };
    let span = Span { chord, arc };
    if !span.valid(false) {
        return Err(invalid("degenerate mixed picked edge"));
    }
    Ok(span)
}

struct Pick {
    edges: Vec<Edge>,
    sources: Vec<Edge>,
    owners: Vec<usize>,
    indices: [usize; 3],
    seeds: Vec<Vector2>,
}

fn owner(sources: &[Edge], span: Span) -> Check<usize> {
    let mut hits = sources
        .iter()
        .enumerate()
        .filter(|(_, e)| covers(e.span, span));
    let (i, _) = hits
        .next()
        .ok_or_else(|| invalid("no finite support for mixed picked edge"))?;
    if hits.next().is_some() {
        return Err(invalid("ambiguous mixed picked support"));
    }
    Ok(i)
}

fn read(doc: &CadDocument, id: Handle, target: Handle) -> Check<Pick> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing picked HATCH"));
    };
    let [path] = fill.paths.as_slice() else {
        return Err(invalid("expected one picked loop"));
    };
    let [BoundaryEdge::Polyline(poly)] = path.edges.as_slice() else {
        return Err(invalid("expected a picked polyline"));
    };
    let n = poly.vertices.len();
    if !poly.is_closed || n < 4 || fill.seed_points.is_empty() {
        return Err(invalid("expected a closed picked loop with seed"));
    }
    identity::unique(path)?;
    check_pairs(n, n).map_err(CadError::invalid_args)?;
    let mut sources = Vec::new();
    for &handle in &path.boundary_handles {
        let entity = doc
            .get_entity(handle)
            .ok_or_else(|| invalid("missing picked support"))?;
        let curve = Path::new(entity).map_err(CadError::invalid_args)?;
        check_pairs(n, sources.len().saturating_add(curve.spans.len()))
            .map_err(CadError::invalid_args)?;
        sources.extend(curve.spans.into_iter().map(|span| Edge { handle, span }));
    }
    let mut used = BTreeSet::new();
    let mut edges = Vec::with_capacity(n);
    let mut owners = Vec::with_capacity(n);
    for (&a, &b) in pairs(&poly.vertices) {
        let span = stored_span(a, b)?;
        let index = owner(&sources, span)?;
        let handle = sources[index].handle;
        used.insert(handle);
        owners.push(index);
        edges.push(Edge { handle, span });
    }
    if used.len() != path.boundary_handles.len() {
        return Err(invalid("unused mixed picked support"));
    }
    let mut drivers = edges.iter().enumerate().filter(|(_, e)| e.handle == target);
    let (i, _) = drivers
        .next()
        .ok_or_else(|| invalid("missing mixed picked driver"))?;
    if drivers.next().is_some() || !matches!(doc.get_entity(target), Some(EntityType::Line(_))) {
        return Err(invalid("expected one mixed picked driver LINE"));
    }
    let indices = [i, (i + n - 1) % n, (i + 1) % n];
    if indices.iter().any(|&j| edges[j].span.arc.is_some()) {
        return Err(invalid("moving picked circular contacts is unsupported"));
    }
    Ok(Pick {
        edges,
        sources,
        owners,
        indices,
        seeds: fill.seed_points.clone(),
    })
}

pub(super) fn verify(doc: &CadDocument, id: Handle, target: Handle) -> Check<()> {
    let pick = read(doc, id, target)?;
    signature(&pick.edges, &pick.seeds)?;
    Ok(())
}

pub(super) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Check<Vec<(Handle, SupportChange)>> {
    let Pick {
        mut edges,
        mut sources,
        owners,
        indices,
        seeds,
    } = read(doc, id, target)?;
    let before = signature(&edges, &seeds)?;
    if before.1.contains(&0) {
        return Err(invalid("seed outside picked mixed loop"));
    }
    let [i, prev, next] = indices;
    let original = indices.map(|j| edges[j].span.chord);
    let [a, b] = corners(original[0], edges[prev].span, edges[next].span, delta)?;
    edges[i].span.chord = Line::new(a, b);
    edges[prev].span.chord.p1 = a;
    edges[next].span.chord.p0 = b;
    let mut result = Vec::new();
    for (j, old) in indices.into_iter().zip(original) {
        let source = &mut sources[owners[j]];
        let h = source.handle;
        let line = source.span.chord;
        let moved = edges[j].span.chord;
        if (old.p1 - old.p0).dot(moved.p1 - moved.p0) <= 0. {
            return Err(invalid("reversed mixed picked edge"));
        }
        // Picked cuts may slide on a stationary finite polyline. A LINE
        // matching an entire edge instead stretches its shared endpoint.
        if !matches!(doc.get_entity(h), Some(EntityType::Line(_))) {
            continue;
        }
        let whole = identity::edge(line.p0, line.p1) == identity::edge(old.p0, old.p1);
        let updated = if whole {
            oriented(doc, h, old, moved)?
        } else if j == i {
            let v = Vec2::new(delta[0], delta[1]);
            Line::new(shifted(line.p0, v)?, shifted(line.p1, v)?)
        } else {
            line
        };
        // An exact endpoint pair switches the next edit from sliding a
        // pick to stretching the support. Reopening must keep that choice.
        let now_whole =
            identity::edge(updated.p0, updated.p1) == identity::edge(moved.p0, moved.p1);
        if whole != now_whole {
            return Err(invalid("changed mixed HATCH endpoint ownership"));
        }
        if !whole && j != i {
            continue;
        }
        source.span.chord = updated;
        result.push((h, SupportChange::Straight(updated)));
    }
    for (edge, index) in edges.iter().zip(owners) {
        if owner(&sources, edge.span)? != index {
            return Err(invalid("mixed picked span changed owner"));
        }
    }
    if signature(&edges, &seeds)? != before {
        return Err(invalid("mixed picked orientation or seed changed"));
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost picked HATCH"));
    };
    let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_mut_slice() else {
        return Err(CadError::runtime("lost picked polyline"));
    };
    for (j, p) in [(i, a), (next, b)] {
        poly.vertices[j].x = p.x;
        poly.vertices[j].y = p.y;
    }
    fill.common.raw_record = None;
    Ok(result)
}
