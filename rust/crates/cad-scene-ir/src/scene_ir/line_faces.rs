//! Independent LINE walks in scene XY. Nested components may overlap.
//! Never feed this sum into measured net area or the closed-loop cache.
use super::*;
use serde_json::{json, Value};

#[derive(Default)]
pub struct Options {
    pub include_nonplot_layers: bool,
    pub include_occluded: bool,
    pub details: bool,
    pub no_vertices: bool,
    pub offset: usize,
    pub limit: usize,
}

pub fn report(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    opts: &Options,
) -> Result<Value, String> {
    let bbox = bbox.map(normalize_bbox);
    let indices: Vec<_> = scene
        .entities
        .iter()
        .enumerate()
        .filter(|(_, e)| e.etype == "LINE" && bbox.is_none_or(|b| boxes_intersect(e.bbox, b)))
        .map(|(i, _)| i)
        .collect();
    let bytes = estimate_loop_workspace(indices.iter().map(|&i| &scene.entities[i]), false);
    let _budget = crate::memory_budget::reserve("line faces", bytes)?;
    let inputs = collect_scene_area_inputs(
        scene,
        Some(indices),
        &AreaCollectScope {
            layers,
            frozen_layers: None,
            norm_bbox: bbox,
            include_nonplot_layers: opts.include_nonplot_layers,
            include_occluded: opts.include_occluded,
        },
    );
    let mut reasons = collect_scene_input_degradations(scene);
    if scene.cycle_refs_count > 0 && scene.invalid_entities_skipped == 0 {
        reasons.push("skipped_scene_inputs".into());
    }
    let med = median_text_height_world(scene);
    let mut total = 0usize;
    let mut sum = 0.;
    let mut review_count = 0usize;
    let mut stable_area = 0.;
    let mut faces = Vec::new();
    let mut spaces = Vec::new();
    let mut buckets: Vec<_> = inputs.by_space.into_iter().collect();
    buckets.sort_by(|a, b| a.0.cmp(&b.0));
    for (space, bucket) in buckets {
        let lines = bucket.open_segments;
        let result = stitch::line_faces(scene, &lines, scene.space_scale(&space), med);
        reasons.extend(result.reasons);
        if result.any_step_trunc {
            reasons.push("loop_cycle_step_limit_reached".into());
        }
        if result.processed != lines.len() {
            reasons.push("line_below_local_precision".into());
        }
        let start = total;
        for face in result.stitched {
            if let Some(b) = bbox {
                let (ex, ey) = bbox_axis_eps(b);
                if !bbox_from_points(&face.pts)
                    .is_some_and(|bb| bbox_contained_in_axes(bb, b, ex, ey))
                {
                    continue;
                }
            }
            let area = contour_signed_area(&face.pts);
            if !area.is_finite() || area <= 0. {
                reasons.push("invalid_line_face_area".into());
                continue;
            }
            let index = total;
            total += 1;
            sum += area;
            // A thin walk can change orientation under endpoint rounding.
            // This diagnostic must never erase the raw cycle or its sources.
            let width = 2. * area / polyline_perimeter(&face.pts, true);
            let review = width <= face.line_resolution;
            if review {
                review_count += 1;
            } else {
                stable_area += area;
            }
            if !opts.details
                || index < opts.offset
                || (opts.limit != 0 && faces.len() >= opts.limit)
            {
                continue;
            }
            let sources: Vec<_> = face
                .origins
                .edges
                .iter()
                .map(|(edge, src)| {
                    let entity = &scene.entities[src.chord[0]];
                    json!({"edge": edge, "chord": src.chord, "interval": src.interval,
                    "source_document_id": entity.source_document_id, "handle": entity.handle_hex,
                    "insert_handle_path": entity.insert_handle_path, "layer": entity.layer})
                })
                .collect();
            let mut row = json!({"index": index, "space": space, "area": area,
                "edge_count": face.pts.len(), "sources": sources,
                "needs_review": review, "local_resolution": face.line_resolution,
                "twice_area_over_perimeter": width});
            if !opts.no_vertices {
                row["vertices"] = json!(face.pts);
            }
            faces.push(row);
        }
        spaces.push(
            json!({"space": space, "lines": lines.len(), "processed": result.processed,
            "faces": total - start}),
        );
    }
    if !sum.is_finite() {
        reasons.push("line_face_area_overflow".into());
    }
    reasons.sort();
    reasons.dedup();
    let mut out = json!({"scope":"scene_xy_line_only", "area_basis":"bounded_walks_before_holes",
        "complete": reasons.is_empty(), "reasons": reasons, "spaces": spaces,
        "total": total, "area_sum": reasons.is_empty().then_some(sum),
        "review_count": review_count, "stable_total": total - review_count,
        "stable_area_sum": reasons.is_empty().then_some(stable_area)});
    if opts.details {
        let next = opts.offset.saturating_add(faces.len());
        out["offset"] = json!(opts.offset);
        out["returned"] = json!(faces.len());
        out["next_offset"] = json!((next < total).then_some(next));
        out["faces"] = Value::Array(faces);
    }
    Ok(out)
}
