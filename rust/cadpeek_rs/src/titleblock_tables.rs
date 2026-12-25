use acadrust::{CadDocument, EntityType, Handle};
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::dimensions_scale::{
    emit_entity_straight_segs, estimate_cad_text_width, find_table_title_rs,
    for_each_scene_straight_seg, infer_layout_name_for_ents, is_strict_calendar_date,
    is_valid_date_field, rule_telemetry, validate_title_drawing_no, validate_title_scale,
    DesignNoteBlock, GridCellItem, GridTableItem, NativeTableItem, RejectedTitleField,
    TitleBlockInfo, TitleCandidate,
};
use crate::doc_loader::rot_xy;
use crate::geometry_core::{BBoxDict, TextItem};
use crate::inspect_engine::build_text_rows_rs;
use crate::{advanced_tables, LayerState, MAX_BLOCK_DEPTH};

/// Bound `val` into `[lo.min(cap), cap]` (with `cap = raw_cap.max(floor)`) so
/// small components or narrow tables never violate `f64::clamp`'s `min <= max` invariant.
#[inline]
fn clamp_with_cap(val: f64, lo: f64, raw_cap: f64, floor: f64) -> f64 {
    let cap = raw_cap.max(floor);
    val.clamp(lo.min(cap), cap)
}

#[derive(Clone, Copy)]
struct OrthoSeg {
    a: (f64, f64),
    b: (f64, f64),
    is_h: bool,
    scope: usize,
}

struct ScopeTable {
    ids: HashMap<Vec<String>, usize>,
    paths: Vec<Vec<String>>,
}

impl ScopeTable {
    fn new() -> Self {
        Self {
            ids: HashMap::new(),
            paths: vec![Vec::new()],
        }
    }

    fn intern(&mut self, insert_handle_path: &[String]) -> usize {
        if insert_handle_path.is_empty() {
            return 0;
        }
        if let Some(&id) = self.ids.get(insert_handle_path) {
            return id;
        }
        let key = insert_handle_path.to_vec();
        let next_id = self.paths.len();
        self.ids.insert(key.clone(), next_id);
        self.paths.push(key);
        next_id
    }

    fn compatible(&self, a: usize, b: usize) -> bool {
        if a == b {
            return true;
        }
        if a == 0 || b == 0 {
            return false;
        }
        let pa = &self.paths[a];
        let pb = &self.paths[b];
        pa.starts_with(pb) || pb.starts_with(pa)
    }

    fn common_component(&mut self, ortho_segs: &[OrthoSeg], idxs: &[usize]) -> usize {
        let first = &self.paths[ortho_segs[idxs[0]].scope];
        let mut prefix_len = first.len();
        for &idx in &idxs[1..] {
            let p = &self.paths[ortho_segs[idx].scope];
            let shared = first
                .iter()
                .zip(p.iter())
                .take_while(|(a, b)| a == b)
                .count();
            prefix_len = prefix_len.min(shared);
        }
        if prefix_len == 0 {
            return 0;
        }
        if prefix_len == first.len() {
            return ortho_segs[idxs[0]].scope;
        }
        let key = first[..prefix_len].to_vec();
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let next_id = self.paths.len();
        self.ids.insert(key.clone(), next_id);
        self.paths.push(key);
        next_id
    }
}

struct GridSegCollector<'t> {
    ortho_segs: Vec<OrthoSeg>,
    oblique_segs: Vec<((f64, f64), (f64, f64), usize)>,
    scopes: ScopeTable,
    tf_ref: Option<(&'t rstar::RTree<[f64; 2]>, f64)>,
    min_len: f64,
    seg_limit: usize,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    max_poly_verts: Option<usize>,
}

impl GridSegCollector<'_> {
    #[inline]
    fn is_full(&self) -> bool {
        self.ortho_segs.len() > self.seg_limit || self.oblique_segs.len() > self.seg_limit
    }

    fn intern_scope(&mut self, insert_handle_path: &[String]) -> usize {
        self.scopes.intern(insert_handle_path)
    }

    fn push_world_seg(&mut self, p0_raw: (f64, f64), p1_raw: (f64, f64), scope: usize) {
        if self.is_full() {
            return;
        }
        let p0 = if self.do_rot {
            rot_xy(p0_raw.0, p0_raw.1, self.cos_a, self.sin_a)
        } else {
            p0_raw
        };
        let p1 = if self.do_rot {
            rot_xy(p1_raw.0, p1_raw.1, self.cos_a, self.sin_a)
        } else {
            p1_raw
        };
        let dx = (p1.0 - p0.0).abs();
        let dy = (p1.1 - p0.1).abs();
        let len = dx.hypot(dy);
        if len < self.min_len {
            return;
        }
        let is_h = dy <= len * 0.015 && dx >= self.min_len;
        let is_v = !is_h && dx <= len * 0.015 && dy >= self.min_len;
        if let Some((ttree, pad)) = self.tf_ref {
            let env = rstar::AABB::from_corners(
                [p0.0.min(p1.0) - pad, p0.1.min(p1.1) - pad],
                [p0.0.max(p1.0) + pad, p0.1.max(p1.1) + pad],
            );
            if ttree.locate_in_envelope_intersecting(env).next().is_none() {
                return;
            }
        }
        if !is_h && !is_v {
            self.oblique_segs.push((p0, p1, scope));
            return;
        }
        if is_h {
            let y = 0.5 * (p0.1 + p1.1);
            self.ortho_segs.push(OrthoSeg {
                a: (p0.0.min(p1.0), y),
                b: (p0.0.max(p1.0), y),
                is_h: true,
                scope,
            });
        } else {
            let x = 0.5 * (p0.0 + p1.0);
            self.ortho_segs.push(OrthoSeg {
                a: (x, p0.1.min(p1.1)),
                b: (x, p0.1.max(p1.1)),
                is_h: false,
                scope,
            });
        }
    }
}

impl<'a> cad_kernel::expander::SceneSink<'a> for GridSegCollector<'_> {
    fn on_entity(
        &mut self,
        visit: &cad_kernel::expander::EntityVisit<'a, '_>,
    ) -> cad_kernel::WalkControl {
        if self.is_full() {
            return cad_kernel::WalkControl::Stop;
        }
        let scope = self.intern_scope(visit.insert_handle_path);
        emit_entity_straight_segs(
            visit.entity,
            &visit.world_mat,
            0.05,
            self.max_poly_verts,
            |a, b| self.push_world_seg(a, b, scope),
        );
        if self.is_full() {
            cad_kernel::WalkControl::Stop
        } else {
            cad_kernel::WalkControl::Continue
        }
    }
}

/// Cell-face orthogonal grid table extractor (1-to-1 aligned with Old `geometry.py`,
/// working on >=3 MB big drawings too and preserving merged-cell `rowspan`/`colspan`!).
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_grid_tables_rs(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    texts: &[TextItem],
    native_tables: &[NativeTableItem],
    smart_bbox: Option<&BBoxDict>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> (Vec<GridTableItem>, usize, bool, Option<String>) {
    if texts.is_empty() {
        return (Vec::new(), 0, false, Some("no_texts".to_string()));
    }
    use rstar::primitives::{GeomWithData, Rectangle};
    use rstar::{RTree, AABB};

    let mut hs: Vec<f64> = texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-12)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let sheet_ref = smart_bbox
        .map(|b| b.width.max(b.height))
        .filter(|&v| v.is_finite() && v > 1e-12)
        .unwrap_or_else(|| {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for t in texts {
                x0 = x0.min(t.x);
                y0 = y0.min(t.y);
                x1 = x1.max(t.x);
                y1 = y1.max(t.y);
            }
            let span = if x0.is_finite() && x1 >= x0 && y1 >= y0 {
                (x1 - x0).max(y1 - y0)
            } else {
                0.0
            };
            if span.is_finite() && span > 1e-12 {
                span
            } else {
                hs.get(hs.len() / 2).map(|&h| h * 300.0).unwrap_or(1.0)
            }
        });
    let med_th = if hs.is_empty() {
        (sheet_ref * 0.003).max(1e-12)
    } else {
        hs[hs.len() / 2]
    };
    let min_seg_len = (med_th * 0.45).max(1e-12);

    let scene_opt = infer_layout_name_for_ents(doc, ents).and_then(|layout_name| {
        crate::doc_loader::request_or_build_unrotated_scene(doc, &layout_name).ok()
    });

    // On massive terrain/plan drawings (>20k top-level entities), pre-filter orthogonal segments
    // by proximity to extracted texts so 400k+ distant contour lines cannot exhaust the segment
    // budget before reaching parameter tables and title blocks at the end of the DWG.
    // Intentionally check top-level `ents.len()` rather than expanded `scene.entities.len()` so
    // block-expansion fan-outs that exceed `SEGMENT_LIMIT` remain visible as
    // `segment_budget_exhausted` instead of being silently dropped by text-proximity culling.
    let text_tree_opt: Option<(RTree<[f64; 2]>, f64)> = if ents.len() > 20_000 {
        let pts: Vec<[f64; 2]> = texts.iter().map(|t| [t.x, t.y]).collect();
        let pad = (med_th * 16.0).max(sheet_ref * 0.04);
        Some((RTree::bulk_load(pts), pad))
    } else {
        None
    };

    // One extra qualifying segment distinguishes overflow from a full, complete table.
    const SEGMENT_LIMIT: usize = 120_000;
    let tf_ref = text_tree_opt.as_ref().map(|(t, p)| (t, *p));
    let max_poly_verts = tf_ref.map(|_| 16usize);

    let mut collector = GridSegCollector {
        ortho_segs: Vec::new(),
        oblique_segs: Vec::new(),
        scopes: ScopeTable::new(),
        tf_ref,
        min_len: min_seg_len,
        seg_limit: SEGMENT_LIMIT,
        do_rot,
        cos_a,
        sin_a,
        max_poly_verts,
    };

    if let Some(scene) = scene_opt {
        for ent in &scene.entities {
            if collector.is_full() {
                break;
            }
            let scope = collector.intern_scope(&ent.insert_handle_path);
            for_each_scene_straight_seg(ent, max_poly_verts, |a, b| {
                collector.push_world_seg((a[0], a[1]), (b[0], b[1]), scope);
            });
        }
    } else {
        let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: crate::doc_loader::walk_entity_cap(),
            max_block_entities: 4000,
            track_paths: true,
            emit_attribs_on_skip_children: false,
            ..Default::default()
        });
        let mut hooks = cad_kernel::expander::DefaultWalkHooks;
        walker.walk_entities(
            doc,
            Handle::NULL,
            ents,
            layer_states,
            cad_kernel::transform::Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut collector,
        );
    }

    let ortho_segs = collector.ortho_segs;
    let oblique_segs = collector.oblique_segs;
    let mut scopes = collector.scopes;
    if ortho_segs.len() > SEGMENT_LIMIT || oblique_segs.len() > SEGMENT_LIMIT {
        return (Vec::new(), 0, true, Some("segment_budget_exhausted".into()));
    }
    if ortho_segs.len() < 3 && oblique_segs.len() < 6 {
        return (Vec::new(), 0, false, None);
    }

    struct GridOrthoOpts<'a> {
        native_tables: &'a [NativeTableItem],
        smart_bbox: Option<&'a BBoxDict>,
        med_th: f64,
    }

    fn build_from_ortho(
        ortho_segs: &[OrthoSeg],
        texts: &[TextItem],
        opts: &GridOrthoOpts<'_>,
        scopes: &mut ScopeTable,
    ) -> Vec<GridTableItem> {
        let native_tables = opts.native_tables;
        let smart_bbox = opts.smart_bbox;
        let med_th = opts.med_th;
        if ortho_segs.len() < 6 {
            return Vec::new();
        }

    // Sheet extents for outer-border face discarding
    let mut s_xmin = f64::INFINITY;
    let mut s_ymin = f64::INFINITY;
    let mut s_xmax = f64::NEG_INFINITY;
    let mut s_ymax = f64::NEG_INFINITY;
    let mut lens = Vec::with_capacity(ortho_segs.len());
    for seg in ortho_segs {
        let (a, b) = (seg.a, seg.b);
        s_xmin = s_xmin.min(a.0).min(b.0);
        s_ymin = s_ymin.min(a.1).min(b.1);
        s_xmax = s_xmax.max(a.0).max(b.0);
        s_ymax = s_ymax.max(a.1).max(b.1);
        lens.push((b.0 - a.0).hypot(b.1 - a.1));
    }
    for t in texts {
        s_xmin = s_xmin.min(t.x);
        s_ymin = s_ymin.min(t.y);
        s_xmax = s_xmax.max(t.x);
        s_ymax = s_ymax.max(t.y);
    }
    let floor = f64::MIN_POSITIVE * 1e16;
    let raw_sheet_w = (s_xmax - s_xmin)
        .max(smart_bbox.map(|b| b.width).unwrap_or(0.0))
        .max(floor);
    let raw_sheet_h = (s_ymax - s_ymin)
        .max(smart_bbox.map(|b| b.height).unwrap_or(0.0))
        .max(floor);
    let sctx = cad_kernel::ScaleContext::from_span_and_text_h(raw_sheet_w, raw_sheet_h, med_th);
    let geom_eps = sctx.geom_eps();
    let col_tol = sctx.collinear_tol();
    let raw_sheet_area = raw_sheet_w * raw_sheet_h;
    lens.sort_by(|a, b| a.total_cmp(b));
    let p10_len = lens[lens.len() / 10];
    let max_snap = if med_th > geom_eps { med_th * 0.6 } else { raw_sheet_w.max(raw_sheet_h) * 0.002 }.max(geom_eps);
    let snap_tol = (p10_len * 0.025).clamp(geom_eps, max_snap);

    // Connected components of orthogonal segments via R*-tree, strictly isolated per top-level
    // INSERT instance scope so touching repeated sheet-border blocks never fuse into one grid.
    let n_segs = ortho_segs.len();
    let seg_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = ortho_segs
        .iter()
        .enumerate()
        .map(|(i, seg)| {
            let (a, b) = (seg.a, seg.b);
            GeomWithData::new(
                Rectangle::from_corners([a.0.min(b.0), a.1.min(b.1)], [a.0.max(b.0), a.1.max(b.1)]),
                i,
            )
        })
        .collect();
    let seg_tree = RTree::bulk_load(seg_items);

    let mut parent = crate::components::UnionFind::new(n_segs);
    for (i, seg) in ortho_segs.iter().enumerate() {
        let (a, b) = (seg.a, seg.b);
        let env = AABB::from_corners(
            [a.0.min(b.0) - snap_tol, a.1.min(b.1) - snap_tol],
            [a.0.max(b.0) + snap_tol, a.1.max(b.1) + snap_tol],
        );
        for cand in seg_tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j > i && scopes.compatible(ortho_segs[i].scope, ortho_segs[j].scope) {
                parent.union(i, j);
            }
        }
    }
    let seg_comps = crate::components::groups(parent);

    // Polygonize each component into rectangular cell faces!
    let mut raw_cells: Vec<(f64, f64, f64, f64, f64, usize)> = Vec::new(); // (x0, y0, x1, y1, area, scope)
    for idxs in &seg_comps {
        if idxs.len() < 6 || idxs.len() > 8_000 {
            continue;
        }
        let comp_scope = scopes.common_component(ortho_segs, idxs);
        let n_h = idxs.iter().filter(|&&i| ortho_segs[i].is_h).count();
        let n_v = idxs.len() - n_h;
        if n_h < 3 || n_v < 3 {
            continue;
        }
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        let mut comp_segs = Vec::with_capacity(idxs.len());
        for &i in idxs {
            let (a, b) = (ortho_segs[i].a, ortho_segs[i].b);
            bx0 = bx0.min(a.0).min(b.0);
            by0 = by0.min(a.1).min(b.1);
            bx1 = bx1.max(a.0).max(b.0);
            by1 = by1.max(a.1).max(b.1);
            comp_segs.push((a, b));
        }
        let comp_span = (bx1 - bx0).max(by1 - by0).max(geom_eps);
        let t_margin = (med_th * 0.6).max(comp_span * 0.005);
        let texts_in = texts
            .iter()
            .filter(|t| {
                t.x >= bx0 - t_margin
                    && t.x <= bx1 + t_margin
                    && t.y >= by0 - t_margin
                    && t.y <= by1 + t_margin
            })
            .count();
        if texts_in < 2 {
            continue;
        }
        let comp_cap = if med_th > geom_eps { med_th * 0.8 } else { comp_span * 0.0025 };
        let comp_snap = clamp_with_cap(comp_span * 0.0025, snap_tol, comp_cap, geom_eps);
        let cycles = crate::scene_ir::extract_cycles_from_point_segments(&comp_segs, comp_snap);
        for poly in cycles {
            let area = crate::scene_ir::contour_signed_area(&poly).abs();
            if area <= 0.0 {
                continue;
            }
            let mut cx0 = f64::INFINITY;
            let mut cy0 = f64::INFINITY;
            let mut cx1 = f64::NEG_INFINITY;
            let mut cy1 = f64::NEG_INFINITY;
            for p in &poly {
                cx0 = cx0.min(p[0]);
                cy0 = cy0.min(p[1]);
                cx1 = cx1.max(p[0]);
                cy1 = cy1.max(p[1]);
            }
            let cw = cx1 - cx0;
            let ch = cy1 - cy0;
            if cw.min(ch) <= snap_tol * 2.0 {
                continue;
            }
            if area / (cw * ch).max(geom_eps * geom_eps) < 0.90 {
                continue;
            }
            raw_cells.push((cx0, cy0, cx1, cy1, area, comp_scope));
        }
    }
    raw_cells.sort_by(|a, b| b.3.total_cmp(&a.3).then_with(|| a.0.total_cmp(&b.0))
        .then_with(|| a.4.total_cmp(&b.4)).then_with(|| a.2.total_cmp(&b.2))
        .then_with(|| a.5.cmp(&b.5)));
    if raw_cells.len() < 4 {
        return Vec::new();
    }

    // Discard giant outer sheet border faces against full raw sheet bbox (detaches titleblocks from outer frame)
    let mut sorted_areas: Vec<f64> = raw_cells.iter().map(|c| c.4).collect();
    sorted_areas.sort_by(|a, b| a.total_cmp(b));
    let med_area = sorted_areas[sorted_areas.len() / 2];
    let is_giant_void_cell = |cw: f64, ch: f64, area: f64| -> bool {
        cw > raw_sheet_w * 0.45
            && ch > raw_sheet_h * 0.40
            && (area > med_area * 3.0 || (cw > raw_sheet_w * 0.65 && ch > raw_sheet_h * 0.65))
    };
    let has_sheet_void = raw_cells
        .iter()
        .any(|&(x0, y0, x1, y1, area, _)| is_giant_void_cell(x1 - x0, y1 - y0, area));
    let has_ext = seg_comps.len() > 1
        || !native_tables.is_empty()
        || has_sheet_void
        || (sorted_areas[sorted_areas.len() - 1] > raw_sheet_area * 0.18
            && sorted_areas[sorted_areas.len() - 1] > med_area * 6.0);

    let cell_has_any_text = |cx0: f64, cy0: f64, cx1: f64, cy1: f64| -> bool {
        let pad = (med_th * 0.5).max(col_tol);
        texts.iter().any(|t| {
            t.cx >= cx0 - pad && t.cx <= cx1 + pad && t.cy >= cy0 - pad && t.cy <= cy1 + pad
        })
    };

    let mut cell_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut cell_scopes: Vec<usize> = Vec::new();
    for (cx0, cy0, cx1, cy1, area, scope) in raw_cells {
        let cw = cx1 - cx0;
        let ch = cy1 - cy0;
        // 1. Interior sheet-sized void rectangle
        if is_giant_void_cell(cw, ch, area) {
            continue;
        }
        // 2. Thin double-border outer frame margin strips (only when outer sheet void exists or strip is an empty perimeter frame)
        let is_thin_strip = (cw > raw_sheet_w * 0.55 && cw / ch.max(geom_eps) > 10.0)
            || (ch > raw_sheet_h * 0.55 && ch / cw.max(geom_eps) > 10.0);
        let is_empty_perimeter_strip = ((cw > raw_sheet_w * 0.80 && cw / ch.max(geom_eps) > 15.0)
            || (ch > raw_sheet_h * 0.80 && ch / cw.max(geom_eps) > 15.0))
            && !cell_has_any_text(cx0, cy0, cx1, cy1);
        if (has_sheet_void && is_thin_strip) || is_empty_perimeter_strip {
            continue;
        }
        // 3. Oversized sheet-background cell when external structures exist
        if has_ext && area > raw_sheet_area * 0.18 && area > med_area * 4.0 {
            continue;
        }
        cell_boxes.push((cx0, cy0, cx1, cy1));
        cell_scopes.push(scope);
    }
    if cell_boxes.len() < 4 {
        return Vec::new();
    }

    // Group adjacent cells into individual tables (strictly within the same INSERT scope).
    let min_cell_dim = cell_boxes
        .iter()
        .map(|b| (b.2 - b.0).min(b.3 - b.1))
        .fold(f64::INFINITY, f64::min);
    let cell_buf = (min_cell_dim * 0.15)
        .max(snap_tol * 2.0)
        .min((med_th * 0.8).max(min_cell_dim * 0.25));
    let nc = cell_boxes.len();
    let cell_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = cell_boxes
        .iter()
        .enumerate()
        .map(|(i, &(x0, y0, x1, y1))| GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i))
        .collect();
    let cell_tree = RTree::bulk_load(cell_items);
    let mut c_parent = crate::components::UnionFind::new(nc);
    for (i, &(x0, y0, x1, y1)) in cell_boxes.iter().enumerate() {
        let env = AABB::from_corners([x0 - cell_buf, y0 - cell_buf], [x1 + cell_buf, y1 + cell_buf]);
        for cand in cell_tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j > i && scopes.compatible(cell_scopes[i], cell_scopes[j]) {
                c_parent.union(i, j);
            }
        }
    }
    let tbl_comps = crate::components::groups(c_parent);

    let cluster_coords = |mut vals: Vec<f64>, tol: f64| -> Vec<f64> {
        vals.sort_by(|a, b| a.total_cmp(b));
        let mut out: Vec<f64> = Vec::new();
        for v in vals {
            if let Some(last) = out.last_mut() {
                if (v - *last).abs() <= tol {
                    *last = 0.5 * (*last + v);
                    continue;
                }
            }
            out.push(v);
        }
        out
    };
    let nearest_idx = |val: f64, edges: &[f64]| -> usize {
        if edges.is_empty() {
            return 0;
        }
        let descending = edges.len() >= 2 && edges[0] > edges[edges.len() - 1];
        let pos = if descending {
            edges.partition_point(|&e| e > val)
        } else {
            edges.partition_point(|&e| e < val)
        };
        if pos == 0 {
            0
        } else if pos >= edges.len() {
            edges.len() - 1
        } else if (val - edges[pos - 1]).abs() <= (edges[pos] - val).abs() {
            pos - 1
        } else {
            pos
        }
    };
    let r2 = cad_kernel::ScaleContext::round_sig12;
    let mut tables_out = Vec::new();

    // Split off internal drawing-frame cavities inside each connected component purely by
    // local component geometry (no full-sheet bbox dependency and no text-keyword blacklists).
    let mut clean_comps: Vec<Vec<usize>> = Vec::with_capacity(tbl_comps.len());
    for comp in tbl_comps {
        if comp.len() < 4 {
            continue;
        }
        let mut ctx0 = f64::INFINITY;
        let mut cty0 = f64::INFINITY;
        let mut ctx1 = f64::NEG_INFINITY;
        let mut cty1 = f64::NEG_INFINITY;
        let mut careas: Vec<f64> = Vec::with_capacity(comp.len());
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            ctx0 = ctx0.min(x0);
            cty0 = cty0.min(y0);
            ctx1 = ctx1.max(x1);
            cty1 = cty1.max(y1);
            careas.push(((x1 - x0) * (y1 - y0)).max(0.0));
        }
        careas.sort_by(|a, b| a.total_cmp(b));
        let comp_med_area = careas[careas.len() / 2];
        let comp_w = (ctx1 - ctx0).max(geom_eps);
        let comp_h = (cty1 - cty0).max(geom_eps);
        let comp_area = comp_w * comp_h;

        let mut drop_idx: HashSet<usize> = HashSet::new();
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            let cw = (x1 - x0).max(0.0);
            let ch = (y1 - y0).max(0.0);
            let ca = cw * ch;
            if ca >= 0.45 * comp_area {
                let is_huge_vs_peers = ca >= 4.0 * comp_med_area;
                let has_scattered_texts = if is_huge_vs_peers {
                    false
                } else {
                    let tpad = (med_th * 0.25).max(col_tol);
                    texts
                        .iter()
                        .filter(|t| {
                            t.cx >= x0 + tpad
                                && t.cx <= x1 - tpad
                                && t.cy >= y0 + tpad
                                && t.cy <= y1 - tpad
                        })
                        .take(4)
                        .count()
                        >= 4
                };
                if is_huge_vs_peers || has_scattered_texts {
                    drop_idx.insert(ci);
                }
            }
        }
        if drop_idx.is_empty() {
            clean_comps.push(comp);
            continue;
        }
        let mut surviving: Vec<usize> = Vec::with_capacity(comp.len());
        for &ci in &comp {
            if drop_idx.contains(&ci) {
                continue;
            }
            let (x0, y0, x1, y1) = cell_boxes[ci];
            let cw = (x1 - x0).max(0.0);
            let ch = (y1 - y0).max(0.0);
            let is_comp_strip = (cw > comp_w * 0.55 && cw / ch.max(geom_eps) > 10.0)
                || (ch > comp_h * 0.55 && ch / cw.max(geom_eps) > 10.0);
            if is_comp_strip && !cell_has_any_text(x0, y0, x1, y1) {
                continue;
            }
            surviving.push(ci);
        }
        if surviving.len() < 4 {
            continue;
        }
        let s_min_dim = surviving
            .iter()
            .map(|&ci| {
                (cell_boxes[ci].2 - cell_boxes[ci].0).min(cell_boxes[ci].3 - cell_boxes[ci].1)
            })
            .fold(f64::INFINITY, f64::min);
        let s_buf = (s_min_dim * 0.15)
            .max(snap_tol * 2.0)
            .min((med_th * 0.8).max(s_min_dim * 0.25));
        let mut sub_parent = crate::components::UnionFind::new(surviving.len());
        if surviving.len() >= 32 {
            let sub_tree = RTree::bulk_load(
                surviving
                    .iter()
                    .enumerate()
                    .map(|(a, &ci)| {
                        let (x0, y0, x1, y1) = cell_boxes[ci];
                        GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), a)
                    })
                    .collect::<Vec<_>>(),
            );
            for a in 0..surviving.len() {
                let (ax0, ay0, ax1, ay1) = cell_boxes[surviving[a]];
                let env = AABB::from_corners([ax0 - s_buf, ay0 - s_buf], [ax1 + s_buf, ay1 + s_buf]);
                for nb in sub_tree.locate_in_envelope_intersecting(env) {
                    let b = nb.data;
                    if b <= a {
                        continue;
                    }
                    sub_parent.union(a, b);
                }
            }
        } else {
            for a in 0..surviving.len() {
                let (ax0, ay0, ax1, ay1) = cell_boxes[surviving[a]];
                for b in (a + 1)..surviving.len() {
                    let (bx0, by0, bx1, by1) = cell_boxes[surviving[b]];
                    if ax0 - s_buf <= bx1
                        && ax1 + s_buf >= bx0
                        && ay0 - s_buf <= by1
                        && ay1 + s_buf >= by0
                    {
                        sub_parent.union(a, b);
                    }
                }
            }
        }
        for mut sc in crate::components::groups(sub_parent) {
            if sc.len() >= 4 {
                for i in &mut sc {
                    *i = surviving[*i];
                }
                clean_comps.push(sc);
            }
        }
    }

    let text_center_tree = RTree::bulk_load(
        texts
            .iter()
            .enumerate()
            .map(|(i, t)| GeomWithData::new([t.cx, t.cy], i))
            .collect::<Vec<_>>(),
    );

    for comp in clean_comps {
        if comp.len() < 4 {
            continue;
        }
        let mut tx0 = f64::INFINITY;
        let mut ty0 = f64::INFINITY;
        let mut tx1 = f64::NEG_INFINITY;
        let mut ty1 = f64::NEG_INFINITY;
        let mut min_cw = f64::INFINITY;
        let mut min_ch = f64::INFINITY;
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            tx0 = tx0.min(x0);
            ty0 = ty0.min(y0);
            tx1 = tx1.max(x1);
            ty1 = ty1.max(y1);
            min_cw = min_cw.min(x1 - x0);
            min_ch = min_ch.min(y1 - y0);
        }
        let tw = tx1 - tx0;
        let th = ty1 - ty0;
        if tw <= geom_eps || th <= geom_eps || tw.max(th) / tw.min(th).max(geom_eps) > 15.0 {
            continue;
        }
        // Skip if overlaps native ACAD_TABLE
        let overlaps_native = native_tables.iter().any(|nt| {
            let ix0 = tx0.max(nt.bbox[0]);
            let iy0 = ty0.max(nt.bbox[1]);
            let ix1 = tx1.min(nt.bbox[2]);
            let iy1 = ty1.min(nt.bbox[3]);
            if ix1 <= ix0 || iy1 <= iy0 {
                return false;
            }
            let inter = (ix1 - ix0) * (iy1 - iy0);
            let uni = tw * th
                + (nt.bbox[2] - nt.bbox[0]).max(0.0) * (nt.bbox[3] - nt.bbox[1]).max(0.0)
                - inter;
            inter / uni.max(geom_eps * geom_eps) > 0.45
        });
        if overlaps_native {
            continue;
        }

        // Assign each text inside table bbox to at most ONE cell using its TRUE visual center (cx, cy)
        // so left-aligned texts whose insertion anchor slightly touches a vertical border never shift left!
        let pad = (min_cw.min(min_ch) * 0.15).clamp(
            (med_th * 0.2).max(geom_eps),
            (min_cw.min(min_ch) * 0.35).max(med_th * 1.5).max(geom_eps),
        );
        let mut cell_txts: Vec<Vec<&TextItem>> = vec![Vec::new(); comp.len()];
        let mut unassigned_in_tbl: Vec<&TextItem> = Vec::new();
        let comp_cell_tree = RTree::bulk_load(
            comp.iter()
                .enumerate()
                .map(|(li, &ci)| {
                    let (x0, y0, x1, y1) = cell_boxes[ci];
                    GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), li)
                })
                .collect::<Vec<_>>(),
        );
        let tbl_env = AABB::from_corners([tx0 - pad, ty0 - pad], [tx1 + pad, ty1 + pad]);
        let mut tbl_text_ids: Vec<usize> = text_center_tree
            .locate_in_envelope_intersecting(tbl_env)
            .map(|nb| nb.data)
            .collect();
        tbl_text_ids.sort_unstable();
        for ti in tbl_text_ids {
            let t = &texts[ti];
            let mut chosen: Option<usize> = None;
            let pt_env = AABB::from_corners([t.cx, t.cy], [t.cx, t.cy]);
            for nb in comp_cell_tree.locate_in_envelope_intersecting(pt_env) {
                let li = nb.data;
                let area = |i: usize| {
                    let (x0, y0, x1, y1) = cell_boxes[comp[i]];
                    (x1 - x0) * (y1 - y0)
                };
                if chosen.is_none_or(|prev| area(li).total_cmp(&area(prev)).then(li.cmp(&prev)).is_lt()) {
                    chosen = Some(li);
                }
            }
            if chosen.is_none() {
                let mut best_d = f64::INFINITY;
                let pad_env = AABB::from_corners([t.cx - pad, t.cy - pad], [t.cx + pad, t.cy + pad]);
                let mut pad_cands: Vec<usize> = comp_cell_tree
                    .locate_in_envelope_intersecting(pad_env)
                    .map(|nb| nb.data)
                    .collect();
                pad_cands.sort_unstable();
                for li in pad_cands {
                    let (x0, y0, x1, y1) = cell_boxes[comp[li]];
                    if t.cx >= x0 - pad && t.cx <= x1 + pad && t.cy >= y0 - pad && t.cy <= y1 + pad {
                        let dx = (x0 - t.cx).max(0.0).max(t.cx - x1);
                        let dy = (y0 - t.cy).max(0.0).max(t.cy - y1);
                        let d = dx.hypot(dy);
                        if d < best_d {
                            best_d = d;
                            chosen = Some(li);
                        }
                    }
                }
            }
            if let Some(li) = chosen {
                cell_txts[li].push(t);
            } else {
                unassigned_in_tbl.push(t);
            }
        }
        let populated = cell_txts.iter().filter(|v| !v.is_empty()).count();
        if populated + unassigned_in_tbl.len() < 2 {
            continue;
        }

        let x_tol = (min_cw * 0.12).max(snap_tol * 2.0);
        let y_tol = (min_ch * 0.12).max(snap_tol * 2.0);
        let mut xs_raw = Vec::with_capacity(comp.len() * 2);
        let mut ys_raw = Vec::with_capacity(comp.len() * 2);
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            xs_raw.push(x0);
            xs_raw.push(x1);
            ys_raw.push(y0);
            ys_raw.push(y1);
        }
        let x_edges = cluster_coords(xs_raw, x_tol);
        let mut y_edges = cluster_coords(ys_raw, y_tol);
        y_edges.reverse(); // top-to-bottom!
        if x_edges.len() < 3 || y_edges.len() < 3 || y_edges.len() > 2000 || x_edges.len() > 200 {
            continue;
        }
        let n_rows = y_edges.len() - 1;
        let n_cols = x_edges.len() - 1;
        let tbl_area = (tw * th).max(geom_eps * geom_eps);
        let mut grid: Vec<Vec<String>> = vec![vec![String::new(); n_cols]; n_rows];
        let mut covered: Vec<Vec<bool>> = vec![vec![false; n_cols]; n_rows];
        let mut cells_meta: Vec<GridCellItem> = Vec::new();

        for (li, &ci) in comp.iter().enumerate() {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            let c0 = nearest_idx(x0, &x_edges).min(n_cols - 1);
            let c1 = nearest_idx(x1, &x_edges).max(c0 + 1).min(n_cols);
            let r0 = nearest_idx(y1, &y_edges).min(n_rows - 1);
            let r1 = nearest_idx(y0, &y_edges).max(r0 + 1).min(n_rows);
            for rr in r0..r1 {
                for cc in c0..c1 {
                    covered[rr][cc] = true;
                }
            }
            let items = &mut cell_txts[li];
            if !items.is_empty() {
                let txt = join_cell_texts_rs(items);
                let rowspan = r1 - r0;
                let colspan = c1 - c0;
                grid[r0][c0] = txt.clone();
                // Inherit vertically merged data-column cells downward (matches ACAD_TABLE behavior,
                // while skipping multi-column title-block center banners where colspan > 1)
                if rowspan > 1 && colspan == 1 {
                    for rr in (r0 + 1)..r1 {
                        if grid[rr][c0].is_empty() {
                            grid[rr][c0] = txt.clone();
                        }
                    }
                }
                let cell_area = ((x1 - x0).abs() * (y1 - y0).abs()) / tbl_area;
                cells_meta.push(GridCellItem {
                    r0,
                    c0,
                    rowspan,
                    colspan,
                    text: txt,
                    area_ratio: cell_area,
                });
            }
        }

        // Open/incomplete corner-cell recovery: recover texts inside the table X[] x Y[] grid
        // whose surrounding border had a small drafting gap (so no closed cycle existed)
        if !unassigned_in_tbl.is_empty() {
            let mut open_slots: HashMap<(usize, usize), Vec<&TextItem>> = HashMap::new();
            for t in unassigned_in_tbl {
                let c_opt = (0..n_cols).find(|&c| t.cx >= x_edges[c] - pad && t.cx <= x_edges[c + 1] + pad);
                let r_opt = (0..n_rows).find(|&r| t.cy <= y_edges[r] + pad && t.cy >= y_edges[r + 1] - pad);
                if let (Some(r), Some(c)) = (r_opt, c_opt) {
                    if !covered[r][c] {
                        open_slots.entry((r, c)).or_default().push(t);
                    }
                }
            }
            for ((r, c), mut items) in open_slots {
                let txt = join_cell_texts_rs(&mut items);
                if !txt.is_empty() {
                    covered[r][c] = true;
                    grid[r][c] = txt.clone();
                    let cell_area =
                        ((x_edges[c + 1] - x_edges[c]).abs() * (y_edges[r] - y_edges[r + 1]).abs())
                            / tbl_area;
                    cells_meta.push(GridCellItem {
                        r0: r,
                        c0: c,
                        rowspan: 1,
                        colspan: 1,
                        text: txt,
                        area_ratio: cell_area,
                    });
                }
            }
        }
        cells_meta.sort_by_key(|c| (c.r0, c.c0));
        if cells_meta.len() < 2 {
            continue;
        }
        // Collapse completely empty ghost columns (e.g. stray hatch/tick vertical lines inside a table)
        let active_cols: Vec<usize> = (0..n_cols)
            .filter(|&c| grid.iter().any(|r| r.get(c).is_some_and(|s| !s.trim().is_empty())))
            .collect();
        let (n_cols, grid, cells_meta) = if !active_cols.is_empty() && active_cols.len() < n_cols {
            let mut old_to_new: Vec<Option<usize>> = vec![None; n_cols];
            for (new_c, &old_c) in active_cols.iter().enumerate() {
                old_to_new[old_c] = Some(new_c);
            }
            let new_grid: Vec<Vec<String>> = grid
                .into_iter()
                .map(|r| {
                    active_cols
                        .iter()
                        .map(|&c| r.get(c).cloned().unwrap_or_default())
                        .collect()
                })
                .collect();
            let mut new_cells: Vec<GridCellItem> = Vec::with_capacity(cells_meta.len());
            for mut cm in cells_meta {
                let c_end = (cm.c0 + cm.colspan).min(n_cols);
                let mapped: Vec<usize> = (cm.c0..c_end).filter_map(|oc| old_to_new[oc]).collect();
                if let (Some(&first_c), Some(&last_c)) = (mapped.first(), mapped.last()) {
                    cm.c0 = first_c;
                    cm.colspan = (last_c - first_c + 1).max(1);
                    new_cells.push(cm);
                }
            }
            (active_cols.len(), new_grid, new_cells)
        } else {
            (n_cols, grid, cells_meta)
        };
        let rows_str: Vec<String> = grid
            .iter()
            .map(|r| r.join("  |  ").trim_end_matches(|c| c == ' ' || c == '|').to_string())
            .filter(|s| !s.trim().is_empty())
            .collect();
        if rows_str.len() >= 2 {
            if tw > raw_sheet_w * 0.85 && th > raw_sheet_h * 0.85 {
                let grid_area = (tw * th).max(geom_eps * geom_eps);
                let has_giant_empty_cell = comp.iter().enumerate().any(|(li, &ci)| {
                    let (x0, y0, x1, y1) = cell_boxes[ci];
                    let cell_area = (x1 - x0) * (y1 - y0);
                    cell_area > grid_area * 0.45 && cell_txts[li].len() <= 2
                });
                let fill_ratio = (cells_meta.len() as f64) / (comp.len().max(1) as f64);
                if has_giant_empty_cell || (fill_ratio < 0.20 && rows_str.len() <= 2) {
                    continue;
                }
            }
            let bbox_arr = [r2(tx0), r2(ty0), r2(tx1), r2(ty1)];
            let avg_rh = (ty1 - ty0) / (n_rows.max(1) as f64);
            let table_title = find_table_title_rs(texts, bbox_arr, avg_rh);
            tables_out.push(GridTableItem {
                source: "line_grid",
                table_title,
                bbox: bbox_arr,
                row_count: n_rows,
                col_count: n_cols,
                cell_count: cells_meta.len().max(comp.len()),
                rows: rows_str,
                grid,
                cells: cells_meta,
                handle: None,
                space: None,
                angle_deg: None,
                table_style: None,
            });
        }
    }
        tables_out
    }

    let mut tables_out = build_from_ortho(
        &ortho_segs,
        texts,
        &GridOrthoOpts {
            native_tables,
            smart_bbox,
            med_th,
        },
        &mut scopes,
    );

    // Orientation-invariant pass: recover line-grid tables drawn at arbitrary non-orthogonal angles (3 deg .. 87 deg)
    if oblique_segs.len() >= 6 {
        let mut bins: [Vec<usize>; 90] = std::array::from_fn(|_| Vec::new());
        let mut seg_angles: Vec<f64> = Vec::with_capacity(oblique_segs.len());
        for (i, &(a, b, _)) in oblique_segs.iter().enumerate() {
            let ang = (b.1 - a.1)
                .atan2(b.0 - a.0)
                .rem_euclid(std::f64::consts::FRAC_PI_2);
            seg_angles.push(ang);
            let deg = ((ang.to_degrees()).floor() as usize).min(89);
            if (3..=87).contains(&deg) {
                bins[deg].push(i);
            }
        }
        let mut peak_bins: Vec<(usize, usize)> = bins
            .iter()
            .enumerate()
            .filter(|(_, v)| v.len() >= 6)
            .map(|(d, v)| (d, v.len()))
            .collect();
        peak_bins.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut picked_angles: Vec<usize> = Vec::new();
        for (d, _) in peak_bins {
            if picked_angles
                .iter()
                .all(|&pd| (pd as isize - d as isize).abs() > 3)
            {
                picked_angles.push(d);
                if picked_angles.len() >= 4 {
                    break;
                }
            }
        }

        let iou_bboxes = |a: [f64; 4], b: [f64; 4]| -> f64 {
            let ix0 = a[0].max(b[0]);
            let iy0 = a[1].max(b[1]);
            let ix1 = a[2].min(b[2]);
            let iy1 = a[3].min(b[3]);
            if ix1 <= ix0 || iy1 <= iy0 {
                return 0.0;
            }
            let inter = (ix1 - ix0) * (iy1 - iy0);
            let uni = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0)
                + (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
                - inter;
            if uni <= 0.0 {
                0.0
            } else {
                inter / uni.max(f64::MIN_POSITIVE)
            }
        };

        for bin_d in picked_angles {
            let target_rad = (bin_d as f64 + 0.5).to_radians();
            let tol_rad = 2.0_f64.to_radians();
            let mut sum_a = 0.0_f64;
            let mut cnt_a = 0usize;
            for &ang in &seg_angles {
                if (ang - target_rad).abs() <= tol_rad {
                    sum_a += ang;
                    cnt_a += 1;
                }
            }
            if cnt_a < 6 {
                continue;
            }
            let theta = sum_a / (cnt_a as f64);
            let (cn, sn) = ((-theta).cos(), (-theta).sin());
            let (cp, sp) = (theta.cos(), theta.sin());

            let mut rot_ortho: Vec<OrthoSeg> = Vec::new();
            for &(a, b, scope) in &oblique_segs {
                let ra = rot_xy(a.0, a.1, cn, sn);
                let rb = rot_xy(b.0, b.1, cn, sn);
                let dx = (rb.0 - ra.0).abs();
                let dy = (rb.1 - ra.1).abs();
                let len = dx.hypot(dy);
                if len < min_seg_len {
                    continue;
                }
                if dy <= len * 0.015 && dx >= min_seg_len {
                    let y = 0.5 * (ra.1 + rb.1);
                    rot_ortho.push(OrthoSeg {
                        a: (ra.0.min(rb.0), y),
                        b: (ra.0.max(rb.0), y),
                        is_h: true,
                        scope,
                    });
                } else if dx <= len * 0.015 && dy >= min_seg_len {
                    let x = 0.5 * (ra.0 + rb.0);
                    rot_ortho.push(OrthoSeg {
                        a: (x, ra.1.min(rb.1)),
                        b: (x, ra.1.max(rb.1)),
                        is_h: false,
                        scope,
                    });
                }
            }
            if rot_ortho.len() < 6 {
                continue;
            }

            let rot_texts: Vec<TextItem> = texts
                .iter()
                .map(|t| {
                    let (rx, ry) = rot_xy(t.x, t.y, cn, sn);
                    let (rcx, rcy) = rot_xy(t.cx, t.cy, cn, sn);
                    let mut nt = t.clone();
                    nt.x = rx;
                    nt.y = ry;
                    nt.cx = rcx;
                    nt.cy = rcy;
                    nt
                })
                .collect();
            let rot_smart_bbox = smart_bbox.map(|bb| {
                let pts = [
                    rot_xy(bb.xmin, bb.ymin, cn, sn),
                    rot_xy(bb.xmax, bb.ymin, cn, sn),
                    rot_xy(bb.xmax, bb.ymax, cn, sn),
                    rot_xy(bb.xmin, bb.ymax, cn, sn),
                ];
                let x0 = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
                let y0 = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                let x1 = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
                let y1 = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                BBoxDict::from_bounds(x0, y0, x1, y1)
            });

            let rot_tables = build_from_ortho(
                &rot_ortho,
                &rot_texts,
                &GridOrthoOpts {
                    native_tables: &[],
                    smart_bbox: rot_smart_bbox.as_ref(),
                    med_th,
                },
                &mut scopes,
            );
            let r2_deg = |v: f64| (v * 100.0).round() / 100.0;
            let r2 = cad_kernel::ScaleContext::round_sig12;
            let ang_deg = r2_deg(theta.to_degrees());
            for mut gt in rot_tables {
                let corners = [
                    rot_xy(gt.bbox[0], gt.bbox[1], cp, sp),
                    rot_xy(gt.bbox[2], gt.bbox[1], cp, sp),
                    rot_xy(gt.bbox[2], gt.bbox[3], cp, sp),
                    rot_xy(gt.bbox[0], gt.bbox[3], cp, sp),
                ];
                let wx0 = r2(corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min));
                let wy0 = r2(corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min));
                let wx1 = r2(corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max));
                let wy1 = r2(corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max));
                gt.bbox = [wx0, wy0, wx1, wy1];
                gt.angle_deg = Some(ang_deg);

                let dup = native_tables.iter().any(|nt| iou_bboxes(gt.bbox, nt.bbox) > 0.45)
                    || tables_out.iter().any(|ex| iou_bboxes(gt.bbox, ex.bbox) > 0.45);
                if !dup {
                    tables_out.push(gt);
                }
            }
        }
    }

    // Open 3-line borderless table pass (`三线表`, `V6-18c`):
    // Detect groups of >= 3 horizontal parallel rules sharing a matching X-span (without vertical
    // borders) enclosing >= 2 visual text rows across >= 2 aligned text columns.
    {
        let r2 = cad_kernel::ScaleContext::round_sig12;
        let iou_bb = |a: [f64; 4], b: [f64; 4]| -> f64 {
            let ix0 = a[0].max(b[0]);
            let iy0 = a[1].max(b[1]);
            let ix1 = a[2].min(b[2]);
            let iy1 = a[3].min(b[3]);
            if ix1 <= ix0 || iy1 <= iy0 {
                return 0.0;
            }
            let inter = (ix1 - ix0) * (iy1 - iy0);
            let uni = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0)
                + (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
                - inter;
            if uni <= 0.0 {
                0.0
            } else {
                inter / uni.max(f64::MIN_POSITIVE)
            }
        };
        let sctx_3l = if let Some(bb) = smart_bbox {
            cad_kernel::ScaleContext::from_span_and_text_h(bb.width, bb.height, med_th)
        } else {
            cad_kernel::ScaleContext::from_span_and_text_h(med_th * 250.0, med_th * 250.0, med_th)
        };
        let eps_3l = sctx_3l.geom_eps();
        let col_3l = sctx_3l.collinear_tol();
        let min_rule_len = (med_th * 6.0).max(eps_3l);
        let mut h_rules: Vec<(f64, f64, f64)> = Vec::new();
        for &OrthoSeg { a: p0, b: p1, is_h, .. } in &ortho_segs {
            if !is_h {
                continue;
            }
            let x0 = p0.0.min(p1.0);
            let x1 = p0.0.max(p1.0);
            if x1 - x0 >= min_rule_len {
                h_rules.push((x0, x1, 0.5 * (p0.1 + p1.1)));
            }
        }
        // Group horizontal rules with matching [x0, x1] span
        let mut span_groups: Vec<(f64, f64, Vec<f64>)> = Vec::new();
        for (x0, x1, y) in h_rules {
            let len = x1 - x0;
            let x_tol = (len * 0.08).max(med_th * 2.0);
            if let Some(g) = span_groups
                .iter_mut()
                .find(|(gx0, gx1, _)| (gx0 - x0).abs() <= x_tol && (gx1 - x1).abs() <= x_tol)
            {
                g.0 = g.0.min(x0);
                g.1 = g.1.max(x1);
                g.2.push(y);
            } else {
                span_groups.push((x0, x1, vec![y]));
            }
        }
        for (gx0, gx1, mut ys) in span_groups {
            if ys.len() < 3 {
                continue;
            }
            ys.sort_by(|a, b| b.total_cmp(a));
            // Deduplicate near-coincident horizontal rules
            let mut uniq_ys: Vec<f64> = Vec::new();
            for y in ys {
                if uniq_ys.last().is_none_or(|&py| (py - y).abs() > med_th * 0.5) {
                    uniq_ys.push(y);
                }
            }
            if uniq_ys.len() < 3 {
                continue;
            }
            let (Some(&y_top), Some(&y_bot)) = (uniq_ys.first(), uniq_ys.last()) else {
                continue;
            };
            let tw = gx1 - gx0;
            let th = y_top - y_bot;
            if th < med_th * 3.5 || tw / th.max(eps_3l) > 20.0 || th / tw.max(eps_3l) > 20.0 {
                continue;
            }
            let cand_bb = [r2(gx0), r2(y_bot), r2(gx1), r2(y_top)];
            if native_tables.iter().any(|nt| iou_bb(cand_bb, nt.bbox) > 0.30)
                || tables_out.iter().any(|ex| iou_bb(cand_bb, ex.bbox) > 0.30)
            {
                continue;
            }
            let pad = (med_th * 0.6).max(col_3l);
            let mut inside: Vec<&TextItem> = texts
                .iter()
                .filter(|t| {
                    !t.text.trim().is_empty()
                        && t.cx >= gx0 - pad
                        && t.cx <= gx1 + pad
                        && t.cy >= y_bot - pad
                        && t.cy <= y_top + pad
                })
                .collect();
            if inside.len() < 4 {
                continue;
            }
            inside.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
            // Group into horizontal text rows by baseline y
            let mut row_groups: Vec<(f64, Vec<&TextItem>)> = Vec::new();
            for t in inside {
                let row_tol = (t.height.abs().max(med_th) * 0.75).max(col_3l);
                if let Some(rg) = row_groups.iter_mut().find(|(ry, _)| (*ry - t.y).abs() <= row_tol)
                {
                    rg.1.push(t);
                } else {
                    row_groups.push((t.y, vec![t]));
                }
            }
            row_groups.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, grp) in &mut row_groups {
                grp.sort_by(|a, b| a.x.total_cmp(&b.x));
            }
            let multi_cell_rows = row_groups.iter().filter(|(_, g)| g.len() >= 2).count();
            if row_groups.len() < 2 || multi_cell_rows * 2 < row_groups.len() {
                continue;
            }
            // Estimate column x-anchor clusters from intra-row spacing
            let mut min_intra_dx = f64::INFINITY;
            for (_, grp) in &row_groups {
                for w in grp.windows(2) {
                    let dx = (w[1].x - w[0].x).abs();
                    if dx > med_th * 0.5 {
                        min_intra_dx = min_intra_dx.min(dx);
                    }
                }
            }
            let col_tol = if min_intra_dx.is_finite() {
                clamp_with_cap(min_intra_dx * 0.35, med_th * 0.8, tw * 0.15, eps_3l)
            } else {
                (med_th * 2.0).min(tw * 0.12)
            };
            let mut col_xs: Vec<f64> = Vec::new();
            for (_, grp) in &row_groups {
                for t in grp {
                    if let Some(cx) = col_xs.iter_mut().find(|cx| (**cx - t.x).abs() <= col_tol) {
                        *cx = 0.5 * (*cx + t.x);
                    } else {
                        col_xs.push(t.x);
                    }
                }
            }
            col_xs.sort_by(f64::total_cmp);
            if col_xs.len() < 2 || col_xs.len() > 64 {
                continue;
            }
            let n_rows = row_groups.len();
            let n_cols = col_xs.len();
            let mut grid: Vec<Vec<String>> = vec![vec![String::new(); n_cols]; n_rows];
            let mut cells_meta: Vec<GridCellItem> = Vec::new();
            for (ri, (_, grp)) in row_groups.iter().enumerate() {
                for t in grp {
                    let mut best_c = 0usize;
                    let mut best_d = f64::INFINITY;
                    for (ci, &cx) in col_xs.iter().enumerate() {
                        let d = (t.x - cx).abs();
                        if d < best_d {
                            best_d = d;
                            best_c = ci;
                        }
                    }
                    if !grid[ri][best_c].is_empty() {
                        grid[ri][best_c].push(' ');
                    }
                    grid[ri][best_c].push_str(t.text.trim());
                }
                for (ci, cell_txt) in grid[ri].iter().enumerate() {
                    if !cell_txt.is_empty() {
                        cells_meta.push(GridCellItem {
                            r0: ri,
                            c0: ci,
                            rowspan: 1,
                            colspan: 1,
                            text: cell_txt.clone(),
                            area_ratio: 1.0 / ((n_rows * n_cols).max(1) as f64),
                        });
                    }
                }
            }
            let rows_str: Vec<String> = grid
                .iter()
                .map(|r| r.join("  |  ").trim_end_matches(|c| c == ' ' || c == '|').to_string())
                .filter(|s| !s.trim().is_empty())
                .collect();
            if rows_str.len() >= 2 {
                let avg_rh = th / (n_rows.max(1) as f64);
                let table_title = find_table_title_rs(texts, cand_bb, avg_rh);
                tables_out.push(GridTableItem {
                    source: "three_line_open",
                    table_title,
                    bbox: cand_bb,
                    row_count: n_rows,
                    col_count: n_cols,
                    cell_count: cells_meta.len(),
                    rows: rows_str,
                    grid,
                    cells: cells_meta,
                    handle: None,
                    space: None,
                    angle_deg: None,
                    table_style: Some("three_line_open"),
                });
            }
        }
    }

    tables_out.sort_by(|a, b| b.bbox[3].total_cmp(&a.bbox[3]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));
    let total_tables = tables_out.len();
    let truncated = total_tables > 64;
    tables_out.truncate(64);
    (tables_out, total_tables, truncated, None)
}

/// Join multiple text entities inside a single grid cell in natural visual reading order:
/// groups same-line fragments within `0.78 * max(h1, h2)` sorted left-to-right, and
/// stitches raised superscript unit digits (`m` + `3` -> `m³`, `m` + `2` -> `m²`).
pub(crate) fn join_cell_texts_rs(items: &mut [&TextItem]) -> String {
    if items.len() <= 1 {
        return items.first().map(|t| t.text.clone()).unwrap_or_default();
    }
    let floor = f64::MIN_POSITIVE * 1e16;
    let mut hs: Vec<f64> = items
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > floor)
        .collect();
    hs.sort_by(f64::total_cmp);
    let med_h = hs.get(hs.len() / 2).copied().unwrap_or(floor).max(floor);
    items.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
    let mut lines: Vec<Vec<&TextItem>> = Vec::new();
    for &it in items.iter() {
        let mut placed = false;
        for line in &mut lines {
            let ref_y = line.iter().map(|t| t.y).sum::<f64>() / (line.len() as f64);
            let max_h = line
                .iter()
                .map(|t| t.height.abs())
                .fold(it.height.abs(), f64::max)
                .max(med_h);
            if (ref_y - it.y).abs() <= max_h * 0.78 {
                line.push(it);
                placed = true;
                break;
            }
        }
        if !placed {
            lines.push(vec![it]);
        }
    }
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    for mut line in lines {
        line.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut s = String::new();
        for (i, &it) in line.iter().enumerate() {
            let t = it.text.trim();
            if t.is_empty() {
                continue;
            }
            if i > 0 && !s.is_empty() {
                let prev = line[i - 1];
                let prev_h = prev.height.abs().max(med_h);
                let cur_h = it.height.abs();
                let prev_end_x = prev.visual_bbox.map(|vb| vb[2]).unwrap_or_else(|| {
                    prev.x + estimate_cad_text_width(prev.text.trim(), prev_h, 1.0)
                });
                let is_sup_digit = matches!(t, "2" | "3")
                    && (cur_h <= prev_h * 0.82 || it.y > prev.y + prev_h * 0.12)
                    && it.x >= prev.x
                    && (it.x - prev_end_x) <= prev_h * 2.2
                    && (s.ends_with('m') || s.ends_with('M'));
                if is_sup_digit {
                    s.push(if t == "3" { '³' } else { '²' });
                    continue;
                }
                s.push(' ');
            }
            s.push_str(t);
        }
        if !s.is_empty() {
            out_lines.push(s);
        }
    }
    out_lines.join(" ")
}

/// Bundled inputs for [`extract_title_block_layered_with_aliases_rs`].
pub(crate) struct TitleBlockLayeredInput<'a> {
    pub doc: &'a CadDocument,
    pub decode_ctx: &'a crate::decode_ctx::DocDecodeCtx,
    pub ents: &'a [&'a EntityType],
    pub layer_states: &'a HashMap<String, LayerState>,
    pub text_style_fonts: &'a HashMap<String, (String, String)>,
    pub blk_bboxes: &'a HashMap<String, (f64, f64, f64, f64)>,
    pub texts: &'a [TextItem],
    pub grid_tables: &'a [GridTableItem],
    pub native_tables: &'a [NativeTableItem],
    pub bbox: Option<&'a BBoxDict>,
    pub do_rot: bool,
    pub cos_a: f64,
    pub sin_a: f64,
}

/// 4-Level CAD Protocol Title Block Extraction Priority:
/// 1. Native `INSERT.attributes` JOIN `BlockRecord.ATTDEF(tag, prompt)` + `Field` + `SummaryInfo`
/// 2. Native `AcDbTable` (`EntityType::Table`) in the title-block region
/// 3. PSLG Planar Arrangement 2-Cell Face Topology + Directed Adjacency Matching
/// 4. Grid table / bottom-right text cluster fallback
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_title_block_layered_rs(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    text_style_fonts: &HashMap<String, (String, String)>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    texts: &[TextItem],
    grid_tables: &[GridTableItem],
    native_tables: &[NativeTableItem],
    bbox: Option<&BBoxDict>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    pslg_budget_capped: &mut bool,
) -> Option<TitleBlockInfo> {
    extract_title_block_layered_with_aliases_rs(
        &TitleBlockLayeredInput {
            doc,
            decode_ctx,
            ents,
            layer_states,
            text_style_fonts,
            blk_bboxes,
            texts,
            grid_tables,
            native_tables,
            bbox,
            do_rot,
            cos_a,
            sin_a,
        },
        None,
        pslg_budget_capped,
    )
}

/// Explicit-alias variant of [`extract_title_block_layered_rs`] (zero TLS dependency).
pub(crate) fn extract_title_block_layered_with_aliases_rs(
    input: &TitleBlockLayeredInput<'_>,
    aliases: Option<&crate::cad_protocol::TitleBlockAliasMap>,
    pslg_budget_capped: &mut bool,
) -> Option<TitleBlockInfo> {
    if let Some(tb) = crate::cad_protocol::extract_protocol_title_block(
        input.doc,
        input.decode_ctx,
        input.ents,
        input.layer_states,
        input.text_style_fonts,
        input.blk_bboxes,
        input.do_rot,
        input.cos_a,
        input.sin_a,
        input.bbox,
    ) {
        return Some(tb);
    }
    if let Some(tb) = crate::cad_protocol::extract_native_table_title_block_with_aliases(
        input.native_tables,
        input.texts,
        input.bbox,
        aliases,
    ) {
        return Some(tb);
    }
    if let Some(tb) = crate::cad_protocol::extract_pslg_title_block_with_aliases(
        &crate::cad_protocol::PslgTitleBlockInput {
            doc: input.doc,
            ents: input.ents,
            layer_states: input.layer_states,
            texts: input.texts,
            do_rot: input.do_rot,
            cos_a: input.cos_a,
            sin_a: input.sin_a,
            sheet_bbox: input.bbox,
        },
        aliases,
        pslg_budget_capped,
    ) {
        return Some(tb);
    }
    extract_title_block_rs_with_aliases(input.texts, input.grid_tables, input.bbox, aliases)
}

fn is_cjk_ideograph_or_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

/// Decompose a mixed-script (CJK + Latin) cell into its CJK segment and Latin segment so
/// bilingual role headers or stamp/disclaimer cells can be evaluated against domain label and
/// boilerplate hooks per script without requiring Cartesian-product lexicon entries.
fn split_bilingual_script_segments(raw: &str) -> Option<(String, String)> {
    let mut cjk = String::new();
    let mut latin = String::new();
    let mut cjk_cnt = 0usize;
    let mut latin_alpha_cnt = 0usize;
    for ch in raw.chars() {
        if is_cjk_ideograph_or_kana(ch) {
            cjk.push(ch);
            cjk_cnt += 1;
            if !latin.is_empty() && !latin.ends_with(' ') {
                latin.push(' ');
            }
        } else if ch.is_ascii_alphabetic() {
            latin.push(ch);
            latin_alpha_cnt += 1;
            if !cjk.is_empty() && !cjk.ends_with(' ') {
                cjk.push(' ');
            }
        } else if ch.is_ascii_digit() || matches!(ch, ' ' | '-' | '.' | '/') {
            if !latin.is_empty() && !latin.ends_with(' ') {
                latin.push(ch);
            }
            if ch == ' ' && !cjk.is_empty() && !cjk.ends_with(' ') {
                cjk.push(' ');
            }
        } else {
            if !cjk.is_empty() && !cjk.ends_with(' ') {
                cjk.push(' ');
            }
            if !latin.is_empty() && !latin.ends_with(' ') {
                latin.push(' ');
            }
        }
    }
    if cjk_cnt >= 2 && latin_alpha_cnt >= 2 {
        let cjk_norm = cjk.split_whitespace().collect::<Vec<_>>().join(" ");
        let latin_norm = latin.split_whitespace().collect::<Vec<_>>().join(" ");
        if !cjk_norm.is_empty() && !latin_norm.is_empty() {
            return Some((cjk_norm, latin_norm));
        }
    }
    None
}

fn cell_matches_label_or_bilingual(
    raw: &str,
    h: &crate::cad_protocol::TitleBlockDomainHooks,
) -> bool {
    if (h.is_label)(raw) {
        return true;
    }
    if let Some((cjk_seg, latin_seg)) = split_bilingual_script_segments(raw) {
        if (h.is_label)(&cjk_seg) || (h.is_label)(&latin_seg) {
            return true;
        }
    }
    let parts: Vec<&str> = raw
        .split(['/', '\u{FF0F}', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    parts.len() >= 2 && parts.iter().all(|p| (h.is_label)(p))
}

fn cell_matches_explicit_title_label_or_bilingual(
    raw: &str,
    h: &crate::cad_protocol::TitleBlockDomainHooks,
) -> bool {
    if (h.is_explicit_title_label)(raw) {
        return true;
    }
    if let Some((cjk_seg, latin_seg)) = split_bilingual_script_segments(raw) {
        if (h.is_explicit_title_label)(&cjk_seg) || (h.is_explicit_title_label)(&latin_seg) {
            return true;
        }
    }
    false
}

fn cell_matches_boilerplate_or_bilingual(
    raw: &str,
    h: &crate::cad_protocol::TitleBlockDomainHooks,
) -> bool {
    if (h.boilerplate_reason)(raw).is_some() {
        return true;
    }
    if let Some((cjk_seg, latin_seg)) = split_bilingual_script_segments(raw) {
        if (h.boilerplate_reason)(&cjk_seg).is_some()
            || (h.boilerplate_reason)(&latin_seg).is_some()
        {
            return true;
        }
    }
    false
}

/// Converge an ungridded bottom-right text set into a compact title-block sub-box anchored
/// around recognized title-block label rows, rejecting spatially detached or height-outlier
/// room/floor headings that leak into the bottom-right sheet quadrant.
fn compact_ungridded_tb_texts<'a>(
    tb_texts: &[&'a TextItem],
    hooks: Option<&crate::cad_protocol::TitleBlockDomainHooks>,
    aliases: Option<&crate::cad_protocol::TitleBlockAliasMap>,
) -> Vec<&'a TextItem> {
    if tb_texts.len() < 4 {
        return tb_texts.to_vec();
    }
    let is_anchor_label = |raw: &str| -> bool {
        let t = raw.trim();
        if t.is_empty() {
            return false;
        }
        if crate::cad_protocol::exact_tb_label_with_aliases(t, aliases).is_some() {
            return true;
        }
        if let Some((lhs, _)) = t.split_once([':', '\u{FF1A}', ';', '\u{FF1B}']) {
            if crate::cad_protocol::exact_tb_label_with_aliases(lhs.trim(), aliases).is_some() {
                return true;
            }
            if let Some(h) = hooks {
                if cell_matches_label_or_bilingual(lhs.trim(), h) {
                    return true;
                }
            }
        }
        if let Some(h) = hooks {
            if cell_matches_label_or_bilingual(t, h) || (h.match_inline_prefix)(t).is_some() {
                return true;
            }
        }
        false
    };
    let is_explicit_title = |raw: &str| -> bool {
        let t = raw.trim();
        hooks.is_some_and(|h| cell_matches_explicit_title_label_or_bilingual(t, h))
    };

    let mut anchor_texts: Vec<&TextItem> = Vec::new();
    let mut explicit_title_ys: Vec<f64> = Vec::new();
    for &t in tb_texts {
        if is_anchor_label(&t.text) {
            anchor_texts.push(t);
            if is_explicit_title(&t.text) {
                explicit_title_ys.push(t.cy);
            }
        }
    }
    if anchor_texts.len() < 2 {
        return tb_texts.to_vec();
    }

    let floor = f64::MIN_POSITIVE * 1e16;
    let mut anchor_hs: Vec<f64> = anchor_texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > floor)
        .collect();
    anchor_hs.sort_by(|a, b| a.total_cmp(b));
    let med_anchor_h = anchor_hs
        .get(anchor_hs.len() / 2)
        .copied()
        .unwrap_or(0.0);

    let (mut ax0, mut ay0, mut ax1, mut ay1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for t in &anchor_texts {
        ax0 = ax0.min(t.cx);
        ay0 = ay0.min(t.cy);
        ax1 = ax1.max(t.cx);
        ay1 = ay1.max(t.cy);
    }
    let anchor_w = (ax1 - ax0).max(med_anchor_h * 10.0);
    let anchor_h = (ay1 - ay0).max(med_anchor_h * 4.0);
    let min_x = ax0 - anchor_w * 0.85 - med_anchor_h * 8.0;
    let max_x = ax1 + anchor_w * 1.25 + med_anchor_h * 16.0;
    let min_y = ay0 - anchor_h * 0.65 - med_anchor_h * 4.0;
    let max_y = ay1 + anchor_h * 0.85 + med_anchor_h * 5.0;
    let h_cap = if med_anchor_h > floor {
        med_anchor_h * 3.2
    } else {
        f64::INFINITY
    };

    let kept: Vec<&'a TextItem> = tb_texts
        .iter()
        .copied()
        .filter(|t| {
            let in_compact_box =
                t.cx >= min_x && t.cx <= max_x && t.cy >= min_y && t.cy <= max_y;
            if !in_compact_box {
                return false;
            }
            let on_explicit_title_row = med_anchor_h > floor
                && explicit_title_ys
                    .iter()
                    .any(|&ty| (t.cy - ty).abs() <= med_anchor_h * 1.2);
            on_explicit_title_row || t.height.abs() <= h_cap
        })
        .collect();
    if kept.len() >= 4 {
        kept
    } else {
        tb_texts.to_vec()
    }
}

/// Structural title-candidate discriminator (core kernel, zero drawing-title lexicon).
/// Ranks title-block cells via structured tiered prominence rather than additive magic weights:
///   Tier 5: explicit title-label adjacency (`TITLE` / `DRAWING TITLE` / localized equivalent)
///   Tier 4: strictly prominent top-1 text height (`>= 1.15 * median`) + prominent area or merge span
///   Tier 3: strictly prominent top-1 text height (`>= 1.15 * median`, IQR/p95 outlier-guarded)
///   Tier 2: strictly prominent cell area (`>= 1.6 * median` and `>= 0.08`) or largest merged span,
///           or top-2 height (`>= 1.15 * median`) combined with large/merged cell
///   Tier 1: single secondary prominence signal (top-2 height, large cell, or merged span)
///   Tier 0: no structural prominence (uniform-height / uniform-grid cells -> returns `None`)
/// Shared by ALL 4 title-block extraction paths (`attrib_attdef_schema`, `native_table`,
/// `pslg_2cell`, and `grid_table`).
/// Consults `domains::titleblock` strictly as a read-only exclusion filter when enabled.
#[allow(clippy::too_many_arguments)]
pub(crate) fn score_title_block_candidate_unified(
    tb_grid: &[Vec<String>],
    gt_opt: Option<&GridTableItem>,
    explicit_cells: Option<(&[crate::cad_protocol::TitleBlockGridCell], usize, usize)>,
    tb_bbox: [f64; 4],
    texts: &[TextItem],
    captured_non_title_vals: &HashSet<String>,
    use_domain_exclusions: bool,
) -> Option<TitleCandidate> {
    use crate::cad_protocol::TitleBlockGridCell;

    if tb_grid.is_empty() && explicit_cells.is_none_or(|(c, _, _)| c.is_empty()) {
        return None;
    }
    let hooks = if use_domain_exclusions {
        crate::cad_protocol::tb_hooks()
    } else {
        None
    };

    let tb_w = (tb_bbox[2] - tb_bbox[0]).abs();
    let tb_h = (tb_bbox[3] - tb_bbox[1]).abs();
    let init_tb_sctx = cad_kernel::ScaleContext::from_span_and_text_h(tb_w, tb_h, 0.0);
    let init_eps = init_tb_sctx.geom_eps();
    let pad = (tb_w.max(tb_h) * 0.05).max(init_tb_sctx.collinear_tol());
    let raw_tb_texts: Vec<&TextItem> = texts
        .iter()
        .filter(|t| {
            t.cx >= tb_bbox[0] - pad
                && t.cx <= tb_bbox[2] + pad
                && t.cy >= tb_bbox[1] - pad
                && t.cy <= tb_bbox[3] + pad
                && t.height.is_finite()
                && t.height.abs() > init_eps
        })
        .collect();

    // Build deduplicated cell list using structured TitleBlockGridCell records.
    let mut cells: Vec<TitleBlockGridCell> = Vec::new();
    if let Some((ec, _, _)) = explicit_cells {
        for cell in ec {
            let t = cell.text.trim();
            if !t.is_empty() {
                cells.push(TitleBlockGridCell {
                    row: cell.row,
                    col: cell.col,
                    rowspan: cell.rowspan.max(1),
                    colspan: cell.colspan.max(1),
                    area_ratio: cell.area_ratio,
                    max_height: cell.max_height,
                    text: t.to_string(),
                });
            }
        }
    }
    if cells.is_empty() {
        if let Some(gt) = gt_opt {
            if !gt.cells.is_empty() {
                for cell in &gt.cells {
                    let txt = cell.text.trim();
                    if !txt.is_empty() {
                        cells.push(TitleBlockGridCell {
                            row: cell.r0,
                            col: cell.c0,
                            rowspan: cell.rowspan.max(1),
                            colspan: cell.colspan.max(1),
                            area_ratio: cell.area_ratio,
                            max_height: 0.0,
                            text: txt.to_string(),
                        });
                    }
                }
            }
        }
    }
    if cells.is_empty() {
        let mut seen_text: HashSet<String> = HashSet::new();
        for (r, row) in tb_grid.iter().enumerate() {
            for (c, txt) in row.iter().enumerate() {
                let t = txt.trim();
                if !t.is_empty() && seen_text.insert(t.to_string()) {
                    cells.push(TitleBlockGridCell {
                        row: r,
                        col: c,
                        rowspan: 1,
                        colspan: 1,
                        area_ratio: 0.0,
                        max_height: 0.0,
                        text: t.to_string(),
                    });
                }
            }
        }
    }
    if cells.is_empty() {
        return None;
    }

    let (n_rows, n_cols) = if let Some((_, nr, nc)) = explicit_cells {
        (nr.max(tb_grid.len()), nc.max(tb_grid.iter().map(|r| r.len()).max().unwrap_or(0)))
    } else {
        (tb_grid.len(), tb_grid.iter().map(|r| r.len()).max().unwrap_or(0))
    };
    let has_2d_merged_box = cells.iter().any(|c| c.rowspan >= 2 && c.colspan >= 2);
    let max_span = cells
        .iter()
        .map(|c| c.rowspan * c.colspan)
        .max()
        .unwrap_or(1);
    let max_area_ratio = cells
        .iter()
        .map(|c| c.area_ratio)
        .fold(0.0_f64, f64::max);
    let is_ungridded = max_area_ratio <= 0.0 && max_span == 1;

    // When operating without grid topology (`bottom_right_cluster` fallback), tighten `tb_texts`
    // to the compact label-anchored title-block sub-box so leaked room/floor headings cannot
    // distort `h_top1` or win candidate selection.
    let (tb_texts, excluded_outlier_compacts): (Vec<&TextItem>, HashSet<String>) =
        if is_ungridded && raw_tb_texts.len() >= 4 {
            let compact = compact_ungridded_tb_texts(&raw_tb_texts, hooks, None);
            if compact.len() < raw_tb_texts.len() {
                let kept_set: HashSet<String> = compact
                    .iter()
                    .map(|t| t.text.chars().filter(|c| !c.is_whitespace()).collect::<String>())
                    .filter(|s| !s.is_empty())
                    .collect();
                let dropped: HashSet<String> = raw_tb_texts
                    .iter()
                    .map(|t| t.text.chars().filter(|c| !c.is_whitespace()).collect::<String>())
                    .filter(|s| !s.is_empty() && !kept_set.contains(s))
                    .collect();
                (compact, dropped)
            } else {
                (raw_tb_texts, HashSet::new())
            }
        } else {
            (raw_tb_texts, HashSet::new())
        };

    let mut all_hs: Vec<f64> = Vec::new();
    if let Some((ec, _, _)) = explicit_cells {
        for cell in ec {
            let h = cell.max_height;
            if h.is_finite() && h > init_eps {
                all_hs.push(h);
            }
        }
    }
    if all_hs.is_empty() {
        all_hs.extend(tb_texts.iter().map(|t| t.height.abs()));
    }
    all_hs.sort_by(|a, b| a.total_cmp(b));
    let raw_med_h = all_hs.get(all_hs.len() / 2).copied().unwrap_or(0.0);
    let tb_sctx = cad_kernel::ScaleContext::from_span_and_text_h(tb_w, tb_h, raw_med_h);
    let tb_eps = tb_sctx.geom_eps();

    // IQR / p95 outlier truncation on `all_hs`: prevents an isolated leaked room/banner height
    // from hijacking `h_top1`, while preserving legitimate 1.2x..3.2x title heights.
    let (inlier_hs, outlier_fence): (Vec<f64>, Option<f64>) =
        if all_hs.len() >= 4 && raw_med_h > tb_eps {
            let n = all_hs.len();
            let q1 = all_hs[n / 4];
            let q3 = all_hs[(n * 3) / 4];
            let iqr = (q3 - q1).max(0.0);
            let p95 = all_hs[((n - 1) * 95) / 100];
            let fence = (q3 + 3.0 * iqr).max(raw_med_h * 3.5).max(p95 * 1.5);
            let kept: Vec<f64> = all_hs.iter().copied().filter(|&h| h <= fence).collect();
            if !kept.is_empty() && kept.len() < all_hs.len() {
                (kept, Some(fence))
            } else {
                (all_hs, None)
            }
        } else {
            (all_hs, None)
        };
    let med_tb_h = inlier_hs.get(inlier_hs.len() / 2).copied().unwrap_or(0.0);
    let mut distinct_hs: Vec<f64> = inlier_hs;
    distinct_hs.reverse();
    distinct_hs.dedup_by(|a, b| (*a - *b).abs() <= (*a).max(*b) * 0.08);
    let h_top1 = distinct_hs.first().copied().unwrap_or(0.0);
    let h_top2 = distinct_hs.get(1).copied().unwrap_or(0.0);
    // Uniform text-height guard: when every cell shares essentially the same height
    // (`h_top1 <= med_tb_h * 1.10`), height provides ZERO discrimination.
    let height_is_discriminative = med_tb_h > tb_eps && h_top1 > med_tb_h * 1.10;

    // Uniform-grid cell-area guard: area prominence requires both a meaningful share (`>= 0.08`)
    // and clear dominance over the median cell area (`>= med_area_ratio * 1.6`).
    let mut pos_areas: Vec<f64> = cells
        .iter()
        .map(|c| c.area_ratio)
        .filter(|&a| a.is_finite() && a > 0.0)
        .collect();
    pos_areas.sort_by(|a, b| a.total_cmp(b));
    let med_area_ratio = pos_areas.get(pos_areas.len() / 2).copied().unwrap_or(0.0);
    let area_is_discriminative =
        max_area_ratio >= 0.08 && (med_area_ratio <= 0.0 || max_area_ratio >= med_area_ratio * 1.6);

    // Precompute whitespace-stripped text strings ONCE instead of inside every `(cell, line)` lookup.
    let tb_compacts: Vec<(String, f64)> = tb_texts
        .iter()
        .filter_map(|t| {
            let tc: String = t.text.chars().filter(|c| !c.is_whitespace()).collect();
            (!tc.is_empty()).then_some((tc, t.height.abs()))
        })
        .collect();
    let lookup_cell_height = |cell_txt: &str, hint_h: f64| -> f64 {
        let mut best_h = if hint_h.is_finite() && hint_h > tb_eps {
            hint_h
        } else {
            0.0_f64
        };
        for line in cell_txt.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let line_compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            if line_compact.is_empty() {
                continue;
            }
            for (tc, th) in &tb_compacts {
                if tc == &line_compact || line_compact.contains(tc.as_str()) || tc.contains(&line_compact) {
                    best_h = best_h.max(*th);
                }
            }
        }
        best_h
    };

    let is_code_or_numeric = |s: &str| -> bool {
        if crate::cad_protocol::is_strict_ratio_scale_bnf(s)
            || crate::cad_protocol::is_valid_date_bnf(s)
        {
            return true;
        }
        let non_ws: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
        if non_ws.len() < 3 {
            return true;
        }
        let digit_punct = non_ws
            .iter()
            .filter(|c| {
                c.is_ascii_digit()
                    || matches!(c, '.' | '-' | '/' | ':' | '_' | '#' | '(' | ')' | '（' | '）')
            })
            .count();
        if digit_punct * 2 >= non_ws.len() {
            return true;
        }
        // Short ASCII code token (e.g., "A1", "S1-04", "A-101", "GB/T", "DWG1"):
        // reject ONLY when it contains an ASCII digit or code separator, NEVER pure alphabetic
        // short English titles like "ROOF", "SITE", "INDEX", "PLAN".
        let non_ascii = non_ws.iter().filter(|c| !c.is_ascii()).count();
        if non_ascii == 0 && non_ws.len() <= 6 {
            let has_code_marker = non_ws
                .iter()
                .any(|c| c.is_ascii_digit() || matches!(c, '-' | '/' | '_' | '.' | '#'));
            if has_code_marker {
                return true;
            }
        }
        false
    };

    let left_neighbor_text = |r: usize, c: usize| -> Option<&str> {
        if c == 0 || r >= tb_grid.len() {
            return None;
        }
        for pc in (0..c).rev() {
            if let Some(s) = tb_grid[r].get(pc) {
                let st = s.trim();
                if !st.is_empty() {
                    return Some(st);
                }
            }
        }
        None
    };

    let grid_structure = crate::cad_protocol::classify_grid_structure(
        tb_grid,
        gt_opt.map(|gt| gt.cells.as_slice()),
        crate::cad_protocol::exact_grid_tb_label,
    );
    if grid_structure.is_pure_columnar_record_table {
        return None;
    }

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    struct StructuralRank {
        prominence_tier: u8,
        height_level: u8,
        area_level: u8,
        span_level: u8,
    }

    let mut best: Option<(TitleCandidate, StructuralRank, f64, f64)> = None;
    for cell in cells {
        let TitleBlockGridCell {
            row: r,
            col: c,
            rowspan: rs,
            colspan: cs,
            area_ratio,
            max_height: hint_h,
            text: txt,
        } = cell;
        let trimmed = txt.trim();
        // Trailing-colon/semicolon cell is structurally an unfilled field label, never a title.
        if trimmed.ends_with(':')
            || trimmed.ends_with('\u{FF1A}')
            || trimmed.ends_with(';')
            || trimmed.ends_with('\u{FF1B}')
        {
            continue;
        }
        let compact: String = trimmed.chars().filter(|ch| !ch.is_whitespace()).collect();
        let char_len = compact.chars().count();
        if char_len < 3 || char_len > 60 {
            continue;
        }
        if excluded_outlier_compacts.contains(&compact) {
            continue;
        }
        if captured_non_title_vals.contains(&compact) {
            continue;
        }
        if is_code_or_numeric(trimmed) {
            continue;
        }
        // Structural stamp / multi-clause disclaimer rejection (zero lexicon):
        // full-width sentence period or >= 2 clause separators indicate prose/disclaimer, not a title.
        let clause_punct_cnt = trimmed
            .chars()
            .filter(|ch| matches!(*ch, '\u{3002}' | '\u{FF0C}' | '\u{FF1B}' | ';'))
            .count();
        if trimmed.ends_with('\u{3002}') || clause_punct_cnt >= 2 {
            continue;
        }

        if let Some(h) = hooks {
            if cell_matches_label_or_bilingual(trimmed, h)
                || cell_matches_boilerplate_or_bilingual(trimmed, h)
            {
                continue;
            }
        }

        let left = left_neighbor_text(r, c);
        let mut explicit_title_neighbor = false;
        if let (Some(ltxt), Some(h)) = (left, hooks) {
            if cell_matches_explicit_title_label_or_bilingual(ltxt, h) {
                explicit_title_neighbor = true;
            } else if cell_matches_label_or_bilingual(ltxt, h) {
                continue;
            }
        }

        // Structural layout disqualifiers (replacing legacy negative additive magic penalties):
        let is_thin_fullwidth_strip = n_rows >= 4
            && n_cols >= 4
            && has_2d_merged_box
            && rs == 1
            && cs >= n_cols.saturating_sub(1);
        if is_thin_fullwidth_strip {
            continue;
        }
        if rs == 1 && cs == 1 && grid_structure.row_in_columnar_band(r) {
            continue;
        }
        let is_inline_kv = trimmed.contains(':') || trimmed.contains('\u{FF1A}');
        if is_inline_kv && !explicit_title_neighbor {
            continue;
        }
        let is_left_kv_slot = !explicit_title_neighbor
            && left.is_some_and(|ltxt| {
                let lcomp_len = ltxt.chars().filter(|ch| !ch.is_whitespace()).count();
                c == 1
                    && lcomp_len <= 4
                    && r < tb_grid.len()
                    && tb_grid[r].iter().filter(|s| !s.trim().is_empty()).count() >= 3
            });
        if is_left_kv_slot {
            continue;
        }

        let mut reasons: Vec<String> = Vec::new();
        if explicit_title_neighbor {
            reasons.push("explicit_title_label_neighbor".to_string());
        }

        // 1. CAD text height level (strictly relative to median height, IQR/p95 outlier-guarded)
        let ch = lookup_cell_height(trimmed, hint_h);
        let is_height_outlier = outlier_fence.is_some_and(|f| ch > f);
        let is_fine_print =
            height_is_discriminative && ch > tb_eps && ch < med_tb_h * 0.85;
        let height_level: u8 = if height_is_discriminative && !is_height_outlier {
            if h_top1 > tb_eps && ch >= h_top1 * 0.95 && ch >= med_tb_h * 1.15 {
                reasons.push("top1_text_height".to_string());
                2
            } else if h_top2 > tb_eps && ch >= h_top2 * 0.92 && ch >= med_tb_h * 1.15 {
                reasons.push("top2_text_height".to_string());
                1
            } else {
                0
            }
        } else {
            0
        };
        if is_fine_print && !explicit_title_neighbor {
            continue;
        }

        // 2. Physical cell area level (strictly relative to median cell area; rejects uniform grids)
        let area_level: u8 = if area_is_discriminative && max_area_ratio > 1e-6 && area_ratio > 1e-6 {
            let rel_area = area_ratio / max_area_ratio;
            if area_ratio >= 0.08
                && (med_area_ratio <= 0.0 || area_ratio >= med_area_ratio * 1.6)
                && rel_area >= 0.85
            {
                reasons.push("largest_cell_area".to_string());
                2
            } else if area_ratio >= 0.08
                && (med_area_ratio <= 0.0 || area_ratio >= med_area_ratio * 1.3)
                && rel_area >= 0.55
            {
                reasons.push("large_cell_area".to_string());
                1
            } else {
                0
            }
        } else {
            0
        };

        // 3. Merged cell span level (purely geometric merge topology)
        let span = rs * cs;
        let span_level: u8 = if span >= 2 && span == max_span {
            reasons.push(format!("largest_cell_span({rs}x{cs})"));
            2
        } else if span >= 2 {
            reasons.push(format!("merged_cell_span({rs}x{cs})"));
            1
        } else {
            0
        };

        // 4. Structured tiered discrimination (zero char_len >= 8 length bias)
        let prominence_tier: u8 = if explicit_title_neighbor {
            5
        } else if height_level == 2 && (area_level > 0 || span_level > 0) {
            4
        } else if height_level == 2 {
            3
        } else if area_level == 2
            || span_level == 2
            || (height_level == 1 && (area_level > 0 || span_level > 0))
        {
            2
        } else if height_level == 1 || area_level == 1 || span_level == 1 {
            1
        } else {
            0
        };
        if prominence_tier == 0 {
            continue;
        }

        // Clean whitespace inside candidate text while preserving meaningful spaces;
        // any domain label prefix stripping is delegated to the registered domain hook
        // so pure-kernel scoring stays lexicon-free under ablation.
        let mut normalized_text = trimmed
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(h) = hooks {
            if let Some(stripped) = (h.strip_title_prefix)(&normalized_text) {
                normalized_text = stripped.to_string();
            }
        }

        let rank = StructuralRank {
            prominence_tier,
            height_level,
            area_level,
            span_level,
        };
        let summary_score = (prominence_tier as f64) * 2.0
            + (height_level as f64) * 0.4
            + (area_level as f64) * 0.3
            + (span_level as f64) * 0.2;
        let r2_score = (summary_score * 100.0).round() / 100.0;

        let replace = match &best {
            None => true,
            Some((prev, prev_rank, prev_h, prev_ar)) => {
                if rank != *prev_rank {
                    rank > *prev_rank
                } else if (ch - *prev_h).abs() > ch.max(*prev_h) * 1e-2 {
                    ch > *prev_h
                } else if (area_ratio - *prev_ar).abs() > 1e-4 {
                    area_ratio > *prev_ar
                } else {
                    // Prefer concise titles over verbose prose when all structural signals tie.
                    let cur_concise = normalized_text.chars().count() <= 24;
                    let prev_concise = prev.text.chars().count() <= 24;
                    cur_concise && !prev_concise
                }
            }
        };
        if replace {
            best = Some((
                TitleCandidate {
                    text: normalized_text,
                    cell: [r, c],
                    score: r2_score,
                    reasons,
                },
                rank,
                ch,
                area_ratio,
            ));
        }
    }
    best.map(|(cand, _, _, _)| cand)
}

/// Extract structured `title_block` from a corner/perimeter grid table or text cluster.
/// All natural-language label lexicons live strictly in `domains::titleblock` under
/// `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` (`P1-11`, `BOMB-9`).
#[cfg(test)]
pub(crate) fn extract_title_block_rs(
    texts: &[TextItem],
    grid_tables: &[GridTableItem],
    bbox: Option<&BBoxDict>,
) -> Option<TitleBlockInfo> {
    extract_title_block_rs_with_aliases(texts, grid_tables, bbox, None)
}

fn select_best_titleblock_grid<'a>(
    grid_tables: &'a [GridTableItem],
    bb: &BBoxDict,
    ablated: bool,
    aliases: Option<&crate::cad_protocol::TitleBlockAliasMap>,
) -> Option<&'a GridTableItem> {
    let grid_label_lookup =
        |s: &str| crate::cad_protocol::exact_grid_tb_label_with_aliases(s, aliases);
    let mut best_gt: Option<&GridTableItem> = None;
    let mut best_score = 0usize;
    for gt in grid_tables {
        let cx = 0.5 * (gt.bbox[0] + gt.bbox[2]);
        let cy = 0.5 * (gt.bbox[1] + gt.bbox[3]);
        let gw = (gt.bbox[2] - gt.bbox[0]).abs();
        let gh = (gt.bbox[3] - gt.bbox[1]).abs();
        let covers_most_of_bbox = gw >= bb.width * 0.70 && gh >= bb.height * 0.70;
        let in_center_only = cx > bb.xmin + bb.width * 0.28
            && cx < bb.xmax - bb.width * 0.28
            && cy > bb.ymin + bb.height * 0.28
            && cy < bb.ymax - bb.height * 0.28;
        if !covers_most_of_bbox && in_center_only {
            continue;
        }
        let gt_struct = crate::cad_protocol::classify_grid_structure(
            &gt.grid,
            Some(gt.cells.as_slice()),
            grid_label_lookup,
        );
        if gt_struct.is_pure_columnar_record_table {
            continue;
        }
        let sc = if !ablated {
            let kw = crate::cad_protocol::count_tb_label_hits_via_hook_with_aliases(
                gt.grid.iter().flat_map(|row| row.iter().map(String::as_str)),
                aliases,
            );
            if kw >= 2 { kw } else { 0 }
        } else {
            let mut non_empty = 0usize;
            let mut bnf_hits = 0usize;
            for row in &gt.grid {
                for cell in row {
                    let t = cell.trim();
                    if !t.is_empty() {
                        non_empty += 1;
                        if crate::cad_protocol::is_strict_ratio_scale_bnf(t)
                            || crate::cad_protocol::is_valid_date_bnf(t)
                        {
                            bnf_hits += 1;
                        }
                    }
                }
            }
            let is_br = cx >= bb.xmin + bb.width * 0.50 && cy <= bb.ymin + bb.height * 0.45;
            let compact = gw <= bb.width * 0.65 && gh <= bb.height * 0.45;
            if non_empty >= 4 && ((is_br && compact) || bnf_hits >= 1 || covers_most_of_bbox) {
                bnf_hits * 40 + if is_br { 30 } else { 0 } + non_empty.min(25)
            } else {
                0
            }
        };
        if sc > best_score {
            best_score = sc;
            best_gt = Some(gt);
        }
    }
    best_gt
}

pub(crate) fn extract_title_block_rs_with_aliases(
    texts: &[TextItem],
    grid_tables: &[GridTableItem],
    bbox: Option<&BBoxDict>,
    aliases: Option<&crate::cad_protocol::TitleBlockAliasMap>,
) -> Option<TitleBlockInfo> {
    let bb = bbox?;
    let ablated = crate::cad_protocol::tb_ablated();
    let grid_label_lookup =
        |s: &str| crate::cad_protocol::exact_grid_tb_label_with_aliases(s, aliases);
    let canon_label_lookup =
        |s: &str| crate::cad_protocol::exact_tb_label_with_aliases(s, aliases);
    let best_gt = select_best_titleblock_grid(grid_tables, bb, ablated, aliases);

    let use_grid_lookup = best_gt.is_some();
    let exact_key_label = |raw: &str| {
        if use_grid_lookup {
            grid_label_lookup(raw)
        } else {
            canon_label_lookup(raw)
        }
    };
    let is_any_key_label = |raw: &str| -> bool {
        if exact_key_label(raw).is_some()
            || crate::cad_protocol::tb_hooks().is_some_and(|h| (h.is_label)(raw))
        {
            return true;
        }
        if let Some((lhs, _)) = raw.split_once([':', '：', ';', '；']) {
            if exact_key_label(lhs).is_some()
                || crate::cad_protocol::tb_hooks().is_some_and(|h| (h.is_label)(lhs))
            {
                return true;
            }
        }
        false
    };

    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_cells: Vec<(String, String)> = Vec::new();
    let raw_rows: Vec<String>;
    let tb_bbox: [f64; 4];
    let mut source: &'static str = "grid_table";

    let mut tb_grid: Vec<Vec<String>> = Vec::new();
    if let Some(gt) = best_gt {
        let gt_structure = crate::cad_protocol::classify_grid_structure(
            &gt.grid,
            Some(gt.cells.as_slice()),
            exact_key_label,
        );
        tb_bbox = gt.bbox;
        raw_rows = gt.rows.clone();
        tb_grid = gt.grid.clone();
        for r_idx in 0..gt.grid.len() {
            if gt_structure.row_in_columnar_band(r_idx) {
                continue;
            }
            let row = &gt.grid[r_idx];
            let mut c = 0usize;
            while c < row.len() {
                let cell_txt = row[c].trim();
                if cell_txt.is_empty() {
                    c += 1;
                    continue;
                }
                let is_ratio_or_time_split = |kp: &str, vp: &str| -> bool {
                    kp.chars().next_back().is_some_and(|ch| ch.is_ascii_digit())
                        && vp.chars().next().is_some_and(|ch| ch.is_ascii_digit())
                };
                // Check inline "KEY: VALUE" / "KEY：VALUE" / "KEY; VALUE" for raw_cells,
                // never splitting numeric ratios/times like `1:100` or `SCALE 1:100` (#4.19).
                if let Some((k_part, v_part)) = cell_txt.split_once([':', '：', ';', '；']) {
                    let kp = k_part.trim();
                    let vp = v_part.trim();
                    if !kp.is_empty()
                        && !vp.is_empty()
                        && (exact_key_label(kp).is_some() || !is_ratio_or_time_split(kp, vp))
                    {
                        raw_cells.push((kp.to_string(), vp.to_string()));
                    }
                }
                let mut matched_key: Option<&str> = None;
                let mut is_date_key = false;
                // Pass 1: EXACT label match across ALL multilingual labels (GB/EN/DIN/JIS/KS).
                if let Some((kl, is_dt)) = exact_key_label(cell_txt) {
                    matched_key = Some(kl);
                    is_date_key = is_dt;
                } else {
                    // Pass 2a: Explicit delimiter inline "KEY: VALUE" / "KEY; VALUE" ONLY when
                    // the left side is a recognized exact label; otherwise fall through to Pass 2b
                    // so space-prefixed values containing `:` like `SCALE 1:100` match (#4.16).
                    let mut consumed_2a = false;
                    if let Some((k_part, v_part)) = cell_txt.split_once([':', '：', ';', '；']) {
                        let vp = v_part.trim();
                        if !vp.is_empty() {
                            if let Some((kl, is_dt)) = exact_key_label(k_part) {
                                if !is_dt || is_valid_date_field(vp) {
                                    fields.entry(kl.to_string()).or_insert_with(|| vp.to_string());
                                    raw_cells.push((kl.to_string(), vp.to_string()));
                                }
                                consumed_2a = true;
                            }
                        }
                    }
                    if !consumed_2a {
                        if let Some((kl, is_dt, val)) =
                            crate::cad_protocol::tb_hooks().and_then(|h| (h.match_inline_prefix)(cell_txt))
                        {
                            // Pass 2b: Space-delimited or code-prefixed inline label (gated by domain lexicon).
                            if !is_dt || is_valid_date_field(&val) {
                                fields.entry(kl.to_string()).or_insert_with(|| val.clone());
                                raw_cells.push((kl.to_string(), val));
                            }
                        }
                    }
                }
                if let Some(kl) = matched_key {
                    let mut filled_left = false;
                    for nc in (c + 1)..row.len().min(c + 2) {
                        let v = row[nc].trim();
                        if v.is_empty() {
                            break;
                        }
                        if is_any_key_label(v) {
                            break;
                        }
                        if crate::cad_protocol::is_stacked_grid_header_pair(
                            &gt.grid,
                            r_idx,
                            c,
                            nc,
                            exact_key_label,
                        ) {
                            break;
                        }
                        if is_date_key && !is_valid_date_field(v) {
                            break;
                        }
                        fields.entry(kl.to_string()).or_insert_with(|| v.to_string());
                        raw_cells.push((kl.to_string(), v.to_string()));
                        filled_left = true;
                        break;
                    }
                    // Only canonical labels may borrow a value vertically, and never across a
                    // multi-row columnar record band.
                    if !filled_left
                        && r_idx + 1 < gt.grid.len()
                        && c < gt.grid[r_idx + 1].len()
                        && canon_label_lookup(cell_txt).is_some()
                        && !gt_structure.row_in_columnar_band(r_idx + 1)
                        && row.iter().all(|v| v.trim().is_empty() || is_any_key_label(v.trim()))
                    {
                        let below = gt.grid[r_idx + 1][c].trim();
                        if !below.is_empty()
                            && !is_any_key_label(below)
                            && (!is_date_key || is_valid_date_field(below))
                        {
                            fields.entry(kl.to_string()).or_insert_with(|| below.to_string());
                            raw_cells.push((kl.to_string(), below.to_string()));
                        }
                    }
                }
                c += 1;
            }
        }
    } else {
        // Fallback: bottom-right text cluster (also handles sparse sheets where smart_bbox clipped to the title block itself)
        let rx0 = bb.xmin + bb.width * 0.58;
        let ry1 = bb.ymin + bb.height * 0.30;
        let mut br_texts: Vec<&TextItem> = texts
            .iter()
            .filter(|t| t.x >= rx0 && t.y <= ry1 && t.etype != "ACAD_TABLE_CELL")
            .collect();
        if br_texts.len() < 4 && texts.len() <= 40 {
            let sctx_tb = cad_kernel::ScaleContext::from_span_and_text_h(bb.width, bb.height, 0.0);
            let pad = (bb.width.max(bb.height) * 0.002).max(sctx_tb.collinear_tol());
            let in_bb: Vec<&TextItem> = texts
                .iter()
                .filter(|t| {
                    t.x >= bb.xmin - pad
                        && t.x <= bb.xmax + pad
                        && t.y >= bb.ymin - pad
                        && t.y <= bb.ymax + pad
                        && t.etype != "ACAD_TABLE_CELL"
                })
                .collect();
            if in_bb.len() >= 4 {
                br_texts = in_bb;
            }
        }
        if ablated || br_texts.len() < 4 {
            return None;
        }
        let kw_hits = crate::cad_protocol::count_tb_label_hits_via_hook_with_aliases(
            br_texts.iter().map(|t| t.text.as_str()),
            aliases,
        );
        if kw_hits < 3 {
            return None;
        }
        source = "bottom_right_cluster";
        // Converge bottom-right cluster to the compact label-anchored sub-box before computing
        // `tb_bbox` and `raw_rows` so detached giant room/floor labels in the quadrant cannot
        // contaminate the ungridded title block.
        let compact_br = compact_ungridded_tb_texts(
            &br_texts,
            crate::cad_protocol::tb_hooks(),
            aliases,
        );
        let compact_kw_hits = crate::cad_protocol::count_tb_label_hits_via_hook_with_aliases(
            compact_br.iter().map(|t| t.text.as_str()),
            aliases,
        );
        if compact_br.len() >= 4 && compact_kw_hits >= 3 {
            br_texts = compact_br;
        }
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        for t in &br_texts {
            bx0 = bx0.min(t.x);
            by0 = by0.min(t.y);
            bx1 = bx1.max(t.x);
            by1 = by1.max(t.y);
        }
        let r2 = cad_kernel::ScaleContext::round_sig12;
        tb_bbox = [r2(bx0), r2(by0), r2(bx1), r2(by1)];
        let br_owned: Vec<TextItem> = br_texts.into_iter().cloned().collect();
        raw_rows = build_text_rows_rs(&br_owned).into_iter().map(|r| r.line).collect();
        for row_s in &raw_rows {
            let parts: Vec<&str> = row_s.split("  |  ").map(str::trim).filter(|s| !s.is_empty()).collect();
            for (idx, &cell_txt) in parts.iter().enumerate() {
                if let Some((kp, vp)) = cell_txt.split_once([':', '：', ';', '；']) {
                    let kp = kp.trim();
                    let vp = vp.trim();
                    let is_ratio_or_time = kp
                        .chars()
                        .next_back()
                        .is_some_and(|ch| ch.is_ascii_digit())
                        && vp.chars().next().is_some_and(|ch| ch.is_ascii_digit());
                    if !kp.is_empty() && !vp.is_empty() {
                        if let Some((kl, is_dt)) = exact_key_label(kp) {
                            raw_cells.push((kp.to_string(), vp.to_string()));
                            if !is_dt || is_valid_date_field(vp) {
                                fields.entry(kl.to_string()).or_insert_with(|| vp.to_string());
                            }
                        } else if let Some((kl, is_dt, val)) =
                            crate::cad_protocol::tb_hooks().and_then(|h| (h.match_inline_prefix)(cell_txt))
                        {
                            if !is_dt || is_valid_date_field(&val) {
                                fields.entry(kl.to_string()).or_insert_with(|| val.clone());
                                raw_cells.push((kl.to_string(), val));
                            }
                        } else if !is_ratio_or_time {
                            raw_cells.push((kp.to_string(), vp.to_string()));
                        }
                    } else if !kp.is_empty() && vp.is_empty() && idx + 1 < parts.len() {
                        let nxt = parts[idx + 1];
                        if !is_any_key_label(nxt) {
                            if let Some((kl, is_dt)) = exact_key_label(kp) {
                                if !is_dt || is_valid_date_field(nxt) {
                                    fields.entry(kl.to_string()).or_insert_with(|| nxt.to_string());
                                    raw_cells.push((kl.to_string(), nxt.to_string()));
                                }
                            }
                        }
                    }
                } else if idx + 1 < parts.len() {
                    let nxt = parts[idx + 1];
                    if !is_any_key_label(nxt) {
                        if let Some((kl, is_dt)) = exact_key_label(cell_txt) {
                            if !is_dt || is_valid_date_field(nxt) {
                                fields.entry(kl.to_string()).or_insert_with(|| nxt.to_string());
                                raw_cells.push((kl.to_string(), nxt.to_string()));
                            }
                        }
                    }
                }
            }
        }
        // Ungridded text below a label has no explicit cell association.
    }

    if tb_grid.is_empty() {
        tb_grid = raw_rows
            .iter()
            .map(|r| {
                r.split("  |  ")
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|r| !r.is_empty())
            .collect();
    }

    // Deterministic label-neighbor contract only (zero domain keyword/length heuristics):
    // When no explicit label cell matches, fields faithfully return None while full `grid` &
    // `title_block_raw_cells` are exposed for upstream LLM/VLM interpretation.
    let company = crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::Company,
    );
    let project = crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::Project,
    );
    let boilerplate_reason = |s: &str| -> Option<&'static str> {
        crate::cad_protocol::tb_boilerplate_reason(s)
    };

    let mut fields_rejected: Vec<RejectedTitleField> = Vec::new();
    let drawing_title = match crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::DrawingTitle,
    ) {
        Some(raw_v) => {
            let v = crate::cad_protocol::tb_hooks()
                .and_then(|h| (h.strip_title_prefix)(&raw_v))
                .map(str::to_string)
                .unwrap_or(raw_v);
            if let Some(reason) = boilerplate_reason(&v) {
                rule_telemetry::record_hit("titleblock.reject_title_boilerplate");
                fields_rejected.push(RejectedTitleField {
                    field: "drawing_title".to_string(),
                    value: v,
                    reason,
                });
                None
            } else if crate::cad_protocol::tb_is_explicit_title_label(&v) {
                rule_telemetry::record_hit("titleblock.reject_title_label_key");
                fields_rejected.push(RejectedTitleField {
                    field: "drawing_title".to_string(),
                    value: v,
                    reason: "label_key_not_value",
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };
    let drawing_no = match crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::DrawingNo,
    ) {
        Some(v) => {
            if let Some(reason) = validate_title_drawing_no(&v, is_strict_calendar_date, boilerplate_reason) {
                rule_telemetry::record_hit("titleblock.reject_drawing_no");
                fields_rejected.push(RejectedTitleField {
                    field: "drawing_no".to_string(),
                    value: v,
                    reason,
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };
    let scale = match crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::Scale,
    ) {
        Some(raw_v) => {
            let v = crate::cad_protocol::tb_hooks()
                .and_then(|h| (h.strip_scale_prefix)(&raw_v))
                .map(str::to_string)
                .unwrap_or(raw_v);
            if let Some(reason) = validate_title_scale(&v) {
                rule_telemetry::record_hit("titleblock.reject_scale");
                fields_rejected.push(RejectedTitleField {
                    field: "scale".to_string(),
                    value: v,
                    reason,
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };
    let date = match crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::Date,
    ) {
        Some(v) => {
            if !is_valid_date_field(&v) {
                rule_telemetry::record_hit("titleblock.reject_date");
                fields_rejected.push(RejectedTitleField {
                    field: "date".to_string(),
                    value: v,
                    reason: "invalid_date_format",
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };

    let mut captured_non_title: HashSet<String> = HashSet::new();
    for (k, v) in &fields {
        if !crate::cad_protocol::tb_is_title_key(k) {
            let comp: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            if !comp.is_empty() {
                captured_non_title.insert(comp);
            }
        }
    }
    let use_domain_exclusions = !crate::cad_protocol::tb_ablated();
    let drawing_title_candidate = score_title_block_candidate_unified(
        &tb_grid,
        best_gt,
        None,
        tb_bbox,
        texts,
        &captured_non_title,
        use_domain_exclusions,
    );

    let author = crate::cad_protocol::tb_lookup_slot(
        &fields,
        crate::cad_protocol::CanonicalTbSlot::Author,
    );

    Some(TitleBlockInfo {
        attribute_bbox: None,
        source,
        bbox: tb_bbox,
        company,
        project,
        drawing_title,
        drawing_title_candidate,
        drawing_no,
        scale,
        date,
        author,
        fields,
        fields_rejected,
        raw_rows,
        title_block_raw_cells: raw_cells,
        grid: tb_grid,
    })
}

/// Extract language-agnostic paragraph text blocks via pure layout & geometry:
/// 1) Standalone multi-line `MTEXT` blocks with >= 24 non-whitespace chars;
/// 2) >= 3 consecutive left-aligned vertical lines (X deviation <= 1.5 * med_h,
///    uniform line spacing within 0.8 * med_h .. 3.0 * med_h),
/// strictly excluding texts inside `grid_tables`, `native_tables`, `ole_tables`, or `title_block`.
pub(crate) fn extract_design_notes_rs(
    texts: &[TextItem],
    grid_tables: &[GridTableItem],
    native_tables: &[NativeTableItem],
    ole_tables: &[advanced_tables::OleTableItem],
    title_block: Option<&TitleBlockInfo>,
) -> Vec<DesignNoteBlock> {
    let floor = f64::MIN_POSITIVE * 1e16;
    let mut hs: Vec<f64> = texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > floor)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let (mut sx0, mut sy0, mut sx1, mut sy1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for t in texts {
        sx0 = sx0.min(t.x);
        sy0 = sy0.min(t.y);
        sx1 = sx1.max(t.x);
        sy1 = sy1.max(t.y);
    }
    let span_w = if sx0.is_finite() && sx1 >= sx0 { sx1 - sx0 } else { 0.0 };
    let span_h = if sy0.is_finite() && sy1 >= sy0 { sy1 - sy0 } else { 0.0 };
    let med_th = hs.get(hs.len() / 2).copied().unwrap_or_else(|| {
        let span = span_w.max(span_h);
        if span.is_finite() && span > floor {
            span * 0.005
        } else {
            1e-6
        }
    });
    let notes_sctx = cad_kernel::ScaleContext::from_span_and_text_h(
        span_w.max(med_th * 100.0),
        span_h.max(med_th * 100.0),
        med_th,
    );
    let notes_eps = notes_sctx.geom_eps();
    let table_pad = (med_th * 0.4).max(notes_sctx.collinear_tol());
    let in_box = |x: f64, y: f64, b: [f64; 4], pad: f64| -> bool {
        x >= b[0] - pad && x <= b[2] + pad && y >= b[1] - pad && y <= b[3] + pad
    };
    let in_any_table = |x: f64, y: f64| -> bool {
        grid_tables.iter().any(|g| in_box(x, y, g.bbox, table_pad))
            || native_tables.iter().any(|n| in_box(x, y, n.bbox, table_pad))
            || ole_tables.iter().any(|o| in_box(x, y, o.bbox, table_pad))
            || title_block
                .map(|tb| in_box(x, y, tb.text_bbox(), table_pad))
                .unwrap_or(false)
    };

    let r2 = cad_kernel::ScaleContext::round_sig12;
    let mut out: Vec<DesignNoteBlock> = Vec::new();
    let mut used: Vec<bool> = vec![false; texts.len()];

    // Rule 1: Standalone MTEXT paragraphs (>= 24 non-whitespace chars, OR concise >= 2-line
    // heading/numbered technical note with >= 10 non-whitespace chars, `P1-11`, `P1-F`, `ADV61-16`) outside tables/title_block.
    let starts_numbered_1 = |s: &str| -> bool {
        let t = s.trim();
        t.starts_with("1.")
            || t.starts_with("1、")
            || t.starts_with("1)")
            || t.starts_with("1）")
            || t.starts_with("(1)")
            || t.starts_with("（1）")
            || t.starts_with('①')
            || t.starts_with("- ")
            || t.starts_with("• ")
    };
    let starts_numbered_2 = |s: &str| -> bool {
        let t = s.trim();
        t.starts_with("2.")
            || t.starts_with("2、")
            || t.starts_with("2)")
            || t.starts_with("2）")
            || t.starts_with("(2)")
            || t.starts_with("（2）")
            || t.starts_with('②')
            || t.starts_with("- ")
            || t.starts_with("• ")
    };
    let is_plain_note_heading = |s: &str| -> bool {
        crate::cad_protocol::tb_is_plain_note_heading(s)
    };
    let is_short_heading_led_note = |ls: &[String]| -> bool {
        if ls.len() < 2 {
            return false;
        }
        let l0 = ls[0].trim();
        let l1 = ls[1].trim();
        is_plain_note_heading(l0)
            || starts_numbered_1(l1)
            || (starts_numbered_1(l0) && starts_numbered_2(l1))
    };
    for (idx, item) in texts.iter().enumerate() {
        if used[idx] || item.etype == "ACAD_TABLE_CELL" || item.etype == "ACAD_TABLE_FIELD" {
            continue;
        }
        if in_any_table(item.x, item.y) || item.etype != "MTEXT" {
            continue;
        }
        let trimmed = item.text.trim();
        let non_ws_chars = trimmed.chars().filter(|c| !c.is_whitespace()).count();
        let raw_lines: Vec<String> = trimmed
            .split('\n')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if non_ws_chars < 24 && !(non_ws_chars >= 10 && is_short_heading_led_note(&raw_lines)) {
            continue;
        }
        used[idx] = true;
        let mut lines = raw_lines;
        if lines.len() == 1 {
            let body = &lines[0];
            let mut split_lines = Vec::new();
            let mut cur = String::new();
            let chars: Vec<char> = body.chars().collect();
            for ci in 0..chars.len() {
                if ci > 2
                    && chars[ci - 1].is_whitespace()
                    && chars[ci].is_ascii_digit()
                    && ci + 1 < chars.len()
                    && (chars[ci + 1] == '、' || chars[ci + 1] == '.' || chars[ci + 1] == '）')
                {
                    if !cur.trim().is_empty() {
                        split_lines.push(cur.trim().to_string());
                        cur.clear();
                    }
                }
                cur.push(chars[ci]);
            }
            if !cur.trim().is_empty() {
                split_lines.push(cur.trim().to_string());
            }
            if split_lines.len() > 1 {
                lines = split_lines;
            }
        }
        let text_joined = lines.join("\n");
        let hdr_title = lines.first().cloned().unwrap_or_default();
        let (x0, y0, x1, y1) = if let Some(vb) = item.visual_bbox {
            (vb[0], vb[1], vb[2], vb[3])
        } else {
            let th = if item.height.is_finite() && item.height.abs() > notes_eps {
                item.height.abs()
            } else {
                med_th
            };
            let max_line_w = lines
                .iter()
                .map(|l| estimate_cad_text_width(l, th, 0.85))
                .fold(0.0_f64, f64::max)
                .max(th * 2.0);
            let total_h = (lines.len().max(1) as f64) * th * 1.35;
            (item.x, item.y - total_h, item.x + max_line_w, item.y)
        };
        out.push(DesignNoteBlock {
            header: hdr_title,
            bbox: [r2(x0), r2(y0), r2(x1), r2(y1)],
            line_count: lines.len(),
            lines,
            text: text_joined,
            space: None,
        });
    }

    // Rule 2: >= 3 consecutive left-aligned vertical lines with uniform spacing
    #[derive(Clone)]
    struct LineRow {
        x: f64,
        y: f64,
        x_end: f64,
        h: f64,
        bbox: [f64; 4],
        text: String,
    }

    let mut remaining: Vec<(usize, &TextItem)> = texts
        .iter()
        .enumerate()
        .filter(|&(idx, t)| {
            !used[idx]
                && t.etype != "ACAD_TABLE_CELL"
                && t.etype != "ACAD_TABLE_FIELD"
                && !in_any_table(t.x, t.y)
                && !t.text.trim().is_empty()
        })
        .collect();
    remaining.sort_by(|a, b| b.1.y.total_cmp(&a.1.y).then_with(|| a.1.x.total_cmp(&b.1.x)));

    // Merge short horizontal continuations on the same baseline (e.g. "1." + body text).
    // Since `remaining` is sorted by Y descending, track `prefix_max_h` for O(T) early break!
    let mut rows: Vec<LineRow> = Vec::new();
    let mut prefix_max_h = med_th;
    for (_idx, t) in remaining {
        let th = if t.height.is_finite() && t.height.abs() > notes_eps {
            t.height.abs()
        } else {
            med_th
        };
        let txt = t.text.trim();
        let est_w = estimate_cad_text_width(txt, th, 0.85).max(th);
        let t_bb = t
            .visual_bbox
            .unwrap_or([t.x, t.y, t.x + est_w, t.y + th]);
        let max_y_gap = prefix_max_h.max(th) * 0.45;
        let mut matched_idx: Option<usize> = None;
        for (ri, r) in rows.iter().enumerate().rev() {
            let dy = r.y - t.y;
            if dy > max_y_gap {
                break;
            }
            let ref_h = r.h.max(th).max(med_th);
            if dy.abs() <= ref_h * 0.45 && t.x >= r.x && (t.x - r.x_end) <= ref_h * 6.0 {
                matched_idx = Some(ri);
                break;
            }
        }
        if let Some(ri) = matched_idx {
            let last = &mut rows[ri];
            if !last.text.is_empty() {
                last.text.push(' ');
            }
            last.text.push_str(txt);
            last.x_end = last.x_end.max(t_bb[2]);
            last.bbox = [
                last.bbox[0].min(t_bb[0]),
                last.bbox[1].min(t_bb[1]),
                last.bbox[2].max(t_bb[2]),
                last.bbox[3].max(t_bb[3]),
            ];
        } else {
            prefix_max_h = prefix_max_h.max(th);
            rows.push(LineRow {
                x: t.x,
                y: t.y,
                x_end: t_bb[2],
                h: th,
                bbox: t_bb,
                text: txt.to_string(),
            });
        }
    }

    let mut row_used = vec![false; rows.len()];
    for i in 0..rows.len() {
        if row_used[i] {
            continue;
        }
        let anchor_x = rows[i].x;
        let x_tol = (med_th * 1.5).max(notes_eps);
        let step_min = (med_th * 0.8).max(notes_eps);
        let step_max = (med_th * 3.0).max(step_min * 2.0);

        let mut cluster_indices = vec![i];
        let mut prev_y = rows[i].y;
        let mut prev_dy: Option<f64> = None;

        for (j, rj) in rows.iter().enumerate().skip(i + 1) {
            if row_used[j] {
                continue;
            }
            let dy = prev_y - rj.y;
            if dy > step_max {
                break;
            }
            if dy < step_min {
                continue;
            }
            if (rj.x - anchor_x).abs() > x_tol {
                continue;
            }
            if let Some(pdy) = prev_dy {
                if dy > pdy * 1.85 || dy < pdy * 0.55 {
                    continue;
                }
            } else {
                prev_dy = Some(dy);
            }
            cluster_indices.push(j);
            prev_y = rj.y;
        }

        // Allow concise 2-line heading-led MCAD technical notes (e.g. "技术要求：" + "1. ...") (`V6-18c`)
        let is_heading_led_note = cluster_indices.len() == 2 && {
            let l0 = rows[cluster_indices[0]].text.trim();
            let l1 = rows[cluster_indices[1]].text.trim();
            let l0_heading = (l0.ends_with(':') || l0.ends_with('：'))
                && l0.chars().filter(|c| !c.is_whitespace()).count() <= 16;
            let l1_numbered = {
                let mut cs = l1.chars();
                match (cs.next(), cs.next()) {
                    (Some(c0), Some(c1))
                        if c0.is_ascii_digit() && matches!(c1, '.' | '、' | ')' | '）') =>
                    {
                        true
                    }
                    (Some('(' | '（'), Some(c1)) if c1.is_ascii_digit() => true,
                    _ => false,
                }
            };
            l0_heading && l1_numbered
        };
        if cluster_indices.len() < 3 && !is_heading_led_note {
            continue;
        }
        let non_ws_total: usize = cluster_indices
            .iter()
            .map(|&k| rows[k].text.chars().filter(|c| !c.is_whitespace()).count())
            .sum();
        if non_ws_total < 12 {
            continue;
        }

        let mut lines = Vec::with_capacity(cluster_indices.len());
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        for &k in &cluster_indices {
            row_used[k] = true;
            let r = &rows[k];
            bx0 = bx0.min(r.bbox[0]);
            by0 = by0.min(r.bbox[1]);
            bx1 = bx1.max(r.bbox[2]);
            by1 = by1.max(r.bbox[3]);
            lines.push(r.text.clone());
        }
        let text_joined = lines.join("\n");
        let hdr_title = lines.first().cloned().unwrap_or_default();
        out.push(DesignNoteBlock {
            header: hdr_title,
            bbox: [r2(bx0), r2(by0), r2(bx1), r2(by1)],
            line_count: lines.len(),
            lines,
            text: text_joined,
            space: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::objects::ObjectType;
    use crate::build_layer_states;
    use crate::cad_protocol::TitleBlockGridCell;
    use crate::geometry_core::resolve_active_layout;

    fn mk_text(x: f64, y: f64, h: f64, s: &str) -> TextItem {
        TextItem {
            x,
            y,
            cx: x,
            cy: y,
            text: s.to_string(),
            etype: "TEXT".to_string(),
            layer: "0".to_string(),
            aci: 7,
            rgb: None,
            height: h,
            handle: None,
            visual_bbox: None,
        }
    }

    #[test]
    fn short_cjk_title_beats_long_org_and_disclaimer_without_length_bias() {
        crate::ensure_domain_hooks_registered();
        let grid = vec![
            vec!["设计".to_string(), "张工".to_string(), "一层平面图".to_string()],
            vec![
                "校核".to_string(),
                "李工".to_string(),
                "某市建设工程项目管理咨询有限公司".to_string(),
            ],
            vec![
                "比例".to_string(),
                "1:100".to_string(),
                "本图未经出图专用章签章一律无效，施工单位不得擅自修改。".to_string(),
            ],
        ];
        let cells = vec![
            TitleBlockGridCell {
                row: 0,
                col: 0,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.08,
                max_height: 3.5,
                text: "设计".to_string(),
            },
            TitleBlockGridCell {
                row: 0,
                col: 1,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.08,
                max_height: 3.5,
                text: "张工".to_string(),
            },
            TitleBlockGridCell {
                row: 0,
                col: 2,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.24,
                max_height: 5.5,
                text: "一层平面图".to_string(),
            },
            TitleBlockGridCell {
                row: 1,
                col: 0,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.08,
                max_height: 3.5,
                text: "校核".to_string(),
            },
            TitleBlockGridCell {
                row: 1,
                col: 1,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.08,
                max_height: 3.5,
                text: "李工".to_string(),
            },
            TitleBlockGridCell {
                row: 1,
                col: 2,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.24,
                max_height: 4.5,
                text: "某市建设工程项目管理咨询有限公司".to_string(),
            },
            TitleBlockGridCell {
                row: 2,
                col: 2,
                rowspan: 1,
                colspan: 1,
                area_ratio: 0.20,
                max_height: 3.5,
                text: "本图未经出图专用章签章一律无效，施工单位不得擅自修改。".to_string(),
            },
        ];
        let captured: HashSet<String> = ["张工", "李工", "1:100"]
            .into_iter()
            .map(String::from)
            .collect();
        let cand = score_title_block_candidate_unified(
            &grid,
            None,
            Some((&cells, 3, 3)),
            [640.0, 0.0, 840.0, 60.0],
            &[],
            &captured,
            true,
        )
        .expect("short 5-char title must win");
        assert_eq!(cand.text, "一层平面图");
    }

    #[test]
    fn bilingual_signoff_headers_and_uniform_grid_are_rejected() {
        crate::ensure_domain_hooks_registered();
        let grid = vec![
            vec!["设计 DESIGNED BY".to_string(), "校核 CHECKED BY".to_string()],
            vec!["审定 APPROVED BY".to_string(), "制图 DRAWN BY".to_string()],
            vec!["施工图 FOR CONSTRUCTION".to_string(), "比例 SCALE".to_string()],
        ];
        // Equal-area, equal-height uniform sign-off grid -> must produce None.
        let cells: Vec<TitleBlockGridCell> = grid
            .iter()
            .enumerate()
            .flat_map(|(r, row)| {
                row.iter().enumerate().map(move |(c, txt)| TitleBlockGridCell {
                    row: r,
                    col: c,
                    rowspan: 1,
                    colspan: 1,
                    area_ratio: 1.0 / 6.0,
                    max_height: 3.5,
                    text: txt.clone(),
                })
            })
            .collect();
        let cand = score_title_block_candidate_unified(
            &grid,
            None,
            Some((&cells, 3, 2)),
            [640.0, 0.0, 840.0, 60.0],
            &[],
            &HashSet::new(),
            true,
        );
        assert!(
            cand.is_none(),
            "uniform bilingual sign-off header grid must not fabricate a drawing title: {cand:?}"
        );
    }

    #[test]
    fn ungridded_bottom_right_cluster_ignores_outlier_room_heading() {
        crate::ensure_domain_hooks_registered();
        let sheet_bb = BBoxDict {
            xmin: 0.0,
            ymin: 0.0,
            xmax: 841.0,
            ymax: 594.0,
            width: 841.0,
            height: 594.0,
        };
        let texts = vec![
            // Compact title-block cluster near bottom-right corner
            mk_text(670.0, 50.0, 3.5, "设计"),
            mk_text(710.0, 50.0, 3.5, "王工"),
            mk_text(765.0, 50.0, 5.2, "屋顶平面图"),
            mk_text(670.0, 32.0, 3.5, "校核"),
            mk_text(710.0, 32.0, 3.5, "赵工"),
            mk_text(765.0, 32.0, 3.5, "图号"),
            mk_text(805.0, 32.0, 3.5, "J-03"),
            mk_text(670.0, 14.0, 3.5, "比例"),
            mk_text(710.0, 14.0, 3.5, "1:100"),
            mk_text(765.0, 14.0, 3.5, "日期"),
            mk_text(805.0, 14.0, 3.5, "2026.06.01"),
            // Detached giant room label leaking into the bottom-right 42% x 30% quadrant
            mk_text(530.0, 155.0, 15.0, "高压配电间"),
        ];
        let tb = extract_title_block_rs(&texts, &[], Some(&sheet_bb))
            .expect("ungridded bottom_right_cluster should still extract");
        assert_eq!(tb.source, "bottom_right_cluster");
        assert_eq!(tb.drawing_no.as_deref(), Some("J-03"));
        assert_eq!(
            tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
            Some("屋顶平面图"),
            "outlier giant room heading must not hijack ungridded title candidate: {:?}",
            tb.drawing_title_candidate
        );
    }

    #[test]
    fn explicit_title_label_rejects_bilingual_header_labels_only() {
        assert!(crate::cad_protocol::tb_is_explicit_title_label("图纸名称"));
        assert!(crate::cad_protocol::tb_is_explicit_title_label("Drawing Title"));
        assert!(crate::cad_protocol::tb_is_explicit_title_label("DRAWING TITLE"));
        assert!(crate::cad_protocol::tb_is_explicit_title_label("图名"));
        assert!(crate::cad_protocol::tb_is_explicit_title_label("Sheet Title"));
        assert!(!crate::cad_protocol::tb_is_explicit_title_label("屋顶平面图"));
        assert!(!crate::cad_protocol::tb_is_explicit_title_label("Ground Floor Plan"));
    }

    #[test]
    fn paperspace_1_to_100_viewport_extracts_3x3_grid_table() {
        use acadrust::entities::{Line, Viewport};
        use acadrust::objects::Layout;
        use acadrust::tables::BlockRecord;
        use acadrust::types::Vector3;

        let mut doc = CadDocument::new();

        // 3x3 grid table in ModelSpace: x in [0..30_000], y in [0..15_000]
        for &y in &[0.0, 5_000.0, 10_000.0, 15_000.0] {
            doc.add_entity(EntityType::Line(Line::from_coords(
                0.0, y, 0.0, 30_000.0, y, 0.0,
            )))
            .expect("add model horizontal line");
        }
        for &x in &[0.0, 10_000.0, 20_000.0, 30_000.0] {
            doc.add_entity(EntityType::Line(Line::from_coords(
                x, 0.0, 0.0, x, 15_000.0, 0.0,
            )))
            .expect("add model vertical line");
        }

        // Ensure a PaperSpace layout bound to *Paper_Space
        let (layout_name, ps_br_h) = {
            let existing = doc.objects.values().find_map(|obj| {
                if let ObjectType::Layout(ly) = obj {
                    if !ly.name.eq_ignore_ascii_case("Model") && !ly.block_record.is_null() {
                        return Some((ly.name.clone(), ly.block_record));
                    }
                }
                None
            });
            if let Some(found) = existing {
                found
            } else {
                if doc.block_records.get("*Paper_Space").is_none() {
                    let mut br = BlockRecord::new("*Paper_Space");
                    br.handle = doc.allocate_handle();
                    let _ = doc.block_records.add(br);
                }
                let ps_h = doc
                    .block_records
                    .get("*Paper_Space")
                    .expect("*Paper_Space exists")
                    .handle;
                let ly_h = doc.allocate_handle();
                let mut ly = Layout::new("Layout1");
                ly.handle = ly_h;
                ly.block_record = ps_h;
                doc.objects.insert(ly_h, ObjectType::Layout(Box::new(ly)));
                ("Layout1".to_string(), ps_h)
            }
        };

        // 1:100 PaperSpace Viewport projecting [0..30_000, 0..15_000] -> [50..350, 75..225]
        let mut vp = Viewport::new();
        vp.common.layer = "0".to_string();
        vp.id = 2;
        vp.center = Vector3::new(200.0, 150.0, 0.0);
        vp.width = 400.0;
        vp.height = 200.0;
        vp.view_center = Vector3::ZERO;
        vp.view_target = Vector3::new(15_000.0, 7_500.0, 0.0);
        vp.view_direction = Vector3::UNIT_Z;
        vp.view_height = 20_000.0; // scale = 200 / 20_000 = 0.01 (1:100)
        vp.twist_angle = 0.0;
        vp.status.is_off = false;
        vp.off_screen = false;
        vp.dxf_status = Some(1);

        let vp_h = doc
            .add_entity(EntityType::Viewport(Box::new(vp)))
            .expect("add viewport");
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&eh| eh != vp_h);
        }
        if let Some(ps_br) = doc.block_records.iter_mut().find(|br| br.handle == ps_br_h) {
            ps_br.entity_handles.push(vp_h);
        }

        // PaperSpace texts positioned at the 9 projected cell centers
        let texts = vec![
            mk_text(100.0, 200.0, 3.5, "ITEM"),
            mk_text(200.0, 200.0, 3.5, "SPEC"),
            mk_text(300.0, 200.0, 3.5, "QTY"),
            mk_text(100.0, 150.0, 3.5, "P1"),
            mk_text(200.0, 150.0, 3.5, "DN100"),
            mk_text(300.0, 150.0, 3.5, "12"),
            mk_text(100.0, 100.0, 3.5, "P2"),
            mk_text(200.0, 100.0, 3.5, "DN150"),
            mk_text(300.0, 100.0, 3.5, "8"),
        ];

        let layer_states = build_layer_states(&doc);
        let (_, _, ents, _) =
            resolve_active_layout(&doc, &layout_name, &layer_states).expect("resolve PaperSpace");
        assert_eq!(
            ents.len(),
            1,
            "PaperSpace itself holds only the Viewport entity (no direct table lines)"
        );

        let paper_bb = BBoxDict::from_bounds(0.0, 0.0, 420.0, 297.0);
        let (tables, _, truncated, skipped) = extract_grid_tables_rs(
            &doc,
            &ents,
            &layer_states,
            &texts,
            &[],
            Some(&paper_bb),
            false,
            1.0,
            0.0,
        );
        assert!(!truncated, "unexpected truncation: {skipped:?}");
        assert_eq!(
            tables.len(),
            1,
            "3x3 grid table inside 1:100 PaperSpace viewport must be extracted"
        );
        let tbl = &tables[0];
        assert_eq!(tbl.row_count, 3);
        assert_eq!(tbl.col_count, 3);
        assert_eq!(tbl.grid[0], vec!["ITEM", "SPEC", "QTY"]);
        assert_eq!(tbl.grid[1], vec!["P1", "DN100", "12"]);
        assert_eq!(tbl.grid[2], vec!["P2", "DN150", "8"]);
        assert!((tbl.bbox[0] - 50.0).abs() < 1e-3, "bbox={:?}", tbl.bbox);
        assert!((tbl.bbox[1] - 75.0).abs() < 1e-3, "bbox={:?}", tbl.bbox);
        assert!((tbl.bbox[2] - 350.0).abs() < 1e-3, "bbox={:?}", tbl.bbox);
        assert!((tbl.bbox[3] - 225.0).abs() < 1e-3, "bbox={:?}", tbl.bbox);
    }

    #[test]
    fn touching_insert_frame_blocks_stay_isolated_per_instance_scope() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::BlockRecord;
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("FRAME_WITH_TB");
        br.handle = doc.allocate_handle();
        doc.block_records.add(br).unwrap();
        let mut blk_handles = Vec::new();
        for &y in &[0.0, 20.0, 40.0, 200.0] {
            let h = doc
                .add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 300.0, y, 0.0)))
                .unwrap();
            blk_handles.push(h);
        }
        for &x in &[0.0, 220.0, 260.0, 300.0] {
            let h = doc
                .add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 200.0, 0.0)))
                .unwrap();
            blk_handles.push(h);
        }
        if let Some(model) = doc.block_records.get_mut("*Model_Space") {
            model.entity_handles.retain(|h| !blk_handles.contains(h));
        }
        if let Some(blk) = doc.block_records.get_mut("FRAME_WITH_TB") {
            blk.entity_handles.extend(blk_handles);
        }
        // Two identical frame blocks touching edge-to-edge at x=300.
        let i1 = Insert::new("FRAME_WITH_TB", Vector3::new(0.0, 0.0, 0.0));
        let i2 = Insert::new("FRAME_WITH_TB", Vector3::new(300.0, 0.0, 0.0));
        doc.add_entity(EntityType::Insert(i1)).unwrap();
        doc.add_entity(EntityType::Insert(i2)).unwrap();

        let texts = vec![
            mk_text(240.0, 10.0, 3.0, "A"),
            mk_text(280.0, 10.0, 3.0, "1"),
            mk_text(240.0, 30.0, 3.0, "B"),
            mk_text(280.0, 30.0, 3.0, "2"),
            mk_text(540.0, 10.0, 3.0, "C"),
            mk_text(580.0, 10.0, 3.0, "3"),
            mk_text(540.0, 30.0, 3.0, "D"),
            mk_text(580.0, 30.0, 3.0, "4"),
        ];
        let ls = crate::build_layer_states(&doc);
        let (_, _, ents, _) = crate::resolve_active_layout(&doc, "Model", &ls).unwrap();
        let bb = BBoxDict::from_bounds(0.0, 0.0, 600.0, 200.0);
        let (tables, _, _, _) = extract_grid_tables_rs(&doc, &ents, &ls, &texts, &[], Some(&bb), false, 1.0, 0.0);
        assert!(
            tables.iter().all(|t| (t.bbox[2] - t.bbox[0]) <= 301.0),
            "touching INSERT instances must never merge into one cross-frame table: {:?}",
            tables.iter().map(|t| t.bbox).collect::<Vec<_>>()
        );
    }

    #[test]
    fn nested_touching_insert_frames_stay_isolated_while_child_subblocks_merge() {
        use super::{OrthoSeg, ScopeTable};

        let mut scopes = ScopeTable::new();
        let intern = |scopes: &mut ScopeTable, path: &[&str]| -> usize {
            let key: Vec<String> = path.iter().map(|s| (*s).to_string()).collect();
            scopes.intern(&key)
        };

        let root = intern(&mut scopes, &[]);
        let frame_a = intern(&mut scopes, &["OUTER", "FRAME_1"]);
        let frame_a_tb = intern(&mut scopes, &["OUTER", "FRAME_1", "TB_SUB"]);
        let frame_b = intern(&mut scopes, &["OUTER", "FRAME_2"]);

        // Two sibling frames inside the same outer wrapper stay isolated.
        assert!(!scopes.compatible(frame_a, frame_b));
        assert!(!scopes.compatible(frame_a_tb, frame_b));
        // Root model-space lines never bridge distinct INSERT scopes.
        assert!(!scopes.compatible(root, frame_a));
        // A frame and its own nested title-block sub-block merge to their LCA (`FRAME_1`).
        assert!(scopes.compatible(frame_a, frame_a_tb));
        let segs = [
            OrthoSeg { a: (0.0, 0.0), b: (1.0, 0.0), is_h: true, scope: frame_a },
            OrthoSeg { a: (0.0, 0.0), b: (0.0, 1.0), is_h: false, scope: frame_a_tb },
        ];
        let lca = scopes.common_component(&segs, &[0, 1]);
        assert_eq!(lca, frame_a);
    }

    #[test]
    fn extract_grid_tables_handles_inverted_component_and_column_clamp_bounds() {
        use acadrust::entities::Line;

        let mut doc = CadDocument::new();
        // Sheet-wide long lines raise p10_len so snap_tol (~1.263) exceeds small-component cap (0.8).
        for i in 0..10 {
            let y = 200.0 + i as f64 * 100.0;
            doc.add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 50.52, y, 0.0)))
                .unwrap();
        }
        // Small 3x3 orthogonal grid (comp_span = 40 -> comp_cap = max(0.8, 0.4) = 0.8 < snap_tol).
        for r in 0..3 {
            let y = r as f64 * 20.0;
            doc.add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 40.0, y, 0.0)))
                .unwrap();
            let x = r as f64 * 20.0;
            doc.add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 40.0, 0.0)))
                .unwrap();
        }
        // Narrow 3-line gridless table (tw = 4.0 -> tw*0.15 = 0.6 < med_th*0.8 = 0.8).
        for r in 0..3 {
            let y = 80.0 + r as f64 * 5.0;
            doc.add_entity(EntityType::Line(Line::from_coords(500.0, y, 0.0, 504.0, y, 0.0)))
                .unwrap();
        }
        let texts = vec![
            mk_text(5.0, 5.0, 1.0, "A"),
            mk_text(25.0, 25.0, 1.0, "B"),
            mk_text(500.5, 81.0, 1.0, "C1"),
            mk_text(502.5, 81.0, 1.0, "C2"),
            mk_text(500.5, 84.0, 1.0, "D1"),
            mk_text(502.5, 84.0, 1.0, "D2"),
        ];
        let ls = crate::build_layer_states(&doc);
        let (_, _, ents, _) = crate::resolve_active_layout(&doc, "Model", &ls).unwrap();
        let bb = BBoxDict::from_bounds(0.0, 0.0, 1000.0, 1200.0);
        let _ = extract_grid_tables_rs(&doc, &ents, &ls, &texts, &[], Some(&bb), false, 1.0, 0.0);
    }
}

