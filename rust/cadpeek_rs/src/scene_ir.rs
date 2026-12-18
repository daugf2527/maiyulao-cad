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
    Insert, MText, Text,
    Viewport,
};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::{CadDocument, EntityType, Handle};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::core::solver::{Precision, Solver, Strategy};
use i_overlay::float::clip::FloatClip;
use i_overlay::float::overlay::FloatOverlay;
use i_overlay::float::relate::FloatRelate;
use i_overlay::float::simplify::SimplifyShape;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::string::clip::ClipRule;
use rayon::prelude::*;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use rustc_hash::FxHashMap;
use crate::components::UnionFind;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::{PI, TAU};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const MAX_BLOCK_DEPTH: usize = crate::MAX_BLOCK_DEPTH;
pub const MAX_MINSERT_DIM: u16 = crate::MAX_MINSERT_GRID as u16;
const DEFAULT_SCENE_CACHE_MB: usize = 128;
const SCENE_TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

/// Scene cache budget in bytes: `CADPEEK_SCENE_CACHE_MB` in whole MiB (default 128).
pub(crate) fn scene_cache_budget_bytes() -> usize {
    crate::parse_cache_budget_bytes("CADPEEK_SCENE_CACHE_MB", DEFAULT_SCENE_CACHE_MB)
}

/// Whether a cached scene with XREF dependencies may be reused: `CADPEEK_XREF_CACHE=0` turns
/// reuse off; unset or any other value keeps it on.
pub(crate) fn xref_scene_cache_enabled() -> bool {
    std::env::var_os("CADPEEK_XREF_CACHE").is_none_or(|v| v != "0")
}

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
    pub by_insert_handle: HashMap<u64, Arc<XClipPoly>>,
    pub by_xdic_handle: HashMap<u64, Arc<XClipPoly>>,
}

/// The flat code-102 labels are not brace-delimited XRecord sections.
/// COMPARE must reproduce the live filter. Its bridge may omit most of the
/// original polygon, so recover the inner boundary from the first section.
fn inverted_boundary<'a>(
    sf: &'a SpatialFilter,
    xr: &acadrust::objects::XRecord,
) -> Option<std::borrow::Cow<'a, [acadrust::types::Vector2]>> {
    use acadrust::objects::{XRecordEntry, XRecordValue};
    use acadrust::types::Vector2;
    use geo::Validation;

    let points = sf.boundary_points.as_slice();
    if let [XRecordEntry { code: 70, value }] = xr.entries.as_slice() {
        let inverted = match value {
            XRecordValue::Int64(v) => *v != 0,
            XRecordValue::Bool(v) => *v,
            _ => value.as_i32()? != 0,
        };
        return inverted.then(|| points.into());
    }
    let label = |entry: &XRecordEntry, name: &str| {
        entry.code == 102 && entry.value.as_string().is_some_and(|s| s.eq_ignore_ascii_case(name))
    };
    let (head, rest) = xr.entries.split_first()?;
    if !label(head, "ACAD_INVERTEDCLIP_ROUNDTRIP") {
        return None;
    }
    let (inner, tail) = rest.split_at(rest.iter().position(|e| e.code == 102)?);
    let (compare, saved) = tail.split_first()?;
    if !label(compare, "ACAD_INVERTEDCLIP_ROUNDTRIP_COMPARE")
        || inner.len() < 2 || saved.len() != points.len()
    {
        return None;
    }
    let point = |entry: &XRecordEntry| {
        let (x, y, z) = entry.value.as_point3d()?;
        (entry.code == 10 && x.is_finite() && y.is_finite() && z == 0.)
            .then_some(Vector2::new(x, y))
    };
    if !saved.iter().zip(points).all(|(e, p)| point(e) == Some(*p)) {
        return None;
    }
    let ring = inner.iter().map(point).collect::<Option<Vec<_>>>()?;
    if ring == points || !points.contains(&ring[0]) {
        return None;
    }
    if let [a, b] = ring.as_slice() {
        if a.x == b.x || a.y == b.y {
            return None;
        }
    } else {
        let line = geo::LineString::from_iter(ring.iter().map(|p| [p.x, p.y]));
        if !geo::Polygon::new(line, vec![]).is_valid() {
            return None;
        }
    }
    Some(ring.into())
}

fn spatial_clip(
    doc: &CadDocument,
    root: &Dictionary,
    record: impl FnOnce(Handle) -> Option<Handle>,
) -> Option<XClipPoly> {
    let ObjectType::Dictionary(filter) = doc.objects.get(&root.get("ACAD_FILTER")?)? else {
        return None;
    };
    let ObjectType::SpatialFilter(sf) = doc.objects.get(&filter.get("SPATIAL")?)? else {
        return None;
    };
    if !sf.display_enabled || sf.boundary_points.len() < 2 {
        return None;
    }
    let inner = record(sf.handle).and_then(|h| match doc.objects.get(&h)? {
        ObjectType::XRecord(xr) => inverted_boundary(sf, xr),
        _ => None,
    });
    let points = inner.as_deref().unwrap_or(&sf.boundary_points);
    let place = |x, y| {
        let reference = sf.clip_bound_transform.transform_point(acadrust::types::Vector3::new(x, y, 0.0));
        let p = sf.inverse_block_transform.transform_point(reference);
        (p.x.is_finite() && p.y.is_finite()).then_some([p.x, p.y])
    };
    let boundary_points = if let [a, b] = points {
        if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite())
            || (a.x - b.x).abs() < 1e-12 || (a.y - b.y).abs() < 1e-12
        {
            return None;
        }
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        vec![place(x0, y0)?, place(x1, y0)?, place(x1, y1)?, place(x0, y1)?]
    } else {
        points.iter().map(|p| place(p.x, p.y)).collect::<Option<Vec<_>>>()?
    };
    Some(XClipPoly {
        boundary_points,
        inverted: inner.is_some(),
        front_clip: sf.front_clip,
        back_clip: sf.back_clip,
    })
}

/// Resolve object handles directly, retaining only the reverse owner links missing on filters.
pub fn build_xclip_index(doc: &CadDocument) -> XClipIndex {
    let mut records = HashMap::new();
    let mut roots = Vec::new();
    for obj in crate::iter_objects_deterministic(doc) {
        let ObjectType::Dictionary(d) = obj else { continue };
        if d.get("ACAD_FILTER").is_some() {
            roots.push(d);
        }
        if !d.owner.is_null() {
            if let Some(h) = d.get("ACAD_XREC_ROUNDTRIP") {
                records.entry(d.owner).and_modify(|v| *v = None).or_insert(Some(h));
            }
        }
    }
    let mut index = XClipIndex::default();
    for root_dic in roots {
        let Some(clip) = spatial_clip(doc, root_dic, |h| records.get(&h).copied().flatten()) else {
            continue;
        };
        let clip = Arc::new(clip);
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

impl XClipPoly {
    /// Use the same cell placement as the geometry, including the block base point.
    pub(crate) fn placed(&self, apply: impl Fn(f64, f64) -> (f64, f64)) -> Vec<[f64; 2]> {
        self.boundary_points.iter().map(|&[x, y]| {
            let (x, y) = apply(x, y);
            [x, y]
        }).collect()
    }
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
        Some((clip.placed(|x, y| mat.apply(x, y)), clip.inverted))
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
        ActiveClip::new(poly.to_vec(), inverted).passes(x, y)
    }

    /// Resolve a single `XClipPoly` directly from `doc` without building the full index.
    pub(crate) fn resolve_single_clip(doc: &CadDocument, ins: &Insert) -> Option<XClipPoly> {
        let ObjectType::Dictionary(root) = doc.objects.get(&ins.common.xdictionary_handle?)? else {
            return None;
        };
        spatial_clip(doc, root, |h| {
            let mut handles = doc.objects.values().filter_map(|obj| match obj {
                ObjectType::Dictionary(d) if !h.is_null() && d.owner == h => d.get("ACAD_XREC_ROUNDTRIP"),
                _ => None,
            });
            let first = handles.next()?;
            handles.next().is_none().then_some(first)
        })
    }

    /// Resolve a single clip without building the full index. The filter has no
    /// back-reference to its extension dictionary, so owner lookup requires a scan.
    pub fn clip_box_wcs_single(
        doc: &CadDocument,
        ins: &Insert,
        base_pt: (f64, f64),
    ) -> Option<[f64; 4]> {
        let clip = Self::resolve_single_clip(doc, ins)?;
        if clip.inverted {
            return None;
        }
        Self::array_clip_bounds(ins, base_pt, &clip.boundary_points)
    }

    fn array_clip_bounds(
        ins: &Insert,
        base_pt: (f64, f64),
        boundary: &[[f64; 2]],
    ) -> Option<[f64; 4]> {
        use rstar::Envelope;
        let base = acadrust::types::Vector3::new(base_pt.0, base_pt.1, 0.);
        let (cells, _) = cad_kernel::expand_insert_corner_cells_se3(
            ins, base, None, cad_kernel::MAX_MINSERT_DIM,
        );
        let mut points = cells.iter().flat_map(|cell| boundary.iter().map(move |&[x, y]| {
            let (u, v) = cell.mat4.apply_xy(x, y);
            (crate::coord_is_valid(u) && crate::coord_is_valid(v)).then_some([u, v])
        }));
        let first = AABB::from_point(points.next()??);
        let bounds = points.try_fold(first, |bounds, point| {
            Some(bounds.merged(&AABB::from_point(point?)))
        })?;
        let [x0, y0] = bounds.lower();
        let [x1, y1] = bounds.upper();
        Some([x0, y0, x1, y1])
    }

    /// Compute the finite WCS AABB for a non-inverted clip boundary on `ins` (respecting `base_pt`).
    /// Returns `None` when no clip exists or when the clip is inverted (unbounded exterior).
    pub fn clip_box_wcs(&self, ins: &Insert, base_pt: (f64, f64)) -> Option<[f64; 4]> {
        let clip = self.get(ins)?;
        if clip.inverted {
            return None;
        }
        Self::array_clip_bounds(ins, base_pt, &clip.boundary_points)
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
        ActiveClip::new(poly, inverted).passes(wx, wy)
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
        ActiveClip::new(poly, inverted).passes_box(bbox)
    }

    #[cfg(test)]
    fn bbox_passes_poly(poly: &[[f64; 2]], inverted: bool, bbox: [f64; 4]) -> bool {
        ActiveClip::new(poly.to_vec(), inverted).passes_box(bbox)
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
        self.hidden_reason(layer_name, vp_frozen).is_none()
    }

    fn hidden_reason(&self, layer_name: &str, vp_frozen: Option<&HashSet<String>>) -> Option<&'static str> {
        if let Some(vf) = vp_frozen {
            if !vf.is_empty() {
                if layer_name.len() <= 128 && layer_name.is_ascii() {
                    let mut buf = [0u8; 128];
                    for (dst, &src) in buf.iter_mut().zip(layer_name.as_bytes()) {
                        *dst = src.to_ascii_lowercase();
                    }
                    let low = unsafe { std::str::from_utf8_unchecked(&buf[..layer_name.len()]) };
                    if vf.contains(low) {
                        return Some("viewport_frozen");
                    }
                } else if vf.contains(&layer_name.to_ascii_lowercase()) {
                    return Some("viewport_frozen");
                }
            }
        }
        self.get(layer_name).filter(|s| !s.visible).map(|_| "layer_hidden")
    }

    /// Returns `false` for `Defpoints` (always non-plotting in AutoCAD) and any layer with
    /// `Layer.is_plottable == false`.
    pub fn is_plottable(&self, layer_name: &str) -> bool {
        if layer_name.eq_ignore_ascii_case("defpoints") {
            return false;
        }
        self.get(layer_name).map(|s| s.plottable).unwrap_or(true)
    }

    pub(crate) fn is_entity_plottable(&self, ent: &SceneEntity) -> bool {
        !ent.nonplot_in_source && self.is_plottable(&ent.layer)
    }

    /// Call after applying the layer filter, so an explicit selection overrides plot flags.
    pub(crate) fn measure_entity(&self, ent: &SceneEntity, include_nonplot: bool, selected: bool) -> bool {
        include_nonplot || selected || self.is_entity_plottable(ent)
    }
}

pub fn build_normalized_layer_table(doc: &CadDocument) -> LayerTable {
    LayerTable::from_doc(doc)
}

/// Resolve an entity's effective layer at explicit block recursion `depth` via canonical
/// `cad_kernel::effective_child_layer` (falling back to `"0"` when the resolved layer name is empty).
#[inline]
pub fn resolve_effective_layer_at_depth(
    ent_layer: &str,
    parent_layer: Option<&str>,
    depth: usize,
) -> String {
    let resolved = cad_kernel::effective_child_layer(
        ent_layer,
        parent_layer.unwrap_or(""),
        depth,
    );
    if resolved.is_empty() {
        "0".to_string()
    } else {
        resolved.to_string()
    }
}

/// Resolve an entity's effective layer: entities on layer `"0"` (or empty) inside a block
/// (`parent_layer.is_some()`) inherit `parent_layer` via `cad_kernel::effective_child_layer`.
#[inline]
pub fn resolve_effective_layer(ent_layer: &str, parent_layer: Option<&str>) -> String {
    resolve_effective_layer_at_depth(ent_layer, parent_layer, usize::from(parent_layer.is_some()))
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

use crate::transform::Mat4;
pub mod spatial;
mod array_page;
mod array_bounds;
pub use array_page::{instance_mode, QueryPage};
use spatial::Representation;
pub mod source;

impl SceneMat2D {
    fn projected(m: Mat4) -> Self {
        let [a, b, c, d, tx, ty] = m.to_affine2d();
        Self { a, b, c, d, tx, ty }
    }

    pub(crate) fn embedded(self) -> Mat4 {
        Mat4::from_affine2d([self.a, self.b, self.c, self.d, self.tx, self.ty])
    }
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
        ArcMetric::xy((self.a, self.c), (self.b, self.d)).circle.is_some()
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

/// Compute exact world baseline text angle (radians) under full 3D entity OCS `ent_normal`
/// (`cad_kernel::transform::ocs_to_wcs_2d`) and parent `SceneMat2D`.
pub fn effective_text_rotation_wcs_rad(
    mat: &SceneMat2D,
    ent_normal: acadrust::types::Vector3,
    local_rot: f64,
) -> f64 {
    let (ux, uy) =
        cad_kernel::transform::ocs_to_wcs_2d(ent_normal, local_rot.cos(), local_rot.sin(), 0.0);
    let wx = mat.a * ux + mat.b * uy;
    let wy = mat.c * ux + mat.d * uy;
    if wx.hypot(wy) < 1e-12 {
        0.0
    } else {
        wy.atan2(wx)
    }
}

/// Transitional Z-only wrapper delegating to [`effective_text_rotation_wcs_rad`].
pub fn effective_text_rotation_rad(mat: &SceneMat2D, ent_normal_z: f64, local_rot: f64) -> f64 {
    effective_text_rotation_wcs_rad(
        mat,
        acadrust::types::Vector3::new(0.0, 0.0, ent_normal_z),
        local_rot,
    )
}

/// Angular sampling for the scene, including the bulge interval iterator.
#[inline]
fn adaptive_arc_steps(sweep_abs: f64, _radius: f64) -> usize {
    const DTHETA: f64 = std::f64::consts::PI / 32.0;
    if !sweep_abs.is_finite() || sweep_abs <= 0.0 {
        return 4;
    }
    // Angle conversion and subtracting two endpoints near a full turn can put
    // identical arcs on opposite sides of ceil(). Stabilize only the count.
    let steps = sweep_abs / DTHETA;
    let nearest = steps.round();
    let roundoff = 8.0 * f64::EPSILON * (2.0 * PI / DTHETA);
    let count = if (steps - nearest).abs() <= roundoff { nearest } else { steps.ceil() };
    (count as usize).clamp(4, 128)
}

/// Exact geometric segment of a closed bulge polyline in scene coordinates so polygonal Boolean
/// overlays refine bulge arcs to the exact same `AREA_REL_ERROR` bound as native `CIRCLE`/`ELLIPSE`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PolyCurveSeg {
    Line([f64; 2], [f64; 2]),
    Arc(crate::transform::ProjectedArc),
    Shallow(crate::transform::ProjectedArc, [[f64; 2]; 2]),
}

fn build_poly_curve_segments(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    mat: &SceneMat2D,
) -> Option<Box<Vec<PolyCurveSeg>>> {
    let n = raw_pts.len();
    let seg_count = if closed { n } else { n.saturating_sub(1) };
    if seg_count == 0 || !raw_pts.iter().take(seg_count).any(|&(_, b)| b != 0.) {
        return None;
    }
    let mut segs = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        if b0 == 0. {
            let w0 = mat.apply(x0, y0);
            let w1 = mat.apply(x1, y1);
            if !closed || (w1.0 - w0.0).hypot(w1.1 - w0.1) > 1e-12 {
                segs.push(PolyCurveSeg::Line([w0.0, w0.1], [w1.0, w1.1]));
            }
            continue;
        }
        let Some((cx, cy, r, start, sweep)) = bulge_parameters((x0, y0), (x1, y1), b0, mat) else {
            if !closed {
                // Even a duplicate vertex occupies one tessellation slot.
                let a = mat.apply(x0, y0);
                let b = mat.apply(x1, y1);
                segs.push(PolyCurveSeg::Line([a.0, a.1], [b.0, b.1]));
            }
            continue;
        };
        let center = mat.apply(cx, cy);
        let u = (mat.a * r, mat.c * r);
        let v = (mat.b * r, mat.d * r);
        let arc = crate::transform::ProjectedArc { center, u, v, start, sweep };
        segs.push(if shallow::use_chord(sweep) {
            PolyCurveSeg::Shallow(arc, [mat.apply(x0, y0).into(), mat.apply(x1, y1).into()])
        } else {
            PolyCurveSeg::Arc(arc)
        });
    }
    if segs.is_empty() {
        None
    } else {
        Some(Box::new(segs))
    }
}

fn bulge_parameters(p0: (f64, f64), p1: (f64, f64), bulge: f64, mat: &SceneMat2D) -> Option<(f64, f64, f64, f64, f64)> {
    let arc = crate::curves::placed_bulge_arc(p0.into(), p1.into(), bulge, [mat.a, mat.b, mat.c, mat.d])?;
    Some((arc.center.x, arc.center.y, arc.radii.x, arc.start_angle, arc.sweep_angle))
}

fn append_bulge_arc_world(
    pts: &mut Vec<[f64; 2]>, p0: (f64, f64), p1: (f64, f64),
    arc: Option<(f64, f64, f64, f64, f64)>,
) {
    let Some((cx, cy, r, start, theta)) = arc else {
        pts.push([p1.0, p1.1]);
        return;
    };
    let steps = adaptive_arc_steps(theta.abs(), r);
    if shallow::use_chord(theta) {
        let local = crate::transform::ProjectedArc {
            center: (cx, cy), u: (r, 0.), v: (0., r), start, sweep: theta,
        };
        let chord = shallow::ChordArc::new(local, [p0.into(), p1.into()]);
        pts.extend((1..steps).map(|i| chord.sample(i as f64 / steps as f64)));
        pts.push(p1.into());
        return;
    }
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
    if chord == 0.0 {
        return (0.0, 0.0);
    }
    let ab = bulge.abs();
    if ab == 0. {
        return (chord, 0.0);
    }
    if ab < 1e-3 {
        let b2 = bulge * bulge;
        let b4 = b2 * b2;
        let arc_len = chord * (1.0 + (2.0 / 3.0) * b2 - (2.0 / 15.0) * b4);
        let seg_area = (chord * chord / 3.0) * bulge * (1.0 + 0.2 * b2 - (1.0 / 35.0) * b4);
        return (arc_len, seg_area);
    }
    let Some(arc) = crate::curves::bulge_arc(p0.into(), p1.into(), bulge) else {
        return (chord, 0.0);
    };
    let theta = arc.sweep_angle;
    let r = arc.radii.x;
    let arc_len = r * theta.abs();
    let seg_area = shallow::segment_area(r * r, theta);
    (arc_len, seg_area)
}

fn poly_length_and_area(pts: &[((f64, f64), f64)], closed: bool) -> (f64, f64) {
    let n = pts.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let segs = if closed { n } else { n - 1 };
    let mut total_len = 0.0;
    let mut bulge_area = 0.0;
    for i in 0..segs {
        let (p0, bulge) = pts[i];
        let (p1, _) = pts[(i + 1) % n];
        let (sl, sa) = bulge_segment_length_and_area(p0, p1, bulge);
        total_len += sl;
        if closed {
            bulge_area += sa;
        }
    }
    let area = if closed {
        (signed_walk_area(pts.iter().map(|&(p, _)| p.into())) + bulge_area).abs()
    } else {
        0.0
    };
    (total_len, area)
}

mod arc_metric;
mod contour_identity;
pub(crate) mod shallow;
use arc_metric::ArcMetric;

/// Exact analytic bbox of a 2D polyline (including circular bulge arc extrema) under `mat`.
fn exact_bulge_poly_bbox_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> Option<[f64; 4]> {
    let n = raw_pts.len();
    if n == 0 {
        return None;
    }
    let ocs_mir = Mat4::from_ocs_arbitrary_axis(normal).is_mirrored_2d();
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
        let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, 0.0);
        let (wx, wy) = mat.apply(ox, oy);
        include_pt(wx, wy);
    }
    let segs = if closed && n >= 2 { n } else { n.saturating_sub(1) };
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let eff_b = effective_bulge(b0, ocs_mir);
        if eff_b == 0. {
            continue;
        }
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = cad_kernel::transform::ocs_to_wcs_2d(normal, x0, y0, 0.0);
        let p1 = cad_kernel::transform::ocs_to_wcs_2d(normal, x1, y1, 0.0);
        let Some(arc) = crate::curves::bulge_arc(p0.into(), p1.into(), eff_b) else {
            continue;
        };
        let r = arc.radii.x;
        let cw = mat.apply(arc.center.x, arc.center.y);
        let u = (mat.a * r, mat.c * r);
        let v = (mat.b * r, mat.d * r);
        let projected = crate::transform::ProjectedArc {
            center: cw, u, v, start: arc.start_angle, sweep: arc.sweep_angle,
        };
        let ends = [mat.apply(p0.0, p0.1).into(), mat.apply(p1.0, p1.1).into()];
        if let Some(ab) = shallow::bounds(projected, ends) {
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

/// Use each connected group's own coordinate origin before evaluating fill.
fn compute_hatch_area_by_style(
    loops: &[Vec<[f64; 2]>],
    style: acadrust::entities::HatchStyleType,
) -> f64 {
    let rings = loops.iter().filter(|l| l.len() >= 3)
        .map(|l| std::borrow::Cow::Borrowed(l.as_slice())).collect();
    overlay_components(rings, style).0
}

fn conic_geometry(arc: crate::transform::ProjectedArc, cache: &mut crate::curve_cache::CurveCache) -> Option<SceneEntity> {
    let (x0, y0, x1, y1) = arc.bbox()?;
    let bbox = [x0, y0, x1, y1];
    let radius = arc.u.0.hypot(arc.u.1).max(arc.v.0.hypot(arc.v.1));
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let closed = arc.full();
    let steps = adaptive_arc_steps(arc.sweep, radius);
    let pts = cache.samples(arc, steps, !closed);
    let (length, area, seg_curvatures) = cache.metrics(arc, steps, || {
        let metric = ArcMetric::xy(arc.u, arc.v);
        if closed {
            (metric.length(arc.start, TAU), PI * arc.det().abs(), Vec::new())
        } else {
            let dt = arc.sweep / steps as f64;
            let delta = shallow::segment_area(arc.det(), dt);
            let segs: Vec<_> = (0..steps).map(|i| {
                (delta, metric.length(arc.start + dt * i as f64, dt))
            }).collect();
            (segs.iter().map(|s| s.1).sum(), 0.0, segs)
        }
    });
    Some(SceneEntity {
        bbox, points: pts, length, area, closed, seg_curvatures,
        projected_arc: Some(Box::new(arc)), ..Default::default()
    })
}

pub(crate) fn length_in_rect(ent: &SceneEntity, nb: [f64; 4]) -> f64 {
    if ent.length == 0.0 {
        return 0.0;
    }
    if bbox_contained_in(ent.bbox, nb, 0.0) || ent.points.len() < 2 {
        return ent.length;
    }
    if let Some(arc) = &ent.projected_arc {
        return arc.intervals_in_rect(nb).into_iter()
            .map(|(start, sweep)| ArcMetric::xy(arc.u, arc.v).length(start, sweep))
            .sum();
    }
    let contour = [[nb[0], nb[1]], [nb[2], nb[1]], [nb[2], nb[3]], [nb[0], nb[3]]];
    if let Some(segs) = &ent.curve_segments {
        let mut total = 0.0_f64;
        for seg in segs.iter() {
            match seg {
                PolyCurveSeg::Shallow(arc, ends) => {
                    total += shallow::ChordArc::new(*arc, *ends).length_in_rect(nb);
                }
                PolyCurveSeg::Arc(arc) => {
                    for (start, sweep) in arc.intervals_in_rect(nb) {
                        total += ArcMetric::xy(arc.u, arc.v).length(start, sweep);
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


fn tessellate_poly_world_with_curvatures(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64, Vec<(f64, f64)>) {
    let n = raw_pts.len();
    if n < 2 {
        let pts = raw_pts
            .iter()
            .map(|&((x, y), _)| {
                let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, 0.0);
                let (wx, wy) = mat.apply(ox, oy);
                [wx, wy]
            })
            .collect();
        return (pts, 0.0, 0.0, Vec::new());
    }
    let ocs_mir = Mat4::from_ocs_arbitrary_axis(normal).is_mirrored_2d();
    let segs = if closed { n } else { n - 1 };
    let want_curv = !closed && raw_pts.iter().take(segs).any(|&(_, b)| b != 0.);
    let mut seg_curvatures: Vec<(f64, f64)> = if want_curv {
        Vec::with_capacity(n + 8)
    } else {
        Vec::new()
    };
    let mut ocs_pts = Vec::with_capacity(n + 8);
    let p_first = cad_kernel::transform::ocs_to_wcs_2d(normal, raw_pts[0].0 .0, raw_pts[0].0 .1, 0.0);
    ocs_pts.push([p_first.0, p_first.1]);
    let det_mat = mat.det();
    let metric = ArcMetric::xy((mat.a, mat.c), (mat.b, mat.d));
    let conformal = metric.circle.is_some();
    let mut affine_length = 0.;
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = cad_kernel::transform::ocs_to_wcs_2d(normal, x0, y0, 0.0);
        let p1 = cad_kernel::transform::ocs_to_wcs_2d(normal, x1, y1, 0.0);
        let eff_b = effective_bulge(b0, ocs_mir);
        let before = ocs_pts.len();
        let arc = if eff_b != 0. {
            bulge_parameters(p0, p1, eff_b, mat)
        } else {
            None
        };
        append_bulge_arc_world(&mut ocs_pts, p0, p1, arc);
        let added = ocs_pts.len() - before;
        if let Some((_, _, r, start, sweep)) = arc {
            if want_curv {
                let dt = sweep / added as f64;
                let delta = shallow::segment_area(r * r * det_mat, dt);
                for j in 0..added {
                    let len = r * metric.length(start + j as f64 * dt, dt);
                    seg_curvatures.push((delta, len));
                    affine_length += len;
                }
            } else if !conformal {
                affine_length += r * metric.length(start, sweep);
            }
        } else {
            if !conformal {
                let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
                affine_length += (mat.a * dx + mat.b * dy).hypot(mat.c * dx + mat.d * dy);
            }
            if want_curv {
                seg_curvatures.resize(seg_curvatures.len() + added, (0., 0.));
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
    for p in &mut ocs_pts {
        let (wx, wy) = mat.apply(p[0], p[1]);
        *p = [wx, wy];
    }

    let (len, area) = if let Some(s_lin) = metric.circle {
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
        let a = if closed { poly_length_and_area(raw_pts, true).1 * det_mat.abs() } else { 0.0 };
        (affine_length, a)
    };
    (ocs_pts, len, area, seg_curvatures)
}

fn tessellate_poly_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64) {
    let (pts, len, area, _) = tessellate_poly_world_with_curvatures(raw_pts, closed, normal, mat);
    (pts, len, area)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_unavailable_reason: Option<String>,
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
        units_unavailable_reason: None,
    }
}

pub fn resolve_drawing_units(doc: &CadDocument) -> DrawingUnits {
    drawing_units_from_code(doc.header.insertion_units)
}

/// Space-aware unit authority (`v5 §2`):
/// - ModelSpace: `$INSUNITS` (`units_source = "insunits"`).
/// - PaperSpace: only a layout supplies paper units. $MEASUREMENT selects
///   drawing conventions and cannot establish a physical paper scale.
pub fn resolve_space_units(doc: &CadDocument, raw_layout: &str) -> DrawingUnits {
    if raw_layout.eq_ignore_ascii_case("Model") {
        return resolve_drawing_units(doc);
    }
    let Some(paper) = crate::cad_protocol::layout_paper_units(doc, raw_layout) else {
        let mut units = drawing_units_from_code(0);
        units.name = "Unknown".to_owned();
        units.units_source = "missing_plot_settings".to_owned();
        units.units_unavailable_reason = Some("missing_plot_settings".to_owned());
        return units;
    };
    let mut units = drawing_units_from_code(match paper {
        0 => 1,
        1 => 4,
        _ => 0,
    });
    if paper == 2 {
        units.name = "Pixels".to_owned();
        units.units_source = "plot_settings".to_owned();
        units.units_unavailable_reason = Some("plot_paper_units_pixels".to_owned());
    } else if !matches!(paper, 0 | 1) {
        units.name = format!("Unknown({paper})");
        units.units_source = "invalid_plot_paper_units".to_owned();
        units.units_unavailable_reason = Some(format!("invalid_plot_paper_units({paper})"));
    } else {
        units.units_source = "plot_settings".to_owned();
    }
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
        decoded.replace("<>", &meas_str)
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

/// The enclosing token supplies the document, layout and insertion path.
#[derive(Debug, Clone, Serialize)]
pub struct TextContributor {
    pub handle_hex: String,
    pub etype: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_id: Option<String>,
}

/// Additional measurement data stays out of ordinary point pages.
#[derive(Debug, Clone)]
struct HatchMetric {
    indices: Box<[usize]>,
    sampled: f64,
    method: &'static str,
    fallback: Option<&'static str>,
    xy: [f64; 6],
}

fn measure_hatch(
    h: &acadrust::entities::Hatch, plane: &Mat4,
) -> (Vec<[f64; 2]>, Box<HatchPaths>, f64) {
    use kurbo::Shape;
    use std::cell::Cell;
    let mut indices = Vec::new();
    // Reserve finer angular resolution for small segments after chord subtraction.
    let full_steps = 2 * overlay_steps(1.);
    let refined_steps = |angle: f64, n: usize| {
        ((angle / TAU * full_steps as f64).ceil() as usize).max(n)
    };
    let extra = Cell::new(0usize);
    let rings = crate::project_hatch_loops(&h.paths, plane, usize::MAX, |angle, n| {
        extra.set(extra.get().saturating_add(refined_steps(angle, n) - n));
        n
    }, |i| indices.push(i));
    let sampled = compute_hatch_area_by_style(&rings, h.style);
    let (points, mut paths) = pack_hatch(rings, h.style);
    let xy = plane.to_affine2d();
    let [a, b, c, d, _, _] = xy;
    // Kurbo's Arc::area covers a full ellipse, irrespective of sweep.
    let whole = match h.paths.as_slice() {
        [path] if path.edges.len() == 1 && indices.len() == 1 =>
            crate::hatch_arc(&path.edges[0]).filter(|arc| arc.sweep_angle.abs() == TAU),
        _ => None,
    };
    let (area, method, fallback) = if let Some(arc) = whole {
        (arc.area() * (a * d - b * c).abs(), "kurbo_full_conic", None)
    } else if extra.get() == 0 {
        (sampled, "i_overlay_i64", None)
    } else if points.len().saturating_add(extra.get()) > MAX_OVERLAY_CONIC_POINTS {
        (sampled, "i_overlay_i64", Some("conic_point_budget"))
    } else {
        let mut refined_ids = Vec::with_capacity(indices.len());
        let refined = crate::project_hatch_loops(&h.paths, plane, usize::MAX,
            refined_steps, |i| refined_ids.push(i));
        if refined_ids != indices {
            (sampled, "i_overlay_i64", Some("ring_mapping_changed"))
        } else {
            let owned = refined.into_iter().filter(|r| r.len() >= 3)
                .map(std::borrow::Cow::Owned).collect();
            (overlay_components(owned, h.style).0, "i_overlay_i64_refined_conics", None)
        }
    };
    let (area, method, fallback) = if area.is_finite() && area >= 0. {
        (area, method, fallback)
    } else {
        (sampled, "i_overlay_i64", Some("invalid_refinement"))
    };
    paths.metric = Some(HatchMetric {
        indices: indices.into_boxed_slice(), sampled, method, fallback, xy,
    });
    (points, paths, area)
}

/// Exclusive ends of projected rings in the shared point buffer.
#[derive(Debug, Clone, Serialize)]
pub struct HatchPaths {
    pub ends: Box<[usize]>,
    #[serde(serialize_with = "serialize_hatch_style")]
    pub style: acadrust::entities::HatchStyleType,
    #[serde(skip)]
    metric: Option<HatchMetric>,
}

fn serialize_hatch_style<S: serde::Serializer>(
    style: &acadrust::entities::HatchStyleType,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use acadrust::entities::HatchStyleType::*;
    serializer.serialize_str(match style {
        Normal => "Normal",
        Outer => "Outer",
        Ignore => "Ignore",
    })
}

fn pack_hatch(
    rings: Vec<Vec<[f64; 2]>>,
    style: acadrust::entities::HatchStyleType,
) -> (Vec<[f64; 2]>, Box<HatchPaths>) {
    let mut count = 0;
    let ends: Box<[_]> = rings.iter().map(|ring| {
        count += ring.len();
        count
    }).collect();
    let mut iter = rings.into_iter();
    let mut points = iter.next().unwrap_or_default();
    points.reserve_exact(count - points.len());
    for ring in iter {
        points.extend(ring);
    }
    (points, Box::new(HatchPaths { ends, style, metric: None }))
}

#[derive(Debug, Clone, Default)]
pub struct SceneEntity {
    /// Which scene adapter produced the row when native geometry is unavailable.
    pub representation: Representation,
    /// Snapshot-local document identity. Host = 0, resolved XREFs = 1..N.
    pub source_document_id: usize,
    pub handle: u64,
    pub handle_hex: String,
    pub etype: String,
    pub layer: String,
    pub aci: u16,
    pub rgb: Option<[u8; 3]>,
    pub space: String,
    pub block_path: Arc<[String]>,
    /// Chain of INSERT instance handles from outermost to innermost (with `[row,col]` for MINSERT
    /// grids) so repeated insertions of the same block are uniquely identifiable.
    pub insert_handle_path: Arc<[String]>,
    /// Sub-entity discriminator when one CAD entity emits multiple logical items (e.g.
    /// `ACAD_TABLE_CELL` -> `"r{row}c{col}"`, `ACAD_PROXY_TEXT` -> `"t{idx}"`).
    pub sub_id: Option<String>,
    pub contributors: Option<Box<Vec<TextContributor>>>,
    pub bbox: [f64; 4],
    pub text: Option<String>,
    pub points: Vec<[f64; 2]>,
    pub hatch_paths: Option<Box<HatchPaths>>,
    pub length: f64,
    pub area: f64,
    pub closed: bool,
    pub height: f64,
    pub rotation_deg: f64,
    /// True when this entity lies strictly behind a higher-draw-order `WIPEOUT` mask (`V6-16`).
    pub occluded_by_wipeout: bool,
    /// True when this entity originates from a non-plottable layer in its owning document / host
    /// `XREF|LAYER` override (preserving nonplot exclusions across attached XREFs).
    pub(crate) nonplot_in_source: bool,
    /// Optional per-segment `(signed_delta_area, exact_arc_length)` metadata for open curved entities
    /// (`ARC`, open bulge `LWPOLYLINE`) so stitched planar cycles preserve exact Green's Theorem
    /// area and analytic arc perimeter (`V6-09b`).
    pub seg_curvatures: Vec<(f64, f64)>,
    /// Source geometry in scene coordinates. Kept only for conics, not serialized.
    pub projected_arc: Option<Box<crate::transform::ProjectedArc>>,
    /// One map per contiguous spline part, indexed by the original sampled chord.
    pub spline_map: Option<Box<crate::curves::SplineMap>>,
    /// Exact line/arc segments for closed bulge polylines so Boolean unions refine bulge arcs
    /// to the same `AREA_REL_ERROR` bound as native `CIRCLE`/`ELLIPSE`. Not serialized.
    pub curve_segments: Option<Box<Vec<PolyCurveSeg>>>,
    /// Full model-space placement shared by all parts of this source instance.
    pub spatial: Option<spatial::SpatialSource>,
}

impl SceneEntity {
    fn hatch_rings(&self) -> impl Iterator<Item = &[[f64; 2]]> {
        self.hatch_paths.iter().flat_map(|p| p.ends.iter()).scan(0, |start, &end| {
            let ring = self.points.get(*start..end)?;
            *start = end;
            Some(ring)
        })
    }

    fn filled_rings(&self, paths: &HatchPaths) -> Vec<Vec<[f64; 2]>> {
        hatch_fill_paths(self.hatch_rings().filter(|r| r.len() >= 3)
            .map(std::borrow::Cow::Borrowed).collect(), paths.style)
    }

    // A clamped spline can return to its start without a DXF closure flag.
    // Keep the reader flag and length unchanged. Only area consumers use this view.
    fn closed_for_area(&self) -> bool {
        if self.closed {
            return true;
        }
        if self.etype != "SPLINE" || self.sub_id.is_some() || self.points.len() < 4
            || self.points.first() != self.points.last()
        {
            return false;
        }
        let Some(map) = self.spline_map.as_deref() else { return false };
        let Some(spatial::Geometry::Spline { data }) =
            self.spatial.as_ref().map(|s| s.geometry.as_ref()) else { return false };
        let Some([part]) = data.placed_parts.as_deref() else { return false };
        let def = &data.definition;
        let Ok(d) = usize::try_from(def.degree) else { return false };
        let n = def.controls.len();
        // trace_knots has already validated monotonicity, multiplicities and weights.
        if map.basis != crate::curves::SplineBasis::Knots || map.part_index != 0
            || def.closed || def.periodic || d == 0 || d >= n || def.knots.len() != n + d + 1
            || def.knots[0] != def.knots[d] || def.knots[n] != def.knots[n + d]
            || def.controls[0] != def.controls[n - 1] || part.is_empty()
            || part[0][..3] != part[part.len() - 1][..3]
            || !part.iter().all(|p| p[2] == part[0][2])
        {
            return false;
        }
        use geo::{algorithm::sweep::Intersections, line_intersection::LineIntersection};
        let lines = self.points.windows(2).map(|w| geo::Line::new(w[0], w[1]));
        if lines.clone().any(|l| l.start == l.end) {
            return false;
        }
        // A simple closed chain has one endpoint intersection per chord.
        // A crossing, retraced segment or extra contact stays in the open network.
        let mut contacts = 0;
        for (a, b, hit) in Intersections::from_iter(lines) {
            if !matches!(hit, LineIntersection::SinglePoint { is_proper: false, .. })
                || (a.end != b.start && b.end != a.start)
            {
                return false;
            }
            contacts += 1;
        }
        contacts == self.points.len() - 1
    }
}

/// Page entries borrow their original scene row, including paths and native curves.
#[derive(Debug, Clone, Copy)]
pub struct QueryEntity<'a> {
    pub entity: &'a SceneEntity,
    include_points: bool,
    viewport_ref: Option<(usize, u128)>,
}

impl Serialize for SceneEntity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        QueryEntity { entity: self, include_points: true, viewport_ref: None }.serialize(serializer)
    }
}

impl Serialize for QueryEntity<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename = "SceneEntity")]
        struct Fields<'a> {
            source_document_id: usize,
            handle: u64,
            handle_hex: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            source_ref: Option<String>,
            etype: &'a str,
            layer: &'a str,
            aci: u16,
            #[serde(skip_serializing_if = "Option::is_none")]
            rgb: Option<[u8; 3]>,
            space: &'a str,
            block_path: &'a [String],
            #[serde(default, skip_serializing_if = "<[String]>::is_empty")]
            insert_handle_path: &'a [String],
            #[serde(default, skip_serializing_if = "Option::is_none")]
            sub_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            contributors: Option<&'a [TextContributor]>,
            bbox: [f64; 4],
            text: Option<&'a str>,
            points: &'a [[f64; 2]],
            #[serde(skip_serializing_if = "Option::is_none")]
            hatch_paths: Option<&'a HatchPaths>,
            #[serde(flatten, skip_serializing_if = "Option::is_none")]
            polyline_width: Option<spatial::PolylineWidthSummary>,
            length: f64,
            area: f64,
            closed: bool,
            #[serde(default)]
            height: f64,
            rotation_deg: f64,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            occluded_by_wipeout: bool,
        }
        let Self { entity: e, include_points, viewport_ref } = *self;
        Fields {
            source_document_id: e.source_document_id,
            handle: e.handle,
            handle_hex: &e.handle_hex,
            source_ref: viewport_ref.map(|(row, hash)| source::viewport_key(e.handle, row, hash)),
            etype: &e.etype,
            layer: &e.layer,
            aci: if e.aci == 0 { 7 } else { e.aci },
            rgb: e.rgb,
            space: &e.space,
            block_path: &e.block_path,
            insert_handle_path: &e.insert_handle_path,
            sub_id: e.sub_id.as_deref(),
            contributors: e.contributors.as_ref().map(|v| v.as_slice()),
            bbox: e.bbox,
            text: e.text.as_deref(),
            points: if include_points { &e.points } else { &[] },
            hatch_paths: if include_points { e.hatch_paths.as_deref() } else { None },
            polyline_width: e.spatial.as_ref().and_then(spatial::SpatialSource::polyline_width_summary),
            length: e.length,
            area: e.area,
            closed: e.closed,
            height: e.height,
            rotation_deg: e.rotation_deg,
            occluded_by_wipeout: e.occluded_by_wipeout,
        }.serialize(serializer)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockInstanceRow {
    /// Document owning the INSERT, and the external target if resolved.
    pub source_document_id: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub referenced_document_id: Option<usize>,
    /// Complete placement path, including this INSERT and its array cell.
    pub insert_handle_path: Arc<[String]>,
    #[serde(flatten)]
    definition: Arc<InsertFields>,
    pub x: f64,
    pub y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_deg: f64,
    pub minsert_row: u16,
    pub minsert_col: u16,
    pub bbox: [f64; 4],
    pub attribs: Arc<BTreeMap<String, String>>,
}

/// Immutable within one expansion, including its inherited layer and space.
/// Never key this by block name: the same definition can have many owners.
#[derive(Debug, Serialize)]
pub struct InsertFields {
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
}

impl std::ops::Deref for BlockInstanceRow {
    type Target = InsertFields;
    fn deref(&self) -> &Self::Target {
        &self.definition
    }
}

/// Directed fractions within a source sample. A refined spline edge is sampled
/// in parameter space, so interpolating the original XY chord can miss its ends.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EdgeSource {
    pub chord: [usize; 2],
    pub interval: [f64; 2],
}

impl EdgeSource {
    fn whole(row: usize, chord: usize) -> Self {
        Self { chord: [row, chord], interval: [0., 1.] }
    }

    fn portion(self, t0: f64, t1: f64) -> Self {
        let [a, b] = self.interval;
        let at = |t| if t == 1.0 { b } else { a + (b - a) * t };
        Self { interval: [at(t0), at(t1)], ..self }
    }

    fn oriented(mut self, reverse: bool) -> Self {
        if reverse {
            self.interval.swap(0, 1);
        }
        self
    }

    /// Parameters on this contributor's original projected arc. A lifted
    /// endpoint is not proof of an intersection on the underlying conic.
    pub fn arc_parameters(&self, chord: &crate::transform::ProjectedArc) -> Option<[f64; 2]> {
        let at = |t| chord_angle_offset(chord.sweep, t).map(|q| chord.start + q);
        Some([at(self.interval[0])?, at(self.interval[1])?])
    }

    pub fn spline_parameters(&self, scene: &NormalizedScene) -> Option<crate::curves::SplineInterval> {
        let [row, ordinal] = self.chord;
        let entity = scene.entities.get(row)?;
        let map = entity.spline_map.as_deref()?;
        if map.ends.len() + 1 != entity.points.len() { return None; }
        map.interval(ordinal, self.interval)
    }
}

/// Scene-local indices, valid only with the same NormalizedScene snapshot.
/// A stitched edge may have several contributors after coincident-edge merging.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LoopOrigins {
    #[serde(skip)]
    spline_partition: Option<usize>,
    #[serde(skip)]
    support: Option<Box<crate::transform::ProjectedArc>>,
    #[serde(skip)]
    basis: loop_measure::Basis,
    #[cfg(test)]
    #[serde(skip)]
    area_inputs: Vec<(usize, usize)>,
    pub contours: Vec<usize>,
    /// (edge starting vertex, source oriented along the face walk).
    pub edges: Vec<(usize, EdgeSource)>,
    /// Contributors of deduplicated contours, without claiming vertex alignment.
    pub duplicates: Vec<usize>,
    #[serde(skip)]
    cluster: Option<Box<ClusterEvidence>>,
    #[serde(skip)]
    touching_hole: Option<Box<TouchingHole>>,
}

/// A dual-graph decision before nesting and boolean overlay, not a final deduction.
#[derive(Debug, Clone)]
struct TouchingHole {
    depth: usize,
    sample: Option<EdgeSource>,
    from_duplicate: bool,
}

/// Count face edges once even when several coincident contributors moved.
/// Keep just one affected source chord, never an arbitrary coincident source.
#[derive(Debug, Clone, Default)]
struct ClusterEvidence {
    movement: loop_measure::ChordMovement,
    moved_edges: usize,
    duplicate_moved_edges: usize,
    sample: Option<[usize; 2]>,
}

impl LoopOrigins {
    fn merge_duplicate_evidence(&mut self, other: &mut Self) {
        if self.touching_hole.is_none() {
            self.touching_hole = other.touching_hole.take();
            if let Some(hole) = &mut self.touching_hole {
                hole.from_duplicate = true;
            }
        }
        if let Some(extra) = &other.cluster {
            let kept = self.cluster.get_or_insert_with(Default::default);
            kept.duplicate_moved_edges += extra.moved_edges + extra.duplicate_moved_edges;
            kept.sample = kept.sample.or(extra.sample);
        }
    }

    fn source_ref(scene: &NormalizedScene, row: usize) -> Option<String> {
        let e = scene.entities.get(row).filter(|e| e.handle != 0)?;
        if let Some((index, hash)) = source::viewport_ref(scene, row) {
            return Some(source::viewport_key(e.handle, index, hash));
        }
        scene.doc_id()
            .filter(|_| !scene.space_scales.contains_key(&e.space))
            .map(|version| source::key(version, scene, e))
    }

    fn chord_sample(scene: &NormalizedScene, [row, chord]: [usize; 2]) -> Option<serde_json::Value> {
        let e = scene.entities.get(row).filter(|e| e.handle != 0)?;
        let mut sample = source::identity(e);
        sample["chord"] = chord.into();
        if let Some(key) = Self::source_ref(scene, row) {
            sample["source_ref"] = key.into();
        }
        Some(sample)
    }

    fn hole_detail(&self, scene: &NormalizedScene) -> Option<Box<serde_json::Value>> {
        let hole = self.touching_hole.as_ref()?;
        let sample = hole.sample.and_then(|edge| {
            let mut sample = Self::chord_sample(scene, edge.chord)?;
            sample["chord_interval"] = serde_json::json!(edge.interval);
            if let Some(range) = edge.spline_parameters(scene) {
                sample["spline_interval"] = serde_json::json!(range);
            }
            Some(sample)
        });
        Some(Box::new(serde_json::json!({
            "dual_depth": hole.depth, "from_duplicate": hole.from_duplicate, "sample": sample,
        })))
    }

    fn cluster_detail(&self, scene: &NormalizedScene) -> Option<Box<serde_json::Value>> {
        let evidence = self.cluster.as_ref()?;
        let sample = evidence.sample.and_then(|chord| Self::chord_sample(scene, chord));
        Some(Box::new(serde_json::json!({
            "moved_edges": evidence.moved_edges,
            "duplicate_moved_edges": evidence.duplicate_moved_edges,
            "sample": sample,
        })))
    }
}

pub(crate) fn loop_evidence_counts(rows: &[ClosedLoopRow]) -> (usize, usize) {
    rows.iter().fold((0, 0), |(clustered, holes), row| {
        (clustered + usize::from(row.origins.cluster.is_some()),
         holes + usize::from(row.origins.touching_hole.is_some()))
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedLoopRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measurement: Option<Box<loop_measure::LoopMeasurement>>,
    #[serde(skip)]
    pub origins: Arc<LoopOrigins>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_cluster: Option<Box<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate: Option<Box<serde_json::Value>>,
    pub id: usize,
    pub layer: String,
    pub layer_kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_layers: Vec<String>,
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
pub struct QueryResult<Row = SceneEntity> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<String>,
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
    pub entities: Vec<Row>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockInstancesResult<Row = BlockInstanceRow> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<String>,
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
    pub instances: Vec<Row>,
}

/// Native PaperSpace geometry metrics (sheet border, title block, paper annotations — NEVER mixed with viewports).
#[derive(Debug, Clone, Serialize)]
pub struct PaperNativeMeasure {
    #[serde(skip)]
    pub(crate) net_before_rounding: Option<f64>,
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
    pub(crate) paper_layer_lengths: HashMap<String, f64>,
    #[serde(skip)]
    pub(crate) paper_clip_handles: HashSet<u64>,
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

/// Values use the top-level net area's squared drawing units, after any scale.
/// Local sampling bounds exclude changes in topology and cannot bound the total.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NetAreaError {
    before_output_rounding: Option<f64>,
    absolute_output_rounding: Option<f64>,
    bound_unavailable_reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    same_depth_union: Option<OverlayError>,
}

impl NetAreaError {
    pub(crate) fn new(raw: Option<f64>, reported: Option<f64>, certainty: AreaCertainty) -> Self {
        let pair = raw.zip(reported).filter(|(a, b)| a.is_finite() && b.is_finite());
        let reason = match (pair, certainty) {
            (None, _) => "net_area_unavailable",
            (_, AreaCertainty::Exact) => "placement_and_arithmetic_error_not_verified",
            (_, AreaCertainty::Approximate) => "approximation_and_topology_error_not_verified",
            _ => "incomplete_geometry",
        };
        Self {
            before_output_rounding: pair.map(|(a, _)| a),
            absolute_output_rounding: pair.map(|(a, b)| (a - b).abs()),
            bound_unavailable_reason: reason,
            same_depth_union: None,
        }
    }

    pub(crate) fn with_union(mut self, stats: OverlayError, scale: f64) -> Self {
        if self.before_output_rounding.is_some() && stats.union_calls > 0 {
            let mut scaled = OverlayError::default();
            scaled.merge(stats, scale);
            self.same_depth_union = Some(scaled);
        }
        self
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
    pub net_area_error: NetAreaError,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meters_per_scaled_unit: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale_zones: Vec<crate::ScaleZoneRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2_declared: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<crate::CalibratedScale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure_scale: Option<f64>,
    #[serde(default)]
    pub scale_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub loops: Vec<ClosedLoopRow>,
    pub clustered_loop_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate_count: Option<std::num::NonZeroUsize>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_work_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_work_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct CachedAllLoops {
    pub(crate) overlay_error: OverlayError,
    pub(crate) clip_area: Option<Result<source::ClipArea, &'static str>>,
    #[cfg(test)]
    traces: Vec<area_trace::Space>,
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
    pub by_layer_certainty: HashMap<String, AreaCertainty>,
    pub loops_incomplete: bool,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub partial_reasons: Vec<String>,
    pub loop_work_used: Option<u64>,
    pub loop_work_limit: Option<u64>,
    pub loop_elapsed_ms: Option<u64>,
    pub excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    pub gap_tol_applied: Option<f64>,
    pub gap_snapped_count: usize,
}

impl CachedAllLoops {
    fn retained_bytes(&self) -> usize {
        let loops = self;
        storage(&loops.rows)
            + strings(&loops.degraded_reasons)
            + storage(&loops.excluded_nonplot_layers)
            + loops
                .rows
                .iter()
                .map(|r| {
                    storage(&r.vertices)
                        + std::mem::size_of::<LoopOrigins>() + 2 * std::mem::size_of::<usize>()
                        + storage(&r.origins.edges)
                        + storage(&r.origins.contours)
                        + storage(&r.origins.duplicates)
                        + r.origins.support.as_deref().map_or(0, std::mem::size_of_val)
                        + r.origins.cluster.as_ref().map_or(0, |_| std::mem::size_of::<ClusterEvidence>())
                        + r.origins.touching_hole.as_ref().map_or(0, |_| std::mem::size_of::<TouchingHole>())
                        + strings(&r.contained_texts)
                        + strings(&r.source_layers)
                        + r.layer_kind.capacity()
                        + r.layer.capacity()
                        + r.source.capacity()
                })
                .sum::<usize>()
            + loops.by_layer_net_area.capacity() * 64
            + loops.by_layer_certainty.capacity() * 64
            + loops.by_layer_net_area.keys().chain(loops.by_layer_certainty.keys())
                .map(String::capacity).sum::<usize>()
            + loops.excluded_nonplot_layers.iter().map(|r| r.layer.capacity()).sum::<usize>()
    }

    fn unavailable(reason: String) -> Self {
        Self {
            #[cfg(test)]
            traces: vec![],
            overlay_error: OverlayError::default(),
            rows: Vec::new(),
            clip_area: None,
            total_net_area_m2: None,
            overlay_shapes_count: 0,
            open_segments_processed: 0,
            stitched_open_cycles: 0,
            by_layer_net_area: HashMap::new(),
            by_layer_certainty: HashMap::new(),
            total_net_area: None,
            total_gross_area: None,
            total_net_area_lower_bound: None,
            total_gross_area_lower_bound: Some(0.0),
            area_certainty: AreaCertainty::Unavailable,
            hatch_area: 0.0,
            loops_incomplete: true,
            degraded: true,
            degraded_reasons: vec![reason],
            partial_reasons: Vec::new(),
            loop_work_used: None,
            loop_work_limit: None,
            loop_elapsed_ms: None,
            excluded_nonplot_layers: Vec::new(),
            gap_tol_applied: None,
            gap_snapped_count: 0,
        }
    }
}

struct LeasedAllLoops {
    loops: CachedAllLoops,
    _lease: crate::memory_budget::Lease,
}

struct LeasedCanonical {
    view: cad_kernel::CanonicalScene,
    _lease: crate::memory_budget::Lease,
}

// Ranges cover the projected rows only, excluding the paper frame.
struct ViewportRows {
    rows: std::ops::Range<usize>,
    handle: u64,
    scale: f64,
}

#[derive(serde::Serialize)]
struct XrefIssue {
    source_document_id: usize,
    block_name: String,
    reason: &'static str,
    // Count INSERT visits like missing_xrefs_count, not MINSERT cells.
    count: usize,
    first_insert_handle_path: Vec<String>,
}

pub struct NormalizedScene {
    pub path: String,
    // Bound to the loaded drawing and its tracked XREFs before publishing the scene.
    doc_id: Option<Box<str>>,
    doc_reasons: Vec<String>,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub units: DrawingUnits,
    pub layers: LayerTable,
    pub missing_shx_fonts: Vec<String>,
    pub entities: Vec<SceneEntity>,
    pub block_instances: Vec<BlockInstanceRow>,
    // Only placed model clips. Descendants reuse their ancestors via INSERT path prefixes.
    model_clips: BTreeMap<Arc<[String]>, ActiveClip>,
    pub entity_rtree: cad_kernel::canonical_scene::EntityIndex,
    pub block_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub text_rtree: RTree<GeomWithData<[f64; 2], usize>>,
    /// Linear scale factor `paper_units / model_units` for each `space` (default `1.0`).
    /// For a 1:100 PaperSpace viewport, `space_scales["Layout1:VP2"] = 0.01`, so real-world
    /// length is `paper_len / scale` and real-world area is `paper_area / (scale * scale)`.
    pub space_scales: HashMap<String, f64>,
    viewport_rows: Vec<ViewportRows>,
    pub truncated: bool,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    pub missing_xrefs_count: usize,
    pub missing_xref_blocks: Vec<String>,
    xref_issues: Vec<XrefIssue>,
    pub occluded_entities_count: usize,
    pub calibrated_scale: Option<crate::CalibratedScale>,
    spline_errors: Vec<String>,
    // Wire projections contribute length but never enter the planar loop solver.
    projection_errors: Vec<String>,
    /// World-space dimension protocol samples for dimensional-homogeneity `m_per_cad` resolution.
    pub dim_samples: Vec<crate::DimScaleSample>,
    query_enrich: Option<Arc<crate::v7_bridge::CachedQueryEnrich>>,
    cached_all_loops: OnceLock<LeasedAllLoops>,
    cached_layer_loops: OnceLock<LeasedAllLoops>,
    cached_canonical: OnceLock<LeasedCanonical>,
    unavailable_canonical: OnceLock<Box<cad_kernel::CanonicalScene>>,
    loops_init_lock: Mutex<()>,
    canonical_init_lock: Mutex<()>,
    _mem_lease: crate::memory_budget::Lease,
}

impl NormalizedScene {
    pub(crate) fn quantity_degradations(&self) -> Vec<String> {
        let mut reasons = collect_scene_input_degradations(self);
        reasons.extend_from_slice(&self.projection_errors);
        self.append_doc_reasons(&mut reasons);
        reasons
    }

    pub(crate) fn append_doc_reasons(&self, reasons: &mut Vec<String>) {
        for reason in &self.doc_reasons {
            if !reasons.contains(reason) {
                reasons.push(reason.clone());
            }
        }
    }

    pub(crate) fn query_enrich(&self) -> Option<&Arc<crate::v7_bridge::CachedQueryEnrich>> {
        self.query_enrich.as_ref()
    }

    /// Document identity of the snapshot this scene was built from.
    pub(crate) fn doc_id(&self) -> Option<&str> {
        self.doc_id.as_deref()
    }

    /// Project this [`NormalizedScene`] into the domain-agnostic [`cad_kernel::CanonicalScene`]
    /// contract (compact `style_id`/`clip_id`/`flags` + bulk-loaded R*-Tree + unified diagnostics).
    pub fn to_canonical_scene(&self) -> cad_kernel::CanonicalScene {
        let mut style_idx: HashMap<String, u32> = HashMap::new();
        let mut exact_layers: HashMap<&str, u32> = HashMap::new();
        let mut styles: Vec<cad_kernel::CanonicalVisualStyle> = Vec::new();
        let mut entities: Vec<cad_kernel::CanonicalEntity> =
            Vec::with_capacity(self.entities.len());
        for ent in &self.entities {
            let style_id = *exact_layers.entry(&ent.layer).or_insert_with(|| {
                let key = ent.layer.to_ascii_lowercase();
                let layer = self.layers.states.get(&key);
                *style_idx.entry(key).or_insert_with(|| {
                    let id = styles.len() as u32;
                    styles.push(cad_kernel::CanonicalVisualStyle {
                        layer_name: ent.layer.clone(),
                        aci: Some(layer.map(|ls| ls.aci).unwrap_or(7).clamp(0, 255) as u8),
                        rgb: layer.and_then(|ls| ls.true_color)
                            .map(|(r, g, b)| [r, g, b]).unwrap_or([255, 255, 255]),
                        lineweight_mm: None,
                        linetype_name: "Continuous".to_string(),
                        world_lt_scale: 1.0,
                    });
                    id
                })
            });
            let mut flags: u16 = 0;
            if !self.layers.is_entity_plottable(ent) {
                flags |= cad_kernel::canonical_scene::FLAG_NONPLOT;
            }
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
                insert_handle_path: ent.insert_handle_path.clone(),
                style_id,
                clip_id: 0,
                flags,
            });
        }
        cad_kernel::CanonicalScene::from_indexed_entities(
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
                degraded_reasons: self.spline_errors.iter().chain(&self.projection_errors).cloned().collect(),
            },
            Some(&self.entity_rtree),
        )
    }

    fn estimate_canonical_pre_bytes(&self) -> usize {
        self.entities
            .len()
            .saturating_mul(std::mem::size_of::<cad_kernel::CanonicalEntity>() + 128)
            .saturating_add(self.layers.states.len().saturating_mul(96))
    }

    fn estimate_loops_pre_bytes(&self) -> usize {
        estimate_loop_workspace(self.entities.iter(), false)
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
            + if Arc::ptr_eq(&view.entity_rtree, &self.entity_rtree) { 0 } else { view.entity_rtree.size() * 96 }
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
                })
                .sum::<usize>();
        if self
            .cached_canonical
            .set(LeasedCanonical {
                view,
                _lease: lease,
            })
            .is_ok()
        {
            self.charge_lazy_view(bytes);
        }
        Ok(&self.cached_canonical.get().unwrap().view)
    }

    /// Borrow the lazily materialized [`cad_kernel::CanonicalScene`] view (cached via `OnceLock`).
    /// Never bypasses memory budget with a full unbudgeted build: when budget admission fails,
    /// returns an honest empty degraded canonical view recording the budget reason.
    pub fn canonical_scene(&self) -> &cad_kernel::CanonicalScene {
        match self.try_canonical_scene() {
            Ok(v) => v,
            Err(reason) => {
                // A temporary admission failure must not publish an empty
                // scene to future fallible callers.
                self.unavailable_canonical
                    .get_or_init(|| {
                        let mut reasons = self.spline_errors.clone();
                        reasons.extend_from_slice(&self.projection_errors);
                        reasons.push(reason);
                        Box::new(cad_kernel::CanonicalScene::from_entities(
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
                            ))
                    })
                    .as_ref()
            }
        }
    }
    /// Return dimension protocol samples inside `bbox` (or all scene samples when `bbox` is `None`
    /// or no local dimensions fall inside `bbox`).
    pub fn dim_samples_for_bbox(&self, bbox: Option<[f64; 4]>) -> Vec<crate::DimScaleSample> {
        self.dim_samples_view(bbox).into_owned()
    }

    pub(crate) fn dim_samples_view(
        &self,
        bbox: Option<[f64; 4]>,
    ) -> std::borrow::Cow<'_, [crate::DimScaleSample]> {
        use std::borrow::Cow;
        let samples = self.dim_samples.as_slice();
        let Some(nb) = bbox.map(normalize_bbox) else {
            return Cow::Borrowed(samples);
        };
        let matches = |s: &crate::DimScaleSample| boxes_intersect(s.bbox, nb);
        let Some(start) = samples.iter().position(matches) else {
            // Preserve the global calibration fallback for an empty selection.
            return Cow::Borrowed(samples);
        };
        let tail = &samples[start..];
        let n = tail.iter().position(|s| !matches(s)).unwrap_or(tail.len());
        let rest = &tail[n..];
        let Some(next) = rest.iter().position(matches) else {
            return Cow::Borrowed(&tail[..n]);
        };
        Cow::Owned(tail[..n].iter().chain(rest[next..].iter().filter(|s| matches(s))).cloned().collect())
    }

    /// Local scale metric field `\hat{\lambda}(\Omega)` summary for `bbox`.
    pub fn calibrated_scale_for_bbox(
        &self,
        bbox: Option<[f64; 4]>,
    ) -> Option<crate::CalibratedScale> {
        let samples = self.dim_samples_view(bbox);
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

    /// A complete layer pass also produces the whole-layout geometry. A
    /// whole-only pass cannot satisfy a subsequent layer request.
    pub fn try_closed_loops_all(&self) -> Result<&CachedAllLoops, String> {
        crate::cache_version::check_cancelled()?;
        let lookup = || self.cached_all_loops.get().or_else(|| self.cached_layer_loops.get());
        if let Some(entry) = lookup() {
            crate::cad_trace!("area.cache", "hit" => true, "layers" => false);
            return Ok(&entry.loops);
        }
        let _guard = crate::cache_version::wait_for_key(&self.loops_init_lock)?;
        if let Some(entry) = lookup() {
            return Ok(&entry.loops);
        }
        let loops = self.solve_layout(false)?;
        let bytes = loops.retained_bytes();
        let lease = crate::memory_budget::reserve_shared("cached closed loops", bytes)?;
        if self.cached_all_loops.set(LeasedAllLoops { loops, _lease: lease }).is_ok() {
            self.charge_lazy_view(bytes);
        }
        Ok(&self.cached_all_loops.get().unwrap().loops)
    }

    fn solve_layout(&self, layers: bool) -> Result<CachedAllLoops, String> {
        crate::cad_trace!("area.cache", "hit" => false, "layers" => layers);
        let plan = stitch::LinePlan::prepare(self, layers);
        let bytes = match &plan {
            Some(p) => estimate_loop_workspace(p.rows.iter().map(|&i| &self.entities[i]), layers)
                .saturating_add(p.retained_bytes()),
            None => estimate_loop_workspace(self.entities.iter(), layers),
        };
        let _workspace = crate::memory_budget::reserve("scene closed loops", bytes)?;
        let work = LoopWork::Reserved { layers, plan };
        let loops = compute_closed_loops_with_all_opts_budgeted(
            self, &[], None, None, false, false, work,
        );
        crate::cache_version::check_cancelled()?;
        Ok(loops)
    }

    fn layer_loops(&self) -> Result<std::borrow::Cow<'_, CachedAllLoops>, String> {
        use std::borrow::Cow;
        crate::cache_version::check_cancelled()?;
        if let Some(entry) = self.cached_layer_loops.get() {
            crate::cad_trace!("area.cache", "hit" => true, "layers" => true);
            return Ok(Cow::Borrowed(&entry.loops));
        }
        let _guard = crate::cache_version::wait_for_key(&self.loops_init_lock)?;
        if let Some(entry) = self.cached_layer_loops.get() {
            return Ok(Cow::Borrowed(&entry.loops));
        }
        let loops = self.solve_layout(true)?;
        // A layer-only failure must never suppress a valid whole-layout answer.
        if loops.degraded || loops.loops_incomplete || loops.total_net_area.is_none() {
            return Ok(Cow::Owned(loops));
        }
        let bytes = loops.retained_bytes();
        let Some(lease) = crate::memory_budget::try_shared(bytes) else {
            return Ok(Cow::Owned(loops));
        };
        if self.cached_layer_loops.set(LeasedAllLoops { loops, _lease: lease }).is_ok() {
            self.charge_lazy_view(bytes);
        }
        Ok(Cow::Borrowed(&self.cached_layer_loops.get().unwrap().loops))
    }

    /// Compatibility accessor. A transient failure must never initialize the scene cache.
    pub fn closed_loops_all(&self) -> &CachedAllLoops {
        static UNAVAILABLE: OnceLock<CachedAllLoops> = OnceLock::new();
        self.try_closed_loops_all().unwrap_or_else(|_| {
            UNAVAILABLE.get_or_init(|| CachedAllLoops::unavailable("loop_view_unavailable".into()))
        })
    }

    // The initializer runs only once. Do not touch other OnceLocks or drop a scene under the LRU lock.
    fn charge_lazy_view(&self, bytes: usize) {
        if let Some(cache) = SCENE_CACHE.get() {
            let budget = scene_cache_budget_bytes();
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
    let mut spatial_bytes = spatial::SpatialBytes::default();
    // Rows, instance summaries and clip keys share paths. Count each allocation
    // once, even when nested INSERTs separate two uses of the same parent.
    let mut paths = rustc_hash::FxHashSet::default();
    let mut path_bytes = |path: &Arc<[String]>| {
        if path.is_empty() || !paths.insert(path.as_ptr()) { return 0; }
        2 * std::mem::size_of::<usize>() + std::mem::size_of_val(path.as_ref())
            + path.iter().map(String::capacity).sum::<usize>()
    };
    let mut attributes = rustc_hash::FxHashSet::default();
    let clip_bytes = scene.model_clips.iter().map(|(path, clip)| {
        std::mem::size_of::<(Arc<[String]>, ActiveClip)>()
            + path_bytes(path) + storage(&clip.ring.0)
            + std::mem::size_of::<geo::LineString<f64>>() + 2 * std::mem::size_of::<usize>()
    }).sum::<usize>();
    let mut bytes = clip_bytes + std::mem::size_of::<NormalizedScene>()
        + scene.path.capacity() + scene.active_layout.capacity()
        + scene.doc_id().map_or(0, str::len)
        + strings(&scene.doc_reasons) + strings(&scene.missing_xref_blocks)
        + storage(&scene.xref_issues) + scene.xref_issues.iter()
            .map(|i| i.block_name.capacity() + strings(&i.first_insert_handle_path)).sum::<usize>()
        + storage(&scene.entities) + storage(&scene.block_instances) + storage(&scene.viewport_rows)
        + storage(&scene.dim_samples) + strings(&scene.spline_errors) + strings(&scene.projection_errors)
        + strings(&scene.missing_shx_fonts)
        + (scene.entity_rtree.size() + scene.block_rtree.size()) * 96
        + scene.text_rtree.size() * 64
        + scene.layers.states.capacity() * 64 + scene.layers.canonical_names.capacity() * 64;
    for e in &scene.entities {
        bytes += storage(&e.points) + storage(&e.seg_curvatures)
            + e.hatch_paths.as_deref().map_or(0, |paths|
                std::mem::size_of_val(paths) + std::mem::size_of_val(paths.ends.as_ref())
                + paths.metric.as_ref().map_or(0, |m| std::mem::size_of_val(m.indices.as_ref())))
            + path_bytes(&e.block_path) + path_bytes(&e.insert_handle_path)
            + e.handle_hex.capacity() + e.etype.capacity() + e.layer.capacity() + e.space.capacity()
            + e.text.as_ref().map_or(0, String::capacity) + e.sub_id.as_ref().map_or(0, String::capacity)
            + e.contributors.as_deref().map_or(0, |parts| {
                std::mem::size_of_val(parts) + storage(parts)
                    + parts.iter().map(|p| p.handle_hex.capacity() + p.etype.capacity()
                        + p.sub_id.as_ref().map_or(0, String::capacity)).sum::<usize>()
            })
            + e.projected_arc.as_deref().map_or(0, std::mem::size_of_val)
            + e.spatial.as_ref().map_or(0, |s| s.bytes(&mut spatial_bytes))
            + e.spline_map.as_deref().map_or(0, |m| std::mem::size_of_val(m) + m.heap_bytes())
            + e.curve_segments.as_deref().map_or(0, |v| {
                std::mem::size_of::<Vec<PolyCurveSeg>>()
                    + v.capacity() * std::mem::size_of::<PolyCurveSeg>()
            });
    }
    let mut insert_fields = rustc_hash::FxHashSet::default();
    for b in &scene.block_instances {
        if Arc::strong_count(&b.definition) == 1 || insert_fields.insert(Arc::as_ptr(&b.definition)) {
            bytes += std::mem::size_of::<InsertFields>() + 2 * std::mem::size_of::<usize>()
                + b.handle_hex.capacity() + b.block_name.capacity() + b.raw_block_name.capacity()
                + b.canonical_block.as_ref().map_or(0, String::capacity)
                + b.layer.capacity() + b.space.capacity();
        }
        bytes += path_bytes(&b.insert_handle_path)
            + if attributes.insert(Arc::as_ptr(&b.attribs)) {
                2 * std::mem::size_of::<usize>() + std::mem::size_of_val(b.attribs.as_ref())
                    + b.attribs.iter().map(|(k,v)| k.capacity() + v.capacity() + 80).sum::<usize>()
            } else { 0 };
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

type SceneLruCache = crate::cache_version::BudgetCache<CachedSceneSlot>;

impl crate::cache_version::CacheEntry for CachedSceneSlot {
    fn conflicts(&self, other: &Self) -> bool {
        self.key == other.key
    }

    fn estimated_bytes(&self) -> usize {
        self.est_bytes
    }
}

impl SceneLruCache {
    fn charge(&mut self, scene: &NormalizedScene, bytes: usize, budget: usize) -> Option<CachedSceneSlot> {
        let index = self.entries.iter().position(|s| std::ptr::eq(s.scene.as_ref(), scene))?;
        let slot = &mut self.entries[index];
        slot.est_bytes = slot.est_bytes.saturating_add(bytes);
        if self.total_bytes() > budget {
            return Some(self.entries.remove(index));
        }
        None
    }

    fn get_matching(&mut self, key: &SceneKey, version: FileVersion) -> Option<Arc<NormalizedScene>> {
        let slot = self.promote(|s| &s.key == key && s.version.same_content(version))?;
        slot.version = version;
        Some(Arc::clone(&slot.scene))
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
        .map(|m| lock_scene_cache(m).clear())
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
    load_scene_snapshot(path_str, layout, auto_rotate, None)
}

// XREF search starts in the directory used to open the drawing. Resolve that
// directory once, without following a symlink at the drawing's own filename.
pub(crate) fn scene_host_path(path: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        // Path::file_name strips trailing separators and "/." even on files.
        if !path.as_os_str().as_encoded_bytes().ends_with(name.as_encoded_bytes()) {
            return path.to_owned();
        }
        let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        if let Ok(root) = std::fs::canonicalize(dir) {
            if root.to_str().is_some() {
                return root.join(name);
            }
        }
    }
    path.to_owned()
}

pub(crate) fn load_scene_snapshot(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
) -> Result<Arc<NormalizedScene>, String> {
    load_snapshot(path_str, layout, auto_rotate, snapshot, None)
}

struct QueryWindow {
    instances: bool,
    bounds: Option<[f64; 4]>,
    page: Option<array_page::Request>,
    total: std::cell::Cell<Option<usize>>,
    pruned: std::cell::Cell<bool>,
}

fn load_snapshot(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
    window: Option<&QueryWindow>,
) -> Result<Arc<NormalizedScene>, String> {
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
    };
    let budget = scene_cache_budget_bytes();
    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    let generation = lock_scene_cache(cache).generation;
    let key_lock = SCENE_INFLIGHT_LOCKS.acquire(&format!("{key:?}"));
    let _guard = crate::cache_version::wait_for_key(&key_lock)?;
    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        if let Some(w) = window {
            w.total.set(None);
            w.pruned.set(false);
        }
        let allow_xref_cache = xref_scene_cache_enabled();
        let previous = lock_scene_cache(cache).entries.iter()
            .find(|s| s.key == key).map(|s| (s.version, Arc::clone(&s.dependencies)));
        let mut known = None;
        if let Some((old, deps)) = previous {
            let version = FileVersion::read(path, Some(old))?;
            if snapshot.is_some_and(|(_, expected)| !expected.same_content(version)) {
                return Err("InputChanged: drawing changed after layout selection".into());
            }
            if budget != 0 && (allow_xref_cache || deps.is_empty())
                && old.same_content(version) && deps.is_current(&key.policy)
                && (deps.is_empty() || version.unchanged(path))
            {
                // Only this key's builder can insert. A concurrent clear/eviction
                // removes the slot, in which case we fall through to a fresh load.
                let hit = lock_scene_cache(cache).get_matching(&key, version);
                if let Some(hit) = hit {
                    // A request answers with one identity: compare against the one it
                    // already recorded, or derive it once from the cached dependencies.
                    if let Some((doc_id, _)) = crate::doc_loader::request_identity(path_str) {
                        if hit.doc_id() != Some(doc_id.as_str()) {
                            return Err("InputChanged: drawing changed during request".into());
                        }
                    } else {
                        crate::doc_loader::derive_request_identity(path_str, version, &deps, &key.policy, path)?;
                    }
                    return Ok(hit);
                }
            }
            known = Some(version);
        }
        let (cached, version) = if let Some((doc, version)) = snapshot {
            if !version.unchanged(path) {
                return Err("InputChanged: drawing changed after layout selection".into());
            }
            (Arc::clone(doc), version)
        } else {
            let (doc, _, version) = crate::doc_loader::load_versioned_doc(path_str, known)?;
            (doc, version)
        };
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let mut failures = crate::fidelity_ext::XrefFailures::default();
        let xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc, path, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, &key.policy,
            Some(&mut deps), Some(&mut failures),
        );
        let mut scene = build_scene_with_diagnostics(
            &cached.doc, Some(path), &key.layout, auto_rotate, &default_shx_dirs(), &xrefs,
            Some(&failures), window.filter(|_| known.is_none()),
        )?;
        drop(failures);
        drop(xrefs);
        // A large drawing may have bypassed the document cache. Capture the
        // diagnostics from this snapshot before releasing its only owner.
        let blocked = scene.xref_issues.iter().filter(|i| matches!(
            i.reason, "sandbox_traversal" | "sandbox_absolute" | "disabled"
        )).count();
        crate::append_scene_doc_degraded_reasons(
            &mut scene.doc_reasons, &cached.probe, blocked,
            scene.active_layout.eq_ignore_ascii_case("Model"),
        );
        scene.query_enrich = Some(Arc::new(crate::v7_bridge::CachedQueryEnrich::from_doc(&cached.doc)));
        drop(cached);
        crate::cache_version::check_cancelled()?;
        // The scene comes from the in-memory document whose host version was re-checked
        // after parsing, so hashing the host again cannot change which content the scene
        // and its doc_id describe. Later host edits are caught by the hit-path checks.
        if !deps.is_current(&key.policy) {
            continue;
        }
        scene.path = key.path.clone();
        let (doc_id, legacy) = deps.identity(version, &key.policy, path);
        scene.doc_id = Some(doc_id.as_str().into());
        let est_bytes = estimate_scene_bytes(&scene).saturating_add(deps.estimated_bytes());
        scene._mem_lease = crate::memory_budget::reserve_shared("cached scene", est_bytes)?;
        let cacheable = !deps.incomplete && (allow_xref_cache || deps.is_empty())
            && !window.is_some_and(|w| w.pruned.get());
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
        crate::doc_loader::record_request_identity(path_str, &doc_id, legacy.as_deref())?;
        return Ok(scene);
    }
    Err("InputChanged: file changed repeatedly during scene construction".to_owned())
}

/// Load (or hit [`SCENE_CACHE`]) with `auto_rotate = true`.
pub fn load_or_build_scene(path_str: &str, layout: &str) -> Result<Arc<NormalizedScene>, String> {
    load_or_build_scene_with_rotate(path_str, layout, true)
}

/// Non-building lookup of the cached query-enrichment payload from [`SCENE_CACHE`].
/// Used by paginated `cad_query` and CLI `query` responses to avoid falling back to
/// `load_cad_doc_cached` (which would re-parse large drawings excluded from the document cache).
pub fn peek_cached_query_enrich(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Option<Arc<crate::v7_bridge::CachedQueryEnrich>> {
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
    };
    let cache = SCENE_CACHE.get()?;
    let lru = lock_scene_cache(cache);
    lru.entries
        .iter()
        .find(|s| s.key == key)
        .and_then(|s| s.scene.query_enrich().cloned())
}

/// Non-building lookup matching any cached scene slot for `path_str` (used by CLI query
/// finalization when layout/rotation was resolved upstream).
pub fn peek_cached_query_enrich_for_file(
    path_str: &str,
) -> Option<Arc<crate::v7_bridge::CachedQueryEnrich>> {
    let host = scene_host_path(Path::new(path_str));
    let target = host.to_string_lossy();
    let cache = SCENE_CACHE.get()?;
    let lru = lock_scene_cache(cache);
    lru.entries
        .iter()
        .find(|s| s.key.path == target)
        .and_then(|s| s.scene.query_enrich().cloned())
}

/// Compute the document identity `(doc_id, legacy_v1)` for `path` covering the host drawing,
/// all recursively resolved XREF file contents, unresolved/missing XREF entries, and the
/// active XREF sandbox policy. Reuses validated [`SCENE_CACHE`] dependency metadata on the
/// hot path so cursor pagination detects edits to either the host file or any attached XREF
/// without duplicating dependency resolution logic. Inside a request the identity already
/// recorded for the caller's path string wins.
pub(crate) fn drawing_identity(path: &Path) -> Result<(String, Option<String>), String> {
    // The request-scoped document loader matches the caller's original path.
    let requested = path.to_string_lossy();
    let host = scene_host_path(path);
    let path = host.as_path();
    let policy = crate::fidelity_ext::current_xref_sandbox_policy(path);
    let path_str = path.to_string_lossy();

    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    let cached_hint = {
        let lru = lock_scene_cache(cache);
        lru.entries
            .iter()
            .rev()
            .find(|s| s.key.policy == policy && s.key.path == path_str.as_ref())
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
    };

    let mut known = None;
    if let Some((old, deps)) = cached_hint {
        let version = FileVersion::read(path, Some(old))?;
        if old.same_content(version)
            && deps.is_current(&policy)
            && (deps.is_empty() || version.unchanged(path))
        {
            return crate::doc_loader::derive_request_identity(&requested, version, &deps, &policy, path);
        }
        known = Some(version);
    }

    crate::cad_trace::count_identity(crate::cad_trace::IdentityCounter::IdentityColdPaths, 1);
    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        let (cached, _, version) = crate::doc_loader::load_versioned_doc(&requested, known)?;
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let _xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc,
            path,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            &policy,
            Some(&mut deps),
            None,
        );
        drop(_xrefs);
        drop(cached);
        crate::cache_version::check_cancelled()?;
        if deps.is_current(&policy) && version.unchanged(path) {
            return crate::doc_loader::derive_request_identity(&requested, version, &deps, &policy, path);
        }
        known = Some(FileVersion::read(path, Some(version))?);
    }
    Err("InputChanged: drawing or attached XREFs changed repeatedly while computing snapshot version".to_owned())
}

/// The `doc_id` alone, as reported under `snapshot_version`.
pub(crate) fn drawing_snapshot_version(path: &Path) -> Result<String, String> {
    drawing_identity(path).map(|(id, _)| id)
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
    SceneMat2D::projected(viewport_placement(vp))
}

/// Compose DCS once, before projecting block-local geometry to paper.
pub(crate) fn viewport_placement(vp: &Viewport) -> Mat4 {
    let scale = if vp.view_height.abs() > 1e-9 {
        vp.height / vp.view_height
    } else {
        1.0
    };
    let camera = crate::rich_ir::explode_bridge::OrthoCamera3D::from_viewport(vp);
    let [ux, uy, uz] = camera.right;
    let [vx, vy, vz] = camera.up;
    let dcs = Mat4([
        ux, uy, uz, 0.,
        vx, vy, vz, 0.,
        0., 0., 1., 0.,
        0., 0., 0., 1.,
    ]);
    let target = vp.view_target;
    Mat4::translation(vp.center.x - scale * vp.view_center.x, vp.center.y - scale * vp.view_center.y, 0.)
        .mul(&Mat4::scale(scale, scale, 1.))
        .mul(&Mat4::rotation_z(-vp.twist_angle))
        .mul(&dcs)
        .mul(&Mat4::translation(-target.x, -target.y, -target.z))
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

/// Single canonical PaperSpace non-rectangular `VPCLIP` polygon extractor (delegating to
/// `rich_ir::raster_vpclip::extract_viewport_clip_polygon` so `render`, `pdf`, `inspect`,
/// `query`, `measure`, `loops`, `audit`, and `diff` share 100% identical clipping).
#[inline]
pub(crate) fn extract_vp_clip_polygon_paper(doc: &CadDocument, vp: &Viewport) -> Option<Vec<[f64; 2]>> {
    crate::rich_ir::raster_vpclip::extract_viewport_clip_polygon(doc, vp)
}

fn bbox_passes_vp_clip(bb: [f64; 4], vp_box: [f64; 4], clip: Option<&ActiveClip>) -> bool {
    boxes_intersect(bb, vp_box) && clip.is_none_or(|c| c.passes_box(bb))
}

#[derive(Clone)]
pub(crate) struct ActiveClip {
    ring: Arc<geo::LineString<f64>>,
    inverted: bool,
}

impl ActiveClip {
    pub(crate) fn new(poly: Vec<[f64; 2]>, inverted: bool) -> Self {
        Self::from_slice(&poly, inverted)
    }

    fn from_slice(poly: &[[f64; 2]], inverted: bool) -> Self {
        let mut ring: geo::LineString = poly.iter().copied().collect();
        ring.close();
        Self { ring: Arc::new(ring), inverted }
    }

    pub(crate) fn passes(&self, x: f64, y: f64) -> bool {
        use geo::coordinate_position::{coord_pos_relative_to_ring, CoordPos};
        let inside = self.ring.0.len() >= 4
            && coord_pos_relative_to_ring(geo::Coord { x, y }, &self.ring) != CoordPos::Outside;
        inside != self.inverted
    }

    fn boundary_meets_box(&self, bbox: [f64; 4]) -> bool {
        use geo::Intersects;
        let rect = geo::Rect::new([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
        self.ring.lines().any(|line| rect.intersects(&line))
    }

    pub(crate) fn passes_box(&self, bbox: [f64; 4]) -> bool {
        self.boundary_meets_box(bbox) || self.passes(bbox[0], bbox[1])
    }

    fn contains_box(&self, bbox: [f64; 4]) -> bool {
        // A box disjoint from the ring has a constant inside/outside classification.
        !self.boundary_meets_box(bbox) && self.passes(bbox[0], bbox[1])
    }

    /// Filter `bbox` against this clip (returning `None` if disjoint / completely excluded by an
    /// inverted clip) and clamp to the clip's finite AABB when non-inverted.
    pub(crate) fn clamp_box(&self, bbox: (f64, f64, f64, f64)) -> Option<(f64, f64, f64, f64)> {
        let arr = [bbox.0, bbox.1, bbox.2, bbox.3];
        if !arr.iter().all(|v| v.is_finite()) || bbox.0 > bbox.2 || bbox.1 > bbox.3 || !self.passes_box(arr) {
            return None;
        }
        if self.inverted {
            return Some(bbox);
        }
        let mut cx0 = f64::INFINITY;
        let mut cy0 = f64::INFINITY;
        let mut cx1 = f64::NEG_INFINITY;
        let mut cy1 = f64::NEG_INFINITY;
        for c in &self.ring.0 {
            if c.x.is_finite() && c.y.is_finite() {
                cx0 = cx0.min(c.x);
                cy0 = cy0.min(c.y);
                cx1 = cx1.max(c.x);
                cy1 = cy1.max(c.y);
            }
        }
        let ix0 = bbox.0.max(cx0);
        let iy0 = bbox.1.max(cy0);
        let ix1 = bbox.2.min(cx1);
        let iy1 = bbox.3.min(cy1);
        (ix0 <= ix1 && iy0 <= iy1 && ix0.is_finite() && iy0.is_finite() && ix1.is_finite() && iy1.is_finite())
            .then_some((ix0, iy0, ix1, iy1))
    }

    /// Exact 2D segment clipping across a chain of `ActiveClip`s (handling polygonal, rotated,
    /// and inverted `XCLIP`s) returning the tight AABB of surviving sub-segments.
    pub(crate) fn clip_segments_bbox(
        clips: &[Self],
        p0: (f64, f64),
        p1: (f64, f64),
    ) -> Option<(f64, f64, f64, f64)> {
        if !p0.0.is_finite() || !p0.1.is_finite() || !p1.0.is_finite() || !p1.1.is_finite() {
            return None;
        }
        if (p1.0 - p0.0).hypot(p1.1 - p0.1) <= 1e-12 {
            return clips.iter().all(|c| c.passes(p0.0, p0.1)).then_some((p0.0, p0.1, p0.0, p0.1));
        }
        let mut segs: Vec<Vec<[f64; 2]>> = vec![vec![[p0.0, p0.1], [p1.0, p1.1]]];
        for clip in clips {
            if clip.ring.0.len() < 4 {
                if !clip.inverted {
                    return None;
                }
                continue;
            }
            let raw_ring: Vec<[f64; 2]> = clip.ring.0[..clip.ring.0.len() - 1]
                .iter()
                .map(|c| [c.x, c.y])
                .collect();
            let ccw = ccw_ring(&raw_ring);
            let masks = [ccw.as_ref()];
            let rule = ClipRule {
                invert: clip.inverted,
                boundary_included: true,
            };
            let mut next_segs = Vec::new();
            for chain in segs {
                let clipped = chain.clip_by_as::<i64>(&masks, FillRule::NonZero, rule);
                for sub in clipped {
                    if sub.len() >= 2 {
                        next_segs.push(sub);
                    }
                }
            }
            if next_segs.is_empty() {
                return None;
            }
            segs = next_segs;
        }
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut any = false;
        for chain in segs {
            for [x, y] in chain {
                if x.is_finite() && y.is_finite() {
                    xmin = xmin.min(x);
                    ymin = ymin.min(y);
                    xmax = xmax.max(x);
                    ymax = ymax.max(y);
                    any = true;
                }
            }
        }
        (any && xmin <= xmax && ymin <= ymax).then_some((xmin, ymin, xmax, ymax))
    }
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

struct PreparedSceneXref<'a> {
    xref: &'a crate::fidelity_ext::ResolvedXref,
    layers: LayerTable,
    xclip: XClipIndex,
    sort_index: crate::rich_ir::SortOrderIndex<'a>,
    order: Option<std::borrow::Cow<'a, [Handle]>>,
    style_fonts: HashMap<String, String>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    anno_active_scale_name: String,
    children: HashMap<String, PreparedSceneXref<'a>>,
}

impl<'a> std::ops::Deref for PreparedSceneXref<'a> {
    type Target = crate::fidelity_ext::ResolvedXref;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.xref
    }
}

impl<'a> PreparedSceneXref<'a> {
    fn build_map(
        parent_layer_states: &HashMap<String, crate::LayerState>,
        resolved: &'a [crate::fidelity_ext::ResolvedXref],
    ) -> HashMap<String, Self> {
        let mut out = HashMap::with_capacity(resolved.len());
        for xr in resolved {
            let eff_states = crate::effective_xref_layer_states(parent_layer_states, xr);
            let sort_index = crate::rich_ir::SortOrderIndex::build(&xr.doc);
            let order = xr
                .doc
                .block_records
                .get("*Model_Space")
                .map(|ms| sort_index.handle_view(ms.handle, &ms.entity_handles));
            let children = Self::build_map(&eff_states, &xr.children);
            out.insert(
                xr.block_name.to_ascii_lowercase(),
                Self {
                    xref: xr,
                    layers: LayerTable::from_layer_states(&eff_states),
                    xclip: build_xclip_index(&xr.doc),
                    sort_index,
                    order,
                    style_fonts: build_style_font_map(&xr.doc),
                    proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(&xr.doc),
                    anno_active_scale_name: cad_enablers::document_annotation_scale(&xr.doc).name,
                    children,
                },
            );
        }
        out
    }

    fn merge_canonical_layer_names(
        map: &HashMap<String, Self>,
        dst_canonical: &mut HashMap<String, String>,
    ) {
        for prep in map.values() {
            for (k, cname) in &prep.layers.canonical_names {
                dst_canonical.entry(k.clone()).or_insert_with(|| cname.clone());
            }
            Self::merge_canonical_layer_names(&prep.children, dst_canonical);
        }
    }
}

struct BuildCtx<'a> {
    window: Option<&'a QueryWindow>,
    page_cells: Option<array_page::Selection>,
    native_space: &'a str,
    doc: &'a CadDocument,
    placements: spatial::Placements,
    definitions: &'a mut spatial::Definitions,
    source_document_id: usize,
    document_ids: &'a BTreeMap<&'a Path, usize>,
    surfaces: &'a mut crate::rich_ir::explode_bridge::SurfaceCache,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    layers: &'a LayerTable,
    parent_nonplot: bool,
    parent_color: (u16, Option<[u8; 3]>),
    parent_layer_color: (u16, Option<[u8; 3]>),
    current_entity_color: (u16, Option<[u8; 3]>),
    xclip: &'a XClipIndex,
    model_clips: &'a mut BTreeMap<Arc<[String]>, ActiveClip>,
    sort_index: &'a crate::rich_ir::SortOrderIndex<'a>,
    style_fonts: &'a HashMap<String, String>,
    xrefs: &'a HashMap<String, PreparedSceneXref<'a>>,
    xref_failures: Option<&'a crate::fidelity_ext::XrefFailures>,
    xref_issues: &'a mut Vec<XrefIssue>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    /// Active `$CANNOSCALE` name for annotative entity visibility & per-scale placement overrides.
    anno_active_scale_name: String,
    entities: Vec<SceneEntity>,
    block_instances: Vec<BlockInstanceRow>,
    insert_handle_stack: Arc<[String]>,
    truncated: bool,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    invalid_entities_skipped: usize,
    missing_xrefs_count: usize,
    missing_xref_blocks: Vec<String>,
    spline_errors: std::collections::BTreeSet<&'static str>,
    projection_errors: BTreeMap<&'static str, usize>,
    dim_samples: Vec<crate::DimScaleSample>,
}

pub(crate) fn attdef_value(
    def: &acadrust::entities::AttributeDefinition,
    nested: bool,
) -> Result<&str, &'static str> {
    if def.flags.invisible {
        Err("attribute_hidden")
    } else if nested && !def.flags.constant {
        Err("attribute_definition")
    } else if nested || !def.default_value.trim().is_empty() {
        Ok(&def.default_value)
    } else {
        Ok(&def.tag)
    }
}

pub(crate) fn project_mask(world: &Mat4, vertices: &[acadrust::Vector3]) -> Vec<[f64; 2]> {
    vertices.iter().map(|p| {
        let (x, y) = world.apply_xyz_xy(p.x, p.y, p.z);
        [x, y]
    }).collect()
}

impl<'a> BuildCtx<'a> {
    fn skipped(&self, handle: u64, kind: &str, space: &str, reason: &str) {
        crate::cad_trace!("scene.skip", "document"=>self.source_document_id,
            "path"=>self.insert_handle_stack,"handle"=>format!("{handle:X}"),
            "type"=>kind,"space"=>space,"reason"=>reason);
    }

    fn passes_clips(&self, clips: &[ActiveClip], bbox: [f64; 4]) -> bool {
        clips.iter().all(|clip| clip.passes_box(bbox))
    }

    fn point_passes_clips(&self, clips: &[ActiveClip], wx: f64, wy: f64) -> bool {
        clips.iter().all(|clip| clip.passes(wx, wy))
    }

    fn push_entity(&mut self, mut ent: SceneEntity, clips: &[ActiveClip]) {
        if !ent.bbox.iter().all(|&v| crate::coord_is_valid(v))
            || !ent.length.is_finite()
            || ent.length > crate::MAX_SAFE_COORD * 4.0
            || !ent.area.is_finite()
        {
            self.invalid_entities_skipped += 1;
            self.skipped(ent.handle, &ent.etype, &ent.space, "invalid_geometry_or_metric");
            return;
        }
        if !clips.is_empty() {
            if ent.points.len() == 1 {
                if !self.point_passes_clips(clips, ent.points[0][0], ent.points[0][1]) {
                    self.skipped(ent.handle, &ent.etype, &ent.space, "xclip_point");
                    return;
                }
            } else if !self.passes_clips(clips, ent.bbox) {
                self.skipped(ent.handle, &ent.etype, &ent.space, "xclip_bounds");
                return;
            }
        }
        ent.source_document_id = self.source_document_id;
        ent.nonplot_in_source = self.parent_nonplot || !self.layers.is_plottable(&ent.layer);
        if ent.aci == 0 && ent.rgb.is_none() {
            ent.aci = self.current_entity_color.0;
            ent.rgb = self.current_entity_color.1;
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
        mat: Mat4,
        parent_layer: Option<&str>,
        space: &str,
        block_path: &Arc<[String]>,
        vp_frozen: Option<&HashSet<String>>,
        clips: &[ActiveClip],
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<[f64; 4]> {
        let c: &EntityCommon = e.common();
        let skip = |reason: &str| {
            self.skipped(c.handle.value(), dxftype_name(e), space, reason);
            None
        };
        if crate::mcp_stdio::request_cancelled() {
            return skip("cancelled");
        }
        if c.invisible {
            return skip("entity_hidden");
        }
        let eff_layer = resolve_effective_layer_at_depth(&c.layer, parent_layer, depth);
        let inherited_parent = depth > 0
            && (c.layer.is_empty() || c.layer == "0")
            && parent_layer.is_some_and(|p| !p.is_empty());
        if !inherited_parent {
            if let Some(reason) = self.layers.hidden_reason(&eff_layer, vp_frozen) {
                return skip(reason);
            }
        }

        // Annotative scale visibility & full 2D affine override via shared single helper.
        let mut eff_mat = mat;
        let Some(anno_mat) =
            evaluate_entity_annotative_mat2d(self.doc, e, self.anno_active_scale_name.as_str())
        else {
            return skip("annotation_scale");
        };
        if !anno_mat.is_identity() {
            eff_mat = eff_mat.mul(&anno_mat.embedded());
        }

        let prev_nonplot = self.parent_nonplot;
        self.parent_nonplot = if inherited_parent {
            prev_nonplot
        } else {
            !self.layers.is_plottable(&eff_layer)
        };
        let prev_parent_color = self.parent_color;
        let prev_parent_layer_color = self.parent_layer_color;
        let prev_entity_color = self.current_entity_color;
        let eff_layer_color = if inherited_parent {
            self.layers
                .get(&eff_layer)
                .map(|ls| (ls.aci.clamp(1, 255) as u16, ls.true_color.map(|(r, g, b)| [r, g, b])))
                .unwrap_or(prev_parent_layer_color)
        } else {
            self.layers
                .get(&eff_layer)
                .map(|ls| (ls.aci.clamp(1, 255) as u16, ls.true_color.map(|(r, g, b)| [r, g, b])))
                .unwrap_or((7, None))
        };
        let resolved_color = match c.color {
            acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
            acadrust::Color::ByBlock | acadrust::Color::Index(0) => prev_parent_color,
            acadrust::Color::ByLayer | acadrust::Color::None => eff_layer_color,
            acadrust::Color::Index(idx) => (u16::from(idx), None),
        };
        self.current_entity_color = resolved_color;

        if let Some(ins) = cad_kernel::as_insert(e) {
            self.parent_color = resolved_color;
            self.parent_layer_color = eff_layer_color;
            let res = self.visit_insert(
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
            self.parent_nonplot = prev_nonplot;
            self.parent_color = prev_parent_color;
            self.parent_layer_color = prev_parent_layer_color;
            self.current_entity_color = prev_entity_color;
            return res;
        }
        let handle = c.handle.value();
        let handle_hex = format!("{handle:X}");
        let etype = dxftype_name(e).to_string();
        let first = self.entities.len();
        let mut placed_parts = None;
        let bounds = self.visit_leaf_entity(e, eff_mat, eff_layer, space, block_path, clips, handle, handle_hex, etype, &mut placed_parts);
        self.parent_nonplot = prev_nonplot;
        self.current_entity_color = prev_entity_color;
        if bounds.is_none() && self.entities.len() == first && crate::cad_trace::is_enabled() {
            let reason = match e {
                EntityType::AttributeDefinition(a) =>
                    attdef_value(a, !block_path.is_empty()).err().unwrap_or("empty_text"),
                EntityType::AttributeEntity(a) if a.flags.invisible => "attribute_hidden",
                EntityType::Text(_) | EntityType::MText(_) | EntityType::AttributeEntity(_) => "empty_text_or_invalid_anchor",
                EntityType::Line(_) | EntityType::Point(_) => "nonfinite_projection",
                EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => "invalid_conic",
                EntityType::LwPolyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline(_)
                    | EntityType::Polyline3D(_) => "insufficient_polyline_geometry",
                EntityType::Hatch(_) => "no_hatch_boundary",
                EntityType::Wipeout(_) => "invalid_mask_boundary",
                EntityType::Spline(_) => "no_spline_projection",
                EntityType::Leader(_) | EntityType::MultiLeader(_) => "no_leader_geometry",
                EntityType::Solid3D(_) | EntityType::Region(_) | EntityType::Surface(_)
                    | EntityType::Body(_) | EntityType::MLine(_) => "no_projected_fragments",
                EntityType::Unknown(_) | EntityType::Extended(_) => "no_proxy_geometry",
                _ => "no_usable_bounds",
            };
            self.skipped(handle, dxftype_name(e), space, reason);
        }
        // A viewport matrix includes a paper projection, not a model placement.
        if space == self.native_space && self.entities.len() > first {
            if let Some(source) = spatial::SpatialSource::capture(
                e, eff_mat, &mut self.placements, self.definitions, depth > 0, placed_parts,
            ) {
                for row in &mut self.entities[first + 1..] {
                    row.spatial = Some(source.clone());
                }
                self.entities[first].spatial = Some(source);
            } else if !eff_mat.0.iter().all(|v| v.is_finite()) {
                for row in &mut self.entities[first..] {
                    row.representation = Representation::InvalidPlacement;
                }
            }
        }
        bounds
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn visit_leaf_entity(
        &mut self,
        e: &'a EntityType,
        world: Mat4,
        eff_layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        clips: &[ActiveClip],
        handle: u64,
        handle_hex: String,
        etype: String,
        placed_parts: &mut Option<crate::curves::SplineControls>,
    ) -> Option<[f64; 4]> {
        if cad_kernel::is_insert(e) {
            return None;
        }
        // Keep Z through the entire INSERT chain. Only planar consumers use the XY view.
        let mat = SceneMat2D::projected(world);
        let project = |p: acadrust::types::Vector3| world.apply_xyz_xy(p.x, p.y, p.z);
        match e {
            EntityType::Line(ln) => {
                let (x0, y0) = project(ln.start);
                let (x1, y1) = project(ln.end);
                if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                    return None;
                }
                let pts = vec![[x0, y0], [x1, y1]];
                let bbox = bbox_from_points(&pts)?;
                // Translation can erase a short edge from the placed endpoints.
                let delta = world.transform_vector(ln.end - ln.start);
                let len = delta.x.hypot(delta.y);
                let rot_deg = delta.y.atan2(delta.x).to_degrees();
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                let (wx, wy) = project(pt.location);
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
                        block_path: Arc::clone(block_path),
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
                return self.visit_planar_polyline(
                    lp.vertices.iter().map(|v| ((v.location.x, v.location.y), v.bulge)).collect(),
                    lp.is_closed, lp.normal, lp.elevation, world,
                    handle, handle_hex, etype, eff_layer, space, block_path, clips,
                );
            }
            EntityType::Polyline2D(p2) => {
                return self.visit_planar_polyline(
                    p2.vertices.iter().map(|v| ((v.location.x, v.location.y), v.bulge)).collect(),
                    p2.flags.is_closed(), p2.normal, p2.elevation, world,
                    handle, handle_hex, etype, eff_layer, space, block_path, clips,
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
                let (pts, len, area) =
                    tessellate_poly_world(&raw, closed, acadrust::types::Vector3::UNIT_Z, &mat);
                let bbox = bbox_from_points(&pts)?;
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                        let (wx, wy) = project(v.position);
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
                        block_path: Arc::clone(block_path),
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
                let m = world;
                let arc = match e {
                    EntityType::Circle(ci) => m.project_circle(ci.center, ci.radius, ci.normal, 0.0, TAU),
                    EntityType::Arc(ar) => m.project_circle(
                        ar.center, ar.radius, ar.normal, ar.start_angle, ar.end_angle,
                    ),
                    EntityType::Ellipse(el) => m.project_ellipse(el),
                    _ => unreachable!(),
                }?;
                let geometry = conic_geometry(arc, &mut self.definitions.curves)?;
                let bbox = geometry.bbox;
                let rotation_deg = if matches!(e, EntityType::Ellipse(_)) {
                    arc.u.1.atan2(arc.u.0).to_degrees()
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle, handle_hex, etype, layer: eff_layer, space: space.to_string(),
                        block_path: Arc::clone(block_path), rotation_deg, ..geometry
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Spline(sp) => {
                let xy = |plans: &mut crate::curves::SplinePlans| plans.trace(sp, |p| {
                    let (x, y) = project(p);
                    acadrust::types::Vector3::new(x, y, 0.0)
                });
                let traced = if space == self.native_space {
                    match self.definitions.curves.splines().placed(sp, world) {
                        Ok((trace, controls)) => {
                            *placed_parts = Some(controls);
                            Ok(trace)
                        }
                        // A vertical overflow need not invalidate a finite XY projection.
                        Err("spline_nonfinite") => xy(self.definitions.curves.splines()),
                        Err(reason) => Err(reason),
                    }
                } else {
                    xy(self.definitions.curves.splines())
                };
                let trace = match traced {
                    Ok(trace) => trace,
                    Err(reason) => {
                        self.invalid_entities_skipped += 1;
                        self.spline_errors.insert(reason);
                        return None;
                    }
                };
                let split = trace.parts.len() > 1;
                let closed = crate::curves::spline_closed(sp, trace.parts.len());
                let mut bounds: Option<[f64; 4]> = None;
                for part in trace.parts {
                    if let Some(reason) = part.parameters.metric_error {
                        self.spline_errors.insert("spline_metric_world_fallback");
                        self.spline_errors.insert(reason);
                    }
                    let part_id = part.parameters.part_index;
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
                        let (a, b) = match part.parameters.metric_controls.as_deref() {
                            Some([a, .., b]) => ([a[0], a[1]], [b[0], b[1]]),
                            _ => (pts[0], pts[pts.len() - 1]),
                        };
                        length += (b[0] - a[0]).hypot(b[1] - a[1]);
                    }
                    let area = if closed {
                        part.parameters.signed_chord_area()
                            .unwrap_or_else(|| contour_signed_area(&pts)).abs()
                    } else { 0.0 };
                    self.push_entity(
                        SceneEntity {
                            handle,
                            handle_hex: handle_hex.clone(),
                            etype: etype.clone(),
                            layer: eff_layer.clone(),
                            space: space.to_string(),
                            block_path: Arc::clone(block_path),
                            sub_id: split.then(|| format!("span{part_id}")),
                            spline_map: Some(Box::new(part.parameters)),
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
                        let (wx, wy) = world.apply_ocs_xy(so.normal, p.x, p.y, p.z);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, true);
                let area = contour_signed_area(&pts).abs();
                self.push_entity(
                    SceneEntity {
                        representation: Representation::SolidCorners,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                let pts = project_mask(&world, &verts);
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, true);
                let area = contour_signed_area(&pts).abs();
                self.push_entity(
                    SceneEntity {
                        representation: Representation::MaskBoundary,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                let plane = crate::hatch_plane(h, &world);
                let (all_pts, paths, area) = measure_hatch(h, &plane);
                let bbox = bbox_from_points(&all_pts)?;
                self.push_entity(
                    SceneEntity {
                        representation: Representation::HatchBoundary,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: all_pts,
                        hatch_paths: Some(paths),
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
                let emit_const = !block_path.is_empty();
                let raw_val = match attdef_value(attdef, emit_const) {
                    Ok(value) => value,
                    Err(_) => return None,
                };
                let font = resolve_style_font(self.style_fonts, &attdef.text_style);
                let txt = self
                    .decode_ctx
                    .extract_attdef_text(self.doc, attdef, font, raw_val);
                if !txt.is_empty() {
                    let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(
                        attdef.normal,
                        attdef.insertion_point.x,
                        attdef.insertion_point.y,
                        attdef.insertion_point.z,
                    );
                    let (wx, wy) = mat.apply(ox, oy);
                    let h = attdef.height.abs() * mat.scale_est().max(1e-6);
                    let w = crate::estimate_cad_text_width(&txt, h.max(1e-4), attdef.width_factor.abs().max(0.1));
                    let bbox = [wx, wy, wx + w.max(h * 0.5), wy + h.max(1e-4)];
                    let attdef_rot_deg =
                        effective_text_rotation_wcs_rad(&mat, attdef.normal, attdef.rotation)
                            .to_degrees();
                    self.push_entity(
                        SceneEntity {
                            representation: Representation::TextAnchor,
                            handle,
                            handle_hex,
                            etype: if emit_const { "ATTRIB" } else { "ATTDEF" }.to_string(),
                            layer: eff_layer,
                            space: space.to_string(),
                            block_path: Arc::clone(block_path),
                            bbox,
                            text: Some(txt),
                            points: vec![[wx, wy]],
                            length: 0.0,
                            area: 0.0,
                            closed: false,
                            height: h,
                            rotation_deg: attdef_rot_deg,
                            ..Default::default()
                        },
                        clips,
                    );
                    return Some(bbox);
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
                        representation: Representation::SampledHelix,
                        handle,
                        handle_hex,
                        etype: "HELIX".to_string(),
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(
                    shp.normal,
                    shp.insertion_point.x,
                    shp.insertion_point.y,
                    shp.insertion_point.z,
                );
                let (wx, wy) = mat.apply(ox, oy);
                let sz = shp.size.abs() * mat.scale_est().max(1e-6);
                let r = (sz * 0.5).max(1e-4);
                let pts = vec![[wx, wy - r], [wx + r, wy], [wx, wy + r], [wx - r, wy]];
                let bbox = [wx - r, wy - r, wx + r, wy + r];
                let lbl = shp.shape_name.trim();
                self.push_entity(
                    SceneEntity {
                        representation: Representation::ShapeAnchor,
                        handle,
                        handle_hex,
                        etype: "SHAPE".to_string(),
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                let mut bbox = bbox_from_points(&pts)?;
                if let Some(corners) = crate::geometry_core::leader_text_box(ml, &txt) {
                    for (x, y) in corners {
                        let (x, y) = mat.apply(x, y);
                        bbox = [
                            bbox[0].min(x),
                            bbox[1].min(y),
                            bbox[2].max(x),
                            bbox[3].max(y),
                        ];
                    }
                }
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Leader,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                        representation: Representation::Leader,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                        representation: Representation::InfiniteLineAnchor,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                        representation: Representation::InfiniteLineAnchor,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                // Use the exact same `MergedTableLayout` (honoring `horizontal_direction`,
                // row flow direction, and merges) for BOTH `ACAD_TABLE` extent bbox and
                // `ACAD_TABLE_CELL` boxes so query/inspect/render agree (#5.5).
                let layout_opt =
                    crate::hatch_table::MergedTableLayout::from_table_with_doc(Some(self.doc), tbl);
                let (pts, bbox) = if let Some(ref layout) = layout_opt {
                    let nr = layout.ys.len().saturating_sub(1);
                    let nc = layout.xs.len().saturating_sub(1);
                    let mut x0 = f64::INFINITY;
                    let mut y0 = f64::INFINITY;
                    let mut x1 = f64::NEG_INFINITY;
                    let mut y1 = f64::NEG_INFINITY;
                    if nr > 0 && nc > 0 {
                        for &(r, c) in &[
                            (0, 0),
                            (0, nc - 1),
                            (nr - 1, 0),
                            (nr - 1, nc - 1),
                        ] {
                            let cb = layout.cell_bounds(r, c, |x, y| mat.apply(x, y));
                            x0 = x0.min(cb[0]);
                            y0 = y0.min(cb[1]);
                            x1 = x1.max(cb[2]);
                            y1 = y1.max(cb[3]);
                        }
                    }
                    if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                        (vec![[x0, y0], [x1, y1]], [x0, y0, x1, y1])
                    } else {
                        let (wx, wy) = mat.apply(tbl.insertion_point.x, tbl.insertion_point.y);
                        let w: f64 = tbl.columns.iter().map(|col| col.width.max(0.0)).sum();
                        let h: f64 = tbl.rows.iter().map(|row| row.height.max(0.0)).sum();
                        let (wx2, wy2) =
                            mat.apply(tbl.insertion_point.x + w, tbl.insertion_point.y - h);
                        let pts = vec![[wx, wy], [wx2, wy2]];
                        let bb = bbox_from_points(&pts)?;
                        (pts, bb)
                    }
                } else {
                    let (wx, wy) = mat.apply(tbl.insertion_point.x, tbl.insertion_point.y);
                    let w: f64 = tbl.columns.iter().map(|col| col.width.max(0.0)).sum();
                    let h: f64 = tbl.rows.iter().map(|row| row.height.max(0.0)).sum();
                    let (wx2, wy2) =
                        mat.apply(tbl.insertion_point.x + w, tbl.insertion_point.y - h);
                    let pts = vec![[wx, wy], [wx2, wy2]];
                    let bb = bbox_from_points(&pts)?;
                    (pts, bb)
                };
                self.push_entity(
                    SceneEntity {
                        representation: Representation::TableExtent,
                        handle,
                        handle_hex: handle_hex.clone(),
                        etype,
                        layer: eff_layer.clone(),
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                let Some(layout) = layout_opt else {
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
                                    representation: Representation::TableCell,
                                    handle,
                                    handle_hex: handle_hex.clone(),
                                    etype: "ACAD_TABLE_CELL".to_string(),
                                    layer: eff_layer.clone(),
                                    space: space.to_string(),
                                    block_path: Arc::clone(block_path),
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
                let (exploded, complete) = self.surfaces.expand(e);
                if !complete {
                    let reason = if matches!(e, EntityType::MLine(_)) {
                        "mline_projection_incomplete"
                    } else {
                        "acis_projection_incomplete"
                    };
                    *self.projection_errors.entry(reason).or_default() += 1;
                }
                let cam = crate::rich_ir::explode_bridge::OrthoCamera3D::from_linear_transform(&world);
                let mut merged_bbox: Option<[f64; 4]> = None;
                let separate_conics = matches!(e, EntityType::Solid3D(_));
                if separate_conics {
                    let m = world;
                    for (part, el) in exploded.conics() {
                        if crate::mcp_stdio::request_cancelled() {
                            return None;
                        }
                        let Some(geometry) = m.project_ellipse(el).and_then(|arc| conic_geometry(arc, &mut self.definitions.curves)) else {
                            self.invalid_entities_skipped += 1;
                            continue;
                        };
                        let bb = geometry.bbox;
                        merged_bbox = Some(merged_bbox.map_or(bb, |prev| union_box(prev, bb)));
                        self.push_entity(SceneEntity {
                            representation: Representation::Exploded { complete },
                            handle, handle_hex: handle_hex.clone(), etype: etype.clone(),
                            layer: eff_layer.clone(), space: space.to_string(),
                            sub_id: Some(exploded.sub_id(part, 0)),
                            block_path: Arc::clone(block_path), ..geometry
                        }, clips);
                    }
                }
                for (part, fragment, (mut world_pts, sub_closed)) in exploded.projected(&cam, separate_conics) {
                    if crate::mcp_stdio::request_cancelled() {
                        return None;
                    }
                    world_pts.retain_mut(|p| {
                        p[0] += mat.tx;
                        p[1] += mat.ty;
                        p[0].is_finite() && p[1].is_finite()
                    });
                    if world_pts.len() < 2 {
                        continue;
                    }
                    let Some(sub_bbox) = bbox_from_points(&world_pts) else {
                        continue;
                    };
                    let mut seg_len = polyline_perimeter(&world_pts, false);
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
                    merged_bbox = Some(merged_bbox.map_or(sub_bbox, |bb| union_box(bb, sub_bbox)));
                    self.push_entity(
                        SceneEntity {
                            representation: Representation::Exploded { complete },
                            handle,
                            handle_hex: handle_hex.clone(),
                            etype: etype.clone(),
                            layer: eff_layer.clone(),
                            space: space.to_string(),
                            block_path: Arc::clone(block_path),
                            bbox: sub_bbox,
                            sub_id: Some(exploded.sub_id(part, fragment)),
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
                let rot_rad = effective_text_rotation_wcs_rad(
                    &mat,
                    acadrust::types::Vector3::UNIT_Z,
                    tol.direction.y.atan2(tol.direction.x),
                );
                let bbox = [wx, wy - 0.5 * h, wx + est_w, wy + 0.5 * h];
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Tolerance,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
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
                    if let Some(shape) = dec.outline() {
                        let pts: Vec<[f64;2]> = shape.points.into_iter()
                            .map(|[x,y]| mat.apply(x,y).into()).collect();
                        let closed = shape.closed;
                        let len = polyline_perimeter(&pts, closed);
                        let area = if closed { contour_signed_area(&pts).abs() } else { 0. };
                        let bbox = bbox_from_points(&pts)?;
                        self.push_entity(
                            SceneEntity {
                                representation: Representation::DecodedProxy,
                                handle,
                                handle_hex,
                                etype: dec.dxf_class,
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: Arc::clone(block_path),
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
                        for (index, poly) in pf.polylines.iter().enumerate() {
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
                                            representation: Representation::ProxyStroke,
                                            handle,
                                            handle_hex: handle_hex.clone(),
                                            etype: "ACAD_PROXY_ENTITY".to_string(),
                                            sub_id: Some(format!("p{index:08X}")),
                                            layer: eff_layer.clone(),
                                            space: space.to_string(),
                                            block_path: Arc::clone(block_path),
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
                                    representation: Representation::ProxyText,
                                    handle,
                                    handle_hex: handle_hex.clone(),
                                    etype: p_text_etype.to_string(),
                                    layer: eff_layer.clone(),
                                    space: space.to_string(),
                                    block_path: Arc::clone(block_path),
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
                                                representation: Representation::ProxyExtent,
                                                handle,
                                                handle_hex,
                                                etype: "ACAD_PROXY_ENTITY".to_string(),
                                                layer: eff_layer,
                                                space: space.to_string(),
                                                block_path: Arc::clone(block_path),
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
                                representation: Representation::BoundingBox,
                                handle,
                                handle_hex,
                                etype,
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: Arc::clone(block_path),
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
    fn visit_planar_polyline(
        &mut self,
        raw: Vec<((f64, f64), f64)>,
        closed: bool,
        normal: acadrust::types::Vector3,
        elevation: f64,
        world: Mat4,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        clips: &[ActiveClip],
    ) -> Option<[f64; 4]> {
        raw.first()?;
        // Do not create a closing edge in block-local units. Open paths go
        // through the same world-space noding and gap policy as loose lines.
        let plane = world.mul(&Mat4::from_ocs_arbitrary_axis(normal))
            .mul(&Mat4::translation(0.0, 0.0, elevation));
        let mat = SceneMat2D::projected(plane);
        let (pts, len, area, seg_curvatures) = tessellate_poly_world_with_curvatures(
            &raw,
            closed,
            acadrust::types::Vector3::UNIT_Z,
            &mat,
        );
        let curve_segments = build_poly_curve_segments(&raw, closed, &mat);
        let bbox =
            exact_bulge_poly_bbox_world(&raw, closed, acadrust::types::Vector3::UNIT_Z, &mat)
                .or_else(|| bbox_from_points(&pts))?;
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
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
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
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
        let rot_rad = effective_text_rotation_wcs_rad(mat, t.normal, t.rotation);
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
                representation: Representation::TextAnchor,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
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
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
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
        let rot_rad = effective_text_rotation_wcs_rad(mat, m.normal, m.rotation);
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
                representation: Representation::TextAnchor,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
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
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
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
        let rot_rad = effective_text_rotation_wcs_rad(mat, att.normal, att.rotation);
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
                representation: Representation::TextAnchor,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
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
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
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
        if clips.is_empty() || self.passes_clips(clips, bbox) {
            if let Some(sample) = crate::extract_dim_scale_sample(self.doc, d, bbox, mat.scale_est()) {
                self.dim_samples.push(sample);
            }
        }
        let rot_rad = effective_text_rotation_wcs_rad(mat, base.normal, base.text_rotation);
        self.push_entity(
            SceneEntity {
                representation: Representation::Dimension,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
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

    fn grid_points(
        &self, ins: &Insert, br: &acadrust::tables::BlockRecord,
    ) -> Option<Vec<acadrust::Vector3>> {
        let total = cad_kernel::minsert_raw_cell_count(ins);
        if total < 64 || br.flags.is_xref || br.flags.is_xref_overlay
            || !ins.attributes.is_empty() || self.xclip.get(ins).is_some()
        {
            return None;
        }
        // Use actual local extrema, never display samples. Do not omit
        // a cell that could contribute a drawing-wide diagnostic.
        let mut points = Vec::new();
        let base_pt = cad_kernel::block_base_point(self.doc, &ins.block_name);
        let first = Mat4::from_insert_cell(ins, base_pt, 0, 0, None);
        for &id in &br.entity_handles {
            let child = self.doc.get_entity(id)?;
            if child.common().xdictionary_handle.is_some() {
                return None;
            }
            match child {
                EntityType::Line(l) => {
                    let d = first.transform_vector(l.end - l.start);
                    let len = d.x.hypot(d.y);
                    if !len.is_finite() || len > crate::MAX_SAFE_COORD * 4. {
                        return None;
                    }
                    points.extend([l.start, l.end]);
                }
                EntityType::Point(p) => points.push(p.location),
                _ => return None,
            }
        }
        Some(points)
    }

    fn query_cells(
        &mut self, ins: &Insert, br: &acadrust::tables::BlockRecord, parent: Mat4, depth: usize,
    ) -> Option<Vec<cad_kernel::InsertCellSe3>> {
        let window = self.window?;
        // Pruning children would shrink an ancestor's reported instance bbox.
        if depth > 0 && (window.instances || depth + 8 >= MAX_BLOCK_DEPTH) {
            return None;
        }
        if let Some(page) = &mut self.page_cells {
            return page.remove(&ins.common.handle);
        }
        let bounds = window.bounds?;
        let total = cad_kernel::minsert_raw_cell_count(ins);
        if total < 64 {
            return None;
        }
        let points = if parent == Mat4::IDENTITY {
            self.grid_points(ins, br)
        } else { None }.or_else(|| array_bounds::points(self, ins, br, parent))?;
        let base_pt = cad_kernel::block_base_point(self.doc, &ins.block_name);
        let mut cells = cad_kernel::expander::placed_window_cells(
            ins, base_pt, &points, bounds, crate::MAX_SAFE_COORD, parent,
        )?;
        // Attached attributes live in the parent's coordinates, and are
        // emitted only by cell (0,0), not translated with every copy.
        if !ins.attributes.is_empty() && cells.first().is_none_or(|c| (c.row,c.col) != (0,0)) {
            cells.insert(0, cad_kernel::InsertCellSe3::new(ins, base_pt, None, 0, 0));
        }
        if (cells.len() as u64) < total {
            window.pruned.set(true);
            crate::cad_trace!("query.array_window","total"=>total,"candidates"=>cells.len(),"depth"=>depth);
        }
        Some(cells)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_insert(
        &mut self,
        ins: &'a Insert,
        parent: Mat4,
        eff_layer: &str,
        space: &str,
        block_path: &Arc<[String]>,
        vp_frozen: Option<&HashSet<String>>,
        clips: &[ActiveClip],
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<[f64; 4]> {
        match crate::check_block_expand(depth, &ins.block_name, stack) {
            crate::BlockExpandGuard::Allow => {}
            crate::BlockExpandGuard::DepthExceeded => {
                self.skipped(ins.common.handle.value(), "INSERT", space, "block_depth");
                self.truncated = true;
                self.depth_truncated_count += 1;
                return None;
            }
            crate::BlockExpandGuard::CycleDetected => {
                self.skipped(ins.common.handle.value(), "INSERT", space, "block_cycle");
                self.truncated = true;
                self.cycle_refs_count += 1;
                return None;
            }
            crate::BlockExpandGuard::EmptyName => {
                self.skipped(ins.common.handle.value(), "INSERT", space, "empty_block_name");
                return None;
            }
        }
        let Some(br) = cad_kernel::resolve_insert_block(self.doc, ins) else {
            self.skipped(ins.common.handle.value(), "INSERT", space, "unresolved_block");
            return None;
        };
        let base_pt = cad_kernel::block_base_point(self.doc, &ins.block_name);
        let parent_mat = SceneMat2D::projected(parent);
        let name = ins.block_name.to_ascii_lowercase();
        let matched_xref = self.xrefs.get(&name);
        let selected = if clips.is_empty() && vp_frozen.is_none() {
            self.query_cells(ins, br, parent, depth)
        } else { None };
        let (se3_cells, grid_truncated) = selected.map(|v| (v, false)).unwrap_or_else(||
            cad_kernel::expand_insert_cells_se3(ins, base_pt, None, MAX_MINSERT_DIM));
        self.truncated |= grid_truncated;
        if grid_truncated {
            self.skipped(ins.common.handle.value(), "INSERT", space, "array_limit");
        }
        let referenced_document_id =
            matched_xref.map(|xref| self.document_ids[xref.resolved_path.as_path()]);
        if (br.flags.is_xref || br.flags.is_xref_overlay) && matched_xref.is_none() {
            self.skipped(ins.common.handle.value(), "INSERT", space, "unresolved_xref");
            self.missing_xrefs_count += 1;
            if !self.missing_xref_blocks.contains(&name) {
                self.missing_xref_blocks.push(name.clone());
            }
            let reason = self.xref_failures.and_then(|f| f.reason(&name)).unwrap_or("unknown");
            if let Some(issue) = self.xref_issues.iter_mut().find(|i| {
                i.source_document_id == self.source_document_id && i.block_name == name && i.reason == reason
            }) {
                issue.count += 1;
            } else if let Some(first) = se3_cells.first() {
                let mut path = self.insert_handle_stack.to_vec();
                path.push(first.instance_key(ins));
                self.xref_issues.push(XrefIssue {
                    source_document_id: self.source_document_id,
                    block_name: name.clone(),
                    reason,
                    count: 1,
                    first_insert_handle_path: path,
                });
            }
        }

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

        let next_path: Arc<[String]> = block_path.iter().cloned()
            .chain(std::iter::once(ins.block_name.clone())).collect();
        let attribs_map = if attribs_map.is_empty() {
            static EMPTY: OnceLock<Arc<BTreeMap<String, String>>> = OnceLock::new();
            Arc::clone(EMPTY.get_or_init(Default::default))
        } else {
            Arc::new(attribs_map)
        };
        stack.push(ins.block_name.clone());

        let mut next_clips = clips.to_vec();
        let local_clip = self.xclip.get(ins);
        let handle = ins.common.handle.value();
        let (block_name, is_dynamic_block) = crate::resolve_effective_block_name_rs(self.doc, ins);
        let definition = Arc::new(InsertFields {
            handle,
            handle_hex: format!("{handle:X}"),
            canonical_block: (is_dynamic_block || block_name != ins.block_name).then(|| block_name.clone()),
            block_name,
            raw_block_name: ins.block_name.clone(),
            is_dynamic_block,
            layer: eff_layer.to_string(),
            space: space.to_string(),
        });
        let mut overall_bb: Option<[f64; 4]> = None;

        // Prebuilt `PreparedSceneXref` caches SortOrderIndex, LayerTable, XClipIndex,
        // style_fonts, ProxyBannerRegistry, and nested children once per unique XREF (#39).
        let child_vp_frozen_owned: Option<HashSet<String>> = matched_xref.and_then(|prep| {
            vp_frozen.map(|vf| {
                let prefix = format!("{}|", prep.xref.block_name.to_ascii_lowercase());
                vf.iter()
                    .filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned))
                    .collect()
            })
        });
        for cell in se3_cells {
            let r = cell.row;
            let c = cell.col;
            let cell_path: Arc<[String]> = self.insert_handle_stack.iter().cloned()
                .chain(std::iter::once(cell.instance_key(ins))).collect();
            let parent_path = std::mem::replace(&mut self.insert_handle_stack, cell_path);
            let child_world = parent.mul(&cell.mat4);
            let sub_mat = SceneMat2D::projected(child_world);
            if let Some(clip) = local_clip {
                next_clips.truncate(clips.len());
                let placed = ActiveClip::new(
                    clip.placed(|x, y| child_world.apply_xy(x, y)), clip.inverted,
                );
                if space == self.native_space {
                    self.model_clips.insert(self.insert_handle_stack.clone(), placed.clone());
                }
                next_clips.push(placed);
            }
            let origin = child_world.transform_point(base_pt);
            let (wx, wy) = (origin.x, origin.y);
            let mut inst_bb: Option<[f64; 4]> = None;

            if let Some(prep) = matched_xref {
                let xref = prep.xref;
                let mut xctx = BuildCtx {
                    window: self.window.filter(|w| !w.instances && w.bounds.is_some()),
                    page_cells: None,
                    native_space: self.native_space,
                    doc: &xref.doc,
                    placements: Default::default(),
                    definitions: self.definitions,
                    source_document_id: self.document_ids[xref.resolved_path.as_path()],
                    document_ids: self.document_ids,
                    surfaces: self.surfaces,
                    decode_ctx: Arc::clone(&xref.decode_ctx),
                    layers: &prep.layers,
                    parent_nonplot: self.parent_nonplot,
                    parent_color: self.parent_color,
                    parent_layer_color: self.parent_layer_color,
                    current_entity_color: self.current_entity_color,
                    xclip: &prep.xclip,
                    model_clips: self.model_clips,
                    sort_index: &prep.sort_index,
                    style_fonts: &prep.style_fonts,
                    xrefs: &prep.children,
                    xref_failures: self.xref_failures.and_then(|f| f.child(&name)),
                    xref_issues: self.xref_issues,
                    proxy_banners: prep.proxy_banners.clone(),
                    anno_active_scale_name: prep.anno_active_scale_name.clone(),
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
                    projection_errors: Default::default(),
                    dim_samples: Vec::new(),
                };
                if let Some(ref order) = prep.order {
                    let ib = xref.doc.header.model_space_insertion_base;
                    let x_mat = child_world.mul(&Mat4::translation(-ib.x, -ib.y, -ib.z));
                    // The child owns its block namespace. Keep the full insert
                    // path and depth, but compare names only within that document.
                    let mut xstack = Vec::new();
                    for &xeh in order.iter() {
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
                                child_vp_frozen_owned.as_ref(),
                                &next_clips,
                                depth + 1,
                                &mut xstack,
                            );
                        } else {
                            xctx.skipped(xeh.value(), "UNKNOWN", space, "missing_block_child");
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
                for (reason, count) in xctx.projection_errors {
                    *self.projection_errors.entry(reason).or_default() += count;
                }
                self.dim_samples.extend(xctx.dim_samples);
                self.decode_ctx.merge_telemetry_from(&xctx.decode_ctx);
                self.block_instances.extend(xctx.block_instances);
                for ent in xctx.entities {
                    let ebb = ent.bbox;
                    inst_bb = Some(match inst_bb {
                        Some(cur) => union_box(cur, ebb),
                        None => ebb,
                    });
                    self.entities.push(ent);
                }
            } else {
                for &eh in self.sort_index.handle_view(br.handle, &br.entity_handles).iter() {
                    let Some(child) = self.doc.get_entity(eh) else {
                        self.skipped(eh.value(), "UNKNOWN", space, "missing_block_child");
                        continue;
                    };
                    if let Some(cbb) = self.visit_entity(
                        child,
                        child_world,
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
                    let att_inherited = att.common.layer.is_empty() || att.common.layer == "0";
                    let a_layer =
                        resolve_effective_layer_at_depth(&att.common.layer, Some(eff_layer), depth + 1);
                    let reason = if att.flags.invisible || att.common.invisible {
                        Some("attribute_hidden")
                    } else if att_inherited {
                        None
                    } else {
                        self.layers.hidden_reason(&a_layer, vp_frozen)
                    };
                    if let Some(reason) = reason {
                        self.skipped(att.common.handle.value(), "ATTRIB", space, reason);
                    } else {
                        let prev_np = self.parent_nonplot;
                        if !att_inherited {
                            self.parent_nonplot = !self.layers.is_plottable(&a_layer);
                        }
                        let prev_ec = self.current_entity_color;
                        let att_layer_color = if att_inherited {
                            self.layers
                                .get(&a_layer)
                                .map(|ls| {
                                    (
                                        ls.aci.clamp(1, 255) as u16,
                                        ls.true_color.map(|(r, g, b)| [r, g, b]),
                                    )
                                })
                                .unwrap_or(self.parent_layer_color)
                        } else {
                            self.layers
                                .get(&a_layer)
                                .map(|ls| {
                                    (
                                        ls.aci.clamp(1, 255) as u16,
                                        ls.true_color.map(|(r, g, b)| [r, g, b]),
                                    )
                                })
                                .unwrap_or((7, None))
                        };
                        self.current_entity_color = match att.common.color {
                            acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
                            acadrust::Color::ByBlock | acadrust::Color::Index(0) => self.parent_color,
                            acadrust::Color::ByLayer | acadrust::Color::None => att_layer_color,
                            acadrust::Color::Index(idx) => (u16::from(idx), None),
                        };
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
                        } else {
                            self.skipped(ah, "ATTRIB", space, "empty_text_or_invalid_anchor");
                        }
                        self.current_entity_color = prev_ec;
                        self.parent_nonplot = prev_np;
                    }
                }
            }

            if !clips.is_empty() && inst_bb.is_none() && !self.point_passes_clips(clips, wx, wy) {
                self.insert_handle_stack = parent_path;
                continue;
            }

            let final_bb = inst_bb.unwrap_or([wx, wy, wx, wy]);
            overall_bb = Some(match overall_bb {
                Some(cur) => union_box(cur, final_bb),
                None => final_bb,
            });

            let sx = sub_mat.a.hypot(sub_mat.c);
            let sy = sub_mat.b.hypot(sub_mat.d);
            let signed_sx = if sub_mat.is_mirrored() { -sx } else { sx };
            self.block_instances.push(BlockInstanceRow {
                source_document_id: self.source_document_id,
                referenced_document_id,
                insert_handle_path: self.insert_handle_stack.clone(),
                definition: Arc::clone(&definition),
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
            self.insert_handle_stack = parent_path;
        }

        stack.pop();
        overall_bb
    }
}

/// NonZero combines overlapping masks as a union only with consistent winding.
fn ccw_ring(points: &[[f64; 2]]) -> std::borrow::Cow<'_, [[f64; 2]]> {
    if contour_signed_area(points) < 0.0 {
        std::borrow::Cow::Owned(points.iter().rev().copied().collect())
    } else {
        std::borrow::Cow::Borrowed(points)
    }
}

/// Callers prepare valid CCW masks once per viewport or WIPEOUT.
fn clip_polygon_shapes_by_contours(
    poly: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
) -> Vec<Vec<Vec<[f64; 2]>>> {
    if poly.len() < 3 || clips.is_empty() {
        return Vec::new();
    }
    ccw_ring(poly).as_ref().overlay_as::<i64>(&clips, OverlayRule::Intersect, FillRule::NonZero)
        .into_iter()
        .filter(|shape| shape.first().is_some_and(|outer| outer.len() >= 3))
        .collect()
}

fn clip_polygon_by_contour(
    poly: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_polygon_shapes_by_contours(poly, &[&ccw_ring(clip_contour)])
        .into_iter().flatten().filter(|ring| ring.len() >= 3).collect()
}

fn clip_open_polyline_by_contours(
    pts: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
) -> Vec<Vec<[f64; 2]>> {
    if pts.len() < 2 || clips.is_empty() {
        return Vec::new();
    }
    let rule = ClipRule { invert: false, boundary_included: true };
    pts.clip_by_as::<i64>(&clips, FillRule::NonZero, rule)
        .into_iter()
        .filter(|chain| chain.len() >= 2)
        .collect()
}

fn clip_open_polyline_by_contour(
    pts: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_open_polyline_by_contours(pts, &[&ccw_ring(clip_contour)])
}

/// Retain one slot per visible source. Stage only split fragments before
/// that slot, then merge backwards without copying the viewport suffix.
fn compact_viewport_rows(
    rows: &mut Vec<SceneEntity>,
    start: usize,
    mut keep: impl FnMut(&mut SceneEntity, &mut Vec<SceneEntity>) -> bool,
) {
    let mut extra = Vec::new();
    let mut positions = Vec::new();
    let mut retained = start;
    rows.extract_if(start.., |row| {
        let before = extra.len();
        if !keep(row, &mut extra) {
            debug_assert_eq!(before, extra.len());
            return true;
        }
        positions.extend((before..extra.len()).map(|i| retained + i));
        retained += 1;
        false
    }).for_each(drop);
    if extra.is_empty() { return; }
    rows.resize_with(retained + extra.len(), SceneEntity::default);
    let mut dest = rows.len();
    for (pos, entity) in positions.into_iter().zip(extra).rev() {
        while dest > pos + 1 {
            dest -= 1;
            retained -= 1;
            rows.swap(dest, retained);
        }
        dest -= 1;
        rows[dest] = entity;
    }
}

/// The clipped chains own their vertices. Only additional fragments need
/// another copy of the instance metadata and shared native source.
fn append_viewport_fragments(
    output: &mut Vec<SceneEntity>,
    mut entity: SceneEntity,
    fragments: impl Iterator<Item = (Vec<[f64; 2]>, f64, f64)>,
) {
    entity.points = Vec::new();
    entity.hatch_paths = None;
    entity.spline_map = None;
    entity.seg_curvatures = Vec::new();
    entity.projected_arc = None;
    entity.curve_segments = None;
    let mut fragments = fragments.filter_map(|(points, length, area)| {
        let bbox = bbox_from_points(&points)?;
        Some((points, length, area, bbox))
    }).peekable();
    while let Some((points, length, area, bbox)) = fragments.next() {
        if fragments.peek().is_none() {
            output.push(SceneEntity { points, length, area, bbox, ..entity });
            break;
        }
        output.push(SceneEntity { points, length, area, bbox, ..entity.clone() });
    }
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
pub(crate) fn union_polygons_i64(polys: &[Vec<[f64; 2]>]) -> Vec<Vec<Vec<[f64; 2]>>> {
    if polys.is_empty() {
        return Vec::new();
    }
    polys.simplify_shape_as::<i64>(FillRule::NonZero)
}

fn stitch_collinear_scene_text_tokens(entities: &mut Vec<SceneEntity>) {
    // A handle alone cannot identify the owner of a synthetic token: another
    // XREF or another placement can supply exactly the same handle and glyphs.
    type Scope<'a> = (usize, &'a str, &'a [String]);
    let mut text_heights: Vec<f64> = entities
        .iter()
        .filter(|e| e.text.is_some())
        .map(|e| {
            if e.height.is_finite() && e.height.abs() > 1e-12 {
                e.height.abs()
            } else {
                (e.bbox[3] - e.bbox[1]).abs()
            }
        })
        .filter(|&h| h.is_finite() && h > 1e-12)
        .collect();
    text_heights.sort_by(|a, b| a.total_cmp(b));
    let dedup_cell = text_heights
        .get(text_heights.len() / 2)
        .copied()
        .map(|h| (h * 0.25).max(1e-12))
        .unwrap_or(1e-9);
    let mut groups: BTreeMap<Scope<'_>, (Vec<usize>, Vec<crate::TextItem>)> = BTreeMap::new();
    let mut existing = HashSet::new();
    for (index, ent) in entities.iter().enumerate() {
        let Some(ref txt) = ent.text else {
            continue;
        };
        let t = txt.trim();
        if t.is_empty() {
            continue;
        }
        let cx = 0.5 * (ent.bbox[0] + ent.bbox[2]);
        let cy = 0.5 * (ent.bbox[1] + ent.bbox[3]);
        let scope = (ent.source_document_id, ent.space.as_str(), ent.insert_handle_path.as_ref());
        existing.insert((
            scope,
            (cx / dedup_cell).round() as i64,
            (cy / dedup_cell).round() as i64,
            t,
        ));
        if crate::is_stitchable_text_etype(&ent.etype) && crate::is_single_numeric_token_char(t) {
            let h = if ent.height.is_finite() && ent.height.abs() > 1e-12 {
                ent.height.abs()
            } else {
                (ent.bbox[3] - ent.bbox[1])
                    .abs()
                    .max((ent.bbox[2] - ent.bbox[0]).abs())
                    .max(1e-12)
            };
            let ax = ent.points.first().map(|p| p[0]).unwrap_or(cx);
            let ay = ent.points.first().map(|p| p[1]).unwrap_or(cy);
            let (indices, text_items) = groups.entry(scope).or_default();
            indices.push(index);
            text_items.push(crate::TextItem {
                x: ax,
                y: ay,
                cx,
                cy,
                text: t.to_string(),
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
                aci: if ent.aci == 0 { 7 } else { ent.aci },
                rgb: ent.rgb,
                height: h,
                handle: Some(ent.handle_hex.clone()),
                visual_bbox: Some(ent.bbox),
            });
        }
    }

    let mut derived = Vec::new();
    for (scope, (indices, items)) in groups {
        if items.len() < 3 {
            continue;
        }
        crate::collect_stitched_with(&items, |st, chain| {
            let key = (
                scope,
                (st.cx / dedup_cell).round() as i64,
                (st.cy / dedup_cell).round() as i64,
                st.text.as_str(),
            );
            if existing.contains(&key) {
                return;
            }
            let src = &entities[indices[chain[0]]];
            let contributors = chain.iter().map(|&k| {
                let e = &entities[indices[k]];
                TextContributor {
                    handle_hex: e.handle_hex.clone(),
                    etype: e.etype.clone(),
                    sub_id: e.sub_id.clone(),
                }
            }).collect();
            let h = st.height.abs().max(1e-12);
            let half_w = 0.5 * crate::estimate_cad_text_width(&st.text, h, 0.85).max(h * 0.5);
            let bbox = [st.cx - half_w, st.cy - h * 0.5, st.cx + half_w, st.cy + h * 0.5];
            derived.push(SceneEntity {
                source_document_id: src.source_document_id,
                insert_handle_path: src.insert_handle_path.clone(),
                handle: 0,
                handle_hex: "0".into(),
                contributors: Some(Box::new(contributors)),
                etype: "STITCHED_TOKEN".to_string(),
                layer: st.layer,
                aci: src.aci,
                rgb: src.rgb,
                space: src.space.clone(),
                block_path: src.block_path.clone(),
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
        });
    }
    entities.extend(derived);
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

/// Like [`build_normalized_scene_with_opts`], but XREFs resolve from `host` (the
/// [`scene_host_path`] form) under `policy`, and their dependencies are recorded in `deps`
/// for deriving the document identity. An empty `host` resolves no XREFs.
pub(crate) fn build_normalized_scene_tracked(
    doc: &CadDocument,
    host: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    policy: &crate::fidelity_ext::XrefSandboxPolicy,
    deps: &mut crate::fidelity_ext::XrefDependencies,
) -> Result<NormalizedScene, String> {
    let xrefs = if host.as_os_str().is_empty() {
        Vec::new()
    } else {
        crate::fidelity_ext::resolve_xrefs_tracked(
            doc, host, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, policy, Some(deps), None,
        )
    };
    build_scene_with_references(doc, Some(host), layout_arg, auto_rotate, shx_dirs, &xrefs)
}

fn build_scene_with_references(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
) -> Result<NormalizedScene, String> {
    build_scene_with_diagnostics(doc, parent_path, layout_arg, auto_rotate, shx_dirs, resolved_xrefs, None, None)
}

fn ordered_xref_documents(
    refs: &[crate::fidelity_ext::ResolvedXref],
) -> BTreeMap<&Path, &Arc<CadDocument>> {
    fn collect<'a>(
        refs: &'a [crate::fidelity_ext::ResolvedXref],
        docs: &mut BTreeMap<&'a Path, &'a Arc<CadDocument>>,
    ) {
        for xr in refs {
            docs.insert(xr.resolved_path.as_path(), &xr.doc);
            collect(&xr.children, docs);
        }
    }
    let mut docs = BTreeMap::new();
    collect(refs, &mut docs);
    docs
}

#[allow(clippy::too_many_arguments)]
fn build_scene_with_diagnostics(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
    xref_failures: Option<&crate::fidelity_ext::XrefFailures>,
    window: Option<&QueryWindow>,
) -> Result<NormalizedScene, String> {
    let _building = crate::memory_budget::reserve("scene", doc.entities().count().saturating_mul(1024))?;
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, parent_path);
    let canonical_layer_states = crate::build_layer_states(doc);
    let mut layers = LayerTable::from_layer_states(&canonical_layer_states);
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

    let prepared_xrefs = PreparedSceneXref::build_map(&canonical_layer_states, resolved_xrefs);
    PreparedSceneXref::merge_canonical_layer_names(&prepared_xrefs, &mut layers.canonical_names);

    // Assign IDs before walking the layout. Sorting canonical paths makes the
    // numbering independent of hash order, pagination and INSERT traversal.
    // Keep paths in this temporary index only, never in public entity rows.
    let documents = ordered_xref_documents(resolved_xrefs);
    let window = window.filter(|_| is_model && array_bounds::independent(doc)
        && documents.values().all(|xref| array_bounds::independent(xref)));
    let document_ids: BTreeMap<_, _> = documents
        .into_keys().enumerate().map(|(index, path)| (path, index + 1)).collect();
    let mut surfaces = crate::rich_ir::explode_bridge::SurfaceCache::new();
    let mut definitions = spatial::Definitions::default();
    let mut model_clips = BTreeMap::new();
    let mut xref_issues = Vec::new();
    let mut ctx = BuildCtx {
        page_cells: None,
        window,
        native_space: &raw_layout,
        doc,
        model_clips: &mut model_clips,
        placements: Default::default(),
        definitions: &mut definitions,
        source_document_id: 0,
        document_ids: &document_ids,
        surfaces: &mut surfaces,
        decode_ctx: Arc::clone(&decode_ctx),
        layers: &layers,
        parent_nonplot: false,
        parent_color: (7, None),
        parent_layer_color: (7, None),
        current_entity_color: (7, None),
        xclip: &xclip,
        sort_index: &sort_index,
        style_fonts: &style_fonts,
        xrefs: &prepared_xrefs,
        xref_failures,
        xref_issues: &mut xref_issues,
        proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(doc),
        anno_active_scale_name: cad_enablers::document_annotation_scale(doc).name,
        entities: Vec::with_capacity(ents.len()),
        block_instances: Vec::new(),
        insert_handle_stack: Arc::default(),
        truncated: false,
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        invalid_entities_skipped: 0,
        missing_xrefs_count: 0,
        missing_xref_blocks: Vec::new(),
        spline_errors: Default::default(),
        projection_errors: Default::default(),
        dim_samples: Vec::new(),
    };

    let mut space_scales: HashMap<String, f64> = HashMap::new();
    let mut viewport_rows = Vec::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let root_path = Arc::default();

    let ordered_ents = sort_index.entity_view(br_h, ents.into());
    if base_mat.is_identity() {
        if let Some((w, page)) = ctx.window.and_then(|w| Some((w, w.page?))) {
            if let Some((selection, total)) = array_page::plan(&ctx, &ordered_ents, page)? {
                ctx.page_cells = Some(selection);
                w.total.set(Some(total));
                w.pruned.set(true);
            }
        }
    }
    for &e in ordered_ents.iter() {
        crate::cache_version::check_cancelled()?;
        if !is_model {
            if let EntityType::Viewport(vp) = e {
                if is_renderable_ps_viewport(vp) {
                    let vp_frozen = build_vp_frozen_set(doc, vp);
                    let vp_mat = viewport_placement(vp);
                    let vp_scale = if vp.view_height.abs() > 1e-9 {
                        (vp.height / vp.view_height).abs()
                    } else {
                        1.0
                    };
                    let vp_space = format!("{raw_layout}:VP{}", vp.id);
                    space_scales.insert(vp_space.clone(), vp_scale);
                    if let Some(ms_br) = doc.block_records.get("*Model_Space") {
                        let vp_clip_poly = extract_vp_clip_polygon_paper(doc, vp);
                        let vp_clip = vp_clip_poly.as_deref().map(|p| ActiveClip::from_slice(p, false));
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
                            sort_index.handle_view(ms_br.handle, &ms_br.entity_handles);
                        for &mh in ordered_ms_handles.iter() {
                            crate::cache_version::check_cancelled()?;
                            if let Some(me) = doc.get_entity(mh) {
                                ctx.visit_entity(
                                    me,
                                    vp_mat,
                                    None,
                                    &vp_space,
                                    &root_path,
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
                        // Only filter the suffix emitted by this viewport. Earlier views
                        // have already been clipped in their own paper coordinates.
                        let visible = |bbox| bbox_passes_vp_clip(bbox, vp_box, vp_clip.as_ref());
                        ctx.block_instances.extract_if(before_blk_len.., |blk| {
                            if !visible(blk.bbox) {
                                return true;
                            }
                            blk.bbox = [
                                blk.bbox[0].max(vp_box[0]),
                                blk.bbox[1].max(vp_box[1]),
                                blk.bbox[2].min(vp_box[2]),
                                blk.bbox[3].min(vp_box[3]),
                            ];
                            false
                        }).for_each(drop);
                        ctx.dim_samples.extract_if(before_dim_len.., |sample| !visible(sample.bbox))
                            .for_each(drop);
                        let vp_rect_contour: [[f64; 2]; 4] = [
                            [vp_box[0], vp_box[1]],
                            [vp_box[2], vp_box[1]],
                            [vp_box[2], vp_box[3]],
                            [vp_box[0], vp_box[3]],
                        ];
                        // Preserve ALL connected fragments of concave VPCLIP ∩ vp_rect (never drop fragments via max_by)
                        let mut effective_vp_clips = match vp_clip_poly.as_deref() {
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
                        for ring in &mut effective_vp_clips {
                            if contour_signed_area(ring) < 0.0 {
                                ring.reverse();
                            }
                        }
                        let masks: Vec<_> = effective_vp_clips.iter().map(Vec::as_slice).collect();
                        let inside = |ent: &SceneEntity| vp_clip.is_none()
                            && ent.bbox[0] >= vp_box[0] && ent.bbox[1] >= vp_box[1]
                            && ent.bbox[2] <= vp_box[2] && ent.bbox[3] <= vp_box[3];
                        compact_viewport_rows(&mut ctx.entities, before_len, |ent, extra| {
                            if !visible(ent.bbox) { return false; }
                            if inside(ent) || ent.points.is_empty() {
                                rescale_vp_entity(ent);
                                return true;
                            }
                            let before = extra.len();
                            if ent.points.len() == 1 {
                                let p = ent.points[0];
                                let pt_ok = p[0] >= vp_box[0]
                                    && p[0] <= vp_box[2]
                                    && p[1] >= vp_box[1]
                                    && p[1] <= vp_box[3]
                                    && vp_clip.as_ref().is_none_or(|clip| clip.passes(p[0], p[1]));
                                if pt_ok { rescale_vp_entity(ent); }
                                return pt_ok;
                            } else if let Some(paths) = ent.hatch_paths.as_deref() {
                                let filled = ent.filled_rings(paths);
                                if filled.is_empty() { return false; }
                                let shapes = filled.overlay_as::<i64>(
                                    &masks, OverlayRule::Intersect, FillRule::NonZero);
                                if shapes.is_empty() { return false; }
                                ent.area = shapes_net_area_local(&shapes) * inv_vp_scale2;
                                let rings: Vec<_> = shapes.into_iter().flatten().collect();
                                ent.length = rings.iter().map(|r| polyline_perimeter(r, true))
                                    .sum::<f64>() * inv_vp_scale;
                                let (points, paths) = pack_hatch(rings, acadrust::entities::HatchStyleType::Normal);
                                let Some(bounds) = bbox_from_points(&points) else { return false };
                                ent.points = points;
                                ent.hatch_paths = Some(paths);
                                ent.bbox = bounds;
                                return true;
                            } else if ent.closed && ent.points.len() >= 3 {
                                let shapes = clip_polygon_shapes_by_contours(&ent.points, &masks);
                                let fragments = shapes.into_iter().map(|shape| {
                                    let perimeter: f64 = shape.iter().map(|c| polyline_perimeter(c, true)).sum();
                                    let mut rings = shape.into_iter();
                                    let outer = rings.next().expect("validated outer ring");
                                    let holes: f64 = rings.map(|h| contour_signed_area(&h).abs()).sum();
                                    let area = (contour_signed_area(&outer).abs() - holes).max(0.0);
                                    (outer, perimeter * inv_vp_scale, area * inv_vp_scale2)
                                });
                                append_viewport_fragments(extra, std::mem::take(ent), fragments);
                            } else {
                                let paths = clip_open_polyline_by_contours(&ent.points, &masks);
                                let fragments = paths.into_iter().map(|path| {
                                    let length = polyline_perimeter(&path, false) * inv_vp_scale;
                                    (path, length, 0.0)
                                });
                                append_viewport_fragments(extra, std::mem::take(ent), fragments);
                            }
                            if extra.len() == before { return false; }
                            *ent = extra.pop().expect("nonempty fragment batch");
                            true
                        });
                        if before_len < ctx.entities.len() {
                            viewport_rows.push(ViewportRows {
                                rows: before_len..ctx.entities.len(),
                                handle: vp.common.handle.value(),
                                scale: vp_scale,
                            });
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
                    let (vp_aci, vp_rgb) = match vp.common.color {
                        acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
                        acadrust::Color::ByLayer | acadrust::Color::None => ctx
                            .layers
                            .get(&vp.common.layer)
                            .map(|ls| {
                                (
                                    ls.aci.clamp(1, 255) as u16,
                                    ls.true_color.map(|(r, g, b)| [r, g, b]),
                                )
                            })
                            .unwrap_or((7, None)),
                        acadrust::Color::Index(idx) if idx > 0 => (u16::from(idx), None),
                        _ => (7, None),
                    };
                    ctx.entities.push(SceneEntity {
                        handle: h,
                        handle_hex: format!("{h:X}"),
                        etype: "VIEWPORT".to_string(),
                        layer: vp.common.layer.clone(),
                        aci: vp_aci,
                        rgb: vp_rgb,
                        space: raw_layout.clone(),
                        block_path: Arc::default(),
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
            base_mat.embedded(),
            None,
            &raw_layout,
            &root_path,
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
    let projection_errors = ctx.projection_errors.into_iter()
        .map(|(reason, count)| format!("{reason}({count})")).collect();
    let dim_samples = ctx.dim_samples;
    // All retained definitions now belong to the emitted rows.
    drop(definitions);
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
    let entity_rtree = Arc::new(RTree::bulk_load(entity_items));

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
        doc_id: None,
        doc_reasons: Vec::new(),
        active_layout: decode_ctx.decode_text(&raw_layout, ""),
        ucs_deg,
        units,
        layers,
        missing_shx_fonts,
        entities,
        block_instances,
        model_clips,
        entity_rtree,
        block_rtree,
        text_rtree,
        space_scales,
        viewport_rows,
        truncated,
        depth_truncated_count,
        cycle_refs_count,
        invalid_entities_skipped,
        missing_xrefs_count,
        missing_xref_blocks,
        xref_issues,
        spline_errors,
        projection_errors,
        occluded_entities_count,
        calibrated_scale,
        dim_samples,
        query_enrich: None,
        cached_all_loops: OnceLock::new(),
        cached_layer_loops: OnceLock::new(),
        cached_canonical: OnceLock::new(),
        unavailable_canonical: OnceLock::new(),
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

pub(crate) fn polyline_perimeter(pts: &[[f64; 2]], closed: bool) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    use geo::{Euclidean, Length};
    let next = pts.iter().skip(1).chain(closed.then_some(&pts[0]));
    pts.iter().zip(next).map(|(&a, &b)| Euclidean.length(&geo::Line::new(a, b))).sum()
}

pub(crate) fn contour_signed_area(pts: &[[f64; 2]]) -> f64 {
    signed_walk_area(pts.iter().copied())
}

// Keep the first vertex as a local origin for large world coordinates.
fn signed_walk_area(mut vertices: impl Iterator<Item = [f64; 2]>) -> f64 {
    let Some([ox, oy]) = vertices.next() else { return 0. };
    if !ox.is_finite() || !oy.is_finite() {
        return 0.;
    }
    let Some([x, y]) = vertices.next() else { return 0. };
    let (mut ax, mut ay) = (x - ox, y - oy);
    let mut sum = 0.;
    for [x, y] in vertices {
        let (bx, by) = (x - ox, y - oy);
        sum += ax * by - bx * ay;
        (ax, ay) = (bx, by);
    }
    0.5 * sum
}

/// Reuse the closed geo ring across output rows, keeping the world vertices intact.
#[derive(Default)]
struct RingBuffer(Vec<geo::Coord<f64>>);

impl RingBuffer {
    // Input rings omit closure. geo skips coincident neighbors, which must
    // instead send our original ring through the even-odd overlay.
    fn strict_orientation(&mut self, pts: &[[f64; 2]]) -> Option<geo::Orientation> {
        use geo::IsConvex;
        // Bound both products of coordinate differences before calling orient2d.
        let limit = f64::MAX.sqrt() / 4.;
        if pts.len() < 3 || pts.first() == pts.last() || pts.windows(2).any(|w| w[0] == w[1])
            || pts.iter().flatten().any(|v| !v.is_finite() || v.abs() > limit)
        {
            return None;
        }
        self.with_ring(pts, [0.; 2], |poly| {
            poly.exterior().convex_orientation(false, None)
                .filter(|&o| o != geo::Orientation::Collinear)
        })
    }

    fn with_ring<T>(
        &mut self,
        pts: &[[f64; 2]],
        [ox, oy]: [f64; 2],
        measure: impl FnOnce(&geo::Polygon<f64>) -> T,
    ) -> T {
        self.0.clear();
        self.0.reserve(pts.len() + 1);
        self.0.extend(pts.iter().map(|p| geo::Coord { x: p[0] - ox, y: p[1] - oy }));
        let polygon = geo::Polygon::new(geo::LineString(std::mem::take(&mut self.0)), vec![]);
        let result = measure(&polygon);
        let (ring, _) = polygon.into_inner();
        self.0 = ring.0;
        result
    }

    fn center(poly: &geo::Polygon<f64>, n: usize, area: f64, [ox, oy]: [f64; 2]) -> [f64; 2] {
        use geo::Centroid;
        if area > 0.0 && area.is_finite() {
            if let Some(p) = poly.centroid().filter(|p| p.x().is_finite() && p.y().is_finite()) {
                return [p.x() + ox, p.y() + oy];
            }
        }
        // Preserve the original vertex mean for degenerate rings, excluding geo's added closure.
        let pts = &poly.exterior().0[..n];
        let Some(first) = pts.first() else { return [ox, oy] };
        let sx: f64 = pts.iter().map(|p| p.x - first.x).sum();
        let sy: f64 = pts.iter().map(|p| p.y - first.y).sum();
        [first.x + sx / n as f64 + ox, first.y + sy / n as f64 + oy]
    }

    fn compute(&mut self, pts: &[[f64; 2]], origin: [f64; 2]) -> [f64; 2] {
        use geo::Area;
        self.with_ring(pts, origin, |poly| Self::center(poly, pts.len(), poly.unsigned_area(), origin))
    }
}

/// Only used for non-degenerate polygons with known positive unsigned area.
pub(crate) fn polygon_centroid(pts: &[[f64; 2]]) -> [f64; 2] {
    RingBuffer::default().compute(pts, [0.0; 2])
}

/// None denotes boundary contact. For crossings use the robust orientation
/// directly, since constructing a rounded X intercept can lose the entire gap.
#[inline]
fn ring_edge_crosses(
    p: [f64; 2], a: [f64; 2], b: [f64; 2], eps: f64, left: bool,
) -> Option<bool> {
    if p[1] < a[1].min(b[1]) - eps || p[1] > a[1].max(b[1]) + eps {
        return Some(false);
    }
    let straddles = (a[1] > p[1]) != (b[1] > p[1]);
    if p[0] < a[0].min(b[0]) - eps {
        return Some(straddles && !left);
    }
    if p[0] > a[0].max(b[0]) + eps {
        return Some(straddles && left);
    }
    let turn = orient2d_pt(a.into(), b.into(), p.into());
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let eps2 = eps * eps;
    if turn * turn <= eps2 * (dx * dx + dy * dy) {
        // Test the nearer end in its own coordinates, even for tiny edges.
        let (ax, ay) = (p[0] - a[0], p[1] - a[1]);
        let (bx, by) = (p[0] - b[0], p[1] - b[1]);
        let on_edge = if a == b || ax * dx + ay * dy < 0. {
            ax * ax + ay * ay <= eps2
        } else if bx * dx + by * dy > 0. {
            bx * bx + by * by <= eps2
        } else {
            true
        };
        if on_edge {
            return None;
        }
    }
    Some(straddles && ((turn > 0.) == (dy > 0.)) != left)
}

/// Boundary-inclusive query with the existing display tolerance.
pub fn point_in_polygon(px: f64, py: f64, poly: &[[f64; 2]]) -> bool {
    point_in_or_on_polygon([px, py], poly, 1e-6)
}

/// Includes segments contained in the rectangle and closed-ring boundary contacts.
fn polygon_edges_intersect_bbox(poly: &[[f64; 2]], bbox: [f64; 4]) -> bool {
    use geo::Intersects;
    let rect = geo::Rect::new([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
    poly.iter().zip(poly.iter().cycle().skip(1))
        .any(|(&a, &b)| rect.intersects(&geo::Line::new(a, b)))
}

/// Fast O(N) check whether `doc` contains any `WIPEOUT` or external XREF block record (whose child
/// drawing may contain `WIPEOUT` masks, `P1-D`).
pub(crate) fn doc_has_any_wipeout_or_xref(doc: &CadDocument) -> bool {
    doc.block_records.iter().any(|br| {
        crate::fidelity_ext::is_xref_block(br)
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
    struct WipeoutMask<'a> {
        rank: usize,
        space: &'a str,
        bbox: [f64; 4],
        area: f64,
        is_axis_aligned_rect: bool,
        is_convex: bool,
        pts: &'a [[f64; 2]],
        clip: std::borrow::Cow<'a, [[f64; 2]]>,
    }
    let mut masks: Vec<WipeoutMask> = Vec::new();
    let mut ring_buffer = RingBuffer::default();
    for (rank, ent) in entities.iter().enumerate() {
        if ent.etype == "WIPEOUT" && ent.points.len() >= 3 {
            let area = contour_signed_area(&ent.points).abs();
            if area > 1e-12 {
                let is_convex = ring_buffer.strict_orientation(&ent.points).is_some();
                let bbox_a = (ent.bbox[2] - ent.bbox[0]).max(0.0)
                    * (ent.bbox[3] - ent.bbox[1]).max(0.0);
                let is_axis_aligned_rect =
                    is_convex && bbox_a > 1e-12 && (area - bbox_a).abs() <= bbox_a * 1e-6;
                masks.push(WipeoutMask {
                    rank,
                    space: &ent.space,
                    bbox: ent.bbox,
                    area,
                    is_axis_aligned_rect,
                    is_convex,
                    pts: &ent.points,
                    clip: ccw_ring(&ent.points),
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

    let eval_entity_coverage_exact = |ent: &SceneEntity, clips: &[&[[f64; 2]]]| -> Option<bool> {
        if ent.text.is_some() || clips.is_empty() {
            return None;
        }
        if let Some(paths) = ent.hatch_paths.as_deref() {
            let filled = ent.filled_rings(paths);
            let total = filled.iter().map(|r| contour_signed_area(r)).sum::<f64>().abs();
            if total == 0. { return Some(false); }
            let covered = filled.overlay_as::<i64>(&clips, OverlayRule::Intersect, FillRule::NonZero);
            return Some(shapes_net_area_local(&covered) >= total * 0.85);
        }
        if ent.closed && ent.points.len() >= 3 {
            let total_area = contour_signed_area(&ent.points).abs();
            if total_area <= 1e-12 {
                return None;
            }
            // Exact i64 boolean intersection of entity polygon with union of higher-rank WIPEOUT masks
            let inter_shapes = clip_polygon_shapes_by_contours(&ent.points, clips);
            let covered_area = shapes_net_area_local(&inter_shapes);
            return Some(covered_area >= total_area * 0.85);
        }
        if ent.points.len() >= 2 {
            let total_len = polyline_perimeter(&ent.points, false);
            if total_len <= 1e-12 {
                return None;
            }
            let covered_chains = clip_open_polyline_by_contours(&ent.points, clips);
            let covered_len: f64 = covered_chains
                .iter()
                .map(|c| polyline_perimeter(c, false))
                .sum();
            return Some(covered_len >= total_len * 0.85);
        }
        None
    };

    let mut occluded = Vec::new();
    let mut higher_cands: Vec<usize> = Vec::new();
    for (rank, ent) in entities.iter().enumerate() {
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
                && point_in_or_on_polygon([bb[0], bb[1]], m.pts, eps)
                && point_in_or_on_polygon([bb[2], bb[1]], m.pts, eps)
                && point_in_or_on_polygon([bb[2], bb[3]], m.pts, eps)
                && point_in_or_on_polygon([bb[0], bb[3]], m.pts, eps)
            {
                is_occluded = true;
                break;
            }
            if let Some(exact) = eval_entity_coverage_exact(ent, &[m.clip.as_ref()]) {
                if exact {
                    is_occluded = true;
                    break;
                }
            } else {
                let pt_in_single = |p: [f64; 2]| -> bool { point_in_or_on_polygon(p, m.pts, eps) };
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
                    .map(|&mi| masks[mi].clip.as_ref())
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
                                && point_in_or_on_polygon(p, m.pts, eps)
                        })
                    };
                    if eval_entity_coverage(ent, &pt_in_union) {
                        is_occluded = true;
                    }
                }
            }
        }
        if is_occluded {
            occluded.push(rank);
        }
    }
    let mask_count = masks.len();
    drop(masks);
    let occluded_cnt = occluded.len();
    for rank in occluded {
        entities[rank].occluded_by_wipeout = true;
    }
    crate::cad_trace!(
        "wipeout.occlude",
        "masks" => mask_count,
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
    entity_page(
        scene, bbox, layers, etypes, block_name, text_filter, include_occluded, offset, limit,
        |_| {}, owned_query_row(include_points),
    )
}

fn owned_query_row(include_points: bool) -> impl Fn(usize, &SceneEntity) -> SceneEntity {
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
                length: src.length,
                area: src.area,
                closed: src.closed,
                height: src.height,
                rotation_deg: src.rotation_deg,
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
fn entity_page<'a, Row>(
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
        if !crate::entity_matches_type_filter_with_text(
            &ent.etype,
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
        // Preserve the historical anchor tie-breaker without claiming a physical handle.
        fn sort_handle(e: &SceneEntity) -> &str {
            e.contributors.as_ref().and_then(|v| v.first())
                .map_or(&e.handle_hex, |p| &p.handle_hex)
        }
        crate::protocol::anchor_order((ax, ay, sort_handle(ea)), (bx, by, sort_handle(eb)))
            .then_with(|| ea.insert_handle_path.cmp(&eb.insert_handle_path))
            .then_with(|| ea.sub_id.cmp(&eb.sub_id))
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

fn block_instance_page<'a, Row>(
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

fn query_input_reasons(scene: &NormalizedScene) -> Vec<String> {
    let mut reasons: Vec<_> = scene.spline_errors.iter().chain(&scene.projection_errors).cloned().collect();
    if scene.missing_xrefs_count > 0 {
        reasons.push(crate::DegradedReasonKind::MissingXrefs.format_with_count(scene.missing_xrefs_count));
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

// ---------------------------------------------------------------------------
// Open-segment RTree noding & planar minimal-cycle extraction + i_overlay
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct OpenSeg {
    origin: Option<EdgeSource>,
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

fn chord_angle_offset(sweep: f64, t: f64) -> Option<f64> {
    if !sweep.is_finite() || !(0.0..=1.0).contains(&t) { return None; }
    if t == 0.0 { return Some(0.0); }
    if t == 1.0 { return Some(sweep); }
    let h = sweep * 0.5;
    if h.abs() >= PI * 0.5 { return None; }
    Some(h + ((2.0 * t - 1.0) * h.sin()).asin())
}

impl OpenSeg {
    /// Map a chord fraction to the point above it in the source circle's
    /// coordinate system. The affine projection preserves this partition.
    /// The area from A to the cut is a circular segment plus triangle AQM,
    /// where Q lies on the arc and M remains the shared graph vertex.
    fn arc_partition(&self, t: f64) -> Option<(f64, f64, f64)> {
        let arc = self.src_arc?;
        if t == 0.0 { return Some((0.0, 0.0, 0.0)); }
        if t == 1.0 { return Some((arc.sweep, self.delta_area, self.exact_len)); }
        let h = arc.sweep * 0.5;
        let q = chord_angle_offset(arc.sweep, t)?;
        let triangle = 2.0 * t * (q * 0.5).sin() * h.sin() * (h - q * 0.5).sin();
        let area = arc.det() * (0.5 * (q - q.sin()) + triangle);
        let len = ArcMetric::xy(arc.u, arc.v).length(arc.start, q);
        (area.is_finite() && len.is_finite()).then_some((q, area, len))
    }

    #[inline]
    fn straight(a: (f64, f64), b: (f64, f64), layer: impl Into<Arc<str>>) -> Self {
        Self {
            origin: None,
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

struct StitchedCycleLocal {
    origins: LoopOrigins,
    line_resolution: f64,
    pts: Vec<[f64; 2]>,
    layer: String,
    is_mixed: bool,
    reuse_for_layer: bool,
    source_layers: Vec<String>,
    used_approx: bool,
    exact_area: Option<f64>,
    exact_perim: Option<f64>,
    curve_segments: Option<Vec<PolyCurveSeg>>,
    tagged_edge_count: usize,
}

/// Keep the CAD coordinate convention (positive for a counterclockwise turn).
#[inline]
fn orient2d_pt(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    let coord = |(x, y)| robust::Coord { x, y };
    robust::orient2d(coord(a), coord(b), coord(c))
}

/// Use geo for the topological decision. A rounded XY intersection may
/// land on an endpoint, so keep the source fraction in determinant form.
fn proper_line_crossing(
    a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64),
) -> bool {
    use geo::line_intersection::line_intersection;
    line_intersection(geo::Line::new(a, b), geo::Line::new(c, d))
        .is_some_and(|hit| hit.is_proper())
}

fn noding_budget_ms() -> u64 {
    std::env::var("CADPEEK_NODING_BUDGET_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(30_000)
}

#[derive(Default, Clone, Copy)]
struct FacePolicy<'a> {
    polygon_plane: Option<(&'a NormalizedScene, Result<f64, &'static str>)>,
    strict_split: bool,
    strict_cluster: bool,
    small_faces: bool,
    minimal: bool,
}

impl FacePolicy<'_> {
    const LINE: Self = Self {
        polygon_plane: None,
        strict_split: true, strict_cluster: true, small_faces: true, minimal: true,
    };

    fn measurement() -> Self {
        #[cfg(test)]
        return Self {
            polygon_plane: None,
            strict_split: layer_probe::review_option("split"),
            strict_cluster: layer_probe::review_option("cluster"),
            small_faces: layer_probe::review_option("area"),
            minimal: layer_probe::review_option("faces"),
        };
        #[cfg(not(test))]
        Self::default()
    }
}

// Stitch uses one millionth of the local diagonal as its drafting tolerance.
fn local_roundoff(tol: f64) -> f64 {
    tol * 1e6 * (512.0 * f64::EPSILON)
}

/// Node local segments with scale-relative tolerances and robust orientation tests.
#[allow(clippy::too_many_arguments)]
fn node_open_segments_local_with_limits(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    budget_ms: Option<u64>,
    max_total_splits: usize,
    max_pair_checks: Option<u64>,
    precision: Option<&spline_nodes::Precision>,
    strict_split: bool,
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
    let mut eff_max_pair_checks: u64 = max_pair_checks.unwrap_or_else(|| {
        budget_ms
            .map(|ms| ms.saturating_mul(200).min(6_000_000).max(1))
            .unwrap_or(6_000_000)
    });

    let aligned = match arc_overlap::align(segments, max_total_splits, &mut eff_max_pair_checks) {
        Ok(arcs) => arcs,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let segments = aligned.as_ref().map_or(segments, |a| a.segments.as_slice());
    let max_total_splits = max_total_splits - (segments.len() - n);
    let n = segments.len();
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
    let t_eps = if strict_split || precision.is_some() { 64. * f64::EPSILON } else { 1e-6 };
    let margin = snap_tol.max(eps_len);
    let margin = if strict_split { local_roundoff(margin) } else { margin };
    let min_seg = if strict_split {
        margin
    } else {
        (precision.map_or(eps_len, |p| p.tol) * 0.01).max(f64::MIN_POSITIVE)
    };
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

    let proj_t = |p: (f64, f64), idx: usize, limit2: f64| -> Option<f64> {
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
        if ex * ex + ey * ey <= limit2 {
            Some(t)
        } else {
            None
        }
    };

    let check_pair = |i: usize, j: usize, out_i: &mut Vec<f64>| {
        if precision.is_some_and(|p| p.contains(&segments[i]) && p.contains(&segments[j])
            && p.already_noded
            && segments[i].origin.map(|s| s.chord[0]) != segments[j].origin.map(|s| s.chord[0])) {
            // Both source intervals were already cut at their Curvo contacts.
            return;
        }
        let l1 = seg_lens[i];
        let l2 = seg_lens[j];
        if l2 <= min_seg {
            return;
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
            return;
        }
        let o3 = orient2d_pt(c, d, a);
        let o4 = orient2d_pt(c, d, b);
        let m2 = seg_m[j];
        if (o3 > m2 && o4 > m2) || (o3 < -m2 && o4 < -m2) {
            return;
        }

        if proper_line_crossing(a, b, c, d) {
            let t = o3 / (o3 - o4);
            if t > t_eps && t < 1.0 - t_eps {
                out_i.push(t);
            }
        } else {
            // Exact perpendicular-distance gate: `|orient2d(a,b,p)| / l1` IS the distance from `p` to
            // line `ab`, so `proj_t(p, i)` can only succeed when `|o| <= margin * l1`.
            // A verified narrow loop can be thinner than the drawing snap
            // tolerance. Keep interior spline samples off the crossing line.
            let margin = precision.filter(|p| !p.already_noded
                && (p.contains(&segments[i]) || p.contains(&segments[j])))
                .map_or(margin, |p| p.tol.min(margin));
            let limit2 = margin * margin;
            let mut hit_proj = false;
            if o1.abs() <= m1 {
                if let Some(t) = proj_t(c, i, limit2) {
                    out_i.push(t);
                    hit_proj = true;
                }
            }
            if o2.abs() <= m1 {
                if let Some(t) = proj_t(d, i, limit2) {
                    out_i.push(t);
                    hit_proj = true;
                }
            }
            hit_proj |= (o3.abs() <= m2 && proj_t(a, j, limit2).is_some())
                || (o4.abs() <= m2 && proj_t(b, j, limit2).is_some());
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
                        }
                    }
                }
            }
        }
    };

    // A worker owns one edge at a time. Evaluate each candidate in both
    // directions so no cross-worker list of raw contacts has to survive.
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    let pairs = AtomicU64::new(0);
    let raw = AtomicUsize::new(0);
    let unique = AtomicUsize::new(0);
    let workers = rayon::current_num_threads().min(n);
    let scratch = max_total_splits.min(n.saturating_mul(n.saturating_sub(1)).saturating_mul(2))
        .saturating_mul(std::mem::size_of::<f64>())
        .saturating_add(workers.saturating_mul(n).saturating_mul(4 * std::mem::size_of::<f64>()));
    let _split_workspace = match crate::memory_budget::reserve("split parameters", scratch) {
        Ok(guard) => guard,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let gather = |(i, sp): (usize, &mut Vec<f64>)| -> Result<(), String> {
        if seg_lens[i] <= min_seg { return Ok(()); }
        let bb = seg_bb[i];
        let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
        let mut checks = 0;
        for cand in tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j == i || seg_lens[j] <= min_seg { continue; }
            if j > i {
                checks += 1;
                if checks > eff_max_pair_checks {
                    break;
                }
            }
            check_pair(i, j, sp);
        }
        if pairs.fetch_add(checks, Ordering::Relaxed) + checks > eff_max_pair_checks {
            return Err(format!("loop_noding_budget_exceeded(n_segments={n}, pair_limit={eff_max_pair_checks})"));
        }
        if sp.is_empty() { return Ok(()); }
        raw.fetch_add(sp.len(), Ordering::Relaxed);
        sp.sort_unstable_by(f64::total_cmp);
        // A cut inside an already verified endpoint cluster would be
        // merged back immediately, but lose the entire source correction.
        let endpoint_eps = precision.filter(|p| p.contains(&segments[i])
            && segments[i].exact_len > 0. && segments[i].src_arc.is_none())
            .map_or(t_eps, |p| t_eps.max(p.tol / seg_lens[i]));
        let mut last = 0.0;
        sp.retain(|&t| {
            if t > endpoint_eps && t - last > t_eps && 1.0 - t > endpoint_eps {
                last = t;
                true
            } else {
                false
            }
        });
        sp.shrink_to_fit();
        if unique.fetch_add(sp.len(), Ordering::Relaxed) + sp.len() > max_total_splits {
            return Err(format!("loop_noding_budget_exceeded(n_segments={n}, split_limit={max_total_splits})"));
        }
        Ok(())
    };
    let collected = if n >= 2048 && max_pair_checks.is_none() {
        splits.par_iter_mut().enumerate().try_for_each(gather)
    } else {
        splits.iter_mut().enumerate().try_for_each(gather)
    };
    let total_splits = unique.into_inner();
    let raw = raw.into_inner();
    if raw > 100_000 {
        crate::cad_trace!("topo.split_counts", "raw" => raw, "unique" => total_splits,
            "pairs" => pairs.into_inner());
    }
    if let Err(reason) = collected {
        return (Vec::new(), Some(reason));
    }
    let _output = match crate::memory_budget::reserve(
        "split segments", total_splits.saturating_mul(std::mem::size_of::<OpenSeg>()),
    ) {
        Ok(guard) => guard,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let mut out = Vec::with_capacity(n + total_splits);
    for (i, seg) in segments.iter().enumerate() {
        let sp = &splits[i];
        if sp.is_empty() {
            if seg_lens[i] > min_seg {
                out.push(seg.clone());
            }
            continue;
        }
        // Stream the existing cuts, retaining source endpoints exactly.
        let was_curved_split =
            seg.delta_area.abs() > 0.0 || seg.exact_len > 0.0 || seg.src_arc.is_some();
        let mut prev = seg.arc_partition(0.0);
        let (mut t0, mut pa) = (0., seg.a);
        for t1 in sp.iter().copied().chain(std::iter::once(1.)) {
            let dt = t1 - t0;
            let end = seg.arc_partition(t1);
            let part = match (seg.src_arc, prev, end) {
                (Some(arc), Some((q0, a0, l0)), Some((q1, a1, l1))) if l1 > l0 => {
                    Some((a1 - a0, l1 - l0, Some(crate::transform::ProjectedArc {
                        start: arc.start + q0, sweep: q1 - q0, ..arc
                    })))
                }
                _ => None,
            };
            prev = end;
            let pb = if t1 == 1. {
                seg.b
            } else {
                (seg.a.0 + seg_dx[i] * t1, seg.a.1 + seg_dy[i] * t1)
            };
            if (pb.0 - pa.0).hypot(pb.1 - pa.1) > min_seg {
                // A subsequent graph cut has a chord fraction, not a
                // verified spline parameter. Never prorate a Green integral.
                let (delta_area, exact_len, src_arc) = part.unwrap_or_else(|| {
                    if seg.is_approx && seg.src_arc.is_none() {
                        (0., 0., None)
                    } else {
                        (seg.delta_area * dt, seg.exact_len * dt, None)
                    }
                });
                out.push(OpenSeg {
                    origin: seg.origin.map(|s| s.portion(t0, t1)),
                    a: pa,
                    b: pb,
                    layer: seg.layer.clone(),
                    delta_area,
                    exact_len,
                    is_approx: seg.is_approx || was_curved_split,
                    src_arc,
                });
            }
            (t0, pa) = (t1, pb);
        }
    }
    (out, None)
}



/// The caller removes self-loops and merges parallel edges (including reversed
/// contributors). On this simple graph every dangling tree edge is a bridge.
fn prune_dangles_and_bridges(v_count: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    use petgraph::{algo::bridges, graph::{NodeIndex, UnGraph}, visit::EdgeRef};
    if edges.len() < 3 {
        return vec![false; edges.len()];
    }
    let mut graph = UnGraph::<(), (), usize>::with_capacity(v_count, edges.len());
    for _ in 0..v_count {
        graph.add_node(());
    }
    // No removals, so graph edge IDs index the original provenance arrays.
    for &(u, v) in edges {
        debug_assert!(u < v && v < v_count);
        graph.add_edge(NodeIndex::new(u), NodeIndex::new(v), ());
    }
    let mut alive = vec![true; edges.len()];
    for bridge in bridges(&graph) {
        alive[bridge.id().index()] = false;
    }
    alive
}

fn surviving_components(nodes: usize, pairs: &[(usize, usize)], alive: &[bool]) -> Vec<usize> {
    debug_assert_eq!(pairs.len(), alive.len());
    let mut sets = UnionFind::new(nodes);
    for (&(u, v), &keep) in pairs.iter().zip(alive) {
        if keep {
            sets.union(u, v);
        }
    }
    crate::components::first_members(sets)
}

#[test]
fn bridge_mask_matches_edge_deletion_on_all_five_vertex_graphs() {
    let pairs: Vec<_> = (0..5).flat_map(|u| ((u + 1)..5).map(move |v| (u, v))).collect();
    for bits in 0..(1usize << pairs.len()) {
        let edges: Vec<_> = pairs.iter().enumerate()
            .filter_map(|(i, &pair)| (bits & (1 << i) != 0).then_some(pair)).collect();
        let alive = prune_dangles_and_bridges(5, &edges);
        let roots = surviving_components(5, &edges, &alive);
        let mut reachable = [1u8, 2, 4, 8, 16];
        for (&(u, v), &keep) in edges.iter().zip(&alive) {
            if keep {
                reachable[u] |= 1 << v;
                reachable[v] |= 1 << u;
            }
        }
        for k in 0..5 {
            for i in 0..5 {
                if reachable[i] & (1 << k) != 0 {
                    reachable[i] |= reachable[k];
                }
            }
        }
        assert_eq!(roots, reachable.map(|r| r.trailing_zeros() as usize), "{edges:?}");
        for (omit, &(a, b)) in edges.iter().enumerate() {
            let mut connected = crate::components::UnionFind::new(5);
            for (id, &(u, v)) in edges.iter().enumerate() {
                if id != omit {
                    connected.union(u, v);
                }
            }
            assert_eq!(alive[omit], connected.equiv(a, b), "{edges:?}, edge {omit}");
        }
    }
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
    endpoint_moved: bool,
    conflicting_geometry: bool,
    /// Exact sub-arc oriented along canonical `(u < v)`.
    src_arc_uv: Option<crate::transform::ProjectedArc>,
}

#[derive(Clone, Copy)]
struct FaceEdgeStep {
    layer_id: u32,
    edge_idx: u32,
    /// Signed Green's-theorem area correction in the direction of this half-edge.
    delta_area: f64,
    /// Exact edge length (`> 0` if curved, `0.0` if straight chord).
    exact_len: f64,
    has_curve: bool,
    is_approx: bool,
    endpoint_moved: bool,
    /// Exact sub-arc oriented in the direction of this half-edge.
    src_arc: Option<crate::transform::ProjectedArc>,
}

impl EdgeCurveMeta {
    fn step(&self, eid: usize, reverse: bool) -> FaceEdgeStep {
        FaceEdgeStep {
            layer_id: self.layer_id,
            edge_idx: eid as u32,
            delta_area: if reverse { -self.delta_area_uv } else { self.delta_area_uv },
            exact_len: self.exact_len,
            has_curve: self.has_curve,
            is_approx: self.is_approx,
            endpoint_moved: self.endpoint_moved,
            src_arc: if reverse { self.src_arc_uv.map(reverse_projected_arc) } else { self.src_arc_uv },
        }
    }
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

/// Preserve the (-pi, pi] branch cut. Pass original coordinates to robust
/// so near-collinear directions survive cancellation in endpoint subtraction.
#[inline]
fn cmp_polar_dir(origin: [f64; 2], a: [f64; 2], b: [f64; 2]) -> std::cmp::Ordering {
    let half = |[x, y]: [f64; 2]| {
        if y < origin[1] {
            0
        } else if y > origin[1] || x >= origin[0] {
            1
        } else {
            2
        }
    };
    half(a).cmp(&half(b)).then_with(|| {
        let turn = orient2d_pt(a.into(), b.into(), origin.into());
        0.0_f64.partial_cmp(&turn).unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// Decompose a closed DCEL face walk into elementary simple cycles at any repeated
/// (pinch / cut) vertices (`V6-11`), using O(1) reusable timestamp arrays (zero per-face hashing).
#[derive(Default)]
struct EdgeOrigins {
    primary: Vec<Option<EdgeSource>>,
    extra: FxHashMap<usize, Vec<EdgeSource>>,
    moved: FxHashMap<usize, ([usize; 2], loop_measure::ChordMovement)>,
}

impl EdgeOrigins {
    // Opposite rays must continue the same source chord at an interior parameter.
    fn crosses(&self, [a, b, c, d]: [usize; 4]) -> bool {
        let sources = |he: usize| {
            let id = he / 2;
            self.primary[id].iter().chain(self.extra.get(&id).into_iter().flatten())
                .map(move |s| s.oriented(he & 1 != 0))
        };
        let through = |left, right| sources(left).any(|s| {
            let [t, end] = s.interval;
            t > 0. && t < 1. && sources(right).any(|r| {
                r.chord == s.chord && r.interval[0] == t
                    && (end - t) * (r.interval[1] - t) < 0.
            })
        });
        through(a, c) && through(b, d)
    }

    fn resolve(&self, nodes: &[usize], steps: &[FaceEdgeStep]) -> LoopOrigins {
        debug_assert_eq!(nodes.len(), steps.len());
        let mut origins = LoopOrigins::default();
        for (i, step) in steps.iter().enumerate() {
            let id = step.edge_idx as usize;
            if step.endpoint_moved {
                let evidence = origins.cluster.get_or_insert_with(Default::default);
                evidence.moved_edges += 1;
                if let Some(&(sample, movement)) = self.moved.get(&id) {
                    evidence.sample.get_or_insert(sample);
                    evidence.movement.add_edge(movement);
                } else {
                    evidence.movement.missing = true;
                }
            }
            let reverse = nodes[i] > nodes[(i + 1) % nodes.len()];
            if let Some(&Some(source)) = self.primary.get(id) {
                origins.edges.push((i, source.oriented(reverse)));
            }
            if let Some(more) = self.extra.get(&id) {
                origins.edges.extend(more.iter().map(|&s| (i, s.oriented(reverse))));
            }
        }
        origins
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_simple_face(
    sub_nodes: &[usize],
    sub_steps: &[FaceEdgeStep],
    nodes: &[[f64; 2]],
    layer_table: &[String],
    coincident_edge_layers: &FxHashMap<usize, Vec<u32>>,
    edge_origins: &EdgeOrigins,
    v_layer_id: Option<u32>,
    eps_area: f64,
) -> Option<StitchedCycleLocal> {
    if sub_nodes.len() < 3 {
        return None;
    }
    let pts: Vec<[f64; 2]> = sub_nodes.iter().map(|&nid| nodes[nid]).collect();
    let mut sum_delta = 0.0_f64;
    let mut sum_len = 0.0_f64;
    let mut has_curve = false;
    let mut used_approx = false;
    let mut any_src_arc = false;
    let mut cyc_layer_id: Option<u32> = None;
    let mut tagged_edge_count = 0usize;
    let k = pts.len();
    for i in 0..k {
        let st = sub_steps[i];
        if v_layer_id == Some(st.layer_id) {
            tagged_edge_count += 1;
        }
        // Endpoint clustering affects certainty, not arc connector geometry.
        used_approx |= st.is_approx || st.endpoint_moved;
        if st.src_arc.is_some() {
            any_src_arc = true;
        } else if st.has_curve {
            // A split chord cannot be lifted off its intersection. Keep the other arcs.
            used_approx = true;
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
    let chord_area = contour_signed_area(&pts);
    if chord_area > eps_area {
        // A lifted arc can cross the opposite side of a thin chord face.
        // Never treat the reversed walk as another bounded face. Use the
        // actual noded boundary for area and overlay in this case.
        let signed = chord_area + sum_delta;
        let inverted = !signed.is_finite() || signed <= eps_area;
        if inverted {
            used_approx = true;
            crate::cad_trace!("topo.arc_orientation_conflict", "edges" => k,
                "chord_area" => chord_area, "lifted_area" => signed);
        }
        let lid_u32 = cyc_layer_id.unwrap_or(MIXED_LAYER_ID);
        let is_mixed = lid_u32 == MIXED_LAYER_ID;
        let lid = lid_u32 as usize;
        let source_layers = if is_mixed {
            let mut src_ids: Vec<u32> = Vec::new();
            for st in sub_steps {
                if st.layer_id != MIXED_LAYER_ID {
                    if !src_ids.contains(&st.layer_id) {
                        src_ids.push(st.layer_id);
                    }
                } else if let Some(list) = coincident_edge_layers.get(&(st.edge_idx as usize)) {
                    for &cid in list {
                        if cid != MIXED_LAYER_ID && !src_ids.contains(&cid) {
                            src_ids.push(cid);
                        }
                    }
                }
            }
            let mut names: Vec<String> = src_ids
                .into_iter()
                .filter_map(|id| layer_table.get(id as usize).cloned())
                .collect();
            names.sort();
            names.dedup();
            names
        } else {
            Vec::new()
        };
        let curve_segments = if any_src_arc && !inverted {
            let mut segs = Vec::with_capacity(k);
            for i in 0..k {
                if let Some(arc) = sub_steps[i].src_arc {
                    // Preserve the graph crossing in the overlay as well.
                    // Opposite connectors cancel when adjacent faces join.
                    if shallow::use_chord(arc.sweep) && !sub_steps[i].is_approx && !sub_steps[i].endpoint_moved {
                        segs.push(PolyCurveSeg::Shallow(arc, [pts[i], pts[(i + 1) % k]]));
                        continue;
                    }
                    if sub_steps[i].is_approx {
                        let (x, y) = arc.point(arc.start);
                        segs.push(PolyCurveSeg::Line(pts[i], [x, y]));
                    }
                    segs.push(PolyCurveSeg::Arc(arc));
                    if sub_steps[i].is_approx {
                        let (x, y) = arc.point(arc.start + arc.sweep);
                        segs.push(PolyCurveSeg::Line([x, y], pts[(i + 1) % k]));
                    }
                } else {
                    segs.push(PolyCurveSeg::Line(pts[i], pts[(i + 1) % k]));
                }
            }
            Some(segs)
        } else {
            None
        };
        if used_approx && crate::cad_trace::is_enabled() {
            let moved = sub_steps.iter().filter(|s| s.endpoint_moved).count();
            if moved > 0 {
                crate::cad_trace!("topo.moved_face", "edges" => k, "area" => signed,
                    "moved_edges" => moved, "curved" => has_curve);
            }
        }
        if has_curve && crate::cad_trace::is_enabled() && k >= 16 {
            crate::cad_trace!("topo.curved_face", "edges" => k, "area" => signed,
                "arcs" => sub_steps.iter().filter(|s| s.src_arc.is_some()).count(),
                "missing" => sub_steps.iter().filter(|s| s.has_curve && s.src_arc.is_none()).count(),
                "approximate" => sub_steps.iter().filter(|s| s.is_approx).count(),
                "moved_edges" => sub_steps.iter().filter(|s| s.endpoint_moved).count());
        }
        Some(StitchedCycleLocal {
            origins: edge_origins.resolve(sub_nodes, sub_steps),
            line_resolution: 0.,
            pts,
            layer: layer_table
                .get(lid)
                .cloned()
                .unwrap_or_else(|| "MIXED".to_string()),
            is_mixed,
            reuse_for_layer: false,
            source_layers,
            used_approx,
            exact_area: (has_curve && !inverted).then_some(signed),
            exact_perim: has_curve.then_some(sum_len),
            curve_segments,
            tagged_edge_count,
        })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn decompose_face_at_pinch_vertices(
    node_ids: &[usize],
    edge_steps: &[FaceEdgeStep],
    nodes: &[[f64; 2]],
    layer_table: &[String],
    coincident_edge_layers: &FxHashMap<usize, Vec<u32>>,
    edge_origins: &EdgeOrigins,
    v_layer_id: Option<u32>,
    eps_area: f64,
    seen_stamp: &mut [u32],
    cur_stamp: &mut u32,
    out: &mut Vec<StitchedCycleLocal>,
) {
    let emit_simple = |ids: &[usize], steps: &[FaceEdgeStep]| {
        emit_simple_face(ids, steps, nodes, layer_table, coincident_edge_layers, edge_origins, v_layer_id, eps_area)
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
        out.extend(emit_simple(node_ids, edge_steps));
        return;
    }

    let mut stack_nodes: Vec<usize> = Vec::with_capacity(node_ids.len());
    let mut stack_steps: Vec<FaceEdgeStep> = Vec::with_capacity(node_ids.len());
    let mut stack_pos: FxHashMap<usize, usize> = FxHashMap::default();
    stack_pos.reserve(node_ids.len());

    for (&nid, &step) in node_ids.iter().zip(edge_steps.iter()) {
        if let Some(&pos) = stack_pos.get(&nid) {
            out.extend(emit_simple(&stack_nodes[pos..], &stack_steps[pos..]));
            for rm in stack_nodes.drain(pos..) {
                stack_pos.remove(&rm);
            }
            stack_steps.truncate(pos);
        }
        stack_pos.insert(nid, stack_nodes.len());
        stack_nodes.push(nid);
        stack_steps.push(step);
    }
    out.extend(emit_simple(&stack_nodes, &stack_steps));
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
        FacePolicy::measurement(),
        None,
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
    policy: FacePolicy,
    precision: Option<&spline_nodes::Precision>,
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
        precision,
        policy.strict_split,
    );
    if budget_reason.is_some() {
        crate::cad_trace!(
            "topo.planar_stitch",
            "input_segments" => segments.len(),
            "cycles" => 0,
            "aborted" => true,
            "reason" => budget_reason.as_deref().unwrap_or("")
        );
        return (Vec::new(), false, budget_reason);
    }
    let tol = snap_tol.max(eps_len);
    let tol = if policy.strict_cluster { local_roundoff(tol) } else { tol };
    let eps_area = if policy.small_faces { local_roundoff(eps_len).powi(2) } else { eps_area };

    let m = noded.len();
    if m < 3 {
        if let Some((_, Err(reason))) = policy.polygon_plane {
            crate::cad_trace!("topo.polygonizer", "used"=>"skipped", "reason"=>reason,
                "stage"=>"noding", "input_edges"=>segments.len(), "edges"=>m);
        }
        return (Vec::new(), false, budget_reason);
    }
    // Charge the incremental graph before allocating endpoint and half-edge tables.
    let extra = m.saturating_sub(segments.len());
    let split_bytes = extra.saturating_mul(
        std::mem::size_of::<OpenSeg>() + 2 * std::mem::size_of::<EdgeCurveMeta>()
            + 2 * std::mem::size_of::<[f64; 2]>() + 24 * std::mem::size_of::<usize>()
            + std::mem::size_of::<Option<EdgeSource>>() + 2 * std::mem::size_of::<(usize, EdgeSource)>(),
    );
    let _graph_workspace = match crate::memory_budget::reserve("split edge graph", split_bytes) {
        Ok(guard) => guard,
        Err(reason) => return (Vec::new(), false, Some(reason)),
    };
    let total_pts = m * 2;
    let endpoints = || noded.iter().flat_map(|seg| [seg.a, seg.b]);
    let mut uf = UnionFind::new(total_pts);
    let tol2 = tol * tol;
    // A line crossing two close splines has two distinct split points too.
    // Protect all copies against transitive union through that line.
    let protected = precision.map(|p| {
        let contacts = RTree::bulk_load(noded.iter().filter(|s| p.contains(s))
            .flat_map(|s| [s.a.into(), s.b.into()]).collect::<Vec<[f64; 2]>>());
        endpoints().map(|q| contacts.locate_within_distance(q.into(), p.tol * p.tol)
            .next().is_some()).collect::<Vec<_>>()
    });
    let endpoint_tol2 = |i: usize, j: usize| match (precision, &protected) {
        (Some(p), Some(flags)) if flags[i] || flags[j] => p.tol * p.tol,
        _ => tol2,
    };
    #[cfg(test)]
    let selected_ends = layer_probe::strict_ends(&noded);
    #[cfg(test)]
    let endpoint_tol2 = |i: usize, j: usize| {
        let normal = endpoint_tol2(i, j);
        if selected_ends.as_ref().is_some_and(|ids| ids.contains(&i) || ids.contains(&j)) {
            normal.min(local_roundoff(snap_tol.max(eps_len)).powi(2))
        } else {
            normal
        }
    };
    // Keep the grid for well-scaled coordinates. A full point tree was slower
    // on dense intersections. Both paths use the same ordered segment endpoints.
    let max_abs = endpoints().fold(0.0_f64, |v, (x, y)| v.max(x.abs()).max(y.abs()));
    if tol > 0.0 && max_abs / tol < 1e14 {
        let inv_tol = 1.0 / tol;
        let mut grid: FxHashMap<(i64, i64), Vec<usize>> = FxHashMap::default();
        // A planar crossing normally contributes four endpoints to one cell.
        // Grow for sparse inputs, and visit each pair once as its later endpoint arrives.
        grid.reserve(total_pts / 4);
        for (i, p) in endpoints().enumerate() {
            let cx = (p.0 * inv_tol).floor() as i64;
            let cy = (p.1 * inv_tol).floor() as i64;
            for dx_c in -1i64..=1 {
                for dy_c in -1i64..=1 {
                    if let Some(bucket) = grid.get(&(cx + dx_c, cy + dy_c)) {
                        for &j in bucket {
                            let seg = &noded[j / 2];
                            let q = if j % 2 == 0 { seg.a } else { seg.b };
                            let dx = q.0 - p.0;
                            let dy = q.1 - p.1;
                            if dx * dx + dy * dy <= endpoint_tol2(i, j) {
                                uf.union(j, i);
                            }
                        }
                    }
                }
            }
            grid.entry((cx, cy)).or_default().push(i);
        }
        if m > 10000 {
            crate::cad_trace!("topo.endpoints", "cells" => grid.len(), "capacity" => grid.capacity(),
                "segments_bytes" => noded.capacity() * std::mem::size_of::<OpenSeg>(),
                "grid_payload_bytes" => grid.capacity() * std::mem::size_of::<((i64,i64),Vec<usize>)>());
        }
    } else {
        let tree = RTree::bulk_load(endpoints().enumerate()
            .map(|(i, p)| GeomWithData::<[f64; 2], _>::new(p.into(), i)).collect());
        for (i, p) in endpoints().enumerate() {
            for candidate in tree.locate_within_distance(p.into(), tol2) {
                let j = candidate.data;
                let unprotected = protected.is_none();
                #[cfg(test)]
                let unprotected = unprotected && selected_ends.is_none();
                if j > i && (unprotected
                    || rstar::PointDistance::distance_2(candidate, &p.into()) <= endpoint_tol2(i, j))
                {
                    uf.union(i, j);
                }
            }
        }
    }

    let mut pt_node_id = crate::components::first_members(uf);
    let mut node_sums = Vec::with_capacity(m);
    let endpoint = |i: usize| {
        let s = &noded[i / 2];
        if i % 2 == 0 { s.a } else { s.b }
    };
    for (i, (x, y)) in endpoints().enumerate() {
        let root = pt_node_id[i];
        if root == i {
            pt_node_id[i] = node_sums.len();
            node_sums.push((x, y, 1usize, Some(root)));
            continue;
        }
        let nid = pt_node_id[root];
        let (sx, sy, count, exact) = &mut node_sums[nid];
        *sx += x;
        *sy += y;
        *count += 1;
        if endpoint(root) != (x, y) { *exact = None; }
        pt_node_id[i] = nid;
    }

    let nodes: Vec<[f64; 2]> = node_sums
        .into_iter()
        .map(|(sx, sy, cnt, exact)| {
            // Averaging three identical coordinates can move a shared vertex.
            if let Some(root) = exact { return endpoint(root).into(); }
            let inv = 1.0 / cnt as f64;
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
    let mut coincident_edge_layers: FxHashMap<usize, Vec<u32>> = FxHashMap::default();
    let mut edge_origins = EdgeOrigins::default();

    let roundoff = local_roundoff(eps_len);
    let displacement = |id: usize, p: (f64, f64)| {
        let [x, y] = nodes[id];
        (x - p.0).abs().max((y - p.1).abs())
    };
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
        // Store every contributor in canonical node order before merging.
        let source = seg.origin.map(|s| s.oriented(u > v));
        let lid = intern_layer(&seg.layer);
        let seg_is_curved = seg.exact_len > 0.0 || seg.delta_area.abs() > 0.0;
        let endpoint_moved = displacement(u, seg.a) > roundoff || displacement(v, seg.b) > roundoff;
        if endpoint_moved {
            crate::cad_trace!("topo.moved_edge", "roundoff" => roundoff,
                "max_shift" => displacement(u, seg.a).max(displacement(v, seg.b)));
        }
        let prior = edge_index_map.get(&key).copied();
        if let Some(s) = source.filter(|_| endpoint_moved) {
            let movement = loop_measure::ChordMovement::new(seg, nodes[u], nodes[v]);
            edge_origins.moved.entry(prior.unwrap_or(edge_pairs.len()))
                .and_modify(|(_, worst)| worst.include_coincident(movement))
                .or_insert((s.chord, movement));
        }
        if let Some(eid) = prior {
            if let Some(source) = source {
                edge_origins.extra.entry(eid).or_default().push(source);
            }
            let existing = &mut edge_metas[eid];
            // Record disagreement before replacing a straight representative
            // with a curve. Further contributors cannot undo an earlier conflict.
            existing.conflicting_geometry |= existing.src_arc_uv != oriented_arc
                || existing.has_curve != seg_is_curved
                || existing.is_approx != seg.is_approx
                || existing.delta_area_uv != seg.delta_area * dir_sign
                || existing.exact_len != seg.exact_len
                || source.is_none();
            if existing.layer_id != lid {
                let prev_id = existing.layer_id;
                let entry = coincident_edge_layers.entry(eid).or_default();
                if prev_id != MIXED_LAYER_ID && !entry.contains(&prev_id) {
                    entry.push(prev_id);
                }
                if !entry.contains(&lid) {
                    entry.push(lid);
                }
                existing.layer_id = MIXED_LAYER_ID;
            }
            existing.is_approx |= seg.is_approx;
            existing.endpoint_moved |= endpoint_moved;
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
            edge_origins.primary.push(source);
            edge_metas.push(EdgeCurveMeta {
                layer_id: lid,
                delta_area_uv: seg.delta_area * dir_sign,
                exact_len: seg.exact_len,
                has_curve: seg_is_curved,
                is_approx: seg.is_approx,
                endpoint_moved,
                conflicting_geometry: false,
                src_arc_uv: oriented_arc,
            });
        }
    }

    #[cfg(test)]
    if segments.len() <= 128 && noded.len() <= 8192 && crate::cad_trace::is_enabled() {
        crate::cad_trace!("review.nodes", "tol" => tol, "eps_area" => eps_area,
            "input" => segments.iter().map(|s| (s.a, s.b, s.origin)).collect::<Vec<_>>(),
            "split" => noded.iter().map(|s| (s.a, s.b, s.origin)).collect::<Vec<_>>(),
            "vertex" => pt_node_id, "nodes" => nodes, "edges" => edge_pairs);
    }
    // Keep endpoint, edge and half-edge workspaces out of each other's peak.
    drop((noded, pt_node_id, edge_index_map, layer_ci_map));
    // Prune all degree-1 dangles & cut-edges (bridges) before minimal-face traversal.
    let mut alive = prune_dangles_and_bridges(nodes.len(), &edge_pairs);

    // Build flat half-edge DCEL (`he = 2*ke` is `u -> v`, twin `he ^ 1` is `v -> u`).
    let mut alive_count = alive.iter().filter(|&&a| a).count();
    if alive_count < 3 {
        if let Some((_, Err(reason))) = policy.polygon_plane {
            crate::cad_trace!("topo.polygonizer", "used"=>"skipped", "reason"=>reason,
                "stage"=>"pruning", "input_edges"=>segments.len(), "edges"=>alive_count);
        }
        return (Vec::new(), false, budget_reason);
    }
    let mut comp_id = surviving_components(nodes.len(), &edge_pairs, &alive);
    let mut accepted = Vec::new();
    if let Some((scene, height)) = policy.polygon_plane {
        let spline = |i: usize| edge_metas[i].is_approx
            && (!edge_metas[i].has_curve || (edge_metas[i].src_arc_uv.is_none()
                && edge_origins.primary[i].is_some_and(|s| precision.is_some_and(|p| p.keys.contains(&s.chord)))));
        let count = |test: fn(bool, &EdgeCurveMeta) -> bool| edge_metas.iter().enumerate()
            .filter(|(i, m)| alive[*i] && test(spline(*i), m)).count();
        let reason = match height.and_then(|z| polygonize::faces(scene, z, precision, &nodes,
            &edge_pairs, &alive, alive_count, &comp_id, &edge_metas, &edge_origins, &layer_table,
            &coincident_edge_layers, v_layer_id, eps_area, |_, cycle| cycle).map(|faces| (z, faces))) {
            Ok((z, faces)) => {
                crate::cad_trace!("topo.polygonizer", "used"=>"geo-polygonize-core",
                    "edges"=>alive_count, "faces"=>faces.len(), "z"=>z,
                    "input_edges"=>segments.len(), "merged_edges"=>edge_pairs.len(),
                    "moved"=>edge_metas.iter().zip(&alive).filter(|(m, keep)| **keep && m.endpoint_moved).count(),
                    "spline_chords"=>count(|s, _| s),
                    "modified_arcs"=>count(|s, m| !s && m.is_approx && m.has_curve),
                    "arcs"=>count(|s, m| !s && m.has_curve));
                return (faces, false, None);
            }
            Err("cancelled") => return (Vec::new(), false, Some("cancelled".into())),
            Err(reason) => reason,
        };
        let original = alive_count;
        let selected = match polygonize::retry(scene, height, reason, &nodes, &edge_pairs, &comp_id,
            &alive, &edge_origins, &mut accepted, |z, mask, n| {
                polygonize::faces(scene, z, precision, &nodes, &edge_pairs, mask, n, &comp_id,
                    &edge_metas, &edge_origins, &layer_table, &coincident_edge_layers,
                    v_layer_id, eps_area, |root, cycle| (root, cycle))
            }) {
            Ok(ids) => ids,
            Err(reason) => return (Vec::new(), false, Some(reason.into())),
        };
        alive_count -= selected.len();
        crate::cad_trace!("topo.polygonizer", "used"=>if selected.is_empty() { "legacy" }
            else if alive_count == 0 { "geo-polygonize-core" } else { "mixed" },
            "spline_chords"=>count(|s, _| s),
            "modified_arcs"=>count(|s, m| !s && m.is_approx && m.has_curve),
            "moved"=>edge_metas.iter().zip(&alive).filter(|(m, keep)| **keep && m.endpoint_moved).count(),
            "edges"=>original, "input_edges"=>segments.len(), "library_edges"=>selected.len(),
            "legacy_edges"=>alive_count, "faces"=>accepted.len(),
            "merged_edges"=>edge_pairs.len(), "reason"=>reason);
        for id in selected { alive[id] = false; }
        accepted.sort_by_key(|(root, _)| *root);
        if alive_count == 0 {
            return (accepted.into_iter().map(|(_, face)| face).collect(), false, None);
        }
    }
    let num_he = alive_count * 2;
    let mut he_orig: Vec<usize> = Vec::with_capacity(num_he);
    // Each destination is the origin of its twin.
    // The two directed half-edges share the original edge, including its optional arc.
    let mut surviving_edges = Vec::with_capacity(alive_count);
    let mut out_hes: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];

    for (eid, &(u, v)) in edge_pairs.iter().enumerate() {
        if !alive[eid] {
            continue;
        }
        surviving_edges.push(eid);
        let he_uv = he_orig.len();
        let he_vu = he_uv + 1;
        he_orig.push(u);
        he_orig.push(v);
        out_hes[u].push(he_uv);
        out_hes[v].push(he_vu);
    }
    let step_for = |he: usize| {
        let eid = surviving_edges[he / 2];
        edge_metas[eid].step(eid, he & 1 != 0)
    };
    if m > 10000 {
        crate::cad_trace!("topo.half_edges", "alive" => alive_count,
            "metadata_bytes" => edge_metas.capacity() * std::mem::size_of::<EdgeCurveMeta>(),
            "edge_index_bytes" => surviving_edges.capacity() * std::mem::size_of::<usize>(),
            "endpoint_bytes" => he_orig.capacity() * std::mem::size_of::<usize>());
    }
    drop(alive);
    // Sort outgoing half-edges CCW at each branch
    // and precompute O(1) `next_he[in_he]` jump table (eliminating `iter().position()` inside face walk).
    let mut next_he: Vec<usize> = vec![usize::MAX; num_he];
    for (v, hes) in out_hes.iter_mut().enumerate() {
        if hes.len() < 2 {
            continue;
        }
        let pv = nodes[v];
        hes.sort_unstable_by(|&ha, &hb| {
            let pa = nodes[he_orig[ha ^ 1]];
            let pb = nodes[he_orig[hb ^ 1]];
            cmp_polar_dir(pv, pa, pb).then_with(|| ha.cmp(&hb))
        });
        let deg = hes.len();
        for pos in 0..deg {
            let twin_in = hes[pos] ^ 1;
            let next_out = hes[if pos == 0 { deg - 1 } else { pos - 1 }];
            next_he[twin_in] = next_out;
        }
    }

    let max_cycle_steps: usize = (edge_pairs.len() * 2 + 1).clamp(8192, 500_000);
    drop(edge_pairs);
    let mut cycles: Vec<StitchedCycleLocal> = Vec::new();
    let mut step_truncated = false;

    // The first member owns the dense ID. Isolated nodes have no half-edges.
    let mut comp_nodes: Vec<Vec<usize>> = Vec::new();
    let mut comp_eulerian: Vec<bool> = Vec::new();
    for (node, outgoing) in out_hes.iter().enumerate() {
        if outgoing.is_empty() {
            comp_id[node] = usize::MAX;
            continue;
        }
        let first = comp_id[node];
        if first == node {
            comp_id[node] = comp_nodes.len();
            comp_nodes.push(Vec::new());
            comp_eulerian.push(true);
        }
        let cid = comp_id[first];
        comp_id[node] = cid;
        comp_nodes[cid].push(node);
        comp_eulerian[cid] &= outgoing.len() % 2 == 0;
    }

    struct RawPlanarFace {
        comp: usize,
        hes: Vec<usize>,
        signed_area: f64,
    }
    let mut raw_faces: Vec<RawPlanarFace> = Vec::new();

    for start_he in 0..num_he {
        if next_he[start_he] == usize::MAX {
            continue;
        }
        let mut cur = start_he;
        let mut hes: Vec<usize> = Vec::new();
        let mut closed = false;
        let mut hit_cap = true;
        for _step in 0..max_cycle_steps {
            // Each directed edge belongs to one walk. Consume its successor.
            let nxt = std::mem::replace(&mut next_he[cur], usize::MAX);
            if nxt == usize::MAX {
                hit_cap = false;
                break;
            }
            hes.push(cur);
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
            // Apply analytic corrections only to bounded, decomposed chord walks.
            let signed_area = signed_walk_area(hes.iter().map(|&he| nodes[he_orig[he]]));
            #[cfg(test)]
            if segments.len() <= 128 && signed_area > 0. && signed_area <= eps_area {
                crate::cad_trace!("review.small_face", "area" => signed_area, "threshold" => eps_area);
            }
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

    #[cfg(test)]
    if segments.len() <= 128 && m <= 8192 && crate::cad_trace::is_enabled() {
        crate::cad_trace!("review.faces", "walks" => raw_faces.iter().map(|face|
            (face.signed_area, face.hes.iter().map(|&he| he_orig[he]).collect::<Vec<_>>())
        ).collect::<Vec<_>>());
    }
    let minimal_faces_only = policy.minimal;
    let mut faces_by_comp: Vec<Vec<usize>> = vec![Vec::new(); comp_eulerian.len()];
    for (fid, rf) in raw_faces.iter().enumerate() {
        faces_by_comp[rf.comp].push(fid);
    }

    let mut seen_stamp: Vec<u32> = vec![0u32; nodes.len()];
    let mut cur_stamp: u32 = 0;
    let mut scratch_nodes: Vec<usize> = Vec::new();
    let mut scratch_steps: Vec<FaceEdgeStep> = Vec::new();
    let mut emit_walk = |walk: &[usize], reverse: bool, cycles: &mut Vec<StitchedCycleLocal>,
                         seen: &mut [u32], stamp: &mut u32| {
        scratch_nodes.clear();
        scratch_steps.clear();
        scratch_nodes.reserve(walk.len());
        scratch_steps.reserve(walk.len());
        let mut push = |he: usize| {
            scratch_nodes.push(he_orig[he]);
            scratch_steps.push(step_for(he));
        };
        if reverse {
            for &he in walk.iter().rev() { push(he ^ 1); }
        } else {
            for &he in walk { push(he); }
        }
        decompose_face_at_pinch_vertices(
            &scratch_nodes, &scratch_steps, &nodes, &layer_table, &coincident_edge_layers,
            &edge_origins, v_layer_id, eps_area, seen, stamp, cycles,
        );
    };
    // Component-local face IDs are shared by the dual graph and hole checks.
    // Reuse the walk table. Unvisited entries can survive a truncated walk.
    let mut he_to_face = next_he;
    if step_truncated {
        he_to_face.fill(usize::MAX);
    }
    let mut outer_edge: Vec<bool> = Vec::new();
    let mut partition_edge: Vec<bool> = Vec::new();
    let mut p_deg: Vec<usize> = Vec::new();
    let mut dfs_stack: Vec<usize> = Vec::new();

    let mut accepted = accepted.into_iter().peekable();
    for (cid, fids) in faces_by_comp.iter().enumerate() {
        while accepted.peek().is_some_and(|(root, _)| *root < comp_nodes[cid][0]) {
            cycles.push(accepted.next().unwrap().1);
        }
        if fids.is_empty() {
            continue;
        }
        let exterior = if minimal_faces_only {
            None
        } else {
            let mut negative = fids
                .iter()
                .copied()
                .filter(|&fid| raw_faces[fid].signed_area < -eps_area);
            negative.next().filter(|_| negative.next().is_none())
        };
        if let Some(f_inf) = exterior {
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
                touched_part = polygonize::partitions(
                    &nodes, comp_nodes[cid].iter().copied(), &out_hes, |he| he_orig[he ^ 1],
                    |ke| outer_edge[ke], &mut partition_edge,
                );
                for &ke in &touched_part {
                    p_deg[he_orig[ke * 2]] += 1;
                    p_deg[he_orig[ke * 2 + 1]] += 1;
                }
                let all_even_res = comp_nodes[cid].iter().all(|&nid| {
                    let d = out_hes[nid].len();
                    let pd = p_deg[nid];
                    d >= pd && (d - pd) % 2 == 0
                });
                if all_even_res {
                    let mut active_nodes = comp_nodes[cid]
                        .iter()
                        .copied()
                        .filter(|&nid| out_hes[nid].len() > p_deg[nid]);
                    if let Some(root) = active_nodes.next() {
                        let active_count = 1 + active_nodes.count();
                        cur_stamp = cur_stamp.wrapping_add(1);
                        if cur_stamp == 0 {
                            seen_stamp.fill(0);
                            cur_stamp = 1;
                        }
                        let st_mark = cur_stamp;
                        dfs_stack.push(root);
                        seen_stamp[root] = st_mark;
                        let mut seen_cnt = 1usize;
                        while let Some(cur) = dfs_stack.pop() {
                            for &he in &out_hes[cur] {
                                let w = he_orig[he ^ 1];
                                if !partition_edge[he >> 1] && seen_stamp[w] != st_mark {
                                    seen_stamp[w] = st_mark;
                                    seen_cnt += 1;
                                    dfs_stack.push(w);
                                }
                            }
                        }
                        residual_eulerian = seen_cnt == active_count;
                    }
                }
                for &ke in &touched_part {
                    p_deg[he_orig[ke * 2]] = 0;
                    p_deg[he_orig[ke * 2 + 1]] = 0;
                }
            }

            if residual_eulerian {
                use petgraph::{algo::dijkstra, graph::{NodeIndex, UnGraph}};
                // A half-edge belongs to just one component. Local IDs avoid
                // allocating a separate index for every face in the drawing.
                let mut dual = UnGraph::<(), u8, usize>::with_capacity(fids.len(), fids.len());
                for &fid in fids {
                    let id = dual.add_node(()).index();
                    for &he in &raw_faces[fid].hes {
                        he_to_face[he] = id;
                    }
                }
                let face = |fid: usize| NodeIndex::<usize>::new(he_to_face[raw_faces[fid].hes[0]]);
                let exterior = face(f_inf);
                // A tessellated boundary can contribute thousands of parallel
                // arcs. Retain the cheapest crossing for each adjacent pair.
                let mut costs = vec![u8::MAX; fids.len()];
                let mut neighbors = Vec::new();
                for &fid in fids {
                    let a = face(fid);
                    for &he in &raw_faces[fid].hes {
                        let other = he_to_face[he ^ 1];
                        if other == usize::MAX || a.index() >= other {
                            continue;
                        }
                        let b = NodeIndex::new(other);
                        let free = !touched_part.is_empty() && a != exterior && b != exterior
                            && partition_edge[he >> 1];
                        if costs[other] == u8::MAX {
                            neighbors.push(other);
                        }
                        costs[other] = costs[other].min(u8::from(!free));
                    }
                    for other in neighbors.drain(..) {
                        dual.add_edge(a, NodeIndex::new(other), costs[other]);
                        costs[other] = u8::MAX;
                    }
                }
                drop((costs, neighbors));
                let distance = dijkstra(&dual, exterior, None, |edge| usize::from(*edge.weight()));
                crate::cad_trace!("topo.dual", "faces" => fids.len(), "edges" => dual.edge_count(),
                    "reached" => distance.len(), "partitions" => touched_part.len());
                drop(dual);
                let depth = |fid: usize| distance.get(&face(fid)).copied();
                // An intersection cell of crossing strokes can have the same
                // dual depth as a pinched hole. Check the directed source
                // intervals across the four surviving rays of each crossing.
                let crosses = |node: usize| {
                    let [a, b, c, d] = out_hes[node].as_slice() else { return false };
                    edge_origins.crosses([*a, *b, *c, *d].map(|he| 2 * surviving_edges[he / 2] + he % 2))
                };
                // A single pinch selects shell emission for the component.
                let has_even_hole = fids.iter().any(|&fid| {
                    raw_faces[fid].signed_area > eps_area
                        && depth(fid).is_some_and(|d| d >= 2 && d % 2 == 0)
                        && !raw_faces[fid].hes.iter().any(|&he| crosses(he_orig[he]))
                });
                if has_even_hole {
                    #[cfg(test)]
                    crate::cad_trace!("review.holes", "bounded" => fids.len() - 1,
                        "depths" => fids.iter().map(|&id| depth(id)).collect::<Vec<_>>());
                    // Component with pinched/kissing hole(s) at even dual depth (`V6-11`, `HV6-04`, `ADV61-13`):
                    // Emit the reversed outer shell, holes and inner islands.
                    emit_walk(&raw_faces[f_inf].hes, true, &mut cycles, &mut seen_stamp, &mut cur_stamp);
                    for &fid in fids {
                        let Some(dual_depth) = depth(fid).filter(|&d| d >= 2) else { continue };
                        if raw_faces[fid].signed_area > eps_area {
                            let rf_hes = &raw_faces[fid].hes;
                            // The shell already includes isolated overlaps. Keep
                            // cells with nested or partition neighbors unchanged.
                            if dual_depth == 2
                                && rf_hes.iter().all(|&he| distance.get(&NodeIndex::new(he_to_face[he ^ 1])) == Some(&1))
                            {
                                let mut hits = rf_hes.iter().map(|&he| he_orig[he]).filter(|&v| crosses(v));
                                if hits.next().is_some_and(|first| hits.any(|v| v != first)) {
                                    continue;
                                }
                            }
                            let first = cycles.len();
                            emit_walk(rf_hes, false, &mut cycles, &mut seen_stamp, &mut cur_stamp);
                            if dual_depth % 2 == 0 {
                                for cycle in &mut cycles[first..] {
                                    cycle.origins.touching_hole = Some(Box::new(TouchingHole {
                                        depth: dual_depth,
                                        sample: cycle.origins.edges.first().map(|&(_, edge)| edge),
                                        from_duplicate: false,
                                    }));
                                }
                            }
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
                emit_walk(&rf.hes, false, &mut cycles, &mut seen_stamp, &mut cur_stamp);
            }
        }
    }
    cycles.extend(accepted.map(|(_, face)| face));
    crate::cad_trace!(
        "topo.planar_stitch",
        "input_segments" => segments.len(),
        "noded_segments" => m,
        "cycles" => cycles.len(),
        "truncated" => step_truncated,
        "eulerian_components" => comp_eulerian.iter().filter(|&&e| e).count()
    );
    (cycles, step_truncated, budget_reason)
}

#[inline]
fn closest_point_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    crate::nearest_segment_point(p.into(), a.into(), b.into(), f64::MIN_POSITIVE).into()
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

    let ep_tree = RTree::bulk_load(eps.iter().enumerate()
        .map(|(idx, &p)| GeomWithData::new([p.0, p.1], idx))
        .collect());
    let seg_items = segments.iter().enumerate()
        .map(|(i, s)| GeomWithData::new(
            rstar::primitives::Line::<[f64; 2]>::new(s.a.into(), s.b.into()), i,
        ))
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

    // Helper: reject 180-degree parallel foldback endcap welds between two parallel open segments
    // (e.g., double-line wall tracks separated by wall thickness <= gap_tol).
    // Applied uniformly across Pass 2 (connected-endpoint snap), Pass 3 (dangling-to-dangling),
    // and Pass 4 (T-junction projection) so nearby unrelated branch walls cannot distort gaps (#6.21).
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

    let mut new_eps = eps.clone();
    let mut snapped_to_conn = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_conn_d = gap_tol;
        let mut best_conn_pt: Option<(f64, f64)> = None;
        let mut best_dangling_d = f64::INFINITY;
        let sa = &segments[si];
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si {
                continue;
            }
            let q = eps[oj];
            let d = (p.0 - q.0).hypot(p.1 - q.1);
            if d > gap_tol || is_parallel_foldback(si, oj / 2, p, q) {
                continue;
            }
            if connected[oj] {
                // Never snap an endpoint of segment `si` back onto its own interior (e.g. a
                // T-junction branch sitting on `si`): that truncates `si` instead of closing a gap.
                let proj = closest_point_on_segment(q, sa.a, sa.b);
                if (q.0 - proj.0).hypot(q.1 - proj.1) <= conn_tol {
                    continue;
                }
                if d <= best_conn_d {
                    best_conn_d = d;
                    best_conn_pt = Some(q);
                }
            } else if d < best_dangling_d {
                best_dangling_d = d;
            }
        }
        // Only snap to an already-connected endpoint if it is strictly closer than any valid
        // dangling partner; otherwise defer to Pass 3 so dangling gap pairs weld cleanly (#6.21).
        if let Some(q) = best_conn_pt {
            if best_conn_d + conn_tol < best_dangling_d {
                new_eps[ei] = q;
                snapped_to_conn[ei] = true;
            }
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
                origin: seg.origin,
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
    let eps_len = local_length_tolerance(diag);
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
        FacePolicy::default(),
        None,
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
/// Each segment is `(a_world, b_world, is_tagged)`; returns `((ccw_world_ring, tagged_edge_count), abort_or_truncation_reason)`.
pub(crate) fn extract_minimal_faces_with_tag_checked(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> (Vec<(Vec<[f64; 2]>, usize)>, Option<String>) {
    if segs_world.len() < 3 {
        return (Vec::new(), None);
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
        return (Vec::new(), None);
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
        return (Vec::new(), None);
    }
    let (cycles, trunc, budget) = extract_cycles_from_open_segments_local_with_limits(
        &wrapped,
        snap_tol.max(eps_len),
        eps_len,
        eps_area,
        Some(noding_budget_ms()),
        2_000_000,
        None,
        FacePolicy { minimal: true, ..Default::default() },
        None,
    );
    let reason = budget.or_else(|| trunc.then(|| "loop_cycle_step_limit_reached".to_string()));
    let faces = cycles
        .into_iter()
        .map(|c| {
            let world_pts = c.pts.into_iter().map(|[x, y]| [x + ox, y + oy]).collect();
            (world_pts, c.tagged_edge_count)
        })
        .collect();
    (faces, reason)
}

#[allow(dead_code)]
pub(crate) fn extract_minimal_faces_with_tag(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> Vec<(Vec<[f64; 2]>, usize)> {
    extract_minimal_faces_with_tag_checked(segs_world, snap_tol, min_seg_len).0
}

/// Candidate contour signature (cyclic shift + orientation CW/CCW invariant,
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
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    for p in crate::topology::canonical_traversal(n, true, |i| q[i], |i| q[n - 1 - i]) {
        hasher.update(&p[0].to_le_bytes());
        hasher.update(&p[1].to_le_bytes());
    }
    (hasher.digest128(), n)
}

pub(crate) type LoopOverlaySummary = CachedAllLoops;

fn partition_disjoint_bbox_components(bboxes: &[[f64; 4]], pad_rel: f64) -> Vec<Vec<usize>> {
    partition_by_bounds(bboxes.len(), pad_rel, |i| bboxes[i])
}

/// Keep the compressed sweep for large chains and dense cliques. The
/// small case has bounded pair count and needs no event or index buffers.
fn partition_by_bounds(
    n: usize, pad_rel: f64, bbox: impl Fn(usize) -> [f64; 4],
) -> Vec<Vec<usize>> {
    crate::components::groups(bounds_components(n, pad_rel, bbox))
}

fn bounds_components(
    n: usize, pad_rel: f64, bbox: impl Fn(usize) -> [f64; 4],
) -> UnionFind {
    let mut sets = UnionFind::new(n);
    if n < 2 {
        return sets;
    }
    let expanded: Vec<[f64; 4]> = (0..n)
        .map(|i| {
            let b = bbox(i);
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
                sets: &mut UnionFind,
            ) -> (f64, usize) {
                let mut best = (f64::NEG_INFINITY, 0usize);
                let node = seg[u];
                if node.cover_x1 >= cur_x0 {
                    sets.union(cur_id, node.cover_id);
                    if node.cover_x1 > best.0 {
                        best = (node.cover_x1, node.cover_id);
                    }
                }
                if node.merged_x1 >= cur_x0 {
                    sets.union(cur_id, node.merged_id);
                    if node.merged_x1 > best.0 {
                        best = (node.merged_x1, node.merged_id);
                    }
                }
                if nl < nr {
                    let mid = (nl + nr) >> 1;
                    for (c, cl, cr) in [(u << 1, nl, mid), ((u << 1) | 1, mid + 1, nr)] {
                        if seg[c].dirty {
                            let cb = collect_and_merge_dirty(
                                c, cl, cr, cur_id, cur_x0, seg, sets,
                            );
                            if cb.0 > best.0 {
                                best = cb;
                            }
                        } else if seg[c].merged_x1 >= cur_x0 {
                            sets.union(cur_id, seg[c].merged_id);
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
                sets: &mut UnionFind,
            ) {
                if seg[u].cover_x1 >= cur_x0 {
                    sets.union(cur_id, seg[u].cover_id);
                }
                if ql <= nl && nr <= qr {
                    if seg[u].merged_x1 >= cur_x0 {
                        sets.union(cur_id, seg[u].merged_id);
                    }
                    if seg[u].dirty {
                        let _ = collect_and_merge_dirty(
                            u, nl, nr, cur_id, cur_x0, seg, sets,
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
                        u << 1, nl, mid, ql, qr, cur_id, cur_x0, cur_x1, seg, sets,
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
                        sets,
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
                    &mut sets,
                );
            }
        }
    } else {
        use rstar::Envelope;
        let envelope = |[x, y, u, v]: [f64; 4]| AABB::from_corners([x, y], [u, v]);
        for (i, &b) in expanded.iter().enumerate() {
            let bounds = envelope(b);
            for (j, &other) in expanded[..i].iter().enumerate() {
                if bounds.intersects(&envelope(other)) {
                    sets.union(i, j);
                }
            }
        }
    }

    sets
}

/// Share the solver between components but recompute its coordinate adapter.
/// The input is moved for generated curves and borrowed for entity geometry.
fn overlay_components(
    rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
) -> (f64, usize) {
    solve_components(rings, style, |_, _| {})
}

/// Keep the solver's opposite windings for shells and holes. Move output
/// buffers into the drawing or clipping pass, restoring world coordinates.
pub(crate) fn hatch_fill_paths(
    rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
) -> Vec<Vec<[f64; 2]>> {
    let mut out = Vec::new();
    solve_components(rings, style, |bb, shapes| {
        for mut ring in shapes.into_iter().flatten() {
            for [x, y] in &mut ring {
                *x += bb[0];
                *y += bb[1];
            }
            out.push(ring);
        }
    });
    out
}

fn solve_components(
    mut rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
    mut emit: impl FnMut([f64; 4], Vec<Vec<Vec<[f64; 2]>>>),
) -> (f64, usize) {
    use acadrust::entities::HatchStyleType;
    let mut boxes = Vec::with_capacity(rings.len());
    rings.retain(|ring| {
        if let Some(b) = bbox_from_points(ring) {
            boxes.push(b);
            true
        } else {
            false
        }
    });
    let mut total = 0.;
    let mut count = 0;
    let mut solver = FloatOverlay::<[f64; 2], i64>::new_empty(Default::default(), Default::default(), 0);
    for group in partition_disjoint_bbox_components(&boxes, 1e-4) {
        let bb = group.iter().map(|&i| boxes[i]).reduce(union_box).unwrap();
        let mut local = Vec::with_capacity(group.len());
        for i in group {
            let mut pts = std::mem::take(&mut rings[i]);
            if bb[0] != 0. || bb[1] != 0. {
                for [x, y] in pts.to_mut() {
                    *x -= bb[0];
                    *y -= bb[1];
                }
            }
            if style != HatchStyleType::Normal && contour_signed_area(&pts) < 0. {
                pts.to_mut().reverse();
            }
            local.push(pts);
        }
        let shapes = match style {
            HatchStyleType::Normal | HatchStyleType::Ignore => {
                crate::cad_trace!("area.component_buffers",
                    "rings" => local.len(),
                    "borrowed_points" => local.iter().filter(|r| matches!(r, std::borrow::Cow::Borrowed(_)))
                        .map(|r| r.len()).sum::<usize>());
                let paths: Vec<&[_]> = local.iter().map(|r| r.as_ref()).collect();
                solver.reinit_with_subj(&paths);
                let rule = if style == HatchStyleType::Normal { FillRule::EvenOdd } else { FillRule::NonZero };
                solver.overlay(OverlayRule::Subject, rule)
            }
            HatchStyleType::Outer => {
                let eps = (bb[2] - bb[0]).hypot(bb[3] - bb[1]) * 1e-6;
                let mut ring_buffer = RingBuffer::default();
                let nodes: Vec<_> = local.into_iter().filter_map(|pts| {
                    let b = bbox_from_points(&pts)?;
                    let (tol, floor) = ring_tolerances(b, eps);
                    let area = contour_signed_area(&pts).abs();
                    (area.is_finite() && area > floor).then(|| {
                        ContourNode::from_ring(pts.into_owned(), b, area, None, tol, &mut ring_buffer)
                    })
                }).collect();
                let depths = compute_strict_containment_depths(&nodes, eps)
                    .expect("straight hatch rings have no unresolved curved boundaries");
                let mut layers = [Vec::new(), Vec::new()];
                for (node, depth) in nodes.into_iter().zip(depths) {
                    if let Some(layer) = layers.get_mut(depth) {
                        layer.push(node.pts);
                    }
                }
                if layers[0].is_empty() {
                    continue;
                }
                solver.reinit_with_subj_and_clip(&layers[0], &layers[1]);
                solver.overlay(OverlayRule::Difference, FillRule::NonZero)
            }
        };
        total += shapes_net_area_local(&shapes);
        count += shapes.len();
        emit(bb, shapes);
    }
    (total, count)
}

#[derive(Clone)]
struct ContourNode {
    input: usize,
    origin_mag: f64,
    spline_partition: Option<usize>,
    sampled_bound: Option<Result<f64, &'static str>>,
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
    #[cfg(test)]
    fn new(
        pts: Vec<[f64; 2]>,
        bbox: [f64; 4],
        area: f64,
        arc: Option<crate::transform::ProjectedArc>,
        eps: f64,
    ) -> Self {
        Self::from_ring(pts, bbox, area, arc, eps, &mut RingBuffer::default())
    }

    fn from_ring(
        pts: Vec<[f64; 2]>,
        bbox: [f64; 4],
        area: f64,
        arc: Option<crate::transform::ProjectedArc>,
        eps: f64,
        buffer: &mut RingBuffer,
    ) -> Self {
        let orientation = buffer.strict_orientation(&pts);
        let is_convex = orientation.is_some();
        let convex_ccw = orientation == Some(geo::Orientation::CounterClockwise);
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
            input: 0,
            origin_mag: 0.0,
            spline_partition: None,
            sampled_bound: None,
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
fn indexed_point_test(
    p: [f64; 2],
    outer: &ContourNode,
    tree: &EdgeRTree,
    eps: f64,
) -> bool {
    use std::ops::ControlFlow;
    let [px, py] = p;
    if px < outer.bbox[0] - eps || px > outer.bbox[2] + eps
        || py < outer.bbox[1] - eps || py > outer.bbox[3] + eps
    {
        return false;
    }
    // Query the shorter horizontal ray. The complementary half-open
    // comparison assigns vertex hits to the same side in both directions.
    let left = px - outer.bbox[0] < outer.bbox[2] - px;
    let (lo, hi) = if left { (outer.bbox[0], px) } else { (px, outer.bbox[2]) };
    let env = AABB::from_corners([lo - eps, py - eps], [hi + eps, py + eps]);
    let mut inside = false;
    let on_edge = tree.locate_in_envelope_intersecting_int(env, |cand| {
        let idx = cand.data;
        let a = outer.pts[idx];
        let b = outer.pts[if idx + 1 == outer.pts.len() { 0 } else { idx + 1 }];
        let Some(crosses) = ring_edge_crosses(p, a, b, eps, left) else {
            return ControlFlow::Break(());
        };
        inside ^= crosses;
        ControlFlow::Continue(())
    });
    on_edge.is_break() || inside
}

#[inline]
fn point_in_or_on_polygon_fast(
    p: [f64; 2],
    outer: &ContourNode,
    eps: f64,
    tree: Option<&EdgeRTree>,
) -> bool {
    match tree {
        Some(t) => indexed_point_test(p, outer, t, eps),
        None => point_in_or_on_polygon(p, &outer.pts, eps),
    }
}

/// True iff point `p` lies strictly inside `poly` OR within `eps` of its boundary (single pass).
fn point_in_or_on_polygon(p: [f64; 2], poly: &[[f64; 2]], eps: f64) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut a = poly[n - 1];
    for &b in poly {
        let Some(crosses) = ring_edge_crosses(p, a, b, eps, false) else {
            return true;
        };
        inside ^= crosses;
        a = b;
    }
    inside
}

#[inline]
fn in_convex_halfspaces<const STRICT: bool>(p: [f64; 2], outer: &ContourNode) -> bool {
    let n = outer.pts.len();
    let mut a = outer.pts[n - 1];
    for &b in &outer.pts {
        let l = (b[0] - a[0]) * (p[1] - a[1]);
        let r = (b[1] - a[1]) * (p[0] - a[0]);
        let inward = if outer.convex_ccw { l - r } else { r - l };
        if !inward.is_finite() || inward < 0.0
            || (STRICT && inward <= 8.0 * f64::EPSILON * (l.abs() + r.abs()))
        {
            return false;
        }
        a = b;
    }
    true
}

/// A segment outside a supporting line cannot cross the interior of a convex face.
/// Shared vertices are exact in the noded graph. For other points require a
/// rounding margin, leaving ambiguous intersections to the overlay solver.
fn outside_convex_face(a: [f64; 2], b: [f64; 2], face: &ContourNode) -> bool {
    let mut u = face.pts[face.pts.len() - 1];
    for &v in &face.pts {
        let separated = |p: [f64; 2]| {
            if p == u || p == v {
                return true;
            }
            let left = (v[0] - u[0]) * (p[1] - u[1]);
            let right = (v[1] - u[1]) * (p[0] - u[0]);
            let cross = if face.convex_ccw { left - right } else { right - left };
            cross < -8.0 * f64::EPSILON * (left.abs() + right.abs())
        };
        if separated(a) && separated(b) {
            return true;
        }
        u = v;
    }
    false
}

/// True iff `inner` is strictly contained within `outer` (allowing shared/touching boundaries
/// inward, NEVER partial overlap sticking outside `outer`). Uses O(1) axis-aligned rect,
/// exact Jordan Curve Theorem zero-edge-intersection, and exact convex half-space certificates
/// before measuring the uncovered area with a reusable single-threaded overlay.
fn polygon_strictly_contained_in_with_tree(
    inner: &ContourNode,
    outer: &ContourNode,
    eps: f64,
    outer_edge_tree: Option<&EdgeRTree>,
    overlay: &mut FloatOverlay<[f64; 2], i64>,
) -> bool {
    if outer.area <= inner.area {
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
        use geo::Intersects;
        let rect = geo::Rect::new([min_x, min_y], [max_x, max_y]);
        let env = AABB::from_corners([min_x, min_y], [max_x, max_y]);
        let n = outer.pts.len();
        tree.locate_in_envelope_intersecting_int(env, |cand| {
            let idx = cand.data;
            let a = outer.pts[idx];
            let b = outer.pts[if idx + 1 == n { 0 } else { idx + 1 }];
            if rect.intersects(&geo::Line::new(a, b)) {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }).is_break()
    } else {
        polygon_edges_intersect_bbox(&outer.pts, [min_x, min_y, max_x, max_y])
    };
    if !boundary_near {
        return inner
            .pts
            .first()
            .is_some_and(|&p0| point_in_or_on_polygon_fast(p0, outer, eps, outer_edge_tree));
    }

    let any_nearby_edge = |test: &dyn Fn(usize) -> bool| {
        if let Some(tree) = outer_edge_tree {
            let env = AABB::from_corners([min_x, min_y], [max_x, max_y]);
            tree.locate_in_envelope_intersecting_int(env, |e| {
                if test(e.data) {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            }).is_break()
        } else {
            (0..outer.pts.len()).any(test)
        }
    };

    // An inscribed display chord can hide a protruding cap. A straight
    // boundary entering the open unit disk rules out containment. Only
    // allow world-coordinate + change-of-basis roundoff, not the drafting gap.
    if let Some(arc) = inner.support().filter(|_| !outer.is_curved) {
        use geo::{Distance, Euclidean};
        use nalgebra::{Matrix2, Vector2};
        let axes = Matrix2::new(arc.u.0, arc.v.0, arc.u.1, arc.v.1);
        if let Some(inv) = axes.try_inverse() {
            let coord_mag = inner.origin_mag.max(outer.origin_mag)
                + arc.center.0.hypot(arc.center.1)
                + axes.norm();
            let margin = 8192. * f64::EPSILON * coord_mag * inv.norm();
            let local = |[x, y]: [f64; 2]| {
                let p = inv * Vector2::new(x - arc.center.0, y - arc.center.1);
                geo::Coord { x: p.x, y: p.y }
            };
            if margin < 0.5 && any_nearby_edge(&|i| {
                let a = local(outer.pts[i]);
                let b = local(outer.pts[(i + 1) % outer.pts.len()]);
                Euclidean.distance(&geo::Point::new(0., 0.), &geo::Line::new(a, b)) < 1. - margin
            }) {
                crate::cad_trace!("area.conic_boundary_crossing",
                    "inner" => inner.input, "outer" => outer.input, "unit_margin" => margin);
                return false;
            }
            if margin < 0.5 {
                return point_in_or_on_polygon_fast(arc.center.into(), outer, 0., outer_edge_tree);
            }
        }
    }

    // Boundary-touching/crossing candidate: reject outside vertices before overlay.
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
            .all(|&p| in_convex_halfspaces::<false>(p, outer))
    {
        return true;
    }

    // Adjacent faces in a planar subdivision often share every vertex. If
    // no outer edge can enter the convex interior, parity is constant there.
    let allowance = inner.area * CONTAINMENT_ALLOWANCE;
    if inner.is_convex && inner.pts.len() <= 16 {
        let clear = |i: usize| outside_convex_face(
            outer.pts[i], outer.pts[(i + 1) % outer.pts.len()], inner,
        );
        let separated = !any_nearby_edge(&|i| !clear(i));
        if separated && contour_signed_area(&inner.pts).abs() > allowance {
            let p = polygon_centroid(&inner.pts);
            if in_convex_halfspaces::<true>(p, inner) {
                // Every outer edge was separated from the open interior.
                // The graph's snap tolerance may exceed this face's width.
                // Use parity at the certified interior witness without snapping.
                return point_in_or_on_polygon_fast(p, outer, 0.0, outer_edge_tree);
            }
        }
    }
    // CAD arc/chord drafting rounding can leave a microscopic sliver (e.g. 1e-7) of an inner hole
    // outside a shared curved boundary; accept containment iff `Area(inner \ outer) <= 1e-4 * inner.area`
    // (all vertices were already verified within `eps` of `outer` above).
    overlay.reinit_with_subj_and_clip(&inner.pts, &outer.pts);
    let diff_shapes = overlay.overlay(OverlayRule::Difference, FillRule::EvenOdd);
    shapes_net_area_local(&diff_shapes) <= allowance
}

/// Compute longest-path nesting depth in the strict-containment DAG for a set of local contours:
/// `depth(i) = 0` if no contour strictly contains `i`, else `1 + max_{j strictly contains i} depth(j)`.
/// Overlapping outer contours both have `depth = 0`; a hole inside their intersection has `depth = 1`.
fn compute_strict_containment_depths(nodes: &[ContourNode], eps: f64) -> Option<Vec<usize>> {
    compute_strict_containment_depths_budgeted(nodes, eps, None)
}

fn compute_strict_containment_depths_budgeted(
    nodes: &[ContourNode],
    eps: f64,
    loop_budget: Option<&overlay_budget::LoopWorkBudget>,
) -> Option<Vec<usize>> {
    let k = nodes.len();
    if k == 0 {
        return Some(Vec::new());
    }
    if let Some(lb) = loop_budget {
        if !lb.charge_work(k as u64, "containment_nesting") {
            return None;
        }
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
    struct PossibleParent([f64; 4], f64);
    impl rstar::SelectionFunction<GeomWithData<Rectangle<[f64; 2]>, usize>> for PossibleParent {
        fn should_unpack_parent(&self, env: &AABB<[f64; 2]>) -> bool {
            let [x0, y0] = env.lower();
            let [x1, y1] = env.upper();
            bbox_contained_in(self.0, [x0, y0, x1, y1], self.1)
        }
    }
    let mut cands: Vec<usize> = Vec::new();
    let mut overlay = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
    let mut candidates = 0usize;
    let mut tested = 0usize;
    let mut visits = 0usize;
    for (rank, &i) in order.iter().enumerate() {
        if rank > 0 && rank % 10000 == 0 {
            crate::cad_trace!("area.nesting_progress", "done" => rank, "total" => k,
                "visits" => visits, "candidates" => candidates, "tested" => tested);
        }
        let bi = nodes[i].bbox;
        let area_i = nodes[i].area;
        cands.clear();
        let mut step_visits = 0u64;
        for cand in tree.locate_with_selection_function(PossibleParent(bi, eps)) {
            visits += 1;
            step_visits += 1;
            let j = cand.data;
            if j != i && nodes[j].area > area_i && bbox_contained_in(bi, nodes[j].bbox, eps) {
                cands.push(j);
            }
        }
        if let Some(lb) = loop_budget {
            if step_visits > 0 && !lb.charge_work(step_visits, "containment_nesting") {
                return None;
            }
        }
        candidates += cands.len();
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
            tested += 1;
            if let Some(lb) = loop_budget {
                let test_cost = if nodes[j].is_axis_aligned_rect {
                    4
                } else {
                    ((nodes[i].pts.len() + nodes[j].pts.len()) as u64 / 2).max(8)
                };
                if !lb.charge_work(test_cost, "containment_nesting") {
                    return None;
                }
            }
            if !nodes[j].is_axis_aligned_rect
                && nodes[j].pts.len() >= 16
                && outer_edge_trees[j].is_none()
            {
                outer_edge_trees[j] = Some(build_polygon_edge_rtree(&nodes[j].pts));
            }
            // An overlay's uncovered-area allowance can exceed the entire
            // annulus. A failed containment proof is not proof of overlap.
            let origin_mag = nodes[i].origin_mag.max(nodes[j].origin_mag);
            let contains = match (nodes[i].support(), nodes[j].support()) {
                (Some(a), Some(b)) => contour_identity::inside_conic(
                    a, b, area_i, nodes[j].area, origin_mag,
                )?,
                (None, Some(b)) if !nodes[i].is_curved => contour_identity::contains_polygon(
                    b, &nodes[i].pts, area_i, nodes[j].area, origin_mag,
                )?,
                _ if nodes[j].area <= area_i * (1. + CONTAINMENT_ALLOWANCE) => {
                    narrow_containment(&nodes[i], &nodes[j])?
                }
                _ => polygon_strictly_contained_in_with_tree(
                    &nodes[i], &nodes[j], eps, outer_edge_trees[j].as_ref(), &mut overlay,
                ),
            };
            if contains {
                depths[i] = depths[j] + 1;
                break;
            }
        }
    }
    Some(depths)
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
            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some(0.5 * a.sweep.abs() * a.det().abs()),
            PolyCurveSeg::Line(_, _) => None,
        })
        .sum()
}

fn poly_curve_bbox(segs: &[PolyCurveSeg]) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for seg in segs {
        match *seg {
            PolyCurveSeg::Line(p0, p1) => {
                for [x, y] in [p0, p1] {
                    if x.is_finite() && y.is_finite() {
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                }
            }
            PolyCurveSeg::Shallow(a, ends) => {
                let [x0, y0, x1, y1] = shallow::ChordArc::new(a, ends).bbox(ends);
                min_x = min_x.min(x0);
                min_y = min_y.min(y0);
                max_x = max_x.max(x1);
                max_y = max_y.max(y1);
            }
            PolyCurveSeg::Arc(a) => {
                if let Some((x0, y0, x1, y1)) = a.bbox() {
                    min_x = min_x.min(x0);
                    min_y = min_y.min(y0);
                    max_x = max_x.max(x1);
                    max_y = max_y.max(y1);
                }
            }
        }
    }
    if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

fn area_contour_exact_bbox(contour: &AreaContour) -> Option<[f64; 4]> {
    let (pts, _, arc, segs_opt, _) = contour;
    if let Some(a) = arc {
        if let Some((x0, y0, x1, y1)) = a.bbox() {
            return Some([x0, y0, x1, y1]);
        }
    }
    if let Some(segs) = segs_opt {
        if let Some(bb) = poly_curve_bbox(segs) {
            return Some(bb);
        }
    }
    bbox_from_points(pts)
}

#[derive(Clone, Copy)]
struct OverlaySampling {
    uniform: usize,
    weighted: Option<f64>,
    estimated: usize,
}

impl OverlaySampling {
    // Each chord sweeps an affine circular segment. The symmetric difference
    // of a union is bounded by the sum even when errors overlap or cancel.
    fn sampling_bound(self, nodes: &[&ContourNode]) -> Result<f64, &'static str> {
        let mut bound = 0.;
        for node in nodes {
            if let Some(arc) = &node.arc {
                if arc.sweep.abs() != TAU {
                    return Err("incomplete_disk");
                }
                let angle = TAU / self.arc_steps(arc, true) as f64;
                bound += PI * arc.det().abs() * (angle * angle / 6.);
            } else if let Some(parts) = &node.curve_segments {
                // A mixed boundary can contain both lifted arcs and sampled
                // spline chords. The arc-only discretization bound misses the latter.
                if let Some(extra) = node.sampled_bound {
                    bound += extra?;
                }
                if parts.is_empty() {
                    return Err("missing_segments");
                }
                let start = |s: &PolyCurveSeg| match s {
                    PolyCurveSeg::Line(p, _) => (*p).into(),
                    PolyCurveSeg::Shallow(_, [p, _]) => (*p).into(),
                    PolyCurveSeg::Arc(a) => a.point(a.start),
                };
                for (part, next) in parts.iter().zip(parts.iter().cycle().skip(1)) {
                    let (last, end) = match part {
                        PolyCurveSeg::Line(p, q) => ((*p).into(), (*q).into()),
                        PolyCurveSeg::Shallow(a, ends) => {
                            let n = self.arc_steps(a, false) as f64;
                            let chord = shallow::ChordArc::new(*a, *ends);
                            bound += a.det().abs() * a.sweep.abs().powi(3) / (12. * n * n);
                            (chord.sample(1. - 1./n).into(), ends[1].into())
                        }
                        PolyCurveSeg::Arc(a) => {
                            let sweep = a.sweep.abs();
                            if !(sweep > 0. && sweep <= TAU) {
                                return Err("invalid_arc_span");
                            }
                            let n = self.arc_steps(a, false);
                            let angle = sweep / n as f64;
                            bound += a.det().abs() * sweep * angle * angle / 12.;
                            (a.point(a.start + a.sweep * (n - 1) as f64 / n as f64),
                             a.point(a.start + a.sweep))
                        }
                    };
                    // The sampler omits each endpoint. Compare the last chord
                    // with the explicit endpoint and its straight join to next.
                    let next = start(next);
                    if end != next {
                        bound += 0.5 * orient2d_pt(last, end, next).abs();
                    }
                }
            } else if node.is_curved {
                bound += node.sampled_bound.ok_or("sampled_curve_without_segments")??;
            }
        }
        bound.is_finite().then_some(bound).ok_or("nonfinite_sampling_bound")
    }

    fn arc_steps(self, arc: &crate::transform::ProjectedArc, full: bool) -> usize {
        let angle = if full { TAU } else { arc.sweep.abs() };
        let density = match self.weighted {
            Some(factor) => arc.det().abs().cbrt() * factor,
            None if full => return self.uniform,
            None => self.uniform as f64 / TAU,
        };
        ((density * angle).ceil() as usize).max(if full { 8 } else { 4 })
    }
}

fn materialize_contour_node_for_overlay<'a>(
    node: &'a ContourNode,
    sampling: OverlaySampling,
    point_budget: &mut usize,
) -> Option<(std::borrow::Cow<'a, [[f64; 2]]>, bool)> {
    use std::borrow::Cow;
    let (mut pts, used_approx) = if let Some(arc) = &node.arc {
        let steps = sampling.arc_steps(arc, true);
        *point_budget = point_budget.checked_sub(steps)?;
        (Cow::Owned(overlay_conic(arc, steps)), true)
    } else if let Some(ref segs) = node.curve_segments {
        let p = overlay_poly_curve_segments(segs, sampling, point_budget)?;
        (Cow::Owned(p), true)
    } else {
        (Cow::Borrowed(node.pts.as_slice()), node.is_curved)
    };
    if contour_signed_area(&pts) < 0.0 {
        pts.to_mut().reverse();
    }
    Some((pts, used_approx))
}

fn local_length_tolerance(diag: f64) -> f64 {
    (diag * 1e-6).max(f64::EPSILON * diag * 1024.0)
}

fn ring_tolerances(bb: [f64; 4], eps_len: f64) -> (f64, f64) {
    let diag = (bb[2] - bb[0]).hypot(bb[3] - bb[1]);
    let roundoff = bb.iter().map(|v| v.abs()).fold(0., f64::max) * (16. * f64::EPSILON);
    let eps = (diag * 1e-6).min(eps_len).max(roundoff);
    (eps, (eps * eps).max(roundoff * diag))
}

const CONTAINMENT_ALLOWANCE: f64 = 1e-4;

fn area_floor(contour: &AreaContour, polygon_floor: f64) -> f64 {
    // A drafting tolerance squared is not an error estimate for an integral.
    if contour.1.is_some_and(|a| a.is_finite() && a > 0.) {
        0.
    } else {
        polygon_floor
    }
}

fn same_ring_bounds(a: [f64; 4], b: [f64; 4]) -> bool {
    let span = |bb: [f64; 4]| (bb[2] - bb[0]).max(bb[3] - bb[1]);
    let tol = 32. * f64::EPSILON * span(a).max(span(b));
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

fn narrow_containment(inner: &ContourNode, outer: &ContourNode) -> Option<bool> {
    if !bbox_contained_in(inner.bbox, outer.bbox, 0.) || same_ring_bounds(inner.bbox, outer.bbox) {
        return Some(false);
    }
    // Snapping also marks straight walks approximate. If the represented
    // boundaries touch, they are not a proper narrow hole. Never use the
    // chord test to certify a hole in an unresolved curve.
    if [inner, outer].iter().any(|n| n.arc.is_some() || n.curve_segments.is_some()) {
        return None;
    }
    use geo::Relate;
    let polygon = |points: &[[f64; 2]]| {
        geo::Polygon::new(geo::LineString::from_iter(points.iter().copied()), vec![])
    };
    let relation = polygon(&outer.pts).relate(&polygon(&inner.pts));
    if inner.is_curved || outer.is_curved {
        return (!relation.is_contains_properly() && inner.bbox.iter().zip(outer.bbox)
            .any(|(a, b)| *a == b)).then_some(false);
    }
    Some(relation.is_contains_properly())
}

fn deduplicate_area_contours_local(
    contours: impl ExactSizeIterator<Item = AreaContour>,
    eps_len: f64,
    _component_area_floor: f64,
    mut duplicate: impl FnMut(usize, usize),
    #[cfg(test)] mut trace: Option<&mut area_trace::Component>,
) -> Vec<ContourNode> {
    let mut seen: HashMap<(u128, usize), Vec<usize>> = HashMap::with_capacity(contours.len());
    let mut unique: Vec<ContourNode> = Vec::with_capacity(contours.len());
    let mut ring_buffer = RingBuffer::default();
    for (_input, contour) in contours.enumerate() {
        let c = &contour.0;
        if c.len() < 3 {
            continue;
        }
        let Some(bb) = area_contour_exact_bbox(&contour) else {
            #[cfg(test)]
            if let Some(t) = trace.as_deref_mut() {
                t.excluded.push(area_trace::Exclusion {
                    input: t.inputs[_input], reason: "invalid_bbox",
                    area: None, threshold: _component_area_floor,
                });
            }
            continue;
        };
        // Match the displayed ring's own scale. A distant enclosing frame
        // must not set the area floor of all its small holes.
        let (local_eps, eps_area) = ring_tolerances(bb, eps_len);
        let eps_area = area_floor(&contour, eps_area);
        let dedup_eps = (local_eps * 10.).max(f64::MIN_POSITIVE);
        let poly_area = contour_signed_area(c).abs();
        let curved_analytic = contour.1
            .filter(|a| a.is_finite() && *a > eps_area)
            .filter(|a| contour.2.is_some() || contour.3.is_some()
                || (poly_area > eps_area && (*a - poly_area).abs() / *a > 1e-7));
        let eff_area = curved_analytic.unwrap_or(poly_area);
        if !eff_area.is_finite() || eff_area <= eps_area {
            #[cfg(test)]
            if let Some(t) = trace.as_deref_mut() {
                t.excluded.push(area_trace::Exclusion {
                    input: t.inputs[_input],
                    reason: if eff_area.is_finite() { "area_threshold" } else { "nonfinite" },
                    area: eff_area.is_finite().then_some(eff_area),
                    threshold: eps_area,
                });
            }
            continue;
        }
        let (points, _, arc, segments, curved) = contour;
        let mut node = ContourNode::from_ring(points, bb, eff_area, arc, local_eps, &mut ring_buffer)
            .with_curved(curved || curved_analytic.is_some())
            .with_curve_segments(segments);
        node.input = _input;
        let sig = node.candidate_key(dedup_eps);
        let bucket_bbs = seen.entry(sig).or_default();
        if let Some(prior) = bucket_bbs.iter().map(|&id| &unique[id]).find(|other| node.same_boundary(other)) {
            duplicate(_input, prior.input);
            #[cfg(test)]
            if let Some(t) = trace.as_deref_mut() {
                t.duplicates.push([t.inputs[_input], t.inputs[prior.input]]);
            }
        } else {
            bucket_bbs.push(unique.len());
            unique.push(node);
        }
    }
    if unique.len() >= 128 {
        crate::cad_trace!("area.local_buffers", "nodes" => unique.len(),
            "points" => unique.iter().map(|n| n.pts.len()).sum::<usize>(),
            "segments" => unique.iter().filter_map(|n| n.curve_segments.as_ref())
                .map(Vec::len).sum::<usize>());
    }
    unique
}

fn overlay_poly_curve_segments(
    segs: &[PolyCurveSeg],
    sampling: OverlaySampling,
    point_budget: &mut usize,
) -> Option<Vec<[f64; 2]>> {
    let mut pts = Vec::with_capacity(segs.len() * 8);
    for seg in segs {
        match seg {
            PolyCurveSeg::Line(p0, _) => {
                *point_budget = point_budget.checked_sub(1)?;
                pts.push(*p0);
            }
            PolyCurveSeg::Shallow(arc, ends) => {
                let n = sampling.arc_steps(arc, false);
                *point_budget = point_budget.checked_sub(n)?;
                let chord = shallow::ChordArc::new(*arc, *ends);
                pts.push(ends[0]);
                pts.extend((1..n).map(|i| chord.sample(i as f64 / n as f64)));
            }
            PolyCurveSeg::Arc(arc) => {
                let arc_steps = sampling.arc_steps(arc, false);
                *point_budget = point_budget.checked_sub(arc_steps)?;
                pts.extend(arc.samples(arc_steps, false).map(|(x, y)| [x, y]));
            }
        }
    }
    Some(pts)
}

/// Batch complete rings. Preserve the hole orientation when joining batch unions.
fn batched_curve_union(
    nodes: &[&ContourNode],
    plan: OverlaySampling,
    limit: usize,
    stats: &mut OverlayError,
) -> Option<(f64, usize)> {
    // Sweep complete shapes in x order. Once a shape is left of every
    // remaining input, neither its exterior nor its holes can change.
    let mut ordered = nodes.to_vec();
    ordered.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));
    let mut pending = Vec::new();
    let mut remaining = limit;
    let mut area = 0.0;
    let mut count = 0;
    let mut batches = 0;
    for node in ordered {
        let mut budget = limit;
        let (pts, _) = materialize_contour_node_for_overlay(node, plan, &mut budget)?;
        if pts.len() > limit { return None; }
        if pts.len() > remaining {
            batches += 1;
            if batches >= 16 { return None; }
            let shapes = overlay_error::batch_union(&pending, stats);
            pending.clear();
            remaining = limit;
            for shape in shapes {
                let bb = bbox_from_points(shape.first()?)?;
                let one = std::slice::from_ref(&shape);
                if bb[2] < node.bbox[0] {
                    area += shapes_net_area_local(one);
                    count += 1;
                } else {
                    for ring in shapes_to_oriented_contours(one, 0.0, 0.0) {
                        remaining = remaining.checked_sub(ring.len())?;
                        pending.push(ring);
                    }
                }
            }
            crate::cad_trace!("area.overlay_batch", "retained" => limit - remaining,
                "incoming" => pts.len(), "finished" => count);
        }
        remaining = remaining.checked_sub(pts.len())?;
        pending.push(pts.into_owned());
    }
    let shapes = overlay_error::batch_union(&pending, stats);
    Some((area + shapes_net_area_local(&shapes), count + shapes.len()))
}

/// Exact support-interval projection of a `ContourNode` along unit direction `(dx, dy)`.
/// For a full `ProjectedArc` (circle or arbitrarily sheared ellipse), the projection is exact:
/// `[c·d - hypot(u·d, v·d), c·d + hypot(u·d, v·d)]`.
/// For a non-curved polygon, the projection over its vertices is exact.
/// For any other curved contour (e.g. bulge polyline / spline), falls back to its conservative
/// exact bounding box projection so separating-axis tests never produce a false negative.
fn contour_node_support_interval(node: &ContourNode, dx: f64, dy: f64) -> (f64, f64) {
    if let Some(arc) = &node.arc {
        if arc.full() {
            let c = arc.center.0 * dx + arc.center.1 * dy;
            let h = (arc.u.0 * dx + arc.u.1 * dy).hypot(arc.v.0 * dx + arc.v.1 * dy);
            return (c - h, c + h);
        }
    }
    if !node.is_curved && !node.pts.is_empty() {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &[x, y] in &node.pts {
            let p = x * dx + y * dy;
            if p < lo {
                lo = p;
            }
            if p > hi {
                hi = p;
            }
        }
        return (lo, hi);
    }
    let [x0, y0, x1, y1] = node.bbox;
    let cx = 0.5 * (x0 + x1);
    let cy = 0.5 * (y0 + y1);
    let hw = 0.5 * (x1 - x0).abs();
    let hh = 0.5 * (y1 - y0).abs();
    let c = cx * dx + cy * dy;
    let h = dx.abs() * hw + dy.abs() * hh;
    (c - h, c + h)
}

/// Conservative O(1) pairwise interior-overlap test between two `ContourNode`s whose bboxes overlap.
/// Returns `false` ONLY when a strict mathematical separating axis proves the two contours are
/// strictly disjoint with positive clearance (Issue #6.20: prevents bbox-chained disjoint
/// circles/ellipses/holes from entering polygonal overlay and exhausting `MAX_OVERLAY_CONIC_POINTS`,
/// while keeping boundary-touching pairs intact for downstream touching-contour handling).
fn contour_nodes_may_overlap_interior(a: &ContourNode, b: &ContourNode) -> bool {
    if a.bbox[2] < b.bbox[0]
        || b.bbox[2] < a.bbox[0]
        || a.bbox[3] < b.bbox[1]
        || b.bbox[3] < a.bbox[1]
    {
        return false;
    }
    let ca = if let Some(arc) = &a.arc {
        arc.center
    } else {
        (0.5 * (a.bbox[0] + a.bbox[2]), 0.5 * (a.bbox[1] + a.bbox[3]))
    };
    let cb = if let Some(arc) = &b.arc {
        arc.center
    } else {
        (0.5 * (b.bbox[0] + b.bbox[2]), 0.5 * (b.bbox[1] + b.bbox[3]))
    };
    let mut axes: [(f64, f64); 6] = [(0.0, 0.0); 6];
    let mut n_axes = 0usize;
    let mut push_axis = |ax: f64, ay: f64| {
        let len = ax.hypot(ay);
        if len > 1e-12 && n_axes < axes.len() {
            axes[n_axes] = (ax / len, ay / len);
            n_axes += 1;
        }
    };
    push_axis(cb.0 - ca.0, cb.1 - ca.1);
    if let Some(arc) = &a.arc {
        if arc.full() {
            push_axis(-arc.u.1, arc.u.0);
            push_axis(-arc.v.1, arc.v.0);
        }
    }
    if let Some(arc) = &b.arc {
        if arc.full() {
            push_axis(-arc.u.1, arc.u.0);
            push_axis(-arc.v.1, arc.v.0);
        }
    }
    for &(dx, dy) in &axes[..n_axes] {
        let (alo, ahi) = contour_node_support_interval(a, dx, dy);
        let (blo, bhi) = contour_node_support_interval(b, dx, dy);
        let span = (ahi - alo).abs().max((bhi - blo).abs()).max(1.0);
        let eps = span * 1e-11;
        if ahi + eps < blo || bhi + eps < alo {
            return false;
        }
    }
    true
}

/// Refine a bbox-connected component into truly intersecting subcomponents via R-tree + SAT.
fn refine_overlapping_subgroups(nodes: &[&ContourNode], group: &[usize]) -> Vec<Vec<usize>> {
    let m = group.len();
    if m <= 1 {
        return vec![group.to_vec()];
    }
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = group
        .iter()
        .enumerate()
        .map(|(local_idx, &node_idx)| {
            let [x0, y0, x1, y1] = nodes[node_idx].bbox;
            GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), local_idx)
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut uf = UnionFind::new(m);
    for (local_i, &node_i) in group.iter().enumerate() {
        let [x0, y0, x1, y1] = nodes[node_i].bbox;
        let env = AABB::from_corners([x0, y0], [x1, y1]);
        for hit in tree.locate_in_envelope_intersecting(env) {
            let local_j = hit.data;
            if local_j <= local_i {
                continue;
            }
            if contour_nodes_may_overlap_interior(nodes[node_i], nodes[group[local_j]]) {
                uf.union(local_i, local_j);
            }
        }
    }
    let mut buckets: HashMap<usize, Vec<usize>> = HashMap::new();
    for (local_i, &node_idx) in group.iter().enumerate() {
        buckets.entry(uf.find(local_i)).or_default().push(node_idx);
    }
    let mut out: Vec<Vec<usize>> = buckets.into_values().collect();
    for b in &mut out {
        b.sort_unstable();
    }
    out.sort_unstable_by_key(|b| b[0]);
    out
}

/// Keep analytic areas for every disjoint component, regardless of hole count.
/// Materialize higher resolution polygons uniformly for BOTH native conics (`CIRCLE`/`ELLIPSE`)
/// AND bulge polylines (`LWPOLYLINE`/`POLYLINE2D`) only during polygonal Boolean overlay, and
/// report `used_curve_discretization = true` whenever any curved contour enters Boolean overlay.
fn union_area_of_level(
    nodes: &[&ContourNode],
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(test)] trace: Option<&mut area_trace::Component>,
    #[cfg(test)] depth: usize,
) -> Option<(f64, usize, bool)> {
    if nodes.is_empty() {
        return Some((0.0, 0, false));
    }
    if nodes.len() == 1 {
        #[cfg(test)]
        if let Some(t) = trace { t.record(depth, nodes, nodes[0].area, "single"); }
        return Some((nodes[0].area, 1, false));
    }
    overlay_groups::evaluate(nodes, stats, budget, #[cfg(test)] trace, #[cfg(test)] depth)
}

/// Partition arbitrary world-coordinate contours into disjoint BBox connected components,
/// shift each component independently to its own local origin with component-scaled tolerances,
/// and return `(net_area, gross_area, shapes_count, incomplete, used_curve_discretization)`.
fn strictly_nested_net_and_gross_partitioned(
    contours: &[AreaContour],
) -> (f64, f64, usize, bool, bool) {
    partitioned_area(contours, #[cfg(test)] None)
}

fn partitioned_area(
    contours: &[AreaContour],
    #[cfg(test)] trace: Option<&mut area_trace::Space>,
) -> (f64, f64, usize, bool, bool) {
    partitioned_area_indices(contours, 0..contours.len(), None, &mut OverlayError::default(), &OverlayBudget::default(), #[cfg(test)] trace)
}

#[derive(Clone, Copy)]
struct CurveEvidence {
    bound: Result<f64, &'static str>,
    spline_partition: Option<usize>,
}

fn partitioned_area_indices(
    contours: &[AreaContour],
    indices: impl ExactSizeIterator<Item = usize>,
    evidence: Option<&FxHashMap<usize, CurveEvidence>>,
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(test)] trace: Option<&mut area_trace::Space>,
) -> (f64, f64, usize, bool, bool) {
    partitioned_area_with_identity(contours, indices, evidence, stats, budget, None, #[cfg(test)] trace)
}

fn partitioned_area_with_identity(
    contours: &[AreaContour],
    indices: impl ExactSizeIterator<Item = usize>,
    evidence: Option<&FxHashMap<usize, CurveEvidence>>,
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    mut aliases: Option<&mut FxHashMap<usize, usize>>,
    #[cfg(test)] trace: Option<&mut area_trace::Space>,
) -> (f64, f64, usize, bool, bool) {
    let input_count = indices.len();
    if input_count == 0 {
        return (0.0, 0.0, 0, false, false);
    }
    let mut valid_idx: Vec<usize> = Vec::with_capacity(input_count);
    let mut bboxes: Vec<[f64; 4]> = Vec::with_capacity(input_count);
    for i in indices {
        let contour = &contours[i];
        if contour.0.len() >= 3 {
            if let Some(bb) = area_contour_exact_bbox(contour) {
                valid_idx.push(i);
                bboxes.push(bb);
            }
        }
    }
    if valid_idx.is_empty() {
        return (0.0, 0.0, 0, false, false);
    }
    let comps = partition_disjoint_bbox_components(&bboxes, 1e-4);
    let record_aliases = aliases.is_some();
    let evaluate = |comp: &[usize], local: &mut OverlayError, duplicates: &mut Vec<(usize, usize)>,
                    #[cfg(test)] detail: Option<&mut area_trace::Component>| -> Option<(f64, f64, usize, bool)> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &ci in comp {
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
        let eps_len = local_length_tolerance(diag);
        let eps_area = eps_len * eps_len;
        let shifted = comp.iter()
            .map(|&ci| shift_area_contour(&contours[valid_idx[ci]], min_x, min_y));
        local_area(shifted, min_x.hypot(min_y), eps_len, eps_area, |i| {
            evidence.and_then(|map| map.get(&valid_idx[comp[i]])).copied()
        }, local, budget, |i, prior| {
            if record_aliases {
                duplicates.push((valid_idx[comp[i]], valid_idx[comp[prior]]));
            }
        }, #[cfg(test)] detail)
    };
    #[cfg(test)]
    let enabled = trace.is_some();
    let eval_comp = |comp: Vec<usize>| {
        #[cfg(test)]
        let mut detail = enabled.then(|| area_trace::Component {
            inputs: comp.iter().map(|&i| valid_idx[i]).collect(),
            ..Default::default()
        });
        let mut local = OverlayError::default();
        let mut duplicates = Vec::new();
        let result = evaluate(&comp, &mut local, &mut duplicates, #[cfg(test)] detail.as_mut());
        #[cfg(test)]
        if let (Some(t), Some((net, gross, _, _))) = (&mut detail, result) {
            t.net = Some(net);
            t.gross = Some(gross);
        }
        (result, local, duplicates, #[cfg(test)] detail)
    };
    let results: Vec<_> = if !budget.loop_work.is_active() && comps.len() >= 2 && input_count >= 128 {
        let request = crate::mcp_stdio::RequestContext::capture();
        comps.into_par_iter().map(|comp| request.run(|| eval_comp(comp))).collect()
    } else {
        comps.into_iter().map(eval_comp).collect()
    };
    let mut total_net = 0.0_f64;
    let mut total_gross = 0.0_f64;
    let mut total_shapes = 0usize;
    let mut used_curve_discretization = false;
    let incomplete = results.iter().any(|r| r.0.is_none());
    #[cfg(test)]
    let mut trace = trace;
    for entry in results {
        #[cfg(test)]
        if let (Some(t), Some(detail)) = (trace.as_deref_mut(), entry.3) {
            t.components.push(detail);
        }
        if let Some(map) = aliases.as_deref_mut() {
            map.extend(entry.2);
        }
        stats.merge(entry.1, 1.);
        let Some((net, gross, cnt, curved_bool)) = entry.0 else { continue };
        total_net += net;
        total_gross += gross;
        total_shapes += cnt;
        used_curve_discretization |= curved_bool;
    }
    (total_net, total_gross, total_shapes, incomplete, used_curve_discretization)
}

pub(crate) fn compute_net_area_for_closed_loop_rows(rows: &[&ClosedLoopRow]) -> Option<f64> {
    if rows.is_empty() {
        return Some(0.0);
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
        if r.vertices.len() < 3 {
            return None;
        }
        let is_curved = matches!(r.source.as_str(), "circle" | "arc" | "ellipse" | "spline");
        contours.push((r.vertices.clone(), Some(r.area), r.origins.support.as_deref().copied(), None, is_curved));
    }
    let (net, _, _, incomplete, _) = strictly_nested_net_and_gross_partitioned(&contours);
    (!incomplete).then_some(net)
}

#[allow(clippy::too_many_arguments)]
fn local_area(
    contours: impl ExactSizeIterator<Item = AreaContour>,
    origin_mag: f64,
    eps_len: f64,
    eps_area: f64,
    evidence: impl Fn(usize) -> Option<CurveEvidence>,
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    duplicate: impl FnMut(usize, usize),
    #[cfg(test)] mut trace: Option<&mut area_trace::Component>,
) -> Option<(f64, f64, usize, bool)> {
    let mut unique = deduplicate_area_contours_local(contours, eps_len, eps_area, duplicate, #[cfg(test)] trace.as_deref_mut());
    for node in &mut unique {
        node.origin_mag = origin_mag;
        if let Some(source) = evidence(node.input) {
            node.sampled_bound = Some(source.bound);
            node.spline_partition = source.spline_partition;
        }
    }
    if unique.is_empty() {
        return Some((0.0, 0.0, 0, false));
    }
    let Some(by_depth) = contours_by_depth_budgeted(&unique, eps_len, Some(&budget.loop_work)) else {
        if !budget.loop_work.is_exceeded() {
            stats.unresolved_containment = true;
        }
        return None;
    };
    area_by_depth(&by_depth, stats, budget, #[cfg(test)] trace)
}

fn contours_by_depth(unique: &[ContourNode], eps_len: f64) -> Option<Vec<Vec<&ContourNode>>> {
    contours_by_depth_budgeted(unique, eps_len, None)
}

fn contours_by_depth_budgeted<'a>(
    unique: &'a [ContourNode],
    eps_len: f64,
    loop_budget: Option<&overlay_budget::LoopWorkBudget>,
) -> Option<Vec<Vec<&'a ContourNode>>> {
    if unique.len() > 1000 { crate::cad_trace!("area.nesting", "nodes" => unique.len()); }
    let depths = compute_strict_containment_depths_budgeted(unique, eps_len, loop_budget)?;
    if unique.len() > 1000 { crate::cad_trace!("area.nested", "nodes" => unique.len()); }
    let max_depth = depths.iter().copied().max().unwrap_or(0);
    let mut by_depth = vec![Vec::new(); max_depth + 1];
    for (node, depth) in unique.iter().zip(depths) {
        by_depth[depth].push(node);
    }
    Some(by_depth)
}

fn area_by_depth(
    by_depth: &[Vec<&ContourNode>],
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(test)] mut trace: Option<&mut area_trace::Component>,
) -> Option<(f64, f64, usize, bool)> {
    let (gross_area, outer_cnt, mut used_curve_discretization) =
        union_area_of_level(&by_depth[0], stats, budget, #[cfg(test)] trace.as_deref_mut(), #[cfg(test)] 0)?;
    let mut net_area = gross_area;
    for (d, level) in by_depth.iter().enumerate().skip(1) {
        if level.is_empty() {
            continue;
        }
        let (u_d, _, lvl_curved) = union_area_of_level(level, stats, budget, #[cfg(test)] trace.as_deref_mut(), #[cfg(test)] d)?;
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
    let eps_len = local_length_tolerance(diag);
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
    let (net, _gross, cnt, _) = local_area(shifted.into_iter(), ox.hypot(oy), eps_len, eps_area, |_| None, &mut OverlayError::default(), &OverlayBudget::default(), |_, _| {}, None).unwrap();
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
    // Final selection is full containment, not a drafting-gap repair.
    let roundoff = |a: f64, b: f64| 16. * f64::EPSILON * a.abs().max(b.abs());
    (roundoff(container[0], container[2]), roundoff(container[1], container[3]))
}

#[inline]
fn bbox_contained_in_axes(bb: [f64; 4], container: [f64; 4], ex: f64, ey: f64) -> bool {
    bb[0] >= container[0] - ex
        && bb[1] >= container[1] - ey
        && bb[2] <= container[2] + ex
        && bb[3] <= container[3] + ey
}

pub mod length;
pub mod line_faces;
pub mod mixed_faces;
mod curve_check;
mod loop_measure;
mod overlay_error;
use overlay_error::OverlayError;
mod overlay_groups;
mod overlay_budget;
use overlay_budget::OverlayBudget;
mod arc_overlap;
mod radial;
mod curve_nodes;
mod spline_nodes;
mod polygonize;
mod stitch;
use stitch::stitch_open_segments_for_space;

pub(crate) fn compute_closed_loops_with_gap_tol<'a>(
    scene: &'a NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
) -> std::borrow::Cow<'a, LoopOverlaySummary> {
    measure_geometry(scene, layers, bbox_filter, gap_tol_opt, false, false, false)
}

pub(crate) fn compute_closed_loops_with_all_opts<'a>(
    scene: &'a NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
) -> std::borrow::Cow<'a, LoopOverlaySummary> {
    measure_geometry(scene, layers, bbox_filter, gap_tol_opt, include_nonplot_layers, include_occluded, true)
}

fn measure_geometry<'a>(
    scene: &'a NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    gap: Option<f64>,
    nonplot: bool,
    occluded: bool,
    per_layer: bool,
) -> std::borrow::Cow<'a, LoopOverlaySummary> {
    use std::borrow::Cow;
    if layers.is_empty()
        && bbox.is_none()
        && gap.is_none()
        && !nonplot
        && !occluded
        && !overlay_budget::has_custom_loop_budget()
    {
        let result = if per_layer {
            scene.layer_loops()
        } else {
            scene.try_closed_loops_all().map(Cow::Borrowed)
        };
        return result.unwrap_or_else(|reason| Cow::Owned(CachedAllLoops::unavailable(reason)));
    }
    Cow::Owned(compute_closed_loops_with_all_opts_budgeted(
        scene, layers, bbox, gap, nonplot, occluded,
        if per_layer { LoopWork::WithLayers } else { LoopWork::Whole },
    ))
}

struct ClosedContourInput<'a> {
    rows: Vec<usize>,
    pts: std::borrow::Cow<'a, [[f64; 2]]>,
    layer: String,
    src: &'static str,
    exact_area: Option<f64>,
    exact_perim: Option<f64>,
    exact_bbox: Option<[f64; 4]>,
    arc: Option<crate::transform::ProjectedArc>,
    curve_segments: Option<&'a [PolyCurveSeg]>,
    is_curved: bool,
    gap_bridged: bool,
}

fn restore_ring_origin(ring: &mut [[f64; 2]], ox: f64, oy: f64) {
    for [x, y] in ring {
        *x += ox;
        *y += oy;
    }
}

struct LocalContour<'a> {
    bbox: [f64; 4],
    eps_area: f64,
    shifted: &'a [[f64; 2]],
    // None keeps the native ring. Some(empty) is an empty even-odd overlay.
    shapes: Option<Vec<Vec<Vec<[f64; 2]>>>>,
}

// Apply the same cutoff to overlay shells and holes before publishing area inputs.
fn split_ring_area(ring: &[[f64; 2]], eps_area: f64) -> Option<f64> {
    let area = contour_signed_area(ring).abs();
    (ring.len() >= 3 && area.is_finite() && area > eps_area).then_some(area)
}

impl ClosedContourInput<'_> {
    fn prepare<'a>(
        &self,
        overlay: &mut FloatOverlay<[f64; 2], i64>,
        ring_buffer: &mut RingBuffer,
        shifted: &'a mut Vec<[f64; 2]>,
    ) -> Option<LocalContour<'a>> {
        let bbox = bbox_from_points(&self.pts)?;
        let diag = (bbox[2] - bbox[0]).hypot(bbox[3] - bbox[1]);
        if !diag.is_finite() || diag <= 0.0 {
            return None;
        }
        let eps_len = local_length_tolerance(diag);
        shifted.clear();
        shifted.extend(self.pts.iter().map(|&[x, y]| [x - bbox[0], y - bbox[1]]));
        let shifted = shifted.as_slice();
        let shapes = if ring_buffer.strict_orientation(shifted).is_some() {
            None
        } else {
            overlay.reinit_with_subj(&shifted);
            let shapes = overlay.overlay(OverlayRule::Subject, FillRule::EvenOdd);
            (shapes.len() != 1 || shapes[0].len() != 1).then_some(shapes)
        };
        Some(LocalContour { bbox, eps_area: eps_len * eps_len, shifted, shapes })
    }
}

#[derive(Default)]
struct AreaSpaceBucket<'a> {
    closed_contours: Vec<ClosedContourInput<'a>>,
    open_segments: Vec<OpenSeg>,
    hatch_area_space: f64,
}

struct AreaCollectScope<'a> {
    layers: &'a [String],
    frozen_layers: Option<&'a HashSet<String>>,
    norm_bbox: Option<[f64; 4]>,
    include_nonplot_layers: bool,
    include_occluded: bool,
}

struct CollectedSceneAreaInputs<'a> {
    by_space: HashMap<String, AreaSpaceBucket<'a>>,
    excluded_nonplot_map: HashMap<String, (String, usize, f64)>,
}

fn collect_scene_input_degradations(scene: &NormalizedScene) -> Vec<String> {
    let mut reasons = scene.spline_errors.clone();
    if let Some(ref r) = scene.units.units_unavailable_reason {
        if r.starts_with("invalid_plot_paper_units") {
            reasons.push(r.clone());
        }
    }
    if scene.missing_xrefs_count > 0 {
        reasons.push(
            crate::DegradedReasonKind::MissingXrefs.format_with_count(scene.missing_xrefs_count),
        );
    }
    if scene.truncated {
        reasons.push("scene_entity_limit_truncated".to_string());
    }
    if scene.depth_truncated_count > 0 {
        reasons.push(
            crate::DegradedReasonKind::SceneTruncated
                .format_with_count(scene.depth_truncated_count),
        );
    }
    reasons
}

fn median_text_height_world(scene: &NormalizedScene) -> f64 {
    median_text_height(scene.entities.iter())
}

fn median_text_height<'a>(entities: impl Iterator<Item = &'a SceneEntity>) -> f64 {
    let mut text_hs: Vec<f64> = entities
        .filter(|e| {
            matches!(e.etype.as_str(), "TEXT" | "MTEXT" | "ATTRIB")
                && e.height.is_finite()
                && e.height > 0.0
        })
        .map(|e| e.height)
        .collect();
    text_hs.sort_by(f64::total_cmp);
    if text_hs.is_empty() {
        0.0
    } else {
        text_hs[text_hs.len() / 2]
    }
}

/// Unambiguously reconstruct complete 360-degree closed conic contours from open `ARC` entities
/// on the **same `(space, layer)`** that share the exact same supporting ellipse/circle
/// (center and quadratic form `U U^T + V V^T`) and whose angular intervals seamlessly cover `[0, 2π)`.
///
/// Partial arc chains (fillets, D-shapes, lens holes, cross-layer arcs) are NOT promoted and remain
/// in `open_segments` for planar face partitioning.
fn reconstruct_full_co_conic_open_arcs(
    scene: &NormalizedScene,
    candidate_arc_indices: &[usize],
    norm_bbox: Option<[f64; 4]>,
    cont_axes: Option<(f64, f64)>,
    by_space: &mut HashMap<String, AreaSpaceBucket<'_>>,
) -> HashSet<usize> {
    let mut consumed: HashSet<usize> = HashSet::new();
    if candidate_arc_indices.len() < 2 {
        return consumed;
    }

    let mut groups_by_space_layer: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for &idx in candidate_arc_indices {
        let ent = &scene.entities[idx];
        groups_by_space_layer
            .entry((ent.space.clone(), ent.layer.to_ascii_lowercase()))
            .or_default()
            .push(idx);
    }

    for ((space_name, _ly_lower), idxs) in groups_by_space_layer {
        if idxs.len() < 2 {
            continue;
        }
        struct ArcCluster {
            ref_arc: crate::transform::ProjectedArc,
            scale: f64,
            members: Vec<(usize, crate::transform::ProjectedArc)>,
        }
        let mut clusters: Vec<ArcCluster> = Vec::new();
        for idx in idxs {
            let ent = &scene.entities[idx];
            let Some(arc) = ent.projected_arc.as_deref().copied() else {
                continue;
            };
            let Some((_, scale)) = arc.crossing_frame() else { continue };
            if let Some(cl) = clusters.iter_mut().find(|cl| {
                arc_overlap::same_conic(cl.ref_arc, arc, cl.scale)
            }) {
                cl.members.push((idx, arc));
            } else {
                clusters.push(ArcCluster {
                    ref_arc: arc,
                    scale,
                    members: vec![(idx, arc)],
                });
            }
        }

        for cl in clusters {
            if cl.members.len() < 2 {
                continue;
            }
            let ref_arc = cl.ref_arc;
            let det = ref_arc.det();
            if !arc_overlap::covers_turn(ref_arc, cl.members.iter().map(|m| m.1)) {
                continue;
            }
            let full_arc = crate::transform::ProjectedArc {
                center: ref_arc.center,
                u: ref_arc.u,
                v: ref_arc.v,
                start: 0.0,
                sweep: TAU,
            };
            let Some((x0, y0, x1, y1)) = full_arc.bbox() else {
                continue;
            };
            let exact_bb = [x0, y0, x1, y1];
            let pts: Vec<[f64; 2]> = full_arc.samples(64, false).map(|(x, y)| [x, y]).collect();
            let exact_area = Some(std::f64::consts::PI * det.abs());
            // Overlapping intervals contribute only once to the perimeter.
            let exact_perim = Some(ArcMetric::xy(ref_arc.u, ref_arc.v).length(0., TAU));
            for &(idx, _) in &cl.members {
                consumed.insert(idx);
            }
            if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                if !bbox_contained_in_axes(exact_bb, nb, ex, ey) {
                    continue;
                }
            }
            let layer_name = scene.entities[cl.members[0].0].layer.clone();
            by_space
                .entry(space_name.clone())
                .or_default()
                .closed_contours
                .push(ClosedContourInput {
                    rows: cl.members.iter().map(|m| m.0).collect(),
                    pts: std::borrow::Cow::Owned(pts),
                    layer: layer_name,
                    src: "stitched_segments",
                    exact_area,
                    exact_perim,
                    exact_bbox: Some(exact_bb),
                    arc: Some(full_arc),
                    curve_segments: None,
                    is_curved: true,
                    gap_bridged: false,
                });
        }
    }
    consumed
}

fn open_poly_steps(seg: &PolyCurveSeg) -> usize {
    match seg {
        PolyCurveSeg::Line(..) => 1,
        PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => adaptive_arc_steps(a.sweep.abs(), 1.0),
    }
}

/// Emit one source interval for each sampled edge, including degenerate
/// edges. Keep this lazy so long polylines need no second chord-sized Vec.
fn open_poly_intervals(segs: &[PolyCurveSeg]) -> impl Iterator<Item = (usize, Option<crate::transform::ProjectedArc>)> + '_ {
    segs.iter().enumerate().flat_map(|(vertex, seg)| {
        let n = open_poly_steps(seg);
        let arc = match *seg {
            PolyCurveSeg::Line(..) => None,
            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some(a),
        };
        (0..n).map(move |i| (vertex, arc.map(|a| arc_sample_interval(a, i, n))))
    })
}

fn has_non_collinear_triple(pts: &[[f64; 2]], eps_area: f64) -> bool {
    let Some(&p0) = pts.first() else {
        return false;
    };
    let mut best = p0;
    let mut best_d2 = 0.0_f64;
    for &p in &pts[1..] {
        let dx = p[0] - p0[0];
        let dy = p[1] - p0[1];
        let d2 = dx * dx + dy * dy;
        if d2 > best_d2 {
            best_d2 = d2;
            best = p;
        }
    }
    if best_d2 == 0.0 {
        return false;
    }
    let ux = best[0] - p0[0];
    let uy = best[1] - p0[1];
    pts.iter().any(|&p| {
        let cross = ux * (p[1] - p0[1]) - uy * (p[0] - p0[0]);
        0.5 * cross.abs() > eps_area
    })
}

/// Promote a planar 2D polyline (`LWPOLYLINE` / 2D `POLYLINE` without DXF closure flag) whose
/// placed start and end vertices coincide within the scale-adaptive closure tolerance into an
/// intact closed contour for area consumers, keeping `SceneEntity.closed` and `SceneEntity.length`
/// untouched for queries and length accounting.
fn planar_polyline_closed_contour<'a>(
    idx: usize,
    ent: &'a SceneEntity,
    space_scale: f64,
    gap_tol_opt: Option<f64>,
) -> Option<ClosedContourInput<'a>> {
    if ent.closed
        || !matches!(ent.etype.as_str(), "LWPOLYLINE" | "POLYLINE")
        || !ent.spatial.as_ref().is_none_or(|s| {
            matches!(s.geometry.as_ref(), spatial::Geometry::Planar { .. })
        })
        || ent.points.len() < 4
    {
        return None;
    }
    let first = *ent.points.first()?;
    let last = *ent.points.last()?;
    if ![first[0], first[1], last[0], last[1]]
        .into_iter()
        .chain(ent.bbox)
        .all(f64::is_finite)
    {
        return None;
    }
    let diag = (ent.bbox[2] - ent.bbox[0]).hypot(ent.bbox[3] - ent.bbox[1]);
    if !diag.is_finite() || diag <= 0.0 {
        return None;
    }
    let drafting = local_length_tolerance(diag);
    let roundoff = local_roundoff(drafting);
    let close_tol = gap_tol_opt
        .filter(|g| g.is_finite() && *g >= 0.0)
        .map_or(drafting, |gap| drafting.min(gap * space_scale).max(roundoff));
    let gap_space = (last[0] - first[0]).hypot(last[1] - first[1]);
    if !gap_space.is_finite() || gap_space > close_tol {
        return None;
    }
    let ring = if last == first {
        &ent.points[..ent.points.len() - 1]
    } else {
        &ent.points[..]
    };
    if ring.len() < 3 {
        return None;
    }
    let (_, eps_area) = ring_tolerances(ent.bbox, drafting);
    let has_curvs = !ent.seg_curvatures.is_empty() && ent.seg_curvatures.len() + 1 == ent.points.len();
    if !has_curvs && !has_non_collinear_triple(ring, eps_area) {
        return None;
    }
    let chord_signed =
        signed_walk_area(ring.iter().map(|&[x, y]| [x - ent.bbox[0], y - ent.bbox[1]]));
    let delta_sum: f64 = if has_curvs {
        ent.seg_curvatures.iter().map(|&(d, _)| d).sum()
    } else {
        0.0
    };
    let area_space = (chord_signed + delta_sum).abs();
    let inv_scale = 1.0 / space_scale;
    let inv_scale2 = inv_scale * inv_scale;
    let exact_area = (area_space.is_finite() && area_space > eps_area)
        .then_some(area_space * inv_scale2);
    let exact_perim = (ent.length.is_finite() && ent.length > 0.0)
        .then_some(ent.length + gap_space * inv_scale);
    let curve_segments = ent.curve_segments.as_deref().map(Vec::as_slice);
    let is_curved = curve_segments.is_some() || has_curvs;
    let src = if ent.etype == "LWPOLYLINE" {
        "lwpolyline"
    } else {
        "polyline"
    };
    Some(ClosedContourInput {
        rows: vec![idx],
        pts: std::borrow::Cow::Borrowed(ring),
        layer: ent.layer.clone(),
        src,
        exact_area,
        exact_perim,
        exact_bbox: Some(ent.bbox),
        arc: None,
        curve_segments,
        is_curved,
        gap_bridged: gap_space > roundoff,
    })
}

fn arc_sample_interval(arc: crate::transform::ProjectedArc, i: usize, n: usize) -> crate::transform::ProjectedArc {
    let step = arc.sweep / n as f64;
    crate::transform::ProjectedArc { start: arc.start + step * i as f64, sweep: step, ..arc }
}

trait AreaScopeArg<'s, 'b: 's> {
    fn into_scope_and_gap(self) -> (&'s AreaCollectScope<'b>, Option<f64>);
}

impl<'s, 'b: 's> AreaScopeArg<'s, 'b> for &'s AreaCollectScope<'b> {
    fn into_scope_and_gap(self) -> (&'s AreaCollectScope<'b>, Option<f64>) {
        (self, None)
    }
}

impl<'s, 'b: 's> AreaScopeArg<'s, 'b> for (&'s AreaCollectScope<'b>, Option<f64>) {
    fn into_scope_and_gap(self) -> (&'s AreaCollectScope<'b>, Option<f64>) {
        self
    }
}

fn collect_scene_area_inputs<'a, 's, 'b: 's>(
    scene: &'a NormalizedScene,
    candidate_indices: Option<Vec<usize>>,
    scope_arg: impl AreaScopeArg<'s, 'b>,
) -> CollectedSceneAreaInputs<'a> {
    let (scope, gap_tol_opt) = scope_arg.into_scope_and_gap();
    let layer_set: HashSet<String> = scope
        .layers
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let cont_axes = scope.norm_bbox.map(bbox_axis_eps);

    let mut by_space: HashMap<String, AreaSpaceBucket<'a>> = HashMap::new();
    let mut excluded_nonplot_map: HashMap<String, (String, usize, f64)> = HashMap::new();
    let mut open_arc_candidates: Vec<usize> = Vec::new();
    let mut visible = |&idx: &usize| {
        let ent = &scene.entities[idx];
        if !scope.include_occluded && ent.occluded_by_wipeout {
            return false;
        }
        if let Some(nb) = scope.norm_bbox {
            if !boxes_intersect(ent.bbox, nb) {
                return false;
            }
        }
        if scope.frozen_layers.is_some() || !layer_set.is_empty() {
            let layer = ent.layer.to_ascii_lowercase();
            if scope.frozen_layers.is_some_and(|frozen| frozen.contains(&layer))
                || (!layer_set.is_empty() && !layer_set.contains(&layer))
            {
                return false;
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
            && !scene.layers.measure_entity(ent, scope.include_nonplot_layers, !layer_set.is_empty())
        {
            let canon = scene.layers.canonical_name(&ent.layer).to_string();
            let entry = excluded_nonplot_map
                .entry(ent.layer.to_ascii_lowercase())
                .or_insert_with(|| (canon, 0, 0.0));
            entry.1 += 1;
            if ent.length.is_finite() && ent.length > 0.0 {
                let sc = scene.space_scale(&ent.space);
                entry.2 += ent.length / sc;
            }
            return false;
        }
        if ent.etype == "ARC" && !ent.closed && ent.projected_arc.is_some() {
            open_arc_candidates.push(idx);
        }
        true
    };
    // Reuse sorted spatial hits. A full scan needs only the retained row IDs.
    let visible_indices = match candidate_indices {
        Some(mut indices) => {
            indices.retain(visible);
            indices
        }
        None => {
            let mut indices = Vec::with_capacity(scene.entities.len());
            indices.extend((0..scene.entities.len()).filter(&mut visible));
            indices
        }
    };

    let consumed_arc_indices = reconstruct_full_co_conic_open_arcs(
        scene,
        &open_arc_candidates,
        scope.norm_bbox,
        cont_axes,
        &mut by_space,
    );

    for idx in visible_indices {
        if consumed_arc_indices.contains(&idx) {
            continue;
        }
        let ent = &scene.entities[idx];
        match ent.etype.as_str() {
            "HATCH" => {
                if let (Some(nb), Some((ex, ey))) = (scope.norm_bbox, cont_axes) {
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
            "LWPOLYLINE" | "POLYLINE" | "CIRCLE" | "ARC" | "ELLIPSE" | "SPLINE"
                if ent.closed_for_area() =>
            {
                if let (Some(nb), Some((ex, ey))) = (scope.norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
                        continue;
                    }
                }
                if ent.points.len() >= 3 {
                    let src = match ent.etype.as_str() {
                        "LWPOLYLINE" => "lwpolyline",
                        "POLYLINE" => "polyline",
                        "CIRCLE" => "circle",
                        "ARC" => "arc",
                        "SPLINE" => "spline",
                        _ => "ellipse",
                    };
                    let is_analytic = matches!(
                        ent.etype.as_str(),
                        "CIRCLE" | "ARC" | "ELLIPSE" | "LWPOLYLINE" | "POLYLINE"
                    );
                    // Map controls are in placed coordinates; viewport rows
                    // already store their areas and lengths in model units.
                    let spline_area = ent.spline_map.as_deref().and_then(|m| m.signed_chord_area())
                        .map(|a| if ent.closed { ent.area } else { a.abs() });
                    let exact_area = is_analytic
                        .then_some(ent.area)
                        .or(spline_area)
                        .filter(|a| a.is_finite() && *a > 0.0);
                    let exact_perim = (is_analytic || spline_area.is_some())
                        .then_some(ent.length)
                        .filter(|l| l.is_finite() && *l > 0.0);
                    let exact_bbox = is_analytic.then_some(ent.bbox);
                    let is_curved = matches!(ent.etype.as_str(), "CIRCLE" | "ARC" | "ELLIPSE" | "SPLINE")
                        || ent.projected_arc.is_some()
                        || ent.curve_segments.is_some()
                        || !ent.seg_curvatures.is_empty();
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .closed_contours
                        .push(ClosedContourInput {
                            rows: vec![idx],
                            pts: std::borrow::Cow::Borrowed(&ent.points),
                            layer: ent.layer.clone(),
                            src,
                            exact_area,
                            exact_perim,
                            exact_bbox,
                            arc: ent.projected_arc.as_deref().copied(),
                            curve_segments: ent.curve_segments.as_deref().map(Vec::as_slice),
                            is_curved,
                            gap_bridged: false,
                        });
                }
            }
            "LWPOLYLINE" | "POLYLINE"
                if !ent.closed
                    && planar_polyline_closed_contour(
                        idx,
                        ent,
                        scene.space_scale(&ent.space),
                        gap_tol_opt,
                    )
                    .is_some() =>
            {
                if let (Some(nb), Some((ex, ey))) = (scope.norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
                        continue;
                    }
                }
                if let Some(ci) = planar_polyline_closed_contour(
                    idx,
                    ent,
                    scene.space_scale(&ent.space),
                    gap_tol_opt,
                ) {
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .closed_contours
                        .push(ci);
                }
            }
            "LINE" | "ARC" | "LWPOLYLINE" | "POLYLINE" | "ELLIPSE" | "SPLINE" if !ent.closed => {
                if ent.points.len() >= 2 {
                    let bucket = by_space.entry(ent.space.clone()).or_default();
                    let n_segs = ent.points.len() - 1;
                    let has_curvs = ent.seg_curvatures.len() == n_segs;
                    let ent_arc_opt = ent.projected_arc.as_deref().copied();
                    let poly = ent.curve_segments.as_deref().map_or(&[][..], Vec::as_slice);
                    let mut intervals = open_poly_intervals(poly);
                    let ent_layer_arc: Arc<str> = Arc::from(ent.layer.as_str());
                    for (seg_idx, w) in ent.points.windows(2).enumerate() {
                        let interval = intervals.next().map(|(_, arc)| arc);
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
                            let src_arc = ent_arc_opt.map(|a| arc_sample_interval(a, seg_idx, n_segs))
                                .or_else(|| interval.flatten())
                                .filter(|_| has_curvs && exact_len > 0.0);
                            let is_approx = ent.etype == "SPLINE"
                                || (matches!(ent.etype.as_str(), "ARC" | "ELLIPSE") && src_arc.is_none())
                                || (!poly.is_empty() && (interval.is_none() || !has_curvs))
                                || (exact_len > 0.0 && src_arc.is_none());
                            bucket.open_segments.push(OpenSeg {
                                origin: Some(EdgeSource::whole(idx, seg_idx)),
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

    CollectedSceneAreaInputs {
        by_space,
        excluded_nonplot_map,
    }
}

enum LoopWork {
    Whole,
    Reserved { layers: bool, plan: Option<stitch::LinePlan> },
    WithLayers,
    NativePaper(Vec<usize>),
}

// Input-derived working-set estimate. Noding splits and curve refinement have
// separate growth limits. Groups share segment indices, not OpenSeg copies.
fn estimate_loop_workspace<'a>(
    entities: impl Iterator<Item = &'a SceneEntity>,
    per_layer: bool,
) -> usize {
    use std::mem::size_of;
    entities.fold(0usize, |bytes, e| {
        let points = e.points.len();
        let edges = if e.closed { 0 } else { points.saturating_sub(1) };
        let curves = e.curve_segments.as_ref().map_or(0, |s| s.len());
        let point_bytes = size_of::<[f64; 2]>() * (2 + usize::from(per_layer));
        let edge_bytes = size_of::<OpenSeg>() * (2 + usize::from(per_layer))
            + size_of::<Option<EdgeSource>>() + 2 * size_of::<(usize, EdgeSource)>()
            + size_of::<usize>() * (2 + 2 * usize::from(per_layer));
        bytes.saturating_add(256)
            .saturating_add(points.saturating_mul(point_bytes))
            .saturating_add(edges.saturating_mul(edge_bytes))
            .saturating_add(curves.saturating_mul(size_of::<PolyCurveSeg>() * (1 + usize::from(per_layer))))
            .saturating_add(e.projected_arc.as_deref().map_or(0, std::mem::size_of_val))
    })
}

fn compute_closed_loops_with_all_opts_budgeted(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
    work: LoopWork,
) -> LoopOverlaySummary {
    let native_paper = matches!(work, LoopWork::NativePaper(_));
    let compute_per_layer = native_paper || matches!(work, LoopWork::WithLayers | LoopWork::Reserved { layers: true, .. });
    let reserved = matches!(work, LoopWork::Reserved { .. });
    let norm_bbox = bbox_filter.map(normalize_bbox);
    let cont_axes = norm_bbox.map(bbox_axis_eps);

    let mut prepared = None;
    let mut open_segments_processed = 0usize;
    let candidate_indices = match work {
        LoopWork::Reserved { plan: Some(plan), .. } => {
            open_segments_processed = plan.singles;
            prepared = Some(plan.jobs);
            Some(plan.rows)
        }
        LoopWork::NativePaper(ids) => Some(ids),
        _ => norm_bbox.map(|nb| {
            let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
            let mut idxs: Vec<usize> = scene
                .entity_rtree
                .locate_in_envelope_intersecting(env)
                .map(|item| item.data)
                .collect();
            idxs.sort_unstable();
            idxs
        }),
    };

    let _local_budget_guard = if !reserved {
        let est_bytes = match &candidate_indices {
            Some(ids) => estimate_loop_workspace(
                ids.iter().map(|&i| &scene.entities[i]),
                compute_per_layer,
            ),
            None => estimate_loop_workspace(scene.entities.iter(), compute_per_layer),
        };
        match crate::memory_budget::reserve("closed loops", est_bytes) {
            Ok(g) => Some(g),
            Err(reason) => {
                return LoopOverlaySummary {
                    overlay_error: OverlayError::default(),
                    clip_area: None,
                    #[cfg(test)]
                    traces: vec![],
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
                    by_layer_certainty: HashMap::new(),
                    loops_incomplete: true,
                    degraded: true,
                    degraded_reasons: vec![reason],
                    partial_reasons: Vec::new(),
                    loop_work_used: None,
                    loop_work_limit: None,
                    loop_elapsed_ms: None,
                    excluded_nonplot_layers: Vec::new(),
                    gap_tol_applied: gap_tol_opt.filter(|gt| gt.is_finite() && *gt > 0.0),
                    gap_snapped_count: 0,
                };
            }
        }
    } else {
        None
    };

    let med_text_h_world = match &candidate_indices {
        Some(ids) if native_paper => median_text_height(ids.iter().map(|&i| &scene.entities[i])),
        _ => median_text_height_world(scene),
    };
    let CollectedSceneAreaInputs {
        mut by_space,
        excluded_nonplot_map,
    } = collect_scene_area_inputs(
        scene,
        candidate_indices,
        (
            &AreaCollectScope {
                layers,
                frozen_layers: None,
                norm_bbox,
                include_nonplot_layers,
                include_occluded,
            },
            gap_tol_opt,
        ),
    );

    let m2_factor = scene.units.to_meters.map(|m| m * m);
    let mut rows: Vec<ClosedLoopRow> = Vec::new();
    let mut ring_buffer = RingBuffer::default();
    #[cfg(test)]
    let mut traces = Vec::new();
    let mut overlay_error = OverlayError::default();
    let overlay_budget = OverlayBudget::default();
    let mut total_net_area = 0.0_f64;
    let mut total_gross_area = 0.0_f64;
    let mut total_hatch_area = 0.0_f64;
    let mut overlay_shapes_count = 0usize;
    let mut stitched_open_cycles = 0usize;
    let mut gap_snapped_count = 0usize;
    let gap_tol_applied = gap_tol_opt.filter(|gt| gt.is_finite() && *gt > 0.0);
    let mut by_layer_net_area: HashMap<String, f64> = HashMap::new();
    let mut by_layer_used_approx: HashMap<String, bool> = HashMap::new();
    let mut incomplete_layers = HashSet::new();
    let mut unresolved_layers = 0;
    let mut degraded_reasons = collect_scene_input_degradations(scene);
    let mut any_incomplete = !degraded_reasons.is_empty();
    let mut any_area_degraded = any_incomplete;
    let mut used_curve_approx = false;
    let mut trace_per_layer_restitch_layers = 0usize;
    let mut trace_per_layer_restitch_segs = 0usize;
    let mut trace_overlay_calls = 0usize;
    let mut clip_area = None;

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

        let whole = stitch_open_segments_for_space(
            scene,
            &bucket.open_segments,
            scale,
            med_text_h_world,
            gap_tol_opt,
            compute_per_layer,
            prepared.take(),
            Some(&overlay_budget.loop_work),
        );
        drop(bucket.open_segments);
        open_segments_processed += whole.processed;
        gap_snapped_count += whole.gap_snapped;
        used_curve_approx |= whole.used_approx;
        for key in whole.approximate_layers {
            by_layer_used_approx.insert(key, true);
        }
        let mut reasons = whole.reasons;
        if whole.any_step_trunc {
            reasons.push("loop_cycle_step_limit_reached".to_owned());
        }
        for reason in reasons {
            any_incomplete = true;
            any_area_degraded = true;
            if !degraded_reasons.contains(&reason) {
                degraded_reasons.push(reason);
            }
        }
        stitched_open_cycles += whole.stitched.len();
        let stitched_world = whole.stitched;
        let per_layer_stitched = whole.isolated;
        let ran_per_layer_open_stitching = !per_layer_stitched.is_empty();
        trace_per_layer_restitch_layers += per_layer_stitched.len();
        trace_per_layer_restitch_segs += whole.restitch_segs;

        let mut all_overlay_inputs: Vec<AreaContour> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched_world.len());
        let mut by_layer_inputs: HashMap<String, Vec<usize>> = HashMap::new();

        struct RawLoopWorld {
            // Outer ring first, then any intrinsic holes. Only the outer ring becomes row vertices.
            inputs: std::ops::Range<usize>,
            origins: LoopOrigins,
            layer: String,
            is_mixed: bool,
            source_layers: Vec<String>,
            src: &'static str,
            area_space: f64,
            perim_space: f64,
            stitched_center: Option<[f64; 2]>,
            bbox_world: [f64; 4],
        }
        let mut raw_loops: Vec<RawLoopWorld> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched_world.len());

        let mut reusable_ov = FloatOverlay::<[f64; 2], i64>::new_empty(
            Default::default(),
            Default::default(),
            64,
        );
        let mut shifted = Vec::new();
        for ci in bucket.closed_contours {
            if !overlay_budget
                .loop_work
                .check_contour_count(raw_loops.len() + 1, "contour_preparation")
                || !overlay_budget
                    .loop_work
                    .charge_work((ci.pts.len() as u64).max(4), "contour_preparation")
            {
                break;
            }
            let Some(local) = ci.prepare(&mut reusable_ov, &mut ring_buffer, &mut shifted) else {
                continue;
            };
            if local.shapes.is_some()
                && !overlay_budget
                    .loop_work
                    .charge_work((ci.pts.len() as u64).saturating_mul(4), "self_intersection_split")
            {
                break;
            }
            if ci.gap_bridged {
                gap_snapped_count += 1;
                *by_layer_used_approx
                    .entry(ci.layer.to_ascii_lowercase())
                    .or_insert(false) = true;
            }
            let [ci_ox, ci_oy, _, _] = local.bbox;
            let ci_eps_area = local.eps_area;
            if let Some(shapes) = local.shapes {
                // Self-touching / self-intersecting contour (e.g. A04 keyhole):
                // Preserve outer ring AND ALL intrinsic hole rings (`shape[1..]`).
                if ci.is_curved {
                    used_curve_approx = true;
                    *by_layer_used_approx
                        .entry(ci.layer.to_ascii_lowercase())
                        .or_insert(false) = true;
                }
                for shape in shapes {
                    let mut holes = shape.into_iter();
                    let Some(mut outer_world) = holes.next() else {
                        continue;
                    };
                    let Some(mut shape_net_area) = split_ring_area(&outer_world, ci_eps_area) else {
                        continue;
                    };
                    let perim_space = polyline_perimeter(&outer_world, true);
                    restore_ring_origin(&mut outer_world, ci_ox, ci_oy);
                    let Some(bb_world) = bbox_from_points(&outer_world) else {
                        continue;
                    };
                    if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                        if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                            continue;
                        }
                    }
                    let mut hole_area = 0.;
                    let start = all_overlay_inputs.len();
                    all_overlay_inputs.push((outer_world, None, None, None, ci.is_curved));
                    for mut hole_world in holes {
                        if let Some(ha) = split_ring_area(&hole_world, ci_eps_area) {
                            shape_net_area -= ha;
                            hole_area += ha;
                            restore_ring_origin(&mut hole_world, ci_ox, ci_oy);
                            all_overlay_inputs.push((hole_world, None, None, None, ci.is_curved));
                        }
                    }
                    let inputs = start..all_overlay_inputs.len();
                    if compute_per_layer {
                        by_layer_inputs.entry(ci.layer.to_ascii_lowercase()).or_default()
                            .extend(inputs.clone());
                    }
                    if shape_net_area > ci_eps_area {
                        raw_loops.push(RawLoopWorld {
                            inputs,
                            origins: LoopOrigins {
                                contours: ci.rows.clone(),
                                basis: loop_measure::Basis::Split { holes: hole_area * inv_scale2 },
                                ..Default::default()
                            },
                            layer: ci.layer.clone(),
                            is_mixed: false,
                            source_layers: Vec::new(),
                            src: ci.src,
                            area_space: shape_net_area,
                            perim_space,
                            stitched_center: None,
                            bbox_world: bb_world,
                        });
                    }
                }
            } else {
                // Keep exact unquantized vertices, analytic area, analytic perimeter & analytic bbox (A08!).
                let bb_world = ci.exact_bbox.unwrap_or(local.bbox);
                if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                        continue;
                    }
                }
                let exact_space_area = ci.exact_area.map(|a| a * scale * scale);
                let area_space =
                    exact_space_area.unwrap_or_else(|| contour_signed_area(local.shifted).abs());
                let perim_space = ci
                    .exact_perim
                    .map(|p| p * scale)
                    .unwrap_or_else(|| polyline_perimeter(local.shifted, true));
                if ci.src == "spline" || (ci.is_curved && exact_space_area.is_none()) {
                    used_curve_approx = true;
                    *by_layer_used_approx
                        .entry(ci.layer.to_ascii_lowercase())
                        .or_insert(false) = true;
                }
                let start = all_overlay_inputs.len();
                all_overlay_inputs.push((
                    ci.pts.into_owned(), exact_space_area, ci.arc,
                    ci.curve_segments.map(<[_]>::to_vec), ci.is_curved,
                ));
                if compute_per_layer {
                    by_layer_inputs.entry(ci.layer.to_ascii_lowercase()).or_default().push(start);
                }
                raw_loops.push(RawLoopWorld {
                    inputs: start..start + 1,
                    origins: LoopOrigins {
                        basis: loop_measure::Basis::Contour {
                            joined: ci.rows.len() > 1,
                            area: ci.exact_area.is_some(),
                            length: ci.exact_perim.is_some(),
                        },
                        contours: ci.rows,
                        ..Default::default()
                    },
                    layer: ci.layer,
                    is_mixed: false,
                    source_layers: Vec::new(),
                    src: ci.src,
                    stitched_center: None,
                    area_space,
                    perim_space,
                    bbox_world: bb_world,
                });
            }
        }

        // Share recovered bounds by input index. Only whole-space contours
        // contribute to the published net area, even when layers are rebuilt.
        let mut bounds = FxHashMap::default();
        let mut budget = spline_nodes::SamplingBudget::new();
        let mut record = |i, curved, segmented: bool, pts: &[[f64; 2]], origins: &LoopOrigins| {
            if curved && (!segmented || origins.edges.iter().any(|(_, edge)| {
                scene.entities[edge.chord[0]].etype == "SPLINE"
            })) {
                let result = spline_nodes::sampled_ring_bound(scene, pts, origins, &mut budget);
                bounds.insert(i, CurveEvidence {
                    bound: result,
                    spline_partition: origins.spline_partition,
                });
            }
        };
        for cyc in stitched_world {
            if !overlay_budget
                .loop_work
                .check_contour_count(raw_loops.len() + 1, "stitched_contour_assembly")
                || !overlay_budget
                    .loop_work
                    .charge_work((cyc.pts.len() as u64).max(4), "stitched_contour_assembly")
            {
                break;
            }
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
                let origin = [bb_world[0], bb_world[1]];
                let (poly_a, perim_space, center) = ring_buffer.with_ring(&pts_world, origin, |poly| {
                    use geo::{Area, Euclidean, Length};
                    let area = poly.unsigned_area();
                    let perimeter = cyc.exact_perim.unwrap_or_else(|| Euclidean.length(poly.exterior()));
                    let center = RingBuffer::center(poly, pts_world.len(), area, origin);
                    (area, perimeter, center)
                });
                let cyc_curved = cyc.used_approx
                    || cyc.curve_segments.is_some()
                    || cyc
                        .exact_area
                        .is_some_and(|ea| poly_a > 0.0 && (ea - poly_a).abs() / ea.max(1e-12) > 1e-7);
                let area_space = cyc.exact_area.unwrap_or(poly_a);
                let start = all_overlay_inputs.len();
                record(start, cyc_curved, cyc.curve_segments.is_some(), &pts_world, &cyc.origins);
                all_overlay_inputs.push((
                    pts_world, cyc.exact_area, None, cyc.curve_segments, cyc_curved,
                ));
                if compute_per_layer && cyc.reuse_for_layer && !cyc.is_mixed {
                    by_layer_inputs.entry(ly.to_ascii_lowercase()).or_default().push(start);
                }
                raw_loops.push(RawLoopWorld {
                    inputs: start..start + 1,
                    origins: LoopOrigins {
                        basis: loop_measure::Basis::Stitched {
                            area: cyc.exact_area.is_some(),
                            length: cyc.exact_perim.is_some(),
                            approximate: cyc.used_approx,
                        },
                        ..cyc.origins
                    },
                    layer: ly,
                    is_mixed: cyc.is_mixed,
                    source_layers: cyc.source_layers,
                    src: "stitched_segments",
                    stitched_center: Some(center),
                    area_space,
                    perim_space,
                    bbox_world: bb_world,
                });
            }
        }
        // Only the prefix belongs to the whole space. Independent layer reconstructions
        // may overlap it and must never contribute to the whole-space union or row IDs.
        let whole_len = all_overlay_inputs.len();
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
                    let poly_a = signed_walk_area(pts_world.iter().map(|&[x, y]| {
                        [x - bb_world[0], y - bb_world[1]]
                    })).abs();
                    let cyc_curved = cyc.used_approx
                        || cyc.curve_segments.is_some()
                        || cyc.exact_area.is_some_and(|ea| {
                            poly_a > 0.0 && (ea - poly_a).abs() / ea.max(1e-12) > 1e-7
                        });
                    if crate::cad_trace::is_enabled() {
                        record(all_overlay_inputs.len(), cyc_curved, cyc.curve_segments.is_some(), &pts_world, &cyc.origins);
                    }
                    entry.push(all_overlay_inputs.len());
                    all_overlay_inputs.push((
                        pts_world,
                        cyc.exact_area,
                        None,
                        cyc.curve_segments,
                        cyc_curved,
                    ));
                }
            }
        }

        crate::cad_trace!("area.before_overlay",
            "contours" => whole_len,
            "layers" => by_layer_inputs.len(),
            "layer_only" => all_overlay_inputs.len() - whole_len,
            "row_points" => raw_loops.iter().map(|r| all_overlay_inputs[r.inputs.start].0.len()).sum::<usize>(),
            "shared_layer_points" => by_layer_inputs.values().flatten().filter(|&&i| i < whole_len)
                .map(|&i| all_overlay_inputs[i].0.len()).sum::<usize>(),
            "whole_curve_segments" => all_overlay_inputs[..whole_len].iter()
                .map(|c| c.3.as_ref().map_or(0, Vec::len)).sum::<usize>(),
        );
        #[cfg(test)]
        {
            let mut trace = area_trace::Space {
                space: space_name.clone(), factor: inv_scale2, inputs: whole_len,
                ..Default::default()
            };
            if layer_probe::review_option("boundaries") {
                let wanted = layer_probe::selected_inputs(&space_name);
                trace.boundaries.reserve(whole_len);
                for r in &raw_loops {
                    for i in r.inputs.clone() {
                        assert_eq!(i, trace.boundaries.len());
                        let pts = &all_overlay_inputs[i].0;
                        let boundary = area_trace::Boundary::capture(&r.origins, pts);
                        if let Some(key) = wanted.get(&i) {
                            assert_eq!(key, &boundary.key, "stale boundary selection");
                            trace.selected.insert(i, serde_json::json!({
                                "points":pts, "origins":r.origins, "key":key,
                            }));
                        }
                        trace.boundaries.push(boundary);
                    }
                }
                assert_eq!(trace.boundaries.len(), whole_len);
                assert_eq!(trace.selected.len(), wanted.len());
            }
            traces.push(trace);
        }
        let evidence = (!bounds.is_empty()).then_some(&bounds);
        let mut space_error = OverlayError::default();
        let mut aliases = FxHashMap::default();
        let (net_space, gross_space, shapes_cnt, incomplete, overlay_curved) =
            if overlay_budget.loop_work.is_exceeded() {
                (0.0, 0.0, 0, true, false)
            } else {
                partitioned_area_with_identity(
                    &all_overlay_inputs[..whole_len],
                    0..whole_len,
                    evidence,
                    &mut space_error,
                    &overlay_budget,
                    Some(&mut aliases),
                    #[cfg(test)]
                    traces.last_mut(),
                )
            };
        overlay_error.merge(space_error, inv_scale);
        if compute_per_layer && !incomplete && !scene.model_clips.is_empty()
            && scene.active_layout.eq_ignore_ascii_case("Model")
        {
            clip_area = Some(if clip_area.is_some() || scale != 1.0 {
                Err("multiple_model_spaces")
            } else {
                source::clip_area(
                    scene, &all_overlay_inputs[..whole_len],
                    raw_loops.iter().map(|r| (r.inputs.clone(), &r.origins)), net_space, &overlay_budget,
                )
            });
        }
        crate::cad_trace!("area.after_overlay", "incomplete" => incomplete);
        trace_overlay_calls += 1;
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

        if compute_per_layer && !overlay_budget.loop_work.is_exceeded() {
            if by_layer_inputs.len() == 1
                && !ran_per_layer_open_stitching
                && by_layer_inputs
                    .values()
                    .next()
                    .is_some_and(|v| v.len() == whole_len)
            {
                if let Some((ly_key, _)) = by_layer_inputs.into_iter().next() {
                    if overlay_curved {
                        *by_layer_used_approx.entry(ly_key.clone()).or_insert(false) = true;
                    }
                    if world_net > 0.0 {
                        *by_layer_net_area.entry(ly_key).or_insert(0.0) += world_net;
                    }
                }
            } else {
                let mut entries: Vec<_> = by_layer_inputs.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                trace_overlay_calls += entries.len();
                let evaluate = |(key, indices): (String, Vec<usize>)| {
                    if overlay_budget.loop_work.is_exceeded() {
                        return (key, 0.0, true, false, false);
                    }
                    let mut error = OverlayError::default();
                    let (net, _, _, partial, curved) =
                        partitioned_area_indices(&all_overlay_inputs, indices.into_iter(), evidence,
                            &mut error, &overlay_budget, #[cfg(test)] None);
                    (key, net * inv_scale2, partial, curved, error.unresolved_containment)
                };
                let layer_nets: Vec<_> =
                    if !overlay_budget.loop_work.is_active() && entries.len() >= 2 && whole_len >= 128 {
                        let request = crate::mcp_stdio::RequestContext::capture();
                        entries.into_par_iter().map(|entry| request.run(|| evaluate(entry))).collect()
                    } else {
                        entries.into_iter().map(evaluate).collect()
                    };
                for (key, net, partial, curved, unresolved) in layer_nets {
                    if partial {
                        if incomplete_layers.insert(key) && unresolved {
                            unresolved_layers += 1;
                        }
                        continue;
                    }
                    if curved {
                        by_layer_used_approx.insert(key.clone(), true);
                    }
                    if net > 0.0 {
                        *by_layer_net_area.entry(key).or_default() += net;
                    }
                }
            }
        }

        if incomplete {
            any_incomplete = true;
            any_area_degraded = true;
            if let Some(lb_reason) = overlay_budget.loop_work.format_exceeded_reason() {
                if !degraded_reasons.contains(&lb_reason) {
                    degraded_reasons.push(lb_reason);
                }
            } else {
                degraded_reasons.push(if space_error.unresolved_containment {
                    "unresolved_curve_containment"
                } else {
                    "conic_overlay_point_budget"
                }.into());
            }
        }
        all_overlay_inputs.truncate(whole_len);
        crate::cad_trace!("area.before_rows", "rows" => raw_loops.len());
        // Publish the same representatives as the overlay. Split contours
        // must agree on intrinsic holes too, not just on the outer boundary.
        let mut published: FxHashMap<(usize, usize), (usize, usize)> = FxHashMap::default();
        for mut rl in raw_loops {
            let outer = rl.inputs.start;
            #[cfg(test)]
            rl.origins.area_inputs.extend(rl.inputs.clone().map(|i| (traces.len() - 1, i)));
            let bb = rl.bbox_world;
            let rl_diag = (bb[2] - bb[0]).hypot(bb[3] - bb[1]);
            if !rl_diag.is_finite() || rl_diag <= 0.0 {
                continue;
            }
            let rl_eps_len = local_length_tolerance(rl_diag);
            let rl_eps_area = area_floor(&all_overlay_inputs[outer], rl_eps_len * rl_eps_len);
            if rl.area_space <= rl_eps_area {
                continue;
            }
            let identity = |i: usize| aliases.get(&i).copied().unwrap_or(i);
            let key = (identity(outer), rl.inputs.len());
            let prior = published.get(&key).copied().filter(|&(_, first)| {
                (1..rl.inputs.len()).all(|j| identity(first + j) == identity(outer + j))
            });
            if let Some((prior, _)) = prior {
                let kept = Arc::make_mut(&mut rows[prior].origins);
                kept.merge_duplicate_evidence(&mut rl.origins);
                #[cfg(test)]
                kept.area_inputs.extend(rl.origins.area_inputs);
                kept.duplicates.extend(rl.origins.contours);
                kept.duplicates.extend(rl.origins.edges.iter().map(|(_, o)| o.chord[0]));
                continue;
            }
            published.insert(key, (rows.len(), outer));
            let area = rl.area_space * inv_scale2;
            let perimeter = rl.perim_space * inv_scale;
            let contour = &mut all_overlay_inputs[outer];
            let support = contour_identity::support(contour.2, contour.3.as_deref());
            rl.origins.support = support.map(Box::new);
            let world_pts = std::mem::take(&mut contour.0);
            let centroid = rl.stitched_center
                .unwrap_or_else(|| ring_buffer.compute(&world_pts, [bb[0], bb[1]]));

            let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
            let mut text_hits: Vec<usize> = scene
                .text_rtree
                .locate_in_envelope_intersecting(env)
                .filter(|hit| !native_paper || scene.entities[hit.data].space.eq_ignore_ascii_case(&scene.active_layout))
                .filter_map(|cand| {
                    let p = *cand.geom();
                    if support.map_or_else(|| point_in_polygon(p[0], p[1], &world_pts),
                        |arc| contour_identity::contains_point(arc, p)) {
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
                measurement: None,
                origins: Arc::new(rl.origins),
                endpoint_cluster: None,
                touching_hole_candidate: None,
                id: 0,
                layer: rl.layer,
                layer_kind: if rl.is_mixed {
                    "mixed".to_string()
                } else {
                    "single".to_string()
                },
                source_layers: rl.source_layers,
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

    let mut partial_reasons = Vec::new();
    let loop_budget_tripped = overlay_budget.loop_work.is_exceeded();
    if let Some(lb_reason) = overlay_budget.loop_work.format_exceeded_reason() {
        any_area_degraded = true;
        any_incomplete = true;
        overlay_error = OverlayError::default();
        overlay_shapes_count = 0;
        clip_area = Some(Err("loop_budget_exceeded"));
        degraded_reasons.retain(|r| !r.starts_with("loop_budget_exceeded("));
        degraded_reasons.push(lb_reason.clone());
        partial_reasons.push(lb_reason);
    }
    if overlay_budget.exhausted() {
        // Which component runs first depends on Rayon scheduling. Do not
        // expose schedule-dependent partial sums or estimated precision.
        any_area_degraded = true;
        any_incomplete = true;
        total_gross_area = 0.;
        overlay_error = OverlayError::default();
        overlay_shapes_count = 0;
        clip_area = Some(Err("conic_overlay_point_budget"));
        degraded_reasons.retain(|r| r != "conic_overlay_point_budget");
        degraded_reasons.push(format!("conic_overlay_point_budget(total_limit={})", overlay_budget.limit));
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
    let mut by_layer_certainty: HashMap<String, AreaCertainty> = HashMap::new();
    let (out_net, out_gross, out_net_lb, out_gross_lb, area_certainty) = if any_area_degraded {
        by_layer_net_area.clear();
        let certainty = if rows.is_empty() && !(loop_budget_tripped && !scene.entities.is_empty()) {
            AreaCertainty::Unavailable
        } else {
            AreaCertainty::Partial
        };
        for ly_key in by_layer_used_approx.into_keys() {
            by_layer_certainty.insert(ly_key, certainty);
        }
        (None, None, None, Some(total_gross_area), certainty)
    } else {
        for (ly_key, approx) in by_layer_used_approx {
            by_layer_certainty.insert(
                ly_key,
                if approx {
                    AreaCertainty::Approximate
                } else {
                    AreaCertainty::Exact
                },
            );
        }
        let certainty = if used_curve_approx {
            AreaCertainty::Approximate
        } else {
            AreaCertainty::Exact
        };
        (Some(total_net_area), Some(total_gross_area), None, None, certainty)
    };
    if !incomplete_layers.is_empty() && !any_area_degraded {
        if unresolved_layers > 0 {
            degraded_reasons.push(format!("layer_unresolved_curve_containment({unresolved_layers})"));
        }
        if incomplete_layers.len() > unresolved_layers {
            degraded_reasons.push(format!("layer_conic_overlay_point_budget({})",
                incomplete_layers.len() - unresolved_layers));
        }
        for layer in incomplete_layers {
            by_layer_net_area.remove(&layer);
            by_layer_certainty.insert(layer, AreaCertainty::Unavailable);
        }
    }
    degraded_reasons.extend_from_slice(&scene.projection_errors);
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

    crate::cad_trace!(
        "area.loops_summary",
        "compute_per_layer" => compute_per_layer,
        "open_segs" => open_segments_processed,
        "restitch_layers" => trace_per_layer_restitch_layers,
        "restitch_segs" => trace_per_layer_restitch_segs,
        "overlay_calls" => trace_overlay_calls,
        "rows" => rows.len(),
        "degraded" => degraded
    );

    let report_budget_telemetry =
        overlay_budget.loop_work.is_active() || overlay_budget.loop_work.is_exceeded();
    let loop_work_used = report_budget_telemetry.then(|| overlay_budget.loop_work.work_used());
    let loop_work_limit = overlay_budget.loop_work.work_limit();
    let loop_elapsed_ms = overlay_budget.loop_work.virtual_elapsed_ms();

    LoopOverlaySummary {
        overlay_error,
        clip_area,
        #[cfg(test)]
        traces,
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
        by_layer_certainty,
        loops_incomplete: any_incomplete,
        degraded,
        degraded_reasons,
        partial_reasons,
        loop_work_used,
        loop_work_limit,
        loop_elapsed_ms,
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
    compute_closed_loops_with_all_opts_budgeted(
        scene, layers, bbox_filter, gap_tol_opt, include_nonplot_layers, include_occluded,
        LoopWork::Whole,
    )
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
    scaled_closed_loops(scene, layers, bbox, min_area, include_vertices, limit,
        include_nonplot_layers, gap_tol_opt, include_occluded, None, None)
}

// Keep cached vertices and filter thresholds in drawing space. Apply the
// caller's scale to each reported measurement once, before final rounding.
#[allow(clippy::too_many_arguments)]
fn scaled_closed_loops(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
    gap_tol_opt: Option<f64>,
    include_occluded: bool,
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
) -> ClosedLoopsResult {
    let eff_gap = gap_tol_opt.filter(|g| g.is_finite() && *g >= 0.0);
    let computed: CachedAllLoops;
    let cached: &CachedAllLoops = if layers.is_empty()
        && bbox.is_none()
        && !include_nonplot_layers
        && eff_gap.is_none()
        && !include_occluded
        && !overlay_budget::has_custom_loop_budget()
    {
        match scene.try_closed_loops_all() {
            Ok(loops) => loops,
            Err(reason) => {
                computed = CachedAllLoops::unavailable(reason);
                &computed
            }
        }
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
    let length_scale = scale_arg.unwrap_or(1.);
    let area_scale = length_scale * length_scale;
    let scaled_area = |a: f64| crate::round_sig12(a * area_scale);
    let net_raw = cached.total_net_area.map(|a| a * area_scale);
    let total_net_area_out = net_raw.map(crate::round_sig12);
    let total_gross_area_out = cached.total_gross_area.map(scaled_area);
    let total_net_area_lb_out = cached.total_net_area_lower_bound.map(scaled_area);
    let total_gross_area_lb_out = cached.total_gross_area_lower_bound.map(scaled_area);
    let hatch_area_out = scaled_area(cached.hatch_area);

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
    let local_dim_samples = scene.dim_samples_view(norm_bbox);
    let (resolved_to_m, calibrated_scale, scale_source, mut area_m2_unavailable_reason, emit_unit_warn) =
        crate::resolve_m_per_cad_with_vote(
            explicit_to_m,
            scale_arg,
            scene.units.insunits_code,
            scene.units.to_meters,
            raw_unit_mismatch.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            None,
        );
    // Guarantee by construction: every loop's `area_m2` uses the EXACT SAME `resolved_to_m`
    // as `total_net_area_m2` (so `loops[].area_m2` and `total_net_area_m2` can NEVER contradict).
    let mut total = 0;
    let capacity = if norm_bbox.is_some() || min_area > 0.0 {
        0
    } else if limit == 0 {
        cached.rows.len()
    } else {
        limit.min(cached.rows.len())
    };
    let mut loops = Vec::with_capacity(capacity);
    let mut clustered_loop_count = 0;
    let mut touching_holes = 0usize;
    for row in &cached.rows {
        if row.area < min_area {
            continue;
        }
        if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
            if !bbox_contained_in_axes(row.bbox, nb, ex, ey) {
                continue;
            }
        }
        total += 1;
        clustered_loop_count += usize::from(row.origins.cluster.is_some());
        touching_holes += usize::from(row.origins.touching_hole.is_some());
        if limit != 0 && total > limit {
            continue;
        }
        loops.push(ClosedLoopRow {
            measurement: Some(row.measure_row(scene, length_scale)),
            id: row.id,
            origins: Arc::clone(&row.origins),
            endpoint_cluster: row.origins.cluster_detail(scene),
            touching_hole_candidate: row.origins.hole_detail(scene),
            layer: row.layer.clone(),
            layer_kind: row.layer_kind.clone(),
            source_layers: row.source_layers.clone(),
            area_m2: resolved_to_m.map(|m| crate::round_sig12(row.area * area_scale * m * m)),
            area: scaled_area(row.area),
            perimeter: crate::round_sig12(row.perimeter * length_scale),
            centroid: row.centroid,
            bbox: row.bbox,
            vertices: if include_vertices { row.vertices.clone() } else { Vec::new() },
            contained_texts: row.contained_texts.clone(),
            source: row.source.clone(),
        });
    }
    let returned = loops.len();
    let total_net_area_m2 = match (net_raw, resolved_to_m) {
        (Some(net), Some(m)) => Some(crate::round_sig12(net * m * m)),
        _ => None,
    };
    if cached.total_net_area.is_none() {
        let mut derived = crate::derive_area_m2_unavailable_reason(
            &cached.degraded_reasons,
            area_m2_unavailable_reason,
        );
        if !crate::has_doc_completeness_degradation(&cached.degraded_reasons)
            && cached
                .degraded_reasons
                .iter()
                .any(|r| r.starts_with("loop_budget_exceeded"))
        {
            derived = "loop_budget_exceeded".to_string();
        }
        area_m2_unavailable_reason = Some(derived);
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
                area_scale,
            )
        } else {
            Vec::new()
        };
    let header_insunits_area_m2 = if is_model_space
        && total_net_area_m2.is_none()
        && explicit_to_m.is_none()
        && scale_arg.is_none()
        && scene.units.insunits_code != 0
        && raw_unit_mismatch.is_none()
        && area_m2_unavailable_reason.as_deref() == Some("no_calibrating_dimensions")
    {
        match (net_raw, scene.units.to_meters) {
            (Some(net), Some(hm)) => Some(crate::round_sig12(net * hm * hm)),
            _ => None,
        }
    } else {
        None
    };
    let area_m2_confidence =
        crate::area_m2_confidence_label(total_net_area_m2, header_insunits_area_m2);
    let total_net_area_m2_declared = if emit_unit_warn {
        match (net_raw, raw_unit_mismatch.as_ref()) {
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
        net_area_error: NetAreaError::new(net_raw, total_net_area_out, cached.area_certainty)
            .with_union(cached.overlay_error, length_scale),
        total_net_area: total_net_area_out,
        total_gross_area: total_gross_area_out,
        total_net_area_lower_bound: total_net_area_lb_out,
        total_gross_area_lower_bound: total_gross_area_lb_out,
        hatch_area: hatch_area_out,
        total_net_area_m2,
        header_insunits_area_m2,
        area_m2_confidence,
        meters_per_scaled_unit: resolved_to_m,
        scale_zones,
        total_net_area_m2_declared,
        calibrated_scale,
        measure_scale: scale_arg,
        scale_source,
        area_m2_unavailable_reason,
        loops,
        clustered_loop_count,
        touching_hole_candidate_count: std::num::NonZeroUsize::new(touching_holes),
        excluded_nonplot_layers: cached.excluded_nonplot_layers.clone(),
        unit_mismatch_warning,
        paper: None,
        viewports: None,
        model_visible_union: None,
        gap_tol_applied: cached.gap_tol_applied,
        gap_snapped_count: cached.gap_tol_applied.map(|_| cached.gap_snapped_count),
        partial_reasons: cached.partial_reasons.clone(),
        loop_work_used: cached.loop_work_used,
        loop_work_limit: cached.loop_work_limit,
        loop_elapsed_ms: cached.loop_elapsed_ms,
    }
}

/// An oblique view has no unique inverse without a source plane and depth.
fn viewport_model_clip(vp: &Viewport, paper: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
    let [a, b, c, d, tx, ty] = viewport_placement(vp).to_affine2d();
    let inverse = nalgebra::Matrix2::new(a, b, c, d).try_inverse()?;
    paper.iter().map(|&[x, y]| {
        let p = inverse * nalgebra::Vector2::new(x - tx, y - ty);
        (p.x.is_finite() && p.y.is_finite()).then_some([p.x, p.y])
    }).collect()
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

/// Clipped model-space region returned by `evaluate_clipped_model_region`.
struct ClippedModelRegion {
    gross_area: Option<f64>,
    net_area: Option<f64>,
    area_certainty: AreaCertainty,
    gross_contours_world: Vec<Vec<[f64; 2]>>,
    net_contours_world: Vec<Vec<[f64; 2]>>,
    has_curved_world_contours: bool,
    degraded_reasons: Vec<String>,
}

/// Request-scoped prepared model-space contours for a specific `(layers_filter, frozen_layers,
/// include_nonplot_layers)` visibility set so multiple viewports and `model_visible_union`
/// sharing identical visibility never re-collect or re-stitch open segments.
struct PreparedModelRegionContours<C = AreaContour> {
    contours: Vec<C>,
    source_approx: Vec<bool>,
    bboxes: Vec<[f64; 4]>,
    degraded_reasons: Vec<String>,
    empty_scene: bool,
}

fn prepare_model_region_contours(
    model_scene: &NormalizedScene,
    layers_filter: &[String],
    frozen_layers: &HashSet<String>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
) -> PreparedModelRegionContours {
    let input_degraded = collect_scene_input_degradations(model_scene);
    if !input_degraded.is_empty() {
        return PreparedModelRegionContours {
            contours: Vec::new(),
            source_approx: Vec::new(),
            bboxes: Vec::new(),
            degraded_reasons: input_degraded,
            empty_scene: model_scene.entities.is_empty(),
        };
    }

    let CollectedSceneAreaInputs { mut by_space, .. } = collect_scene_area_inputs(
        model_scene,
        None,
        (
            &AreaCollectScope {
                layers: layers_filter,
                frozen_layers: Some(frozen_layers),
                norm_bbox: None,
                include_nonplot_layers,
                include_occluded,
            },
            gap_tol,
        ),
    );

    let med_text_h_world = median_text_height_world(model_scene);
    let mut space_names: Vec<String> = by_space.keys().cloned().collect();
    space_names.sort();

    let mut contours: Vec<AreaContour> = Vec::new();
    let mut source_approx: Vec<bool> = Vec::new();
    let mut degraded_reasons: Vec<String> = Vec::new();
    let mut seen_reasons: HashSet<String> = HashSet::new();
    let mut ring_buffer = RingBuffer::default();
    let mut reusable_ov = FloatOverlay::<[f64; 2], i64>::new_empty(
        Default::default(),
        Default::default(),
        64,
    );

    for space_name in space_names {
        let Some(bucket) = by_space.remove(&space_name) else {
            continue;
        };
        let scale = model_scene.space_scale(&space_name);
        let inv_scale = 1.0 / scale;
        let inv_scale2 = inv_scale * inv_scale;

        let region_budget = overlay_budget::has_custom_loop_budget()
            .then(overlay_budget::LoopWorkBudget::from_env);
        if !bucket.open_segments.is_empty() {
            let stitched = stitch_open_segments_for_space(
                model_scene,
                &bucket.open_segments,
                scale,
                med_text_h_world,
                gap_tol,
                false,
                None,
                region_budget.as_ref(),
            );
            for r in stitched.reasons {
                if seen_reasons.insert(r.clone()) {
                    degraded_reasons.push(r);
                }
            }
            if stitched.any_step_trunc
                && seen_reasons.insert("loop_cycle_step_limit_reached".to_string())
            {
                degraded_reasons.push("loop_cycle_step_limit_reached".to_string());
            }
            for cyc in stitched.stitched {
                if cyc.pts.len() >= 3 {
                    let Some(bb) = bbox_from_points(&cyc.pts) else {
                        continue;
                    };
                    let shifted: Vec<[f64; 2]> = cyc
                        .pts
                        .iter()
                        .map(|&[x, y]| [x - bb[0], y - bb[1]])
                        .collect();
                    let poly_a = contour_signed_area(&shifted).abs();
                    let exact_world = cyc.exact_area.map(|a| a * inv_scale2);
                    let cyc_curved = cyc.used_approx
                        || cyc.curve_segments.is_some()
                        || cyc.exact_area.is_some_and(|ea| {
                            poly_a > 0.0 && (ea - poly_a).abs() / ea.max(1e-12) > 1e-7
                        });
                    contours.push((
                        cyc.pts,
                        exact_world,
                        None,
                        cyc.curve_segments,
                        cyc_curved,
                    ));
                    source_approx.push(cyc.used_approx);
                }
            }
        }

        let mut shifted = Vec::new();
        for ci in bucket.closed_contours {
            if let Some(ref lb) = region_budget {
                if !lb.check_contour_count(contours.len() + 1, "contour_preparation")
                    || !lb.charge_work((ci.pts.len() as u64).max(4), "contour_preparation")
                {
                    if let Some(r) = lb.format_exceeded_reason() {
                        if seen_reasons.insert(r.clone()) {
                            degraded_reasons.push(r);
                        }
                    }
                    break;
                }
            }
            let Some(local) = ci.prepare(&mut reusable_ov, &mut ring_buffer, &mut shifted) else {
                continue;
            };
            if local.shapes.is_some() {
                if let Some(ref lb) = region_budget {
                    if !lb.charge_work((ci.pts.len() as u64).saturating_mul(4), "self_intersection_split") {
                        if let Some(r) = lb.format_exceeded_reason() {
                            if seen_reasons.insert(r.clone()) {
                                degraded_reasons.push(r);
                            }
                        }
                        break;
                    }
                }
            }
            let [ci_ox, ci_oy, _, _] = local.bbox;
            let ci_eps_area = local.eps_area;
            if let Some(shapes) = local.shapes {
                for shape in shapes {
                    for mut ring in shape {
                        if split_ring_area(&ring, ci_eps_area).is_some() {
                            restore_ring_origin(&mut ring, ci_ox, ci_oy);
                            contours.push((ring, None, None, None, ci.is_curved));
                            source_approx.push(ci.is_curved || ci.gap_bridged);
                        }
                    }
                }
            } else {
                let exact_world = ci.exact_area;
                let src_approx = ci.gap_bridged || ci.src == "spline" || (ci.is_curved && exact_world.is_none());
                contours.push((
                    ci.pts.into_owned(),
                    exact_world,
                    ci.arc,
                    ci.curve_segments.map(<[_]>::to_vec),
                    ci.is_curved,
                ));
                source_approx.push(src_approx);
            }
        }
    }

    let mut valid_contours = Vec::with_capacity(contours.len());
    let mut valid_approx = Vec::with_capacity(source_approx.len());
    let mut bboxes = Vec::with_capacity(contours.len());
    for (c, approx) in contours.into_iter().zip(source_approx.into_iter()) {
        if c.0.len() >= 3 {
            if let Some(bb) = area_contour_exact_bbox(&c) {
                bboxes.push(bb);
                valid_contours.push(c);
                valid_approx.push(approx);
            }
        }
    }

    PreparedModelRegionContours {
        contours: valid_contours,
        source_approx: valid_approx,
        bboxes,
        degraded_reasons,
        empty_scene: model_scene.entities.is_empty(),
    }
}

fn shift_area_contour(c: &AreaContour, ox: f64, oy: f64) -> AreaContour {
    let (ref pts, exact_a, mut arc, ref segs_opt, is_curved) = *c;
    if let Some(a) = &mut arc {
        a.center.0 -= ox;
        a.center.1 -= oy;
    }
    let shifted_segs = segs_opt.as_ref().map(|segs| {
        segs.iter()
            .map(|seg| match *seg {
                PolyCurveSeg::Line(p0, p1) => {
                    PolyCurveSeg::Line([p0[0] - ox, p0[1] - oy], [p1[0] - ox, p1[1] - oy])
                }
                PolyCurveSeg::Shallow(mut a, ends) => {
                    a.center.0 -= ox;
                    a.center.1 -= oy;
                    PolyCurveSeg::Shallow(a, ends.map(|[x, y]| [x - ox, y - oy]))
                }
                PolyCurveSeg::Arc(mut a) => {
                    a.center.0 -= ox;
                    a.center.1 -= oy;
                    PolyCurveSeg::Arc(a)
                }
            })
            .collect()
    });
    let shifted: Vec<[f64; 2]> = pts.iter().map(|&[x, y]| [x - ox, y - oy]).collect();
    (shifted, exact_a, arc, shifted_segs, is_curved)
}

// Disjoint enclosing boxes certify a lower bound on the union. Only used
// when the largest single area would over-allocate tessellation points.
fn disjoint_area_floor(nodes: &[&ContourNode]) -> f64 {
    let mut order = nodes.to_vec();
    order.sort_by(|a, b| b.area.total_cmp(&a.area));
    let mut selected = RTree::<Rectangle<[f64; 2]>>::new();
    let mut area = 0.0;
    for node in order {
        let [x0, y0, x1, y1] = node.bbox;
        let bounds = AABB::from_corners([x0, y0], [x1, y1]);
        let overlaps = selected.locate_in_envelope_intersecting(bounds).any(|other| {
            let lo = other.lower();
            let hi = other.upper();
            lo[0] < x1 && hi[0] > x0 && lo[1] < y1 && hi[1] > y0
        });
        if !overlaps {
            selected.insert(Rectangle::from_corners([x0, y0], [x1, y1]));
            area += node.area;
        }
    }
    area
}

fn compute_level_overlay_steps(nodes: &[&ContourNode]) -> OverlaySampling {
    let max_area = nodes.iter().map(|n| n.area).fold(0.0, f64::max);
    let conic_area: f64 = nodes
        .iter()
        .map(|n| {
            if n.arc.is_some() {
                n.area
            } else if let Some(ref segs) = n.curve_segments {
                poly_curve_arc_area(segs).max(n.area)
            } else {
                0.0
            }
        })
        .sum();
    let uniform = overlay_steps(if max_area > 0.0 { conic_area / max_area } else { 1.0 });
    let mut plan = OverlaySampling { uniform, weighted: None, estimated: 0 };
    let mut count = 0usize;
    let mut weight = 0.0;
    for n in nodes {
        if let Some(a) = &n.arc {
            count = count.saturating_add(uniform);
            weight += TAU * a.det().abs().cbrt();
        } else if let Some(segs) = &n.curve_segments {
            for seg in segs {
                match seg {
                    PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => {
                        count = count.saturating_add(plan.arc_steps(a, false));
                        weight += a.sweep.abs() * a.det().abs().cbrt();
                    }
                    PolyCurveSeg::Line(..) => count = count.saturating_add(1),
                }
            }
        } else {
            count = count.saturating_add(n.pts.len());
        }
    }
    plan.estimated = count;
    // The area lost to n chords is bounded by |det| * angle^3 / (12 n^2).
    // Allocate n proportional to the cube root of that coefficient, retaining
    // the same total area tolerance even for short arcs on very large circles.
    if count > MAX_OVERLAY_CONIC_POINTS && max_area > 0.0 && weight.is_finite() && weight > 0.0 {
        let area_floor = disjoint_area_floor(nodes).max(max_area);
        let factor = (weight / (12.0 * AREA_REL_ERROR * area_floor)).sqrt();
        plan.weighted = Some(factor);
        plan.estimated = nodes.iter().fold(0usize, |sum, node| {
            if let Some(a) = &node.arc {
                sum.saturating_add(plan.arc_steps(a, true))
            } else if let Some(segs) = &node.curve_segments {
                segs.iter().fold(sum, |total, seg| total.saturating_add(match seg {
                    PolyCurveSeg::Line(..) => 1,
                    PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => plan.arc_steps(a, false),
                }))
            } else {
                sum.saturating_add(node.pts.len())
            }
        });
        if plan.estimated > MAX_OVERLAY_CONIC_POINTS {
            crate::cad_trace!("area.large_component", "points" => plan.estimated,
                "area_floor" => area_floor, "weight" => weight, "nodes" => nodes.len(),
                "examples" => nodes.iter().take(3).map(|n| (n.bbox, n.area, n.pts.len(),
                    n.curve_segments.as_ref().map(|s| (s.len(), poly_curve_arc_area(s),
                        s.iter().filter_map(|seg| match seg {
                            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some((a.sweep, a.det())),
                            _ => None,
                        }).take(4).collect::<Vec<_>>())))).collect::<Vec<_>>());
        }
        crate::cad_trace!("area.adaptive_sampling", "nodes" => nodes.len(),
            "uniform_points" => count, "weighted_points" => weight * factor);
    }
    plan
}

/// Evaluate exact/high-precision clipped model-space areas and (optionally) world-space oriented
/// contours for `clip_polys_model` against a prepared model-space contour set.
///
/// - Disjoint components strictly inside the normalized clip union reuse the exact ModelSpace
///   analytic/boolean kernel (`area_by_depth`), guaranteeing zero drift
///   between ModelSpace and full/duplicate/complementary viewports.
/// - Strictly-inside certification uses O(1) analytic-bbox check ONLY for a single axis-aligned
///   rectangle without holes; concave, rotated, multi-part, or holed clip windows are verified
///   via `i_overlay` `OverlayRule::Difference` against high-precision curve discretizations.
/// - Partially clipped components discretize curves using the unified `AREA_REL_ERROR = 8e-7`
///   conic/bulge tessellation and mark `AreaCertainty::Approximate` directly from the step that
///   performed discretization.
fn evaluate_clipped_model_region(
    prepared: &PreparedModelRegionContours,
    clip_polys_model: &[Vec<[f64; 2]>],
    need_world_contours: bool,
) -> ClippedModelRegion {
    evaluate_region_with_clips(prepared, clip_polys_model, need_world_contours, &[])
}

fn evaluate_region_with_clips<C: std::borrow::Borrow<AreaContour>>(
    prepared: &PreparedModelRegionContours<C>,
    clip_polys_model: &[Vec<[f64; 2]>],
    need_world_contours: bool,
    clips: &[(usize, &ActiveClip)],
) -> ClippedModelRegion {
    if !prepared.degraded_reasons.is_empty() {
        return ClippedModelRegion {
            gross_area: None,
            net_area: None,
            area_certainty: if prepared.empty_scene || prepared.contours.is_empty() {
                AreaCertainty::Unavailable
            } else {
                AreaCertainty::Partial
            },
            gross_contours_world: Vec::new(),
            net_contours_world: Vec::new(),
            has_curved_world_contours: false,
            degraded_reasons: prepared.degraded_reasons.clone(),
        };
    }

    let empty_ok = || ClippedModelRegion {
        gross_area: Some(0.0),
        net_area: Some(0.0),
        area_certainty: AreaCertainty::Exact,
        gross_contours_world: Vec::new(),
        net_contours_world: Vec::new(),
        has_curved_world_contours: false,
        degraded_reasons: Vec::new(),
    };
    if clip_polys_model.is_empty() || prepared.contours.is_empty() {
        return empty_ok();
    }

    // Normalize `clip_polys_model` into a single NonZero union in clip-local coordinates so
    // duplicate viewports (`twice`) and complementary adjacent viewports (`halves`) fuse cleanly,
    // and concave/holed clip shapes are represented faithfully.
    let mut clip_min_x = f64::INFINITY;
    let mut clip_min_y = f64::INFINITY;
    let mut clip_max_x = f64::NEG_INFINITY;
    let mut clip_max_y = f64::NEG_INFINITY;
    for cp in clip_polys_model {
        if cp.len() < 3 {
            continue;
        }
        for &[x, y] in cp {
            if x.is_finite() && y.is_finite() {
                clip_min_x = clip_min_x.min(x);
                clip_min_y = clip_min_y.min(y);
                clip_max_x = clip_max_x.max(x);
                clip_max_y = clip_max_y.max(y);
            }
        }
    }
    if !clip_min_x.is_finite()
        || !clip_min_y.is_finite()
        || !clip_max_x.is_finite()
        || !clip_max_y.is_finite()
    {
        return empty_ok();
    }
    let clip_diag = (clip_max_x - clip_min_x).hypot(clip_max_y - clip_min_y);
    if !clip_diag.is_finite() || clip_diag <= 0.0 {
        return empty_ok();
    }
    let mut solver = FloatOverlay::<[f64; 2], i64>::new_empty(Default::default(), Default::default(), 0);
    let clip_shifted_raw: Vec<Vec<[f64; 2]>> = clip_polys_model
        .iter()
        .filter(|cp| cp.len() >= 3)
        .map(|cp| {
            let mut v: Vec<[f64; 2]> = cp
                .iter()
                .map(|&[x, y]| [x - clip_min_x, y - clip_min_y])
                .collect();
            if contour_signed_area(&v) < 0.0 {
                v.reverse();
            }
            v
        })
        .collect();
    if clip_shifted_raw.is_empty() {
        return empty_ok();
    }
    solver.reinit_with_subj(&clip_shifted_raw);
    drop(clip_shifted_raw);
    let mut clip_shapes_norm = solver.overlay(OverlayRule::Subject, FillRule::NonZero);
    // Preserve holes in the composed mask. Viewport inputs above are additive.
    for (_, clip) in clips {
        if clip_shapes_norm.is_empty() {
            return empty_ok();
        }
        let boundary: Vec<_> = clip.ring.0.iter()
            .map(|p| [p.x - clip_min_x, p.y - clip_min_y]).collect();
        let rule = if clip.inverted { OverlayRule::Difference } else { OverlayRule::Intersect };
        solver.reinit_with_subj_and_clip(&clip_shapes_norm, &boundary);
        clip_shapes_norm = solver.overlay(rule, FillRule::EvenOdd);
    }
    if clip_shapes_norm.is_empty() {
        return empty_ok();
    }
    let Some(clip_bounds) = clip_shapes_norm.iter()
        .filter_map(|shape| bbox_from_points(shape.first()?))
        .reduce(union_box)
    else {
        return empty_ok();
    };
    let clip_union_bb = [
        clip_bounds[0] + clip_min_x, clip_bounds[1] + clip_min_y,
        clip_bounds[2] + clip_min_x, clip_bounds[3] + clip_min_y,
    ];
    // A nearly rectangular trapezoid can still exclude a measurable strip.
    let rectangular_mask = matches!(clip_shapes_norm.as_slice(), [shape]
        if shape.len() == 1 && shape[0].len() == 4
            && shape[0].iter().zip(shape[0].iter().cycle().skip(1))
                .all(|(a, b)| a[0] == b[0] || a[1] == b[1]));

    let comps = partition_disjoint_bbox_components(&prepared.bboxes, 1e-4);
    let mut total_gross = 0.0_f64;
    let mut total_net = 0.0_f64;
    let mut used_curve_approx = false;
    let mut has_curved_world_contours = false;
    let mut budget_exceeded = false;
    let mut gross_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut net_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();

    for comp in comps {
        let mut comp_bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &ci in &comp {
            let bb = prepared.bboxes[ci];
            comp_bb[0] = comp_bb[0].min(bb[0]);
            comp_bb[1] = comp_bb[1].min(bb[1]);
            comp_bb[2] = comp_bb[2].max(bb[2]);
            comp_bb[3] = comp_bb[3].max(bb[3]);
        }
        if !boxes_intersect(comp_bb, clip_union_bb) {
            continue;
        }
        let ox = comp_bb[0];
        let oy = comp_bb[1];
        let comp_diag = (comp_bb[2] - comp_bb[0]).hypot(comp_bb[3] - comp_bb[1]);
        if !comp_diag.is_finite() || comp_diag <= 0.0 {
            continue;
        }
        let eps_len = local_length_tolerance(comp_diag);
        let eps_area = eps_len * eps_len;

        let shifted = comp.iter()
            .map(|&ci| shift_area_contour(prepared.contours[ci].borrow(), ox, oy));
        let comp_source_approx = comp.iter().any(|&ci| prepared.source_approx[ci]);
        let mut unique = deduplicate_area_contours_local(shifted, eps_len, eps_area, |_, _| {}, #[cfg(test)] None);
        let origin_mag = ox.hypot(oy);
        for node in &mut unique {
            node.origin_mag = origin_mag;
        }
        if unique.is_empty() {
            continue;
        }
        let Some(by_depth) = contours_by_depth(&unique, eps_len) else {
            return ClippedModelRegion {
                gross_area: None, net_area: None, area_certainty: AreaCertainty::Partial,
                degraded_reasons: vec!["unresolved_curve_containment".into()],
                ..empty_ok()
            };
        };

        // A component-scaled tolerance can exceed the width of a real cut.
        // Only certify containment when no outside geometry remains.
        let within_bounds = bbox_contained_in(comp_bb, clip_union_bb, 0.);
        let local_clip = if rectangular_mask && within_bounds {
            Vec::new()
        } else {
            shapes_to_oriented_contours(&clip_shapes_norm, clip_min_x - ox, clip_min_y - oy)
        };
        let inside = if rectangular_mask {
            within_bounds
        } else if within_bounds {
            // Cover the analytic curves between samples with their full bounds.
            // Straight boundaries already have all the vertices we need.
            let mut covers = Vec::with_capacity(unique.len());
            for n in &unique {
                if n.is_curved || n.curve_segments.is_some() {
                    let [x, y, u, v] = n.bbox;
                    covers.push(std::borrow::Cow::Owned(vec![[x, y], [u, y], [u, v], [x, v]]));
                } else {
                    let mut points = std::borrow::Cow::Borrowed(n.pts.as_slice());
                    if contour_signed_area(&points) < 0. {
                        points.to_mut().reverse();
                    }
                    covers.push(points);
                }
            }
            let paths: Vec<&[_]> = covers.iter().map(|ring| ring.as_ref()).collect();
            solver.reinit_with_subj_and_clip(&paths, &local_clip);
            solver.overlay(OverlayRule::Difference, FillRule::NonZero).is_empty()
        } else {
            false
        };

        if inside {
            let Some((net, gross, _, curved)) = area_by_depth(&by_depth, &mut OverlayError::default(), &OverlayBudget::default(), #[cfg(test)] None)
            else {
                budget_exceeded = true;
                break;
            };
            total_net += net;
            total_gross += gross;
            used_curve_approx |= curved || comp_source_approx;
            if !need_world_contours {
                continue;
            }
        }

        // Keep i_overlay's shape hierarchy between levels. Only flatten for
        // consumers that actually need world-space contours.
        let mut pb = MAX_OVERLAY_CONIC_POINTS;
        let mut net_shapes = Vec::new();
        let mut gross = 0.;
        let mut curved = comp_source_approx;
        for (depth, level) in by_depth.iter().enumerate() {
            if level.is_empty() {
                continue;
            }
            let steps = compute_level_overlay_steps(level);
            let mut paths = Vec::with_capacity(level.len());
            for node in level {
                let Some((points, approx)) =
                    materialize_contour_node_for_overlay(node, steps, &mut pb)
                else {
                    budget_exceeded = true;
                    break;
                };
                curved |= approx;
                paths.push(points);
            }
            if budget_exceeded {
                break;
            }
            let paths: Vec<&[_]> = paths.iter().map(|ring| ring.as_ref()).collect();
            let shapes = if inside {
                solver.reinit_with_subj(&paths);
                solver.overlay(OverlayRule::Subject, FillRule::NonZero)
            } else {
                solver.reinit_with_subj_and_clip(&paths, &local_clip);
                solver.overlay(OverlayRule::Intersect, FillRule::NonZero)
            };
            if depth == 0 {
                if !inside {
                    gross = shapes_net_area_local(&shapes);
                }
                if need_world_contours {
                    gross_contours_world.extend(shapes_to_oriented_contours(&shapes, ox, oy));
                }
                net_shapes = shapes;
            } else if !shapes.is_empty() {
                let rule = if depth % 2 == 1 { OverlayRule::Difference } else { OverlayRule::Union };
                solver.reinit_with_subj_and_clip(&net_shapes, &shapes);
                net_shapes = solver.overlay(rule, FillRule::NonZero);
            }
        }
        if budget_exceeded {
            break;
        }
        if !inside {
            let net = shapes_net_area_local(&net_shapes);
            total_gross += gross;
            total_net += net;
            if gross > 0. || net > 0. {
                used_curve_approx |= curved;
            }
        }
        if need_world_contours {
            has_curved_world_contours |= curved && (inside || gross > 0. || !net_shapes.is_empty());
            net_contours_world.extend(shapes_to_oriented_contours(&net_shapes, ox, oy));
        }
    }

    if budget_exceeded {
        return ClippedModelRegion {
            gross_area: None,
            net_area: None,
            area_certainty: AreaCertainty::Partial,
            gross_contours_world: Vec::new(),
            net_contours_world: Vec::new(),
            has_curved_world_contours: false,
            degraded_reasons: vec!["conic_overlay_point_budget".to_string()],
        };
    }

    ClippedModelRegion {
        gross_area: Some(total_gross),
        net_area: Some(total_net),
        area_certainty: if used_curve_approx {
            AreaCertainty::Approximate
        } else {
            AreaCertainty::Exact
        },
        gross_contours_world,
        net_contours_world,
        has_curved_world_contours,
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
    paperspace_measure_with_visibility(
        doc, raw_layout, scene_ps, layers_filter, bbox_filter, include_nonplot_layers,
        false, unit_arg, scale_arg, None,
    ).map(|(breakdown, _)| breakdown)
}

// The breakdown owns the rows and visibility diagnostics. Return the remaining
// native overlay statistics alongside it so consumers never rebuild a mixed overlay.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paperspace_measure_with_visibility(
    doc: &CadDocument,
    raw_layout: &str,
    scene_ps: &NormalizedScene,
    layers_filter: &[String],
    bbox_filter: Option<[f64; 4]>,
    include_nonplot_layers: bool,
    include_occluded: bool,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
    gap_tol: Option<f64>,
) -> Result<(PaperSpaceMeasureBreakdown, LoopOverlaySummary), String> {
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
    let mut paper_rows = Vec::new();
    let mut paper_linear_length = 0.0_f64;
    let layer_set: HashSet<String> = layers_filter
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let norm_bb = bbox_filter.map(normalize_bbox);
    let policy = length::LengthPolicy {
        include_nonplot: include_nonplot_layers,
        explicit_layer: !layer_set.is_empty(),
        include_occluded,
        bounds: norm_bb,
    };
    let mut paper_layer_lengths = HashMap::<String, f64>::new();
    for (index, ent) in scene_ps.entities.iter().enumerate() {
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
        let contribution = policy.contribution(&scene_ps.layers, ent);
        if contribution.length > 0.0 {
            paper_linear_length += contribution.length;
            *paper_layer_lengths.entry(ent.layer.clone()).or_default() += contribution.length;
        }
        paper_rows.push(index);
    }
    let mut paper_summary = compute_closed_loops_with_all_opts_budgeted(
        scene_ps, layers_filter, bbox_filter, gap_tol, include_nonplot_layers,
        include_occluded, LoopWork::NativePaper(paper_rows),
    );
    for row in &mut paper_summary.rows {
        row.endpoint_cluster = row.origins.cluster_detail(scene_ps);
    }
    let net_before_rounding = paper_summary.total_net_area.map(|a| a * area_scale);
    let paper_block = PaperNativeMeasure {
        net_before_rounding,
        units: paper_units.name.clone(),
        units_source: paper_units.units_source.clone(),
        total_gross_area: paper_summary
            .total_gross_area
            .map(|a| crate::round_sig12(a * area_scale)),
        total_net_area: net_before_rounding.map(crate::round_sig12),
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

    // Clip each viewport's paper clip polygon against `bbox_filter` (Issue #6.22) so
    // `viewports[]` and `model_visible_union` strictly obey `--bbox`.
    let norm_bbox_filter = bbox_filter.map(normalize_bbox);
    let clip_polygon_with_rect_2d = |poly: &[[f64; 2]], rect: [f64; 4]| -> Vec<Vec<[f64; 2]>> {
        if poly.len() < 3 {
            return Vec::new();
        }
        let mut px0 = f64::INFINITY;
        let mut py0 = f64::INFINITY;
        let mut px1 = f64::NEG_INFINITY;
        let mut py1 = f64::NEG_INFINITY;
        for &[x, y] in poly {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        if px1 <= rect[0] || px0 >= rect[2] || py1 <= rect[1] || py0 >= rect[3] {
            return Vec::new();
        }
        if px0 >= rect[0] && py0 >= rect[1] && px1 <= rect[2] && py1 <= rect[3] {
            return vec![poly.to_vec()];
        }
        let ox = 0.5 * (rect[0] + rect[2]);
        let oy = 0.5 * (rect[1] + rect[3]);
        let subj: Vec<[f64; 2]> = poly.iter().map(|&[x, y]| [x - ox, y - oy]).collect();
        let clip_rect = vec![
            [rect[0] - ox, rect[1] - oy],
            [rect[2] - ox, rect[1] - oy],
            [rect[2] - ox, rect[3] - oy],
            [rect[0] - ox, rect[3] - oy],
        ];
        let shapes = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&[subj], &[clip_rect])
            .overlay(OverlayRule::Intersect, FillRule::EvenOdd);
        let mut out = Vec::new();
        for shape in shapes {
            if let Some(outer) = shape.into_iter().next() {
                if outer.len() >= 3 && contour_signed_area(&outer).abs() > 1e-12 {
                    out.push(outer.into_iter().map(|[x, y]| [x + ox, y + oy]).collect());
                }
            }
        }
        out
    };
    let active_vps_clipped: Vec<(&Viewport, Vec<Vec<[f64; 2]>>)> = active_vps
        .into_iter()
        .filter_map(|vp| {
            let clip_paper = extract_vp_clip_polygon_paper(doc, vp).unwrap_or_else(|| {
                let x0 = vp.center.x - 0.5 * vp.width;
                let y0 = vp.center.y - 0.5 * vp.height;
                let x1 = vp.center.x + 0.5 * vp.width;
                let y1 = vp.center.y + 0.5 * vp.height;
                vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
            });
            let polys = if let Some(rect) = norm_bbox_filter {
                clip_polygon_with_rect_2d(&clip_paper, rect)
            } else {
                vec![clip_paper]
            };
            if polys.is_empty() {
                None
            } else {
                Some((vp, polys))
            }
        })
        .collect();

    let mut viewport_entries: Vec<ViewportMeasureEntry> = Vec::with_capacity(active_vps_clipped.len());
    let mut vp_clips = Vec::with_capacity(active_vps_clipped.len());
    let mut vp_gross_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut vp_net_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut any_vp_noding_degraded = false;
    let mut any_vp_curved_world_contours = false;

    // Precompute per-viewport frozen-layer sets & request-scoped prepared contour cache so
    // multiple viewports and `model_visible_union` sharing identical visibility reuse a single
    // open-segment stitching pass (zero unbounded cross-request caching).
    let vp_frozen_sets: Vec<(HashSet<String>, Vec<String>)> = active_vps_clipped
        .iter()
        .map(|(vp, _)| {
            let set = build_vp_frozen_set(doc, vp);
            let mut key: Vec<String> = set.iter().cloned().collect();
            key.sort();
            (set, key)
        })
        .collect();
    let all_same_frozen = vp_frozen_sets.windows(2).all(|w| w[0].1 == w[1].1);
    let need_world_contours = !all_same_frozen && active_vps_clipped.len() > 1;
    let mut last_use = HashMap::new();
    for (index, (_, key)) in vp_frozen_sets.iter().enumerate() {
        last_use.insert(key, index);
    }
    let mut prepared_cache = HashMap::new();
    let mut preparations = 0usize;
    let mut peak_sets = 0usize;
    let workspace = model_scene.estimate_loops_pre_bytes();
    let mut first_vp_raw: Option<(Option<f64>, Option<f64>, AreaCertainty)> = None;

    for (vp_idx, (vp, clip_paper_polys)) in active_vps_clipped.iter().enumerate() {
        let lambda = if vp.view_height.abs() > 1e-9 {
            (vp.height / vp.view_height).abs()
        } else {
            1.0
        };
        let twist_deg = crate::round_sig12(vp.twist_angle.to_degrees());

        let (ref vp_frozen, ref frozen_key) = vp_frozen_sets[vp_idx];
        let mut frozen_names: Vec<String> = vp_frozen
            .iter()
            .map(|k| model_scene.layers.canonical_name(k).to_string())
            .collect();
        frozen_names.sort();

        let is_non_plan = !crate::rich_ir::explode_bridge::OrthoCamera3D::from_viewport(vp).is_top_down;
        let is_perspective = vp.status.perspective;
        let mut vp_degraded = Vec::new();
        if is_non_plan {
            vp_degraded.push("non_plan_viewport".to_string());
        }
        if is_perspective {
            vp_degraded.push("perspective_viewport".to_string());
        }
        let clip_model_polys: Option<Vec<Vec<[f64; 2]>>> = if is_non_plan || is_perspective {
            None
        } else {
            clip_paper_polys
                .iter()
                .map(|poly| viewport_model_clip(vp, poly))
                .collect()
        };
        if clip_model_polys.as_ref().is_none_or(|v| v.is_empty()) {
            vp_degraded.push("viewport_model_clip_unavailable".to_string());
        }

        let (vp_gross_raw, vp_net_raw, vp_certainty) = if let Some(clips) = clip_model_polys.as_deref().filter(|v| !v.is_empty()) {
            crate::cache_version::check_cancelled()?;
            if !prepared_cache.contains_key(frozen_key) {
                let guard = crate::memory_budget::reserve("viewport contours", workspace)?;
                let region = prepare_model_region_contours(
                    &model_scene, layers_filter, vp_frozen, include_nonplot_layers, gap_tol, include_occluded,
                );
                prepared_cache.insert(frozen_key, (region, guard));
                preparations += 1;
                peak_sets = peak_sets.max(prepared_cache.len());
            }
            let vp_region = evaluate_clipped_model_region(
                &prepared_cache[frozen_key].0,
                clips,
                need_world_contours,
            );
            any_vp_curved_world_contours |= vp_region.has_curved_world_contours;
            vp_gross_contours_world.extend(vp_region.gross_contours_world);
            vp_net_contours_world.extend(vp_region.net_contours_world);
            vp_degraded.extend(vp_region.degraded_reasons);
            (vp_region.gross_area, vp_region.net_area, vp_region.area_certainty)
        } else {
            (None, None, AreaCertainty::Partial)
        };
        let clip_model_polys = clip_model_polys.unwrap_or_default();
        if need_world_contours && last_use[frozen_key] == vp_idx {
            prepared_cache.remove(frozen_key);
        }
        if vp_idx == 0 {
            first_vp_raw = Some((vp_gross_raw, vp_net_raw, vp_certainty));
        }
        if vp_gross_raw.is_none() || vp_net_raw.is_none() {
            any_vp_noding_degraded = true;
        }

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

        let scale_ratio = match (paper_units.to_meters, explicit_to_m.or(model_units.to_meters)) {
            (Some(mp), Some(mm)) if mm > 0.0 => format_viewport_scale_ratio(lambda * (mp / mm)),
            _ => "unknown".to_owned(),
        };
        let (paper_proj_gross, paper_proj_net) = if is_non_plan || is_perspective {
            (None, None)
        } else {
            (
                vp_gross_raw.map(|g| crate::round_sig12(g * lambda * lambda)),
                vp_net_raw.map(|n| crate::round_sig12(n * lambda * lambda)),
            )
        };

        let clip_model_out: Vec<[f64; 2]> = clip_model_polys
            .first()
            .map(|c| {
                c.iter()
                    .map(|&[x, y]| [crate::round_sig12(x), crate::round_sig12(y)])
                    .collect()
            })
            .unwrap_or_default();
        vp_clips.extend(clip_model_polys);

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
    crate::cad_trace!(
        "area.viewport_summary",
        "viewports" => vp_clips.len(),
        "preparations" => preparations,
        "peak_sets" => peak_sets,
    );
    let (union_gross_raw, union_net_raw, union_certainty) = if viewport_entries.is_empty() {
        (Some(0.0), Some(0.0), AreaCertainty::Exact)
    } else if any_vp_noding_degraded {
        let worst_vp = viewport_entries
            .iter()
            .fold(AreaCertainty::Exact, |acc, vp| acc.combine(vp.model.area_certainty));
        (None, None, worst_vp.combine(AreaCertainty::Partial))
    } else if viewport_entries.len() == 1 {
        first_vp_raw.unwrap_or((Some(0.0), Some(0.0), AreaCertainty::Exact))
    } else if all_same_frozen {
        let prepared = &prepared_cache[&vp_frozen_sets[0].1].0;
        let reg = evaluate_clipped_model_region(prepared, &vp_clips, false);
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
        let mut worst_vp = viewport_entries
            .iter()
            .fold(AreaCertainty::Exact, |acc, vp| acc.combine(vp.model.area_certainty));
        if any_vp_curved_world_contours {
            worst_vp = worst_vp.combine(AreaCertainty::Approximate);
        }
        (
            Some(union_oriented_area(&vp_gross_contours_world)),
            Some(union_oriented_area(&vp_net_contours_world)),
            worst_vp,
        )
    };

    let union_gross = union_gross_raw.map(|a| crate::round_sig12(a * area_scale));
    let union_net = union_net_raw.map(|a| crate::round_sig12(a * area_scale));
    let union_m2 = match (union_net_raw, model_to_m) {
        (Some(n), Some(m)) => Some(crate::round_sig12(n * area_scale * m * m)),
        _ => None,
    };
    let mut combined_degraded_reasons = std::mem::take(&mut paper_summary.degraded_reasons);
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
            .any(|r| crate::DegradedReasonKind::classify(r).m2_unavailable_code().is_some())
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

    Ok((PaperSpaceMeasureBreakdown {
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
        paper_rows: std::mem::take(&mut paper_summary.rows),
        paper_clip_handles: vp_clip_handles,
        paper_layer_lengths,
        paper_loops_incomplete: combined_loops_incomplete,
        paper_degraded: combined_degraded,
        paper_degraded_reasons: combined_degraded_reasons,
        paper_excluded_nonplot_layers: std::mem::take(&mut paper_summary.excluded_nonplot_layers),
        combined_area_certainty,
    }, paper_summary))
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
    let gap_tol = crate::error_classify::validate_gap_tol(gap_tol)?;
    let min_area = crate::error_classify::validate_finite_nonneg("--min-area", Some(min_area))?.unwrap_or(0.0);
    let explicit_to_m = crate::parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let (cached_doc, _, version) = crate::doc_loader::load_versioned_doc(path, None)?;
    let (effective_layout, layout_selection_reason, active_layout_per_tilemode) = {
        let doc = &cached_doc.doc;
        let layer_states = crate::build_layer_states(doc);
        crate::resolve_measure_layout_with_reason(doc, layout, &layer_states)?
    };
    let is_paperspace = !effective_layout.eq_ignore_ascii_case("Model");
    let scene = load_scene_snapshot(path, &effective_layout, auto_rotate, Some((&cached_doc, version)))?;
    let mut res = if is_paperspace {
        let (bd, native) = paperspace_measure_with_visibility(
            &cached_doc.doc, &effective_layout, &scene, layers, bbox,
            include_nonplot_layers, include_occluded, unit_arg, scale_arg, gap_tol,
        )?;
        let mut loops = bd.paper_rows;
        loops.retain(|lp| lp.area >= min_area);
        let (clustered, holes) = loop_evidence_counts(&loops);
        let total = loops.len();
        if limit != 0 {
            loops.truncate(limit);
        }
        let area_scale = s_mult * s_mult;
        for row in &mut loops {
            row.measurement = Some(row.measure_row(&scene, s_mult));
            row.touching_hole_candidate = row.origins.hole_detail(&scene);
            row.area = crate::round_sig12(row.area * area_scale);
            row.perimeter = crate::round_sig12(row.perimeter * s_mult);
            row.area_m2 = None;
            if !include_vertices {
                row.vertices = Vec::new();
            }
        }
        ClosedLoopsResult {
            ok: true,
            active_layout: scene.active_layout.clone(),
            layout_selection_reason: String::new(),
            active_layout_per_tilemode: None,
            units: scene.units.clone(),
            units_source: scene.units.units_source.clone(),
            total,
            returned: loops.len(),
            truncated: loops.len() < total,
            loops_incomplete: bd.paper_loops_incomplete,
            degraded: bd.paper_degraded,
            degraded_reasons: bd.paper_degraded_reasons,
            area_certainty: bd.combined_area_certainty,
            net_area_error: NetAreaError::new(
                bd.paper.net_before_rounding, bd.paper.total_net_area, bd.paper.area_certainty,
            ).with_union(native.overlay_error, s_mult),
            excluded_nonplot_layers: bd.paper_excluded_nonplot_layers,
            total_gross_area: bd.paper.total_gross_area,
            total_net_area: bd.paper.total_net_area,
            total_gross_area_lower_bound: None,
            total_net_area_lower_bound: None,
            hatch_area: bd.paper.hatch_area,
            total_net_area_m2: None,
            total_net_area_m2_declared: None,
            calibrated_scale: None,
            measure_scale: scale_arg,
            scale_source: bd.paper.units_source.clone(),
            header_insunits_area_m2: None,
            area_m2_confidence: "unavailable".to_string(),
            meters_per_scaled_unit: None,
            scale_zones: Vec::new(),
            area_m2_unavailable_reason: Some("paperspace_sheet_units_not_building_m2".to_string()),
            unit_mismatch_warning: None,
            loops,
            clustered_loop_count: clustered,
            touching_hole_candidate_count: std::num::NonZeroUsize::new(holes),
            paper: Some(bd.paper),
            viewports: Some(bd.viewports),
            model_visible_union: Some(bd.model_visible_union),
            gap_tol_applied: native.gap_tol_applied,
            gap_snapped_count: native.gap_tol_applied.map(|_| native.gap_snapped_count),
            partial_reasons: native.partial_reasons,
            loop_work_used: native.loop_work_used,
            loop_work_limit: native.loop_work_limit,
            loop_elapsed_ms: native.loop_elapsed_ms,
        }
    } else {
        drop(cached_doc);
        scaled_closed_loops(
            &scene, layers, bbox, min_area, include_vertices, limit, include_nonplot_layers,
            gap_tol, include_occluded, explicit_to_m, scale_arg,
        )
    };
    res.layout_selection_reason = layout_selection_reason;
    res.active_layout_per_tilemode = active_layout_per_tilemode;
    scene.append_doc_reasons(&mut res.degraded_reasons);
    res.degraded |= !res.degraded_reasons.is_empty();
    if crate::has_doc_completeness_degradation(&res.degraded_reasons) {
        if let Some(g) = res.total_gross_area.take() {
            res.total_gross_area_lower_bound = Some(g);
        }
        res.total_net_area = None;
        res.net_area_error = NetAreaError::new(None, None, AreaCertainty::Unavailable);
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
mod area_trace;
#[cfg(test)]
mod layer_probe;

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

    #[test]
    fn stitch_extreme_coordinate_ratio_keeps_the_same_closed_face() {
        // Ratios below and above 1e14 exercise the grid and the R-tree.
        for x in [0.0, 1e9] {
            let corners = [(x, 0.), (x + 3., 0.), (x + 3., 4.), (x, 4.)];
            let segments = (0..4).map(|i| {
                OpenSeg::straight(corners[i], corners[(i + 1) % 4], String::new())
            }).collect::<Vec<_>>();
            let (rings, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
                &segments, 1e-6, 1e-6, 1e-12, None, 100, Some(100), FacePolicy::default(), None,
            );
            assert!(!truncated && reason.is_none());
            assert_eq!(rings.len(), 1);
            assert_eq!(rings[0].pts.len(), 4);
            for (a, b) in corners {
                assert!(rings[0].pts.contains(&[a, b]));
            }
        }
    }

    #[test]
    fn gap_projection_preserves_endpoints_and_degenerate_segments() {
        let project = closest_point_on_segment;
        assert_eq!(project((2., 0.), (0., 0.), (4., 4.)), (1., 1.));
        assert_eq!(project((-1., 0.), (0., 0.), (4., 4.)), (0., 0.));
        assert_eq!(project((4., 4.), (4., 4.), (0., 0.)), (4., 4.));
        assert_eq!(project((7., 5.), (2., 2.), (2., 2.)), (2., 2.));
        assert_eq!(project((1., 1.), (0., 0.), (1e-200, 0.)), (0., 0.));
        // Reconstructing the second endpoint as a + (b - a) loses its low bits.
        assert_eq!(project((-2., 0.), (1e16, 0.), (1., 0.)), (1., 0.));
    }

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
            let mut xr = acadrust::objects::XRecord::new();
            xr.handle = doc.allocate_handle();
            xr.owner = inv_h;
            xr.add_int16(70, 1);
            inv_dic.add_entry("ACAD_XREC_ROUNDTRIP", xr.handle);
            doc.objects.insert(xr.handle, ObjectType::XRecord(xr));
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
    fn clip_edge_rect_contacts_are_scale_independent() {
        for scale in [1e-6, 1., 1e9] {
            let bb = [0., 0., 2. * scale, 2. * scale];
            let gap = 1e-12;
            for (a, b, expected) in [
                ([-1., 1.], [3., 1.], true),
                ([-1., 1.], [1., -1.], true),
                ([3., 2.], [1., 2.], true),
                ([-1., 0.], [0., 0.], true),
                ([1., 1.], [1., 1.], true),
                ([3., 1.], [3., 1.], false),
                ([-1., 0.], [-gap, 0.], false),
                ([-1., 1.], [1., -1. - gap], false),
                ([-1., 2. + gap], [3., 2. + gap], false),
            ] {
                let a = a.map(|v| v * scale);
                let b = b.map(|v| v * scale);
                assert_eq!(polygon_edges_intersect_bbox(&[a, b], bb), expected,
                           "segment {a:?} to {b:?} against {bb:?}");
            }
        }
        let diagonal = [[-1., -1.], [1., 1.]];
        assert!(polygon_edges_intersect_bbox(&diagonal, [0., 0., 0., 0.]));
        assert!(polygon_edges_intersect_bbox(&diagonal, [0., -1., 0., 1.]));
        assert!(!polygon_edges_intersect_bbox(&diagonal, [0., 0.5, 0., 1.]));
        assert!(!polygon_edges_intersect_bbox(&[], [0., 0., 1., 1.]));
    }

    #[test]
    fn clip_points_respect_true_boundary_and_inversion() {
        for scale in [1e-6, 1., 1e9] {
            let poly = vec![[0., 0.], [scale, 0.], [scale, scale], [0., scale]];
            for inv in [false, true] {
                let clip = ActiveClip::new(poly.clone(), inv);
                assert_eq!(clip.passes(scale, scale / 2.), !inv);
                assert_eq!(clip.passes(scale * (1. - 1e-8), scale / 2.), !inv);
                assert_eq!(clip.passes(scale * (1. + 1e-8), scale / 2.), inv);
                assert_eq!(clip.passes_box([scale * (1. + 1e-8), 0., 2. * scale, scale]), inv);
            }
        }
    }

    #[test]
    fn clip_boundaries_agree_on_crossings_and_inversion() {
        let poly = [[0., 0.], [10., 0.], [10., 10.], [6., 10.],
                    [6., 4.], [4., 4.], [4., 10.], [0., 10.]];
        for (bb, visible, inverted) in [
            ([-2., 5., 12., 6.], true, true),
            ([4.5, 5., 5.5, 6.], false, true),
            ([1., 1., 2., 2.], true, false),
            ([2., 3., 8., 8.], true, true),
            ([0., 0., 0., 0.], true, true),
            ([-1., 1., 0., 2.], true, true),
            ([-1., -1., 11., 11.], true, true),
        ] {
            let clip = ActiveClip::new(poly.to_vec(), false);
            assert_eq!(bbox_passes_vp_clip(bb, [0., 0., 10., 10.], Some(&clip)), visible);
            assert_eq!(XClipIndex::bbox_passes_poly(&poly, false, bb), visible);
            assert_eq!(XClipIndex::bbox_passes_poly(&poly, true, bb), inverted);
        }
    }

    #[test]
    fn xclip_roundtrip_requires_matching_evidence() {
        use acadrust::objects::{XRecord, XRecordEntry};
        let mut sf = SpatialFilter::new();
        sf.boundary_points = [(0., 0.), (1., 0.), (0., 1.), (0., 0.),
            (-2., -2.), (-2., 2.), (2., 2.), (2., -2.), (-2., -2.), (0., 0.)]
            .map(|(x, y)| Vector2::new(x, y)).to_vec();
        let mut xr = XRecord::new();
        assert!(inverted_boundary(&sf, &xr).is_none());
        xr.add_int16(70, 0);
        assert!(inverted_boundary(&sf, &xr).is_none());
        xr.entries[0] = XRecordEntry::int16(70, 1);
        assert_eq!(inverted_boundary(&sf, &xr).as_deref(), Some(sf.boundary_points.as_slice()));
        xr.entries[0] = XRecordEntry::string(102, "OTHER");
        xr.add_int16(70, 1);
        assert!(inverted_boundary(&sf, &xr).is_none());

        let mut xr = XRecord::new();
        xr.add_string(102, "ACAD_INVERTEDCLIP_ROUNDTRIP");
        for i in [1, 2, 0] {
            let p = sf.boundary_points[i];
            xr.add_point3d(10, p.x, p.y, 0.);
        }
        assert!(inverted_boundary(&sf, &xr).is_none());
        xr.add_string(102, "ACAD_INVERTEDCLIP_ROUNDTRIP_COMPARE");
        for p in &sf.boundary_points {
            xr.add_point3d(10, p.x, p.y, 0.);
        }
        assert_eq!(&*inverted_boundary(&sf, &xr).unwrap(), &[
            sf.boundary_points[1], sf.boundary_points[2], sf.boundary_points[0],
        ]);
        for i in [0, 1, 4, 5, 10] {
            let mut stale = xr.clone();
            stale.entries[i] = XRecordEntry::point3d(10, 10., 10., 0.);
            assert!(inverted_boundary(&sf, &stale).is_none(), "entry {i}");
        }
        xr.entries.pop();
        assert!(inverted_boundary(&sf, &xr).is_none());
    }

    #[test]
    fn xclip_missing_record_does_not_invert_or_shrink_differently() {
        let mut doc = CadDocument::new();
        let mut ins = Insert::new("TEST", Vector3::new(0., 0., 0.));
        ins.common.handle = doc.allocate_handle();
        add_xclip_to_insert(&mut doc, ins.common.handle,
            vec![Vector2::new(0., 0.), Vector2::new(4., 4.)], true);
        let h = doc.objects.values().find_map(|obj| match obj {
            ObjectType::Dictionary(d) if d.owner == ins.common.handle => Some(d.handle),
            _ => None,
        }).unwrap();
        ins.common.xdictionary_handle = Some(h);
        let base = (0., 0.);
        let idx = build_xclip_index(&doc);
        assert!(std::sync::Arc::ptr_eq(
            &idx.by_insert_handle[&ins.common.handle.value()],
            &idx.by_xdic_handle[&h.value()],
        ));
        assert!(idx.get(&ins).unwrap().inverted);
        assert!(XClipIndex::clip_box_wcs_single(&doc, &ins, base).is_none());
        doc.objects.retain(|_, o| !matches!(o, ObjectType::XRecord(_)));
        let idx = build_xclip_index(&doc);
        assert!(!idx.get(&ins).unwrap().inverted);
        assert_eq!(idx.clip_box_wcs(&ins, base), Some([0., 0., 4., 4.]));
        assert_eq!(XClipIndex::clip_box_wcs_single(&doc, &ins, base), idx.clip_box_wcs(&ins, base));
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

        let mut scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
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
        use std::sync::Arc as Shared;
        let view = scene.to_canonical_scene();
        let mut cells = std::collections::HashSet::new();
        for b in &scene.block_instances {
            assert!(Shared::ptr_eq(&b.attribs, &r2c3.attribs));
            assert!(Shared::ptr_eq(&b.definition, &r2c3.definition));
            assert!(cells.insert(b.insert_handle_path.as_ptr()));
            let (i, entity) = scene.entities.iter().enumerate().find(|(_, e)| {
                e.etype == "LINE" && Shared::ptr_eq(&e.insert_handle_path, &b.insert_handle_path)
            }).unwrap();
            assert!(Shared::ptr_eq(&entity.block_path, &scene.entities[0].block_path));
            assert!(Shared::ptr_eq(&entity.block_path, &view.entities[i].block_path));
            assert!(Shared::ptr_eq(&entity.insert_handle_path, &view.entities[i].insert_handle_path));
            let mut wire = serde_json::to_value(&view.entities[i]).unwrap();
            let mut old = view.entities[i].clone();
            assert_eq!(wire["insert_handle_path"], serde_json::json!(&b.insert_handle_path));
            wire.as_object_mut().unwrap().remove("insert_handle_path");
            old.insert_handle_path = Shared::default();
            assert_eq!(serde_json::from_value::<cad_kernel::canonical_scene::CanonicalEntity>(wire.clone()).unwrap(), old);
            assert_eq!(serde_json::to_value(old).unwrap(), wire);
        }
        assert_eq!(cells.len(), 12);
        for points in [false, true] {
            let page = query_entity_view(
                &scene, None, &[], &["LINE".into()], Some("chair"), None, points, false, 1, 3,
            ).unwrap();
            let owned = query_scene_entities_in_scene_with_text_paged_opts(
                &scene, None, &[], &["LINE".into()], Some("chair"), None, points, false, 1, 3,
            ).unwrap();
            assert_eq!((page.total, page.returned, page.next_offset), (12, 3, Some(4)));
            assert_eq!(serde_json::to_vec(&page).unwrap(), serde_json::to_vec(&owned).unwrap());
            for row in &page.entities {
                assert!(scene.entities.iter().any(|src| std::ptr::eq(src, row.entity)));
                assert!(!row.entity.points.is_empty());
                let json = serde_json::to_value(row).unwrap();
                assert_eq!(json["points"].as_array().unwrap().is_empty(), !points);
                assert_eq!(json["insert_handle_path"], serde_json::json!(row.entity.insert_handle_path));
            }
        }
        let layer = r2c3.layer.clone();
        for (bounds, offset, limit) in [
            (None, 0, 0),
            (Some([9., 19., 42., 32.]), 2, 4),
            (None, usize::MAX, 1),
        ] {
            let page = block_instance_view(
                &scene, Some("hair"), bounds, std::slice::from_ref(&layer), offset, limit,
            );
            let owned = list_block_instances_in_scene_paged(
                &scene, Some("hair"), bounds, Some(&layer), offset, limit,
            );
            assert_eq!(page.total, 12);
            assert_eq!(serde_json::to_vec(&page).unwrap(), serde_json::to_vec(&owned).unwrap());
            for (row, original) in page.instances.iter().zip(scene.block_instances.iter().skip(page.offset)) {
                assert!(std::ptr::eq(*row, original));
            }
        }
        // A detached but equal allocation must be charged independently.
        let shared = estimate_scene_bytes(&scene);
        let path = scene.entities[0].block_path.clone();
        scene.entities[0].block_path = Shared::from(path.to_vec());
        let detached = estimate_scene_bytes(&scene);
        assert_eq!(detached - shared, 2 * std::mem::size_of::<usize>()
            + std::mem::size_of_val(path.as_ref()) + path.iter().map(String::len).sum::<usize>());
        scene.entities[0].block_path = path;
        let attrs = scene.block_instances[0].attribs.clone();
        scene.block_instances[0].attribs = Shared::new((*attrs).clone());
        assert!(estimate_scene_bytes(&scene) > shared);
        scene.block_instances[0].attribs = attrs;
        assert_eq!(estimate_scene_bytes(&scene), shared);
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
        // Empty measurement (non-finite) must replace `<>` with empty string `""`
        assert_eq!(substitute_dim_measurement("<>", f64::NAN), "");
        assert_eq!(substitute_dim_measurement("A<>B", f64::NAN), "AB");
        assert_eq!(substitute_dim_measurement("", f64::INFINITY), "");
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
    fn spline_candidate_reports_directed_span_even_on_nonzero_knots() {
        let mut spline = acadrust::entities::Spline::from_control_points(
            3,
            [0., 0.5, 1., 5.].map(|x| Vector3::new(x, 0., 0.)).to_vec(),
        );
        spline.knots = vec![2., 2., 2., 2., 7., 7., 7., 7.];
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Spline(spline)).unwrap();
        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let row = scene.entities.iter().position(|e| e.etype == "SPLINE").unwrap();
        let sample = EdgeSource::whole(row, 0).portion(0.75, 0.875).oriented(true);
        let origins = LoopOrigins {
            touching_hole: Some(Box::new(TouchingHole {
                depth: 2, sample: Some(sample), from_duplicate: false,
            })),
            ..Default::default()
        };
        let detail = origins.hole_detail(&scene).unwrap();
        let info = &detail["sample"];
        assert_eq!(info["chord_interval"], serde_json::json!([0.875, 0.75]));
        let range = &info["spline_interval"];
        assert_eq!(range["span"], 3);
        assert_eq!(range["local"], info["chord_interval"]);
        assert_eq!(range["parameters"], serde_json::json!([6.375, 5.75]));
        assert_eq!(range["interpolated"], true);
    }

    #[test]
    fn returning_spline_preserves_length_without_sliver_faces() {
        // Public canteen.dwg, INSERT A4949 / SPLINE A4930.
        let x = 37378.081822394626_f64;
        let mut sp = acadrust::entities::Spline::from_control_points(
            3,
            [12778.04727561542, 12778.047272886659, 12778.047272887197, 12778.04727561542]
                .map(|y| Vector3::new(x, y, 0.)).to_vec(),
        );
        sp.flags.closed = true;
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Spline(sp)).unwrap();
        let mut scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let row = scene.entities.iter().position(|e| e.etype == "SPLINE").unwrap();
        let e = &scene.entities[row];
        assert!(e.closed && e.length > 0.);
        assert_eq!(e.area, 0.);
        assert!(e.points.iter().all(|p| p[0] == x));
        let compute = |s: &NormalizedScene| {
            compute_closed_loops_for_entities_with_gap_tol(s, &[], None, None, false, false)
        };
        assert!(compute(&scene).rows.is_empty());

        // Replay the old seven samples alone. Two were one ulp off the fixed axis.
        let e = &mut scene.entities[row];
        let drift = x.next_down();
        e.points = vec![
            [x, 12778.04727561542], [x, 12778.047274403154],
            [x, 12778.047273830822], [x, 12778.047273619919],
            [drift, 12778.047273572078], [drift, 12778.047273569051],
            [x, 12778.04727561542],
        ];
        e.bbox = bbox_from_points(&e.points).unwrap();
        e.area = contour_signed_area(&e.points).abs();
        let before = compute(&scene);
        assert_eq!(before.rows.len(), 2);
        for (ring, (expected, bbox)) in before.rows.iter().zip([
            (7.24859376732e-18, [drift, 12778.04727357215, x, 12778.04727561542]),
            (1.6676966743e-23, [drift, 12778.047273569051, drift, 12778.04727357215]),
        ]) {
            assert_eq!(ring.origins.contours, [row]);
            assert_eq!(ring.bbox, bbox);
            assert!((ring.area - expected).abs() < expected * 1e-10);
        }
    }

    #[test]
    fn split_shells_share_area_inputs_with_reported_loops() {
        let check = |side: f64, count: usize, scale: f64, shift: f64, mirror: f64, angle: f64| {
            let (sin, cos) = angle.to_radians().sin_cos();
            let mut doc = CadDocument::new();
            let mut poly = LwPolyline::new();
            poly.is_closed = true;
            for [x, y] in [
                [0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.],
                [-side, 0.], [-side, -side], [0., -side],
            ] {
                poly.add_point(Vector2::new(
                    shift + scale * (mirror * x * cos - y * sin),
                    -shift + scale * (mirror * x * sin + y * cos),
                ));
            }
            doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
            let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
            let sum = compute_closed_loops_with_all_opts(&scene, &[], None, None, false, false);
            let region = prepare_model_region_contours(&scene, &[], &HashSet::new(), false, None, false);
            assert!(region.degraded_reasons.is_empty());
            assert_eq!(region.contours.len(), count);
            assert!(!sum.degraded && !sum.loops_incomplete);
            assert_eq!(sum.rows.len(), count);
            assert_eq!(sum.traces.len(), 1);
            assert_eq!(sum.traces[0].inputs, count);
            let expected = scale.powi(2) * if count == 2 { 1. + side.powi(2) } else { 1. };
            assert_eq!(sum.by_layer_net_area.len(), 1);
            for area in [sum.total_net_area.unwrap(), sum.by_layer_net_area["0"]] {
                assert!((area - expected).abs() < expected * 1e-9, "{area} vs {expected}");
            }
            let mut links = Vec::new();
            for ring in &sum.rows {
                assert_eq!(ring.origins.contours, [0]);
                links.extend_from_slice(&ring.origins.area_inputs);
            }
            links.sort_unstable();
            assert_eq!(links, (0..count).map(|i| (0, i)).collect::<Vec<_>>());
        };
        for (side, count) in [(1e-7, 1), (1e-4, 2)] {
            for (scale, shift) in [(0.001, 0.), (1., 0.), (1., 1e6), (1000., 1e6)] {
                for mirror in [-1., 1.] {
                    for angle in [0., 37.] {
                        check(side, count, scale, shift, mirror, angle);
                    }
                }
            }
        }
    }

    #[test]
    fn closed_area_inputs_borrow_native_geometry_and_own_reconstructed_arcs() {
        let mut doc = CadDocument::new();
        let mut poly = LwPolyline::new();
        poly.is_closed = true;
        poly.add_point_with_bulge(Vector2::new(0., 0.), 0.5);
        poly.add_point(Vector2::new(10., 0.));
        poly.add_point(Vector2::new(10., 10.));
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        for start in [0.0, PI] {
            let arc = Arc::from_center_radius_angles(
                Vector3::new(30., 0., 0.), 5., start, start + PI,
            );
            doc.add_entity(EntityType::Arc(arc)).unwrap();
        }
        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        let scope = AreaCollectScope {
            layers: &[],
            frozen_layers: None,
            norm_bbox: None,
            include_nonplot_layers: false,
            include_occluded: false,
        };
        let inputs = collect_scene_area_inputs(&scene, None, &scope);
        let bucket = inputs.by_space.values().next().unwrap();
        assert_eq!(bucket.closed_contours.len(), 2);
        let native = bucket.closed_contours.iter().find(|c| c.src == "lwpolyline").unwrap();
        let ent = &scene.entities[native.rows[0]];
        assert!(matches!(native.pts, std::borrow::Cow::Borrowed(_)));
        assert!(std::ptr::eq(native.pts.as_ref(), ent.points.as_slice()));
        assert!(std::ptr::eq(
            native.curve_segments.unwrap(),
            ent.curve_segments.as_ref().unwrap().as_slice(),
        ));
        let arc = bucket.closed_contours.iter().find(|c| c.src == "stitched_segments").unwrap();
        assert!(matches!(arc.pts, std::borrow::Cow::Owned(_)));
        assert_eq!(arc.rows.len(), 2);
        assert!(bucket.open_segments.is_empty());
        let mut overlay = FloatOverlay::new_empty(Default::default(), Default::default(), 64);
        let mut contour = inputs.by_space.into_values().next().unwrap().closed_contours.pop().unwrap();
        contour.pts = std::borrow::Cow::Owned(vec![[0., 0.], [1., 0.], [0., 0.], [0., 1.]]);
        assert!(contour.prepare(&mut overlay, &mut RingBuffer::default(), &mut Vec::new()).unwrap().shapes.unwrap().is_empty());
    }

    #[test]
    fn area_candidates_keep_scene_ids_and_distinguish_an_empty_selection() {
        let mut doc = CadDocument::new();
        for (i, layer) in ["A", "B", "A", "A"].into_iter().enumerate() {
            let mut line = Line::default();
            line.common.layer = layer.into();
            line.start = Vector3::new(i as f64, 0., 0.);
            line.end = Vector3::new(i as f64, 1., 0.);
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        let frozen = HashSet::from([String::from("b")]);
        let scope = AreaCollectScope {
            layers: &[],
            frozen_layers: Some(&frozen),
            norm_bbox: Some([-0.5, -1., 2.5, 2.]),
            include_nonplot_layers: false,
            include_occluded: false,
        };
        let collect = |ids| {
            collect_scene_area_inputs(&scene, ids, &scope)
                .by_space.into_values()
                .flat_map(|space| space.open_segments)
                .map(|seg| seg.origin.unwrap().chord[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(collect(None), [0, 2]);
        assert!(collect(Some(Vec::new())).is_empty());
        assert_eq!(collect(Some(vec![2, 1, 0, 2, 3])), [2, 0, 2]);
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
        let compact = extract_closed_loops_in_scene(&scene, &[], None, 1.0, false, 1);
        assert_eq!((compact.total, compact.returned, compact.truncated), (3, 1, true));
        assert_eq!(compact.loops[0].vertices.capacity(), 0);
        assert!(std::sync::Arc::ptr_eq(&compact.loops[0].origins, &l_loop.origins));
        assert!(!l_loop.vertices.is_empty());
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
        let unrotated = load_or_build_scene_with_rotate(p_str, "Model", false).unwrap();
        let rotated = load_or_build_scene_with_rotate(p_str, "Model", true).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&unrotated, &rotated));
        assert!(!std::sync::Arc::ptr_eq(&unrotated.entity_rtree, &rotated.entity_rtree));
        assert!(unrotated.cached_canonical.get().is_none());
        assert!(rotated.cached_canonical.get().is_none());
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
        assert!(rotated.cached_canonical.get().is_none());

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

    }

    #[test]
    fn scene_cache_mru_survives_capacity_eviction() {
        // Other parallel tests deliberately evict the global cache on budget pressure.
        // Keep the real loader and cache, but give the capacity test its own process.
        const CHILD: &str = "CADPEEK_TEST_ISOLATED_MRU";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "scene_ir::tests::scene_cache_mru_survives_capacity_eviction"])
                .env(CHILD, "1")
                .env("CADPEEK_SCENE_CACHE_MB", "128")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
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
        let held = std::sync::Arc::clone(&lazy.entries[0].scene);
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
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.total_bytes(), 90);

        // Inserting 45 bytes exceeds 100-byte budget -> evicts LRU ("a")
        let evicted = cache.insert_with_budget(make_slot("c", 45), budget);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].key.path, "a");
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.total_bytes(), 90);

        // Mega scene exceeding budget must NOT reside in the global cache
        let evicted_mega = cache.insert_with_budget(make_slot("mega", 180), budget);
        assert_eq!(evicted_mega.len(), 1);
        assert_eq!(evicted_mega[0].key.path, "mega");
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.total_bytes() <= budget);

        // L1 stat hit, L2 CAS utime immunity, and L2 content-change invalidation
        let b = make_slot("b", 45);
        assert!(cache.get_matching(&b.key, FileVersion::sample(42)).is_some());
        assert!(cache.get_matching(&b.key, FileVersion::sample(43)).is_none());

        // Budget == 0 disables caching and drains existing entries
        let evicted_zero = cache.insert_with_budget(make_slot("z", 10), 0);
        assert_eq!(evicted_zero.iter().map(|s| s.key.path.as_str()).collect::<Vec<_>>(), ["c", "b", "z"]);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn strict_orientation_rejects_invalid_and_crossed_rings() {
        use geo::Orientation::{Clockwise, CounterClockwise};
        let mut buf = RingBuffer::default();
        let mut pts = [[0., 0.], [4., 0.], [4., 3.], [0., 3.]];
        for offset in [0., 22_500_123.] {
            let mut square = pts.map(|[x, y]| [x + offset, y + offset]);
            assert_eq!(buf.strict_orientation(&square), Some(CounterClockwise));
            square.reverse();
            assert_eq!(buf.strict_orientation(&square), Some(Clockwise));
        }
        let ptr = buf.0.as_ptr();
        assert_eq!(buf.strict_orientation(&pts[..3]), Some(CounterClockwise));
        assert_eq!(buf.0.as_ptr(), ptr);
        assert_eq!(buf.strict_orientation(&pts[..2]), None);
        pts.swap(0, 1);
        assert_eq!(buf.strict_orientation(&pts), None);
        for invalid in [
            [[0., 3.], [2., -3.], [-3., 1.], [3., 1.], [-2., -3.]],
            [[0., 0.], [3., 0.], [1., 1.], [3., 2.], [0., 2.]],
            [[0., 0.], [1., 0.], [2., 0.], [2., 2.], [0., 2.]],
            [[0., 0.], [2., 0.], [2., 0.], [2., 2.], [0., 2.]],
            [[0., 0.], [2., 0.], [2., 2.], [0., 2.], [0., 0.]],
            [[0., 0.], [2., 0.], [2., 2.], [0., 2.], [f64::NAN, 1.]],
        ] {
            assert_eq!(buf.strict_orientation(&invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn centroid_reuses_storage_across_orientation_and_scale() {
        let mut buffer = RingBuffer::default();
        let origin = [22_500_123.0, 3_512_789.0];
        let [x, y] = origin;
        let mut pts = [[x, y], [x + 6., y], [x, y + 3.]];
        assert_eq!(buffer.compute(&pts, origin), [x + 2., y + 1.]);
        let ptr = buffer.0.as_ptr();
        pts.reverse();
        assert_eq!(buffer.compute(&pts, origin), [x + 2., y + 1.]);
        assert_eq!(buffer.0.as_ptr(), ptr);
        let flat = [[x, y], [x + 1., y], [x + 8., y]];
        assert_eq!(buffer.compute(&flat, origin), [x + 3., y]);
        let tiny = [[0., 0.], [6e-9, 0.], [0., 3e-9]];
        let c = buffer.compute(&tiny, [0.; 2]);
        assert!((c[0] - 2e-9).abs() < 1e-23 && (c[1] - 1e-9).abs() < 1e-23);
        assert_eq!(buffer.0.as_ptr(), ptr);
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
        assert!(std::sync::Arc::ptr_eq(&norm.entity_rtree, &norm_canon.entity_rtree));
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
        let cells = |view: &cad_kernel::CanonicalScene| {
            let mut keys: Vec<_> = view.entities.iter()
                .filter(|e| e.text.as_deref() == Some("CLIP_OUT"))
                .map(|e| (e.handle, e.insert_handle_path.clone())).collect();
            keys.sort();
            keys
        };
        assert_eq!(cells(norm_canon), cells(&rich_canon));
        assert_eq!(cells(norm_canon).len(), 4);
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
    fn dimension_samples_borrow_contiguous_rows_and_preserve_fallback() {
        use std::borrow::Cow;
        let mut scene = build_normalized_scene(&CadDocument::new(), "Model", &[]).unwrap();
        scene.dim_samples = [0., 1., 4., 2.].into_iter().map(|x| crate::DimScaleSample {
            bbox: [x, 0., x, 1.],
            dimlfac: x + 1.,
            dimpost_unit_to_m: None,
            explicit_m_per_cad: None,
        }).collect();
        for bbox in [None, Some([9., 0., 10., 1.]), Some([4., 1., 0., 0.])] {
            let samples = scene.dim_samples_view(bbox);
            assert_eq!(samples.len(), 4);
            assert_eq!(samples.as_ptr(), scene.dim_samples.as_ptr());
        }
        let local = scene.dim_samples_view(Some([2., 0., 4., 1.]));
        assert_eq!(local.len(), 2);
        assert_eq!(local.as_ptr(), scene.dim_samples[2..].as_ptr());
        let sparse = scene.dim_samples_view(Some([2., 1., 0., 0.]));
        assert!(matches!(sparse, Cow::Owned(_)));
        assert_eq!(sparse.iter().map(|s| s.dimlfac).collect::<Vec<_>>(), [1., 2., 3.]);
    }

    #[test]
    fn viewport_compaction_preserves_prefix_and_split_order() {
        let row = |handle| SceneEntity { handle, ..Default::default() };
        for counts in [[0, 0, 0, 0], [1, 1, 1, 1], [3, 2, 0, 4], [0, 2, 3, 1], [3, 0, 1, 0]] {
            let mut rows = (0..=4).map(row).collect::<Vec<_>>();
            let mut expected = vec![0];
            for (i, &count) in counts.iter().enumerate() {
                expected.extend((0..count).map(|n| (i as u64 + 1) * 10 + n));
            }
            compact_viewport_rows(&mut rows, 1, |r, extra| {
                let n = counts[r.handle as usize - 1];
                if n == 0 { return false; }
                extra.extend((0..n-1).map(|j| row(r.handle * 10 + j)));
                r.handle = r.handle * 10 + n - 1;
                true
            });
            assert_eq!(rows.iter().map(|r| r.handle).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn viewport_fragments_move_buffers_and_preserve_instance() {
        let row = SceneEntity {
            source_document_id: 3,
            handle: 17,
            insert_handle_path: std::sync::Arc::from(["F[1,2]".into()]),
            points: vec![[0., 0.]; 1024],
            seg_curvatures: vec![(1., 1.); 1023],
            ..Default::default()
        };
        let identity = row.insert_handle_path.as_ptr();
        let a = vec![[1., 0.], [2., 0.]];
        let b = vec![[5., 0.], [9., 0.]];
        let buffers = [a.as_ptr(), b.as_ptr()];
        let mut out = Vec::new();
        append_viewport_fragments(&mut out, row, [(a, 1., 0.), (b, 4., 0.)].into_iter());
        assert_eq!(out.len(), 2);
        for (fragment, buffer) in out.iter().zip(buffers) {
            assert_eq!(fragment.points.as_ptr(), buffer);
            assert_eq!(fragment.seg_curvatures.capacity(), 0);
            assert_eq!(fragment.insert_handle_path.as_ref(), ["F[1,2]"]);
            assert_eq!((fragment.source_document_id, fragment.handle), (3, 17));
        }
        assert_eq!(out[1].insert_handle_path.as_ptr(), identity);
        assert_eq!(out[1].bbox, [5., 0., 9., 0.]);
        assert_eq!(out[1].length, 4.);
    }

    #[test]
    fn wipeout_borrows_ccw_and_unions_opposite_winding_by_draw_order() {
        let make = |kind: &str, points: Vec<[f64; 2]>| SceneEntity {
            bbox: bbox_from_points(&points).unwrap(),
            points,
            etype: kind.into(),
            space: "Model".into(),
            closed: kind != "LINE",
            ..Default::default()
        };
        let line = make("LINE", vec![[0., 1.], [10., 1.]]);
        let mut other_space = line.clone();
        other_space.space = "Layout1".into();
        let left = make("WIPEOUT", vec![[0., 0.], [7., 0.], [7., 2.], [0., 2.]]);
        let right = make("WIPEOUT", vec![[3., 0.], [3., 2.], [10., 2.], [10., 0.]]);
        assert_eq!(ccw_ring(&left.points).as_ptr(), left.points.as_ptr());
        assert!(matches!(ccw_ring(&right.points), std::borrow::Cow::Owned(_)));
        let closed = make("LWPOLYLINE", vec![[0., 0.], [0., 2.], [10., 2.], [10., 0.]]);
        let mut rows = [line.clone(), closed, other_space, left, right, line];
        assert_eq!(apply_wipeout_occlusion(&mut rows), 2);
        assert_eq!(rows.map(|e| e.occluded_by_wipeout), [true, true, false, false, false, false]);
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
        let shapes = clip_polygon_shapes_by_contours(&poly, &[&wipeout_a, &wipeout_c]);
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
        let line_covered = clip_open_polyline_by_contours(
            &[[2.0, 5.0], [8.0, 5.0]], &[&wipeout_a, &ccw_ring(&wipeout_b), &wipeout_c],
        );
        let cov_len: f64 = line_covered.iter().map(|c| polyline_perimeter(c, false)).sum();
        assert!(
            (cov_len - 6.0).abs() < 1e-3,
            "overlapping WIPEOUTs must cover full open segment length 6.0, got {cov_len}"
        );
    }

    #[test]
    fn hatch_style_tracks_local_islands_independent_of_distance_and_winding() {
        use acadrust::entities::HatchStyleType::{Normal, Outer, Ignore};
        let square = |x: f64, y: f64, w: f64| vec![[x,y], [x+w,y], [x+w,y+w], [x,y+w]];
        for distance in [100., 1e10] {
            for reverse in [false, true] {
                let mut hole = square(2., 2., 6.);
                if reverse { hole.reverse(); }
                let rings = [square(0., 0., 10.), hole, square(4., 4., 2.), square(distance, 0., 3.)];
                for (style, expected) in [(Outer, 73.), (Normal, 77.), (Ignore, 109.)] {
                    let area = compute_hatch_area_by_style(&rings, style);
                    assert!((area - expected).abs() < 1e-8, "{distance} {reverse}: {area} vs {expected}");
                }
            }
        }
    }

    #[test]
    fn partition_disjoint_bbox_components_keep_transitive_and_duplicate_ids() {
        let mut boxes = vec![[5., 0., 6., 1.], [0., 0., 1., 1.], [3., 0., 5., 1.],
                             [0., 3., 1., 4.], [1., 0., 3., 1.]];
        boxes.extend(std::iter::repeat_n([1., 0., 3., 1.], 8192));
        let groups = partition_disjoint_bbox_components(&boxes, 0.);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1], [3]);
        assert!(groups[0].iter().copied().eq((0..boxes.len()).filter(|&i| i != 3)));
    }

    #[test]
    fn partition_long_chains_and_cliques_keep_input_order() {
        let n = 16_384usize;
        let started = std::time::Instant::now();
        let groups = partition_by_bounds(3 * n, 0., |i| {
            let x = (i / 3) as f64;
            match i % 3 {
                0 => [x, 0., x + 1., 0.],
                1 => [-x, 3., x, 6.],
                _ => [x, 9., x, 9.],
            }
        });
        assert_eq!(groups.len(), n + 2);
        for j in 0..2 {
            assert!(groups[j].iter().copied().eq((j..n * 3).step_by(3)));
        }
        for (i, group) in groups[2..].iter().enumerate() {
            assert_eq!(group, &[i * 3 + 2]);
        }
        eprintln!("partition {} boxes in {:?}", 3 * n, started.elapsed());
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
            let n = if case < 8 { [0, 1, 2, 3, 16, 63, 64, 65][case] } else { 64 + (rng.next_u64() as usize % 160) };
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
    fn indexed_ray_matches_scan_on_both_sides_and_vertices() {
        let pts = vec![[0.,0.], [10.,0.], [10.,2.], [3.,2.], [2.,3.],
                       [3.,4.], [10.,4.], [10.,6.], [0.,6.]];
        let parent = ContourNode::new(pts, [0.,0.,10.,6.], 45., None, 1e-8);
        let tree = build_polygon_edge_rtree(&parent.pts);
        for x in [0., 1., 2., 2.5, 3., 4.999, 5., 8., 10.] {
            for y in [0., 1., 2., 2.5, 3., 4., 5., 6.] {
                let p = [x, y];
                assert_eq!(indexed_point_test(p, &parent, &tree, 0.0),
                           point_in_or_on_polygon(p, &parent.pts, 0.0), "{p:?}");
                assert_eq!(indexed_point_test(p, &parent, &tree, 1e-8),
                           point_in_or_on_polygon(p, &parent.pts, 1e-8), "{p:?}");
            }
        }
    }

    #[test]
    fn arc_sampling_stabilizes_roundoff_without_merging_distinct_angles() {
        let quarter = PI / 2.0;
        for scale in [1e-6, 1.0, 1e9] {
            assert_eq!(adaptive_arc_steps(quarter + 2e-15, scale), 16);
            assert_eq!(adaptive_arc_steps(quarter - 2e-15, scale), 16);
            assert_eq!(adaptive_arc_steps(quarter + 1e-10, scale), 17);
        }
        let source = EdgeSource::whole(7, 0).portion(0.25, 0.75).oriented(true);
        assert_eq!(source.portion(0.0, 0.5).interval, [0.75, 0.5]);
    }

    #[test]
    fn split_and_coincident_edges_keep_original_chords() {
        let mut input = Vec::new();
        for (row, (a, b)) in [
            ((0., 0.), (10., 0.)), ((10., 0.), (10., 6.)),
            ((10., 6.), (0., 6.)), ((0., 6.), (0., 0.)),
            ((10., 0.), (0., 0.)), ((5., -1.), (5., 7.)),
        ].into_iter().enumerate() {
            let mut seg = OpenSeg::straight(a, b, "0");
            seg.origin = Some(EdgeSource::whole(row, row + 7));
            input.push(seg);
        }
        let (faces, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
            &input, 1e-6, 1e-8, 1e-12, None, 1000, None, FacePolicy { minimal: true, ..Default::default() }, None,
        );
        assert!(!truncated && reason.is_none());
        assert_eq!(faces.len(), 2);
        for face in faces {
            for (i, &[x, y]) in face.pts.iter().enumerate() {
                let [nx, ny] = face.pts[(i + 1) % face.pts.len()];
                let mut actual = Vec::new();
                for &(edge, source) in &face.origins.edges {
                    if edge == i {
                        let [row, chord] = source.chord;
                        assert_eq!(chord, row + 7);
                        let seg = &input[row];
                        for (t, (px, py)) in source.interval.into_iter().zip([(x, y), (nx, ny)]) {
                            assert!((seg.a.0 + t * (seg.b.0 - seg.a.0) - px).abs() < 1e-12);
                            assert!((seg.a.1 + t * (seg.b.1 - seg.a.1) - py).abs() < 1e-12);
                        }
                        actual.push(row);
                    }
                }
                actual.sort_unstable();
                let expected = if y == 0. && ny == 0. { vec![0, 4] }
                    else if y == 6. && ny == 6. { vec![2] }
                    else if x == 0. && nx == 0. { vec![3] }
                    else if x == 10. && nx == 10. { vec![1] }
                    else { assert_eq!((x, nx), (5., 5.)); vec![5] };
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn array_faces_resolve_every_directed_contributor_in_its_snapshot() {
        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("CROSS");
        let owner = doc.allocate_handle();
        block.handle = owner;
        doc.block_records.add(block).unwrap();
        for (x, y, u, v) in [
            (0., 0., 10., 0.), (10., 0., 10., 6.), (10., 6., 0., 6.),
            (0., 6., 0., 0.), (10., 0., 0., 0.), (5., -1., 5., 7.),
        ] {
            let mut line = Line::from_coords(x, y, 0., u, v, 0.);
            line.common.owner_handle = owner;
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        let mut array = Insert::new("CROSS", Vector3::new(100., 20., 0.));
        array.column_count = 2;
        array.column_spacing = 30.;
        doc.add_entity(EntityType::Insert(array)).unwrap();
        let mut scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        scene.doc_id = Some("revision-a".into());
        let result = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
        assert_eq!(result.loops.len(), 4);
        let mut paths = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        for ring in &result.loops {
            let mut path = None;
            let mut shared = 0;
            assert_eq!(ring.origins.edges.len(), 5);
            for group in ring.origins.edges.chunk_by(|a, b| a.0 == b.0) {
                let i = group[0].0;
                let a = ring.vertices[i];
                let b = ring.vertices[(i + 1) % ring.vertices.len()];
                let mut directions = vec![];
                for &(_, edge) in group {
                    let [row, chord] = edge.chord;
                    let e = &scene.entities[row];
                    let sample = LoopOrigins::chord_sample(&scene, edge.chord).unwrap();
                    let key = sample["source_ref"].as_str().unwrap();
                    assert_eq!(key, source::key("revision-a", &scene, e));
                    assert_ne!(key, source::key("revision-b", &scene, e));
                    assert_eq!(sample["source_document_id"], 0);
                    assert_eq!(sample["space"], "Model");
                    assert_eq!(sample["handle_hex"], e.handle_hex);
                    assert_eq!(sample["insert_handle_path"], serde_json::json!(e.insert_handle_path));
                    assert_eq!(*path.get_or_insert(&e.insert_handle_path), &e.insert_handle_path);
                    keys.insert(key.to_owned());
                    let p = e.points[chord];
                    let q = e.points[chord + 1];
                    for (t, target) in edge.interval.into_iter().zip([a, b]) {
                        for axis in 0..2 {
                            assert!((p[axis] + t * (q[axis] - p[axis]) - target[axis]).abs() < 1e-10);
                        }
                    }
                    directions.push(edge.interval[1] > edge.interval[0]);
                }
                if group.len() > 1 {
                    assert_eq!(group.len(), 2);
                    assert_ne!(directions[0], directions[1]);
                    shared += 1;
                }
            }
            assert_eq!(shared, 1);
            paths.insert(path.unwrap());
        }
        assert_eq!(paths.len(), 2);
        assert_eq!(keys.len(), 12);
    }

    #[test]
    fn repeated_closed_contours_have_distinct_origins() {
        let mut doc = CadDocument::new();
        for _ in 0..2 {
            let mut p = LwPolyline::new();
            for (x, y) in [(0., 0.), (2., 0.), (2., 3.), (0., 3.)] {
                p.add_point(Vector2::new(x, y));
            }
            p.is_closed = true;
            doc.add_entity(EntityType::LwPolyline(p)).unwrap();
        }
        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let result = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
        assert_eq!(result.loops.len(), 1);
        let ring = &result.loops[0];
        assert_eq!(ring.origins.contours, [0]);
        assert_eq!(ring.origins.duplicates, [1]);
        assert!(serde_json::to_value(ring).unwrap().get("origins").is_none());
    }

    #[test]
    fn chord_orientation_survives_an_inverted_arc_correction() {
        let nodes = [[0., 0.], [2., 0.], [1., 0.01]];
        let straight = FaceEdgeStep {
            layer_id: 0, edge_idx: 0, delta_area: 0., exact_len: 0.,
            has_curve: false, is_approx: false, endpoint_moved: false, src_arc: None,
        };
        let curved = FaceEdgeStep {
            delta_area: -0.02, exact_len: 2.01, has_curve: true, ..straight
        };
        let walk = |ids: &[usize], steps: &[FaceEdgeStep]| {
            let mut cycles = Vec::new();
            decompose_face_at_pinch_vertices(ids, steps, &nodes, &["0".into()],
                &FxHashMap::default(), &EdgeOrigins::default(), None, 1e-10, &mut [0; 3], &mut 0, &mut cycles);
            cycles
        };
        let cycles = walk(&[0, 1, 2], &[curved, straight, straight]);
        assert_eq!(cycles.len(), 1);
        assert!(cycles[0].used_approx && cycles[0].exact_area.is_none());
        let reverse = FaceEdgeStep { delta_area: 0.02, ..curved };
        assert!(walk(&[1, 0, 2], &[reverse, straight, straight]).is_empty());
    }

    #[test]
    fn skinny_adjacent_faces_match_overlay_with_and_without_index() {
        let mut ov = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
        for flip in [false, true] {
            for slope in [0., 0.125, -2.] {
                let node = |mut pts: Vec<[f64; 2]>| {
                    for p in &mut pts {
                        p[1] += slope * p[0];
                    }
                    if flip { pts.reverse(); }
                    let bounds = bbox_from_points(&pts).unwrap();
                    let area = contour_signed_area(&pts).abs();
                    ContourNode::new(pts, bounds, area, None, 1e-8)
                };
                let parent = node(vec![
                    [0., 0.], [1024., 0.], [1024., 1.], [2., 1.],
                    [2., 1.001], [1024., 1.001], [1024., 2.], [0., 2.],
                ]);
                let tree = build_polygon_edge_rtree(&parent.pts);
                for child in [
                    node(vec![[2., 1.], [1024., 1.], [1024., 1.001], [2., 1.001]]),
                    node(vec![[0., 0.], [1024., 0.], [1024., 1.], [0., 1.]]),
                    node(vec![[0., 0.], [1024., 0.], [1024., 1.001], [0., 1.001]]),
                ] {
                    let outside = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(
                        &child.pts, &parent.pts
                    ).overlay(OverlayRule::Difference, FillRule::EvenOdd);
                    let expected = shapes_net_area_local(&outside) <= child.area * 1e-4;
                    for edges in [None, Some(&tree)] {
                        assert_eq!(polygon_strictly_contained_in_with_tree(
                            &child, &parent, 1e-8, edges, &mut ov,
                        ), expected, "flip={flip} slope={slope} child={:?}", child.pts);
                    }
                }
            }
        }
    }

    #[test]
    fn ring_boundary_preserves_small_offsets_on_long_and_short_edges() {
        let far = 2_f64.powi(40);
        let mut pts = vec![[far, far], [0., 0.], [far, 0.]];
        for _ in 0..2 {
            let node = ContourNode::new(
                pts.clone(), bbox_from_points(&pts).unwrap(), far * far * 0.5, None, 1e-6,
            );
            let tree = build_polygon_edge_rtree(&pts);
            for (y, expected) in [(1.00001, false), (1.000001, true), (1., true), (0.99999, true)] {
                assert_eq!(point_in_polygon(1., y, &pts), expected, "{pts:?}, {y}");
                for index in [None, Some(&tree)] {
                    assert_eq!(point_in_or_on_polygon_fast([1., y], &node, 1e-6, index), expected);
                }
            }
            pts.reverse();
        }
        let tiny = [[0., 0.], [5e-13, 0.], [5e-13, 5e-13], [0., 5e-13]];
        assert!(point_in_or_on_polygon([2e-13, 5e-13], &tiny, 1e-16));
        assert!(!point_in_or_on_polygon([2e-13, 5.01e-13], &tiny, 1e-16));
    }

    #[test]
    fn containment_rejects_bay_even_when_all_corners_touch_the_parent() {
        let node = |pts: Vec<[f64; 2]>| {
            let bounds = bbox_from_points(&pts).unwrap();
            let area = contour_signed_area(&pts).abs();
            ContourNode::new(pts, bounds, area, None, 1e-6)
        };
        let parent = node(vec![
            [0., 0.], [10., 0.], [10., 3.], [4., 3.],
            [4., 7.], [10., 7.], [10., 10.], [0., 10.],
        ]);
        let bay = node(vec![[4., 3.], [10., 3.], [10., 7.], [4., 7.]]);
        let bridge = node(vec![[0., 2.], [6., 2.], [6., 8.], [0., 8.]]);
        let inside = node(vec![[0., 3.], [4., 3.], [4., 7.], [0., 7.]]);
        let tree = build_polygon_edge_rtree(&parent.pts);
        let mut ov = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
        for edges in [None, Some(&tree)] {
            for (item, expected) in [(&bay, false), (&bridge, false), (&inside, true)] {
                assert_eq!(polygon_strictly_contained_in_with_tree(
                    item, &parent, 1e-6, edges, &mut ov
                ), expected);
            }
        }
    }

    #[test]
    fn straight_overlay_borrows_ccw_and_keeps_the_source_order() {
        let mut pts = vec![[0., 0.], [10., 0.], [10., 2.], [0., 2.]];
        for reverse in [false, true] {
            let node = ContourNode::new(pts.clone(), [0., 0., 10., 2.], 20., None, 1e-6);
            let steps = compute_level_overlay_steps(&[&node]);
            let mut budget = 0;
            let (path, approx) =
                materialize_contour_node_for_overlay(&node, steps, &mut budget).unwrap();
            assert!(!approx);
            assert_eq!(path.as_ptr() == node.pts.as_ptr(), !reverse);
            assert_eq!(contour_signed_area(&path), 20.);
            assert_eq!(node.pts, pts);
            pts.reverse();
        }
    }

    #[test]
    fn local_contours_move_buffers_and_reuse_nesting_for_clips() {
        use acadrust::entities::HatchStyleType;
        let square = |lo: f64, hi: f64| vec![[lo, lo], [hi, lo], [hi, hi], [lo, hi]];
        let points = square(0., 10.);
        let segments: Vec<_> = (0..4)
            .map(|i| PolyCurveSeg::Line(points[i], points[(i + 1) % 4]))
            .collect();
        let point_ptr = points.as_ptr();
        let segment_ptr = segments.as_ptr();
        let input: AreaContour = (points, None, None, Some(segments), false);
        let nodes = deduplicate_area_contours_local(std::iter::once(input), 1e-6, 1e-12, |_, _| {}, None);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].pts.as_ptr(), point_ptr);
        assert_eq!(nodes[0].curve_segments.as_ref().unwrap().as_ptr(), segment_ptr);
        assert!(nodes[0].is_curved);

        let rings = vec![square(0., 10.), square(2., 8.), square(4., 6.)];
        for (style, expected) in [
            (HatchStyleType::Normal, 68.),
            (HatchStyleType::Ignore, 100.),
            (HatchStyleType::Outer, 64.),
        ] {
            assert!((compute_hatch_area_by_style(&rings, style) - expected).abs() < 1e-7);
        }
        let prepared = PreparedModelRegionContours {
            bboxes: rings.iter().map(|p| bbox_from_points(p).unwrap()).collect(),
            source_approx: vec![false; rings.len()],
            contours: rings.into_iter().map(|p| (p, None, None, None, false)).collect(),
            degraded_reasons: Vec::new(),
            empty_scene: false,
        };
        for (clip, net, gross) in [
            (square(-1., 11.), 68., 100.),
            (vec![[0., 0.], [5., 0.], [5., 10.], [0., 10.]], 34., 50.),
        ] {
            for need_world in [true, false] {
                let r = evaluate_clipped_model_region(&prepared, std::slice::from_ref(&clip), need_world);
                assert!((r.net_area.unwrap() - net).abs() < 1e-7);
                assert!((r.gross_area.unwrap() - gross).abs() < 1e-7);
                assert_eq!(!r.net_contours_world.is_empty(), need_world);
            }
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
        let depths = compute_strict_containment_depths(&nodes, 1e-4).unwrap();
        assert_eq!(depths, vec![0, 1, 2, 0, 0]);
    }

    #[test]
    fn canonical_style_and_plot_flags_follow_the_layer_table() {
        let doc = CadDocument::new();
        let mut scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();
        for layer in ["Defpoints", "DEFPOINTS", "0"] {
            scene.entities.push(SceneEntity { layer: layer.into(), ..Default::default() });
        }
        let view = scene.to_canonical_scene();
        assert_eq!(view.visual_styles.len(), 2);
        assert_eq!(view.entities[0].style_id, view.entities[1].style_id);
        assert!(view.entities[0].is_nonplot() && view.entities[1].is_nonplot());
        assert!(!view.entities[2].is_nonplot());
        assert_eq!(view.query_bbox([-1.; 4]), Vec::<usize>::new());
        assert_eq!(view.query_bbox([0.; 4]), [0, 1, 2]);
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
        assert!(crate::memory_budget::with_test_limit(1, || scene.try_canonical_scene()).is_err());
        let recovered = scene.try_canonical_scene().unwrap();
        assert_eq!(recovered.entities.len(), 1);
        assert_eq!(recovered.query_bbox([9., 9., 11., 11.]), [0]);
        assert!(std::ptr::eq(recovered, scene.canonical_scene()));
        assert!(degraded_cs.entities.is_empty());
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
    fn layer_pass_coalesces_and_supplies_whole_without_leaking_filters() {
        let mut doc = CadDocument::new();
        for (layer, x) in [("A", 0.), ("B", 20.)] {
            let mut p = LwPolyline::new();
            p.common.layer = layer.into();
            p.is_closed = true;
            for [u, v] in [[x, 0.], [x+10., 0.], [x+10., 10.], [x, 10.]] {
                p.add_point(Vector2::new(u, v));
            }
            doc.add_entity(EntityType::LwPolyline(p)).unwrap();
        }
        let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
        crate::memory_budget::with_test_limit(1, || {
            assert!(scene.layer_loops().is_err());
        });
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let workers = (0..4).map(|_| scope.spawn(|| {
                barrier.wait();
                let view = scene.layer_loops().unwrap();
                assert_eq!(view.total_net_area, Some(200.));
                assert_eq!(view.by_layer_net_area["a"], 100.);
                view.rows.as_ptr() as usize
            })).collect::<Vec<_>>();
            for worker in workers {
                let addr = worker.join().unwrap();
                assert_eq!(addr, scene.try_closed_loops_all().unwrap().rows.as_ptr() as usize);
            }
        });
        let local = compute_closed_loops_with_all_opts(&scene, &["A".into()], None, None, false, false);
        assert_eq!(local.total_net_area, Some(100.));
        assert!(!local.by_layer_net_area.contains_key("b"));
        let audit = compute_closed_loops_with_gap_tol(&scene, &[], None, None);
        assert_eq!(audit.total_net_area, Some(200.));
        assert_eq!(audit.rows.len(), 2);
    }

    #[test]
    fn measure_snapshot_restores_parent_and_rejects_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.dxf");
        DxfWriter::new(&CadDocument::new()).write_to_file(&path).unwrap();
        let file = path.to_str().unwrap();
        let result = crate::with_measure_snapshot(file, || {
            let first = crate::load_cad_doc_cached(file).unwrap();
            let nested = crate::with_measure_snapshot(file, || Err::<(), _>("nested failure"));
            assert!(nested.is_err());
            assert!(std::sync::Arc::ptr_eq(&first, &crate::load_cad_doc_cached(file).unwrap()));
            fs::write(&path, b"").unwrap();
            crate::load_cad_doc_cached(file).err()
        });
        assert!(result.unwrap().starts_with("InputChanged:"));
        assert!(!crate::load_cad_doc_cached(file).err().unwrap().starts_with("InputChanged:"));
    }

    #[test]
    fn curve_partition_keeps_chord_incidence_and_integrates_each_side() {
        // Unit circle from -60 to +60 degrees. The cut at y=-1/2
        // leaves a 30-degree subarc, not 21.13% of the source arc.
        let h = PI / 3.0;
        let arc = crate::transform::ProjectedArc {
            center: (0., 0.), u: (1., 0.), v: (0., 1.), start: -h, sweep: 2. * h,
        };
        let len = 2. * h;
        let area = 0.5 * (len - len.sin());
        for sign in [1., -1.] {
            let a = if sign > 0. { arc } else { reverse_projected_arc(arc) };
            let input = [
                OpenSeg {
                    src_arc: Some(a), delta_area: sign * area, exact_len: len,
                    origin: Some(EdgeSource::whole(0, 0)),
                    ..OpenSeg::straight((0.5, -sign * h.sin()), (0.5, sign * h.sin()), "arc")
                },
                OpenSeg::straight((0., -0.5), (1., -0.5), "line"),
            ];
            let (pieces, reason) = node_open_segments_local_with_limits(
                &input, 1e-8, 1e-9, None, 8, None, None, false,
            );
            assert_eq!(reason, None);
            assert_eq!(pieces.len(), 4);
            assert_eq!(pieces[0].b, pieces[1].a);
            for piece in &pieces[..2] {
                let source = piece.origin.unwrap();
                let projected = piece.src_arc.unwrap();
                let [p, q] = source.arc_parameters(&a).unwrap();
                assert!((p - projected.start).abs() < 1e-14);
                assert!((q - p - projected.sweep).abs() < 1e-14);
                assert_eq!(source.oriented(true).arc_parameters(&a), Some([q, p]));
            }
            assert!((pieces[0].b.0 - pieces[2].b.0).abs() < 1e-14);
            assert!((pieces[0].b.1 - pieces[2].b.1).abs() < 1e-14);
            let cut = &pieces[usize::from(sign < 0.)];
            assert!(cut.is_approx && pieces[0].src_arc.is_some() && pieces[1].src_arc.is_some());
            assert!((cut.exact_len - PI / 6.).abs() < 1e-14);
            // Integral of sqrt(1-y^2) - 1/2 from -sqrt(3)/2 to -1/2.
            let expected = PI / 12. - 0.5 * (h.sin() - 0.5);
            assert!((cut.delta_area - sign * expected).abs() < 1e-14);
            assert!((pieces[0].delta_area + pieces[1].delta_area - sign * area).abs() < 1e-14);
            assert!((pieces[0].exact_len + pieces[1].exact_len - len).abs() < 1e-14);
        }
    }

    #[test]
    fn conic_lengths_survive_projection_clipping_and_tiny_mirrors() {
        for phase in [0.0_f64, 0.53, -1.12] {
            let (s, c) = phase.sin_cos();
            let arc = crate::transform::ProjectedArc {
                center: (0., 0.), u: (3. * c, 4. * c), v: (3. * s, 4. * s),
                start: phase + 0.3, sweep: TAU,
            };
            let e = conic_geometry(arc, &mut Default::default()).unwrap();
            assert!((e.length - 20.).abs() < 1e-12);
            assert!((length_in_rect(&e, [-3.1, -5., 0., 5.]) - 10.).abs() < 1e-12);
        }
        for sign in [-1., 1.] {
            let mat = SceneMat2D { a: -1e-5, d: 2e-7, ..SceneMat2D::identity() };
            assert!(!mat.is_conformal());
            let raw = [((-1., 0.), sign), ((1., 0.), 0.)];
            let (_, open, _, pieces) =
                tessellate_poly_world_with_curvatures(&raw, false, Vector3::UNIT_Z, &mat);
            assert!((open - pieces.iter().map(|p| p.1).sum::<f64>()).abs() < 1e-18);
            assert!(pieces[pieces.len()/2].1 > 10. * pieces[0].1);
            let (_, closed, area) = tessellate_poly_world(&raw, true, Vector3::UNIT_Z, &mat);
            assert!((closed - open - 2e-5).abs() < 1e-18);
            assert!((area - PI * 1e-12).abs() < 1e-25);
        }
    }

    #[test]
    fn curve_partition_open_bulge_keeps_slots_and_mirrored_affine_intervals() {
        let raw = [((0., 0.), 0.), ((0., 0.), -1.), ((4., 0.), 0.), ((4., 1.), 0.)];
        let mat = SceneMat2D { a: -2., d: 3., ..SceneMat2D::identity() };
        let (pts, _, _, curvs) =
            tessellate_poly_world_with_curvatures(&raw, false, Vector3::UNIT_Z, &mat);
        let segs = build_poly_curve_segments(&raw, false, &mat).unwrap();
        let intervals: Vec<_> = open_poly_intervals(&segs).map(|(_, arc)| arc).collect();
        assert_eq!(intervals.len(), pts.len()-1);
        assert_eq!(intervals.len(), curvs.len());
        assert!(intervals[0].is_none() && intervals.last().unwrap().is_none());
        let mut sum = 0.;
        for (i, piece) in intervals.iter().enumerate() {
            if let Some(a) = piece {
                let p = a.point(a.start);
                let q = a.point(a.start + a.sweep);
                assert!((p.0 - pts[i][0]).hypot(p.1 - pts[i][1]) < 1e-12);
                assert!((q.0 - pts[i+1][0]).hypot(q.1 - pts[i+1][1]) < 1e-12);
                sum += curvs[i].0 + (p.0*q.1 - p.1*q.0) * 0.5;
            }
        }
        assert!((sum - PI * 12.).abs() < 1e-11);
    }

    #[test]
    fn outgoing_order_preserves_near_collinear_directions_and_branch_cut() {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let o = [4., 4.];
        let a = [0., 0.];
        let b = [1., 1. + f64::EPSILON];
        assert_eq!(b[1] - o[1], b[0] - o[0]);
        assert_eq!(cmp_polar_dir(o, a, b), Greater);
        assert_eq!(cmp_polar_dir(o, b, a), Less);
        assert_eq!(cmp_polar_dir(o, a, [1., 1.]), Equal);
        let rays = [[-1., -1.], [0., -1.], [1., 0.], [0., 1.], [-1., 0.]];
        for (i, &u) in rays.iter().enumerate() {
            for (j, &v) in rays.iter().enumerate() {
                assert_eq!(cmp_polar_dir([0., 0.], u, v), i.cmp(&j));
            }
        }
    }

    #[test]
    fn orientation_preserves_offset_lost_in_coordinate_subtraction() {
        // (1 + EPSILON) - 4 rounds to -3. The represented point is still above y=x.
        let a = (0., 0.);
        let b = (1., 1. + f64::EPSILON);
        let c = (4., 4.);
        assert!(orient2d_pt(a, b, c) < 0.);
        assert!(orient2d_pt(a, c, b) > 0.);
        assert_eq!(orient2d_pt(a, (1., 1.), c), 0.);
        assert_eq!(orient2d_pt(a, c, (1., 2.)), 4.);
    }

    #[test]
    fn proper_crossing_preserves_directed_source_intervals() {
        let mut a = OpenSeg::straight((0., 0.), (8., 0.), "A");
        let mut b = OpenSeg::straight((2., -1.), (2., 1.), "B");
        a.origin = Some(EdgeSource { chord: [7, 4], interval: [0.75, 0.25] });
        b.origin = Some(EdgeSource::whole(9, 0));
        assert!(proper_line_crossing(a.a, a.b, b.a, b.b));
        assert!(proper_line_crossing(b.b, b.a, a.a, a.b));
        assert!(!proper_line_crossing(a.a, a.b, a.a, b.b));
        assert!(!proper_line_crossing(a.a, a.b, a.b, a.a));
        let (parts, reason) = node_open_segments_local_with_limits(
            &[a, b], 1e-7, 1e-8, None, 2, None, None, false,
        );
        assert_eq!(reason, None);
        let sources: Vec<_> = parts.iter().map(|s| {
            let src = s.origin.unwrap();
            (src.chord, src.interval)
        }).collect();
        assert_eq!(sources, [
            ([7, 4], [0.75, 0.625]), ([7, 4], [0.625, 0.25]),
            ([9, 0], [0., 0.5]), ([9, 0], [0.5, 1.]),
        ]);
    }

    #[test]
    fn shared_vertex_stays_exact_after_clustering() {
        let p = (0.7_f64, 0.7_f64);
        assert_ne!((p.0 + p.0 + p.0) * (1. / 3.), p.0);
        let a = (3., 0.);
        let b = (3., 3.);
        let c = (0., 3.);
        let graph = [(a,b), (c,p), (b,c), (p,a), (b,p)]
            .map(|(u,v)| OpenSeg::straight(u,v,"A"));
        let (faces, truncated, reason) = extract_cycles_from_open_segments_local_with_limits(
            &graph, 1e-6, 1e-7, 1e-12, None, 1000, None, FacePolicy::LINE, None);
        assert!(!truncated && reason.is_none());
        assert_eq!(faces.len(), 2);
        assert!(faces.iter().all(|f| f.pts.contains(&[p.0, p.1])));
    }

    #[test]
    fn noding_keeps_endpoints_and_distinguishes_contact_types() {
        let start = (2_f64.powi(40), 0.);
        let end = (0.00001, 0.);
        assert_ne!(start.0 + (end.0 - start.0), end.0);
        let cut = OpenSeg::straight((10_000_000., -1.), (10_000_000., 1.), "B");
        for (a, b) in [(start, end), (end, start)] {
            let line = OpenSeg::straight(a, b, "A");
            let (parts, reason) = node_open_segments_local_with_limits(
                &[line, cut.clone()], 1e-7, 1e-8, None, 2, None, None, false,
            );
            assert_eq!(reason, None);
            assert_eq!(parts.len(), 4);
            assert_eq!((parts[0].a, parts[1].b), (a, b));
            assert_eq!(parts[0].b, parts[1].a);
        }
        for (a, b, expected) in [
            ((2., -1.), (2., 1.), 4),   // proper crossing
            ((2., 0.), (2., 1.), 3),    // T
            ((4., 0.), (6., 1.), 2),    // shared end
            ((4., 0.), (0., 0.), 2),    // reverse duplicate
            ((6., 0.), (2., 0.), 4),    // partial overlap
            ((2., 1e-8), (2., 1.), 2),  // gap in strict mode
            ((1., 0.01), (2., 1.), 2),
        ] {
            let mut lines = [
                OpenSeg::straight((0., 0.), (4., 0.), "A"),
                OpenSeg::straight(a, b, "B"),
            ];
            for (row, line) in lines.iter_mut().enumerate() {
                line.origin = Some(EdgeSource::whole(row, 0));
            }
            let (parts, reason) = node_open_segments_local_with_limits(
                &lines, 1e-7, 1e-8, None, 2, None, None, true,
            );
            assert_eq!(reason, None);
            assert_eq!(parts.len(), expected, "{a:?} {b:?}");
            for (row, line) in lines.iter().enumerate() {
                let mut pos = (line.a, 0.);
                for piece in parts.iter().filter(|s| s.origin.unwrap().chord[0] == row) {
                    let [lo, hi] = piece.origin.unwrap().interval;
                    assert_eq!((piece.a, lo), pos);
                    assert!(hi > lo);
                    pos = (piece.b, hi);
                }
                assert_eq!(pos, (line.b, 1.));
            }
        }
    }

    #[test]
    fn repeated_contacts_charge_only_distinct_splits() {
        let edges = [
            OpenSeg::straight((0., 0.), (10., 0.), "A"),
            OpenSeg::straight((5., 0.), (5., 3.), "A"),
            OpenSeg::straight((5., 0.), (5., -3.), "A"),
        ];
        let (pieces, reason) = node_open_segments_local_with_limits(
            &edges, 1e-7, 1e-8, None, 1, None, None, false,
        );
        assert_eq!(reason, None);
        assert_eq!(pieces.len(), 4);
        let mut distinct = edges;
        distinct[2].a.0 = 7.;
        let (_, reason) = node_open_segments_local_with_limits(
            &distinct, 1e-7, 1e-8, None, 1, None, None, false,
        );
        assert!(reason.unwrap().contains("split_limit=1"));
    }

    #[test]
    fn batched_union_keeps_holes_and_overlaps() {
        let rect = |x: f64, y: f64, w: f64, h: f64| {
            ContourNode::new(
                vec![[x,y], [x+w,y], [x+w,y+h], [x,y+h]],
                [x,y,x+w,y+h], w*h, None, 1e-9,
            )
        };
        let nodes = [
            rect(0.,0.,10.,2.), rect(0.,8.,10.,2.), rect(0.,2.,2.,6.), rect(8.,2.,2.,6.),
            rect(1.,1.,2.,2.), rect(1.,1.,2.,2.),
        ];
        let refs: Vec<_> = nodes.iter().collect();
        let plan = compute_level_overlay_steps(&refs);
        let mut stats = OverlayError::default();
        let (area, count) = batched_curve_union(&refs, plan, 16, &mut stats).unwrap();
        assert!(stats.union_calls > 1);
        assert!((area - 65.).abs() < 1e-6);
        assert_eq!(count, 1);
        assert!(batched_curve_union(&refs, plan, 3, &mut stats).is_none());
    }

    #[test]
    fn preserved_auxiliary_records_are_scoped_to_model_measurements() {
        let mut probe = crate::ProbeInfo {
            recovered_errors: 2,
            preserved_auxiliary_records: Some(2),
            ..Default::default()
        };
        let check = |p: &crate::ProbeInfo, model| {
            let mut reasons = Vec::new();
            crate::append_scene_doc_degraded_reasons(&mut reasons, p, 0, model);
            crate::has_doc_completeness_degradation(&reasons)
        };
        assert!(!check(&probe, true));
        assert!(check(&probe, false));
        probe.skipped_records = 1;
        assert!(check(&probe, true));
        probe.skipped_records = 0;
        probe.recovered_errors = 3;
        assert!(check(&probe, true));
    }

    #[test]
    fn distinguish_curve_overlay_and_open_noding_budgets() {
        for code in ["conic_overlay_point_budget", "loop_noding_budget_exceeded"] {
            assert_eq!(crate::derive_area_m2_unavailable_reason(&[code.into()], None), code);
        }
    }

    #[test]
    fn transient_loop_failures_do_not_poison_scene_cache() {
        let mut doc = CadDocument::new();
        let mut poly = acadrust::entities::LwPolyline::new();
        for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
            poly.vertices.push(acadrust::entities::LwVertex::from_coords(x, y));
        }
        poly.is_closed = true;
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();
        let extract = || extract_closed_loops_in_scene(&scene, &[], None, 0.0, false, 10);
        crate::memory_budget::with_test_limit(1, || {
            assert!(scene.closed_loops_all().degraded);
            assert!(extract().degraded_reasons.iter().any(|r| r.contains("ResourceLimitExceeded")));
        });
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        crate::mcp_stdio::with_request(Some(flag), || {
            assert!(extract().degraded_reasons.iter().any(|r| r.contains("Cancelled")));
        });
        assert!(scene.cached_all_loops.get().is_none());
        assert_eq!(extract().total_net_area, Some(100.0));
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

    #[test]
    fn test_p0_conic_tangent_and_inscribed_polygon_containment_with_world_offset() {
        use crate::transform::ProjectedArc;

        // 1. Coaxial ellipses sharing exact major semi-axis a = 25, b_outer = 10 > b_inner = 8
        let outer_ell = ProjectedArc {
            center: (0.0, 0.0),
            u: (25.0, 0.0),
            v: (0.0, 10.0),
            start: 0.0,
            sweep: TAU,
        };
        let inner_ell = ProjectedArc {
            center: (0.0, 0.0),
            u: (25.0, 0.0),
            v: (0.0, 8.0),
            start: 0.0,
            sweep: TAU,
        };
        assert_eq!(
            contour_identity::inside_conic(inner_ell, outer_ell, 200.0 * PI, 250.0 * PI, 900.0),
            Some(true)
        );
        // Protruding inner conic must return Some(false)
        let protruding_ell = ProjectedArc {
            center: (0.01, 0.0),
            ..inner_ell
        };
        assert_eq!(
            contour_identity::inside_conic(protruding_ell, outer_ell, 200.0 * PI, 250.0 * PI, 900.0),
            Some(false)
        );

        // 2. Inscribed straight polygon whose vertices lie on the circle boundary (with world-offset roundoff)
        let circle = ProjectedArc {
            center: (0.0, 0.0),
            u: (4.0, 0.0),
            v: (0.0, 4.0),
            start: 0.0,
            sweep: TAU,
        };
        let inscribed_tri = [
            [4.0 * (1.0 + 3.5e-14), 0.0],
            [0.0, 4.0],
            [-3.2, -2.4],
        ];
        assert_eq!(
            contour_identity::contains_polygon(circle, &inscribed_tri, 12.0, 16.0 * PI, 400.0),
            Some(true)
        );
        let outside_tri = [[4.01, 0.0], [0.0, 4.0], [-3.2, -2.4]];
        assert_eq!(
            contour_identity::contains_polygon(circle, &outside_tri, 12.0, 16.0 * PI, 400.0),
            Some(false)
        );

        // 3. Tangent circle inside a 5-vertex (non-rect-shortcut) stitched square shifted from world origin
        let r = 7.0_f64;
        let eps_round = 4.5e-12; // world-coordinate roundoff before shifting by (300, 220)
        let sq_pts = vec![
            [0.0, 0.0],
            [2.0 * r, 0.0],
            [2.0 * r, 2.0 * r],
            [0.0, 2.0 * r],
            [0.0, 0.6 * r], // 5th collinear vertex disables O(1) is_axis_aligned_rect shortcut
        ];
        let mut outer_node = ContourNode::new(
            sq_pts,
            [0.0, 0.0, 2.0 * r, 2.0 * r],
            4.0 * r * r,
            None,
            1e-6,
        );
        outer_node.origin_mag = 380.0;
        let inner_arc = ProjectedArc {
            center: (r - eps_round, r),
            u: (r, 0.0),
            v: (0.0, r),
            start: 0.0,
            sweep: TAU,
        };
        let mut inner_node = ContourNode::new(
            overlay_conic(&inner_arc, 64),
            [-eps_round, 0.0, 2.0 * r - eps_round, 2.0 * r],
            PI * r * r,
            Some(inner_arc),
            1e-6,
        );
        inner_node.origin_mag = 380.0;
        let depths = compute_strict_containment_depths(&[outer_node, inner_node], 1e-4).unwrap();
        assert_eq!(depths, vec![0, 1]);

        // 4. Near-duplicate equal-area small circles displaced by sub-nanometer offset at distant world origin
        // must reject strict containment (`Some(false)`) rather than stalling with `None`.
        let small_a = ProjectedArc {
            center: (0.0, 0.0),
            u: (0.08, 0.0),
            v: (0.0, 0.08),
            start: 0.0,
            sweep: TAU,
        };
        let small_b = ProjectedArc {
            center: (1.1e-10, 0.0),
            u: (0.08 * (1.0 - 9e-11), 0.0),
            v: (0.0, 0.08 * (1.0 - 9e-11)),
            start: 0.0,
            sweep: TAU,
        };
        assert_eq!(
            contour_identity::inside_conic(
                small_b,
                small_a,
                PI * 0.08 * 0.08 * (1.0 - 1.8e-10),
                PI * 0.08 * 0.08,
                220.0,
            ),
            Some(false)
        );
    }
}
