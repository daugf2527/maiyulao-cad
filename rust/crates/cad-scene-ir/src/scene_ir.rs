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
const SCENE_TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

use crate::transform::Mat4;
pub mod spatial;
mod xclip;
mod layer_table;
mod mat2d;
mod leaf_visit;
mod region_area;
mod units_fonts;
mod types;
mod cache;
mod viewport_anno;
pub mod model_vp_cache;
mod wipeout;
mod query_engine;
mod planar_cycles;
mod overlay_ops;
pub mod placement;
mod arc_metric;
mod contour_identity;
pub mod shallow;
use arc_metric::ArcMetric;
use leaf_visit::{LeafVisitCtx, NativeSpace};
pub use cad_kernel::SortOrderIndex;
pub use xclip::*;
pub use layer_table::*;
pub use mat2d::*;
pub use units_fonts::*;
pub use types::*;
pub use cache::*;
pub use viewport_anno::*;
pub use wipeout::*;
pub use query_engine::*;
pub use planar_cycles::*;
pub use overlay_ops::*;
mod array_page;
mod array_bounds;
mod own_properties;
mod web_bridge;
pub use array_page::{instance_mode, QueryPage};
pub use own_properties::{
    effective_linetype, DrawingProperties, InstanceRow, OwnColor, OwnLineweight, OwnProperties,
};
pub use web_bridge::*;
use spatial::Representation;
pub mod source;

// ===========================================================================
// Scene Normalization Engine
// ===========================================================================

use crate::geometry_core::dxftype_name;

struct PreparedSceneXref<'a> {
    prep_id: usize,
    source_document_id: usize,
    xref: &'a crate::fidelity_ext::ResolvedXref,
    layer_states: HashMap<String, crate::LayerState>,
    layers: LayerTable,
    xclip: XClipIndex,
    sort_index: cad_kernel::SortOrderIndex<'a>,
    style_fonts: HashMap<String, String>,
    proxy_banners: ProxyBannerRegistry,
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
        document_ids: &BTreeMap<&'a Path, usize>,
        next_prep_id: &mut usize,
    ) -> HashMap<String, Self> {
        let mut out = HashMap::with_capacity(resolved.len());
        for xr in resolved {
            let prep_id = *next_prep_id;
            *next_prep_id += 1;
            let source_document_id = document_ids
                .get(xr.resolved_path.as_path())
                .copied()
                .unwrap_or(0);
            let eff_states = crate::effective_xref_layer_states(parent_layer_states, xr);
            let sort_index = cad_kernel::SortOrderIndex::build(&xr.doc);
            let children =
                Self::build_map(&eff_states, &xr.children, document_ids, next_prep_id);
            out.insert(
                xr.block_name.to_ascii_lowercase(),
                Self {
                    prep_id,
                    source_document_id,
                    xref: xr,
                    layers: LayerTable::from_layer_states(&eff_states),
                    layer_states: eff_states,
                    xclip: build_xclip_index(&xr.doc),
                    sort_index,
                    style_fonts: build_style_font_map(&xr.doc),
                    proxy_banners: ProxyBannerRegistry::from_doc(&xr.doc),
                    anno_active_scale_name: crate::host_active_annotation_scale_name(&xr.doc),
                    children,
                },
            );
        }
        out
    }

    fn collect_flat<'b>(
        map: &'b HashMap<String, Self>,
        by_id: &mut Vec<Option<&'b Self>>,
    ) {
        for prep in map.values() {
            if prep.prep_id >= by_id.len() {
                by_id.resize(prep.prep_id + 1, None);
            }
            by_id[prep.prep_id] = Some(prep);
            Self::collect_flat(&prep.children, by_id);
        }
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
    native_space: NativeSpace<'a>,
    doc: &'a CadDocument,
    placements: spatial::Placements,
    definitions: &'a mut spatial::Definitions,
    source_document_id: usize,
    surfaces: &'a mut crate::explode::SurfaceCache,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    layers: &'a LayerTable,
    layer_states: &'a HashMap<String, crate::LayerState>,
    linetype_intern: HashMap<String, Arc<str>>,
    parent_nonplot: bool,
    current_entity_color: (u16, Option<[u8; 3]>),
    current_entity_lineweight_mm: Option<f64>,
    current_entity_linetype: Option<Arc<str>>,
    current_entity_inherited_parent_layer: bool,
    xclip: &'a XClipIndex,
    model_clips: &'a mut BTreeMap<Arc<[String]>, ActiveClip>,
    sort_index: &'a cad_kernel::SortOrderIndex<'a>,
    style_fonts: &'a HashMap<String, String>,
    xrefs: &'a HashMap<String, PreparedSceneXref<'a>>,
    xref_failures: Option<&'a crate::fidelity_ext::XrefFailures>,
    xref_issues: &'a mut Vec<XrefIssue>,
    proxy_banners: ProxyBannerRegistry,
    /// Active `$CANNOSCALE` name for annotative entity visibility & per-scale placement overrides.
    anno_active_scale_name: String,
    entities: Vec<SceneEntity>,
    block_instances: Vec<BlockInstanceRow>,
    ole_frames: Vec<OleFrameRef>,
    insert_handle_stack: Arc<[String]>,
    truncated: bool,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    unresolved_blocks: cad_kernel::expander::UnresolvedBlocks,
    invalid_entities_skipped: usize,
    invalid_coords_skipped: usize,
    hidden_layer_entity_count: usize,
    hidden_by_layer: BTreeMap<String, usize>,
    missing_xrefs_count: usize,
    missing_xref_blocks: Vec<String>,
    spline_errors: std::collections::BTreeSet<&'static str>,
    projection_errors: BTreeMap<&'static str, usize>,
    layout_status: Result<(), crate::CadError>,
    dim_samples: Vec<crate::DimScaleSample>,
    hatch_overlay: Option<FloatOverlay<[f64; 2], i64>>,
}

pub fn attdef_value(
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

/// Text an ATTDEF draws as a member of a block or XREF instance (non-empty SceneIR
/// `block_path`): only a visible, non-blank constant default. Variable and hidden
/// definitions are ATTRIB templates there, so their TAG never reaches any bound.
pub fn attdef_instance_value(def: &acadrust::entities::AttributeDefinition) -> Option<&str> {
    attdef_value(def, true).ok().filter(|v| !v.trim().is_empty())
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
        if ent.lineweight_mm.is_none() {
            ent.lineweight_mm = self.current_entity_lineweight_mm;
        }
        if ent.linetype.is_none() {
            ent.linetype = self.current_entity_linetype.clone();
        }
        if !ent.inherited_parent_layer {
            ent.inherited_parent_layer = self.current_entity_inherited_parent_layer;
        }
        if ent.insert_handle_path.is_empty() && !self.insert_handle_stack.is_empty() { ent.insert_handle_path = self.insert_handle_stack.clone(); }
        if ent.points.capacity() > ent.points.len() + 4 { ent.points.shrink_to_fit(); }
        self.entities.push(ent);
    }

    #[inline(never)]
    fn visit_leaf_entity(
        &mut self,
        e: &'a EntityType,
        leaf: LeafVisitCtx<'_>,
        placed_parts: &mut Option<crate::curves::SplineControls>,
    ) -> Option<[f64; 4]> {
        if cad_kernel::is_insert(e) {
            return None;
        }
        match e {
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Polyline(_)
            | EntityType::Polyline3D(_)
            | EntityType::Leader(_) => self.visit_linear_or_polyline(e, leaf),
            EntityType::Point(pt) => self.visit_point(pt, leaf),
            EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                self.visit_conic(e, leaf)
            }
            EntityType::Spline(sp) => self.visit_spline(sp, leaf, placed_parts),
            EntityType::Helix(hx) => self.visit_helix(hx, leaf),
            EntityType::Solid(_) | EntityType::Wipeout(_) => self.visit_solid_or_wipeout(e, leaf),
            EntityType::Hatch(h) => self.visit_hatch(h, leaf),
            EntityType::Text(t) => self.visit_text(t, leaf),
            EntityType::MText(m) => self.visit_mtext(m, leaf),
            EntityType::AttributeEntity(att) => self.visit_attrib(att, leaf),
            EntityType::AttributeDefinition(attdef) => self.visit_attdef(attdef, leaf),
            EntityType::Shape(shp) => self.visit_shape(shp, leaf),
            EntityType::Dimension(d) => self.visit_dimension(e, d, leaf),
            EntityType::MultiLeader(ml) => self.visit_multileader(ml, leaf),
            EntityType::Ray(r) => self.visit_infinite_line(r.base_point.x, r.base_point.y, leaf),
            EntityType::XLine(xl) => self.visit_infinite_line(xl.base_point.x, xl.base_point.y, leaf),
            EntityType::Table(tbl) => self.visit_table(tbl, leaf),
            EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::MLine(_) => self.visit_exploded_3d_or_mline(e, leaf),
            EntityType::Tolerance(tol) => self.visit_tolerance(tol, leaf),
            EntityType::Ole2Frame(ole) => self.visit_ole2frame(ole, e, leaf),
            EntityType::Unknown(_) | EntityType::Extended(_) => self.visit_custom_or_proxy(e, leaf),
            _ => self.visit_fallback_bbox(e, leaf),
        }
    }

    fn visit_linear_or_polyline(
        &mut self,
        e: &EntityType,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        match e {
            EntityType::Line(ln) => {
                let ex = crate::entity_geom::polyline::extract_line(ln, &leaf.world)?;
                self.push_entity(
                    SceneEntity {
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex,
                        etype: leaf.etype,
                        layer: leaf.layer,
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
                        bbox: ex.bbox,
                        text: None,
                        points: vec![ex.start, ex.end],
                        length: ex.length,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: ex.rotation_deg,
                        ..Default::default()
                    },
                    leaf.clips,
                );
                Some(ex.bbox)
            }
            EntityType::LwPolyline(lp) => {
                let spec = crate::entity_geom::polyline::extract_lwpolyline_plane(lp, &leaf.world)?;
                self.visit_planar_polyline(spec, leaf)
            }
            EntityType::Polyline2D(p2) => {
                let spec = crate::entity_geom::polyline::extract_polyline2d_plane(p2, &leaf.world)?;
                self.visit_planar_polyline(spec, leaf)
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
                let (pts, len, area) = tessellate_poly_world(
                    &raw,
                    closed,
                    acadrust::types::Vector3::UNIT_Z,
                    &leaf.mat,
                );
                let bbox = bbox_from_points(&pts)?;
                self.push_entity(
                    SceneEntity {
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex,
                        etype: leaf.etype,
                        layer: leaf.layer,
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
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
                    leaf.clips,
                );
                Some(bbox)
            }
            EntityType::Polyline3D(p3) => {
                let ex = crate::entity_geom::polyline::extract_polyline3d(p3, &leaf.world)?;
                self.push_entity(
                    SceneEntity {
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex,
                        etype: leaf.etype,
                        layer: leaf.layer,
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
                        bbox: ex.bbox,
                        text: None,
                        points: ex.points,
                        length: ex.length,
                        area: ex.area,
                        closed: ex.closed,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    leaf.clips,
                );
                Some(ex.bbox)
            }
            EntityType::Leader(ld) => {
                let ex = crate::entity_geom::polyline::extract_leader_polyline(ld, &leaf.world)?;
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Leader,
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex,
                        etype: leaf.etype,
                        layer: leaf.layer,
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
                        bbox: ex.bbox,
                        text: None,
                        points: ex.points,
                        length: ex.length,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    leaf.clips,
                );
                Some(ex.bbox)
            }
            _ => None,
        }
    }

    fn visit_conic(&mut self, e: &EntityType, leaf: LeafVisitCtx<'_>) -> Option<[f64; 4]> {
        let ex = crate::entity_geom::conic::extract_conic(e, &leaf.world)?;
        let geometry = conic_geometry(ex.arc, &mut self.definitions.curves)?;
        let bbox = ex.bbox;
        self.push_entity(
            SceneEntity {
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                rotation_deg: ex.rotation_deg,
                ..geometry
            },
            leaf.clips,
        );
        Some(bbox)
    }

    fn visit_solid_or_wipeout(
        &mut self,
        e: &EntityType,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let (ex, representation) = match e {
            EntityType::Solid(so) => (
                crate::entity_geom::solid_mask::extract_solid(so, &leaf.world)?,
                Representation::SolidCorners,
            ),
            EntityType::Wipeout(w) => (
                crate::entity_geom::solid_mask::extract_wipeout(w, &leaf.world)?,
                Representation::MaskBoundary,
            ),
            _ => return None,
        };
        self.push_entity(
            SceneEntity {
                representation,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox: ex.bbox,
                text: None,
                points: ex.points,
                length: ex.perimeter,
                area: ex.area,
                closed: true,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(ex.bbox)
    }

    fn visit_multileader(
        &mut self,
        ml: &acadrust::entities::MultiLeader,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let ex = crate::entity_geom::leader::extract_multileader(
            ml,
            &self.decode_ctx,
            leaf.mat.scale_est(),
            |x, y| leaf.mat.apply(x, y),
        )?;
        let bbox = ex.bbox;
        self.push_entity(
            SceneEntity {
                representation: Representation::Leader,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: if ex.text.is_empty() { None } else { Some(ex.text) },
                points: ex.points,
                multileader: Some(Box::new(ex.geom)),
                length: ex.total_length,
                area: 0.0,
                closed: false,
                height: ex.text_height,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    fn visit_planar_polyline(
        &mut self,
        spec: crate::entity_geom::polyline::PlanarPolylineSpec,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let raw = spec.raw_vertices;
        let closed = spec.closed;
        raw.first()?;
        // Do not create a closing edge in block-local units. Open paths go
        // through the same world-space noding and gap policy as loose lines.
        let mat = SceneMat2D::projected(spec.plane);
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
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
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
            leaf.clips,
        );
        Some(bbox)
    }

    fn visit_dimension(
        &mut self,
        dim_ent: &EntityType,
        d: &Dimension,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let base = d.base();
        let mat = &leaf.mat;
        let scale = crate::dimension_insert_scale(d, mat);
        let eff = crate::effective_dim(self.doc, d, scale);
        let txt = eff.shown_text;
        let meas = eff.measured_cad;
        let layers = Some(self.layer_states);
        let points = crate::dimension_bbox_points_2d_with_layers(self.doc, layers, dim_ent, d);
        let raw_pts = self.require_layout(points)?;
        let pts: Vec<[f64; 2]> = raw_pts
            .into_iter()
            .map(|(px, py)| {
                let (wx, wy) = mat.apply(px, py);
                [wx, wy]
            })
            .collect();
        let bbox = bbox_from_points(&pts)?;
        if self.source_document_id == 0 && (leaf.clips.is_empty() || self.passes_clips(leaf.clips, bbox)) {
            if let Some(sample) = crate::extract_dim_scale_sample(self.doc, d, bbox, scale) {
                self.dim_samples.push(sample);
            }
        }
        let rot_rad = effective_text_rotation_wcs_rad(mat, base.normal, base.text_rotation);
        let xform_pt = |vx: f64, vy: f64| -> Option<[f64; 2]> {
            if !vx.is_finite() || !vy.is_finite() {
                return None;
            }
            let (wx, wy) = mat.apply(vx, vy);
            (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
        };
        let xform_dir = |dx: f64, dy: f64| -> Option<[f64; 2]> {
            let wx = mat.a * dx + mat.b * dy;
            let wy = mat.c * dx + mat.d * dy;
            let len = wx.hypot(wy);
            if len.is_finite() && len > 1e-12 {
                let ux = wx / len;
                let uy = wy / len;
                Some([
                    (ux * 1_000_000.0).round() / 1_000_000.0,
                    (uy * 1_000_000.0).round() / 1_000_000.0,
                ])
            } else {
                None
            }
        };
        let dim_geom = crate::entity_geom::dimension::extract_dimension_geometry(
            self.doc,
            d,
            meas,
            Some(eff.override_raw),
            true,
            xform_pt,
            xform_dir,
        );
        self.push_entity(
            SceneEntity {
                representation: Representation::Dimension,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: if txt.is_empty() { None } else { Some(txt) },
                points: pts,
                dimension: Some(Box::new(dim_geom)),
                length: if meas.is_finite() { meas } else { 0.0 },
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            leaf.clips,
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
}

/// Read-only [`cad_kernel::expander::WalkHooks`] bridge driving `scene_ir` traversal through
/// the single workspace [`cad_kernel::expander::SceneWalker`].
struct SceneIrWalkHooks<'a, 'b> {
    root_doc: &'a CadDocument,
    root_decode_ctx: &'b Arc<crate::decode_ctx::DocDecodeCtx>,
    root_layers: &'a LayerTable,
    root_layer_states: &'a HashMap<String, crate::LayerState>,
    root_xclip: &'a XClipIndex,
    root_sort_index: &'a cad_kernel::SortOrderIndex<'a>,
    root_style_fonts: &'a HashMap<String, String>,
    root_xrefs: &'a HashMap<String, PreparedSceneXref<'a>>,
    root_anno_scale: &'b str,
    xref_by_id: &'b [Option<&'a PreparedSceneXref<'a>>],
    active_prep: &'b std::cell::Cell<usize>,
    clip_depth: &'b std::cell::Cell<usize>,
    in_viewport: bool,
    window: Option<&'a QueryWindow>,
    page_cells: Option<array_page::Selection>,
    model_bbox_index: Option<&'b model_vp_cache::ModelBBoxIndex>,
    cull_boxes: Option<&'b model_vp_cache::PaperSpaceCullBoxes>,
}

impl<'a, 'b> SceneIrWalkHooks<'a, 'b> {
    #[inline]
    fn current_xref(&self) -> Option<&'a PreparedSceneXref<'a>> {
        let id = self.active_prep.get();
        if id == 0 {
            None
        } else {
            self.xref_by_id.get(id).copied().flatten()
        }
    }

    #[inline]
    fn current_xclip(&self) -> &'a XClipIndex {
        self.current_xref()
            .map(|p| &p.xclip)
            .unwrap_or(self.root_xclip)
    }

    #[inline]
    fn current_anno_scale(&self) -> &str {
        self.current_xref()
            .map(|p| p.anno_active_scale_name.as_str())
            .unwrap_or(self.root_anno_scale)
    }
}

impl<'a> cad_kernel::expander::WalkHooks<'a> for SceneIrWalkHooks<'a, '_> {
    #[inline]
    fn is_cancelled(&mut self) -> bool {
        cad_kernel::request_ctx::request_cancelled()
    }

    #[inline]
    fn should_visit_entity(
        &mut self,
        doc: &'a CadDocument,
        entity: &'a EntityType,
        mat: &Mat4,
        _depth: usize,
        _space: &str,
    ) -> bool {
        if self.active_prep.get() != 0 {
            return true;
        }
        let (Some(idx), Some(cull)) = (self.model_bbox_index, self.cull_boxes) else {
            return true;
        };
        idx.should_visit_under(doc, entity, mat, self.root_anno_scale, cull)
    }

    #[inline]
    fn eval_annotative(
        &mut self,
        doc: &'a CadDocument,
        entity: &'a EntityType,
        _depth: usize,
        _space: &str,
    ) -> Option<cad_kernel::mat2d::KernelMat2D> {
        evaluate_entity_annotative_mat2d(doc, entity, self.current_anno_scale())
            .map(|m| m.as_kernel())
    }

    fn select_insert_cells(
        &mut self,
        doc: &'a CadDocument,
        ins: &'a Insert,
        br: &'a acadrust::tables::BlockRecord,
        parent_mat: Mat4,
        depth: usize,
    ) -> Option<Vec<cad_kernel::InsertCellSe3>> {
        if self.clip_depth.get() > 0 || self.in_viewport {
            return None;
        }
        let is_xref = self.active_prep.get() != 0;
        let effective_window = if is_xref {
            self.window.filter(|w| !w.instances && w.bounds.is_some())
        } else {
            self.window
        };
        let window = effective_window?;
        if depth > 0 && (window.instances || depth + 8 >= MAX_BLOCK_DEPTH) {
            return None;
        }
        if !is_xref {
            if let Some(ref mut page) = self.page_cells {
                return page.remove(&ins.common.handle);
            }
        }
        let bounds = window.bounds?;
        let total = cad_kernel::minsert_raw_cell_count(ins);
        if total < 64 {
            return None;
        }
        let cur = self.current_xref();
        let mut probe_defs = spatial::Definitions::default();
        let mut probe_surfaces = crate::explode::SurfaceCache::new();
        let mut probe_clips = BTreeMap::new();
        let mut probe_issues = Vec::new();
        let probe_ctx = BuildCtx {
            window: effective_window,
            native_space: leaf_visit::NO_NATIVE_SPACE,
            doc,
            placements: Default::default(),
            definitions: &mut probe_defs,
            source_document_id: cur.map(|p| p.source_document_id).unwrap_or(0),
            surfaces: &mut probe_surfaces,
            decode_ctx: cur
                .map(|p| Arc::clone(&p.xref.decode_ctx))
                .unwrap_or_else(|| Arc::clone(self.root_decode_ctx)),
            layers: cur.map(|p| &p.layers).unwrap_or(self.root_layers),
            layer_states: cur.map(|p| &p.layer_states).unwrap_or(self.root_layer_states),
            linetype_intern: HashMap::new(),
            parent_nonplot: false,
            current_entity_color: (7, None),
            current_entity_lineweight_mm: None,
            current_entity_linetype: None,
            current_entity_inherited_parent_layer: false,
            xclip: cur.map(|p| &p.xclip).unwrap_or(self.root_xclip),
            model_clips: &mut probe_clips,
            sort_index: cur.map(|p| &p.sort_index).unwrap_or(self.root_sort_index),
            style_fonts: cur.map(|p| &p.style_fonts).unwrap_or(self.root_style_fonts),
            xrefs: cur.map(|p| &p.children).unwrap_or(self.root_xrefs),
            xref_failures: None,
            xref_issues: &mut probe_issues,
            proxy_banners: ProxyBannerRegistry::default(),
            anno_active_scale_name: String::new(),
            entities: Vec::new(),
            block_instances: Vec::new(),
            ole_frames: Vec::new(),
            insert_handle_stack: Arc::default(),
            truncated: false,
            depth_truncated_count: 0,
            cycle_refs_count: 0,
            unresolved_blocks: Default::default(),
            invalid_entities_skipped: 0,
            invalid_coords_skipped: 0,
            hidden_layer_entity_count: 0,
            hidden_by_layer: BTreeMap::new(),
            missing_xrefs_count: 0,
            missing_xref_blocks: Vec::new(),
            spline_errors: Default::default(),
            projection_errors: Default::default(),
            layout_status: Ok(()),
            dim_samples: Vec::new(),
            hatch_overlay: None,
        };
        // `grid_points` refuses INSERTs with attached ATTRIBs, so it never has any to bound.
        let (points, attrib_points) = if parent_mat == Mat4::IDENTITY {
            probe_ctx.grid_points(ins, br).map(|points| (points, Vec::new()))
        } else {
            None
        }
        .or_else(|| array_bounds::points(&probe_ctx, ins, br, parent_mat))?;
        let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
        // An instance row is bounded by its cell content and that cell's ATTRIB copy together,
        // so an instance window must test their joint envelope: a window between the two parts
        // still hits the row (#1371). Entity rows bound each part on its own.
        let (points, attrib_points): (Vec<_>, Vec<_>) = if window.instances {
            (points.into_iter().chain(attrib_points).collect(), Vec::new())
        } else {
            (points, attrib_points)
        };
        let cells = cad_kernel::expander::placed_window_cells_with_attribs(
            ins,
            base_pt,
            &points,
            &attrib_points,
            bounds,
            crate::MAX_SAFE_COORD,
            parent_mat,
        )?;
        if (cells.len() as u64) < total {
            window.pruned.set(true);
            crate::cad_trace!(
                "query.array_window",
                "total" => total,
                "candidates" => cells.len(),
                "depth" => depth
            );
        }
        let _ = self.root_doc;
        Some(cells)
    }

    fn resolve_xclip(
        &mut self,
        query: &cad_kernel::expander::XClipQuery<'a, '_>,
    ) -> Option<cad_kernel::expander::WalkXClip> {
        let clip = self.current_xclip().get(query.insert)?;
        let child_world = query.next_mat;
        Some(cad_kernel::expander::WalkXClip {
            polygon: clip.placed(|x, y| child_world.apply_xy(x, y)),
            inverted: clip.inverted,
        })
    }

    fn resolve_xref(
        &mut self,
        _doc: &'a CadDocument,
        ins: &'a Insert,
        _br: &'a acadrust::tables::BlockRecord,
    ) -> Option<cad_kernel::expander::XrefSubDoc<'a>> {
        let map = self
            .current_xref()
            .map(|p| &p.children)
            .unwrap_or(self.root_xrefs);
        let prep = map.get(&ins.block_name.to_ascii_lowercase())?;
        Some(cad_kernel::expander::XrefSubDoc {
            doc: &prep.xref.doc,
            layer_states: &prep.layer_states,
            sort_index: Some(&prep.sort_index),
            insbase: prep.xref.doc.header.model_space_insertion_base,
            block_name: "*Model_Space",
            source_id: prep.prep_id,
        })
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
pub fn union_polygons_i64(polys: &[Vec<[f64; 2]>]) -> Vec<Vec<Vec<[f64; 2]>>> {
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
            let half_w = 0.5 * cad_kernel::estimate_cad_text_width(&st.text, h, 0.85).max(h * 0.5);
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
pub fn build_normalized_scene_tracked(
    doc: &CadDocument,
    host: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    policy: &crate::fidelity_ext::XrefSandboxPolicy,
    deps: &mut crate::fidelity_ext::XrefDependencies,
) -> Result<NormalizedScene, String> {
    let mut failures = crate::fidelity_ext::XrefFailures::default();
    let xrefs = if host.as_os_str().is_empty() {
        Vec::new()
    } else {
        crate::fidelity_ext::resolve_xrefs_tracked(
            doc, host, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, policy, Some(deps), Some(&mut failures),
        )
    };
    build_scene_with_diagnostics(doc, Some(host), crate::LayoutSelector::Selector(layout_arg), auto_rotate, shx_dirs, &xrefs, Some(&failures), None, false)
}

pub fn build_scene_with_references(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
) -> Result<NormalizedScene, String> {
    build_scene_with_diagnostics(doc, parent_path, crate::LayoutSelector::Selector(layout_arg), auto_rotate, shx_dirs, resolved_xrefs, None, None, false)
}

/// Stable ordering shared by SceneIR query rows and the PDF instance index.
pub fn ordered_xref_documents(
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
    selector: crate::LayoutSelector<'_>,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
    xref_failures: Option<&crate::fidelity_ext::XrefFailures>,
    window: Option<&QueryWindow>,
    include_hidden_layers: bool,
) -> Result<NormalizedScene, String> {
    crate::doc_loader::check_non_pageable_model_budget(doc)?;
    let _building = crate::memory_budget::reserve("scene", doc.entities().count().saturating_mul(1024))?;
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, parent_path);
    let canonical_layer_states = crate::build_layer_states(doc);
    let mut layers = LayerTable::from_layer_states(&canonical_layer_states);
    let xclip = build_xclip_index(doc);
    let missing_shx_fonts = crate::shx_font::find_missing_render_shx_fonts_with_dirs(
        doc, &decode_ctx.shx_registry, shx_dirs,
    );
    let style_fonts = build_style_font_map(doc);
    // Delegate layout auto-resolution to the single canonical `crate::resolve_layout_with_selector`
    // so inspect / search / crop / query / loops / stats / annotate always pick the exact same layout.
    let (raw_layout, br_h, ents, _summaries, _reason) =
        crate::resolve_layout_with_selector(doc, selector, &canonical_layer_states)
            .map_err(String::from)?;
    let doc_meta = DocDiagnosticMeta::from_doc(doc, &ents);
    let sort_index = cad_kernel::SortOrderIndex::build(doc);

    let units = resolve_space_units(doc, &raw_layout);
    let is_model = Some(br_h) == crate::model_block_handle(doc);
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

    // Sort canonical XREF paths for deterministic IDs (temporary index only).
    let documents = ordered_xref_documents(resolved_xrefs);
    let window = window.filter(|_| is_model && array_bounds::independent(doc)
        && documents.values().all(|xref| array_bounds::independent(xref)));
    let document_ids: BTreeMap<_, _> = documents
        .into_keys().enumerate().map(|(index, path)| (path, index + 1)).collect();
    let mut next_prep_id = 1usize;
    let prepared_xrefs = PreparedSceneXref::build_map(
        &canonical_layer_states,
        resolved_xrefs,
        &document_ids,
        &mut next_prep_id,
    );
    PreparedSceneXref::merge_canonical_layer_names(&prepared_xrefs, &mut layers.canonical_names);
    let mut xref_by_id: Vec<Option<&PreparedSceneXref<'_>>> = Vec::new();
    PreparedSceneXref::collect_flat(&prepared_xrefs, &mut xref_by_id);

    let mut surfaces = crate::explode::SurfaceCache::new();
    let mut definitions = spatial::Definitions::default();
    let mut model_clips = BTreeMap::new();
    let mut xref_issues = Vec::new();
    let root_anno_scale = crate::host_active_annotation_scale_name(doc);
    let mut ctx = BuildCtx {
        window,
        native_space: NativeSpace { name: &raw_layout, is_model },
        doc,
        model_clips: &mut model_clips,
        placements: Default::default(),
        definitions: &mut definitions,
        source_document_id: 0,
        surfaces: &mut surfaces,
        decode_ctx: Arc::clone(&decode_ctx),
        layers: &layers,
        layer_states: &canonical_layer_states,
        linetype_intern: HashMap::new(),
        parent_nonplot: false,
        current_entity_color: (7, None),
        current_entity_lineweight_mm: None,
        current_entity_linetype: None,
        current_entity_inherited_parent_layer: false,
        xclip: &xclip,
        sort_index: &sort_index,
        style_fonts: &style_fonts,
        xrefs: &prepared_xrefs,
        xref_failures,
        xref_issues: &mut xref_issues,
        proxy_banners: ProxyBannerRegistry::from_doc(doc),
        anno_active_scale_name: root_anno_scale.clone(),
        entities: Vec::with_capacity(ents.len()),
        block_instances: Vec::new(),
        ole_frames: Vec::new(),
        insert_handle_stack: Arc::default(),
        truncated: false,
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        unresolved_blocks: Default::default(),
        invalid_entities_skipped: 0,
            invalid_coords_skipped: 0,
        hidden_layer_entity_count: 0,
        hidden_by_layer: BTreeMap::new(),
        missing_xrefs_count: 0,
        missing_xref_blocks: Vec::new(),
        spline_errors: Default::default(),
        projection_errors: Default::default(),
        layout_status: Ok(()),
        dim_samples: Vec::new(),
        hatch_overlay: None,
    };

    let mut space_scales: HashMap<String, f64> = HashMap::new();
    let mut viewport_rows = Vec::new();

    let ordered_ents = sort_index.entity_view(br_h, ents.into());
    let mut planned_page_cells: Option<array_page::Selection> = None;
    if base_mat.is_identity() {
        if let Some((w, page)) = ctx.window.and_then(|w| Some((w, w.page?))) {
            if let Some((selection, total)) = array_page::plan(&ctx, &ordered_ents, page)? {
                planned_page_cells = Some(selection);
                w.total.set(Some(total));
                w.pruned.set(true);
            }
        }
    }

    let walk_opts = cad_kernel::expander::WalkOptions {
        max_depth: MAX_BLOCK_DEPTH,
        max_entities: crate::doc_loader::walk_entity_cap(),
        max_minsert_dim: MAX_MINSERT_DIM,
        max_minsert_cells: (MAX_MINSERT_DIM as usize) * (MAX_MINSERT_DIM as usize),
        max_block_entities: usize::MAX,
        track_paths: true,
        emit_attribs_on_skip_children: false,
        attribs_after_children: true,
        include_hidden_layers,
    };
    let active_prep = std::cell::Cell::new(0usize);
    let clip_depth = std::cell::Cell::new(0usize);
    let mut view_inputs = model_vp_cache::ViewInputGates::default();

    if is_model {
        let mut walker =
            cad_kernel::expander::SceneWalker::new(walk_opts).with_sort_index(&sort_index);
        let mut hooks = SceneIrWalkHooks {
            root_doc: doc,
            root_decode_ctx: &decode_ctx,
            root_layers: &layers,
            root_layer_states: &canonical_layer_states,
            root_xclip: &xclip,
            root_sort_index: &sort_index,
            root_style_fonts: &style_fonts,
            root_xrefs: &prepared_xrefs,
            root_anno_scale: &root_anno_scale,
            xref_by_id: &xref_by_id,
            active_prep: &active_prep,
            clip_depth: &clip_depth,
            in_viewport: false,
            window,
            page_cells: planned_page_cells,
            model_bbox_index: None,
            cull_boxes: None,
        };
        let mut sink = model_vp_cache::SceneIrWalkSink::new(
            &mut ctx,
            &xref_by_id,
            &active_prep,
            &clip_depth,
            true,
            false,
        );
        sink.view_inputs = Some(&mut view_inputs);
        let outcome = walker.walk_entities(
            doc,
            Handle::NULL,
            &ordered_ents,
            &canonical_layer_states,
            base_mat.embedded(),
            &raw_layout,
            &mut hooks,
            &mut sink,
        );
        model_vp_cache::finish_walk(&mut ctx, outcome)?;
    } else {
        // Pre-plan all renderable PaperSpace viewports to enable Layer 1 conservative ModelSpace
        // spatial pruning and Layer 2 same-signature multi-viewport snapshot sharing (B9).
        struct PlannedVp<'v> {
            vp: &'v Viewport,
            vp_frozen: HashSet<String>,
            vp_mat: Mat4,
            vp_scale: f64,
            vp_space: String,
            vp_clip_poly: Option<Vec<[f64; 2]>>,
            vp_box: [f64; 4],
            planar_2d: bool,
            sig: Option<model_vp_cache::VpExpandSignature>,
        }
        let mut planned_vps: HashMap<usize, PlannedVp<'_>> = HashMap::new();
        let mut sig_members: HashMap<model_vp_cache::VpExpandSignature, Vec<usize>> =
            HashMap::new();
        let mut any_planar_vp = false;
        for (idx, &e) in ordered_ents.iter().enumerate() {
            let EntityType::Viewport(vp) = e else { continue };
            if !is_renderable_ps_viewport(vp) {
                continue;
            }
            let vp_frozen = build_vp_frozen_set(doc, vp);
            let vp_mat = viewport_placement(vp);
            let vp_scale = if vp.view_height.abs() > 1e-9 {
                (vp.height / vp.view_height).abs()
            } else {
                1.0
            };
            let vp_space = format!("{raw_layout}:VP{}", vp.id);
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
            let planar_2d = model_vp_cache::is_planar_2d_viewport(&vp_mat);
            any_planar_vp |= planar_2d;
            let sig = if planar_2d {
                model_vp_cache::VpExpandSignature::from_viewport(
                    &vp_frozen,
                    &root_anno_scale,
                    &vp_mat,
                )
            } else {
                None
            };
            if let Some(ref s) = sig {
                sig_members.entry(s.clone()).or_default().push(idx);
            }
            planned_vps.insert(
                idx,
                PlannedVp {
                    vp,
                    vp_frozen,
                    vp_mat,
                    vp_scale,
                    vp_space,
                    vp_clip_poly,
                    vp_box,
                    planar_2d,
                    sig,
                },
            );
        }

        let model_bbox_index = (any_planar_vp && !include_hidden_layers).then(|| {
            model_vp_cache::ModelBBoxIndex::build(doc, &canonical_layer_states, &root_anno_scale)
        });
        let mut vp_snapshots: HashMap<
            model_vp_cache::VpExpandSignature,
            model_vp_cache::CachedViewportModelSnapshot,
        > = HashMap::new();
        let has_model_space = doc.block_records.get("*Model_Space").is_some();

        let mut idx = 0usize;
        while idx < ordered_ents.len() {
            crate::cache_version::check_cancelled()?;
            if matches!(ordered_ents[idx], EntityType::Viewport(_)) {
                if let Some(pvp) = planned_vps.get(&idx) {
                    let vp = pvp.vp;
                    space_scales.insert(pvp.vp_space.clone(), pvp.vp_scale);
                    if has_model_space {
                        let vp_box = pvp.vp_box;
                        let vp_scale = pvp.vp_scale;
                        let before_len = ctx.entities.len();
                        let before_blk_len = ctx.block_instances.len();
                        let before_dim_len = ctx.dim_samples.len();
                        let before_ole_len = ctx.ole_frames.len();

                        let shared_sig = pvp
                            .sig
                            .as_ref()
                            .filter(|s| sig_members.get(*s).is_some_and(|m| m.len() >= 2));

                        let mut materialized = false;
                        if let Some(sig) = shared_sig {
                            if !vp_snapshots.contains_key(sig) {
                                let members = &sig_members[sig];
                                let mut union_boxes = Vec::with_capacity(members.len());
                                let mut all_mapped = true;
                                for &m_idx in members {
                                    if let Some(mp) = planned_vps.get(&m_idx) {
                                        if let Some(mapped) = model_vp_cache::map_member_box_to_anchor(
                                            &pvp.vp_mat,
                                            &mp.vp_mat,
                                            mp.vp_box,
                                        ) {
                                            union_boxes.push(mapped);
                                        } else {
                                            all_mapped = false;
                                            break;
                                        }
                                    }
                                }
                                let group_cull = all_mapped.then(|| {
                                    model_vp_cache::PaperSpaceCullBoxes::from_boxes(union_boxes)
                                });
                                let mut walker =
                                    cad_kernel::expander::SceneWalker::new(walk_opts)
                                        .with_sort_index(&sort_index);
                                let mut hooks = SceneIrWalkHooks {
                                    root_doc: doc,
                                    root_decode_ctx: &decode_ctx,
                                    root_layers: &layers,
                                    root_layer_states: &canonical_layer_states,
                                    root_xclip: &xclip,
                                    root_sort_index: &sort_index,
                                    root_style_fonts: &style_fonts,
                                    root_xrefs: &prepared_xrefs,
                                    root_anno_scale: &root_anno_scale,
                                    xref_by_id: &xref_by_id,
                                    active_prep: &active_prep,
                                    clip_depth: &clip_depth,
                                    in_viewport: true,
                                    window: None,
                                    page_cells: None,
                                    model_bbox_index: model_bbox_index.as_ref(),
                                    cull_boxes: group_cull.as_ref(),
                                };
                                let saved_diag = model_vp_cache::WalkDiagnostics::begin(&mut ctx);
                                let mut sink = model_vp_cache::SceneIrWalkSink::new(
                                    &mut ctx,
                                    &xref_by_id,
                                    &active_prep,
                                    &clip_depth,
                                    false,
                                    false,
                                );
                                let outcome = walker.walk_block(
                                    doc,
                                    "*Model_Space",
                                    &canonical_layer_states,
                                    Some(&pvp.vp_frozen),
                                    pvp.vp_mat,
                                    "",
                                    (7, None),
                                    0,
                                    &pvp.vp_space,
                                    &mut hooks,
                                    &mut sink,
                                );
                                let walk_diagnostics =
                                    model_vp_cache::WalkDiagnostics::detach(saved_diag, &mut ctx, outcome)?;
                                let snap_entities = ctx.entities.split_off(before_len);
                                let snap_blocks = ctx.block_instances.split_off(before_blk_len);
                                let snap_dims = ctx.dim_samples.split_off(before_dim_len);
                                let snap_ole_frames = ctx.ole_frames.split_off(before_ole_len);
                                let has_spline = snap_entities.iter().any(|e| e.spline_map.is_some());
                                let has_dim_or_exploded = snap_entities.iter().any(|e| {
                                    e.dimension.is_some()
                                        || matches!(e.representation, Representation::Exploded { .. })
                                });
                                vp_snapshots.insert(
                                    sig.clone(),
                                    model_vp_cache::CachedViewportModelSnapshot {
                                        origin_scale: pvp.vp_mat.0[0],
                                        origin_tx: pvp.vp_mat.0[3],
                                        origin_ty: pvp.vp_mat.0[7],
                                        entities: snap_entities,
                                        block_instances: snap_blocks,
                                        dim_samples: snap_dims,
                                        ole_frames: snap_ole_frames,
                                        can_translate_exact: !has_spline,
                                        can_uniform_scale_exact: !has_spline && !has_dim_or_exploded,
                                        walk_diagnostics,
                                    },
                                );
                            }
                            if let Some(snap) = vp_snapshots.get(sig) {
                                materialized = model_vp_cache::try_materialize_from_snapshot(
                                    snap,
                                    &pvp.vp_mat,
                                    vp_box,
                                    &pvp.vp_space,
                                    &mut ctx,
                                );
                            }
                        }

                        if !materialized {
                            let single_cull = pvp
                                .planar_2d
                                .then(|| model_vp_cache::PaperSpaceCullBoxes::single(vp_box));
                            let mut walker = cad_kernel::expander::SceneWalker::new(walk_opts)
                                .with_sort_index(&sort_index);
                            let mut hooks = SceneIrWalkHooks {
                                root_doc: doc,
                                root_decode_ctx: &decode_ctx,
                                root_layers: &layers,
                                root_layer_states: &canonical_layer_states,
                                root_xclip: &xclip,
                                root_sort_index: &sort_index,
                                root_style_fonts: &style_fonts,
                                root_xrefs: &prepared_xrefs,
                                root_anno_scale: &root_anno_scale,
                                xref_by_id: &xref_by_id,
                                active_prep: &active_prep,
                                clip_depth: &clip_depth,
                                in_viewport: true,
                                window: None,
                                page_cells: None,
                                model_bbox_index: model_bbox_index.as_ref(),
                                cull_boxes: single_cull.as_ref(),
                            };
                            let mut sink = model_vp_cache::SceneIrWalkSink::new(
                                &mut ctx,
                                &xref_by_id,
                                &active_prep,
                                &clip_depth,
                                false,
                                false,
                            );
                            let outcome = walker.walk_block(
                                doc,
                                "*Model_Space",
                                &canonical_layer_states,
                                Some(&pvp.vp_frozen),
                                pvp.vp_mat,
                                "",
                                (7, None),
                                0,
                                &pvp.vp_space,
                                &mut hooks,
                                &mut sink,
                            );
                            model_vp_cache::finish_walk(&mut ctx, outcome)?;
                        }
                        model_vp_cache::finalize_viewport_suffix(
                            &mut ctx,
                            &mut viewport_rows,
                            model_vp_cache::ViewportFinalizeSpec {
                                model_to_paper: pvp.vp_mat.0,
                                vp,
                                vp_scale,
                                vp_box,
                                vp_clip_poly: pvp.vp_clip_poly.as_deref(),
                                before_len,
                                before_blk_len,
                                before_dim_len,
                                before_ole_len,
                            },
                        );
                    }
                    model_vp_cache::push_viewport_frame_entity(&mut ctx, vp, &raw_layout);
                }
                idx += 1;
                continue;
            }
            let start = idx;
            while idx < ordered_ents.len() && !matches!(ordered_ents[idx], EntityType::Viewport(_))
            {
                idx += 1;
            }
            let mut walker =
                cad_kernel::expander::SceneWalker::new(walk_opts).with_sort_index(&sort_index);
            let mut hooks = SceneIrWalkHooks {
                root_doc: doc,
                root_decode_ctx: &decode_ctx,
                root_layers: &layers,
                root_layer_states: &canonical_layer_states,
                root_xclip: &xclip,
                root_sort_index: &sort_index,
                root_style_fonts: &style_fonts,
                root_xrefs: &prepared_xrefs,
                root_anno_scale: &root_anno_scale,
                xref_by_id: &xref_by_id,
                active_prep: &active_prep,
                clip_depth: &clip_depth,
                in_viewport: false,
                window: None,
                page_cells: None,
                model_bbox_index: None,
                cull_boxes: None,
            };
            let mut sink = model_vp_cache::SceneIrWalkSink::new(
                &mut ctx,
                &xref_by_id,
                &active_prep,
                &clip_depth,
                true,
                true,
            );
            let outcome = walker.walk_entities(
                doc,
                Handle::NULL,
                &ordered_ents[start..idx],
                &canonical_layer_states,
                base_mat.embedded(),
                &raw_layout,
                &mut hooks,
                &mut sink,
            );
            model_vp_cache::finish_walk(&mut ctx, outcome)?;
        }
    }

    crate::cache_version::check_cancelled()?;
    ctx.layout_status.map_err(|error| error.to_string())?;
    let mut entities = ctx.entities;
    stitch_collinear_scene_text_tokens(&mut entities);
    let occluded_entities_count = apply_wipeout_occlusion(&mut entities);
    let block_instances = ctx.block_instances;
    let ole_frames = ctx.ole_frames;
    let truncated = ctx.truncated;
    let depth_truncated_count = ctx.depth_truncated_count;
    let cycle_refs_count = ctx.cycle_refs_count;
    let unresolved_blocks = ctx.unresolved_blocks;
    let invalid_entities_skipped = ctx.invalid_entities_skipped;
    let invalid_coords_skipped = ctx.invalid_coords_skipped;
    let missing_xrefs_count = ctx.missing_xrefs_count;
    let hidden_layer_entity_count = ctx.hidden_layer_entity_count;
    let hidden_by_layer = ctx.hidden_by_layer;
    let missing_xref_blocks = ctx.missing_xref_blocks;
    let spline_errors = ctx.spline_errors.into_iter().map(str::to_owned).collect();
    let (omitted_regions, unknown_underlay_extents, projection_errors) = leaf_visit::split_reasons(ctx.projection_errors);
    let dim_samples = ctx.dim_samples;
    // All retained definitions now belong to the emitted rows.
    drop(definitions);
    let global_dim_ratios: Vec<f64> = dim_samples.iter().map(|s| s.dimlfac).collect();
    let pdf_scale_provenance = read_pdf_scale_provenance_xrecord(doc);
    let calibrated_scale = crate::compute_calibrated_scale_from_ratios(&global_dim_ratios)
        .or_else(|| pdf_scale_provenance.clone());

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

    Ok(NormalizedScene {
        path: String::new(),
        doc_id: None,
        doc_reasons: Vec::new(),
        active_layout: decode_ctx.decode_text(&raw_layout, ""),
        is_model_space: is_model,
        ucs_deg,
        units,
        layers,
        missing_shx_fonts,
        entities,
        block_instances,
        ole_frames,
        doc_meta,
        model_clips,
        entity_rtree,
        block_rtree,
        text_rtree: OnceLock::new(),
        space_scales,
        viewport_rows,
        truncated,
        depth_truncated_count,
        cycle_refs_count,
        invalid_entities_skipped,
        invalid_coords_skipped,
        missing_xrefs_count,
        missing_xref_blocks,
        unresolved_blocks,
        view_inputs,
        xref_issues,
        spline_errors,
        omitted_regions,
        unknown_underlay_extents,
        projection_errors,
        occluded_entities_count,
        include_hidden_layers,
        hidden_layer_entity_count,
        hidden_by_layer,
        calibrated_scale,
        pdf_scale_provenance,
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
pub mod spline_nodes;
mod polygonize;
pub use polygonize::supported_cycle;
pub mod stitch;
use stitch::stitch_open_segments_for_space;

mod area_engine;
mod area_scale;
pub use area_scale::*;
mod hidden_layers;
mod paperspace_measure;
pub use area_engine::*;
pub use hidden_layers::*;
pub use paperspace_measure::*;

#[cfg(any(test, feature = "test-probes"))]
pub mod area_trace;
#[cfg(any(test, feature = "test-probes"))]
pub mod review_hooks;
#[cfg(any(test, feature = "test-probes"))]
use review_hooks as layer_probe;
#[cfg(test)]
mod tests;
