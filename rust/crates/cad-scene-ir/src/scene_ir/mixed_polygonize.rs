//! Optional cross-check on a certified, already noded horizontal partition.
use super::*;
use geo_polygonize_core::{Coord3D, Line3D};
use std::collections::HashMap;
pub(super) use super::super::polygonize::plane;

type Vertex = [u64; 2];
type Sources = HashMap<[Vertex; 2], Vec<usize>>;

fn vertex(p: [f64; 2]) -> Vertex {
    p.map(|v| if v == 0. { 0 } else { v.to_bits() })
}

fn key(a: Vertex, b: Vertex) -> [Vertex; 2] {
    [a.min(b), a.max(b)]
}

struct Ring {
    pts: Vec<[f64; 2]>,
    edges: Vec<(usize, EdgeSource)>,
}

struct Input<'a> {
    graph: &'a [OpenSeg],
    z: f64,
    sources: Sources,
}

impl Input<'_> {
    fn ring(
        &self,
        points: &[Coord3D],
        ids: &[u32],
        boundary: &mut Vec<u64>,
        hole: bool,
    ) -> Check<Ring> {
        if points.len() < 4
            || points.len() != ids.len() + 1
            || points
                .iter()
                .any(|p| p.z != self.z || !p.x.is_finite() || !p.y.is_finite())
        {
            return Err("invalid_ring");
        }
        let mut pts: Vec<_> = points.iter().map(|p| [p.x, p.y]).collect();
        if pts.pop() != pts.first().copied() {
            return Err("unclosed_ring");
        }
        let area = contour_signed_area(&pts);
        if !area.is_finite() || area == 0. {
            return Err("invalid_ring_area");
        }
        let reverse = (area < 0.) != hole;
        if reverse {
            pts[1..].reverse();
        }
        let mut edges = Vec::with_capacity(ids.len());
        for (i, &a) in pts.iter().enumerate() {
            let b = pts[(i + 1) % pts.len()];
            let source = self
                .sources
                .get(&key(vertex(a), vertex(b)))
                .ok_or("extra_split_or_moved_edge")?;
            let representative = ids[if reverse { ids.len() - 1 - i } else { i }] as usize;
            if !source.iter().any(|j| *j + 1 == representative) {
                return Err("representative_mismatch");
            }
            for &j in source {
                let seg = &self.graph[j];
                let origin = seg.origin.ok_or("missing_origin")?;
                edges.push((i, origin.oriented(seg.a != (a[0], a[1]))));
                boundary.push(j as u64 + 1);
            }
        }
        Ok(Ring { pts, edges })
    }
}

// Rotate to the existing start only after checking every edge. Match by
// directed chord so a shared side can identify both neighbouring faces.
fn align(mut ring: Ring, old: &StitchedCycleLocal) -> Check<Ring> {
    let n = ring.pts.len();
    let shift = ring
        .pts
        .iter()
        .position(|p| Some(p) == old.pts.first())
        .ok_or("shell_start")?;
    ring.pts.rotate_left(shift);
    if ring.pts != old.pts {
        return Err("shell_walk");
    }
    for (i, _) in &mut ring.edges {
        *i = (*i + n - shift) % n;
    }
    let order = |&(i, src): &(usize, EdgeSource)| (i, src.chord, src.interval[0].to_bits());
    ring.edges.sort_unstable_by_key(order);
    if ring.edges != old.origins.edges {
        let mut expected = old.origins.edges.clone();
        expected.sort_unstable_by_key(order);
        if ring.edges != expected {
            return Err("shell_contributors");
        }
    }
    Ok(ring)
}

pub(super) fn replace(graph: &[OpenSeg], z: f64, old: &mut [StitchedCycleLocal]) -> Check<Value> {
    if graph.is_empty() || graph.len() > 4096 {
        return Err("input_limit");
    }
    crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
    let _lease = crate::memory_budget::reserve("local polygonizer", graph.len() * 4096)
        .map_err(|_| "polygonizer_memory")?;
    let mut input = Input {
        graph,
        z,
        sources: HashMap::with_capacity(graph.len()),
    };
    let mut lines = Vec::with_capacity(graph.len());
    for (i, s) in graph.iter().enumerate() {
        let (a, b) = ([s.a.0, s.a.1], [s.b.0, s.b.1]);
        if a == b || !a.into_iter().chain(b).all(f64::is_finite) {
            return Err("invalid_segment");
        }
        let src = s.origin.ok_or("missing_origin")?;
        if src.chord[1] != i || src.interval != [0., 1.] {
            return Err("invalid_origin");
        }
        input
            .sources
            .entry(key(vertex(a), vertex(b)))
            .or_default()
            .push(i);
        lines.push(Line3D::new(
            Coord3D::new(s.a.0, s.a.1, z),
            Coord3D::new(s.b.0, s.b.1, z),
            i as u32 + 1,
        ));
    }
    let out = super::super::polygonize::run(lines)?;
    if out.polygons.len() != old.len() {
        return Err("shell_count");
    }
    let mut owners = HashMap::new();
    for (i, f) in old.iter().enumerate() {
        for (_, src) in &f.origins.edges {
            if owners
                .insert((src.chord, src.interval == [1., 0.]), i)
                .is_some()
            {
                return Err("repeated_directed_source");
            }
        }
    }
    let mut ordered: Vec<Option<Ring>> = (0..old.len()).map(|_| None).collect();
    let mut holes = vec![];
    for face in out.polygons {
        let mut boundary = vec![];
        let shell = input.ring(&face.exterior, &face.exterior_ids, &mut boundary, false)?;
        let src = shell.edges[0].1;
        let i = *owners
            .get(&(src.chord, src.interval == [1., 0.]))
            .ok_or("unmatched_shell")?;
        if ordered[i].is_some() {
            return Err("duplicate_shell");
        }
        ordered[i] = Some(align(shell, &old[i])?);
        if face.interiors.len() != face.interiors_ids.len() {
            return Err("missing_hole_ids");
        }
        for (points, ids) in face.interiors.iter().zip(&face.interiors_ids) {
            let hole = input.ring(points, ids, &mut boundary, true)?;
            holes.push(json!({"shell":i,"points":hole.pts,"edges":hole.edges}));
        }
        let mut reported = face
            .provenance
            .ok_or("missing_provenance")?
            .boundary_line_ids;
        reported.sort_unstable();
        boundary.sort_unstable();
        boundary.dedup();
        if reported != boundary {
            return Err("incomplete_provenance");
        }
    }
    // No partial replacement. Cell holes are separate evidence and never
    // deducted from the shell areas consumed by the curve corrections.
    for (f, ring) in old.iter_mut().zip(ordered) {
        let Some(ring) = ring else {
            return Err("missing_shell");
        };
        f.pts = ring.pts;
        f.origins.edges = ring.edges;
    }
    let mut report = json!({"used":"geo-polygonize-core","z":z,"shells":old.len()});
    report["holes"] = Value::Array(holes);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(graph: &mut Vec<OpenSeg>, a: (f64, f64), b: (f64, f64)) {
        let mut edge = OpenSeg::straight(a, b, Arc::from("0"));
        edge.origin = Some(EdgeSource::whole(graph.len(), graph.len()));
        graph.push(edge);
    }

    fn square(graph: &mut Vec<OpenSeg>, a: f64, b: f64) {
        for p in [(a, a), (b, a), (b, b), (a, b), (a, a)].windows(2) {
            add(graph, p[0], p[1]);
        }
    }

    fn reference(graph: &[OpenSeg]) -> Vec<StitchedCycleLocal> {
        let precision = spline_nodes::Precision {
            already_noded: true,
            keys: graph.iter().map(|s| s.origin.unwrap().chord).collect(),
            tol: 1e-12,
        };
        let (faces, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
            graph,
            1e-5,
            1e-5,
            1e-24,
            None,
            16384,
            Some(1000000),
            FacePolicy::LINE,
            Some(&precision),
        );
        assert!(!truncated && reason.is_none());
        faces
    }

    #[test]
    fn shared_and_reversed_contributions() {
        let mut graph = vec![];
        square(&mut graph, 0., 10.);
        add(&mut graph, (0., 0.), (10., 10.));
        add(&mut graph, (10., 10.), (-0., 0.));
        let mut old = reference(&graph);
        assert_eq!(old.len(), 2);
        let result = replace(&graph, 3., &mut old).unwrap();
        assert_eq!(result["shells"], 2);
        for f in &old {
            assert_eq!(contour_signed_area(&f.pts), 50.);
            let diag: Vec<_> = f
                .origins
                .edges
                .iter()
                .filter(|(_, e)| e.chord[1] >= 4)
                .collect();
            assert_eq!(diag.len(), 2);
            assert_eq!(diag[0].0, diag[1].0);
            assert_eq!(diag[0].1.interval, diag[1].1.oriented(true).interval);
        }
        old[1].origins.edges.pop();
        let before = json!(old
            .iter()
            .map(|f| (&f.pts, &f.origins.edges))
            .collect::<Vec<_>>());
        assert!(replace(&graph, 3., &mut old).is_err());
        assert_eq!(
            before,
            json!(old
                .iter()
                .map(|f| (&f.pts, &f.origins.edges))
                .collect::<Vec<_>>())
        );
    }

    #[test]
    fn nested_shells_keep_hole_walk_separate() {
        let mut graph = vec![];
        square(&mut graph, 0., 10.);
        square(&mut graph, 2., 4.);
        let mut old = reference(&graph);
        let result = replace(&graph, 0., &mut old).unwrap();
        assert_eq!(result["shells"], 2);
        assert_eq!(result["holes"].as_array().unwrap().len(), 1);
        assert_eq!(result["holes"][0]["edges"].as_array().unwrap().len(), 4);
        let i = result["holes"][0]["shell"].as_u64().unwrap() as usize;
        assert_eq!(contour_signed_area(&old[i].pts), 100.);
    }

    #[test]
    fn horizontal_evidence_required() {
        let check = |b| plane([Some([0., -0.]), b].into_iter());
        assert_eq!(check(None), Err("missing_z"));
        assert_eq!(check(Some([1., 1.])), Err("different_planes"));
        assert_eq!(check(Some([0., 1.])), Err("non_horizontal"));
        assert_eq!(check(Some([f64::INFINITY; 2])), Err("non_horizontal"));
        assert_eq!(check(Some([0.; 2])), Ok(0.));
    }

    #[test]
    fn rejects_unrecorded_splits_and_missing_sources() {
        let mut graph = vec![];
        square(&mut graph, 0., 10.);
        let mut old = reference(&graph);
        crate::memory_budget::with_test_limit(1, || {
            assert_eq!(replace(&graph, 0., &mut old), Err("polygonizer_memory"));
        });
        add(&mut graph, (5., 0.), (5., 10.));
        let mut split = reference(&graph);
        assert_eq!(replace(&graph, 0., &mut split), Err("shell_count"));
        graph.pop();
        add(&mut graph, (5., 0.), (5., 3.));
        assert_eq!(
            replace(&graph, 0., &mut old),
            Err("extra_split_or_moved_edge")
        );
        graph[0].origin = None;
        assert_eq!(replace(&graph, 0., &mut old), Err("missing_origin"));
    }
}
