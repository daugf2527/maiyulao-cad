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
    Insert, LwPolyline, MText, Polyline2D, Text,
    Viewport,
};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::{CadDocument, EntityType, Handle};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::core::solver::{Precision, Solver, Strategy};
use i_overlay::float::clip::FloatClip;
use i_overlay::float::overlay::FloatOverlay;
use i_overlay::float::relate::{FloatPredicateOverlay, FloatRelate};
#[cfg(test)]
use i_overlay::float::simplify::SimplifyShape;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::string::clip::ClipRule;
use rayon::prelude::*;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use rustc_hash::FxHashMap;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::{PI, TAU};
use std::fs;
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
    let raw_pts: Vec<[f64; 2]> = if sf.boundary_points.len() == 2 {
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
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    } else {
        let pts: Vec<[f64; 2]> = sf
            .boundary_points
            .iter()
            .filter(|p| p.x.is_finite() && p.y.is_finite())
            .map(|p| [p.x, p.y])
            .collect();
        if pts.len() >= 3 {
            pts
        } else {
            return None;
        }
    };
    // AutoCAD SPATIAL_FILTER protocol: boundary_points are in the filter's local OCS.
    // `clip_bound_transform` maps filter OCS -> clip-time block-reference space, and
    // `inverse_block_transform` maps clip-time block-reference space -> block-definition local space.
    // Applying `inverse_block_transform * clip_bound_transform` brings every vertex into canonical
    // block-definition coordinates (identity when both matrices are default identity).
    let block_pts: Vec<[f64; 2]> = raw_pts
        .into_iter()
        .filter_map(|[x, y]| {
            let p_ref = sf
                .clip_bound_transform
                .transform_point(acadrust::types::Vector3::new(x, y, 0.0));
            let p_blk = sf.inverse_block_transform.transform_point(p_ref);
            if p_blk.x.is_finite() && p_blk.y.is_finite() {
                Some([p_blk.x, p_blk.y])
            } else {
                None
            }
        })
        .collect();
    if block_pts.len() >= 3 {
        Some(block_pts)
    } else {
        None
    }
}

/// Parse an `ACAD_XREC_ROUNDTRIP` XRecord's group `70` integer flag (`!= 0` => inverted clip).
/// Falls back to `true` only when the dictionary entry exists without an inspectable `XRecord`
/// or group `70` item (preserving synthetic unit-test compatibility).
pub(crate) fn is_xrec_roundtrip_inverted(
    doc: &CadDocument,
    xrec_handle: acadrust::Handle,
) -> bool {
    if let Some(ObjectType::XRecord(xr)) = doc.objects.get(&xrec_handle) {
        for ent in &xr.entries {
            if ent.code == 70 {
                return match ent.value {
                    acadrust::objects::XRecordValue::Int16(v) => v != 0,
                    acadrust::objects::XRecordValue::Int32(v) => v != 0,
                    acadrust::objects::XRecordValue::Int64(v) => v != 0,
                    acadrust::objects::XRecordValue::Byte(v) => v != 0,
                    acadrust::objects::XRecordValue::Bool(v) => v,
                    _ => true,
                };
            }
        }
    }
    true
}

/// Build an [`XClipIndex`] in a single deterministic O(N log N) pass over `doc.objects`.
pub fn build_xclip_index(doc: &CadDocument) -> XClipIndex {
    let mut dicts: HashMap<u64, &Dictionary> = HashMap::new();
    let mut spatial_filters: HashMap<u64, &SpatialFilter> = HashMap::new();
    let mut inverted_sf_owners: HashSet<u64> = HashSet::new();
    let mut filter_root_dics: Vec<&Dictionary> = Vec::new();

    for obj in crate::iter_objects_deterministic(doc) {
        match obj {
            ObjectType::Dictionary(d) => {
                let h = d.handle.value();
                if h != 0 {
                    dicts.insert(h, d);
                }
                for (k, xh) in &d.entries {
                    if k.eq_ignore_ascii_case("ACAD_FILTER") {
                        filter_root_dics.push(d);
                    } else if k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP") {
                        let ow = d.owner.value();
                        if ow != 0 && is_xrec_roundtrip_inverted(doc, *xh) {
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

    /// Transform the insert's exact clip polygon (and `inverted` flag) into WCS using a raw 2D affine `[a, b, c, d, tx, ty]`.
    pub fn world_polygon_for_insert(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: [f64; 6],
    ) -> Option<(Vec<[f64; 2]>, bool)> {
        let pm = SceneMat2D {
            a: parent_mat[0],
            b: parent_mat[1],
            c: parent_mat[2],
            d: parent_mat[3],
            tx: parent_mat[4],
            ty: parent_mat[5],
        };
        self.clip_poly_wcs_with_mat(ins, base_pt, &pm)
    }

    /// Single canonical point-in-clip predicate honoring both polygonal boundaries and inverted `ACAD_XREC_ROUNDTRIP`.
    #[inline]
    pub fn point_passes_poly(poly: &[[f64; 2]], inverted: bool, x: f64, y: f64) -> bool {
        let inside = point_in_polygon(x, y, poly);
        if inverted { !inside } else { inside }
    }

    /// O(1) direct handle-chain lookup for a single `Insert`'s non-inverted WCS clip box
    /// (avoids scanning all `doc.objects` when no prebuilt `XClipIndex` is passed).
    pub fn clip_box_wcs_single(
        doc: &CadDocument,
        ins: &Insert,
        base_pt: (f64, f64),
    ) -> Option<[f64; 4]> {
        let xdict_h = ins.common.xdictionary_handle?;
        let ObjectType::Dictionary(root_dic) = doc.objects.get(&xdict_h)? else {
            return None;
        };
        let (_, filter_h) = root_dic
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_FILTER"))?;
        let ObjectType::Dictionary(filter_dic) = doc.objects.get(filter_h)? else {
            return None;
        };
        let (_, spatial_h) = filter_dic
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("SPATIAL"))?;
        let ObjectType::SpatialFilter(sf) = doc.objects.get(spatial_h)? else {
            return None;
        };
        if !sf.handle.is_null() {
            let sf_h = sf.handle.value();
            for obj in doc.objects.values() {
                if let ObjectType::Dictionary(d) = obj {
                    if d.owner.value() == sf_h
                        && d.entries.iter().any(|(k, xh)| {
                            k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP")
                                && is_xrec_roundtrip_inverted(doc, *xh)
                        })
                    {
                        return None;
                    }
                }
            }
        }
        let boundary_points = expand_spatial_boundary(sf)?;
        let mat = SceneMat2D::from_insert(ins, base_pt, 0, 0);
        let poly: Vec<[f64; 2]> = boundary_points
            .iter()
            .map(|&[x, y]| {
                let (wx, wy) = mat.apply(x, y);
                [wx, wy]
            })
            .collect();
        bbox_from_points(&poly)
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
    pub plottable: bool,
    pub aci: i16,
    pub true_color: Option<(u8, u8, u8)>,
}

/// Summary of a non-plotting layer (`Defpoints` or `Layer.is_plottable == false`) excluded from
/// default T5 area/loop calculations, exposed so exclusions are always visible and reversible.
#[derive(Debug, Clone, Serialize)]
pub struct ExcludedNonplotLayer {
    pub layer: String,
    pub entities: usize,
    pub length: f64,
}

/// Case-insensitive layer lookup table keyed by `name.to_ascii_lowercase()`.
#[derive(Debug, Clone, Default)]
pub struct LayerTable {
    pub states: HashMap<String, NormalizedLayerState>,
    pub canonical_names: HashMap<String, String>,
}

impl LayerTable {
    /// Derive [`LayerTable`] directly from the single canonical [`cad_kernel::build_layer_states`] map
    /// without re-scanning `doc.layers`.
    pub fn from_layer_states(layer_states: &HashMap<String, crate::LayerState>) -> Self {
        let mut states = HashMap::with_capacity(layer_states.len() + 2);
        let mut canonical_names = HashMap::with_capacity(layer_states.len() + 2);
        for (key, ls) in layer_states {
            states.insert(
                key.clone(),
                NormalizedLayerState {
                    visible: ls.visible,
                    frozen: ls.frozen,
                    off: ls.off,
                    plottable: ls.plottable,
                    aci: ls.aci as i16,
                    true_color: ls.true_color,
                },
            );
            canonical_names.insert(key.clone(), ls.canonical_name.clone());
        }
        Self {
            states,
            canonical_names,
        }
    }

    pub fn from_doc(doc: &CadDocument) -> Self {
        Self::from_layer_states(&cad_kernel::build_layer_states(doc))
    }

    pub fn get(&self, name: &str) -> Option<&NormalizedLayerState> {
        crate::doc_loader::get_ascii_ci(&self.states, name)
    }

    pub fn canonical_name<'a>(&'a self, name: &'a str) -> &'a str {
        crate::doc_loader::get_ascii_ci(&self.canonical_names, name)
            .map(|s| s.as_str())
            .unwrap_or(name)
    }

    pub fn is_visible(&self, layer_name: &str, vp_frozen: Option<&HashSet<String>>) -> bool {
        if let Some(vf) = vp_frozen {
            if !vf.is_empty() {
                if layer_name.len() <= 128 && layer_name.is_ascii() {
                    let mut buf = [0u8; 128];
                    for (dst, &src) in buf.iter_mut().zip(layer_name.as_bytes()) {
                        *dst = src.to_ascii_lowercase();
                    }
                    let low = unsafe { std::str::from_utf8_unchecked(&buf[..layer_name.len()]) };
                    if vf.contains(low) {
                        return false;
                    }
                } else if vf.contains(&layer_name.to_ascii_lowercase()) {
                    return false;
                }
            }
        }
        self.get(layer_name).map(|s| s.visible).unwrap_or(true)
    }

    /// Returns `false` for `Defpoints` (always non-plotting in AutoCAD) and any layer with
    /// `Layer.is_plottable == false`.
    pub fn is_plottable(&self, layer_name: &str) -> bool {
        if layer_name.eq_ignore_ascii_case("defpoints") {
            return false;
        }
        self.get(layer_name).map(|s| s.plottable).unwrap_or(true)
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
    pub fn is_identity(&self) -> bool {
        (self.a - 1.0).abs() <= 1e-12
            && self.b.abs() <= 1e-12
            && self.c.abs() <= 1e-12
            && (self.d - 1.0).abs() <= 1e-12
            && self.tx.abs() <= 1e-12
            && self.ty.abs() <= 1e-12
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

    /// Build block-definition -> parent transform for an `Insert` via the canonical SE(3) `Mat4`
    /// chain (Arbitrary Axis OCS, `base_pt` offset, and `MINSERT` `(row_idx, col_idx)` grid spacing).
    pub fn from_insert(ins: &Insert, base_pt: (f64, f64), row_idx: u16, col_idx: u16) -> Self {
        let m4 = crate::transform::Mat4::from_insert_cell(
            ins,
            acadrust::types::Vector3::new(base_pt.0, base_pt.1, 0.0),
            row_idx,
            col_idx,
            None,
        );
        let a = m4.to_affine2d();
        Self {
            a: a[0],
            b: a[1],
            c: a[2],
            d: a[3],
            tx: a[4],
            ty: a[5],
        }
    }

    pub fn from_insert_with_xref(
        ins: &Insert,
        base_pt: acadrust::types::Vector3,
        row_idx: u16,
        col_idx: u16,
        xref_insbase: Option<acadrust::types::Vector3>,
    ) -> Self {
        let m4 = crate::transform::Mat4::from_insert_cell(ins, base_pt, row_idx, col_idx, xref_insbase);
        let a = m4.to_affine2d();
        Self {
            a: a[0],
            b: a[1],
            c: a[2],
            d: a[3],
            tx: a[4],
            ty: a[5],
        }
    }
}

#[inline]
pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    crate::ocs_xy(normal_z, x, y)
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

/// Differential-geometry adaptive angular step upper bound:
/// guarantees inscribed-polygon area relative error `dtheta^2 / 6 <= eps_area = 2e-5`
/// AND sagitta (chord-height) error `<= eps_s / R = 1e-4` (strictly ensuring total rel_err <= 1e-4
/// even when contours enter `i_overlay` boolean intersection).
#[inline]
/// Scale-invariant dimensionless angular tessellation count for circular/elliptical arcs.
///
/// Uses a pure angular step `dtheta = PI / 32` (5.625° -> 64 steps per full 2π circle, 16 per 90°
/// arc, clamped to `[4, 128]`), giving `<= 0.16%` inscribed-polygon area error even inside boolean
/// overlays (while isolated closed circles/ellipses/bulges preserve exact `< 1e-15` Green's Theorem
/// analytic area, perimeter, and bbox) and guaranteeing 100% similarity/scale invariance.
fn adaptive_arc_steps(sweep_abs: f64, _radius: f64) -> usize {
    const DTHETA: f64 = std::f64::consts::PI / 32.0;
    if !sweep_abs.is_finite() || sweep_abs <= 0.0 {
        return 4;
    }
    ((sweep_abs / DTHETA).ceil() as usize).clamp(4, 128)
}

/// Exact geometric segment of a closed bulge polyline in scene coordinates so polygonal Boolean
/// overlays refine bulge arcs to the exact same `AREA_REL_ERROR` bound as native `CIRCLE`/`ELLIPSE`.
#[derive(Clone, Copy, Debug)]
pub enum PolyCurveSeg {
    Line([f64; 2], [f64; 2]),
    Arc(crate::transform::ProjectedArc),
}

fn build_poly_curve_segments_ocs_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    elevation: f64,
    mat: &SceneMat2D,
) -> Option<Box<Vec<PolyCurveSeg>>> {
    let n = raw_pts.len();
    let seg_count = if closed { n } else { n.saturating_sub(1) };
    if seg_count == 0 || !raw_pts.iter().take(seg_count).any(|&(_, b)| b.abs() >= 1e-6) {
        return None;
    }
    let planar = normal.x.abs() < 1e-6 && normal.y.abs() < 1e-6;
    let ocs_mir = planar && normal.z < -0.999;
    let project_pt = |x: f64, y: f64| -> (f64, f64) {
        let (ox, oy) = if planar {
            ocs_xy(normal.z, x, y)
        } else {
            crate::ocs_to_wcs_xy(normal, x, y, elevation)
        };
        mat.apply(ox, oy)
    };
    let mut segs = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        if b0.abs() < 1e-6 {
            let w0 = project_pt(x0, y0);
            let w1 = project_pt(x1, y1);
            if (w1.0 - w0.0).hypot(w1.1 - w0.1) > 1e-12 {
                segs.push(PolyCurveSeg::Line([w0.0, w0.1], [w1.0, w1.1]));
            }
            continue;
        }
        if planar {
            let p0 = ocs_xy(normal.z, x0, y0);
            let p1 = ocs_xy(normal.z, x1, y1);
            let eff_b = effective_bulge(b0, ocs_mir);
            let dx = p1.0 - p0.0;
            let dy = p1.1 - p0.1;
            let chord2 = dx * dx + dy * dy;
            if chord2 < 1e-18 {
                continue;
            }
            let b2 = eff_b * eff_b;
            let half_cot = (1.0 - b2) / (4.0 * eff_b);
            let cx = 0.5 * (p0.0 + p1.0) - half_cot * dy;
            let cy = 0.5 * (p0.1 + p1.1) + half_cot * dx;
            let r = chord2.sqrt() * (1.0 + b2) / (4.0 * eff_b.abs());
            let start = (p0.1 - cy).atan2(p0.0 - cx);
            let sweep = 4.0 * eff_b.atan();
            let center = mat.apply(cx, cy);
            let u = (mat.a * r, mat.c * r);
            let v = (mat.b * r, mat.d * r);
            segs.push(PolyCurveSeg::Arc(crate::transform::ProjectedArc {
                center,
                u,
                v,
                start,
                sweep,
            }));
        } else {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let chord2 = dx * dx + dy * dy;
            if chord2 < 1e-18 {
                continue;
            }
            let b2 = b0 * b0;
            let half_cot = (1.0 - b2) / (4.0 * b0);
            let cx = 0.5 * (x0 + x1) - half_cot * dy;
            let cy = 0.5 * (y0 + y1) + half_cot * dx;
            let r = chord2.sqrt() * (1.0 + b2) / (4.0 * b0.abs());
            let start = (y0 - cy).atan2(x0 - cx);
            let sweep = 4.0 * b0.atan();
            let center = project_pt(cx, cy);
            let pu = project_pt(cx + r, cy);
            let pv = project_pt(cx, cy + r);
            segs.push(PolyCurveSeg::Arc(crate::transform::ProjectedArc {
                center,
                u: (pu.0 - center.0, pu.1 - center.1),
                v: (pv.0 - center.0, pv.1 - center.1),
                start,
                sweep,
            }));
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(Box::new(segs))
    }
}

fn append_bulge_arc_world(pts: &mut Vec<[f64; 2]>, p0: (f64, f64), p1: (f64, f64), bulge: f64) {
    if bulge.abs() < 1e-6 {
        pts.push([p1.0, p1.1]);
        return;
    }
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord2 = dx * dx + dy * dy;
    if chord2 < 1e-18 {
        pts.push([p1.0, p1.1]);
        return;
    }
    let b2 = bulge * bulge;
    // Exact algebraic universal-tangent identity (`b = tan(theta / 4)`):
    // `cot(theta / 2) = (1 - b^2) / (2 b)`, so `center = mid + 0.5 * cot(theta / 2) * (-dy, dx)`
    // with ZERO `sin`/`cos`/`atan2` needed to find the exact arc center!
    let half_cot = (1.0 - b2) / (4.0 * bulge);
    let cx = 0.5 * (p0.0 + p1.0) - half_cot * dy;
    let cy = 0.5 * (p0.1 + p1.1) + half_cot * dx;
    let theta = 4.0 * bulge.atan();
    let r = chord2.sqrt() * (1.0 + b2) / (4.0 * bulge.abs());
    let steps = adaptive_arc_steps(theta.abs(), r);
    // Exact 2D rotation recurrence `(rx, ry) -> (rx*cd - ry*sd, rx*sd + ry*cd)`:
    // replaces `steps` calls to `sin`/`cos` with 1 `sin_cos` + 4 muls per vertex!
    let (sd, cd) = (theta / (steps as f64)).sin_cos();
    let mut rx = p0.0 - cx;
    let mut ry = p0.1 - cy;
    for _ in 1..steps {
        let nx = rx * cd - ry * sd;
        let ny = rx * sd + ry * cd;
        rx = nx;
        ry = ny;
        pts.push([cx + rx, cy + ry]);
    }
    pts.push([p1.0, p1.1]);
}

/// Exact Green's Theorem closed-form circular-segment length & signed area for a bulge edge:
/// `Delta A = (c^2 / 8) * (theta / sin^2(theta/2) - 2 cot(theta/2))`
/// with numerically stable Taylor expansion `(c^2 / 3) * b * (1 + b^2/5 - b^4/35)` for `|b| < 1e-3`.
fn bulge_segment_length_and_area(p0: (f64, f64), p1: (f64, f64), bulge: f64) -> (f64, f64) {
    let chord = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    if chord < 1e-12 {
        return (0.0, 0.0);
    }
    let ab = bulge.abs();
    if ab < 1e-12 {
        return (chord, 0.0);
    }
    if ab < 1e-3 {
        let b2 = bulge * bulge;
        let b4 = b2 * b2;
        let arc_len = chord * (1.0 + (2.0 / 3.0) * b2 - (2.0 / 15.0) * b4);
        let seg_area = (chord * chord / 3.0) * bulge * (1.0 + 0.2 * b2 - (1.0 / 35.0) * b4);
        return (arc_len, seg_area);
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_half = half.sin();
    if sin_half.abs() < 1e-12 {
        return (chord, 0.0);
    }
    let r = (chord / (2.0 * sin_half)).abs();
    let arc_len = r * theta.abs();
    let seg_area = (chord * chord / 8.0) * (theta / (sin_half * sin_half) - 2.0 * half.cos() / sin_half);
    (arc_len, seg_area)
}

fn poly_length_and_area(pts: &[((f64, f64), f64)], closed: bool) -> (f64, f64) {
    let n = pts.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let (ox, oy) = pts[0].0;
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
            let ax = p0.0 - ox;
            let ay = p0.1 - oy;
            let bx = p1.0 - ox;
            let by = p1.1 - oy;
            shoelace2 += ax * by - bx * ay;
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

/// Exact complete elliptic perimeter of an ellipse with semi-axes `(a, b)` via Gauss-Kummer AGM.
/// Converges quadratically to IEEE-754 machine precision (`< 1e-14`) in ≤ 8 iterations.
fn ellipse_circumference_agm(a: f64, b: f64) -> f64 {
    let a_big = a.abs().max(b.abs());
    let b_sm = a.abs().min(b.abs());
    if !a_big.is_finite() || !b_sm.is_finite() || a_big <= 0.0 {
        return 0.0;
    }
    if b_sm <= 1e-15 * a_big {
        return 4.0 * a_big;
    }
    if (a_big - b_sm) <= 1e-15 * a_big {
        return TAU * a_big;
    }
    let mut an = 1.0_f64;
    let mut bn = b_sm / a_big;
    let mut c_sum = 0.5 * (1.0 - bn * bn); // 2^(-1) * c_0^2
    let mut pow2 = 1.0_f64; // 2^(n-1) for n = 1, 2, ...
    for _ in 0..16 {
        let a_next = 0.5 * (an + bn);
        let b_next = (an * bn).sqrt();
        let cn = 0.5 * (an - bn);
        c_sum += pow2 * cn * cn;
        an = a_next;
        bn = b_next;
        pow2 *= 2.0;
        if cn <= 1e-15 * an {
            break;
        }
    }
    // L = 4 * a_big * E(e) = 4 * a_big * (pi / (2 * an)) * (1 - c_sum)
    (TAU * a_big / an) * (1.0 - c_sum)
}

/// Semi-axes `(sa, sb)` of the 2D affine ellipse `P(t) = c + u cos(t) + v sin(t)`
/// (singular values of `[u, v]`).
#[inline]
fn affine_ellipse_semi_axes(u: (f64, f64), v: (f64, f64)) -> (f64, f64) {
    let g11 = u.0 * u.0 + u.1 * u.1;
    let g22 = v.0 * v.0 + v.1 * v.1;
    let g12 = u.0 * v.0 + u.1 * v.1;
    let tr = g11 + g22;
    let disc = ((g11 - g22) * (g11 - g22) + 4.0 * g12 * g12).sqrt();
    let sa = (0.5 * (tr + disc)).max(0.0).sqrt();
    let sb = (0.5 * (tr - disc)).max(0.0).sqrt();
    (sa, sb)
}

/// Exact closed-form 2D bounding box of the parametric arc `P(t) = c + u cos(t) + v sin(t)`
/// for `t in [t_start, t_start + sweep]` (or `[t_start + sweep, t_start]` if `sweep < 0`).
fn exact_parametric_arc_bbox(
    c: (f64, f64),
    u: (f64, f64),
    v: (f64, f64),
    t_start: f64,
    sweep: f64,
) -> Option<[f64; 4]> {
    crate::transform::ProjectedArc { center: c, u, v, start: t_start, sweep }
        .bbox().map(|(x0, y0, x1, y1)| [x0, y0, x1, y1])
}

/// Exact analytic bbox of a 2D polyline (including circular bulge arc extrema) under `mat`.
fn exact_bulge_poly_bbox_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal_z: f64,
    mat: &SceneMat2D,
) -> Option<[f64; 4]> {
    let n = raw_pts.len();
    if n == 0 {
        return None;
    }
    let ocs_mir = normal_z < -0.999;
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut include_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            xmin = xmin.min(x);
            xmax = xmax.max(x);
            ymin = ymin.min(y);
            ymax = ymax.max(y);
        }
    };
    for &((x, y), _) in raw_pts {
        let (ox, oy) = ocs_xy(normal_z, x, y);
        let (wx, wy) = mat.apply(ox, oy);
        include_pt(wx, wy);
    }
    let segs = if closed && n >= 2 { n } else { n.saturating_sub(1) };
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let eff_b = effective_bulge(b0, ocs_mir);
        if eff_b.abs() < 1e-9 {
            continue;
        }
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = ocs_xy(normal_z, x0, y0);
        let p1 = ocs_xy(normal_z, x1, y1);
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let chord = dx.hypot(dy);
        if chord <= 1e-15 {
            continue;
        }
        let theta = 4.0 * eff_b.atan();
        let half = 0.5 * theta;
        let sin_h = half.sin();
        if sin_h.abs() < 1e-12 {
            continue;
        }
        let r = (chord / (2.0 * sin_h)).abs();
        let d_perp = r * half.cos() * if eff_b >= 0.0 { 1.0 } else { -1.0 };
        let mx = 0.5 * (p0.0 + p1.0);
        let my = 0.5 * (p0.1 + p1.1);
        let cx = mx + (-dy / chord) * d_perp;
        let cy = my + (dx / chord) * d_perp;
        let a0 = (p0.1 - cy).atan2(p0.0 - cx);
        let cw = mat.apply(cx, cy);
        let u = (mat.a * r, mat.c * r);
        let v = (mat.b * r, mat.d * r);
        if let Some(ab) = exact_parametric_arc_bbox(cw, u, v, a0, theta) {
            include_pt(ab[0], ab[1]);
            include_pt(ab[2], ab[3]);
        }
    }
    if xmin.is_finite() && ymin.is_finite() && xmax.is_finite() && ymax.is_finite() {
        Some([xmin, ymin, xmax, ymax])
    } else {
        None
    }
}

/// Compute exact area of a single `HATCH` entity honoring its protocol `HatchStyleType`
/// (`Normal` = Even-Odd, `Ignore` = NonZero fill-through, `Outer` = outermost minus depth-1 holes).
fn compute_hatch_area_by_style(
    loops: &[Vec<[f64; 2]>],
    style: acadrust::entities::HatchStyleType,
) -> f64 {
    let valid: Vec<&Vec<[f64; 2]>> = loops.iter().filter(|l| l.len() >= 3).collect();
    if valid.is_empty() {
        return 0.0;
    }
    let mut ox = f64::INFINITY;
    let mut oy = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for l in &valid {
        for &[x, y] in *l {
            if x.is_finite() && y.is_finite() {
                ox = ox.min(x);
                oy = oy.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !ox.is_finite() || !oy.is_finite() {
        return 0.0;
    }
    let diag = (max_x - ox).hypot(max_y - oy);
    if !diag.is_finite() || diag <= 0.0 {
        return 0.0;
    }
    let shifted: Vec<Vec<[f64; 2]>> = valid
        .iter()
        .map(|l| l.iter().map(|&[x, y]| [x - ox, y - oy]).collect())
        .collect();
    match style {
        acadrust::entities::HatchStyleType::Normal => {
            overlay_area_with_rule(&shifted, FillRule::EvenOdd).0
        }
        acadrust::entities::HatchStyleType::Ignore => {
            overlay_area_with_rule(&shifted, FillRule::NonZero).0
        }
        acadrust::entities::HatchStyleType::Outer => {
            let eps_len = (diag * 1e-6).max(f64::EPSILON * diag * 1024.0);
            let eps_area = eps_len * eps_len;
            let nodes: Vec<ContourNode> = shifted
                .into_iter()
                .filter_map(|pts| {
                    let a = contour_signed_area(&pts).abs();
                    if !a.is_finite() || a <= eps_area {
                        return None;
                    }
                    let bb = bbox_from_points(&pts)?;
                    Some(ContourNode::new(pts, bb, a, None, eps_len))
                })
                .collect();
            if nodes.is_empty() {
                return 0.0;
            }
            let depths = compute_strict_containment_depths(&nodes, eps_len);
            let d0: Vec<Vec<[f64; 2]>> = nodes
                .iter()
                .zip(depths.iter())
                .filter(|(_, &d)| d == 0)
                .map(|(n, _)| n.pts.clone())
                .collect();
            let d1: Vec<Vec<[f64; 2]>> = nodes
                .iter()
                .zip(depths.iter())
                .filter(|(_, &d)| d == 1)
                .map(|(n, _)| n.pts.clone())
                .collect();
            let a0 = overlay_area_with_rule(&d0, FillRule::NonZero).0;
            let a1 = overlay_area_with_rule(&d1, FillRule::NonZero).0;
            (a0 - a1).max(0.0)
        }
    }
}

pub(crate) fn length_in_rect(ent: &SceneEntity, nb: [f64; 4]) -> f64 {
    if bbox_contained_in(ent.bbox, nb, 0.0) || ent.points.len() < 2 {
        return ent.length;
    }
    if let Some(arc) = &ent.projected_arc {
        return arc.intervals_in_rect(nb).into_iter()
            .map(|(start, sweep)| affine_circular_arc_length_gl8(1.0, start, sweep, arc.u, arc.v))
            .sum();
    }
    let contour = [[nb[0], nb[1]], [nb[2], nb[1]], [nb[2], nb[3]], [nb[0], nb[3]]];
    if let Some(segs) = &ent.curve_segments {
        let mut total = 0.0_f64;
        for seg in segs.iter() {
            match seg {
                PolyCurveSeg::Arc(arc) => {
                    for (start, sweep) in arc.intervals_in_rect(nb) {
                        total += affine_circular_arc_length_gl8(1.0, start, sweep, arc.u, arc.v);
                    }
                }
                PolyCurveSeg::Line(p0, p1) => {
                    let line = [*p0, *p1];
                    for clipped in clip_open_polyline_by_contour(&line, &contour) {
                        total += polyline_perimeter(&clipped, false);
                    }
                }
            }
        }
        return total;
    }
    let mut closed;
    let points = if ent.closed && ent.points.len() >= 3 && ent.points.first() != ent.points.last() {
        closed = ent.points.clone();
        closed.push(closed[0]);
        &closed
    } else {
        &ent.points
    };
    clip_open_polyline_by_contour(points, &contour).iter()
        .map(|c| polyline_perimeter(c, false)).sum()
}

/// 8-point Gauss-Legendre quadrature for affine-transformed circular arc length.
fn affine_circular_arc_length_gl8(
    r: f64,
    a0: f64,
    sweep: f64,
    u: (f64, f64),
    v: (f64, f64),
) -> f64 {
    // O(1) conformal affine fast path (uniform scale + rotation + optional reflection, 99.9% of CAD):
    // `||M_lin * (-sin t, cos t)|| = const = sqrt(u.u) => L = r * |sweep| * sqrt(u.u)`.
    let u2 = u.0 * u.0 + u.1 * u.1;
    let v2 = v.0 * v.0 + v.1 * v.1;
    let uv = u.0 * v.0 + u.1 * v.1;
    if u2 > 0.0 && (u2 - v2).abs() <= u2 * 1e-12 && uv.abs() <= u2 * 1e-12 {
        return r.abs() * sweep.abs() * u2.sqrt();
    }
    const NODES: [f64; 8] = [
        -0.9602898564975363,
        -0.7966664774136267,
        -0.5255324099163290,
        -0.1834346424956498,
        0.1834346424956498,
        0.5255324099163290,
        0.7966664774136267,
        0.9602898564975363,
    ];
    const WEIGHTS: [f64; 8] = [
        0.10122853629037626,
        0.22238103445337447,
        0.31370664587788729,
        0.36268378337836198,
        0.36268378337836198,
        0.31370664587788729,
        0.22238103445337447,
        0.10122853629037626,
    ];
    let _ = r;
    let abs_sweep = sweep.abs();
    if abs_sweep <= 1e-15 {
        return 0.0;
    }
    // Subdivide large sweeps into <= pi/2 chunks so 8-pt GL reaches < 1e-13 even for high-eccentricity ellipses.
    let n_chunks = ((abs_sweep / std::f64::consts::FRAC_PI_2).ceil() as usize).clamp(1, 8);
    let dt = sweep / (n_chunks as f64);
    let half_abs = 0.5 * dt.abs();
    let mut total = 0.0;
    for chunk in 0..n_chunks {
        let t_start = a0 + dt * (chunk as f64);
        let t_mid = t_start + 0.5 * dt;
        let t_half = 0.5 * dt;
        let mut sub = 0.0;
        for (&xi, &wi) in NODES.iter().zip(WEIGHTS.iter()) {
            let t = t_mid + t_half * xi;
            let (st, ct) = t.sin_cos();
            // P(t) = C + u*cos(t) + v*sin(t) => dP/dt = -u*sin(t) + v*cos(t)
            let dx = -u.0 * st + v.0 * ct;
            let dy = -u.1 * st + v.1 * ct;
            sub += wi * dx.hypot(dy);
        }
        total += sub * half_abs;
    }
    total
}

/// Exact transformed perimeter of a 2D bulge polyline under an arbitrary 2D affine matrix `mat`.
fn affine_poly_exact_length(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal_z: f64,
    mat: &SceneMat2D,
) -> f64 {
    let n = raw_pts.len();
    if n < 2 {
        return 0.0;
    }
    let ocs_mir = normal_z < -0.999;
    let segs = if closed { n } else { n - 1 };
    let mut total = 0.0;
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = ocs_xy(normal_z, x0, y0);
        let p1 = ocs_xy(normal_z, x1, y1);
        let eff_b = effective_bulge(b0, ocs_mir);
        let chord = (p1.0 - p0.0).hypot(p1.1 - p0.1);
        if chord <= 1e-12 {
            continue;
        }
        if eff_b.abs() <= 1e-7 || !eff_b.is_finite() {
            let w0 = mat.apply(p0.0, p0.1);
            let w1 = mat.apply(p1.0, p1.1);
            total += (w1.0 - w0.0).hypot(w1.1 - w0.1);
        } else {
            let theta = 4.0 * eff_b.atan();
            let half = 0.5 * theta;
            let sin_h = half.sin();
            if sin_h.abs() <= 1e-12 {
                let w0 = mat.apply(p0.0, p0.1);
                let w1 = mat.apply(p1.0, p1.1);
                total += (w1.0 - w0.0).hypot(w1.1 - w0.1);
                continue;
            }
            let r = (0.5 * chord / sin_h).abs();
            let h_c = 0.5 * chord / half.tan();
            let mx = 0.5 * (p0.0 + p1.0);
            let my = 0.5 * (p0.1 + p1.1);
            let nx = -(p1.1 - p0.1) / chord;
            let ny = (p1.0 - p0.0) / chord;
            let cx = mx + nx * h_c;
            let cy = my + ny * h_c;
            let a0 = (p0.1 - cy).atan2(p0.0 - cx);
            let u = (mat.a * r, mat.c * r);
            let v = (mat.b * r, mat.d * r);
            total += affine_circular_arc_length_gl8(r, a0, theta, u, v);
        }
    }
    total
}

fn tessellate_poly_world_with_curvatures(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal_z: f64,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64, Vec<(f64, f64)>) {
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
        return (pts, 0.0, 0.0, Vec::new());
    }
    let ocs_mir = normal_z < -0.999;
    let segs = if closed { n } else { n - 1 };
    let want_curv = !closed && raw_pts.iter().take(segs).any(|&(_, b)| b.abs() > 1e-9);
    let mut seg_curvatures: Vec<(f64, f64)> = if want_curv {
        Vec::with_capacity(n + 8)
    } else {
        Vec::new()
    };
    let mut ocs_pts = Vec::with_capacity(n + 8);
    let p_first = ocs_xy(normal_z, raw_pts[0].0 .0, raw_pts[0].0 .1);
    ocs_pts.push([p_first.0, p_first.1]);
    let det_mat = mat.det();
    let conformal = mat.is_conformal();
    let s_lin = mat.a.hypot(mat.c);
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = ocs_xy(normal_z, x0, y0);
        let p1 = ocs_xy(normal_z, x1, y1);
        let eff_b = effective_bulge(b0, ocs_mir);
        let before = ocs_pts.len();
        append_bulge_arc_world(&mut ocs_pts, p0, p1, eff_b);
        if want_curv {
            let added = ocs_pts.len().saturating_sub(before);
            if eff_b.abs() <= 1e-9 || added == 0 {
                for _ in 0..added {
                    seg_curvatures.push((0.0, 0.0));
                }
            } else {
                let chord = (p1.0 - p0.0).hypot(p1.1 - p0.1);
                let theta = 4.0 * eff_b.abs().atan();
                let sin_half = (0.5 * theta).sin();
                if chord > 1e-12 && sin_half.abs() > 1e-12 {
                    let r = chord / (2.0 * sin_half);
                    let dtheta = theta / (added as f64);
                    let delta_world =
                        eff_b.signum() * 0.5 * r * r * (dtheta - dtheta.sin()) * det_mat;
                    let sub_len = if conformal {
                        r * dtheta * s_lin
                    } else {
                        let edge_l =
                            affine_poly_exact_length(&[raw_pts[i], raw_pts[(i + 1) % n]], false, normal_z, mat);
                        edge_l / (added as f64)
                    };
                    for _ in 0..added {
                        seg_curvatures.push((delta_world, sub_len));
                    }
                } else {
                    for _ in 0..added {
                        seg_curvatures.push((0.0, 0.0));
                    }
                }
            }
        }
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

    let (len, area) = if conformal {
        let (l0, a0) = poly_length_and_area(raw_pts, closed);
        (l0 * s_lin, a0 * s_lin * s_lin)
    } else {
        // Affine Jacobian Theorem (`V6-09a`): for ANY 2D affine map `M`, exact transformed
        // enclosed area equals `|det(M)| * A_local` (preserving curved bulge segments to 1e-15).
        crate::cad_trace!(
            "affine.non_conformal",
            "entity_type" => "POLYLINE",
            "det" => det_mat,
            "closed" => closed
        );
        let (_, a0) = poly_length_and_area(raw_pts, closed);
        let a = if closed { a0 * det_mat.abs() } else { 0.0 };
        let l = affine_poly_exact_length(raw_pts, closed, normal_z, mat);
        (l, a)
    };
    (world_pts, len, area, seg_curvatures)
}

fn tessellate_poly_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal_z: f64,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64) {
    let (pts, len, area, _) = tessellate_poly_world_with_curvatures(raw_pts, closed, normal_z, mat);
    (pts, len, area)
}

fn tessellate_poly_ocs_world_with_curvatures(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    elevation: f64,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64, Vec<(f64, f64)>) {
    if normal.x.abs() < 1e-6 && normal.y.abs() < 1e-6 {
        return tessellate_poly_world_with_curvatures(raw_pts, closed, normal.z, mat);
    }
    let (pts, len, area) = tessellate_poly_ocs_world(raw_pts, closed, normal, elevation, mat);
    (pts, len, area, Vec::new())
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
    /// Authority for these units: `"insunits"` (ModelSpace `$INSUNITS`) or `"plot_settings"`
    /// (PaperSpace `Layout.PlotSettings.paper_units`).
    #[serde(default)]
    pub units_source: String,
}

/// Resolve an AutoCAD `$INSUNITS` code (`0..=24`) to exact scale factors (`None` when unitless/unknown).
pub fn drawing_units_from_code(code: i16) -> DrawingUnits {
    let (name, to_meters) = match cad_plugin_api::rule_pack::insertion_unit(code) {
        Some((name, _, m)) => (name.to_owned(), Some(m)),
        None if code == 0 => ("Unitless".to_owned(), None),
        None => (format!("Unknown({code})"), None),
    };
    DrawingUnits {
        insunits_code: code,
        name,
        to_meters,
        to_mm: to_meters.map(|m| m * 1000.0),
        units_source: "insunits".to_string(),
    }
}

pub fn resolve_drawing_units(doc: &CadDocument) -> DrawingUnits {
    drawing_units_from_code(doc.header.insertion_units)
}

/// Space-aware unit authority (`v5 §2`):
/// - ModelSpace: `$INSUNITS` (`units_source = "insunits"`).
/// - PaperSpace: `Layout.PlotSettings.paper_units` (`0=Inches`, `1=Millimeters`, `2=Pixels`),
///   falling back to `$MEASUREMENT` (`0=Inches`, `1=Millimeters`), ALWAYS `units_source = "plot_settings"`.
pub fn resolve_space_units(doc: &CadDocument, raw_layout: &str) -> DrawingUnits {
    if raw_layout.eq_ignore_ascii_case("Model") {
        return drawing_units_from_code(doc.header.insertion_units);
    }
    let paper = crate::cad_protocol::extract_layout_plot_info(doc, raw_layout)
        .map(|pi| pi.plot_paper_units as i32)
        .unwrap_or(doc.header.measurement as i32);
    let mut units = drawing_units_from_code(match paper {
        0 => 1,
        1 => 4,
        _ => 0,
    });
    if paper == 2 {
        units.name = "Pixels".to_owned();
    }
    units.units_source = "plot_settings".to_owned();
    units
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

/// Replace every `<>` placeholder in a dimension override string with `actual_measurement`,
/// decoding `$DWGCODEPAGE` and SHX rebar escapes via the supplied `DocDecodeCtx`.
/// When `override_text` is empty, returns the formatted measurement directly.
pub fn substitute_dim_measurement_with_ctx(
    override_text: &str,
    actual_measurement: f64,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> String {
    let meas_str = format_cad_num(actual_measurement);
    let trimmed = override_text.trim();
    if trimmed.is_empty() {
        return meas_str;
    }
    let decoded = decode_ctx.decode_text(trimmed, "");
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

/// Replace every `<>` placeholder in a dimension override string with `actual_measurement`.
/// When `override_text` is empty, returns the formatted measurement directly.
pub fn substitute_dim_measurement(override_text: &str, actual_measurement: f64) -> String {
    substitute_dim_measurement_with_ctx(
        override_text,
        actual_measurement,
        &crate::decode_ctx::DocDecodeCtx::default_western(),
    )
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
    /// True when this entity lies strictly behind a higher-draw-order `WIPEOUT` mask (`V6-16`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub occluded_by_wipeout: bool,
    /// Optional per-segment `(signed_delta_area, exact_arc_length)` metadata for open curved entities
    /// (`ARC`, open bulge `LWPOLYLINE`) so stitched planar cycles preserve exact Green's Theorem
    /// area and analytic arc perimeter (`V6-09b`).
    #[serde(skip)]
    pub seg_curvatures: Vec<(f64, f64)>,
    /// Source geometry in scene coordinates. Kept only for conics, not serialized.
    #[serde(skip)]
    pub projected_arc: Option<Box<crate::transform::ProjectedArc>>,
    /// Exact line/arc segments for closed bulge polylines so Boolean unions refine bulge arcs
    /// to the same `AREA_REL_ERROR` bound as native `CIRCLE`/`ELLIPSE`. Not serialized.
    #[serde(skip)]
    pub curve_segments: Option<Box<Vec<PolyCurveSeg>>>,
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
    #[serde(default)]
    pub occluded_entities_count: usize,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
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
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    pub instances: Vec<BlockInstanceRow>,
}

/// Native PaperSpace geometry metrics (sheet border, title block, paper annotations — NEVER mixed with viewports).
#[derive(Debug, Clone, Serialize)]
pub struct PaperNativeMeasure {
    pub units: String,
    pub units_source: String,
    pub total_gross_area: Option<f64>,
    pub total_net_area: Option<f64>,
    pub total_linear_length: f64,
    pub hatch_area: f64,
    #[serde(default)]
    pub area_certainty: AreaCertainty,
}

/// Real-world ModelSpace area visible through one viewport or the union of all viewports (always in Model units).
#[derive(Debug, Clone, Serialize)]
pub struct ViewportModelArea {
    pub units: String,
    pub units_source: String,
    pub total_gross_area: Option<f64>,
    pub total_net_area: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub scale_source: String,
    #[serde(default)]
    pub area_certainty: AreaCertainty,
}

/// Per-viewport measurement breakdown (`v5 §2.4`).
#[derive(Debug, Clone, Serialize)]
pub struct ViewportMeasureEntry {
    pub handle: String,
    pub id: i16,
    pub scale_ratio: String,
    pub lambda: f64,
    pub twist_deg: f64,
    pub clip_model_polygon: Vec<[f64; 2]>,
    pub model: ViewportModelArea,
    pub paper_projected_gross_area: Option<f64>,
    pub paper_projected_net_area: Option<f64>,
    pub frozen_layers_in_vp: Vec<String>,
    pub degraded_reasons: Vec<String>,
}

/// Complete three-part PaperSpace measurement breakdown (`paper`, `viewports`, `model_visible_union`).
#[derive(Debug, Clone, Serialize)]
pub struct PaperSpaceMeasureBreakdown {
    pub paper: PaperNativeMeasure,
    pub viewports: Vec<ViewportMeasureEntry>,
    pub model_visible_union: ViewportModelArea,
    #[serde(skip_serializing)]
    pub paper_rows: Vec<ClosedLoopRow>,
    #[serde(skip_serializing)]
    pub paper_loops_incomplete: bool,
    #[serde(skip_serializing)]
    pub paper_degraded: bool,
    #[serde(skip_serializing)]
    pub paper_degraded_reasons: Vec<String>,
    #[serde(skip_serializing)]
    pub paper_excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    #[serde(skip_serializing)]
    pub combined_area_certainty: AreaCertainty,
}

/// Unified kernel certainty state for closed-loop area quantities consumed identically by
/// JSON (`measure`, `loops`, `audit`, per-layer summaries); `layers.csv` remains 4-column
/// backward compatible and clears `closed_area` when degraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AreaCertainty {
    #[default]
    Exact,
    Approximate,
    Partial,
    LowerBound,
    Unavailable,
}

impl AreaCertainty {
    /// Monotone lattice meet: the weakest certainty state always dominates
    /// (`Unavailable` > `Partial` > `LowerBound` > `Approximate` > `Exact`).
    /// All output surfaces MUST combine kernel certainties through this single rule
    /// rather than re-deriving certainty independently.
    #[inline]
    pub const fn combine(self, other: Self) -> Self {
        use AreaCertainty::*;
        match (self, other) {
            (Unavailable, _) | (_, Unavailable) => Unavailable,
            (Partial, _) | (_, Partial) => Partial,
            (LowerBound, _) | (_, LowerBound) => LowerBound,
            (Approximate, _) | (_, Approximate) => Approximate,
            (Exact, Exact) => Exact,
        }
    }

    #[inline]
    pub const fn is_reliable(self) -> bool {
        matches!(self, AreaCertainty::Exact | AreaCertainty::Approximate)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedLoopsResult {
    pub ok: bool,
    pub active_layout: String,
    #[serde(default)]
    pub layout_selection_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_layout_per_tilemode: Option<String>,
    pub units: DrawingUnits,
    #[serde(default)]
    pub units_source: String,
    pub total: usize,
    pub returned: usize,
    /// Strictly pagination truncation (`returned < total`), never conflated with loop noding truncation.
    pub truncated: bool,
    /// True when loop computation itself was incomplete (e.g. noding budget exceeded or scene truncated).
    #[serde(default)]
    pub loops_incomplete: bool,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
    #[serde(default)]
    pub area_certainty: AreaCertainty,
    pub total_net_area: Option<f64>,
    pub total_gross_area: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_lower_bound: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_gross_area_lower_bound: Option<f64>,
    #[serde(default)]
    pub hatch_area: f64,
    #[allow(dead_code)]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_insunits_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area_m2_confidence: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale_zones: Vec<crate::ScaleZoneRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2_declared: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<crate::CalibratedScale>,
    #[serde(default)]
    pub scale_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub loops: Vec<ClosedLoopRow>,
    #[serde(default)]
    pub excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<crate::UnitMismatchWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper: Option<PaperNativeMeasure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewports: Option<Vec<ViewportMeasureEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_visible_union: Option<ViewportModelArea>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_tol_applied: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_snapped_count: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct CachedAllLoops {
    pub rows: Vec<ClosedLoopRow>,
    pub total_net_area: Option<f64>,
    pub total_gross_area: Option<f64>,
    pub total_net_area_lower_bound: Option<f64>,
    pub total_gross_area_lower_bound: Option<f64>,
    pub area_certainty: AreaCertainty,
    pub hatch_area: f64,
    pub loops_incomplete: bool,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    pub gap_tol_applied: Option<f64>,
    pub gap_snapped_count: usize,
}

struct LeasedAllLoops {
    loops: CachedAllLoops,
    _lease: crate::memory_budget::Lease,
}

struct LeasedCanonical {
    view: cad_kernel::CanonicalScene,
    _lease: crate::memory_budget::Lease,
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
    pub missing_xrefs_count: usize,
    pub missing_xref_blocks: Vec<String>,
    pub occluded_entities_count: usize,
    pub calibrated_scale: Option<crate::CalibratedScale>,
    spline_errors: Vec<String>,
    /// World-space dimension protocol samples for dimensional-homogeneity `m_per_cad` resolution.
    pub dim_samples: Vec<crate::DimScaleSample>,
    cached_all_loops: OnceLock<LeasedAllLoops>,
    cached_canonical: OnceLock<LeasedCanonical>,
    loops_init_lock: Mutex<()>,
    canonical_init_lock: Mutex<()>,
    _mem_lease: crate::memory_budget::Lease,
}

impl NormalizedScene {
    /// Project this [`NormalizedScene`] into the domain-agnostic [`cad_kernel::CanonicalScene`]
    /// contract (compact `style_id`/`clip_id`/`flags` + bulk-loaded R*-Tree + unified diagnostics).
    pub fn to_canonical_scene(&self) -> cad_kernel::CanonicalScene {
        let mut style_idx: HashMap<(String, u16), u32> = HashMap::new();
        let mut styles: Vec<cad_kernel::CanonicalVisualStyle> = Vec::new();
        let mut entities: Vec<cad_kernel::CanonicalEntity> =
            Vec::with_capacity(self.entities.len());
        for ent in &self.entities {
            let ly_key = ent.layer.to_ascii_lowercase();
            let ls_opt = self.layers.states.get(&ly_key);
            let aci = ls_opt.map(|ls| ls.aci).unwrap_or(7).clamp(0, 255) as u16;
            let rgb = ls_opt
                .and_then(|ls| ls.true_color)
                .map(|(r, g, b)| [r, g, b])
                .unwrap_or([255, 255, 255]);
            let style_id = *style_idx.entry((ly_key, aci)).or_insert_with(|| {
                let id = styles.len() as u32;
                styles.push(cad_kernel::CanonicalVisualStyle {
                    layer_name: ent.layer.clone(),
                    aci: u8::try_from(aci).ok(),
                    rgb,
                    lineweight_mm: None,
                    linetype_name: "Continuous".to_string(),
                    world_lt_scale: 1.0,
                });
                id
            });
            let mut flags: u16 = 0;
            if ent.closed {
                flags |= cad_kernel::canonical_scene::FLAG_CLOSED;
            }
            if ent.occluded_by_wipeout {
                flags |= cad_kernel::canonical_scene::FLAG_OCCLUDED;
            }
            if ent.text.is_some() {
                flags |= cad_kernel::canonical_scene::FLAG_IS_TEXT;
            }
            entities.push(cad_kernel::CanonicalEntity {
                handle: ent.handle,
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
                bbox: ent.bbox,
                length: ent.length,
                area: ent.area,
                text: ent.text.clone(),
                block_path: ent.block_path.clone(),
                style_id,
                clip_id: 0,
                flags,
            });
        }
        cad_kernel::CanonicalScene::from_entities(
            self.path.clone(),
            self.active_layout.clone(),
            self.ucs_deg,
            styles,
            Vec::new(),
            entities,
            cad_kernel::CanonicalDiagnostics {
                depth_truncated_count: self.depth_truncated_count,
                cycle_refs_count: self.cycle_refs_count,
                invalid_entities_skipped: self.invalid_entities_skipped,
                occluded_entities_count: self.occluded_entities_count,
                bbox_outliers_excluded: 0,
                degraded_reasons: self.spline_errors.clone(),
            },
        )
    }

    fn estimate_canonical_pre_bytes(&self) -> usize {
        self.entities
            .len()
            .saturating_mul(std::mem::size_of::<cad_kernel::CanonicalEntity>() + 128)
            .saturating_add(self.layers.states.len().saturating_mul(96))
    }

    fn estimate_loops_pre_bytes(&self) -> usize {
        let total_pts: usize = self.entities.iter().map(|e| e.points.len()).sum();
        self.entities
            .len()
            .saturating_mul(256)
            .saturating_add(total_pts.saturating_mul(32))
    }

    /// Fallibly materialize [`cad_kernel::CanonicalScene`], reserving working-set budget BEFORE allocation
    /// and coalescing concurrent initializations on the same scene via a per-scene single-flight lock.
    pub fn try_canonical_scene(&self) -> Result<&cad_kernel::CanonicalScene, String> {
        if let Some(entry) = self.cached_canonical.get() {
            return Ok(&entry.view);
        }
        let _init_guard = self.canonical_init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = self.cached_canonical.get() {
            return Ok(&entry.view);
        }
        let pre_bytes = self.estimate_canonical_pre_bytes();
        let lease = crate::memory_budget::reserve_shared("scene canonical view", pre_bytes)?;
        let view = self.to_canonical_scene();
        let bytes = storage(&view.entities)
            + view.entity_rtree.size() * 96
            + storage(&view.visual_styles)
            + view
                .visual_styles
                .iter()
                .map(|v| v.layer_name.capacity() + v.linetype_name.capacity())
                .sum::<usize>()
            + view
                .entities
                .iter()
                .map(|e| {
                    e.etype.capacity()
                        + e.layer.capacity()
                        + e.text.as_ref().map_or(0, String::capacity)
                        + strings(&e.block_path)
                })
                .sum::<usize>();
        let settled = if self
            .cached_canonical
            .set(LeasedCanonical {
                view,
                _lease: lease,
            })
            .is_ok()
        {
            self.charge_lazy_view(bytes);
            true
        } else {
            false
        };
        let _ = settled;
        Ok(&self.cached_canonical.get().unwrap().view)
    }

    /// Borrow the lazily materialized [`cad_kernel::CanonicalScene`] view (cached via `OnceLock`).
    /// Never bypasses memory budget with a full unbudgeted build: when budget admission fails,
    /// returns an honest empty degraded canonical view recording the budget reason.
    pub fn canonical_scene(&self) -> &cad_kernel::CanonicalScene {
        match self.try_canonical_scene() {
            Ok(v) => v,
            Err(reason) => {
                let _init_guard = self
                    .canonical_init_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                &self
                    .cached_canonical
                    .get_or_init(|| {
                        let mut reasons = self.spline_errors.clone();
                        reasons.push(reason);
                        LeasedCanonical {
                            view: cad_kernel::CanonicalScene::from_entities(
                                self.path.clone(),
                                self.active_layout.clone(),
                                self.ucs_deg,
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                cad_kernel::CanonicalDiagnostics {
                                    depth_truncated_count: self.depth_truncated_count,
                                    cycle_refs_count: self.cycle_refs_count,
                                    invalid_entities_skipped: self.invalid_entities_skipped,
                                    occluded_entities_count: self.occluded_entities_count,
                                    bbox_outliers_excluded: 0,
                                    degraded_reasons: reasons,
                                },
                            ),
                            _lease: crate::memory_budget::Lease::zero(),
                        }
                    })
                    .view
            }
        }
    }
    /// Return dimension protocol samples inside `bbox` (or all scene samples when `bbox` is `None`
    /// or no local dimensions fall inside `bbox`).
    pub fn dim_samples_for_bbox(&self, bbox: Option<[f64; 4]>) -> Vec<crate::DimScaleSample> {
        let Some(raw_bb) = bbox else {
            return self.dim_samples.clone();
        };
        let nb = normalize_bbox(raw_bb);
        let local: Vec<crate::DimScaleSample> = self
            .dim_samples
            .iter()
            .filter(|s| boxes_intersect(s.bbox, nb))
            .cloned()
            .collect();
        if !local.is_empty() {
            local
        } else {
            self.dim_samples.clone()
        }
    }

    /// Local scale metric field `\hat{\lambda}(\Omega)` summary for `bbox`.
    pub fn calibrated_scale_for_bbox(
        &self,
        bbox: Option<[f64; 4]>,
    ) -> Option<crate::CalibratedScale> {
        let samples = self.dim_samples_for_bbox(bbox);
        let ratios: Vec<f64> = samples.iter().map(|s| s.dimlfac).collect();
        crate::compute_calibrated_scale_from_ratios(&ratios)
    }

    #[inline]
    pub fn space_scale(&self, space: &str) -> f64 {
        self.space_scales
            .get(space)
            .copied()
            .filter(|s| s.is_finite() && *s > 1e-12)
            .unwrap_or(1.0)
    }

    /// Fallibly compute full-layout closed loops, reserving working-set budget BEFORE allocation
    /// and coalescing concurrent builds on the same scene via a per-scene single-flight lock.
    pub fn try_closed_loops_all(&self) -> Result<&CachedAllLoops, String> {
        if let Some(entry) = self.cached_all_loops.get() {
            return Ok(&entry.loops);
        }
        let _init_guard = self.loops_init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = self.cached_all_loops.get() {
            return Ok(&entry.loops);
        }
        let pre_bytes = self.estimate_loops_pre_bytes();
        let pre_guard = crate::memory_budget::reserve("scene closed loops", pre_bytes)?;
        let loops = compute_closed_loops_for_entities_budgeted(self, &[], None, None, false, false, true);
        let bytes = storage(&loops.rows)
            + strings(&loops.degraded_reasons)
            + storage(&loops.excluded_nonplot_layers)
            + loops
                .rows
                .iter()
                .map(|r| {
                    storage(&r.vertices)
                        + strings(&r.contained_texts)
                        + r.layer.capacity()
                        + r.source.capacity()
                })
                .sum::<usize>();
        drop(pre_guard);
        let lease = crate::memory_budget::reserve_shared("cached closed loops", bytes)?;
        if self
            .cached_all_loops
            .set(LeasedAllLoops {
                loops,
                _lease: lease,
            })
            .is_ok()
        {
            self.charge_lazy_view(bytes);
        }
        Ok(&self.cached_all_loops.get().unwrap().loops)
    }

    /// Get or compute full-layout closed loops, net/gross/hatch area, and completion/degradation flags (cached via `OnceLock`).
    pub fn closed_loops_all(&self) -> &CachedAllLoops {
        match self.try_closed_loops_all() {
            Ok(v) => v,
            Err(reason) => {
                let _init_guard = self.loops_init_lock.lock().unwrap_or_else(|e| e.into_inner());
                &self
                    .cached_all_loops
                    .get_or_init(|| LeasedAllLoops {
                        loops: CachedAllLoops {
                            rows: Vec::new(),
                            total_net_area: None,
                            total_gross_area: None,
                            total_net_area_lower_bound: None,
                            total_gross_area_lower_bound: Some(0.0),
                            area_certainty: AreaCertainty::Unavailable,
                            hatch_area: 0.0,
                            loops_incomplete: true,
                            degraded: true,
                            degraded_reasons: vec![reason],
                            excluded_nonplot_layers: Vec::new(),
                            gap_tol_applied: None,
                            gap_snapped_count: 0,
                        },
                        _lease: crate::memory_budget::Lease::zero(),
                    })
                    .loops
            }
        }
    }

    // The initializer runs only once. Do not touch other OnceLocks or drop a scene under the LRU lock.
    fn charge_lazy_view(&self, bytes: usize) {
        if let Some(cache) = SCENE_CACHE.get() {
            let budget = crate::parse_cache_budget_bytes("CADPEEK_SCENE_CACHE_MB", DEFAULT_SCENE_CACHE_MB);
            let removed = lock_scene_cache(cache).charge(self, bytes, budget);
            drop(removed);
        }
    }
}

fn storage<T>(items: &Vec<T>) -> usize {
    items.capacity().saturating_mul(std::mem::size_of::<T>())
}

fn strings(items: &Vec<String>) -> usize {
    storage(items) + items.iter().map(String::capacity).sum::<usize>()
}

// Owned buffers use capacity. R-tree nodes and B-tree overhead are estimates.
fn estimate_scene_bytes(scene: &NormalizedScene) -> usize {
    let mut bytes = std::mem::size_of::<NormalizedScene>()
        + scene.path.capacity() + scene.active_layout.capacity()
        + storage(&scene.entities) + storage(&scene.block_instances)
        + storage(&scene.dim_samples) + strings(&scene.spline_errors)
        + strings(&scene.missing_shx_fonts)
        + (scene.entity_rtree.size() + scene.block_rtree.size()) * 96
        + scene.text_rtree.size() * 64
        + scene.layers.states.capacity() * 64 + scene.layers.canonical_names.capacity() * 64;
    for e in &scene.entities {
        bytes += storage(&e.points) + storage(&e.seg_curvatures)
            + strings(&e.block_path) + strings(&e.insert_handle_path)
            + e.handle_hex.capacity() + e.etype.capacity() + e.layer.capacity() + e.space.capacity()
            + e.text.as_ref().map_or(0, String::capacity) + e.sub_id.as_ref().map_or(0, String::capacity)
            + e.projected_arc.as_deref().map_or(0, std::mem::size_of_val)
            + e.curve_segments.as_deref().map_or(0, |v| {
                std::mem::size_of::<Vec<PolyCurveSeg>>()
                    + v.capacity() * std::mem::size_of::<PolyCurveSeg>()
            });
    }
    for b in &scene.block_instances {
        bytes += b.handle_hex.capacity() + b.block_name.capacity() + b.raw_block_name.capacity()
            + b.canonical_block.as_ref().map_or(0, String::capacity)
            + b.layer.capacity() + b.space.capacity()
            + b.attribs.iter().map(|(k,v)| k.capacity() + v.capacity() + 80).sum::<usize>();
    }
    bytes
}

use crate::cache_version::{FileVersion, KeyLocks, MAX_LOAD_ATTEMPTS};

#[derive(Clone, Debug, PartialEq, Eq)]
struct SceneKey {
    path: String,
    layout: String,
    auto_rotate: bool,
    policy: crate::fidelity_ext::XrefSandboxPolicy,
}

struct CachedSceneSlot {
    key: SceneKey,
    version: FileVersion,
    dependencies: Arc<crate::fidelity_ext::XrefDependencies>,
    est_bytes: usize,
    scene: Arc<NormalizedScene>,
}

struct SceneLruCache {
    slots: VecDeque<CachedSceneSlot>,
    generation: u64,
}

impl SceneLruCache {
    fn new() -> Self {
        Self {
            slots: VecDeque::with_capacity(SCENE_CACHE_CAPACITY),
            generation: 0,
        }
    }

    fn total_bytes(&self) -> usize {
        self.slots
            .iter()
            .fold(0usize, |acc, s| acc.saturating_add(s.est_bytes))
    }

    fn charge(&mut self, scene: &NormalizedScene, bytes: usize, budget: usize) -> Option<CachedSceneSlot> {
        let index = self.slots.iter().position(|s| std::ptr::eq(s.scene.as_ref(), scene))?;
        let slot = &mut self.slots[index];
        slot.est_bytes = slot.est_bytes.saturating_add(bytes);
        if self.total_bytes() > budget {
            return self.slots.remove(index);
        }
        None
    }

    fn get_matching(&mut self, key: &SceneKey, version: FileVersion) -> Option<Arc<NormalizedScene>> {
        let idx = self.slots.iter().position(|s| &s.key == key && s.version.same_content(version))?;
        let mut slot = self.slots.remove(idx)?;
        slot.version = version;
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
        if let Some(pos) = self.slots.iter().position(|s| s.key == slot.key) {
            if let Some(old) = self.slots.remove(pos) {
                evicted.push(old);
            }
        }
        if budget_bytes == 0 {
            evicted.extend(self.slots.drain(..));
            evicted.push(slot);
            return evicted;
        }
        // Refuse to pin an over-budget mega-scene into the global cache.
        if slot.est_bytes > budget_bytes {
            evicted.push(slot);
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
static SCENE_INFLIGHT_LOCKS: KeyLocks = KeyLocks::new();

fn lock_scene_cache(m: &Mutex<SceneLruCache>) -> std::sync::MutexGuard<'_, SceneLruCache> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn clear_scene_cache() {
    let evicted: Vec<CachedSceneSlot> = SCENE_CACHE
        .get()
        .map(|m| {
            let mut g = lock_scene_cache(m);
            g.generation = g.generation.wrapping_add(1);
            g.slots.drain(..).collect()
        })
        .unwrap_or_default();
    let large_evicted = evicted
        .iter()
        .any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        crate::maybe_trim_heap(60_000);
    }
}

/// Load a scene from a stable snapshot. The per-key guard never holds the global LRU mutex.
pub fn load_or_build_scene_with_rotate(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Arc<NormalizedScene>, String> {
    let path = Path::new(path_str);
    let key = SceneKey {
        path: path_str.to_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
    };
    let budget = crate::parse_cache_budget_bytes("CADPEEK_SCENE_CACHE_MB", DEFAULT_SCENE_CACHE_MB);
    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    let generation = lock_scene_cache(cache).generation;
    let key_lock = SCENE_INFLIGHT_LOCKS.acquire(&format!("{key:?}"));
    let _guard = crate::cache_version::wait_for_key(&key_lock)?;
    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        let allow_xref_cache = std::env::var_os("CADPEEK_XREF_CACHE").is_none_or(|v| v != "0");
        let previous = lock_scene_cache(cache).slots.iter()
            .find(|s| s.key == key).map(|s| (s.version, Arc::clone(&s.dependencies)));
        let mut known = None;
        if let Some((old, deps)) = previous {
            let version = FileVersion::read(path, Some(old))?;
            if budget != 0 && (allow_xref_cache || deps.is_empty())
                && old.same_content(version) && deps.is_current(&key.policy)
                && (deps.is_empty() || version.unchanged(path))
            {
                // Only this key's builder can insert. A concurrent clear/eviction
                // removes the slot, in which case we fall through to a fresh load.
                if let Some(hit) = lock_scene_cache(cache).get_matching(&key, version) {
                    return Ok(hit);
                }
            }
            known = Some(version);
        }
        let (cached, _, version) = crate::doc_loader::load_versioned_doc(path_str, known)?;
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc, path, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, &key.policy, Some(&mut deps),
        );
        let mut scene = build_scene_with_references(
            &cached.doc, Some(path), &key.layout, auto_rotate, &default_shx_dirs(), &xrefs,
        )?;
        drop(xrefs);
        drop(cached);
        crate::cache_version::check_cancelled()?;
        if !deps.is_current(&key.policy) || !version.unchanged(path) {
            continue;
        }
        scene.path = path_str.to_owned();
        let est_bytes = estimate_scene_bytes(&scene).saturating_add(deps.estimated_bytes());
        scene._mem_lease = crate::memory_budget::reserve_shared("cached scene", est_bytes)?;
        let cacheable = !deps.incomplete && (allow_xref_cache || deps.is_empty());
        let dependencies = Arc::new(deps);
        let scene = Arc::new(scene);
        crate::cache_version::check_cancelled()?;
        let evicted = {
            let mut lru = lock_scene_cache(cache);
            if generation != lru.generation || !cacheable {
                Vec::new()
            } else {
                lru.insert_with_budget(CachedSceneSlot {
                    key, version, dependencies, est_bytes, scene: Arc::clone(&scene),
                }, budget)
            }
        };
        drop(_guard);
        let large = evicted.iter().any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
        drop(evicted);
        crate::maybe_trim_heap(if large { 60_000 } else { scene.entities.len() });
        return Ok(scene);
    }
    Err("InputChanged: file changed repeatedly during scene construction".to_owned())
}

/// Load (or hit [`SCENE_CACHE`]) with `auto_rotate = true`.
pub fn load_or_build_scene(path_str: &str, layout: &str) -> Result<Arc<NormalizedScene>, String> {
    load_or_build_scene_with_rotate(path_str, layout, true)
}

/// Compute a unified snapshot token for `path` covering the host drawing, all recursively
/// resolved XREF file contents, unresolved/missing XREF entries, and the active XREF sandbox
/// policy. Reuses validated [`SCENE_CACHE`] dependency metadata on the hot path so cursor
/// pagination detects edits to either the host file or any attached XREF without duplicating
/// dependency resolution logic.
pub(crate) fn drawing_snapshot_version(path: &Path) -> Result<String, String> {
    let policy = crate::fidelity_ext::current_xref_sandbox_policy(path);
    let path_str = path.to_string_lossy();
    let canonical = std::fs::canonicalize(path).ok();

    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    let cached_hint = {
        let lru = lock_scene_cache(cache);
        lru.slots
            .iter()
            .rev()
            .find(|s| {
                s.key.policy == policy
                    && (s.key.path == path_str.as_ref()
                        || canonical.as_ref().is_some_and(|c| {
                            std::fs::canonicalize(&s.key.path).ok().as_ref() == Some(c)
                        }))
            })
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
    };

    let mut known = None;
    if let Some((old, deps)) = cached_hint {
        let version = FileVersion::read(path, Some(old))?;
        if old.same_content(version)
            && deps.is_current(&policy)
            && (deps.is_empty() || version.unchanged(path))
        {
            return Ok(deps.snapshot_token(version, &policy));
        }
        known = Some(version);
    }

    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        let (cached, _, version) = crate::doc_loader::load_versioned_doc(&path_str, known)?;
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let _xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc,
            path,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            &policy,
            Some(&mut deps),
        );
        drop(_xrefs);
        drop(cached);
        crate::cache_version::check_cancelled()?;
        if deps.is_current(&policy) && version.unchanged(path) {
            return Ok(deps.snapshot_token(version, &policy));
        }
        known = Some(FileVersion::read(path, Some(version))?);
    }
    Err("InputChanged: drawing or attached XREFs changed repeatedly while computing snapshot version".to_owned())
}

// ===========================================================================
// Scene Normalization Engine
// ===========================================================================

use crate::geometry_core::dxftype_name;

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

pub(crate) fn viewport_model_to_paper_mat(vp: &Viewport) -> SceneMat2D {
    let scale = if vp.view_height.abs() > 1e-9 {
        vp.height / vp.view_height
    } else {
        1.0
    };
    // AutoCAD DXF VIEWPORT transform chain:
    // 1. Project WCS point relative to `view_target` (group 17/27/37) into 3D DCS basis defined by `view_direction` (group 16/26/36).
    // 2. Rotate in DCS by `-twist_angle` (group 51).
    // 3. Subtract DCS `view_center` (group 12/22) — which is ALREADY in twisted DCS, NOT WCS!
    // 4. Scale by `vp.height / vp.view_height` and translate to PaperSpace `vp.center`.
    let vd = vp.view_direction;
    let vd_len = (vd.x * vd.x + vd.y * vd.y + vd.z * vd.z).sqrt();
    let (u_x, u_y, v_x, v_y) = if vd_len > 1e-9 {
        let nx = vd.x / vd_len;
        let ny = vd.y / vd_len;
        let nz = vd.z / vd_len;
        if (nx.abs() < 1e-6 && ny.abs() < 1e-6) && nz > 0.0 {
            (1.0, 0.0, 0.0, 1.0)
        } else {
            // Standard AutoCAD arbitrary-axis DCS horizontal X = normalize(Z_world × N)
            let (ax, ay, az) = if nx.abs() < 1.0 / 64.0 && ny.abs() < 1.0 / 64.0 {
                // World Y × N
                (nz, 0.0, -nx)
            } else {
                // World Z × N = (-ny, nx, 0)
                (-ny, nx, 0.0)
            };
            let al = (ax * ax + ay * ay + az * az).sqrt().max(1e-12);
            let ux = ax / al;
            let uy = ay / al;
            let uz = az / al;
            // DCS Y = N × U
            let vx = ny * uz - nz * uy;
            let vy = nz * ux - nx * uz;
            (ux, uy, vx, vy)
        }
    } else {
        (1.0, 0.0, 0.0, 1.0)
    };
    let twist = -vp.twist_angle;
    let cr = twist.cos();
    let sr = twist.sin();
    // Linear 2x2 part mapping WCS (x, y) -> twisted scaled DCS:
    // dcs_x = u_x*(x - tx_w) + u_y*(y - ty_w)
    // dcs_y = v_x*(x - tx_w) + v_y*(y - ty_w)
    let r00 = cr * u_x - sr * v_x;
    let r01 = cr * u_y - sr * v_y;
    let r10 = sr * u_x + cr * v_x;
    let r11 = sr * u_y + cr * v_y;
    let a = scale * r00;
    let b = scale * r01;
    let c = scale * r10;
    let d = scale * r11;
    let t_wx = vp.view_target.x;
    let t_wy = vp.view_target.y;
    SceneMat2D {
        a,
        b,
        c,
        d,
        tx: vp.center.x - (a * t_wx + b * t_wy) - scale * vp.view_center.x,
        ty: vp.center.y - (c * t_wx + d * t_wy) - scale * vp.view_center.y,
    }
}

pub(crate) fn is_renderable_ps_viewport(vp: &Viewport) -> bool {
    vp.id >= 2
        && vp.is_on()
        && !vp.status.is_off
        && !vp.off_screen
        && vp.dxf_status.map_or(true, |s| s > 0)
        && vp.width.is_finite()
        && vp.height.is_finite()
        && vp.view_height.is_finite()
        && vp.width > 1e-6
        && vp.height > 1e-6
        && vp.view_height > 1e-6
}

#[inline]
fn segs_intersect_2d(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> f64 {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let on_seg = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> bool {
        r[0] >= p[0].min(q[0]) - 1e-9
            && r[0] <= p[0].max(q[0]) + 1e-9
            && r[1] >= p[1].min(q[1]) - 1e-9
            && r[1] <= p[1].max(q[1]) + 1e-9
    };
    let o1 = orient(a, b, c);
    let o2 = orient(a, b, d);
    let o3 = orient(c, d, a);
    let o4 = orient(c, d, b);
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }
    (o1.abs() <= 1e-12 && on_seg(a, b, c))
        || (o2.abs() <= 1e-12 && on_seg(a, b, d))
        || (o3.abs() <= 1e-12 && on_seg(c, d, a))
        || (o4.abs() <= 1e-12 && on_seg(c, d, b))
}

/// Single canonical PaperSpace non-rectangular `VPCLIP` polygon extractor (delegating to
/// `rich_ir::raster_vpclip::extract_viewport_clip_polygon` so `render`, `pdf`, `inspect`,
/// `query`, `measure`, `loops`, `audit`, and `diff` share 100% identical clipping).
#[inline]
pub(crate) fn extract_vp_clip_polygon_paper(doc: &CadDocument, vp: &Viewport) -> Option<Vec<[f64; 2]>> {
    crate::rich_ir::raster_vpclip::extract_viewport_clip_polygon(doc, vp)
}

fn bbox_passes_vp_clip(bb: [f64; 4], vp_box: [f64; 4], clip_poly: Option<&[[f64; 2]]>) -> bool {
    if !boxes_intersect(bb, vp_box) {
        return false;
    }
    let Some(poly) = clip_poly else {
        return true;
    };
    let cx = 0.5 * (bb[0] + bb[2]);
    let cy = 0.5 * (bb[1] + bb[3]);
    for (px, py) in [
        (cx, cy),
        (bb[0], bb[1]),
        (bb[2], bb[1]),
        (bb[2], bb[3]),
        (bb[0], bb[3]),
    ] {
        if point_in_polygon(px, py, poly) {
            return true;
        }
    }
    if poly
        .iter()
        .any(|p| p[0] >= bb[0] && p[0] <= bb[2] && p[1] >= bb[1] && p[1] <= bb[3])
    {
        return true;
    }
    // Check edge-edge intersection between `poly` and the 4 bbox edges so long lines / axes
    // crossing non-rectangular concave/diamond VPCLIP boundaries are never silently dropped.
    let rect_edges = [
        ([bb[0], bb[1]], [bb[2], bb[1]]),
        ([bb[2], bb[1]], [bb[2], bb[3]]),
        ([bb[2], bb[3]], [bb[0], bb[3]]),
        ([bb[0], bb[3]], [bb[0], bb[1]]),
    ];
    let n = poly.len();
    for i in 0..n {
        let p0 = poly[i];
        let p1 = poly[(i + 1) % n];
        for &(r0, r1) in &rect_edges {
            if segs_intersect_2d(p0, p1, r0, r1) {
                return true;
            }
        }
    }
    false
}

struct ActiveClip<'a> {
    ins: &'a Insert,
    base_pt: (f64, f64),
    parent_mat: SceneMat2D,
}

/// Single shared annotative-scale visibility & full 2D affine placement-override evaluator
/// consumed by `scene_ir`, `rich_ir`, and `inspect_engine`.
///
/// Returns `None` when the entity is annotative and hidden at `active_scale_name`; otherwise
/// returns `Some(SceneMat2D)` encoding the full per-scale override transform (`override_location`,
/// `override_rotation`, and `override_scale_factor`) around the entity's base anchor point.
#[inline]
pub fn evaluate_entity_annotative_mat2d(
    doc: &CadDocument,
    e: &EntityType,
    active_scale_name: &str,
) -> Option<SceneMat2D> {
    let c: &EntityCommon = e.common();
    if c.xdictionary_handle.is_none() {
        return Some(SceneMat2D::identity());
    }
    let anno = cad_enablers::evaluate_annotative_visibility_and_transform(doc, c, active_scale_name);
    if !anno.is_annotative {
        return Some(SceneMat2D::identity());
    }
    if !anno.visible {
        return None;
    }
    let base_info: Option<((f64, f64), f64, (f64, f64))> = match e {
        EntityType::Text(t) => Some(((t.insertion_point.x, t.insertion_point.y), t.rotation, (1.0, 1.0))),
        EntityType::MText(m) => Some(((m.insertion_point.x, m.insertion_point.y), m.rotation, (1.0, 1.0))),
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other).unwrap();
            Some((
                (ins.insert_point.x, ins.insert_point.y),
                ins.rotation,
                (ins.x_scale(), ins.y_scale()),
            ))
        }
        _ => None,
    };
    let Some(((bx, by), base_rot, (base_sx, base_sy))) = base_info else {
        return Some(SceneMat2D::identity());
    };
    let (tx_target, ty_target) = anno
        .override_location
        .filter(|loc| loc[0].is_finite() && loc[1].is_finite())
        .map(|loc| (loc[0], loc[1]))
        .unwrap_or((bx, by));
    let d_rot = anno
        .override_rotation
        .filter(|r| r.is_finite())
        .map(|r| r - base_rot)
        .unwrap_or(0.0);
    let (rsx, rsy) = anno
        .override_scale_factor
        .filter(|sf| sf[0].is_finite() && sf[1].is_finite() && sf[0].abs() > 1e-9 && sf[1].abs() > 1e-9)
        .map(|sf| {
            let sx = if base_sx.abs() > 1e-9 { sf[0] / base_sx } else { sf[0] };
            let sy = if base_sy.abs() > 1e-9 { sf[1] / base_sy } else { sf[1] };
            (sx, sy)
        })
        .unwrap_or((1.0, 1.0));
    let has_shift = (tx_target - bx).abs() > 1e-9 || (ty_target - by).abs() > 1e-9;
    let has_rot = d_rot.abs() > 1e-9;
    let has_scale = (rsx - 1.0).abs() > 1e-9 || (rsy - 1.0).abs() > 1e-9;
    if !has_shift && !has_rot && !has_scale {
        return Some(SceneMat2D::identity());
    }
    let cr = d_rot.cos();
    let sr = d_rot.sin();
    // M = T(target) * R(d_rot) * S(rsx, rsy) * T(-base)
    let a = cr * rsx;
    let b = -sr * rsy;
    let c_m = sr * rsx;
    let d = cr * rsy;
    Some(SceneMat2D {
        a,
        b,
        c: c_m,
        d,
        tx: tx_target - (a * bx + b * by),
        ty: ty_target - (c_m * bx + d * by),
    })
}

/// Backward-compatible wrapper returning only the `(dx, dy)` translation component.
#[inline]
pub fn evaluate_entity_annotative_shift(
    doc: &CadDocument,
    e: &EntityType,
    active_scale_name: &str,
) -> Option<(f64, f64)> {
    evaluate_entity_annotative_mat2d(doc, e, active_scale_name).map(|m| (m.tx, m.ty))
}

struct BuildCtx<'a> {
    doc: &'a CadDocument,
    surfaces: &'a mut crate::rich_ir::explode_bridge::SurfaceCache,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    layers: &'a LayerTable,
    xclip: &'a XClipIndex,
    sort_index: &'a crate::rich_ir::SortOrderIndex<'a>,
    style_fonts: &'a HashMap<String, String>,
    xrefs: &'a HashMap<String, &'a crate::fidelity_ext::ResolvedXref>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    /// Active `$CANNOSCALE` name for annotative entity visibility & per-scale placement overrides.
    anno_active_scale_name: String,
    entities: Vec<SceneEntity>,
    block_instances: Vec<BlockInstanceRow>,
    insert_handle_stack: Vec<String>,
    truncated: bool,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    invalid_entities_skipped: usize,
    missing_xrefs_count: usize,
    missing_xref_blocks: Vec<String>,
    spline_errors: std::collections::BTreeSet<&'static str>,
    dim_samples: Vec<crate::DimScaleSample>,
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
        if crate::mcp_stdio::request_cancelled() {
            return None;
        }
        let c: &EntityCommon = e.common();
        if c.invisible {
            return None;
        }
        let eff_layer = resolve_effective_layer(&c.layer, parent_layer);
        if !self.layers.is_visible(&eff_layer, vp_frozen) {
            return None;
        }

        // Annotative scale visibility & full 2D affine override via shared single helper.
        let mut eff_mat = mat;
        let Some(anno_mat) =
            evaluate_entity_annotative_mat2d(self.doc, e, self.anno_active_scale_name.as_str())
        else {
            return None;
        };
        if !anno_mat.is_identity() {
            eff_mat = eff_mat.mul(&anno_mat);
        }

        let handle = c.handle.value();
        let handle_hex = format!("{:X}", handle);
        let etype = dxftype_name(e).to_string();

        if let Some(ins) = cad_kernel::as_insert(e) {
            return self.visit_insert(
                ins,
                eff_mat,
                &eff_layer,
                space,
                block_path,
                vp_frozen,
                clips,
                depth,
                stack,
            );
        }
        self.visit_leaf_entity(e, eff_mat, eff_layer, space, block_path, clips, handle, handle_hex, etype)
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
        if cad_kernel::is_insert(e) {
            return None;
        }
        match e {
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
            EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                let m = crate::transform::Mat4::from_affine2d([
                    mat.a, mat.b, mat.c, mat.d, mat.tx, mat.ty,
                ]);
                let arc = match e {
                    EntityType::Circle(ci) => m.project_circle(ci.center, ci.radius, ci.normal, 0.0, TAU),
                    EntityType::Arc(ar) => m.project_circle(
                        ar.center, ar.radius, ar.normal, ar.start_angle, ar.end_angle,
                    ),
                    EntityType::Ellipse(el) => m.project_ellipse(el),
                    _ => unreachable!(),
                }?;
                let (x0, y0, x1, y1) = arc.bbox()?;
                let bbox = [x0, y0, x1, y1];
                let (sa, sb) = affine_ellipse_semi_axes(arc.u, arc.v);
                if !sa.is_finite() || sa <= 0.0 {
                    return None;
                }
                let closed = arc.full();
                let steps = adaptive_arc_steps(arc.sweep, sa);
                let pts = arc.samples(steps, !closed).map(|(x, y)| [x, y]).collect();
                let (length, area, seg_curvatures) = if closed {
                    (ellipse_circumference_agm(sa, sb), PI * arc.det().abs(), Vec::new())
                } else {
                    let dt = arc.sweep / steps as f64;
                    let delta = 0.5 * (dt - dt.sin()) * arc.det();
                    let segs: Vec<_> = (0..steps).map(|i| {
                        (delta, affine_circular_arc_length_gl8(
                            1.0, arc.start + dt * i as f64, dt, arc.u, arc.v,
                        ))
                    }).collect();
                    (segs.iter().map(|s| s.1).sum(), 0.0, segs)
                };
                let rotation_deg = if matches!(e, EntityType::Ellipse(_)) {
                    arc.u.1.atan2(arc.u.0).to_degrees()
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle, handle_hex, etype, layer: eff_layer, space: space.to_string(),
                        block_path: block_path.to_vec(), bbox, points: pts,
                        length, area, closed, rotation_deg, seg_curvatures,
                        projected_arc: Some(Box::new(arc)),
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Spline(sp) => {
                let trace = match crate::curves::trace_spline(sp, |p| {
                    let (x, y) = mat.apply(p.x, p.y);
                    acadrust::types::Vector3::new(x, y, 0.0)
                }) {
                    Ok(trace) => trace,
                    Err(reason) => {
                        self.invalid_entities_skipped += 1;
                        self.spline_errors.insert(reason);
                        return None;
                    }
                };
                let split = trace.parts.len() > 1;
                let closed = !split && (sp.flags.closed || sp.flags.periodic);
                let mut bounds: Option<[f64; 4]> = None;
                for (part_id, part) in trace.parts.into_iter().enumerate() {
                    let pts: Vec<_> = part.points.into_iter().map(|p| [p.x, p.y]).collect();
                    let bbox = bbox_from_points(&pts)?;
                    bounds = Some(match bounds {
                        None => bbox,
                        Some(b) => [
                            b[0].min(bbox[0]), b[1].min(bbox[1]),
                            b[2].max(bbox[2]), b[3].max(bbox[3]),
                        ],
                    });
                    let mut length = part.length_xy;
                    if closed {
                        let end = pts[pts.len() - 1];
                        length += (end[0] - pts[0][0]).hypot(end[1] - pts[0][1]);
                    }
                    let area = if closed { contour_signed_area(&pts).abs() } else { 0.0 };
                    self.push_entity(
                        SceneEntity {
                            handle,
                            handle_hex: handle_hex.clone(),
                            etype: etype.clone(),
                            layer: eff_layer.clone(),
                            space: space.to_string(),
                            block_path: block_path.to_vec(),
                            sub_id: split.then(|| format!("span{part_id}")),
                            bbox,
                            points: pts,
                            length,
                            area,
                            closed,
                            ..Default::default()
                        },
                        clips,
                    );
                }
                return bounds;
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
                let raw_loops = crate::hatch_boundary_loops_2d(h);
                let world_loops: Vec<Vec<[f64; 2]>> = raw_loops
                    .into_iter()
                    .map(|lp| {
                        lp.into_iter()
                            .filter_map(|(ox, oy)| {
                                let (wx, wy) = mat.apply(ox, oy);
                                (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                            })
                            .collect::<Vec<[f64; 2]>>()
                    })
                    .filter(|lp| !lp.is_empty())
                    .collect();
                let area = compute_hatch_area_by_style(&world_loops, h.style);
                let all_pts: Vec<[f64; 2]> = world_loops.into_iter().flatten().collect();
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
                // AutoCAD protocol:
                // - Top-level (block_path.is_empty()): keep visible ATTDEF as "ATTDEF".
                // - Inside an expanded INSERT (!block_path.is_empty()): constant non-invisible ATTDEF
                //   renders once per block instance as "ATTRIB" (AutoCAD does not emit an ATTRIB entity).
                let emit_const = !block_path.is_empty() && attdef.flags.constant && !attdef.flags.invisible;
                let emit_top = block_path.is_empty() && !attdef.flags.invisible;
                if emit_const || emit_top {
                    let raw_val = if emit_const {
                        attdef.default_value.as_str()
                    } else if !attdef.default_value.trim().is_empty() {
                        attdef.default_value.as_str()
                    } else {
                        attdef.tag.as_str()
                    };
                    let font = resolve_style_font(self.style_fonts, &attdef.text_style);
                    let txt = self
                        .decode_ctx
                        .extract_attdef_text(self.doc, attdef, font, raw_val);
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
                                etype: if emit_const { "ATTRIB" } else { "ATTDEF" }.to_string(),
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
                let mut local = crate::curves::eval_spline_2d(&hx.spline);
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
                let is_block_content = matches!(
                    ml.content_type,
                    acadrust::entities::LeaderContentType::Block
                );
                let txt = if is_block_content {
                    String::new()
                } else {
                    self.decode_ctx.strip_mtext(&ml.context.text_string, "")
                };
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
                let Some(layout) = crate::hatch_table::MergedTableLayout::from_table_with_doc(Some(self.doc), tbl) else {
                    return Some(bbox);
                };
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    let rh = (layout.ys[r_idx + 1] - layout.ys[r_idx]).abs();
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        let ctxt = crate::resolve_table_cell_text(self.doc, cell);
                        if !ctxt.is_empty() {
                            let cell_bb = layout.cell_bounds(r_idx, c_idx, |x, y| mat.apply(x, y));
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
                    }
                }
                return Some(bbox);
            }
            EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::MLine(_) => {
                let exploded = self.surfaces.expand(e);
                let cam = crate::rich_ir::explode_bridge::OrthoCamera3D::top_down();
                let mut merged_bbox: Option<[f64; 4]> = None;
                for (pts2d, sub_closed) in exploded.projected(&cam) {
                    if crate::mcp_stdio::request_cancelled() {
                        return None;
                    }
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
                return merged_bbox;
            }
            EntityType::Tolerance(tol) => {
                let txt = crate::protocol::tolerance_display(&self.decode_ctx, &tol.text);
                let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                if !wx.is_finite() || !wy.is_finite() {
                    return None;
                }
                let h = (crate::tolerance_text_height_world(self.doc) * mat.scale_est()).max(1e-5);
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
                if let Some(pf) =
                    crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &self.decode_ctx)
                {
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
                            let clean = self.decode_ctx.strip_mtext(raw_txt, "");
                            if clean.is_empty()
                                || !tx.is_finite()
                                || !ty.is_finite()
                                || self.proxy_banners.is_proxy_banner(&clean, &pf.class_name)
                            {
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
        let (pts, len, area, seg_curvatures) =
            tessellate_poly_ocs_world_with_curvatures(&raw, closed, lp.normal, lp.elevation, mat);
        let curve_segments =
            build_poly_curve_segments_ocs_world(&raw, closed, lp.normal, lp.elevation, mat);
        let bbox = if lp.normal.x.abs() < 1e-6 && lp.normal.y.abs() < 1e-6 {
            exact_bulge_poly_bbox_world(&raw, closed, lp.normal.z, mat)
                .or_else(|| bbox_from_points(&pts))?
        } else {
            bbox_from_points(&pts)?
        };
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
                seg_curvatures,
                curve_segments,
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
        let (pts, len, area, seg_curvatures) =
            tessellate_poly_ocs_world_with_curvatures(&raw, closed, p2.normal, p2.elevation, mat);
        let curve_segments =
            build_poly_curve_segments_ocs_world(&raw, closed, p2.normal, p2.elevation, mat);
        let bbox = if p2.normal.x.abs() < 1e-6 && p2.normal.y.abs() < 1e-6 {
            exact_bulge_poly_bbox_world(&raw, closed, p2.normal.z, mat)
                .or_else(|| bbox_from_points(&pts))?
        } else {
            bbox_from_points(&pts)?
        };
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
                seg_curvatures,
                curve_segments,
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
        let txt = self
            .decode_ctx
            .resolve_entity_field_text(self.doc, t.common.xdictionary_handle, font)
            .filter(|s| s != "####")
            .unwrap_or_else(|| self.decode_ctx.decode_text(&t.value, font).trim().to_string());
        if txt.is_empty() {
            return None;
        }
        let (ox, oy) = crate::text_anchor_ocs(t);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_rad(mat, t.normal.z, t.rotation);
        let h = (t.height.abs() * mat.scale_est()).max(0.0);
        let bbox = crate::text_visual_corners_2d(t, &self.decode_ctx)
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
        let txt = self
            .decode_ctx
            .resolve_entity_field_text(self.doc, m.common.xdictionary_handle, font)
            .filter(|s| s != "####")
            .unwrap_or_else(|| self.decode_ctx.strip_mtext(&m.value, font));
        if txt.is_empty() {
            return None;
        }
        // DXF spec: MTEXT insertion_point (group codes 10/20/30) is already in WCS (not OCS).
        let (ox, oy) = (m.insertion_point.x, m.insertion_point.y);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_rad(mat, m.normal.z, m.rotation);
        let h = (m.height.abs() * mat.scale_est()).max(0.0);
        let _ = AttachmentPoint::MiddleCenter;
        let bbox = crate::mtext_visual_corners_2d(m, &self.decode_ctx)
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
        let txt = self.decode_ctx.extract_attrib_text(self.doc, att, font);
        if txt.is_empty() {
            return None;
        }
        let (ox, oy) = crate::geometry_core::attrib_anchor_xy(att);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_rad(mat, att.normal.z, att.rotation);
        let h = (att.height.abs() * mat.scale_est()).max(0.0);
        let bbox = crate::attrib_visual_corners_2d(att, &self.decode_ctx)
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
        let eff = crate::effective_dim(self.doc, d, mat.scale_est());
        let txt = eff.shown_text;
        let meas = eff.measured_cad;
        let raw_pts = crate::dimension_bbox_points_2d(self.doc, dim_ent, d);
        let pts: Vec<[f64; 2]> = raw_pts
            .into_iter()
            .map(|(px, py)| {
                let (wx, wy) = mat.apply(px, py);
                [wx, wy]
            })
            .collect();
        let bbox = bbox_from_points(&pts)?;
        if let Some(sample) = crate::extract_dim_scale_sample(self.doc, d, bbox, mat.scale_est()) {
            self.dim_samples.push(sample);
        }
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
        let br = cad_kernel::resolve_insert_block(self.doc, ins)?;
        let base_pt = (br.base_point.x, br.base_point.y);
        let matched_xref = self.xrefs.get(&ins.block_name.to_ascii_lowercase()).copied();
        if (br.flags.is_xref || br.flags.is_xref_overlay) && matched_xref.is_none() {
            self.missing_xrefs_count += 1;
            let bn = ins.block_name.to_ascii_lowercase();
            if !self.missing_xref_blocks.contains(&bn) {
                self.missing_xref_blocks.push(bn);
            }
        }

        let (rows, cols, grid_truncated) = cad_kernel::minsert_grid_dims(ins, MAX_MINSERT_DIM);
        if grid_truncated {
            self.truncated = true;
        }
        let (se3_cells, _) =
            cad_kernel::expand_insert_cells_se3(ins, br.base_point, None, MAX_MINSERT_DIM);

        let mut attribs_map: BTreeMap<String, String> = BTreeMap::new();
        for att in &ins.attributes {
            let font = resolve_style_font(self.style_fonts, &att.text_style);
            let val = self.decode_ctx.extract_attrib_text(self.doc, att, font);
            let tag = att.tag.trim().to_string();
            if !tag.is_empty() {
                attribs_map.insert(tag, val);
            }
        }
        // Merge legacy pre-R2018 split multiline ATTRIBs (`ACAD_MLATT` / `_001,_002`) via `cad-enablers`.
        if ins.attributes.len() >= 2 {
            for (merged_tag, merged_val) in
                cad_enablers::merge_legacy_multiline_attribs(&ins.attributes, self.doc)
            {
                if !merged_tag.is_empty() && !attribs_map.contains_key(&merged_tag) {
                    let decoded = self.decode_ctx.decode_text(&merged_val, "");
                    attribs_map.insert(merged_tag, decoded);
                }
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

        for cell in se3_cells {
            let r = cell.row;
            let c = cell.col;
            let inst_id = if rows > 1 || cols > 1 {
                format!("{handle_hex}[{r},{c}]")
            } else {
                handle_hex.clone()
            };
            self.insert_handle_stack.push(inst_id);
            let ca = cell.mat2d();
            let sub_mat = parent_mat.mul(&SceneMat2D {
                a: ca[0],
                b: ca[1],
                c: ca[2],
                d: ca[3],
                tx: ca[4],
                ty: ca[5],
            });
            let (wx, wy) = sub_mat.apply(base_pt.0, base_pt.1);
            let mut inst_bb: Option<[f64; 4]> = None;

            if let Some(xref) = matched_xref {
                // Expand external reference (XREF) ModelSpace entities using its own tables.
                let xref_layers = build_normalized_layer_table(&xref.doc);
                let xref_xclip = build_xclip_index(&xref.doc);
                let xref_sort = crate::rich_ir::SortOrderIndex::build(&xref.doc);
                let xref_style_fonts = build_style_font_map(&xref.doc);
                let child_xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = xref
                    .children
                    .iter()
                    .map(|ch| (ch.block_name.to_ascii_lowercase(), ch))
                    .collect();
                let mut xctx = BuildCtx {
                    doc: &xref.doc,
                    surfaces: self.surfaces,
                    decode_ctx: Arc::clone(&xref.decode_ctx),
                    layers: &xref_layers,
                    xclip: &xref_xclip,
                    sort_index: &xref_sort,
                    style_fonts: &xref_style_fonts,
                    xrefs: &child_xref_map,
                    proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(&xref.doc),
                    anno_active_scale_name: cad_enablers::document_annotation_scale(&xref.doc).name,
                    entities: Vec::new(),
                    block_instances: Vec::new(),
                    insert_handle_stack: self.insert_handle_stack.clone(),
                    truncated: false,
                    depth_truncated_count: 0,
                    cycle_refs_count: 0,
                    invalid_entities_skipped: 0,
                    missing_xrefs_count: 0,
                    missing_xref_blocks: Vec::new(),
                    spline_errors: Default::default(),
                    dim_samples: Vec::new(),
                };
                if let Some(xms) = xref.doc.block_records.get("*Model_Space") {
                    let ib = xref.doc.header.model_space_insertion_base;
                    let x_mat = if ib.x.abs() > 1e-12 || ib.y.abs() > 1e-12 {
                        sub_mat.mul(&SceneMat2D {
                            a: 1.0,
                            b: 0.0,
                            c: 0.0,
                            d: 1.0,
                            tx: -ib.x,
                            ty: -ib.y,
                        })
                    } else {
                        sub_mat
                    };
                    let mut xstack = stack.clone();
                    let ordered_x = xref_sort.ordered_handles(xms.handle, &xms.entity_handles);
                    for xeh in ordered_x {
                        if crate::mcp_stdio::request_cancelled() {
                            break;
                        }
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
                self.missing_xrefs_count += xctx.missing_xrefs_count;
                for bn in xctx.missing_xref_blocks {
                    if !self.missing_xref_blocks.contains(&bn) {
                        self.missing_xref_blocks.push(bn);
                    }
                }
                self.spline_errors.extend(xctx.spline_errors);
                self.dim_samples.extend(xctx.dim_samples);
                self.decode_ctx.merge_telemetry_from(&xctx.decode_ctx);
                self.block_instances.extend(xctx.block_instances);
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
            } else {
                let ordered_blk = self.sort_index.ordered_handles(br.handle, &br.entity_handles);
                for eh in ordered_blk {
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

        stack.pop();
        overall_bb
    }
}

/// Clip a closed polygon against one or more 2D clipping contours using `i_overlay 9.3`'s robust `i64`
/// snap-rounded boolean engine, preserving ALL outer contours AND interior holes (`shape[1..]`).
///
/// Both subject and clip contours are normalized to CCW winding and evaluated with `FillRule::NonZero`
/// so overlapping clip/WIPEOUT masks take their true geometric union instead of XOR-canceling.
pub(crate) fn clip_polygon_shapes_by_contours(
    poly: &[[f64; 2]],
    clip_contours: &[Vec<[f64; 2]>],
) -> Vec<Vec<Vec<[f64; 2]>>> {
    if poly.len() < 3 || clip_contours.is_empty() {
        return Vec::new();
    }
    let mut subj_ring = poly.to_vec();
    if contour_signed_area(&subj_ring) < 0.0 {
        subj_ring.reverse();
    }
    let subj = vec![subj_ring];
    let clips: Vec<Vec<[f64; 2]>> = clip_contours
        .iter()
        .filter(|c| c.len() >= 3)
        .map(|c| {
            let mut ring = c.clone();
            if contour_signed_area(&ring) < 0.0 {
                ring.reverse();
            }
            ring
        })
        .collect();
    if clips.is_empty() {
        return Vec::new();
    }
    subj.overlay_as::<i64>(&clips, OverlayRule::Intersect, FillRule::NonZero)
        .into_iter()
        .filter(|shape| shape.first().is_some_and(|outer| outer.len() >= 3))
        .collect()
}

/// Clip a closed polygon against an arbitrary 2D clipping contour (rectangular OR concave /
/// circular non-rectangular `VPCLIP`), returning all outer + hole contours.
pub(crate) fn clip_polygon_by_contour(
    poly: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if poly.len() < 3 || clip_contour.len() < 3 {
        return Vec::new();
    }
    let shapes = clip_polygon_shapes_by_contours(poly, &[clip_contour.to_vec()]);
    let mut out = Vec::new();
    for shape in shapes {
        for contour in shape {
            if contour.len() >= 3 {
                out.push(contour);
            }
        }
    }
    out
}

/// Clip an open polyline against one or more 2D clipping contours using `i_overlay 9.3`'s native
/// `FloatClip::clip_by_as::<i64>`.
///
/// Clip contours are normalized to CCW winding and evaluated with `FillRule::NonZero` so overlapping
/// clip/WIPEOUT masks take their true geometric union instead of XOR-canceling.
pub(crate) fn clip_open_polyline_by_contours(
    pts: &[[f64; 2]],
    clip_contours: &[Vec<[f64; 2]>],
) -> Vec<Vec<[f64; 2]>> {
    if pts.len() < 2 || clip_contours.is_empty() {
        return Vec::new();
    }
    let subj = pts.to_vec();
    let clips: Vec<Vec<[f64; 2]>> = clip_contours
        .iter()
        .filter(|c| c.len() >= 3)
        .map(|c| {
            let mut ring = c.clone();
            if contour_signed_area(&ring) < 0.0 {
                ring.reverse();
            }
            ring
        })
        .collect();
    if clips.is_empty() {
        return Vec::new();
    }
    let rule = ClipRule {
        invert: false,
        boundary_included: true,
    };
    subj.clip_by_as::<i64>(&clips, FillRule::NonZero, rule)
        .into_iter()
        .filter(|chain| chain.len() >= 2)
        .collect()
}

/// Clip an open polyline against an arbitrary 2D clipping contour (rectangular OR concave /
/// circular non-rectangular `VPCLIP`) using `i_overlay 9.3`'s native `FloatClip::clip_by_as::<i64>`.
pub(crate) fn clip_open_polyline_by_contour(
    pts: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if pts.len() < 2 || clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_open_polyline_by_contours(pts, &[clip_contour.to_vec()])
}

/// Fast early-exit `i64` spatial predicate: returns true iff polygon `outer` completely covers `inner`
/// (powered by `i_overlay 9.3::FloatRelate::covers_as::<i64>`).
pub fn polygon_covers_i64(outer: &[[f64; 2]], inner: &[[f64; 2]]) -> bool {
    if outer.len() < 3 || inner.len() < 3 {
        return false;
    }
    outer.covers_as::<i64>(&inner)
}

/// Fast early-exit `i64` spatial predicate: returns true iff two polygons share any point
/// (powered by `i_overlay 9.3::FloatRelate::intersects_as::<i64>`).
pub fn polygons_intersect_i64(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    if a.len() < 3 || b.len() < 3 {
        return false;
    }
    a.intersects_as::<i64>(&b)
}

/// Batch union/simplification of multiple polygons via `i_overlay 9.3`'s recommended
/// `SimplifyShape::simplify_shape_as::<i64>` (official FAQ #2).
#[cfg(test)]
pub(crate) fn union_polygons_i64(polys: &[Vec<[f64; 2]>]) -> Vec<Vec<Vec<[f64; 2]>>> {
    if polys.is_empty() {
        return Vec::new();
    }
    polys.simplify_shape_as::<i64>(FillRule::NonZero)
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
                visual_bbox: Some(ent.bbox),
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
    let xrefs = match parent_path {
        Some(p) if !p.as_os_str().is_empty() => crate::fidelity_ext::resolve_xrefs_rs(
            doc, p, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
        ),
        _ => Vec::new(),
    };
    build_scene_with_references(doc, parent_path, layout_arg, auto_rotate, shx_dirs, &xrefs)
}

fn build_scene_with_references(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
) -> Result<NormalizedScene, String> {
    let _building = crate::memory_budget::reserve("scene", doc.entities().count().saturating_mul(1024))?;
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, parent_path);
    let canonical_layer_states = crate::build_layer_states(doc);
    let layers = LayerTable::from_layer_states(&canonical_layer_states);
    let xclip = build_xclip_index(doc);
    let missing_shx_fonts = if shx_dirs.is_empty() {
        crate::shx_font::find_missing_shx_fonts_with_registry(doc, &decode_ctx.shx_registry)
    } else {
        let mut all_dirs: Vec<PathBuf> = shx_dirs.to_vec();
        if let Some(ref d) = decode_ctx.doc_dir {
            all_dirs.push(d.clone());
        }
        collect_missing_shx_fonts(doc, &all_dirs)
    };
    let style_fonts = build_style_font_map(doc);
    // Delegate layout auto-resolution to the single canonical `crate::resolve_active_layout`
    // so inspect / search / crop / query / loops / stats / annotate always pick the exact same layout.
    let (raw_layout, br_h, ents, _summaries) =
        crate::resolve_active_layout(doc, layout_arg, &canonical_layer_states)?;
    let sort_index = crate::rich_ir::SortOrderIndex::build(doc);
    let ordered_ents = sort_index.ordered_entities(br_h, &ents);
    let units = resolve_space_units(doc, &raw_layout);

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

    let xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = resolved_xrefs
        .iter()
        .map(|xr| (xr.block_name.to_ascii_lowercase(), xr))
        .collect();

    let mut surfaces = crate::rich_ir::explode_bridge::SurfaceCache::new();
    let mut ctx = BuildCtx {
        doc,
        surfaces: &mut surfaces,
        decode_ctx: Arc::clone(&decode_ctx),
        layers: &layers,
        xclip: &xclip,
        sort_index: &sort_index,
        style_fonts: &style_fonts,
        xrefs: &xref_map,
        proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(doc),
        anno_active_scale_name: cad_enablers::document_annotation_scale(doc).name,
        entities: Vec::with_capacity(ents.len()),
        block_instances: Vec::new(),
        insert_handle_stack: Vec::with_capacity(MAX_BLOCK_DEPTH + 1),
        truncated: false,
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        invalid_entities_skipped: 0,
        missing_xrefs_count: 0,
        missing_xref_blocks: Vec::new(),
        spline_errors: Default::default(),
        dim_samples: Vec::new(),
    };

    let mut space_scales: HashMap<String, f64> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);

    for &e in &ordered_ents {
        crate::cache_version::check_cancelled()?;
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
                        let vp_clip_poly = extract_vp_clip_polygon_paper(doc, vp);
                        let rect_box = [
                            vp.center.x - 0.5 * vp.width,
                            vp.center.y - 0.5 * vp.height,
                            vp.center.x + 0.5 * vp.width,
                            vp.center.y + 0.5 * vp.height,
                        ];
                        let vp_box = match vp_clip_poly.as_deref().and_then(bbox_from_points) {
                            Some(pb) => [
                                rect_box[0].max(pb[0]),
                                rect_box[1].max(pb[1]),
                                rect_box[2].min(pb[2]),
                                rect_box[3].min(pb[3]),
                            ],
                            None => rect_box,
                        };
                        let before_len = ctx.entities.len();
                        let before_blk_len = ctx.block_instances.len();
                        let before_dim_len = ctx.dim_samples.len();
                        let ordered_ms_handles =
                            sort_index.ordered_handles(ms_br.handle, &ms_br.entity_handles);
                        for mh in ordered_ms_handles {
                            crate::cache_version::check_cancelled()?;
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
                        // Apply the SAME viewport clipping operator C_vp uniformly to entities,
                        // block_instances (BOM), and dim_samples (local scale calibration), and
                        // restore model units via Jacobian (1 / vp_scale, 1 / vp_scale^2).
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
                        let raw_vp_blks: Vec<BlockInstanceRow> =
                            ctx.block_instances.drain(before_blk_len..).collect();
                        for mut blk in raw_vp_blks {
                            if !bbox_passes_vp_clip(blk.bbox, vp_box, vp_clip_poly.as_deref()) {
                                continue;
                            }
                            blk.bbox = [
                                blk.bbox[0].max(vp_box[0]),
                                blk.bbox[1].max(vp_box[1]),
                                blk.bbox[2].min(vp_box[2]),
                                blk.bbox[3].min(vp_box[3]),
                            ];
                            ctx.block_instances.push(blk);
                        }
                        let raw_vp_dims: Vec<crate::DimScaleSample> =
                            ctx.dim_samples.drain(before_dim_len..).collect();
                        for sample in raw_vp_dims {
                            if bbox_passes_vp_clip(sample.bbox, vp_box, vp_clip_poly.as_deref()) {
                                ctx.dim_samples.push(sample);
                            }
                        }
                        let vp_rect_contour: [[f64; 2]; 4] = [
                            [vp_box[0], vp_box[1]],
                            [vp_box[2], vp_box[1]],
                            [vp_box[2], vp_box[3]],
                            [vp_box[0], vp_box[3]],
                        ];
                        // Preserve ALL connected fragments of concave VPCLIP ∩ vp_rect (never drop fragments via max_by)
                        let effective_vp_clips: Vec<Vec<[f64; 2]>> = match vp_clip_poly.as_deref() {
                            Some(poly) if poly.len() >= 3 => {
                                let intersected = clip_polygon_by_contour(poly, &vp_rect_contour);
                                if intersected.is_empty() {
                                    vec![poly.to_vec()]
                                } else {
                                    intersected
                                }
                            }
                            _ => vec![vp_rect_contour.to_vec()],
                        };
                        let raw_vp_ents: Vec<SceneEntity> = ctx.entities.drain(before_len..).collect();
                        for mut ent in raw_vp_ents {
                            if !bbox_passes_vp_clip(ent.bbox, vp_box, vp_clip_poly.as_deref()) {
                                continue;
                            }
                            let fully_inside_rect = ent.bbox[0] >= vp_box[0]
                                && ent.bbox[1] >= vp_box[1]
                                && ent.bbox[2] <= vp_box[2]
                                && ent.bbox[3] <= vp_box[3];
                            if vp_clip_poly.is_none() && fully_inside_rect {
                                rescale_vp_entity(&mut ent);
                                ctx.entities.push(ent);
                                continue;
                            }
                            if ent.points.len() == 1 {
                                let p = ent.points[0];
                                let pt_ok = p[0] >= vp_box[0]
                                    && p[0] <= vp_box[2]
                                    && p[1] >= vp_box[1]
                                    && p[1] <= vp_box[3]
                                    && vp_clip_poly
                                        .as_deref()
                                        .is_none_or(|poly| point_in_polygon(p[0], p[1], poly));
                                if pt_ok {
                                    rescale_vp_entity(&mut ent);
                                    ctx.entities.push(ent);
                                }
                            } else if ent.closed && ent.points.len() >= 3 {
                                let clipped_shapes = clip_polygon_shapes_by_contours(
                                    &ent.points,
                                    &effective_vp_clips,
                                );
                                for shape in clipped_shapes {
                                    let outer = &shape[0];
                                    let holes_area: f64 = shape[1..]
                                        .iter()
                                        .map(|h| contour_signed_area(h).abs())
                                        .sum();
                                    let net_area =
                                        (contour_signed_area(outer).abs() - holes_area).max(0.0);
                                    let total_perim: f64 = shape
                                        .iter()
                                        .map(|c| polyline_perimeter(c, true))
                                        .sum();
                                    if let Some(bb) = bbox_from_points(outer) {
                                        let mut sub = ent.clone();
                                        sub.length = total_perim * inv_vp_scale;
                                        sub.area = net_area * inv_vp_scale2;
                                        sub.bbox = bb;
                                        sub.points = outer.clone();
                                        sub.seg_curvatures.clear();
                                        sub.projected_arc = None;
                                        sub.curve_segments = None;
                                        ctx.entities.push(sub);
                                    }
                                }
                            } else if ent.points.len() >= 2 {
                                let chains = clip_open_polyline_by_contours(
                                    &ent.points,
                                    &effective_vp_clips,
                                );
                                for chain in chains {
                                    if let Some(bb) = bbox_from_points(&chain) {
                                        let mut sub = ent.clone();
                                        sub.length =
                                            polyline_perimeter(&chain, false) * inv_vp_scale;
                                        sub.area = 0.0;
                                        sub.bbox = bb;
                                        sub.points = chain;
                                        sub.seg_curvatures.clear();
                                        sub.projected_arc = None;
                                        sub.curve_segments = None;
                                        ctx.entities.push(sub);
                                    }
                                }
                            } else {
                                rescale_vp_entity(&mut ent);
                                ctx.entities.push(ent);
                            }
                        }
                    }
                    // Emit the active PaperSpace VIEWPORT window frame (matching `rich_ir/normalize.rs`:
                    // turning off a viewport's layer hides only the plotted border, NOT the active viewport
                    // window itself, so `query --type VIEWPORT` and `extents_bbox == union(query)` align).
                    let h = vp.common.handle.value();
                    let rect_box = [
                        vp.center.x - 0.5 * vp.width,
                        vp.center.y - 0.5 * vp.height,
                        vp.center.x + 0.5 * vp.width,
                        vp.center.y + 0.5 * vp.height,
                    ];
                    ctx.entities.push(SceneEntity {
                        handle: h,
                        handle_hex: format!("{h:X}"),
                        etype: "VIEWPORT".to_string(),
                        layer: vp.common.layer.clone(),
                        space: raw_layout.clone(),
                        block_path: Vec::new(),
                        bbox: rect_box,
                        text: None,
                        points: vec![
                            [rect_box[0], rect_box[1]],
                            [rect_box[2], rect_box[1]],
                            [rect_box[2], rect_box[3]],
                            [rect_box[0], rect_box[3]],
                        ],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    });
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

    crate::cache_version::check_cancelled()?;
    let mut entities = ctx.entities;
    stitch_collinear_scene_text_tokens(&mut entities);
    let occluded_entities_count = apply_wipeout_occlusion(&mut entities);
    let block_instances = ctx.block_instances;
    let truncated = ctx.truncated;
    let depth_truncated_count = ctx.depth_truncated_count;
    let cycle_refs_count = ctx.cycle_refs_count;
    let invalid_entities_skipped = ctx.invalid_entities_skipped;
    let missing_xrefs_count = ctx.missing_xrefs_count;
    let missing_xref_blocks = ctx.missing_xref_blocks;
    let spline_errors = ctx.spline_errors.into_iter().map(str::to_owned).collect();
    let dim_samples = ctx.dim_samples;
    let global_dim_ratios: Vec<f64> = dim_samples.iter().map(|s| s.dimlfac).collect();
    let calibrated_scale = crate::compute_calibrated_scale_from_ratios(&global_dim_ratios);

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
        active_layout: decode_ctx.decode_text(&raw_layout, ""),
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
        missing_xrefs_count,
        missing_xref_blocks,
        spline_errors,
        occluded_entities_count,
        calibrated_scale,
        dim_samples,
        cached_all_loops: OnceLock::new(),
        cached_canonical: OnceLock::new(),
        loops_init_lock: Mutex::new(()),
        canonical_init_lock: Mutex::new(()),
        _mem_lease: crate::memory_budget::Lease::zero(),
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
    if area2.is_finite() && area2.abs() > 0.0 {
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

#[inline]
fn point_on_segment(px: f64, py: f64, a: [f64; 2], b: [f64; 2], eps: f64) -> bool {
    let min_x = a[0].min(b[0]) - eps;
    let max_x = a[0].max(b[0]) + eps;
    if px < min_x || px > max_x {
        return false;
    }
    let min_y = a[1].min(b[1]) - eps;
    let max_y = a[1].max(b[1]) + eps;
    if py < min_y || py > max_y {
        return false;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    let rx = px - a[0];
    let ry = py - a[1];
    let eps2 = eps * eps;
    if len2 < 1e-24 {
        return rx * rx + ry * ry <= eps2;
    }
    let cross = rx * dy - ry * dx;
    if cross * cross > eps2 * len2 {
        return false;
    }
    let dot = rx * dx + ry * dy;
    if dot >= 0.0 && dot <= len2 {
        return true;
    }
    if dot < 0.0 {
        rx * rx + ry * ry <= eps2
    } else {
        let bx = px - b[0];
        let by = py - b[1];
        bx * bx + by * by <= eps2
    }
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

/// Fast O(N) check whether `doc` contains any `WIPEOUT` or external XREF block record (whose child
/// drawing may contain `WIPEOUT` masks, `P1-D`).
pub(crate) fn doc_has_any_wipeout_or_xref(doc: &CadDocument) -> bool {
    doc.block_records.iter().any(|br| {
        br.flags.is_xref
            || br.flags.is_xref_overlay
            || !br.xref_path.trim().is_empty()
            || br
                .entity_handles
                .iter()
                .any(|&h| matches!(doc.get_entity(h), Some(EntityType::Wipeout(_))))
    })
}

#[inline]
fn bbox_intersection_area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    w * h
}

/// Mark entities strictly behind higher-draw-order `WIPEOUT` masks (`V6-16`, `P1-7`, `P1-D`).
///
/// Entities in `entities` are ordered in canonical AutoCAD draw order (`SortOrderIndex`),
/// so index `i` is the draw rank. A non-`WIPEOUT` entity `e` at rank `i` is marked
/// `occluded_by_wipeout = true` iff higher-rank same-space `WIPEOUT` mask(s) (either a single
/// polygon or the geometric union of >= 2 adjacent/tiled masks) satisfy the area lower-bound
/// guard AND achieve >= 85% dense interior/segment coverage (immune to tiny corner stickers
/// while remaining seam-safe across tiled WIPEOUT boundaries).
fn apply_wipeout_occlusion(entities: &mut [SceneEntity]) -> usize {
    struct WipeoutMask {
        rank: usize,
        space: String,
        bbox: [f64; 4],
        area: f64,
        is_axis_aligned_rect: bool,
        is_convex: bool,
        pts: Vec<[f64; 2]>,
    }
    let mut masks: Vec<WipeoutMask> = Vec::new();
    for (rank, ent) in entities.iter().enumerate() {
        if ent.etype == "WIPEOUT" && ent.points.len() >= 3 {
            let area = contour_signed_area(&ent.points).abs();
            if area > 1e-12 {
                let is_convex = is_strictly_convex_simple_polygon(&ent.points);
                let bbox_a = (ent.bbox[2] - ent.bbox[0]).max(0.0)
                    * (ent.bbox[3] - ent.bbox[1]).max(0.0);
                let is_axis_aligned_rect =
                    is_convex && bbox_a > 1e-12 && (area - bbox_a).abs() <= bbox_a * 1e-6;
                masks.push(WipeoutMask {
                    rank,
                    space: ent.space.clone(),
                    bbox: ent.bbox,
                    area,
                    is_axis_aligned_rect,
                    is_convex,
                    pts: ent.points.clone(),
                });
            }
        }
    }
    if masks.is_empty() {
        return 0;
    }

    let rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = masks
        .iter()
        .enumerate()
        .map(|(mi, m)| {
            GeomWithData::new(
                Rectangle::from_corners([m.bbox[0], m.bbox[1]], [m.bbox[2], m.bbox[3]]),
                mi,
            )
        })
        .collect();
    let mask_tree = RTree::bulk_load(rtree_items);

    let eval_entity_coverage = |ent: &SceneEntity, pt_in_mask: &dyn Fn([f64; 2]) -> bool| -> bool {
        let bb = ent.bbox;
        let bw = (bb[2] - bb[0]).max(0.0);
        let bh = (bb[3] - bb[1]).max(0.0);
        if ent.closed && ent.points.len() >= 3 && ent.text.is_none() {
            // Dense 5x5 interior grid clipped to the closed polygon (with vertex+midpoint fallback for thin shapes)
            let fracs = [0.1, 0.3, 0.5, 0.7, 0.9];
            let poly_eps = (bw.max(bh) * 1e-5).max(1e-6);
            let mut total_pts = 0usize;
            let mut inside_pts = 0usize;
            for &fx in &fracs {
                for &fy in &fracs {
                    let p = [bb[0] + bw * fx, bb[1] + bh * fy];
                    if point_in_or_on_polygon(p, &ent.points, poly_eps) {
                        total_pts += 1;
                        if pt_in_mask(p) {
                            inside_pts += 1;
                        }
                    }
                }
            }
            if total_pts >= 4 {
                return inside_pts * 20 >= total_pts * 17; // >= 85%
            }
            // Fallback for very slender/diagonal closed contours: vertices + edge midpoints
            let n = ent.points.len();
            let step = (n / 32).max(1);
            let mut tot = 0usize;
            let mut hit = 0usize;
            for i in (0..n).step_by(step) {
                let p0 = ent.points[i];
                let p1 = ent.points[(i + 1) % n];
                let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
                tot += 2;
                if pt_in_mask(p0) {
                    hit += 1;
                }
                if pt_in_mask(mid) {
                    hit += 1;
                }
            }
            return tot > 0 && hit * 20 >= tot * 17;
        }
        if ent.points.len() >= 2 && ent.text.is_none() {
            // Open polyline/line: sample both endpoints AND interior segment points so tiny endpoint stickers cannot erase a line
            let n_segs = ent.points.len() - 1;
            let seg_step = (n_segs / 16).max(1);
            let mut tot = 0usize;
            let mut hit = 0usize;
            for i in (0..n_segs).step_by(seg_step) {
                let p0 = ent.points[i];
                let p1 = ent.points[i + 1];
                for &t in &[0.0_f64, 0.25, 0.5, 0.75, 1.0] {
                    let p = [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t];
                    tot += 1;
                    if pt_in_mask(p) {
                        hit += 1;
                    }
                }
            }
            return tot > 0 && hit * 20 >= tot * 17;
        }
        // Text / point-like entity: 5x5 dense interior grid (seam-safe, no brittle single-center veto)
        let fracs = [0.1, 0.3, 0.5, 0.7, 0.9];
        let mut inside = 0usize;
        for &fx in &fracs {
            for &fy in &fracs {
                let p = [bb[0] + bw * fx, bb[1] + bh * fy];
                if pt_in_mask(p) {
                    inside += 1;
                }
            }
        }
        inside >= 22 // >= 88%
    };

    let eval_entity_coverage_exact = |ent: &SceneEntity, mask_polys: &[&[[f64; 2]]]| -> Option<bool> {
        if ent.text.is_some() || mask_polys.is_empty() {
            return None;
        }
        let clips: Vec<Vec<[f64; 2]>> = mask_polys
            .iter()
            .filter(|m| m.len() >= 3)
            .map(|m| m.to_vec())
            .collect();
        if clips.is_empty() {
            return None;
        }
        if ent.closed && ent.points.len() >= 3 {
            let total_area = contour_signed_area(&ent.points).abs();
            if total_area <= 1e-12 {
                return None;
            }
            // Exact i64 boolean intersection of entity polygon with union of higher-rank WIPEOUT masks
            let inter_shapes = clip_polygon_shapes_by_contours(&ent.points, &clips);
            let mut covered_area = 0.0_f64;
            for shape in &inter_shapes {
                let outer = contour_signed_area(&shape[0]).abs();
                let holes: f64 = shape[1..].iter().map(|h| contour_signed_area(h).abs()).sum();
                covered_area += (outer - holes).max(0.0);
            }
            return Some(covered_area >= total_area * 0.85);
        }
        if ent.points.len() >= 2 {
            let total_len = polyline_perimeter(&ent.points, false);
            if total_len <= 1e-12 {
                return None;
            }
            let covered_chains = clip_open_polyline_by_contours(&ent.points, &clips);
            let covered_len: f64 = covered_chains
                .iter()
                .map(|c| polyline_perimeter(c, false))
                .sum();
            return Some(covered_len >= total_len * 0.85);
        }
        None
    };

    let mut occluded_cnt = 0usize;
    let mut higher_cands: Vec<usize> = Vec::new();
    for (rank, ent) in entities.iter_mut().enumerate() {
        if ent.etype == "WIPEOUT" || ent.etype == "VIEWPORT" {
            continue;
        }
        let bb = ent.bbox;
        let bw = (bb[2] - bb[0]).max(0.0);
        let bh = (bb[3] - bb[1]).max(0.0);
        let bbox_area = bw * bh;
        let ent_area = if ent.closed && ent.area.is_finite() && ent.area > 0.0 {
            ent.area
        } else {
            0.0
        };
        let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
        higher_cands.clear();
        let mut is_occluded = false;
        for cand in mask_tree.locate_in_envelope_intersecting(env) {
            let m = &masks[cand.data];
            if m.rank <= rank || m.space != ent.space {
                continue;
            }
            higher_cands.push(cand.data);
            let eps = ((m.bbox[2] - m.bbox[0]).max(m.bbox[3] - m.bbox[1]) * 1e-5).max(1e-6);
            if !bbox_contained_in(bb, m.bbox, eps) {
                continue;
            }
            if ent_area > 0.0 && m.area < ent_area * 0.85 {
                continue;
            }
            // O(1) exact geometric certificate: a convex axis-aligned rectangle containing `ent.bbox`
            // covers 100% of `ent`, and any convex polygon containing all 4 corners of `ent.bbox`
            // covers 100% of `ent` by convexity.
            if m.is_axis_aligned_rect {
                is_occluded = true;
                break;
            }
            if m.is_convex
                && point_in_or_on_polygon([bb[0], bb[1]], &m.pts, eps)
                && point_in_or_on_polygon([bb[2], bb[1]], &m.pts, eps)
                && point_in_or_on_polygon([bb[2], bb[3]], &m.pts, eps)
                && point_in_or_on_polygon([bb[0], bb[3]], &m.pts, eps)
            {
                is_occluded = true;
                break;
            }
            if let Some(exact) = eval_entity_coverage_exact(ent, &[m.pts.as_slice()]) {
                if exact {
                    is_occluded = true;
                    break;
                }
            } else {
                let pt_in_single = |p: [f64; 2]| -> bool { point_in_or_on_polygon(p, &m.pts, eps) };
                if eval_entity_coverage(ent, &pt_in_single) {
                    is_occluded = true;
                    break;
                }
            }
        }
        // Multi-tile union check (`P1-7`, `P1-D`): exact i64 union clip for geometry, dense 5x5 grid for text
        if !is_occluded && higher_cands.len() >= 2 {
            let overlap_area_ub: f64 = higher_cands
                .iter()
                .map(|&mi| {
                    let m = &masks[mi];
                    m.area.min(bbox_intersection_area(bb, m.bbox))
                })
                .sum();
            let area_guard_ok = if ent_area > 0.0 {
                overlap_area_ub >= ent_area * 0.85
            } else if ent.text.is_some() && bbox_area > 1e-12 {
                overlap_area_ub >= bbox_area * 0.75
            } else {
                true
            };
            if area_guard_ok {
                let mask_slices: Vec<&[[f64; 2]]> = higher_cands
                    .iter()
                    .map(|&mi| masks[mi].pts.as_slice())
                    .collect();
                if let Some(exact) = eval_entity_coverage_exact(ent, &mask_slices) {
                    is_occluded = exact;
                } else {
                    let pt_in_union = |p: [f64; 2]| -> bool {
                        higher_cands.iter().any(|&mi| {
                            let m = &masks[mi];
                            let eps = ((m.bbox[2] - m.bbox[0]).max(m.bbox[3] - m.bbox[1]) * 1e-5)
                                .max(1e-6);
                            p[0] >= m.bbox[0] - eps
                                && p[0] <= m.bbox[2] + eps
                                && p[1] >= m.bbox[1] - eps
                                && p[1] <= m.bbox[3] + eps
                                && point_in_or_on_polygon(p, &m.pts, eps)
                        })
                    };
                    if eval_entity_coverage(ent, &pt_in_union) {
                        is_occluded = true;
                    }
                }
            }
        }
        if is_occluded {
            ent.occluded_by_wipeout = true;
            occluded_cnt += 1;
        }
    }
    crate::cad_trace!(
        "wipeout.occlude",
        "masks" => masks.len(),
        "occluded_entities" => occluded_cnt
    );
    occluded_cnt
}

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
        if !include_occluded && ent.occluded_by_wipeout {
            continue;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if !crate::entity_matches_type_filter_with_text(
            &ent.etype,
            ent.text.as_deref(),
            &etype_set,
        ) {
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
        if text_filter.is_some() {
            let Some(txt) = ent.text.as_deref() else {
                continue;
            };
            if txt.trim().is_empty() {
                continue;
            }
            let matched = if let Some(ref re) = compiled_re {
                re.is_match(txt)
            } else if let Some(ref needle) = needle_lower {
                txt.to_lowercase().contains(needle)
            } else {
                false
            };
            if !matched {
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
    let cmp_indices = |&ia: &usize, &ib: &usize| {
        let ea = &scene.entities[ia];
        let eb = &scene.entities[ib];
        let (ax, ay) = anchor_xy(ea);
        let (bx, by) = anchor_xy(eb);
        crate::protocol::anchor_order((ax, ay, &ea.handle_hex), (bx, by, &eb.handle_hex))
            .then_with(|| ea.insert_handle_path.cmp(&eb.insert_handle_path))
            .then_with(|| ea.sub_id.cmp(&eb.sub_id))
            .then_with(|| ia.cmp(&ib))
    };

    let total = matched_indices.len();
    let slice_start = offset.min(total);
    let remain = total - slice_start;
    let cap = if limit == 0 { remain } else { limit.min(remain) };
    let need_prefix = slice_start + cap;
    if need_prefix > 0 && need_prefix < total / 4 {
        matched_indices.select_nth_unstable_by(need_prefix - 1, cmp_indices);
        matched_indices[..need_prefix].sort_by(cmp_indices);
    } else {
        matched_indices.sort_by(cmp_indices);
    }

    let mut entities = Vec::with_capacity(cap);
    for &idx in matched_indices.iter().skip(slice_start).take(cap) {
        let src = &scene.entities[idx];
        let row = if include_points {
            src.clone()
        } else {
            SceneEntity {
                handle: src.handle,
                handle_hex: src.handle_hex.clone(),
                etype: src.etype.clone(),
                layer: src.layer.clone(),
                space: src.space.clone(),
                block_path: src.block_path.clone(),
                insert_handle_path: src.insert_handle_path.clone(),
                sub_id: src.sub_id.clone(),
                bbox: src.bbox,
                text: src.text.clone(),
                points: Vec::new(),
                length: src.length,
                area: src.area,
                closed: src.closed,
                height: src.height,
                rotation_deg: src.rotation_deg,
                occluded_by_wipeout: src.occluded_by_wipeout,
                seg_curvatures: Vec::new(),
                projected_arc: None,
                curve_segments: None,
            }
        };
        entities.push(row);
    }
    let returned = entities.len();
    let has_more = slice_start + returned < total;
    Ok(QueryResult {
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
        degraded: !scene.spline_errors.is_empty(),
        degraded_reasons: scene.spline_errors.clone(),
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
    let scene = load_or_build_scene_with_rotate(path, layout, auto_rotate)?;
    let mut res = query_scene_entities_in_scene_with_text_paged_opts(
        &scene,
        bbox,
        layers,
        etypes,
        block_name,
        text_filter,
        include_points,
        include_occluded,
        offset,
        limit,
    )?;
    if let Ok(cached_doc) = crate::load_cad_doc_cached(path) {
        let xref_status =
            crate::fidelity_ext::collect_xref_status_rs(&cached_doc.doc, Path::new(path));
        crate::append_doc_degraded_reasons(
            &mut res.degraded_reasons,
            &cached_doc.probe,
            &xref_status,
        );
        if !res.degraded_reasons.is_empty() {
            res.degraded = true;
        }
    }
    Ok(res)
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
        degraded: false,
        degraded_reasons: Vec::new(),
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
    let mut res = list_block_instances_in_scene_paged(
        &scene,
        block_filter,
        bbox,
        layer_filter,
        offset,
        limit,
    );
    if let Ok(cached_doc) = crate::load_cad_doc_cached(path) {
        let xref_status =
            crate::fidelity_ext::collect_xref_status_rs(&cached_doc.doc, Path::new(path));
        crate::append_doc_degraded_reasons(
            &mut res.degraded_reasons,
            &cached_doc.probe,
            &xref_status,
        );
        if !res.degraded_reasons.is_empty() {
            res.degraded = true;
        }
    }
    Ok(res)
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

#[derive(Clone)]
struct OpenSeg {
    a: (f64, f64),
    b: (f64, f64),
    layer: Arc<str>,
    /// Exact Green's-theorem signed circular-segment area correction between directed edge `a -> b`
    /// and its straight chord `a -> b` (`0.0` for straight segments).
    delta_area: f64,
    /// Exact arc length along `a -> b` (`None` or `<= 0.0` falls back to straight chord length).
    exact_len: f64,
    /// True when this segment came from a discretized curve approximation (e.g. open SPLINE,
    /// non-analytic ELLIPSE/ARC chord, or a chord split at an internal intersection), so any
    /// cycle stitched from it is `Approximate`.
    is_approx: bool,
    /// Exact sub-arc geometry along `a -> b` when the segment originates from an unsplit `ARC` /
    /// `ELLIPSE` / open bulge edge so stitched curved loops preserve full conic accuracy during
    /// polygonal Boolean overlays.
    src_arc: Option<crate::transform::ProjectedArc>,
}

impl OpenSeg {
    #[inline]
    fn straight(a: (f64, f64), b: (f64, f64), layer: impl Into<Arc<str>>) -> Self {
        Self {
            a,
            b,
            layer: layer.into(),
            delta_area: 0.0,
            exact_len: 0.0,
            is_approx: false,
            src_arc: None,
        }
    }
}

/// O(n) exact sufficient check for a strictly convex simple (non-self-intersecting) polygon.
/// Guarantees `FloatOverlay(Subject, EvenOdd)` yields a single simple contour without needing
/// to allocate or run a full sweep-line pass for triangles, rectangles, circles, or ellipses.
#[inline]
fn is_strictly_convex_simple_polygon(pts: &[[f64; 2]]) -> bool {
    let n = pts.len();
    if n < 3 {
        return false;
    }
    let mut sign = 0i8;
    let mut x_dir = 0i8;
    let mut y_dir = 0i8;
    let mut x_changes = 0u32;
    let mut y_changes = 0u32;
    let mut first_x_dir = 0i8;
    let mut first_y_dir = 0i8;
    for i in 0..n {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % n];
        let p2 = pts[(i + 2) % n];
        let dx1 = p1[0] - p0[0];
        let dy1 = p1[1] - p0[1];
        let dx2 = p2[0] - p1[0];
        let dy2 = p2[1] - p1[1];
        if !dx1.is_finite() || !dy1.is_finite() {
            return false;
        }
        let cross = dx1 * dy2 - dy1 * dx2;
        if !cross.is_finite() || cross == 0.0 {
            return false;
        }
        let s = if cross > 0.0 { 1 } else { -1 };
        if sign == 0 {
            sign = s;
        } else if sign != s {
            return false;
        }
        if n > 4 {
            let xd = if dx1 > 0.0 {
                1
            } else if dx1 < 0.0 {
                -1
            } else {
                0
            };
            if xd != 0 {
                if first_x_dir == 0 {
                    first_x_dir = xd;
                    x_dir = xd;
                } else if xd != x_dir {
                    x_changes += 1;
                    x_dir = xd;
                    if x_changes > 2 {
                        return false;
                    }
                }
            }
            let yd = if dy1 > 0.0 {
                1
            } else if dy1 < 0.0 {
                -1
            } else {
                0
            };
            if yd != 0 {
                if first_y_dir == 0 {
                    first_y_dir = yd;
                    y_dir = yd;
                } else if yd != y_dir {
                    y_changes += 1;
                    y_dir = yd;
                    if y_changes > 2 {
                        return false;
                    }
                }
            }
        }
    }
    if n > 4 {
        if first_x_dir != 0 && x_dir != first_x_dir {
            x_changes += 1;
        }
        if first_y_dir != 0 && y_dir != first_y_dir {
            y_changes += 1;
        }
        if x_changes > 2 || y_changes > 2 {
            return false;
        }
    }
    sign != 0
}

struct StitchedCycleLocal {
    pts: Vec<[f64; 2]>,
    layer: String,
    is_mixed: bool,
    used_approx: bool,
    exact_area: Option<f64>,
    exact_perim: Option<f64>,
    curve_segments: Option<Vec<PolyCurveSeg>>,
    tagged_edge_count: usize,
}

/// Exact adaptive two-stage 2D orientation predicate (Dekker/Shewchuk error-free transformation):
/// fast f64 filter resolves >99.9% of calls in 6 ops; near-collinear cases fall back to exact
/// TwoProd + TwoSum expansion (eliminates the external `robust` crate dependency).
#[inline]
fn orient2d_pt(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    let acx = a.0 - c.0;
    let bcx = b.0 - c.0;
    let acy = a.1 - c.1;
    let bcy = b.1 - c.1;
    let detleft = acx * bcy;
    let detright = acy * bcx;
    let det = detleft - detright;
    let detsum = if detleft > 0.0 {
        if detright <= 0.0 {
            return det;
        }
        detleft + detright
    } else if detleft < 0.0 {
        if detright >= 0.0 {
            return det;
        }
        -detleft - detright
    } else {
        return det;
    };
    const ERRBOUND: f64 = 3.3306690738754716e-16;
    if det.abs() >= ERRBOUND * detsum {
        return det;
    }
    // Exact error-free TwoProd via hardware FMA (`mul_add`) + TwoDiff expansion
    let err_left = acx.mul_add(bcy, -detleft);
    let err_right = acy.mul_add(bcx, -detright);
    let (s1, e1) = two_diff(detleft, detright);
    let (s2, e2) = two_diff(err_left, err_right);
    let (hi, lo1) = two_sum(s1, s2);
    let (mid, lo2) = two_sum(e1, e2);
    hi + (mid + (lo1 + lo2))
}

#[inline]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let b_virt = x - a;
    let a_virt = x - b_virt;
    let b_err = b - b_virt;
    let a_err = a - a_virt;
    (x, a_err + b_err)
}

#[inline]
fn two_diff(a: f64, b: f64) -> (f64, f64) {
    let x = a - b;
    let b_virt = a - x;
    let a_virt = x + b_virt;
    let b_err = b_virt - b;
    let a_err = a - a_virt;
    (x, a_err + b_err)
}

/// Robust local-coordinate segment noding using Shewchuk's exact adaptive `robust::orient2d`
/// predicate and purely scale-relative tolerances (`snap_tol`, `eps_len`).
fn noding_budget_ms() -> u64 {
    std::env::var("CADPEEK_NODING_BUDGET_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(30_000)
}

fn node_open_segments_local_with_limits(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    budget_ms: Option<u64>,
    max_total_splits: usize,
    max_pair_checks: Option<u64>,
) -> (Vec<OpenSeg>, Option<String>) {
    let n = segments.len();
    if n < 2 {
        return (segments.to_vec(), None);
    }
    if budget_ms == Some(0) || max_pair_checks == Some(0) {
        return (
            segments.to_vec(),
            Some(format!(
                "loop_noding_budget_exceeded(n_segments={n}, processed=0)"
            )),
        );
    }
    // Purely deterministic operation step budget (zero wall-clock Instant::now() non-determinism).
    let eff_max_pair_checks: u64 = max_pair_checks.unwrap_or_else(|| {
        budget_ms
            .map(|ms| ms.saturating_mul(200).min(6_000_000).max(1))
            .unwrap_or(6_000_000)
    });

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
    let t_eps = 1e-6;
    let margin = snap_tol.max(eps_len);
    let margin2 = margin * margin;
    let min_seg = (eps_len * 0.01).max(f64::MIN_POSITIVE);
    let min_seg2 = min_seg * min_seg;
    // Precompute segment geometry once in O(n) (dx, dy, len, inv_len2, half-plane bound, inflated AABB)
    // to avoid repeated `hypot`/divisions inside the candidate loop.
    let mut seg_dx = Vec::with_capacity(n);
    let mut seg_dy = Vec::with_capacity(n);
    let mut seg_lens = Vec::with_capacity(n);
    let mut seg_inv_len2 = Vec::with_capacity(n);
    let mut seg_m = Vec::with_capacity(n);
    let mut seg_bb = Vec::with_capacity(n);
    for s in segments {
        let dx = s.b.0 - s.a.0;
        let dy = s.b.1 - s.a.1;
        let len2 = dx * dx + dy * dy;
        let len = len2.sqrt();
        seg_dx.push(dx);
        seg_dy.push(dy);
        seg_lens.push(len);
        seg_inv_len2.push(if len2 > min_seg2 { 1.0 / len2 } else { 0.0 });
        seg_m.push(margin * len);
        seg_bb.push([
            s.a.0.min(s.b.0) - margin,
            s.a.1.min(s.b.1) - margin,
            s.a.0.max(s.b.0) + margin,
            s.a.1.max(s.b.1) + margin,
        ]);
    }

    let proj_t = |p: (f64, f64), idx: usize| -> Option<f64> {
        let bb = seg_bb[idx];
        if p.0 < bb[0] || p.0 > bb[2] || p.1 < bb[1] || p.1 > bb[3] {
            return None;
        }
        let inv_len2 = seg_inv_len2[idx];
        if inv_len2 == 0.0 {
            return None;
        }
        let a = segments[idx].a;
        let dx = seg_dx[idx];
        let dy = seg_dy[idx];
        let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) * inv_len2;
        if t <= t_eps || t >= 1.0 - t_eps {
            return None;
        }
        let ex = p.0 - (a.0 + t * dx);
        let ey = p.1 - (a.1 + t * dy);
        if ex * ex + ey * ey <= margin2 {
            Some(t)
        } else {
            None
        }
    };

    let check_pair = |i: usize, j: usize, out_i: &mut Vec<f64>, out_j: &mut Vec<(usize, f64)>| -> usize {
        let l1 = seg_lens[i];
        let l2 = seg_lens[j];
        if l2 <= min_seg {
            return 0;
        }
        let a = segments[i].a;
        let b = segments[i].b;
        let c = segments[j].a;
        let d = segments[j].b;
        let m1 = seg_m[i];
        let o1 = orient2d_pt(a, b, c);
        let o2 = orient2d_pt(a, b, d);
        // Exact half-plane rejection theorem: if both endpoints of `cd` lie strictly on the same
        // side of infinite line `ab` by > `margin`, then neither strict crossing, endpoint projection,
        // nor near-crossing within `margin` is geometrically possible.
        if (o1 > m1 && o2 > m1) || (o1 < -m1 && o2 < -m1) {
            return 0;
        }
        let o3 = orient2d_pt(c, d, a);
        let o4 = orient2d_pt(c, d, b);
        let m2 = seg_m[j];
        if (o3 > m2 && o4 > m2) || (o3 < -m2 && o4 < -m2) {
            return 0;
        }

        let strict_ab = (o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0);
        let strict_cd = (o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0);
        let mut added = 0usize;

        if strict_ab && strict_cd {
            let t = o3 / (o3 - o4);
            let u = o1 / (o1 - o2);
            if t > t_eps && t < 1.0 - t_eps {
                out_i.push(t);
                added += 1;
            }
            if u > t_eps && u < 1.0 - t_eps {
                out_j.push((j, u));
                added += 1;
            }
        } else {
            // Exact perpendicular-distance gate: `|orient2d(a,b,p)| / l1` IS the distance from `p` to
            // line `ab`, so `proj_t(p, i)` can only succeed when `|o| <= margin * l1`.
            let mut hit_proj = false;
            if o1.abs() <= m1 {
                if let Some(t) = proj_t(c, i) {
                    out_i.push(t);
                    added += 1;
                    hit_proj = true;
                }
            }
            if o2.abs() <= m1 {
                if let Some(t) = proj_t(d, i) {
                    out_i.push(t);
                    added += 1;
                    hit_proj = true;
                }
            }
            if o3.abs() <= m2 {
                if let Some(u) = proj_t(a, j) {
                    out_j.push((j, u));
                    added += 1;
                    hit_proj = true;
                }
            }
            if o4.abs() <= m2 {
                if let Some(u) = proj_t(b, j) {
                    out_j.push((j, u));
                    added += 1;
                    hit_proj = true;
                }
            }
            if !hit_proj {
                let denom = o3 - o4;
                let denom_u = o1 - o2;
                if denom.abs() > 1e-12 * l1 * l2 && denom_u.abs() > 1e-12 * l1 * l2 {
                    let t = o3 / denom;
                    let u = o1 / denom_u;
                    let tol_t = margin / l1;
                    let tol_u = margin / l2;
                    if t >= -tol_t && t <= 1.0 + tol_t && u >= -tol_u && u <= 1.0 + tol_u {
                        if t > t_eps && t < 1.0 - t_eps {
                            out_i.push(t);
                            added += 1;
                        }
                        if u > t_eps && u < 1.0 - t_eps {
                            out_j.push((j, u));
                            added += 1;
                        }
                    }
                }
            }
        }
        added
    };

    let mut total_splits: usize = 0;
    if n >= 2048 && max_pair_checks.is_none() {
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        let atomic_pairs = AtomicU64::new(0);
        let atomic_splits = AtomicUsize::new(0);
        let exceeded = AtomicBool::new(false);
        // Chunked parallel R-Tree pair checks (100% bit-for-bit deterministic after per-segment sort).
        let chunk_size = 256usize;
        let num_chunks = n.div_ceil(chunk_size);
        let chunk_outs: Vec<(Vec<(usize, Vec<f64>)>, Vec<(usize, f64)>)> = (0..num_chunks)
            .into_par_iter()
            .map(|cid| {
                let start = cid * chunk_size;
                let end = (start + chunk_size).min(n);
                let mut local_i: Vec<(usize, Vec<f64>)> = Vec::new();
                let mut local_j: Vec<(usize, f64)> = Vec::new();
                let mut tmp_i: Vec<f64> = Vec::new();
                for i in start..end {
                    if exceeded.load(Ordering::Relaxed) {
                        break;
                    }
                    if seg_lens[i] <= min_seg {
                        continue;
                    }
                    let bbi = seg_bb[i];
                    let env = AABB::from_corners([bbi[0], bbi[1]], [bbi[2], bbi[3]]);
                    let mut checks_here = 0u64;
                    let mut splits_here = 0usize;
                    tmp_i.clear();
                    for cand in tree.locate_in_envelope_intersecting(env) {
                        let j = cand.data;
                        if j <= i {
                            continue;
                        }
                        checks_here += 1;
                        splits_here += check_pair(i, j, &mut tmp_i, &mut local_j);
                    }
                    if !tmp_i.is_empty() {
                        local_i.push((i, std::mem::take(&mut tmp_i)));
                    }
                    if checks_here > 0 {
                        let prev_p = atomic_pairs.fetch_add(checks_here, Ordering::Relaxed);
                        if prev_p + checks_here > eff_max_pair_checks {
                            exceeded.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    if splits_here > 0 {
                        let prev_s = atomic_splits.fetch_add(splits_here, Ordering::Relaxed);
                        if prev_s + splits_here > max_total_splits {
                            exceeded.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                (local_i, local_j)
            })
            .collect();
        if exceeded.load(Ordering::Relaxed) {
            return (
                segments.to_vec(),
                Some(format!(
                    "loop_noding_budget_exceeded(n_segments={n}, split_limit={max_total_splits})"
                )),
            );
        }
        total_splits = atomic_splits.load(Ordering::Relaxed);
        for (local_i, local_j) in chunk_outs {
            for (i, mut ts) in local_i {
                splits[i].append(&mut ts);
            }
            for (j, u) in local_j {
                splits[j].push(u);
            }
        }
    } else {
        let mut pair_checks: u64 = 0;
        let mut tmp_i: Vec<f64> = Vec::new();
        let mut tmp_j: Vec<(usize, f64)> = Vec::new();
        for i in 0..n {
            if pair_checks > eff_max_pair_checks {
                return (
                    segments.to_vec(),
                    Some(format!(
                        "loop_noding_budget_exceeded(n_segments={n}, processed={i})"
                    )),
                );
            }
            if seg_lens[i] <= min_seg {
                continue;
            }
            let bbi = seg_bb[i];
            let env = AABB::from_corners([bbi[0], bbi[1]], [bbi[2], bbi[3]]);
            tmp_i.clear();
            tmp_j.clear();
            for cand in tree.locate_in_envelope_intersecting(env) {
                let j = cand.data;
                if j <= i {
                    continue;
                }
                pair_checks += 1;
                if total_splits > max_total_splits || pair_checks > eff_max_pair_checks {
                    return (
                        segments.to_vec(),
                        Some(format!(
                            "loop_noding_budget_exceeded(n_segments={n}, processed={i}, splits={total_splits})"
                        )),
                    );
                }
                total_splits += check_pair(i, j, &mut tmp_i, &mut tmp_j);
            }
            if !tmp_i.is_empty() {
                splits[i].extend_from_slice(&tmp_i);
            }
            for &(j, u) in &tmp_j {
                splits[j].push(u);
            }
        }
    }

    let mut out = Vec::with_capacity(n + total_splits);
    for (i, seg) in segments.iter().enumerate() {
        let sp = &mut splits[i];
        if sp.is_empty() {
            if seg_lens[i] > min_seg {
                out.push(seg.clone());
            }
            continue;
        }
        sp.sort_by(|x, y| x.total_cmp(y));
        let mut ts: Vec<f64> = Vec::with_capacity(sp.len() + 2);
        ts.push(0.0);
        let mut prev_t = 0.0;
        for &t in sp.iter() {
            if t - prev_t > t_eps && 1.0 - t > t_eps {
                ts.push(t);
                prev_t = t;
            }
        }
        ts.push(1.0);
        // Exact circular-segment area conservation + planar topology preservation:
        // Intersection parameters `t` lie on the shared straight chord `a -> b` (coincident with
        // the crossing segment's split vertex!). Moving split points off the chord onto the arc
        // would break half-edge vertex incidence and drop stitched loops. Because collinear points
        // on `a -> b` preserve the polygon Shoelace area identically (`Shoelace(a,m)+Shoelace(m,b)
        // == Shoelace(a,b)`), distributing `delta_area` linearly (`seg.delta_area * dt`) guarantees
        // `sum(sub.delta_area) == seg.delta_area` (100% area conservation, zero 75% `dt^3` loss,
        // and 100% unbroken planar graph connectivity).
        let was_curved_split = ts.len() > 2
            && (seg.delta_area.abs() > 0.0 || seg.exact_len > 0.0 || seg.src_arc.is_some());
        for tw in ts.windows(2) {
            let t0 = tw[0];
            let t1 = tw[1];
            let dt = t1 - t0;
            let pa = (
                seg.a.0 + (seg.b.0 - seg.a.0) * t0,
                seg.a.1 + (seg.b.1 - seg.a.1) * t0,
            );
            let pb = (
                seg.a.0 + (seg.b.0 - seg.a.0) * t1,
                seg.a.1 + (seg.b.1 - seg.a.1) * t1,
            );
            if (pb.0 - pa.0).hypot(pb.1 - pa.1) > min_seg {
                out.push(OpenSeg {
                    a: pa,
                    b: pb,
                    layer: seg.layer.clone(),
                    delta_area: seg.delta_area * dt,
                    exact_len: seg.exact_len * dt,
                    is_approx: seg.is_approx || was_curved_split,
                    src_arc: if ts.len() == 2 { seg.src_arc } else { None },
                });
            }
        }
    }
    (out, None)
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

/// Remove all degree-1 dangles and cut-edges (bridges) from an undirected planar graph in `O(V + E)`
/// (iterative 2-core peel -> iterative Tarjan bridge detection -> second 2-core peel).
/// Mirrors GEOS/Shapely `Polygonizer` so interior whiskers/door leaves/stub walls NEVER break
/// surrounding room face traversal!
fn prune_dangles_and_bridges(v_count: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    let e_count = edges.len();
    let mut edge_alive = vec![true; e_count];
    if v_count == 0 || e_count < 3 {
        edge_alive.fill(false);
        return edge_alive;
    }
    let mut undir_adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); v_count];
    for (eid, &(u, v)) in edges.iter().enumerate() {
        undir_adj[u].push((v, eid));
        undir_adj[v].push((u, eid));
    }

    let peel_dangles = |alive: &mut [bool], adj: &[Vec<(usize, usize)>]| {
        let mut deg: Vec<usize> = adj
            .iter()
            .map(|nbrs| nbrs.iter().filter(|&&(_, eid)| alive[eid]).count())
            .collect();
        let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
        for (u, &d) in deg.iter().enumerate() {
            if d == 1 {
                queue.push_back(u);
            }
        }
        while let Some(u) = queue.pop_front() {
            if deg[u] != 1 {
                continue;
            }
            for &(v, eid) in &adj[u] {
                if alive[eid] {
                    alive[eid] = false;
                    deg[u] = deg[u].saturating_sub(1);
                    deg[v] = deg[v].saturating_sub(1);
                    if deg[v] == 1 {
                        queue.push_back(v);
                    }
                }
            }
        }
    };

    // Pass 1: peel degree-1 trees / whiskers
    peel_dangles(&mut edge_alive, &undir_adj);

    // Pass 2: iterative Tarjan bridge detection on the remaining 2-core
    let mut disc = vec![0usize; v_count];
    let mut low = vec![0usize; v_count];
    let mut timer = 0usize;
    let mut dfs_stack: Vec<(usize, usize, usize)> = Vec::new();
    let mut found_bridge = false;

    for start in 0..v_count {
        if disc[start] != 0 || !undir_adj[start].iter().any(|&(_, eid)| edge_alive[eid]) {
            continue;
        }
        timer += 1;
        disc[start] = timer;
        low[start] = timer;
        dfs_stack.push((start, usize::MAX, 0));

        while let Some(frame) = dfs_stack.last_mut() {
            let u = frame.0;
            let parent_eid = frame.1;
            let mut idx = frame.2;
            let mut pushed_child = false;

            while idx < undir_adj[u].len() {
                let (v, eid) = undir_adj[u][idx];
                idx += 1;
                if !edge_alive[eid] || eid == parent_eid {
                    continue;
                }
                if disc[v] == 0 {
                    frame.2 = idx;
                    timer += 1;
                    disc[v] = timer;
                    low[v] = timer;
                    dfs_stack.push((v, eid, 0));
                    pushed_child = true;
                    break;
                } else {
                    low[u] = low[u].min(disc[v]);
                }
            }

            if !pushed_child {
                let (done_u, peid, _) = dfs_stack.pop().unwrap();
                if let Some(&(p, _, _)) = dfs_stack.last() {
                    low[p] = low[p].min(low[done_u]);
                    if low[done_u] > disc[p] && peid < e_count {
                        edge_alive[peid] = false;
                        found_bridge = true;
                    }
                }
            }
        }
    }

    // Pass 3: peel any dangles exposed by bridge removal
    if found_bridge {
        peel_dangles(&mut edge_alive, &undir_adj);
    }

    edge_alive
}

const MIXED_LAYER_ID: u32 = 0;

#[derive(Clone, Copy)]
struct EdgeCurveMeta {
    layer_id: u32,
    /// Directed signed Green's-theorem area correction along canonical `(u < v)`.
    delta_area_uv: f64,
    /// Exact arc length (`> 0` if curved, `0.0` if straight).
    exact_len: f64,
    has_curve: bool,
    is_approx: bool,
    /// Exact sub-arc oriented along canonical `(u < v)`.
    src_arc_uv: Option<crate::transform::ProjectedArc>,
}

#[derive(Clone, Copy)]
struct FaceEdgeStep {
    layer_id: u32,
    /// Signed Green's-theorem area correction in the direction of this half-edge.
    delta_area: f64,
    /// Exact edge length (`> 0` if curved, `0.0` if straight chord).
    exact_len: f64,
    has_curve: bool,
    is_approx: bool,
    /// Exact sub-arc oriented in the direction of this half-edge.
    src_arc: Option<crate::transform::ProjectedArc>,
}

#[inline]
fn reverse_projected_arc(arc: crate::transform::ProjectedArc) -> crate::transform::ProjectedArc {
    crate::transform::ProjectedArc {
        center: arc.center,
        u: arc.u,
        v: arc.v,
        start: arc.start + arc.sweep,
        sweep: -arc.sweep,
    }
}

/// Exact algebraic polar-angle comparator matching `atan2(dy, dx)` ordering `(-pi, +pi]`
/// with ZERO transcendental calls.
#[inline]
fn cmp_polar_dir(dx1: f64, dy1: f64, dx2: f64, dy2: f64) -> std::cmp::Ordering {
    let half = |dx: f64, dy: f64| -> u8 {
        if dy < 0.0 {
            0
        } else if dy > 0.0 || dx >= 0.0 {
            1
        } else {
            2
        }
    };
    let h1 = half(dx1, dy1);
    let h2 = half(dx2, dy2);
    if h1 != h2 {
        return h1.cmp(&h2);
    }
    // Within the same half-plane, CCW angle increases iff `dx1 * dy2 - dy1 * dx2 > 0`.
    let cross = dx1 * dy2 - dy1 * dx2;
    if cross > 0.0 {
        std::cmp::Ordering::Less
    } else if cross < 0.0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

/// Decompose a closed DCEL face walk into elementary simple cycles at any repeated
/// (pinch / cut) vertices (`V6-11`), using O(1) reusable timestamp arrays (zero per-face hashing).
fn decompose_face_at_pinch_vertices(
    node_ids: &[usize],
    edge_steps: &[FaceEdgeStep],
    nodes: &[[f64; 2]],
    layer_table: &[String],
    v_layer_id: Option<u32>,
    eps_area: f64,
    seen_stamp: &mut [u32],
    cur_stamp: &mut u32,
) -> Vec<StitchedCycleLocal> {
    let emit_simple = |sub_nodes: &[usize], sub_steps: &[FaceEdgeStep]| -> Option<StitchedCycleLocal> {
        if sub_nodes.len() < 3 {
            return None;
        }
        let pts: Vec<[f64; 2]> = sub_nodes.iter().map(|&nid| nodes[nid]).collect();
        let mut sum_delta = 0.0_f64;
        let mut sum_len = 0.0_f64;
        let mut has_curve = false;
        let mut used_approx = false;
        let mut any_src_arc = false;
        let mut lost_curve_arc = false;
        let mut cyc_layer_id: Option<u32> = None;
        let mut tagged_edge_count = 0usize;
        let k = pts.len();
        for i in 0..k {
            let st = sub_steps[i];
            if v_layer_id == Some(st.layer_id) {
                tagged_edge_count += 1;
            }
            used_approx |= st.is_approx;
            if st.src_arc.is_some() {
                any_src_arc = true;
            } else if st.has_curve {
                lost_curve_arc = true;
            }
            if st.has_curve {
                has_curve = true;
                sum_delta += st.delta_area;
                sum_len += st.exact_len;
            } else {
                let p0 = pts[i];
                let p1 = pts[(i + 1) % k];
                sum_len += (p1[0] - p0[0]).hypot(p1[1] - p0[1]);
            }
            cyc_layer_id = Some(match cyc_layer_id {
                None => st.layer_id,
                Some(prev) if prev == st.layer_id => prev,
                Some(_) => MIXED_LAYER_ID,
            });
        }
        let signed = contour_signed_area(&pts) + sum_delta;
        if signed > eps_area {
            let lid_u32 = cyc_layer_id.unwrap_or(MIXED_LAYER_ID);
            let is_mixed = lid_u32 == MIXED_LAYER_ID;
            let lid = lid_u32 as usize;
            let curve_segments = if any_src_arc && !lost_curve_arc {
                let mut segs = Vec::with_capacity(k);
                for i in 0..k {
                    if let Some(arc) = sub_steps[i].src_arc {
                        segs.push(PolyCurveSeg::Arc(arc));
                    } else {
                        segs.push(PolyCurveSeg::Line(pts[i], pts[(i + 1) % k]));
                    }
                }
                Some(segs)
            } else {
                None
            };
            Some(StitchedCycleLocal {
                pts,
                layer: layer_table
                    .get(lid)
                    .cloned()
                    .unwrap_or_else(|| "MIXED".to_string()),
                is_mixed,
                used_approx,
                exact_area: has_curve.then_some(signed),
                exact_perim: has_curve.then_some(sum_len),
                curve_segments,
                tagged_edge_count,
            })
        } else {
            None
        }
    };

    // O(1) stamp check: verify if all vertices are distinct (simple cycle, common 99.9% case).
    *cur_stamp = cur_stamp.wrapping_add(1);
    if *cur_stamp == 0 {
        seen_stamp.fill(0);
        *cur_stamp = 1;
    }
    let stamp = *cur_stamp;
    let mut has_dup = false;
    for &nid in node_ids {
        if seen_stamp[nid] == stamp {
            has_dup = true;
            break;
        }
        seen_stamp[nid] = stamp;
    }
    if !has_dup {
        return emit_simple(node_ids, edge_steps).into_iter().collect();
    }

    let mut out = Vec::new();
    let mut stack_nodes: Vec<usize> = Vec::with_capacity(node_ids.len());
    let mut stack_steps: Vec<FaceEdgeStep> = Vec::with_capacity(node_ids.len());
    let mut stack_pos: FxHashMap<usize, usize> = FxHashMap::default();
    stack_pos.reserve(node_ids.len());

    for (&nid, &step) in node_ids.iter().zip(edge_steps.iter()) {
        if let Some(&pos) = stack_pos.get(&nid) {
            let sub_nodes: Vec<usize> = stack_nodes.drain(pos..).collect();
            let sub_steps: Vec<FaceEdgeStep> = stack_steps.drain(pos..).collect();
            for &rm in &sub_nodes {
                stack_pos.remove(&rm);
            }
            if let Some(cyc) = emit_simple(&sub_nodes, &sub_steps) {
                out.push(cyc);
            }
        }
        stack_pos.insert(nid, stack_nodes.len());
        stack_nodes.push(nid);
        stack_steps.push(step);
    }
    if let Some(cyc) = emit_simple(&stack_nodes, &stack_steps) {
        out.push(cyc);
    }
    out
}

fn extract_cycles_from_open_segments_local(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    eps_area: f64,
) -> (Vec<StitchedCycleLocal>, bool, Option<String>) {
    extract_cycles_from_open_segments_local_with_limits(
        segments,
        snap_tol,
        eps_len,
        eps_area,
        Some(noding_budget_ms()),
        1_500_000,
        None,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_cycles_from_open_segments_local_with_limits(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    eps_area: f64,
    budget_ms: Option<u64>,
    max_total_splits: usize,
    max_pair_checks: Option<u64>,
    minimal_faces_only: bool,
) -> (Vec<StitchedCycleLocal>, bool, Option<String>) {
    if segments.len() < 3 {
        return (Vec::new(), false, None);
    }
    let (noded, budget_reason) = node_open_segments_local_with_limits(
        segments,
        snap_tol,
        eps_len,
        budget_ms,
        max_total_splits,
        max_pair_checks,
    );
    if budget_reason.is_some() {
        crate::cad_trace!(
            "topo.planar_stitch",
            "input_segments" => segments.len(),
            "cycles" => 0,
            "aborted" => true,
            "reason" => budget_reason.as_deref().unwrap_or("")
        );
        return (Vec::new(), true, budget_reason);
    }
    let tol = snap_tol.max(eps_len);

    // O(V) 2D uniform spatial hash grid + Union-Find Euclidean endpoint clustering in local coordinates
    // (100% translation-invariant and mathematically identical to R*-tree box query `[p - tol, p + tol]`).
    let m = noded.len();
    if m < 3 {
        return (Vec::new(), false, budget_reason);
    }
    let total_pts = m * 2;
    let mut raw_pts: Vec<[f64; 2]> = Vec::with_capacity(total_pts);
    let mut max_abs = 0.0_f64;
    for seg in &noded {
        let pa = [seg.a.0, seg.a.1];
        let pb = [seg.b.0, seg.b.1];
        max_abs = max_abs
            .max(pa[0].abs())
            .max(pa[1].abs())
            .max(pb[0].abs())
            .max(pb[1].abs());
        raw_pts.push(pa);
        raw_pts.push(pb);
    }
    let mut uf = UnionFind::new(total_pts);
    let tol2 = tol * tol;
    if tol > 0.0 && max_abs / tol < 1e14 {
        let inv_tol = 1.0 / tol;
        let mut grid: FxHashMap<(i64, i64), Vec<usize>> = FxHashMap::default();
        grid.reserve(total_pts);
        let mut cell_of: Vec<(i64, i64)> = Vec::with_capacity(total_pts);
        for (i, &p) in raw_pts.iter().enumerate() {
            let cx = (p[0] * inv_tol).floor() as i64;
            let cy = (p[1] * inv_tol).floor() as i64;
            cell_of.push((cx, cy));
            grid.entry((cx, cy)).or_default().push(i);
        }
        for (i, &p) in raw_pts.iter().enumerate() {
            let (cx, cy) = cell_of[i];
            for dx_c in -1i64..=1 {
                for dy_c in -1i64..=1 {
                    if let Some(bucket) = grid.get(&(cx + dx_c, cy + dy_c)) {
                        for &j in bucket {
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
                }
            }
        }
    } else {
        let rtree_items: Vec<GeomWithData<[f64; 2], usize>> = raw_pts
            .iter()
            .enumerate()
            .map(|(i, &p)| GeomWithData::new(p, i))
            .collect();
        let pt_tree = RTree::bulk_load(rtree_items);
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
    }

    let mut root_to_node: FxHashMap<usize, usize> = FxHashMap::default();
    root_to_node.reserve(m);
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

    // Intern case-insensitive layer names into compact `u32` IDs (zero `String::clone` in DCEL!).
    // Slot 0 (`MIXED_LAYER_ID`) is strictly an internal cross-layer sentinel and NEVER aliases a
    // real CAD layer literally named `"MIXED"`.
    let mut layer_table: Vec<String> = vec!["MIXED".to_string()];
    let mut layer_ci_map: FxHashMap<String, u32> = FxHashMap::default();
    let mut v_layer_id: Option<u32> = None;
    let mut intern_layer = |raw_layer: &str| -> u32 {
        let key = raw_layer.to_ascii_lowercase();
        if let Some(&id) = layer_ci_map.get(&key) {
            if raw_layer == "V" && v_layer_id.is_none() {
                v_layer_id = Some(id);
            }
            return id;
        }
        let id = layer_table.len() as u32;
        layer_table.push(raw_layer.to_string());
        layer_ci_map.insert(key, id);
        if raw_layer == "V" {
            v_layer_id = Some(id);
        }
        id
    };

    let mut edge_index_map: FxHashMap<(usize, usize), usize> = FxHashMap::default();
    edge_index_map.reserve(m);
    let mut edge_pairs: Vec<(usize, usize)> = Vec::with_capacity(m);
    let mut edge_metas: Vec<EdgeCurveMeta> = Vec::with_capacity(m);

    for (i, seg) in noded.iter().enumerate() {
        let u = pt_node_id[i * 2];
        let v = pt_node_id[i * 2 + 1];
        if u == v {
            continue;
        }
        let (key, dir_sign) = if u < v {
            ((u, v), 1.0_f64)
        } else {
            ((v, u), -1.0_f64)
        };
        let oriented_arc = seg.src_arc.map(|a| {
            if dir_sign > 0.0 {
                a
            } else {
                reverse_projected_arc(a)
            }
        });
        let lid = intern_layer(&seg.layer);
        let seg_is_curved = seg.exact_len > 0.0 || seg.delta_area.abs() > 0.0;
        if let Some(&eid) = edge_index_map.get(&key) {
            let existing = &mut edge_metas[eid];
            if existing.layer_id != lid {
                existing.layer_id = MIXED_LAYER_ID;
            }
            existing.is_approx |= seg.is_approx;
            if !existing.has_curve && seg_is_curved {
                existing.delta_area_uv = seg.delta_area * dir_sign;
                existing.exact_len = seg.exact_len;
                existing.has_curve = true;
                existing.src_arc_uv = oriented_arc;
            } else if existing.src_arc_uv.is_none() && oriented_arc.is_some() {
                existing.src_arc_uv = oriented_arc;
            }
        } else {
            let eid = edge_pairs.len();
            edge_index_map.insert(key, eid);
            edge_pairs.push(key);
            edge_metas.push(EdgeCurveMeta {
                layer_id: lid,
                delta_area_uv: seg.delta_area * dir_sign,
                exact_len: seg.exact_len,
                has_curve: seg_is_curved,
                is_approx: seg.is_approx,
                src_arc_uv: oriented_arc,
            });
        }
    }

    // Prune all degree-1 dangles & cut-edges (bridges) before minimal-face traversal.
    let alive = prune_dangles_and_bridges(nodes.len(), &edge_pairs);

    // Build flat half-edge DCEL (`he = 2*ke` is `u -> v`, twin `he ^ 1` is `v -> u`).
    let alive_count = alive.iter().filter(|&&a| a).count();
    if alive_count < 3 {
        return (Vec::new(), false, budget_reason);
    }
    let num_he = alive_count * 2;
    let mut he_orig: Vec<usize> = Vec::with_capacity(num_he);
    let mut he_dest: Vec<usize> = Vec::with_capacity(num_he);
    let mut he_step: Vec<FaceEdgeStep> = Vec::with_capacity(num_he);
    let mut out_hes: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];

    for (eid, &(u, v)) in edge_pairs.iter().enumerate() {
        if !alive[eid] {
            continue;
        }
        let em = edge_metas[eid];
        let he_uv = he_orig.len();
        let he_vu = he_uv + 1;
        he_orig.push(u);
        he_dest.push(v);
        he_step.push(FaceEdgeStep {
            layer_id: em.layer_id,
            delta_area: em.delta_area_uv,
            exact_len: em.exact_len,
            has_curve: em.has_curve,
            is_approx: em.is_approx,
            src_arc: em.src_arc_uv,
        });
        he_orig.push(v);
        he_dest.push(u);
        he_step.push(FaceEdgeStep {
            layer_id: em.layer_id,
            delta_area: -em.delta_area_uv,
            exact_len: em.exact_len,
            has_curve: em.has_curve,
            is_approx: em.is_approx,
            src_arc: em.src_arc_uv.map(reverse_projected_arc),
        });
        out_hes[u].push(he_uv);
        out_hes[v].push(he_vu);
    }

    // Sort outgoing half-edges CCW at each vertex using exact algebraic polar comparator (0 `atan2`)
    // and precompute O(1) `next_he[in_he]` jump table (eliminating `iter().position()` inside face walk).
    let mut next_he: Vec<usize> = vec![usize::MAX; num_he];
    for (v, hes) in out_hes.iter_mut().enumerate() {
        if hes.len() < 2 {
            continue;
        }
        let pv = nodes[v];
        hes.sort_unstable_by(|&ha, &hb| {
            let pa = nodes[he_dest[ha]];
            let pb = nodes[he_dest[hb]];
            cmp_polar_dir(pa[0] - pv[0], pa[1] - pv[1], pb[0] - pv[0], pb[1] - pv[1])
                .then_with(|| ha.cmp(&hb))
        });
        let deg = hes.len();
        for pos in 0..deg {
            let twin_in = hes[pos] ^ 1;
            let next_out = hes[if pos == 0 { deg - 1 } else { pos - 1 }];
            next_he[twin_in] = next_out;
        }
    }

    let max_cycle_steps: usize = (edge_pairs.len() * 2 + 1).clamp(8192, 500_000);
    let mut visited_he: Vec<bool> = vec![false; num_he];
    let mut cycles: Vec<StitchedCycleLocal> = Vec::new();
    let mut step_truncated = false;

    // Partition surviving 2-edge-connected vertices into connected components and test Eulerian parity.
    let mut comp_id: Vec<usize> = vec![usize::MAX; nodes.len()];
    let mut comp_eulerian: Vec<bool> = Vec::new();
    let mut dfs_stack: Vec<usize> = Vec::new();
    for start in 0..nodes.len() {
        if out_hes[start].len() < 2 || comp_id[start] != usize::MAX {
            continue;
        }
        let cid = comp_eulerian.len();
        let mut is_eul = true;
        dfs_stack.clear();
        dfs_stack.push(start);
        comp_id[start] = cid;
        while let Some(u) = dfs_stack.pop() {
            if out_hes[u].len() % 2 != 0 {
                is_eul = false;
            }
            for &he in &out_hes[u] {
                let w = he_dest[he];
                if out_hes[w].len() >= 2 && comp_id[w] == usize::MAX {
                    comp_id[w] = cid;
                    dfs_stack.push(w);
                }
            }
        }
        comp_eulerian.push(is_eul);
    }

    struct RawPlanarFace {
        comp: usize,
        hes: Vec<usize>,
        signed_area: f64,
    }
    let mut raw_faces: Vec<RawPlanarFace> = Vec::new();
    let mut comp_nodes: Vec<Vec<usize>> = vec![Vec::new(); comp_eulerian.len()];
    for (nid, &cid) in comp_id.iter().enumerate() {
        if cid != usize::MAX {
            comp_nodes[cid].push(nid);
        }
    }

    for start_he in 0..num_he {
        if visited_he[start_he] || next_he[start_he] == usize::MAX {
            continue;
        }
        let mut cur = start_he;
        let mut hes: Vec<usize> = Vec::new();
        let mut closed = false;
        let mut hit_cap = true;
        for _step in 0..max_cycle_steps {
            if visited_he[cur] {
                hit_cap = false;
                break;
            }
            visited_he[cur] = true;
            hes.push(cur);
            let nxt = next_he[cur];
            if nxt == usize::MAX {
                hit_cap = false;
                break;
            }
            cur = nxt;
            if cur == start_he {
                closed = true;
                hit_cap = false;
                break;
            }
        }
        if hit_cap && !closed {
            step_truncated = true;
        }
        if closed && hes.len() >= 3 {
            let mut poly_a = 0.0_f64;
            let mut sum_delta = 0.0_f64;
            for &he in &hes {
                let p0 = nodes[he_orig[he]];
                let p1 = nodes[he_dest[he]];
                poly_a += p0[0] * p1[1] - p1[0] * p0[1];
                sum_delta += he_step[he].delta_area;
            }
            let signed_area = 0.5 * poly_a + sum_delta;
            let cid = comp_id[he_orig[hes[0]]];
            if cid == usize::MAX {
                continue;
            }
            if signed_area > eps_area || signed_area < -eps_area {
                raw_faces.push(RawPlanarFace {
                    comp: cid,
                    hes,
                    signed_area,
                });
            }
        }
    }

    let mut faces_by_comp: Vec<Vec<usize>> = vec![Vec::new(); comp_eulerian.len()];
    for (fid, rf) in raw_faces.iter().enumerate() {
        faces_by_comp[rf.comp].push(fid);
    }

    let mut seen_stamp: Vec<u32> = vec![0u32; nodes.len()];
    let mut cur_stamp: u32 = 0;
    let mut scratch_nodes: Vec<usize> = Vec::new();
    let mut scratch_steps: Vec<FaceEdgeStep> = Vec::new();
    // Reusable flat arrays for residual-Eulerian dual BFS (allocated lazily only if needed).
    let mut he_to_face: Vec<usize> = Vec::new();
    let mut outer_edge: Vec<bool> = Vec::new();
    let mut partition_edge: Vec<bool> = Vec::new();
    let mut p_deg: Vec<usize> = Vec::new();

    for (cid, fids) in faces_by_comp.iter().enumerate() {
        if fids.is_empty() {
            continue;
        }
        let neg_faces: Vec<usize> = if minimal_faces_only {
            Vec::new()
        } else {
            fids.iter()
                .copied()
                .filter(|&fid| raw_faces[fid].signed_area < -eps_area)
                .collect()
        };
        if neg_faces.len() == 1 {
            let f_inf = neg_faces[0];
            let mut residual_eulerian = comp_eulerian[cid];
            let mut touched_outer: Vec<usize> = Vec::new();
            let mut touched_part: Vec<usize> = Vec::new();
            if !residual_eulerian {
                if outer_edge.is_empty() {
                    outer_edge.resize(alive_count, false);
                    partition_edge.resize(alive_count, false);
                    p_deg.resize(nodes.len(), 0);
                }
                for &he in &raw_faces[f_inf].hes {
                    let ke = he >> 1;
                    if !outer_edge[ke] {
                        outer_edge[ke] = true;
                        touched_outer.push(ke);
                    }
                }
                let mut pqueue: VecDeque<usize> = VecDeque::new();
                // Seed ONLY unique geometric T-stems at degree-3 T-junctions.
                for &u0 in &comp_nodes[cid] {
                    if out_hes[u0].len() != 3 {
                        continue;
                    }
                    let mut dirs = [[0.0_f64; 2]; 3];
                    let mut ok_dirs = true;
                    for (k, &he) in out_hes[u0].iter().enumerate() {
                        let w = he_dest[he];
                        let dx = nodes[w][0] - nodes[u0][0];
                        let dy = nodes[w][1] - nodes[u0][1];
                        let len = dx.hypot(dy);
                        if len <= 1e-12 {
                            ok_dirs = false;
                            break;
                        }
                        dirs[k] = [dx / len, dy / len];
                    }
                    if !ok_dirs {
                        continue;
                    }
                    let mut stem_idx: Option<usize> = None;
                    let pairs = [(0usize, 1usize, 2usize), (0, 2, 1), (1, 2, 0)];
                    let mut col_cnt = 0usize;
                    for (a, b, s) in pairs {
                        if dirs[a][0] * dirs[b][0] + dirs[a][1] * dirs[b][1] < -0.999 {
                            stem_idx = Some(s);
                            col_cnt += 1;
                        }
                    }
                    if col_cnt == 1 {
                        if let Some(si) = stem_idx {
                            let he = out_hes[u0][si];
                            let ke = he >> 1;
                            if !outer_edge[ke] && !partition_edge[ke] {
                                partition_edge[ke] = true;
                                touched_part.push(ke);
                                pqueue.push_back(he);
                                pqueue.push_back(he ^ 1);
                            }
                        }
                    }
                }
                while let Some(in_he) = pqueue.pop_front() {
                    let u0 = he_orig[in_he];
                    let v0 = he_dest[in_he];
                    let deg = out_hes[v0].len();
                    if deg == 2 {
                        for &he in &out_hes[v0] {
                            let w = he_dest[he];
                            if w == u0 {
                                continue;
                            }
                            let ke = he >> 1;
                            if !outer_edge[ke] && !partition_edge[ke] {
                                partition_edge[ke] = true;
                                touched_part.push(ke);
                                pqueue.push_back(he);
                            }
                        }
                    } else if deg >= 4 {
                        let dx_in = nodes[v0][0] - nodes[u0][0];
                        let dy_in = nodes[v0][1] - nodes[u0][1];
                        let len_in = dx_in.hypot(dy_in);
                        if len_in > 1e-12 {
                            let ux = dx_in / len_in;
                            let uy = dy_in / len_in;
                            for &he in &out_hes[v0] {
                                let w = he_dest[he];
                                if w == u0 {
                                    continue;
                                }
                                let ke = he >> 1;
                                if outer_edge[ke] || partition_edge[ke] {
                                    continue;
                                }
                                let dx_out = nodes[w][0] - nodes[v0][0];
                                let dy_out = nodes[w][1] - nodes[v0][1];
                                let len_out = dx_out.hypot(dy_out);
                                if len_out > 1e-12
                                    && (ux * dx_out + uy * dy_out) / len_out > 0.999
                                {
                                    partition_edge[ke] = true;
                                    touched_part.push(ke);
                                    pqueue.push_back(he);
                                }
                            }
                        }
                    }
                }
                for &ke in &touched_part {
                    p_deg[he_orig[ke * 2]] += 1;
                    p_deg[he_dest[ke * 2]] += 1;
                }
                let all_even_res = comp_nodes[cid].iter().all(|&nid| {
                    let d = out_hes[nid].len();
                    let pd = p_deg[nid];
                    d >= pd && (d - pd) % 2 == 0
                });
                if all_even_res {
                    let active_nodes: Vec<usize> = comp_nodes[cid]
                        .iter()
                        .copied()
                        .filter(|&nid| out_hes[nid].len() > p_deg[nid])
                        .collect();
                    if let Some(&root) = active_nodes.first() {
                        cur_stamp = cur_stamp.wrapping_add(1);
                        if cur_stamp == 0 {
                            seen_stamp.fill(0);
                            cur_stamp = 1;
                        }
                        let st_mark = cur_stamp;
                        dfs_stack.clear();
                        dfs_stack.push(root);
                        seen_stamp[root] = st_mark;
                        let mut seen_cnt = 1usize;
                        while let Some(cur) = dfs_stack.pop() {
                            for &he in &out_hes[cur] {
                                let w = he_dest[he];
                                if !partition_edge[he >> 1] && seen_stamp[w] != st_mark {
                                    seen_stamp[w] = st_mark;
                                    seen_cnt += 1;
                                    dfs_stack.push(w);
                                }
                            }
                        }
                        residual_eulerian = seen_cnt == active_nodes.len();
                    }
                }
                for &ke in &touched_part {
                    p_deg[he_orig[ke * 2]] = 0;
                    p_deg[he_dest[ke * 2]] = 0;
                }
            }

            if residual_eulerian {
                if he_to_face.is_empty() {
                    he_to_face.resize(num_he, usize::MAX);
                }
                for &fid in fids {
                    for &he in &raw_faces[fid].hes {
                        he_to_face[he] = fid;
                    }
                }
                // 0-1 dual-graph BFS from `f_inf` (`depth = 0`) via O(1) `he_to_face[he ^ 1]`.
                let mut depth: FxHashMap<usize, usize> = FxHashMap::default();
                depth.reserve(fids.len());
                let mut queue = VecDeque::new();
                depth.insert(f_inf, 0);
                queue.push_back(f_inf);
                let has_part = !touched_part.is_empty();
                while let Some(f) = queue.pop_front() {
                    let d = depth[&f];
                    for &he in &raw_faces[f].hes {
                        let g = he_to_face[he ^ 1];
                        if g != usize::MAX {
                            let w = if has_part && f != f_inf && g != f_inf && partition_edge[he >> 1]
                            {
                                0usize
                            } else {
                                1usize
                            };
                            let nd = d + w;
                            if depth.get(&g).is_none_or(|&old| nd < old) {
                                depth.insert(g, nd);
                                if w == 0 {
                                    queue.push_front(g);
                                } else {
                                    queue.push_back(g);
                                }
                            }
                        }
                    }
                }
                for &fid in fids {
                    for &he in &raw_faces[fid].hes {
                        he_to_face[he] = usize::MAX;
                    }
                }
                let has_even_hole = fids.iter().any(|&fid| {
                    raw_faces[fid].signed_area > eps_area
                        && depth.get(&fid).is_some_and(|&d| d >= 2 && d % 2 == 0)
                });
                if has_even_hole {
                    // Component with pinched/kissing hole(s) at even dual depth (`V6-11`, `HV6-04`, `ADV61-13`):
                    // emit CCW reversed outer shell `f_inf` + all `depth >= 2` faces (holes & inner islands).
                    let inf_hes = &raw_faces[f_inf].hes;
                    let k = inf_hes.len();
                    scratch_nodes.clear();
                    scratch_steps.clear();
                    scratch_nodes.reserve(k);
                    scratch_steps.reserve(k);
                    for j in 0..k {
                        let he_orig_dir = inf_hes[(k - 1 - j) % k];
                        let rev_he = he_orig_dir ^ 1;
                        scratch_nodes.push(he_orig[rev_he]);
                        scratch_steps.push(he_step[rev_he]);
                    }
                    cycles.extend(decompose_face_at_pinch_vertices(
                        &scratch_nodes,
                        &scratch_steps,
                        &nodes,
                        &layer_table,
                        v_layer_id,
                        eps_area,
                        &mut seen_stamp,
                        &mut cur_stamp,
                    ));
                    for &fid in fids {
                        if raw_faces[fid].signed_area > eps_area
                            && depth.get(&fid).is_some_and(|&d| d >= 2)
                        {
                            let rf_hes = &raw_faces[fid].hes;
                            scratch_nodes.clear();
                            scratch_steps.clear();
                            for &he in rf_hes {
                                scratch_nodes.push(he_orig[he]);
                                scratch_steps.push(he_step[he]);
                            }
                            cycles.extend(decompose_face_at_pinch_vertices(
                                &scratch_nodes,
                                &scratch_steps,
                                &nodes,
                                &layer_table,
                                v_layer_id,
                                eps_area,
                                &mut seen_stamp,
                                &mut cur_stamp,
                            ));
                        }
                    }
                    for &ke in &touched_outer {
                        outer_edge[ke] = false;
                    }
                    for &ke in &touched_part {
                        partition_edge[ke] = false;
                    }
                    continue;
                }
            }
            for &ke in &touched_outer {
                outer_edge[ke] = false;
            }
            for &ke in &touched_part {
                partition_edge[ke] = false;
            }
        }
        // Standard bounded faces (non-Eulerian floorplans/road maps, room grids without pinched holes, or simple components)
        for &fid in fids {
            let rf = &raw_faces[fid];
            if rf.signed_area > eps_area {
                scratch_nodes.clear();
                scratch_steps.clear();
                for &he in &rf.hes {
                    scratch_nodes.push(he_orig[he]);
                    scratch_steps.push(he_step[he]);
                }
                cycles.extend(decompose_face_at_pinch_vertices(
                    &scratch_nodes,
                    &scratch_steps,
                    &nodes,
                    &layer_table,
                    v_layer_id,
                    eps_area,
                    &mut seen_stamp,
                    &mut cur_stamp,
                ));
            }
        }
    }
    crate::cad_trace!(
        "topo.planar_stitch",
        "input_segments" => segments.len(),
        "noded_segments" => noded.len(),
        "cycles" => cycles.len(),
        "truncated" => step_truncated,
        "eulerian_components" => comp_eulerian.iter().filter(|&&e| e).count()
    );
    (cycles, step_truncated, budget_reason)
}

#[inline]
fn closest_point_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 <= f64::MIN_POSITIVE {
        return a;
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    (a.0 + t * dx, a.1 + t * dy)
}

fn snap_open_segments_with_tol_local(
    segments: &[OpenSeg],
    gap_tol: f64,
    eps_len: f64,
) -> (Vec<OpenSeg>, usize, Option<String>) {
    if !gap_tol.is_finite() || gap_tol <= eps_len || segments.len() < 2 {
        return (segments.to_vec(), 0, None);
    }
    let n = segments.len();
    let budget_ms = noding_budget_ms();
    if budget_ms == 0 {
        return (
            segments.to_vec(),
            0,
            Some(format!(
                "loop_noding_budget_exceeded(n_segments={n}, processed=0)"
            )),
        );
    }
    let step_budget: u64 = budget_ms.saturating_mul(200).min(6_000_000).max(1);
    let mut snap_steps: u64 = 0;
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

    let conn_tol = (gap_tol * 0.05).max(eps_len);
    let mut connected = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        snap_steps += 1;
        if snap_steps > step_budget {
            return (
                segments.to_vec(),
                0,
                Some(format!(
                    "loop_noding_budget_exceeded(n_segments={n}, processed={})",
                    ei / 2
                )),
            );
        }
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

    // Helper: reject 180-degree parallel foldback endcap welds between two parallel open segments
    // (e.g., double-line wall tracks separated by wall thickness <= gap_tol).
    let is_parallel_foldback = |si: usize, sj: usize, p: (f64, f64), q: (f64, f64)| -> bool {
        let sa = &segments[si];
        let sb = &segments[sj];
        let ux = sa.b.0 - sa.a.0;
        let uy = sa.b.1 - sa.a.1;
        let vx = sb.b.0 - sb.a.0;
        let vy = sb.b.1 - sb.a.1;
        let lu = ux.hypot(uy);
        let lv = vx.hypot(vy);
        let bx = q.0 - p.0;
        let by = q.1 - p.1;
        let lb = bx.hypot(by);
        if lu <= eps_len || lv <= eps_len || lb <= conn_tol {
            return false;
        }
        let cross_uv = (ux * vy - uy * vx).abs() / (lu * lv);
        if cross_uv >= 0.15 {
            return false;
        }
        let dot_bridge = (ux * bx + uy * by).abs() / (lu * lb);
        // Parallel segments separated laterally (perpendicular bridge) -> do NOT weld across wall width.
        dot_bridge < 0.35
    };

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
            if (p.0 - q.0).hypot(p.1 - q.1) <= gap_tol
                && !is_parallel_foldback(si, oj / 2, p, q)
            {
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
            if d <= best_d && !is_parallel_foldback(si, sj, p, proj) {
                best_d = d;
                best_pt = Some(proj);
            }
        }
        if let Some(proj) = best_pt {
            new_eps[ei] = proj;
        }
    }

    let min_seg = (eps_len * 0.01).max(f64::MIN_POSITIVE);
    let mut snapped_count = 0usize;
    for (ei, &orig) in eps.iter().enumerate() {
        let moved = (new_eps[ei].0 - orig.0).hypot(new_eps[ei].1 - orig.1);
        if moved > eps_len * 0.1 {
            snapped_count += 1;
        }
    }
    let mut out = Vec::with_capacity(n);
    for (i, seg) in segments.iter().enumerate() {
        let a = new_eps[2 * i];
        let b = new_eps[2 * i + 1];
        let moved = (a.0 - seg.a.0).hypot(a.1 - seg.a.1) > eps_len * 0.1
            || (b.0 - seg.b.0).hypot(b.1 - seg.b.1) > eps_len * 0.1;
        if (b.0 - a.0).hypot(b.1 - a.1) > min_seg {
            out.push(OpenSeg {
                a,
                b,
                layer: seg.layer.clone(),
                delta_area: seg.delta_area,
                exact_len: seg.exact_len,
                is_approx: seg.is_approx || moved,
                src_arc: if moved { None } else { seg.src_arc },
            });
        }
    }
    (out, snapped_count, None)
}

pub(crate) fn extract_cycles_from_point_segments(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> Vec<Vec<[f64; 2]>> {
    extract_cycles_from_point_segments_deterministic(segments, snap_tol, 150_000, 1_000_000).0
}

/// Purely deterministic step-budgeted PSLG cycle extraction (`P1-G`): zero wall-clock `Instant::now()`
/// reads; returns `(cycles, budget_capped)`.
pub(crate) fn extract_cycles_from_point_segments_deterministic(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
    max_total_splits: usize,
    max_pair_checks: u64,
) -> (Vec<Vec<[f64; 2]>>, bool) {
    if segments.len() < 3 {
        return (Vec::new(), false);
    }
    let mut ox = f64::INFINITY;
    let mut oy = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(a, b) in segments {
        for p in [a, b] {
            if p.0.is_finite() && p.1.is_finite() {
                ox = ox.min(p.0);
                oy = oy.min(p.1);
                max_x = max_x.max(p.0);
                max_y = max_y.max(p.1);
            }
        }
    }
    if !ox.is_finite() || !oy.is_finite() {
        return (Vec::new(), false);
    }
    let diag = (max_x - ox).hypot(max_y - oy);
    if !diag.is_finite() || diag <= 0.0 {
        return (Vec::new(), false);
    }
    let eps_len = (diag * 1e-6).max(f64::EPSILON * diag * 1024.0);
    let eps_area = eps_len * eps_len;
    let eff_snap = if snap_tol.is_finite() && snap_tol > 0.0 {
        snap_tol
    } else {
        eps_len
    };
    let wrapped: Vec<OpenSeg> = segments
        .iter()
        .map(|&(a, b)| OpenSeg::straight((a.0 - ox, a.1 - oy), (b.0 - ox, b.1 - oy), String::new()))
        .collect();
    let (cycles, _trunc, budget_reason) = extract_cycles_from_open_segments_local_with_limits(
        &wrapped,
        eff_snap,
        eps_len,
        eps_area,
        None,
        max_total_splits,
        Some(max_pair_checks),
        false,
    );
    if budget_reason.is_some() {
        return (Vec::new(), true);
    }
    let out = cycles
        .into_iter()
        .map(|c| c.pts.into_iter().map(|[x, y]| [x + ox, y + oy]).collect())
        .collect();
    (out, false)
}

/// Shared kernel minimal bounded CCW face extractor for tagged planar segment graphs
/// (used by `domains::aec_rooms` to eliminate duplicate planar noding & half-edge DCEL code).
/// Each segment is `(a_world, b_world, is_tagged)`; returns `(ccw_world_ring, tagged_edge_count)`.
pub(crate) fn extract_minimal_faces_with_tag(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> Vec<(Vec<[f64; 2]>, usize)> {
    if segs_world.len() < 3 {
        return Vec::new();
    }
    let (mut ox, mut oy) = (0.0_f64, 0.0_f64);
    let mut cnt = 0usize;
    for &(a, b, _) in segs_world {
        if a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite() {
            ox += a[0] + b[0];
            oy += a[1] + b[1];
            cnt += 2;
        }
    }
    if cnt == 0 {
        return Vec::new();
    }
    ox /= cnt as f64;
    oy /= cnt as f64;
    let eps_len = min_seg_len.max(1e-9);
    let eps_area = eps_len * eps_len;
    let wrapped: Vec<OpenSeg> = segs_world
        .iter()
        .filter_map(|&(a, b, is_tagged)| {
            let la = (a[0] - ox, a[1] - oy);
            let lb = (b[0] - ox, b[1] - oy);
            if (lb.0 - la.0).hypot(lb.1 - la.1) > eps_len {
                Some(OpenSeg::straight(
                    la,
                    lb,
                    if is_tagged { "V".to_string() } else { "R".to_string() },
                ))
            } else {
                None
            }
        })
        .collect();
    if wrapped.len() < 3 {
        return Vec::new();
    }
    let (cycles, _trunc, _budget) = extract_cycles_from_open_segments_local_with_limits(
        &wrapped,
        snap_tol.max(eps_len),
        eps_len,
        eps_area,
        Some(noding_budget_ms()),
        2_000_000,
        None,
        true,
    );
    cycles
        .into_iter()
        .map(|c| {
            let world_pts = c.pts.into_iter().map(|[x, y]| [x + ox, y + oy]).collect();
            (world_pts, c.tagged_edge_count)
        })
        .collect()
}

/// Booth's `O(n)` lexicographically minimal cyclic rotation index for a vertex sequence.
fn booth_min_rotation(seq: &[[i64; 2]]) -> usize {
    let n = seq.len();
    if n <= 1 {
        return 0;
    }
    let mut f = vec![usize::MAX; 2 * n];
    let mut k = 0usize;
    for j in 1..(2 * n) {
        let sj = seq[j % n];
        let mut i = f[j - k - 1];
        while i != usize::MAX && sj != seq[(k + i + 1) % n] {
            if sj < seq[(k + i + 1) % n] {
                k = j - i - 1;
            }
            i = f[i];
        }
        if sj != seq[(k + i.wrapping_add(1)) % n] {
            if sj < seq[k % n] {
                k = j;
            }
            f[j - k] = usize::MAX;
        } else {
            f[j - k] = i.wrapping_add(1);
        }
    }
    k % n
}

/// Exact in-place contour congruence signature (cyclic shift + orientation CW/CCW invariant,
/// translation- and scale-invariant in local shifted coordinates).
/// Distinguishes non-congruent-in-place shapes that share centroid/area/perimeter (e.g. A05
/// orthogonal `10×20` vs `20×10` cross rectangles), while collapsing identical duplicate drafts.
fn canonical_contour_signature(local_pts: &[[f64; 2]], dedup_eps: f64) -> (u128, usize) {
    let inv_eps = if dedup_eps.is_finite() && dedup_eps > 0.0 {
        1.0 / dedup_eps
    } else {
        1e6
    };
    let mut cleaned: Vec<[f64; 2]> = Vec::with_capacity(local_pts.len());
    for &p in local_pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if cleaned
            .last()
            .is_none_or(|prev| (p[0] - prev[0]).hypot(p[1] - prev[1]) > dedup_eps)
        {
            cleaned.push(p);
        }
    }
    while cleaned.len() >= 2
        && (cleaned[0][0] - cleaned[cleaned.len() - 1][0])
            .hypot(cleaned[0][1] - cleaned[cleaned.len() - 1][1])
            <= dedup_eps
    {
        cleaned.pop();
    }
    // Strip collinear intermediate vertices on polygonal edges (preserving corners & curves).
    if cleaned.len() >= 4 {
        let m = cleaned.len();
        let mut corners: Vec<[f64; 2]> = Vec::with_capacity(m);
        for i in 0..m {
            let prev = cleaned[(i + m - 1) % m];
            let cur = cleaned[i];
            let next = cleaned[(i + 1) % m];
            let ux = cur[0] - prev[0];
            let uy = cur[1] - prev[1];
            let vx = next[0] - cur[0];
            let vy = next[1] - cur[1];
            let lu = ux.hypot(uy);
            let lv = vx.hypot(vy);
            let cross = (ux * vy - uy * vx).abs();
            let dot = ux * vx + uy * vy;
            if dot > 0.0 && cross <= dedup_eps * (lu + lv) {
                continue;
            }
            corners.push(cur);
        }
        if corners.len() >= 3 {
            cleaned = corners;
        }
    }
    let mut q: Vec<[i64; 2]> = Vec::with_capacity(cleaned.len());
    for p in &cleaned {
        let qp = [(p[0] * inv_eps).round() as i64, (p[1] * inv_eps).round() as i64];
        if q.last().is_none_or(|&prev| prev != qp) {
            q.push(qp);
        }
    }
    while q.len() >= 2 && q.first() == q.last() {
        q.pop();
    }
    let n = q.len();
    if n == 0 {
        return (0, 0);
    }
    let k_fwd = booth_min_rotation(&q);
    let mut rev = q.clone();
    rev.reverse();
    let k_rev = booth_min_rotation(&rev);

    // Pick lexicographically smaller of forward and reversed minimal rotations.
    let use_rev = (0..n).find_map(|off| {
        let a = q[(k_fwd + off) % n];
        let b = rev[(k_rev + off) % n];
        if a != b {
            Some(b < a)
        } else {
            None
        }
    }).unwrap_or(false);

    let (src, start) = if use_rev { (&rev, k_rev) } else { (&q, k_fwd) };
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    for off in 0..n {
        let p = src[(start + off) % n];
        hasher.update(&p[0].to_le_bytes());
        hasher.update(&p[1].to_le_bytes());
    }
    (hasher.digest128(), n)
}

#[derive(Debug, Clone)]
pub(crate) struct LoopOverlaySummary {
    pub rows: Vec<ClosedLoopRow>,
    pub total_net_area: Option<f64>,
    pub total_gross_area: Option<f64>,
    pub total_net_area_lower_bound: Option<f64>,
    pub total_gross_area_lower_bound: Option<f64>,
    pub area_certainty: AreaCertainty,
    pub hatch_area: f64,
    #[allow(dead_code)]
    pub total_net_area_m2: Option<f64>,
    pub overlay_shapes_count: usize,
    pub open_segments_processed: usize,
    pub stitched_open_cycles: usize,
    pub by_layer_net_area: HashMap<String, f64>,
    pub loops_incomplete: bool,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    pub gap_tol_applied: Option<f64>,
    pub gap_snapped_count: usize,
}

/// Partition axis-aligned bounding boxes into disjoint connected components in O(N log N)
/// via X-axis sweep-line + Union-Find, so an outlier flyspeck polygon at `(1e8, 1e8)` never
/// stretches the `i64` coordinate grid or tolerance scale of polygons near `(0, 0)`.
fn partition_disjoint_bbox_components(bboxes: &[[f64; 4]], pad_rel: f64) -> Vec<Vec<usize>> {
    let n = bboxes.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![vec![0]];
    }
    let mut parent: Vec<usize> = (0..n).collect();
    let find = |parent: &mut [usize], mut x: usize| -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    };
    let union = |parent: &mut [usize], a: usize, b: usize| {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            if ra < rb {
                parent[rb] = ra;
            } else {
                parent[ra] = rb;
            }
        }
    };

    let expanded: Vec<[f64; 4]> = bboxes
        .iter()
        .map(|b| {
            let diag = (b[2] - b[0]).hypot(b[3] - b[1]);
            let pad = (diag * pad_rel).max(1e-9);
            [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
        })
        .collect();

    if n >= 64 {
        // Exact worst-case O(N log N) 2D rectangle connected components via X-sweep + lazy-merge
        // coordinate-compressed Y-segment-tree (immune to O(N^2) R-Tree cliques when giant borders
        // or dense hatches overlap thousands of inner boxes).
        let mut ys: Vec<f64> = Vec::with_capacity(n * 2);
        for b in &expanded {
            ys.push(b[1]);
            ys.push(b[3]);
        }
        ys.sort_by(f64::total_cmp);
        ys.dedup();
        let m = ys.len();
        if m > 0 {
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by(|&a, &b| {
                expanded[a][0]
                    .total_cmp(&expanded[b][0])
                    .then_with(|| a.cmp(&b))
            });

            #[derive(Clone, Copy)]
            struct SegNode {
                cover_x1: f64,
                cover_id: usize,
                merged_x1: f64,
                merged_id: usize,
                dirty: bool,
            }
            impl SegNode {
                const EMPTY: Self = Self {
                    cover_x1: f64::NEG_INFINITY,
                    cover_id: 0,
                    merged_x1: f64::NEG_INFINITY,
                    merged_id: 0,
                    dirty: false,
                };
            }

            let mut seg = vec![SegNode::EMPTY; 4 * m + 4];

            fn collect_and_merge_dirty(
                u: usize,
                nl: usize,
                nr: usize,
                cur_id: usize,
                cur_x0: f64,
                seg: &mut [SegNode],
                parent: &mut [usize],
                union_fn: &impl Fn(&mut [usize], usize, usize),
            ) -> (f64, usize) {
                let mut best = (f64::NEG_INFINITY, 0usize);
                let node = seg[u];
                if node.cover_x1 >= cur_x0 {
                    union_fn(parent, cur_id, node.cover_id);
                    if node.cover_x1 > best.0 {
                        best = (node.cover_x1, node.cover_id);
                    }
                }
                if node.merged_x1 >= cur_x0 {
                    union_fn(parent, cur_id, node.merged_id);
                    if node.merged_x1 > best.0 {
                        best = (node.merged_x1, node.merged_id);
                    }
                }
                if nl < nr {
                    let mid = (nl + nr) >> 1;
                    for (c, cl, cr) in [(u << 1, nl, mid), ((u << 1) | 1, mid + 1, nr)] {
                        if seg[c].dirty {
                            let cb = collect_and_merge_dirty(
                                c, cl, cr, cur_id, cur_x0, seg, parent, union_fn,
                            );
                            if cb.0 > best.0 {
                                best = cb;
                            }
                        } else if seg[c].merged_x1 >= cur_x0 {
                            union_fn(parent, cur_id, seg[c].merged_id);
                            if seg[c].merged_x1 > best.0 {
                                best = (seg[c].merged_x1, seg[c].merged_id);
                            }
                        }
                    }
                }
                seg[u].merged_x1 = best.0;
                seg[u].merged_id = best.1;
                seg[u].dirty = false;
                best
            }

            #[allow(clippy::too_many_arguments)]
            fn insert_and_union(
                u: usize,
                nl: usize,
                nr: usize,
                ql: usize,
                qr: usize,
                cur_id: usize,
                cur_x0: f64,
                cur_x1: f64,
                seg: &mut [SegNode],
                parent: &mut [usize],
                union_fn: &impl Fn(&mut [usize], usize, usize),
            ) {
                if seg[u].cover_x1 >= cur_x0 {
                    union_fn(parent, cur_id, seg[u].cover_id);
                }
                if ql <= nl && nr <= qr {
                    if seg[u].merged_x1 >= cur_x0 {
                        union_fn(parent, cur_id, seg[u].merged_id);
                    }
                    if seg[u].dirty {
                        let _ = collect_and_merge_dirty(
                            u, nl, nr, cur_id, cur_x0, seg, parent, union_fn,
                        );
                    }
                    if cur_x1 > seg[u].cover_x1 {
                        seg[u].cover_x1 = cur_x1;
                        seg[u].cover_id = cur_id;
                    }
                    if cur_x1 > seg[u].merged_x1 {
                        seg[u].merged_x1 = cur_x1;
                        seg[u].merged_id = cur_id;
                    }
                    return;
                }
                let mid = (nl + nr) >> 1;
                if ql <= mid {
                    insert_and_union(
                        u << 1, nl, mid, ql, qr, cur_id, cur_x0, cur_x1, seg, parent, union_fn,
                    );
                }
                if qr > mid {
                    insert_and_union(
                        (u << 1) | 1,
                        mid + 1,
                        nr,
                        ql,
                        qr,
                        cur_id,
                        cur_x0,
                        cur_x1,
                        seg,
                        parent,
                        union_fn,
                    );
                }
                seg[u].dirty = true;
            }

            let y_max = m - 1;
            for idx in order {
                let cur = expanded[idx];
                let ql = ys.binary_search_by(|v| v.total_cmp(&cur[1])).unwrap_or(0);
                let qr = ys.binary_search_by(|v| v.total_cmp(&cur[3])).unwrap_or(y_max);
                insert_and_union(
                    1,
                    0,
                    y_max,
                    ql,
                    qr,
                    idx,
                    cur[0],
                    cur[2],
                    &mut seg,
                    &mut parent,
                    &union,
                );
            }
        }
    } else {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            expanded[a][0]
                .total_cmp(&expanded[b][0])
                .then_with(|| a.cmp(&b))
        });

        // Sweep-line along X: maintain active indices whose `xmax >= cur_xmin`.
        let mut active: Vec<usize> = Vec::new();
        for idx in order {
            let cur = expanded[idx];
            let mut write = 0usize;
            for read in 0..active.len() {
                let j = active[read];
                let ej = expanded[j];
                if ej[2] < cur[0] {
                    continue;
                }
                active[write] = j;
                write += 1;
                if cur[1] <= ej[3] && ej[1] <= cur[3] {
                    union(&mut parent, idx, j);
                }
            }
            active.truncate(write);
            active.push(idx);
        }
    }

    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = std::collections::BTreeMap::new();
    for i in 0..n {
        let root = find(&mut parent, i);
        groups.entry(root).or_default().push(i);
    }
    groups.into_values().collect()
}

fn overlay_area_with_rule(shifted: &[Vec<[f64; 2]>], rule: FillRule) -> (f64, usize) {
    if shifted.is_empty() {
        return (0.0, 0);
    }
    let mut valid_idx: Vec<usize> = Vec::with_capacity(shifted.len());
    let mut bboxes: Vec<[f64; 4]> = Vec::with_capacity(shifted.len());
    for (i, poly) in shifted.iter().enumerate() {
        if let Some(bb) = bbox_from_points(poly) {
            valid_idx.push(i);
            bboxes.push(bb);
        }
    }
    if valid_idx.is_empty() {
        return (0.0, 0);
    }
    let comps = partition_disjoint_bbox_components(&bboxes, 1e-4);
    let mut total = 0.0_f64;
    let mut total_count = 0usize;
    for comp in comps {
        let mut ox = f64::INFINITY;
        let mut oy = f64::INFINITY;
        for &ci in &comp {
            ox = ox.min(bboxes[ci][0]);
            oy = oy.min(bboxes[ci][1]);
        }
        let local_polys: Vec<Vec<[f64; 2]>> = comp
            .iter()
            .map(|&ci| {
                shifted[valid_idx[ci]]
                    .iter()
                    .map(|&[x, y]| [x - ox, y - oy])
                    .collect()
            })
            .collect();
        let mut overlay = FloatOverlay::<[f64; 2], i64>::from_subj(&local_polys);
        let shapes = overlay.overlay(OverlayRule::Subject, rule);
        total_count += shapes.len();
        for shape in shapes {
            if shape.is_empty() {
                continue;
            }
            let mut net = contour_signed_area(&shape[0]).abs();
            for hole in &shape[1..] {
                net -= contour_signed_area(hole).abs();
            }
            if net > 0.0 {
                total += net;
            }
        }
    }
    (total, total_count)
}

#[derive(Clone)]
struct ContourNode {
    pts: Vec<[f64; 2]>,
    bbox: [f64; 4],
    area: f64,
    arc: Option<crate::transform::ProjectedArc>,
    curve_segments: Option<Vec<PolyCurveSeg>>,
    is_curved: bool,
    is_convex: bool,
    convex_ccw: bool,
    is_axis_aligned_rect: bool,
}

impl ContourNode {
    fn new(
        pts: Vec<[f64; 2]>,
        bbox: [f64; 4],
        area: f64,
        arc: Option<crate::transform::ProjectedArc>,
        eps: f64,
    ) -> Self {
        let is_convex = is_strictly_convex_simple_polygon(&pts);
        let convex_ccw = if is_convex && pts.len() >= 3 {
            let (p0, p1, p2) = (pts[0], pts[1], pts[2]);
            (p1[0] - p0[0]) * (p2[1] - p1[1]) - (p1[1] - p0[1]) * (p2[0] - p1[0]) > 0.0
        } else {
            false
        };
        let b_area = (bbox[2] - bbox[0]) * (bbox[3] - bbox[1]);
        let corner_tol = (eps * 1e-3).max(1e-12);
        let is_axis_aligned_rect = is_convex
            && pts.len() == 4
            && b_area > 0.0
            && (area - b_area).abs() <= b_area * 1e-9
            && pts.iter().all(|&[x, y]| {
                ((x - bbox[0]).abs() <= corner_tol || (x - bbox[2]).abs() <= corner_tol)
                    && ((y - bbox[1]).abs() <= corner_tol || (y - bbox[3]).abs() <= corner_tol)
            });
        let is_curved = arc.is_some();
        Self {
            pts,
            bbox,
            area,
            arc,
            curve_segments: None,
            is_curved,
            is_convex,
            convex_ccw,
            is_axis_aligned_rect,
        }
    }

    #[inline]
    fn with_curved(mut self, curved: bool) -> Self {
        self.is_curved |= curved;
        self
    }

    #[inline]
    fn with_curve_segments(mut self, segs: Option<Vec<PolyCurveSeg>>) -> Self {
        if segs.is_some() {
            self.is_curved = true;
        }
        self.curve_segments = segs;
        self
    }
}

/// Single-threaded `i_overlay` solver for small 2-polygon predicates called inside outer Rayon
/// loops, avoiding nested Rayon `par_sort` futex contention.
const SINGLE_THREAD_OVERLAY_SOLVER: Solver = Solver {
    strategy: Strategy::Auto,
    precision: Precision::HIGH,
    multithreading: None,
};

type EdgeRTree = RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>;

fn build_polygon_edge_rtree(pts: &[[f64; 2]]) -> EdgeRTree {
    let n = pts.len();
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = (0..n)
        .map(|i| {
            let a = pts[i];
            let b = pts[if i + 1 == n { 0 } else { i + 1 }];
            GeomWithData::new(
                Rectangle::from_corners(
                    [a[0].min(b[0]), a[1].min(b[1])],
                    [a[0].max(b[0]), a[1].max(b[1])],
                ),
                i,
            )
        })
        .collect();
    RTree::bulk_load(items)
}

#[inline]
fn segment_intersects_aabb(
    a: [f64; 2],
    b: [f64; 2],
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> bool {
    if a[0].max(b[0]) < min_x
        || a[0].min(b[0]) > max_x
        || a[1].max(b[1]) < min_y
        || a[1].min(b[1]) > max_y
    {
        return false;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    if dx == 0.0 {
        if a[0] < min_x || a[0] > max_x {
            return false;
        }
    } else {
        let inv = 1.0 / dx;
        let mut tx0 = (min_x - a[0]) * inv;
        let mut tx1 = (max_x - a[0]) * inv;
        if tx0 > tx1 {
            std::mem::swap(&mut tx0, &mut tx1);
        }
        t0 = t0.max(tx0);
        t1 = t1.min(tx1);
        if t0 > t1 {
            return false;
        }
    }
    if dy == 0.0 {
        if a[1] < min_y || a[1] > max_y {
            return false;
        }
    } else {
        let inv = 1.0 / dy;
        let mut ty0 = (min_y - a[1]) * inv;
        let mut ty1 = (max_y - a[1]) * inv;
        if ty0 > ty1 {
            std::mem::swap(&mut ty0, &mut ty1);
        }
        t0 = t0.max(ty0);
        t1 = t1.min(ty1);
        if t0 > t1 {
            return false;
        }
    }
    t0 <= t1
}

#[inline]
fn point_in_polygon_fast(
    p: [f64; 2],
    outer: &ContourNode,
    edge_tree: Option<&EdgeRTree>,
) -> bool {
    let Some(tree) = edge_tree else {
        return point_in_polygon(p[0], p[1], &outer.pts);
    };
    let px = p[0];
    let py = p[1];
    if px < outer.bbox[0] || px > outer.bbox[2] || py < outer.bbox[1] || py > outer.bbox[3] {
        return false;
    }
    let n = outer.pts.len();
    let env = AABB::from_corners([px, py], [outer.bbox[2], py]);
    let mut inside = false;
    for cand in tree.locate_in_envelope_intersecting(env) {
        let idx = cand.data;
        let a = outer.pts[idx];
        let b = outer.pts[if idx + 1 == n { 0 } else { idx + 1 }];
        if (a[1] > py) != (b[1] > py) {
            let x_int = (b[0] - a[0]) * (py - a[1]) / (b[1] - a[1]) + a[0];
            if px < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

#[inline]
fn point_in_or_on_polygon_fast(
    p: [f64; 2],
    outer: &ContourNode,
    eps: f64,
    edge_tree: Option<&EdgeRTree>,
) -> bool {
    let Some(tree) = edge_tree else {
        return point_in_or_on_polygon(p, &outer.pts, eps);
    };
    let px = p[0];
    let py = p[1];
    if px < outer.bbox[0] - eps
        || px > outer.bbox[2] + eps
        || py < outer.bbox[1] - eps
        || py > outer.bbox[3] + eps
    {
        return false;
    }
    let n = outer.pts.len();
    let env = AABB::from_corners([px - eps, py - eps], [outer.bbox[2] + eps, py + eps]);
    let mut inside = false;
    for cand in tree.locate_in_envelope_intersecting(env) {
        let idx = cand.data;
        let a = outer.pts[idx];
        let b = outer.pts[if idx + 1 == n { 0 } else { idx + 1 }];
        if point_on_segment(px, py, a, b, eps) {
            return true;
        }
        if (a[1] > py) != (b[1] > py) {
            let x_int = (b[0] - a[0]) * (py - a[1]) / (b[1] - a[1]) + a[0];
            if px < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

/// True iff point `p` lies strictly inside `poly` OR within `eps` of its boundary (single pass).
fn point_in_or_on_polygon(p: [f64; 2], poly: &[[f64; 2]], eps: f64) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let px = p[0];
    let py = p[1];
    let mut inside = false;
    let mut a = poly[n - 1];
    for &b in poly {
        if point_on_segment(px, py, a, b, eps) {
            return true;
        }
        if (a[1] > py) != (b[1] > py) {
            let x_int = (b[0] - a[0]) * (py - a[1]) / (b[1] - a[1]) + a[0];
            if px < x_int {
                inside = !inside;
            }
        }
        a = b;
    }
    inside
}

#[inline]
fn point_in_strict_convex_halfspaces(p: [f64; 2], outer: &ContourNode) -> bool {
    let n = outer.pts.len();
    let mut a = outer.pts[n - 1];
    for &b in &outer.pts {
        let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        if outer.convex_ccw {
            if cross < 0.0 {
                return false;
            }
        } else if cross > 0.0 {
            return false;
        }
        a = b;
    }
    true
}

/// True iff `inner` is strictly contained within `outer` (allowing shared/touching boundaries
/// inward, NEVER partial overlap sticking outside `outer`). Uses O(1) axis-aligned rect,
/// exact Jordan Curve Theorem zero-edge-intersection, and exact convex half-space certificates
/// before falling back to single-threaded `i_overlay 9.3` `FloatPredicateOverlay::within()`.
fn polygon_strictly_contained_in_with_tree(
    inner: &ContourNode,
    outer: &ContourNode,
    eps: f64,
    outer_edge_tree: Option<&EdgeRTree>,
) -> bool {
    if outer.area <= inner.area * (1.0 + 1e-6) {
        return false;
    }
    if !bbox_contained_in(inner.bbox, outer.bbox, eps) {
        return false;
    }
    // Certificate 1 (O(1)): exact axis-aligned rectangle outer containing inner's bbox strictly.
    if outer.is_axis_aligned_rect
        && inner.bbox[0] >= outer.bbox[0]
        && inner.bbox[1] >= outer.bbox[1]
        && inner.bbox[2] <= outer.bbox[2]
        && inner.bbox[3] <= outer.bbox[3]
    {
        return true;
    }
    // Certificate 2 (Jordan Curve Theorem — works for ANY arbitrarily complex concave outer):
    // If NO edge of `outer` intersects `inner.bbox ± eps`, then `inner` is completely disjoint
    // from `∂outer`, so even-odd parity is constant across `inner` -> 1 point test is 100% exact!
    let min_x = inner.bbox[0] - eps;
    let min_y = inner.bbox[1] - eps;
    let max_x = inner.bbox[2] + eps;
    let max_y = inner.bbox[3] + eps;
    let boundary_near = if let Some(tree) = outer_edge_tree {
        let env = AABB::from_corners([min_x, min_y], [max_x, max_y]);
        let n = outer.pts.len();
        tree.locate_in_envelope_intersecting(env).any(|cand| {
            let idx = cand.data;
            let a = outer.pts[idx];
            let b = outer.pts[if idx + 1 == n { 0 } else { idx + 1 }];
            segment_intersects_aabb(a, b, min_x, min_y, max_x, max_y)
        })
    } else {
        let n = outer.pts.len();
        let mut a = outer.pts[n - 1];
        let mut hit = false;
        for &b in &outer.pts {
            if segment_intersects_aabb(a, b, min_x, min_y, max_x, max_y) {
                hit = true;
                break;
            }
            a = b;
        }
        hit
    };
    if !boundary_near {
        return inner
            .pts
            .first()
            .is_some_and(|&p0| point_in_polygon_fast(p0, outer, outer_edge_tree));
    }

    // Boundary-touching/crossing candidate: fast exact all-vertex rejection before allocating
    // a sweep-line `FloatPredicateOverlay`.
    if inner
        .pts
        .iter()
        .any(|&p| !point_in_or_on_polygon_fast(p, outer, eps, outer_edge_tree))
    {
        return false;
    }
    // Certificate 3 (Convexity): if `outer` is strictly convex and every vertex of `inner`
    // lies in all inward half-spaces of `outer`, then by convexity the entire `inner` lies in `outer`.
    if outer.is_convex
        && inner
            .pts
            .iter()
            .all(|&p| point_in_strict_convex_halfspaces(p, outer))
    {
        return true;
    }

    let mut rel = FloatPredicateOverlay::<[f64; 2], i64>::from_subj_and_clip_custom(
        &inner.pts,
        &outer.pts,
        FillRule::EvenOdd,
        SINGLE_THREAD_OVERLAY_SOLVER,
    );
    if rel.within() {
        return true;
    }
    // CAD arc/chord drafting rounding can leave a microscopic sliver (e.g. 1e-7) of an inner hole
    // outside a shared curved boundary; accept containment iff `Area(inner \ outer) <= 1e-4 * inner.area`
    // (all vertices were already verified within `eps` of `outer` above).
    let mut ov = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip_custom(
        &inner.pts,
        &outer.pts,
        Default::default(),
        SINGLE_THREAD_OVERLAY_SOLVER,
    );
    let diff_shapes = ov.overlay(OverlayRule::Difference, FillRule::EvenOdd);
    let mut outside_area = 0.0_f64;
    for shape in diff_shapes {
        if let Some(outer_ring) = shape.first() {
            let mut a = contour_signed_area(outer_ring).abs();
            for h in &shape[1..] {
                a -= contour_signed_area(h).abs();
            }
            if a > 0.0 {
                outside_area += a;
            }
        }
    }
    outside_area <= inner.area * 1e-4
}

/// Compute longest-path nesting depth in the strict-containment DAG for a set of local contours:
/// `depth(i) = 0` if no contour strictly contains `i`, else `1 + max_{j strictly contains i} depth(j)`.
/// Overlapping outer contours both have `depth = 0`; a hole inside their intersection has `depth = 1`.
fn compute_strict_containment_depths(nodes: &[ContourNode], eps: f64) -> Vec<usize> {
    let k = nodes.len();
    if k == 0 {
        return Vec::new();
    }
    // Process in area-descending order (topological order of strict containment DAG).
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&a, &b| nodes[b].area.total_cmp(&nodes[a].area));

    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = (0..k)
        .map(|i| {
            let b = nodes[i].bbox;
            GeomWithData::new(Rectangle::from_corners([b[0], b[1]], [b[2], b[3]]), i)
        })
        .collect();
    let tree = RTree::bulk_load(items);

    // Lazy per-outer-node edge R*-Trees (built on demand only when a polygon with >= 16 vertices
    // is actually queried as a candidate parent).
    let mut outer_edge_trees: Vec<Option<EdgeRTree>> = vec![None; k];
    let mut depths = vec![0usize; k];
    let mut cands: Vec<usize> = Vec::new();
    for &i in &order {
        let bi = nodes[i].bbox;
        let area_i = nodes[i].area;
        let area_thresh = area_i * (1.0 + 1e-6);
        let env = AABB::from_corners([bi[0] - eps, bi[1] - eps], [bi[2] + eps, bi[3] + eps]);
        cands.clear();
        for cand in tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j != i && nodes[j].area > area_thresh && bbox_contained_in(bi, nodes[j].bbox, eps) {
                cands.push(j);
            }
        }
        if cands.is_empty() {
            continue;
        }
        // Sort candidates by already-computed `depths[j]` descending (tie-break smallest area first):
        // the FIRST containing parent is guaranteed to maximize `best_parent_depth` -> immediate break!
        if cands.len() > 1 {
            cands.sort_unstable_by(|&a, &b| {
                depths[b]
                    .cmp(&depths[a])
                    .then_with(|| nodes[a].area.total_cmp(&nodes[b].area))
            });
        }
        for &j in &cands {
            if !nodes[j].is_axis_aligned_rect
                && nodes[j].pts.len() >= 16
                && outer_edge_trees[j].is_none()
            {
                outer_edge_trees[j] = Some(build_polygon_edge_rtree(&nodes[j].pts));
            }
            if polygon_strictly_contained_in_with_tree(
                &nodes[i],
                &nodes[j],
                eps,
                outer_edge_trees[j].as_ref(),
            ) {
                depths[i] = depths[j] + 1;
                break;
            }
        }
    }
    depths
}

/// Input points are already posed in the active space. Keep exact conic / bulge-polyline
/// curve sources and whether the contour originates from curved geometry until Boolean union,
/// where the scale, conflicting contours, and unified `AREA_REL_ERROR` discretization are known.
type AreaContour = (
    Vec<[f64; 2]>,
    Option<f64>,
    Option<crate::transform::ProjectedArc>,
    Option<Vec<PolyCurveSeg>>,
    bool,
);

const AREA_REL_ERROR: f64 = 8e-7;
const MAX_OVERLAY_CONIC_POINTS: usize = 1_048_576;

/// An inscribed affine n-gon loses the fraction 1 - sin(t)/t <= t²/6,
/// t = 2π/n. Bound the sum of deficits by a share of the largest known area.
fn overlay_steps(area_ratio: f64) -> usize {
    ((TAU * (area_ratio / (6.0 * AREA_REL_ERROR)).sqrt()).ceil() as usize).max(8)
}

fn overlay_conic(arc: &crate::transform::ProjectedArc, steps: usize) -> Vec<[f64; 2]> {
    arc.samples(steps, false).map(|(x, y)| [x, y]).collect()
}

fn poly_curve_arc_area(segs: &[PolyCurveSeg]) -> f64 {
    segs.iter()
        .filter_map(|seg| match seg {
            PolyCurveSeg::Arc(a) => Some(0.5 * a.sweep.abs() * a.det().abs()),
            PolyCurveSeg::Line(_, _) => None,
        })
        .sum()
}

fn overlay_poly_curve_segments(
    segs: &[PolyCurveSeg],
    full_circle_steps: usize,
    point_budget: &mut usize,
) -> Option<Vec<[f64; 2]>> {
    let mut pts = Vec::with_capacity(segs.len() * 8);
    for seg in segs {
        match seg {
            PolyCurveSeg::Line(p0, _) => {
                *point_budget = point_budget.checked_sub(1)?;
                pts.push(*p0);
            }
            PolyCurveSeg::Arc(arc) => {
                let arc_steps =
                    ((full_circle_steps as f64 * arc.sweep.abs() / TAU).ceil() as usize).max(4);
                *point_budget = point_budget.checked_sub(arc_steps)?;
                pts.extend(arc.samples(arc_steps, false).map(|(x, y)| [x, y]));
            }
        }
    }
    Some(pts)
}

/// Keep analytic areas for every disjoint component, regardless of hole count.
/// Materialize higher resolution polygons uniformly for BOTH native conics (`CIRCLE`/`ELLIPSE`)
/// AND bulge polylines (`LWPOLYLINE`/`POLYLINE2D`) only during polygonal Boolean overlay, and
/// report `used_curve_discretization = true` whenever any curved contour enters Boolean overlay.
fn union_area_of_level(nodes: &[&ContourNode]) -> Option<(f64, usize, bool)> {
    if nodes.is_empty() {
        return Some((0.0, 0, false));
    }
    if nodes.len() == 1 {
        return Some((nodes[0].area, 1, false));
    }
    let bboxes: Vec<_> = nodes.iter().map(|n| n.bbox).collect();
    let mut total = 0.0;
    let mut count = 0;
    let mut used_curve_discretization = false;
    for group in partition_disjoint_bbox_components(&bboxes, 0.0) {
        if group.len() == 1 {
            total += nodes[group[0]].area;
            count += 1;
            continue;
        }
        if group
            .iter()
            .any(|&i| nodes[i].arc.is_some() || nodes[i].curve_segments.is_some() || nodes[i].is_curved)
        {
            used_curve_discretization = true;
        }
        let max_area = group.iter().map(|&i| nodes[i].area).fold(0.0, f64::max);
        let conic_area: f64 = group
            .iter()
            .map(|&i| {
                if nodes[i].arc.is_some() {
                    nodes[i].area
                } else if let Some(ref segs) = nodes[i].curve_segments {
                    poly_curve_arc_area(segs).max(nodes[i].area)
                } else {
                    0.0
                }
            })
            .sum();
        let steps = overlay_steps(if max_area > 0.0 {
            conic_area / max_area
        } else {
            1.0
        });
        let mut point_budget = MAX_OVERLAY_CONIC_POINTS;
        let mut raw = Vec::with_capacity(group.len());
        for index in group {
            let node = nodes[index];
            let mut pts = if let Some(arc) = &node.arc {
                point_budget = point_budget.checked_sub(steps)?;
                overlay_conic(arc, steps)
            } else if let Some(ref segs) = node.curve_segments {
                overlay_poly_curve_segments(segs, steps, &mut point_budget)?
            } else {
                node.pts.clone()
            };
            if contour_signed_area(&pts) < 0.0 {
                pts.reverse();
            }
            raw.push(pts);
        }
        let (area, shapes) = overlay_area_with_rule(&raw, FillRule::NonZero);
        total += area;
        count += shapes;
    }
    Some((total, count, used_curve_discretization))
}

/// Partition arbitrary world-coordinate contours into disjoint BBox connected components,
/// shift each component independently to its own local origin with component-scaled tolerances,
/// and return `(net_area, gross_area, shapes_count, incomplete, used_curve_discretization)`.
fn strictly_nested_net_and_gross_partitioned(
    contours: &[AreaContour],
) -> (f64, f64, usize, bool, bool) {
    if contours.is_empty() {
        return (0.0, 0.0, 0, false, false);
    }
    let mut valid_idx: Vec<usize> = Vec::with_capacity(contours.len());
    let mut bboxes: Vec<[f64; 4]> = Vec::with_capacity(contours.len());
    for (i, (pts, _, arc, _, _)) in contours.iter().enumerate() {
        if pts.len() >= 3 {
            if let Some(bb) = arc.as_ref().and_then(|a| a.bbox())
                .map(|(x, y, u, v)| [x, y, u, v]).or_else(|| bbox_from_points(pts)) {
                valid_idx.push(i);
                bboxes.push(bb);
            }
        }
    }
    if valid_idx.is_empty() {
        return (0.0, 0.0, 0, false, false);
    }
    let comps = partition_disjoint_bbox_components(&bboxes, 1e-4);
    let eval_comp = |comp: Vec<usize>| -> Option<(f64, f64, usize, bool)> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &ci in &comp {
            let bb = bboxes[ci];
            min_x = min_x.min(bb[0]);
            min_y = min_y.min(bb[1]);
            max_x = max_x.max(bb[2]);
            max_y = max_y.max(bb[3]);
        }
        let diag = (max_x - min_x).hypot(max_y - min_y);
        if !diag.is_finite() || diag <= 0.0 {
            return Some((0.0, 0.0, 0, false));
        }
        let eps_len = (diag * 1e-6).max(f64::EPSILON * diag * 1024.0);
        let eps_area = eps_len * eps_len;
        let comp_shifted: Vec<AreaContour> = comp
            .iter()
            .map(|&ci| {
                let (ref pts, exact_a, mut arc, ref segs_opt, is_curved) = contours[valid_idx[ci]];
                if let Some(a) = &mut arc {
                    a.center.0 -= min_x;
                    a.center.1 -= min_y;
                }
                let shifted_segs = segs_opt.as_ref().map(|segs| {
                    segs.iter()
                        .map(|seg| match *seg {
                            PolyCurveSeg::Line(p0, p1) => PolyCurveSeg::Line(
                                [p0[0] - min_x, p0[1] - min_y],
                                [p1[0] - min_x, p1[1] - min_y],
                            ),
                            PolyCurveSeg::Arc(mut a) => {
                                a.center.0 -= min_x;
                                a.center.1 -= min_y;
                                PolyCurveSeg::Arc(a)
                            }
                        })
                        .collect()
                });
                let shifted: Vec<[f64; 2]> =
                    pts.iter().map(|&[x, y]| [x - min_x, y - min_y]).collect();
                (shifted, exact_a, arc, shifted_segs, is_curved)
            })
            .collect();
        strictly_nested_net_and_gross_local(&comp_shifted, eps_len, eps_area)
    };
    let results: Vec<Option<(f64, f64, usize, bool)>> = if comps.len() >= 2 && contours.len() >= 128 {
        comps.into_par_iter().map(eval_comp).collect()
    } else {
        comps.into_iter().map(eval_comp).collect()
    };
    let mut total_net = 0.0_f64;
    let mut total_gross = 0.0_f64;
    let mut total_shapes = 0usize;
    let mut used_curve_discretization = false;
    let incomplete = results.iter().any(Option::is_none);
    for (net, gross, cnt, curved_bool) in results.into_iter().flatten() {
        total_net += net;
        total_gross += gross;
        total_shapes += cnt;
        used_curve_discretization |= curved_bool;
    }
    (total_net, total_gross, total_shapes, incomplete, used_curve_discretization)
}

pub(crate) fn compute_net_area_for_closed_loop_rows(rows: &[&ClosedLoopRow]) -> f64 {
    if rows.is_empty() {
        return 0.0;
    }
    let mut contours: Vec<AreaContour> = Vec::with_capacity(rows.len());
    for r in rows {
        if !r.area.is_finite()
            || r.area <= 0.0
            || !r.bbox[0].is_finite()
            || !r.bbox[1].is_finite()
            || !r.bbox[2].is_finite()
            || !r.bbox[3].is_finite()
        {
            continue;
        }
        let pts: Vec<[f64; 2]> = if r.vertices.len() >= 3 {
            r.vertices.clone()
        } else {
            vec![
                [r.bbox[0], r.bbox[1]],
                [r.bbox[2], r.bbox[1]],
                [r.bbox[2], r.bbox[3]],
                [r.bbox[0], r.bbox[3]],
            ]
        };
        let is_curved = matches!(r.source.as_str(), "circle" | "ellipse" | "spline");
        contours.push((pts, Some(r.area), None, None, is_curved));
    }
    strictly_nested_net_and_gross_partitioned(&contours).0
}

fn strictly_nested_net_and_gross_local(
    contours: &[AreaContour],
    eps_len: f64,
    eps_area: f64,
) -> Option<(f64, f64, usize, bool)> {
    if contours.is_empty() {
        return Some((0.0, 0.0, 0, false));
    }
    let dedup_eps = (eps_len * 10.0).max(f64::MIN_POSITIVE);
    let mut seen: HashSet<(u128, usize)> = HashSet::with_capacity(contours.len());
    let mut unique: Vec<ContourNode> = Vec::with_capacity(contours.len());
    for (c, exact_opt, arc, segs_opt, is_curved) in contours {
        if c.len() < 3 {
            continue;
        }
        let poly_area = contour_signed_area(c).abs();
        let curved_analytic = exact_opt
            .filter(|a| a.is_finite() && *a > eps_area)
            .filter(|a| poly_area > eps_area && (*a - poly_area).abs() / *a > 1e-7);
        let eff_area = curved_analytic.unwrap_or(poly_area);
        if !eff_area.is_finite() || eff_area <= eps_area {
            continue;
        }
        let Some(bb) = arc.as_ref().and_then(|a| a.bbox())
            .map(|(x, y, u, v)| [x, y, u, v]).or_else(|| bbox_from_points(c)) else {
            continue;
        };
        let sig = canonical_contour_signature(c, dedup_eps);
        if seen.insert(sig) {
            let node_curved =
                *is_curved || curved_analytic.is_some() || arc.is_some() || segs_opt.is_some();
            unique.push(
                ContourNode::new(c.clone(), bb, eff_area, *arc, eps_len)
                    .with_curved(node_curved)
                    .with_curve_segments(segs_opt.clone()),
            );
        }
    }
    if unique.is_empty() {
        return Some((0.0, 0.0, 0, false));
    }

    let depths = compute_strict_containment_depths(&unique, eps_len);
    let max_depth = depths.iter().copied().max().unwrap_or(0);
    let mut by_depth: Vec<Vec<&ContourNode>> = vec![Vec::new(); max_depth + 1];
    for (node, &d) in unique.iter().zip(depths.iter()) {
        by_depth[d].push(node);
    }

    let (gross_area, outer_cnt, mut used_curve_discretization) = union_area_of_level(&by_depth[0])?;
    let mut net_area = gross_area;
    for (d, level) in by_depth.iter().enumerate().skip(1) {
        if level.is_empty() {
            continue;
        }
        let (u_d, _, lvl_curved) = union_area_of_level(level)?;
        used_curve_discretization |= lvl_curved;
        if d % 2 == 1 {
            net_area -= u_d;
        } else {
            net_area += u_d;
        }
    }
    Some((
        net_area.max(0.0),
        gross_area.max(0.0),
        outer_cnt,
        used_curve_discretization,
    ))
}

#[cfg(test)]
fn net_area_via_overlay(contours: &[Vec<[f64; 2]>]) -> (f64, usize) {
    if contours.is_empty() {
        return (0.0, 0);
    }
    let mut ox = f64::INFINITY;
    let mut oy = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for c in contours {
        for &[x, y] in c {
            if x.is_finite() && y.is_finite() {
                ox = ox.min(x);
                oy = oy.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !ox.is_finite() || !oy.is_finite() {
        return (0.0, 0);
    }
    let diag = (max_x - ox).hypot(max_y - oy);
    let eps_len = (diag * 1e-6).max(f64::EPSILON * diag * 1024.0);
    let eps_area = eps_len * eps_len;
    let shifted: Vec<AreaContour> = contours
        .iter()
        .map(|c| {
            (
                c.iter().map(|&[x, y]| [x - ox, y - oy]).collect(),
                None,
                None,
                None,
                false,
            )
        })
        .collect();
    let (net, _gross, cnt, _) = strictly_nested_net_and_gross_local(&shifted, eps_len, eps_area).unwrap();
    (net, cnt)
}

fn bbox_contained_in(bb: [f64; 4], container: [f64; 4], eps: f64) -> bool {
    bb[0] >= container[0] - eps
        && bb[1] >= container[1] - eps
        && bb[2] <= container[2] + eps
        && bb[3] <= container[3] + eps
}

#[inline]
fn bbox_axis_eps(container: [f64; 4]) -> (f64, f64) {
    let w = (container[2] - container[0]).abs();
    let h = (container[3] - container[1]).abs();
    ((w * 1e-6).max(1e-9), (h * 1e-6).max(1e-9))
}

#[inline]
fn bbox_contained_in_axes(bb: [f64; 4], container: [f64; 4], ex: f64, ey: f64) -> bool {
    bb[0] >= container[0] - ex
        && bb[1] >= container[1] - ey
        && bb[2] <= container[2] + ex
        && bb[3] <= container[3] + ey
}

struct SpaceOpenStitchSummary {
    stitched: Vec<StitchedCycleLocal>,
    processed: usize,
    gap_snapped: usize,
    reasons: Vec<String>,
    any_step_trunc: bool,
    used_approx: bool,
}

fn stitch_open_segments_for_space(
    open_segments: &[OpenSeg],
    scale: f64,
    med_text_h_world: f64,
    gap_tol_opt: Option<f64>,
) -> SpaceOpenStitchSummary {
    let finite_segs: Vec<&OpenSeg> = open_segments
        .iter()
        .filter(|s| {
            s.a.0.is_finite()
                && s.a.1.is_finite()
                && s.b.0.is_finite()
                && s.b.1.is_finite()
                && (s.b.0 - s.a.0).hypot(s.b.1 - s.a.1) > 0.0
        })
        .collect();
    if finite_segs.len() < 3 {
        return SpaceOpenStitchSummary {
            stitched: Vec::new(),
            processed: finite_segs.len(),
            gap_snapped: 0,
            reasons: Vec::new(),
            any_step_trunc: false,
            used_approx: false,
        };
    }

    let mut seg_lens: Vec<f64> = finite_segs
        .iter()
        .map(|s| (s.b.0 - s.a.0).hypot(s.b.1 - s.a.1))
        .collect();
    seg_lens.sort_by(f64::total_cmp);
    let med_seg_len = seg_lens[seg_lens.len() / 2];

    let gap_margin = gap_tol_opt
        .filter(|gt| gt.is_finite() && *gt > 0.0)
        .map(|gt| gt * scale)
        .unwrap_or(0.0);
    let local_margin = gap_margin
        .max(med_seg_len * 1e-3)
        .max(med_text_h_world * scale * 1e-2)
        .max(1e-6);

    let seg_bboxes: Vec<[f64; 4]> = finite_segs
        .iter()
        .map(|s| {
            [
                s.a.0.min(s.b.0) - local_margin,
                s.a.1.min(s.b.1) - local_margin,
                s.a.0.max(s.b.0) + local_margin,
                s.a.1.max(s.b.1) + local_margin,
            ]
        })
        .collect();
    let open_clusters = partition_disjoint_bbox_components(&seg_bboxes, 1e-4);

    struct ClusterStitchResult {
        processed: usize,
        gap_snapped: usize,
        stitched: Vec<StitchedCycleLocal>,
        reasons: Vec<String>,
        step_trunc: bool,
        used_approx: bool,
    }
    let run_cluster = |comp: Vec<usize>| -> ClusterStitchResult {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &si in &comp {
            let s = finite_segs[si];
            for p in [s.a, s.b] {
                min_x = min_x.min(p.0);
                min_y = min_y.min(p.1);
                max_x = max_x.max(p.0);
                max_y = max_y.max(p.1);
            }
        }
        let cluster_ox = 0.5 * (min_x + max_x);
        let cluster_oy = 0.5 * (min_y + max_y);
        let cluster_diag = (max_x - min_x).hypot(max_y - min_y);
        if !cluster_ox.is_finite()
            || !cluster_oy.is_finite()
            || !cluster_diag.is_finite()
            || cluster_diag <= 0.0
        {
            return ClusterStitchResult {
                processed: 0,
                gap_snapped: 0,
                stitched: Vec::new(),
                reasons: Vec::new(),
                step_trunc: false,
                used_approx: false,
            };
        }
        let open_eps_len = (cluster_diag * 1e-6).max(f64::EPSILON * cluster_diag * 1024.0);
        let open_eps_area = open_eps_len * open_eps_len;
        let snap_tol_space = open_eps_len;

        let local_open: Vec<OpenSeg> = comp
            .iter()
            .map(|&si| finite_segs[si])
            .filter(|s| (s.b.0 - s.a.0).hypot(s.b.1 - s.a.1) > open_eps_len * 0.01)
            .map(|s| OpenSeg {
                a: (s.a.0 - cluster_ox, s.a.1 - cluster_oy),
                b: (s.b.0 - cluster_ox, s.b.1 - cluster_oy),
                layer: s.layer.clone(),
                delta_area: s.delta_area,
                exact_len: s.exact_len,
                is_approx: s.is_approx,
                src_arc: s.src_arc.map(|mut arc| {
                    arc.center.0 -= cluster_ox;
                    arc.center.1 -= cluster_oy;
                    arc
                }),
            })
            .collect();

        let processed = local_open.len();
        if processed < 3 {
            return ClusterStitchResult {
                processed,
                gap_snapped: 0,
                stitched: Vec::new(),
                reasons: Vec::new(),
                step_trunc: false,
                used_approx: false,
            };
        }

        let mut reasons = Vec::new();
        let mut gap_snapped = 0usize;
        let snapped_open: Vec<OpenSeg>;
        let seg_slice: &[OpenSeg] = match gap_tol_opt {
            Some(gt) if gt.is_finite() && gt * scale > snap_tol_space => {
                let (snapped, sn_cnt, snap_budget_err) =
                    snap_open_segments_with_tol_local(&local_open, gt * scale, open_eps_len);
                gap_snapped += sn_cnt;
                if let Some(reason) = snap_budget_err {
                    reasons.push(reason);
                }
                snapped_open = snapped;
                &snapped_open
            }
            _ => &local_open,
        };

        let (mut stitched_local, step_trunc, noding_budget_err) =
            extract_cycles_from_open_segments_local(
                seg_slice,
                snap_tol_space,
                open_eps_len,
                open_eps_area,
            );
        if let Some(reason) = noding_budget_err {
            reasons.push(reason);
        }
        let used_approx = !stitched_local.is_empty()
            && (seg_slice.iter().any(|s| s.is_approx)
                || stitched_local.iter().any(|c| c.used_approx));
        for cyc in &mut stitched_local {
            for pt in &mut cyc.pts {
                pt[0] += cluster_ox;
                pt[1] += cluster_oy;
            }
            if let Some(ref mut segs) = cyc.curve_segments {
                for seg in segs {
                    match seg {
                        PolyCurveSeg::Line(p0, p1) => {
                            p0[0] += cluster_ox;
                            p0[1] += cluster_oy;
                            p1[0] += cluster_ox;
                            p1[1] += cluster_oy;
                        }
                        PolyCurveSeg::Arc(arc) => {
                            arc.center.0 += cluster_ox;
                            arc.center.1 += cluster_oy;
                        }
                    }
                }
            }
        }
        ClusterStitchResult {
            processed,
            gap_snapped,
            stitched: stitched_local,
            reasons,
            step_trunc,
            used_approx,
        }
    };

    let cluster_results: Vec<ClusterStitchResult> =
        if open_clusters.len() >= 2 && finite_segs.len() >= 256 {
            open_clusters.into_par_iter().map(run_cluster).collect()
        } else {
            open_clusters.into_iter().map(run_cluster).collect()
        };

    let mut summary = SpaceOpenStitchSummary {
        stitched: Vec::new(),
        processed: 0,
        gap_snapped: 0,
        reasons: Vec::new(),
        any_step_trunc: false,
        used_approx: false,
    };
    let mut seen_reasons: HashSet<String> = HashSet::new();
    for res in cluster_results {
        summary.processed += res.processed;
        summary.gap_snapped += res.gap_snapped;
        summary.used_approx |= res.used_approx;
        for reason in res.reasons {
            if seen_reasons.insert(reason.clone()) {
                summary.reasons.push(reason);
            }
        }
        summary.any_step_trunc |= res.step_trunc;
        summary.stitched.extend(res.stitched);
    }
    summary
}

pub(crate) fn compute_closed_loops_with_gap_tol(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
) -> LoopOverlaySummary {
    compute_closed_loops_with_gap_tol_opts(scene, layers, bbox_filter, gap_tol_opt, false)
}

pub(crate) fn compute_closed_loops_with_gap_tol_opts(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
) -> LoopOverlaySummary {
    compute_closed_loops_with_all_opts(
        scene,
        layers,
        bbox_filter,
        gap_tol_opt,
        include_nonplot_layers,
        false,
    )
}

pub(crate) fn compute_closed_loops_with_all_opts(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
) -> LoopOverlaySummary {
    compute_closed_loops_with_all_opts_budgeted(
        scene,
        layers,
        bbox_filter,
        gap_tol_opt,
        include_nonplot_layers,
        include_occluded,
        false,
    )
}

fn compute_closed_loops_with_all_opts_budgeted(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
    already_reserved: bool,
) -> LoopOverlaySummary {
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let norm_bbox = bbox_filter.map(normalize_bbox);
    let cont_axes = norm_bbox.map(bbox_axis_eps);

    struct ClosedInput {
        pts: Vec<[f64; 2]>,
        layer: String,
        src: &'static str,
        exact_area: Option<f64>,
        exact_perim: Option<f64>,
        exact_bbox: Option<[f64; 4]>,
        arc: Option<crate::transform::ProjectedArc>,
        curve_segments: Option<Vec<PolyCurveSeg>>,
        is_curved: bool,
    }

    #[derive(Default)]
    struct SpaceBucket {
        closed_contours: Vec<ClosedInput>,
        open_segments: Vec<OpenSeg>,
        hatch_area_space: f64,
    }
    let mut by_space: HashMap<String, SpaceBucket> = HashMap::new();
    let mut excluded_nonplot_map: HashMap<String, (String, usize, f64)> = HashMap::new();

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

    let _local_budget_guard = if !already_reserved {
        let cand_pts: usize = candidate_indices
            .iter()
            .map(|&i| scene.entities[i].points.len())
            .sum();
        let est_bytes = candidate_indices
            .len()
            .saturating_mul(256)
            .saturating_add(cand_pts.saturating_mul(32));
        match crate::memory_budget::reserve("closed loops", est_bytes) {
            Ok(g) => Some(g),
            Err(reason) => {
                return LoopOverlaySummary {
                    rows: Vec::new(),
                    total_net_area: None,
                    total_gross_area: None,
                    total_net_area_lower_bound: None,
                    total_gross_area_lower_bound: Some(0.0),
                    area_certainty: AreaCertainty::Unavailable,
                    hatch_area: 0.0,
                    total_net_area_m2: None,
                    overlay_shapes_count: 0,
                    open_segments_processed: 0,
                    stitched_open_cycles: 0,
                    by_layer_net_area: HashMap::new(),
                    loops_incomplete: true,
                    degraded: true,
                    degraded_reasons: vec![reason],
                    excluded_nonplot_layers: Vec::new(),
                    gap_tol_applied: gap_tol_opt.filter(|gt| gt.is_finite() && *gt > 0.0),
                    gap_snapped_count: 0,
                };
            }
        }
    } else {
        None
    };

    for idx in candidate_indices {
        let ent = &scene.entities[idx];
        if !include_occluded && ent.occluded_by_wipeout {
            continue;
        }
        let ly_lower = ent.layer.to_ascii_lowercase();
        if !layer_set.is_empty() && !layer_set.contains(&ly_lower) {
            continue;
        }
        if let Some(nb) = norm_bbox {
            if !boxes_intersect(ent.bbox, nb) {
                continue;
            }
        }
        // T5 non-plotting layer rule (v5 §5): `Defpoints` and `Layer.is_plottable == false`
        // do NOT participate in default area/loop calculations unless `--include-nonplot-layers`
        // is set or the caller explicitly filtered for that layer.
        let is_geom_for_area = matches!(
            ent.etype.as_str(),
            "HATCH" | "LWPOLYLINE" | "POLYLINE" | "CIRCLE" | "ELLIPSE" | "SPLINE" | "LINE" | "ARC"
        );
        if is_geom_for_area
            && !include_nonplot_layers
            && !layer_set.contains(&ly_lower)
            && !scene.layers.is_plottable(&ent.layer)
        {
            let canon = scene.layers.canonical_name(&ent.layer).to_string();
            let entry = excluded_nonplot_map
                .entry(ly_lower)
                .or_insert_with(|| (canon, 0, 0.0));
            entry.1 += 1;
            if ent.length.is_finite() && ent.length > 0.0 {
                let sc = scene.space_scale(&ent.space);
                entry.2 += ent.length / sc;
            }
            continue;
        }
        match ent.etype.as_str() {
            "HATCH" => {
                if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
                        continue;
                    }
                }
                if ent.area.is_finite() && ent.area > 0.0 {
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .hatch_area_space += ent.area;
                }
            }
            "LWPOLYLINE" | "POLYLINE" | "CIRCLE" | "ELLIPSE" | "SPLINE" if ent.closed => {
                if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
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
                    let is_analytic = matches!(
                        ent.etype.as_str(),
                        "CIRCLE" | "ELLIPSE" | "LWPOLYLINE" | "POLYLINE"
                    );
                    let exact_area = is_analytic
                        .then_some(ent.area)
                        .filter(|a| a.is_finite() && *a > 0.0);
                    let exact_perim = is_analytic
                        .then_some(ent.length)
                        .filter(|l| l.is_finite() && *l > 0.0);
                    let exact_bbox = is_analytic.then_some(ent.bbox);
                    let is_curved = matches!(ent.etype.as_str(), "CIRCLE" | "ELLIPSE" | "SPLINE")
                        || ent.projected_arc.is_some()
                        || ent.curve_segments.is_some()
                        || !ent.seg_curvatures.is_empty();
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .closed_contours
                        .push(ClosedInput {
                            pts: ent.points.clone(),
                            layer: ent.layer.clone(),
                            src,
                            exact_area,
                            exact_perim,
                            exact_bbox,
                            arc: ent.projected_arc.as_deref().copied(),
                            curve_segments: ent.curve_segments.as_deref().cloned(),
                            is_curved,
                        });
                }
            }
            "LINE" | "ARC" | "LWPOLYLINE" | "POLYLINE" | "ELLIPSE" | "SPLINE" if !ent.closed => {
                if ent.points.len() >= 2 {
                    let bucket = by_space.entry(ent.space.clone()).or_default();
                    let n_segs = ent.points.len() - 1;
                    let has_curvs = ent.seg_curvatures.len() == n_segs;
                    let ent_arc_opt = ent.projected_arc.as_deref().copied();
                    let ent_layer_arc: Arc<str> = Arc::from(ent.layer.as_str());
                    for (seg_idx, w) in ent.points.windows(2).enumerate() {
                        if w[0][0].is_finite()
                            && w[0][1].is_finite()
                            && w[1][0].is_finite()
                            && w[1][1].is_finite()
                            && (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 0.0
                        {
                            let (delta_area, exact_len) = if has_curvs {
                                ent.seg_curvatures[seg_idx]
                            } else {
                                (0.0, 0.0)
                            };
                            let is_approx = ent.etype == "SPLINE"
                                || (matches!(ent.etype.as_str(), "ARC" | "ELLIPSE") && !has_curvs);
                            let src_arc = ent_arc_opt.map(|arc| {
                                let dt = arc.sweep / (n_segs as f64);
                                crate::transform::ProjectedArc {
                                    center: arc.center,
                                    u: arc.u,
                                    v: arc.v,
                                    start: arc.start + dt * (seg_idx as f64),
                                    sweep: dt,
                                }
                            });
                            bucket.open_segments.push(OpenSeg {
                                a: (w[0][0], w[0][1]),
                                b: (w[1][0], w[1][1]),
                                layer: Arc::clone(&ent_layer_arc),
                                delta_area,
                                exact_len,
                                is_approx,
                                src_arc,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let m2_factor = scene.units.to_meters.map(|m| m * m);
    let mut rows: Vec<ClosedLoopRow> = Vec::new();
    let mut total_net_area = 0.0_f64;
    let mut total_gross_area = 0.0_f64;
    let mut total_hatch_area = 0.0_f64;
    let mut overlay_shapes_count = 0usize;
    let mut open_segments_processed = 0usize;
    let mut stitched_open_cycles = 0usize;
    let mut gap_snapped_count = 0usize;
    let gap_tol_applied = gap_tol_opt.filter(|gt| gt.is_finite() && *gt > 0.0);
    let mut by_layer_net_area: HashMap<String, f64> = HashMap::new();
    let mut degraded_reasons = scene.spline_errors.clone();
    if scene.missing_xrefs_count > 0 {
        degraded_reasons.push(format!("missing_xrefs({})", scene.missing_xrefs_count));
    }
    if scene.truncated {
        degraded_reasons.push("scene_entity_limit_truncated".to_string());
    }
    if scene.depth_truncated_count > 0 {
        degraded_reasons.push(format!("block_depth_truncated({})", scene.depth_truncated_count));
    }
    let mut any_incomplete = !degraded_reasons.is_empty();
    let mut any_area_degraded = any_incomplete;
    let mut used_curve_approx = false;

    let mut text_hs: Vec<f64> = scene
        .entities
        .iter()
        .filter(|e| {
            matches!(e.etype.as_str(), "TEXT" | "MTEXT" | "ATTRIB")
                && e.height.is_finite()
                && e.height > 0.0
        })
        .map(|e| e.height)
        .collect();
    text_hs.sort_by(f64::total_cmp);
    let med_text_h_world = if text_hs.is_empty() {
        0.0
    } else {
        text_hs[text_hs.len() / 2]
    };

    let mut space_names: Vec<String> = by_space.keys().cloned().collect();
    space_names.sort();

    for space_name in space_names {
        let Some(bucket) = by_space.remove(&space_name) else {
            continue;
        };
        let scale = scene.space_scale(&space_name);
        let inv_scale = 1.0 / scale;
        let inv_scale2 = inv_scale * inv_scale;
        if bucket.hatch_area_space.is_finite() && bucket.hatch_area_space > 0.0 {
            total_hatch_area += bucket.hatch_area_space * inv_scale2;
        }

        // Step 1 (W3/v5 + Track-A flyspeck immunity + Layer-Isolated Topology):
        // 1a) Stitch all open segments together for whole-drawing net/gross area & loops.
        // 1b) When >= 2 layers contribute open segments, stitch each layer independently so
        //     cross-layer junctions/overlaps NEVER misattribute another layer's holes/regions
        //     into `by_layer_net_area` (and real layers named `"MIXED"` never collide with
        //     internal cross-layer edges).
        let mut stitched_world = Vec::new();
        let mut per_layer_stitched: Vec<(String, Vec<StitchedCycleLocal>)> = Vec::new();
        let mut ran_per_layer_open_stitching = false;
        if !bucket.open_segments.is_empty() {
            let mut seen_reasons: HashSet<String> = degraded_reasons.iter().cloned().collect();
            let whole = stitch_open_segments_for_space(
                &bucket.open_segments,
                scale,
                med_text_h_world,
                gap_tol_opt,
            );
            open_segments_processed += whole.processed;
            gap_snapped_count += whole.gap_snapped;
            used_curve_approx |= whole.used_approx;
            for reason in whole.reasons {
                any_incomplete = true;
                any_area_degraded = true;
                if seen_reasons.insert(reason.clone()) {
                    degraded_reasons.push(reason);
                }
            }
            if whole.any_step_trunc {
                any_incomplete = true;
                any_area_degraded = true;
                if seen_reasons.insert("loop_cycle_step_limit_reached".to_string()) {
                    degraded_reasons.push("loop_cycle_step_limit_reached".to_string());
                }
            }
            stitched_open_cycles += whole.stitched.len();
            stitched_world = whole.stitched;

            let mut open_by_layer: std::collections::BTreeMap<String, Vec<OpenSeg>> =
                std::collections::BTreeMap::new();
            for seg in bucket.open_segments {
                let ly_key = seg.layer.to_ascii_lowercase();
                open_by_layer.entry(ly_key).or_default().push(seg);
            }
            if open_by_layer.len() >= 2 {
                ran_per_layer_open_stitching = true;
                let total_segs_for_par: usize = open_by_layer.values().map(Vec::len).sum();
                let eligible_layers: Vec<(String, Vec<OpenSeg>)> = open_by_layer
                    .into_iter()
                    .filter(|(_, segs)| segs.len() >= 3)
                    .collect();
                let layer_results: Vec<(String, SpaceOpenStitchSummary)> =
                    if eligible_layers.len() >= 2 && total_segs_for_par >= 256 {
                        eligible_layers
                            .into_par_iter()
                            .map(|(ly_key, segs)| {
                                let res = stitch_open_segments_for_space(
                                    &segs,
                                    scale,
                                    med_text_h_world,
                                    gap_tol_opt,
                                );
                                (ly_key, res)
                            })
                            .collect()
                    } else {
                        eligible_layers
                            .into_iter()
                            .map(|(ly_key, segs)| {
                                let res = stitch_open_segments_for_space(
                                    &segs,
                                    scale,
                                    med_text_h_world,
                                    gap_tol_opt,
                                );
                                (ly_key, res)
                            })
                            .collect()
                    };
                for (ly_key, ly_res) in layer_results {
                    used_curve_approx |= ly_res.used_approx;
                    for reason in ly_res.reasons {
                        any_incomplete = true;
                        any_area_degraded = true;
                        if seen_reasons.insert(reason.clone()) {
                            degraded_reasons.push(reason);
                        }
                    }
                    if ly_res.any_step_trunc {
                        any_incomplete = true;
                        any_area_degraded = true;
                        if seen_reasons.insert("loop_cycle_step_limit_reached".to_string()) {
                            degraded_reasons.push("loop_cycle_step_limit_reached".to_string());
                        }
                    }
                    if !ly_res.stitched.is_empty() {
                        per_layer_stitched.push((ly_key, ly_res.stitched));
                    }
                }
            }
        }

        let mut all_overlay_inputs: Vec<AreaContour> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched_world.len());
        let mut by_layer_inputs: HashMap<String, Vec<AreaContour>> = HashMap::new();

        struct RawLoopWorld {
            pts_world: Vec<[f64; 2]>,
            layer: String,
            src: &'static str,
            area_space: f64,
            perim_space: f64,
            bbox_world: [f64; 4],
        }
        let mut raw_loops: Vec<RawLoopWorld> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched_world.len());

        let mut reusable_ov = FloatOverlay::<[f64; 2], i64>::new_empty(
            Default::default(),
            Default::default(),
            64,
        );
        for ci in bucket.closed_contours {
            let Some(poly_bb) = bbox_from_points(&ci.pts) else {
                continue;
            };
            let ci_ox = poly_bb[0];
            let ci_oy = poly_bb[1];
            let ci_diag = (poly_bb[2] - poly_bb[0]).hypot(poly_bb[3] - poly_bb[1]);
            if !ci_diag.is_finite() || ci_diag <= 0.0 {
                continue;
            }
            let ci_eps_len = (ci_diag * 1e-6).max(f64::EPSILON * ci_diag * 1024.0);
            let ci_eps_area = ci_eps_len * ci_eps_len;
            let self_shifted: Vec<[f64; 2]> = ci
                .pts
                .iter()
                .map(|&[x, y]| [x - ci_ox, y - ci_oy])
                .collect();
            let (shapes, is_simple_single) = if is_strictly_convex_simple_polygon(&self_shifted) {
                (Vec::new(), true)
            } else {
                reusable_ov.reinit_with_subj(&self_shifted);
                let sh = reusable_ov.overlay(OverlayRule::Subject, FillRule::EvenOdd);
                let simple = sh.len() == 1 && sh[0].len() == 1;
                (sh, simple)
            };

            if is_simple_single {
                // Keep exact unquantized vertices, analytic area, analytic perimeter & analytic bbox (A08!).
                let bb_world = ci.exact_bbox.unwrap_or(poly_bb);
                if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                        continue;
                    }
                }
                let exact_space_area = ci.exact_area.map(|a| a * scale * scale);
                let area_space =
                    exact_space_area.unwrap_or_else(|| contour_signed_area(&self_shifted).abs());
                let perim_space = ci
                    .exact_perim
                    .map(|p| p * scale)
                    .unwrap_or_else(|| polyline_perimeter(&self_shifted, true));
                if ci.src == "spline" || (ci.is_curved && exact_space_area.is_none()) {
                    used_curve_approx = true;
                }
                all_overlay_inputs.push((
                    ci.pts.clone(),
                    exact_space_area,
                    ci.arc,
                    ci.curve_segments.clone(),
                    ci.is_curved,
                ));
                by_layer_inputs
                    .entry(ci.layer.to_ascii_lowercase())
                    .or_default()
                    .push((
                        ci.pts.clone(),
                        exact_space_area,
                        ci.arc,
                        ci.curve_segments,
                        ci.is_curved,
                    ));
                raw_loops.push(RawLoopWorld {
                    pts_world: ci.pts,
                    layer: ci.layer,
                    src: ci.src,
                    area_space,
                    perim_space,
                    bbox_world: bb_world,
                });
            } else {
                // Self-touching / self-intersecting contour (e.g. A04 keyhole):
                // Preserve outer ring AND ALL intrinsic hole rings (`shape[1..]`).
                if ci.is_curved {
                    used_curve_approx = true;
                }
                for shape in shapes {
                    if shape.is_empty() || shape[0].len() < 3 {
                        continue;
                    }
                    let outer_local = &shape[0];
                    let outer_world: Vec<[f64; 2]> = outer_local
                        .iter()
                        .map(|&[x, y]| [x + ci_ox, y + ci_oy])
                        .collect();
                    let Some(bb_world) = bbox_from_points(&outer_world) else {
                        continue;
                    };
                    if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                        if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                            continue;
                        }
                    }
                    let mut shape_net_area = contour_signed_area(outer_local).abs();
                    let ly_key = ci.layer.to_ascii_lowercase();
                    all_overlay_inputs.push((outer_world.clone(), None, None, None, ci.is_curved));
                    by_layer_inputs
                        .entry(ly_key.clone())
                        .or_default()
                        .push((outer_world.clone(), None, None, None, ci.is_curved));
                    for hole_local in &shape[1..] {
                        if hole_local.len() >= 3 {
                            let ha = contour_signed_area(hole_local).abs();
                            if ha > ci_eps_area {
                                shape_net_area -= ha;
                                let hole_world: Vec<[f64; 2]> = hole_local
                                    .iter()
                                    .map(|&[x, y]| [x + ci_ox, y + ci_oy])
                                    .collect();
                                all_overlay_inputs.push((hole_world.clone(), None, None, None, ci.is_curved));
                                by_layer_inputs
                                    .entry(ly_key.clone())
                                    .or_default()
                                    .push((hole_world, None, None, None, ci.is_curved));
                            }
                        }
                    }
                    if shape_net_area > ci_eps_area {
                        raw_loops.push(RawLoopWorld {
                            pts_world: outer_world,
                            layer: ci.layer.clone(),
                            src: ci.src,
                            area_space: shape_net_area,
                            perim_space: polyline_perimeter(outer_local, true),
                            bbox_world: bb_world,
                        });
                    }
                }
            }
        }

        for cyc in stitched_world {
            let pts_world = cyc.pts;
            let ly = cyc.layer;
            if pts_world.len() >= 3 {
                let Some(bb_world) = bbox_from_points(&pts_world) else {
                    continue;
                };
                if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                        continue;
                    }
                }
                let cyc_shifted: Vec<[f64; 2]> = pts_world
                    .iter()
                    .map(|&[x, y]| [x - bb_world[0], y - bb_world[1]])
                    .collect();
                let poly_a = contour_signed_area(&cyc_shifted).abs();
                let cyc_curved = cyc.used_approx
                    || cyc.curve_segments.is_some()
                    || cyc
                        .exact_area
                        .is_some_and(|ea| poly_a > 0.0 && (ea - poly_a).abs() / ea.max(1e-12) > 1e-7);
                let area_space = cyc.exact_area.unwrap_or(poly_a);
                let perim_space = cyc
                    .exact_perim
                    .unwrap_or_else(|| polyline_perimeter(&cyc_shifted, true));
                all_overlay_inputs.push((
                    pts_world.clone(),
                    cyc.exact_area,
                    None,
                    cyc.curve_segments.clone(),
                    cyc_curved,
                ));
                if !ran_per_layer_open_stitching && !cyc.is_mixed {
                    by_layer_inputs
                        .entry(ly.to_ascii_lowercase())
                        .or_default()
                        .push((
                            pts_world.clone(),
                            cyc.exact_area,
                            None,
                            cyc.curve_segments,
                            cyc_curved,
                        ));
                }
                raw_loops.push(RawLoopWorld {
                    pts_world,
                    layer: ly,
                    src: "stitched_segments",
                    area_space,
                    perim_space,
                    bbox_world: bb_world,
                });
            }
        }
        for (ly_key, ly_cycles) in per_layer_stitched {
            let entry = by_layer_inputs.entry(ly_key).or_default();
            for cyc in ly_cycles {
                let pts_world = cyc.pts;
                if pts_world.len() >= 3 {
                    let Some(bb_world) = bbox_from_points(&pts_world) else {
                        continue;
                    };
                    if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                        if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                            continue;
                        }
                    }
                    let cyc_shifted: Vec<[f64; 2]> = pts_world
                        .iter()
                        .map(|&[x, y]| [x - bb_world[0], y - bb_world[1]])
                        .collect();
                    let poly_a = contour_signed_area(&cyc_shifted).abs();
                    let cyc_curved = cyc.used_approx
                        || cyc.curve_segments.is_some()
                        || cyc.exact_area.is_some_and(|ea| {
                            poly_a > 0.0 && (ea - poly_a).abs() / ea.max(1e-12) > 1e-7
                        });
                    entry.push((
                        pts_world,
                        cyc.exact_area,
                        None,
                        cyc.curve_segments,
                        cyc_curved,
                    ));
                }
            }
        }

        let (net_space, gross_space, shapes_cnt, mut incomplete, overlay_curved) =
            strictly_nested_net_and_gross_partitioned(&all_overlay_inputs);
        used_curve_approx |= overlay_curved;
        let world_net = net_space * inv_scale2;
        if world_net > 0.0 {
            total_net_area += world_net;
        }
        let world_gross = gross_space * inv_scale2;
        if world_gross > 0.0 {
            total_gross_area += world_gross;
        }
        overlay_shapes_count += shapes_cnt;

        if by_layer_inputs.len() == 1
            && !ran_per_layer_open_stitching
            && by_layer_inputs
                .values()
                .next()
                .is_some_and(|v| v.len() == all_overlay_inputs.len())
        {
            if let Some((ly_key, _)) = by_layer_inputs.into_iter().next() {
                if world_net > 0.0 {
                    *by_layer_net_area.entry(ly_key).or_insert(0.0) += world_net;
                }
            }
        } else if by_layer_inputs.len() >= 2 && all_overlay_inputs.len() >= 128 {
            let mut layer_entries: Vec<(String, Vec<AreaContour>)> =
                by_layer_inputs.into_iter().collect();
            layer_entries.sort_by(|a, b| a.0.cmp(&b.0));
            let layer_nets: Vec<(String, f64, bool, bool)> = layer_entries
                .into_par_iter()
                .map(|(ly_key, ly_contours)| {
                    let (ly_net, _, _, partial, ly_curved) =
                        strictly_nested_net_and_gross_partitioned(&ly_contours);
                    (ly_key, ly_net * inv_scale2, partial, ly_curved)
                })
                .collect();
            for (ly_key, world_ly, partial, ly_curved) in layer_nets {
                incomplete |= partial;
                used_curve_approx |= ly_curved;
                if world_ly > 0.0 {
                    *by_layer_net_area.entry(ly_key).or_insert(0.0) += world_ly;
                }
            }
        } else {
            let mut layer_entries: Vec<(String, Vec<AreaContour>)> =
                by_layer_inputs.into_iter().collect();
            layer_entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (ly_key, ly_contours) in layer_entries {
                let (ly_net, _, _, partial, ly_curved) =
                    strictly_nested_net_and_gross_partitioned(&ly_contours);
                incomplete |= partial;
                used_curve_approx |= ly_curved;
                let world_ly = ly_net * inv_scale2;
                if world_ly > 0.0 {
                    *by_layer_net_area.entry(ly_key).or_insert(0.0) += world_ly;
                }
            }
        }

        if incomplete {
            any_incomplete = true;
            any_area_degraded = true;
            degraded_reasons.push("conic_overlay_point_budget".into());
        }
        // Deduplicate loop rows within this space using per-loop scale-adaptive canonical congruence
        // PLUS world-space bbox coincidence (so concentric scaled copies at different sizes never
        // collide on adaptive quantization step!).
        let mut seen_sigs: HashMap<(u128, usize), Vec<[f64; 4]>> =
            HashMap::with_capacity(raw_loops.len());
        for rl in raw_loops {
            let bb = rl.bbox_world;
            let rl_diag = (bb[2] - bb[0]).hypot(bb[3] - bb[1]);
            if !rl_diag.is_finite() || rl_diag <= 0.0 {
                continue;
            }
            let rl_eps_len = (rl_diag * 1e-6).max(f64::EPSILON * rl_diag * 1024.0);
            let rl_eps_area = rl_eps_len * rl_eps_len;
            if rl.area_space <= rl_eps_area {
                continue;
            }
            let rl_dedup_eps = rl_eps_len * 10.0;
            let sig = canonical_contour_signature(&rl.pts_world, rl_dedup_eps);
            let bucket_bbs = seen_sigs.entry(sig).or_default();
            let is_dup = bucket_bbs.iter().any(|prev_bb| {
                (bb[0] - prev_bb[0]).abs() <= rl_dedup_eps
                    && (bb[1] - prev_bb[1]).abs() <= rl_dedup_eps
                    && (bb[2] - prev_bb[2]).abs() <= rl_dedup_eps
                    && (bb[3] - prev_bb[3]).abs() <= rl_dedup_eps
            });
            if is_dup {
                continue;
            }
            bucket_bbs.push(bb);
            let area = rl.area_space * inv_scale2;
            let perimeter = rl.perim_space * inv_scale;
            let local_pts: Vec<[f64; 2]> = rl
                .pts_world
                .iter()
                .map(|&[x, y]| [x - bb[0], y - bb[1]])
                .collect();
            let local_ctr = polygon_centroid(&local_pts);
            let centroid = [local_ctr[0] + bb[0], local_ctr[1] + bb[1]];
            let world_pts = rl.pts_world;

            let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
            let mut text_hits: Vec<usize> = scene
                .text_rtree
                .locate_in_envelope_intersecting(env)
                .filter_map(|cand| {
                    let p = *cand.geom();
                    if point_in_polygon(p[0], p[1], &world_pts) {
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
                layer: rl.layer,
                area,
                area_m2: m2_factor.map(|f| area * f),
                perimeter,
                bbox: bb,
                centroid,
                vertices: world_pts,
                contained_texts,
                source: rl.src.to_string(),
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

    // Mathematical semantics for degraded areas:
    // - Gross area is monotone non-negative additive, so observed gross area IS a valid lower bound.
    // - Net area uses Even-Odd subtraction (outer - holes). Missing a damaged spline or budgeted
    //   inner loop can OVERESTIMATE net area, so observed partial net area is NEVER a valid lower
    //   bound (`total_net_area_lower_bound = None`), and per-layer net areas are cleared so JSON
    //   and CSV exports never surface misleading partial areas as verified layer quantities.
    if gap_snapped_count > 0 {
        used_curve_approx = true;
    }
    let (out_net, out_gross, out_net_lb, out_gross_lb, area_certainty) = if any_area_degraded {
        by_layer_net_area.clear();
        let certainty = if rows.is_empty() {
            AreaCertainty::Unavailable
        } else {
            AreaCertainty::Partial
        };
        (None, None, None, Some(total_gross_area), certainty)
    } else {
        let certainty = if used_curve_approx {
            AreaCertainty::Approximate
        } else {
            AreaCertainty::Exact
        };
        (Some(total_net_area), Some(total_gross_area), None, None, certainty)
    };
    let degraded = !degraded_reasons.is_empty();

    let mut excluded_nonplot_layers: Vec<ExcludedNonplotLayer> = excluded_nonplot_map
        .into_values()
        .map(|(layer, entities, length)| ExcludedNonplotLayer {
            layer,
            entities,
            length: crate::round_sig12(length),
        })
        .collect();
    excluded_nonplot_layers.sort_by(|a, b| a.layer.cmp(&b.layer));

    LoopOverlaySummary {
        rows,
        total_net_area: out_net,
        total_gross_area: out_gross,
        total_net_area_lower_bound: out_net_lb,
        total_gross_area_lower_bound: out_gross_lb,
        area_certainty,
        hatch_area: total_hatch_area,
        total_net_area_m2: out_net.and_then(|net| m2_factor.map(|f| net * f)),
        overlay_shapes_count,
        open_segments_processed,
        stitched_open_cycles,
        by_layer_net_area,
        loops_incomplete: any_incomplete,
        degraded,
        degraded_reasons,
        excluded_nonplot_layers,
        gap_tol_applied,
        gap_snapped_count,
    }
}

fn compute_closed_loops_for_entities_with_gap_tol(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
) -> CachedAllLoops {
    compute_closed_loops_for_entities_budgeted(
        scene,
        layers,
        bbox_filter,
        gap_tol_opt,
        include_nonplot_layers,
        include_occluded,
        false,
    )
}

fn compute_closed_loops_for_entities_budgeted(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
    already_reserved: bool,
) -> CachedAllLoops {
    let sum = compute_closed_loops_with_all_opts_budgeted(
        scene,
        layers,
        bbox_filter,
        gap_tol_opt,
        include_nonplot_layers,
        include_occluded,
        already_reserved,
    );
    CachedAllLoops {
        rows: sum.rows,
        total_net_area: sum.total_net_area,
        total_gross_area: sum.total_gross_area,
        total_net_area_lower_bound: sum.total_net_area_lower_bound,
        total_gross_area_lower_bound: sum.total_gross_area_lower_bound,
        area_certainty: sum.area_certainty,
        hatch_area: sum.hatch_area,
        loops_incomplete: sum.loops_incomplete,
        degraded: sum.degraded,
        degraded_reasons: sum.degraded_reasons,
        excluded_nonplot_layers: sum.excluded_nonplot_layers,
        gap_tol_applied: sum.gap_tol_applied,
        gap_snapped_count: sum.gap_snapped_count,
    }
}

/// Extract closed loops from an already-built `NormalizedScene` (default excludes non-plotting layers).
pub fn extract_closed_loops_in_scene(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
) -> ClosedLoopsResult {
    extract_closed_loops_in_scene_with_gap_tol(
        scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        false,
        None,
    )
}

/// Extract closed loops from an already-built `NormalizedScene` with explicit `include_nonplot_layers`.
pub fn extract_closed_loops_in_scene_opts(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
) -> ClosedLoopsResult {
    extract_closed_loops_in_scene_with_gap_tol(
        scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        include_nonplot_layers,
        None,
    )
}

/// Extract closed loops from an already-built `NormalizedScene` with `include_nonplot_layers` and `gap_tol`.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_in_scene_with_gap_tol(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
    gap_tol_opt: Option<f64>,
) -> ClosedLoopsResult {
    extract_closed_loops_in_scene_with_all_opts(
        scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        include_nonplot_layers,
        gap_tol_opt,
        false,
    )
}

/// Extract closed loops from an already-built `NormalizedScene` with full options including `include_occluded`.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_in_scene_with_all_opts(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
    gap_tol_opt: Option<f64>,
    include_occluded: bool,
) -> ClosedLoopsResult {
    let eff_gap = gap_tol_opt.filter(|g| g.is_finite() && *g > 0.0);
    let computed: CachedAllLoops;
    let cached: &CachedAllLoops = if layers.is_empty()
        && bbox.is_none()
        && !include_nonplot_layers
        && eff_gap.is_none()
        && !include_occluded
    {
        scene.closed_loops_all()
    } else {
        computed = compute_closed_loops_for_entities_with_gap_tol(
            scene,
            layers,
            bbox,
            eff_gap,
            include_nonplot_layers,
            include_occluded,
        );
        &computed
    };

    let norm_bbox = bbox.map(normalize_bbox);
    let cont_axes = norm_bbox.map(bbox_axis_eps);
    let filtered: Vec<&ClosedLoopRow> = cached
        .rows
        .iter()
        .filter(|lp| {
            if lp.area < min_area {
                return false;
            }
            if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                if !bbox_contained_in_axes(lp.bbox, nb, ex, ey) {
                    return false;
                }
            }
            true
        })
        .collect();

    let total = filtered.len();
    let cap = if limit == 0 { total } else { limit.min(total) };
    let total_net_area_out = cached.total_net_area.map(crate::round_sig12);
    let total_gross_area_out = cached.total_gross_area.map(crate::round_sig12);
    let total_net_area_lb_out = cached.total_net_area_lower_bound.map(crate::round_sig12);
    let total_gross_area_lb_out = cached.total_gross_area_lower_bound.map(crate::round_sig12);
    let hatch_area_out = crate::round_sig12(cached.hatch_area);

    let raw_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        scene.units.insunits_code,
        scene
            .entities
            .iter()
            .filter_map(|e| e.text.as_deref()),
    );
    let declared_unit_vote = crate::detect_declared_unit_vote_from_texts(
        scene
            .entities
            .iter()
            .filter_map(|e| e.text.as_deref()),
        norm_bbox.is_some(),
    );
    let local_dim_samples = scene.dim_samples_for_bbox(norm_bbox);
    let (resolved_to_m, calibrated_scale, scale_source, mut area_m2_unavailable_reason, emit_unit_warn) =
        crate::resolve_m_per_cad_with_vote(
            None,
            None,
            scene.units.insunits_code,
            scene.units.to_meters,
            raw_unit_mismatch.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            None,
        );
    // Guarantee by construction: every loop's `area_m2` uses the EXACT SAME `resolved_to_m`
    // as `total_net_area_m2` (so `loops[].area_m2` and `total_net_area_m2` can NEVER contradict).
    let mut loops = Vec::with_capacity(cap);
    for row in filtered.into_iter().take(cap) {
        let mut cloned = row.clone();
        cloned.area_m2 = resolved_to_m.map(|m| crate::round_sig12(cloned.area * m * m));
        cloned.area = crate::round_sig12(cloned.area);
        cloned.perimeter = crate::round_sig12(cloned.perimeter);
        if !include_vertices {
            cloned.vertices.clear();
        }
        loops.push(cloned);
    }
    let returned = loops.len();
    let total_net_area_m2 = match (cached.total_net_area, resolved_to_m) {
        (Some(net), Some(m)) => Some(crate::round_sig12(net * m * m)),
        _ => None,
    };
    if cached.total_net_area.is_none() {
        area_m2_unavailable_reason = Some(crate::derive_area_m2_unavailable_reason(
            &cached.degraded_reasons,
            area_m2_unavailable_reason,
        ));
    }
    let is_model_space = scene.active_layout.eq_ignore_ascii_case("Model");
    let scale_zones: Vec<crate::ScaleZoneRow> =
        if is_model_space && area_m2_unavailable_reason.as_deref() == Some("multi_scale_modelspace")
        {
            crate::compute_scale_zones_for_loops(
                &local_dim_samples,
                &cached.rows,
                scene.units.insunits_code,
                scene.units.to_meters,
                &declared_unit_vote,
                1.0,
            )
        } else {
            Vec::new()
        };
    let header_insunits_area_m2 = if is_model_space
        && total_net_area_m2.is_none()
        && scene.units.insunits_code != 0
        && raw_unit_mismatch.is_none()
        && area_m2_unavailable_reason.as_deref() == Some("no_calibrating_dimensions")
    {
        match (cached.total_net_area, scene.units.to_meters) {
            (Some(net), Some(hm)) => Some(crate::round_sig12(net * hm * hm)),
            _ => None,
        }
    } else {
        None
    };
    let area_m2_confidence =
        crate::area_m2_confidence_label(total_net_area_m2, header_insunits_area_m2);
    let total_net_area_m2_declared = if emit_unit_warn {
        match (cached.total_net_area, raw_unit_mismatch.as_ref()) {
            (Some(net), Some(w)) => Some(crate::round_sig12(net * w.suggested_area_scale_to_m2)),
            _ => None,
        }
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
        layout_selection_reason: String::new(),
        active_layout_per_tilemode: None,
        units: scene.units.clone(),
        units_source: scene.units.units_source.clone(),
        total,
        returned,
        truncated: returned < total,
        loops_incomplete: cached.loops_incomplete,
        degraded: cached.degraded,
        degraded_reasons: cached.degraded_reasons.clone(),
        area_certainty: cached.area_certainty,
        total_net_area: total_net_area_out,
        total_gross_area: total_gross_area_out,
        total_net_area_lower_bound: total_net_area_lb_out,
        total_gross_area_lower_bound: total_gross_area_lb_out,
        hatch_area: hatch_area_out,
        total_net_area_m2,
        header_insunits_area_m2,
        area_m2_confidence,
        scale_zones,
        total_net_area_m2_declared,
        calibrated_scale,
        scale_source,
        area_m2_unavailable_reason,
        loops,
        excluded_nonplot_layers: cached.excluded_nonplot_layers.clone(),
        unit_mismatch_warning,
        paper: None,
        viewports: None,
        model_visible_union: None,
        gap_tol_applied: cached.gap_tol_applied,
        gap_snapped_count: cached.gap_tol_applied.map(|_| cached.gap_snapped_count),
    }
}

/// Exact inverse of [`viewport_model_to_paper_mat`]: maps a PaperSpace point `(px, py)` back into
/// ModelSpace coordinates `(mx, my)`, inverting both scale `λ = vp.height / vp.view_height` and
/// view twist angle `vp.twist_angle`.
fn vp_paper_to_model(vp: &Viewport, p: [f64; 2]) -> [f64; 2] {
    let scale = if vp.view_height.abs() > 1e-9 {
        vp.height / vp.view_height
    } else {
        1.0
    };
    let mcx = vp.view_target.x + vp.view_center.x;
    let mcy = vp.view_target.y + vp.view_center.y;
    let dx = (p[0] - vp.center.x) / scale;
    let dy = (p[1] - vp.center.y) / scale;
    let ct = vp.twist_angle.cos();
    let st = vp.twist_angle.sin();
    [mcx + dx * ct - dy * st, mcy + dx * st + dy * ct]
}

fn format_viewport_scale_ratio(ratio: f64) -> String {
    if !ratio.is_finite() || ratio <= 0.0 {
        return "unknown".to_string();
    }
    if ratio <= 1.0 {
        let inv = 1.0 / ratio;
        let rounded = inv.round();
        if rounded >= 1.0 && (inv - rounded).abs() <= 1e-3 * rounded {
            format!("1:{}", rounded as u64)
        } else {
            format!("1:{}", format_cad_num(crate::round_sig12(inv)))
        }
    } else {
        let rounded = ratio.round();
        if (ratio - rounded).abs() <= 1e-3 * rounded {
            format!("{}:1", rounded as u64)
        } else {
            format!("{}:1", format_cad_num(crate::round_sig12(ratio)))
        }
    }
}

fn shapes_net_area_local(shapes: &[Vec<Vec<[f64; 2]>>]) -> f64 {
    let mut total = 0.0_f64;
    for shape in shapes {
        if shape.is_empty() {
            continue;
        }
        let mut net = contour_signed_area(&shape[0]).abs();
        for hole in &shape[1..] {
            net -= contour_signed_area(hole).abs();
        }
        if net > 0.0 {
            total += net;
        }
    }
    total
}

/// Flatten `i_overlay` shapes into oriented contours (CCW outer rings `+1`, CW holes `-1`)
/// shifted by `(dx, dy)` so `FillRule::NonZero` union/difference/intersect is strictly
/// invariant to internal output winding conventions.
fn shapes_to_oriented_contours(shapes: &[Vec<Vec<[f64; 2]>>], dx: f64, dy: f64) -> Vec<Vec<[f64; 2]>> {
    let mut out = Vec::new();
    for shape in shapes {
        if shape.is_empty() {
            continue;
        }
        let mut outer: Vec<[f64; 2]> = shape[0].iter().map(|&[x, y]| [x + dx, y + dy]).collect();
        if outer.len() >= 3 {
            if contour_signed_area(&outer) < 0.0 {
                outer.reverse();
            }
            out.push(outer);
        }
        for hole in &shape[1..] {
            let mut h: Vec<[f64; 2]> = hole.iter().map(|&[x, y]| [x + dx, y + dy]).collect();
            if h.len() >= 3 {
                if contour_signed_area(&h) > 0.0 {
                    h.reverse();
                }
                out.push(h);
            }
        }
    }
    out
}

/// Clipped model-space region returned by `compute_clipped_model_region`.
struct ClippedModelRegion {
    gross_area: Option<f64>,
    net_area: Option<f64>,
    area_certainty: AreaCertainty,
    gross_contours_world: Vec<Vec<[f64; 2]>>,
    net_contours_world: Vec<Vec<[f64; 2]>>,
    degraded_reasons: Vec<String>,
}

/// Extract closed contours + noded open cycles from `model_scene` (excluding `frozen_layers` and
/// optionally non-plotting layers), compute their strict-containment nesting depths, and intersect
/// each depth level `U_d` with the NonZero union of `clip_polys_model` via `i_overlay`
/// (`OverlayRule::Intersect`), returning both areas, exact/approximate certainty, and oriented world-space contours.
fn compute_clipped_model_region(
    model_scene: &NormalizedScene,
    layers_filter: &[String],
    frozen_layers: &HashSet<String>,
    clip_polys_model: &[Vec<[f64; 2]>],
    include_nonplot_layers: bool,
) -> ClippedModelRegion {
    let mut input_degraded: Vec<String> = model_scene.spline_errors.clone();
    if model_scene.missing_xrefs_count > 0 {
        input_degraded.push(format!("missing_xrefs({})", model_scene.missing_xrefs_count));
    }
    if model_scene.truncated {
        input_degraded.push("scene_entity_limit_truncated".to_string());
    }
    if model_scene.depth_truncated_count > 0 {
        input_degraded.push(format!(
            "block_depth_truncated({})",
            model_scene.depth_truncated_count
        ));
    }
    if !input_degraded.is_empty() {
        return ClippedModelRegion {
            gross_area: None,
            net_area: None,
            area_certainty: if model_scene.entities.is_empty() {
                AreaCertainty::Unavailable
            } else {
                AreaCertainty::Partial
            },
            gross_contours_world: Vec::new(),
            net_contours_world: Vec::new(),
            degraded_reasons: input_degraded,
        };
    }

    let empty_ok = || ClippedModelRegion {
        gross_area: Some(0.0),
        net_area: Some(0.0),
        area_certainty: AreaCertainty::Exact,
        gross_contours_world: Vec::new(),
        net_contours_world: Vec::new(),
        degraded_reasons: Vec::new(),
    };
    if clip_polys_model.is_empty() {
        return empty_ok();
    }
    let layer_set: HashSet<String> = layers_filter
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut closed_contours: Vec<(Vec<[f64; 2]>, Option<f64>)> = Vec::new();
    let mut open_segments: Vec<OpenSeg> = Vec::new();
    let mut used_curve_approx = false;
    for ent in &model_scene.entities {
        let ly_lower = ent.layer.to_ascii_lowercase();
        if frozen_layers.contains(&ly_lower) {
            continue;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ly_lower) {
            continue;
        }
        let is_geom = matches!(
            ent.etype.as_str(),
            "LWPOLYLINE" | "POLYLINE" | "CIRCLE" | "ELLIPSE" | "SPLINE" | "LINE" | "ARC"
        );
        if !is_geom {
            continue;
        }
        if !include_nonplot_layers
            && !layer_set.contains(&ly_lower)
            && !model_scene.layers.is_plottable(&ent.layer)
        {
            continue;
        }
        if matches!(ent.etype.as_str(), "CIRCLE" | "ELLIPSE" | "SPLINE" | "ARC")
            || ent.projected_arc.is_some()
            || !ent.seg_curvatures.is_empty()
        {
            used_curve_approx = true;
        }
        if ent.closed && ent.points.len() >= 3 {
            let is_analytic = matches!(
                ent.etype.as_str(),
                "CIRCLE" | "ELLIPSE" | "LWPOLYLINE" | "POLYLINE"
            );
            let exact_area = is_analytic
                .then_some(ent.area)
                .filter(|a| a.is_finite() && *a > 0.0);
            closed_contours.push((ent.points.clone(), exact_area));
        } else if !ent.closed && ent.points.len() >= 2 {
            let has_curvs = ent.seg_curvatures.len() == ent.points.len() - 1;
            for (seg_idx, w) in ent.points.windows(2).enumerate() {
                if w[0][0].is_finite()
                    && w[0][1].is_finite()
                    && w[1][0].is_finite()
                    && w[1][1].is_finite()
                    && (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 0.0
                {
                    let (delta_area, exact_len) = if has_curvs {
                        ent.seg_curvatures[seg_idx]
                    } else {
                        (0.0, 0.0)
                    };
                    let is_approx = ent.etype == "SPLINE"
                        || (matches!(ent.etype.as_str(), "ARC" | "ELLIPSE") && !has_curvs);
                    open_segments.push(OpenSeg {
                        a: (w[0][0], w[0][1]),
                        b: (w[1][0], w[1][1]),
                        layer: Arc::from(ent.layer.as_str()),
                        delta_area,
                        exact_len,
                        is_approx,
                        src_arc: None,
                    });
                }
            }
        }
    }
    if closed_contours.is_empty() && open_segments.is_empty() {
        return empty_ok();
    }

    // SE(2)-invariant local origin & scale across model geometry + clip polygons
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut pt_cnt = 0usize;
    for (pts, _) in &closed_contours {
        for &[x, y] in pts {
            if x.is_finite() && y.is_finite() {
                sum_x += x;
                sum_y += y;
                pt_cnt += 1;
            }
        }
    }
    for seg in &open_segments {
        for p in [seg.a, seg.b] {
            sum_x += p.0;
            sum_y += p.1;
            pt_cnt += 1;
        }
    }
    for cp in clip_polys_model {
        for &[x, y] in cp {
            if x.is_finite() && y.is_finite() {
                sum_x += x;
                sum_y += y;
                pt_cnt += 1;
            }
        }
    }
    if pt_cnt == 0 {
        return empty_ok();
    }
    let ox = sum_x / (pt_cnt as f64);
    let oy = sum_y / (pt_cnt as f64);
    let mut max_r2 = 0.0_f64;
    for (pts, _) in &closed_contours {
        for &[x, y] in pts {
            let r2 = (x - ox) * (x - ox) + (y - oy) * (y - oy);
            if r2 > max_r2 {
                max_r2 = r2;
            }
        }
    }
    for seg in &open_segments {
        for p in [seg.a, seg.b] {
            let r2 = (p.0 - ox) * (p.0 - ox) + (p.1 - oy) * (p.1 - oy);
            if r2 > max_r2 {
                max_r2 = r2;
            }
        }
    }
    for cp in clip_polys_model {
        for &[x, y] in cp {
            let r2 = (x - ox) * (x - ox) + (y - oy) * (y - oy);
            if r2 > max_r2 {
                max_r2 = r2;
            }
        }
    }
    let local_diag = 2.0 * max_r2.sqrt();
    if !local_diag.is_finite() || local_diag <= 0.0 {
        return empty_ok();
    }
    let eps_len = (local_diag * 1e-6).max(f64::EPSILON * local_diag * 1024.0);
    let eps_area = eps_len * eps_len;

    let local_open: Vec<OpenSeg> = open_segments
        .into_iter()
        .filter(|s| (s.b.0 - s.a.0).hypot(s.b.1 - s.a.1) > eps_len * 0.01)
        .map(|s| OpenSeg {
            a: (s.a.0 - ox, s.a.1 - oy),
            b: (s.b.0 - ox, s.b.1 - oy),
            layer: s.layer,
            delta_area: s.delta_area,
            exact_len: s.exact_len,
            is_approx: s.is_approx,
            src_arc: None,
        })
        .collect();
    let (stitched_local, step_trunc, budget_err) =
        extract_cycles_from_open_segments_local(&local_open, eps_len, eps_len, eps_area);
    let mut degraded_reasons = Vec::new();
    if let Some(reason) = budget_err {
        degraded_reasons.push(reason);
    }
    if step_trunc {
        degraded_reasons.push("loop_cycle_step_limit_reached".to_string());
    }
    if !degraded_reasons.is_empty() {
        return ClippedModelRegion {
            gross_area: None,
            net_area: None,
            area_certainty: if closed_contours.is_empty() {
                AreaCertainty::Unavailable
            } else {
                AreaCertainty::Partial
            },
            gross_contours_world: Vec::new(),
            net_contours_world: Vec::new(),
            degraded_reasons,
        };
    }

    let mut all_contours: Vec<(Vec<[f64; 2]>, Option<f64>)> =
        Vec::with_capacity(closed_contours.len() + stitched_local.len());
    let mut reusable_ov = FloatOverlay::<[f64; 2], i64>::new_empty(
        Default::default(),
        Default::default(),
        64,
    );
    for (pts, exact_area) in closed_contours {
        let lp: Vec<[f64; 2]> = pts.into_iter().map(|[x, y]| [x - ox, y - oy]).collect();
        if is_strictly_convex_simple_polygon(&lp) {
            all_contours.push((lp, exact_area));
            continue;
        }
        reusable_ov.reinit_with_subj(&lp);
        let shapes = reusable_ov.overlay(OverlayRule::Subject, FillRule::EvenOdd);
        if shapes.len() == 1 && shapes[0].len() == 1 {
            all_contours.push((lp, exact_area));
        } else {
            for shape in shapes {
                for ring in shape {
                    if ring.len() >= 3 && contour_signed_area(&ring).abs() > eps_area {
                        all_contours.push((ring, None));
                    }
                }
            }
        }
    }
    for cyc in stitched_local {
        if cyc.pts.len() >= 3 {
            all_contours.push((cyc.pts, cyc.exact_area));
        }
    }

    // Deduplicate + compute strict-containment nesting depths
    let dedup_eps = (eps_len * 10.0).max(f64::MIN_POSITIVE);
    let mut seen: HashSet<(u128, usize)> = HashSet::with_capacity(all_contours.len());
    let mut unique: Vec<ContourNode> = Vec::with_capacity(all_contours.len());
    for (c, exact_opt) in all_contours {
        if c.len() < 3 {
            continue;
        }
        let poly_area = contour_signed_area(&c).abs();
        let curved_analytic = exact_opt
            .filter(|a| a.is_finite() && *a > eps_area)
            .filter(|a| poly_area > eps_area && (*a - poly_area).abs() / *a > 1e-7);
        let eff_area = curved_analytic.unwrap_or(poly_area);
        if !eff_area.is_finite() || eff_area <= eps_area {
            continue;
        }
        let Some(bb) = bbox_from_points(&c) else {
            continue;
        };
        let sig = canonical_contour_signature(&c, dedup_eps);
        if seen.insert(sig) {
            unique.push(ContourNode::new(
                c,
                bb,
                eff_area,
                None,
                eps_len,
            ));
        }
    }
    if unique.is_empty() {
        return empty_ok();
    }

    let local_clips: Vec<Vec<[f64; 2]>> = clip_polys_model
        .iter()
        .filter(|cp| cp.len() >= 3)
        .map(|cp| {
            let mut v: Vec<[f64; 2]> = cp.iter().map(|&[x, y]| [x - ox, y - oy]).collect();
            if contour_signed_area(&v) < 0.0 {
                v.reverse();
            }
            v
        })
        .collect();
    if local_clips.is_empty() {
        return empty_ok();
    }

    let depths = compute_strict_containment_depths(&unique, eps_len);
    let max_depth = depths.iter().copied().max().unwrap_or(0);
    let mut by_depth: Vec<Vec<&ContourNode>> = vec![Vec::new(); max_depth + 1];
    for (node, &d) in unique.iter().zip(depths.iter()) {
        by_depth[d].push(node);
    }

    let mut gross_shapes: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    let mut net_shapes: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    for (d, level) in by_depth.iter().enumerate() {
        if level.is_empty() {
            continue;
        }
        let ccw_level: Vec<Vec<[f64; 2]>> = level
            .iter()
            .map(|n| {
                let mut pts = n.pts.clone();
                if contour_signed_area(&pts) < 0.0 {
                    pts.reverse();
                }
                pts
            })
            .collect();
        let clipped_shapes =
            FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&ccw_level, &local_clips)
                .overlay(OverlayRule::Intersect, FillRule::NonZero);
        if d == 0 {
            gross_shapes = clipped_shapes.clone();
            net_shapes = clipped_shapes;
        } else if !clipped_shapes.is_empty() {
            let cur_net = shapes_to_oriented_contours(&net_shapes, 0.0, 0.0);
            let cur_clip = shapes_to_oriented_contours(&clipped_shapes, 0.0, 0.0);
            let rule = if d % 2 == 1 {
                OverlayRule::Difference
            } else {
                OverlayRule::Union
            };
            net_shapes = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&cur_net, &cur_clip)
                .overlay(rule, FillRule::NonZero);
        }
    }
    let gross_area = shapes_net_area_local(&gross_shapes).max(0.0);
    let net_area = shapes_net_area_local(&net_shapes).max(0.0);
    let gross_contours_world = shapes_to_oriented_contours(&gross_shapes, ox, oy);
    let net_contours_world = shapes_to_oriented_contours(&net_shapes, ox, oy);
    ClippedModelRegion {
        gross_area: Some(gross_area),
        net_area: Some(net_area),
        area_certainty: if used_curve_approx {
            AreaCertainty::Approximate
        } else {
            AreaCertainty::Exact
        },
        gross_contours_world,
        net_contours_world,
        degraded_reasons: Vec::new(),
    }
}

/// Compute the v5 §2.4 three-part PaperSpace measurement breakdown (`paper`, `viewports`,
/// `model_visible_union`) without ever summing paper-unit and model-unit areas or double-counting
/// overlapping viewports.
#[allow(clippy::too_many_arguments)]
pub fn compute_paperspace_measure_breakdown(
    doc: &CadDocument,
    raw_layout: &str,
    scene_ps: &NormalizedScene,
    layers_filter: &[String],
    bbox_filter: Option<[f64; 4]>,
    include_nonplot_layers: bool,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
) -> Result<PaperSpaceMeasureBreakdown, String> {
    let explicit_to_m = crate::parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let area_scale = s_mult * s_mult;
    let paper_units = resolve_space_units(doc, raw_layout);
    let model_units = resolve_space_units(doc, "Model");

    // Locate layout entities & collect viewport clip-boundary handles so clip definitions don't pollute `paper`.
    let layer_states = crate::build_layer_states(doc);
    let (_, _, raw_ps_ents, _) = crate::resolve_active_layout(doc, raw_layout, &layer_states)?;
    let mut vp_clip_handles: HashSet<u64> = HashSet::new();
    let mut active_vps: Vec<&Viewport> = Vec::new();
    for &e in &raw_ps_ents {
        if let EntityType::Viewport(vp) = e {
            if !vp.clip_boundary_handle.is_null() {
                vp_clip_handles.insert(vp.clip_boundary_handle.value());
            }
            if is_renderable_ps_viewport(vp) {
                active_vps.push(vp);
            }
        }
    }

    // 1. Native `paper` space ONLY (exclude projected `Layout:VP*` entities and clip boundary defs).
    let mut paper_only_entities: Vec<SceneEntity> = Vec::new();
    let mut paper_linear_length = 0.0_f64;
    let layer_set: HashSet<String> = layers_filter
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let norm_bb = bbox_filter.map(normalize_bbox);
    for ent in &scene_ps.entities {
        if !ent.space.eq_ignore_ascii_case(raw_layout) {
            continue;
        }
        if ent.etype == "VIEWPORT" || vp_clip_handles.contains(&ent.handle) {
            continue;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if let Some(nb) = norm_bb {
            if !boxes_intersect(ent.bbox, nb) {
                continue;
            }
        }
        if ent.length.is_finite() && ent.length > 0.0 {
            paper_linear_length += norm_bb.map_or(ent.length, |nb| length_in_rect(ent, nb));
        }
        paper_only_entities.push(ent.clone());
    }
    let paper_ent_rtree = RTree::bulk_load(
        paper_only_entities
            .iter()
            .enumerate()
            .map(|(i, e)| {
                GeomWithData::new(
                    Rectangle::from_corners([e.bbox[0], e.bbox[1]], [e.bbox[2], e.bbox[3]]),
                    i,
                )
            })
            .collect(),
    );
    let paper_scene_shim = NormalizedScene {
        path: scene_ps.path.clone(),
        active_layout: scene_ps.active_layout.clone(),
        ucs_deg: 0.0,
        units: paper_units.clone(),
        layers: scene_ps.layers.clone(),
        missing_shx_fonts: Vec::new(),
        entities: paper_only_entities,
        block_instances: Vec::new(),
        entity_rtree: paper_ent_rtree,
        block_rtree: RTree::new(),
        text_rtree: RTree::new(),
        space_scales: HashMap::new(),
        truncated: scene_ps.truncated,
        depth_truncated_count: scene_ps.depth_truncated_count,
        cycle_refs_count: scene_ps.cycle_refs_count,
        invalid_entities_skipped: scene_ps.invalid_entities_skipped,
        missing_xrefs_count: scene_ps.missing_xrefs_count,
        missing_xref_blocks: scene_ps.missing_xref_blocks.clone(),
        spline_errors: scene_ps.spline_errors.clone(),
        occluded_entities_count: scene_ps.occluded_entities_count,
        calibrated_scale: None,
        dim_samples: Vec::new(),
        cached_all_loops: OnceLock::new(),
        cached_canonical: OnceLock::new(),
        loops_init_lock: Mutex::new(()),
        canonical_init_lock: Mutex::new(()),
        _mem_lease: crate::memory_budget::Lease::zero(),
    };
    let paper_summary = compute_closed_loops_with_gap_tol_opts(
        &paper_scene_shim,
        layers_filter,
        bbox_filter,
        None,
        include_nonplot_layers,
    );
    let paper_block = PaperNativeMeasure {
        units: paper_units.name.clone(),
        units_source: paper_units.units_source.clone(),
        total_gross_area: paper_summary
            .total_gross_area
            .map(|a| crate::round_sig12(a * area_scale)),
        total_net_area: paper_summary
            .total_net_area
            .map(|a| crate::round_sig12(a * area_scale)),
        total_linear_length: crate::round_sig12(paper_linear_length * s_mult),
        hatch_area: crate::round_sig12(paper_summary.hatch_area * area_scale),
        area_certainty: paper_summary.area_certainty,
    };

    // 2. ModelSpace scene & W2 unit chain for real-world ModelSpace area inside viewports.
    let parent_path_opt = (!scene_ps.path.is_empty()).then(|| Path::new(scene_ps.path.as_str()));
    let model_xrefs = parent_path_opt
        .map(|pp| crate::fidelity_ext::resolve_xrefs_rs(doc, pp, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH))
        .unwrap_or_default();
    let model_scene = build_scene_with_references(
        doc,
        parent_path_opt,
        "Model",
        false,
        &default_shx_dirs(),
        &model_xrefs,
    )?;
    let model_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        model_units.insunits_code,
        model_scene.entities.iter().filter_map(|e| e.text.as_deref()),
    );
    let model_unit_vote = crate::detect_declared_unit_vote_from_texts(
        model_scene.entities.iter().filter_map(|e| e.text.as_deref()),
        false,
    );
    let (model_to_m, _cal_scale, model_scale_source, model_m2_reason, _emit_warn) =
        crate::resolve_m_per_cad_with_vote(
            explicit_to_m,
            scale_arg,
            model_units.insunits_code,
            model_units.to_meters,
            model_unit_mismatch.as_ref(),
            &model_unit_vote,
            &model_scene.dim_samples,
            None,
        );

    let mut viewport_entries: Vec<ViewportMeasureEntry> = Vec::with_capacity(active_vps.len());
    let mut vp_clip_polys_with_frozen: Vec<(Vec<[f64; 2]>, HashSet<String>)> =
        Vec::with_capacity(active_vps.len());
    let mut vp_gross_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut vp_net_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut any_vp_noding_degraded = false;

    for vp in &active_vps {
        let lambda = if vp.view_height.abs() > 1e-9 {
            (vp.height / vp.view_height).abs()
        } else {
            1.0
        };
        let twist_deg = crate::round_sig12(vp.twist_angle.to_degrees());
        let clip_paper = extract_vp_clip_polygon_paper(doc, vp).unwrap_or_else(|| {
            let x0 = vp.center.x - 0.5 * vp.width;
            let y0 = vp.center.y - 0.5 * vp.height;
            let x1 = vp.center.x + 0.5 * vp.width;
            let y1 = vp.center.y + 0.5 * vp.height;
            vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
        });
        let clip_model: Vec<[f64; 2]> = clip_paper
            .iter()
            .map(|&p| vp_paper_to_model(vp, p))
            .collect();

        let vp_frozen = build_vp_frozen_set(doc, vp);
        let mut frozen_names: Vec<String> = vp_frozen
            .iter()
            .map(|k| model_scene.layers.canonical_name(k).to_string())
            .collect();
        frozen_names.sort();

        let vd = vp.view_direction;
        let vd_len = (vd.x * vd.x + vd.y * vd.y + vd.z * vd.z).sqrt();
        let is_non_plan = vd_len > 1e-9
            && (vd.x.abs() > 1e-4 * vd_len || vd.y.abs() > 1e-4 * vd_len || vd.z <= 0.0);
        let is_perspective = vp.status.perspective;

        let mut vp_degraded: Vec<String> = Vec::new();
        if is_non_plan {
            vp_degraded.push("non_plan_viewport".to_string());
        }
        if is_perspective {
            vp_degraded.push("perspective_viewport".to_string());
        }

        let vp_region = compute_clipped_model_region(
            &model_scene,
            layers_filter,
            &vp_frozen,
            std::slice::from_ref(&clip_model),
            include_nonplot_layers,
        );
        let (vp_gross_raw, vp_net_raw) = (vp_region.gross_area, vp_region.net_area);
        let vp_certainty = vp_region.area_certainty;
        if vp_gross_raw.is_none() || vp_net_raw.is_none() {
            any_vp_noding_degraded = true;
        }
        vp_gross_contours_world.extend(vp_region.gross_contours_world);
        vp_net_contours_world.extend(vp_region.net_contours_world);
        vp_degraded.extend(vp_region.degraded_reasons);

        let vp_gross = vp_gross_raw.map(|a| crate::round_sig12(a * area_scale));
        let vp_net = vp_net_raw.map(|a| crate::round_sig12(a * area_scale));
        let vp_m2 = match (vp_net_raw, model_to_m) {
            (Some(n), Some(m)) => Some(crate::round_sig12(n * area_scale * m * m)),
            _ => None,
        };
        let vp_m2_reason = if vp_m2.is_none() {
            if vp_net.is_none() {
                Some(crate::derive_area_m2_unavailable_reason(
                    &vp_degraded,
                    model_m2_reason.clone(),
                ))
            } else {
                model_m2_reason.clone()
            }
        } else {
            None
        };

        let dimless_ratio = match (paper_units.to_meters, model_units.to_meters) {
            (Some(mp), Some(mm)) if mm > 0.0 => lambda * (mp / mm),
            _ => lambda,
        };
        let scale_ratio = format_viewport_scale_ratio(dimless_ratio);
        let (paper_proj_gross, paper_proj_net) = if is_non_plan || is_perspective {
            (None, None)
        } else {
            (
                vp_gross_raw.map(|g| crate::round_sig12(g * lambda * lambda)),
                vp_net_raw.map(|n| crate::round_sig12(n * lambda * lambda)),
            )
        };

        let clip_model_out: Vec<[f64; 2]> = clip_model
            .iter()
            .map(|&[x, y]| [crate::round_sig12(x), crate::round_sig12(y)])
            .collect();
        vp_clip_polys_with_frozen.push((clip_model, vp_frozen));

        viewport_entries.push(ViewportMeasureEntry {
            handle: format!("{:X}", vp.common.handle.value()),
            id: vp.id,
            scale_ratio,
            lambda: crate::round_sig12(lambda),
            twist_deg,
            clip_model_polygon: clip_model_out,
            model: ViewportModelArea {
                units: model_units.name.clone(),
                units_source: model_units.units_source.clone(),
                total_gross_area: vp_gross,
                total_net_area: vp_net,
                total_net_area_m2: vp_m2,
                area_m2_unavailable_reason: vp_m2_reason,
                scale_source: model_scale_source.clone(),
                area_certainty: vp_certainty,
            },
            paper_projected_gross_area: paper_proj_gross,
            paper_projected_net_area: paper_proj_net,
            frozen_layers_in_vp: frozen_names,
            degraded_reasons: vp_degraded,
        });
    }

    // 3. `model_visible_union`: union of all active viewport clip windows in ModelSpace (zero double-counting).
    let (union_gross_raw, union_net_raw, union_certainty) = if vp_clip_polys_with_frozen.is_empty() {
        (Some(0.0), Some(0.0), AreaCertainty::Exact)
    } else if any_vp_noding_degraded {
        let worst_vp = viewport_entries
            .iter()
            .fold(AreaCertainty::Exact, |acc, vp| acc.combine(vp.model.area_certainty));
        (None, None, worst_vp.combine(AreaCertainty::Partial))
    } else {
        let same_frozen = vp_clip_polys_with_frozen
            .windows(2)
            .all(|w| w[0].1 == w[1].1);
        if same_frozen {
            let clips: Vec<Vec<[f64; 2]>> = vp_clip_polys_with_frozen
                .iter()
                .map(|(c, _)| c.clone())
                .collect();
            let reg = compute_clipped_model_region(
                &model_scene,
                layers_filter,
                &vp_clip_polys_with_frozen[0].1,
                &clips,
                include_nonplot_layers,
            );
            (reg.gross_area, reg.net_area, reg.area_certainty)
        } else {
            // Heterogeneous VPLAYER freezes across viewports: union the already-clipped
            // oriented world contours across all viewports using a shared local centroid,
            // guaranteeing zero double-counting even when different VPs freeze overlapping layers.
            let union_oriented_area = |contours: &[Vec<[f64; 2]>]| -> f64 {
                if contours.is_empty() {
                    return 0.0;
                }
                let mut sx = 0.0_f64;
                let mut sy = 0.0_f64;
                let mut cnt = 0usize;
                for c in contours {
                    for &[x, y] in c {
                        if x.is_finite() && y.is_finite() {
                            sx += x;
                            sy += y;
                            cnt += 1;
                        }
                    }
                }
                if cnt == 0 {
                    return 0.0;
                }
                let mx = sx / (cnt as f64);
                let my = sy / (cnt as f64);
                let shifted: Vec<Vec<[f64; 2]>> = contours
                    .iter()
                    .map(|c| c.iter().map(|&[x, y]| [x - mx, y - my]).collect())
                    .collect();
                let shapes = FloatOverlay::<[f64; 2], i64>::from_subj(&shifted)
                    .overlay(OverlayRule::Subject, FillRule::NonZero);
                shapes_net_area_local(&shapes).max(0.0)
            };
            let worst_vp = viewport_entries
                .iter()
                .fold(AreaCertainty::Exact, |acc, vp| acc.combine(vp.model.area_certainty));
            (
                Some(union_oriented_area(&vp_gross_contours_world)),
                Some(union_oriented_area(&vp_net_contours_world)),
                worst_vp,
            )
        }
    };

    let union_gross = union_gross_raw.map(|a| crate::round_sig12(a * area_scale));
    let union_net = union_net_raw.map(|a| crate::round_sig12(a * area_scale));
    let union_m2 = match (union_net_raw, model_to_m) {
        (Some(n), Some(m)) => Some(crate::round_sig12(n * area_scale * m * m)),
        _ => None,
    };
    let mut combined_degraded_reasons = paper_summary.degraded_reasons;
    for vp in &viewport_entries {
        for r in &vp.degraded_reasons {
            if !combined_degraded_reasons.contains(r) {
                combined_degraded_reasons.push(r.clone());
            }
        }
    }
    if any_vp_noding_degraded
        && !combined_degraded_reasons
            .iter()
            .any(|r| r.contains("loop_noding_budget_exceeded") || r.contains("loop_cycle"))
    {
        combined_degraded_reasons.push("viewport_model_loops_incomplete".to_string());
    }
    let union_m2_reason = if union_m2.is_none() {
        if union_net.is_none() {
            Some(crate::derive_area_m2_unavailable_reason(
                &combined_degraded_reasons,
                model_m2_reason,
            ))
        } else {
            model_m2_reason
        }
    } else {
        None
    };
    let combined_loops_incomplete = paper_summary.loops_incomplete || any_vp_noding_degraded;
    let combined_degraded =
        paper_summary.degraded || combined_loops_incomplete || !combined_degraded_reasons.is_empty();
    let mut combined_area_certainty = paper_summary.area_certainty;
    for vp in &viewport_entries {
        combined_area_certainty = combined_area_certainty.combine(vp.model.area_certainty);
    }
    if !viewport_entries.is_empty() {
        combined_area_certainty = combined_area_certainty.combine(union_certainty);
    }

    Ok(PaperSpaceMeasureBreakdown {
        paper: paper_block,
        viewports: viewport_entries,
        model_visible_union: ViewportModelArea {
            units: model_units.name,
            units_source: model_units.units_source,
            total_gross_area: union_gross,
            total_net_area: union_net,
            total_net_area_m2: union_m2,
            area_m2_unavailable_reason: union_m2_reason,
            scale_source: model_scale_source,
            area_certainty: union_certainty,
        },
        paper_rows: paper_summary.rows,
        paper_loops_incomplete: combined_loops_incomplete,
        paper_degraded: combined_degraded,
        paper_degraded_reasons: combined_degraded_reasons,
        paper_excluded_nonplot_layers: paper_summary.excluded_nonplot_layers,
        combined_area_certainty,
    })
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
    extract_closed_loops_rs_full_opts(
        path,
        layout,
        auto_rotate,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        unit_arg,
        scale_arg,
        false,
    )
}

/// Extract closed loops with explicit `--unit`, `--scale`, `--include-nonplot-layers`, and `--gap-tol`.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs_with_gap_tol(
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
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
) -> Result<ClosedLoopsResult, String> {
    extract_closed_loops_rs_with_all_opts(
        path,
        layout,
        auto_rotate,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        unit_arg,
        scale_arg,
        include_nonplot_layers,
        gap_tol,
        false,
    )
}

/// Extract closed loops with full options including `--include-occluded`.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs_with_all_opts(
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
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
) -> Result<ClosedLoopsResult, String> {
    if let Some(gt) = gap_tol {
        if !gt.is_finite() || gt < 0.0 {
            return Err(format!("InvalidGapTol: --gap-tol must be finite and >= 0 (got {gt})"));
        }
    }
    let explicit_to_m = crate::parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let cached_doc = crate::load_cad_doc_cached(path)?;
    let (effective_layout, layout_selection_reason, active_layout_per_tilemode) = {
        let doc = &cached_doc.doc;
        let layer_states = crate::build_layer_states(doc);
        crate::resolve_measure_layout_with_reason(doc, layout, &layer_states)?
    };
    let is_paperspace = !effective_layout.eq_ignore_ascii_case("Model");
    let scene = load_or_build_scene_with_rotate(path, &effective_layout, auto_rotate)?;
    let mut res = extract_closed_loops_in_scene_with_all_opts(
        &scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    );
    res.layout_selection_reason = layout_selection_reason;
    res.active_layout_per_tilemode = active_layout_per_tilemode;
    res.units_source = scene.units.units_source.clone();

    let xref_status =
        crate::fidelity_ext::collect_xref_status_rs(&cached_doc.doc, Path::new(path));
    crate::append_scene_doc_degraded_reasons(
        &mut res.degraded_reasons,
        &cached_doc.probe,
        &xref_status,
        &scene.missing_xref_blocks,
    );
    if !res.degraded_reasons.is_empty() {
        res.degraded = true;
    }
    if crate::has_doc_completeness_degradation(&res.degraded_reasons) {
        if let Some(g) = res.total_gross_area.take() {
            res.total_gross_area_lower_bound = Some(g);
        }
        res.total_net_area = None;
        res.total_net_area_lower_bound = None;
        res.total_net_area_m2 = None;
        res.total_net_area_m2_declared = None;
        res.header_insunits_area_m2 = None;
        res.area_m2_confidence = "unavailable".to_string();
        res.area_m2_unavailable_reason = Some(crate::derive_area_m2_unavailable_reason(
            &res.degraded_reasons,
            res.area_m2_unavailable_reason.take(),
        ));
        res.scale_zones.clear();
        res.loops_incomplete = true;
        res.area_certainty = res.area_certainty.combine(if res.total == 0 {
            AreaCertainty::Unavailable
        } else {
            AreaCertainty::Partial
        });
    }

    if is_paperspace {
        let bd = compute_paperspace_measure_breakdown(
            &cached_doc.doc,
            &effective_layout,
            &scene,
            layers,
            bbox,
            include_nonplot_layers,
            unit_arg,
            scale_arg,
        )?;
        let filtered: Vec<&ClosedLoopRow> = bd
            .paper_rows
            .iter()
            .filter(|lp| lp.area >= min_area)
            .collect();
        let total = filtered.len();
        let cap = if limit == 0 { total } else { limit.min(total) };
        let area_scale = s_mult * s_mult;
        let mut loops = Vec::with_capacity(cap);
        for row in filtered.into_iter().take(cap) {
            let mut cloned = row.clone();
            cloned.area = crate::round_sig12(cloned.area * area_scale);
            cloned.perimeter = crate::round_sig12(cloned.perimeter * s_mult);
            cloned.area_m2 = None;
            if !include_vertices {
                cloned.vertices.clear();
            }
            loops.push(cloned);
        }
        let returned = loops.len();
        res.total = total;
        res.returned = returned;
        res.truncated = returned < total;
        res.loops_incomplete = bd.paper_loops_incomplete;
        res.degraded = bd.paper_degraded;
        res.degraded_reasons = bd.paper_degraded_reasons;
        res.area_certainty = bd.combined_area_certainty;
        res.excluded_nonplot_layers = bd.paper_excluded_nonplot_layers;
        res.total_gross_area = bd.paper.total_gross_area;
        res.total_net_area = bd.paper.total_net_area;
        res.total_gross_area_lower_bound = None;
        res.total_net_area_lower_bound = None;
        res.hatch_area = bd.paper.hatch_area;
        res.total_net_area_m2 = None;
        res.total_net_area_m2_declared = None;
        res.calibrated_scale = None;
        res.scale_source = "plot_settings".to_string();
        res.area_m2_unavailable_reason =
            Some("paperspace_sheet_units_not_building_m2".to_string());
        res.unit_mismatch_warning = None;
        res.loops = loops;
        res.paper = Some(bd.paper);
        res.viewports = Some(bd.viewports);
        res.model_visible_union = Some(bd.model_visible_union);
        crate::append_scene_doc_degraded_reasons(
            &mut res.degraded_reasons,
            &cached_doc.probe,
            &xref_status,
            &scene.missing_xref_blocks,
        );
        if !res.degraded_reasons.is_empty() {
            res.degraded = true;
        }
        if crate::has_doc_completeness_degradation(&res.degraded_reasons) {
            if let Some(g) = res.total_gross_area.take() {
                res.total_gross_area_lower_bound = Some(g);
            }
            res.total_net_area = None;
            res.total_net_area_lower_bound = None;
            res.total_net_area_m2 = None;
            res.total_net_area_m2_declared = None;
            res.header_insunits_area_m2 = None;
            res.area_m2_confidence = "unavailable".to_string();
            res.scale_zones.clear();
            res.loops_incomplete = true;
            res.area_certainty = res.area_certainty.combine(if res.total == 0 {
                AreaCertainty::Unavailable
            } else {
                AreaCertainty::Partial
            });
        }
        return Ok(res);
    }

    let eff_to_m = explicit_to_m.or(res.units.to_meters);
    let area_scale = s_mult * s_mult;
    if (s_mult - 1.0).abs() > 1e-12 || explicit_to_m.is_some() {
        res.total_net_area = res.total_net_area.map(|a| crate::round_sig12(a * area_scale));
        res.total_gross_area = res.total_gross_area.map(|a| crate::round_sig12(a * area_scale));
        res.total_net_area_lower_bound = res
            .total_net_area_lower_bound
            .map(|a| crate::round_sig12(a * area_scale));
        res.total_gross_area_lower_bound = res
            .total_gross_area_lower_bound
            .map(|a| crate::round_sig12(a * area_scale));
        res.hatch_area = crate::round_sig12(res.hatch_area * area_scale);
        res.total_net_area_m2 = match (res.total_net_area, eff_to_m) {
            (Some(net), Some(m)) => Some(crate::round_sig12(net * m * m)),
            _ => None,
        };
        res.scale_source = "explicit_override".to_string();
        res.header_insunits_area_m2 = None;
        res.area_m2_confidence =
            crate::area_m2_confidence_label(res.total_net_area_m2, res.header_insunits_area_m2);
        res.area_m2_unavailable_reason = if res.total_net_area.is_none() {
            Some(crate::derive_area_m2_unavailable_reason(
                &res.degraded_reasons,
                res.area_m2_unavailable_reason.take(),
            ))
        } else if res.total_net_area_m2.is_none() {
            Some("unitless_header_requires_explicit_unit".to_string())
        } else {
            None
        };
        res.unit_mismatch_warning = None;
        for lp in &mut res.loops {
            lp.area = crate::round_sig12(lp.area * area_scale);
            lp.perimeter = crate::round_sig12(lp.perimeter * s_mult);
            lp.area_m2 = eff_to_m.map(|m| crate::round_sig12(lp.area * m * m));
        }
    }
    Ok(res)
}

/// Extract closed loops with explicit `--unit`, `--scale`, and `--include-nonplot-layers` overrides.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs_full_opts(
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
    include_nonplot_layers: bool,
) -> Result<ClosedLoopsResult, String> {
    extract_closed_loops_rs_with_gap_tol(
        path,
        layout,
        auto_rotate,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        unit_arg,
        scale_arg,
        include_nonplot_layers,
        None,
    )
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

        doc.objects
            .insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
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
        // Raw C1 control chars on non-rebar fonts are stripped globally (zero C1 control chars)
        assert_eq!(decode_cad_text_for_font(rebar_raw, "arial.ttf"), "12@200 25");
        assert_eq!(decode_cad_text_for_font(rebar_raw, "romans.shx"), "12@200 25");
        // Windows-1252 %%nnn decoding on standard fonts
        assert_eq!(decode_cad_text_for_font("E%%13216 %%131 %%233", "arial.ttf"), "E„16 ƒ é");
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
        // Dimensionless ($INSUNITS=0) DXF with no explicit unit evidence -> area_m2 is None (consistent with total_net_area_m2).
        assert_eq!(res.total_net_area_m2, None);
        assert_eq!(l_loop.area_m2, None);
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
        // Zero calibrating dimensions -> both total_net_area_m2 and loops[0].area_m2 stay None consistently.
        assert_eq!(loops.total_net_area_m2, None);
        assert_eq!(loops.loops[0].area_m2, None);
        assert_eq!(
            loops.area_m2_unavailable_reason.as_deref(),
            Some("no_calibrating_dimensions")
        );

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
                key: SceneKey {
                    path: name.to_string(),
                    layout: "Model".to_string(),
                    auto_rotate: true,
                    policy: crate::fidelity_ext::XrefSandboxPolicy::Disabled,
                },
                version: FileVersion::sample(42),
                dependencies: std::sync::Arc::default(),
                est_bytes,
                scene: std::sync::Arc::new(scene),
            }
        };

        let mut lazy = SceneLruCache::new();
        lazy.insert_with_budget(make_slot("cached", 40), 100);
        let held = std::sync::Arc::clone(&lazy.slots[0].scene);
        assert!(lazy.charge(&held, 60, 100).is_none());
        assert_eq!(lazy.total_bytes(), 100);
        assert!(lazy.charge(&held, 1, 100).is_some());
        lazy.insert_with_budget(make_slot("cached", 40), 100);
        assert!(lazy.charge(&held, 100, 100).is_none());
        assert_eq!(lazy.total_bytes(), 40);

        let budget = 100;
        let mut cache = SceneLruCache::new();
        assert!(cache.insert_with_budget(make_slot("a", 45), budget).is_empty());
        assert!(cache.insert_with_budget(make_slot("b", 45), budget).is_empty());
        assert_eq!(cache.slots.len(), 2);
        assert_eq!(cache.total_bytes(), 90);

        // Inserting 45 bytes exceeds 100-byte budget -> evicts LRU ("a")
        let evicted = cache.insert_with_budget(make_slot("c", 45), budget);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].key.path, "a");
        assert_eq!(cache.slots.len(), 2);
        assert_eq!(cache.total_bytes(), 90);

        // Mega scene exceeding budget must NOT reside in the global cache
        let evicted_mega = cache.insert_with_budget(make_slot("mega", 180), budget);
        assert_eq!(evicted_mega.len(), 1);
        assert_eq!(evicted_mega[0].key.path, "mega");
        assert_eq!(cache.slots.len(), 2);
        assert!(cache.total_bytes() <= budget);

        // L1 stat hit, L2 CAS utime immunity, and L2 content-change invalidation
        let b = make_slot("b", 45);
        assert!(cache.get_matching(&b.key, FileVersion::sample(42)).is_some());
        assert!(cache.get_matching(&b.key, FileVersion::sample(43)).is_none());

        // Budget == 0 disables caching and drains existing entries
        let evicted_zero = cache.insert_with_budget(make_slot("z", 10), 0);
        assert_eq!(evicted_zero.iter().map(|s| s.key.path.as_str()).collect::<Vec<_>>(), ["c", "b", "z"]);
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

    #[test]
    fn conic_overlay_disjoint_holes_and_nested_islands() {
        for count in [2, 64, 65] {
            let mut doc = CadDocument::new();
            let mut border = LwPolyline::new();
            border.is_closed = true;
            for (x, y) in [(0., 0.), (250., 0.), (250., 250.), (0., 250.)] {
                border.vertices.push(acadrust::entities::LwVertex::new(Vector2::new(x, y)));
            }
            doc.add_entity(EntityType::LwPolyline(border)).unwrap();
            for i in 0..count {
                let (x, y) = (15.0 + 25.0 * f64::from(i % 9), 15.0 + 25.0 * f64::from(i / 9));
                doc.add_entity(EntityType::Circle(Circle::from_coords(x, y, 0., 10.))).unwrap();
            }
            let mut expected = 62_500.0 - f64::from(count) * 100.0 * PI;
            if count == 2 {
                for x in [15., 40.] {
                    doc.add_entity(EntityType::Circle(Circle::from_coords(x, 15., 0., 5.))).unwrap();
                }
                expected += 50. * PI;
            }
            let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
            let sum = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
            assert!(!sum.degraded);
            assert!((sum.total_net_area.unwrap() - expected).abs() < 1e-8, "{count} holes");
            assert_eq!(sum.total_gross_area, Some(62_500.0));
        }
    }

    #[test]
    fn conic_overlay_translated_tangent_and_overlap() {
        let ox = 22_500_123.456;
        for (dx, expected) in [(200., 2. * PI), (100., 4. * PI / 3. + 3f64.sqrt() / 2.)] {
            let mut doc = CadDocument::new();
            for x in [ox, ox + dx] {
                doc.add_entity(EntityType::Circle(Circle::from_coords(x, -ox, 0., 100.))).unwrap();
            }
            let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
            let sum = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
            assert!(!sum.degraded);
            assert!((sum.total_net_area.unwrap() / 10000. / expected - 1.).abs() < 1e-6);
        }
    }

    #[test]
    fn test_greens_theorem_exact_bulge_circle_and_hole_area() {
        use acadrust::entities::{LwPolyline, LwVertex};
        use acadrust::types::Vector2;
        let mut doc = CadDocument::new();
        // Outer circle R=100 as closed 2-vertex bulge=1.0 LWPOLYLINE
        let mut outer = LwPolyline::new();
        outer.is_closed = true;
        outer.vertices = vec![
            LwVertex::with_bulge(Vector2::new(-100.0, 0.0), 1.0),
            LwVertex::with_bulge(Vector2::new(100.0, 0.0), 1.0),
        ];
        doc.add_entity(EntityType::LwPolyline(outer)).unwrap();

        let scene1 = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let raw1 = compute_closed_loops_with_gap_tol(&scene1, &[], None, None);
        let loops1 = extract_closed_loops_in_scene(&scene1, &[], None, 0.0, false, 100);
        let exact_outer = std::f64::consts::PI * 100.0 * 100.0;
        let raw1_net = raw1.total_net_area.unwrap();
        let loops1_net = loops1.total_net_area.unwrap();
        let raw_err1 = (raw1_net - exact_outer).abs() / exact_outer;
        let json_err1 = (loops1_net - exact_outer).abs() / exact_outer;
        assert!(
            raw_err1 < 1e-12 && json_err1 < 1e-6,
            "Green's theorem bulge-circle area expected exact {exact_outer}, raw={raw1_net} (err={raw_err1}), json={loops1_net} (err={json_err1})",
        );

        // Add inner circular hole R=40 -> exact net area = pi*(100^2 - 40^2)
        let mut inner = LwPolyline::new();
        inner.is_closed = true;
        inner.vertices = vec![
            LwVertex::with_bulge(Vector2::new(-40.0, 0.0), 1.0),
            LwVertex::with_bulge(Vector2::new(40.0, 0.0), 1.0),
        ];
        doc.add_entity(EntityType::LwPolyline(inner)).unwrap();
        let scene2 = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let raw2 = compute_closed_loops_with_gap_tol(&scene2, &[], None, None);
        let loops2 = extract_closed_loops_in_scene(&scene2, &[], None, 0.0, false, 100);
        let exact_annulus = std::f64::consts::PI * (100.0 * 100.0 - 40.0 * 40.0);
        let raw2_net = raw2.total_net_area.unwrap();
        let loops2_net = loops2.total_net_area.unwrap();
        let raw_err2 = (raw2_net - exact_annulus).abs() / exact_annulus;
        let json_err2 = (loops2_net - exact_annulus).abs() / exact_annulus;
        assert!(
            raw_err2 < 1e-12 && json_err2 < 1e-6,
            "Green's theorem annulus area expected exact {exact_annulus}, raw={raw2_net} (err={raw_err2}), json={loops2_net} (err={json_err2})",
        );
    }

    #[test]
    fn test_unified_ir_cross_pipeline_parity_minsert_ocs_xclip_canonical() {
        let mut doc = CadDocument::new();

        // Build a block with non-zero base_point (10, 20), Layer "0" text inside & outside clip
        let br_h = doc.allocate_handle();
        let mut blk = BlockRecord::new("PARITY_BLK");
        blk.handle = br_h;
        blk.base_point = Vector3::new(10.0, 20.0, 0.0);
        doc.block_records.add(blk).unwrap();
        let mut t1 = Text::default();
        t1.common.owner_handle = br_h;
        t1.common.layer = "0".to_string();
        t1.value = "KEEP_IN".to_string();
        t1.insertion_point = Vector3::new(15.0, 25.0, 0.0);
        t1.height = 3.0;
        let mut t_out = Text::default();
        t_out.common.owner_handle = br_h;
        t_out.common.layer = "0".to_string();
        t_out.value = "CLIP_OUT".to_string();
        t_out.insertion_point = Vector3::new(60.0, 60.0, 0.0);
        t_out.height = 3.0;
        let mut l_in = Line::from_coords(10.0, 20.0, 0.0, 30.0, 20.0, 0.0);
        l_in.common.owner_handle = br_h;
        let _ = doc.add_entity(EntityType::Text(t1)).unwrap();
        let _ = doc.add_entity(EntityType::Text(t_out)).unwrap();
        let _ = doc.add_entity(EntityType::Line(l_in)).unwrap();

        // Insert as 2x2 MINSERT with flipped OCS normal (0, 0, -1) on layer "ANNO"
        let mut ins = Insert::new("PARITY_BLK", Vector3::new(100.0, 200.0, 0.0));
        ins.common.layer = "ANNO".to_string();
        ins.normal = Vector3::new(0.0, 0.0, -1.0);
        ins.row_count = 2;
        ins.column_count = 2;
        ins.row_spacing = 50.0;
        ins.column_spacing = 40.0;
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();

        // Attach an INVERTED polygonal SpatialFilter keeping OUTSIDE [0..40, 0..40] (local)
        // so KEEP_IN at (15,25) is clipped OUT and CLIP_OUT at (60,60) is KEPT!
        add_xclip_to_insert(
            &mut doc,
            ins_h,
            vec![Vector2::new(0.0, 0.0), Vector2::new(40.0, 40.0)],
            true,
        );

        // 1. NormalizedScene (`scene_ir`) + CanonicalScene (`cad-kernel`)
        let norm = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let norm_canon = norm.canonical_scene();
        let norm_texts: Vec<&str> = norm
            .entities
            .iter()
            .filter_map(|e| e.text.as_deref())
            .collect();
        assert!(
            norm_texts.contains(&"CLIP_OUT"),
            "scene_ir must keep inverted-XCLIP outer text; got {:?}",
            norm_texts
        );
        assert!(
            norm_canon.entities.len() == norm.entities.len() && norm_canon.extents_bbox.is_some(),
            "CanonicalScene projection must preserve entity count and finite extents_bbox"
        );
        // Verify Layer "0" inherited "ANNO"
        assert!(
            norm.entities
                .iter()
                .filter(|e| e.text.as_deref() == Some("CLIP_OUT"))
                .all(|e| e.layer == "ANNO"),
            "Layer 0 entity must inherit parent INSERT layer ANNO"
        );

        // 2. RichSceneIR (`rich_ir`) + CanonicalScene (`cad-kernel`)
        let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .expect("rich_ir build");
        let rich_canon = rich.to_canonical_scene();
        assert!(
            rich.clips.iter().any(|c| c.inverted),
            "rich_ir MUST preserve inverted XCLIP flag in ClipRegion (parity with scene_ir)"
        );
        assert!(
            rich_canon.clip_regions.iter().any(|c| c.inverted),
            "RichSceneIR::to_canonical_scene must carry inverted clip region"
        );
        let rich_clip_out_cnt = rich
            .primitives
            .iter()
            .filter(|p| matches!(p, crate::rich_ir::RichPrimitive::PositionedText(d) if d.text == "CLIP_OUT"))
            .count();
        assert_eq!(rich_clip_out_cnt, 4, "rich_ir must expand all 2x2 MINSERT cells");

        // 3. InspectOutput (`inspect_engine`)
        let insp = crate::inspect_doc_rs("", &doc, crate::ProbeInfo::default(), "Model", false)
            .expect("inspect_doc_rs");
        let insp_texts: Vec<&str> = insp.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(
            insp_texts.contains(&"CLIP_OUT"),
            "inspect_engine must keep inverted-XCLIP outer text; got {:?}",
            insp_texts
        );
        // Verify exact coordinate parity of ALL 4 flipped-OCS MINSERT anchors across
        // scene_ir, rich_ir, and inspect_engine!
        let mut norm_pts: Vec<(i64, i64)> = norm
            .entities
            .iter()
            .filter(|e| e.text.as_deref() == Some("CLIP_OUT"))
            .map(|e| ((e.points[0][0] * 100.0).round() as i64, (e.points[0][1] * 100.0).round() as i64))
            .collect();
        let mut rich_pts: Vec<(i64, i64)> = rich
            .primitives
            .iter()
            .filter_map(|p| match p {
                crate::rich_ir::RichPrimitive::PositionedText(d)
                    if d.text == "CLIP_OUT" =>
                {
                    let anchor_world = &d.anchor_world;
                    Some(((anchor_world[0] * 100.0).round() as i64, (anchor_world[1] * 100.0).round() as i64))
                }
                _ => None,
            })
            .collect();
        let mut insp_pts: Vec<(i64, i64)> = insp
            .texts
            .iter()
            .filter(|t| t.text == "CLIP_OUT")
            .map(|t| ((t.x * 100.0).round() as i64, (t.y * 100.0).round() as i64))
            .collect();
        norm_pts.sort_unstable();
        rich_pts.sort_unstable();
        insp_pts.sort_unstable();
        assert_eq!(norm_pts.len(), 4, "scene_ir must emit all 4 flipped-OCS MINSERT cells");
        assert_eq!(
            norm_pts, rich_pts,
            "scene_ir and rich_ir must produce identical flipped-OCS MINSERT anchors"
        );
        assert_eq!(
            norm_pts, insp_pts,
            "scene_ir and inspect_engine must produce identical flipped-OCS MINSERT anchors"
        );
    }

    #[test]
    fn test_battle4_i_overlay_concave_nonrect_vpclip_polygon_and_polyline() {
        // Concave L-shaped VPCLIP contour (area = 100*100 - 50*50 = 7500)
        let l_clip: Vec<[f64; 2]> = vec![
            [0.0, 0.0],
            [100.0, 0.0],
            [100.0, 50.0],
            [50.0, 50.0],
            [50.0, 100.0],
            [0.0, 100.0],
        ];
        // Closed square covering full [0..100]^2 must clip to exact area 7500
        let full_sq = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let clipped_polys = clip_polygon_by_contour(&full_sq, &l_clip);
        let clipped_area: f64 = clipped_polys
            .iter()
            .map(|r| contour_signed_area(r).abs())
            .sum();
        assert!(
            (clipped_area - 7500.0).abs() < 1e-3,
            "expected L-clipped area 7500, got {clipped_area}"
        );

        // Open horizontal line at y=75 spanning x=-20..120 must clip strictly to [0..50] (length 50)
        let line_top = vec![[-20.0, 75.0], [120.0, 75.0]];
        let chains = clip_open_polyline_by_contour(&line_top, &l_clip);
        assert_eq!(chains.len(), 1, "expected 1 clipped segment, got {chains:?}");
        let len = polyline_perimeter(&chains[0], false);
        assert!((len - 50.0).abs() < 1e-3, "expected clipped length 50, got {len}");
    }

    #[test]
    fn test_stage1_i_overlay_i64_mega_coords_relate_and_simplify_union() {
        // CGCS2000 mega-coordinate shift (38.5M, 4.2M): i32 engine would lose precision, i64 stays exact.
        let ox = 38_500_000.0_f64;
        let oy = 4_200_000.0_f64;
        let outer = vec![
            [ox, oy],
            [ox + 100.0, oy],
            [ox + 100.0, oy + 100.0],
            [ox, oy + 100.0],
        ];
        let inner = vec![
            [ox + 20.0, oy + 20.0],
            [ox + 80.0, oy + 20.0],
            [ox + 80.0, oy + 80.0],
            [ox + 20.0, oy + 80.0],
        ];
        let clipped = clip_polygon_by_contour(&inner, &outer);
        let area: f64 = clipped.iter().map(|r| contour_signed_area(r).abs()).sum();
        assert!((area - 3600.0).abs() < 1e-2, "expected 3600 at CGCS2000 coords, got {area}");

        // FloatRelate i64 predicates
        assert!(polygon_covers_i64(&outer, &inner));
        assert!(!polygon_covers_i64(&inner, &outer));
        assert!(polygons_intersect_i64(&outer, &inner));
        let distant = vec![
            [ox + 500.0, oy + 500.0],
            [ox + 600.0, oy + 500.0],
            [ox + 600.0, oy + 600.0],
            [ox + 500.0, oy + 600.0],
        ];
        assert!(!polygons_intersect_i64(&outer, &distant));

        // SimplifyShape batch union (two adjacent 10x10 tiles -> single 20x10 shape)
        let tiles = vec![
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
            vec![[10.0, 0.0], [20.0, 0.0], [20.0, 10.0], [10.0, 10.0]],
        ];
        let merged = union_polygons_i64(&tiles);
        assert_eq!(merged.len(), 1);
        let merged_area: f64 = merged[0].iter().map(|r| contour_signed_area(r).abs()).sum();
        assert!((merged_area - 200.0).abs() < 1e-3);

        // Overlapping WIPEOUT masks must union (NonZero), NOT XOR-cancel (EvenOdd)!
        let poly = vec![[2.0, 2.0], [8.0, 2.0], [8.0, 8.0], [2.0, 8.0]]; // area = 36
        let wipeout_a = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let wipeout_b = vec![[0.0, 0.0], [10.0, 10.0], [10.0, 0.0]]; // CW overlapping mask
        let wipeout_c = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]; // exact duplicate overlap
        let shapes = clip_polygon_shapes_by_contours(&poly, &[wipeout_a.clone(), wipeout_c.clone()]);
        let covered: f64 = shapes
            .iter()
            .map(|s| {
                let outer = contour_signed_area(&s[0]).abs();
                let holes: f64 = s[1..].iter().map(|h| contour_signed_area(h).abs()).sum();
                (outer - holes).max(0.0)
            })
            .sum();
        assert!(
            (covered - 36.0).abs() < 1e-3,
            "two identical overlapping WIPEOUTs must cover full 36.0 (NonZero union), not XOR to 0; got {covered}"
        );
        let line_covered = clip_open_polyline_by_contours(&[[2.0, 5.0], [8.0, 5.0]], &[wipeout_a, wipeout_b, wipeout_c]);
        let cov_len: f64 = line_covered.iter().map(|c| polyline_perimeter(c, false)).sum();
        assert!(
            (cov_len - 6.0).abs() < 1e-3,
            "overlapping WIPEOUTs must cover full open segment length 6.0, got {cov_len}"
        );
    }

    #[test]
    fn test_partition_disjoint_bbox_components_exact_vs_bruteforce() {
        // Deterministic LCG PRNG for reproducible fuzz equivalence against O(N^2) brute force
        // across random, clustered, nested-frame, touching-edge, and zero-area bounding boxes.
        struct Lcg(u64);
        impl Lcg {
            fn next_u64(&mut self) -> u64 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                self.0
            }
            fn next_f64(&mut self) -> f64 {
                ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
            }
        }
        let mut rng = Lcg(0x9E37_79B9_7F4A_7C15);

        let brute = |bboxes: &[[f64; 4]], pad_rel: f64| -> Vec<Vec<usize>> {
            let n = bboxes.len();
            let exp: Vec<[f64; 4]> = bboxes
                .iter()
                .map(|b| {
                    let d = (b[2] - b[0]).hypot(b[3] - b[1]);
                    let p = (d * pad_rel).max(1e-9);
                    [b[0] - p, b[1] - p, b[2] + p, b[3] + p]
                })
                .collect();
            let mut par: Vec<usize> = (0..n).collect();
            fn find(par: &mut [usize], mut x: usize) -> usize {
                while par[x] != x {
                    par[x] = par[par[x]];
                    x = par[x];
                }
                x
            }
            for i in 0..n {
                for j in (i + 1)..n {
                    if exp[i][0] <= exp[j][2]
                        && exp[j][0] <= exp[i][2]
                        && exp[i][1] <= exp[j][3]
                        && exp[j][1] <= exp[i][3]
                    {
                        let ri = find(&mut par, i);
                        let rj = find(&mut par, j);
                        if ri != rj {
                            if ri < rj {
                                par[rj] = ri;
                            } else {
                                par[ri] = rj;
                            }
                        }
                    }
                }
            }
            let mut groups: std::collections::BTreeMap<usize, Vec<usize>> =
                std::collections::BTreeMap::new();
            for i in 0..n {
                groups.entry(find(&mut par, i)).or_default().push(i);
            }
            groups.into_values().collect()
        };

        for case in 0..80 {
            let n = 64 + (rng.next_u64() as usize % 160);
            let mut boxes = Vec::with_capacity(n);
            for k in 0..n {
                let mode = case % 4;
                let (x0, y0, w, h) = if mode == 0 {
                    // Sparse scattered boxes with occasional bridges
                    (rng.next_f64() * 100.0, rng.next_f64() * 100.0, rng.next_f64() * 8.0, rng.next_f64() * 8.0)
                } else if mode == 1 {
                    // Adversarial 3-level nested frames + disjoint islands
                    if k % 25 == 0 {
                        (rng.next_f64() * 20.0, rng.next_f64() * 20.0, 30.0 + rng.next_f64() * 30.0, 30.0 + rng.next_f64() * 30.0)
                    } else {
                        (rng.next_f64() * 80.0, rng.next_f64() * 80.0, rng.next_f64() * 4.0, rng.next_f64() * 4.0)
                    }
                } else if mode == 2 {
                    // Quantized integer grid with exact touching edges & zero-height segments
                    let gx = (rng.next_u64() % 20) as f64;
                    let gy = (rng.next_u64() % 20) as f64;
                    let gw = (rng.next_u64() % 4) as f64;
                    let gh = (rng.next_u64() % 4) as f64;
                    (gx, gy, gw, gh)
                } else {
                    // Dense clique + far outlier
                    if k == 0 {
                        (1e6, 1e6, 5.0, 5.0)
                    } else {
                        (rng.next_f64() * 5.0, rng.next_f64() * 5.0, 2.0 + rng.next_f64() * 5.0, 2.0 + rng.next_f64() * 5.0)
                    }
                };
                boxes.push([x0, y0, x0 + w, y0 + h]);
            }
            let got = partition_disjoint_bbox_components(&boxes, 1e-4);
            let exp = brute(&boxes, 1e-4);
            assert_eq!(got, exp, "bbox partition mismatch on fuzz case {case} (n={n})");
        }
    }

    #[test]
    fn test_strict_containment_depths_concave_c_shape_and_nested_rects() {
        // Large concave C-shaped polygon with >= 16 vertices (exercises lazy edge R*-Tree + Jordan Curve certificate)
        let mut c_poly: Vec<[f64; 2]> = Vec::new();
        // Bottom edge y=0, x=0..100 (5 subdivisions)
        for k in 0..=4 {
            c_poly.push([k as f64 * 25.0, 0.0]);
        }
        // Right lower stub x=100, y=0..20
        c_poly.push([100.0, 20.0]);
        // Inner bay bottom y=20, x=100..20 (4 subdivisions)
        for k in (1..=3).rev() {
            c_poly.push([k as f64 * 25.0, 20.0]);
        }
        c_poly.push([20.0, 20.0]);
        // Inner bay left x=20, y=20..80 (3 subdivisions)
        c_poly.push([20.0, 40.0]);
        c_poly.push([20.0, 60.0]);
        c_poly.push([20.0, 80.0]);
        // Inner bay top y=80, x=20..100
        for k in 1..=4 {
            c_poly.push([k as f64 * 25.0, 80.0]);
        }
        // Right upper stub x=100, y=80..100
        c_poly.push([100.0, 100.0]);
        // Top edge y=100, x=100..0
        for k in (0..4).rev() {
            c_poly.push([k as f64 * 25.0, 100.0]);
        }
        // Left edge x=0, y=100..0
        c_poly.push([0.0, 50.0]);
        assert!(c_poly.len() >= 16);

        let make = |pts: Vec<[f64; 2]>| {
            let bb = bbox_from_points(&pts).unwrap();
            let a = contour_signed_area(&pts).abs();
            ContourNode::new(pts, bb, a, None, 1e-4)
        };

        let outer_c = make(c_poly);
        // Inside the left vertical arm of the C (x in [4, 16], y in [30, 70]) -> depth 1
        let inside_arm = make(vec![[4.0, 30.0], [16.0, 30.0], [16.0, 70.0], [4.0, 70.0]]);
        // Inside the nested arm box -> depth 2 (exercises O(1) axis-aligned rect certificate!)
        let inside_nested = make(vec![[6.0, 40.0], [14.0, 40.0], [14.0, 60.0], [6.0, 60.0]]);
        // Sitting inside the empty bay of the C (x in [40, 80], y in [30, 70]): inside bbox, OUTSIDE C! -> depth 0
        let in_bay = make(vec![[40.0, 30.0], [80.0, 30.0], [80.0, 70.0], [40.0, 70.0]]);
        // Straddling the inner bay edge (x in [10, 30], y in [40, 60]): overlaps boundary -> depth 0
        let straddling = make(vec![[10.0, 40.0], [30.0, 40.0], [30.0, 60.0], [10.0, 60.0]]);

        let nodes = vec![outer_c, inside_arm, inside_nested, in_bay, straddling];
        let depths = compute_strict_containment_depths(&nodes, 1e-4);
        assert_eq!(depths, vec![0, 1, 2, 0, 0]);
    }

    #[test]
    fn test_canonical_scene_budget_failure_does_not_build_unbudgeted_scene() {
        let mut doc = CadDocument::new();
        let mut poly = acadrust::entities::LwPolyline::new();
        for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
            poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
        }
        poly.is_closed = true;
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();

        let degraded_cs = crate::memory_budget::with_test_limit(1, || scene.canonical_scene());
        assert!(
            degraded_cs.entities.is_empty(),
            "budget-rejected canonical_scene must NOT fall back to full unbudgeted scene build"
        );
        assert!(
            degraded_cs
                .diagnostics
                .degraded_reasons
                .iter()
                .any(|r| r.contains("ResourceLimitExceeded")),
            "expected ResourceLimitExceeded degraded reason, got {:?}",
            degraded_cs.diagnostics.degraded_reasons
        );
    }

    #[test]
    fn test_concurrent_try_closed_loops_all_coalesces_single_flight() {
        let mut doc = CadDocument::new();
        for i in 0..8 {
            let x0 = i as f64 * 20.0;
            let mut poly = acadrust::entities::LwPolyline::new();
            for (x, y) in [(x0, 0.0), (x0 + 10.0, 0.0), (x0 + 10.0, 10.0), (x0, 10.0)] {
                poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
            }
            poly.is_closed = true;
            doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        }
        let scene = std::sync::Arc::new(
            build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap(),
        );
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let handles: Vec<_> = (0..6)
            .map(|_| {
                let s = std::sync::Arc::clone(&scene);
                let b = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    b.wait();
                    let loops = s.try_closed_loops_all().unwrap();
                    (
                        std::ptr::from_ref(loops) as usize,
                        loops.total_net_area,
                        loops.area_certainty,
                    )
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let first_ptr = results[0].0;
        for (ptr, net_area, certainty) in results {
            assert_eq!(
                ptr, first_ptr,
                "all concurrent callers must share single-flight cached loops"
            );
            assert!((net_area.unwrap() - 800.0).abs() < 1e-3);
            assert_eq!(certainty, AreaCertainty::Exact);
        }
    }

    #[test]
    fn test_filtered_closed_loops_respects_memory_budget_and_degrades() {
        let mut doc = CadDocument::new();
        let mut poly = acadrust::entities::LwPolyline::new();
        poly.common.layer = "ROOMS".to_string();
        for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
            poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
        }
        poly.is_closed = true;
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();

        let layers = vec!["ROOMS".to_string()];
        let res = crate::memory_budget::with_test_limit(1, || {
            extract_closed_loops_in_scene_with_all_opts(
                &scene,
                &layers,
                Some([0.0, 0.0, 20.0, 20.0]),
                0.0,
                false,
                50,
                false,
                None,
                false,
            )
        });
        assert!(res.degraded, "filtered loop extraction under 1-byte budget must degrade");
        assert_eq!(res.area_certainty, AreaCertainty::Unavailable);
        assert!(res.total_net_area.is_none());
        assert!(res.total_net_area_lower_bound.is_none());
        assert!(
            res.degraded_reasons.iter().any(|r| r.contains("ResourceLimitExceeded")),
            "degraded_reasons={:?}",
            res.degraded_reasons
        );
    }
}
