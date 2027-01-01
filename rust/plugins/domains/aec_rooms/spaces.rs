//! Keep projected rows in paper coordinates, with a physical scale per viewport.
use super::{
    compute_rooms_total_m2, decode_tarch_entities, extract_rooms_on_layers_with_budget,
    resolve_scene_unit_to_mm, AecRoomsBudget, RoomExtractContext, VirtualRoomsReport,
};
use crate::{scene_ir::NormalizedScene, CadError};
use acadrust::CadDocument;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Partition<'a> {
    pub space: &'a str,
    pub units: (f64, bool),
    pub rows: Vec<usize>,
    pub blocks: Vec<usize>,
}

// Differences of integer prefixes spend the original limit exactly once.
// Per-face limits stay local. MAX denotes an unbounded auxiliary graph.
fn share(b: AecRoomsBudget, start: usize, end: usize, total: usize) -> AecRoomsBudget {
    let take = |limit: u64| {
        let prefix = |n: usize| u128::from(limit) * n as u128 / total as u128;
        (prefix(end) - prefix(start)) as u64
    };
    let count = |n: usize| take(n as u64) as usize;
    AecRoomsBudget {
        max_cand_segments: count(b.max_cand_segments),
        max_aux_segments: if b.max_aux_segments == usize::MAX {
            usize::MAX
        } else {
            count(b.max_aux_segments)
        },
        max_graph_segments: count(b.max_graph_segments),
        max_step1_checks: take(b.max_step1_checks),
        max_wall_strips: count(b.max_wall_strips),
        max_step2_ops: take(b.max_step2_ops),
        max_candidate_faces: count(b.max_candidate_faces),
        max_containment_checks: take(b.max_containment_checks),
        max_overlay_work: take(b.max_overlay_work),
        max_clips_per_face: b.max_clips_per_face,
    }
}

pub(super) fn extract(
    doc: &CadDocument,
    scene: &NormalizedScene,
    ctx: &RoomExtractContext<'_>,
    budget: AecRoomsBudget,
) -> Result<VirtualRoomsReport, CadError> {
    let (base, inferred, scale_source, context_conflict) = resolve_scene_unit_to_mm(scene, ctx.pack, ctx.units);
    let mut groups = BTreeMap::<&str, Partition>::new();
    for (i, row) in scene.entities.iter().enumerate() {
        groups.entry(&row.space).or_default().rows.push(i);
    }
    for (i, row) in scene.block_instances.iter().enumerate() {
        groups.entry(&row.space).or_default().blocks.push(i);
    }
    if groups.is_empty() {
        groups.entry(&scene.active_layout).or_default();
    }
    let owned;
    let decoded = match ctx.predecoded_tarch {
        Some(t) => t,
        None => {
            owned = decode_tarch_entities(doc);
            &owned
        }
    };
    let model = scene.is_model_space;
    let scoped = RoomExtractContext {
        predecoded_tarch: model.then_some(decoded),
        ..*ctx
    };
    let mut result: Option<VirtualRoomsReport> = None;
    let mut start = 0;
    let total = scene.entities.len() + scene.block_instances.len();
    let has_viewport_groups = groups.keys().any(|s| s.contains(":VP"));
    for (space, mut group) in groups {
        // A paper layout contains both native paper entities and projected model
        // rows. When viewports exist, the layout bucket is annotation only and
        // must not compete with the viewport geometry.
        if has_viewport_groups && !space.contains(":VP") {
            continue;
        }
        crate::cache_version::check_cancelled_typed()?;
        let scale = scene.space_scales.get(space).copied().unwrap_or(1.);
        let unit = base / scale;
        if !unit.is_finite() || unit <= 0. {
            return Err(CadError::invalid_args(format!("invalid room scale for {space}")));
        }
        group.space = space;
        group.units = (unit, inferred);
        let end = start + group.rows.len() + group.blocks.len();
        let limits = if total == 0 { budget } else { share(budget, start, end, total) };
        start = end;
        let mut report = extract_rooms_on_layers_with_budget(doc, scene, &scoped, &group, limits)?;
        crate::cad_trace!("rooms.space", "space" => space, "scale" => scale, "unit_to_mm" => unit,
            "rows" => group.rows.len(), "blocks" => group.blocks.len(),
            "pairs" => report.wall_pairs_detected, "rooms" => report.virtual_rooms.len(),
            "overlay_budget" => limits.max_overlay_work);
        if !model {
            for room in &mut report.virtual_rooms {
                room.space = Some(space.to_owned());
            }
            for door in &mut report.door_openings {
                door.space = Some(space.to_owned());
            }
        }
        match &mut result {
            None => result = Some(report),
            Some(out) => {
                out.wall_pairs_detected += report.wall_pairs_detected;
                out.virtual_bridges_inserted += report.virtual_bridges_inserted;
                out.segments_filtered += report.segments_filtered;
                out.door_openings_truncated |= report.door_openings_truncated;
                out.degradation.merge(&report.degradation);
                out.door_openings.extend(report.door_openings);
                out.virtual_rooms.extend(report.virtual_rooms);
            }
        }
    }
    let mut out = result.ok_or_else(|| CadError::runtime("missing room partition"))?;
    if !model && !decoded.entities.is_empty() {
        out.degradation.push("virtual_rooms_unprojected_tarch_excluded".to_owned());
    }
    if context_conflict {
        out.degradation.push(crate::scene_ir::UNIT_CONTEXT_CONFLICT);
    }
    out.unit_to_mm = base;
    out.scale_source = scale_source;
    for (i, room) in out.virtual_rooms.iter_mut().enumerate() {
        room.id = i + 1;
    }
    if !out.virtual_rooms.is_empty() {
        (out.virtual_rooms_total_area_m2, out.area_m2_unavailable_reason) =
            compute_rooms_total_m2(&out.virtual_rooms, inferred);
    }
    Ok(out)
}
