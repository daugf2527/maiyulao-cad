//! Closed source boundaries and rings reconstructed from linework share
//! geometry only when they have exactly the same cyclic vertex sequence.
use super::{ObstacleSegment, RingSources};
use std::collections::{BTreeMap, HashSet};

type Island = (Vec<[f64; 2]>, RingSources);

fn key(p: [f64; 2]) -> [u64; 2] {
    p.map(|v| if v == 0. { 0 } else { v.to_bits() })
}

pub(super) fn unique(inputs: Vec<Island>) -> Vec<Island> {
    let mut rings: BTreeMap<Vec<[u64; 2]>, Island> = BTreeMap::new();
    let count = inputs.len();
    for (mut points, mut sources) in inputs {
        if points.len() > 1 && points.first() == points.last() && sources.edges.is_empty() {
            points.pop();
        }
        let n = points.len();
        if n < 3 {
            continue;
        }
        let (offset, reverse) = cad_kernel::sort_order::canonical_start(
            n,
            true,
            |i| key(points[i]),
            |i| key(points[n - 1 - i]),
        );
        if reverse {
            points.reverse();
        }
        points.rotate_left(offset);
        for edge in &mut sources.edges {
            if reverse {
                // Traversing the old end first makes it the new outgoing vertex.
                edge.edge = n - 1 - (edge.edge + 1) % n;
                edge.interval.reverse();
            }
            edge.edge = (edge.edge + n - offset) % n;
        }
        let canonical = points.iter().copied().map(key).collect();
        let (_, combined) = rings
            .entry(canonical)
            .or_insert_with(|| (points, RingSources::default()));
        combined.scene_rows.append(&mut sources.scene_rows);
        combined.edges.append(&mut sources.edges);
    }
    crate::cad_trace::emit(
        "rooms.islands",
        serde_json::json!({"inputs":count,"distinct":rings.len()}),
    );
    rings.into_values().collect()
}

/// Preserve the total admission cap. Don't spend it rediscovering isolated
/// closed contours and don't turn arbitrary subsets of a graph into faces.
pub(super) fn admit(
    segments: &mut Vec<ObstacleSegment>,
    cap: usize,
    margin: f64,
    existing: &[Island],
) -> Result<usize, crate::CadError> {
    if segments.len() <= cap && existing.is_empty() {
        return Ok(0);
    }
    let groups = crate::scene_ir::partition_by_bounds(segments.len(), 0., |i| {
        let (a, b, _) = segments[i];
        [
            a[0].min(b[0]) - margin,
            a[1].min(b[1]) - margin,
            a[0].max(b[0]) + margin,
            a[1].max(b[1]) + margin,
        ]
    });
    // A row can own several loops. Only exclude a whole connected component
    // when every directed edge already belongs to an admitted closed ring.
    let mut direct = HashSet::new();
    for (ring, source) in existing {
        if let Some(&id) = source.scene_rows.first() {
            for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                direct.insert((Some(id), key(a), key(b)));
            }
        }
    }
    let mut kept = Vec::with_capacity(cap.min(segments.len()));
    let mut dropped = 0;
    let mut redundant = 0;
    for group in groups {
        crate::cache_version::check_cancelled_typed()?;
        if group.len() < 3 {
            continue;
        }
        let closed = group.iter().all(|&i| {
            let (a, b, row) = segments[i];
            direct.contains(&(row, key(a), key(b)))
        });
        if closed {
            redundant += group.len();
        } else if group.len() <= cap - kept.len() {
            kept.extend(group.into_iter().map(|i| segments[i]));
        } else {
            dropped += group.len();
        }
    }
    crate::cad_trace::emit(
        "rooms.obstacle_budget",
        serde_json::json!({
            "inputs":segments.len(),"closed":redundant,"kept":kept.len(),"dropped":dropped,"cap":cap
        }),
    );
    *segments = kept;
    Ok(dropped)
}
