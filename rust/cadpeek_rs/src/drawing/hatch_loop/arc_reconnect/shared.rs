//! A LINE may clip multiple intervals from an arched region or divide
//! adjacent faces. Shared cuts must agree in both directions. The source
//! curves stay fixed, including circular islands.
use super::super::{
    identity,
    reconnect::{shifted, validate_path},
};
use super::{
    check_pairs, invalid, pairs,
    picked::{covers, stored_span},
    signature, BoundaryEdge, BoundaryPath, CadDocument, CadError, Check, Edge, EntityType, Handle,
    Line, Path, Point, Span, SupportChange, Vector2, EPS,
};
use acadrust::entities::hatch::PolylineEdge;
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use kurbo::Vec2;
use std::collections::BTreeSet;

pub(in crate::drawing::hatch_loop) fn matches(
    doc: &CadDocument,
    paths: &[BoundaryPath],
    target: Handle,
) -> bool {
    if !paths.iter().any(super::picked) {
        return false;
    }
    let [path] = paths else {
        return true;
    };
    let [BoundaryEdge::Polyline(p)] = path.edges.as_slice() else {
        return false;
    };
    let Ok(line) = identity::support(doc, target) else {
        return false;
    };
    let driver = Span {
        chord: line,
        arc: None,
    };
    pairs(&p.vertices)
        .filter(|&(&a, &b)| a.z == 0. && stored_span(a, b).is_ok_and(|s| covers(driver, s)))
        .nth(1)
        .is_some()
}

#[derive(Clone, Copy)]
struct Bound {
    edge: Edge,
    source: Span,
    index: usize,
}

fn resolution(span: Span) -> f64 {
    // Translation of the drawing cannot make a larger gap acceptable.
    EPS * span.length()
}

// A stored intersection can be rounded independently from a source.
// A residual never suffices: the neighbouring finite curves must also
// have exactly one intersection at that vertex.
fn candidate(source: Span, part: Span) -> bool {
    if let (Some(a), Some(b)) = (source.arc, part.arc) {
        let eps = resolution(source);
        let u = part.chord.p0 - a.center;
        let v = part.chord.p1 - a.center;
        let theta = u.cross(v).atan2(u.dot(v));
        let sweep = cavalier_contours::core::math::delta_angle(theta, b.sweep_angle);
        // Bound the distance from the supporting centre to the cell of
        // XY coordinates that round to the stored point. A radius outside
        // this interval cannot describe the stored arc.
        let radius = |p: Point| {
            let half = |x: f64| (x.next_up() - x).max(x - x.next_down()) * 0.5;
            let dx = (p.x - a.center.x).abs();
            let dy = (p.y - a.center.y).abs();
            let low = (dx - half(p.x)).max(0.).hypot((dy - half(p.y)).max(0.));
            let high = (dx + half(p.x)).hypot(dy + half(p.y));
            low - eps <= a.radii.x && a.radii.x <= high + eps
        };
        return sweep.abs() * a.radii.x <= eps
            && radius(part.chord.p0)
            && radius(part.chord.p1)
            && covers(source, part);
    }
    if source.arc.is_some() || part.arc.is_some() {
        return false;
    }
    [part.chord.p0, part.chord.p1].into_iter().all(|p| {
        let t = source.parameter(p);
        (0. ..=1.).contains(&t) && source.at(t).distance(p) <= resolution(source)
    })
}

fn certify(a: Bound, b: Bound) -> Check<()> {
    if covers(a.source, a.edge.span) && covers(b.source, b.edge.span) {
        return Ok(());
    }
    let p = a.edge.span.chord.p1;
    let eps = resolution(a.source).max(resolution(b.source));
    let hits = a
        .source
        .intersections(b.source, false)
        .map_err(CadError::invalid_args)?;
    if hits.iter().filter(|q| q.distance(p) <= eps).count() != 1 {
        return Err(invalid("uncertified shared HATCH contact"));
    }
    Ok(())
}

fn bind(
    doc: &CadDocument,
    path: &BoundaryPath,
    replace: Option<(Handle, Span)>,
) -> Check<Vec<Bound>> {
    validate_path(path)?;
    identity::unique(path)?;
    let [BoundaryEdge::Polyline(poly)] = path.edges.as_slice() else {
        return Err(invalid("expected shared HATCH polyline"));
    };
    let n = poly.vertices.len();
    if !poly.is_closed || n < 2 {
        return Err(invalid("open shared HATCH"));
    }
    check_pairs(n, n).map_err(CadError::invalid_args)?;
    let mut sources = Vec::new();
    for &h in &path.boundary_handles {
        let e = doc
            .get_entity(h)
            .ok_or_else(|| invalid("missing shared support"))?;
        let mut curve = Path::new(e).map_err(CadError::invalid_args)?;
        if let Some((_, span)) = replace.filter(|(id, _)| h == *id) {
            curve.spans[0] = span;
        }
        check_pairs(n, sources.len().saturating_add(curve.spans.len()))
            .map_err(CadError::invalid_args)?;
        sources.extend(curve.spans.into_iter().enumerate().map(|(i, s)| (h, i, s)));
    }
    let mut result = Vec::new();
    let mut used = BTreeSet::new();
    for (&a, &b) in pairs(&poly.vertices) {
        let span = stored_span(a, b)?;
        let mut choices = sources.iter().filter(|&&(_, _, s)| candidate(s, span));
        let Some(&(handle, index, source)) = choices.next() else {
            return Err(invalid("missing shared mixed span"));
        };
        if choices.next().is_some() {
            return Err(invalid("ambiguous shared mixed span"));
        }
        used.insert(handle);
        result.push(Bound {
            edge: Edge { handle, span },
            source,
            index,
        });
    }
    if used.len() != path.boundary_handles.len() {
        return Err(invalid("unused shared mixed source"));
    }
    for (&a, &b) in pairs(&result) {
        certify(a, b)?;
    }
    Ok(result)
}

#[derive(Clone, Copy)]
struct Cut {
    old: Line,
    new: Line,
    ends: [(Handle, usize); 2],
}

fn contact(driver: Span, fixed: Span, original: Point, previous: Span) -> Check<Point> {
    let roots = fixed
        .intersections(driver, false)
        .map_err(CadError::invalid_args)?;
    if let Some(arc) = fixed.arc {
        let side = |line: Span, p: Point| {
            (line.chord.p1 - line.chord.p0)
                .normalize()
                .dot(p - arc.center)
        };
        let sign = side(previous, original);
        if sign.abs() <= EPS * arc.radii.x {
            return Err(invalid("tangent shared circular contact"));
        }
        let mut branch = roots.into_iter().filter(|&p| {
            let t = side(driver, p);
            t.abs() > EPS * arc.radii.x && t.signum() == sign.signum()
        });
        if let (Some(p), None) = (branch.next(), branch.next()) {
            return Ok(p);
        }
    } else if let [p] = roots.as_slice() {
        return Ok(*p);
    }
    Err(invalid("shared contact leaves finite support"))
}

fn redraw(poly: &mut PolylineEdge, bound: &[Bound], i: usize, moved: Span) -> Check<Cut> {
    let n = bound.len();
    let prev = (i + n - 1) % n;
    let next = (i + 1) % n;
    let old = bound[i].edge.span.chord;
    let driver = bound[i].source;
    let a = contact(moved, bound[prev].source, old.p0, driver)?;
    let b = contact(moved, bound[next].source, old.p1, driver)?;
    if (b - a).dot(old.p1 - old.p0) <= 0. {
        return Err(invalid("reversed shared cut"));
    }
    // A DWG stores each face's pick independently. Carry its rounding
    // residual from the certified old intersection to the same branch
    // of the new one. The full rebind below validates the result.
    let shared_a = contact(driver, bound[prev].source, old.p0, driver)?;
    let shared_b = contact(driver, bound[next].source, old.p1, driver)?;
    for (j, p, original, hit) in [(i, a, old.p0, shared_a), (next, b, old.p1, shared_b)] {
        if original.distance(hit) > resolution(driver) {
            return Err(invalid("stale mixed cut junction"));
        }
        let stored = p + (original - hit);
        poly.vertices[j].x = stored.x;
        poly.vertices[j].y = stored.y;
    }
    for j in [prev, next] {
        let part = bound[j].edge.span;
        if let Some(arc) = bound[j].source.arc {
            let u = crate::drawing::geometry::xy(poly.vertices[j]) - arc.center;
            let v = crate::drawing::geometry::xy(poly.vertices[(j + 1) % n]) - arc.center;
            let sweep = u.cross(v).atan2(u.dot(v));
            let old_bulge = poly.vertices[j].z;
            if old_bulge.abs() >= 1. || sweep.signum() != old_bulge.signum() {
                return Err(invalid("changed shared circular branch"));
            }
            let x = part.chord.p0 - arc.center;
            let y = part.chord.p1 - arc.center;
            let previous = arc_sweep_to_bulge(x.cross(y).atan2(x.dot(y)));
            poly.vertices[j].z = arc_sweep_to_bulge(sweep) + (old_bulge - previous);
        } else {
            let new = stored_span(poly.vertices[j], poly.vertices[(j + 1) % n])?;
            if (new.chord.p1 - new.chord.p0).dot(part.chord.p1 - part.chord.p0) <= 0. {
                return Err(invalid("reversed shared neighbour"));
            }
        }
    }
    Ok(Cut {
        old: Line::new(shared_a, shared_b),
        new: Line::new(a, b),
        ends: [prev, next].map(|j| (bound[j].edge.handle, bound[j].index)),
    })
}

fn validate_cuts(cuts: &[Cut], driver: Span, shared: bool) -> Check<()> {
    if cuts.is_empty() {
        return Err(invalid("missing shared mixed cuts"));
    }
    check_pairs(cuts.len(), cuts.len()).map_err(CadError::invalid_args)?;
    let interval = |l: Line| {
        let a = driver.parameter(l.p0);
        let b = driver.parameter(l.p1);
        (a.min(b), a.max(b))
    };
    for c in cuts {
        let mut paired = false;
        for d in cuts {
            if std::ptr::eq(c, d) {
                continue;
            }
            if shared
                && c.new == d.new.reversed()
                && c.ends == [d.ends[1], d.ends[0]]
                && c.old == d.old.reversed()
            {
                if paired {
                    return Err(invalid("repeated shared cut"));
                }
                paired = true;
            } else {
                let (s, t) = interval(c.new);
                let (u, v) = interval(d.new);
                if s.max(u) < t.min(v) {
                    return Err(invalid("overlapping shared cuts"));
                }
            }
        }
        if shared && !paired {
            return Err(invalid("unpaired shared cut"));
        }
    }
    Ok(())
}

// Any stationary boundary in the strip traversed by the driver is a
// potential change of face topology. Include the extrema of each arc.
fn outside_strip(span: Span, old: Span, moved: Span) -> Check<()> {
    let axis = (old.chord.p1 - old.chord.p0).normalize();
    let normal = Vec2::new(-axis.y, axis.x);
    let width = normal.dot(moved.chord.p0 - old.chord.p0);
    let mut points = vec![span.chord.p0, span.chord.p1];
    if let Some(a) = span.arc {
        points.extend(
            span.feet(a.center + normal * a.radii.x, false)
                .map_err(CadError::invalid_args)?,
        );
    }
    let side = |p: &Point| normal.dot(*p - old.chord.p0);
    if points.iter().all(|p| side(p) < width.min(0.))
        || points.iter().all(|p| side(p) > width.max(0.))
    {
        return Ok(());
    }
    Err(invalid("shared cut encounters stationary boundary"))
}

fn classify(parts: &[Bound], seeds: &[Vector2]) -> Check<(bool, Vec<i32>)> {
    let edges = parts.iter().map(|b| b.edge).collect::<Vec<_>>();
    signature(&edges, seeds)
}

fn solve(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
    delta: Option<[f64; 2]>,
) -> Check<(Vec<BoundaryPath>, Line)> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing shared mixed HATCH"));
    };
    let old = Span {
        chord: identity::support(doc, target)?,
        arc: None,
    };
    let mut moved = old;
    if let Some([dx, dy]) = delta {
        let offset = Vec2::new(dx, dy);
        moved.chord = Line::new(
            shifted(old.chord.p0, offset)?,
            shifted(old.chord.p1, offset)?,
        );
        if crate::drawing::geometry::incident(old.chord, moved.chord.p0)
            || crate::drawing::geometry::incident(old.chord, moved.chord.p1)
        {
            return Err(invalid("shared cut requires transverse movement"));
        }
    }
    let mut paths = fill.paths.clone();
    let mut cuts = Vec::new();
    let mut picked = vec![false; fill.seed_points.len()];
    for path in &mut paths {
        let before = bind(doc, path, None)?;
        let sig = classify(&before, &fill.seed_points)?;
        if path.flags.is_external() {
            if !sig.1.iter().any(|&w| w != 0) {
                return Err(invalid("shared mixed face lacks a seed"));
            }
            for (used, &w) in picked.iter_mut().zip(&sig.1) {
                if w != 0 && std::mem::replace(used, true) {
                    return Err(invalid("shared face seeds overlap"));
                }
            }
        } else if sig.1.iter().any(|&w| w != 0) {
            return Err(invalid("shared pick inside an island"));
        }
        let active = before
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (p.edge.handle == target).then_some(i))
            .collect::<Vec<_>>();
        if active.is_empty() {
            for b in before {
                outside_strip(b.edge.span, old, moved)?;
            }
            continue;
        };
        let n = before.len();
        if n < 3 || !path.flags.is_external() || (fill.paths.len() == 1 && active.len() < 2) {
            return Err(invalid("ambiguous shared mixed driver"));
        }
        let mut touched = BTreeSet::new();
        for &i in &active {
            for j in [i, (i + n - 1) % n, (i + 1) % n] {
                if !touched.insert(j) {
                    return Err(invalid("adjacent mixed cuts share a neighbour"));
                }
            }
        }
        for (j, b) in before.iter().enumerate() {
            if !touched.contains(&j) {
                outside_strip(b.edge.span, old, moved)?;
            }
        }
        let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() else {
            return Err(invalid("missing shared polyline"));
        };
        for i in active {
            cuts.push(redraw(poly, &before, i, moved)?);
        }
        let after = bind(doc, path, Some((target, moved)))?;
        if before
            .iter()
            .zip(&after)
            .any(|(a, b)| a.edge.handle != b.edge.handle || a.index != b.index)
            || classify(&after, &fill.seed_points)? != sig
        {
            return Err(invalid("shared HATCH face changed ownership"));
        }
    }
    if picked.is_empty() || picked.contains(&false) {
        return Err(invalid("lost shared HATCH pick"));
    }
    validate_cuts(&cuts, moved, fill.paths.len() > 1)?;
    Ok((paths, moved.chord))
}

pub(in crate::drawing::hatch_loop) fn verify(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
) -> Check<()> {
    solve(doc, id, target, None).map(|_| ())
}

pub(in crate::drawing::hatch_loop) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Check<Vec<(Handle, SupportChange)>> {
    let (paths, line) = solve(doc, id, target, Some(delta))?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(invalid("lost shared HATCH"));
    };
    fill.paths = paths;
    fill.common.raw_record = None;
    Ok(vec![(target, SupportChange::Straight(line))])
}
