//! Area of planar REGION entities, and the reason reported when it cannot be computed.
use super::*;
use crate::explode::{Expansion, RegionEdge, RegionFace};
use crate::transform::ProjectedArc;
use std::borrow::Cow;

const REGION_AREA_OMITTED: &str = "acis_region_geometry_omitted";
const REGION_NOT_DRAWN: &str = "acis_region_not_drawn";

fn omission_reason(count: usize) -> Option<String> {
    (count > 0).then(|| format!("{REGION_AREA_OMITTED}({count})"))
}

/// Placed REGION instances whose area could not be computed.
#[derive(Clone, Copy, Debug, Default)]
pub struct OmittedRegions {
    total: usize,
    /// Those without any drawn geometry, so no selection can rule them out.
    not_drawn: usize,
}

impl OmittedRegions {
    pub(super) fn count(errors: &mut BTreeMap<&'static str, usize>, drawn: bool) {
        *errors.entry(REGION_AREA_OMITTED).or_default() += 1;
        if !drawn {
            *errors.entry(REGION_NOT_DRAWN).or_default() += 1;
        }
    }

    /// Separate them from the reasons that only shorten wire lengths.
    pub(super) fn split_off(mut errors: BTreeMap<&'static str, usize>) -> (Self, Vec<String>) {
        let mut take = |reason| errors.remove(reason).unwrap_or_default();
        let omitted = Self { total: take(REGION_AREA_OMITTED), not_drawn: take(REGION_NOT_DRAWN) };
        (omitted, errors.into_iter().map(|(reason, count)| format!("{reason}({count})")).collect())
    }

    /// The reason for a request on the whole scene.
    pub(super) fn reason(self) -> Option<String> {
        omission_reason(self.total)
    }
}

/// One box per REGION instance with a missing area among the selected `rows`. An instance that
/// drew nothing could be anywhere, so its box is the whole plane.
pub(super) fn omitted_boxes(scene: &NormalizedScene, rows: &[usize]) -> Vec<[f64; 4]> {
    let mut boxes = BTreeMap::new();
    for ent in rows.iter().map(|&row| &scene.entities[row]) {
        boxes.entry((ent.source_document_id, ent.handle, &ent.insert_handle_path, &ent.space))
            .and_modify(|b| *b = union_box(*b, ent.bbox))
            .or_insert(ent.bbox);
    }
    let anywhere = [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY];
    boxes.into_values()
        .chain(std::iter::repeat_n(anywhere, scene.omitted_regions.not_drawn))
        .collect()
}

/// The reason for a selection with these [`omitted_boxes`].
pub(super) fn selection_reason(omitted: &[[f64; 4]]) -> Option<String> {
    omission_reason(omitted.len())
}

/// The reason for the part of them that `clip` shows. A missing curve may enclose any point of
/// its box, so a window inside the box counts as well.
pub(super) fn clipped_reason(
    omitted: &[[f64; 4]],
    clip: &[Vec<Vec<[f64; 2]>>],
    [dx, dy]: [f64; 2],
) -> Option<String> {
    use geo::Intersects;
    let ring = |points: &Vec<[f64; 2]>| -> geo::LineString<f64> {
        points.iter().map(|&[x, y]| [x + dx, y + dy]).collect()
    };
    let windows: Vec<_> = clip.iter().filter_map(|shape| {
        let window = geo::Polygon::new(ring(shape.first()?), shape[1..].iter().map(ring).collect());
        Some((bbox_from_points(shape.first()?)?, window))
    }).collect();
    omission_reason(omitted.iter().filter(|&&[x0, y0, x1, y1]| windows.iter().any(|(b, window)| {
        // An unbounded box is compared within the bounds of the window.
        let (lo, hi) = ([x0.max(b[0] + dx), y0.max(b[1] + dy)], [x1.min(b[2] + dx), y1.min(b[3] + dy)]);
        lo[0] <= hi[0] && lo[1] <= hi[1] && geo::Rect::new(lo, hi).intersects(window)
    })).count())
}

/// Which side of a planar face a ring bounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RingSide {
    /// Not a REGION boundary.
    #[default]
    Neutral,
    Outer,
    Hole,
}

/// What a row knows about each of its rings besides the shape.
#[derive(Clone, Copy, Debug, Default)]
pub struct RingTraits {
    pub side: RingSide,
    /// Chords stand in for some of its curves.
    pub sampled: bool,
}

/// The REGION faces that a ring bounds, by scene row.
#[derive(Clone, Debug, Default)]
pub struct RingFaces {
    outer: Vec<usize>,
    hole: Vec<usize>,
    pub(super) sampled: bool,
}

impl RingFaces {
    fn new(RingTraits { side, sampled }: RingTraits, face: usize) -> Self {
        let on = |wanted| if side == wanted { vec![face] } else { Vec::new() };
        Self { outer: on(RingSide::Outer), hole: on(RingSide::Hole), sampled }
    }

    fn any(&self) -> bool {
        !self.outer.is_empty() || !self.hole.is_empty()
    }

    /// One face ends here and another one begins: inside their union, not part of its boundary.
    fn interior(&self) -> bool {
        !self.outer.is_empty() && !self.hole.is_empty()
    }

    /// Whether one ring bounds a face from the outside and the other one from the inside.
    pub(super) fn opposes(&self, other: &Self) -> bool {
        !self.outer.is_empty() && !other.hole.is_empty()
            || !self.hole.is_empty() && !other.outer.is_empty()
    }

    /// Take over the faces of a coincident ring.
    pub(super) fn merge(&mut self, other: &Self) {
        self.outer.extend(&other.outer);
        self.hole.extend(&other.hole);
        self.sampled |= other.sampled;
    }

    /// The faces of a hole that a ring touching itself encloses.
    pub(super) fn of_hole(self) -> Self {
        Self { outer: self.hole, hole: self.outer, ..self }
    }
}

/// Merge every ring into a REGION ring that takes the same course. Each body has a placement of
/// its own, so a boundary shared by two of them is equal only up to round-off. Neither ring then
/// contains the other, they would count as neighbours and swap the parity of all they enclose.
pub(super) fn merge_shared_rings(
    nodes: &mut Vec<ContourNode>,
    eps_len: f64,
    mut duplicate: impl FnMut(&ContourNode, &ContourNode),
) {
    let bounds_face = |node: &ContourNode| node.faces.any();
    let (faces, others): (Vec<_>, Vec<_>) = (0..nodes.len()).partition(|&i| bounds_face(&nodes[i]));
    if faces.is_empty() || nodes.len() < 2 {
        return;
    }
    let corner = |node: &ContourNode| [node.bbox[0], node.bbox[1]];
    let tree = RTree::bulk_load(
        faces.iter().map(|&i| GeomWithData::new(corner(&nodes[i]), i)).collect());
    let mut merged = vec![false; nodes.len()];
    for i in faces.into_iter().chain(others) {
        let node = &nodes[i];
        let (eps, _) = ring_tolerances(node.bbox, eps_len);
        let [x, y] = corner(node);
        let near = AABB::from_corners([x - eps, y - eps], [x + eps, y + eps]);
        let first = tree.locate_in_envelope(near).map(|hit| hit.data)
            .filter(|&j| !merged[j] && (j < i || !bounds_face(node)))
            .filter(|&j| node.same_course(&nodes[j], eps)).min();
        if let Some(j) = first {
            duplicate(node, &nodes[j]);
            merged[i] = true;
            let faces = std::mem::take(&mut nodes[i].faces);
            nodes[j].faces.merge(&faces);
        }
    }
    let mut merged = merged.into_iter();
    nodes.retain(|_| merged.next() == Some(false));
}

/// Take out the rings inside the union of faces and report whether nesting the others by parity
/// is sound. It is not when a face covers part of a hole of another one: the solver subtracts the
/// union of the hole and the covering ring, although that part of the hole is filled.
pub(super) fn settle_faces(
    nodes: &mut Vec<ContourNode>,
    eps_len: f64,
    budget: Option<&overlay_budget::LoopWorkBudget>,
    mut inside: impl FnMut(&ContourNode),
) -> bool {
    let sound = !covers_a_hole(nodes, eps_len, budget);
    nodes.retain(|node| {
        if node.faces.interior() {
            inside(node);
        }
        !node.faces.interior()
    });
    sound
}

/// Whether some face covers part of a hole of another one, or this could not be ruled out.
fn covers_a_hole(
    nodes: &[ContourNode],
    eps_len: f64,
    budget: Option<&overlay_budget::LoopWorkBudget>,
) -> bool {
    let mut outer_rings: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for (i, node) in nodes.iter().enumerate() {
        for &face in &node.faces.outer {
            outer_rings.entry(face).or_default().push(i);
        }
    }
    if outer_rings.len() < 2 || nodes.iter().all(|node| node.faces.hole.is_empty()) {
        return false;
    }
    let tree = RTree::bulk_load(nodes.iter().enumerate()
        .filter(|(_, node)| !node.faces.outer.is_empty())
        .map(|(i, node)| {
            let [x0, y0, x1, y1] = node.bbox;
            GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i)
        }).collect());
    let mut overlay = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
    let mut known = FxHashMap::default();
    // Nesting as the solver sees it.
    let mut contains = |outer: usize, inner: usize| {
        *known.entry((outer, inner)).or_insert_with(|| {
            nodes[outer].area > nodes[inner].area
                && bbox_contained_in(nodes[inner].bbox, nodes[outer].bbox, eps_len)
                && strictly_contains(&nodes[outer], &nodes[inner], eps_len, None, &mut overlay) == Some(true)
        })
    };
    let mut joint = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
    nodes.iter().enumerate().filter(|(_, node)| !node.faces.hole.is_empty()).any(|(h, hole)| {
        let [x0, y0, x1, y1] = hole.bbox;
        let near = AABB::from_corners([x0, y0], [x1, y1]);
        let mut rings = tree.locate_in_envelope_intersecting(near).map(|hit| hit.data).filter(|&o| o != h);
        rings.any(|o| {
            if cad_kernel::request_ctx::request_cancelled()
                || budget.is_some_and(|b| !b.charge_work(8, "containment_nesting"))
            {
                return true;
            }
            let mut owners = hole.faces.hole.iter().flat_map(|face| outer_rings.get(face)).flatten().copied();
            let suspect = if nodes[o].faces.outer.iter().all(|face| hole.faces.hole.contains(face)) {
                // It has the same hole. That is one more ring around it if it lies in the other face.
                owners.any(|f| f != o && contains(f, o))
            } else {
                // A face around the whole owner of the hole nests like any other contour.
                !owners.all(|f| f != o && contains(o, f))
            };
            suspect && !contains(h, o) && overlap(hole, &nodes[o], eps_len, &mut joint)
        })
    })
}

/// Whether two rings have more area in common than their tolerance along the boundary accounts for.
fn overlap(
    hole: &ContourNode,
    other: &ContourNode,
    eps_len: f64,
    overlay: &mut FloatOverlay<[f64; 2], i64>,
) -> bool {
    if !contour_nodes_may_overlap_interior(hole, other) {
        return false;
    }
    let sampling = OverlaySampling { uniform: overlay_steps(1.0), weighted: None, estimated: 0 };
    let mut points = MAX_OVERLAY_CONIC_POINTS;
    let mut ring = |node| materialize_contour_node_for_overlay(node, sampling, &mut points);
    let (Some((a, _)), Some((b, _))) = (ring(hole), ring(other)) else {
        return true;
    };
    overlay.reinit_with_subj_and_clip(a.as_ref(), b.as_ref());
    let common = shapes_net_area_local(&overlay.overlay(OverlayRule::Intersect, FillRule::EvenOdd));
    let (eps, _) = ring_tolerances(hole.bbox, eps_len);
    common > (eps * polyline_perimeter(&a, true)).min(CONTAINMENT_ALLOWANCE * hole.area)
}

/// Traits of the rings that clipping a row leaves over, in the order of `shapes`.
pub(super) fn clipped_traits(ent: &SceneEntity, shapes: &[Vec<Vec<[f64; 2]>>]) -> Box<[RingTraits]> {
    let Some(paths) = ent.hatch_paths.as_deref().filter(|paths| !paths.traits.is_empty()) else {
        return Box::default();
    };
    let sampled = paths.traits.iter().any(|ring| ring.sampled)
        || ent.curve_segments.iter().any(|segs| segs.iter().any(|seg| !matches!(seg, PolyCurveSeg::Line(..))));
    let sides = |depth| if depth == 0 { RingSide::Outer } else { RingSide::Hole };
    shapes.iter()
        .flat_map(|shape| (0..shape.len()).map(move |depth| RingTraits { side: sides(depth), sampled }))
        .collect()
}

struct Ring {
    area: f64,
    segs: Vec<PolyCurveSeg>,
    sampled: bool,
}

/// One ring in scene coordinates. Conics stay exact, B-splines become chords.
fn trace_ring(items: &[EntityType], ring: &[RegionEdge], world: &Mat4) -> Option<Ring> {
    let xy = |p: acadrust::Vector3| {
        let p = world.transform_point(p);
        [p.x, p.y]
    };
    let mut segs = Vec::with_capacity(ring.len());
    let mut sampled = false;
    for edge in ring {
        match items.get(edge.item)? {
            EntityType::Line(line) => {
                let (a, b) = (xy(line.start), xy(line.end));
                segs.push(if edge.reversed { PolyCurveSeg::Line(b, a) } else { PolyCurveSeg::Line(a, b) });
            }
            EntityType::Ellipse(el) => {
                let mut arc = world.project_ellipse(el)?;
                if edge.reversed {
                    arc.v = (-arc.v.0, -arc.v.1);
                    arc.start = -(arc.start + arc.sweep);
                }
                if shallow::use_chord(arc.sweep) {
                    let ends = [arc.point(arc.start).into(), arc.point(arc.start + arc.sweep).into()];
                    segs.push(PolyCurveSeg::Shallow(arc, ends));
                } else {
                    segs.push(PolyCurveSeg::Arc(arc));
                }
            }
            EntityType::Spline(sp) => {
                // Reverse the points, not the curve: both walks then share the very same chords.
                let trace = crate::curves::trace_spline(sp, |p| world.transform_point(p)).ok()?;
                let mut points: Vec<_> =
                    trace.parts.iter().flat_map(|part| &part.points).map(|p| [p.x, p.y]).collect();
                if edge.reversed {
                    points.reverse();
                }
                segs.extend(points.windows(2).map(|w| PolyCurveSeg::Line(w[0], w[1])));
                sampled = true;
            }
            _ => return None,
        }
    }
    // Loop topology says the ring closes; the decoded curves must agree.
    let [x0, y0, x1, y1] = poly_curve_bbox(&segs)?;
    let tolerance = local_length_tolerance((x1 - x0).hypot(y1 - y0));
    let next = segs.iter().cycle().skip(1);
    segs.iter().zip(next).all(|(seg, next)| {
        let (end, start) = (seg_ends(seg)[1], seg_ends(next)[0]);
        (end[0] - start[0]).hypot(end[1] - start[1]) <= tolerance
    }).then(|| Ring { area: ring_area(&segs), segs, sampled })
}

pub(super) fn seg_ends(seg: &PolyCurveSeg) -> [[f64; 2]; 2] {
    match *seg {
        PolyCurveSeg::Line(a, b) => [a, b],
        PolyCurveSeg::Shallow(_, ends) => ends,
        PolyCurveSeg::Arc(arc) => {
            [arc.point(arc.start).into(), arc.point(arc.start + arc.sweep).into()]
        }
    }
}

/// Enclosed area: the polygon through the segment starts plus each arc's circular segment.
fn ring_area(segs: &[PolyCurveSeg]) -> f64 {
    let bulges: f64 = segs.iter().map(|seg| match seg {
        PolyCurveSeg::Line(..) => 0.0,
        PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => shallow::segment_area(a.det(), a.sweep),
    }).sum();
    (signed_walk_area(segs.iter().map(|seg| seg_ends(seg)[0])) + bulges).abs()
}

pub(super) fn ring_length(segs: &[PolyCurveSeg]) -> f64 {
    segs.iter().map(|seg| match seg {
        PolyCurveSeg::Line(a, b) => (b[0] - a[0]).hypot(b[1] - a[1]),
        PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => {
            ArcMetric::xy(a.u, a.v).length(a.start, a.sweep)
        }
    }).sum()
}

fn ring_points(segs: &[PolyCurveSeg]) -> Vec<[f64; 2]> {
    let mut points = Vec::with_capacity(segs.len());
    for seg in segs {
        match seg {
            PolyCurveSeg::Line(a, _) => points.push(*a),
            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => {
                points.extend(a.samples(open_poly_steps(seg), false).map(|(x, y)| [x, y]));
            }
        }
    }
    points
}

fn face_row(items: &[EntityType], face: &RegionFace, world: &Mat4) -> Option<SceneEntity> {
    let mut rings = face.rings.iter()
        .map(|ring| trace_ring(items, ring, world)).collect::<Option<Vec<_>>>()?;
    // ACIS does not say which loop is the outer one.
    rings.sort_by(|a, b| b.area.total_cmp(&a.area));
    let (outer, holes) = rings.split_first()?;
    let bbox = poly_curve_bbox(&outer.segs)?;
    let floor = face_area_floor(bbox);
    let area = outer.area - holes.iter().map(|hole| hole.area).sum::<f64>();
    if area < -floor {
        return None;
    }
    let points = rings.iter().map(|ring| ring_points(&ring.segs)).collect();
    let (points, mut paths) = pack_hatch(points, acadrust::entities::HatchStyleType::Normal);
    let sides = std::iter::once(RingSide::Outer).chain(std::iter::repeat(RingSide::Hole));
    paths.traits = rings.iter().zip(sides)
        .map(|(ring, side)| RingTraits { side, sampled: ring.sampled }).collect();
    let segs: Vec<_> = rings.into_iter().flat_map(|ring| ring.segs).collect();
    Some(SceneEntity {
        bbox,
        points,
        hatch_paths: Some(paths),
        length: ring_length(&segs),
        area: if area > floor { area } else { 0.0 },
        closed: true,
        curve_segments: Some(Box::new(segs)),
        ..Default::default()
    })
}

fn face_area_floor(bbox: [f64; 4]) -> f64 {
    local_length_tolerance((bbox[2] - bbox[0]).hypot(bbox[3] - bbox[1])).powi(2)
}

/// Whether the even-odd solver finds the area of the row in the row's own rings: one outer ring
/// around separate holes, none of which crosses itself or another one.
fn solver_agrees(row: &SceneEntity) -> bool {
    let mut inputs = Vec::new();
    push_contours(0, row, 1.0, &mut inputs);
    let mut overlay = FloatOverlay::new_empty(Default::default(), Default::default(), 64);
    let (mut buffer, mut shifted) = (RingBuffer::default(), Vec::new());
    let mut contours = Vec::with_capacity(inputs.len());
    for input in inputs {
        let Some(local) = input.prepare(&mut overlay, &mut buffer, &mut shifted) else {
            return false;
        };
        contours.extend(input.into_area_contours(local));
    }
    let mut stats = OverlayError::default();
    let (net, _, _, incomplete, _) = partitioned_area_indices(&contours, 0..contours.len(), None,
        &mut stats, &OverlayBudget::default(), #[cfg(any(test, feature = "test-probes"))] None);
    // Holes with overlapping boxes are united as polygons, within a known bound.
    !incomplete && (net - row.area).abs() <= face_area_floor(row.bbox) + stats.sampling_area()
}

/// Nesting does not depend on the placement, so each face is checked once, in its own plane.
fn rings_verified(region: &Expansion) -> bool {
    *region.rings_verified.get_or_init(|| !region.faces.is_empty() && region.faces.iter().all(|face| {
        let [u, v] = face.axes;
        let plane = Mat4([
            u.x, u.y, u.z, 0.0, //
            v.x, v.y, v.z, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ]);
        face_row(&region.items, face, &plane).is_some_and(|row| solver_agrees(&row))
    }))
}

/// Whether the plane of the face projects to a line, so that no boundary encloses anything.
fn edge_on(face: &RegionFace, world: &Mat4) -> bool {
    let [u, v] = face.axes.map(|axis| {
        let axis = world.transform_vector(axis);
        (axis.x, axis.y)
    });
    let finite = [u.0, u.1, v.0, v.1].into_iter().all(f64::is_finite);
    let arc = ProjectedArc { center: (0.0, 0.0), u, v, start: 0.0, sweep: 1.0 };
    finite && arc.crossing_frame().is_none()
}

/// One closed row per face with its net area, or `None` when the area cannot be computed.
/// An edge-on region encloses nothing: the empty list keeps its edges as plain wire rows.
pub(super) fn face_rows(region: &Expansion, world: &Mat4) -> Option<Vec<SceneEntity>> {
    let rows = rings_verified(region).then(|| {
        region.faces.iter().map(|face| face_row(&region.items, face, world)).collect::<Option<Vec<_>>>()
    }).flatten();
    match rows {
        Some(rows) if rows.iter().any(|row| row.area > 0.0) => Some(rows),
        None if region.faces.is_empty() || !region.faces.iter().all(|face| edge_on(face, world)) => None,
        _ => Some(Vec::new()),
    }
}

/// The solver nests rings by even-odd depth, so a hole is one more contour of the same row.
/// Rows of a scaled viewport keep paper coordinates while exact measures are in model units.
pub(super) fn push_contours<'a>(
    idx: usize,
    ent: &'a SceneEntity,
    space_scale: f64,
    out: &mut Vec<ClosedContourInput<'a>>,
) {
    let traits = ent.hatch_paths.iter().flat_map(|paths| paths.traits.iter().copied());
    let mut rest = ent.curve_segments.as_deref().map_or(&[][..], Vec::as_slice);
    for (ring, traits) in ent.hatch_rings().zip(traits) {
        let mut points = 0;
        let count = rest.iter().take_while(|seg| {
            let inside = points < ring.len();
            points += open_poly_steps(seg);
            inside
        }).count();
        let (segs, tail) = rest.split_at(count);
        rest = tail;
        let curved = traits.sampled || segs.iter().any(|seg| !matches!(seg, PolyCurveSeg::Line(..)));
        let curves = (curved && !segs.is_empty()).then_some(segs);
        // A whole circle or ellipse enters like the entity of that name.
        let conic = match segs {
            [PolyCurveSeg::Arc(arc)] if arc.full() => Some(*arc),
            _ => None,
        };
        out.push(ClosedContourInput {
            rows: vec![idx],
            pts: Cow::Borrowed(ring),
            layer: ent.layer.clone(),
            src: "region",
            exact_area: curves.map(|segs| ring_area(segs) / (space_scale * space_scale)),
            exact_perim: (!segs.is_empty()).then(|| ring_length(segs) / space_scale),
            exact_bbox: poly_curve_bbox(segs),
            arc: conic,
            curve_segments: curves.filter(|_| conic.is_none()),
            is_curved: curved,
            gap_bridged: false,
            faces: RingFaces::new(traits, idx),
        });
    }
}

/// Length of an unclipped REGION face, its scope and why there is no 3D length.
pub(super) fn source_length(ent: &SceneEntity) -> Option<(f64, &'static str, &'static str)> {
    let traits = &ent.hatch_paths.as_deref().filter(|_| ent.etype == "REGION")?.traits;
    let scope = if traits.iter().any(|ring| ring.sampled) {
        "sampled_source_rings_before_clipping"
    } else {
        "source_rings_before_clipping"
    };
    Some((ent.length, scope, "region_boundary_projection"))
}

/// Add a selected REGION row to the solver inputs. Only its faces enclose an area; wire rows of a
/// REGION without a known area are listed in `omitted`, those of an edge-on one are ignored.
pub(super) fn collect_row<'a>(
    scene: &'a NormalizedScene,
    idx: usize,
    bbox: Option<[f64; 4]>,
    by_space: &mut HashMap<String, AreaSpaceBucket<'a>>,
    omitted: &mut Vec<usize>,
) {
    let ent = &scene.entities[idx];
    if ent.area_omitted {
        omitted.push(idx);
        return;
    }
    let contained = |b: [f64; 4]| {
        let (ex, ey) = bbox_axis_eps(b);
        bbox_contained_in_axes(ent.bbox, b, ex, ey)
    };
    if ent.hatch_paths.is_some() && bbox.is_none_or(contained) {
        let bucket = by_space.entry(ent.space.clone()).or_default();
        push_contours(idx, ent, scene.space_scale(&ent.space), &mut bucket.closed_contours);
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::explode::region::fixture::{body, circle, polygon, rect, side, Curve, Side};
    use acadrust::entities::{Insert, LwPolyline, LwVertex, Region};
    use acadrust::tables::BlockRecord;
    use acadrust::types::{Vector2, Vector3};

    fn scene(doc: &CadDocument) -> NormalizedScene {
        build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap()
    }

    fn add_square(doc: &mut CadDocument, x0: f64, y0: f64, size: f64) {
        let mut square = LwPolyline::new();
        square.is_closed = true;
        square.vertices = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
            .map(|[x, y]| LwVertex::new(Vector2::new(x0 + size * x, y0 + size * y)))
            .to_vec();
        doc.add_entity(EntityType::LwPolyline(square)).unwrap();
    }

    fn add_block(doc: &mut CadDocument, name: &str, mut child: EntityType) {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        child.common_mut().owner_handle = block.handle;
        doc.block_records.add(block).unwrap();
        doc.add_entity(child).unwrap();
    }

    fn undecodable_region() -> EntityType {
        let mut sides = rect(0.0, 0.0, 4.0, 4.0);
        sides[1].curve = Curve::Unknown;
        EntityType::Region(Box::new(Region::from_sat(&body(&[vec![sides]]).to_sat_string())))
    }

    fn on_layer(doc: &mut CadDocument, mut ent: EntityType, name: &str, plottable: bool) -> Handle {
        let mut layer = acadrust::tables::Layer::new(name);
        layer.handle = doc.allocate_handle();
        layer.is_plottable = plottable;
        let handle = layer.handle;
        doc.layers.add(layer).unwrap();
        ent.common_mut().layer = name.into();
        doc.add_entity(ent).unwrap();
        handle
    }

    /// A 1:2 viewport on x = `left` .. `left + width`.
    fn add_viewport(doc: &mut CadDocument, left: f64, width: f64, frozen: Option<Handle>) {
        let mut vp = acadrust::entities::Viewport::new();
        (vp.id, vp.width, vp.height, vp.view_height) = (2, width / 2.0, 20.0, 40.0);
        vp.center = Vector3::new(50.0 + width / 4.0, 50.0, 0.0);
        vp.view_center = Vector3::new(left + width / 2.0, 5.0, 0.0);
        vp.frozen_layers.extend(frozen);
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
    }

    fn layout_measure(doc: &CadDocument) -> PaperSpaceMeasureBreakdown {
        let paper = build_normalized_scene_with_opts(doc, None, "Layout1", false, &[]).unwrap();
        let opts = PaperSpaceMeasureOpts {
            layers_filter: &[], bbox_filter: None, include_nonplot_layers: false,
            include_occluded: false, unit_arg: None, scale_arg: None, gap_tol: None,
        };
        paperspace_measure_with_opts(doc, "Layout1", &paper, &opts).unwrap().0
    }

    #[test]
    fn omitted_region_withholds_area_totals_and_names_the_reason() {
        let mut doc = CadDocument::new();
        add_square(&mut doc, 0.0, 0.0, 20.0);
        let exact = scene(&doc);
        let sum = compute_closed_loops_with_all_opts(&exact, &[], None, None, false, false);
        assert_eq!((sum.total_net_area, sum.area_certainty), (Some(400.0), AreaCertainty::Exact));
        assert!(exact.degraded_reasons().is_empty());

        // One region without ACIS data, and one that cannot be decoded inserted three times.
        doc.add_entity(EntityType::Region(Box::new(Region::new()))).unwrap();
        add_block(&mut doc, "PART", undecodable_region());
        for x in [100.0, 200.0, 300.0] {
            doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::new(x, 0.0, 0.0))))).unwrap();
        }
        let reason = "acis_region_geometry_omitted(4)".to_string();
        let omitted = scene(&doc);
        assert!(omitted.degraded_reasons().contains(&reason), "{:?}", omitted.degraded_reasons());
        // Requests without areas only learn that one entity has no outline.
        let other = ["acis_projection_incomplete(1)"];
        assert_eq!(omitted.quantity_degradations(), other);
        assert_eq!(omitted.placement_reasons(), other);
        // The three placed ones are outside the box; the one without geometry could be anywhere.
        for (bbox, count) in [(None, 4), (Some([-1.0, -1.0, 21.0, 21.0]), 1)] {
            let sum = compute_closed_loops_with_all_opts(&omitted, &[], bbox, None, false, false);
            assert_eq!(sum.total_net_area, None);
            assert_eq!(sum.total_gross_area_lower_bound, Some(400.0));
            assert_eq!(sum.area_certainty, AreaCertainty::Partial);
            assert_eq!(sum.degraded_reasons[0], format!("acis_region_geometry_omitted({count})"));
        }
    }

    /// Net area and reasons of a drawing with a 20 x 20 square far from its omitted region.
    fn selected(
        doc: &CadDocument, layers: &[&str], bbox: Option<[f64; 4]>, hidden: bool,
    ) -> (Option<f64>, Vec<String>) {
        let layers: Vec<String> = layers.iter().map(|&l| l.into()).collect();
        let scene = scene(doc);
        let sum = compute_closed_loops_with_all_opts(&scene, &layers, bbox, None, hidden, hidden);
        assert_eq!(sum.degraded_reasons.is_empty(), sum.area_certainty == AreaCertainty::Exact);
        (sum.total_net_area, sum.degraded_reasons.clone())
    }

    #[test]
    fn only_omitted_regions_in_the_selection_withhold_totals() {
        let exact = (Some(400.0), Vec::new());
        let withheld = (None, vec!["acis_region_geometry_omitted(1)".to_string()]);
        let base = || {
            let mut doc = CadDocument::new();
            add_square(&mut doc, 100.0, 0.0, 20.0);
            doc
        };
        let mut doc = base();
        on_layer(&mut doc, undecodable_region(), "PART", true);
        for (layers, bbox, expected) in [
            (&[][..], None, &withheld),
            (&["0"], None, &exact),
            (&["0", "PART"], None, &withheld),
            (&[], Some([99.0, -1.0, 121.0, 21.0]), &exact),
            (&[], Some([3.0, -1.0, 121.0, 21.0]), &withheld),
        ] {
            assert_eq!(&selected(&doc, layers, bbox, false), expected, "{layers:?} {bbox:?}");
        }
        // A box selects boundaries inside it, which this one is not.
        assert_eq!(selected(&doc, &[], Some([1.0, 1.0, 2.0, 2.0]), false), (Some(0.0), Vec::new()));

        let mut doc = base();
        on_layer(&mut doc, undecodable_region(), "PART", false);
        assert_eq!(selected(&doc, &[], None, false), exact);
        assert_eq!(selected(&doc, &[], None, true), withheld);

        let mut doc = base();
        doc.add_entity(undecodable_region()).unwrap();
        let cover = [[-5.0, -5.0], [9.0, -5.0], [9.0, 9.0], [-5.0, 9.0]].map(|[x, y]| Vector2::new(x, y));
        doc.add_entity(EntityType::Wipeout(Box::new(acadrust::entities::Wipeout::polygonal(&cover, 0.0)))).unwrap();
        assert_eq!(selected(&doc, &[], None, false), exact);
        assert_eq!(selected(&doc, &[], None, true), withheld);

        for (corner, expected) in [(-0.5, &exact), (2.0, &withheld)] {
            let mut doc = base();
            add_block(&mut doc, "PART", undecodable_region());
            let part = Insert::new("PART", Vector3::new(0.0, 0.0, 0.0));
            let handle = doc.add_entity(EntityType::Insert(Box::new(part))).unwrap();
            let window = vec![Vector2::new(-1.0, -1.0), Vector2::new(corner, 20.0)];
            super::super::tests::add_xclip_to_insert(&mut doc, handle, window, false);
            assert_eq!(&selected(&doc, &[], None, false), expected, "clip corner {corner}");
        }
    }

    #[test]
    fn viewports_withhold_only_the_regions_they_show() {
        let reason = "acis_region_geometry_omitted(1)".to_string();
        // The window shows a square and, 100 before it, the region.
        let shown = |mut region: EntityType, left: f64, offset: f64, freeze: bool| {
            region.translate(Vector3::new(offset, 0.0, 0.0));
            let mut doc = CadDocument::new();
            add_square(&mut doc, left + 100.0, 0.0, 20.0);
            let layer = on_layer(&mut doc, region, "PART", true);
            add_viewport(&mut doc, left, 130.0, freeze.then_some(layer));
            let sheet = layout_measure(&doc);
            assert_eq!(sheet.model_visible_union.total_net_area, sheet.viewports[0].model.total_net_area);
            (sheet.viewports[0].model.total_net_area, sheet.viewports[0].degraded_reasons.clone())
        };
        let (exact, withheld) = ((Some(400.0), Vec::new()), (None, vec![reason]));
        for left in [0.0, 1000.0] {
            assert_eq!(shown(undecodable_region(), left, left, false), withheld);
            assert_eq!(shown(undecodable_region(), left, left, true), exact);
            assert_eq!(shown(undecodable_region(), left, left + 500.0, false), exact);
            // Without any geometry the region could be in the window.
            assert_eq!(shown(EntityType::Region(Box::new(Region::new())), left, 0.0, false), withheld);
        }
    }

    #[test]
    fn face_partition_refuses_a_scene_with_an_omitted_region() {
        use acadrust::entities::Line;
        let mut doc = CadDocument::new();
        for (x0, y0, x1, y1) in [(0.0, 0.0, 9.0, 0.0), (9.0, 0.0, 4.0, 7.0), (4.0, 7.0, 0.0, 0.0)] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0))).unwrap();
        }
        assert_eq!(mixed_faces::compare(&scene(&doc)).err(), None);
        doc.add_entity(EntityType::Region(Box::new(Region::new()))).unwrap();
        assert_eq!(mixed_faces::compare(&scene(&doc)).unwrap_err(), "partition_inputs");
    }

    fn region(faces: &[Vec<Vec<Side>>]) -> EntityType {
        EntityType::Region(Box::new(Region::from_sat(&body(faces).to_sat_string())))
    }

    fn insert_body(faces: &[Vec<Vec<Side>>], place: impl Fn(&mut acadrust::SatDocument)) -> CadDocument {
        let mut sat = body(faces);
        place(&mut sat);
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Region(Box::new(Region::from_sat(&sat.to_sat_string())))).unwrap();
        doc
    }

    /// Row area, solver net and row length of a drawing whose only geometry is one region.
    fn totals(doc: &CadDocument) -> (f64, f64, f64, AreaCertainty) {
        let scene = scene(doc);
        assert!(scene.degraded_reasons().is_empty(), "{:?}", scene.degraded_reasons());
        let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
        let area = scene.entities.iter().map(|e| e.area).sum();
        let length = scene.entities.iter().map(|e| e.length).sum();
        (area, sum.total_net_area.unwrap(), length, sum.area_certainty)
    }

    fn assert_exact(faces: &[Vec<Vec<Side>>], area: f64, length: f64) {
        let (row, net, len, certainty) = totals(&insert_body(faces, |_| ()));
        assert!((row - area).abs() <= 1e-9 * area, "row {row} != {area}");
        assert!((net - area).abs() <= 1e-6 * area, "net {net} != {area}");
        assert!((len - length).abs() <= 1e-9 * length, "length {len} != {length}");
        assert_eq!(certainty, AreaCertainty::Exact);
    }

    #[test]
    fn straight_and_conic_faces_report_their_exact_net_area() {
        use std::f64::consts::PI;
        let square = || rect(0.0, 0.0, 10.0, 10.0);
        let hole = || rect(2.0, 2.0, 5.0, 4.0);
        assert_exact(&[vec![square()]], 100.0, 40.0);
        // Loop order does not tell the outer ring from the hole.
        assert_exact(&[vec![square(), hole()]], 94.0, 50.0);
        assert_exact(&[vec![hole(), square()]], 94.0, 50.0);
        assert_exact(&[vec![square()], vec![rect(20.0, 0.0, 25.0, 5.0)]], 125.0, 60.0);
        let mut reversed = square();
        reversed[1].coedge_reversed = true;
        reversed[2].edge_reversed = true;
        assert_exact(&[vec![reversed]], 100.0, 40.0);
        assert_exact(&[vec![circle([5.0, 5.0], 3.0)]], 9.0 * PI, 6.0 * PI);
        assert_exact(&[vec![circle([0.0, 0.0], 5.0), circle([0.0, 0.0], 2.0)]], 21.0 * PI, 14.0 * PI);
        // A hole touching the outer ring in one vertex.
        let touching = polygon(&[[10.0, 0.0], [7.0, 7.0], [3.0, 3.0]]);
        let edges = 2.0 * 58f64.sqrt() + 32f64.sqrt();
        assert_exact(&[vec![square(), touching]], 80.0, 40.0 + edges);
    }

    #[test]
    fn arcs_keep_their_side_whatever_the_edge_and_coedge_senses() {
        use std::f64::consts::{FRAC_PI_2, PI};
        for (edge_reversed, coedge_reversed) in [(false, false), (true, false), (false, true), (true, true)] {
            for (sweep, area, arc) in [(PI, 4.5 * PI, 3.0 * PI), (-PI, 4.5 * PI, 3.0 * PI)] {
                let end = [3.0 * sweep.cos(), 0.0];
                let mut bow = side([3.0, 0.0], Curve::Arc([0.0, 0.0], 3.0, 0.0, sweep));
                (bow.edge_reversed, bow.coedge_reversed) = (edge_reversed, coedge_reversed);
                assert_exact(&[vec![vec![bow, side(end, Curve::Line)]]], area, arc + 6.0);
            }
            // The 270 degree pie differs from its complement, so a wrong side shows in the area.
            let mut bow = side([3.0, 0.0], Curve::Arc([0.0, 0.0], 3.0, 0.0, 3.0 * FRAC_PI_2));
            (bow.edge_reversed, bow.coedge_reversed) = (edge_reversed, coedge_reversed);
            let pie = vec![bow, side([0.0, -3.0], Curve::Line), side([0.0, 0.0], Curve::Line)];
            assert_exact(&[vec![pie]], 6.75 * PI, 4.5 * PI + 6.0);
        }
    }

    #[test]
    fn placement_projects_the_face_onto_the_plan() {
        let turn = |c: f64, s: f64| [[1.0, 0.0, 0.0], [0.0, c, s], [0.0, -s, c]];
        let square = || [vec![rect(0.0, 0.0, 10.0, 10.0)]];
        let identity = turn(1.0, 0.0);
        let moved = insert_body(&square(), |sat| sat.set_placement(identity, [5.0, 7.0, 0.0], 2.0));
        let row = &scene(&moved).entities[0];
        assert_eq!((row.sub_id.as_deref(), row.closed, row.area), (Some("face/0"), true, 400.0));
        assert_eq!(row.bbox, [5.0, 7.0, 25.0, 27.0]);
        let (s, c) = std::f64::consts::FRAC_PI_3.sin_cos();
        let tilted = insert_body(&square(), |sat| sat.set_placement(turn(c, s), [0.0; 3], 1.0));
        let (row, net, ..) = totals(&tilted);
        assert!((row - 50.0).abs() < 1e-9 && (net - 50.0).abs() < 1e-9);
        // Edge-on: no area, no degradation, and the edges stay visible as open wires.
        for faces in [square(), [vec![circle([0.0, 0.0], 3.0)]]] {
            let upright = insert_body(&faces, |sat| sat.set_placement(turn(0.0, 1.0), [0.0; 3], 1.0));
            let (row, net, _, certainty) = totals(&upright);
            assert_eq!((row, net, certainty), (0.0, 0.0, AreaCertainty::Exact));
            assert!(scene(&upright).entities.iter().all(|e| !e.closed || e.area == 0.0));
        }
    }

    #[test]
    fn sampled_spline_boundary_is_approximate() {
        // The quadratic from (10, 0) to (0, 0) through (5, 10) caps an area of 2/3 * 10 * 5.
        let cap = vec![side([10.0, 0.0], Curve::Spline([5.0, 10.0])), side([0.0, 0.0], Curve::Line)];
        let (row, net, _, certainty) = totals(&insert_body(&[vec![cap]], |_| ()));
        assert!((row - 100.0 / 3.0).abs() < 1e-3 * row, "{row}");
        assert!((row - net).abs() < 1e-9);
        assert_eq!(certainty, AreaCertainty::Approximate);
    }

    #[test]
    fn region_solver_input_dedups_nests_and_repeats_like_a_polyline() {
        let net = |doc: &CadDocument, layers: &[String], bbox| {
            compute_closed_loops_with_all_opts(&scene(doc), layers, bbox, None, false, false).total_net_area
        };
        // A coincident polyline is the same boundary; a surrounding one gets a hole.
        let mut doc = CadDocument::new();
        doc.add_entity(region(&[vec![rect(0.0, 0.0, 10.0, 10.0)]])).unwrap();
        add_square(&mut doc, 0.0, 0.0, 10.0);
        assert_eq!(net(&doc, &[], None), Some(100.0));
        add_square(&mut doc, -5.0, -5.0, 20.0);
        assert_eq!(net(&doc, &[], None), Some(300.0));
        // Stacked faces add nothing.
        let mut doc = CadDocument::new();
        doc.add_entity(region(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(0.0, 0.0, 10.0, 10.0)]])).unwrap();
        assert_eq!(net(&doc, &[], None), Some(100.0));
        // A box reaching only into the hole selects neither ring.
        let mut doc = CadDocument::new();
        doc.add_entity(region(&[vec![rect(0.0, 0.0, 10.0, 10.0), rect(2.0, 2.0, 5.0, 4.0)]])).unwrap();
        assert_eq!(net(&doc, &[], Some([1.0, 1.0, 6.0, 5.0])), Some(0.0));
        assert_eq!(net(&doc, &[], Some([-1.0, -1.0, 11.0, 11.0])), Some(94.0));
        assert_eq!(net(&doc, &["0".into()], None), Some(94.0));
        assert_eq!(net(&doc, &["OTHER".into()], None), Some(0.0));
        // Repeated and mirrored inserts each count once.
        let mut doc = CadDocument::new();
        add_block(&mut doc, "PLATE", region(&[vec![rect(0.0, 0.0, 10.0, 10.0), circle([5.0, 5.0], 2.0)]]));
        let mut array = Insert::new("PLATE", Vector3::new(0.0, 0.0, 0.0));
        (array.column_count, array.column_spacing) = (3, 20.0);
        array.set_x_scale(-1.0);
        doc.add_entity(EntityType::Insert(Box::new(array))).unwrap();
        let plate = 100.0 - 4.0 * std::f64::consts::PI;
        assert!((net(&doc, &[], None).unwrap() - 3.0 * plate).abs() < 1e-6 * plate);
    }

    /// Net and gross area and the closed loops of the whole drawing.
    fn solved(doc: &CadDocument) -> (f64, f64, Vec<ClosedLoopRow>, AreaCertainty) {
        let scene = scene(doc);
        let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
        assert_eq!(sum.by_layer_net_area.values().sum::<f64>(), sum.total_net_area.unwrap());
        (sum.total_net_area.unwrap(), sum.total_gross_area.unwrap(), sum.rows.clone(), sum.area_certainty)
    }

    #[test]
    fn a_ring_shared_by_a_hole_and_an_outer_ring_bounds_nothing() {
        let square = |a: f64, b: f64| rect(a, a, b, b);
        let frame = || vec![square(0.0, 20.0), square(4.0, 16.0)];
        let inner = || vec![square(4.0, 16.0), square(8.0, 12.0)];
        // 256 + 128, as two faces of one region, two regions and the other way round.
        let one = insert_body(&[frame(), inner()], |_| ());
        let two = |a: Vec<Vec<Side>>, b: Vec<Vec<Side>>| {
            let mut doc = CadDocument::new();
            doc.add_entity(region(&[a])).unwrap();
            doc.add_entity(region(&[b])).unwrap();
            doc
        };
        for mut doc in [one, two(frame(), inner()), two(inner(), frame())] {
            let (net, gross, rows, certainty) = solved(&doc);
            assert_eq!((net, gross, certainty), (384.0, 400.0, AreaCertainty::Exact));
            // The shared ring is drawn, so it is listed, once.
            assert_eq!(rows.iter().map(|r| r.area).collect::<Vec<_>>(), [400.0, 144.0, 16.0]);
            assert_eq!(compute_net_area_for_closed_loop_rows(&rows.iter().collect::<Vec<_>>()), Some(384.0));
            // The rows of a sheet are cut before they reach the solver.
            for (width, net) in [(40.0, 384.0), (18.0, 344.0), (10.0, 192.0)] {
                let mut sheet = doc.clone();
                add_viewport(&mut sheet, 0.0, width, None);
                let cut = build_normalized_scene_with_opts(&sheet, None, "Layout1", false, &[]).unwrap();
                let sum = compute_closed_loops_with_all_opts(&cut, &[], None, None, false, false);
                assert_eq!(sum.total_net_area, Some(net));
            }
            // A polyline on the shared ring changes nothing.
            add_square(&mut doc, 4.0, 4.0, 12.0);
            assert_eq!(solved(&doc).0, 384.0);
            // Neither does cutting the drawing with a viewport: 128 + 64 in the left half.
            for (width, net) in [(40.0, 384.0), (18.0, 344.0), (10.0, 192.0)] {
                let mut sheet = doc.clone();
                add_viewport(&mut sheet, 0.0, width, None);
                let seen = &layout_measure(&sheet).viewports[0].model;
                assert_eq!((seen.total_net_area, seen.area_certainty), (Some(net), AreaCertainty::Exact));
            }
            doc.add_entity(region(&[vec![square(8.0, 12.0)]])).unwrap();
            assert_eq!(solved(&doc).0, 400.0);
        }
        // On its own such a polyline is the hole of the frame.
        let mut doc = insert_body(&[frame()], |_| ());
        add_square(&mut doc, 4.0, 4.0, 12.0);
        assert_eq!(solved(&doc).0, 256.0);
        // A ring can reach its hole along a slit walked twice.
        let mut slit = rect(0.0, 0.0, 10.0, 10.0);
        slit.extend(polygon(&[[0.0, 5.0], [3.0, 5.0], [3.0, 7.0], [7.0, 7.0], [7.0, 3.0], [3.0, 3.0], [3.0, 5.0], [0.0, 5.0]]));
        assert_eq!(solved(&insert_body(&[vec![slit.clone()]], |_| ())).0, 84.0);
        assert_eq!(solved(&insert_body(&[vec![slit], vec![rect(3.0, 3.0, 7.0, 7.0)]], |_| ())).0, 100.0);
        // Each layer is solved by itself.
        let mut doc = CadDocument::new();
        on_layer(&mut doc, region(&[frame()]), "A", true);
        on_layer(&mut doc, region(&[inner()]), "B", true);
        let scene = scene(&doc);
        let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
        assert_eq!((sum.by_layer_net_area["a"], sum.by_layer_net_area["b"]), (256.0, 128.0));
        assert_eq!(sum.total_net_area, Some(384.0));
    }

    #[test]
    fn curved_shared_rings_cancel_like_straight_ones() {
        use std::f64::consts::PI;
        let ring = |r: f64| circle([0.0, 0.0], r);
        let arc = |r: f64, a: f64, b: f64| {
            side([r * a.cos(), r * a.sin()], Curve::Arc([0.0, 0.0], r, a, b))
        };
        // The same circle as one edge, as two edges, and walked the other way round.
        for shared in [ring(8.0), vec![arc(8.0, 0.0, PI), arc(8.0, PI, 2.0 * PI)], vec![arc(8.0, 2.0 * PI, 0.0)]] {
            let faces = [vec![ring(10.0), ring(8.0)], vec![shared, ring(4.0)]];
            assert_exact(&faces, 84.0 * PI, 60.0 * PI);
        }
        // A half disc and its complement in a square: lines and one arc, in opposite directions.
        let half = |back: bool| {
            let (a, b) = if back { (PI, 0.0) } else { (0.0, PI) };
            vec![arc(3.0, a, b), side([3.0 * b.cos(), 0.0], Curve::Line)]
        };
        assert_exact(&[vec![rect(-5.0, -5.0, 5.0, 5.0), half(false)], vec![half(true)]], 100.0, 52.0 + 6.0 * PI);
        // One spline walked in opposite directions gives the same chords.
        let cap = |back: bool| {
            let (a, b) = if back { (-2.0, 3.0) } else { (3.0, -2.0) };
            let mut bow = side([a, 0.0], Curve::Spline([1.0, 4.0]));
            bow.coedge_reversed = back;
            vec![bow, side([b, 0.0], Curve::Line)]
        };
        for back in [false, true] {
            let doc = insert_body(&[vec![rect(-5.0, -5.0, 5.0, 5.0), cap(false)], vec![cap(back)]], |_| ());
            let net = solved(&doc).0;
            assert!((net - 100.0).abs() < 1e-9, "{net}");
        }
    }

    /// A region with a placement of its own, its rings given in drawing coordinates.
    fn placed_region(rings: &[Vec<Side>], angle: f64, [tx, ty]: [f64; 2]) -> EntityType {
        let (sin, cos) = angle.sin_cos();
        let local = |[x, y]: [f64; 2]| {
            let (x, y) = (x - tx, y - ty);
            [x * cos + y * sin, y * cos - x * sin]
        };
        let rings = rings.iter().map(|ring| ring.iter().map(|&s| {
            let curve = match s.curve {
                Curve::Arc(center, r, a, b) => Curve::Arc(local(center), r, a - angle, b - angle),
                curve => curve,
            };
            Side { from: local(s.from), curve, ..s }
        }).collect()).collect();
        let mut sat = body(&[rings]);
        sat.set_placement([[cos, sin, 0.0], [-sin, cos, 0.0], [0.0, 0.0, 1.0]], [tx, ty, 0.0], 1.0);
        EntityType::Region(Box::new(Region::from_sat(&sat.to_sat_string())))
    }

    fn quad(s: f64) -> Vec<Side> {
        polygon(&[[-10.0, -9.0], [11.0, -10.0], [10.0, 12.0], [-12.0, 10.0]].map(|p| p.map(|v| s * v)))
    }

    fn arch(s: f64) -> Vec<Side> {
        let top = Curve::Arc([0.0, 10.0 * s], 10.0 * s, 0.0, std::f64::consts::PI);
        let corners = [[-10.0, -10.0], [10.0, -10.0], [10.0, 10.0], [-10.0, 10.0]];
        let mut sides = polygon(&corners.map(|p| p.map(|v| s * v)));
        sides[2].curve = top;
        sides
    }

    fn disc(s: f64) -> Vec<Side> {
        circle([0.0, 0.0], 10.0 * s)
    }

    /// Two quarter arcs that meet in corners.
    fn lens(s: f64) -> Vec<Side> {
        let arc = |x: f64, y: f64, a: f64| {
            let radius = 200.0_f64.sqrt() * s;
            side([x * s, 0.0], Curve::Arc([0.0, y * s], radius, a, a + std::f64::consts::FRAC_PI_2))
        };
        vec![arc(10.0, -10.0, std::f64::consts::FRAC_PI_4), arc(-10.0, 10.0, 1.25 * std::f64::consts::PI)]
    }

    /// The same ring with every edge cut in two.
    fn halved(ring: &[Side]) -> Vec<Side> {
        let next = ring.iter().cycle().skip(1);
        ring.iter().zip(next).flat_map(|(&s, next)| match s.curve {
            Curve::Arc([x, y], r, a, b) => {
                let mid = 0.5 * (a + b);
                let from = [x + r * mid.cos(), y + r * mid.sin()];
                [Side { curve: Curve::Arc([x, y], r, a, mid), ..s }, side(from, Curve::Arc([x, y], r, mid, b))]
            }
            curve => [s, side([0, 1].map(|i| 0.5 * (s.from[i] + next.from[i])), curve)],
        }).collect()
    }

    /// Two frames, the hole of the first one at `hole` and the second one from `outer` inwards.
    fn frames(ring: fn(f64) -> Vec<Side>, hole: Vec<Side>, outer: f64, turn: f64) -> CadDocument {
        let mut doc = CadDocument::new();
        for (k, rings) in [[ring(3.0), hole], [ring(outer), ring(1.0)]].iter().enumerate() {
            let (k, turn) = (k as f64, turn + 2.3 * k as f64);
            let offset = [7.3 - 12.1 * k, 3.7 * turn - 11.9 * k];
            doc.add_entity(placed_region(rings, turn, offset)).unwrap();
        }
        doc
    }

    const RING_AREAS: [(fn(f64) -> Vec<Side>, f64); 4] = [
        (quad, 441.5),
        (arch, 400.0 + 50.0 * std::f64::consts::PI),
        (disc, 100.0 * std::f64::consts::PI),
        (lens, 100.0 * std::f64::consts::PI - 200.0),
    ];

    #[test]
    fn a_ring_shared_by_two_bodies_bounds_nothing_despite_their_round_off() {
        // Near the origin round-off exceeds any tolerance taken from the coordinates.
        for (ring, unit) in RING_AREAS {
            for step in 0..8 {
                let hole = if step % 2 == 0 { ring(2.0) } else { halved(&ring(2.0)) };
                let mut doc = frames(ring, hole, 2.0, 0.37 * f64::from(step));
                let check = |doc: &CadDocument| {
                    let (net, gross, rows, _) = solved(doc);
                    assert!((net - 8.0 * unit).abs() < 1e-9 * net, "step {step}: {net} != 8 * {unit}");
                    assert!((gross - 9.0 * unit).abs() < 1e-9 * gross, "step {step}: {gross}");
                    // The shared ring is listed once, whichever body or polyline drew it.
                    let areas = rows.iter().map(|r| (r.area / unit).round()).collect::<Vec<_>>();
                    assert_eq!(areas, [9.0, 4.0, 1.0], "step {step}");
                };
                check(&doc);
                // Polylines on that ring change nothing, not even two that are equal bit by bit.
                if unit == 441.5 {
                    let mut line = LwPolyline::new();
                    line.is_closed = true;
                    line.vertices = quad(2.0).iter()
                        .map(|s| LwVertex::new(Vector2::new(s.from[0], s.from[1]))).collect();
                    for _ in 0..2 {
                        doc.add_entity(EntityType::LwPolyline(line.clone())).unwrap();
                        check(&doc);
                    }
                }
            }
        }
    }

    #[test]
    fn a_hole_and_a_smaller_face_inside_it_stay_two_rings() {
        for (ring, unit) in RING_AREAS {
            for inset in [2e-5, 1e-3, 1e-2] {
                let outer = 2.0 * (1.0 - inset);
                let (net, _, rows, _) = solved(&frames(ring, ring(2.0), outer, 0.4));
                let expected = (9.0 - 4.0 + outer * outer - 1.0) * unit;
                assert!((net - expected).abs() < 1e-9 * net, "{net} != {expected}");
                assert_eq!(rows.len(), 4);
            }
            // The two rings of a thin frame are no closer than the tolerance for its size.
            let (thin, mut doc) = (1.0 - 1e-4, CadDocument::new());
            for (rings, turn) in [([2.0, 1.0], 0.4), ([1.0, thin], 2.7)] {
                doc.add_entity(placed_region(&rings.map(ring), turn, [1.0, -2.0])).unwrap();
            }
            let expected = (4.0 - thin * thin) * unit;
            let net = solved(&doc).0;
            assert!((net - expected).abs() < 1e-9 * net, "{net} != {expected}");
        }
    }

    #[test]
    fn rings_that_agree_only_in_part_are_not_merged() {
        let net = |bodies: &[&[Vec<Side>]]| {
            let mut doc = CadDocument::new();
            for (k, rings) in bodies.iter().enumerate() {
                let k = k as f64;
                doc.add_entity(placed_region(rings, 0.4 + 2.3 * k, [3.1 - 5.3 * k, 1.7 * k])).unwrap();
            }
            solved(&doc).0
        };
        let frame = [rect(0.0, 0.0, 10.0, 10.0), rect(2.0, 2.0, 8.0, 8.0)];
        // Every corner and every middle of an edge of the hole is on the ring of the plug.
        let plug = [polygon(&[
            [2.0, 2.0], [3.0, 2.0], [3.0, 3.0], [4.0, 3.0], [4.0, 2.0], [8.0, 2.0], [8.0, 8.0], [2.0, 8.0],
        ])];
        for bodies in [[&frame[..], &plug[..]], [&plug, &frame]] {
            let net = net(&bodies);
            assert!((net - 99.0).abs() < 1e-9 * net, "{net}");
        }
        // Strips side by side that are narrower than the tolerance for their length.
        let strip = |y: f64| [rect(0.0, y, 1000.0, y + 5e-4)];
        let net = net(&[&strip(0.0), &strip(5e-4)]);
        assert!((net - 1.0).abs() < 1e-6, "{net}");
    }

    /// Separate regions with one face each.
    fn stack(faces: &[Vec<Vec<Side>>]) -> CadDocument {
        let mut doc = CadDocument::new();
        for face in faces {
            doc.add_entity(region(std::slice::from_ref(face))).unwrap();
        }
        doc
    }

    /// Their net area, the first reason and the loops.
    fn stacked(faces: &[Vec<Vec<Side>>]) -> (Option<f64>, Option<String>, Vec<ClosedLoopRow>) {
        let doc = stack(faces);
        let scene = scene(&doc);
        let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
        assert_eq!(sum.total_net_area.is_none(), sum.area_certainty == AreaCertainty::Partial);
        (sum.total_net_area, sum.degraded_reasons.first().cloned(), sum.rows.clone())
    }

    #[test]
    fn a_face_over_part_of_a_hole_withholds_the_total() {
        let square = |a: f64, b: f64| rect(a, a, b, b);
        let frame = vec![square(0.0, 100.0), square(30.0, 70.0)];
        let plug = |dx: f64| vec![rect(30.0 + dx, 30.0, 70.0 + dx, 70.0)];
        let plate = |x: f64| vec![rect(x, 0.0, x + 10.0, 10.0), circle([x + 5.0, 5.0], 2.0)];
        // The same curve, whole and as two edges with other chords.
        let sag = |points: &[([f64; 2], Option<[f64; 2]>)]| -> Vec<Side> {
            points.iter().map(|&(p, ctrl)| side(p, ctrl.map_or(Curve::Line, Curve::Spline))).collect()
        };
        let corners = [([70.0, 70.0], None), ([30.0, 70.0], None)];
        let whole = [&[([30.0, 30.0], Some([50.0, 10.0])), ([70.0, 30.0], None)][..], &corners].concat();
        let halves = [
            &[([30.0, 30.0], Some([40.0, 20.0])), ([50.0, 20.0], Some([60.0, 20.0])), ([70.0, 30.0], None)][..],
            &corners,
        ].concat();
        for faces in [
            vec![frame.clone(), plug(1e-4)],
            vec![frame.clone(), plug(5.0)],
            vec![frame.clone(), vec![square(20.0, 80.0)]],
            vec![plate(0.0), plate(5.0)],
            // The first plug fills the hole within the tolerance, the second one does not.
            vec![frame.clone(), plug(3e-5), plug(6e-5)],
            // One hole through a plate and a washer on it, and two holes in twice the same plate.
            vec![frame.clone(), vec![square(20.0, 80.0), square(30.0, 70.0)]],
            vec![frame.clone(), vec![square(0.0, 100.0), square(5.0, 25.0)]],
            vec![vec![square(0.0, 100.0), sag(&whole)], vec![sag(&halves)]],
        ] {
            let reversed: Vec<_> = faces.iter().rev().cloned().collect();
            for faces in [faces, reversed] {
                let (net, reason, rows) = stacked(&faces);
                assert_eq!((net, reason.as_deref()), (None, Some("unresolved_curve_containment")));
                assert_eq!(compute_net_area_for_closed_loop_rows(&rows.iter().collect::<Vec<_>>()), None);
                let mut sheet = stack(&faces);
                add_viewport(&mut sheet, 0.0, 100.0, None);
                let seen = &layout_measure(&sheet).viewports[0].model;
                assert_eq!((seen.total_net_area, seen.area_certainty), (None, AreaCertainty::Partial));
            }
        }
    }

    #[test]
    fn faces_that_leave_every_hole_open_keep_their_total() {
        let square = |a: f64, b: f64| rect(a, a, b, b);
        let frame = vec![square(0.0, 100.0), square(30.0, 70.0)];
        let round = vec![square(0.0, 100.0), circle([50.0, 50.0], 20.0)];
        let quarter = std::f64::consts::FRAC_PI_2;
        let collar = vec![vec![
            side([80.0, 50.0], Curve::Arc([50.0, 50.0], 30.0, 0.0, quarter)),
            side([50.0, 80.0], Curve::Line),
            side([50.0, 70.0], Curve::Arc([50.0, 50.0], 20.0, quarter, 0.0)),
            side([70.0, 50.0], Curve::Line),
        ]];
        for (faces, net) in [
            // Along the edge of the hole, with nothing but round-off in common.
            (vec![round.clone(), collar], 10000.0 - 525.0 * std::f64::consts::PI),
            // A washer on a plate nests like polylines do.
            (vec![vec![square(0.0, 100.0)], vec![square(20.0, 80.0), square(30.0, 70.0)]], 8000.0),
            // Two plates that overlap around one hole.
            (vec![frame.clone(), vec![rect(10.0, 10.0, 120.0, 90.0), square(30.0, 70.0)]], 10000.0),
            // Both halves of a plug, and a plug smaller than its hole.
            (vec![frame.clone(), vec![rect(30.0, 30.0, 50.0, 70.0)], vec![rect(50.0, 30.0, 70.0, 70.0)]], 10000.0),
            (vec![frame, vec![square(40.0, 60.0)]], 8800.0),
            // In the box of the hole, but beside it.
            (vec![round, vec![square(65.0, 69.0)]], 10000.0 - 400.0 * std::f64::consts::PI - 16.0),
        ] {
            let (sum, reason, _) = stacked(&faces);
            assert_eq!(reason, None);
            assert!((sum.unwrap() - net).abs() < 1e-6 * net, "{sum:?} != {net}");
        }
    }

    #[test]
    fn rings_with_the_same_corners_in_another_order_stay_apart() {
        let faces = [
            vec![polygon(&[[0.0, 0.0], [0.0, 20.0], [10.0, 10.0], [20.0, 10.0]])],
            vec![polygon(&[[0.0, 0.0], [10.0, 10.0], [0.0, 20.0], [20.0, 10.0]])],
        ];
        assert_eq!(stacked(&faces).0, Some(200.0));
    }

    #[test]
    fn a_curved_region_cut_by_a_viewport_is_approximate_on_the_sheet() {
        let mut doc = insert_body(&[vec![circle([10.0, 5.0], 10.0)]], |_| ());
        add_viewport(&mut doc, 0.0, 10.0, None);
        let sheet = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
        let sum = compute_closed_loops_with_all_opts(&sheet, &[], None, None, false, false);
        assert_eq!(sum.area_certainty, AreaCertainty::Approximate);
    }

    #[test]
    fn a_spline_edge_leaves_the_conics_of_the_face_analytic() {
        let mut outer = rect(0.0, 0.0, 10.0, 4.0);
        outer[2].curve = Curve::Spline([5.0, 7.0]);
        let face = [vec![outer, circle([5.0, 2.0], 1.0)]];
        let mut doc = insert_body(&face, |_| ());
        let row = &scene(&doc).entities[0];
        let segs = row.curve_segments.as_deref().unwrap();
        assert_eq!(segs.iter().filter(|s| matches!(s, PolyCurveSeg::Arc(_))).count(), 1);
        assert!(segs.len() < 100, "{} segments", segs.len());
        // The quadratic side adds 2/3 of its control triangle.
        let area = 40.0 + 10.0 - std::f64::consts::PI;
        assert!((row.area - area).abs() < 1e-3 * area, "{} != {area}", row.area);
        let (net, _, rows, certainty) = solved(&doc);
        assert!((net - row.area).abs() < 1e-9 * area);
        assert_eq!(certainty, AreaCertainty::Approximate);
        assert_eq!(rows[1].area, std::f64::consts::PI);
        // The chords are not covered by the bound of the arcs beside them.
        let mut moved = region(&face);
        moved.translate(Vector3::new(8.0, 1.0, 0.0));
        doc.add_entity(moved).unwrap();
        let overlapping = scene(&doc);
        let sum = compute_closed_loops_with_all_opts(&overlapping, &[], None, None, false, false);
        let error = serde_json::to_value(&sum.overlay_error).unwrap();
        assert_eq!(error["first_unavailable_reason"], "sampled_curve_without_segments");
    }

    #[test]
    fn spline_edges_keep_their_shape_whatever_the_edge_and_coedge_senses() {
        // The control point is off centre, so reversing only the curve would move the bulge.
        for (edge_reversed, coedge_reversed) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut outer = rect(0.0, 0.0, 10.0, 4.0);
            outer[2].curve = Curve::Spline([9.0, 10.0]);
            (outer[2].edge_reversed, outer[2].coedge_reversed) = (edge_reversed, coedge_reversed);
            let (row, net, ..) = totals(&insert_body(&[vec![outer]], |_| ()));
            assert!((row - 60.0).abs() < 1e-3 * row && (net - row).abs() < 1e-9 * row, "{row} {net}");
        }
    }

    #[test]
    fn rings_the_solver_would_nest_differently_have_no_area() {
        let square = || rect(0.0, 0.0, 10.0, 10.0);
        let centre = || rect(2.0, 2.0, 8.0, 8.0);
        let bow = |y: f64| polygon(&[[0.0, 0.0], [10.0, 10.0], [10.0, y], [0.0, 10.0]]);
        for (name, face) in [
            ("crossing itself, signed area 0", vec![bow(0.0)]),
            ("crossing itself", vec![bow(2.0)]),
            ("hole outside", vec![square(), rect(20.0, 0.0, 23.0, 3.0)]),
            ("hole across the outer ring", vec![square(), rect(8.0, 2.0, 14.0, 5.0)]),
            ("hole in a hole", vec![square(), centre(), rect(4.0, 4.0, 6.0, 6.0)]),
            ("holes overlapping", vec![square(), rect(1.0, 1.0, 5.0, 5.0), rect(3.0, 3.0, 6.0, 6.0)]),
            ("the same hole twice", vec![square(), centre(), centre()]),
        ] {
            let scene = scene(&insert_body(&[face], |_| ()));
            assert_eq!(scene.degraded_reasons(), ["acis_region_geometry_omitted(1)"], "{name}");
            assert!(scene.entities.iter().all(|e| e.area == 0.0), "{name}");
            let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
            assert_eq!((sum.total_net_area, sum.rows.len()), (None, 0), "{name}");
        }
    }

    #[test]
    fn a_region_seen_from_the_side_is_never_omitted() {
        let mut open = rect(0.0, 0.0, 4.0, 4.0);
        open[1].curve = Curve::Unknown;
        let crossed = polygon(&[[0.0, 0.0], [10.0, 10.0], [10.0, 2.0], [0.0, 10.0]]);
        for ring in [open, crossed] {
            let upright = [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]];
            let doc = insert_body(&[vec![ring]], |sat| sat.set_placement(upright, [0.0; 3], 1.0));
            let (row, net, _, certainty) = totals(&doc);
            assert_eq!((row, net, certainty), (0.0, 0.0, AreaCertainty::Exact));
        }
    }

    #[test]
    fn the_wires_of_an_omitted_region_are_no_loops() {
        let mut outer = rect(0.0, 0.0, 10.0, 10.0);
        outer[1].curve = Curve::Unknown;
        let scene = scene(&insert_body(&[vec![outer, circle([5.0, 5.0], 2.0)]], |_| ()));
        assert!(scene.entities.iter().any(|e| e.closed), "the hole is a closed wire");
        let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
        assert_eq!((sum.rows.len(), sum.total_gross_area_lower_bound), (0, Some(0.0)));
        assert_eq!(sum.area_certainty, AreaCertainty::Unavailable);
    }

    #[test]
    fn a_region_on_a_layer_that_is_not_plotted_counts_on_request() {
        let mut doc = CadDocument::new();
        add_square(&mut doc, 100.0, 0.0, 20.0);
        on_layer(&mut doc, region(&[vec![rect(0.0, 0.0, 10.0, 10.0)]]), "PART", false);
        assert_eq!(selected(&doc, &[], None, false), (Some(400.0), Vec::new()));
        assert_eq!(selected(&doc, &[], None, true), (Some(500.0), Vec::new()));
    }

    #[test]
    fn source_measure_reads_regions_with_and_without_holes_alike() {
        use source::{run, Action};
        let mut capped = rect(0.0, 0.0, 10.0, 4.0);
        capped[2].curve = Curve::Spline([5.0, 7.0]);
        let round = 2.0 * std::f64::consts::PI;
        for (rings, area, length, scope) in [
            (vec![rect(0.0, 0.0, 10.0, 10.0)], 100.0, Some(40.0), "source_rings_before_clipping"),
            (vec![rect(0.0, 0.0, 10.0, 10.0), circle([5.0, 5.0], 1.0)],
                100.0 - 0.5 * round, Some(40.0 + round), "source_rings_before_clipping"),
            (vec![capped], 50.0, None, "sampled_source_rings_before_clipping"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("region.dxf");
            let file = path.to_str().unwrap();
            let doc = insert_body(&[rings], |_| ());
            acadrust::DxfWriter::new(&doc).write_to_file(file).unwrap();
            let row = scene(&doc).entities.remove(0);
            let listed = run(file, "Model", false, &row.handle_hex, Action::Query { offset: 0, limit: 9 }).unwrap();
            let id = listed["entities"][0]["source_ref"].as_str().unwrap();
            let one = run(file, "Model", false, id, Action::Measure).unwrap();
            assert!((one["area_xy"].as_f64().unwrap() - area).abs() < 1e-3 * area, "{one}");
            assert!((one["length_xy"].as_f64().unwrap() - length.unwrap_or(row.length)).abs() < 1e-9, "{one}");
            assert_eq!(one["length_scope"], scope);
        }
    }

    #[test]
    fn viewport_clips_the_outer_ring_and_the_hole() {
        use crate::scene_ir::{paperspace_measure_with_opts, PaperSpaceMeasureOpts};
        let plate = [vec![rect(0.0, 0.0, 10.0, 10.0), circle([5.0, 5.0], 2.0)]];
        let whole = 100.0 - 4.0 * std::f64::consts::PI;
        // Scale 1:2; the second window ends in the middle of the plate and of the hole.
        for (width, net) in [(20.0, whole), (2.5, whole / 2.0)] {
            let mut doc = insert_body(&plate, |_| ());
            let mut vp = acadrust::entities::Viewport::new();
            (vp.id, vp.width, vp.height, vp.view_height) = (2, width, 10.0, 20.0);
            vp.center = Vector3::new(50.0 + width / 2.0, 50.0, 0.0);
            vp.view_center = Vector3::new(width, 5.0, 0.0);
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
            let paper = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
            let row = paper.entities.iter().find(|e| e.etype == "REGION").unwrap();
            assert!((row.area - net).abs() < 1e-3 * net, "row {} != {net}", row.area);
            let solved = compute_closed_loops_with_all_opts(&paper, &[], None, None, false, false);
            let solved = solved.total_net_area.unwrap();
            assert!((solved - net).abs() < 1e-3 * net, "solver {solved} != {net}");
            let opts = PaperSpaceMeasureOpts {
                layers_filter: &[], bbox_filter: None, include_nonplot_layers: false,
                include_occluded: false, unit_arg: None, scale_arg: None, gap_tol: None,
            };
            let (breakdown, _) = paperspace_measure_with_opts(&doc, "Layout1", &paper, &opts).unwrap();
            let visible = breakdown.model_visible_union.total_net_area.unwrap();
            assert!((visible - net).abs() < 1e-3 * net, "visible {visible} != {net}");
        }
    }

    #[test]
    fn xclip_cuts_the_outer_ring_and_the_hole() {
        let hole = || rect(3.0, 4.0, 7.0, 6.0);
        let filled = [vec![rect(0.0, 0.0, 10.0, 10.0), hole()], vec![hole()]];
        for (faces, corner, whole, net) in [
            (&filled[..1], 20.0, 92.0, 92.0), (&filled[..1], 5.0, 92.0, 46.0),
            (&filled[..], 20.0, 100.0, 100.0), (&filled[..], 5.0, 100.0, 50.0),
        ] {
            let mut doc = CadDocument::new();
            add_block(&mut doc, "PLATE", region(faces));
            let plate = Insert::new("PLATE", Vector3::new(0.0, 0.0, 0.0));
            let handle = doc.add_entity(EntityType::Insert(Box::new(plate))).unwrap();
            let window = vec![Vector2::new(-1.0, -1.0), Vector2::new(corner, 20.0)];
            super::super::tests::add_xclip_to_insert(&mut doc, handle, window, false);
            let clipped = scene(&doc);
            let sum = compute_closed_loops_with_all_opts(&clipped, &[], None, None, false, false);
            assert_eq!(sum.total_net_area, Some(whole));
            let policy = length::LengthPolicy {
                include_nonplot: false, explicit_layer: false, include_occluded: false, bounds: None,
            };
            let totals = source::ModelClipTotals::new(&clipped, policy).unwrap();
            let report = totals.finish(sum.clip_area, 1.0, Some(sum.area_certainty), false).unwrap();
            assert_eq!((report.total_net_area, report.area_certainty), (Some(net), Some(AreaCertainty::Exact)));
        }
    }

    #[test]
    fn old_and_binary_records_decode_and_damaged_ones_name_the_reason() {
        use acadrust::entities::acis::{SatPointer, SatToken, SatVersion};
        use acadrust::entities::AcisData;
        let faces = [vec![rect(0.0, 0.0, 10.0, 10.0), circle([5.0, 5.0], 2.0)]];
        let plate = 100.0 - 4.0 * std::f64::consts::PI;
        // The writer drops the edge parameters that ACIS 4.0 does not store.
        let old = insert_body(&faces, |sat| sat.header.version = SatVersion::new(4, 0, 0));
        let mut binary = CadDocument::new();
        let mut region = Region::new();
        region.acis_data = AcisData::from_sab(acadrust::SabWriter::write(&body(&faces)));
        binary.add_entity(EntityType::Region(Box::new(region))).unwrap();
        for doc in [old, binary] {
            let (row, net, _, certainty) = totals(&doc);
            assert!((row - plate).abs() < 1e-9 && (net - plate).abs() < 1e-6 * plate);
            assert_eq!(certainty, AreaCertainty::Exact);
        }

        let coedge = |sat: &acadrust::SatDocument| {
            sat.records.iter().position(|r| r.entity_type == "coedge").unwrap()
        };
        let damage: [fn(&mut acadrust::SatDocument, usize); 4] = [
            // A second body, whose placement would differ.
            |sat, _| {
                let mut second = sat.records[0].clone();
                second.index = sat.records.len() as i32;
                sat.records.push(second);
            },
            // The loop ends before it returns to its first coedge.
            |sat, coedge| sat.record_mut(coedge).unwrap().tokens[1] = SatToken::Pointer(SatPointer::NULL),
            // A curved support surface.
            |sat, _| {
                let id = sat.records.iter().position(|r| r.entity_type == "plane-surface").unwrap();
                sat.record_mut(id).unwrap().entity_type = "cone-surface".into();
            },
            // An edge whose arc misses its vertices.
            |sat, _| {
                let id = sat.records.iter().position(|r| r.entity_type == "ellipse-curve").unwrap();
                sat.records[id].tokens[1] = SatToken::Float(50.0);
            },
        ];
        let half = {
            let bow = side([3.0, 0.0], Curve::Arc([0.0, 0.0], 3.0, 0.0, std::f64::consts::PI));
            [vec![vec![bow, side([-3.0, 0.0], Curve::Line)]]]
        };
        // Holes larger than the outer ring.
        let square = || rect(0.0, 0.0, 10.0, 10.0);
        let excess = scene(&insert_body(&[vec![square(), square(), rect(2.0, 2.0, 5.0, 4.0)]], |_| ()));
        assert_eq!(excess.degraded_reasons(), ["acis_region_geometry_omitted(1)"]);
        for harm in damage {
            let scene = scene(&insert_body(&half, |sat| { let c = coedge(sat); harm(sat, c) }));
            assert_eq!(scene.degraded_reasons(), ["acis_region_geometry_omitted(1)"]);
            assert!(scene.entities.iter().all(|e| e.area == 0.0 && !e.closed));
        }
    }
}
