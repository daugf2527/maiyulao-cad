//! The control frame a spline-fit `POLYLINE` stores but does not show (#987). `diff` compares
//! the visible curve, and lists a pair whose frames differ under `representation_only_changes`.

use super::space_polyline::near;
use super::*;
use cad_kernel::entity_geom::polyline::{hidden_spline_frame, ocs_plane_matrix};

/// What one side of a compared pair hides.
pub(super) enum HiddenFrame {
    /// The frame of a polyline, where it lies in the drawing. Empty when there is none.
    Points(Vec<[f64; 2]>),
    /// A digest of the frames inside a block reference.
    Block(u64),
}

impl HiddenFrame {
    pub(super) fn of(
        e: &EntityType,
        eff_layer: &str,
        world: &cad_kernel::transform::Mat4,
        blocks: &BlockDigests,
    ) -> Self {
        if let Some(ins) = cad_kernel::as_insert(e) {
            return Self::Block(block_frames(blocks, &ins.block_name, eff_layer));
        }
        let plane = match e {
            EntityType::Polyline2D(p) => ocs_plane_matrix(world, p.normal, p.elevation),
            _ => None,
        };
        let place = |v: acadrust::Vector3| {
            let (x, y) = match &plane {
                Some(plane) => plane.apply_xy(v.x, v.y),
                None => world.apply_xyz_xy(v.x, v.y, v.z),
            };
            [x, y]
        };
        Self::Points(hidden_spline_frame(e).into_iter().map(place).collect())
    }

    /// Whether both sides hide the same frame, from either end.
    pub(super) fn same(&self, other: &Self, tol: f64) -> bool {
        match (self, other) {
            (Self::Points(a), Self::Points(b)) => {
                let same = |(p, q): (&[f64; 2], &[f64; 2])| near(p, q, tol);
                a.len() == b.len() && (a.iter().zip(b).all(same) || a.iter().rev().zip(b).all(same))
            }
            (Self::Block(a), Self::Block(b)) => a == b,
            _ => false,
        }
    }
}

fn block_frames(blocks: &BlockDigests, block_name: &str, layer: &str) -> u64 {
    blocks.hashes.get(&BlockDigests::key(block_name, layer)).map_or(0, |c| c.frames)
}

/// The digest of the frame one entity of a block hides, or of those in a nested block.
pub(super) fn block_child_frame(
    e: &EntityType,
    eff_layer: &str,
    blocks: &BlockDigests,
    q_step: f64,
) -> Option<u64> {
    if let Some(ins) = cad_kernel::as_insert(e) {
        return Some(block_frames(blocks, &ins.block_name, eff_layer)).filter(|&f| f != 0);
    }
    let q = |v: f64| (v * q_step).round() as i64;
    let mut frame: Vec<[i64; 2]> = hidden_spline_frame(e).iter().map(|v| [q(v.x), q(v.y)]).collect();
    // From either end, like the curve beside it.
    if frame.iter().rev().lt(frame.iter()) {
        frame.reverse();
    }
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    frame.iter().flatten().for_each(|&v| hash_i64(&mut h, v));
    (!frame.is_empty()).then(|| h.digest())
}

/// One digest for all frames of a block, whatever their order; 0 for none.
pub(super) fn combine_frames(mut frames: Vec<u64>) -> u64 {
    if frames.is_empty() {
        return 0;
    }
    frames.sort_unstable();
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    for frame in frames {
        hash_bytes(&mut h, &frame.to_le_bytes());
    }
    h.digest()
}

/// Name a pair that shows the same but hides another frame. Returns how many pairs that is, 0 or
/// 1, which counts even when the list is already full.
pub(super) fn note_frame_change(
    listed: &mut Vec<DiffItem>,
    a: &DiffEnt,
    b: &DiffEnt,
    tol: f64,
) -> usize {
    if a.hidden_frame.same(&b.hidden_frame, tol) {
        return 0;
    }
    if listed.len() >= DIFF_CHANGES_LIMIT {
        return 1;
    }
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    listed.push(DiffItem {
        status: "representation_only",
        entity_type: b.etype.to_string(),
        layer: b.layer.clone(),
        handle: b.handle.clone(),
        bbox: [r2(b.bbox.0), r2(b.bbox.1), r2(b.bbox.2), r2(b.bbox.3)],
        detail: "hidden spline control frame differs; the visible curve is the same".to_string(),
        source_handle: None,
    });
    1
}
