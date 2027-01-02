//! Exact Kuhn–Munkres (Hungarian) 1-to-1 primitive assignment and enclosed varying-text
//! `ATTDEF` / `ATTRIB` block attribute recovery for `blockify`.

use std::collections::HashSet;

use acadrust::entities::attribute_definition::{HorizontalAlignment, VerticalAlignment};
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::entities::{AttributeDefinition, AttributeEntity, Insert, Text};
use acadrust::{CadDocument, EntityType, Handle, Vector3};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

const INF_COST: f64 = 1.0e18;
const MAX_ATTRIB_TEXT_BYTES: usize = 32;

/// Exact Kuhn–Munkres (Hungarian) solver testing whether a complete 1-to-1 matching of size `m`
/// exists using only finite edge costs returned by `cost_fn(row, col)`.
pub(super) fn exact_bipartite_prim_match(
    m: usize,
    cost_fn: impl Fn(usize, usize) -> Option<f64>,
) -> bool {
    if m == 0 {
        return true;
    }
    let mut cost = vec![vec![INF_COST; m]; m];
    let mut any_row_empty = false;
    for (r, row) in cost.iter_mut().enumerate() {
        let mut ok = false;
        for (c, cell) in row.iter_mut().enumerate() {
            if let Some(v) = cost_fn(r, c) {
                if v.is_finite() && v >= 0.0 {
                    *cell = v;
                    ok = true;
                }
            }
        }
        if !ok {
            any_row_empty = true;
            break;
        }
    }
    if any_row_empty {
        return false;
    }

    // 1-indexed classic O(m^3) Hungarian algorithm with row/column potentials (m <= 48).
    let mut u = vec![0.0_f64; m + 1];
    let mut v = vec![0.0_f64; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];
    for i in 1..=m {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=m {
                if !used[j] {
                    let cur = cost[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    (1..=m).all(|j| {
        let r = p[j];
        r > 0 && cost[r - 1][j - 1] < INF_COST * 0.5
    })
}

#[derive(Clone)]
pub(super) struct TextCand {
    pub handle: Handle,
    pub bbox: [f64; 4],
    pub center: [f64; 2],
    pub height: f64,
    pub value: String,
    pub snapshot: Text,
}

pub(super) struct TextIndex {
    pub items: Vec<TextCand>,
    tree: Option<RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>>,
}

fn estimate_text_bbox(t: &Text) -> Option<[f64; 4]> {
    if !t.height.is_finite() || t.height <= 1e-5 {
        return None;
    }
    let trimmed = t.value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ATTRIB_TEXT_BYTES {
        return None;
    }
    let wf = if t.width_factor.is_finite() && t.width_factor > 0.1 {
        t.width_factor
    } else {
        1.0
    };
    let w = (trimmed.chars().count() as f64) * 0.65 * t.height * wf;
    let h = t.height;
    let anchor = if matches!(t.horizontal_alignment, TextHorizontalAlignment::Left)
        && matches!(t.vertical_alignment, TextVerticalAlignment::Baseline)
    {
        [t.insertion_point.x, t.insertion_point.y]
    } else if let Some(ap) = t.alignment_point {
        [ap.x, ap.y]
    } else {
        [t.insertion_point.x, t.insertion_point.y]
    };
    let (sr, cr) = t.rotation.sin_cos();
    let x0_local = match t.horizontal_alignment {
        TextHorizontalAlignment::Center | TextHorizontalAlignment::Middle => -0.5 * w,
        TextHorizontalAlignment::Right => -w,
        _ => 0.0,
    };
    let y0_local = match t.vertical_alignment {
        TextVerticalAlignment::Middle => -0.5 * h,
        TextVerticalAlignment::Top => -h,
        _ => 0.0,
    };
    let corners = [
        [x0_local, y0_local],
        [x0_local + w, y0_local],
        [x0_local + w, y0_local + h],
        [x0_local, y0_local + h],
    ];
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for c in corners {
        let wx = anchor[0] + c[0] * cr - c[1] * sr;
        let wy = anchor[1] + c[0] * sr + c[1] * cr;
        min_x = min_x.min(wx);
        min_y = min_y.min(wy);
        max_x = max_x.max(wx);
        max_y = max_y.max(wy);
    }
    Some([min_x, min_y, max_x, max_y])
}

impl TextIndex {
    pub(super) fn build(doc: &CadDocument) -> Self {
        let ms_handle = doc.header.model_space_block_handle;
        let mut items = Vec::new();
        for e in doc.entities() {
            let EntityType::Text(t) = e else {
                continue;
            };
            if t.common.owner_handle != ms_handle || t.insertion_point.z.abs() > 1e-4 {
                continue;
            }
            let Some(bbox) = estimate_text_bbox(t) else {
                continue;
            };
            items.push(TextCand {
                handle: t.common.handle,
                bbox,
                center: [0.5 * (bbox[0] + bbox[2]), 0.5 * (bbox[1] + bbox[3])],
                height: t.height,
                value: t.value.trim().to_owned(),
                snapshot: (**t).clone(),
            });
        }
        let tree = if items.is_empty() {
            None
        } else {
            let geoms: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = items
                .iter()
                .enumerate()
                .map(|(i, tc)| {
                    GeomWithData::new(
                        Rectangle::from_corners([tc.bbox[0], tc.bbox[1]], [tc.bbox[2], tc.bbox[3]]),
                        i,
                    )
                })
                .collect();
            Some(RTree::bulk_load(geoms))
        };
        Self { items, tree }
    }

    /// Find the unique unclaimed `Text` strictly enclosed inside `inst_bbox` (if exactly one).
    fn unique_inside(
        &self,
        inst_bbox: [f64; 4],
        claimed: &HashSet<Handle>,
        eps: f64,
    ) -> Option<usize> {
        let tree = self.tree.as_ref()?;
        let env = AABB::from_corners([inst_bbox[0], inst_bbox[1]], [inst_bbox[2], inst_bbox[3]]);
        let inset = 0.25 * eps;
        let mut found: Option<usize> = None;
        for it in tree.locate_in_envelope_intersecting(env) {
            let tc = &self.items[it.data];
            if claimed.contains(&tc.handle) {
                continue;
            }
            let inside = tc.center[0] >= inst_bbox[0] + inset
                && tc.center[0] <= inst_bbox[2] - inset
                && tc.center[1] >= inst_bbox[1] + inset
                && tc.center[1] <= inst_bbox[3] - inset;
            if inside {
                if found.is_some() {
                    return None;
                }
                found = Some(it.data);
            }
        }
        found
    }
}

/// Match one varying enclosed `Text` label per instance across an accepted closed-boundary block
/// cluster. Returns `Some(text_indices)` aligned 1-to-1 with `inst_bboxes_centroids` when every
/// instance holds exactly one compatible text and at least two distinct values exist.
pub(super) fn match_cluster_varying_texts(
    text_idx: &TextIndex,
    inst_bboxes_centroids: &[([f64; 4], [f64; 2])],
    tmpl_diag: f64,
    claimed: &HashSet<Handle>,
    eps: f64,
) -> Option<Vec<usize>> {
    if inst_bboxes_centroids.len() < 2 || text_idx.items.is_empty() {
        return None;
    }
    let mut matched = Vec::with_capacity(inst_bboxes_centroids.len());
    let mut seen_handles = HashSet::new();
    let mut distinct_vals = HashSet::new();
    for &(bbox, _) in inst_bboxes_centroids {
        let ti = text_idx.unique_inside(bbox, claimed, eps)?;
        let tc = &text_idx.items[ti];
        if !seen_handles.insert(tc.handle) {
            return None;
        }
        distinct_vals.insert(tc.value.as_str());
        matched.push(ti);
    }
    if distinct_vals.len() < 2 {
        return None;
    }
    let t0 = &text_idx.items[matched[0]];
    let c0 = inst_bboxes_centroids[0].1;
    let d0 = (t0.center[0] - c0[0]).hypot(t0.center[1] - c0[1]);
    for (k, &ti) in matched.iter().enumerate().skip(1) {
        let tk = &text_idx.items[ti];
        if tk.height < 0.75 * t0.height || tk.height > 1.25 * t0.height {
            return None;
        }
        let ck = inst_bboxes_centroids[k].1;
        let dk = (tk.center[0] - ck[0]).hypot(tk.center[1] - ck[1]);
        if (dk - d0).abs() > 0.35 * tmpl_diag {
            return None;
        }
    }
    Some(matched)
}

fn map_halign(h: TextHorizontalAlignment) -> HorizontalAlignment {
    match h {
        TextHorizontalAlignment::Left => HorizontalAlignment::Left,
        TextHorizontalAlignment::Center => HorizontalAlignment::Center,
        TextHorizontalAlignment::Right => HorizontalAlignment::Right,
        TextHorizontalAlignment::Aligned => HorizontalAlignment::Aligned,
        TextHorizontalAlignment::Middle => HorizontalAlignment::Middle,
        TextHorizontalAlignment::Fit => HorizontalAlignment::Fit,
    }
}

fn map_valign(v: TextVerticalAlignment) -> VerticalAlignment {
    match v {
        TextVerticalAlignment::Baseline => VerticalAlignment::Baseline,
        TextVerticalAlignment::Bottom => VerticalAlignment::Bottom,
        TextVerticalAlignment::Middle => VerticalAlignment::Middle,
        TextVerticalAlignment::Top => VerticalAlignment::Top,
    }
}

/// Add a single `TAG` `AttributeDefinition` into `blk_name` and mark `has_attributes = true`.
pub(super) fn add_tag_attdef(
    doc: &mut CadDocument,
    blk_name: &str,
    br_handle: Handle,
    tmpl_text: &Text,
    origin: [f64; 2],
) -> Option<Handle> {
    let mut def = AttributeDefinition::new(
        "TAG".to_owned(),
        "Tag".to_owned(),
        tmpl_text.value.trim().to_owned(),
    );
    def.common.owner_handle = br_handle;
    def.common.layer = tmpl_text.common.layer.clone();
    def.common.color = tmpl_text.common.color;
    def.insertion_point = Vector3::new(
        tmpl_text.insertion_point.x - origin[0],
        tmpl_text.insertion_point.y - origin[1],
        0.0,
    );
    if let Some(ap) = tmpl_text.alignment_point {
        def.alignment_point = Vector3::new(ap.x - origin[0], ap.y - origin[1], 0.0);
    }
    def.height = tmpl_text.height;
    def.rotation = tmpl_text.rotation;
    def.width_factor = tmpl_text.width_factor;
    def.oblique_angle = tmpl_text.oblique_angle;
    def.text_style = tmpl_text.style.clone();
    def.horizontal_alignment = map_halign(tmpl_text.horizontal_alignment);
    def.vertical_alignment = map_valign(tmpl_text.vertical_alignment);
    let h = doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).ok()?;
    if let Some(br) = doc.block_records.get_mut(blk_name) {
        br.flags.has_attributes = true;
    }
    Some(h)
}

/// Populate `ins` with a freshly-handled `ATTRIB` + `SEQEND` chain matching `inst_text`.
pub(super) fn attach_tag_attrib_to_insert(
    doc: &mut CadDocument,
    ins: &mut Insert,
    attdef_handle: Handle,
    inst_text: &Text,
) {
    ins.common.handle = doc.allocate_handle();
    let mut att = AttributeEntity::new("TAG".to_owned(), inst_text.value.trim().to_owned());
    att.common.handle = doc.allocate_handle();
    att.common.owner_handle = ins.common.handle;
    att.common.layer = inst_text.common.layer.clone();
    att.common.color = inst_text.common.color;
    att.attdef_handle = attdef_handle;
    att.insertion_point = inst_text.insertion_point;
    att.horizontal_alignment = map_halign(inst_text.horizontal_alignment);
    att.vertical_alignment = map_valign(inst_text.vertical_alignment);
    att.alignment_point = if att.horizontal_alignment.to_value() == 0
        && att.vertical_alignment.to_value() == 0
    {
        Vector3::ZERO
    } else {
        inst_text.alignment_point.unwrap_or(inst_text.insertion_point)
    };
    att.height = inst_text.height;
    att.rotation = inst_text.rotation;
    att.width_factor = inst_text.width_factor;
    att.oblique_angle = inst_text.oblique_angle;
    att.text_style = inst_text.style.clone();
    ins.attributes.push(att);
    ins.seqend_handle = Some(doc.allocate_handle());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hungarian_finds_complete_matching_where_greedy_fails() {
        // Row 0 can match Col 0 (cost 0.1) or Col 1 (cost 0.2).
        // Row 1 can ONLY match Col 0 (cost 0.1).
        // Greedy picks (0->0) and gets stuck on Row 1; Hungarian finds (0->1, 1->0).
        let ok = exact_bipartite_prim_match(2, |r, c| match (r, c) {
            (0, 0) => Some(0.1),
            (0, 1) => Some(0.2),
            (1, 0) => Some(0.1),
            _ => None,
        });
        assert!(ok);
        let impossible = exact_bipartite_prim_match(2, |r, c| match (r, c) {
            (0, 0) => Some(0.1),
            (1, 0) => Some(0.2),
            _ => None,
        });
        assert!(!impossible);
    }
}
