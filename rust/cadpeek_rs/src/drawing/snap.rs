//! One-shot point expressions in native Model coordinates, never display chords.
use super::{
    batch::{hex, Batch},
    path::{select, Path},
    schema::Point,
};
use acadrust::{CadDocument, EntityType};
use kurbo::Point as P;
use serde::Deserialize;
use serde_json::{json, Value};

use super::geometry::coords;

const MAX_SNAP_DEPTH: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snap {
    snap: String,
    of: Value,
    end: Option<String>,
    index: Option<usize>,
    parameter: Option<f64>,
    near: Option<Value>,
    base: Option<Value>,
    #[serde(default)]
    offset: Point,
}

struct SnapCtx<'a> {
    doc: &'a CadDocument,
    batch: &'a Batch,
    depth: usize,
}

fn resolve_point_or_snap(
    ctx: &SnapCtx<'_>,
    value: Value,
    label: &str,
) -> Result<(Point, Option<Value>), String> {
    match value {
        Value::Array(_) => {
            let pt: Point = serde_json::from_value(value).map_err(|e| e.to_string())?;
            Ok((pt, None))
        }
        Value::Object(_) => {
            if ctx.depth >= MAX_SNAP_DEPTH {
                return Err(format!(
                    "SNAP_DEPTH_EXCEEDED: nested snap for {label} exceeds max depth {MAX_SNAP_DEPTH}"
                ));
            }
            let nested: Snap = serde_json::from_value(value).map_err(|e| e.to_string())?;
            let mut sub_trace = json!({ "field": label });
            let child = SnapCtx {
                doc: ctx.doc,
                batch: ctx.batch,
                depth: ctx.depth + 1,
            };
            let pt = resolve(&child, nested, None, &mut sub_trace)?;
            Ok((pt, Some(sub_trace)))
        }
        _ => Err(format!("expected [x, y] or snap expression for {label}")),
    }
}

fn resolve_opt_point_or_snap(
    ctx: &SnapCtx<'_>,
    value: Option<Value>,
    label: &str,
    trace: &mut Value,
) -> Result<Option<Point>, String> {
    let Some(v) = value else {
        return Ok(None);
    };
    let (pt, sub_trace) = resolve_point_or_snap(ctx, v, label)?;
    if let Some(sub) = sub_trace {
        trace[format!("{label}_trace")] = sub;
    }
    Ok(Some(pt))
}

fn record(sources: &mut Vec<Value>, e: &EntityType, path: &Path, t: Option<f64>) {
    let mut src = json!({"handle_hex":hex(e.common().handle)});
    if let Some(t) = t {
        let index = path.segment(t);
        src["segment_index"] = json!(index);
        src["parameter"] = json!(t - index as f64);
    }
    sources.push(src);
}

fn endpoint(s: &Snap, near: Option<P>, a: P, b: P) -> Result<P, &'static str> {
    match s.end.as_deref() {
        Some("start") => Ok(a),
        Some("end") => Ok(b),
        None => match near.map(|p| p.distance(a).total_cmp(&p.distance(b))) {
            Some(std::cmp::Ordering::Less) => Ok(a),
            Some(std::cmp::Ordering::Greater) => Ok(b),
            _ => Err("AMBIGUOUS_SNAP: specify end=start/end or a unique near point"),
        },
        _ => Err("invalid endpoint selector"),
    }
}

fn resolve_path(
    s: &Snap,
    e: &EntityType,
    near: Option<Point>,
    base_pt: Option<Point>,
    sources: &mut Vec<Value>,
) -> Result<P, String> {
    let at = |[x, y]: Point| P::new(x, y);
    let mode = s.snap.as_str();
    let path = Path::new(e)?;
    let spans = &path.spans;
    let mut param = None;
    let p = match mode {
        "nearest" => {
            let (t, p) = path.nearest(at(near.ok_or("nearest requires near")?))?;
            param = Some(t);
            p
        }
        "tangent" | "perpendicular" => {
            let base = at(base_pt.ok_or("missing base")?);
            let mut pts = vec![];
            for (i, span) in spans.iter().enumerate() {
                for p in span.feet(base, mode == "tangent")? {
                    pts.push((p, i as f64 + span.parameter(p)));
                }
            }
            let p = select(
                pts.iter().map(|(p, _)| *p).collect(),
                near.map(at).or((mode == "perpendicular").then_some(base)),
            )?;
            for (_, t) in pts.into_iter().filter(|(q, _)| *q == p) {
                record(sources, e, &path, Some(t))
            }
            p
        }
        "parameter" | "midpoint" => {
            let t = if mode == "midpoint" {
                0.5
            } else {
                s.parameter.ok_or("missing parameter")?
            };
            if !(0. ..=1.).contains(&t) || (spans.len() > 1 && s.index.is_none()) {
                return Err("expected segment index and parameter 0..1".into());
            }
            param = Some(s.index.unwrap_or(0) as f64 + t);
            spans
                .get(s.index.unwrap_or(0))
                .ok_or("invalid segment index")?
                .at(t)
        }
        "endpoint" if !path.closed => {
            let first_p0 = spans.first().ok_or("empty path")?.chord.p0;
            let last_p1 = spans.last().ok_or("empty path")?.chord.p1;
            let p = endpoint(s, near.map(at), first_p0, last_p1)?;
            param = Some(if s.end.as_deref() == Some("end") || p != first_p0 {
                spans.len() as f64
            } else {
                0.
            });
            p
        }
        "vertex" if matches!(e, EntityType::LwPolyline(_)) => {
            let i = s.index.ok_or("vertex requires index")?;
            param = Some(i as f64);
            if i == spans.len() && !path.closed {
                spans[i - 1].chord.p1
            } else {
                spans.get(i).ok_or("invalid vertex index")?.chord.p0
            }
        }
        "center" | "quadrant" if spans.len() == 1 => {
            let arc = spans[0].arc.ok_or("expected circular curve")?;
            match mode {
                "center" => arc.center,
                "quadrant" => {
                    let d = [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)];
                    let (x, y) = d
                        .get(s.index.ok_or("quadrant requires index 0..3")?)
                        .ok_or("invalid quadrant")?;
                    let q = arc.center + kurbo::Vec2::new(*x, *y) * arc.radii.x;
                    param = Some(spans[0].parameter(q));
                    if spans[0].parameter(q) > 1. {
                        return Err("quadrant outside arc".into());
                    }
                    q
                }
                _ => return Err("unsupported CIRCLE snap".into()),
            }
        }
        _ => return Err("unsupported source for XY snap".into()),
    };
    if !matches!(mode, "perpendicular" | "tangent") {
        record(sources, e, &path, param)
    }
    Ok(p)
}

fn resolve(
    ctx: &SnapCtx<'_>,
    mut s: Snap,
    from: Option<Point>,
    trace: &mut Value,
) -> Result<Point, String> {
    let entity = |id: &str| ctx.batch.source(ctx.doc, id);
    let at = |[x, y]: Point| P::new(x, y);
    let mode = s.snap.as_str();
    trace["snap"] = json!(mode);
    let mut sources = vec![];
    if (s.end.is_some() && mode != "endpoint")
        || (s.index.is_some() && !matches!(mode, "vertex" | "quadrant" | "parameter" | "midpoint"))
        || (s.base.is_some() && !matches!(mode, "perpendicular" | "tangent"))
        || (s.parameter.is_some() && mode != "parameter")
    {
        return Err("invalid selector for snap mode".into());
    }
    let near = resolve_opt_point_or_snap(ctx, s.near.take(), "near", trace)?;
    let base_pt = resolve_opt_point_or_snap(ctx, s.base.take(), "base", trace)?;
    let p = if mode == "intersection" {
        let [a, b]: [String; 2] =
            serde_json::from_value(s.of).map_err(|_| "intersection needs two references")?;
        let (ea, eb) = (entity(&a)?, entity(&b)?);
        let (pa, pb) = (Path::new(ea)?, Path::new(eb)?);
        let hits = pa.hits(&pb)?;
        let p = select(hits.iter().map(|hit| hit.point).collect(), near.map(at))?;
        for hit in hits.iter().filter(|hit| hit.point == p) {
            record(&mut sources, ea, &pa, Some(hit.first));
            record(&mut sources, eb, &pb, Some(hit.second));
        }
        p
    } else {
        let e = entity(s.of.as_str().ok_or("expected snap reference")?)?;
        if let EntityType::Spline(sp) = e {
            let curve = super::geometry::spline::Native::new(sp)?;
            let (index, t, p) = match mode {
                "endpoint" => {
                    let (a, b) = curve.endpoints()?;
                    let p = endpoint(&s, near.map(at), a, b)?;
                    if s.end.as_deref() == Some("end") || p != a {
                        (curve.last(), 1., p)
                    } else {
                        (0, 0., p)
                    }
                }
                "parameter" | "midpoint" => {
                    let t = if mode == "midpoint" {
                        0.5
                    } else {
                        s.parameter.ok_or("missing parameter")?
                    };
                    let index = s
                        .index
                        .or((curve.last() == 0).then_some(0))
                        .ok_or("expected spline span index")?;
                    (index, t, curve.at(index, t)?)
                }
                _ => return Err("unsupported SPLINE snap".into()),
            };
            sources.push(
                json!({"handle_hex":hex(e.common().handle),"segment_index":index,"parameter":t}),
            );
            p
        } else {
            resolve_path(&s, e, near, base_pt.or(from), &mut sources)?
        }
    };
    trace["sources"] = Value::Array(sources);
    trace["point"] = json!(coords(p));
    let result = p + kurbo::Vec2::new(s.offset[0], s.offset[1]);
    if !result.is_finite() {
        return Err("non-finite snap".into());
    }
    Ok(coords(result))
}

pub(super) fn points(
    doc: &CadDocument,
    batch: &Batch,
    item: &mut Value,
) -> Result<Vec<Value>, String> {
    let mut from = None;
    let mut traces = vec![];
    let mut visit = |v: &mut Value,
                     base: Option<Point>,
                     key: &str,
                     index: Option<usize>|
     -> Result<(), String> {
        if v.is_object() {
            let s = serde_json::from_value(v.take()).map_err(|e| e.to_string())?;
            let mut trace = json!({"field":key});
            if let Some(i) = index {
                trace["index"] = json!(i)
            }
            let ctx = SnapCtx {
                doc,
                batch,
                depth: 0,
            };
            *v = json!(resolve(&ctx, s, base, &mut trace)?);
            traces.push(trace);
        }
        Ok(())
    };
    for key in [
        "from",
        "to",
        "at",
        "center",
        "origin",
        "pick",
        "vertex",
        "datum",
        "center_override",
        "jog_at",
    ] {
        if let Some(v) = item.get_mut(key) {
            visit(v, if key == "to" { from } else { None }, key, None)?;
            if key == "from" {
                from = serde_json::from_value(v.clone()).ok();
            }
        }
    }
    for key in ["points", "control_points", "axis", "picks"] {
        if let Some(list) = item.get_mut(key).and_then(Value::as_array_mut) {
            for (i, v) in list.iter_mut().enumerate() {
                visit(v, None, key, Some(i))?;
            }
        }
    }
    Ok(traces)
}
