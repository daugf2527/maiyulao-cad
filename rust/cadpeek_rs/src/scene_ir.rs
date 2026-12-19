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

use crate::transform::Mat4;
pub mod spatial;
mod xclip;
mod layer_table;
mod mat2d;
mod leaf_visit;
mod units_fonts;
mod types;
mod cache;
mod viewport_anno;
mod wipeout;
mod query_engine;
mod planar_cycles;
mod overlay_ops;
mod arc_metric;
mod contour_identity;
pub(crate) mod shallow;
use arc_metric::ArcMetric;
use leaf_visit::LeafVisitCtx;
pub use xclip::*;
pub use layer_table::*;
pub use mat2d::*;
pub use units_fonts::*;
pub use types::*;
pub use cache::*;
pub use viewport_anno::*;
pub use wipeout::*;
pub use query_engine::*;
pub(crate) use planar_cycles::*;
pub(crate) use overlay_ops::*;
mod array_page;
mod array_bounds;
pub use array_page::{instance_mode, QueryPage};
use spatial::Representation;
pub mod source;

// ===========================================================================
// Scene Normalization Engine
// ===========================================================================

use crate::geometry_core::dxftype_name;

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
        let leaf = LeafVisitCtx {
            world: eff_mat,
            mat: SceneMat2D::projected(eff_mat),
            layer: eff_layer,
            space,
            block_path,
            clips,
            handle,
            handle_hex,
            etype,
        };
        let bounds = self.visit_leaf_entity(e, leaf, &mut placed_parts);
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
        if leaf.clips.is_empty() || self.passes_clips(leaf.clips, bbox) {
            if let Some(sample) = crate::extract_dim_scale_sample(self.doc, d, bbox, mat.scale_est()) {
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
                        let att_leaf = LeafVisitCtx {
                            world: parent,
                            mat: parent_mat,
                            layer: a_layer,
                            space,
                            block_path: &next_path,
                            clips,
                            handle: ah,
                            handle_hex: format!("{:X}", ah),
                            etype: "ATTRIB".to_string(),
                        };
                        if let Some(abb) = self.visit_attrib(att, att_leaf) {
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
    let mut failures = crate::fidelity_ext::XrefFailures::default();
    let xrefs = if host.as_os_str().is_empty() {
        Vec::new()
    } else {
        crate::fidelity_ext::resolve_xrefs_tracked(
            doc, host, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, policy, Some(deps), Some(&mut failures),
        )
    };
    build_scene_with_diagnostics(doc, Some(host), layout_arg, auto_rotate, shx_dirs, &xrefs, Some(&failures), None)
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
                            let pt_in_vp = |p: [f64; 2]| {
                                p[0] >= vp_box[0]
                                    && p[0] <= vp_box[2]
                                    && p[1] >= vp_box[1]
                                    && p[1] <= vp_box[3]
                                    && vp_clip.as_ref().is_none_or(|clip| clip.passes(p[0], p[1]))
                            };
                            if ent.representation == Representation::TextAnchor {
                                // Text rows carry anchor points, not a drawable path — one per
                                // line for multiline annotations. They must never fall through
                                // to the open-polyline clipping below, which would splice the
                                // anchors into segments and rewrite the bbox. The row survives
                                // when any line anchor is inside the viewport.
                                let any_ok = ent.points.iter().copied().any(pt_in_vp);
                                if any_ok { rescale_vp_entity(ent); }
                                return any_ok;
                            }
                            if ent.points.len() == 1 {
                                let pt_ok = pt_in_vp(ent.points[0]);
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

mod area_engine;
mod paperspace_measure;
pub use area_engine::*;
pub use paperspace_measure::*;

#[cfg(test)]
mod area_trace;
#[cfg(test)]
mod layer_probe;
#[cfg(test)]
mod tests;
