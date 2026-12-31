//! Retain native segments, including the seam of closed paths.
use super::super::geometry::{offset_polyline, offset_polyline_sharp, translated};
use super::{coords, insert, point, replace, segment, Batch, Path, EPS};
use acadrust::{entities::Arc, xdata::XDataValue, CadDocument, EntityType, Handle, LwPolyline, Vector2};
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use cad_kernel::transform::Mat4;
use cavalier_contours::polyline::PlineSource;
use kurbo::{Line, Point, Vec2};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::f64::consts::TAU;

const MAX_EDGE_CELLS: usize = 1024;
const MAX_EDGE_SPANS: usize = 10_000;

pub(in crate::drawing) fn simple(p: &LwPolyline) -> Result<(), String> {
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

pub(in crate::drawing) fn slice(source: &EntityType, path: &Path, from: f64, to: f64) -> Result<EntityType, String> {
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
                    .map_or(0., |arc| arc_sweep_to_bulge(arc.sweep_angle * (b - a)))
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

pub(super) fn check_cutters(against: &[String]) -> Result<(), String> {
    if against.is_empty() || against.len() > 1024 {
        return Err("expected 1..1024 cutting edges".into());
    }
    Ok(())
}

struct EdgeCollectCtx {
    stack: Vec<String>,
    paths: Vec<Path>,
    total_spans: usize,
    skipped_ellipse: bool,
}

fn mat_is_planar(m: &Mat4) -> bool {
    let a = &m.0;
    a[2].abs() <= EPS
        && a[6].abs() <= EPS
        && a[8].abs() <= EPS
        && a[9].abs() <= EPS
        && a[11].abs() <= EPS
}

fn transform_path(
    local: &Path,
    mat: &Mat4,
    ctx: &mut EdgeCollectCtx,
) -> Result<(), crate::CadError> {
    if !mat_is_planar(mat) {
        return Ok(());
    }
    let pt = |(x, y): (f64, f64)| Point::new(x, y);
    let o = pt(mat.apply_xy(0.0, 0.0));
    let px = pt(mat.apply_xy(1.0, 0.0));
    let py = pt(mat.apply_xy(0.0, 1.0));
    let col_x = px - o;
    let col_y = py - o;
    let (lx, ly) = (col_x.hypot(), col_y.hypot());
    let tol = EPS * lx.max(ly).max(1.0);
    let is_sim = lx > EPS && ly > EPS && (lx - ly).abs() <= tol && col_x.dot(col_y).abs() <= EPS * lx * ly;
    let det = col_x.cross(col_y);
    for span in &local.spans {
        let a = pt(mat.apply_xy(span.chord.p0.x, span.chord.p0.y));
        let b = pt(mat.apply_xy(span.chord.p1.x, span.chord.p1.y));
        let xformed = match span.arc {
            None => span_new_line(a, b),
            Some(arc) => {
                if !is_sim {
                    ctx.skipped_ellipse = true;
                    continue;
                }
                let center = pt(mat.apply_xy(arc.center.x, arc.center.y));
                let s_local = arc.center + Vec2::from_angle(arc.start_angle) * arc.radii.x;
                let s_world = pt(mat.apply_xy(s_local.x, s_local.y));
                let start = (s_world - center).atan2();
                let (norm_start, norm_sweep, chord) = if det >= 0.0 {
                    (start, arc.sweep_angle, Line::new(a, b))
                } else {
                    (start - arc.sweep_angle, arc.sweep_angle, Line::new(b, a))
                };
                let r = arc.radii.x * lx;
                let xarc = kurbo::Arc::new(center, (r, r), norm_start, norm_sweep, 0.0);
                super::super::geometry::Span { chord, arc: Some(xarc) }
            }
        };
        if !xformed.valid(false) {
            continue;
        }
        ctx.total_spans = ctx.total_spans.saturating_add(1);
        if ctx.total_spans > MAX_EDGE_SPANS {
            return Err(crate::CadError::invalid_args(
                "block reference exceeds cutting-edge span budget",
            ));
        }
        ctx.paths.push(Path { spans: vec![xformed], closed: false });
    }
    Ok(())
}

fn span_new_line(a: Point, b: Point) -> super::super::geometry::Span {
    super::super::geometry::Span { chord: Line::new(a, b), arc: None }
}

fn collect_insert_paths(
    doc: &CadDocument,
    entity: &EntityType,
    parent_mat: &Mat4,
    depth: usize,
    ctx: &mut EdgeCollectCtx,
) -> Result<(), crate::CadError> {
    let Some(ins) = cad_kernel::as_insert(entity) else {
        return Ok(());
    };
    match cad_kernel::check_block_expand(depth, &ins.block_name, &ctx.stack) {
        cad_kernel::BlockExpandGuard::Allow => {}
        cad_kernel::BlockExpandGuard::EmptyName => {
            return Err(crate::CadError::invalid_args("empty block name"))
        }
        cad_kernel::BlockExpandGuard::DepthExceeded => {
            return Err(crate::CadError::invalid_args(
                "nested block exceeds geometry budget or depth",
            ))
        }
        cad_kernel::BlockExpandGuard::CycleDetected => {
            return Err(crate::CadError::invalid_args(format!(
                "cyclic block reference {}",
                ins.block_name
            )))
        }
    }
    let Some(blk) = cad_kernel::resolve_insert_block(doc, ins) else {
        return Err(crate::CadError::invalid_args(format!(
            "unknown block {}",
            ins.block_name
        )));
    };
    let (cells, truncated) = cad_kernel::expand_insert_cells_se3_capped(
        ins,
        blk.base_point,
        None,
        cad_kernel::MAX_MINSERT_DIM,
        MAX_EDGE_CELLS,
    );
    if truncated {
        return Err(crate::CadError::invalid_args(
            "block reference exceeds cutting-edge expansion budget",
        ));
    }
    ctx.stack.push(ins.block_name.to_lowercase());
    let res = (|| -> Result<(), crate::CadError> {
        for cell in &cells {
            let mat = parent_mat.mul(&cell.mat4);
            for &h in &blk.entity_handles {
                let Some(member) = doc.get_entity(h) else {
                    continue;
                };
                if cad_kernel::is_insert(member) {
                    collect_insert_paths(doc, member, &mat, depth + 1, ctx)?;
                } else if let Ok(local) = Path::new(member) {
                    transform_path(&local, &mat, ctx)?;
                }
            }
        }
        Ok(())
    })();
    ctx.stack.pop();
    res
}

pub(super) fn edge_paths(
    doc: &CadDocument,
    batch: &Batch,
    key: &str,
) -> Result<Vec<Path>, crate::CadError> {
    let source = batch.source(doc, key).map_err(crate::CadError::invalid_args)?;
    if let Some(ins) = cad_kernel::as_insert(source) {
        let (mut memo, mut depths, mut stack) = (HashMap::new(), HashMap::new(), Vec::new());
        super::super::batch::expanded_block_cost(
            doc,
            &ins.block_name,
            &mut memo,
            &mut depths,
            &mut stack,
            0,
        )
        .map_err(crate::CadError::invalid_args)?;
        let mut ctx = EdgeCollectCtx {
            stack: Vec::new(),
            paths: Vec::new(),
            total_spans: 0,
            skipped_ellipse: false,
        };
        collect_insert_paths(doc, source, &Mat4::IDENTITY, 0, &mut ctx)?;
        if ctx.paths.is_empty() {
            return Err(crate::CadError::invalid_args(if ctx.skipped_ellipse {
                format!("block {key} has no usable XY curve edges (curved edges under non-uniform scale become ellipses)")
            } else {
                format!("block {key} has no usable XY curve edges")
            }));
        }
        return Ok(ctx.paths);
    }
    Ok(vec![Path::new(source).map_err(crate::CadError::invalid_args)?])
}

pub(super) fn trim_interval(
    doc: &CadDocument,
    batch: &Batch,
    path: &Path,
    against: Vec<String>,
    pick: Point,
) -> Result<(f64, f64), String> {
    check_cutters(&against)?;
    let n = path.spans.len() as f64;
    let mut cuts = if path.closed { vec![] } else { vec![0., n] };
    for key in against {
        let edges = edge_paths(doc, batch, &key).map_err(|e| e.message().to_owned())?;
        let mut hit_any = false;
        for edge in &edges {
            let hits = path.hits(edge)?;
            if !hits.is_empty() {
                hit_any = true;
                cuts.extend(hits.into_iter().map(|hit| hit.first));
            }
        }
        if !hit_any {
            return Err(format!("cutting edge {key} misses target"));
        }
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
    bounds: &[Path],
    end: Option<&str>,
) -> Result<EntityType, String> {
    let path = Path::new(source)?;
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
        for boundary in bounds {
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
            p.vertices[i].bulge = arc_sweep_to_bulge(a.sweep_angle * fraction);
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

pub(super) fn offset(
    source: &EntityType,
    d: f64,
    side: &str,
    corners: Option<&str>,
) -> Result<EntityType, String> {
    let sharp = match corners.unwrap_or("round") {
        "round" => false,
        "sharp" => true,
        other => return Err(format!("unknown offset corners '{other}', expected 'sharp' or 'round'")),
    };
    let path = Path::new(source)?;
    let records = source.common().extended_data.records();
    let placed = |v: &XDataValue| matches!(v, XDataValue::Position3D(_));
    if records.iter().any(|r| r.values.iter().any(placed)) {
        return Err("cannot offset a position in source XDATA (1011)".into());
    }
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
            let out = if sharp {
                offset_polyline_sharp(&path.spans, path.closed, delta).map_err(String::from)?
            } else {
                offset_polyline(&path.spans, path.closed, delta)?
            };
            p.vertices.clear();
            for v in out.iter_vertexes() {
                p.add_point_with_bulge(Vector2::new(v.x, v.y), v.bulge)
            }
        }
        _ => {
            let l = path.spans[0].chord;
            let v = (l.p1 - l.p0).normalize().turn_90() * delta;
            let offset = translated(l, v);
            if offset.p0 == l.p0 || offset.p1 == l.p1 {
                return Err("offset below coordinate resolution".into());
            }
            return segment(source, offset);
        }
    }
    if &next == source {
        return Err("offset below coordinate resolution".into());
    }
    next.common_mut().raw_record = None;
    Ok(next)
}
