//! Read-only differential run before gap repair, hole deduction or area filters.
use super::*;
use std::collections::BTreeMap;

// The XY comparison stays unchanged. A gap between conservative Z bounds
// rules out a spatial contact; intersecting bounds prove nothing.
fn depth_checks(bounds: &[Option<[f64; 2]>], data: &Value) -> Check<Value> {
    let mut separated = vec![];
    let mut unknown = 0;
    let mut unresolved = 0;
    let mut seen = std::collections::BTreeSet::new();
    let tol = data["tol"].as_f64().ok_or("missing_tolerance")?;
    for hit in data["hits"].as_array().ok_or("missing_hits")? {
        let mut ids: [usize; 2] =
            serde_json::from_value(hit["rows"].clone()).map_err(|_| "invalid_pair")?;
        ids.sort_unstable();
        if !seen.insert(ids) {
            continue;
        }
        let [i, j] = ids;
        let (Some(Some(a)), Some(Some(b))) = (bounds.get(i), bounds.get(j)) else {
            unknown += 1;
            continue;
        };
        let gap = a[0].max(b[0]) - a[1].min(b[1]);
        let magnitude = a.iter().chain(b).copied().map(f64::abs).fold(0., f64::max);
        if gap.is_finite() && gap > tol.max(512. * f64::EPSILON * magnitude) {
            separated.push(json!({"rows":ids,"z_gap_lower_bound":gap}));
        } else {
            unresolved += 1;
        }
    }
    Ok(json!({"separated":separated,"unresolved":unresolved,"missing":unknown,"pairs":seen.len()}))
}

// Replay only certified horizontal planes. Never use overlapping bounds as
// proof of coplanarity or discard a sloping edge and close a partial ring.
fn by_plane(entities: &[&SceneEntity], rows: &[usize], bounds: &[Option<[f64; 2]>],
            xy: &Value, frame: Option<PartitionFrame>) -> Check<Value> {
    let mut sorted = Vec::new();
    for (i, &bound) in bounds.iter().enumerate() {
        sorted.push((crate::scene_ir::polygonize::horizontal_height(bound)?, i));
    }
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut groups = vec![];
    let mut count = 0;
    for group in sorted.chunk_by(|a, b| a.0 == b.0) {
        let points = group.iter().map(|&(_, i)| entities[i]).collect::<Vec<_>>();
        let ids = group.iter().map(|&(_, i)| rows[i]).collect::<Vec<_>>();
        let replay;
        let data = if group.len() == rows.len() {
            xy
        } else {
            replay = partition_in(&points, frame)?;
            &replay
        };
        let mut faces = vec![];
        for f in data["faces"].as_array().ok_or("missing_faces")? {
            let mut sources = std::collections::BTreeSet::new();
            for id in f["source"].as_array().ok_or("no_sources")? {
                let edge = id
                    .as_u64()
                    .and_then(|v| v.checked_sub(1))
                    .ok_or("invalid_edge")?;
                let i = data["edges"][edge as usize]["row"]
                    .as_u64()
                    .ok_or("no_row")?;
                sources.insert(*ids.get(i as usize).ok_or("invalid_row")?);
            }
            if sources.is_empty() {
                return Err("no_sources");
            }
            faces.push(
                json!({"rows":sources,"area":f["area"],"spline_sampled":f["spline_sampled"]}),
            );
        }
        count += faces.len();
        groups.push(json!({"z":group[0].0,"rows":ids,"faces":faces}));
        #[cfg(feature = "polygonize-eval")]
        if let Some(engine) = data.get("polygonizer") {
            if let Some(last) = groups.last_mut() {
                last["polygonizer"] = engine["used"].clone();
            }
        }
    }
    Ok(json!({"status":"replayed","planes":groups,"face_count":count}))
}

fn signature(mut rows: Vec<usize>, area: f64) -> (Vec<usize>, f64) {
    rows.sort_unstable();
    rows.dedup();
    (rows, area)
}

// Keep one entry per contributor, including repeated edges. A chord fraction
// alone cannot be compared with a conic angle or a spline knot.
pub(super) fn walk_parameters(scene: &NormalizedScene, src: &EdgeSource) -> Option<Value> {
    let entity = scene.entities.get(src.chord[0])?;
    let n = entity.points.len().checked_sub(1)?;
    let i = src.chord[1];
    if i >= n || entity.closed {
        return None;
    }
    if let Some(arc) = entity.projected_arc.as_deref() {
        // Same eligibility as collect_scene_area_inputs, without a per-chord map.
        if entity.seg_curvatures.len() != n || !(entity.seg_curvatures[i].1 > 0.) {
            return None;
        }
        let chord = arc_sample_interval(*arc, i, n);
        return Some(json!({"parameters":src.arc_parameters(&chord)?, "basis":"angle"}));
    }
    if let Some(map) = &entity.spline_map {
        let mut interval = json!(src.spline_parameters(scene)?);
        interval["basis"] = json!(map.basis);
        return Some(interval);
    }
    (entity.etype == "LINE" && src.chord[1] == 0)
        .then(|| json!({"parameters":src.interval,"basis":"line"}))
}

pub(super) fn heights(scene: &NormalizedScene, rows: &[usize]) -> Vec<Option<[f64; 2]>> {
    rows.iter().map(|&i| scene.entities[i].source_z_bounds()).collect()
}

pub(super) fn source(e: &SceneEntity, row: usize, z_bounds: Option<[f64; 2]>) -> Value {
    json!({"row":row,"handle":e.handle_hex,"document":e.source_document_id,
           "path":e.insert_handle_path,"type":e.etype,"z_bounds":z_bounds})
}

pub(super) fn side_by_side(
    scene: &NormalizedScene,
    rows: &[usize],
    bounds: &[Option<[f64; 2]>],
    med: f64,
    audit: bool,
    frame: Option<PartitionFrame>,
) -> Check<Value> {
    let entities: Vec<_> = rows.iter().map(|&i| &scene.entities[i]).collect();
    let space = &entities[0].space;
    let input = collect_scene_area_inputs(
        scene,
        Some(rows.to_vec()),
        &AreaCollectScope {
            layers: &[],
            frozen_layers: None,
            norm_bbox: None,
            include_nonplot_layers: true,
            include_occluded: true,
        },
    );
    let bucket = input.by_space.get(space).ok_or("missing_open_input")?;
    let segments = &bucket.open_segments;
    if segments.len() > 4096 {
        return Err("segment_limit");
    }
    let mut seen = std::collections::BTreeSet::new();
    for seg in segments {
        seen.insert(seg.origin.ok_or("missing_origin")?.chord[0]);
    }
    if seen.len() != rows.len() {
        return Ok(
            json!({"status":"review","reason":"reconstructed_or_missing_input",
            "absent":rows.iter().filter(|r|!seen.contains(*r)).collect::<Vec<_>>(),
            "reconstructed":bucket.closed_contours.iter().map(|c| &c.rows).collect::<Vec<_>>()}),
        );
    }
    let skips = stitch::Skips::default();
    let (current, candidate) = cad_runtime::compute_pool::run_in_compute_pool(|| {
        rayon::join(
            || {
                stitch::stitch(
                    scene,
                    segments,
                    scene.space_scale(space),
                    med,
                    None,
                    false,
                    false,
                    audit.then_some(&skips),
                    None,
                )
            },
            || partition_in(&entities, frame),
        )
    });
    let data = candidate?;
    let incomplete = current.any_step_trunc
        || !current.reasons.is_empty()
        || current.processed != segments.len();
    let mut old = vec![];
    let mut walks = vec![];
    for face in current.stitched {
        let area = face.exact_area.unwrap_or_else(|| {
            let origin = face.pts[0];
            let local: Vec<_> = face
                .pts
                .iter()
                .map(|p| [p[0] - origin[0], p[1] - origin[1]])
                .collect();
            contour_signed_area(&local).abs()
        });
        if audit {
            let intervals: Vec<_> = face.origins.edges.iter()
                .map(|(_, source)| walk_parameters(scene, source))
                .collect();
            walks.push(json!({"area":area,"edges":face.origins.edges,"points":face.pts,
                "intervals":intervals}));
        }
        old.push(signature(
            face.origins.edges.iter().map(|(_, o)| o.chord[0]).collect(),
            area,
        ));
    }
    let edges = data["edges"].as_array().ok_or("missing_edges")?;
    let mut new = vec![];
    for face in data["faces"].as_array().ok_or("missing_faces")? {
        let mut ids = vec![];
        for id in face["source"].as_array().ok_or("missing_sources")? {
            let edge = id
                .as_u64()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| edges.get(i as usize))
                .ok_or("invalid_edge")?;
            ids.push(rows[edge["row"].as_u64().ok_or("missing_row")? as usize]);
        }
        new.push(signature(ids, face["area"].as_f64().ok_or("invalid_area")?));
    }
    for side in [&mut old, &mut new] {
        if side
            .iter()
            .any(|(ids, area)| ids.is_empty() || !area.is_finite() || *area <= 0.)
        {
            return Err("invalid_face");
        }
        side.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    }
    let sampled = data["faces"]
        .as_array()
        .ok_or("missing_faces")?
        .iter()
        .filter(|f| f["spline_sampled"] == true)
        .count();
    let reason = if incomplete {
        Some("incomplete_current")
    } else if sampled > 0 {
        Some("sampled_spline_area")
    } else {
        None
    };
    let status = if reason.is_some() {
        "review"
    } else if old.len() != new.len() {
        "face_count"
    } else if old.iter().zip(&new).any(|(a, b)| a.0 != b.0) {
        "face_sources"
    } else if new.is_empty() {
        "open"
    } else if old
        .iter()
        .zip(&new)
        .any(|(a, b)| (a.1 - b.1).abs() > 1e-7 * a.1.max(b.1))
    {
        "face_area"
    } else {
        "matched"
    };
    let mut output = json!({"status":status,"current":old,"candidate":new,
        "depth":depth_checks(bounds,&data)?,
        "horizontal_replay":by_plane(&entities,rows,bounds,&data,frame)
            .unwrap_or_else(|reason| json!({"status":"review","reason":reason})),
        "reason":reason,"sampled_spline_faces":sampled,
        "current_input":segments.len(),"current_processed":current.processed,
        "current_reasons":current.reasons,"current_truncated":current.any_step_trunc,
        "tee_joins":data["hits"].as_array().ok_or("missing_hits")?.iter().filter(|h|h["tee_roundoff"]==true).collect::<Vec<_>>(),
        "span_count":data["span_count"],"contact_records":data["hits"].as_array().map(Vec::len),
        "vertex_tolerance":data["vertex_tolerance"], "min_concentric_gap":data["min_concentric_gap"]});
    #[cfg(feature = "polygonize-eval")]
    {
        let engine = &data["polygonizer"];
        output["polygonizer"] = json!({"used":engine["used"],"reason":engine["reason"],
            "holes":engine["holes"].as_array().map(Vec::len)});
    }
    if audit {
        let mut lost = skips.log.into_inner().unwrap_or_else(|e| e.into_inner());
        if !lost.is_empty() {
            let keep = stitch::Skips {
                retain: true,
                ..Default::default()
            };
            let retained = stitch::stitch(
                scene,
                segments,
                scene.space_scale(space),
                med,
                None,
                false,
                false,
                Some(&keep),
                None,
            );
            let walks: Vec<_> = retained
                .stitched
                .iter()
                .map(|f| {
                    json!({"area":f.exact_area,
                "points":f.pts,"edges":f.origins.edges})
                })
                .collect();
            output["retained"] = json!({"processed":retained.processed,"truncated":retained.any_step_trunc,
                "reasons":retained.reasons,"walks":walks});
        }
        lost.sort_by_key(|(edge, _, _)| edge.chord);
        output["removed"] = json!(lost);
        output["walks"] = Value::Array(walks);
        output["geometry"] = data;
    }
    Ok(output)
}

pub fn report(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    opts: &line_faces::Options,
) -> Result<Value, String> {
    run(scene, layers, bbox, opts, false)
}

pub(super) fn run(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    opts: &line_faces::Options,
    audit: bool,
) -> Result<Value, String> {
    let bbox = bbox.map(normalize_bbox);
    let mut spaces: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, e) in scene.entities.iter().enumerate() {
        if e.closed
            || !matches!(e.etype.as_str(), "LINE" | "ARC" | "ELLIPSE" | "SPLINE")
            || !e.area_candidate()
            || (!opts.include_occluded && e.occluded_by_wipeout)
            || (!layers.is_empty() && !layers.iter().any(|l| l.eq_ignore_ascii_case(&e.layer)))
            || !scene.layers.measure_entity(
                e,
                opts.include_nonplot_layers,
                !layers.is_empty(),
            )
            || bbox.is_some_and(|b| !boxes_intersect(b, e.bbox))
        {
            continue;
        }
        spaces.entry(&e.space).or_default().push(i);
    }
    let med = median_text_height_world(scene);
    let mut counts = BTreeMap::<String, usize>::new();
    let mut details = vec![];
    let mut total = 0;
    let limit = if opts.limit == 0 {
        128
    } else {
        opts.limit.min(128)
    };
    let mut reasons = collect_scene_input_degradations(scene);
    if scene.cycle_refs_count > 0 && scene.invalid_entities_skipped == 0 {
        reasons.push("skipped_scene_inputs".into());
    }
    for (space, indices) in spaces {
        let boxes: Vec<_> = indices.iter().map(|&i| scene.entities[i].bbox).collect();
        for group in partition_disjoint_bbox_components(&boxes, 1e-10) {
            let rows: Vec<_> = group.iter().map(|&i| indices[i]).collect();
            if rows.len() < 2
                || rows
                    .iter()
                    .all(|&i| scene.entities[i].etype == scene.entities[rows[0]].etype)
            {
                continue;
            }
            let index = total;
            total += 1;
            if index < opts.offset || details.len() >= limit {
                continue;
            }
            let visible = if audit { &rows[..] } else { &rows[..rows.len().min(32)] };
            let bounds = heights(scene, visible);
            let comparison = if rows.len() > 32 {
                Err("partition_limit")
            } else if bbox.is_some_and(|b| {
                rows.iter()
                    .any(|&i| !bbox_contained_in_axes(scene.entities[i].bbox, b, 0., 0.))
            }) {
                Err("partial_bbox")
            } else {
                let bytes =
                    estimate_loop_workspace(rows.iter().map(|&i| &scene.entities[i]), false);
                match crate::memory_budget::reserve("mixed partition", bytes) {
                    Ok(_guard) => side_by_side(scene, &rows, &bounds, med, audit, None),
                    Err(_) => Err("memory_limit"),
                }
            };
            let mut entry = comparison.unwrap_or_else(|r| json!({"status":"review","reason":r}));
            *counts
                .entry(entry["status"].as_str().unwrap_or("review").to_string())
                .or_default() += 1;
            entry["space"] = json!(space);
            entry["index"] = json!(index);
            entry["entity_count"] = json!(rows.len());
            if visible.len() < rows.len() {
                entry["sources_truncated"] = json!(true);
            }
            #[cfg(feature = "engine-eval")]
            if audit && rows.len() > 32 {
                entry["regroup"] =
                    regroup(scene, &rows, med, false, None).unwrap_or_else(|reason| json!({"error":reason}));
            }
            if audit
                && (entry["reason"] == "reconstructed_or_missing_input"
                    || entry["reason"] == "concentric_gap_below_precision")
            {
                let es: Vec<_> = rows.iter().map(|&i| &scene.entities[i]).collect();
                entry["raw_replay"] =
                    partition(&es).unwrap_or_else(|reason| json!({"error":reason}));
            }
            entry["sources"]=Value::Array(visible.iter().zip(bounds).map(|(&i, z_bounds)|{
                let e=&scene.entities[i];
                let mut source=source(e, i, z_bounds);
                if audit {
                    source["spatial"]=json!(e.spatial.as_ref());
                    source["bounds"]=json!(e.bbox);
                    source["layer"]=json!(e.layer);
                    source["points"]=json!(e.points);
                    if let Some(arc)=e.projected_arc.as_deref(){
                        source["arc"]=json!([arc.center.0,arc.center.1,arc.u.0,arc.u.1,arc.v.0,arc.v.1,arc.start,arc.sweep]);
                    }
                    if let Some(map)=&e.spline_map{source["spline"]=json!(map);}
                }
                source
            }).collect());
            details.push(entry);
        }
    }
    Ok(
        json!({"mode":"shadow","scope":"open_mixed_xy_before_gap_and_area_rules",
        "total":total,"counts":counts,"partitions":details,"offset":opts.offset,
        "next_offset":(opts.offset.saturating_add(details.len())<total).then_some(opts.offset.saturating_add(details.len())),
        "reasons":reasons,"complete":details.len()==total && reasons.is_empty() && !counts.contains_key("review")}),
    )
}

/// Diagnostic endpoint chord only. Reversal or near-collinearity invalidates
/// the chord as an overlap witness, even if both parameter checks succeed.
#[cfg(feature = "engine-eval")]
pub(super) fn interval_probe(line: &Piece, other: &Piece, eps: f64) -> Value {
    use geo::line_intersection::{line_intersection, LineIntersection};
    let ends = |c: &Curve| {
        let [a, b] = [0., 1.].map(|t| c.point_at(t));
        geo::Line::new((a.x, a.y), (b.x, b.y))
    };
    let a = ends(&line.curve);
    let b = ends(&other.curve);
    let net: Vec<_> = other
        .curve
        .dehomogenized_control_points()
        .iter()
        .map(|p| [p.x, p.y])
        .collect();
    let (kind, points) = match line_intersection(a, b) {
        Some(LineIntersection::Collinear { intersection: s }) => ("overlap", vec![s.start, s.end]),
        Some(LineIntersection::SinglePoint {
            intersection: p, ..
        }) => ("point", vec![p]),
        None => ("disjoint", vec![]),
    };
    let checks: Vec<_> = points
        .into_iter()
        .map(|p| {
            let q = P::new(p.x, p.y);
            let t = other
                .curve
                .find_closest_parameter(&q)
                .ok()
                .filter(|t| (0.0..=1.).contains(t))?;
            let distance = (other.curve.point_at(t) - q).norm();
            Some(json!({"point":[p.x,p.y],"t":t,"distance":distance,"within":distance<=eps}))
        })
        .collect();
    json!({"line":[line.row,line.span],"other":[other.row,other.span],
        "ends":[[a.start.x,a.start.y],[a.end.x,a.end.y]],"net":net,"geo":kind,"checks":checks})
}

/// Keep uncertain contacts connected even when the probe finds no overlap.
#[cfg(feature = "engine-eval")]
pub(super) fn regroup(scene: &NormalizedScene, rows: &[usize], med: f64, detail: bool, frame: Option<PartitionFrame>) -> Check<Value> {
    let es: Vec<_> = rows.iter().map(|&i| &scene.entities[i]).collect();
    let PartitionFrame { tol, eps, .. } = PartitionFrame::resolve(frame, &es)?;
    let mut uf = UnionFind::new(rows.len());
    let mut index: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> = RTree::new();
    let mut pairs = 0;
    // Keep rejected candidates too, but only for the explicit audit stream.
    let mut candidates = detail.then(Vec::new);
    let mut contacts = vec![];
    let mut uncertain = vec![];
    let mut projections = vec![];
    let mut probes = vec![];
    for (i, e) in es.iter().enumerate() {
        crate::cache_version::check_cancelled().map_err(|_| "cancelled")?;
        if let Some(arc) = e.projected_arc.as_deref().filter(|arc| arc.det() == 0.) {
            let stations = projected_stations(*arc)?;
            let spans = pieces(&[e], [arc.center.0, arc.center.1])?;
            for c in &spans {
                for t in [0., 0.25, 0.5, 0.75, 1.] {
                    c.parameter(t, c.curve.point_at(t))?;
                }
            }
            projections.push(json!({"row":rows[i],"handle":e.handle_hex,"path":e.insert_handle_path,"angles":stations}));
        }
        let [a, b, c, d] = e.bbox;
        let range = AABB::from_corners([a - tol, b - tol], [c + tol, d + tol]);
        for other in index.locate_in_envelope_intersecting(range) {
            let j = other.data;
            pairs += 1;
            if pairs > 500000 {
                return Err("regroup_pair_limit");
            }
            if let Some(log) = &mut candidates {
                log.push([rows[j], rows[i]]);
            }
            let pair = [es[j], *e];
            let offset = frame.map_or_else(|| [a.min(es[j].bbox[0]), b.min(es[j].bbox[1])], |f| f.offset);
            let mut overlaps = vec![];
            let check = pieces(&pair, offset)
                .and_then(|mut parts| solve_intersections(&mut parts, tol, eps, &mut overlaps, None));
            if matches!(check, Err("collinear_curve")) {
                probes.push(
                    json!({"rows":[rows[j],rows[i]],"offset":offset,"probe":overlaps.last()}),
                );
            }
            match check {
                Ok(0) => continue,
                Ok(count) => contacts.push((rows[j], rows[i], count)),
                Err(reason) => uncertain.push((rows[j], rows[i], reason)),
            }
            uf.union(i, j);
        }
        index.insert(GeomWithData::new(
            Rectangle::from_corners([a, b], [c, d]),
            i,
        ));
    }
    let mut grouped = BTreeMap::<usize, Vec<usize>>::new();
    for (root, &row) in crate::components::first_members(uf).into_iter().zip(rows) {
        grouped.entry(root).or_default().push(row);
    }
    let mut components = vec![];
    for group in grouped.values() {
        let status = if group.len() > 32 {
            "partition_limit".to_string()
        } else if group
            .iter()
            .all(|&r| scene.entities[r].etype == scene.entities[group[0]].etype)
        {
            "single_type".into()
        } else {
            match side_by_side(scene, group, &heights(scene, group), med, false, frame) {
                Ok(r) => r["reason"]
                    .as_str()
                    .or_else(|| r["status"].as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                Err(reason) => reason.into(),
            }
        };
        components.push(json!({"rows":group,"status":status}));
    }
    let mut report = json!({"pairs":pairs,"contacts":contacts,"uncertain":uncertain,"components":components,
        "tol":tol,"eps":eps,"projections":projections,"interval_probes":probes});
    if let Some(log) = candidates {
        if let Some(f) = frame {
            report["offset"] = json!(f.offset);
        }
        report["candidate_pairs"] = json!(log);
        report["inputs"] = Value::Array(rows.iter().zip(es).map(|(&row, e)| {
            json!({"row":row,"document":e.source_document_id,"handle":e.handle_hex,
                "path":e.insert_handle_path,"type":e.etype,"bounds":e.bbox,
                "chords":e.points.len().saturating_sub(1)})
        }).collect());
    }
    Ok(report)
}
