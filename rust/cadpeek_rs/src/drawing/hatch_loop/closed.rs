//! Rebuild associative HATCH loops where every boundary path references one
//! independent closed planar entity (`LWPOLYLINE` or `CIRCLE`).
//!
//! Uses exact span-pair intersections (`drawing::path::Path::hits`) and local
//! `cavalier_contours` winding/self-intersection checks (zero discretization)
//! to prove loop simplicity, pairwise nesting invariance, and seed stability
//! while preserving flags, `boundary_handles`, pattern, scale, angle, and origin.

use super::super::{
    associative::boundary_path_from_entity,
    batch::Batch,
    path::{check_pairs, Path, EPS},
};
use super::circles;
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, Hatch},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use cavalier_contours::{
    core::math::vec2,
    polyline::{PlineSelfIntersectOptions, PlineSource, PlineSourceMut, Polyline},
};
use kurbo::{Point as P, Vec2};
use std::collections::BTreeSet;
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nesting {
    Disjoint,
    Inside,
    Encloses,
}

struct ClosedLoop {
    path: Path,
    pline: Polyline<f64>,
    sample: P,
}

fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

fn is_supported_entity(ent: &EntityType) -> bool {
    match ent {
        EntityType::Circle(c) => {
            c.normal == Vector3::UNIT_Z
                && c.center.z == 0.0
                && c.center.x.is_finite()
                && c.center.y.is_finite()
                && c.radius.is_finite()
                && c.radius > 0.0
        }
        EntityType::LwPolyline(lp) => {
            lp.is_closed
                && lp.elevation == 0.0
                && lp.normal == Vector3::UNIT_Z
                && lp.vertices.len() >= 2
        }
        _ => false,
    }
}

fn path_matches_entity_kind(path: &BoundaryPath, ent: &EntityType) -> bool {
    match (ent, path.edges.as_slice()) {
        (EntityType::LwPolyline(_), [BoundaryEdge::Polyline(p)]) => p.is_closed,
        (EntityType::LwPolyline(lp), edges)
            if lp.vertices.iter().all(|v| v.bulge == 0.0)
                && edges.len() >= 3
                && edges.iter().all(|e| matches!(e, BoundaryEdge::Line(_))) =>
        {
            true
        }
        (EntityType::Circle(_), [BoundaryEdge::CircularArc(_)]) => true,
        (EntityType::Circle(_), [BoundaryEdge::Polyline(p)]) => p.is_closed && p.vertices.len() == 2,
        _ => false,
    }
}

/// Returns `true` when every path references one independent closed `LWPOLYLINE`
/// or `CIRCLE`. For pure-translation edits on pure straight-polyline hatches,
/// returns `false` so they stay on their specialized `lines` path.
pub(super) fn applies(
    doc: &CadDocument,
    hatch: &Hatch,
    handles: &BTreeSet<Handle>,
    only_translations: bool,
) -> bool {
    if hatch.paths.is_empty() || hatch.paths.len() != handles.len() {
        return false;
    }
    let mut seen = BTreeSet::new();
    let mut has_circle = false;
    let mut has_bulge = false;
    for path in &hatch.paths {
        if path.flags.is_not_closed() {
            return false;
        }
        let &[h] = path.boundary_handles.as_slice() else {
            return false;
        };
        if !handles.contains(&h) || !seen.insert(h) {
            return false;
        }
        let Some(ent) = doc.get_entity(h) else {
            return false;
        };
        if !is_supported_entity(ent) || !path_matches_entity_kind(path, ent) {
            return false;
        }
        match ent {
            EntityType::Circle(_) => has_circle = true,
            EntityType::LwPolyline(lp) => {
                has_bulge |= lp.vertices.iter().any(|v| v.bulge != 0.0);
            }
            _ => return false,
        }
    }
    !only_translations || has_circle || has_bulge
}

fn verify_stored_lwpoly(stored: &[Vector3], ent: &EntityType) -> Result<(), CadError> {
    let expected = boundary_path_from_entity(ent, true).map_err(CadError::invalid_args)?;
    let [BoundaryEdge::Polyline(exp)] = expected.edges.as_slice() else {
        return Err(invalid("expected closed polyline boundary"));
    };
    let normalize = |vs: &[Vector3]| -> Vec<[u64; 3]> {
        let key = |v: f64| if v == 0.0 { 0 } else { v.to_bits() };
        let mut out: Vec<[u64; 3]> = vs.iter().map(|v| [key(v.x), key(v.y), key(v.z)]).collect();
        if out.len() > 1 && out.first() == out.last() {
            out.pop();
        }
        out
    };
    let got = normalize(stored);
    let want = normalize(&exp.vertices);
    if got.len() != want.len() || got.is_empty() {
        return Err(invalid("HATCH polyline loop differs from source entity"));
    }
    let matches_shift = (0..want.len()).any(|shift| {
        got.iter()
            .enumerate()
            .all(|(i, v)| *v == want[(i + shift) % want.len()])
    });
    let all_straight = got.iter().all(|v| v[2] == 0) && want.iter().all(|v| v[2] == 0);
    let matches_reversed = all_straight
        && (0..want.len()).any(|shift| {
            got.iter()
                .enumerate()
                .all(|(i, v)| *v == want[(want.len() + shift - i) % want.len()])
        });
    if !matches_shift && !matches_reversed {
        return Err(invalid("HATCH polyline loop differs from source entity"));
    }
    Ok(())
}

fn verify_stored_line_edges(edges: &[BoundaryEdge], ent: &EntityType) -> Result<(), CadError> {
    if edges.len() < 3 {
        return Err(invalid("expected >= 3 LINE edges for closed HATCH loop"));
    }
    let mut lines = Vec::with_capacity(edges.len());
    for edge in edges {
        let BoundaryEdge::Line(l) = edge else {
            return Err(invalid("expected LINE boundary edge"));
        };
        if !(l.start.x.is_finite()
            && l.start.y.is_finite()
            && l.end.x.is_finite()
            && l.end.y.is_finite())
        {
            return Err(invalid("non-finite HATCH LINE boundary edge"));
        }
        lines.push(l);
    }
    let origin = lines[0].start;
    let mut scale = 1.0_f64;
    for l in &lines {
        scale = scale
            .max((l.start.x - origin.x).abs())
            .max((l.start.y - origin.y).abs())
            .max((l.end.x - origin.x).abs())
            .max((l.end.y - origin.y).abs());
    }
    let tol = EPS * scale;
    let mut verts = Vec::with_capacity(lines.len());
    for i in 0..lines.len() {
        let cur = lines[i];
        let next = lines[(i + 1) % lines.len()];
        if (cur.end.x - cur.start.x).hypot(cur.end.y - cur.start.y) <= tol {
            return Err(invalid("zero-length HATCH LINE boundary edge"));
        }
        if (cur.end.x - next.start.x).hypot(cur.end.y - next.start.y) > tol {
            return Err(invalid("disconnected HATCH LINE boundary chain"));
        }
        verts.push(Vector3::new(cur.start.x, cur.start.y, 0.0));
    }
    verify_stored_lwpoly(&verts, ent)
}

fn rebuild_line_edges(ent: &EntityType) -> Result<Vec<BoundaryEdge>, CadError> {
    let EntityType::LwPolyline(lp) = ent else {
        return Err(invalid("expected LWPOLYLINE boundary entity"));
    };
    if lp.vertices.iter().any(|v| v.bulge != 0.0) {
        return Err(invalid("expected straight LWPOLYLINE for LINE edges"));
    }
    let Some(first) = lp.vertices.first().map(|v| v.location) else {
        return Err(invalid("empty LWPOLYLINE boundary entity"));
    };
    let mut scale = 1.0_f64;
    for v in &lp.vertices {
        if !v.location.x.is_finite() || !v.location.y.is_finite() {
            return Err(invalid("non-finite LWPOLYLINE vertex"));
        }
        scale = scale
            .max((v.location.x - first.x).abs())
            .max((v.location.y - first.y).abs());
    }
    let tol = EPS * scale;
    let mut ring: Vec<Vector2> = Vec::with_capacity(lp.vertices.len());
    for v in &lp.vertices {
        let p = Vector2::new(v.location.x, v.location.y);
        if ring
            .last()
            .is_some_and(|prev| (p.x - prev.x).hypot(p.y - prev.y) <= tol)
        {
            continue;
        }
        ring.push(p);
    }
    while ring.len() > 1
        && (ring[0].x - ring[ring.len() - 1].x).hypot(ring[0].y - ring[ring.len() - 1].y) <= tol
    {
        ring.pop();
    }
    if ring.len() < 3 {
        return Err(invalid("expected >= 3 distinct vertices for LINE edges"));
    }
    Ok((0..ring.len())
        .map(|i| {
            BoundaryEdge::Line(acadrust::entities::hatch::LineEdge {
                start: ring[i],
                end: ring[(i + 1) % ring.len()],
            })
        })
        .collect())
}

fn compute_origin_and_tol(paths: &[Path], seeds: &[Vector2]) -> Result<(P, f64), CadError> {
    let first = paths
        .first()
        .and_then(|p| p.spans.first())
        .ok_or_else(|| invalid("empty closed HATCH loop"))?;
    let origin = first.chord.p0;
    let mut scale = 1.0_f64;
    let include = |scale: &mut f64, p: P| {
        *scale = scale.max((p.x - origin.x).abs()).max((p.y - origin.y).abs());
    };
    for path in paths {
        for span in &path.spans {
            include(&mut scale, span.chord.p0);
            include(&mut scale, span.chord.p1);
            if let Some(arc) = span.arc {
                include(&mut scale, arc.center);
                scale = scale.max(arc.radii.x);
            }
        }
    }
    for s in seeds {
        if !s.x.is_finite() || !s.y.is_finite() {
            return Err(invalid("non-finite HATCH seed point"));
        }
        include(&mut scale, P::new(s.x, s.y));
    }
    let tol = EPS * scale;
    if !tol.is_finite() || tol <= 0.0 {
        return Err(invalid("invalid HATCH coordinate scale"));
    }
    Ok((origin, tol))
}

fn build_cavalier_loop(path: &Path, origin: P, tol: f64) -> Result<Polyline<f64>, CadError> {
    let mut pl: Polyline<f64> = Polyline::new_closed();
    for span in &path.spans {
        let Some(arc) = span.arc else {
            let p = span.chord.p0;
            pl.add(p.x - origin.x, p.y - origin.y, 0.0);
            continue;
        };
        // Cavalier requires |bulge| <= 1. Split arcs with |sweep| > PI into
        // exact equal sub-arcs so full circles and major arcs stay exact.
        let sweep = arc.sweep_angle;
        let parts = if sweep.abs() > PI { 2usize } else { 1usize };
        let step = sweep / (parts as f64);
        let bulge = arc_sweep_to_bulge(step);
        for i in 0..parts {
            let p = if i == 0 {
                span.chord.p0
            } else {
                arc.center + Vec2::from_angle(arc.start_angle + step * (i as f64)) * arc.radii.x
            };
            pl.add(p.x - origin.x, p.y - origin.y, bulge);
        }
    }
    let area = pl.area().abs();
    let loop_scale = pl
        .extents()
        .map(|e| (e.max_x - e.min_x).max(e.max_y - e.min_y))
        .unwrap_or(0.0);
    if pl.vertex_count() < 2
        || (pl.vertex_count() == 2 && pl.at(0).bulge == 0.0 && pl.at(1).bulge == 0.0)
        || !area.is_finite()
        || !loop_scale.is_finite()
        || loop_scale <= tol
        || area <= EPS * loop_scale * loop_scale
        || pl.scan_for_self_intersect_opt(&PlineSelfIntersectOptions {
            pos_equal_eps: tol,
            ..Default::default()
        })
    {
        return Err(invalid("self-intersecting or degenerate closed HATCH loop"));
    }
    Ok(pl)
}

fn build_loops(doc: &CadDocument, handles: &[Handle], seeds: &[Vector2]) -> Result<(Vec<ClosedLoop>, P, f64), CadError> {
    let mut paths = Vec::with_capacity(handles.len());
    for &h in handles {
        let ent = doc.get_entity(h).ok_or_else(|| invalid("missing HATCH boundary entity"))?;
        if !is_supported_entity(ent) {
            return Err(invalid("expected closed planar HATCH boundary entity"));
        }
        let path = Path::new(ent).map_err(CadError::invalid_args)?;
        if !path.closed || path.spans.is_empty() {
            return Err(invalid("expected closed planar HATCH boundary entity"));
        }
        paths.push(path);
    }
    loops_from_paths(paths, seeds)
}

fn loops_from_paths(
    paths: Vec<Path>,
    seeds: &[Vector2],
) -> Result<(Vec<ClosedLoop>, P, f64), CadError> {
    let (origin, tol) = compute_origin_and_tol(&paths, seeds)?;
    let loops = paths
        .into_iter()
        .map(|path| closed_loop(path, origin, tol))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((loops, origin, tol))
}

fn closed_loop(path: Path, origin: P, tol: f64) -> Result<ClosedLoop, CadError> {
    let pline = build_cavalier_loop(&path, origin, tol)?;
    let sample = path.spans[0].at(0.5);
    Ok(ClosedLoop { path, pline, sample })
}

/// Explicit HATCH rings (`points` + `holes`) have one shell followed by
/// independent interior holes. Errors name the ring (`hatch ring[i]`) or the
/// pair (`hatch rings[i,j]`) that broke the rule.
///
/// The pairwise check is O(n²) in the ring count; the caller's 257-ring /
/// 4096-vertex limits bound it.
pub(in crate::drawing) fn validate_bulged_rings<'a>(
    rings: impl Iterator<Item = (&'a [[f64; 2]], &'a [f64])>,
) -> Result<(), CadError> {
    let ring_error = |i: usize, e: CadError| CadError::invalid_args(format!("hatch ring[{i}]: {}", e.message()));
    let paths = rings
        .enumerate()
        .map(|(i, (points, bulges))| {
            super::super::entities::hatch_polyline(points.to_vec(), bulges.to_vec())
                .and_then(|poly| Path::new(&poly).map_err(CadError::invalid_args))
                .map_err(|e| ring_error(i, e))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (origin, tol) = compute_origin_and_tol(&paths, &[])?;
    let loops = paths
        .into_iter()
        .enumerate()
        .map(|(i, path)| closed_loop(path, origin, tol).map_err(|e| ring_error(i, e)))
        .collect::<Result<Vec<_>, _>>()?;
    for (i, a) in loops.iter().enumerate() {
        for (j, b) in loops.iter().enumerate().skip(i + 1) {
            let expected = if i == 0 {
                Nesting::Encloses
            } else {
                Nesting::Disjoint
            };
            let relation = loop_relation(a, b, origin, tol).map_err(|e| {
                CadError::invalid_args(format!("hatch rings[{i},{j}]: {}", e.message()))
            })?;
            if relation != expected {
                return Err(CadError::invalid_args(format!(
                    "hatch rings[{i},{j}]: expected {expected:?}, got {relation:?}"
                )));
            }
        }
    }
    Ok(())
}

fn loop_relation(a: &ClosedLoop, b: &ClosedLoop, origin: P, tol: f64) -> Result<Nesting, CadError> {
    if !a.path.hits(&b.path).map_err(CadError::invalid_args)?.is_empty() {
        return Err(invalid("touching or intersecting closed HATCH loops"));
    }
    let pa = vec2(a.sample.x - origin.x, a.sample.y - origin.y);
    let pb = vec2(b.sample.x - origin.x, b.sample.y - origin.y);
    if b.pline.closest_point(pa, tol).is_some_and(|hit| hit.distance <= tol)
        || a.pline.closest_point(pb, tol).is_some_and(|hit| hit.distance <= tol)
    {
        return Err(invalid("closed HATCH loops touch within coordinate tolerance"));
    }
    let a_in_b = b.pline.winding_number(pa) != 0;
    let b_in_a = a.pline.winding_number(pb) != 0;
    match (a_in_b, b_in_a) {
        (true, false) => Ok(Nesting::Inside),
        (false, true) => Ok(Nesting::Encloses),
        (false, false) => Ok(Nesting::Disjoint),
        (true, true) => Err(invalid("ambiguous closed HATCH loop containment")),
    }
}

fn check_nesting(
    before: &[ClosedLoop],
    after: &[ClosedLoop],
    frames: [(P, f64); 2],
) -> Result<(), CadError> {
    check_pairs(before.len(), before.len()).map_err(CadError::invalid_args)?;
    for i in 0..before.len() {
        for j in (i + 1)..before.len() {
            let old_rel = loop_relation(&before[i], &before[j], frames[0].0, frames[0].1)?;
            let new_rel = loop_relation(&after[i], &after[j], frames[1].0, frames[1].1)?;
            if old_rel != new_rel {
                return Err(invalid("closed HATCH loop containment changed"));
            }
        }
    }
    Ok(())
}

fn check_seeds(
    loops: &[ClosedLoop],
    seeds: &[Vector2],
    origin: P,
    tol: f64,
) -> Result<Vec<Vec<bool>>, CadError> {
    check_pairs(loops.len(), seeds.len()).map_err(CadError::invalid_args)?;
    let mut sig = Vec::with_capacity(seeds.len());
    for s in seeds {
        let pt = vec2(s.x - origin.x, s.y - origin.y);
        let mut row = Vec::with_capacity(loops.len());
        for l in loops {
            if l.pline.closest_point(pt, tol).is_some_and(|hit| hit.distance <= tol) {
                return Err(invalid("HATCH seed lies on a closed boundary"));
            }
            row.push(l.pline.winding_number(pt) != 0);
        }
        sig.push(row);
    }
    Ok(sig)
}

pub(super) fn update(
    original: &CadDocument,
    doc: &CadDocument,
    batch: &Batch,
    paths: &mut [BoundaryPath],
    seeds: &[Vector2],
) -> Result<(), CadError> {
    let handles: Vec<Handle> = paths
        .iter()
        .map(|p| {
            let &[h] = p.boundary_handles.as_slice() else {
                return Err(invalid("expected one support per closed loop"));
            };
            Ok(h)
        })
        .collect::<Result<_, CadError>>()?;
    let (before, orig_origin, orig_tol) = build_loops(original, &handles, seeds)?;
    let (after, next_origin, next_tol) = build_loops(doc, &handles, seeds)?;
    check_nesting(&before, &after, [(orig_origin, orig_tol), (next_origin, next_tol)])?;
    if check_seeds(&before, seeds, orig_origin, orig_tol)?
        != check_seeds(&after, seeds, next_origin, next_tol)?
    {
        return Err(invalid("HATCH seed crossed a closed boundary"));
    }
    for (path, &h) in paths.iter_mut().zip(&handles) {
        let old_ent = original.get_entity(h).ok_or_else(|| invalid("missing original boundary"))?;
        let new_ent = doc.get_entity(h).ok_or_else(|| invalid("missing updated boundary"))?;
        match old_ent {
            EntityType::Circle(_) => {
                let (a, b) = (circles::circle(original, h)?, circles::circle(doc, h)?);
                circles::relocate(path, a, if batch.modified.contains(&h) { b } else { a })?;
            }
            EntityType::LwPolyline(_) => {
                match path.edges.as_slice() {
                    [BoundaryEdge::Polyline(poly)] => {
                        verify_stored_lwpoly(&poly.vertices, old_ent)?;
                        if batch.modified.contains(&h) {
                            let mut rebuilt =
                                boundary_path_from_entity(new_ent, path.flags.is_external())
                                    .map_err(CadError::invalid_args)?;
                            rebuilt.flags = path.flags;
                            rebuilt.boundary_handles.clone_from(&path.boundary_handles);
                            *path = rebuilt;
                        }
                    }
                    edges if edges.len() >= 3
                        && edges.iter().all(|e| matches!(e, BoundaryEdge::Line(_))) =>
                    {
                        verify_stored_line_edges(edges, old_ent)?;
                        if batch.modified.contains(&h) {
                            path.edges = rebuild_line_edges(new_ent)?;
                        }
                    }
                    _ => return Err(invalid("expected polyline boundary edge")),
                }
            }
            _ => return Err(invalid("unsupported closed HATCH boundary entity")),
        }
    }
    Ok(())
}
