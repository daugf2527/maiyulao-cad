//! PEDIT on an LWPOLYLINE or a 2D POLYLINE. A vertex carries the bulge and the widths of the
//! segment that starts at it, so they stay with their segment.
use super::{
    check_actions, finite, invalid, Action, Coincide, Outcome, Request, Splice, VertexEdit,
};
use crate::CadError;
use acadrust::{
    entities::{LwPolyline, LwVertex, Polyline2D, Vertex2D},
    CadDocument, EntityType, Handle, Vector2,
};
use std::collections::{BTreeMap, BTreeSet};

/// The LINETYPE generation bit of the flags of a 2D POLYLINE.
const PLINEGEN: u16 = 128;
/// Curve fit and spline fit.
const SMOOTHED: u16 = 2 | 4;
/// 3D polyline, polygon mesh and polyface mesh.
const NOT_2D: u16 = 8 | 16 | 64;
const MAX_VERTICES: usize = 100_000;

#[derive(Clone, Copy, PartialEq)]
struct Vert {
    /// The number of this vertex before the request, `None` for a new one.
    origin: Option<usize>,
    /// The entry of `vertex_edits` that made this vertex.
    entry: Option<usize>,
    at: [f64; 2],
    bulge: f64,
    width: [f64; 2],
}

struct Outline {
    verts: Vec<Vert>,
    closed: bool,
    /// The one width of all segments of an LWPOLYLINE, 0 when each segment has its own.
    constant: f64,
}

fn length(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// The width at each point of a chain that shares one taper from `start` to `stop` by length.
fn taper(points: &[[f64; 2]], [start, stop]: [f64; 2]) -> Vec<f64> {
    let total: f64 = points.windows(2).map(|p| length(p[0], p[1])).sum();
    let mut run = 0.0;
    let mut widths = vec![start];
    widths.extend(points.windows(2).map(|p| {
        run += length(p[0], p[1]);
        if total > 0.0 {
            start + (stop - start) * (run / total)
        } else {
            stop
        }
    }));
    if let Some(last) = widths.last_mut() {
        *last = stop;
    }
    widths
}

/// The entries and the vertex numbers that have a bulge edit, to judge inserts into arcs.
struct Arcs<'a> {
    edits: &'a [VertexEdit],
    bulged: BTreeSet<usize>,
}

/// Widths for the merged segment of a removed start and a removed end of an open polyline.
type Tails = [Option<[f64; 2]>; 2];

/// Divide the segment that starts at `from` and ends at `end` among the new vertices. The
/// parts are straight and keep the taper of the segment along its length.
fn split(from: &mut Vert, new: &mut [Vert], end: [f64; 2], arcs: &Arcs) -> Result<(), CadError> {
    if from.bulge != 0.0 {
        let all_new = new
            .iter()
            .all(|v| v.entry.and_then(|i| arcs.edits.get(i)?.bulge).is_some());
        if !from.origin.is_some_and(|i| arcs.bulged.contains(&i)) || !all_new {
            return Err(invalid("inserting a vertex into an arc segment needs the bulge of both parts: a bulge in the insert entry and one for the vertex before it"));
        }
    }
    let mut points: Vec<[f64; 2]> = std::iter::once(from.at)
        .chain(new.iter().map(|v| v.at))
        .collect();
    points.push(end);
    let widths = taper(&points, from.width);
    from.bulge = 0.0;
    from.width = [widths[0], widths[1]];
    for (v, w) in new.iter_mut().zip(widths.windows(2).skip(1)) {
        v.width = [w[0], w[1]];
    }
    Ok(())
}

/// New vertices before the start of an open polyline.
fn lead(new: &mut [Vert], first: &Vert, tail: Option<[f64; 2]>) {
    let points: Vec<[f64; 2]> = new.iter().map(|v| v.at).chain([first.at]).collect();
    let widths = taper(&points, tail.unwrap_or([first.width[0]; 2]));
    for (v, w) in new.iter_mut().zip(widths.windows(2)) {
        v.width = [w[0], w[1]];
    }
}

/// New vertices after the end of an open polyline.
fn trail(verts: &mut [Vert], new: &mut [Vert], tail: Option<[f64; 2]>) {
    let n = verts.len();
    let next_to = if n > 1 { verts[n - 2].width[1] } else { 0.0 };
    let [start, stop] = tail.unwrap_or([next_to; 2]);
    let Some(last) = verts.last_mut() else {
        return;
    };
    let points: Vec<[f64; 2]> = [last.at]
        .into_iter()
        .chain(new.iter().map(|v| v.at))
        .collect();
    let widths = taper(&points, [start, stop]);
    last.bulge = 0.0;
    last.width = [widths[0], widths[1]];
    for (i, v) in new.iter_mut().enumerate() {
        v.width = [widths[i + 1], widths.get(i + 2).copied().unwrap_or(stop)];
    }
}

impl Outline {
    fn segments(&self) -> usize {
        if self.closed {
            self.verts.len()
        } else {
            self.verts.len().saturating_sub(1)
        }
    }

    /// The sameness of places along this outline, judged at its size rather than its place.
    fn coincide(&self) -> Coincide {
        Coincide::spanning(self.verts.iter().map(|v| v.at))
    }

    /// Whether the last vertex is at the place of the first one.
    fn ends_meet(&self, same: Coincide) -> bool {
        match (self.verts.first(), self.verts.last()) {
            (Some(first), Some(last)) => same.at(first.at, last.at),
            _ => false,
        }
    }

    /// The ends of each segment of no length.
    fn zero_segments(&self, same: Coincide) -> Vec<(Vert, Vert)> {
        let n = self.verts.len();
        (0..self.segments())
            .map(|i| (self.verts[i], self.verts[(i + 1) % n]))
            .filter(|(a, b)| same.at(a.at, b.at))
            .collect()
    }

    /// The run each vertex is in: vertices joined by segments of no length share one, numbered
    /// by its first vertex.
    fn runs(&self, same: Coincide) -> Vec<usize> {
        let n = self.verts.len();
        let mut run: Vec<usize> = (0..n).collect();
        for i in 1..n {
            if same.at(self.verts[i - 1].at, self.verts[i].at) {
                run[i] = run[i - 1];
            }
        }
        if self.closed && n > 1 && same.at(self.verts[n - 1].at, self.verts[0].at) {
            let (last, first) = (run[n - 1], run[0]);
            run.iter_mut()
                .filter(|r| **r == last)
                .for_each(|r| *r = first);
        }
        run
    }

    /// Take vertices out. The segment before a removed run goes straight to the next vertex and
    /// keeps its own start width and the end width of the last removed segment.
    fn remove(&mut self, removed: &BTreeSet<usize>) -> Tails {
        let n = self.verts.len();
        let gone = |i: usize| removed.contains(&i);
        let old = self.verts.clone();
        let mut tails = [None; 2];
        if !self.closed && n > 1 {
            let kept = (0..n).find(|&i| !gone(i)).filter(|&k| k > 0);
            tails[0] = kept.map(|k| [old[0].width[0], old[k - 1].width[1]]);
            let kept = (0..n).rfind(|&i| !gone(i)).filter(|&j| j + 1 < n);
            tails[1] = kept.map(|j| [old[j].width[0], old[n - 2].width[1]]);
        }
        for (i, v) in self.verts.iter_mut().enumerate() {
            let next = (i + 1) % n;
            if gone(i) || !gone(next) || (!self.closed && next == 0) {
                continue;
            }
            let mut last = next;
            let more = |last: usize| {
                let after = (last + 1) % n;
                gone(after) && after != i && (self.closed || after != 0)
            };
            while more(last) {
                last = (last + 1) % n;
            }
            v.bulge = 0.0;
            // Removing the end of an open polyline drops the segment; nothing replaces it.
            if self.closed || last + 1 < n {
                v.width[1] = old[last].width[1];
            }
        }
        self.verts.retain(|v| v.origin.is_none_or(|i| !gone(i)));
        tails
    }

    /// Put each group of new vertices before the vertex that had its number, in one pass.
    fn insert(
        &mut self,
        groups: BTreeMap<usize, Vec<Vert>>,
        tails: Tails,
        arcs: &Arcs,
    ) -> Result<(), CadError> {
        if groups.is_empty() {
            return Ok(());
        }
        let mut old = std::mem::take(&mut self.verts);
        let len = old.len();
        if len == 0 {
            return Err(invalid("cannot replace every vertex of a polyline"));
        }
        // Several numbers can name one place once the vertices between them are removed.
        let mut places: BTreeMap<usize, Vec<Vert>> = BTreeMap::new();
        for (before, new) in groups {
            let at = old.partition_point(|v| v.origin.is_some_and(|i| i < before));
            places.entry(at).or_default().extend(new);
        }
        let points: Vec<[f64; 2]> = old.iter().map(|v| v.at).collect();
        let mut out = Vec::new();
        if let Some(mut new) = places.remove(&0) {
            if self.closed {
                split(&mut old[len - 1], &mut new, points[0], arcs)?;
            } else {
                lead(&mut new, &old[0], tails[0]);
            }
            out.append(&mut new);
        }
        let end = places.remove(&len);
        for (i, mut v) in old.into_iter().enumerate() {
            let mut new = places.remove(&(i + 1)).unwrap_or_default();
            if !new.is_empty() {
                split(&mut v, &mut new, points[i + 1], arcs)?;
            }
            out.push(v);
            out.append(&mut new);
        }
        if let Some(mut new) = end {
            if self.closed {
                let first = out[0].at;
                let last = out.len() - 1;
                split(&mut out[last], &mut new, first, arcs)?;
            } else {
                trail(&mut out, &mut new, tails[1]);
            }
            out.append(&mut new);
        }
        self.verts = out;
        Ok(())
    }

    /// Run the other way. The segment from new vertex k is old segment n-2-k backwards.
    fn reverse(&mut self) {
        let n = self.verts.len();
        let old = self.verts.clone();
        for (k, v) in self.verts.iter_mut().enumerate() {
            let point = old[n - 1 - k];
            let segment = old[(2 * n - 2 - k) % n];
            *v = Vert {
                bulge: if segment.bulge == 0.0 {
                    0.0
                } else {
                    -segment.bulge
                },
                width: [segment.width[1], segment.width[0]],
                ..point
            };
        }
    }
}

fn check_width(w: f64) -> Result<(), CadError> {
    if w.is_finite() && w >= 0.0 {
        Ok(())
    } else {
        Err(invalid("widths must be finite and not negative"))
    }
}

/// Check the entries and sort them into removals and insertions.
fn plan(edits: &[VertexEdit], count: usize) -> Result<Splice<Vert>, CadError> {
    let actions: Vec<Action> = edits
        .iter()
        .map(|e| Action {
            index: e.index,
            moved: e.moved.is_some(),
            insert: e.insert.is_some(),
            remove: e.remove,
            other: e.bulge.is_some() || e.width.is_some(),
        })
        .collect();
    check_actions(&actions, count)?;
    let mut splice = Splice {
        removed: BTreeSet::new(),
        inserts: Default::default(),
    };
    for (entry, e) in edits.iter().enumerate() {
        for point in [e.moved, e.insert].into_iter().flatten() {
            finite(&point)?;
        }
        finite(&[e.bulge.unwrap_or(0.0)])?;
        e.width.into_iter().flatten().try_for_each(check_width)?;
        if e.remove {
            splice.removed.insert(e.index);
        }
        if let Some(at) = e.insert {
            let new = Vert {
                origin: None,
                entry: Some(entry),
                at,
                bulge: 0.0,
                width: [0.0; 2],
            };
            splice
                .inserts
                .entry(e.index)
                .or_insert_with(Vec::new)
                .push(new);
        }
    }
    Ok(splice)
}

/// Where the vertex that each entry is about is, after removals and insertions.
fn targets(outline: &Outline, edits: &[VertexEdit]) -> Vec<Option<usize>> {
    let mut origins = BTreeMap::new();
    let mut entries = BTreeMap::new();
    for (at, v) in outline.verts.iter().enumerate() {
        if let Some(i) = v.origin {
            origins.insert(i, at);
        }
        if let Some(i) = v.entry {
            entries.insert(i, at);
        }
    }
    edits
        .iter()
        .enumerate()
        .map(|(entry, e)| match e.insert {
            Some(_) => entries.get(&entry).copied(),
            None => origins.get(&e.index).copied(),
        })
        .collect()
}

/// Give the new and the changed segments the bulges and widths of the request.
fn set_segments(outline: &mut Outline, edits: &[VertexEdit], places: &[Option<usize>]) {
    for (e, at) in edits.iter().zip(places) {
        let Some(at) = *at else {
            continue;
        };
        let v = &mut outline.verts[at];
        if let Some(bulge) = e.bulge {
            v.bulge = bulge;
        }
        if let Some(width) = e.width {
            v.width = width;
        }
    }
}

/// Whether the request gives a bulge or a width for the last vertex.
fn shapes_last(outline: &Outline, edits: &[VertexEdit], places: &[Option<usize>]) -> bool {
    let last = outline.verts.len().checked_sub(1);
    edits
        .iter()
        .zip(places)
        .any(|(e, &at)| (e.bulge.is_some() || e.width.is_some()) && at == last)
}

/// Move, remove, insert, then the bulges and widths.
fn edit_vertices(
    outline: &mut Outline,
    edits: &[VertexEdit],
) -> Result<Vec<Option<usize>>, CadError> {
    let count = outline.verts.len();
    let splice = plan(edits, count)?;
    let added: usize = splice.inserts.values().map(Vec::len).sum();
    if added > 0 && count - splice.removed.len() + added > MAX_VERTICES {
        return Err(invalid("too many vertices"));
    }
    for e in edits.iter().filter(|e| e.insert.is_none()) {
        if let Some(at) = e.moved {
            outline.verts[e.index].at = at;
        }
    }
    let arcs = Arcs {
        edits,
        bulged: edits
            .iter()
            .filter(|e| e.insert.is_none() && e.bulge.is_some())
            .map(|e| e.index)
            .collect(),
    };
    let tails = outline.remove(&splice.removed);
    outline.insert(splice.inserts, tails, &arcs)?;
    if edits.iter().any(|e| e.width.is_some()) {
        outline.constant = 0.0;
    }
    let places = targets(outline, edits);
    set_segments(outline, edits, &places);
    Ok(places)
}

/// Apply the request in this order: move, remove, insert, bulges and widths, close or open,
/// reverse.
fn transform(outline: &mut Outline, req: &Request) -> Result<Outcome, CadError> {
    let before: Vec<([f64; 2], f64)> = outline.verts.iter().map(|v| (v.at, v.bulge)).collect();
    let original = Outline {
        verts: outline.verts.clone(),
        closed: outline.closed,
        constant: outline.constant,
    };
    let was_closed = outline.closed;
    let mut outcome = Outcome::default();
    if let Some(width) = req.constant_width {
        check_width(width)?;
        outline.constant = width;
        outline.verts.iter_mut().for_each(|v| v.width = [width; 2]);
    }
    let places = edit_vertices(outline, &req.vertex_edits)?;
    outline.closed = req.closed.unwrap_or(outline.closed);
    // One judgement of places for the outline before and after the request.
    let same = original.coincide().finer(outline.coincide());
    let n = outline.verts.len();
    if outline.closed && !was_closed && n > 2 && outline.ends_meet(same) {
        if shapes_last(outline, &req.vertex_edits, &places) {
            return Err(invalid(
                "the last vertex repeats the first one and goes away on close, so it takes no bulge or width",
            ));
        }
        // The repeated point already is the closing point.
        outline.verts.pop();
        outcome.removed_closing_vertex = true;
    } else if !outline.closed && shapes_last(outline, &req.vertex_edits, &places) {
        return Err(invalid(
            "the last vertex of an open polyline starts no segment, so it takes no bulge or width",
        ));
    }
    if req.reverse {
        outline.reverse();
    }
    let n = outline.verts.len();
    let curved = outline.verts.iter().any(|v| v.bulge != 0.0);
    let structural = !splice_free(&req.vertex_edits) || outline.closed != was_closed;
    if structural && (n < 2 || (outline.closed && n < 3 && !curved)) {
        return Err(invalid(
            "too few vertices: an open polyline needs 2, a closed one 3 or an arc",
        ));
    }
    // Vertices that were one place before, joined by segments of no length, may stay so, even
    // with one of their copies taken out; the request makes no new segment of no length. A
    // count would let one taken out hide one made.
    let runs = original.runs(same);
    let kept = |v: &Vert| {
        v.origin
            .filter(|&i| original.verts.get(i).is_some_and(|o| o.at == v.at))
    };
    let made = outline
        .zero_segments(same)
        .iter()
        .any(|(a, b)| match (kept(a), kept(b)) {
            (Some(i), Some(j)) => runs[i] != runs[j],
            _ => true,
        });
    if made {
        return Err(invalid("the edit would make a segment of zero length"));
    }
    let after: Vec<([f64; 2], f64)> = outline.verts.iter().map(|v| (v.at, v.bulge)).collect();
    outcome.reshaped = req.reverse || outline.closed != was_closed || before != after;
    Ok(outcome)
}

/// Whether no vertex is added or removed.
fn splice_free(edits: &[VertexEdit]) -> bool {
    edits.iter().all(|e| !e.remove && e.insert.is_none())
}

fn light(p: &mut LwPolyline, req: &Request) -> Result<Outcome, CadError> {
    let constant = p.constant_width;
    let verts = p
        .vertices
        .iter()
        .enumerate()
        .map(|(i, v)| Vert {
            origin: Some(i),
            entry: None,
            at: [v.location.x, v.location.y],
            bulge: v.bulge,
            width: if constant > 0.0 {
                [constant; 2]
            } else {
                [v.start_width, v.end_width]
            },
        })
        .collect();
    let mut outline = Outline {
        verts,
        closed: p.is_closed,
        constant,
    };
    let outcome = transform(&mut outline, req)?;
    let old = std::mem::take(&mut p.vertices);
    p.vertices = outline
        .verts
        .iter()
        .map(|v| {
            let mut vertex = v
                .origin
                .and_then(|i| old.get(i).cloned())
                .unwrap_or_else(|| LwVertex::new(Vector2::new(0.0, 0.0)));
            vertex.location = Vector2::new(v.at[0], v.at[1]);
            vertex.bulge = v.bulge;
            let width = if outline.constant > 0.0 {
                [0.0; 2]
            } else {
                v.width
            };
            [vertex.start_width, vertex.end_width] = width;
            vertex
        })
        .collect();
    p.is_closed = outline.closed;
    p.constant_width = outline.constant;
    p.plinegen = req.plinegen.unwrap_or(p.plinegen);
    Ok(outcome)
}

fn check_2d(p: &Polyline2D, req: &Request) -> Result<(), CadError> {
    let bits = p.flags.bits();
    if bits & NOT_2D != 0 {
        return Err(invalid("3D polylines and meshes cannot be edited"));
    }
    let smoothed = bits & SMOOTHED != 0 || p.vertices.iter().any(|v| v.flags.bits() != 0);
    let geometry = req.closed.is_some() || req.reverse || !req.vertex_edits.is_empty();
    if smoothed && geometry {
        return Err(invalid(
            "a curve-fit or spline-fit polyline cannot change its vertices, closure or direction",
        ));
    }
    Ok(())
}

/// A new handle for a vertex. The writers look for free handles from the handle seed on and do
/// not look at vertices, so the seed has to pass this one.
fn vertex_handle(doc: &mut CadDocument) -> Handle {
    let handle = doc.allocate_handle();
    doc.header.handle_seed = doc.header.handle_seed.max(handle.value().saturating_add(1));
    handle
}

fn heavy(doc: &mut CadDocument, p: &mut Polyline2D, req: &Request) -> Result<Outcome, CadError> {
    check_2d(p, req)?;
    // Vertices without any width of their own are drawn with the default widths of the
    // polyline, as a DWG stores them. The edit works on the widths that are drawn.
    let defaults = [p.start_width, p.end_width];
    let inherits = p
        .vertices
        .iter()
        .all(|v| [v.start_width, v.end_width] == [0.0; 2]);
    let verts = p
        .vertices
        .iter()
        .enumerate()
        .map(|(i, v)| Vert {
            origin: Some(i),
            entry: None,
            at: [v.location.x, v.location.y],
            bulge: v.bulge,
            width: if inherits {
                defaults
            } else {
                [v.start_width, v.end_width]
            },
        })
        .collect();
    let mut outline = Outline {
        verts,
        closed: p.is_closed(),
        constant: 0.0,
    };
    let outcome = transform(&mut outline, req)?;
    let old = std::mem::take(&mut p.vertices);
    // A vertex of a drawing that was read has a handle of its own; so does each new one.
    let owns_handles = old.iter().all(|v| !v.handle.is_null());
    let z = old.first().map_or(0.0, |v| v.location.z);
    p.vertices = outline
        .verts
        .iter()
        .map(|v| {
            let mut vertex = v
                .origin
                .and_then(|i| old.get(i).cloned())
                .unwrap_or_else(|| {
                    let mut new = Vertex2D::new(acadrust::Vector3::new(0.0, 0.0, z));
                    new.handle = if owns_handles {
                        vertex_handle(doc)
                    } else {
                        Handle::NULL
                    };
                    new
                });
            vertex.location.x = v.at[0];
            vertex.location.y = v.at[1];
            vertex.bulge = v.bulge;
            [vertex.start_width, vertex.end_width] = v.width;
            vertex
        })
        .collect();
    p.flags.set_closed(outline.closed);
    // Each vertex now states the width it is drawn with, so no default is left to take. A file
    // is read with none once a vertex has a width, and writing back checks that.
    [p.start_width, p.end_width] = [0.0; 2];
    if let Some(on) = req.plinegen {
        let bits = p.flags.bits() & !PLINEGEN | if on { PLINEGEN } else { 0 };
        p.flags = acadrust::entities::PolylineFlags::from_bits(bits);
    }
    Ok(outcome)
}

pub(super) fn apply(
    doc: &mut CadDocument,
    e: &mut EntityType,
    req: &Request,
) -> Result<Outcome, CadError> {
    match e {
        EntityType::LwPolyline(p) => light(p, req),
        EntityType::Polyline2D(p) => heavy(doc, p, req),
        _ => Err(invalid("expected a 2D polyline")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_entries_on_a_large_polyline_take_one_pass() {
        const COUNT: usize = 100_000;
        let mut outline = Outline {
            verts: (0..COUNT - 10_000)
                .map(|i| Vert {
                    origin: Some(i),
                    entry: None,
                    at: [i as f64, 0.0],
                    bulge: 0.0,
                    width: [0.0; 2],
                })
                .collect(),
            closed: false,
            constant: 0.0,
        };
        let edits: Vec<serde_json::Value> = (0..10_000)
            .flat_map(|i| {
                [
                    serde_json::json!({"index": 8 * i, "move": [8 * i, 1], "width": [1, 1]}),
                    serde_json::json!({"index": 8 * i + 3, "remove": true}),
                    serde_json::json!({"index": 8 * i + 5, "insert": [8 * i + 4, 1], "width": [2, 2]}),
                ]
            })
            .collect();
        let req: Request = serde_json::from_value(serde_json::json!(
            {"op": "set", "handle_hex": "1", "vertex_edits": edits}
        ))
        .unwrap();
        let started = std::time::Instant::now();
        transform(&mut outline, &req).unwrap();
        assert_eq!(outline.verts.len(), COUNT - 10_000);
        // A search per entry takes minutes here, one pass takes well under a second.
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }

    /// A curve at unit size, 1e8 units from the origin, and a million times smaller.
    const EXTREMES: [(f64, f64); 3] = [(1.0, 0.0), (1.0, 1e8), (1e-6, 0.0)];

    fn outline(points: &[[f64; 2]], closed: bool, (scale, offset): (f64, f64)) -> Outline {
        Outline {
            verts: points
                .iter()
                .enumerate()
                .map(|(i, &[x, y])| Vert {
                    origin: Some(i),
                    entry: None,
                    at: [x * scale + offset, y * scale + offset],
                    bulge: 0.0,
                    width: [0.0; 2],
                })
                .collect(),
            closed,
            constant: 0.0,
        }
    }

    fn set(fields: serde_json::Value) -> Request {
        let mut raw = serde_json::json!({"op": "set", "handle_hex": "1"});
        if let (Some(raw), Some(fields)) = (raw.as_object_mut(), fields.as_object()) {
            raw.extend(fields.clone());
        }
        serde_json::from_value(raw).unwrap()
    }

    #[track_caller]
    fn refused(outline: &mut Outline, req: &Request, why: &str) {
        match transform(outline, req) {
            Ok(_) => panic!("expected '{why}', the edit went through"),
            Err(e) => assert!(e.to_string().contains(why), "expected '{why}', got {e}"),
        }
    }

    #[test]
    fn a_vertex_moved_far_away_leaves_the_detail_of_the_rest_at_any_size_and_place() {
        for extreme in EXTREMES {
            let (scale, offset) = extreme;
            // A millionth of the size of the polyline: a real segment, far more than round-off.
            let gap = 1e-6 * 100.0;
            let far = [1e6 * scale + offset, 10.0 * scale + offset];
            // A short last segment stays a segment.
            let mut route = outline(
                &[
                    [10.0, 10.0],
                    [110.0, 10.0],
                    [110.0, 110.0],
                    [110.0 + gap, 110.0],
                ],
                false,
                extreme,
            );
            transform(
                &mut route,
                &set(serde_json::json!(
                    {"vertex_edits": [{"index": 0, "move": far}]}
                )),
            )
            .unwrap();
            assert_eq!(route.verts.len(), 4, "{extreme:?}");
            // A last vertex near the first but not on it stays on close.
            let mut square = outline(
                &[
                    [10.0, 10.0],
                    [110.0, 10.0],
                    [110.0, 110.0],
                    [10.0 + gap, 10.0],
                ],
                false,
                extreme,
            );
            let outcome = transform(
                &mut square,
                &set(serde_json::json!(
                    {"closed": true, "vertex_edits": [{"index": 1, "move": far}]}
                )),
            )
            .unwrap();
            assert!(!outcome.removed_closing_vertex, "{extreme:?}");
            assert_eq!(square.verts.len(), 4, "{extreme:?}");
            assert!(square.closed, "{extreme:?}");
            // Moved onto its neighbour up to round-off, it is still refused.
            let mut route = outline(
                &[[10.0, 10.0], [110.0, 10.0], [110.0, 110.0], [210.0, 110.0]],
                false,
                extreme,
            );
            let [x, y] = route.verts[1].at;
            let onto = [f64::from_bits(x.to_bits() + 3), y];
            refused(
                &mut route,
                &set(serde_json::json!({"vertex_edits": [
                    {"index": 2, "move": onto}, {"index": 3, "move": far}]})),
                "zero length",
            );
        }
    }

    #[test]
    fn a_segment_of_no_length_taken_out_does_not_hide_one_made() {
        for extreme in EXTREMES {
            let doubled = [
                [10.0, 10.0],
                [110.0, 10.0],
                [110.0, 10.0],
                [110.0, 110.0],
                [210.0, 110.0],
            ];
            let mut route = outline(&doubled, false, extreme);
            let onto = route.verts[3].at;
            refused(
                &mut route,
                &set(serde_json::json!({"vertex_edits": [
                    {"index": 2, "remove": true}, {"index": 4, "move": onto}]})),
                "zero length",
            );
            // The copy that was there may stay while another vertex moves.
            let mut route = outline(&doubled, false, extreme);
            let to = route.verts[4].at.map(|v| v + extreme.0);
            transform(
                &mut route,
                &set(serde_json::json!(
                    {"vertex_edits": [{"index": 4, "move": to}]}
                )),
            )
            .unwrap();
            assert_eq!(route.verts.len(), 5, "{extreme:?}");
        }
    }

    #[test]
    fn copies_of_one_place_may_lose_one_but_places_apart_may_not_meet() {
        for extreme in EXTREMES {
            // Three copies of one place: taking the middle one out leaves two that were there.
            let tripled = [
                [10.0, 10.0],
                [110.0, 10.0],
                [110.0, 10.0],
                [110.0, 10.0],
                [110.0, 110.0],
            ];
            let mut route = outline(&tripled, false, extreme);
            transform(
                &mut route,
                &set(serde_json::json!(
                    {"vertex_edits": [{"index": 2, "remove": true}]}
                )),
            )
            .unwrap();
            assert_eq!(route.verts.len(), 4, "{extreme:?}");
            // A path back to its start: taking out the vertex between makes a new one.
            let back = [[10.0, 10.0], [110.0, 10.0], [10.0, 10.0], [10.0, 110.0]];
            let mut route = outline(&back, false, extreme);
            refused(
                &mut route,
                &set(serde_json::json!({"vertex_edits": [{"index": 1, "remove": true}]})),
                "zero length",
            );
        }
    }
}
