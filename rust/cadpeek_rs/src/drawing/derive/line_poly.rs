//! A LINE and the end segment of an open LWPOLYLINE become one polyline. The fillet turns into a
//! bulge and the chamfer into a straight segment. The polyline keeps its handle.
use super::super::geometry::{coords, crossing, translated, EPS};
use super::construction::{ray, CornerOpts};
use super::poly_corner::{corner_frame, cut_corner};
use super::{below, corner_target, cut, join, line, replace, Batch, Path, Point};
use crate::{geometry_core::extrusion_thickness, CadError};
use acadrust::{
    entities::{EntityCommon, LwVertex},
    CadDocument, EntityType, Handle, LwPolyline, Vector2, Vector3,
};
use kurbo::{Line, Point as P, Vec2};

/// The end of the polyline that the LINE is added to.
#[derive(Clone, Copy, PartialEq)]
enum End {
    First,
    Last,
}

/// Coordinates relative to the start of the LINE. This keeps small shapes far from the origin exact.
struct Shapes {
    /// The LINE in coordinates of the drawing.
    drawn: Line,
    line: Line,
    segments: Vec<Line>,
    /// Rounding of the coordinates in the drawing.
    resolution: f64,
}

struct Corner {
    end: End,
    /// The way through the corner in the direction of the polyline: the cut and its bulge, or the
    /// sharp corner.
    points: Vec<(P, f64)>,
    /// The LINE keeps its start and not its end.
    keeps_start: bool,
}

enum Miss {
    Ambiguous,
    No(CadError),
}

fn no(message: &str) -> Miss {
    Miss::No(CadError::invalid_args(message))
}

/// Sizes in the direction of the polyline are only known once the end is.
struct Size {
    radius: f64,
    /// The chamfer distances of the polyline and of the LINE.
    bevel: Option<[f64; 2]>,
}

struct Picks {
    segment: usize,
    poly: P,
    line: P,
}

fn picked_segment(path: &Path, pick: P) -> Result<usize, CadError> {
    let (t, _) = path.nearest(pick).map_err(CadError::invalid_args)?;
    let n = path.spans.len();
    let segment = (t.floor() as usize).min(n - 1);
    let on_inner_vertex = (t - t.round()).abs() <= EPS && t.round() > 0. && t.round() < n as f64;
    if on_inner_vertex || (segment != 0 && segment + 1 != n) {
        return Err(CadError::invalid_args(
            "the polyline pick must be on its first or last segment; a LINE cannot join an interior one",
        ));
    }
    Ok(segment)
}

/// The LINE and one end segment, without a decision about the rest of the drawing.
fn corner_at(shapes: &Shapes, end: End, size: &Size, picks: Option<&Picks>) -> Result<Corner, Miss> {
    let alone = shapes.segments.len() == 1;
    let segment = match end {
        End::First => shapes.segments[0],
        End::Last => shapes.segments[shapes.segments.len() - 1],
    };
    let vertex = crossing(shapes.line, segment)
        .ok_or_else(|| no("the LINE and the end segment are parallel and have no corner"))?;
    let side = |l: Line, pick: Option<P>| {
        ray(l, vertex, pick.map(coords)).map_err(|e| match pick {
            Some(_) => Miss::No(CadError::invalid_args(e)),
            None => Miss::Ambiguous,
        })
    };
    // `ray` gives the unit direction from the vertex to the side that stays. A pick past the
    // vertex, where the source has nothing, would flip that side; comparisons fail on NaN.
    let reaches = |p: P, dir: Vec2| (p - vertex).dot(dir) > shapes.resolution;
    let (line_dir, start_changes) = side(shapes.line, picks.map(|p| p.line))?;
    let keeps_start = !start_changes;
    let far = if keeps_start { shapes.line.p0 } else { shapes.line.p1 };
    if picks.is_some() && !reaches(far, line_dir) {
        return Err(no("invalid corner pick: the LINE has nothing on the picked side of the corner"));
    }
    let (end, anchor, poly_dir) = if alone {
        let (dir, start_changes) = side(segment, picks.map(|p| p.poly))?;
        let (end, anchor) = if start_changes { (End::First, segment.p1) } else { (End::Last, segment.p0) };
        if picks.is_some() && !reaches(anchor, dir) {
            return Err(no("invalid corner pick: the polyline has nothing on the picked side of the corner"));
        }
        (end, anchor, dir)
    } else {
        // The rest of the polyline is behind the inner vertex, so this part has to stay.
        let anchor = if end == End::First { segment.p1 } else { segment.p0 };
        let free = if end == End::First { segment.p0 } else { segment.p1 };
        let kept = (anchor - free) / segment.length();
        // Comparisons written so that NaN fails them.
        if !((anchor - vertex).dot(kept) > shapes.resolution) {
            return Err(no("the LINE meets the end segment behind its inner vertex, where the polyline goes on"));
        }
        if picks.is_some_and(|p| !((p.poly - vertex).dot(kept) > shapes.resolution)) {
            return Err(no("invalid corner pick: it is not on the side with the rest of the polyline"));
        }
        (end, anchor, kept)
    };
    let (way, distances) = match end {
        End::First => ([far, vertex, anchor], size.bevel.map(|[poly, line]| [line, poly])),
        End::Last => ([anchor, vertex, far], size.bevel),
    };
    // A sharp corner needs the same angle check as a cut one.
    let corner = if size.radius == 0. {
        corner_frame(way).map_err(Miss::No)?;
        None
    } else {
        let radius = distances.map_or(size.radius, |d| d[0]);
        Some(cut_corner(way, radius, distances.map(|d| d[1])).map_err(Miss::No)?)
    };
    let (line_trim, poly_trim) = match (&corner, end) {
        (None, _) => (0., 0.),
        (Some(c), End::First) => (c.trim_in, c.trim_out),
        (Some(c), End::Last) => (c.trim_out, c.trim_in),
    };
    // What stays of each side, measured toward the kept or picked side: a source end on the other
    // side of the vertex would flip the segment. False for NaN.
    let fits = |far: P, dir: Vec2, trim: f64| (far - vertex).dot(dir) - trim > shapes.resolution;
    if !fits(far, line_dir, line_trim) {
        return Err(no("corner exceeds available line or coordinate precision"));
    }
    if !fits(anchor, poly_dir, poly_trim) {
        return Err(no("corner exceeds available polyline segment length"));
    }
    let Some(corner) = corner else {
        return Ok(Corner { end, points: vec![(vertex, 0.)], keeps_start });
    };
    if !(corner.t_in.distance(corner.t_out) > shapes.resolution) {
        return Err(no("corner is below the coordinate precision"));
    }
    Ok(Corner { end, points: vec![(corner.t_in, corner.bulge), (corner.t_out, 0.)], keeps_start })
}

fn find(shapes: &Shapes, arcs: [bool; 2], size: &Size, picks: Option<&Picks>) -> Result<Corner, CadError> {
    let at = |end: End| {
        if arcs[usize::from(end == End::Last)] {
            return Err(no("the end segment is an arc; the LINE needs a straight one"));
        }
        corner_at(shapes, end, size, picks)
    };
    let ambiguous = || {
        CadError::invalid_args(
            "AMBIGUOUS_CORNER: several corners are possible; specify picks on both retained sides",
        )
    };
    let only = |end: End| {
        at(end).map_err(|miss| match miss {
            Miss::Ambiguous => ambiguous(),
            Miss::No(e) => e,
        })
    };
    match picks {
        Some(p) if p.segment == 0 => return only(End::First),
        Some(_) => return only(End::Last),
        None if shapes.segments.len() == 1 => return only(End::First),
        None => {}
    }
    match (at(End::First), at(End::Last)) {
        (Ok(corner), Err(Miss::No(_))) | (Err(Miss::No(_)), Ok(corner)) => Ok(corner),
        (Err(Miss::No(first)), Err(Miss::No(last))) => Err(CadError::invalid_args(format!(
            "no corner at either end of the polyline; first segment: {}; last segment: {}",
            first.message(),
            last.message()
        ))),
        _ => Err(ambiguous()),
    }
}

/// The LINE disappears, so the polyline has to look the same. Returns its new properties.
fn merged_common(
    doc: &CadDocument,
    poly: &EntityCommon,
    added: &EntityType,
    layer: Option<&str>,
) -> Result<EntityCommon, CadError> {
    let e = added.common();
    if !e.extended_data.is_empty() {
        return Err(CadError::invalid_args(
            "the LINE has extended data (XDATA) that would be lost in the polyline",
        ));
    }
    let mut common = poly.clone();
    common.layer.clone_from(&e.layer);
    if !join::compatible(&common, added) || !join::same_details(&common, e) {
        return Err(CadError::invalid_args(
            "joining a LINE to a polyline requires compatible properties: color, linetype, lineweight and transparency",
        ));
    }
    let Some(name) = layer else {
        if poly.layer != e.layer {
            return Err(CadError::invalid_args(
                "the polyline and the LINE are not on the same layer; name the layer of the result with layer",
            ));
        }
        return Ok(poly.clone());
    };
    let layer = doc
        .layers
        .get(name)
        .ok_or_else(|| CadError::invalid_args(format!("unknown layer {name}")))?;
    if layer.is_locked() {
        return Err(CadError::invalid_args(format!("locked layer {name}")));
    }
    common.layer.clone_from(&layer.name);
    common.layer_handle = Some(layer.handle);
    Ok(common)
}

fn check_polyline(source: &EntityType) -> Result<&LwPolyline, CadError> {
    let EntityType::LwPolyline(poly) = source else {
        return Err(CadError::invalid_args("expected an LWPOLYLINE"));
    };
    if poly.is_closed {
        return Err(CadError::invalid_args(
            "a LINE can only join an open LWPOLYLINE; use one handle for a corner of a closed one",
        ));
    }
    cut::simple(poly).map_err(CadError::invalid_args)?;
    if poly.constant_width != 0. {
        return Err(CadError::invalid_args("cannot add a LINE to a polyline with a width"));
    }
    Ok(poly)
}

fn grown(poly: &LwPolyline, corner: &Corner, drawn: Line) -> LwPolyline {
    let new = |at: P, bulge: f64| LwVertex::with_bulge(Vector2::new(at.x, at.y), bulge);
    // Not from the local copy: rounding would take it off the objects that end there.
    let far = new(if corner.keeps_start { drawn.p0 } else { drawn.p1 }, 0.);
    let cut = corner.points.iter().map(|&(p, bulge)| new(drawn.p0 + p.to_vec2(), bulge));
    let mut next = poly.clone();
    next.vertices = match corner.end {
        End::First => std::iter::once(far).chain(cut).chain(poly.vertices[1..].iter().copied()).collect(),
        End::Last => {
            let kept = &poly.vertices[..poly.vertices.len() - 1];
            kept.iter().copied().chain(cut).chain([far]).collect()
        }
    };
    next
}

/// `ids` are in the order of the request, with the polyline at `poly_index`. Picks and chamfer
/// distances have the same order.
pub(super) fn merge(
    doc: &mut CadDocument,
    batch: &mut Batch,
    ids: [Handle; 2],
    poly_index: usize,
    opts: &CornerOpts<'_>,
) -> Result<Handle, CadError> {
    let (poly_id, line_id) = (ids[poly_index], ids[1 - poly_index]);
    if !opts.radius.is_finite()
        || opts.radius < 0.
        || opts.bevel.is_some_and(|d| !d.is_finite() || d <= 0. || opts.radius <= 0.)
    {
        return Err(CadError::invalid_args("invalid corner radius or chamfer distance"));
    }
    let source = corner_target(doc, poly_id)?;
    let added = corner_target(doc, line_id)?;
    // Both are worked out seen from above. The polyline goes back to its own side at the end.
    let (turned, turned_line) = (below::from_above(source), below::from_above(added));
    let seen = turned.as_ref().unwrap_or(source);
    let poly = check_polyline(seen)?;
    if [source, added].into_iter().any(|e| extrusion_thickness(e) != 0.) {
        return Err(CadError::invalid_args("cannot join a LINE and a polyline with thickness"));
    }
    let common = merged_common(doc, &poly.common, added, opts.layer)?;
    let path = Path::new(seen).map_err(CadError::invalid_args)?;
    let drawn = line(turned_line.as_ref().unwrap_or(added)).map_err(CadError::invalid_args)?;
    let origin = drawn.p0;
    let local = |l: Line| translated(l, -origin.to_vec2());
    let size_of = |l: &Line| [l.p0.x, l.p0.y, l.p1.x, l.p1.y].into_iter().fold(0_f64, |m, v| m.max(v.abs()));
    let ends = [path.spans[0], path.spans[path.spans.len() - 1]];
    let farthest = ends.iter().map(|s| size_of(&s.chord)).fold(size_of(&drawn), f64::max);
    let shapes = Shapes {
        drawn,
        line: local(drawn),
        segments: path.spans.iter().map(|s| local(s.chord)).collect(),
        resolution: EPS * farthest,
    };
    let pick = |[x, y]: Point| P::new(x, y);
    let picks = match opts.picks.map(|p| (pick(p[poly_index]), pick(p[1 - poly_index]))) {
        Some((on_poly, on_line)) => Some(Picks {
            segment: picked_segment(&path, on_poly)?,
            poly: on_poly - origin.to_vec2(),
            line: on_line - origin.to_vec2(),
        }),
        None => None,
    };
    let size = Size {
        radius: opts.radius,
        bevel: opts.bevel.map(|second| if poly_index == 0 { [opts.radius, second] } else { [second, opts.radius] }),
    };
    let corner = find(&shapes, ends.map(|s| s.arc.is_some()), &size, picks.as_ref())?;
    let mut next = grown(poly, &corner, shapes.drawn);
    next.common = common;
    let mut next = EntityType::LwPolyline(next);
    Path::new(&next).map_err(CadError::invalid_args)?;
    if let (Some(_), EntityType::LwPolyline(p)) = (&turned, &mut next) {
        below::turn_vertices(p);
        p.normal = -Vector3::UNIT_Z;
    }
    replace(doc, poly_id, next).map_err(CadError::invalid_args)?;
    batch.modified.insert(poly_id);
    doc.remove_entity(line_id).ok_or_else(|| CadError::invalid_args("missing corner source"))?;
    batch.deleted.insert(line_id);
    batch.modified.insert(line_id);
    Ok(poly_id)
}
