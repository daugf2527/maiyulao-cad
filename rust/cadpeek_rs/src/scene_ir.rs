//! Pure, general-purpose, zero-domain-coupling Scene Intermediate Representation (IR)
//! and spatial/topological query primitives for CAD drawings.
//!
//! Provides:
//! - [`XClipIndex`]: O(N) SpatialFilter index with base-point & inverted-clip support.
//! - [`LayerTable`] & [`NormalizedLayerState`]: Case-insensitive layer visibility & `0`-layer inheritance.
//! - [`SceneMat2D`]: Exact 2D affine + OCS + mirror + MINSERT + XCLIP normalizer.
//! - [`DrawingUnits`]: `$INSUNITS` resolver (zero hardcoded `1e-6` assumptions).
//! - Font-aware text decoding (`decode_cad_text_for_font`), `<>` dimension substitution, missing SHX telemetry.
//! - [`NormalizedScene`] + `rstar::RTree` spatial indexes + 8-slot [`SCENE_CACHE`] LRU cache.
//! - 3 universal AI query primitives:
//!   - [`query_scene_entities_rs`]
//!   - [`list_block_instances_rs`]
//!   - [`extract_closed_loops_rs`]

use acadrust::entities::{
    AttachmentPoint, AttributeEntity, Dimension, Entity, EntityCommon,
    HorizontalAlignment, Insert, LwPolyline, MText, Polyline2D, Spline, Text, VerticalAlignment,
    Viewport,
};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::{CadDocument, Color, EntityType, Handle};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::{PI, TAU};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const MAX_BLOCK_DEPTH: usize = crate::MAX_BLOCK_DEPTH;
pub const MAX_MINSERT_DIM: u16 = crate::MAX_MINSERT_GRID as u16;
const SCENE_CACHE_CAPACITY: usize = 8;
const DEFAULT_SCENE_CACHE_MB: usize = 128;
const SCENE_TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

// ===========================================================================
// 1. O(N) XClipIndex
// ===========================================================================

/// Spatial clipping boundary extracted from an AutoCAD `SpatialFilter` object.
#[derive(Debug, Clone, PartialEq)]
pub struct XClipPoly {
    /// Boundary vertices in block-definition local XY space (expanded to 4 corners for 2-pt rects).
    pub boundary_points: Vec<[f64; 2]>,
    /// True when `ACAD_XREC_ROUNDTRIP` marks an inverted (outside-kept) clip boundary.
    pub inverted: bool,
    pub front_clip: Option<f64>,
    pub back_clip: Option<f64>,
}

/// O(N) lookup table mapping `Insert` handles (and extension dictionary handles) to `XClipPoly`.
#[derive(Debug, Clone, Default)]
pub struct XClipIndex {
    pub by_insert_handle: HashMap<u64, XClipPoly>,
    pub by_xdic_handle: HashMap<u64, XClipPoly>,
}

fn expand_spatial_boundary(sf: &SpatialFilter) -> Option<Vec<[f64; 2]>> {
    if !sf.display_enabled || sf.boundary_points.len() < 2 {
        return None;
    }
    if sf.boundary_points.len() == 2 {
        let p0 = sf.boundary_points[0];
        let p1 = sf.boundary_points[1];
        let (x0, x1) = (p0.x.min(p1.x), p0.x.max(p1.x));
        let (y0, y1) = (p0.y.min(p1.y), p0.y.max(p1.y));
        if !x0.is_finite()
            || !y0.is_finite()
            || !x1.is_finite()
            || !y1.is_finite()
            || (x1 - x0) < 1e-12
            || (y1 - y0) < 1e-12
        {
            return None;
        }
        Some(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
    } else {
        let pts: Vec<[f64; 2]> = sf
            .boundary_points
            .iter()
            .filter(|p| p.x.is_finite() && p.y.is_finite())
            .map(|p| [p.x, p.y])
            .collect();
        if pts.len() >= 3 {
            Some(pts)
        } else {
            None
        }
    }
}

/// Build an [`XClipIndex`] in a single O(N) pass over `doc.objects.values()`.
pub fn build_xclip_index(doc: &CadDocument) -> XClipIndex {
    let mut dicts: HashMap<u64, &Dictionary> = HashMap::new();
    let mut spatial_filters: HashMap<u64, &SpatialFilter> = HashMap::new();
    let mut inverted_sf_owners: HashSet<u64> = HashSet::new();
    let mut filter_root_dics: Vec<&Dictionary> = Vec::new();

    for obj in doc.objects.values() {
        match obj {
            ObjectType::Dictionary(d) => {
                let h = d.handle.value();
                if h != 0 {
                    dicts.insert(h, d);
                }
                for (k, _) in &d.entries {
                    if k.eq_ignore_ascii_case("ACAD_FILTER") {
                        filter_root_dics.push(d);
                    } else if k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP") {
                        let ow = d.owner.value();
                        if ow != 0 {
                            inverted_sf_owners.insert(ow);
                        }
                    }
                }
            }
            ObjectType::SpatialFilter(sf) => {
                let h = sf.handle.value();
                if h != 0 {
                    spatial_filters.insert(h, sf);
                }
            }
            _ => {}
        }
    }

    let mut index = XClipIndex::default();
    for root_dic in filter_root_dics {
        let Some((_, filter_h)) = root_dic
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_FILTER"))
        else {
            continue;
        };
        let Some(filter_dic) = dicts.get(&filter_h.value()) else {
            continue;
        };
        let Some((_, spatial_h)) = filter_dic
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("SPATIAL"))
        else {
            continue;
        };
        let Some(sf) = spatial_filters.get(&spatial_h.value()) else {
            continue;
        };
        let Some(boundary_points) = expand_spatial_boundary(sf) else {
            continue;
        };
        let inverted = inverted_sf_owners.contains(&sf.handle.value());
        let clip = XClipPoly {
            boundary_points,
            inverted,
            front_clip: sf.front_clip,
            back_clip: sf.back_clip,
        };
        if root_dic.owner.value() != 0 {
            index
                .by_insert_handle
                .insert(root_dic.owner.value(), clip.clone());
        }
        if root_dic.handle.value() != 0 {
            index.by_xdic_handle.insert(root_dic.handle.value(), clip);
        }
    }
    index
}

impl XClipIndex {
    /// Look up the `XClipPoly` attached to an `Insert`, checking both handle and `xdictionary_handle`.
    pub fn get(&self, ins: &Insert) -> Option<&XClipPoly> {
        let h = ins.common.handle.value();
        if h != 0 {
            if let Some(c) = self.by_insert_handle.get(&h) {
                return Some(c);
            }
        }
        if let Some(xh) = ins.common.xdictionary_handle {
            if let Some(c) = self.by_xdic_handle.get(&xh.value()) {
                return Some(c);
            }
        }
        None
    }

    /// Transform the insert's clip polygon into WCS using `parent_mat * SceneMat2D::from_insert(ins, base_pt, 0, 0)`.
    pub fn clip_poly_wcs_with_mat(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: &SceneMat2D,
    ) -> Option<(Vec<[f64; 2]>, bool)> {
        let clip = self.get(ins)?;
        let mat = parent_mat.mul(&SceneMat2D::from_insert(ins, base_pt, 0, 0));
        let poly: Vec<[f64; 2]> = clip
            .boundary_points
            .iter()
            .map(|&[x, y]| {
                let (wx, wy) = mat.apply(x, y);
                [wx, wy]
            })
            .collect();
        Some((poly, clip.inverted))
    }

    /// Compute the finite WCS AABB for a non-inverted clip boundary on `ins` (respecting `base_pt`).
    /// Returns `None` when no clip exists or when the clip is inverted (unbounded exterior).
    pub fn clip_box_wcs(&self, ins: &Insert, base_pt: (f64, f64)) -> Option<[f64; 4]> {
        let (poly, inverted) = self.clip_poly_wcs_with_mat(ins, base_pt, &SceneMat2D::identity())?;
        if inverted {
            return None;
        }
        bbox_from_points(&poly)
    }

    /// Return `true` if WCS point `(wx, wy)` passes this insert's spatial clip (or if unclipped).
    pub fn point_inside_clip(&self, ins: &Insert, base_pt: (f64, f64), wx: f64, wy: f64) -> bool {
        self.point_inside_clip_with_mat(ins, base_pt, &SceneMat2D::identity(), wx, wy)
    }

    /// Return `true` if WCS point `(wx, wy)` passes this insert's clip under `parent_mat`.
    pub fn point_inside_clip_with_mat(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: &SceneMat2D,
        wx: f64,
        wy: f64,
    ) -> bool {
        let Some((poly, inverted)) = self.clip_poly_wcs_with_mat(ins, base_pt, parent_mat) else {
            return true;
        };
        let inside = point_in_polygon(wx, wy, &poly);
        if inverted {
            !inside
        } else {
            inside
        }
    }

    /// Conservative polygon/AABB check: returns `false` only when `bbox` is guaranteed outside clip.
    pub fn bbox_intersects_clip_with_mat(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: &SceneMat2D,
        bbox: [f64; 4],
    ) -> bool {
        let Some((poly, inverted)) = self.clip_poly_wcs_with_mat(ins, base_pt, parent_mat) else {
            return true;
        };
        let Some(clip_bb) = bbox_from_points(&poly) else {
            return true;
        };
        if !inverted {
            if !boxes_intersect(bbox, clip_bb) {
                return false;
            }
            let corners = [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ];
            if corners.iter().any(|&[x, y]| point_in_polygon(x, y, &poly)) {
                return true;
            }
            if poly
                .iter()
                .any(|&[px, py]| px >= bbox[0] && px <= bbox[2] && py >= bbox[1] && py <= bbox[3])
            {
                return true;
            }
            polygon_edges_intersect_bbox(&poly, bbox)
        } else {
            // Inverted clip: keep unless bbox is completely inside the excluded clip polygon
            // and no boundary edge crosses into the bbox.
            if !boxes_intersect(bbox, clip_bb) {
                return true;
            }
            let corners = [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ];
            let all_inside = corners.iter().all(|&[x, y]| point_in_polygon(x, y, &poly));
            if all_inside && !polygon_edges_intersect_bbox(&poly, bbox) {
                false
            } else {
                true
            }
        }
    }
}

// ===========================================================================
// 2. Case-Insensitive LayerTable & 0-Layer Inheritance
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NormalizedLayerState {
    pub visible: bool,
    pub frozen: bool,
    pub off: bool,
    pub aci: i16,
    pub true_color: Option<(u8, u8, u8)>,
}

/// Case-insensitive layer lookup table keyed by `name.to_ascii_lowercase()`.
#[derive(Debug, Clone, Default)]
pub struct LayerTable {
    pub states: HashMap<String, NormalizedLayerState>,
    pub canonical_names: HashMap<String, String>,
}

impl LayerTable {
    pub fn from_doc(doc: &CadDocument) -> Self {
        let mut states = HashMap::with_capacity(doc.layers.len() + 2);
        let mut canonical_names = HashMap::with_capacity(doc.layers.len() + 2);
        for ly in doc.layers.iter() {
            let key = ly.name.to_ascii_lowercase();
            let frozen = ly.is_frozen();
            let off = ly.is_off();
            let visible = ly.is_visible() && !frozen && !off;
            let (aci, true_color) = match ly.color {
                Color::Rgb { r, g, b } => (7, Some((r, g, b))),
                _ => (ly.color.index().unwrap_or(7) as i16, None),
            };
            states.insert(
                key.clone(),
                NormalizedLayerState {
                    visible,
                    frozen,
                    off,
                    aci,
                    true_color,
                },
            );
            canonical_names.insert(key, ly.name.clone());
        }
        states
            .entry("0".to_string())
            .or_insert(NormalizedLayerState {
                visible: true,
                frozen: false,
                off: false,
                aci: 7,
                true_color: None,
            });
        canonical_names
            .entry("0".to_string())
            .or_insert_with(|| "0".to_string());
        Self {
            states,
            canonical_names,
        }
    }

    pub fn get(&self, name: &str) -> Option<&NormalizedLayerState> {
        self.states.get(&name.to_ascii_lowercase())
    }

    pub fn canonical_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.canonical_names
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
            .unwrap_or(name)
    }

    pub fn is_visible(&self, layer_name: &str, vp_frozen: Option<&HashSet<String>>) -> bool {
        let key = layer_name.to_ascii_lowercase();
        if let Some(vf) = vp_frozen {
            if vf.contains(&key) {
                return false;
            }
        }
        self.states.get(&key).map(|s| s.visible).unwrap_or(true)
    }
}

pub fn build_normalized_layer_table(doc: &CadDocument) -> LayerTable {
    LayerTable::from_doc(doc)
}

/// Resolve an entity's effective layer: entities on layer `"0"` (or empty) inherit `parent_layer`.
pub fn resolve_effective_layer(ent_layer: &str, parent_layer: Option<&str>) -> String {
    if ent_layer == "0" || ent_layer.is_empty() {
        if let Some(parent) = parent_layer {
            if !parent.is_empty() {
                return parent.to_string();
            }
        }
    }
    if ent_layer.is_empty() {
        "0".to_string()
    } else {
        ent_layer.to_string()
    }
}

/// Build a case-insensitive (lowercased) `VPFROZEN` layer set from a `Viewport`.
pub fn build_vp_frozen_set(doc: &CadDocument, vp: &Viewport) -> HashSet<String> {
    if vp.frozen_layers.is_empty() {
        return HashSet::new();
    }
    let mut handle_to_lower: HashMap<Handle, String> = HashMap::with_capacity(doc.layers.len());
    for ly in doc.layers.iter() {
        handle_to_lower.insert(ly.handle, ly.name.to_ascii_lowercase());
    }
    let mut out = HashSet::with_capacity(vp.frozen_layers.len());
    for fh in &vp.frozen_layers {
        if let Some(name) = handle_to_lower.get(fh) {
            out.insert(name.clone());
        }
    }
    out
}

/// Lowercase an iterator of layer names into a case-insensitive `VPFROZEN` set.
pub fn normalize_vp_frozen_names<'a>(names: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    names.into_iter().map(|s| s.to_ascii_lowercase()).collect()
}

// ===========================================================================
// 3. True 2D Affine + OCS + Mirror + MINSERT + XCLIP Normalizer
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneMat2D {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

impl SceneMat2D {
    pub fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[inline]
    pub fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    #[inline]
    pub fn is_mirrored(&self) -> bool {
        self.det() < 0.0
    }

    #[inline]
    pub fn rotation_rad(&self) -> f64 {
        self.c.atan2(self.a)
    }

    #[inline]
    pub fn scale_est(&self) -> f64 {
        0.5 * (self.a.hypot(self.c) + self.b.hypot(self.d))
    }

    #[inline]
    pub fn is_conformal(&self) -> bool {
        let sx2 = self.a * self.a + self.c * self.c;
        let sy2 = self.b * self.b + self.d * self.d;
        let dot = self.a * self.b + self.c * self.d;
        (sx2 - sy2).abs() <= 1e-6 * sx2.max(sy2).max(1.0) && dot.abs() <= 1e-6 * sx2.max(1.0)
    }

    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.b * y + self.tx,
            self.c * x + self.d * y + self.ty,
        )
    }

    pub fn mul(&self, other: &SceneMat2D) -> SceneMat2D {
        SceneMat2D {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            tx: self.a * other.tx + self.b * other.ty + self.tx,
            ty: self.c * other.tx + self.d * other.ty + self.ty,
        }
    }

    /// Build block-definition -> parent transform for an `Insert` (including OCS Z-flip,
    /// `base_pt` offset, and `MINSERT` `(row_idx, col_idx)` grid spacing).
    pub fn from_insert(ins: &Insert, base_pt: (f64, f64), row_idx: u16, col_idx: u16) -> Self {
        let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
        let sx = mir * ins.x_scale();
        let sy = ins.y_scale();
        let eff_rot = mir * ins.rotation;
        let cr = eff_rot.cos();
        let sr = eff_rot.sin();

        // Grid offset is in INSERT's OCS rotated by `ins.rotation`, then OCS-flipped by `mir`
        let gx = (col_idx as f64) * ins.column_spacing;
        let gy = (row_idx as f64) * ins.row_spacing;
        let r_ocs_c = ins.rotation.cos();
        let r_ocs_s = ins.rotation.sin();
        let ix = mir * (ins.insert_point.x + gx * r_ocs_c - gy * r_ocs_s);
        let iy = ins.insert_point.y + gx * r_ocs_s + gy * r_ocs_c;

        let a = cr * sx;
        let b = -sr * sy;
        let c = sr * sx;
        let d = cr * sy;
        let tx = ix - (a * base_pt.0 + b * base_pt.1);
        let ty = iy - (c * base_pt.0 + d * base_pt.1);
        Self { a, b, c, d, tx, ty }
    }
}

#[inline]
pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    if normal_z < -0.999 {
        (-x, y)
    } else {
        (x, y)
    }
}

/// Negate polyline bulge under reflection so arc curvature stays on the mirrored side.
#[inline]
pub fn effective_bulge(bulge: f64, mirrored: bool) -> f64 {
    if mirrored {
        -bulge
    } else {
        bulge
    }
}

/// Compute exact world baseline text angle (radians) under entity OCS reflection and `SceneMat2D`.
pub fn effective_text_rotation_rad(mat: &SceneMat2D, ent_normal_z: f64, local_rot: f64) -> f64 {
    let (ux, uy) = ocs_xy(ent_normal_z, local_rot.cos(), local_rot.sin());
    let wx = mat.a * ux + mat.b * uy;
    let wy = mat.c * ux + mat.d * uy;
    if wx.hypot(wy) < 1e-12 {
        0.0
    } else {
        wy.atan2(wx)
    }
}

fn append_bulge_arc_world(pts: &mut Vec<[f64; 2]>, p0: (f64, f64), p1: (f64, f64), bulge: f64) {
    if bulge.abs() < 1e-6 {
        pts.push([p1.0, p1.1]);
        return;
    }
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        pts.push([p1.0, p1.1]);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_h = half.sin();
    if sin_h.abs() < 1e-9 {
        pts.push([p1.0, p1.1]);
        return;
    }
    let r = (chord / (2.0 * sin_h)).abs();
    let d_perp = r * half.cos() * if bulge >= 0.0 { 1.0 } else { -1.0 };
    let mx = 0.5 * (p0.0 + p1.0);
    let my = 0.5 * (p0.1 + p1.1);
    let nx = -dy / chord;
    let ny = dx / chord;
    let cx = mx + nx * d_perp;
    let cy = my + ny * d_perp;
    let a0 = (p0.1 - cy).atan2(p0.0 - cx);
    let steps = ((theta.abs() / (PI / 18.0)).ceil() as usize).clamp(4, 36);
    for s in 1..=steps {
        let a = a0 + theta * (s as f64) / (steps as f64);
        pts.push([cx + r * a.cos(), cy + r * a.sin()]);
    }
}

fn bulge_segment_length_and_area(p0: (f64, f64), p1: (f64, f64), bulge: f64) -> (f64, f64) {
    let chord = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    if chord < 1e-12 {
        return (0.0, 0.0);
    }
    if bulge.abs() < 1e-9 {
        return (chord, 0.0);
    }
    let theta = 4.0 * bulge.atan();
    let sin_half = (0.5 * theta).sin();
    if sin_half.abs() < 1e-12 {
        return (chord, 0.0);
    }
    let r = (chord / (2.0 * sin_half)).abs();
    let arc_len = r * theta.abs();
    let seg_area = 0.5 * r * r * (theta - theta.sin());
    (arc_len, seg_area)
}

fn poly_length_and_area(pts: &[((f64, f64), f64)], closed: bool) -> (f64, f64) {
    let n = pts.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let segs = if closed { n } else { n - 1 };
    let mut total_len = 0.0;
    let mut shoelace2 = 0.0;
    let mut bulge_area = 0.0;
    for i in 0..segs {
        let (p0, bulge) = pts[i];
        let (p1, _) = pts[(i + 1) % n];
        let (sl, sa) = bulge_segment_length_and_area(p0, p1, bulge);
        total_len += sl;
        if closed {
            shoelace2 += p0.0 * p1.1 - p1.0 * p0.1;
            bulge_area += sa;
        }
    }
    let area = if closed {
        (0.5 * shoelace2 + bulge_area).abs()
    } else {
        0.0
    };
    (total_len, area)
}

fn tessellate_poly_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal_z: f64,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64) {
    let n = raw_pts.len();
    if n < 2 {
        let pts = raw_pts
            .iter()
            .map(|&((x, y), _)| {
                let (ox, oy) = ocs_xy(normal_z, x, y);
                let (wx, wy) = mat.apply(ox, oy);
                [wx, wy]
            })
            .collect();
        return (pts, 0.0, 0.0);
    }
    let ocs_mir = normal_z < -0.999;
    let segs = if closed { n } else { n - 1 };
    let mut ocs_pts = Vec::with_capacity(n + 8);
    let p_first = ocs_xy(normal_z, raw_pts[0].0 .0, raw_pts[0].0 .1);
    ocs_pts.push([p_first.0, p_first.1]);
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = ocs_xy(normal_z, x0, y0);
        let p1 = ocs_xy(normal_z, x1, y1);
        let eff_b = effective_bulge(b0, ocs_mir);
        append_bulge_arc_world(&mut ocs_pts, p0, p1, eff_b);
    }
    // Remove duplicated closing endpoint if closed (points ring kept distinct)
    if closed && ocs_pts.len() > 2 {
        let first = ocs_pts[0];
        let last = ocs_pts[ocs_pts.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
            ocs_pts.pop();
        }
    }
    let world_pts: Vec<[f64; 2]> = ocs_pts
        .into_iter()
        .map(|[x, y]| {
            let (wx, wy) = mat.apply(x, y);
            [wx, wy]
        })
        .collect();

    let (len, area) = if mat.is_conformal() {
        let s = mat.a.hypot(mat.c);
        let (l0, a0) = poly_length_and_area(raw_pts, closed);
        (l0 * s, a0 * s * s)
    } else {
        let l = polyline_perimeter(&world_pts, closed);
        let a = if closed {
            contour_signed_area(&world_pts).abs()
        } else {
            0.0
        };
        (l, a)
    };
    (world_pts, len, area)
}

fn tessellate_poly_ocs_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    elevation: f64,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64) {
    if normal.x.abs() < 1e-6 && normal.y.abs() < 1e-6 {
        return tessellate_poly_world(raw_pts, closed, normal.z, mat);
    }
    let n = raw_pts.len();
    if n < 2 {
        let pts = raw_pts
            .iter()
            .map(|&((x, y), _)| {
                let (ox, oy) = crate::ocs_to_wcs_xy(normal, x, y, elevation);
                let (wx, wy) = mat.apply(ox, oy);
                [wx, wy]
            })
            .collect();
        return (pts, 0.0, 0.0);
    }
    let segs = if closed { n } else { n - 1 };
    let mut local_pts: Vec<[f64; 2]> = Vec::with_capacity(n + 8);
    local_pts.push([raw_pts[0].0 .0, raw_pts[0].0 .1]);
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        append_bulge_arc_world(&mut local_pts, (x0, y0), (x1, y1), b0);
    }
    if closed && local_pts.len() > 2 {
        let first = local_pts[0];
        let last = local_pts[local_pts.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
            local_pts.pop();
        }
    }
    let world_pts: Vec<[f64; 2]> = local_pts
        .into_iter()
        .map(|[lx, ly]| {
            let (ox, oy) = crate::ocs_to_wcs_xy(normal, lx, ly, elevation);
            let (wx, wy) = mat.apply(ox, oy);
            [wx, wy]
        })
        .collect();
    let len = polyline_perimeter(&world_pts, closed);
    let area = if closed {
        contour_signed_area(&world_pts).abs()
    } else {
        0.0
    };
    (world_pts, len, area)
}

// ===========================================================================
// 4. $INSUNITS Unit Resolver
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DrawingUnits {
    pub insunits_code: i16,
    pub name: String,
    pub to_meters: Option<f64>,
    pub to_mm: Option<f64>,
}

/// Resolve an AutoCAD `$INSUNITS` code (`0..=24`) to exact scale factors (`None` when unitless/unknown).
pub fn drawing_units_from_code(code: i16) -> DrawingUnits {
    let (name, to_meters): (String, Option<f64>) = match code {
        0 => ("Unitless".to_string(), None),
        1 => ("Inches".to_string(), Some(0.0254)),
        2 => ("Feet".to_string(), Some(0.3048)),
        3 => ("Miles".to_string(), Some(1609.344)),
        4 => ("Millimeters".to_string(), Some(0.001)),
        5 => ("Centimeters".to_string(), Some(0.01)),
        6 => ("Meters".to_string(), Some(1.0)),
        7 => ("Kilometers".to_string(), Some(1000.0)),
        8 => ("Microinches".to_string(), Some(2.54e-8)),
        9 => ("Mils".to_string(), Some(2.54e-5)),
        10 => ("Yards".to_string(), Some(0.9144)),
        11 => ("Angstroms".to_string(), Some(1e-10)),
        12 => ("Nanometers".to_string(), Some(1e-9)),
        13 => ("Microns".to_string(), Some(1e-6)),
        14 => ("Decimeters".to_string(), Some(0.1)),
        15 => ("Decameters".to_string(), Some(10.0)),
        16 => ("Hectometers".to_string(), Some(100.0)),
        17 => ("Gigameters".to_string(), Some(1e9)),
        18 => ("Astronomical Units".to_string(), Some(1.495978707e11)),
        19 => ("Light Years".to_string(), Some(9.4607304725808e15)),
        20 => ("Parsecs".to_string(), Some(3.085677581491367e16)),
        21 => ("US Survey Feet".to_string(), Some(1200.0 / 3937.0)),
        22 => ("US Survey Inches".to_string(), Some(100.0 / 3937.0)),
        23 => ("US Survey Yards".to_string(), Some(3600.0 / 3937.0)),
        24 => ("US Survey Miles".to_string(), Some(1609.3472186944373)),
        _ => (format!("Unknown({code})"), None),
    };
    DrawingUnits {
        insunits_code: code,
        name,
        to_meters,
        to_mm: to_meters.map(|m| m * 1000.0),
    }
}

pub fn resolve_drawing_units(doc: &CadDocument) -> DrawingUnits {
    drawing_units_from_code(doc.header.insertion_units)
}

// ===========================================================================
// 5. Font-Aware Text Decoding, <> Substitution & Missing SHX Telemetry
// ===========================================================================

/// Decode AutoCAD escapes (`%%c/d/p`, `%%130..134`, `\M+5XXXX`, `\U+XXXX`) with font-aware rebar byte decoding.
///
/// Delegates directly to `crate::decode_cad_text_with_font_rs` (single source of truth across all pipelines).
pub fn decode_cad_text_for_font(raw: &str, font_name: &str) -> String {
    crate::decode_cad_text_with_font_rs(raw, font_name)
}

/// Strip MTEXT control codes while decoding CAD escapes using `font_name`.
/// Delegates to `crate::strip_mtext_formatting_with_font` as the single source of truth so
/// `inspect` and `query` agree on `\P` line breaks, `\S` stacked tolerances, and lowercase codes.
pub fn strip_mtext_formatting_for_font(raw: &str, font_name: &str) -> String {
    crate::strip_mtext_formatting_with_font(raw, font_name)
}

fn format_cad_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-6 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{:.4}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Replace every `<>` placeholder in a dimension override string with `actual_measurement`.
/// When `override_text` is empty, returns the formatted measurement directly.
pub fn substitute_dim_measurement(override_text: &str, actual_measurement: f64) -> String {
    let meas_str = format_cad_num(actual_measurement);
    let trimmed = override_text.trim();
    if trimmed.is_empty() {
        return meas_str;
    }
    let decoded = decode_cad_text_for_font(trimmed, "");
    if decoded.contains("<>") {
        if meas_str.is_empty() {
            decoded
        } else {
            decoded.replace("<>", &meas_str)
        }
    } else {
        decoded
    }
}

pub fn default_shx_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(&home).join(".local/share/cadpeek/shx"));
        dirs.push(PathBuf::from(&home).join(".local/share/fonts/shx"));
    }
    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/usr/share/cadpeek/shx"));
        dirs.push(PathBuf::from("/usr/local/share/cadpeek/shx"));
        dirs.push(PathBuf::from("/usr/share/librecad/fonts"));
        dirs.push(PathBuf::from("/opt/autodesk/autocad/Fonts"));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from(
            "/Applications/Autodesk/AutoCAD/AutoCAD.app/Contents/Resources/Fonts/shx",
        ));
        dirs.push(PathBuf::from("/Library/Fonts/shx"));
    }
    #[cfg(target_os = "windows")]
    {
        for ver in [
            "AutoCAD 2025",
            "AutoCAD 2024",
            "AutoCAD 2023",
            "AutoCAD 2022",
            "AutoCAD 2020",
        ] {
            dirs.push(PathBuf::from(format!(
                "C:\\Program Files\\Autodesk\\{ver}\\Fonts"
            )));
        }
    }
    dirs
}

fn canonical_shx_filename(raw: &str, is_bigfont: bool, has_ttf_override: bool) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    if base.is_empty() {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    if lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf") {
        return None;
    }
    if !is_bigfont && has_ttf_override && !lower.ends_with(".shx") {
        return None;
    }
    if lower.ends_with(".shx") {
        Some(lower)
    } else {
        Some(format!("{lower}.shx"))
    }
}

/// Inspect all `TextStyle` primary & bigfont `.shx` references against `shx_dirs`
/// and return sorted unique missing `.shx` filenames.
pub fn collect_missing_shx_fonts(doc: &CadDocument, shx_dirs: &[PathBuf]) -> Vec<String> {
    let mut available: HashSet<String> = HashSet::new();
    for dir in shx_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".shx") {
                available.insert(name);
            }
        }
    }

    let mut missing: HashSet<String> = HashSet::new();
    for st in doc.text_styles.iter() {
        let has_ttf = !st.true_type_font.trim().is_empty();
        if let Some(fname) = canonical_shx_filename(&st.font_file, false, has_ttf) {
            if !available.contains(&fname) {
                missing.insert(fname);
            }
        }
        if let Some(bname) = canonical_shx_filename(&st.big_font_file, true, false) {
            if !available.contains(&bname) {
                missing.insert(bname);
            }
        }
    }

    let mut out: Vec<String> = missing.into_iter().collect();
    out.sort();
    out
}

// ===========================================================================
// 6. NormalizedScene + SceneRTree + 8-Slot LRU Cache (SCENE_CACHE)
// ===========================================================================

#[derive(Debug, Clone, Default, Serialize)]
pub struct SceneEntity {
    pub handle: u64,
    pub handle_hex: String,
    pub etype: String,
    pub layer: String,
    pub space: String,
    pub block_path: Vec<String>,
    /// Chain of INSERT instance handles from outermost to innermost (with `[row,col]` for MINSERT
    /// grids) so repeated insertions of the same block are uniquely identifiable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insert_handle_path: Vec<String>,
    /// Sub-entity discriminator when one CAD entity emits multiple logical items (e.g.
    /// `ACAD_TABLE_CELL` -> `"r{row}c{col}"`, `ACAD_PROXY_TEXT` -> `"t{idx}"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_id: Option<String>,
    pub bbox: [f64; 4],
    pub text: Option<String>,
    pub points: Vec<[f64; 2]>,
    pub length: f64,
    pub area: f64,
    pub closed: bool,
    #[serde(default)]
    pub height: f64,
    pub rotation_deg: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockInstanceRow {
    pub handle: u64,
    pub handle_hex: String,
    pub block_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_block: Option<String>,
    #[serde(default)]
    pub raw_block_name: String,
    #[serde(default)]
    pub is_dynamic_block: bool,
    pub layer: String,
    pub space: String,
    pub x: f64,
    pub y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_deg: f64,
    pub minsert_row: u16,
    pub minsert_col: u16,
    pub bbox: [f64; 4],
    pub attribs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedLoopRow {
    pub id: usize,
    pub layer: String,
    pub area: f64,
    pub area_m2: Option<f64>,
    pub perimeter: f64,
    pub bbox: [f64; 4],
    pub centroid: [f64; 2],
    pub vertices: Vec<[f64; 2]>,
    pub contained_texts: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResult {
    pub ok: bool,
    pub active_layout: String,
    pub units: DrawingUnits,
    pub missing_shx_fonts: Vec<String>,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
    #[serde(default)]
    pub invalid_entities_skipped: usize,
    pub entities: Vec<SceneEntity>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockInstancesResult {
    pub ok: bool,
    pub active_layout: String,
    pub units: DrawingUnits,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub instances: Vec<BlockInstanceRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedLoopsResult {
    pub ok: bool,
    pub active_layout: String,
    pub units: DrawingUnits,
    pub total: usize,
    pub returned: usize,
    pub truncated: bool,
    pub total_net_area: f64,
    #[serde(default)]
    pub total_gross_area: f64,
    #[allow(dead_code)]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2_declared: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<crate::CalibratedScale>,
    #[serde(default)]
    pub scale_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub loops: Vec<ClosedLoopRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<crate::UnitMismatchWarning>,
}

pub struct NormalizedScene {
    pub path: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub units: DrawingUnits,
    pub layers: LayerTable,
    pub missing_shx_fonts: Vec<String>,
    pub entities: Vec<SceneEntity>,
    pub block_instances: Vec<BlockInstanceRow>,
    pub entity_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub block_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub text_rtree: RTree<GeomWithData<[f64; 2], usize>>,
    /// Linear scale factor `paper_units / model_units` for each `space` (default `1.0`).
    /// For a 1:100 PaperSpace viewport, `space_scales["Layout1:VP2"] = 0.01`, so real-world
    /// length is `paper_len / scale` and real-world area is `paper_area / (scale * scale)`.
    pub space_scales: HashMap<String, f64>,
    pub truncated: bool,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    pub calibrated_scale: Option<crate::CalibratedScale>,
    cached_all_loops: OnceLock<(Vec<ClosedLoopRow>, f64, f64, bool)>,
}

impl NormalizedScene {
    #[inline]
    pub fn space_scale(&self, space: &str) -> f64 {
        self.space_scales
            .get(space)
            .copied()
            .filter(|s| s.is_finite() && *s > 1e-12)
            .unwrap_or(1.0)
    }

    /// Get or compute full-layout closed loops, net/gross area, and truncation flag (cached via `OnceLock`).
    pub fn closed_loops_all(&self) -> &(Vec<ClosedLoopRow>, f64, f64, bool) {
        self.cached_all_loops
            .get_or_init(|| compute_closed_loops_for_entities(self, &[], None))
    }
}

#[inline]
fn estimate_scene_bytes(scene: &NormalizedScene) -> usize {
    let loops_len = scene
        .cached_all_loops
        .get()
        .map_or(0, |(loops, _, _, _)| loops.len());
    scene
        .entities
        .len()
        .saturating_mul(256)
        .saturating_add(scene.block_instances.len().saturating_mul(256))
        .saturating_add(loops_len.saturating_mul(512))
}

struct CachedSceneSlot {
    path: String,
    layout: String,
    auto_rotate: bool,
    xref_policy_tag: String,
    size: u64,
    mtime_ns: u128,
    fingerprint: u64,
    est_bytes: usize,
    scene: Arc<NormalizedScene>,
}

struct SceneLruCache {
    slots: VecDeque<CachedSceneSlot>,
}

impl SceneLruCache {
    fn new() -> Self {
        Self {
            slots: VecDeque::with_capacity(SCENE_CACHE_CAPACITY),
        }
    }

    fn total_bytes(&self) -> usize {
        self.slots
            .iter()
            .fold(0usize, |acc, s| acc.saturating_add(s.est_bytes))
    }

    fn get_matching(
        &mut self,
        path: &Path,
        key_path: &str,
        layout: &str,
        auto_rotate: bool,
        xref_policy_tag: &str,
        size: u64,
        mtime_ns: u128,
    ) -> Option<Arc<NormalizedScene>> {
        let idx = self.slots.iter().position(|s| {
            s.path == key_path
                && s.layout == layout
                && s.auto_rotate == auto_rotate
                && s.xref_policy_tag == xref_policy_tag
                && s.size == size
        })?;
        let matches = if self.slots[idx].mtime_ns == mtime_ns {
            true
        } else {
            let fp = fast_file_fingerprint(path, size);
            if fp == self.slots[idx].fingerprint {
                self.slots[idx].mtime_ns = mtime_ns;
                true
            } else {
                false
            }
        };
        if !matches {
            self.slots.remove(idx);
            return None;
        }
        let slot = self.slots.remove(idx)?;
        let scene = Arc::clone(&slot.scene);
        self.slots.push_back(slot);
        Some(scene)
    }

    fn insert_with_budget(
        &mut self,
        slot: CachedSceneSlot,
        budget_bytes: usize,
    ) -> Vec<CachedSceneSlot> {
        let mut evicted = Vec::new();
        if let Some(pos) = self.slots.iter().position(|s| {
            s.path == slot.path
                && s.layout == slot.layout
                && s.auto_rotate == slot.auto_rotate
                && s.xref_policy_tag == slot.xref_policy_tag
        }) {
            if let Some(old) = self.slots.remove(pos) {
                evicted.push(old);
            }
        }
        if budget_bytes == 0 {
            evicted.extend(self.slots.drain(..));
            return evicted;
        }
        while !self.slots.is_empty()
            && (self.slots.len() >= SCENE_CACHE_CAPACITY
                || self.total_bytes().saturating_add(slot.est_bytes) > budget_bytes)
        {
            if let Some(old) = self.slots.pop_front() {
                evicted.push(old);
            }
        }
        self.slots.push_back(slot);
        evicted
    }
}

static SCENE_CACHE: OnceLock<Mutex<SceneLruCache>> = OnceLock::new();

pub fn clear_scene_cache() {
    let evicted: Vec<CachedSceneSlot> = SCENE_CACHE
        .get()
        .and_then(|m| m.lock().ok().map(|mut g| g.slots.drain(..).collect()))
        .unwrap_or_default();
    let large_evicted = evicted
        .iter()
        .any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        crate::maybe_trim_heap(60_000);
    }
}

fn fast_file_fingerprint(path: &Path, size: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325 ^ size;
    let Ok(mut f) = File::open(path) else {
        return h;
    };
    let mut buf = [0u8; 16384];
    let offsets: [u64; 3] = if size <= 49152 {
        [0, size / 2, size.saturating_sub(16384)]
    } else {
        [0, size / 2, size - 16384]
    };
    for &off in &offsets {
        if f.seek(SeekFrom::Start(off)).is_ok() {
            if let Ok(n) = f.read(&mut buf) {
                for &b in &buf[..n] {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
            }
        }
    }
    h
}

/// Load (or hit the byte-budgeted [`SCENE_CACHE`]) and return an `Arc<NormalizedScene>`,
/// reusing `CORE_DOC_CACHE` to avoid double-reading CAD files from disk.
pub fn load_or_build_scene_with_rotate(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Arc<NormalizedScene>, String> {
    let path = Path::new(path_str);
    let meta = fs::metadata(path).map_err(|_| format!("FileNotFound: {}", path.display()))?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key_path = path.to_string_lossy().into_owned();
    let layout_key = if layout.trim().is_empty() {
        "auto".to_string()
    } else {
        layout.to_string()
    };
    let xref_policy_tag = std::env::var("CADPEEK_XREF_SANDBOX").unwrap_or_default();

    let budget_bytes =
        crate::parse_cache_budget_bytes("CADPEEK_SCENE_CACHE_MB", DEFAULT_SCENE_CACHE_MB);
    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    if budget_bytes > 0 {
        if let Ok(mut g) = cache.lock() {
            if let Some(hit) = g.get_matching(
                path,
                &key_path,
                &layout_key,
                auto_rotate,
                &xref_policy_tag,
                size,
                mtime_ns,
            ) {
                return Ok(hit);
            }
        }
    }

    let fp = fast_file_fingerprint(path, size);
    // Reuse CORE_DOC_CACHE instead of double-reading the CAD file from disk (ARCH-01).
    let (cached_doc, _hit) = crate::load_cad_doc_cached_with_hit(path_str)?;
    let mut scene = build_normalized_scene_with_opts(
        &cached_doc.doc,
        Some(path),
        &layout_key,
        auto_rotate,
        &default_shx_dirs(),
    )?;
    let entity_count = scene.entities.len();
    drop(cached_doc);
    crate::maybe_trim_heap(entity_count);
    scene.path = key_path.clone();
    let est_bytes = estimate_scene_bytes(&scene);
    let arc_scene = Arc::new(scene);

    let evicted: Vec<CachedSceneSlot> = if budget_bytes == 0 {
        cache
            .lock()
            .ok()
            .map(|mut g| g.slots.drain(..).collect())
            .unwrap_or_default()
    } else if let Ok(mut g) = cache.lock() {
        g.insert_with_budget(
            CachedSceneSlot {
                path: key_path,
                layout: layout_key,
                auto_rotate,
                xref_policy_tag,
                size,
                mtime_ns,
                fingerprint: fp,
                est_bytes,
                scene: Arc::clone(&arc_scene),
            },
            budget_bytes,
        )
    } else {
        Vec::new()
    };
    let large_evicted = evicted
        .iter()
        .any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        crate::maybe_trim_heap(60_000);
    }
    Ok(arc_scene)
}

/// Load (or hit [`SCENE_CACHE`]) with `auto_rotate = true`.
pub fn load_or_build_scene(path_str: &str, layout: &str) -> Result<Arc<NormalizedScene>, String> {
    load_or_build_scene_with_rotate(path_str, layout, true)
}

// ===========================================================================
// Scene Normalization Engine
// ===========================================================================

fn dxftype_name(e: &EntityType) -> &'static str {
    match e {
        EntityType::Point(_) => "POINT",
        EntityType::Line(_) => "LINE",
        EntityType::Circle(_) => "CIRCLE",
        EntityType::Arc(_) => "ARC",
        EntityType::Ellipse(_) => "ELLIPSE",
        EntityType::Polyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline3D(_) => {
            "POLYLINE"
        }
        EntityType::LwPolyline(_) => "LWPOLYLINE",
        EntityType::Text(_) => "TEXT",
        EntityType::MText(_) => "MTEXT",
        EntityType::Spline(_) => "SPLINE",
        EntityType::Helix(_) => "HELIX",
        EntityType::Dimension(_) => "DIMENSION",
        EntityType::Hatch(_) => "HATCH",
        EntityType::Solid(_) => "SOLID",
        EntityType::Face3D(_) => "3DFACE",
        EntityType::Insert(_) => "INSERT",
        EntityType::Ray(_) => "RAY",
        EntityType::XLine(_) => "XLINE",
        EntityType::Viewport(_) => "VIEWPORT",
        EntityType::AttributeDefinition(_) => "ATTDEF",
        EntityType::AttributeEntity(_) => "ATTRIB",
        EntityType::Leader(_) => "LEADER",
        EntityType::MultiLeader(_) => "MULTILEADER",
        EntityType::MLine(_) => "MLINE",
        EntityType::Mesh(_) => "MESH",
        EntityType::RasterImage(_) => "IMAGE",
        EntityType::Solid3D(_) => "3DSOLID",
        EntityType::Region(_) => "REGION",
        EntityType::Body(_) => "BODY",
        EntityType::Surface(_) => "SURFACE",
        EntityType::Table(_) => "ACAD_TABLE",
        EntityType::Tolerance(_) => "TOLERANCE",
        EntityType::PolyfaceMesh(_) => "POLYFACE",
        EntityType::Wipeout(_) => "WIPEOUT",
        EntityType::Shape(_) => "SHAPE",
        EntityType::Underlay(_) => "UNDERLAY",
        EntityType::Ole2Frame(_) => "OLE2FRAME",
        EntityType::PolygonMesh(_) => "POLYGONMESH",
        EntityType::Extended(_) => "ACAD_PROXY_ENTITY",
        EntityType::Unknown(_) => "UNKNOWN",
        _ => "OTHER",
    }
}

fn build_style_font_map(doc: &CadDocument) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(doc.text_styles.len());
    for st in doc.text_styles.iter() {
        let font = if !st.font_file.trim().is_empty() {
            st.font_file.trim().to_string()
        } else if !st.big_font_file.trim().is_empty() {
            st.big_font_file.trim().to_string()
        } else {
            st.true_type_font.trim().to_string()
        };
        map.insert(st.name.to_ascii_lowercase(), font);
    }
    map
}

fn resolve_style_font<'a>(style_fonts: &'a HashMap<String, String>, style_name: &str) -> &'a str {
    style_fonts
        .get(&style_name.to_ascii_lowercase())
        .map(|s| s.as_str())
        .unwrap_or("")
}

fn sample_spline_local(sp: &Spline) -> Vec<(f64, f64)> {
    let n_ctrl = sp.control_points.len();
    let deg = sp.degree.max(1) as usize;
    if n_ctrl >= 2 && sp.knots.len() >= n_ctrl + deg + 1 {
        let k0 = sp.knots[deg];
        let k1 = sp.knots[n_ctrl];
        if (k1 - k0).abs() > 1e-9 {
            let steps = (n_ctrl * 6).clamp(16, 128);
            let mut out = Vec::with_capacity(steps + 1);
            let has_w = sp.weights.len() == n_ctrl;
            let mut d = vec![[0.0f64; 3]; deg + 1];
            for step in 0..=steps {
                let mut u = k0 + (k1 - k0) * (step as f64) / (steps as f64);
                if step == steps {
                    u = k1 - 1e-11 * (k1 - k0).abs().max(1.0);
                }
                let mut span = deg;
                for i in deg..n_ctrl {
                    if u >= sp.knots[i] && u < sp.knots[i + 1] {
                        span = i;
                        break;
                    }
                    if step == steps && u <= sp.knots[i + 1] {
                        span = i;
                    }
                }
                for j in 0..=deg {
                    let idx = span - deg + j;
                    let cp = sp.control_points[idx];
                    let w = if has_w { sp.weights[idx] } else { 1.0 };
                    d[j] = [cp.x * w, cp.y * w, w];
                }
                for r in 1..=deg {
                    for j in (r..=deg).rev() {
                        let i_k = span - deg + j;
                        let denom = sp.knots[i_k + 1 + deg - r] - sp.knots[i_k];
                        let alpha = if denom.abs() > 1e-12 {
                            (u - sp.knots[i_k]) / denom
                        } else {
                            0.0
                        };
                        d[j][0] = (1.0 - alpha) * d[j - 1][0] + alpha * d[j][0];
                        d[j][1] = (1.0 - alpha) * d[j - 1][1] + alpha * d[j][1];
                        d[j][2] = (1.0 - alpha) * d[j - 1][2] + alpha * d[j][2];
                    }
                }
                let w_sum = d[deg][2];
                if w_sum.abs() > 1e-12 {
                    out.push((d[deg][0] / w_sum, d[deg][1] / w_sum));
                }
            }
            if out.len() >= 2 {
                return out;
            }
        }
    }
    let src = if !sp.fit_points.is_empty() {
        &sp.fit_points
    } else {
        &sp.control_points
    };
    src.iter().map(|p| (p.x, p.y)).collect()
}

fn viewport_model_to_paper_mat(vp: &Viewport) -> SceneMat2D {
    let scale = if vp.view_height.abs() > 1e-9 {
        vp.height / vp.view_height
    } else {
        1.0
    };
    let mcx = vp.view_target.x + vp.view_center.x;
    let mcy = vp.view_target.y + vp.view_center.y;
    let twist = -vp.twist_angle;
    let cr = twist.cos();
    let sr = twist.sin();
    let a = scale * cr;
    let b = -scale * sr;
    let c = scale * sr;
    let d = scale * cr;
    SceneMat2D {
        a,
        b,
        c,
        d,
        tx: vp.center.x - (a * mcx + b * mcy),
        ty: vp.center.y - (c * mcx + d * mcy),
    }
}

fn is_renderable_ps_viewport(vp: &Viewport) -> bool {
    vp.id >= 2
        && vp.status.is_on
        && vp.width.is_finite()
        && vp.height.is_finite()
        && vp.view_height.is_finite()
        && vp.width > 1e-6
        && vp.height > 1e-6
        && vp.view_height > 1e-6
}

struct ActiveClip<'a> {
    ins: &'a Insert,
    base_pt: (f64, f64),
    parent_mat: SceneMat2D,
}

struct BuildCtx<'a> {
    doc: &'a CadDocument,
    layers: &'a LayerTable,
    xclip: &'a XClipIndex,
    style_fonts: &'a HashMap<String, String>,
    xrefs: &'a HashMap<String, &'a crate::fidelity_ext::ResolvedXref>,
    entities: Vec<SceneEntity>,
    block_instances: Vec<BlockInstanceRow>,
    insert_handle_stack: Vec<String>,
    truncated: bool,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    invalid_entities_skipped: usize,
    dim_ratios: Vec<f64>,
}

impl<'a> BuildCtx<'a> {
    fn passes_clips(
        &self,
        clips: &[ActiveClip<'a>],
        xclip_idx: &XClipIndex,
        bbox: [f64; 4],
    ) -> bool {
        for clip in clips {
            if !xclip_idx.bbox_intersects_clip_with_mat(
                clip.ins,
                clip.base_pt,
                &clip.parent_mat,
                bbox,
            ) {
                return false;
            }
        }
        true
    }

    fn point_passes_clips(&self, clips: &[ActiveClip<'a>], wx: f64, wy: f64) -> bool {
        for clip in clips {
            if !self.xclip.point_inside_clip_with_mat(
                clip.ins,
                clip.base_pt,
                &clip.parent_mat,
                wx,
                wy,
            ) {
                return false;
            }
        }
        true
    }

    fn push_entity(&mut self, mut ent: SceneEntity, clips: &[ActiveClip<'a>]) {
        if !ent.bbox.iter().all(|&v| crate::coord_is_valid(v))
            || !ent.length.is_finite()
            || ent.length > crate::MAX_SAFE_COORD * 4.0
            || !ent.area.is_finite()
        {
            self.invalid_entities_skipped += 1;
            return;
        }
        if !clips.is_empty() {
            if ent.points.len() == 1 {
                if !self.point_passes_clips(clips, ent.points[0][0], ent.points[0][1]) {
                    return;
                }
            } else if !self.passes_clips(clips, self.xclip, ent.bbox) {
                return;
            }
        }
        if ent.insert_handle_path.is_empty() && !self.insert_handle_stack.is_empty() {
            ent.insert_handle_path = self.insert_handle_stack.clone();
        }
        self.entities.push(ent);
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_entity(
        &mut self,
        e: &'a EntityType,
        mat: SceneMat2D,
        parent_layer: Option<&str>,
        space: &str,
        block_path: &[String],
        vp_frozen: Option<&HashSet<String>>,
        clips: &[ActiveClip<'a>],
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<[f64; 4]> {
        let c: &EntityCommon = e.common();
        if c.invisible {
            return None;
        }
        let eff_layer = resolve_effective_layer(&c.layer, parent_layer);
        if !self.layers.is_visible(&eff_layer, vp_frozen) {
            return None;
        }

        let handle = c.handle.value();
        let handle_hex = format!("{:X}", handle);
        let etype = dxftype_name(e).to_string();

        if let EntityType::Insert(ins) = e {
            return self.visit_insert(
                ins,
                mat,
                &eff_layer,
                space,
                block_path,
                vp_frozen,
                clips,
                depth,
                stack,
            );
        }
        self.visit_leaf_entity(e, mat, eff_layer, space, block_path, clips, handle, handle_hex, etype)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn visit_leaf_entity(
        &mut self,
        e: &'a EntityType,
        mat: SceneMat2D,
        eff_layer: String,
        space: &str,
        block_path: &[String],
        clips: &[ActiveClip<'a>],
        handle: u64,
        handle_hex: String,
        etype: String,
    ) -> Option<[f64; 4]> {
        match e {
            EntityType::Insert(_) => return None,
            EntityType::Line(ln) => {
                let (x0, y0) = mat.apply(ln.start.x, ln.start.y);
                let (x1, y1) = mat.apply(ln.end.x, ln.end.y);
                if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                    return None;
                }
                let pts = vec![[x0, y0], [x1, y1]];
                let bbox = bbox_from_points(&pts)?;
                let len = (x1 - x0).hypot(y1 - y0);
                let rot_deg = (y1 - y0).atan2(x1 - x0).to_degrees();
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: rot_deg,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                if !wx.is_finite() || !wy.is_finite() {
                    return None;
                }
                let bbox = [wx, wy, wx, wy];
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::LwPolyline(lp) => {
                return self.visit_lwpolyline(
                    lp,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::Polyline2D(p2) => {
                return self.visit_polyline2d(
                    p2,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::Polyline(p) => {
                if p.vertices.is_empty() {
                    return None;
                }
                let raw: Vec<((f64, f64), f64)> = p
                    .vertices
                    .iter()
                    .map(|v| ((v.location.x, v.location.y), 0.0))
                    .collect();
                let closed = p.flags.is_closed();
                let (pts, len, area) = tessellate_poly_world(&raw, closed, 1.0, &mat);
                let bbox = bbox_from_points(&pts)?;
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Polyline3D(p3) => {
                if p3.vertices.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = p3
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = mat.apply(v.position.x, v.position.y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let closed = p3.flags.closed;
                let len = polyline_perimeter(&pts, closed);
                let area = if closed {
                    contour_signed_area(&pts).abs()
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Circle(ci) => {
                let r = ci.radius.abs();
                if !r.is_finite() || r < 1e-12 {
                    return None;
                }
                let tilted = ci.normal.x.abs() >= 1e-6 || ci.normal.y.abs() >= 1e-6;
                let (cx, cy) = ocs_xy(ci.normal.z, ci.center.x, ci.center.y);
                let steps = 64usize;
                let mut pts = Vec::with_capacity(steps);
                for s in 0..steps {
                    let a = TAU * (s as f64) / (steps as f64);
                    let (ox, oy) = if tilted {
                        crate::ocs_to_wcs_xy(
                            ci.normal,
                            ci.center.x + r * a.cos(),
                            ci.center.y + r * a.sin(),
                            ci.center.z,
                        )
                    } else {
                        (cx + r * a.cos(), cy + r * a.sin())
                    };
                    let (wx, wy) = mat.apply(ox, oy);
                    pts.push([wx, wy]);
                }
                let bbox = bbox_from_points(&pts)?;
                let (len, area) = if !tilted && mat.is_conformal() {
                    let s = mat.a.hypot(mat.c);
                    (TAU * r * s, PI * r * r * s * s)
                } else {
                    (polyline_perimeter(&pts, true), contour_signed_area(&pts).abs())
                };
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Arc(ar) => {
                let r = ar.radius.abs();
                if !r.is_finite() || r < 1e-12 {
                    return None;
                }
                let raw_diff = ar.end_angle - ar.start_angle;
                let mut sweep = raw_diff.rem_euclid(TAU);
                if sweep < 1e-6 {
                    if raw_diff.abs() < 1e-4 {
                        return None;
                    }
                    sweep = TAU;
                }
                let tilted = ar.normal.x.abs() >= 1e-6 || ar.normal.y.abs() >= 1e-6;
                let steps = ((sweep / (PI / 18.0)).ceil() as usize).clamp(8, 48);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let a = ar.start_angle + sweep * (s as f64) / (steps as f64);
                    // Apply OCS transform once, then mat.apply once (zero double negation!)
                    let (ox, oy) = crate::ocs_to_wcs_xy(
                        ar.normal,
                        ar.center.x + r * a.cos(),
                        ar.center.y + r * a.sin(),
                        ar.center.z,
                    );
                    let (wx, wy) = mat.apply(ox, oy);
                    pts.push([wx, wy]);
                }
                let bbox = bbox_from_points(&pts)?;
                let len = if !tilted && mat.is_conformal() {
                    r * sweep * mat.a.hypot(mat.c)
                } else {
                    polyline_perimeter(&pts, false)
                };
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Ellipse(el) => {
                let a_len = el.major_axis.x.hypot(el.major_axis.y);
                if !a_len.is_finite() || a_len < 1e-12 {
                    return None;
                }
                let b_len = a_len * el.minor_axis_ratio.abs();
                let rot = el.major_axis.y.atan2(el.major_axis.x);
                let (cr, sr) = (rot.cos(), rot.sin());
                let mut sweep = el.end_parameter - el.start_parameter;
                if sweep <= 1e-9 {
                    sweep += TAU;
                }
                let closed = (sweep - TAU).abs() < 1e-4;
                let steps = ((sweep / (PI / 24.0)).ceil() as usize).clamp(12, 64);
                let limit_s = if closed { steps } else { steps + 1 };
                let mut pts = Vec::with_capacity(limit_s);
                let sign = if el.normal.z < 0.0 { -1.0 } else { 1.0 };
                for s in 0..limit_s {
                    let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
                    let lx = a_len * t.cos();
                    let ly = sign * b_len * t.sin();
                    let ox = el.center.x + lx * cr - ly * sr;
                    let oy = el.center.y + lx * sr + ly * cr;
                    let (wx, wy) = mat.apply(ox, oy);
                    pts.push([wx, wy]);
                }
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, closed);
                let area = if closed {
                    if mat.is_conformal() {
                        let s = mat.a.hypot(mat.c);
                        PI * a_len * b_len * s * s
                    } else {
                        contour_signed_area(&pts).abs()
                    }
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed,
                        height: 0.0,
                        rotation_deg: rot.to_degrees(),
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Spline(sp) => {
                let local = sample_spline_local(sp);
                if local.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = local
                    .into_iter()
                    .map(|(x, y)| {
                        let (wx, wy) = mat.apply(x, y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let close_dist = (pts[0][0] - pts[pts.len() - 1][0])
                    .hypot(pts[0][1] - pts[pts.len() - 1][1]);
                let closed = sp.flags.closed || (pts.len() >= 3 && close_dist < 1e-3);
                let len = polyline_perimeter(&pts, closed);
                let area = if closed {
                    contour_signed_area(&pts).abs()
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Solid(so) => {
                let raw = [
                    so.first_corner,
                    so.second_corner,
                    so.fourth_corner,
                    so.third_corner,
                ];
                let pts: Vec<[f64; 2]> = raw
                    .iter()
                    .map(|p| {
                        let (ox, oy) = ocs_xy(so.normal.z, p.x, p.y);
                        let (wx, wy) = mat.apply(ox, oy);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, true);
                let area = contour_signed_area(&pts).abs();
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() < 3 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = verts
                    .iter()
                    .map(|p| {
                        let (wx, wy) = mat.apply(p.x, p.y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, true);
                let area = contour_signed_area(&pts).abs();
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Hatch(h) => {
                let all_pts: Vec<[f64; 2]> = crate::hatch_boundary_points_2d(h)
                    .into_iter()
                    .filter_map(|(ox, oy)| {
                        let (wx, wy) = mat.apply(ox, oy);
                        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                    })
                    .collect();
                let bbox = bbox_from_points(&all_pts)?;
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: all_pts,
                        length: 0.0,
                        area: 0.0,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Text(t) => {
                return self.visit_text(
                    t,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::MText(m) => {
                return self.visit_mtext(
                    m,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::AttributeEntity(att) => {
                return self.visit_attrib(
                    att,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::AttributeDefinition(attdef) => {
                if block_path.is_empty() && !attdef.flags.invisible {
                    let raw_val = if !attdef.default_value.trim().is_empty() {
                        &attdef.default_value
                    } else {
                        &attdef.tag
                    };
                    let font = resolve_style_font(self.style_fonts, &attdef.text_style);
                    let txt = decode_cad_text_for_font(raw_val, font).trim().to_string();
                    if !txt.is_empty() {
                        let (ox, oy) = ocs_xy(
                            attdef.normal.z,
                            attdef.insertion_point.x,
                            attdef.insertion_point.y,
                        );
                        let (wx, wy) = mat.apply(ox, oy);
                        let h = attdef.height.abs() * mat.scale_est().max(1e-6);
                        let w = crate::estimate_cad_text_width(&txt, h.max(1e-4), attdef.width_factor.abs().max(0.1));
                        let bbox = [wx, wy, wx + w.max(h * 0.5), wy + h.max(1e-4)];
                        self.push_entity(
                            SceneEntity {
                                handle,
                                handle_hex,
                                etype: "ATTDEF".to_string(),
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: block_path.to_vec(),
                                bbox,
                                text: Some(txt),
                                points: vec![[wx, wy]],
                                length: 0.0,
                                area: 0.0,
                                closed: false,
                                height: h,
                                rotation_deg: effective_text_rotation_rad(&mat, attdef.normal.z, attdef.rotation).to_degrees(),
                                ..Default::default()
                            },
                            clips,
                        );
                        return Some(bbox);
                    }
                }
                return None;
            }
            EntityType::Helix(hx) => {
                let mut local = sample_spline_local(&hx.spline);
                if local.len() < 2 && hx.radius.abs() > 1e-6 {
                    let turns = hx.turns.abs().clamp(0.25, 64.0);
                    let steps = ((turns * 24.0).round() as usize).clamp(16, 512);
                    let r0 = (hx.start_point.x - hx.axis_base_point.x)
                        .hypot(hx.start_point.y - hx.axis_base_point.y)
                        .max(1e-6);
                    let r1 = hx.radius.abs();
                    let a0 = (hx.start_point.y - hx.axis_base_point.y)
                        .atan2(hx.start_point.x - hx.axis_base_point.x);
                    let dir = if hx.handedness { 1.0 } else { -1.0 };
                    local = (0..=steps)
                        .map(|i| {
                            let t = i as f64 / steps as f64;
                            let r = r0 + (r1 - r0) * t;
                            let ang = a0 + dir * t * turns * std::f64::consts::TAU;
                            (
                                hx.axis_base_point.x + r * ang.cos(),
                                hx.axis_base_point.y + r * ang.sin(),
                            )
                        })
                        .collect();
                }
                if local.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = local
                    .into_iter()
                    .map(|(x, y)| {
                        let (wx, wy) = mat.apply(x, y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, false);
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype: "HELIX".to_string(),
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Shape(shp) => {
                let (ox, oy) = ocs_xy(shp.normal.z, shp.insertion_point.x, shp.insertion_point.y);
                let (wx, wy) = mat.apply(ox, oy);
                let sz = shp.size.abs() * mat.scale_est().max(1e-6);
                let r = (sz * 0.5).max(1e-4);
                let pts = vec![[wx, wy - r], [wx + r, wy], [wx, wy + r], [wx - r, wy]];
                let bbox = [wx - r, wy - r, wx + r, wy + r];
                let lbl = shp.shape_name.trim();
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype: "SHAPE".to_string(),
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: (!lbl.is_empty()).then(|| lbl.to_string()),
                        points: pts,
                        length: 0.0,
                        area: 0.0,
                        closed: true,
                        height: 0.0,
                        rotation_deg: shp.rotation.to_degrees(),
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Dimension(d) => {
                return self.visit_dimension(
                    e,
                    d,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::MultiLeader(ml) => {
                let txt = strip_mtext_formatting_for_font(&ml.context.text_string, "");
                let pt = ml.context.text_location;
                let (wx, wy) = mat.apply(pt.x, pt.y);
                let mut pts = vec![[wx, wy]];
                for root in &ml.context.leader_roots {
                    for line in &root.lines {
                        for p in &line.points {
                            let (lx, ly) = mat.apply(p.x, p.y);
                            pts.push([lx, ly]);
                        }
                    }
                }
                let bbox = bbox_from_points(&pts)?;
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: if txt.is_empty() { None } else { Some(txt) },
                        points: pts,
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Leader(ld) => {
                if ld.vertices.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = ld
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = mat.apply(v.x, v.y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, false);
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Ray(r) => {
                let (wx, wy) = mat.apply(r.base_point.x, r.base_point.y);
                let bbox = [wx, wy, wx, wy];
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::XLine(xl) => {
                let (wx, wy) = mat.apply(xl.base_point.x, xl.base_point.y);
                let bbox = [wx, wy, wx, wy];
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Table(tbl) => {
                let (wx, wy) = mat.apply(tbl.insertion_point.x, tbl.insertion_point.y);
                let w: f64 = tbl.columns.iter().map(|col| col.width.max(0.0)).sum();
                let h: f64 = tbl.rows.iter().map(|row| row.height.max(0.0)).sum();
                let (wx2, wy2) = mat.apply(tbl.insertion_point.x + w, tbl.insertion_point.y - h);
                let pts = vec![[wx, wy], [wx2, wy2]];
                let bbox = bbox_from_points(&pts)?;
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex: handle_hex.clone(),
                        etype,
                        layer: eff_layer.clone(),
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: None,
                        points: pts,
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                // Emit individual non-empty table cells as ACAD_TABLE_CELL text entities so
                // `query --type ANY_TEXT` matches `inspect.texts_total` losslessly.
                let n_rows = tbl.rows.len().max(1);
                let mut y_acc = 0.0;
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    let rh = if row.height > 1e-9 {
                        row.height
                    } else if h > 1e-9 {
                        h / (n_rows as f64)
                    } else {
                        0.0
                    };
                    let n_cols = row.cells.len().max(1);
                    let mut x_acc = 0.0;
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        let cw = tbl
                            .columns
                            .get(c_idx)
                            .map(|col| col.width)
                            .filter(|&v| v > 1e-9)
                            .unwrap_or_else(|| if w > 1e-9 { w / (n_cols as f64) } else { 0.0 });
                        let ctxt = crate::resolve_table_cell_text(self.doc, cell);
                        if !ctxt.is_empty() {
                            let lx0 = tbl.insertion_point.x + x_acc;
                            let ly0 = tbl.insertion_point.y - y_acc - rh;
                            let lx1 = lx0 + cw;
                            let ly1 = tbl.insertion_point.y - y_acc;
                            let c0 = mat.apply(lx0, ly0);
                            let c1 = mat.apply(lx1, ly0);
                            let c2 = mat.apply(lx1, ly1);
                            let c3 = mat.apply(lx0, ly1);
                            let c_pts = [[c0.0, c0.1], [c1.0, c1.1], [c2.0, c2.1], [c3.0, c3.1]];
                            let cell_bb = bbox_from_points(&c_pts).unwrap_or(bbox);
                            let cx = 0.5 * (cell_bb[0] + cell_bb[2]);
                            let cy = 0.5 * (cell_bb[1] + cell_bb[3]);
                            self.push_entity(
                                SceneEntity {
                                    handle,
                                    handle_hex: handle_hex.clone(),
                                    etype: "ACAD_TABLE_CELL".to_string(),
                                    layer: eff_layer.clone(),
                                    space: space.to_string(),
                                    block_path: block_path.to_vec(),
                                    sub_id: Some(format!("r{r_idx}c{c_idx}")),
                                    bbox: cell_bb,
                                    text: Some(ctxt),
                                    points: vec![[cx, cy]],
                                    length: 0.0,
                                    area: 0.0,
                                    closed: false,
                                    height: (rh * mat.scale_est()).abs(),
                                    rotation_deg: 0.0,
                                    ..Default::default()
                                },
                                clips,
                            );
                        }
                        x_acc += cw;
                    }
                    y_acc += rh;
                }
                return Some(bbox);
            }
            EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::MLine(_) => {
                let exploded = crate::rich_ir::explode_bridge::explode_acis_or_mline(e);
                if exploded.is_empty() {
                    return None;
                }
                let cam = crate::rich_ir::explode_bridge::OrthoCamera3D::top_down();
                let mut merged_bbox: Option<[f64; 4]> = None;
                for sub in &exploded {
                    for (pts2d, sub_closed) in
                        crate::rich_ir::explode_bridge::project_exploded_entity_2d(sub, &cam)
                    {
                        let world_pts: Vec<[f64; 2]> = pts2d
                            .into_iter()
                            .filter_map(|p| {
                                let (wx, wy) = mat.apply(p[0], p[1]);
                                (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                            })
                            .collect();
                        if world_pts.len() < 2 {
                            continue;
                        }
                        let Some(sub_bbox) = bbox_from_points(&world_pts) else {
                            continue;
                        };
                        let mut seg_len = 0.0;
                        for w in world_pts.windows(2) {
                            seg_len += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                        }
                        let is_closed = sub_closed && world_pts.len() >= 3;
                        if is_closed {
                            let first = world_pts[0];
                            let last = world_pts[world_pts.len() - 1];
                            let d_close = (first[0] - last[0]).hypot(first[1] - last[1]);
                            if d_close > 1e-9 {
                                seg_len += d_close;
                            }
                        }
                        let seg_area = if is_closed {
                            contour_signed_area(&world_pts).abs()
                        } else {
                            0.0
                        };
                        merged_bbox = Some(match merged_bbox {
                            Some(cur) => [
                                cur[0].min(sub_bbox[0]),
                                cur[1].min(sub_bbox[1]),
                                cur[2].max(sub_bbox[2]),
                                cur[3].max(sub_bbox[3]),
                            ],
                            None => sub_bbox,
                        });
                        self.push_entity(
                            SceneEntity {
                                handle,
                                handle_hex: handle_hex.clone(),
                                etype: etype.clone(),
                                layer: eff_layer.clone(),
                                space: space.to_string(),
                                block_path: block_path.to_vec(),
                                bbox: sub_bbox,
                                text: None,
                                points: world_pts,
                                length: seg_len,
                                area: seg_area,
                                closed: is_closed,
                                height: 0.0,
                                rotation_deg: 0.0,
                                ..Default::default()
                            },
                            clips,
                        );
                    }
                }
                return merged_bbox;
            }
            EntityType::Tolerance(tol) => {
                let rows = crate::protocol::parse_gdt_tolerance_text(&tol.text);
                let txt = if !rows.is_empty() {
                    rows.iter()
                        .map(|r| {
                            if r.datums.is_empty() {
                                format!("{} {}", r.symbol, r.raw_tolerance)
                            } else {
                                format!("{} {} | {}", r.symbol, r.raw_tolerance, r.datums.join(" | "))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" / ")
                } else {
                    crate::strip_mtext_formatting_with_font(
                        &tol.text.replace("%%v", " | ").replace("^J", " / "),
                        "",
                    )
                };
                let txt = txt.trim().to_string();
                let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                if !wx.is_finite() || !wy.is_finite() {
                    return None;
                }
                let h = (self.doc.header.dim_text_height.abs()
                    * self.doc.header.dim_scale.abs().max(1.0)
                    * mat.scale_est())
                .clamp(1.5, 100.0);
                let est_w = crate::estimate_cad_text_width(&txt, h, 0.85).max(h);
                let rot_rad = effective_text_rotation_rad(
                    &mat,
                    1.0,
                    tol.direction.y.atan2(tol.direction.x),
                );
                let bbox = [wx, wy - 0.5 * h, wx + est_w, wy + 0.5 * h];
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: block_path.to_vec(),
                        bbox,
                        text: (!txt.is_empty()).then_some(txt),
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: h,
                        rotation_deg: rot_rad.to_degrees(),
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                if let Some(dec) = crate::protocol::decode_single_tarch_dxf_entity(e) {
                    use crate::protocol::TarchEntityKind;
                    let mut pts: Vec<[f64; 2]> = Vec::new();
                    let mut closed = false;
                    let mut len = 0.0;
                    let mut area = 0.0;
                    match dec.kind {
                        TarchEntityKind::Wall => {
                            if let (Some(a), Some(b)) = (dec.start, dec.end) {
                                let dx = b[0] - a[0];
                                let dy = b[1] - a[1];
                                let dlen = dx.hypot(dy);
                                if dlen > 1e-6 {
                                    let half_t = dec.thickness.unwrap_or(200.0).max(1.0) * 0.5;
                                    let nx = -dy / dlen * half_t;
                                    let ny = dx / dlen * half_t;
                                    for [px, py] in [
                                        [a[0] + nx, a[1] + ny],
                                        [b[0] + nx, b[1] + ny],
                                        [b[0] - nx, b[1] - ny],
                                        [a[0] - nx, a[1] - ny],
                                    ] {
                                        let (wx, wy) = mat.apply(px, py);
                                        pts.push([wx, wy]);
                                    }
                                    closed = true;
                                    len = polyline_perimeter(&pts, true);
                                    area = contour_signed_area(&pts).abs();
                                }
                            }
                        }
                        TarchEntityKind::Axis => {
                            if let (Some(a), Some(b)) = (dec.start, dec.end) {
                                let (ax, ay) = mat.apply(a[0], a[1]);
                                let (bx, by) = mat.apply(b[0], b[1]);
                                pts = vec![[ax, ay], [bx, by]];
                                len = (bx - ax).hypot(by - ay);
                            }
                        }
                        TarchEntityKind::Column => {
                            if let Some(c) = dec.center {
                                let hw = dec.width.unwrap_or(400.0).max(1.0) * 0.5;
                                let hh = dec.thickness.unwrap_or(hw * 2.0).max(1.0) * 0.5;
                                let ang = dec.rotation_deg.unwrap_or(0.0).to_radians();
                                let (cr, sr) = (ang.cos(), ang.sin());
                                for (lx, ly) in [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)] {
                                    let (wx, wy) = mat.apply(c[0] + lx * cr - ly * sr, c[1] + lx * sr + ly * cr);
                                    pts.push([wx, wy]);
                                }
                                closed = true;
                                len = polyline_perimeter(&pts, true);
                                area = contour_signed_area(&pts).abs();
                            }
                        }
                        TarchEntityKind::Opening => {
                            if let Some(c) = dec.center {
                                let hw = dec.width.unwrap_or(900.0).max(1.0) * 0.5;
                                let hh = dec.thickness.unwrap_or(100.0).max(1.0) * 0.5;
                                let ang = dec.rotation_deg.unwrap_or(0.0).to_radians();
                                let (cr, sr) = (ang.cos(), ang.sin());
                                for (lx, ly) in [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)] {
                                    let (wx, wy) = mat.apply(c[0] + lx * cr - ly * sr, c[1] + lx * sr + ly * cr);
                                    pts.push([wx, wy]);
                                }
                                closed = true;
                                len = polyline_perimeter(&pts, true);
                                area = contour_signed_area(&pts).abs();
                            }
                        }
                        TarchEntityKind::Elevation | TarchEntityKind::Other => {
                            if let Some(c) = dec.center {
                                let (wx, wy) = mat.apply(c[0], c[1]);
                                pts.push([wx, wy]);
                            }
                        }
                    }
                    if let Some(bbox) = bbox_from_points(&pts) {
                        self.push_entity(
                            SceneEntity {
                                handle,
                                handle_hex,
                                etype: dec.dxf_class,
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: block_path.to_vec(),
                                bbox,
                                text: dec.label.filter(|s| !s.trim().is_empty()),
                                points: pts,
                                length: len,
                                area,
                                closed,
                                height: 0.0,
                                rotation_deg: dec.rotation_deg.unwrap_or(0.0),
                                ..Default::default()
                            },
                            clips,
                        );
                        return Some(bbox);
                    }
                }
                if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback(e) {
                    if !pf.is_placeholder {
                        let mut merged_bbox: Option<[f64; 4]> = None;
                        let merge_bb = |acc: &mut Option<[f64; 4]>, b: [f64; 4]| {
                            *acc = Some(match *acc {
                                Some(c) => [
                                    c[0].min(b[0]),
                                    c[1].min(b[1]),
                                    c[2].max(b[2]),
                                    c[3].max(b[3]),
                                ],
                                None => b,
                            });
                        };
                        for poly in &pf.polylines {
                            let wpts: Vec<[f64; 2]> = poly
                                .iter()
                                .filter_map(|&(x, y)| {
                                    let (wx, wy) = mat.apply(x, y);
                                    (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                                })
                                .collect();
                            if wpts.len() >= 2 {
                                if let Some(pb) = bbox_from_points(&wpts) {
                                    let seg_len = polyline_perimeter(&wpts, false);
                                    merge_bb(&mut merged_bbox, pb);
                                    self.push_entity(
                                        SceneEntity {
                                            handle,
                                            handle_hex: handle_hex.clone(),
                                            etype: "ACAD_PROXY_ENTITY".to_string(),
                                            layer: eff_layer.clone(),
                                            space: space.to_string(),
                                            block_path: block_path.to_vec(),
                                            bbox: pb,
                                            text: None,
                                            points: wpts,
                                            length: seg_len,
                                            area: 0.0,
                                            closed: false,
                                            height: 0.0,
                                            rotation_deg: 0.0,
                                            ..Default::default()
                                        },
                                        clips,
                                    );
                                }
                            }
                        }
                        let p_text_etype = crate::proxy_text_etype(&pf.class_name);
                        for (t_idx, (tx, ty, th, raw_txt)) in pf.texts.iter().enumerate() {
                            let clean = strip_mtext_formatting_for_font(raw_txt, "");
                            if clean.is_empty() || !tx.is_finite() || !ty.is_finite() {
                                continue;
                            }
                            let (wx, wy) = mat.apply(*tx, *ty);
                            if !wx.is_finite() || !wy.is_finite() {
                                continue;
                            }
                            let h = (th.abs() * mat.scale_est()).max(0.0);
                            let est_w = crate::estimate_cad_text_width(&clean, h.max(1e-4), 0.85)
                                .max(h * 0.25);
                            let tb = [wx, wy, wx + est_w, wy + h.max(1e-4)];
                            merge_bb(&mut merged_bbox, tb);
                            self.push_entity(
                                SceneEntity {
                                    handle,
                                    handle_hex: handle_hex.clone(),
                                    etype: p_text_etype.to_string(),
                                    layer: eff_layer.clone(),
                                    space: space.to_string(),
                                    block_path: block_path.to_vec(),
                                    sub_id: Some(format!("t{t_idx}")),
                                    bbox: tb,
                                    text: Some(clean),
                                    points: vec![[wx, wy]],
                                    length: 0.0,
                                    area: 0.0,
                                    closed: false,
                                    height: h,
                                    rotation_deg: 0.0,
                                    ..Default::default()
                                },
                                clips,
                            );
                        }
                        if merged_bbox.is_none() {
                            if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                                let is_zero = x0.abs() < 1e-12
                                    && y0.abs() < 1e-12
                                    && x1.abs() < 1e-12
                                    && y1.abs() < 1e-12;
                                if !is_zero {
                                    let corners = [
                                        mat.apply(x0, y0),
                                        mat.apply(x1, y0),
                                        mat.apply(x1, y1),
                                        mat.apply(x0, y1),
                                    ];
                                    let pts: Vec<[f64; 2]> =
                                        corners.into_iter().map(|(x, y)| [x, y]).collect();
                                    if let Some(bb) = bbox_from_points(&pts) {
                                        merge_bb(&mut merged_bbox, bb);
                                        self.push_entity(
                                            SceneEntity {
                                                handle,
                                                handle_hex,
                                                etype: "ACAD_PROXY_ENTITY".to_string(),
                                                layer: eff_layer,
                                                space: space.to_string(),
                                                block_path: block_path.to_vec(),
                                                bbox: bb,
                                                text: None,
                                                points: pts,
                                                length: 0.0,
                                                area: 0.0,
                                                closed: false,
                                                height: 0.0,
                                                rotation_deg: 0.0,
                                                ..Default::default()
                                            },
                                            clips,
                                        );
                                    }
                                }
                            }
                        }
                        return merged_bbox;
                    }
                }
                return None;
            }
            _ => {
                let bb = e.bounding_box();
                let is_zero = bb.min.x.abs() < 1e-12
                    && bb.min.y.abs() < 1e-12
                    && bb.max.x.abs() < 1e-12
                    && bb.max.y.abs() < 1e-12;
                let raw = [bb.min.x, bb.min.y, bb.max.x, bb.max.y];
                if !is_zero && raw.iter().all(|v| v.is_finite()) {
                    let corners = [
                        mat.apply(raw[0], raw[1]),
                        mat.apply(raw[2], raw[1]),
                        mat.apply(raw[2], raw[3]),
                        mat.apply(raw[0], raw[3]),
                    ];
                    let pts: Vec<[f64; 2]> = corners.into_iter().map(|(x, y)| [x, y]).collect();
                    if let Some(bbox) = bbox_from_points(&pts) {
                        self.push_entity(
                            SceneEntity {
                                handle,
                                handle_hex,
                                etype,
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: block_path.to_vec(),
                                bbox,
                                text: None,
                                points: pts,
                                length: 0.0,
                                area: 0.0,
                                closed: false,
                                height: 0.0,
                                rotation_deg: 0.0,
                                ..Default::default()
                            },
                            clips,
                        );
                        return Some(bbox);
                    }
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_lwpolyline(
        &mut self,
        lp: &LwPolyline,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &[String],
        mat: &SceneMat2D,
        clips: &[ActiveClip<'a>],
    ) -> Option<[f64; 4]> {
        if lp.vertices.is_empty() {
            return None;
        }
        let raw: Vec<((f64, f64), f64)> = lp
            .vertices
            .iter()
            .map(|v| ((v.location.x, v.location.y), v.bulge))
            .collect();
        let closed = lp.is_closed
            || (raw.len() >= 3
                && (raw[0].0 .0 - raw[raw.len() - 1].0 .0)
                    .hypot(raw[0].0 .1 - raw[raw.len() - 1].0 .1)
                    < 1e-6);
        let (pts, len, area) = tessellate_poly_ocs_world(&raw, closed, lp.normal, lp.elevation, mat);
        let bbox = bbox_from_points(&pts)?;
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: block_path.to_vec(),
                bbox,
                text: None,
                points: pts,
                length: len,
                area,
                closed,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_polyline2d(
        &mut self,
        p2: &Polyline2D,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &[String],
        mat: &SceneMat2D,
        clips: &[ActiveClip<'a>],
    ) -> Option<[f64; 4]> {
        if p2.vertices.is_empty() {
            return None;
        }
        let raw: Vec<((f64, f64), f64)> = p2
            .vertices
            .iter()
            .map(|v| ((v.location.x, v.location.y), v.bulge))
            .collect();
        let closed = p2.flags.is_closed()
            || (raw.len() >= 3
                && (raw[0].0 .0 - raw[raw.len() - 1].0 .0)
                    .hypot(raw[0].0 .1 - raw[raw.len() - 1].0 .1)
                    < 1e-6);
        let (pts, len, area) = tessellate_poly_ocs_world(&raw, closed, p2.normal, p2.elevation, mat);
        let bbox = bbox_from_points(&pts)?;
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: block_path.to_vec(),
                bbox,
                text: None,
                points: pts,
                length: len,
                area,
                closed,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_text(
        &mut self,
        t: &Text,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &[String],
        mat: &SceneMat2D,
        clips: &[ActiveClip<'a>],
    ) -> Option<[f64; 4]> {
        let font = resolve_style_font(self.style_fonts, &t.style);
        let txt = decode_cad_text_for_font(&t.value, font).trim().to_string();
        if txt.is_empty() {
            return None;
        }
        let anchor = t.alignment_point.unwrap_or(t.insertion_point);
        let pt = if anchor.x.abs() > 1e-9 || anchor.y.abs() > 1e-9 {
            // Use insertion_point for Left/Baseline when alignment_point is unset or origin
            if matches!(
                t.horizontal_alignment,
                acadrust::entities::TextHorizontalAlignment::Left
            ) && matches!(
                t.vertical_alignment,
                acadrust::entities::TextVerticalAlignment::Baseline
            ) {
                t.insertion_point
            } else {
                anchor
            }
        } else {
            t.insertion_point
        };
        let (ox, oy) = crate::ocs_to_wcs_xy(t.normal, pt.x, pt.y, pt.z);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_rad(mat, t.normal.z, t.rotation);
        let h = (t.height.abs() * mat.scale_est()).max(0.0);
        let bbox = crate::text_visual_corners_2d(t)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: block_path.to_vec(),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_mtext(
        &mut self,
        m: &MText,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &[String],
        mat: &SceneMat2D,
        clips: &[ActiveClip<'a>],
    ) -> Option<[f64; 4]> {
        let font = resolve_style_font(self.style_fonts, &m.style);
        let txt = strip_mtext_formatting_for_font(&m.value, font);
        if txt.is_empty() {
            return None;
        }
        let (ox, oy) = crate::ocs_to_wcs_xy(m.normal, m.insertion_point.x, m.insertion_point.y, m.insertion_point.z);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_rad(mat, m.normal.z, m.rotation);
        let h = (m.height.abs() * mat.scale_est()).max(0.0);
        let _ = AttachmentPoint::MiddleCenter;
        let bbox = crate::mtext_visual_corners_2d(m)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: block_path.to_vec(),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_attrib(
        &mut self,
        att: &AttributeEntity,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &[String],
        mat: &SceneMat2D,
        clips: &[ActiveClip<'a>],
    ) -> Option<[f64; 4]> {
        if att.flags.invisible {
            return None;
        }
        let font = resolve_style_font(self.style_fonts, &att.text_style);
        let txt = decode_cad_text_for_font(&att.value, font)
            .trim()
            .to_string();
        if txt.is_empty() {
            return None;
        }
        let use_align = (att.horizontal_alignment != HorizontalAlignment::Left
            || att.vertical_alignment != VerticalAlignment::Baseline)
            && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
        let pt = if use_align {
            att.alignment_point
        } else {
            att.insertion_point
        };
        let (ox, oy) = crate::ocs_to_wcs_xy(att.normal, pt.x, pt.y, pt.z);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_rad(mat, att.normal.z, att.rotation);
        let h = (att.height.abs() * mat.scale_est()).max(0.0);
        let bbox = crate::attrib_visual_corners_2d(att)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: block_path.to_vec(),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_dimension(
        &mut self,
        dim_ent: &EntityType,
        d: &Dimension,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &[String],
        mat: &SceneMat2D,
        clips: &[ActiveClip<'a>],
    ) -> Option<[f64; 4]> {
        let base = d.base();
        let meas = d.measurement();
        let raw_ov = base.text_override().unwrap_or("");
        let stripped_ov = strip_mtext_formatting_for_font(raw_ov, "");
        let txt = substitute_dim_measurement(&stripped_ov, meas);
        if let Some(r) = crate::dim_calibration_ratio(self.doc, d, mat.scale_est()) {
            self.dim_ratios.push(r);
        }
        let raw_pts = crate::dimension_bbox_points_2d(self.doc, dim_ent, d);
        let pts: Vec<[f64; 2]> = raw_pts
            .into_iter()
            .map(|(px, py)| {
                let (wx, wy) = mat.apply(px, py);
                [wx, wy]
            })
            .collect();
        let bbox = bbox_from_points(&pts)?;
        let rot_rad = effective_text_rotation_rad(mat, base.normal.z, base.text_rotation);
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: block_path.to_vec(),
                bbox,
                text: if txt.is_empty() { None } else { Some(txt) },
                points: pts,
                length: if meas.is_finite() { meas } else { 0.0 },
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_insert(
        &mut self,
        ins: &'a Insert,
        parent_mat: SceneMat2D,
        eff_layer: &str,
        space: &str,
        block_path: &[String],
        vp_frozen: Option<&HashSet<String>>,
        clips: &[ActiveClip<'a>],
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<[f64; 4]> {
        match crate::check_block_expand(depth, &ins.block_name, stack) {
            crate::BlockExpandGuard::Allow => {}
            crate::BlockExpandGuard::DepthExceeded => {
                self.truncated = true;
                self.depth_truncated_count += 1;
                return None;
            }
            crate::BlockExpandGuard::CycleDetected => {
                self.truncated = true;
                self.cycle_refs_count += 1;
                return None;
            }
            crate::BlockExpandGuard::EmptyName => {
                return None;
            }
        }
        let br = self.doc.block_records.get(&ins.block_name)?;
        let base_pt = (br.base_point.x, br.base_point.y);
        let matched_xref = self.xrefs.get(&ins.block_name.to_ascii_lowercase()).copied();

        let raw_rows = ins.row_count.max(1);
        let raw_cols = ins.column_count.max(1);
        if raw_rows > MAX_MINSERT_DIM || raw_cols > MAX_MINSERT_DIM {
            self.truncated = true;
        }
        let rows = raw_rows.min(MAX_MINSERT_DIM);
        let cols = raw_cols.min(MAX_MINSERT_DIM);

        let mut attribs_map: BTreeMap<String, String> = BTreeMap::new();
        for att in &ins.attributes {
            let font = resolve_style_font(self.style_fonts, &att.text_style);
            let val = decode_cad_text_for_font(&att.value, font)
                .trim()
                .to_string();
            let tag = att.tag.trim().to_string();
            if !tag.is_empty() {
                attribs_map.insert(tag, val);
            }
        }

        let mut next_path = block_path.to_vec();
        next_path.push(ins.block_name.clone());
        stack.push(ins.block_name.clone());

        let mut next_clips: Vec<ActiveClip<'a>> = Vec::with_capacity(clips.len() + 1);
        for ac in clips {
            next_clips.push(ActiveClip {
                ins: ac.ins,
                base_pt: ac.base_pt,
                parent_mat: ac.parent_mat,
            });
        }
        if self.xclip.get(ins).is_some() {
            next_clips.push(ActiveClip {
                ins,
                base_pt,
                parent_mat,
            });
        }

        let handle = ins.common.handle.value();
        let handle_hex = format!("{:X}", handle);
        let mut overall_bb: Option<[f64; 4]> = None;

        for r in 0..rows {
            for c in 0..cols {
                let inst_id = if rows > 1 || cols > 1 {
                    format!("{handle_hex}[{r},{c}]")
                } else {
                    handle_hex.clone()
                };
                self.insert_handle_stack.push(inst_id);
                let sub_mat = parent_mat.mul(&SceneMat2D::from_insert(ins, base_pt, r, c));
                let (wx, wy) = sub_mat.apply(base_pt.0, base_pt.1);
                let mut inst_bb: Option<[f64; 4]> = None;

                if let Some(xref) = matched_xref {
                    // Expand external reference (XREF) ModelSpace entities using its own tables.
                    let xref_layers = build_normalized_layer_table(&xref.doc);
                    let xref_xclip = build_xclip_index(&xref.doc);
                    let xref_style_fonts = build_style_font_map(&xref.doc);
                    let child_xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = xref
                        .children
                        .iter()
                        .map(|ch| (ch.block_name.to_ascii_lowercase(), ch))
                        .collect();
                    let mut xctx = BuildCtx {
                        doc: &xref.doc,
                        layers: &xref_layers,
                        xclip: &xref_xclip,
                        style_fonts: &xref_style_fonts,
                        xrefs: &child_xref_map,
                        entities: Vec::new(),
                        block_instances: Vec::new(),
                        insert_handle_stack: self.insert_handle_stack.clone(),
                        truncated: false,
                        depth_truncated_count: 0,
                        cycle_refs_count: 0,
                        invalid_entities_skipped: 0,
                        dim_ratios: Vec::new(),
                    };
                    if let Some(xms) = xref.doc.block_records.get("*Model_Space") {
                        let insbase = xref.doc.header.model_space_insertion_base;
                        let x_mat = if insbase.x.abs() > 1e-12 || insbase.y.abs() > 1e-12 {
                            sub_mat.mul(&SceneMat2D {
                                a: 1.0,
                                b: 0.0,
                                c: 0.0,
                                d: 1.0,
                                tx: -insbase.x,
                                ty: -insbase.y,
                            })
                        } else {
                            sub_mat
                        };
                        let mut xstack = stack.clone();
                        for &xeh in &xms.entity_handles {
                            if let Some(xe) = xref.doc.get_entity(xeh) {
                                xctx.visit_entity(
                                    xe,
                                    x_mat,
                                    Some(eff_layer),
                                    space,
                                    &next_path,
                                    vp_frozen,
                                    &[],
                                    depth + 1,
                                    &mut xstack,
                                );
                            }
                        }
                    }
                    if xctx.truncated {
                        self.truncated = true;
                    }
                    self.depth_truncated_count += xctx.depth_truncated_count;
                    self.cycle_refs_count += xctx.cycle_refs_count;
                    self.invalid_entities_skipped += xctx.invalid_entities_skipped;
                    self.dim_ratios.extend(xctx.dim_ratios);
                    for ent in xctx.entities {
                        let ebb = ent.bbox;
                        if next_clips.is_empty()
                            || (ent.points.len() == 1
                                && self.point_passes_clips(
                                    &next_clips,
                                    ent.points[0][0],
                                    ent.points[0][1],
                                ))
                            || (ent.points.len() != 1
                                && self.passes_clips(&next_clips, self.xclip, ebb))
                        {
                            inst_bb = Some(match inst_bb {
                                Some(cur) => union_box(cur, ebb),
                                None => ebb,
                            });
                            self.entities.push(ent);
                        }
                    }
                    self.block_instances.extend(xctx.block_instances);
                } else {
                    for &eh in &br.entity_handles {
                        let Some(child) = self.doc.get_entity(eh) else {
                            continue;
                        };
                        if let Some(cbb) = self.visit_entity(
                            child,
                            sub_mat,
                            Some(eff_layer),
                            space,
                            &next_path,
                            vp_frozen,
                            &next_clips,
                            depth + 1,
                            stack,
                        ) {
                            inst_bb = Some(match inst_bb {
                                Some(cur) => union_box(cur, cbb),
                                None => cbb,
                            });
                        }
                    }
                }

                // Expand attached ATTRIB entities as text entities too (for top-level / non-grid row 0, col 0)
                if r == 0 && c == 0 {
                    for att in &ins.attributes {
                        let a_layer = resolve_effective_layer(&att.common.layer, Some(eff_layer));
                        if !att.flags.invisible
                            && !att.common.invisible
                            && self.layers.is_visible(&a_layer, vp_frozen)
                        {
                            let ah = att.common.handle.value();
                            if let Some(abb) = self.visit_attrib(
                                att,
                                ah,
                                format!("{:X}", ah),
                                "ATTRIB".to_string(),
                                a_layer,
                                space,
                                &next_path,
                                &parent_mat,
                                clips,
                            ) {
                                inst_bb = Some(match inst_bb {
                                    Some(cur) => union_box(cur, abb),
                                    None => abb,
                                });
                            }
                        }
                    }
                }

                let final_bb = inst_bb.unwrap_or([wx, wy, wx, wy]);
                overall_bb = Some(match overall_bb {
                    Some(cur) => union_box(cur, final_bb),
                    None => final_bb,
                });

                let sx = sub_mat.a.hypot(sub_mat.c);
                let sy = sub_mat.b.hypot(sub_mat.d);
                let signed_sx = if sub_mat.is_mirrored() { -sx } else { sx };
                let (effective_block_name, is_dyn) =
                    crate::resolve_effective_block_name_rs(self.doc, ins);
                let canon_blk = if is_dyn || effective_block_name != ins.block_name {
                    Some(effective_block_name.clone())
                } else {
                    None
                };
                self.block_instances.push(BlockInstanceRow {
                    handle,
                    handle_hex: handle_hex.clone(),
                    block_name: effective_block_name,
                    canonical_block: canon_blk,
                    raw_block_name: ins.block_name.clone(),
                    is_dynamic_block: is_dyn,
                    layer: eff_layer.to_string(),
                    space: space.to_string(),
                    x: wx,
                    y: wy,
                    scale_x: signed_sx,
                    scale_y: sy,
                    rotation_deg: sub_mat.rotation_rad().to_degrees(),
                    minsert_row: r,
                    minsert_col: c,
                    bbox: final_bb,
                    attribs: attribs_map.clone(),
                });
                self.insert_handle_stack.pop();
            }
        }

        stack.pop();
        overall_bb
    }
}

fn clip_segment_to_rect(
    p0: [f64; 2],
    p1: [f64; 2],
    rect: [f64; 4],
) -> Option<([f64; 2], [f64; 2])> {
    // Liang-Barsky parametric segment clip against [xmin, ymin, xmax, ymax]
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let checks = [
        (-dx, p0[0] - rect[0]),
        (dx, rect[2] - p0[0]),
        (-dy, p0[1] - rect[1]),
        (dy, rect[3] - p0[1]),
    ];
    for (p, q) in checks {
        if p.abs() < 1e-15 {
            if q < -1e-12 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t1 < t0 {
        return None;
    }
    Some((
        [p0[0] + t0 * dx, p0[1] + t0 * dy],
        [p0[0] + t1 * dx, p0[1] + t1 * dy],
    ))
}

fn clip_polygon_to_rect(poly: &[[f64; 2]], rect: [f64; 4]) -> Vec<[f64; 2]> {
    // Sutherland-Hodgman polygon clipping against [xmin, ymin, xmax, ymax]
    if poly.len() < 3 {
        return Vec::new();
    }
    let mut out: Vec<[f64; 2]> = poly.to_vec();
    for edge in 0..4 {
        if out.is_empty() {
            break;
        }
        let input = out;
        out = Vec::with_capacity(input.len() + 2);
        let inside = |p: [f64; 2]| -> bool {
            match edge {
                0 => p[0] >= rect[0],
                1 => p[0] <= rect[2],
                2 => p[1] >= rect[1],
                _ => p[1] <= rect[3],
            }
        };
        let intersect = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            match edge {
                0 => {
                    let t = if dx.abs() > 1e-15 { (rect[0] - a[0]) / dx } else { 0.0 };
                    [rect[0], a[1] + t * dy]
                }
                1 => {
                    let t = if dx.abs() > 1e-15 { (rect[2] - a[0]) / dx } else { 0.0 };
                    [rect[2], a[1] + t * dy]
                }
                2 => {
                    let t = if dy.abs() > 1e-15 { (rect[1] - a[1]) / dy } else { 0.0 };
                    [a[0] + t * dx, rect[1]]
                }
                _ => {
                    let t = if dy.abs() > 1e-15 { (rect[3] - a[1]) / dy } else { 0.0 };
                    [a[0] + t * dx, rect[3]]
                }
            }
        };
        let n = input.len();
        for i in 0..n {
            let s = input[i];
            let e = input[(i + 1) % n];
            let s_in = inside(s);
            let e_in = inside(e);
            if e_in {
                if !s_in {
                    out.push(intersect(s, e));
                }
                out.push(e);
            } else if s_in {
                out.push(intersect(s, e));
            }
        }
    }
    out
}

fn clip_open_polyline_to_rect(pts: &[[f64; 2]], rect: [f64; 4]) -> Vec<Vec<[f64; 2]>> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut chains: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut cur: Vec<[f64; 2]> = Vec::new();
    for w in pts.windows(2) {
        if let Some((c0, c1)) = clip_segment_to_rect(w[0], w[1], rect) {
            if let Some(&last) = cur.last() {
                if (last[0] - c0[0]).hypot(last[1] - c0[1]) > 1e-6 {
                    if cur.len() >= 2 {
                        chains.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    cur.push(c0);
                }
            } else {
                cur.push(c0);
            }
            cur.push(c1);
        } else if cur.len() >= 2 {
            chains.push(std::mem::take(&mut cur));
        } else {
            cur.clear();
        }
    }
    if cur.len() >= 2 {
        chains.push(cur);
    }
    chains
}

fn stitch_collinear_scene_text_tokens(entities: &mut Vec<SceneEntity>) {
    let mut text_items: Vec<crate::TextItem> = Vec::new();
    let mut space_by_handle: HashMap<String, String> = HashMap::new();
    let mut existing_set: HashSet<(i64, i64, String)> = HashSet::new();
    let fallback_space = entities
        .first()
        .map(|e| e.space.clone())
        .unwrap_or_else(|| "Model".to_string());

    for ent in entities.iter() {
        let Some(ref txt) = ent.text else {
            continue;
        };
        let t = txt.trim();
        if t.is_empty() {
            continue;
        }
        let cx = 0.5 * (ent.bbox[0] + ent.bbox[2]);
        let cy = 0.5 * (ent.bbox[1] + ent.bbox[3]);
        existing_set.insert(((cx * 10.0).round() as i64, (cy * 10.0).round() as i64, t.to_string()));
        if crate::is_stitchable_text_etype(&ent.etype) && crate::is_single_numeric_token_char(t) {
            let h = if ent.height.is_finite() && ent.height.abs() > 1e-6 {
                ent.height.abs()
            } else {
                (ent.bbox[3] - ent.bbox[1])
                    .abs()
                    .max((ent.bbox[2] - ent.bbox[0]).abs())
                    .max(1e-3)
            };
            let ax = ent.points.first().map(|p| p[0]).unwrap_or(cx);
            let ay = ent.points.first().map(|p| p[1]).unwrap_or(cy);
            if !ent.handle_hex.is_empty() {
                space_by_handle
                    .entry(ent.handle_hex.clone())
                    .or_insert_with(|| ent.space.clone());
            }
            text_items.push(crate::TextItem {
                x: ax,
                y: ay,
                cx,
                cy,
                text: t.to_string(),
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
                aci: 7,
                height: h,
                handle: Some(ent.handle_hex.clone()),
            });
        }
    }

    let (_, added) = crate::collect_stitched_numeric_tokens(&text_items);
    for st in added {
        let key = (
            (st.cx * 10.0).round() as i64,
            (st.cy * 10.0).round() as i64,
            st.text.clone(),
        );
        if existing_set.contains(&key) {
            continue;
        }
        let h = st.height.abs().max(1e-3);
        let half_w = (st.text.len() as f64) * h * 0.35;
        let bbox = [st.cx - half_w, st.cy - h * 0.5, st.cx + half_w, st.cy + h * 0.5];
        let src_space = st
            .handle
            .as_deref()
            .and_then(|hh| space_by_handle.get(hh))
            .cloned()
            .unwrap_or_else(|| fallback_space.clone());
        entities.push(SceneEntity {
            handle: 0,
            handle_hex: st.handle.unwrap_or_default(),
            etype: "STITCHED_TOKEN".to_string(),
            layer: st.layer,
            space: src_space,
            block_path: Vec::new(),
            bbox,
            text: Some(st.text),
            points: vec![[st.cx, st.cy]],
            length: 0.0,
            area: 0.0,
            closed: false,
            height: h,
            rotation_deg: 0.0,
            ..Default::default()
        });
    }
}

/// Build a [`NormalizedScene`] directly from an in-memory `CadDocument` with full options.
pub fn build_normalized_scene_with_opts(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
) -> Result<NormalizedScene, String> {
    let layers = build_normalized_layer_table(doc);
    let xclip = build_xclip_index(doc);
    let units = resolve_drawing_units(doc);
    let missing_shx_fonts = collect_missing_shx_fonts(doc, shx_dirs);
    let style_fonts = build_style_font_map(doc);
    // Delegate layout auto-resolution to the single canonical `crate::resolve_active_layout`
    // so inspect / search / crop / query / loops / stats / annotate always pick the exact same layout.
    let canonical_layer_states = crate::build_layer_states(doc);
    let (raw_layout, _br_h, ents, _summaries) =
        crate::resolve_active_layout(doc, layout_arg, &canonical_layer_states)?;

    let is_model = raw_layout.eq_ignore_ascii_case("Model");
    let ucs_deg = if auto_rotate && is_model {
        crate::detect_ucs_deg(doc, &raw_layout, &ents, &canonical_layer_states)
    } else {
        0.0
    };
    let base_mat = if ucs_deg.abs() > 1.0 {
        let rad = -ucs_deg.to_radians();
        let (cr, sr) = (rad.cos(), rad.sin());
        SceneMat2D {
            a: cr,
            b: -sr,
            c: sr,
            d: cr,
            tx: 0.0,
            ty: 0.0,
        }
    } else {
        SceneMat2D::identity()
    };

    let resolved_xrefs: Vec<crate::fidelity_ext::ResolvedXref> = match parent_path {
        Some(p) if !p.as_os_str().is_empty() => crate::fidelity_ext::resolve_xrefs_rs(
            doc,
            p,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
        ),
        _ => Vec::new(),
    };
    let xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = resolved_xrefs
        .iter()
        .map(|xr| (xr.block_name.to_ascii_lowercase(), xr))
        .collect();

    let mut ctx = BuildCtx {
        doc,
        layers: &layers,
        xclip: &xclip,
        style_fonts: &style_fonts,
        xrefs: &xref_map,
        entities: Vec::with_capacity(ents.len()),
        block_instances: Vec::new(),
        insert_handle_stack: Vec::with_capacity(MAX_BLOCK_DEPTH + 1),
        truncated: false,
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        invalid_entities_skipped: 0,
        dim_ratios: Vec::new(),
    };

    let mut space_scales: HashMap<String, f64> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);

    for &e in &ents {
        if !is_model {
            if let EntityType::Viewport(vp) = e {
                if is_renderable_ps_viewport(vp) {
                    let vp_frozen = build_vp_frozen_set(doc, vp);
                    let vp_mat = viewport_model_to_paper_mat(vp);
                    let vp_scale = if vp.view_height.abs() > 1e-9 {
                        (vp.height / vp.view_height).abs()
                    } else {
                        1.0
                    };
                    let vp_space = format!("{raw_layout}:VP{}", vp.id);
                    space_scales.insert(vp_space.clone(), vp_scale);
                    if let Some(ms_br) = doc.block_records.get("*Model_Space") {
                        let vp_box = [
                            vp.center.x - 0.5 * vp.width,
                            vp.center.y - 0.5 * vp.height,
                            vp.center.x + 0.5 * vp.width,
                            vp.center.y + 0.5 * vp.height,
                        ];
                        let before_len = ctx.entities.len();
                        for &mh in &ms_br.entity_handles {
                            if let Some(me) = doc.get_entity(mh) {
                                ctx.visit_entity(
                                    me,
                                    vp_mat,
                                    None,
                                    &vp_space,
                                    &[],
                                    Some(&vp_frozen),
                                    &[],
                                    0,
                                    &mut stack,
                                );
                            }
                        }
                        // Geometrically clip viewport entities against vp_box (Sutherland-Hodgman / Liang-Barsky)
                        // and restore real-world model units on `length` (/ vp_scale) and `area` (/ vp_scale^2)
                        // so `query` and `loops` report identical physical quantities.
                        let inv_vp_scale = if vp_scale.is_finite() && vp_scale > 1e-12 {
                            1.0 / vp_scale
                        } else {
                            1.0
                        };
                        let inv_vp_scale2 = inv_vp_scale * inv_vp_scale;
                        let rescale_vp_entity = |ent: &mut SceneEntity| {
                            if ent.etype != "DIMENSION" {
                                ent.length *= inv_vp_scale;
                            }
                            ent.area *= inv_vp_scale2;
                        };
                        let raw_vp_ents: Vec<SceneEntity> = ctx.entities.drain(before_len..).collect();
                        for mut ent in raw_vp_ents {
                            if !boxes_intersect(ent.bbox, vp_box) {
                                continue;
                            }
                            let fully_inside = ent.bbox[0] >= vp_box[0]
                                && ent.bbox[1] >= vp_box[1]
                                && ent.bbox[2] <= vp_box[2]
                                && ent.bbox[3] <= vp_box[3];
                            if fully_inside {
                                rescale_vp_entity(&mut ent);
                                ctx.entities.push(ent);
                                continue;
                            }
                            if ent.points.len() == 1 {
                                let p = ent.points[0];
                                if p[0] >= vp_box[0]
                                    && p[0] <= vp_box[2]
                                    && p[1] >= vp_box[1]
                                    && p[1] <= vp_box[3]
                                {
                                    rescale_vp_entity(&mut ent);
                                    ctx.entities.push(ent);
                                }
                            } else if ent.closed && ent.points.len() >= 3 {
                                let clipped = clip_polygon_to_rect(&ent.points, vp_box);
                                if clipped.len() >= 3 {
                                    if let Some(bb) = bbox_from_points(&clipped) {
                                        ent.length = polyline_perimeter(&clipped, true) * inv_vp_scale;
                                        ent.area = contour_signed_area(&clipped).abs() * inv_vp_scale2;
                                        ent.bbox = bb;
                                        ent.points = clipped;
                                        ctx.entities.push(ent);
                                    }
                                }
                            } else if ent.points.len() >= 2 {
                                let chains = clip_open_polyline_to_rect(&ent.points, vp_box);
                                for chain in chains {
                                    if let Some(bb) = bbox_from_points(&chain) {
                                        let mut sub = ent.clone();
                                        sub.length = polyline_perimeter(&chain, false) * inv_vp_scale;
                                        sub.area = 0.0;
                                        sub.bbox = bb;
                                        sub.points = chain;
                                        ctx.entities.push(sub);
                                    }
                                }
                            } else {
                                rescale_vp_entity(&mut ent);
                                ctx.entities.push(ent);
                            }
                        }
                    }
                }
                continue;
            }
        }
        ctx.visit_entity(
            e,
            base_mat,
            None,
            &raw_layout,
            &[],
            None,
            &[],
            0,
            &mut stack,
        );
    }

    let mut entities = ctx.entities;
    stitch_collinear_scene_text_tokens(&mut entities);
    let block_instances = ctx.block_instances;
    let truncated = ctx.truncated;
    let depth_truncated_count = ctx.depth_truncated_count;
    let cycle_refs_count = ctx.cycle_refs_count;
    let invalid_entities_skipped = ctx.invalid_entities_skipped;
    let calibrated_scale = crate::compute_calibrated_scale_from_ratios(&ctx.dim_ratios);

    let entity_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = entities
        .iter()
        .enumerate()
        .map(|(idx, ent)| {
            GeomWithData::new(
                Rectangle::from_corners([ent.bbox[0], ent.bbox[1]], [ent.bbox[2], ent.bbox[3]]),
                idx,
            )
        })
        .collect();
    let entity_rtree = RTree::bulk_load(entity_items);

    let block_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = block_instances
        .iter()
        .enumerate()
        .map(|(idx, blk)| {
            GeomWithData::new(
                Rectangle::from_corners([blk.bbox[0], blk.bbox[1]], [blk.bbox[2], blk.bbox[3]]),
                idx,
            )
        })
        .collect();
    let block_rtree = RTree::bulk_load(block_items);

    let text_items: Vec<GeomWithData<[f64; 2], usize>> = entities
        .iter()
        .enumerate()
        .filter_map(|(idx, ent)| {
            let t = ent.text.as_ref()?;
            if t.trim().is_empty() {
                return None;
            }
            let cx = 0.5 * (ent.bbox[0] + ent.bbox[2]);
            let cy = 0.5 * (ent.bbox[1] + ent.bbox[3]);
            Some(GeomWithData::new([cx, cy], idx))
        })
        .collect();
    let text_rtree = RTree::bulk_load(text_items);

    Ok(NormalizedScene {
        path: String::new(),
        active_layout: decode_cad_text_for_font(&raw_layout, ""),
        ucs_deg,
        units,
        layers,
        missing_shx_fonts,
        entities,
        block_instances,
        entity_rtree,
        block_rtree,
        text_rtree,
        space_scales,
        truncated,
        depth_truncated_count,
        cycle_refs_count,
        invalid_entities_skipped,
        calibrated_scale,
        cached_all_loops: OnceLock::new(),
    })
}

/// Build a [`NormalizedScene`] directly from an in-memory `CadDocument` (`auto_rotate = true`).
pub fn build_normalized_scene(
    doc: &CadDocument,
    layout_arg: &str,
    shx_dirs: &[PathBuf],
) -> Result<NormalizedScene, String> {
    build_normalized_scene_with_opts(doc, None, layout_arg, true, shx_dirs)
}

// ===========================================================================
// 7. 3 Pure, Universal, Zero-Domain-Coupling Public APIs
// ===========================================================================

fn normalize_bbox(b: [f64; 4]) -> [f64; 4] {
    [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])]
}

fn boxes_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    !(a[2] < b[0] || a[0] > b[2] || a[3] < b[1] || a[1] > b[3])
}

fn union_box(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn bbox_from_points(pts: &[[f64; 2]]) -> Option<[f64; 4]> {
    if pts.is_empty() {
        return None;
    }
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for &[x, y] in pts {
        if !crate::coord_is_valid(x) || !crate::coord_is_valid(y) {
            return None;
        }
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    Some(b)
}

fn polyline_perimeter(pts: &[[f64; 2]], closed: bool) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    let segs = if closed { pts.len() } else { pts.len() - 1 };
    let mut sum = 0.0;
    for i in 0..segs {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        sum += (b[0] - a[0]).hypot(b[1] - a[1]);
    }
    sum
}

pub(crate) fn contour_signed_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let ox = pts[0][0];
    let oy = pts[0][1];
    if !ox.is_finite() || !oy.is_finite() {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..pts.len() {
        let ax = pts[i][0] - ox;
        let ay = pts[i][1] - oy;
        let b = pts[(i + 1) % pts.len()];
        let bx = b[0] - ox;
        let by = b[1] - oy;
        sum += ax * by - bx * ay;
    }
    0.5 * sum
}

fn polygon_centroid(pts: &[[f64; 2]]) -> [f64; 2] {
    if pts.is_empty() {
        return [0.0, 0.0];
    }
    let ox = pts[0][0];
    let oy = pts[0][1];
    let area2 = 2.0 * contour_signed_area(pts);
    if area2.abs() > 1e-9 {
        let mut cx = 0.0;
        let mut cy = 0.0;
        for i in 0..pts.len() {
            let ax = pts[i][0] - ox;
            let ay = pts[i][1] - oy;
            let b = pts[(i + 1) % pts.len()];
            let bx = b[0] - ox;
            let by = b[1] - oy;
            let cross = ax * by - bx * ay;
            cx += (ax + bx) * cross;
            cy += (ay + by) * cross;
        }
        return [ox + cx / (3.0 * area2), oy + cy / (3.0 * area2)];
    }
    let n = pts.len() as f64;
    let sx: f64 = pts.iter().map(|p| p[0] - ox).sum();
    let sy: f64 = pts.iter().map(|p| p[1] - oy).sum();
    [ox + sx / n, oy + sy / n]
}

fn point_on_segment(px: f64, py: f64, a: [f64; 2], b: [f64; 2], eps: f64) -> bool {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len < 1e-12 {
        return (px - a[0]).hypot(py - a[1]) <= eps;
    }
    let cross = ((px - a[0]) * dy - (py - a[1]) * dx).abs() / len;
    if cross > eps {
        return false;
    }
    let dot = (px - a[0]) * dx + (py - a[1]) * dy;
    dot >= -eps * len && dot <= len * len + eps * len
}

/// Exact ray-casting point-in-polygon check (boundary inclusive).
pub fn point_in_polygon(px: f64, py: f64, poly: &[[f64; 2]]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if point_on_segment(px, py, a, b, 1e-6) {
            return true;
        }
        let cond = (a[1] > py) != (b[1] > py);
        if cond {
            let x_int = (b[0] - a[0]) * (py - a[1]) / (b[1] - a[1]) + a[0];
            if px < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> f64 {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let o1 = orient(a, b, c);
    let o2 = orient(a, b, d);
    let o3 = orient(c, d, a);
    let o4 = orient(c, d, b);
    (o1 * o2 < 0.0 && o3 * o4 < 0.0)
        || (o1.abs() < 1e-9 && point_on_segment(c[0], c[1], a, b, 1e-6))
        || (o2.abs() < 1e-9 && point_on_segment(d[0], d[1], a, b, 1e-6))
        || (o3.abs() < 1e-9 && point_on_segment(a[0], a[1], c, d, 1e-6))
        || (o4.abs() < 1e-9 && point_on_segment(b[0], b[1], c, d, 1e-6))
}

fn polygon_edges_intersect_bbox(poly: &[[f64; 2]], bbox: [f64; 4]) -> bool {
    let corners = [
        [bbox[0], bbox[1]],
        [bbox[2], bbox[1]],
        [bbox[2], bbox[3]],
        [bbox[0], bbox[3]],
    ];
    let n = poly.len();
    for i in 0..n {
        let p0 = poly[i];
        let p1 = poly[(i + 1) % n];
        for j in 0..4 {
            if segments_intersect(p0, p1, corners[j], corners[(j + 1) % 4]) {
                return true;
            }
        }
    }
    false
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
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let etype_set: HashSet<String> = etypes.iter().map(|s| s.to_ascii_lowercase()).collect();
    let blk_filter = block_name.map(|s| s.to_ascii_lowercase());

    let candidate_indices: Vec<usize> = if let Some(b) = bbox {
        let nb = normalize_bbox(b);
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        let mut idxs: Vec<usize> = scene
            .entity_rtree
            .locate_in_envelope_intersecting(env)
            .map(|item| item.data)
            .collect();
        idxs.sort_unstable();
        idxs
    } else {
        (0..scene.entities.len()).collect()
    };

    let mut matched_indices: Vec<usize> = Vec::new();
    for idx in candidate_indices {
        let ent = &scene.entities[idx];
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if !crate::entity_matches_type_filter(&ent.etype, &etype_set) {
            continue;
        }
        if let Some(ref bn) = blk_filter {
            if !ent
                .block_path
                .iter()
                .any(|p| p.to_ascii_lowercase() == *bn)
            {
                continue;
            }
        }
        matched_indices.push(idx);
    }

    let anchor_xy = |e: &SceneEntity| -> (f64, f64) {
        if let Some(p) = e.points.first() {
            (p[0], p[1])
        } else {
            (e.bbox[0], e.bbox[1])
        }
    };
    matched_indices.sort_by(|&ia, &ib| {
        let ea = &scene.entities[ia];
        let eb = &scene.entities[ib];
        let (ax, ay) = anchor_xy(ea);
        let (bx, by) = anchor_xy(eb);
        by.total_cmp(&ay)
            .then_with(|| ax.total_cmp(&bx))
            .then_with(|| ea.handle_hex.cmp(&eb.handle_hex))
            .then_with(|| ea.insert_handle_path.cmp(&eb.insert_handle_path))
            .then_with(|| ea.sub_id.cmp(&eb.sub_id))
            .then_with(|| ia.cmp(&ib))
    });

    let total = matched_indices.len();
    let slice_start = offset.min(total);
    let remain = total - slice_start;
    let cap = if limit == 0 { remain } else { limit.min(remain) };
    let mut entities = Vec::with_capacity(cap);
    for &idx in matched_indices.iter().skip(slice_start).take(cap) {
        let mut row = scene.entities[idx].clone();
        if !include_points {
            row.points.clear();
        }
        entities.push(row);
    }
    let returned = entities.len();
    let has_more = slice_start + returned < total;
    QueryResult {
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
        entities,
    }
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
    let scene = load_or_build_scene_with_rotate(path, layout, auto_rotate)?;
    Ok(query_scene_entities_in_scene_paged(
        &scene,
        bbox,
        layers,
        etypes,
        block_name,
        include_points,
        offset,
        limit,
    ))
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

/// List expanded block instances (including MINSERT grid rows/cols & ATTRIBs) with cursor pagination.
pub fn list_block_instances_in_scene_paged(
    scene: &NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    offset: usize,
    limit: usize,
) -> BlockInstancesResult {
    let blk_pat = block_filter.map(|s| s.to_ascii_lowercase());
    let layer_pat = layer_filter.map(|s| s.to_ascii_lowercase());

    let candidate_indices: Vec<usize> = if let Some(b) = bbox {
        let nb = normalize_bbox(b);
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        let mut idxs: Vec<usize> = scene
            .block_rtree
            .locate_in_envelope_intersecting(env)
            .map(|item| item.data)
            .collect();
        idxs.sort_unstable();
        idxs
    } else {
        (0..scene.block_instances.len()).collect()
    };

    let mut matched: Vec<usize> = Vec::new();
    for idx in candidate_indices {
        let inst = &scene.block_instances[idx];
        if let Some(ref pat) = blk_pat {
            if !inst.block_name.to_ascii_lowercase().contains(pat)
                && !inst.raw_block_name.to_ascii_lowercase().contains(pat)
            {
                continue;
            }
        }
        if let Some(ref lp) = layer_pat {
            if inst.layer.to_ascii_lowercase() != *lp {
                continue;
            }
        }
        matched.push(idx);
    }

    let total = matched.len();
    let slice_start = offset.min(total);
    let remain = total - slice_start;
    let cap = if limit == 0 { remain } else { limit.min(remain) };
    let instances: Vec<BlockInstanceRow> = matched
        .iter()
        .skip(slice_start)
        .take(cap)
        .map(|&idx| scene.block_instances[idx].clone())
        .collect();
    let returned = instances.len();
    let has_more = slice_start + returned < total;
    BlockInstancesResult {
        ok: true,
        active_layout: scene.active_layout.clone(),
        units: scene.units.clone(),
        total,
        offset: slice_start,
        returned,
        truncated: has_more || scene.truncated,
        next_offset: if has_more { Some(slice_start + returned) } else { None },
        instances,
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
    let scene = load_or_build_scene_with_rotate(path, layout, auto_rotate)?;
    Ok(list_block_instances_in_scene_paged(
        &scene,
        block_filter,
        bbox,
        layer_filter,
        offset,
        limit,
    ))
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

// ---------------------------------------------------------------------------
// Open-segment RTree noding & planar minimal-cycle extraction + i_overlay
// ---------------------------------------------------------------------------

struct OpenSeg {
    a: (f64, f64),
    b: (f64, f64),
    layer: String,
}

fn node_open_segments(segments: &[OpenSeg], snap_tol: f64) -> (Vec<OpenSeg>, bool) {
    let n = segments.len();
    if n < 2 {
        return (
            segments
                .iter()
                .map(|s| OpenSeg {
                    a: s.a,
                    b: s.b,
                    layer: s.layer.clone(),
                })
                .collect(),
            false,
        );
    }
    if n > 30_000 {
        return (
            segments
                .iter()
                .map(|s| OpenSeg {
                    a: s.a,
                    b: s.b,
                    layer: s.layer.clone(),
                })
                .collect(),
            true,
        );
    }
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [s.a.0.min(s.b.0), s.a.1.min(s.b.1)],
                    [s.a.0.max(s.b.0), s.a.1.max(s.b.1)],
                ),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); n];
    let t_eps = 1e-4;
    let margin = snap_tol.max(1e-4);

    let proj_t = |p: (f64, f64), a: (f64, f64), b: (f64, f64)| -> Option<f64> {
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len2 = dx * dx + dy * dy;
        if len2 < 1e-12 {
            return None;
        }
        let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2;
        if t <= t_eps || t >= 1.0 - t_eps {
            return None;
        }
        let px = a.0 + t * dx;
        let py = a.1 + t * dy;
        if (p.0 - px).hypot(p.1 - py) <= margin {
            Some(t)
        } else {
            None
        }
    };

    for i in 0..n {
        let a = segments[i].a;
        let b = segments[i].b;
        let env = AABB::from_corners(
            [a.0.min(b.0) - margin, a.1.min(b.1) - margin],
            [a.0.max(b.0) + margin, a.1.max(b.1) + margin],
        );
        let d1x = b.0 - a.0;
        let d1y = b.1 - a.1;
        for cand in tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j <= i {
                continue;
            }
            let c = segments[j].a;
            let d = segments[j].b;
            let d2x = d.0 - c.0;
            let d2y = d.1 - c.1;
            let denom = d1x * d2y - d1y * d2x;
            if denom.abs() > 1e-9 {
                let acx = c.0 - a.0;
                let acy = c.1 - a.1;
                let t = (acx * d2y - acy * d2x) / denom;
                let u = (acx * d1y - acy * d1x) / denom;
                let tol_t = margin / d1x.hypot(d1y).max(1e-6);
                let tol_u = margin / d2x.hypot(d2y).max(1e-6);
                if t >= -tol_t && t <= 1.0 + tol_t && u >= -tol_u && u <= 1.0 + tol_u {
                    if t > t_eps && t < 1.0 - t_eps {
                        splits[i].push(t);
                    }
                    if u > t_eps && u < 1.0 - t_eps {
                        splits[j].push(u);
                    }
                }
            } else {
                if let Some(t) = proj_t(c, a, b) {
                    splits[i].push(t);
                }
                if let Some(t) = proj_t(d, a, b) {
                    splits[i].push(t);
                }
                if let Some(u) = proj_t(a, c, d) {
                    splits[j].push(u);
                }
                if let Some(u) = proj_t(b, c, d) {
                    splits[j].push(u);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(n * 2);
    for (i, seg) in segments.iter().enumerate() {
        let sp = &mut splits[i];
        if sp.is_empty() {
            out.push(OpenSeg {
                a: seg.a,
                b: seg.b,
                layer: seg.layer.clone(),
            });
            continue;
        }
        sp.sort_by(|x, y| x.total_cmp(y));
        let mut pts = Vec::with_capacity(sp.len() + 2);
        pts.push(seg.a);
        let mut prev_t = 0.0;
        for &t in sp.iter() {
            if t - prev_t > t_eps && 1.0 - t > t_eps {
                pts.push((
                    seg.a.0 + (seg.b.0 - seg.a.0) * t,
                    seg.a.1 + (seg.b.1 - seg.a.1) * t,
                ));
                prev_t = t;
            }
        }
        pts.push(seg.b);
        for w in pts.windows(2) {
            if (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1) > 1e-4 {
                out.push(OpenSeg {
                    a: w[0],
                    b: w[1],
                    layer: seg.layer.clone(),
                });
            }
        }
    }
    (out, false)
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

/// Quantize positive magnitude on a log scale so huge municipal areas (e.g. `1e25 mm²`)
/// never saturate `i64::MAX` in loop deduplication.
#[inline]
fn quantize_log_metric(v: f64) -> i64 {
    let clamped = v.abs().max(1e-12);
    (clamped.ln() * 10_000.0).round() as i64
}

/// Quantize centroid coordinate safely without `i64` saturation on extreme coordinates.
#[inline]
fn quantize_coord_safe(v: f64) -> i64 {
    if !v.is_finite() {
        return 0;
    }
    if v.abs() <= 1e12 {
        (v * 100.0).round() as i64
    } else {
        let sign = if v < 0.0 { -1 } else { 1 };
        sign * (100_000_000_000_000_i64 + quantize_log_metric(v))
    }
}

fn extract_cycles_from_open_segments(
    segments: &[OpenSeg],
    snap_tol: f64,
) -> (Vec<(Vec<[f64; 2]>, String)>, bool) {
    if segments.len() < 3 {
        return (Vec::new(), false);
    }
    let (noded, noding_truncated) = node_open_segments(segments, snap_tol);
    let tol = snap_tol.max(1e-6);

    // R*-tree + Union-Find Euclidean endpoint clustering (eliminates .round() grid-boundary tearing)
    let m = noded.len();
    let total_pts = m * 2;
    let mut raw_pts: Vec<[f64; 2]> = Vec::with_capacity(total_pts);
    let mut rtree_items: Vec<GeomWithData<[f64; 2], usize>> = Vec::with_capacity(total_pts);
    for (i, seg) in noded.iter().enumerate() {
        let pa = [seg.a.0, seg.a.1];
        let pb = [seg.b.0, seg.b.1];
        raw_pts.push(pa);
        rtree_items.push(GeomWithData::new(pa, i * 2));
        raw_pts.push(pb);
        rtree_items.push(GeomWithData::new(pb, i * 2 + 1));
    }
    let pt_tree = RTree::bulk_load(rtree_items);
    let mut uf = UnionFind::new(total_pts);
    let tol2 = tol * tol;
    for (i, &p) in raw_pts.iter().enumerate() {
        let env = AABB::from_corners([p[0] - tol, p[1] - tol], [p[0] + tol, p[1] + tol]);
        for cand in pt_tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j <= i {
                continue;
            }
            let q = raw_pts[j];
            let dx = q[0] - p[0];
            let dy = q[1] - p[1];
            if dx * dx + dy * dy <= tol2 {
                uf.union(i, j);
            }
        }
    }

    let mut root_to_node: HashMap<usize, usize> = HashMap::with_capacity(m);
    let mut node_sums: Vec<(f64, f64, usize)> = Vec::with_capacity(m);
    let mut pt_node_id: Vec<usize> = vec![0; total_pts];
    for i in 0..total_pts {
        let root = uf.find(i);
        let nid = *root_to_node.entry(root).or_insert_with(|| {
            let id = node_sums.len();
            node_sums.push((0.0, 0.0, 0));
            id
        });
        node_sums[nid].0 += raw_pts[i][0];
        node_sums[nid].1 += raw_pts[i][1];
        node_sums[nid].2 += 1;
        pt_node_id[i] = nid;
    }

    let nodes: Vec<[f64; 2]> = node_sums
        .into_iter()
        .map(|(sx, sy, cnt)| {
            let inv = 1.0 / (cnt.max(1) as f64);
            [sx * inv, sy * inv]
        })
        .collect();
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); nodes.len()];
    let mut edge_layers: HashMap<(usize, usize), String> = HashMap::with_capacity(m);
    let mut edge_pairs: Vec<(usize, usize)> = Vec::with_capacity(m);

    for (i, seg) in noded.iter().enumerate() {
        let u = pt_node_id[i * 2];
        let v = pt_node_id[i * 2 + 1];
        if u == v {
            continue;
        }
        let key = if u < v { (u, v) } else { (v, u) };
        if let Some(existing) = edge_layers.get_mut(&key) {
            if !existing.eq_ignore_ascii_case(&seg.layer) {
                *existing = "MIXED".to_string();
            }
        } else {
            edge_layers.insert(key, seg.layer.clone());
            edge_pairs.push(key);
        }
    }

    for (u, v) in edge_pairs {
        let ang_uv = (nodes[v][1] - nodes[u][1]).atan2(nodes[v][0] - nodes[u][0]);
        let ang_vu = (nodes[u][1] - nodes[v][1]).atan2(nodes[u][0] - nodes[v][0]);
        adj[u].push((v, ang_uv));
        adj[v].push((u, ang_vu));
    }

    for nbrs in &mut adj {
        nbrs.sort_by(|a, b| a.1.total_cmp(&b.1));
    }

    const MAX_CYCLE_STEPS: usize = 4096;
    let mut visited_half: HashSet<(usize, usize)> = HashSet::with_capacity(adj.len() * 4);
    let mut cycles: Vec<(Vec<[f64; 2]>, String)> = Vec::new();
    let mut step_truncated = false;

    for u in 0..nodes.len() {
        if adj[u].len() < 2 {
            continue;
        }
        for &(v, _) in &adj[u] {
            if visited_half.contains(&(u, v)) {
                continue;
            }
            let mut cur_u = u;
            let mut cur_v = v;
            let mut poly: Vec<[f64; 2]> = Vec::new();
            let mut cycle_layer: Option<String> = None;
            let mut closed = false;
            let mut hit_cap = true;
            for _step in 0..MAX_CYCLE_STEPS {
                if !visited_half.insert((cur_u, cur_v)) {
                    hit_cap = false;
                    break;
                }
                poly.push(nodes[cur_u]);
                let key = if cur_u < cur_v {
                    (cur_u, cur_v)
                } else {
                    (cur_v, cur_u)
                };
                if let Some(el) = edge_layers.get(&key) {
                    cycle_layer = Some(match cycle_layer {
                        None => el.clone(),
                        Some(prev) if prev.eq_ignore_ascii_case(el) => prev,
                        Some(_) => "MIXED".to_string(),
                    });
                }
                let nbrs = &adj[cur_v];
                if nbrs.len() < 2 {
                    hit_cap = false;
                    break;
                }
                let Some(pos) = nbrs.iter().position(|&(w, _)| w == cur_u) else {
                    hit_cap = false;
                    break;
                };
                let next_pos = if pos == 0 { nbrs.len() - 1 } else { pos - 1 };
                let next_w = nbrs[next_pos].0;
                cur_u = cur_v;
                cur_v = next_w;
                if cur_u == u && cur_v == v {
                    closed = true;
                    hit_cap = false;
                    break;
                }
            }
            if hit_cap && !closed {
                step_truncated = true;
            }
            if closed && poly.len() >= 3 && contour_signed_area(&poly) > 1e-9 {
                cycles.push((poly, cycle_layer.unwrap_or_else(|| "MIXED".to_string())));
            }
        }
    }
    (cycles, noding_truncated || step_truncated)
}

#[inline]
fn closest_point_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-18 {
        return a;
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    (a.0 + t * dx, a.1 + t * dy)
}

fn snap_open_segments_with_tol(segments: &[OpenSeg], gap_tol: f64) -> Vec<OpenSeg> {
    if !gap_tol.is_finite() || gap_tol <= 1e-6 || segments.len() < 2 || segments.len() > 30_000 {
        return segments
            .iter()
            .map(|s| OpenSeg {
                a: s.a,
                b: s.b,
                layer: s.layer.clone(),
            })
            .collect();
    }
    let n = segments.len();
    let mut eps: Vec<(f64, f64)> = Vec::with_capacity(n * 2);
    for s in segments {
        eps.push(s.a);
        eps.push(s.b);
    }

    let ep_items: Vec<GeomWithData<[f64; 2], usize>> = eps
        .iter()
        .enumerate()
        .map(|(idx, &p)| GeomWithData::new([p.0, p.1], idx))
        .collect();
    let ep_tree = RTree::bulk_load(ep_items);

    let seg_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [s.a.0.min(s.b.0), s.a.1.min(s.b.1)],
                    [s.a.0.max(s.b.0), s.a.1.max(s.b.1)],
                ),
                i,
            )
        })
        .collect();
    let seg_tree = RTree::bulk_load(seg_items);

    let conn_tol = (gap_tol * 0.1).min(1e-3).max(1e-6);
    let mut connected = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - conn_tol, p.1 - conn_tol], [p.0 + conn_tol, p.1 + conn_tol]);
        let mut is_conn = false;
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si {
                continue;
            }
            let q = eps[oj];
            if (p.0 - q.0).hypot(p.1 - q.1) <= conn_tol {
                is_conn = true;
                break;
            }
        }
        if !is_conn {
            for cand in seg_tree.locate_in_envelope_intersecting(env) {
                let sj = cand.data;
                if sj == si {
                    continue;
                }
                let proj = closest_point_on_segment(p, segments[sj].a, segments[sj].b);
                if (p.0 - proj.0).hypot(p.1 - proj.1) <= conn_tol {
                    is_conn = true;
                    break;
                }
            }
        }
        connected[ei] = is_conn;
    }

    let mut new_eps = eps.clone();
    let mut snapped_to_conn = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_d = gap_tol;
        let mut best_pt: Option<(f64, f64)> = None;
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si || !connected[oj] {
                continue;
            }
            let q = eps[oj];
            let d = (p.0 - q.0).hypot(p.1 - q.1);
            if d <= best_d {
                best_d = d;
                best_pt = Some(q);
            }
        }
        if let Some(q) = best_pt {
            new_eps[ei] = q;
            snapped_to_conn[ei] = true;
        }
    }

    let mut uf = UnionFind::new(n * 2);
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] || snapped_to_conn[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj <= ei || oj / 2 == si || connected[oj] || snapped_to_conn[oj] {
                continue;
            }
            let q = eps[oj];
            if (p.0 - q.0).hypot(p.1 - q.1) <= gap_tol {
                uf.union(ei, oj);
            }
        }
    }
    let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
    for ei in 0..(n * 2) {
        if connected[ei] || snapped_to_conn[ei] {
            continue;
        }
        let r = uf.find(ei);
        clusters.entry(r).or_default().push(ei);
    }
    let mut matched_open = vec![false; n * 2];
    for (_root, members) in clusters {
        if members.len() < 2 {
            continue;
        }
        let (mut sx, mut sy) = (0.0, 0.0);
        for &ei in &members {
            sx += eps[ei].0;
            sy += eps[ei].1;
        }
        let cnt = members.len() as f64;
        let centroid = (sx / cnt, sy / cnt);
        for &ei in &members {
            new_eps[ei] = centroid;
            matched_open[ei] = true;
        }
    }

    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] || snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_d = gap_tol;
        let mut best_pt: Option<(f64, f64)> = None;
        for cand in seg_tree.locate_in_envelope_intersecting(env) {
            let sj = cand.data;
            if sj == si {
                continue;
            }
            let proj = closest_point_on_segment(p, new_eps[2 * sj], new_eps[2 * sj + 1]);
            let d = (p.0 - proj.0).hypot(p.1 - proj.1);
            if d <= best_d {
                best_d = d;
                best_pt = Some(proj);
            }
        }
        if let Some(proj) = best_pt {
            new_eps[ei] = proj;
        }
    }

    let mut out = Vec::with_capacity(n);
    for (i, seg) in segments.iter().enumerate() {
        let a = new_eps[2 * i];
        let b = new_eps[2 * i + 1];
        if (b.0 - a.0).hypot(b.1 - a.1) > 1e-6 {
            out.push(OpenSeg {
                a,
                b,
                layer: seg.layer.clone(),
            });
        }
    }
    out
}

pub(crate) fn extract_cycles_from_point_segments(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> Vec<Vec<[f64; 2]>> {
    let wrapped: Vec<OpenSeg> = segments
        .iter()
        .map(|&(a, b)| OpenSeg {
            a,
            b,
            layer: String::new(),
        })
        .collect();
    extract_cycles_from_open_segments(&wrapped, snap_tol)
        .0
        .into_iter()
        .map(|(pts, _)| pts)
        .collect()
}

#[derive(Debug, Clone)]
pub(crate) struct LoopOverlaySummary {
    pub rows: Vec<ClosedLoopRow>,
    pub total_net_area: f64,
    pub total_gross_area: f64,
    #[allow(dead_code)]
    pub total_net_area_m2: Option<f64>,
    pub overlay_shapes_count: usize,
    pub open_segments_processed: usize,
    pub stitched_open_cycles: usize,
    pub by_layer_net_area: HashMap<String, f64>,
    pub truncated: bool,
}

fn overlay_area_with_rule(shifted: &[Vec<[f64; 2]>], rule: FillRule) -> (f64, usize) {
    if shifted.is_empty() {
        return (0.0, 0);
    }
    let mut overlay = FloatOverlay::<[f64; 2], i64>::from_subj(shifted);
    let shapes = overlay.overlay(OverlayRule::Subject, rule);
    let count = shapes.len();
    let mut total = 0.0_f64;
    for shape in shapes {
        if shape.is_empty() {
            continue;
        }
        let mut net = contour_signed_area(&shape[0]).abs();
        for hole in &shape[1..] {
            net -= contour_signed_area(hole).abs();
        }
        if net > 1e-12 {
            total += net;
        }
    }
    (total, count)
}

/// Compute `(net_area_even_odd, gross_area_nonzero, shapes_count)` after deduplicating identical
/// coincident contours (so duplicate drafts never self-cancel under Even-Odd parity).
fn net_and_gross_area_via_overlay(contours: &[Vec<[f64; 2]>]) -> (f64, f64, usize) {
    if contours.is_empty() {
        return (0.0, 0.0, 0);
    }
    let mut seen: HashSet<(i64, i64, i64, i64)> = HashSet::with_capacity(contours.len());
    let mut unique: Vec<&Vec<[f64; 2]>> = Vec::with_capacity(contours.len());
    for c in contours {
        if c.len() < 3 {
            continue;
        }
        let area = contour_signed_area(c).abs();
        if !area.is_finite() || area <= 1e-12 {
            continue;
        }
        let perim = polyline_perimeter(c, true);
        let ctr = polygon_centroid(c);
        let key = (
            quantize_coord_safe(ctr[0]),
            quantize_coord_safe(ctr[1]),
            quantize_log_metric(area),
            quantize_log_metric(perim),
        );
        if seen.insert(key) {
            unique.push(c);
        }
    }
    if unique.is_empty() {
        return (0.0, 0.0, 0);
    }
    // Shift to a local origin before i_overlay quantization so CGCS2000 / Gauss-Kruger
    // mega-coordinates retain full area precision on small 10m x 10m features.
    let origin = unique
        .iter()
        .flat_map(|c| c.iter())
        .find(|p| p[0].is_finite() && p[1].is_finite())
        .copied()
        .unwrap_or([0.0, 0.0]);
    let shifted: Vec<Vec<[f64; 2]>> = unique
        .iter()
        .map(|c| {
            c.iter()
                .map(|p| [p[0] - origin[0], p[1] - origin[1]])
                .collect()
        })
        .collect();
    let (net_total, count) = overlay_area_with_rule(&shifted, FillRule::EvenOdd);
    let (gross_total, _) = overlay_area_with_rule(&shifted, FillRule::NonZero);
    (net_total, gross_total, count)
}

#[cfg(test)]
fn net_area_via_overlay(contours: &[Vec<[f64; 2]>]) -> (f64, usize) {
    let (net, _gross, cnt) = net_and_gross_area_via_overlay(contours);
    (net, cnt)
}

fn bbox_contained_in(bb: [f64; 4], container: [f64; 4], eps: f64) -> bool {
    bb[0] >= container[0] - eps
        && bb[1] >= container[1] - eps
        && bb[2] <= container[2] + eps
        && bb[3] <= container[3] + eps
}

pub(crate) fn compute_closed_loops_with_gap_tol(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
) -> LoopOverlaySummary {
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let norm_bbox = bbox_filter.map(normalize_bbox);
    let cont_eps = norm_bbox
        .map(|nb| ((nb[2] - nb[0]).max(nb[3] - nb[1]) * 0.002).max(1e-2))
        .unwrap_or(0.0);

    #[derive(Default)]
    struct SpaceBucket {
        closed_contours: Vec<(Vec<[f64; 2]>, String, &'static str)>,
        open_segments: Vec<OpenSeg>,
    }
    let mut by_space: HashMap<String, SpaceBucket> = HashMap::new();

    let candidate_indices: Vec<usize> = if let Some(nb) = norm_bbox {
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        let mut idxs: Vec<usize> = scene
            .entity_rtree
            .locate_in_envelope_intersecting(env)
            .map(|item| item.data)
            .collect();
        idxs.sort_unstable();
        idxs
    } else {
        (0..scene.entities.len()).collect()
    };

    for idx in candidate_indices {
        let ent = &scene.entities[idx];
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if let Some(nb) = norm_bbox {
            if !boxes_intersect(ent.bbox, nb) {
                continue;
            }
        }
        match ent.etype.as_str() {
            "LWPOLYLINE" | "POLYLINE" | "CIRCLE" | "ELLIPSE" | "SPLINE" if ent.closed => {
                if let Some(nb) = norm_bbox {
                    if !bbox_contained_in(ent.bbox, nb, cont_eps) {
                        continue;
                    }
                }
                if ent.points.len() >= 3 {
                    let src = match ent.etype.as_str() {
                        "LWPOLYLINE" => "lwpolyline",
                        "POLYLINE" => "polyline",
                        "CIRCLE" => "circle",
                        "SPLINE" => "spline",
                        _ => "ellipse",
                    };
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .closed_contours
                        .push((ent.points.clone(), ent.layer.clone(), src));
                }
            }
            "LINE" | "ARC" | "LWPOLYLINE" | "POLYLINE" | "ELLIPSE" | "SPLINE" if !ent.closed => {
                if ent.points.len() >= 2 {
                    let bucket = by_space.entry(ent.space.clone()).or_default();
                    for w in ent.points.windows(2) {
                        if (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 1e-6 {
                            bucket.open_segments.push(OpenSeg {
                                a: (w[0][0], w[0][1]),
                                b: (w[1][0], w[1][1]),
                                layer: ent.layer.clone(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let base_snap_tol = match scene.units.to_mm {
        Some(mm) if mm > 0.0 => (1e-2 / mm).clamp(1e-5, 1e-2),
        _ => 1e-3,
    };

    let m2_factor = scene.units.to_meters.map(|m| m * m);
    let mut seen_keys: HashSet<(i64, i64, i64, i64)> = HashSet::new();
    let mut rows: Vec<ClosedLoopRow> = Vec::new();
    let mut total_net_area = 0.0_f64;
    let mut total_gross_area = 0.0_f64;
    let mut overlay_shapes_count = 0usize;
    let mut open_segments_processed = 0usize;
    let mut stitched_open_cycles = 0usize;
    let mut by_layer_net_area: HashMap<String, f64> = HashMap::new();
    let mut any_truncated = false;

    let mut space_names: Vec<String> = by_space.keys().cloned().collect();
    space_names.sort();

    for space_name in space_names {
        let Some(bucket) = by_space.remove(&space_name) else {
            continue;
        };
        let scale = scene.space_scale(&space_name);
        let inv_scale = 1.0 / scale;
        let inv_scale2 = inv_scale * inv_scale;
        let snap_tol_space = (base_snap_tol * scale).clamp(1e-7, 1e-1);

        open_segments_processed += bucket.open_segments.len();
        let snapped_open: Vec<OpenSeg>;
        let seg_slice: &[OpenSeg] = match gap_tol_opt {
            Some(gt) if gt.is_finite() && gt * scale > snap_tol_space => {
                snapped_open = snap_open_segments_with_tol(&bucket.open_segments, gt * scale);
                &snapped_open
            }
            _ => &bucket.open_segments,
        };

        let (stitched, st_trunc) = extract_cycles_from_open_segments(seg_slice, snap_tol_space);
        if st_trunc {
            any_truncated = true;
        }
        stitched_open_cycles += stitched.len();

        let mut all_overlay_inputs: Vec<Vec<[f64; 2]>> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched.len());
        let mut by_layer_inputs: HashMap<String, Vec<Vec<[f64; 2]>>> = HashMap::new();
        let mut raw_loops: Vec<(Vec<[f64; 2]>, String, &'static str)> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched.len());

        for (pts, ly, src) in bucket.closed_contours {
            let mut ov = FloatOverlay::<[f64; 2], i64>::from_subj(&[pts]);
            let shapes = ov.overlay(OverlayRule::Subject, FillRule::EvenOdd);
            for shape in shapes {
                if let Some(outer) = shape.into_iter().next() {
                    if outer.len() >= 3 {
                        if let Some(nb) = norm_bbox {
                            if !bbox_from_points(&outer).is_some_and(|bb| bbox_contained_in(bb, nb, cont_eps)) {
                                continue;
                            }
                        }
                        all_overlay_inputs.push(outer.clone());
                        by_layer_inputs
                            .entry(ly.to_ascii_lowercase())
                            .or_default()
                            .push(outer.clone());
                        raw_loops.push((outer, ly.clone(), src));
                    }
                }
            }
        }
        for (pts, ly) in stitched {
            if pts.len() >= 3 {
                if let Some(nb) = norm_bbox {
                    if !bbox_from_points(&pts).is_some_and(|bb| bbox_contained_in(bb, nb, cont_eps)) {
                        continue;
                    }
                }
                all_overlay_inputs.push(pts.clone());
                by_layer_inputs
                    .entry(ly.to_ascii_lowercase())
                    .or_default()
                    .push(pts.clone());
                raw_loops.push((pts, ly, "stitched_segments"));
            }
        }

        let (net_space, gross_space, shapes_cnt) = net_and_gross_area_via_overlay(&all_overlay_inputs);
        let world_net = net_space * inv_scale2;
        if world_net > 1e-9 {
            total_net_area += world_net;
        }
        let world_gross = gross_space * inv_scale2;
        if world_gross > 1e-9 {
            total_gross_area += world_gross;
        }
        overlay_shapes_count += shapes_cnt;

        for (ly_key, ly_contours) in by_layer_inputs {
            let (ly_net, _, _) = net_and_gross_area_via_overlay(&ly_contours);
            let world_ly = ly_net * inv_scale2;
            if world_ly > 1e-9 {
                *by_layer_net_area.entry(ly_key).or_insert(0.0) += world_ly;
            }
        }

        for (pts, ly, src) in raw_loops {
            let paper_area = contour_signed_area(&pts).abs();
            let area = paper_area * inv_scale2;
            if area <= 1e-6 {
                continue;
            }
            let Some(bb) = bbox_from_points(&pts) else {
                continue;
            };
            let perimeter = polyline_perimeter(&pts, true) * inv_scale;
            let centroid = polygon_centroid(&pts);
            let dedup_key = (
                quantize_coord_safe(centroid[0]),
                quantize_coord_safe(centroid[1]),
                quantize_log_metric(area),
                quantize_log_metric(perimeter),
            );
            if !seen_keys.insert(dedup_key) {
                continue;
            }

            let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
            let mut text_hits: Vec<usize> = scene
                .text_rtree
                .locate_in_envelope_intersecting(env)
                .filter_map(|cand| {
                    let p = *cand.geom();
                    if point_in_polygon(p[0], p[1], &pts) {
                        Some(cand.data)
                    } else {
                        None
                    }
                })
                .collect();
            text_hits.sort_unstable();
            let contained_texts: Vec<String> = text_hits
                .into_iter()
                .filter_map(|ti| scene.entities[ti].text.clone())
                .collect();

            rows.push(ClosedLoopRow {
                id: 0,
                layer: ly,
                area,
                area_m2: m2_factor.map(|f| area * f),
                perimeter,
                bbox: bb,
                centroid,
                vertices: pts,
                contained_texts,
                source: src.to_string(),
            });
        }
    }

    rows.sort_by(|a, b| {
        b.area
            .total_cmp(&a.area)
            .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
            .then_with(|| a.bbox[1].total_cmp(&b.bbox[1]))
    });
    for (i, row) in rows.iter_mut().enumerate() {
        row.id = i + 1;
    }

    LoopOverlaySummary {
        rows,
        total_net_area,
        total_gross_area,
        total_net_area_m2: m2_factor.map(|f| total_net_area * f),
        overlay_shapes_count,
        open_segments_processed,
        stitched_open_cycles,
        by_layer_net_area,
        truncated: any_truncated,
    }
}

fn compute_closed_loops_for_entities(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
) -> (Vec<ClosedLoopRow>, f64, f64, bool) {
    let sum = compute_closed_loops_with_gap_tol(scene, layers, bbox_filter, None);
    (sum.rows, sum.total_net_area, sum.total_gross_area, sum.truncated)
}

/// Extract closed loops from an already-built `NormalizedScene`.
pub fn extract_closed_loops_in_scene(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
) -> ClosedLoopsResult {
    let computed;
    let (all_rows, total_net_area, total_gross_area, loops_truncated): (&Vec<ClosedLoopRow>, f64, f64, bool) =
        if layers.is_empty() && bbox.is_none() {
            let cached = scene.closed_loops_all();
            (&cached.0, cached.1, cached.2, cached.3)
        } else {
            computed = compute_closed_loops_for_entities(scene, layers, bbox);
            (&computed.0, computed.1, computed.2, computed.3)
        };

    let norm_bbox = bbox.map(normalize_bbox);
    let cont_eps = norm_bbox
        .map(|nb| ((nb[2] - nb[0]).max(nb[3] - nb[1]) * 0.002).max(1e-2))
        .unwrap_or(0.0);
    let filtered: Vec<&ClosedLoopRow> = all_rows
        .iter()
        .filter(|lp| {
            if lp.area < min_area {
                return false;
            }
            if let Some(nb) = norm_bbox {
                if !bbox_contained_in(lp.bbox, nb, cont_eps) {
                    return false;
                }
            }
            true
        })
        .collect();

    let total = filtered.len();
    let cap = if limit == 0 { total } else { limit.min(total) };
    let mut loops = Vec::with_capacity(cap);
    for row in filtered.into_iter().take(cap) {
        let mut cloned = row.clone();
        if !include_vertices {
            cloned.vertices.clear();
        }
        loops.push(cloned);
    }
    let returned = loops.len();
    let total_net_area_r3 = (total_net_area * 1000.0).round() / 1000.0;
    let total_gross_area_r3 = (total_gross_area * 1000.0).round() / 1000.0;

    let raw_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        scene.units.insunits_code,
        scene
            .entities
            .iter()
            .filter_map(|e| e.text.as_deref()),
    );
    let calibrated_scale = scene.calibrated_scale.clone();
    let (resolved_to_m, scale_source, area_m2_unavailable_reason, emit_unit_warn) =
        crate::resolve_area_m2_calibration(
            None,
            None,
            scene.units.insunits_code,
            scene.units.to_meters,
            raw_unit_mismatch.as_ref(),
            calibrated_scale.as_ref(),
        );
    let total_net_area_m2 =
        resolved_to_m.map(|m| ((total_net_area * m * m) * 1000.0).round() / 1000.0);
    let total_net_area_m2_declared = if emit_unit_warn {
        raw_unit_mismatch
            .as_ref()
            .map(|w| ((total_net_area * w.suggested_area_scale_to_m2) * 1000.0).round() / 1000.0)
    } else {
        None
    };
    let unit_mismatch_warning = if emit_unit_warn {
        raw_unit_mismatch
    } else {
        None
    };
    ClosedLoopsResult {
        ok: true,
        active_layout: scene.active_layout.clone(),
        units: scene.units.clone(),
        total,
        returned,
        truncated: returned < total || scene.truncated || loops_truncated,
        total_net_area: total_net_area_r3,
        total_gross_area: total_gross_area_r3,
        total_net_area_m2,
        total_net_area_m2_declared,
        calibrated_scale,
        scale_source,
        area_m2_unavailable_reason,
        loops,
        unit_mismatch_warning,
    }
}

/// Public API 3 (explicit `auto_rotate`): Extract closed polygon loops (`i_overlay` + noded open segments).
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs_opts(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
) -> Result<ClosedLoopsResult, String> {
    extract_closed_loops_rs_with_unit_scale(
        path,
        layout,
        auto_rotate,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        None,
        None,
    )
}

/// Extract closed loops with explicit `--unit auto|mm|cm|m|in|ft` and `--scale <f64>` overrides.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs_with_unit_scale(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
) -> Result<ClosedLoopsResult, String> {
    let explicit_to_m = crate::parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let scene = load_or_build_scene_with_rotate(path, layout, auto_rotate)?;
    let mut res = extract_closed_loops_in_scene(
        &scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
    );
    let eff_to_m = explicit_to_m.or(res.units.to_meters);
    let area_scale = s_mult * s_mult;
    if (s_mult - 1.0).abs() > 1e-12 || explicit_to_m.is_some() {
        let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
        res.total_net_area = r3(res.total_net_area * area_scale);
        res.total_gross_area = r3(res.total_gross_area * area_scale);
        res.total_net_area_m2 = eff_to_m.map(|m| r3(res.total_net_area * m * m));
        res.scale_source = "explicit_override".to_string();
        res.area_m2_unavailable_reason = if res.total_net_area_m2.is_none() {
            Some("unitless_header_requires_explicit_unit".to_string())
        } else {
            None
        };
        res.unit_mismatch_warning = None;
        for lp in &mut res.loops {
            lp.area = r3(lp.area * area_scale);
            lp.perimeter = r3(lp.perimeter * s_mult);
            lp.area_m2 = eff_to_m.map(|m| r3(lp.area * m * m));
        }
    }
    Ok(res)
}

/// Public API 3: Extract closed polygon loops (`auto_rotate = true`).
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs(
    path: &str,
    layout: &str,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
) -> Result<ClosedLoopsResult, String> {
    extract_closed_loops_rs_opts(
        path,
        layout,
        true,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
    )
}

// ===========================================================================
// 8. Comprehensive Unit Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{
        Arc, AttributeEntity, Circle, Line, LwPolyline, MText, Text,
    };
    use acadrust::objects::{Dictionary, SpatialFilter};
    use acadrust::tables::{BlockRecord, Layer, TextStyle};
    use acadrust::types::{Color, Vector2, Vector3};
    use acadrust::DxfWriter;

    fn add_xclip_to_insert(
        doc: &mut CadDocument,
        ins_handle: Handle,
        pts: Vec<Vector2>,
        inverted: bool,
    ) {
        let sf_h = doc.allocate_handle();
        let mut sf = SpatialFilter::new();
        sf.handle = sf_h;
        sf.boundary_points = pts;
        sf.display_enabled = true;

        let filter_h = doc.allocate_handle();
        let mut filter_dic = Dictionary::new();
        filter_dic.handle = filter_h;
        filter_dic.add_entry("SPATIAL", sf_h);

        let root_h = doc.allocate_handle();
        let mut root_dic = Dictionary::new();
        root_dic.handle = root_h;
        root_dic.owner = ins_handle;
        root_dic.add_entry("ACAD_FILTER", filter_h);

        sf.owner = filter_h;
        filter_dic.owner = root_h;

        if inverted {
            let inv_h = doc.allocate_handle();
            let mut inv_dic = Dictionary::new();
            inv_dic.handle = inv_h;
            inv_dic.owner = sf_h;
            inv_dic.add_entry("ACAD_XREC_ROUNDTRIP", doc.allocate_handle());
            doc.objects.insert(inv_h, ObjectType::Dictionary(inv_dic));
        }

        doc.objects.insert(sf_h, ObjectType::SpatialFilter(sf));
        doc.objects
            .insert(filter_h, ObjectType::Dictionary(filter_dic));
        doc.objects
            .insert(root_h, ObjectType::Dictionary(root_dic));
    }

    #[test]
    fn test_xclip_index_lookup_base_point_and_inverted() {
        let mut doc = CadDocument::new();

        let mut ins = Insert::new("BLK_CLIP", Vector3::new(100.0, 200.0, 0.0));
        ins.set_x_scale(2.0);
        ins.set_y_scale(2.0);
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        add_xclip_to_insert(
            &mut doc,
            ins_h,
            vec![Vector2::new(10.0, 10.0), Vector2::new(20.0, 20.0)],
            false,
        );

        let mut ins_inv = Insert::new("BLK_INV", Vector3::new(0.0, 0.0, 0.0));
        let inv_h = doc.add_entity(EntityType::Insert(ins_inv.clone())).unwrap();
        add_xclip_to_insert(
            &mut doc,
            inv_h,
            vec![
                Vector2::new(0.0, 0.0),
                Vector2::new(10.0, 0.0),
                Vector2::new(10.0, 10.0),
                Vector2::new(0.0, 10.0),
            ],
            true,
        );
        ins_inv.common.handle = inv_h;

        let idx = build_xclip_index(&doc);
        let EntityType::Insert(ins_ref) = doc.get_entity(ins_h).unwrap() else {
            panic!("missing insert");
        };

        // With base_pt = (5.0, 5.0): local (10..20) - (5,5) = (5..15), scaled by 2 + (100,200) => (110..130, 210..230)
        let bb = idx.clip_box_wcs(ins_ref, (5.0, 5.0)).unwrap();
        assert!((bb[0] - 110.0).abs() < 1e-6);
        assert!((bb[1] - 210.0).abs() < 1e-6);
        assert!((bb[2] - 130.0).abs() < 1e-6);
        assert!((bb[3] - 230.0).abs() < 1e-6);
        assert!(idx.point_inside_clip(ins_ref, (5.0, 5.0), 120.0, 220.0));
        assert!(!idx.point_inside_clip(ins_ref, (5.0, 5.0), 105.0, 220.0));

        // Inverted clip: clip_box_wcs is None, inside polygon is rejected, outside is kept
        assert!(idx.clip_box_wcs(&ins_inv, (0.0, 0.0)).is_none());
        assert!(!idx.point_inside_clip(&ins_inv, (0.0, 0.0), 5.0, 5.0));
        assert!(idx.point_inside_clip(&ins_inv, (0.0, 0.0), 15.0, 5.0));
    }

    #[test]
    fn test_layer_table_case_insensitive_zero_inheritance_and_vp_frozen() {
        let mut doc = CadDocument::new();
        let mut wall_ly = Layer::with_color("A-WALL", Color::from_index(1));
        wall_ly.turn_off();
        doc.layers.add(wall_ly).unwrap();

        let mut door_ly = Layer::with_color("A-Door", Color::from_rgb(10, 200, 30));
        let door_h = doc.allocate_handle();
        door_ly.handle = door_h;
        doc.layers.add(door_ly).unwrap();

        let table = build_normalized_layer_table(&doc);
        assert!(!table.is_visible("a-wall", None));
        assert!(!table.is_visible("A-WALL", None));
        assert!(table.is_visible("a-door", None));
        let st = table.get("A-DOOR").unwrap();
        assert_eq!(st.true_color, Some((10, 200, 30)));

        // 0-layer inheritance
        assert_eq!(resolve_effective_layer("0", Some("A-WALL")), "A-WALL");
        assert_eq!(resolve_effective_layer("0", None), "0");
        assert_eq!(resolve_effective_layer("FURN", Some("A-WALL")), "FURN");

        // Case-insensitive VPFROZEN
        let mut vp = Viewport::default();
        vp.frozen_layers.push(door_h);
        let vp_frozen = build_vp_frozen_set(&doc, &vp);
        assert!(vp_frozen.contains("a-door"));
        assert!(!table.is_visible("A-Door", Some(&vp_frozen)));
    }

    #[test]
    fn test_mirrored_lwpolyline_bulge_arc_and_text_angle_no_double_negation() {
        // 1. Direct bulge flip check
        assert!((effective_bulge(0.5, false) - 0.5).abs() < 1e-12);
        assert!((effective_bulge(0.5, true) + 0.5).abs() < 1e-12);

        // 2. Build a document with mirrored LwPolyline (normal.z = -1, bulge = 0.5)
        //    and mirrored Arc (normal.z = -1, 0..PI/2), plus rotated+mirrored INSERT with Text.
        let mut doc = CadDocument::new();

        let mut lp = LwPolyline::new();
        lp.normal = Vector3::new(0.0, 0.0, -1.0);
        lp.add_point_with_bulge(Vector2::new(0.0, 0.0), 0.5);
        lp.add_point(Vector2::new(10.0, 0.0));
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();

        let mut arc = Arc::from_center_radius_angles(
            Vector3::new(10.0, 0.0, 0.0),
            5.0,
            0.0,
            std::f64::consts::FRAC_PI_2,
        );
        arc.normal = Vector3::new(0.0, 0.0, -1.0);
        doc.add_entity(EntityType::Arc(arc)).unwrap();

        let mut br = BlockRecord::new("TXT_BLK");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        doc.block_records.add(br).unwrap();
        let mut blk_txt = Text::default();
        blk_txt.common.owner_handle = br_h;
        blk_txt.value = "HELLO".to_string();
        blk_txt.insertion_point = Vector3::new(0.0, 0.0, 0.0);
        blk_txt.rotation = 30.0_f64.to_radians();
        doc.add_entity(EntityType::Text(blk_txt)).unwrap();

        let mut ins = Insert::new("TXT_BLK", Vector3::new(0.0, 0.0, 0.0));
        ins.set_x_scale(-1.0);
        ins.rotation = 45.0_f64.to_radians();
        doc.add_entity(EntityType::Insert(ins)).unwrap();

        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();

        // LwPolyline: (0,0) -> (-10,0), bulge > 0 in OCS bows toward -Y, so in WCS min_y < -1.0 and x in [-10, 0]
        let lw_ent = scene
            .entities
            .iter()
            .find(|e| e.etype == "LWPOLYLINE")
            .unwrap();
        assert!(lw_ent.bbox[0] >= -10.01 && lw_ent.bbox[2] <= 0.01);
        assert!(
            lw_ent.bbox[1] < -1.0,
            "expected negative Y bulge after mirror, got bbox {:?}",
            lw_ent.bbox
        );

        // Arc: center (10, 0) in OCS -> (-10, 0) in WCS; radius 5, 0..PI/2 in OCS -> x in [-15, -10], y in [0, 5]
        let arc_ent = scene.entities.iter().find(|e| e.etype == "ARC").unwrap();
        assert!((arc_ent.bbox[0] - (-15.0)).abs() < 0.05, "{:?}", arc_ent.bbox);
        assert!((arc_ent.bbox[2] - (-10.0)).abs() < 0.05, "{:?}", arc_ent.bbox);
        assert!((arc_ent.bbox[1] - 0.0).abs() < 0.05, "{:?}", arc_ent.bbox);
        assert!((arc_ent.bbox[3] - 5.0).abs() < 0.05, "{:?}", arc_ent.bbox);

        // Mirrored + rotated Text angle: local 30° reflected across Y -> 150°, then +45° -> -165° (195°)
        let txt_ent = scene.entities.iter().find(|e| e.etype == "TEXT").unwrap();
        let expected_deg = 195.0_f64;
        let diff = (txt_ent.rotation_deg - expected_deg)
            .rem_euclid(360.0)
            .min((expected_deg - txt_ent.rotation_deg).rem_euclid(360.0));
        assert!(
            diff < 1e-4,
            "expected ~195 deg, got {}",
            txt_ent.rotation_deg
        );
    }

    #[test]
    fn test_minsert_3x4_instances_and_attribs() {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("CHAIR");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        doc.block_records.add(br).unwrap();

        let mut ln = Line::default();
        ln.common.owner_handle = br_h;
        ln.start = Vector3::new(0.0, 0.0, 0.0);
        ln.end = Vector3::new(1.0, 1.0, 0.0);
        doc.add_entity(EntityType::Line(ln)).unwrap();

        let mut ins = Insert::new("CHAIR", Vector3::new(10.0, 20.0, 0.0));
        ins.row_count = 3;
        ins.column_count = 4;
        ins.row_spacing = 5.0;
        ins.column_spacing = 10.0;
        let mut att = AttributeEntity::default();
        att.tag = "CODE".to_string();
        att.value = "C-01".to_string();
        ins.attributes.push(att);
        doc.add_entity(EntityType::Insert(ins)).unwrap();

        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        assert_eq!(scene.block_instances.len(), 12);
        assert!(!scene.truncated);

        let r2c3 = scene
            .block_instances
            .iter()
            .find(|b| b.minsert_row == 2 && b.minsert_col == 3)
            .unwrap();
        assert!((r2c3.x - 40.0).abs() < 1e-6);
        assert!((r2c3.y - 30.0).abs() < 1e-6);
        assert_eq!(r2c3.attribs.get("CODE").map(String::as_str), Some("C-01"));
    }

    #[test]
    fn test_substitute_dim_measurement() {
        assert_eq!(substitute_dim_measurement("L=<>mm", 1250.0), "L=1250mm");
        assert_eq!(substitute_dim_measurement("Ø<>", 25.4), "Ø25.4");
        assert_eq!(
            substitute_dim_measurement("<> (TYP)", 300.0),
            "300 (TYP)"
        );
        assert_eq!(
            substitute_dim_measurement("<> x <>", 50.0),
            "50 x 50"
        );
        assert_eq!(substitute_dim_measurement("", 420.0), "420");
    }

    #[test]
    fn test_decode_cad_text_for_font_rebar_vs_latin() {
        let rebar_raw = "\u{0082}12@200 \u{0084}25";
        assert_eq!(
            decode_cad_text_for_font(rebar_raw, "tssdeng.shx"),
            "Φ(Ⅰ)12@200 Φ(Ⅲ)25"
        );
        assert_eq!(
            decode_cad_text_for_font(rebar_raw, "C:\\Fonts\\SJQY.SHX"),
            "Φ(Ⅰ)12@200 Φ(Ⅲ)25"
        );
        // Must NOT corrupt raw bytes on standard Latin / TTF fonts
        assert_eq!(decode_cad_text_for_font(rebar_raw, "arial.ttf"), rebar_raw);
        assert_eq!(decode_cad_text_for_font(rebar_raw, "romans.shx"), rebar_raw);
        assert_eq!(decode_cad_text_for_font("%%c25%%p0.1", "arial.ttf"), "Ø25±0.1");
    }

    #[test]
    fn test_drawing_units_and_missing_shx_telemetry() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // Millimeters
        let units = resolve_drawing_units(&doc);
        assert_eq!(units.insunits_code, 4);
        assert_eq!(units.to_meters, Some(0.001));
        assert_eq!(units.to_mm, Some(1.0));

        let unitless = drawing_units_from_code(0);
        assert_eq!(unitless.to_meters, None);

        let dir = std::env::temp_dir().join(format!("cadpeek_shx_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("present.shx"), b"stub").unwrap();

        let mut st = TextStyle::new("HZ");
        st.font_file = "present.shx".to_string();
        st.big_font_file = "missing_big.shx".to_string();
        doc.text_styles.add(st).unwrap();

        let mut st2 = TextStyle::new("REBAR");
        st2.font_file = "C:\\CAD\\tssdeng.shx".to_string();
        doc.text_styles.add(st2).unwrap();

        let mut st_ttf = TextStyle::new("ARIAL");
        st_ttf.font_file = "arial.ttf".to_string();
        st_ttf.true_type_font = "Arial".to_string();
        doc.text_styles.add(st_ttf).unwrap();

        let missing = collect_missing_shx_fonts(&doc, std::slice::from_ref(&dir));
        assert!(missing.contains(&"missing_big.shx".to_string()));
        assert!(missing.contains(&"tssdeng.shx".to_string()));
        assert!(!missing.contains(&"present.shx".to_string()));
        assert!(!missing.contains(&"arial.ttf".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_extract_closed_loops_nested_and_adjacent_with_contained_texts() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6; // Meters -> area_m2 == area

        // 1. L-shaped room (concave! AABB is [0..20, 0..20], notch is [10..20, 10..20])
        let mut l_room = LwPolyline::new();
        l_room.common.layer = "ROOM".to_string();
        l_room.is_closed = true;
        for (x, y) in [
            (0.0, 0.0),
            (20.0, 0.0),
            (20.0, 10.0),
            (10.0, 10.0),
            (10.0, 20.0),
            (0.0, 20.0),
        ] {
            l_room.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(l_room)).unwrap();

        // 2. Adjacent room sitting inside the L-room's concave notch [10..20, 10..20], drawn as open Lines
        for ((x0, y0), (x1, y1)) in [
            ((10.0, 10.0), (20.0, 10.0)),
            ((20.0, 10.0), (20.0, 20.0)),
            ((20.0, 20.0), (10.0, 20.0)),
            ((10.0, 20.0), (10.0, 10.0)),
        ] {
            let mut ln = Line::default();
            ln.common.layer = "ROOM".to_string();
            ln.start = Vector3::new(x0, y0, 0.0);
            ln.end = Vector3::new(x1, y1, 0.0);
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }

        // 3. Nested inner room [2..6, 2..6] inside the L-room
        let mut inner = LwPolyline::new();
        inner.common.layer = "ROOM".to_string();
        inner.is_closed = true;
        for (x, y) in [(2.0, 2.0), (6.0, 2.0), (6.0, 6.0), (2.0, 6.0)] {
            inner.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(inner)).unwrap();

        // Place labels
        let mut t_l = Text::default();
        t_l.value = "LivingRoom".to_string();
        t_l.insertion_point = Vector3::new(15.0, 5.0, 0.0);
        doc.add_entity(EntityType::Text(t_l)).unwrap();

        let mut t_notch = MText::default();
        t_notch.value = "StudyNotch".to_string();
        t_notch.insertion_point = Vector3::new(15.0, 15.0, 0.0);
        doc.add_entity(EntityType::MText(Box::new(t_notch))).unwrap();

        let mut t_inner = Text::default();
        t_inner.value = "Closet".to_string();
        t_inner.insertion_point = Vector3::new(4.0, 4.0, 0.0);
        doc.add_entity(EntityType::Text(t_inner)).unwrap();

        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        let res = extract_closed_loops_in_scene(&scene, &[], None, 1.0, true, 50);

        assert_eq!(res.total, 3, "expected L-room (300), notch (100), inner (16)");
        let l_loop = &res.loops[0];
        let notch_loop = &res.loops[1];
        let inner_loop = &res.loops[2];

        assert!((l_loop.area - 300.0).abs() < 1e-4);
        assert_eq!(l_loop.area_m2.map(|v| (v - 300.0).abs() < 1e-4), Some(true));
        // Point-in-polygon MUST NOT assign StudyNotch (in concave notch!) to L-room!
        assert!(l_loop.contained_texts.contains(&"LivingRoom".to_string()));
        assert!(!l_loop.contained_texts.contains(&"StudyNotch".to_string()));

        assert!((notch_loop.area - 100.0).abs() < 1e-4);
        assert_eq!(notch_loop.contained_texts, vec!["StudyNotch".to_string()]);

        assert!((inner_loop.area - 16.0).abs() < 1e-4);
        assert_eq!(inner_loop.contained_texts, vec!["Closet".to_string()]);
    }

    #[test]
    fn test_public_apis_on_dxf_and_scene_cache() {
        let dir = std::env::temp_dir().join(format!("cadpeek_scene_ir_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dxf_path = dir.join("sample.dxf");

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let mut c = Circle::default();
        c.common.layer = "AXIS".to_string();
        c.center = Vector3::new(50.0, 50.0, 0.0);
        c.radius = 10.0;
        doc.add_entity(EntityType::Circle(c)).unwrap();

        let mut ln = Line::default();
        ln.common.layer = "WALL".to_string();
        ln.start = Vector3::new(0.0, 0.0, 0.0);
        ln.end = Vector3::new(100.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(ln)).unwrap();

        DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
        let p_str = dxf_path.to_str().unwrap();

        clear_scene_cache();
        let q1 = query_scene_entities_rs(
            p_str,
            "Model",
            Some([45.0, 45.0, 55.0, 55.0]),
            &["axis".to_string()],
            &[],
            None,
            false,
            10,
        )
        .unwrap();
        assert_eq!(q1.total, 1);
        assert_eq!(q1.returned, 1);
        assert!(!q1.truncated);
        assert!(q1.entities[0].points.is_empty());

        let q_lim = query_scene_entities_rs(p_str, "Model", None, &[], &[], None, true, 1).unwrap();
        assert_eq!(q_lim.total, 2);
        assert_eq!(q_lim.returned, 1);
        assert!(q_lim.truncated);

        let blks = list_block_instances_rs(p_str, "Model", None, None, None, 10).unwrap();
        assert_eq!(blks.total, 0);

        let loops = extract_closed_loops_rs(p_str, "Model", &[], None, 1.0, false, 10).unwrap();
        assert_eq!(loops.total, 1);
        assert!(loops.loops[0].vertices.is_empty());
        assert!(loops.loops[0].area_m2.is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_xclip_child_pruning_cycle_guard_minsert_cap_and_lru_cache() {
        // 1. XClip prunes child entities outside clip boundary during scene normalization
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("CLIPPED_BLK");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        doc.block_records.add(br).unwrap();

        let mut ln_in = Line::default();
        ln_in.common.owner_handle = br_h;
        ln_in.start = Vector3::new(2.0, 2.0, 0.0);
        ln_in.end = Vector3::new(8.0, 8.0, 0.0);
        doc.add_entity(EntityType::Line(ln_in)).unwrap();

        let mut ln_out = Line::default();
        ln_out.common.owner_handle = br_h;
        ln_out.start = Vector3::new(50.0, 50.0, 0.0);
        ln_out.end = Vector3::new(60.0, 60.0, 0.0);
        doc.add_entity(EntityType::Line(ln_out)).unwrap();

        let ins = Insert::new("CLIPPED_BLK", Vector3::new(0.0, 0.0, 0.0));
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        add_xclip_to_insert(
            &mut doc,
            ins_h,
            vec![Vector2::new(0.0, 0.0), Vector2::new(10.0, 10.0)],
            false,
        );

        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        assert_eq!(scene.entities.len(), 1, "outside line must be clipped out");

        // 2. Cycle guard & MINSERT > 200 cap set truncated = true
        let mut cyc_doc = CadDocument::new();
        let mut cyc_br = BlockRecord::new("SELF_REF");
        let cyc_h = cyc_doc.allocate_handle();
        cyc_br.handle = cyc_h;
        cyc_doc.block_records.add(cyc_br).unwrap();
        let mut self_ins = Insert::new("SELF_REF", Vector3::new(0.0, 0.0, 0.0));
        self_ins.common.owner_handle = cyc_h;
        cyc_doc.add_entity(EntityType::Insert(self_ins)).unwrap();
        cyc_doc
            .add_entity(EntityType::Insert(Insert::new(
                "SELF_REF",
                Vector3::new(0.0, 0.0, 0.0),
            )))
            .unwrap();
        let cyc_scene = build_normalized_scene(&cyc_doc, "Model", &[]).unwrap();
        assert!(cyc_scene.truncated);

        let mut big_doc = CadDocument::new();
        let mut b_br = BlockRecord::new("DOT");
        let b_h = big_doc.allocate_handle();
        b_br.handle = b_h;
        big_doc.block_records.add(b_br).unwrap();
        let mut big_ins = Insert::new("DOT", Vector3::new(0.0, 0.0, 0.0));
        big_ins.row_count = 205;
        big_ins.column_count = 1;
        big_doc.add_entity(EntityType::Insert(big_ins)).unwrap();
        let big_scene = build_normalized_scene(&big_doc, "Model", &[]).unwrap();
        assert_eq!(big_scene.block_instances.len(), MAX_MINSERT_DIM as usize);
        assert!(big_scene.truncated);

        // 3. 8-slot LRU cache hit + eviction
        clear_scene_cache();
        let dir = std::env::temp_dir().join(format!("cadpeek_lru_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for i in 0..10 {
            let p = dir.join(format!("d{i}.dxf"));
            let mut d = CadDocument::new();
            let mut ln = Line::default();
            ln.start = Vector3::new(0.0, 0.0, 0.0);
            ln.end = Vector3::new((i + 1) as f64, 0.0, 0.0);
            d.add_entity(EntityType::Line(ln)).unwrap();
            DxfWriter::new(&d).write_to_file(&p).unwrap();
            paths.push(p);
        }
        for p in &paths[0..8] {
            let _ = load_or_build_scene(p.to_str().unwrap(), "Model").unwrap();
        }
        // Touch paths[0] so it becomes MRU, then insert 2 more -> paths[1] evicted, paths[0] kept
        let s0_a = load_or_build_scene(paths[0].to_str().unwrap(), "Model").unwrap();
        let _ = load_or_build_scene(paths[8].to_str().unwrap(), "Model").unwrap();
        let _ = load_or_build_scene(paths[9].to_str().unwrap(), "Model").unwrap();
        let s0_b = load_or_build_scene(paths[0].to_str().unwrap(), "Model").unwrap();
        assert!(std::sync::Arc::ptr_eq(&s0_a, &s0_b), "MRU slot should remain cached");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_scene_cache_byte_budget_lru_eviction() {
        let make_slot = |name: &str, est_bytes: usize| -> CachedSceneSlot {
            let scene = build_normalized_scene(&CadDocument::new(), "Model", &[]).unwrap();
            CachedSceneSlot {
                path: name.to_string(),
                layout: "Model".to_string(),
                auto_rotate: true,
                xref_policy_tag: String::new(),
                size: 100,
                mtime_ns: 1,
                fingerprint: 1,
                est_bytes,
                scene: std::sync::Arc::new(scene),
            }
        };

        let budget = 100;
        let mut cache = SceneLruCache::new();
        assert!(cache.insert_with_budget(make_slot("a", 45), budget).is_empty());
        assert!(cache.insert_with_budget(make_slot("b", 45), budget).is_empty());
        assert_eq!(cache.slots.len(), 2);
        assert_eq!(cache.total_bytes(), 90);

        // Inserting 45 bytes exceeds 100-byte budget -> evicts LRU ("a")
        let evicted = cache.insert_with_budget(make_slot("c", 45), budget);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].path, "a");
        assert_eq!(cache.slots.len(), 2);
        assert_eq!(cache.total_bytes(), 90);

        // Mega scene exceeding budget evicts all existing slots but keeps 1 active entry
        let evicted_mega = cache.insert_with_budget(make_slot("mega", 180), budget);
        assert_eq!(evicted_mega.len(), 2);
        assert_eq!(cache.slots.len(), 1);
        assert_eq!(cache.slots[0].path, "mega");

        // Budget == 0 disables caching and drains existing entries
        let evicted_zero = cache.insert_with_budget(make_slot("z", 10), 0);
        assert_eq!(evicted_zero.len(), 1);
        assert_eq!(evicted_zero[0].path, "mega");
        assert!(cache.slots.is_empty());
    }

    #[test]
    fn test_cgcs2000_mega_coordinate_area_and_centroid_precision() {
        let ox = 22_500_123.456;
        let oy = 3_512_789.123;
        let rect = vec![
            [ox, oy],
            [ox + 10.0, oy],
            [ox + 10.0, oy + 10.0],
            [ox, oy + 10.0],
        ];
        let area = contour_signed_area(&rect).abs();
        assert!(
            (area - 100.0).abs() < 1e-6,
            "expected 100.0 at CGCS2000 mega coords, got {area}"
        );
        let centroid = polygon_centroid(&rect);
        assert!(
            (centroid[0] - (ox + 5.0)).abs() < 1e-6 && (centroid[1] - (oy + 5.0)).abs() < 1e-6,
            "unexpected centroid {centroid:?}"
        );
        let (overlay_area, count) = net_area_via_overlay(&[rect]);
        assert_eq!(count, 1);
        assert!(
            (overlay_area - 100.0).abs() < 1e-4,
            "expected FloatOverlay net area ~100.0 at CGCS2000 mega coords, got {overlay_area}"
        );
    }

    #[test]
    fn test_scene_mline_length_and_slanted_single_char_stitching() {
        use acadrust::entities::MLine;
        let mut doc = CadDocument::new();

        // MLINE along (0,0) -> (100,0) -> (100,50)
        let mut ml = MLine::from_points(&[
            acadrust::Vector3::new(0.0, 0.0, 0.0),
            acadrust::Vector3::new(100.0, 0.0, 0.0),
            acadrust::Vector3::new(100.0, 50.0, 0.0),
        ]);
        ml.scale_factor = 10.0;
        doc.add_entity(EntityType::MLine(ml)).unwrap();

        // Slanted single-char MTEXT tokens like '784.000' with h=3.46
        let coords = [
            ("7", 10.0, 10.0),
            ("8", 13.0, 10.0),
            ("4", 15.2, 12.0),
            (".", 17.5, 13.5),
            ("0", 19.8, 15.0),
            ("0", 22.1, 16.5),
            ("0", 24.4, 18.0),
        ];
        for (ch, x, y) in coords {
            let mut mt = MText::with_value(ch.to_string(), acadrust::Vector3::new(x, y, 0.0));
            mt.height = 3.46;
            doc.add_entity(EntityType::MText(Box::new(mt))).unwrap();
        }

        let scene = build_normalized_scene_with_opts(&doc, None, "auto", false, &[]).unwrap();
        let ml_len: f64 = scene
            .entities
            .iter()
            .filter(|e| e.etype == "MLINE")
            .map(|e| e.length)
            .sum();
        assert!(ml_len > 200.0, "expected positive exploded MLINE length, got {ml_len}");
        assert!(
            scene.entities.iter().any(|e| {
                e.etype == "STITCHED_TOKEN" && e.text.as_deref() == Some("784.000") && e.height > 3.0
            }),
            "expected slanted single-char MTEXT to stitch into 784.000 in SceneIR"
        );
    }
}
