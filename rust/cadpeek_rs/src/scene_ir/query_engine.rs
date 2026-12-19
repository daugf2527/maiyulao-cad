//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
#![allow(clippy::all)]
use super::*;

/// Query entities inside an already-built `NormalizedScene` using the full compositional
/// predicate intersection: `bbox ∧ layer ∧ type ∧ block ∧ text`, with deterministic cursor pagination
/// and optional `WIPEOUT` occlusion inclusion (`include_occluded`).
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_in_scene_with_text_paged_opts(
    scene: &NormalizedScene,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    text_filter: Option<(&str, bool)>,
    include_points: bool,
    include_occluded: bool,
    offset: usize,
    limit: usize,
) -> Result<QueryResult, String> {
    entity_page(
        scene, bbox, layers, etypes, block_name, text_filter, include_occluded, offset, limit,
        |_| {}, owned_query_row(include_points),
    )
}

pub(crate) fn owned_query_row(include_points: bool) -> impl Fn(usize, &SceneEntity) -> SceneEntity {
    move |_, src| if include_points {
            src.clone()
        } else {
            SceneEntity {
                representation: src.representation,
                source_document_id: src.source_document_id,
                handle: src.handle,
                handle_hex: src.handle_hex.clone(),
                etype: src.etype.clone(),
                layer: src.layer.clone(),
                aci: src.aci,
                rgb: src.rgb,
                space: src.space.clone(),
                block_path: src.block_path.clone(),
                insert_handle_path: src.insert_handle_path.clone(),
                sub_id: src.sub_id.clone(),
                contributors: src.contributors.clone(),
                bbox: src.bbox,
                text: src.text.clone(),
                points: Vec::new(),
                hatch_paths: None,
                hatch: None,
                multileader: None,
                dimension: None,
                length: src.length,
                area: src.area,
                closed: src.closed,
                height: src.height,
                rotation_deg: src.rotation_deg,
                custom_decoded_text: src.custom_decoded_text,
                occluded_by_wipeout: src.occluded_by_wipeout,
                nonplot_in_source: src.nonplot_in_source,
                seg_curvatures: Vec::new(),
                projected_arc: None,
                spline_map: None,
                curve_segments: None,
                // The shared planar definition carries width evidence even
                // when the owned compatibility path omits scene points.
                spatial: src.spatial.as_ref().filter(|s| {
                    matches!(s.geometry.as_ref(), spatial::Geometry::Planar { .. })
                }).cloned(),
            }
        }
}

/// Serialize a query without copying geometry or per-instance metadata.
#[allow(clippy::too_many_arguments)]
pub fn query_entity_view<'a>(
    scene: &'a NormalizedScene,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    text_filter: Option<(&str, bool)>,
    include_points: bool,
    include_occluded: bool,
    offset: usize,
    limit: usize,
) -> Result<QueryResult<QueryEntity<'a>>, String> {
    entity_page(
        scene, bbox, layers, etypes, block_name, text_filter, include_occluded, offset, limit,
        |_| {}, |index, entity| QueryEntity {
            entity, include_points, viewport_ref: source::viewport_ref(scene, index),
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn entity_page<'a, Row>(
    scene: &'a NormalizedScene,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    text_filter: Option<(&str, bool)>,
    include_occluded: bool,
    offset: usize,
    limit: usize,
    mut observe: impl FnMut(&'a SceneEntity),
    project: impl Fn(usize, &'a SceneEntity) -> Row,
) -> Result<QueryResult<Row>, String> {
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let etype_set: HashSet<String> = etypes.iter().map(|s| s.to_ascii_lowercase()).collect();
    let blk_filter = block_name.map(|s| s.to_ascii_lowercase());
    let compiled_re = match text_filter {
        Some((pat, true)) => {
            if pat.len() > 2048 {
                return Err("Regex pattern exceeds maximum length of 2048 bytes".to_string());
            }
            Some(
                regex::RegexBuilder::new(pat)
                    .case_insensitive(true)
                    .size_limit(2 * 1024 * 1024)
                    .dfa_size_limit(2 * 1024 * 1024)
                    .build()
                    .map_err(|e| format!("Invalid regex '{pat}': {e}"))?,
            )
        }
        _ => None,
    };
    let needle_lower = match text_filter {
        Some((pat, false)) => Some(pat.to_lowercase()),
        _ => None,
    };

    let mut total = 0;
    let mut matched_indices = Vec::new();
    let mut visit = |idx: usize| {
        let ent = &scene.entities[idx];
        if !include_occluded && ent.occluded_by_wipeout {
            return;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            return;
        }
        let type_filter_name = if ent.custom_decoded_text
            && etype_set.contains("any_text")
            && ent.text.as_ref().is_some_and(|t| !t.trim().is_empty())
        {
            "TEXT"
        } else {
            ent.etype.as_str()
        };
        if !crate::entity_matches_type_filter_with_text(
            type_filter_name,
            ent.text.as_deref(),
            &etype_set,
        ) {
            return;
        }
        if let Some(ref bn) = blk_filter {
            if !ent
                .block_path
                .iter()
                .any(|p| p.to_ascii_lowercase() == *bn)
            {
                return;
            }
        }
        if text_filter.is_some() {
            let Some(txt) = ent.text.as_deref() else {
                return;
            };
            if txt.trim().is_empty() {
                return;
            }
            let matched = if let Some(ref re) = compiled_re {
                re.is_match(txt)
            } else if let Some(ref needle) = needle_lower {
                txt.to_lowercase().contains(needle)
            } else {
                false
            };
            if !matched {
                return;
            }
        }
        observe(ent);
        total += 1;
        if offset < scene.entities.len() {
            matched_indices.push(idx);
        }
    };
    if let Some(b) = bbox {
        let nb = normalize_bbox(b);
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        for hit in scene.entity_rtree.locate_in_envelope_intersecting(env) {
            visit(hit.data);
        }
    } else {
        (0..scene.entities.len()).for_each(visit);
    }

    let anchor_xy = |e: &SceneEntity| -> (f64, f64) {
        if let Some(c) = e.multileader.as_deref().and_then(|m| m.content_at) {
            (c[0], c[1])
        } else if let Some(p) = e.points.first() {
            (p[0], p[1])
        } else {
            (e.bbox[0], e.bbox[1])
        }
    };
    let cmp_indices = |&ia: &usize, &ib: &usize| {
        let ea = &scene.entities[ia];
        let eb = &scene.entities[ib];
        let (ax, ay) = anchor_xy(ea);
        let (bx, by) = anchor_xy(eb);
        // Preserve the historical anchor tie-breaker without claiming a physical handle.
        fn sort_handle(e: &SceneEntity) -> &str {
            e.contributors.as_ref().and_then(|v| v.first())
                .map_or(&e.handle_hex, |p| &p.handle_hex)
        }
        // Full ties (e.g. one block inserted twice at one point) keep scene order, i.e. the draw-order
        // traversal that inspect.texts keeps with its stable sort, so `--offset` pages match inspect.
        crate::protocol::anchor_order((ax, ay, sort_handle(ea)), (bx, by, sort_handle(eb)))
            .then_with(|| ia.cmp(&ib))
    };

    let slice_start = offset.min(total);
    let remain = total - slice_start;
    let cap = if limit == 0 { remain } else { limit.min(remain) };
    let need_prefix = slice_start + cap;
    if cap > 0 && need_prefix < total / 4 {
        matched_indices.select_nth_unstable_by(need_prefix - 1, cmp_indices);
        matched_indices[..need_prefix].sort_by(cmp_indices);
    } else if cap > 0 {
        matched_indices.sort_by(cmp_indices);
    }

    let entities: Vec<_> = matched_indices.iter().skip(slice_start).take(cap)
        .map(|&idx| project(idx, &scene.entities[idx])).collect();
    let returned = entities.len();
    let has_more = slice_start + returned < total;
    let degraded_reasons = query_input_reasons(scene);
    Ok(QueryResult {
        snapshot_version: scene.doc_id().map(str::to_owned),
        ok: true,
        active_layout: scene.active_layout.clone(),
        units: scene.units.clone(),
        missing_shx_fonts: scene.missing_shx_fonts.clone(),
        total,
        offset: slice_start,
        returned,
        truncated: has_more || scene.truncated,
        next_offset: if has_more { Some(slice_start + returned) } else { None },
        depth_truncated_count: scene.depth_truncated_count,
        cycle_refs_count: scene.cycle_refs_count,
        invalid_entities_skipped: scene.invalid_entities_skipped,
        occluded_entities_count: scene.occluded_entities_count,
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        entities,
    })
}

/// Query entities inside an already-built `NormalizedScene` (excludes `WIPEOUT`-occluded entities).
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_in_scene_with_text_paged(
    scene: &NormalizedScene,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    text_filter: Option<(&str, bool)>,
    include_points: bool,
    offset: usize,
    limit: usize,
) -> Result<QueryResult, String> {
    query_scene_entities_in_scene_with_text_paged_opts(
        scene,
        bbox,
        layers,
        etypes,
        block_name,
        text_filter,
        include_points,
        false,
        offset,
        limit,
    )
}

/// Query entities from disk with compositional `bbox ∧ layer ∧ type ∧ block ∧ text` filtering
/// and explicit `include_occluded` toggle.
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_rs_with_text_paged_opts(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    text_filter: Option<(&str, bool)>,
    include_points: bool,
    include_occluded: bool,
    offset: usize,
    limit: usize,
) -> Result<QueryResult, String> {
    QueryPage::load(path, layout, auto_rotate, bbox, layers, etypes, block_name, text_filter,
        false, offset, limit)?.entity_rows(include_occluded, owned_query_row(include_points))
}

/// Query entities from disk with compositional `bbox ∧ layer ∧ type ∧ block ∧ text` filtering.
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_rs_with_text_paged(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    text_filter: Option<(&str, bool)>,
    include_points: bool,
    offset: usize,
    limit: usize,
) -> Result<QueryResult, String> {
    query_scene_entities_rs_with_text_paged_opts(
        path,
        layout,
        auto_rotate,
        bbox,
        layers,
        etypes,
        block_name,
        text_filter,
        include_points,
        false,
        offset,
        limit,
    )
}

/// Query entities inside an already-built `NormalizedScene` with cursor pagination.
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_in_scene_paged(
    scene: &NormalizedScene,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    include_points: bool,
    offset: usize,
    limit: usize,
) -> QueryResult {
    query_scene_entities_in_scene_with_text_paged(
        scene,
        bbox,
        layers,
        etypes,
        block_name,
        None,
        include_points,
        offset,
        limit,
    )
    .expect("text_filter=None cannot fail regex compilation")
}

/// Query entities inside an already-built `NormalizedScene`.
pub fn query_scene_entities_in_scene(
    scene: &NormalizedScene,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    include_points: bool,
    limit: usize,
) -> QueryResult {
    query_scene_entities_in_scene_paged(
        scene,
        bbox,
        layers,
        etypes,
        block_name,
        include_points,
        0,
        limit,
    )
}

/// Public API 1 (explicit `auto_rotate` + cursor `offset`): Query normalized entities with RTree spatial filter.
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_rs_paged(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    include_points: bool,
    offset: usize,
    limit: usize,
) -> Result<QueryResult, String> {
    query_scene_entities_rs_with_text_paged_opts(path, layout, auto_rotate, bbox, layers,
        etypes, block_name, None, include_points, false, offset, limit)
}

/// Public API 1 (explicit `auto_rotate`): Query normalized entities with RTree spatial filter.
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_rs_opts(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    include_points: bool,
    limit: usize,
) -> Result<QueryResult, String> {
    query_scene_entities_rs_paged(
        path,
        layout,
        auto_rotate,
        bbox,
        layers,
        etypes,
        block_name,
        include_points,
        0,
        limit,
    )
}

/// Public API 1: Query normalized entities with RTree spatial filter (`auto_rotate = true`).
#[allow(clippy::too_many_arguments)]
pub fn query_scene_entities_rs(
    path: &str,
    layout: &str,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    etypes: &[String],
    block_name: Option<&str>,
    include_points: bool,
    limit: usize,
) -> Result<QueryResult, String> {
    query_scene_entities_rs_opts(
        path,
        layout,
        true,
        bbox,
        layers,
        etypes,
        block_name,
        include_points,
        limit,
    )
}

/// Preserve per-layout ordering and count all matches even after a page fills.
#[allow(clippy::too_many_arguments)]
pub fn query_layouts_paged(
    path: &str,
    layouts: &[String],
    auto_rotate: bool,
    layers: &[String],
    types: &[String],
    block: Option<&str>,
    text_filter: Option<(&str, bool)>,
    instances: bool,
    include_points: bool,
    include_occluded: bool,
    offset: usize,
    limit: usize,
    mut bounds: impl FnMut(&str) -> Result<Option<[f64; 4]>, String>,
) -> Result<serde_json::Value, String> {
    use serde_json::{json, Value};
    fn append<T: Serialize>(items: &mut Vec<Value>, layout: &str, rows: &[T]) -> Result<(), String> {
        for row in rows {
            let mut item = serde_json::to_value(row).map_err(|e| e.to_string())?;
            item.as_object_mut().ok_or("expected layout row")?.insert("layout".into(), json!(layout));
            items.push(item);
        }
        Ok(())
    }
    let mut items = Vec::new();
    let mut total = 0;
    let mut diagnostics = Vec::new();
    let mut reasons = Vec::new();
    let mut scene_truncated = false;
    for layout in layouts {
        let bbox = bounds(layout)?;
        let remaining = limit.saturating_sub(items.len());
        // Zero means unbounded. For count-only layouts use the clamped end cursor.
        let start = if limit != 0 && remaining == 0 { usize::MAX } else { offset.saturating_sub(total) };
        let page = QueryPage::load(path, layout, auto_rotate, bbox, layers, types, block, text_filter,
            instances, start, remaining)?;
        let scene = &page.scene;
        let issues = if instances {
            let result = page.instances()?;
            total += result.total;
            append(&mut items, &result.active_layout, &result.instances)?;
            result.degraded_reasons
        } else {
            let result = page.entities(include_points, include_occluded)?;
            total += result.total;
            append(&mut items, &result.active_layout, &result.entities)?;
            result.degraded_reasons
        };
        scene_truncated |= scene.truncated;
        if !issues.is_empty() || scene.invalid_entities_skipped > 0 || !scene.missing_shx_fonts.is_empty() {
            diagnostics.push(json!({
                "layout": scene.active_layout, "scene_truncated": scene.truncated,
                "cycle_refs_count": scene.cycle_refs_count,
                "depth_truncated_count": scene.depth_truncated_count,
                "invalid_entities_skipped": scene.invalid_entities_skipped,
                "missing_shx_fonts": scene.missing_shx_fonts,
                "missing_xrefs_count": scene.missing_xrefs_count,
                "degraded_reasons": issues,
            }));
            for issue in issues {
                if !reasons.contains(&issue) {
                    reasons.push(issue);
                }
            }
        }
    }
    let start = offset.min(total);
    let end = start + items.len();
    let mut page = json!({
        "ok":true, "multi_layout":true, "active_layout":"all", "layout_count":layouts.len(),
    });
    if let Some((pattern, _)) = text_filter {
        page["query"] = json!(pattern);
        page["hit_count"] = json!(total);
        page["returned_hits"] = json!(items.len());
    }
    page["total"] = json!(total);
    page["offset"] = json!(start);
    page["returned"] = json!(items.len());
    page["truncated"] = json!(end < total || scene_truncated);
    page["next_offset"] = json!((end < total).then_some(end));
    if !diagnostics.is_empty() {
        page["layout_diagnostics"] = Value::Array(diagnostics);
    }
    page["degraded"] = json!(!reasons.is_empty());
    if !reasons.is_empty() {
        page["degraded_reasons"] = json!(reasons);
    }
    if text_filter.is_some() {
        page["hits"] = Value::Array(items.clone());
    }
    page[if instances { "instances" } else { "entities" }] = Value::Array(items);
    Ok(page)
}

/// List expanded block instances (including MINSERT grid rows/cols & ATTRIBs) with cursor pagination.
pub fn list_block_instances_in_scene_paged(
    scene: &NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    offset: usize,
    limit: usize,
) -> BlockInstancesResult {
    block_instance_page(scene, block_filter, bbox, layer_filter.as_slice(), offset, limit, |_| {}, Clone::clone)
}

/// Borrow placement paths and attributes from the same snapshot used for filtering.
pub fn block_instance_view<'a>(
    scene: &'a NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    offset: usize,
    limit: usize,
) -> BlockInstancesResult<&'a BlockInstanceRow> {
    block_instance_page(scene, block_filter, bbox, layers, offset, limit, |_| {}, std::convert::identity)
}

pub(crate) fn block_instance_page<'a, Row>(
    scene: &'a NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layers: &[impl AsRef<str>],
    offset: usize,
    limit: usize,
    mut observe: impl FnMut(&'a BlockInstanceRow),
    project: impl Fn(&'a BlockInstanceRow) -> Row,
) -> BlockInstancesResult<Row> {
    let blk_pat = block_filter.map(str::to_ascii_lowercase);
    let wanted: HashSet<_> = layers.iter().map(|s| s.as_ref().to_ascii_lowercase()).collect();
    let mut instances = Vec::new();
    let mut total = 0;
    let mut visit = |inst: &'a BlockInstanceRow| {
        if let Some(pat) = &blk_pat {
            if !inst.block_name.to_ascii_lowercase().contains(pat)
                && !inst.raw_block_name.to_ascii_lowercase().contains(pat)
            {
                return;
            }
        }
        if !wanted.is_empty() && !wanted.contains(&inst.layer.to_ascii_lowercase()) {
            return;
        }
        observe(inst);
        if total >= offset && (limit == 0 || instances.len() < limit) {
            instances.push(project(inst));
        }
        total += 1;
    };
    if let Some(b) = bbox {
        let nb = normalize_bbox(b);
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        let mut idxs: Vec<_> = scene.block_rtree.locate_in_envelope_intersecting(env)
            .map(|item| item.data).collect();
        idxs.sort_unstable();
        for i in idxs {
            visit(&scene.block_instances[i]);
        }
    } else {
        scene.block_instances.iter().for_each(visit);
    }
    let slice_start = offset.min(total);
    let returned = instances.len();
    let has_more = slice_start + returned < total;
    let degraded_reasons = query_input_reasons(scene);
    BlockInstancesResult {
        snapshot_version: scene.doc_id().map(str::to_owned),
        ok: true,
        active_layout: scene.active_layout.clone(),
        units: scene.units.clone(),
        total,
        offset: slice_start,
        returned,
        truncated: has_more || scene.truncated,
        next_offset: if has_more { Some(slice_start + returned) } else { None },
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        instances,
        blocks: None,
        dynamic_blocks: None,
    }
}

/// List expanded block instances (including MINSERT grid rows/cols & ATTRIBs) in an already-built scene.
pub fn list_block_instances_in_scene(
    scene: &NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    limit: usize,
) -> BlockInstancesResult {
    list_block_instances_in_scene_paged(scene, block_filter, bbox, layer_filter, 0, limit)
}

/// Public API 2 (explicit `auto_rotate` + cursor `offset`): List expanded block instances.
#[allow(clippy::too_many_arguments)]
pub fn list_block_instances_rs_paged(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<BlockInstancesResult, String> {
    let layers = layer_filter.map(str::to_owned);
    list_block_instances_multi_layer_paged(
        path, layout, auto_rotate, block_filter, bbox, layers.as_slice(), offset, limit,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn list_block_instances_multi_layer_paged(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    offset: usize,
    limit: usize,
) -> Result<BlockInstancesResult, String> {
    QueryPage::load(path, layout, auto_rotate, bbox, layers, &[], block_filter, None, true, offset, limit)?
        .instance_rows(Clone::clone)
}

pub(crate) fn query_input_reasons(scene: &NormalizedScene) -> Vec<String> {
    let mut reasons: Vec<_> = scene.spline_errors.iter().chain(&scene.projection_errors).cloned().collect();
    if scene.missing_xrefs_count > 0 {
        reasons.push(crate::DegradedReasonKind::MissingXrefs.format_with_count(scene.missing_xrefs_count));
    }
    let xref_cycle_count = scene.xref_cycle_count();
    if xref_cycle_count > 0 {
        reasons.push(
            crate::DegradedReasonKind::XrefCycleTruncated.format_with_count(xref_cycle_count),
        );
    }
    if scene.depth_truncated_count > 0 {
        reasons.push(crate::DegradedReasonKind::SceneTruncated.format_with_count(scene.depth_truncated_count));
    }
    if scene.cycle_refs_count > 0 {
        reasons.push(format!("block_cycle_refs({})", scene.cycle_refs_count));
    }
    if scene.truncated && scene.cycle_refs_count == 0 && scene.depth_truncated_count == 0 {
        reasons.push("scene_entity_limit_truncated".to_string());
    }
    if let Some(ref r) = scene.units.units_unavailable_reason {
        if r.starts_with("invalid_plot_paper_units") {
            reasons.push(r.clone());
        }
    }
    reasons.extend_from_slice(&scene.doc_reasons);
    reasons
}

/// Public API 2 (explicit `auto_rotate`): List expanded block instances (including MINSERT & ATTRIBs).
#[allow(clippy::too_many_arguments)]
pub fn list_block_instances_rs_opts(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    limit: usize,
) -> Result<BlockInstancesResult, String> {
    list_block_instances_rs_paged(
        path,
        layout,
        auto_rotate,
        block_filter,
        bbox,
        layer_filter,
        0,
        limit,
    )
}

/// Public API 2: List expanded block instances (`auto_rotate = true`).
pub fn list_block_instances_rs(
    path: &str,
    layout: &str,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    limit: usize,
) -> Result<BlockInstancesResult, String> {
    list_block_instances_rs_opts(path, layout, true, block_filter, bbox, layer_filter, limit)
}

