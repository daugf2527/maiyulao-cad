//! Bridge connecting `cad_kernel::expander::SceneWalker` (`&mut dyn WalkHooks` + `&mut dyn SceneSink`)
//! to `inspect_engine` without creating upward crate dependencies from `cad-kernel` to `cad-enablers`.

use acadrust::{CadDocument, EntityType, Handle};
use cad_kernel::expander::{
    AttribVisit, EntityVisit, InsertVisit, SceneSink, SceneWalker, ViewportWalkSpec, WalkControl,
    WalkHooks, WalkOptions, WalkOutcome, WalkXClip, XClipQuery,
};
use cad_kernel::transform::Mat4;

use super::context::{DocViewContext, EntityRow, ExtractionAccum, ProxyBanners, Rotation2D};
use super::entity_extract::{
    extract_attrib_entity, extract_block_const_attdef, extract_block_proxy_or_tarch,
    extract_mtext_entity, extract_multileader_text, extract_text_entity, extract_tolerance_text,
    extract_top_proxy_or_tarch, record_positioned_warning, record_raster_image_warning,
    EntityPlacement, EntityStyleMeta, TextExtractTarget,
};
use super::table_extract::{extract_table_entity, TableOutputSink, TablePlacement};
use crate::dimensions_scale::{build_dim_item_rs, push_geom_anchors_for_entity, DimItem, NativeTableItem};
use crate::geometry_core::{annotated_entity_bbox, dxftype_name, TextItem};
use crate::scene_ir::{ActiveClip, SceneMat2D};

/// Distinguishes top-level active layout extraction from PaperSpace summary discovery.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InspectWalkRootKind {
    ActiveLayout,
    PaperSummary,
}

/// Read-only policy bridge implementing [`cad_kernel::expander::WalkHooks`] for `inspect_engine`.
///
/// Supplies:
/// - Cooperative cancellation (`cad_kernel::request_ctx::request_cancelled`)
/// - Full 2D affine Annotative evaluation across top-level, nested blocks, PaperSpace & Viewports
/// - Per-cell polygonal `XCLIP` resolution
/// - AutoCAD `V6-06` PaperSpace `VIEWPORT` ModelSpace projection specs
pub(crate) struct InspectWalkHooks<'ctx, 'doc> {
    ctx: &'ctx DocViewContext<'doc>,
    root_kind: InspectWalkRootKind,
    raw_layout: &'ctx str,
}

impl<'ctx, 'doc> InspectWalkHooks<'ctx, 'doc> {
    pub(crate) fn new(
        ctx: &'ctx DocViewContext<'doc>,
        root_kind: InspectWalkRootKind,
        raw_layout: &'ctx str,
    ) -> Self {
        Self {
            ctx,
            root_kind,
            raw_layout,
        }
    }
}

impl<'doc> WalkHooks<'doc> for InspectWalkHooks<'_, 'doc> {
    #[inline]
    fn is_cancelled(&mut self) -> bool {
        cad_kernel::request_ctx::request_cancelled()
    }

    #[inline]
    fn eval_annotative(
        &mut self,
        _doc: &'doc CadDocument,
        entity: &'doc EntityType,
        _depth: usize,
        _space: &str,
    ) -> Option<cad_kernel::mat2d::KernelMat2D> {
        super::eval_inspect_annotative_mat2d(self.ctx, entity)
    }

    fn resolve_xclip(&mut self, query: &XClipQuery<'doc, '_>) -> Option<WalkXClip> {
        let clip = self.ctx.xclip_index.get(query.insert)?;
        let is_root_identity = query.depth == 0
            && query.parent_mat == Mat4::IDENTITY
            && query.anno_mat.is_identity();
        if is_root_identity {
            Some(super::place_root_xclip(clip, query.cell))
        } else {
            let next_mat = SceneMat2D::projected(query.next_mat);
            Some(super::place_nested_xclip(clip, next_mat))
        }
    }

    fn resolve_viewport(
        &mut self,
        _doc: &'doc CadDocument,
        vp: &'doc acadrust::entities::Viewport,
        _space: &str,
    ) -> Option<ViewportWalkSpec> {
        if self.root_kind != InspectWalkRootKind::ActiveLayout
            || self.raw_layout.eq_ignore_ascii_case("Model")
            || !crate::render::is_renderable_ps_viewport(vp)
        {
            return None;
        }
        let vp_layer_states = self.ctx.viewport_layer_states(vp);
        let vp_mat = crate::scene_ir::viewport_model_to_paper_mat(vp).embedded();
        let rect_poly = vec![
            [vp.center.x - 0.5 * vp.width, vp.center.y - 0.5 * vp.height],
            [vp.center.x + 0.5 * vp.width, vp.center.y - 0.5 * vp.height],
            [vp.center.x + 0.5 * vp.width, vp.center.y + 0.5 * vp.height],
            [vp.center.x - 0.5 * vp.width, vp.center.y + 0.5 * vp.height],
        ];
        let mut clips = vec![WalkXClip {
            polygon: rect_poly,
            inverted: false,
        }];
        if let Some(poly) = crate::scene_ir::extract_vp_clip_polygon_paper(self.ctx.doc, vp) {
            if poly.len() >= 3 {
                clips.push(WalkXClip {
                    polygon: poly,
                    inverted: false,
                });
            }
        }
        Some(ViewportWalkSpec {
            vp_id: vp.id,
            space_tag: format!("{}:VP{}", self.raw_layout, vp.id),
            model_block_name: "*Model_Space".to_string(),
            vp_mat,
            layer_states: Some(vp_layer_states),
            vp_frozen: None,
            clips,
        })
    }
}

/// Active-layout + nested-block + PaperSpace-viewport sink driven by [`SceneWalker`].
struct ActiveLayoutInspectSink<'ctx, 'doc> {
    ctx: &'ctx DocViewContext<'doc>,
    retain_rows: bool,
    accum: &'ctx mut ExtractionAccum,
    clips: Vec<ActiveClip>,
    layout_status: Result<(), crate::CadError>,
    viewport_space_stack: Vec<String>,
}

impl<'ctx, 'doc> ActiveLayoutInspectSink<'ctx, 'doc> {
    #[inline]
    fn in_viewport(&self) -> bool {
        !self.viewport_space_stack.is_empty()
    }

    fn record_top_level_stats(
        &mut self,
        e: &EntityType,
        ly: &str,
        aci: u16,
        h_hex_str: &str,
        anno_mat: SceneMat2D,
    ) -> Result<(), crate::CadError> {
        self.accum.visible_entities += 1;
        let dt = dxftype_name(e);
        *self.accum.entity_types.entry(dt.to_string()).or_insert(0) += 1;
        *self.accum.layers_counts.entry(ly.to_string()).or_insert(0) += 1;
        *self.accum.aci_counts.entry(aci).or_insert(0) += 1;
        let layer = cad_kernel::layer_table::get_ascii_ci(&self.ctx.layer_states, ly);
        let linetype = crate::scene_ir::effective_linetype(self.ctx.doc, e.common(), layer);
        *self
            .accum
            .linetype_counts
            .entry(linetype.to_string())
            .or_insert(0) += 1;

        if let Some(eb) = annotated_entity_bbox(
            self.ctx.doc,
            e,
            &self.ctx.blk_bboxes,
            &self.ctx.xclip_index,
            &anno_mat,
            self.ctx.rotation.cos_a,
            self.ctx.rotation.sin_a,
            self.ctx.rotation.do_rot,
        )? {
            self.accum.boxes.push(eb);
            self.accum
                .box_is_text
                .push(crate::geometry_core::is_text_like_entity(e));
            self.accum.entity_rows_total += 1;
            if self.retain_rows {
                self.accum.entity_rows.push(EntityRow::from_bbox(
                    h_hex_str.to_string(),
                    dt.to_string(),
                    ly.to_string(),
                    aci,
                    eb,
                ));
            }
        } else if let EntityType::Spline(sp) = e {
            if let Err(err_code) = crate::curves::trace_spline(sp, |p| p) {
                *self.accum.spline_error_counts.entry(err_code).or_insert(0) += 1;
            }
        }
        // HATCH spline boundary edges that fail to evaluate are dropped from the boundary;
        // count them with the same SPLINE error codes so the loss stays observable.
        if let EntityType::Hatch(h) = e {
            for path in &h.paths {
                for edge in &path.edges {
                    if let acadrust::entities::BoundaryEdge::Spline(se) = edge {
                        if let Err(err_code) = crate::curves::eval_hatch_spline_edge_2d_checked(se) {
                            *self.accum.spline_error_counts.entry(err_code).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_dimension(
        &mut self,
        d: &acadrust::entities::Dimension,
        mat: SceneMat2D,
        layer: String,
        aci: u16,
        handle: Option<String>,
        check_clip: bool,
    ) {
        if check_clip {
            let Some((mw_x, mw_y)) = crate::dimension_text_middle_wcs(d) else {
                return;
            };
            let (wx, wy) = mat.apply(mw_x, mw_y);
            if !self.clips.iter().all(|c| c.passes(wx, wy)) {
                return;
            }
        }
        if let Some(item) = build_dim_item_rs(
            self.ctx.doc,
            d,
            mat,
            self.ctx.rotation.do_rot,
            self.ctx.rotation.cos_a,
            self.ctx.rotation.sin_a,
            layer,
            aci,
            handle,
        ) {
            self.accum.dims.push(item);
        }
    }

    /// Frames the members of a top-level INSERT on an OFF (unfrozen) layer. The kernel walker
    /// still expands it (only FROZEN blocks the container) and the renderer draws its members on
    /// visible layers, so the frame must hold them. Layer-"0" members inherit OFF and stay out,
    /// which the cached block box (built for a visible parent) cannot tell apart, so the box is
    /// the union of the visible members of every cell, cut to the INSERT's XCLIP box. The INSERT
    /// itself still does not count as a visible entity.
    fn record_off_insert_members(&mut self, visit: &InsertVisit<'doc, '_>) {
        let doc = self.ctx.doc;
        let Rotation2D { do_rot, cos_a, sin_a, .. } = self.ctx.rotation;
        let decode = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
        let leaf = crate::geometry_core::BlockLeafBounds { decode: &decode, shown: None };
        let mut members = Vec::new();
        crate::geometry_core::expand_insert_boxes_rec(
            doc,
            &leaf,
            visit.insert,
            &self.ctx.layer_states,
            "",
            visit.anno_mat,
            cos_a,
            sin_a,
            do_rot,
            0,
            &mut Vec::new(),
            &mut members,
        );
        let Some(mut frame) = members.into_iter().reduce(|a, b| {
            (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
        }) else {
            return;
        };
        if let Some((x0, y0, x1, y1)) = crate::geometry_core::insert_xclip_box_wcs(
            doc,
            Some(&self.ctx.xclip_index),
            visit.insert,
        ) {
            let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| {
                let (wx, wy) = visit.anno_mat.apply(x, y);
                if do_rot {
                    crate::rot_xy(wx, wy, cos_a, sin_a)
                } else {
                    (wx, wy)
                }
            });
            let clip = corners.iter().fold(
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
                |b, &(x, y)| (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y)),
            );
            frame = (
                frame.0.max(clip.0),
                frame.1.max(clip.1),
                frame.2.min(clip.2),
                frame.3.min(clip.3),
            );
            if frame.0 > frame.2 || frame.1 > frame.3 {
                return;
            }
        }
        self.accum.boxes.push(frame);
        self.accum.box_is_text.push(false);
    }
}

impl<'doc> SceneSink<'doc> for ActiveLayoutInspectSink<'_, 'doc> {
    fn on_viewport_enter(&mut self, _vp: &'doc acadrust::entities::Viewport, space_tag: &str) {
        self.viewport_space_stack.push(space_tag.to_string());
    }

    fn on_viewport_leave(&mut self, _vp: &'doc acadrust::entities::Viewport) {
        self.viewport_space_stack.pop();
    }

    fn on_push_xclip(&mut self, clip: WalkXClip) {
        self.clips.push(ActiveClip::new(clip.polygon, clip.inverted));
    }

    fn on_pop_xclip(&mut self) {
        self.clips.pop();
    }

    fn on_minsert_truncated(&mut self, _insert: &'doc acadrust::entities::Insert, _depth: usize) {
        self.accum.minsert_cells_truncated += 1;
    }

    fn on_insert_enter(&mut self, visit: &InsertVisit<'doc, '_>) -> WalkControl {
        if visit.depth == 0 && !self.in_viewport() && visit.layer_hidden {
            self.record_off_insert_members(visit);
        } else if visit.depth == 0 && !self.in_viewport() {
            let h_hex_str = format!("{:X}", visit.entity.common().handle.value());
            self.layout_status = self.record_top_level_stats(
                visit.entity,
                visit.effective_layer,
                visit.color.0,
                &h_hex_str,
                visit.anno_mat,
            );
            if self.layout_status.is_err() {
                return WalkControl::Stop;
            }
        }
        WalkControl::Continue
    }

    fn on_insert_attrib(&mut self, visit: &AttribVisit<'doc, '_>) {
        let ins_handle = Some(format!("{:X}", visit.insert_entity.common().handle.value()));
        let meta = EntityStyleMeta {
            layer: visit.effective_layer.to_string(),
            aci: visit.color.0,
            rgb: visit.color.1,
            handle: ins_handle,
        };
        let placement = EntityPlacement {
            mat: visit.mat2d,
            rotation: self.ctx.rotation,
            clips: &self.clips,
            depth: visit.depth,
        };
        let mut target = TextExtractTarget {
            texts: &mut self.accum.texts,
            proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
        };
        extract_attrib_entity(self.ctx, visit.attrib, meta, &placement, &mut target);
    }

    fn on_entity(&mut self, visit: &EntityVisit<'doc, '_>) -> WalkControl {
        let e = visit.entity;
        let is_top_level = visit.depth == 0 && !self.in_viewport();
        let mat = visit.mat2d;
        let ly = visit.effective_layer.to_string();
        let (aci, rgb) = visit.color;
        let h_hex_str = format!("{:X}", e.common().handle.value());

        if is_top_level {
            self.layout_status = self.record_top_level_stats(e, &ly, aci, &h_hex_str, visit.anno_mat);
        } else if let EntityType::Dimension(d) = e {
            // The block cache is only an estimate. Validate the displayed
            // dimension even when it lives below an INSERT.
            // Measured in the document the walker found it in, with the view's layer states
            // when that is the view's own document (they are keyed by its layer names).
            let layers = std::ptr::eq(visit.doc, self.ctx.doc).then_some(&self.ctx.layer_states);
            self.layout_status =
                crate::dimension_bbox_points_2d_with_layers(visit.doc, layers, e, d).map(|_| ());
        }
        if self.layout_status.is_err() {
            return WalkControl::Stop;
        }

        let meta = EntityStyleMeta {
            layer: ly.clone(),
            aci,
            rgb,
            handle: Some(h_hex_str.clone()),
        };
        let placement = EntityPlacement {
            mat,
            rotation: self.ctx.rotation,
            clips: &self.clips,
            depth: visit.depth,
        };

        match e {
            EntityType::Text(t) => {
                let mut target = TextExtractTarget {
                    texts: &mut self.accum.texts,
                    proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                };
                extract_text_entity(self.ctx, t, meta, &placement, &mut target);
            }
            EntityType::MText(m) => {
                let mut target = TextExtractTarget {
                    texts: &mut self.accum.texts,
                    proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                };
                if let Err(error) = extract_mtext_entity(self.ctx, m, meta, &placement, &mut target) {
                    self.layout_status = Err(error);
                    return WalkControl::Stop;
                }
            }
            EntityType::AttributeEntity(att) if !is_top_level => {
                let mut target = TextExtractTarget {
                    texts: &mut self.accum.texts,
                    proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                };
                extract_attrib_entity(self.ctx, att, meta, &placement, &mut target);
            }
            // Uninstantiated top-level ATTDEF templates are NOT physical drawing text
            // (still queryable via `query --type ATTDEF`).
            EntityType::AttributeDefinition(attdef) if !is_top_level => {
                let mut target = TextExtractTarget {
                    texts: &mut self.accum.texts,
                    proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                };
                extract_block_const_attdef(self.ctx, attdef, meta, &placement, &mut target);
            }
            EntityType::MultiLeader(ml) => {
                let mut target = TextExtractTarget {
                    texts: &mut self.accum.texts,
                    proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                };
                extract_multileader_text(self.ctx, ml, meta, &placement, &mut target);
            }
            EntityType::Tolerance(tol) => {
                let mut target = TextExtractTarget {
                    texts: &mut self.accum.texts,
                    proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                };
                extract_tolerance_text(self.ctx, tol, meta, &placement, &mut target);
            }
            EntityType::Table(tb) => {
                let space_tag = self.viewport_space_stack.last().map(String::as_str);
                let tbl_place = TablePlacement {
                    layer: &ly,
                    aci,
                    rgb,
                    mat,
                    rotation: self.ctx.rotation,
                    space_tag,
                };
                let mut tsink = TableOutputSink {
                    out_texts: &mut self.accum.texts,
                    out_tables: &mut self.accum.native_tables,
                    non_finite_table_count: &mut self.accum.table_non_finite_bbox_count,
                };
                extract_table_entity(self.ctx, e, tb, &tbl_place, &mut tsink);
            }
            EntityType::Dimension(d) => {
                self.emit_dimension(d, mat, ly, aci, Some(h_hex_str), !is_top_level);
            }
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_)
                if !self.in_viewport() =>
            {
                push_geom_anchors_for_entity(
                    e,
                    &h_hex_str,
                    &ly,
                    mat,
                    self.ctx.rotation.do_rot,
                    self.ctx.rotation.cos_a,
                    self.ctx.rotation.sin_a,
                    &mut self.accum.geom_anchors,
                );
            }
            EntityType::Viewport(_) => {}
            EntityType::RasterImage(img) if is_top_level => {
                record_raster_image_warning(self.ctx, img, dxftype_name(e), &ly, self.accum);
            }
            EntityType::Ole2Frame(_) | EntityType::Underlay(_) | EntityType::Wipeout(_)
                if is_top_level =>
            {
                record_positioned_warning(self.ctx, e, dxftype_name(e), &ly, self.accum);
            }
            EntityType::Solid3D(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::Region(_)
                if is_top_level =>
            {
                let dt = dxftype_name(e);
                *self.accum.has_3d.entry(dt.to_string()).or_insert(0) += 1;
                if cad_scene_ir::explode::expand_shared(e).items.is_empty() {
                    self.accum.unexploded_acis_count += 1;
                }
            }
            EntityType::Face3D(_)
            | EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_)
                if is_top_level =>
            {
                let dt = dxftype_name(e);
                *self.accum.has_3d.entry(dt.to_string()).or_insert(0) += 1;
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                if is_top_level {
                    extract_top_proxy_or_tarch(
                        self.ctx,
                        e,
                        &meta,
                        &placement,
                        &h_hex_str,
                        self.accum,
                    );
                } else {
                    let mut target = TextExtractTarget {
                        texts: &mut self.accum.texts,
                        proxy_banners_filtered: &mut self.accum.proxy_banners_filtered,
                    };
                    extract_block_proxy_or_tarch(self.ctx, e, &meta, &placement, &mut target);
                }
            }
            _ => {}
        }

        WalkControl::Continue
    }
}

/// Output accumulator collected by [`walk_paper_summary`] for one PaperSpace layout.
pub(crate) struct PaperSummaryAccum {
    pub banners_filtered: ProxyBanners,
    pub texts: Vec<TextItem>,
    pub dims: Vec<DimItem>,
    pub native_tables: Vec<NativeTableItem>,
    pub boxes: Vec<(f64, f64, f64, f64)>,
}

impl PaperSummaryAccum {
    pub(crate) fn new() -> Self {
        Self {
            banners_filtered: ProxyBanners::default(),
            texts: Vec::new(),
            dims: Vec::new(),
            native_tables: Vec::new(),
            boxes: Vec::new(),
        }
    }
}

/// PaperSpace summary discovery sink driven by [`SceneWalker`], now with full 2D affine
/// Annotative evaluation on both top-level PaperSpace entities and nested blocks.
struct PaperSummaryInspectSink<'ctx, 'doc> {
    ctx: &'ctx DocViewContext<'doc>,
    space_name: &'ctx str,
    ps: &'ctx mut PaperSummaryAccum,
    minsert_cells_truncated: &'ctx mut usize,
    table_non_finite_bbox_count: &'ctx mut usize,
    clips: Vec<ActiveClip>,
    layout_status: Result<(), crate::CadError>,
}

impl<'ctx, 'doc> PaperSummaryInspectSink<'ctx, 'doc> {
    fn record_top_box(&mut self, e: &EntityType, anno_mat: SceneMat2D) -> Result<(), crate::CadError> {
        if let Some(eb) = annotated_entity_bbox(
            self.ctx.doc,
            e,
            &self.ctx.blk_bboxes,
            &self.ctx.xclip_index,
            &anno_mat,
            1.0,
            0.0,
            false,
        )? {
            self.ps.boxes.push(eb);
        }
        Ok(())
    }
}

impl<'doc> SceneSink<'doc> for PaperSummaryInspectSink<'_, 'doc> {
    fn on_push_xclip(&mut self, clip: WalkXClip) {
        self.clips.push(ActiveClip::new(clip.polygon, clip.inverted));
    }

    fn on_pop_xclip(&mut self) {
        self.clips.pop();
    }

    fn on_minsert_truncated(&mut self, _insert: &'doc acadrust::entities::Insert, _depth: usize) {
        *self.minsert_cells_truncated += 1;
    }

    fn on_insert_enter(&mut self, visit: &InsertVisit<'doc, '_>) -> WalkControl {
        if visit.depth == 0 {
            self.layout_status = self.record_top_box(visit.entity, visit.anno_mat);
            if self.layout_status.is_err() {
                return WalkControl::Stop;
            }
        }
        WalkControl::Continue
    }

    fn on_insert_attrib(&mut self, visit: &AttribVisit<'doc, '_>) {
        let ins_handle = Some(format!("{:X}", visit.insert_entity.common().handle.value()));
        let meta = EntityStyleMeta {
            layer: visit.effective_layer.to_string(),
            aci: visit.color.0,
            rgb: visit.color.1,
            handle: ins_handle,
        };
        let placement = EntityPlacement {
            mat: visit.mat2d,
            rotation: Rotation2D::identity(),
            clips: &self.clips,
            depth: visit.depth,
        };
        let mut target = TextExtractTarget {
            texts: &mut self.ps.texts,
            proxy_banners_filtered: &mut self.ps.banners_filtered,
        };
        extract_attrib_entity(self.ctx, visit.attrib, meta, &placement, &mut target);
    }

    fn on_entity(&mut self, visit: &EntityVisit<'doc, '_>) -> WalkControl {
        let e = visit.entity;
        let is_top = visit.depth == 0;
        let mat = visit.mat2d;
        let ly = visit.effective_layer.to_string();
        let (aci, rgb) = visit.color;
        let h_hex = Some(format!("{:X}", e.common().handle.value()));

        if is_top {
            self.layout_status = self.record_top_box(e, visit.anno_mat);
        } else if let EntityType::Dimension(d) = e {
            // The block cache is only an estimate. Validate the displayed
            // dimension even when it lives below an INSERT.
            // Measured in the document the walker found it in, with the view's layer states
            // when that is the view's own document (they are keyed by its layer names).
            let layers = std::ptr::eq(visit.doc, self.ctx.doc).then_some(&self.ctx.layer_states);
            self.layout_status =
                crate::dimension_bbox_points_2d_with_layers(visit.doc, layers, e, d).map(|_| ());
        }
        if self.layout_status.is_err() {
            return WalkControl::Stop;
        }

        let meta = EntityStyleMeta {
            layer: ly.clone(),
            aci,
            rgb,
            handle: h_hex.clone(),
        };
        let placement = EntityPlacement {
            mat,
            rotation: Rotation2D::identity(),
            clips: &self.clips,
            depth: visit.depth,
        };

        match e {
            EntityType::Text(t) => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                extract_text_entity(self.ctx, t, meta, &placement, &mut target);
            }
            EntityType::MText(m) => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                if let Err(error) = extract_mtext_entity(self.ctx, m, meta, &placement, &mut target) {
                    self.layout_status = Err(error);
                    return WalkControl::Stop;
                }
            }
            EntityType::Table(tb) => {
                let tbl_place = TablePlacement {
                    layer: &ly,
                    aci,
                    rgb,
                    mat,
                    rotation: Rotation2D::identity(),
                    space_tag: Some(self.space_name),
                };
                let mut tsink = TableOutputSink {
                    out_texts: &mut self.ps.texts,
                    out_tables: &mut self.ps.native_tables,
                    non_finite_table_count: self.table_non_finite_bbox_count,
                };
                extract_table_entity(self.ctx, e, tb, &tbl_place, &mut tsink);
            }
            EntityType::AttributeEntity(att) if !is_top => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                extract_attrib_entity(self.ctx, att, meta, &placement, &mut target);
            }
            EntityType::AttributeDefinition(attdef) if !is_top => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                extract_block_const_attdef(self.ctx, attdef, meta, &placement, &mut target);
            }
            EntityType::MultiLeader(ml) if !is_top => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                extract_multileader_text(self.ctx, ml, meta, &placement, &mut target);
            }
            EntityType::Tolerance(tol) if !is_top => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                extract_tolerance_text(self.ctx, tol, meta, &placement, &mut target);
            }
            EntityType::Dimension(d) if !is_top => {
                if let Some((mw_x, mw_y)) = crate::dimension_text_middle_wcs(d) {
                    let (wx, wy) = mat.apply(mw_x, mw_y);
                    if placement.in_clip(wx, wy) {
                        if let Some(item) = build_dim_item_rs(
                            self.ctx.doc,
                            d,
                            mat,
                            false,
                            1.0,
                            0.0,
                            ly,
                            aci,
                            h_hex,
                        ) {
                            self.ps.dims.push(item);
                        }
                    }
                }
            }
            EntityType::Unknown(_) | EntityType::Extended(_) if !is_top => {
                let mut target = TextExtractTarget {
                    texts: &mut self.ps.texts,
                    proxy_banners_filtered: &mut self.ps.banners_filtered,
                };
                extract_block_proxy_or_tarch(self.ctx, e, &meta, &placement, &mut target);
            }
            _ => {}
        }

        WalkControl::Continue
    }
}

/// Drive the active layout pass (top-level + nested blocks + PaperSpace viewports) through
/// the single workspace [`SceneWalker`].
pub(crate) fn walk_active_layout<'doc>(
    ctx: &DocViewContext<'doc>,
    raw_layout: &str,
    block_handle: Handle,
    ents: &[&'doc EntityType],
    retain_rows: bool,
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
) -> Result<WalkOutcome, String> {
    let mut walker = SceneWalker::new(WalkOptions {
        track_paths: false,
        ..WalkOptions::default()
    })
    .with_sort_index(&ctx.sort_index)
    .with_block_visit_budget(*blk_visit_budget);

    let mut hooks = InspectWalkHooks::new(ctx, InspectWalkRootKind::ActiveLayout, raw_layout);
    let mut sink = ActiveLayoutInspectSink {
        ctx,
        retain_rows,
        accum,
        clips: Vec::new(),
        layout_status: Ok(()),
        viewport_space_stack: Vec::new(),
    };
    let outcome = walker.walk_entities(
        ctx.doc,
        block_handle,
        ents,
        &ctx.layer_states,
        Mat4::IDENTITY,
        raw_layout,
        &mut hooks,
        &mut sink,
    );
    *blk_visit_budget = walker.remaining_block_visit_budget();
    sink.layout_status.map_err(|error| error.to_string())?;
    if outcome.cancelled {
        crate::cache_version::check_cancelled()?;
    }
    Ok(outcome)
}

/// Drive a PaperSpace summary pass through the single workspace [`SceneWalker`].
pub(crate) fn walk_paper_summary<'doc>(
    ctx: &DocViewContext<'doc>,
    space_name: &str,
    block_handle: Handle,
    ps_ents: &[&'doc EntityType],
    blk_visit_budget: &mut usize,
    accum: &mut ExtractionAccum,
) -> Result<PaperSummaryAccum, String> {
    let mut ps = PaperSummaryAccum::new();
    let mut walker = SceneWalker::new(WalkOptions {
        track_paths: false,
        ..WalkOptions::default()
    })
    .with_sort_index(&ctx.sort_index)
    .with_block_visit_budget(*blk_visit_budget);

    let mut hooks = InspectWalkHooks::new(ctx, InspectWalkRootKind::PaperSummary, space_name);
    let mut sink = PaperSummaryInspectSink {
        ctx,
        space_name,
        ps: &mut ps,
        minsert_cells_truncated: &mut accum.minsert_cells_truncated,
        table_non_finite_bbox_count: &mut accum.table_non_finite_bbox_count,
        clips: Vec::new(),
        layout_status: Ok(()),
    };
    let outcome = walker.walk_entities(
        ctx.doc,
        block_handle,
        ps_ents,
        &ctx.layer_states,
        Mat4::IDENTITY,
        space_name,
        &mut hooks,
        &mut sink,
    );
    *blk_visit_budget = walker.remaining_block_visit_budget();
    sink.layout_status.map_err(|error| error.to_string())?;
    if outcome.cancelled {
        crate::cache_version::check_cancelled()?;
    }
    Ok(ps)
}
