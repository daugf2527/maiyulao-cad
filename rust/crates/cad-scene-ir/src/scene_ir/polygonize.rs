//! Bounded polygonization of noded chords on a known horizontal plane.
use super::*;
use geo_polygonize_core::{
    polygonize_with_execution_policy, Coord3D, ExecutionPolicy, Line3D, PolygonizerOptions,
    ProvenanceOptions, ZOptions, ZPolicy,
};

type Check<T> = Result<T, &'static str>;
const MAX_EDGES: usize = 4096;
// Input segments include duplicates, dangles and bridges. Keep the metadata
// scan bounded separately from the library's surviving edge budget.
const MAX_INPUT: usize = 4 * MAX_EDGES;

pub(super) fn horizontal_height(bound: Option<[f64; 2]>) -> Check<f64> {
    let [lo, hi] = bound.ok_or("missing_z")?;
    if lo != hi || !lo.is_finite() {
        return Err("non_horizontal");
    }
    Ok(if lo == 0. { 0. } else { lo })
}

pub(super) fn plane(bounds: impl Iterator<Item = Option<[f64; 2]>>) -> Check<f64> {
    let mut height = None;
    for bound in bounds {
        let lo = horizontal_height(bound)?;
        if height.is_some_and(|z| z != lo) {
            return Err("different_planes");
        }
        height = Some(lo);
    }
    height.ok_or("missing_z")
}

pub(super) fn run(lines: Vec<Line3D>) -> Check<geo_polygonize_core::PolygonizerResult> {
    let options = PolygonizerOptions {
        z: ZOptions {
            policy: ZPolicy::ErrorOnConflict,
            conflict_tolerance: 0.,
        },
        node_input: true,
        extract_only_polygonal: false,
        provenance: ProvenanceOptions {
            enabled: true,
            include_boundary_line_ids: true,
        },
        ..Default::default()
    };
    let limits = ExecutionPolicy {
        max_input_segments: Some(MAX_EDGES),
        max_candidate_pairs: Some(1_000_000),
        max_split_events: Some(16384),
        max_noded_segments: Some(16384),
        max_graph_nodes: Some(16384),
        max_graph_edges: Some(16384),
        max_rings: Some(8192),
        max_output_polygons: Some(4096),
        max_output_coordinates: Some(16384),
        ..Default::default()
    };
    let out = polygonize_with_execution_policy(lines, &options, &limits).map_err(|e| {
        use geo_polygonize_core::PolygonizeErrorKind::*;
        match e.kind() {
            ResourceLimitExceeded => "polygonizer_limit",
            Cancelled => "cancelled",
            ZConflict => "z_conflict",
            NodingValidationFailure(_) => "invalid_noding",
            InvalidGeometry => "invalid_geometry",
            _ => "polygonizer_error",
        }
    })?;
    if !out.invalid_rings.is_empty() {
        return Err("invalid_rings");
    }
    crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
    Ok(out)
}

/// Polygonize one ordered cycle of finite XY supports. Return the corner
/// before each input edge, independent of the library's start and winding.
/// Dangles beyond a corner are legal. Extra faces, gaps, reordered edges
/// and merged source IDs cannot represent the same cycle.
pub fn supported_cycle(edges: &[[[f64; 2]; 2]]) -> Result<Vec<[f64; 2]>, &'static str> {
    let n = edges.len();
    if !(3..=MAX_EDGES).contains(&n) {
        return Err("unsupported cycle size");
    }
    let mut lines = Vec::with_capacity(n);
    for (i, &[a, b]) in edges.iter().enumerate() {
        if a == b || !a.into_iter().chain(b).all(f64::is_finite) {
            return Err("invalid cycle support");
        }
        lines.push(Line3D::new(
            Coord3D::new(a[0], a[1], 0.),
            Coord3D::new(b[0], b[1], 0.),
            i as u32 + 1,
        ));
    }
    let out = run(lines)?;
    let [face] = out.polygons.as_slice() else {
        return Err("expected one closed face");
    };
    let ids = &face.exterior_ids;
    if !face.interiors.is_empty()
        || ids.len() != n
        || face.exterior.len() != n + 1
        || face.exterior.first() != face.exterior.last()
    {
        return Err("cycle topology changed");
    }
    let mut corners = vec![None; n];
    let mut prev = *ids.last().ok_or("empty cycle")? as usize;
    for (&id, p) in ids.iter().zip(&face.exterior) {
        let next = id as usize;
        if !(1..=n).contains(&prev) || !(1..=n).contains(&next) {
            return Err("missing cycle support");
        }
        let index = if prev % n + 1 == next {
            next - 1
        } else if next % n + 1 == prev {
            prev - 1
        } else {
            return Err("nonadjacent cycle supports");
        };
        if corners[index].replace([p.x, p.y]).is_some() {
            return Err("repeated cycle corner");
        }
        prev = next;
    }
    corners
        .into_iter()
        .map(|p| p.ok_or("missing cycle corner"))
        .collect()
}

pub(super) fn source_plane(scene: &NormalizedScene, segments: &[OpenSeg]) -> Check<f64> {
    // Fix the choice for the process lifetime, including all cached loop views.
    static LEGACY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *LEGACY.get_or_init(|| cad_runtime::runtime_config::RuntimeConfig::from_env().polygonizer_legacy) {
        return Err("legacy_requested");
    }
    if segments.len() > MAX_INPUT {
        return Err("input_limit");
    }
    // Computing the Z range of a polyline visits all vertices. Check it once per row.
    let mut rows = rustc_hash::FxHashSet::default();
    for segment in segments {
        let origin = segment.origin.ok_or("missing_origin")?;
        let row = origin.chord[0];
        let entity = scene.entities.get(row).ok_or("missing_origin")?;
        if entity.etype == "SPLINE" {
            let interval = origin
                .spline_parameters(scene)
                .ok_or("missing_spline_interval")?;
            let [start, end] = interval.local;
            if !segment.is_approx
                || !start.is_finite()
                || !end.is_finite()
                || start == end
                || !interval.parameters.iter().all(|t| t.is_finite())
                || interval.parameters[0] == interval.parameters[1]
            {
                return Err("invalid_spline_interval");
            }
        } else if segment.is_approx {
            return Err("modified_edge");
        }
        if !rows.insert(row) {
            continue;
        }
        if entity.handle == 0
            || !matches!(
                entity.etype.as_str(),
                "LINE" | "ARC" | "ELLIPSE" | "LWPOLYLINE" | "POLYLINE" | "SPLINE"
            )
        {
            return Err("unsupported_source");
        }
    }
    plane(
        rows.into_iter()
            .map(|row| scene.entities[row].source_z_bounds()),
    )
}

// Group only spatially independent components. Nested or touching envelopes
// stay together, so batching cannot turn a hole into an isolated exterior.
fn spatial_groups(
    edges: impl Iterator<Item = usize> + Clone,
    nodes: &[[f64; 2]],
    pairs: &[(usize, usize)],
    components: &[usize],
) -> Vec<Vec<usize>> {
    let mut ids = FxHashMap::default();
    let mut boxes: Vec<[f64; 4]> = Vec::new();
    for id in edges.clone() {
        let (u, v) = pairs[id];
        let i = *ids.entry(components[u]).or_insert_with(|| {
            let [x, y] = nodes[u];
            boxes.push([x, y, x, y]);
            boxes.len() - 1
        });
        let b = &mut boxes[i];
        for [x, y] in [nodes[u], nodes[v]] {
            b[0] = b[0].min(x);
            b[1] = b[1].min(y);
            b[2] = b[2].max(x);
            b[3] = b[3].max(y);
        }
    }
    let groups = partition_disjoint_bbox_components(&boxes, 0.);
    let mut ownership = vec![0; boxes.len()];
    for (i, group) in groups.iter().enumerate() {
        for &member in group {
            ownership[member] = i;
        }
    }
    let mut bins = vec![Vec::new(); groups.len()];
    for id in edges {
        bins[ownership[ids[&components[pairs[id].0]]]].push(id);
    }
    bins
}

fn batches(
    edges: Vec<usize>,
    nodes: &[[f64; 2]],
    pairs: &[(usize, usize)],
    components: &[usize],
) -> Check<Vec<Vec<usize>>> {
    if edges.len() <= MAX_EDGES {
        return Ok(vec![edges]);
    }
    let bins = spatial_groups(edges.iter().copied(), nodes, pairs, components);
    let groups = bins.len();
    // Pack independent groups to keep execution overhead bounded.
    let mut batches: Vec<Vec<usize>> = vec![];
    for mut bin in bins {
        if let Some(last) = batches
            .last_mut()
            .filter(|b| b.len() + bin.len() <= MAX_EDGES)
        {
            last.append(&mut bin);
        } else {
            batches.push(bin);
        }
    }
    crate::cad_trace!("topo.polygonizer_batches","groups"=>groups,
        "batch_edges"=>batches.iter().map(Vec::len).collect::<Vec<_>>());
    Ok(batches)
}

// Retry only independent groups. Bound repeated scans of the shared graph,
// including the case of many tiny disconnected rings.
#[allow(clippy::too_many_arguments)]
pub(super) fn retry(
    scene: &NormalizedScene,
    height: Check<f64>,
    reason: &'static str,
    nodes: &[[f64; 2]],
    pairs: &[(usize, usize)],
    components: &[usize],
    alive: &[bool],
    origins: &EdgeOrigins,
    accepted: &mut Vec<(usize, StitchedCycleLocal)>,
    solve: impl Fn(f64, &[bool], usize) -> Check<Vec<(usize, StitchedCycleLocal)>>,
) -> Check<Vec<usize>> {
    if pairs.len() > MAX_INPUT || nodes.len() > 2 * MAX_INPUT
        || matches!(reason, "polygonizer_memory" | "polygonizer_limit")
    {
        return Ok(Vec::new());
    }
    let Ok(_lease) = crate::memory_budget::reserve("polygonizer groups", pairs.len() * 512) else {
        return Ok(Vec::new());
    };
    let mut edges = (0..pairs.len()).filter(|&id| alive[id]);
    let first = components[pairs[edges.next().ok_or("missing_component")?].0];
    if !edges.any(|id| components[pairs[id].0] != first) {
        return Ok(Vec::new());
    }
    let edges = (0..pairs.len()).filter(|&id| alive[id]);
    let mut groups = spatial_groups(edges, nodes, pairs, components);
    if groups.len() < 2 {
        return Ok(Vec::new());
    }
    let total = groups.len();
    groups.retain(|g| g.len() <= MAX_EDGES);
    groups.sort_by_key(|g| std::cmp::Reverse(g.len()));
    let limit = (8 * MAX_INPUT / pairs.len().max(nodes.len())).min(64);
    crate::cad_trace!("topo.polygonizer_retry", "groups"=>total,
        "oversize"=>total-groups.len(), "over_budget"=>groups.len().saturating_sub(limit));
    let mut selected = Vec::new();
    let mut mask = vec![false; pairs.len()];
    let mut heights = FxHashMap::default();
    for group in groups.into_iter().take(limit) {
        crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
        let z = height.or_else(|_| group_plane(scene, &group, origins, &mut heights));
        for &id in &group { mask[id] = true; }
        let result = z.and_then(|z| solve(z, &mask, group.len()));
        for &id in &group { mask[id] = false; }
        crate::cad_trace!("topo.polygonizer_group", "edges"=>group.len(),
            "z"=>z.ok(), "reason"=>result.as_ref().err(), "faces"=>result.as_ref().ok().map(Vec::len));
        match result {
            Ok(faces) => {
                accepted.extend(faces);
                selected.extend(group);
            }
            Err("cancelled") => return Err("cancelled"),
            Err("polygonizer_memory" | "polygonizer_limit") => break,
            Err(_) => {}
        }
    }
    Ok(selected)
}

fn group_plane(
    scene: &NormalizedScene,
    group: &[usize],
    origins: &EdgeOrigins,
    heights: &mut FxHashMap<usize, Option<[f64; 2]>>,
) -> Check<f64> {
    // All original segments passed the source and interval checks before
    // source_plane reported a height conflict. Include every coincident row.
    plane(group.iter().flat_map(|&id| {
        origins.primary[id].iter().chain(origins.extra.get(&id).into_iter().flatten())
    }).map(|src| {
        let row = src.chord[0];
        *heights.entry(row).or_insert_with(|| scene.entities[row].source_z_bounds())
    }))
}

// Seed only an unambiguous T stem. Follow it across subdivisions and
// straight continuations, never across the exterior of the component.
pub(super) fn partitions(
    nodes: &[[f64; 2]],
    members: impl Iterator<Item = usize>,
    outgoing: &[Vec<usize>],
    dest: impl Fn(usize) -> usize,
    exterior: impl Fn(usize) -> bool,
    marked: &mut [bool],
) -> Vec<usize> {
    let mut touched = Vec::new();
    let mut queue = VecDeque::new();
    let direction = |u: usize, v: usize| {
        let x = nodes[v][0] - nodes[u][0];
        let y = nodes[v][1] - nodes[u][1];
        let len = x.hypot(y);
        (len > cad_kernel::ScaleContext::segment_zero_eps(nodes[u], nodes[v]))
            .then(|| [x / len, y / len])
    };
    for u in members {
        let &[a, b, c] = outgoing[u].as_slice() else {
            continue;
        };
        let [Some(da), Some(db), Some(dc)] = [a, b, c].map(|he| direction(u, dest(he))) else {
            continue;
        };
        let mut stems = [(da, db, c), (da, dc, b), (db, dc, a)]
            .into_iter()
            .filter(|(l, r, _)| l[0] * r[0] + l[1] * r[1] < -0.999);
        let Some((_, _, he)) = stems.next() else {
            continue;
        };
        let id = he / 2;
        if stems.next().is_none() && !exterior(id) && !marked[id] {
            marked[id] = true;
            touched.push(id);
            queue.extend([he, he ^ 1]);
        }
    }
    while let Some(incoming) = queue.pop_front() {
        let u = dest(incoming ^ 1);
        let v = dest(incoming);
        let degree = outgoing[v].len();
        if degree == 3 {
            continue;
        }
        let dir = direction(u, v);
        for &he in &outgoing[v] {
            let id = he / 2;
            let w = dest(he);
            if w == u || exterior(id) || marked[id] {
                continue;
            }
            if degree != 2 {
                let Some([ux, uy]) = dir else { continue };
                let dx = nodes[w][0] - nodes[v][0];
                let dy = nodes[w][1] - nodes[v][1];
                let length = dx.hypot(dy);
                if !(length > cad_kernel::ScaleContext::segment_zero_eps(nodes[v], nodes[w])
                    && (ux * dx + uy * dy) / length > 0.999)
                {
                    continue;
                }
            }
            marked[id] = true;
            touched.push(id);
            queue.push_back(he);
        }
    }
    touched
}

// Each step across a partition has zero cost in the CAD dual graph.
// A cell connected this way to a boundary face has depth one. An odd
// residual vertex rules out an Eulerian shell in its own component only.
fn verify_interior(
    walks: &[(usize, Vec<usize>)],
    nodes: &[[f64; 2]],
    pairs: &[(usize, usize)],
    used: &[u8],
    through: &[bool],
    components: &[usize],
) -> Check<usize> {
    let mut candidates = Vec::new();
    for (i, (_, walk)) in walks.iter().enumerate() {
        if walk.iter().all(|&he| {
            let (u, v) = pairs[he / 2];
            used[he / 2] == 3 && !through[u] && !through[v]
        }) {
            candidates.push(i);
        }
    }
    if candidates.is_empty() {
        return Ok(0);
    }
    let _lease = crate::memory_budget::reserve(
        "polygonizer partitions",
        nodes.len() * 48 + pairs.len() * 112 + walks.len() * 48,
    )
    .map_err(|_| "polygonizer_memory")?;
    let mut outgoing = vec![Vec::new(); nodes.len()];
    let dest = |he: usize| {
        let (u, v) = pairs[he / 2];
        if he & 1 == 0 {
            v
        } else {
            u
        }
    };
    for (id, &(u, v)) in pairs.iter().enumerate() {
        if used[id] != 0 {
            outgoing[u].push(2 * id);
            outgoing[v].push(2 * id + 1);
        }
    }
    // Preserve the propagation order at coincident branches on both paths.
    for (u, rays) in outgoing.iter_mut().enumerate() {
        if rays.len() >= 3 {
            rays.sort_unstable_by(|&a, &b| {
                cmp_polar_dir(nodes[u], nodes[dest(a)], nodes[dest(b)]).then_with(|| a.cmp(&b))
            });
        }
    }
    let mut marked = vec![false; pairs.len()];
    partitions(
        nodes,
        0..nodes.len(),
        &outgoing,
        dest,
        |id| used[id] != 3,
        &mut marked,
    );
    let mut odd = vec![false; nodes.len()];
    for (u, rays) in outgoing.iter().enumerate() {
        if rays.iter().filter(|he| !marked[**he / 2]).count() % 2 != 0 {
            odd[components[u]] = true;
        }
    }
    let outside = walks.len();
    let mut dual = UnionFind::new(outside + 1);
    let mut neighbor = vec![None; pairs.len()];
    for (i, (_, walk)) in walks.iter().enumerate() {
        for &he in walk {
            let id = he / 2;
            if used[id] != 3 {
                dual.union(i, outside);
            } else if marked[id] {
                if let Some(j) = neighbor[id].replace(i) {
                    dual.union(i, j);
                }
            }
        }
    }
    for &i in &candidates {
        if !odd[walks[i].0] && !dual.equiv(i, outside) {
            return Err("inner_cell");
        }
    }
    Ok(candidates.len())
}

// Only over-budget, spatially inseparable groups need a shorter input.
// Keep directed source edges for every library line, including its endpoints.
struct StraightRuns {
    steps: Vec<usize>,
    offsets: Vec<usize>,
}

impl StraightRuns {
    fn collect(
        batch: &[usize],
        nodes: &[[f64; 2]],
        pairs: &[(usize, usize)],
        degree: &[u16],
        metas: &[EdgeCurveMeta],
    ) -> Check<Self> {
        let mut rays = vec![[usize::MAX; 2]; nodes.len()];
        for &id in batch {
            let (u, v) = pairs[id];
            for (node, he) in [(u, 2 * id), (v, 2 * id + 1)] {
                if degree[node] == 2 {
                    let r = &mut rays[node];
                    r[usize::from(r[0] != usize::MAX)] = he;
                }
            }
        }
        let start = |he: usize| {
            let (u, v) = pairs[he / 2];
            if he & 1 == 0 { u } else { v }
        };
        for (node, r) in rays.iter_mut().enumerate() {
            if r[1] == usize::MAX {
                *r = [usize::MAX; 2];
                continue;
            }
            let [a, b] = *r;
            let p = nodes[start(a ^ 1)];
            let q = nodes[start(b ^ 1)];
            let m = nodes[node];
            if [a, b].iter().any(|he| {
                let meta = &metas[he / 2];
                meta.is_approx || meta.has_curve || meta.src_arc_uv.is_some() || meta.endpoint_moved
            }) || !((p < m && m < q) || (q < m && m < p))
                || orient2d_pt(p.into(), m.into(), q.into()) != 0.
            {
                *r = [usize::MAX; 2];
            }
        }
        let mut steps = Vec::with_capacity(batch.len());
        let mut offsets = vec![0usize];
        for &edge in batch {
            for mut he in [2 * edge, 2 * edge + 1] {
                let first = start(he);
                if rays[first][0] != usize::MAX { continue; }
                // Visit each run once in increasing coordinate order.
                if nodes[first] >= nodes[start(he ^ 1)] { continue; }
                if offsets.len() > MAX_EDGES { return Err("graph_limit"); }
                loop {
                    steps.push(he);
                    let next = start(he ^ 1);
                    let [a, b] = rays[next];
                    if a == usize::MAX { break; }
                    he = if a == (he ^ 1) { b } else { a };
                }
                offsets.push(steps.len());
            }
        }
        if steps.len() != batch.len() { return Err("incomplete_runs"); }
        Ok(Self { steps, offsets })
    }

    fn path(&self, id: usize) -> Check<&[usize]> {
        let &end = self.offsets.get(id + 1).ok_or("invalid_edge")?;
        Ok(&self.steps[self.offsets[id]..end])
    }
}

// The library receives one id per merged edge. EdgeOrigins retains the full
// list of coincident contributions, including their original parameter ranges.
#[allow(clippy::too_many_arguments)]
pub(super) fn faces<T>(
    scene: &NormalizedScene,
    z: f64,
    integrated: Option<&spline_nodes::Precision>,
    nodes: &[[f64; 2]],
    pairs: &[(usize, usize)],
    alive: &[bool],
    alive_count: usize,
    components: &[usize],
    metas: &[EdgeCurveMeta],
    origins: &EdgeOrigins,
    layers: &[String],
    coincident: &FxHashMap<usize, Vec<u32>>,
    v_layer: Option<u32>,
    eps_area: f64,
    emit: impl Fn(usize, StitchedCycleLocal) -> T,
) -> Check<Vec<T>> {
    if pairs.len() > MAX_INPUT || nodes.len() > 2 * MAX_INPUT {
        return Err("graph_limit");
    }
    crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
    let workspace = alive_count.min(MAX_EDGES) * 4096
        + nodes.len() * 16
        + 2 * pairs.len()
        + alive_count.saturating_sub(MAX_EDGES) * 1024;
    let _lease = crate::memory_budget::reserve("line polygonizer", workspace)
        .map_err(|_| "polygonizer_memory")?;
    let mut degree = vec![0_u16; nodes.len()];
    let mut split_splines = Vec::new();
    let mut shared_curves = 0usize;
    let mut edges = Vec::with_capacity(alive_count);
    let coord = |i: usize| Coord3D::new(nodes[i][0], nodes[i][1], z);
    for (id, &(a, b)) in pairs.iter().enumerate() {
        if !alive[id] {
            continue;
        }
        let meta = &metas[id];
        if meta.endpoint_moved && !origins.moved.contains_key(&id) {
            return Err("moved_endpoint");
        }
        let spline = meta.is_approx
            && meta.has_curve
            && meta.src_arc_uv.is_none()
            && origins.primary[id]
                .is_some_and(|s| integrated.is_some_and(|p| p.keys.contains(&s.chord)));
        let source = origins.primary[id].ok_or("missing_origin")?;
        if let Some(extra) = origins.extra.get(&id).filter(|_| meta.is_approx || meta.has_curve || meta.src_arc_uv.is_some()) {
            let is_spline = meta.src_arc_uv.is_none() && meta.is_approx;
            if meta.conflicting_geometry || meta.endpoint_moved
                || (is_spline && !extra.iter().all(|&other| spline_nodes::same_piece(scene, source, other)))
                || (!is_spline && (meta.is_approx || meta.src_arc_uv.is_none()))
            {
                crate::cad_trace!("topo.coincident_conflict","conflict"=>meta.conflicting_geometry,
                    "moved"=>meta.endpoint_moved,"approx"=>meta.is_approx,
                    "source"=>source,"other"=>extra.first(),"spline"=>is_spline);
                return Err(if is_spline { "ambiguous_spline" } else { "ambiguous_curve" });
            }
            shared_curves += 1;
        }
        if spline
            && (!meta.delta_area_uv.is_finite()
                || !meta.exact_len.is_finite()
                || meta.exact_len <= 0.)
        {
            return Err("ambiguous_spline");
        }
        if !spline && meta.is_approx && !meta.has_curve && meta.src_arc_uv.is_none() {
            let interval = source.interval;
            if interval != [0., 1.] && interval != [1., 0.] {
                split_splines.push(a);
            }
        }
        if !spline && (meta.has_curve || meta.src_arc_uv.is_some()) {
            let arc = meta.src_arc_uv.ok_or("missing_arc")?;
            if !meta.has_curve
                || !meta.exact_len.is_finite()
                || meta.exact_len <= 0.
                || !meta.delta_area_uv.is_finite()
                || !arc.det().is_finite()
                || arc.det() == 0.
                || !arc.start.is_finite()
                || !arc.sweep.is_finite()
                || arc.sweep == 0.
            {
                return Err("invalid_arc");
            }
        }
        for i in [a, b] {
            degree[i] += 1;
        }
        edges.push(id);
    }
    // A corner shared by separate shells is not proof of a through crossing.
    // Keep only the nodes certified by both pairs of source intervals.
    let mut through = vec![false; nodes.len()];
    if degree.contains(&4) {
        let mut rays = FxHashMap::<usize, ([usize; 4], usize)>::default();
        for (id, &(a, b)) in pairs.iter().enumerate().filter(|(id, _)| alive[*id]) {
            for (node, he) in [(a, 2 * id), (b, 2 * id + 1)] {
                if degree[node] == 4 {
                    let (outgoing, count) = rays.entry(node).or_default();
                    outgoing[*count] = he;
                    *count += 1;
                }
            }
        }
        for (node, (mut outgoing, count)) in rays {
            debug_assert_eq!(count, 4);
            let dest = |he: usize| {
                let (a, b) = pairs[he / 2];
                nodes[if he % 2 == 0 { b } else { a }]
            };
            outgoing.sort_unstable_by(|&a, &b| {
                cmp_polar_dir(nodes[node], dest(a), dest(b)).then_with(|| a.cmp(&b))
            });
            through[node] = origins.crosses(outgoing);
        }
    }
    // Check Euler's bounded face count E - V + 1 for each component.
    #[derive(Default)]
    struct Component {
        remaining: isize,
        through: bool,
        branch: bool,
        nested: bool,
    }
    let mut checks = FxHashMap::<usize, Component>::default();
    for (id, &d) in degree.iter().enumerate() {
        if d == 0 {
            continue;
        }
        let root = components[id];
        let check = checks.entry(root).or_default();
        // The root is the one vertex excluded by the +1 in Euler's formula.
        check.remaining -= isize::from(id != root);
        check.through |= through[id];
        check.branch |= d >= 3 && !through[id];
    }
    for node in split_splines {
        let check = checks
            .get(&components[node])
            .ok_or("missing_component")?;
        if !check.through || check.branch {
            return Err("split_spline");
        }
    }
    for &id in &edges {
        let root = components[pairs[id].0];
        checks.get_mut(&root).ok_or("missing_component")?.remaining += 1;
    }
    let mut used = vec![0_u8; pairs.len()];
    let mut hole_sides = vec![0_u8; pairs.len()];
    let mut holes = 0usize;
    let mut walks = Vec::new();
    let mut stamp = vec![0_u32; nodes.len()];
    let mut generation = 0;
    for batch in batches(edges, nodes, pairs, components)? {
        crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
        let start = |he: usize| {
            let (u, v) = pairs[he / 2];
            if he & 1 == 0 { u } else { v }
        };
        let runs = (batch.len() > MAX_EDGES)
            .then(|| StraightRuns::collect(&batch, nodes, pairs, &degree, metas))
            .transpose()?;
        let lines = if let Some(runs) = &runs {
            crate::cad_trace!("topo.polygonizer_runs", "edges"=>batch.len(),
                "lines"=>runs.offsets.len() - 1);
            runs.offsets.windows(2).enumerate().map(|(i, range)| {
                let u = start(runs.steps[range[0]]);
                let v = start(runs.steps[range[1] - 1] ^ 1);
                Line3D::new(coord(u), coord(v), i as u32 + 1)
            }).collect()
        } else {
            batch.into_iter().map(|id| {
                let (a, b) = pairs[id];
                Line3D::new(coord(a), coord(b), id as u32 + 1)
            }).collect()
        };
        let result = run(lines)?;
        if !result.cut_edges.is_empty() || !result.dangles.is_empty() || result.polygons.is_empty()
        {
            return Err("component_or_face_count");
        }
        for face in result.polygons {
            if face.interiors.len() != face.interiors_ids.len() {
                return Err("missing_hole_ids");
            }
            let mut reported = face
                .provenance
                .ok_or("missing_provenance")?
                .boundary_line_ids;
            reported.sort_unstable();
            let mut expected: Vec<_> = face
                .exterior_ids
                .iter()
                .chain(face.interiors_ids.iter().flatten())
                .copied()
                .map(u64::from)
                .collect();
            expected.sort_unstable();
            if expected != reported {
                return Err("incomplete_provenance");
            }
            let mut shell = None;
            let rings = std::iter::once((face.exterior, face.exterior_ids))
                .chain(face.interiors.into_iter().zip(face.interiors_ids));
            for (points, ids) in rings {
                let hole = shell.is_some();
                if ids.len() < 3 || points.len() != ids.len() + 1 || points.first() != points.last()
                {
                    return Err("invalid_ring");
                }
                let mut walk = Vec::with_capacity(ids.len());
                generation += 1;
                for (&id, pair) in ids.iter().zip(points.windows(2)) {
                    let edge = id.checked_sub(1).ok_or("invalid_edge")? as usize;
                    let single = [2 * edge];
                    let path = if let Some(runs) = &runs {
                        runs.path(edge)?
                    } else {
                        if !alive.get(edge).copied().ok_or("invalid_edge")? {
                            return Err("discarded_edge");
                        }
                        &single
                    };
                    let u = start(path[0]);
                    let v = start(path[path.len() - 1] ^ 1);
                    let reverse = if pair[0] == coord(u) && pair[1] == coord(v) {
                        false
                    } else if pair[0] == coord(v) && pair[1] == coord(u) {
                        true
                    } else {
                        return Err("extra_split_or_moved_edge");
                    };
                    if reverse {
                        walk.extend(path.iter().rev().map(|he| he ^ 1));
                    } else {
                        walk.extend_from_slice(path);
                    }
                }
                for &he in &walk {
                    let node = start(he);
                    if stamp[node] == generation {
                        return Err("pinch");
                    }
                    stamp[node] = generation;
                }
                let area = signed_walk_area(walk.iter().map(|&he| nodes[start(he)]));
                if !area.is_finite() || area.abs() <= eps_area {
                    return Err("area_threshold");
                }
                if (area < 0.) != hole {
                    walk.reverse();
                    for he in &mut walk {
                        *he ^= 1;
                    }
                }
                let root = components[start(walk[0])];
                if let Some(parent) = shell {
                    // A pinched hole needs the CAD dual-depth decision. For a
                    // disconnected island the same boundary must reappear in
                    // reverse on its own bounded faces, exactly once.
                    if root == parent {
                        return Err("complex_junction");
                    }
                    let owner = checks.get_mut(&root).ok_or("missing_component")?;
                    if owner.nested {
                        return Err("multiple_hole_owners");
                    }
                    owner.nested = true;
                    holes += 1;
                    for he in walk {
                        let edge = he / 2;
                        if hole_sides[edge] != 0 {
                            return Err("repeated_hole_edge");
                        }
                        hole_sides[edge] = 1 << (he & 1);
                    }
                    continue;
                }
                shell = Some(root);
                for &he in &walk {
                    let mask = 1 << (he & 1);
                    if used[he / 2] & mask != 0 {
                        return Err("repeated_directed_edge");
                    }
                    used[he / 2] |= mask;
                }
                // Match the first surviving directed edge used by legacy loop pagination.
                let first = walk
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, he)| **he)
                    .ok_or("empty_face_walk")?
                    .0;
                walk.rotate_left(first);
                checks.get_mut(&root).ok_or("missing_component")?.remaining -= 1;
                walks.push((root, walk));
            }
        }
    }
    if checks.values().any(|check| check.remaining != 0) {
        return Err("component_or_face_count");
    }
    if used
        .iter()
        .zip(alive)
        .any(|(&mask, &keep)| (mask != 0) != keep)
    {
        return Err("missing_boundary");
    }
    if holes > 0 {
        for (id, &(u, _)) in pairs.iter().enumerate() {
            if alive[id] && checks[&components[u]].nested && (used[id] ^ hole_sides[id]) != 3 {
                return Err("incomplete_hole_boundary");
            }
        }
    }
    let interior = verify_interior(&walks, nodes, pairs, &used, &through, components)?;
    walks.sort_unstable_by_key(|(root, walk)| (*root, walk[0]));
    let mut cycles = Vec::with_capacity(walks.len());
    let mut vertices = Vec::new();
    let mut steps = Vec::new();
    for (root, walk) in walks {
        vertices.clear();
        steps.clear();
        for he in walk {
            let id = he / 2;
            vertices.push(if he & 1 == 0 {
                pairs[id].0
            } else {
                pairs[id].1
            });
            steps.push(metas[id].step(id, he & 1 != 0));
        }
        // Each expanded ring already passed the pinch check above.
        let cycle = emit_simple_face(
            &vertices, &steps, nodes, layers, coincident, origins, v_layer, eps_area,
        ).ok_or("invalid_shell")?;
        let moved = steps.iter().filter(|step| step.endpoint_moved).count();
        if cycle.origins.cluster.as_ref().map_or(0, |c| c.moved_edges) != moved
            || cycle.used_approx != (moved > 0 || steps.iter().any(|step| step.is_approx))
            || (steps.iter().any(|step| step.has_curve) && cycle.exact_area.is_none())
        {
            return Err("approximate_face");
        }
        cycles.push(emit(root, cycle));
    }
    crate::cad_trace!("topo.polygonizer_verified", "edges" => alive_count,
        "shared_curves" => shared_curves,
        "nested" => holes, "interior" => interior,
        "max_degree" => degree.iter().max().copied().unwrap_or(0),
        "unpaired_junctions" => degree.iter().zip(&through)
            .filter(|(d, cross)| **d >= 4 && !**cross).count());
    Ok(cycles)
}
