//! REGION boundary curves in body coordinates; [`super::expand_checked`] places them once.
use super::{decode_edge, MAX_EXPLODE_PRIMITIVES};
use acadrust::entities::acis::{
    upgrade_records_from_v400, SatCoedge, SatEdge, SatFace, SatLoop, SatPlaneSurface, SatPointer,
    Sense,
};
use acadrust::entities::{AcisData, Region};
use acadrust::types::Vector3;
use acadrust::{EntityType, SatDocument};
use cad_kernel::transform::Mat4;

/// One boundary curve of a ring, and whether the walk along the ring runs against it.
#[derive(Clone, Copy, Debug)]
pub struct RegionEdge {
    pub item: usize,
    pub reversed: bool,
}

/// A planar face of a REGION.
#[derive(Clone, Debug)]
pub struct RegionFace {
    /// Two perpendicular directions of equal length that span its plane.
    pub axes: [Vector3; 2],
    /// Closed boundary rings in walk order, empty when the boundary is not fully decoded.
    pub rings: Vec<Vec<RegionEdge>>,
}

/// The faces of a planar region and all their boundary curves.
/// No face unless every one is planar. No curves unless all loops run through decodable edges
/// back to their first coedge, so that one unreadable edge never silently drops out of an area.
pub(super) fn boundary(sat: &SatDocument) -> (Vec<RegionFace>, Option<Vec<EntityType>>) {
    let mut upgraded = None;
    let sat = if sat.header.version.major < 7 {
        let copy = upgraded.insert(sat.clone());
        upgrade_records_from_v400(copy);
        copy
    } else {
        sat
    };
    let records = sat.faces();
    let planes = records.iter().map(|face| plane(sat, face)).collect::<Option<Vec<_>>>();
    let one_body = sat.bodies().len() == 1;
    let Some(mut faces) = planes.filter(|faces| one_body && !faces.is_empty()) else {
        return (Vec::new(), None);
    };
    let mut items = Vec::new();
    let walked = records.iter().zip(&mut faces)
        .try_for_each(|(record, face)| walk_face(sat, record, &mut face.rings, &mut items));
    if walked.is_none() {
        faces.iter_mut().for_each(|face| face.rings.clear());
    }
    (faces, walked.map(|()| items))
}

fn plane(sat: &SatDocument, face: &SatFace<'_>) -> Option<RegionFace> {
    let (x, y, z) = SatPlaneSurface::from_record(sat.resolve(face.surface())?)?.normal();
    let frame = Mat4::from_ocs_arbitrary_axis(Vector3::new(x, y, z));
    let axes = [Vector3::UNIT_X, Vector3::UNIT_Y].map(|axis| frame.transform_vector(axis));
    Some(RegionFace { axes, rings: Vec::new() })
}

fn walk_face(
    sat: &SatDocument,
    face: &SatFace<'_>,
    rings: &mut Vec<Vec<RegionEdge>>,
    items: &mut Vec<EntityType>,
) -> Option<()> {
    let mut pointer = face.first_loop();
    // Every loop holds a coedge, so the item cap also ends a cyclic loop list.
    loop {
        let ring = SatLoop::from_record(sat.resolve(pointer)?)?;
        rings.push(walk_loop(sat, ring.first_coedge(), items)?);
        pointer = ring.next_loop();
        if pointer.is_null() {
            return Some(());
        }
    }
}

fn walk_loop(
    sat: &SatDocument,
    first: SatPointer,
    items: &mut Vec<EntityType>,
) -> Option<Vec<RegionEdge>> {
    let mut ring = Vec::new();
    let mut pointer = first;
    loop {
        // One below the cap: an expansion that reaches it is reported as incomplete.
        if items.len() + 1 >= MAX_EXPLODE_PRIMITIVES {
            return None;
        }
        let coedge = SatCoedge::from_record(sat.resolve(pointer)?)?;
        let edge = SatEdge::from_record(sat.resolve(coedge.edge())?)?;
        let (curve, backwards) = decode_edge(sat, &edge)?;
        let reversed = backwards != (coedge.sense() == Sense::Reversed);
        ring.push(RegionEdge { item: items.len(), reversed });
        items.push(curve);
        pointer = coedge.next();
        if pointer == first {
            return Some(ring);
        }
    }
}

/// acadrust places decoded REGION curves itself, leaves its vertex-polygon fallback unplaced and
/// draws stored display wires (world coordinates) instead of the ACIS curves when there are any.
/// Explode a wire-less copy with an identity placement so every path returns body coordinates;
/// stored wires stay the last fallback, as for the other ACIS entities.
pub(super) fn unplaced_curves(region: &Region, sat: &SatDocument) -> Vec<EntityType> {
    let mut sat = sat.clone();
    if sat.records.iter().any(|r| r.entity_type == "transform") {
        sat.set_placement([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], [0.0; 3], 1.0);
    }
    let mut bare = Region::new();
    bare.common = region.common.clone();
    bare.acis_data = AcisData::from_sat_document(&sat);
    EntityType::Region(Box::new(bare)).explode()
}

/// Synthetic planar REGION bodies in the Z = 0 plane.
#[cfg(test)]
pub(crate) mod fixture {
    use acadrust::entities::acis::{SatDocument, SatPointer, SatToken, Sense, Sidedness};

    #[derive(Clone, Copy)]
    pub(crate) enum Curve {
        Line,
        /// Center, radius and the start and end angles of the walk.
        Arc([f64; 2], f64, f64, f64),
        /// Clamped quadratic through this middle control point.
        Spline([f64; 2]),
        /// A line whose curve record no reader understands.
        Unknown,
    }

    /// One edge of a loop, starting at `from` and ending where the next side starts.
    #[derive(Clone, Copy)]
    pub(crate) struct Side {
        pub(crate) from: [f64; 2],
        pub(crate) curve: Curve,
        pub(crate) edge_reversed: bool,
        pub(crate) coedge_reversed: bool,
    }

    pub(crate) fn side(from: [f64; 2], curve: Curve) -> Side {
        Side { from, curve, edge_reversed: false, coedge_reversed: false }
    }

    pub(crate) fn polygon(points: &[[f64; 2]]) -> Vec<Side> {
        points.iter().map(|&p| side(p, Curve::Line)).collect()
    }

    pub(crate) fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Side> {
        polygon(&[[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
    }

    pub(crate) fn circle(center: [f64; 2], radius: f64) -> Vec<Side> {
        let from = [center[0] + radius, center[1]];
        vec![side(from, Curve::Arc(center, radius, 0.0, std::f64::consts::TAU))]
    }

    fn sense(reversed: bool) -> Sense {
        if reversed { Sense::Reversed } else { Sense::Forward }
    }

    fn curve_record(sat: &mut SatDocument, s: &Side, a: [f64; 2], b: [f64; 2]) -> (i32, f64, f64) {
        match s.curve {
            Curve::Arc([cx, cy], r, t0, t1) => {
                let (p, q) = if s.coedge_reversed { (t1, t0) } else { (t0, t1) };
                let clockwise = q < p;
                let up = if clockwise != s.edge_reversed { -1.0 } else { 1.0 };
                let id = sat.add_ellipse_curve([cx, cy, 0.0], [0.0, 0.0, up], [r, 0.0, 0.0], 1.0);
                if clockwise { (id, -p, -q) } else { (id, p, q) }
            }
            Curve::Spline([mx, my]) => {
                let ends = if s.edge_reversed { [b, a] } else { [a, b] };
                let ctrl = [[ends[0][0], ends[0][1], 0.0], [mx, my, 0.0], [ends[1][0], ends[1][1], 0.0]];
                let id = sat.add_spline_curve(false, 2, false, &[(0.0, 3), (1.0, 3)], &ctrl, None, 0.0);
                if s.edge_reversed { (id, -1.0, 0.0) } else { (id, 0.0, 1.0) }
            }
            Curve::Line | Curve::Unknown => {
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let len = dx.hypot(dy);
                let id = sat.add_straight_curve([a[0], a[1], 0.0], [dx / len, dy / len, 0.0]);
                if matches!(s.curve, Curve::Unknown) {
                    sat.record_mut(id as usize).unwrap().entity_type = "mystery-curve".into();
                }
                (id, 0.0, len)
            }
        }
    }

    /// Faces of loops of sides, in the given loop order.
    pub(crate) fn body(faces: &[Vec<Vec<Side>>]) -> SatDocument {
        let ptr = SatPointer::new;
        let mut sat = SatDocument::new_body();
        let mut loops: Vec<Vec<Vec<(i32, bool)>>> = Vec::new();
        for face in faces {
            loops.push(face.iter().map(|sides| {
                let vertices: Vec<i32> = sides.iter().map(|s| {
                    let p = sat.add_point(s.from[0], s.from[1], 0.0);
                    sat.add_vertex(SatPointer::NULL, ptr(p))
                }).collect();
                (0..sides.len()).map(|i| {
                    let (s, j) = (&sides[i], (i + 1) % sides.len());
                    let (a, b) = if s.coedge_reversed { (j, i) } else { (i, j) };
                    let (curve, t0, t1) = curve_record(&mut sat, s, sides[a].from, sides[b].from);
                    let edge = sat.add_edge(ptr(vertices[a]), t0, ptr(vertices[b]), t1,
                        SatPointer::NULL, ptr(curve), sense(s.edge_reversed));
                    (edge, s.coedge_reversed)
                }).collect()
            }).collect());
        }
        let plane = sat.add_plane_surface([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
        let coedge_base = sat.records.len() as i32;
        let coedges: i32 = loops.iter().flatten().map(|l| l.len() as i32).sum();
        let loop_base = coedge_base + coedges;
        let face_base = loop_base + loops.iter().map(|f| f.len() as i32).sum::<i32>();
        let shell = face_base + faces.len() as i32;
        let (mut first, mut owner) = (coedge_base, loop_base);
        let mut firsts = Vec::new();
        for ring in loops.iter().flatten() {
            let n = ring.len() as i32;
            for (i, &(edge, reversed)) in ring.iter().enumerate() {
                let i = i as i32;
                sat.add_coedge(ptr(first + (i + 1) % n), ptr(first + (i + n - 1) % n), SatPointer::NULL,
                    ptr(edge), sense(reversed), ptr(owner));
            }
            firsts.push(first);
            first += n;
            owner += 1;
        }
        let mut next = loop_base;
        for (f, face) in loops.iter().enumerate() {
            for l in 0..face.len() {
                let following = if l + 1 < face.len() { ptr(next + 1) } else { SatPointer::NULL };
                sat.add_loop(following, ptr(firsts[(next - loop_base) as usize]), ptr(face_base + f as i32));
                next += 1;
            }
        }
        let mut loop_of_face = loop_base;
        for (f, face) in loops.iter().enumerate() {
            let following =
                if f + 1 < loops.len() { ptr(face_base + f as i32 + 1) } else { SatPointer::NULL };
            sat.add_face(following, ptr(loop_of_face), ptr(shell), ptr(plane), Sense::Forward,
                Sidedness::Double);
            loop_of_face += face.len() as i32;
        }
        sat.add_shell(ptr(face_base), ptr(shell + 1));
        sat.add_lump(ptr(shell), ptr(0));
        sat.record_mut(0).unwrap().tokens[1] = SatToken::Pointer(ptr(shell + 1));
        sat.complete_brep_links();
        sat
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{body, circle, rect, Curve};
    use super::*;
    use crate::explode::{explode_acis_or_mline, project_exploded_entity_2d, OrthoCamera3D};
    use acadrust::entities::Wire;
    use acadrust::types::Vector3;

    fn plan_box(region: Region) -> [f64; 4] {
        let cam = OrthoCamera3D::top_down();
        let points: Vec<_> = explode_acis_or_mline(&EntityType::Region(Box::new(region)))
            .iter()
            .flat_map(|part| project_exploded_entity_2d(part, &cam))
            .flat_map(|(points, _)| points)
            .collect();
        cad_kernel::geom2d::bbox_from_points(&points).unwrap()
    }

    fn assert_box(region: Region, want: [f64; 4]) {
        let got = plan_box(region);
        assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9), "{got:?} != {want:?}");
    }

    #[test]
    fn body_placement_applies_once_on_every_path() {
        // Quarter turn, doubled, then moved by (5, 7).
        let place = |sat: &mut SatDocument| {
            sat.set_placement([[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], [5.0, 7.0, 0.0], 2.0);
        };
        let placed = [-3.0, 7.0, 5.0, 27.0];
        let mut sat = body(&[vec![rect(0.0, 0.0, 10.0, 4.0)]]);
        place(&mut sat);
        let text = Region::from_sat(&sat.to_sat_string());
        assert_box(text.clone(), placed);
        let mut binary = Region::new();
        binary.acis_data = AcisData::from_sab(acadrust::SabWriter::write(&sat));
        assert_box(binary, placed);
        // Stored display wires are world coordinates and only a fallback.
        let mut wired = text;
        wired.wires.push(Wire::from_points(vec![Vector3::ZERO, Vector3::new(1.0, 1.0, 0.0)]));
        assert_box(wired.clone(), placed);
        let mut faceless = SatDocument::new_body();
        place(&mut faceless);
        for data in [AcisData::new(), AcisData::from_sab(acadrust::SabWriter::write(&faceless))] {
            wired.acis_data = data;
            assert_box(wired.clone(), [0.0, 0.0, 1.0, 1.0]);
        }

        let mut curved = body(&[vec![circle([1.0, 2.0], 3.0)]]);
        place(&mut curved);
        assert_box(Region::from_sat(&curved.to_sat_string()), [-5.0, 3.0, 7.0, 15.0]);

        let mut sides = rect(0.0, 0.0, 10.0, 4.0);
        sides[2].curve = Curve::Spline([5.0, 10.0]);
        let mut splined = body(&[vec![sides]]);
        place(&mut splined);
        assert_box(Region::from_sat(&splined.to_sat_string()), [-9.0, 7.0, 5.0, 27.0]);

        // No decodable curve at all: acadrust falls back to the vertex polygon.
        let mut sides = rect(0.0, 0.0, 10.0, 4.0);
        for side in &mut sides {
            side.curve = Curve::Unknown;
        }
        let mut unknown = body(&[vec![sides]]);
        place(&mut unknown);
        assert_box(Region::from_sat(&unknown.to_sat_string()), placed);
        let mut binary = Region::new();
        binary.acis_data = AcisData::from_sab(acadrust::SabWriter::write(&unknown));
        assert_box(binary, placed);
    }

    #[test]
    fn unplaced_body_stays_where_it_is() {
        let sat = body(&[vec![rect(3.0, 4.0, 5.0, 6.0)]]);
        assert_box(Region::from_sat(&sat.to_sat_string()), [3.0, 4.0, 5.0, 6.0]);
    }
}
