//! Retain native segments, including the seam of closed paths.
use super::{coords, insert, point, replace, segment, Batch, Path, EPS};
use acadrust::{entities::Arc, CadDocument, EntityType, Handle, LwPolyline, Vector2};
use cavalier_contours::polyline::{PlineOffsetOptions, PlineSource, PlineSourceMut, Polyline};
use kurbo::{Line, Point};
use serde_json::{json, Value};
use std::f64::consts::TAU;

pub(super) fn simple(p: &LwPolyline) -> Result<(), String> {
    if p.vertices
        .iter()
        .any(|v| v.vertex_id != 0 || v.start_width != 0. || v.end_width != 0.)
    {
        return Err("cannot remap vertex identifiers or variable widths".into());
    }
    Ok(())
}

fn pos(p: Point) -> Vector2 {
    Vector2::new(p.x, p.y)
}

fn slice(source: &EntityType, path: &Path, from: f64, to: f64) -> Result<EntityType, String> {
    if to - from <= EPS {
        return Err("empty curve interval".into());
    }
    let first = path.spans[0];
    if let EntityType::LwPolyline(poly) = source {
        simple(poly)?;
        let mut out = poly.clone();
        out.vertices.clear();
        out.is_closed = false;
        for i in (from.floor() as usize)..(to.ceil() as usize) {
            let span = path.spans[i % path.spans.len()];
            let a = (from - i as f64).max(0.);
            let b = (to - i as f64).min(1.);
            let bulge = if a == 0. && b == 1. {
                poly.vertices[i % path.spans.len()].bulge
            } else {
                span.arc
                    .map_or(0., |arc| (arc.sweep_angle * (b - a) / 4.).tan())
            };
            out.add_point_with_bulge(pos(span.at(a)), bulge);
            if i + 1 == to.ceil() as usize {
                out.add_point(pos(span.at(b)))
            }
        }
        return Ok(EntityType::LwPolyline(out));
    }
    if let Some(a) = first.arc {
        let angle = |t: f64| (a.start_angle + t * a.sweep_angle).rem_euclid(TAU);
        let mut arc = Arc::from_center_radius_angles(
            point(coords(a.center)),
            a.radii.x,
            angle(from),
            angle(to),
        );
        arc.common = source.common().clone();
        arc.thickness = crate::geometry_core::extrusion_thickness(source);
        return Ok(EntityType::Arc(arc));
    }
    segment(source, Line::new(first.at(from), first.at(to)))
}

pub(super) fn trim_interval(
    doc: &CadDocument,
    batch: &Batch,
    path: &Path,
    against: Vec<String>,
    pick: Point,
) -> Result<(f64, f64), String> {
    if against.is_empty() || against.len() > 1024 {
        return Err("expected 1..1024 cutting edges".into());
    }
    let n = path.spans.len() as f64;
    let mut cuts = if path.closed { vec![] } else { vec![0., n] };
    for key in against {
        let hits = path.hits(&Path::new(batch.source(doc, &key)?)?)?;
        if hits.is_empty() {
            return Err(format!("cutting edge {key} misses target"));
        }
        cuts.extend(hits.into_iter().map(|hit| hit.first));
    }
    cuts.sort_by(f64::total_cmp);
    cuts.dedup_by(|a, b| (*a - *b).abs() <= EPS);
    let t = path.nearest(pick)?.0;
    let required = if path.closed { 2 } else { 3 };
    if cuts.len() < required || cuts.iter().any(|c| (c - t).abs() <= EPS) {
        return Err("trim needs an interior cut and a pick away from cuts".into());
    }
    let i = cuts.partition_point(|v| *v < t);
    let (Some(&first_cut), Some(&last_cut)) = (cuts.first(), cuts.last()) else {
        return Err("trim needs an interior cut and a pick away from cuts".into());
    };
    Ok(if i == 0 || i == cuts.len() {
        (last_cut, first_cut + n)
    } else {
        (cuts[i - 1], cuts[i])
    })
}

pub(super) fn split(
    doc: &mut CadDocument,
    batch: &mut Batch,
    h: Handle,
    path: &Path,
    (a, b): (f64, f64),
    result: &mut Value,
) -> Result<Vec<Handle>, String> {
    let n = path.spans.len() as f64;
    let source = super::endpoint::target(doc, batch, h)?;
    let mut ranges = vec![];
    if path.closed {
        // Start at the second cut and walk forward across parameter zero.
        ranges.push(if b >= n { (b - n, a) } else { (b, a + n) });
    } else {
        if a > 0. {
            ranges.push((0., a))
        }
        if b < n {
            ranges.push((b, n))
        }
    }
    let mut parts = vec![];
    for &(from, to) in &ranges {
        let part = slice(source, path, from, to)?;
        Path::new(&part)?;
        parts.push(part);
    }
    let mut out = vec![h];
    if parts.len() == 2 {
        batch.reserve(1, path.spans.len())?;
        if let Some(second) = parts.pop() {
            out.push(insert(doc, second)?);
        }
    }
    replace(doc, h, parts.pop().ok_or("cannot erase the whole path")?)?;
    batch.modified.insert(h);
    let length: f64 = (a.floor() as usize..b.ceil() as usize)
        .map(|i| {
            let fraction = b.min((i + 1) as f64) - a.max(i as f64);
            fraction * path.spans[i % path.spans.len()].length()
        })
        .sum();
    result["removed_length"] = json!(length);
    result["source_intervals"] = json!(ranges);
    Ok(out)
}

pub(super) fn extend(
    source: &EntityType,
    bound: &EntityType,
    end: Option<&str>,
) -> Result<EntityType, String> {
    let path = Path::new(source)?;
    let boundary = Path::new(bound)?;
    if path.closed {
        return Err("closed curves have no extendable end".into());
    }
    let n = path.spans.len();
    let mut candidates = vec![];
    for (i, start, label) in [(0, true, "start"), (n - 1, false, "end")] {
        if end.is_some_and(|s| s != label) {
            continue;
        }
        let s = path.spans[i];
        let mut best = None;
        for other in &boundary.spans {
            for p in s.intersections(*other, true)? {
                let mut t = s.parameter(p);
                if let Some(arc) = s.arc {
                    if t <= 1. {
                        continue;
                    }
                    if start {
                        t -= TAU / arc.sweep_angle.abs()
                    }
                }
                let extra = if start { -t } else { t - 1. };
                if extra > EPS && best.is_none_or(|(d, _)| extra < d) {
                    best = Some((extra, t))
                }
            }
        }
        if let Some((_, t)) = best {
            candidates.push((i, start, t))
        }
    }
    let [(i, start, t)] = candidates.as_slice() else {
        return Err("extension needs one reachable end; specify end=start/end".into());
    };
    let (i, start, t) = (*i, *start, *t);
    let next = if let EntityType::LwPolyline(poly) = source {
        simple(poly)?;
        let mut p = poly.clone();
        let s = path.spans[i];
        p.vertices[if start { i } else { i + 1 }].location = pos(s.at(t));
        if let Some(a) = s.arc {
            let fraction = if start { 1. - t } else { t };
            p.vertices[i].bulge = (a.sweep_angle * fraction / 4.).tan();
        }
        EntityType::LwPolyline(p)
    } else {
        slice(
            source,
            &path,
            if start { t } else { 0. },
            if start { 1. } else { t },
        )?
    };
    Path::new(&next)?;
    Ok(next)
}

pub(super) fn offset(source: &EntityType, d: f64, side: &str) -> Result<EntityType, String> {
    let path = Path::new(source)?;
    let round = matches!(source, EntityType::Arc(_) | EntityType::Circle(_));
    let delta = match side {
        "left" => d,
        "right" => -d,
        "inside" if round => d,
        "outside" if round => -d,
        _ => return Err("use left/right or inside/outside for a circle or arc".into()),
    };
    let mut next = source.clone();
    match &mut next {
        EntityType::Circle(c) => c.radius -= delta,
        EntityType::Arc(a) => a.radius -= delta,
        EntityType::LwPolyline(p) => {
            simple(p)?;
            // The offset library accepts at most semicircles. Subdivide
            // longer sweeps into two circular bulges, never line chords.
            let mut input = Polyline::new();
            input.set_is_closed(p.is_closed);
            let mut scale = d;
            for s in &path.spans {
                let parts = if s.arc.is_some_and(|a| a.sweep_angle.abs() > TAU / 2.) {
                    2
                } else {
                    1
                };
                let bulge = s
                    .arc
                    .map_or(0., |a| (a.sweep_angle / (4. * parts as f64)).tan());
                scale = scale.max(s.length());
                for i in 0..parts {
                    let q = s.at(i as f64 / parts as f64);
                    input.add(q.x, q.y, bulge)
                }
            }
            if !p.is_closed {
                let q = path.spans.last().ok_or("empty polyline path")?.chord.p1;
                input.add(q.x, q.y, 0.)
            }
            let eps = EPS * scale;
            if d <= eps * 16. {
                return Err("offset below coordinate resolution".into());
            }
            let result = input.parallel_offset_opt(
                delta,
                &PlineOffsetOptions {
                    handle_self_intersects: true,
                    pos_equal_eps: eps,
                    offset_dist_eps: eps * 16.,
                    ..Default::default()
                },
            );
            let [out] = result.as_slice() else {
                return Err("offset collapsed or produced multiple paths".into());
            };
            if out.is_closed() != p.is_closed {
                return Err("offset changed closure".into());
            }
            p.vertices.clear();
            for v in out.iter_vertexes() {
                p.add_point_with_bulge(Vector2::new(v.x, v.y), v.bulge)
            }
        }
        _ => {
            let l = path.spans[0].chord;
            let v = (l.p1 - l.p0).normalize().turn_90() * delta;
            if l.p0 + v == l.p0 || l.p1 + v == l.p1 {
                return Err("offset below coordinate resolution".into());
            }
            return segment(source, Line::new(l.p0 + v, l.p1 + v));
        }
    }
    if &next == source {
        return Err("offset below coordinate resolution".into());
    }
    next.common_mut().raw_record = None;
    Ok(next)
}
