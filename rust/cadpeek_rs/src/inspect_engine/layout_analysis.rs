use acadrust::EntityType;
use std::collections::HashSet;
use std::path::Path;

use super::context::DocViewContext;
use super::{
    build_text_rows_rs, dedup_and_stitch_texts_rs, extract_callout_clusters_rs,
    extract_vertical_labels_rs, norm_coord, CalloutExclusions,
};
use crate::advanced_tables;
use crate::dimensions_scale::{
    detect_dominant_text_angle_with_samples, has_axis_aligned_outer_border, rot_bbox_aabb,
    rotate_text_item_copy, CalloutClusterItem, DesignNoteBlock, GridTableItem, NativeTableItem,
    TextRowItem, TitleBlockInfo, VerticalLabelItem,
};
use crate::doc_loader::entity_can_show;
use crate::fidelity_ext;
use crate::geometry_core::{
    compute_smart_bbox_rs, entity_bbox_rotated_indexed_with_layers, is_finite_box, BBoxDict, TextItem,
};
use crate::rot_xy;
use crate::scene_ir;
use crate::titleblock_tables::{
    extract_design_notes_rs, extract_grid_tables_rs, extract_title_block_layered_with_aliases_rs,
    TitleBlockLayeredInput,
};

/// Result of shared WIPEOUT occlusion filtering & XREF text projection.
pub(crate) struct WipeoutXrefResult {
    pub occluded_entities_count: usize,
    pub xref_cycle_cnt: usize,
}

/// Options for shared WIPEOUT occlusion filtering & XREF text projection.
pub(crate) struct WipeoutXrefOpts<'a> {
    pub path_str: &'a str,
    pub host: &'a Path,
    pub raw_layout: &'a str,
    pub auto_rotate: bool,
    pub include_occluded: bool,
    pub policy: &'a fidelity_ext::XrefSandboxPolicy,
}

fn record_exact_request_scene(
    ctx: &DocViewContext<'_>,
    opts: &WipeoutXrefOpts<'_>,
    scene: &std::sync::Arc<scene_ir::NormalizedScene>,
) {
    crate::doc_loader::record_request_doc_scene(ctx.doc, opts.raw_layout, scene);
    if !opts.raw_layout.trim().is_empty() && !opts.raw_layout.eq_ignore_ascii_case("auto") {
        crate::doc_loader::record_request_scene(opts.path_str, opts.raw_layout, opts.auto_rotate, scene);
    }
}

/// Reuse the request-scoped `NormalizedScene` for WIPEOUT-only drawings, or build and cache
/// an XREF-tracked scene once for downstream `domains::` and `command_dispatch` consumers.
fn resolve_wipeout_scene(
    ctx: &DocViewContext<'_>,
    opts: &WipeoutXrefOpts<'_>,
    has_xrefs: bool,
    deps: &mut fidelity_ext::XrefDependencies,
) -> Result<Option<std::sync::Arc<scene_ir::NormalizedScene>>, crate::CadError> {
    if !has_xrefs {
        if let Some(sc) =
            crate::doc_loader::request_cached_scene(opts.path_str, opts.raw_layout, opts.auto_rotate)
                .filter(|sc| sc.active_layout == opts.raw_layout)
        {
            return Ok(Some(sc));
        }
        if !opts.path_str.is_empty() && Path::new(opts.path_str).is_file() {
            if let Ok(arc) = scene_ir::load_or_build_scene_exact_with_rotate(
                opts.path_str,
                opts.raw_layout,
                opts.auto_rotate,
            ) {
                record_exact_request_scene(ctx, opts, &arc);
                return Ok(Some(arc));
            }
        }
    }
    let scene = scene_ir::build_normalized_scene_exact_tracked(
        ctx.doc,
        scene_ir::TrackedSceneOpts {
            host: opts.host,
            raw_layout: opts.raw_layout,
            auto_rotate: opts.auto_rotate,
            shx_dirs: &[],
            policy: opts.policy,
        },
        deps,
    );
    // A failed scene would drop all XREF rows and skip every mask. Preserve
    // best-effort handling for unrelated errors, but surface exhausted budgets.
    let sc = match scene {
        Ok(scene) => scene,
        Err(err) if err.code() == crate::CadErrorCode::ResourceLimit => return Err(err),
        Err(_) => return Ok(None),
    };
    let arc = std::sync::Arc::new(sc);
    record_exact_request_scene(ctx, opts, &arc);
    Ok(Some(arc))
}

/// Bound the match to the same neighborhood as the original WIPEOUT filter.
/// Overlap alone cannot identify a repeated insert, so prefer the closest bounds.
fn occluded_text_distance(t: &TextItem, e: &scene_ir::SceneEntity) -> Option<f64> {
    let [x0, y0, x1, y1] = e.bbox;
    let span = (x1 - x0).abs().max((y1 - y0).abs()).max(t.height.abs()).max(1e-9);
    if let Some([a, b, c, d]) = t.visual_bbox {
        let eps = span * 0.05;
        if a > x1 + eps || c < x0 - eps || b > y1 + eps || d < y0 - eps {
            return None;
        }
        return Some((a - x0).hypot(b - y0) + (c - x1).hypot(d - y1));
    }
    let pad = span * 0.25;
    let inside = |x, y| x >= x0 - pad && x <= x1 + pad && y >= y0 - pad && y <= y1 + pad;
    (inside(t.cx, t.cy) || inside(t.x, t.y)).then(|| {
        let [x, y] = e.points.first().copied().unwrap_or([x0, y0]);
        (t.x - x).hypot(t.y - y)
    })
}

/// The initial inspect rows belong to the host. XREF rows are appended separately.
/// Each masked occurrence consumes at most one row, even for identical placements.
fn remove_occluded_texts(texts: &mut Vec<TextItem>, scene: &scene_ir::NormalizedScene) {
    let covered = scene.entities.iter().filter(|e| {
        e.source_document_id == 0 && e.occluded_by_wipeout && e.text.is_some()
    });
    let mut rows = std::collections::HashMap::<u64, Vec<usize>>::new();
    for e in covered.clone() {
        rows.entry(e.handle).or_default();
    }
    if rows.is_empty() {
        return;
    }
    let mut anonymous = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        if let Some(h) = &t.handle {
            if let Some(indices) = u64::from_str_radix(h, 16).ok().and_then(|id| rows.get_mut(&id)) {
                indices.push(i);
            }
        } else {
            anonymous.push(i);
        }
    }

    let mut hidden = vec![false; texts.len()];
    for e in covered {
        let candidates = rows.get(&e.handle).into_iter().flatten().chain(&anonymous);
        let mut best = None;
        for &i in candidates {
            let t = &texts[i];
            if hidden[i] || (t.handle.is_none() && e.text.as_deref() != Some(t.text.as_str())) {
                continue;
            }
            let Some(distance) = occluded_text_distance(t, e) else {
                continue;
            };
            let key = (t.layer != e.layer, distance);
            if best.is_none_or(|(_, (other_layer, prev))| {
                key.0.cmp(&other_layer).then_with(|| distance.total_cmp(&prev)).is_lt()
            }) {
                best = Some((i, key));
            }
            if key == (false, 0.0) {
                break;
            }
        }
        if let Some((i, _)) = best {
            hidden[i] = true;
        }
    }
    let mut flags = hidden.into_iter();
    texts.retain(|_| !flags.next().unwrap_or(false));
}

/// Apply single-source-of-truth WIPEOUT occlusion & XREF text projection shared with
/// `NormalizedScene` (`P1-7`, `BOMB-4`, `P1-D`, Cut 2).
pub(crate) fn apply_wipeout_and_xref_texts(
    ctx: &DocViewContext<'_>,
    opts: &WipeoutXrefOpts<'_>,
    deps: &mut fidelity_ext::XrefDependencies,
    texts: &mut Vec<TextItem>,
) -> Result<WipeoutXrefResult, crate::CadError> {
    let mut occluded_entities_count = 0usize;
    let mut xref_cycle_cnt = 0usize;
    let xref_names_lower: HashSet<String> = ctx
        .doc
        .block_records
        .iter()
        .filter(|b| fidelity_ext::is_xref_block(b))
        .map(|b| b.name.to_ascii_lowercase())
        .collect();

    if !scene_ir::doc_has_any_wipeout_or_xref(ctx.doc) {
        return Ok(WipeoutXrefResult {
            occluded_entities_count,
            xref_cycle_cnt,
        });
    }

    if let Some(scene) = resolve_wipeout_scene(ctx, opts, !xref_names_lower.is_empty(), deps)? {
        occluded_entities_count = scene.occluded_entities_count;
        xref_cycle_cnt = scene.xref_cycle_count();
        if !opts.include_occluded && occluded_entities_count > 0 {
            remove_occluded_texts(texts, &scene);
        }
        if !xref_names_lower.is_empty() {
            let any_text_filter: HashSet<String> =
                std::iter::once("any_text".to_string()).collect();
            for se in &scene.entities {
                if !opts.include_occluded && se.occluded_by_wipeout {
                    continue;
                }
                let from_xref = se
                    .block_path
                    .iter()
                    .any(|bn| xref_names_lower.contains(&bn.to_ascii_lowercase()));
                if !from_xref {
                    continue;
                }
                let Some(ref raw_txt) = se.text else {
                    continue;
                };
                let txt = raw_txt.trim();
                if txt.is_empty() {
                    continue;
                }
                if !crate::measure_search::entity_matches_type_filter_with_text(
                    &se.etype,
                    Some(txt),
                    &any_text_filter,
                ) {
                    continue;
                }
                let (ax, ay) = se
                    .text_anchor()
                    .map(|p| (p[0], p[1]))
                    .unwrap_or_else(|| {
                        (
                            0.5 * (se.bbox[0] + se.bbox[2]),
                            0.5 * (se.bbox[1] + se.bbox[3]),
                        )
                    });
                let cx = 0.5 * (se.bbox[0] + se.bbox[2]);
                let cy = 0.5 * (se.bbox[1] + se.bbox[3]);
                let h_upper = se.handle_hex.to_ascii_uppercase();
                let visual_bbox =
                    if is_finite_box((se.bbox[0], se.bbox[1], se.bbox[2], se.bbox[3])) {
                        Some(se.bbox)
                    } else {
                        None
                    };
                texts.push(TextItem {
                    x: ax,
                    y: ay,
                    cx,
                    cy,
                    text: txt.to_string(),
                    etype: se.etype.clone(),
                    layer: se.layer.clone(),
                    aci: if se.aci == 0 { 7 } else { se.aci },
                    rgb: se.rgb,
                    height: norm_coord(se.height),
                    handle: if h_upper.is_empty() {
                        None
                    } else {
                        Some(h_upper)
                    },
                    visual_bbox,
                });
            }
        }
    }

    Ok(WipeoutXrefResult {
        occluded_entities_count,
        xref_cycle_cnt,
    })
}

/// Precomputed upright layout artifacts reused when an upright title block or outer border
/// overrides dominant oblique text rotation.
struct PrecomputedZeroLayout {
    grid_tables: Vec<GridTableItem>,
    grid_tables_total: usize,
    grid_tables_truncated: bool,
    grid_tables_skipped_reason: Option<String>,
    title_block: Option<TitleBlockInfo>,
}

/// Named output struct replacing the 13-element tuple returned by layout semantic analysis.
pub(crate) struct LayoutSemanticResult {
    pub text_rows: Vec<TextRowItem>,
    pub vertical_labels: Vec<VerticalLabelItem>,
    pub grid_tables: Vec<GridTableItem>,
    pub stitched_tables: Vec<advanced_tables::StitchedTableItem>,
    pub grid_tables_total: usize,
    pub grid_tables_truncated: bool,
    pub grid_tables_skipped_reason: Option<String>,
    pub title_block: Option<TitleBlockInfo>,
    pub design_notes: Vec<DesignNoteBlock>,
    pub callout_clusters: Vec<CalloutClusterItem>,
    pub ole_tables: Vec<advanced_tables::OleTableItem>,
    pub pslg_budget_capped: bool,
    pub layout_rot_rad: f64,
    pub layout_canon_bbox: Option<BBoxDict>,
    pub layout_canon_grid_bboxes: Vec<[f64; 4]>,
    pub layout_canon_note_bboxes: Vec<[f64; 4]>,
    pub layout_canon_tb_bbox: Option<[f64; 4]>,
}

/// Dependency-closed selection flags so `--fields bbox` (etc.) skips expensive grid-table
/// PSLG extraction and OLE probing when none of the requested fields consume them.
///
/// Only derived, field-scoped work may be gated here. Everything an always-emitted output
/// depends on stays unconditional: the XREF closure behind `doc_id`, the XREF cycle count
/// behind `degraded_reasons` / `warning_counts`, the WIPEOUT occlusion count, and the physical
/// `inspect.texts` behind the `texts_total` / `stitched_tokens_total` keys that every
/// `--fields` projection retains (see `json_projection::project_fields`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct LayoutFieldNeeds {
    /// Bind `dims[].bound_targets` (snap tolerance scales with the deduplicated text heights).
    pub dim_binding: bool,
    /// Build the deduplicated/stitched text view consumed by the internal semantic analyzers.
    pub dedup_texts: bool,
    pub text_rows: bool,
    pub vertical_labels: bool,
    pub grid_tables: bool,
    pub title_block: bool,
    pub design_notes: bool,
    pub callout_clusters: bool,
    pub ole_tables: bool,
}

impl LayoutFieldNeeds {
    pub const ALL: Self = Self {
        dim_binding: true,
        dedup_texts: true,
        text_rows: true,
        vertical_labels: true,
        grid_tables: true,
        title_block: true,
        design_notes: true,
        callout_clusters: true,
        ole_tables: true,
    };
}

/// Read-only inputs to layout semantic analysis.
pub(crate) struct LayoutAnalysisInput<'a> {
    pub path: &'a str,
    pub raw_layout: &'a str,
    pub ents: &'a [&'a EntityType],
    pub visible_entities: usize,
    pub lossless_texts: &'a [TextItem],
    pub dedup_texts: &'a [TextItem],
    pub native_tables: &'a [NativeTableItem],
    pub bbox: Option<&'a BBoxDict>,
    pub field_needs: LayoutFieldNeeds,
}

// Allow roundoff from the circular mean, not a range of near-orthogonal slopes.
fn is_quarter_turn_multiple(angle: f64) -> bool {
    use std::f64::consts::{FRAC_PI_2, PI};
    let nearest = (angle / FRAC_PI_2).round() * FRAC_PI_2;
    (angle - nearest).abs() <= PI * f64::EPSILON
}

fn detect_guarded_layout_rotation(
    ctx: &DocViewContext<'_>,
    input: &LayoutAnalysisInput<'_>,
    pslg_budget_capped: &mut bool,
) -> (f64, Option<PrecomputedZeroLayout>) {
    let layout_plot_info = crate::cad_protocol::extract_layout_plot_info(ctx.doc, input.raw_layout);
    let (cand_rot_rad, angle_samples) = detect_dominant_text_angle_with_samples(
        ctx.doc,
        input.ents,
        &ctx.layer_states,
        ctx.rotation.do_rot,
        ctx.rotation.ucs_deg,
    );
    // PlotSettings can only turn a physical sheet by multiples of 90 degrees.
    // Oblique text visible through a viewport is not evidence of a tilted sheet.
    let mut layout_rot_rad = if !input.raw_layout.eq_ignore_ascii_case("Model")
        && layout_plot_info.as_ref().is_some_and(|pi| {
            pi.sheet_dimensions_in_paper_units().is_some()
                && (pi.plot_rotation_deg == 0.0 || !is_quarter_turn_multiple(cand_rot_rad))
        }) {
        0.0
    } else {
        cand_rot_rad
    };
    let mut precomputed_zero_layout: Option<PrecomputedZeroLayout> = None;

    if layout_rot_rad.abs() > 2.0_f64.to_radians() {
        use std::f64::consts::{PI, TAU};
        let upright_tol = 3.0_f64.to_radians();
        let upright_w: usize = angle_samples
            .iter()
            .filter(|&&(_, _, ang, _)| {
                let mut d = (ang + PI).rem_euclid(TAU) - PI;
                if d < -PI {
                    d += TAU;
                }
                d.abs() <= upright_tol
            })
            .map(|&(_, _, _, w)| w)
            .sum();
        if upright_w >= 6 && input.field_needs.grid_tables {
            let (z_gt, z_tot, z_trunc, z_skip) = extract_grid_tables_rs(
                ctx.doc,
                input.ents,
                &ctx.layer_states,
                input.dedup_texts,
                input.native_tables,
                input.bbox,
                ctx.rotation.do_rot,
                ctx.rotation.cos_a,
                ctx.rotation.sin_a,
            );
            let z_tb = extract_title_block_layered_with_aliases_rs(
                &TitleBlockLayeredInput {
                    doc: ctx.doc,
                    decode_ctx: &ctx.decode_ctx,
                    ents: input.ents,
                    layer_states: &ctx.layer_states,
                    text_style_fonts: &ctx.text_style_fonts,
                    blk_bboxes: &ctx.blk_bboxes,
                    texts: input.dedup_texts,
                    grid_tables: &z_gt,
                    native_tables: input.native_tables,
                    bbox: input.bbox,
                    do_rot: ctx.rotation.do_rot,
                    cos_a: ctx.rotation.cos_a,
                    sin_a: ctx.rotation.sin_a,
                },
                ctx.tb_aliases.as_deref(),
                pslg_budget_capped,
            );
            let mut has_upright_tb = false;
            if let Some(ref tb) = z_tb {
                let text_bbox = tb.text_bbox();
                let pad = ((text_bbox[2] - text_bbox[0])
                    .max(text_bbox[3] - text_bbox[1])
                    * 0.05)
                    .max(1e-4);
                let (mut tb_up, mut tb_tot) = (0usize, 0usize);
                for &(sx, sy, ang, w) in &angle_samples {
                    if sx >= text_bbox[0] - pad
                        && sx <= text_bbox[2] + pad
                        && sy >= text_bbox[1] - pad
                        && sy <= text_bbox[3] + pad
                    {
                        tb_tot += w;
                        let mut d = (ang + PI).rem_euclid(TAU) - PI;
                        if d < -PI {
                            d += TAU;
                        }
                        if d.abs() <= upright_tol {
                            tb_up += w;
                        }
                    }
                }
                if tb_tot > 0 && tb_up * 2 >= tb_tot {
                    has_upright_tb = true;
                }
            }
            let rot_deg_mod90 = layout_rot_rad.to_degrees().abs().rem_euclid(90.0);
            let is_oblique_angle = rot_deg_mod90 > 5.0 && rot_deg_mod90 < 85.0;
            let has_upright_border = !has_upright_tb
                && is_oblique_angle
                && upright_w >= 12
                && has_axis_aligned_outer_border(
                    ctx.doc,
                    input.ents,
                    &ctx.layer_states,
                    ctx.rotation.do_rot,
                    ctx.rotation.cos_a,
                    ctx.rotation.sin_a,
                    input.bbox,
                );
            if has_upright_tb || has_upright_border {
                crate::rule_telemetry::record_hit("layout.rotation_guarded_upright_frame");
                layout_rot_rad = 0.0;
                precomputed_zero_layout = Some(PrecomputedZeroLayout {
                    grid_tables: z_gt,
                    grid_tables_total: z_tot,
                    grid_tables_truncated: z_trunc,
                    grid_tables_skipped_reason: z_skip,
                    title_block: z_tb,
                });
            }
        }
    }

    (layout_rot_rad, precomputed_zero_layout)
}

struct FrameSemanticsOpts<'a> {
    ents: &'a [&'a EntityType],
    texts: &'a [TextItem],
    native_tables: &'a [NativeTableItem],
    ole_tables: &'a [advanced_tables::OleTableItem],
    bbox: Option<&'a BBoxDict>,
    rotation: super::context::Rotation2D,
    field_needs: LayoutFieldNeeds,
}

struct FrameSemanticsOut {
    text_rows: Vec<TextRowItem>,
    vertical_labels: Vec<VerticalLabelItem>,
    grid_tables: Vec<GridTableItem>,
    grid_tables_total: usize,
    grid_tables_truncated: bool,
    grid_tables_skipped_reason: Option<String>,
    title_block: Option<TitleBlockInfo>,
    design_notes: Vec<DesignNoteBlock>,
    callout_clusters: Vec<CalloutClusterItem>,
}

fn extract_frame_semantics(
    ctx: &DocViewContext<'_>,
    opts: &FrameSemanticsOpts<'_>,
    pre: Option<PrecomputedZeroLayout>,
    pslg_budget_capped: &mut bool,
) -> FrameSemanticsOut {
    let text_rows = opts.field_needs.text_rows.then(|| build_text_rows_rs(opts.texts)).unwrap_or_default();
    let vertical_labels = opts.field_needs.vertical_labels.then(|| extract_vertical_labels_rs(opts.texts)).unwrap_or_default();
    let (grid_tables, grid_tables_total, grid_tables_truncated, grid_tables_skipped_reason, title_block) =
        if !opts.field_needs.grid_tables {
            (Vec::new(), 0, false, None, None)
        } else if let Some(z) = pre {
            (z.grid_tables, z.grid_tables_total, z.grid_tables_truncated, z.grid_tables_skipped_reason, z.title_block)
        } else {
            let (gt, gt_tot, gt_trunc, gt_skip) = extract_grid_tables_rs(
                ctx.doc, opts.ents, &ctx.layer_states, opts.texts, opts.native_tables,
                opts.bbox, opts.rotation.do_rot, opts.rotation.cos_a, opts.rotation.sin_a,
            );
            let tb = opts.field_needs.title_block.then(|| {
                extract_title_block_layered_with_aliases_rs(
                    &TitleBlockLayeredInput {
                        doc: ctx.doc, decode_ctx: &ctx.decode_ctx, ents: opts.ents,
                        layer_states: &ctx.layer_states, text_style_fonts: &ctx.text_style_fonts,
                        blk_bboxes: &ctx.blk_bboxes, texts: opts.texts, grid_tables: &gt,
                        native_tables: opts.native_tables, bbox: opts.bbox,
                        do_rot: opts.rotation.do_rot, cos_a: opts.rotation.cos_a, sin_a: opts.rotation.sin_a,
                    },
                    ctx.tb_aliases.as_deref(), pslg_budget_capped,
                )
            }).flatten();
            (gt, gt_tot, gt_trunc, gt_skip, tb)
        };
    let design_notes = opts.field_needs.design_notes.then(|| {
        extract_design_notes_rs(opts.texts, &grid_tables, opts.native_tables, opts.ole_tables, title_block.as_ref())
    }).unwrap_or_default();
    let callout_clusters = opts.field_needs.callout_clusters.then(|| {
        extract_callout_clusters_rs(
            opts.ents, &ctx.layer_states, opts.texts,
            &CalloutExclusions {
                native_tables: opts.native_tables, grid_tables: &grid_tables,
                title_block: title_block.as_ref(), design_notes: &design_notes,
            },
            opts.rotation,
        )
    }).unwrap_or_default();
    FrameSemanticsOut {
        text_rows, vertical_labels, grid_tables, grid_tables_total,
        grid_tables_truncated, grid_tables_skipped_reason, title_block, design_notes, callout_clusters,
    }
}

// A quarter turn preserves axis-aligned bounds. Use the sheet including plotted
// viewports, which are absent from the individual entity bounds.
fn rotated_viewport_sheet_bbox(
    input: &LayoutAnalysisInput<'_>,
    layout_rot_rad: f64,
) -> Option<BBoxDict> {
    let b = input.bbox?;
    if input.raw_layout.eq_ignore_ascii_case("Model")
        || !is_quarter_turn_multiple(layout_rot_rad)
        || !input.ents.iter().any(|e| {
            matches!(e, EntityType::Viewport(vp) if scene_ir::is_renderable_ps_viewport(vp))
        })
    {
        return None;
    }
    // The two opposite corners stay opposite. Exact coefficients avoid expanding
    // the box due to a residual cos(pi/2) or sin(pi) at large coordinates.
    let (sin, cos) = (-layout_rot_rad).sin_cos();
    let (x0, y0) = rot_xy(b.xmin, b.ymin, cos.round(), sin.round());
    let (x1, y1) = rot_xy(b.xmax, b.ymax, cos.round(), sin.round());
    Some(BBoxDict::from_bounds(x0, y0, x1, y1))
}

/// Run reading-order row grouping, vertical labels, grid tables, title block, design notes,
/// and callout clusters in either the canonical rotated frame or the upright layout frame.
pub(crate) fn analyze_layout_semantics(
    ctx: &DocViewContext<'_>,
    input: &LayoutAnalysisInput<'_>,
) -> Result<LayoutSemanticResult, String> {
    crate::cache_version::check_cancelled()?;
    let mut pslg_budget_capped = false;
    let (layout_rot_rad, precomputed_zero_layout) =
        detect_guarded_layout_rotation(ctx, input, &mut pslg_budget_capped);
    let do_layout_rot = layout_rot_rad.abs() > 2.0_f64.to_radians();
    if do_layout_rot {
        crate::rule_telemetry::record_hit("layout.rotation_normalized");
    }

    let ole_tables = if !input.field_needs.ole_tables {
        Vec::new()
    } else if let Some(scene) = crate::doc_loader::request_cached_scene(
        input.path,
        input.raw_layout,
        false,
    )
    .or_else(|| {
        (!ctx.rotation.do_rot)
            .then(|| crate::doc_loader::request_cached_scene(input.path, input.raw_layout, true))
            .flatten()
    }) {
        advanced_tables::extract_ole_tables_from_scene(ctx.doc, &scene)
    } else {
        advanced_tables::extract_ole_tables_for_layout_rs(ctx.doc, input.raw_layout, &ctx.layer_states)
    };

    if do_layout_rot {
        let lcos = (-layout_rot_rad).cos();
        let lsin = (-layout_rot_rad).sin();
        let icos = layout_rot_rad.cos();
        let isin = layout_rot_rad.sin();
        let comb_rot = ctx.rotation.combined_with_layout_rot(layout_rot_rad);

        let rot_raw_texts: Vec<TextItem> = input
            .lossless_texts
            .iter()
            .map(|t| rotate_text_item_copy(t, lcos, lsin))
            .collect();
        let canon_texts = dedup_and_stitch_texts_rs(rot_raw_texts);
        let canon_native_tables: Vec<NativeTableItem> = input
            .native_tables
            .iter()
            .map(|nt| {
                let mut c = nt.clone();
                c.bbox = rot_bbox_aabb(nt.bbox, lcos, lsin);
                c
            })
            .collect();
        let canon_ole_tables: Vec<advanced_tables::OleTableItem> = ole_tables
            .iter()
            .map(|ot| {
                let mut c = ot.clone();
                c.bbox = rot_bbox_aabb(ot.bbox, lcos, lsin);
                c
            })
            .collect();
        let mut canon_boxes: Vec<(f64, f64, f64, f64)> =
            Vec::with_capacity(input.visible_entities.min(65536));
        for &e in input.ents {
            if !entity_can_show(e, &ctx.layer_states) {
                continue;
            }
            if let Some(eb) = entity_bbox_rotated_indexed_with_layers(ctx.doc, e, &ctx.blk_bboxes, Some(&ctx.layer_states), Some(&ctx.xclip_index), comb_rot.cos_a, comb_rot.sin_a, true) {
                canon_boxes.push(eb);
            }
        }
        let canon_bbox = rotated_viewport_sheet_bbox(input, layout_rot_rad)
            .or_else(|| compute_smart_bbox_rs(&canon_boxes))
            .or_else(|| input.bbox.cloned());

        let out = extract_frame_semantics(
            ctx,
            &FrameSemanticsOpts {
                ents: input.ents,
                texts: &canon_texts,
                native_tables: &canon_native_tables,
                ole_tables: &canon_ole_tables,
                bbox: canon_bbox.as_ref(),
                rotation: comb_rot,
                field_needs: input.field_needs,
            },
            None,
            &mut pslg_budget_capped,
        );
        let (mut text_rows, mut vertical_labels, mut grid_tables) =
            (out.text_rows, out.vertical_labels, out.grid_tables);
        let (grid_tables_total, grid_tables_truncated, grid_tables_skipped_reason) =
            (out.grid_tables_total, out.grid_tables_truncated, out.grid_tables_skipped_reason);
        let (mut title_block, mut design_notes, mut callout_clusters) =
            (out.title_block, out.design_notes, out.callout_clusters);

        let layout_canon_grid_bboxes: Vec<[f64; 4]> = grid_tables.iter().map(|g| g.bbox).collect();
        let layout_canon_note_bboxes: Vec<[f64; 4]> = design_notes.iter().map(|n| n.bbox).collect();
        let layout_canon_tb_bbox = title_block.as_ref().map(|t| t.bbox);

        for row in &mut text_rows {
            let (wx, wy) = rot_xy(row.x_min, row.y, icos, isin);
            let (wx2, _) = rot_xy(row.x_max, row.y, icos, isin);
            row.y = norm_coord(wy);
            row.x_min = norm_coord(wx.min(wx2));
            row.x_max = norm_coord(wx.max(wx2));
        }
        for v in &mut vertical_labels {
            let (wx, wy) = rot_xy(v.x, v.y, icos, isin);
            v.x = norm_coord(wx);
            v.y = norm_coord(wy);
            v.bbox = rot_bbox_aabb(v.bbox, icos, isin);
        }
        for g in &mut grid_tables {
            g.bbox = rot_bbox_aabb(g.bbox, icos, isin);
        }
        if let Some(ref mut t) = title_block {
            t.bbox = rot_bbox_aabb(t.bbox, icos, isin);
        }
        for n in &mut design_notes {
            n.bbox = rot_bbox_aabb(n.bbox, icos, isin);
        }
        for c in &mut callout_clusters {
            let (wx, wy) = rot_xy(c.x, c.y, icos, isin);
            c.x = norm_coord(wx);
            c.y = norm_coord(wy);
            c.bbox = rot_bbox_aabb(c.bbox, icos, isin);
        }

        return Ok(LayoutSemanticResult {
            text_rows,
            vertical_labels,
            stitched_tables: advanced_tables::stitch_split_tables_rs(&grid_tables, input.native_tables),
            grid_tables,
            grid_tables_total,
            grid_tables_truncated,
            grid_tables_skipped_reason,
            title_block,
            design_notes,
            callout_clusters,
            ole_tables,
            pslg_budget_capped,
            layout_rot_rad,
            layout_canon_bbox: canon_bbox,
            layout_canon_grid_bboxes,
            layout_canon_note_bboxes,
            layout_canon_tb_bbox,
        });
    }

    let out = extract_frame_semantics(
        ctx,
        &FrameSemanticsOpts {
            ents: input.ents,
            texts: input.dedup_texts,
            native_tables: input.native_tables,
            ole_tables: &ole_tables,
            bbox: input.bbox,
            rotation: ctx.rotation,
            field_needs: input.field_needs,
        },
        precomputed_zero_layout,
        &mut pslg_budget_capped,
    );
    let (text_rows, vertical_labels, grid_tables) =
        (out.text_rows, out.vertical_labels, out.grid_tables);
    let (grid_tables_total, grid_tables_truncated, grid_tables_skipped_reason) =
        (out.grid_tables_total, out.grid_tables_truncated, out.grid_tables_skipped_reason);
    let (title_block, design_notes, callout_clusters) =
        (out.title_block, out.design_notes, out.callout_clusters);

    Ok(LayoutSemanticResult {
        text_rows,
        vertical_labels,
        stitched_tables: advanced_tables::stitch_split_tables_rs(&grid_tables, input.native_tables),
        grid_tables,
        grid_tables_total,
        grid_tables_truncated,
        grid_tables_skipped_reason,
        title_block,
        design_notes,
        callout_clusters,
        ole_tables,
        pslg_budget_capped,
        layout_rot_rad: 0.0,
        layout_canon_bbox: None,
        layout_canon_grid_bboxes: Vec::new(),
        layout_canon_note_bboxes: Vec::new(),
        layout_canon_tb_bbox: None,
    })
}
