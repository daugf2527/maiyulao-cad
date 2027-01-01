use acadrust::objects::ObjectType;
use acadrust::EntityType;

use super::context::{DocViewContext, ExtractionAccum, ProxyBanners, Rotation2D};
use super::norm_coord;
use crate::dimensions_scale::{
    estimate_cad_text_width, text_entity_visual_center_ocs,
};
use crate::geometry_core::{
    attrib_anchor_xy, attrib_visual_corners_2d_with_font, entity_bbox_rotated_indexed,
    checked_mtext_value_corners_2d, proxy_text_etype, text_visual_corners_2d_with_font,
    visual_corners_aabb_xf, TextItem, TextSource,
};
use crate::scene_ir::SceneMat2D;
use crate::text_decode::text_anchor_ocs;
use cad_kernel::mat2d::effective_text_height_wcs;

pub(crate) struct EntityStyleMeta {
    pub layer: String,
    pub aci: u16,
    pub rgb: Option<[u8; 3]>,
    pub handle: Option<String>,
}

/// Unified placement context (world 2D affine + UCS/view rotation + active XCLIP/VPCLIP stack).
pub(crate) struct EntityPlacement<'a> {
    pub mat: SceneMat2D,
    pub rotation: Rotation2D,
    pub clips: &'a [crate::scene_ir::ActiveClip],
    pub depth: usize,
}

impl EntityPlacement<'_> {
    #[inline]
    pub(crate) fn in_clip(&self, wx: f64, wy: f64) -> bool {
        self.clips.iter().all(|clip| clip.passes(wx, wy))
    }

    #[inline]
    pub(crate) fn mat_opt(&self) -> Option<SceneMat2D> {
        (!self.mat.is_identity()).then_some(self.mat)
    }
}

/// Shared mutable output buffers for text extraction across top-level, block, viewport, and paper passes.
pub(crate) struct TextExtractTarget<'a> {
    pub texts: &'a mut Vec<TextItem>,
    pub proxy_banners_filtered: &'a mut ProxyBanners,
}

pub(crate) fn extract_text_entity(
    ctx: &DocViewContext<'_>,
    t: &acadrust::entities::Text,
    meta: EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    target: &mut TextExtractTarget<'_>,
) {
    let sfont = ctx.primary_decode_font(&t.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(
            ctx.doc,
            t.common.xdictionary_handle,
            sfont,
            crate::decode_ctx::HostTextSyntax::SingleLine,
        )
        .unwrap_or_else(|| ctx.decode_ctx.decode_text(&t.value, sfont));
    let Some(txt) = crate::decode_ctx::single_line_visible_text(&txt).map(str::to_string) else {
        return;
    };
    let (ox, oy) = text_anchor_ocs(t);
    let (wx, wy) = placement.mat.apply(ox, oy);
    if !placement.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
    let (cox, coy) = text_entity_visual_center_ocs(t, &txt, &ctx.text_styles);
    let (cwx, cwy) = placement.mat.apply(cox, coy);
    let (rcx, rcy) = placement.rotation.rotate_xy(cwx, cwy);
    let vb = visual_corners_aabb_xf(
        text_visual_corners_2d_with_font(t, &ctx.decode_ctx, sfont),
        placement.mat_opt(),
        placement.rotation.do_rot,
        placement.rotation.cos_a,
        placement.rotation.sin_a,
    );
    target.texts.push(TextItem {
        x: norm_coord(rx),
        y: norm_coord(ry),
        cx: norm_coord(rcx),
        cy: norm_coord(rcy),
        text: txt,
        etype: "TEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(effective_text_height_wcs(
            &placement.mat,
            t.normal,
            t.rotation,
            t.height,
        )),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) enum MTextHost<'a> {
    Standalone(&'a acadrust::entities::MText),
    /// The laid-out MTEXT of a multiline ATTRIB and the ATTRIB's anchor
    /// ([`crate::decode_ctx::DocDecodeCtx::attrib_mtext_anchor_xy`]).
    Attribute(&'a acadrust::entities::MText, (f64, f64)),
}

pub(crate) fn extract_mtext_entity(
    ctx: &DocViewContext<'_>,
    host: MTextHost<'_>,
    meta: EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    texts: &mut Vec<TextItem>,
) -> Result<(), crate::CadError> {
    let (m, etype, xdict, (ax, ay)) = match host {
        MTextHost::Standalone(m) => {
            (m, "MTEXT", m.common.xdictionary_handle, (m.insertion_point.x, m.insertion_point.y))
        }
        // attrib_mtext already resolved the field on the owning ATTRIB.
        MTextHost::Attribute(m, anchor) => (m, "ATTRIB", None, anchor),
    };
    let sfont = ctx.primary_decode_font(&m.style);
    let field = ctx.decode_ctx.resolve_entity_field_text(
        ctx.doc,
        xdict,
        sfont,
        crate::decode_ctx::HostTextSyntax::MText,
    );
    let source = TextSource { doc: ctx.doc, decode: &ctx.decode_ctx };
    let corners = checked_mtext_value_corners_2d(m, field.as_deref().unwrap_or(&m.value), source, sfont)?;
    let txt = field.unwrap_or_else(|| ctx.decode_ctx.strip_mtext(&m.value, sfont));
    if txt.is_empty() {
        return Ok(());
    }
    let (wx, wy) = placement.mat.apply(ax, ay);
    if !placement.in_clip(wx, wy) {
        return Ok(());
    }
    let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
    let (cox, coy) = corners.map_or((ax, ay), |[a, _, c, _]| {
        (0.5 * (a.0 + c.0), 0.5 * (a.1 + c.1))
    });
    let (cwx, cwy) = placement.mat.apply(cox, coy);
    let (rcx, rcy) = placement.rotation.rotate_xy(cwx, cwy);
    let vb = visual_corners_aabb_xf(
        corners,
        placement.mat_opt(),
        placement.rotation.do_rot,
        placement.rotation.cos_a,
        placement.rotation.sin_a,
    );
    texts.push(TextItem {
        x: norm_coord(rx),
        y: norm_coord(ry),
        cx: norm_coord(rcx),
        cy: norm_coord(rcy),
        text: txt,
        etype: etype.to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        // MTEXT direction is resolved to WCS, the same input scene IR uses.
        height: norm_coord(effective_text_height_wcs(
            &placement.mat,
            acadrust::types::Vector3::UNIT_Z,
            cad_kernel::mtext_rotation(m),
            m.height,
        )),
        handle: meta.handle,
        visual_bbox: vb,
    });
    Ok(())
}

pub(crate) fn extract_attrib_entity(
    ctx: &DocViewContext<'_>,
    att: &acadrust::entities::AttributeEntity,
    meta: EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    texts: &mut Vec<TextItem>,
) -> Result<(), crate::CadError> {
    if !cad_kernel::attrib_display_visible(att, ctx.doc.header.attribute_visibility) {
        return Ok(());
    }
    let sfont = ctx.primary_decode_font(&att.text_style);
    if let Some(m) = ctx.decode_ctx.attrib_mtext(ctx.doc, att, sfont) {
        let anchor = crate::decode_ctx::DocDecodeCtx::attrib_mtext_anchor_xy(att, &m);
        return extract_mtext_entity(ctx, MTextHost::Attribute(&m, anchor), meta, placement, texts);
    }
    let txt = ctx.decode_ctx.extract_attrib_text(ctx.doc, att, sfont);
    if txt.is_empty() {
        return Ok(());
    }
    let (ox, oy) = attrib_anchor_xy(att);
    let (wx, wy) = placement.mat.apply(ox, oy);
    if !placement.in_clip(wx, wy) {
        return Ok(());
    }
    let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
    let vb = visual_corners_aabb_xf(
        attrib_visual_corners_2d_with_font(att, &ctx.decode_ctx, sfont),
        placement.mat_opt(),
        placement.rotation.do_rot,
        placement.rotation.cos_a,
        placement.rotation.sin_a,
    );
    texts.push(TextItem {
        x: norm_coord(rx),
        y: norm_coord(ry),
        cx: norm_coord(rx),
        cy: norm_coord(ry),
        text: txt,
        etype: "ATTRIB".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(effective_text_height_wcs(
            &placement.mat,
            att.normal,
            att.rotation,
            att.height,
        )),
        handle: meta.handle,
        visual_bbox: vb,
    });
    Ok(())
}

pub(crate) fn extract_block_const_attdef(
    ctx: &DocViewContext<'_>,
    attdef: &acadrust::entities::AttributeDefinition,
    meta: EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    target: &mut TextExtractTarget<'_>,
) -> Result<(), crate::CadError> {
    let sc = placement.mat.scale_est();
    // AutoCAD protocol: constant ATTDEF inside a block definition (depth > 0) renders
    // once per INSERT (no companion ATTRIB entity is emitted by AutoCAD for constant attributes).
    if !(placement.depth > 0 && attdef.flags.constant && !attdef.flags.invisible) {
        return Ok(());
    }
    let sfont = ctx.primary_decode_font(&attdef.text_style);
    // A constant ATTDEF draws as the ATTRIB AutoCAD would make from it: anchor it with the
    // same OCS rule render and query use, an explicit origin alignment point included (#1233),
    // and lay a multiline one out as that ATTRIB's MTEXT, as render and scene IR do.
    let placed = crate::decode_ctx::attdef_as_attrib(attdef, &attdef.default_value);
    if let Some(m) = ctx.decode_ctx.attrib_mtext(ctx.doc, &placed, sfont) {
        let anchor = crate::decode_ctx::DocDecodeCtx::attrib_mtext_anchor_xy(&placed, &m);
        return extract_mtext_entity(ctx, MTextHost::Attribute(&m, anchor), meta, placement, target.texts);
    }
    let txt = ctx.decode_ctx.extract_attdef_text(ctx.doc, attdef, sfont, &attdef.default_value);
    if txt.is_empty() {
        return Ok(());
    }
    let (ox, oy) = attrib_anchor_xy(&placed);
    let (wx, wy) = placement.mat.apply(ox, oy);
    if !placement.in_clip(wx, wy) {
        return Ok(());
    }
    let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
    let vb = visual_corners_aabb_xf(
        attrib_visual_corners_2d_with_font(&placed, &ctx.decode_ctx, sfont),
        placement.mat_opt(),
        placement.rotation.do_rot,
        placement.rotation.cos_a,
        placement.rotation.sin_a,
    )
    .unwrap_or_else(|| {
        // Keep the approximate axis-aligned box separate from the reported glyph height.
        let h_w = (attdef.height * sc).abs();
        let est_w = estimate_cad_text_width(&txt, h_w.max(1e-4), attdef.width_factor.abs().max(0.1));
        [rx, ry, rx + est_w.max(h_w * 0.5), ry + h_w.max(1e-4)]
    });
    target.texts.push(TextItem {
        x: norm_coord(rx),
        y: norm_coord(ry),
        cx: norm_coord(0.5 * (vb[0] + vb[2])),
        cy: norm_coord(0.5 * (vb[1] + vb[3])),
        text: txt,
        etype: "ATTRIB".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(effective_text_height_wcs(
            &placement.mat,
            attdef.normal,
            attdef.rotation,
            attdef.height,
        )),
        handle: meta.handle,
        visual_bbox: Some(vb),
    });
    Ok(())
}

/// Extract `MULTILEADER` text & anchor through the single canonical
/// [`crate::entity_geom::leader::extract_multileader`] geometry path.
pub(crate) fn extract_multileader_text(
    ctx: &DocViewContext<'_>,
    ml: &acadrust::entities::MultiLeader,
    meta: EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    target: &mut TextExtractTarget<'_>,
) {
    let sc = placement.mat.scale_est();
    let Some(ex) = crate::entity_geom::leader::extract_multileader(
        ml,
        &ctx.decode_ctx,
        sc,
        |x, y| placement.mat.apply(x, y),
    ) else {
        return;
    };
    if !ex.has_text || ex.text.is_empty() {
        return;
    }
    let Some([wx, wy]) = ex.geom.content_at else {
        return;
    };
    if !placement.in_clip(wx, wy) {
        return;
    }
    let h_w = ex.text_height;
    let est_w = estimate_cad_text_width(&ex.text, h_w.abs().max(1e-3), 0.78);
    let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
    let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
    let (align_x, _) = cad_kernel::entity_geom::leader::leader_text_align(ml);
    // For a left corner this still goes by the leader direction: the table search depends on it.
    let to_center = if align_x > 0.0 {
        0.5 - align_x
    } else if left_dir && !right_dir {
        -0.5
    } else {
        0.5
    };
    let pt = ml.context.text_location;
    let cx_ocs = pt.x + to_center * est_w / sc.max(1e-9);
    let (cwx, cwy) = placement.mat.apply(cx_ocs, pt.y);
    let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
    let (rcx, rcy) = placement.rotation.rotate_xy(cwx, cwy);
    target.texts.push(TextItem {
        x: norm_coord(rx),
        y: norm_coord(ry),
        cx: norm_coord(rcx),
        cy: norm_coord(rcy),
        text: ex.text,
        etype: "MULTILEADER".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(h_w),
        handle: meta.handle,
        visual_bbox: None,
    });
}

pub(crate) fn extract_tolerance_text(
    ctx: &DocViewContext<'_>,
    tol: &acadrust::entities::Tolerance,
    meta: EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    target: &mut TextExtractTarget<'_>,
) {
    let txt = crate::protocol::tolerance_display(&ctx.decode_ctx, &tol.text);
    if txt.is_empty() {
        return;
    }
    let (wx, wy) = placement
        .mat
        .apply(tol.insertion_point.x, tol.insertion_point.y);
    if !placement.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
    target.texts.push(TextItem {
        x: norm_coord(rx),
        y: norm_coord(ry),
        cx: norm_coord(rx),
        cy: norm_coord(ry),
        text: txt,
        etype: "TOLERANCE".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: 0.0,
        handle: meta.handle,
        visual_bbox: None,
    });
}

fn emit_decoded_tarch_texts(
    ctx: &DocViewContext<'_>,
    dec: &crate::protocol::DecodedCustomEntity,
    meta: &EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    target: &mut TextExtractTarget<'_>,
) -> bool {
    // `DocViewContext`/`EntityPlacement` do not carry the active space flag yet; use
    // Model-space scaling until callers plumb `is_paper` through `walk_bridge`.
    let renderable = dec.renderable(ctx.doc.header.dim_scale, false);
    let mut emitted = false;
    for span in renderable.texts {
        let txt = span.text.trim();
        if txt.is_empty()
            || ctx.proxy_banners.is_proxy_banner(txt, &dec.dxf_class)
            || !span.anchor[0].is_finite()
            || !span.anchor[1].is_finite()
            || !span.height.is_finite()
            || span.height <= 0.0
        {
            continue;
        }
        let (wx, wy) = placement.mat.apply(span.anchor[0], span.anchor[1]);
        if !wx.is_finite() || !wy.is_finite() || !placement.in_clip(wx, wy) {
            continue;
        }
        let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
        // Same baseline as `rot`, so height agrees with it under a nonuniform INSERT (#1057).
        let world_h = effective_text_height_wcs(
            &placement.mat,
            acadrust::types::Vector3::UNIT_Z,
            span.rotation_rad,
            span.height,
        );
        let est_w = estimate_cad_text_width(txt, world_h.abs().max(1e-3), 0.85);
        let rot =
            cad_kernel::mat2d::effective_text_rotation_rad(&placement.mat, 1.0, span.rotation_rad);
        let dx = (0.5 - f64::from(span.align_x)) * est_w;
        let dy = (0.5 - f64::from(span.align_y)) * world_h;
        let (rcx, rcy) = placement
            .rotation
            .rotate_xy(wx + dx * rot.cos() - dy * rot.sin(), wy + dx * rot.sin() + dy * rot.cos());
        target.texts.push(TextItem {
            x: norm_coord(rx),
            y: norm_coord(ry),
            cx: norm_coord(rcx),
            cy: norm_coord(rcy),
            text: txt.to_string(),
            etype: dec.dxf_class.clone(),
            layer: meta.layer.clone(),
            aci: meta.aci,
            rgb: meta.rgb,
            height: norm_coord(world_h),
            handle: meta.handle.clone(),
            visual_bbox: None,
        });
        emitted = true;
    }
    emitted
}

pub(crate) fn extract_block_proxy_or_tarch(
    ctx: &DocViewContext<'_>,
    be: &EntityType,
    meta: &EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    target: &mut TextExtractTarget<'_>,
) {
    let decoded_tarch =
        crate::protocol::decode_single_custom_dxf_entity_scaled(be, ctx.doc.header.dim_scale);
    let pf = crate::fidelity_ext::extract_proxy_fallback_with_ctx(be, &ctx.decode_ctx);
    // Render and scene IR admit proxy texts by this same rule.
    let annotations = pf
        .as_ref()
        .map(|p| p.annotations(&placement.mat, &ctx.decode_ctx, &ctx.proxy_banners))
        .unwrap_or_default();
    if annotations.texts.is_empty() {
        if let Some(dec) = decoded_tarch.as_ref() {
            if emit_decoded_tarch_texts(ctx, dec, meta, placement, target) {
                return;
            }
        }
    }
    for _ in 0..annotations.banners_filtered {
        target.proxy_banners_filtered.record(decoded_tarch.is_some());
    }
    let Some(pf) = pf else {
        return;
    };
    let p_etype = proxy_text_etype(&pf.class_name);
    for ann in annotations.texts {
        let [wx, wy] = ann.anchor_world;
        if !placement.in_clip(wx, wy) {
            continue;
        }
        let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
        target.texts.push(TextItem {
            x: norm_coord(rx),
            y: norm_coord(ry),
            cx: norm_coord(rx),
            cy: norm_coord(ry),
            text: ann.text,
            etype: p_etype.to_string(),
            layer: meta.layer.clone(),
            aci: meta.aci,
            rgb: meta.rgb,
            height: norm_coord(ann.height_world),
            handle: meta.handle.clone(),
            visual_bbox: None,
        });
    }
}

pub(crate) fn record_raster_image_warning(
    ctx: &DocViewContext<'_>,
    img: &acadrust::entities::RasterImage,
    dt: &str,
    ly: &str,
    accum: &mut ExtractionAccum,
) {
    *accum.warning_counts.entry(dt.to_string()).or_insert(0) += 1;
    let samples = accum.warning_samples.entry(dt.to_string()).or_default();
    if samples.len() >= 5 {
        return;
    }
    let mut fname = img.file_path.trim().to_string();
    if fname.is_empty() {
        if let Some(dh) = img.definition_handle {
            if let Some(ObjectType::ImageDefinition(def)) = ctx.doc.objects.get(&dh) {
                fname = def.file_name.trim().to_string();
            }
        }
    }
    let label = if !fname.is_empty() {
        format!(
            "{} (layer={}, at=({:.1},{:.1}))",
            fname, ly, img.insertion_point.x, img.insertion_point.y
        )
    } else {
        format!(
            "layer={}, at=({:.1},{:.1})",
            ly, img.insertion_point.x, img.insertion_point.y
        )
    };
    samples.push(label);
}

pub(crate) fn record_positioned_warning(
    ctx: &DocViewContext<'_>,
    e: &EntityType,
    dt: &str,
    ly: &str,
    accum: &mut ExtractionAccum,
) {
    *accum.warning_counts.entry(dt.to_string()).or_insert(0) += 1;
    let samples = accum.warning_samples.entry(dt.to_string()).or_default();
    if samples.len() >= 5 {
        return;
    }
    if let Some(eb) = entity_bbox_rotated_indexed(
        ctx.doc,
        e,
        &ctx.blk_bboxes,
        Some(&ctx.xclip_index),
        ctx.rotation.cos_a,
        ctx.rotation.sin_a,
        ctx.rotation.do_rot,
    ) {
        samples.push(format!(
            "layer={}, at=({:.1},{:.1})",
            ly,
            0.5 * (eb.0 + eb.2),
            0.5 * (eb.1 + eb.3)
        ));
    } else {
        samples.push(format!("layer={ly}"));
    }
}

pub(crate) fn extract_top_proxy_or_tarch(
    ctx: &DocViewContext<'_>,
    e: &EntityType,
    meta: &EntityStyleMeta,
    placement: &EntityPlacement<'_>,
    h_hex_str: &str,
    accum: &mut ExtractionAccum,
) {
    let is_unknown = matches!(e, EntityType::Unknown(_));
    let is_opaque_proxy = is_unknown
        || matches!(
            e,
            EntityType::Extended(ext)
                if matches!(ext.data, acadrust::entities::ExtendedEntityData::Proxy(_))
        );
    let decoded_tarch =
        crate::protocol::decode_single_custom_dxf_entity_scaled(e, ctx.doc.header.dim_scale);
    let pf = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &ctx.decode_ctx);
    // Render and scene IR admit proxy texts by this same rule.
    let annotations = pf
        .as_ref()
        .map(|p| p.annotations(&placement.mat, &ctx.decode_ctx, &ctx.proxy_banners))
        .unwrap_or_default();
    if annotations.texts.is_empty() {
        if let Some(dec) = decoded_tarch.as_ref() {
            let mut target = TextExtractTarget {
                texts: &mut accum.texts,
                proxy_banners_filtered: &mut accum.proxy_banners_filtered,
            };
            let top_meta = if meta.handle.is_some() {
                None
            } else {
                Some(EntityStyleMeta {
                    layer: meta.layer.clone(),
                    aci: meta.aci,
                    rgb: meta.rgb,
                    handle: Some(h_hex_str.to_string()),
                })
            };
            let eff_meta = top_meta.as_ref().unwrap_or(meta);
            if emit_decoded_tarch_texts(ctx, dec, eff_meta, placement, &mut target) {
                if is_opaque_proxy {
                    accum.tarch_decoded_count += 1;
                }
                if is_unknown {
                    accum.unknown_decoded_count += 1;
                }
                return;
            }
        }
    }

    if let Some(pf) = pf {
        if !pf.is_placeholder && (!pf.texts.is_empty() || !pf.polylines.is_empty()) {
            if is_opaque_proxy {
                accum.proxy_fallback_extracted_count += 1;
                if decoded_tarch.is_some() {
                    accum.tarch_decoded_count += 1;
                }
            }
            if is_unknown {
                accum.unknown_decoded_count += 1;
            }
            for _ in 0..annotations.banners_filtered {
                accum.proxy_banners_filtered.record(decoded_tarch.is_some());
            }
            let p_etype = proxy_text_etype(&pf.class_name);
            for ann in annotations.texts {
                let [wx, wy] = ann.anchor_world;
                let (rx, ry) = placement.rotation.rotate_xy(wx, wy);
                accum.texts.push(TextItem {
                    x: norm_coord(rx),
                    y: norm_coord(ry),
                    cx: norm_coord(rx),
                    cy: norm_coord(ry),
                    text: ann.text,
                    etype: p_etype.to_string(),
                    layer: meta.layer.clone(),
                    aci: meta.aci,
                    rgb: meta.rgb,
                    height: norm_coord(ann.height_world),
                    handle: Some(h_hex_str.to_string()),
                    visual_bbox: None,
                });
            }
        } else if is_opaque_proxy && decoded_tarch.is_some() {
            accum.tarch_decoded_count += 1;
            if is_unknown {
                accum.unknown_decoded_count += 1;
            }
        } else if is_opaque_proxy {
            accum.unextracted_proxy_count += 1;
            let samples = accum
                .warning_samples
                .entry("ACAD_PROXY_UNEXTRACTED".to_string())
                .or_default();
            if samples.len() < 5 {
                samples.push(format!(
                    "{} (layer={}, handle={})",
                    pf.class_name, meta.layer, h_hex_str
                ));
            }
        }
    } else if is_opaque_proxy && decoded_tarch.is_some() {
        accum.tarch_decoded_count += 1;
        if is_unknown {
            accum.unknown_decoded_count += 1;
        }
    } else if is_opaque_proxy {
        accum.unextracted_proxy_count += 1;
        let samples = accum
            .warning_samples
            .entry("ACAD_PROXY_UNEXTRACTED".to_string())
            .or_default();
        if samples.len() < 5 {
            samples.push(format!("layer={}, handle={}", meta.layer, h_hex_str));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{AttributeEntity, HorizontalAlignment as H, MText, VerticalAlignment as V};
    use acadrust::types::Vector3;

    /// Inspect `x, y` of a multiline ATTRIB is its anchor: the single-line
    /// justification point of a flag-only record (not the point its rows are laid
    /// out from), the insertion point of an embedded MTEXT.
    #[test]
    fn multiline_attrib_text_item_reports_the_attribute_anchor() {
        let doc = acadrust::CadDocument::new();
        let ctx = DocViewContext::new(&doc, None);
        let placement = EntityPlacement {
            mat: SceneMat2D::identity(),
            rotation: Rotation2D::identity(),
            clips: &[],
            depth: 0,
        };
        let item = |att: &AttributeEntity| {
            let meta = EntityStyleMeta { layer: "0".into(), aci: 7, rgb: None, handle: None };
            let mut texts = Vec::new();
            extract_attrib_entity(&ctx, att, meta, &placement, &mut texts).unwrap();
            assert_eq!(texts.len(), 1);
            texts.pop().unwrap()
        };
        for normal in [Vector3::new(0., 0., 1.), Vector3::new(0., 0., -1.)] {
            for (h, v) in [
                (H::Left, V::Baseline),
                (H::Center, V::Top),
                (H::Right, V::Middle),
                (H::Middle, V::Baseline),
                (H::Left, V::Top),
            ] {
                let case = format!("{h:?}/{v:?} normal {normal:?}");
                let mut att = AttributeEntity::simple("NOTE", "AB");
                att.height = 2.5;
                att.normal = normal;
                att.insertion_point = Vector3::new(1., 7., 0.);
                att.alignment_point = Vector3::new(5., 9., 0.);
                att.horizontal_alignment = h;
                att.vertical_alignment = v;
                let single = item(&att);
                att.is_multiline = true;
                att.value = r"AB\PCD".into();
                let multi = item(&att);
                assert_eq!(multi.etype, "ATTRIB", "{case}");
                assert_eq!((multi.x, multi.y), (single.x, single.y), "{case}");
            }
        }
        let mut att = AttributeEntity::simple("NOTE", "AB");
        att.insertion_point = Vector3::new(1., 7., 0.);
        att.embedded_mtext = Some(Box::new(MText::with_value(r"C\PD", Vector3::new(10., 20., 0.))));
        let embedded = item(&att);
        assert_eq!((embedded.x, embedded.y), (10., 20.));
    }

    /// A constant multiline ATTDEF is the text item of the ATTRIB it makes: its
    /// rows laid out as that MTEXT, not the single-line box of its value.
    #[test]
    fn constant_multiline_attdef_text_item_matches_its_attrib() {
        let doc = acadrust::CadDocument::new();
        let ctx = DocViewContext::new(&doc, None);
        let placement = EntityPlacement {
            mat: SceneMat2D::identity(),
            rotation: Rotation2D::identity(),
            clips: &[],
            depth: 1,
        };
        let meta = || EntityStyleMeta { layer: "0".into(), aci: 7, rgb: None, handle: None };
        let mut def = acadrust::entities::AttributeDefinition::constant("NOTE", r"AB\PCD");
        def.height = 2.5;
        def.insertion_point = Vector3::new(1., 7., 0.);
        let extract = |def: &acadrust::entities::AttributeDefinition| {
            let mut texts = Vec::new();
            let mut banners = ProxyBanners::default();
            let mut target = TextExtractTarget { texts: &mut texts, proxy_banners_filtered: &mut banners };
            extract_block_const_attdef(&ctx, def, meta(), &placement, &mut target).unwrap();
            assert_eq!(texts.len(), 1);
            texts.pop().unwrap()
        };
        let single = extract(&def);
        def.is_multiline = true;
        let got = extract(&def);
        let att = crate::decode_ctx::attdef_as_attrib(&def, &def.default_value);
        let mut want = Vec::new();
        extract_attrib_entity(&ctx, &att, meta(), &placement, &mut want).unwrap();
        let want = want.pop().unwrap();
        assert_eq!(got.text, "AB\nCD");
        assert_eq!(got.etype, "ATTRIB");
        assert_eq!((got.x, got.y, got.cx, got.cy), (want.x, want.y, want.cx, want.cy));
        assert_eq!(got.visual_bbox, want.visual_bbox);
        assert_ne!(got.visual_bbox, single.visual_bbox, "two rows, not the one-line box");
    }
}
