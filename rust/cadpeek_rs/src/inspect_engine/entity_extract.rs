use acadrust::entities::Insert;
use acadrust::objects::ObjectType;
use acadrust::EntityType;
use std::collections::HashSet;

use super::context::{
    mat2d_to_array, BlockWalkFrame, BlockWalkSink, DocViewContext, ExtractionAccum, Rotation2D,
};
use super::norm_coord;
use crate::dimensions_scale::{
    estimate_cad_text_width, mtext_entity_visual_center_wcs, text_entity_visual_center_ocs,
};
use crate::geometry_core::{
    attrib_anchor_xy, attrib_visual_corners_2d, entity_bbox_rotated_indexed,
    mtext_visual_corners_2d, ocs_xy, proxy_text_etype, text_visual_corners_2d,
    visual_corners_aabb_xf, TextItem,
};
use crate::scene_ir::SceneMat2D;
use crate::text_decode::text_anchor_ocs;

pub(crate) struct EntityStyleMeta {
    pub layer: String,
    pub aci: u16,
    pub rgb: Option<[u8; 3]>,
    pub handle: Option<String>,
}

pub(crate) fn extract_block_text(
    ctx: &DocViewContext<'_>,
    t: &acadrust::entities::Text,
    meta: EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    sink.referenced_styles.insert(t.style.to_ascii_lowercase());
    let sfont = ctx.primary_decode_font(&t.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(ctx.doc, t.common.xdictionary_handle, sfont)
        .unwrap_or_else(|| ctx.decode_ctx.decode_text(&t.value, sfont))
        .trim()
        .to_string();
    if txt.is_empty() {
        return;
    }
    let (ox, oy) = text_anchor_ocs(t);
    let (wx, wy) = mat.apply(ox, oy);
    if !frame.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
    let (cox, coy) = text_entity_visual_center_ocs(t, &txt, &ctx.text_styles);
    let (cwx, cwy) = mat.apply(cox, coy);
    let (rcx, rcy) = frame.rotation.rotate_xy(cwx, cwy);
    let vb = visual_corners_aabb_xf(
        text_visual_corners_2d(t, &ctx.decode_ctx),
        Some(mat2d_to_array(mat)),
        frame.rotation.do_rot,
        frame.rotation.cos_a,
        frame.rotation.sin_a,
    );
    sink.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rcx,
        cy: rcy,
        text: txt,
        etype: "TEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(t.height * sc),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_block_mtext(
    ctx: &DocViewContext<'_>,
    m: &acadrust::entities::MText,
    meta: EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    sink.referenced_styles.insert(m.style.to_ascii_lowercase());
    let sfont = ctx.primary_decode_font(&m.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(ctx.doc, m.common.xdictionary_handle, sfont)
        .unwrap_or_else(|| ctx.decode_ctx.strip_mtext(&m.value, sfont));
    if txt.is_empty() {
        return;
    }
    let (wx, wy) = mat.apply(m.insertion_point.x, m.insertion_point.y);
    if !frame.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
    let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, &ctx.text_styles);
    let (cwx, cwy) = mat.apply(cox, coy);
    let (rcx, rcy) = frame.rotation.rotate_xy(cwx, cwy);
    let vb = visual_corners_aabb_xf(
        mtext_visual_corners_2d(m, &ctx.decode_ctx),
        Some(mat2d_to_array(mat)),
        frame.rotation.do_rot,
        frame.rotation.cos_a,
        frame.rotation.sin_a,
    );
    sink.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rcx,
        cy: rcy,
        text: txt,
        etype: "MTEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(m.height * sc),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_block_attrib(
    ctx: &DocViewContext<'_>,
    att: &acadrust::entities::AttributeEntity,
    meta: EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    if att.flags.invisible {
        return;
    }
    sink.referenced_styles
        .insert(att.text_style.to_ascii_lowercase());
    let txt = ctx.decode_ctx.extract_attrib_text(
        ctx.doc,
        att,
        ctx.primary_decode_font(&att.text_style),
    );
    if txt.is_empty() {
        return;
    }
    let (ox, oy) = attrib_anchor_xy(att);
    let (wx, wy) = mat.apply(ox, oy);
    if !frame.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
    let vb = visual_corners_aabb_xf(
        attrib_visual_corners_2d(att, &ctx.decode_ctx),
        Some(mat2d_to_array(mat)),
        frame.rotation.do_rot,
        frame.rotation.cos_a,
        frame.rotation.sin_a,
    );
    sink.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rx,
        cy: ry,
        text: txt,
        etype: "ATTRIB".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(att.height * sc),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_block_const_attdef(
    ctx: &DocViewContext<'_>,
    attdef: &acadrust::entities::AttributeDefinition,
    meta: EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    // AutoCAD protocol: constant ATTDEF inside a block definition (depth > 0) renders
    // once per INSERT (no companion ATTRIB entity is emitted by AutoCAD for constant attributes).
    if !(frame.depth > 0 && attdef.flags.constant && !attdef.flags.invisible) {
        return;
    }
    sink.referenced_styles
        .insert(attdef.text_style.to_ascii_lowercase());
    let txt = ctx.decode_ctx.extract_attdef_text(
        ctx.doc,
        attdef,
        ctx.primary_decode_font(&attdef.text_style),
        &attdef.default_value,
    );
    if txt.is_empty() {
        return;
    }
    let (ox, oy) = ocs_xy(
        attdef.normal.z,
        attdef.insertion_point.x,
        attdef.insertion_point.y,
    );
    let (wx, wy) = mat.apply(ox, oy);
    if !frame.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
    let h_w = (attdef.height * sc).abs();
    let est_w = estimate_cad_text_width(&txt, h_w.max(1e-4), attdef.width_factor.abs().max(0.1));
    let vb = Some([rx, ry, rx + est_w.max(h_w * 0.5), ry + h_w.max(1e-4)]);
    sink.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rx + 0.5 * est_w,
        cy: ry + 0.5 * h_w,
        text: txt,
        etype: "ATTRIB".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(attdef.height * sc),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_block_multileader(
    ctx: &DocViewContext<'_>,
    ml: &acadrust::entities::MultiLeader,
    meta: EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    if matches!(ml.content_type, acadrust::entities::LeaderContentType::Block) {
        return;
    }
    let txt = ctx.decode_ctx.strip_mtext(&ml.context.text_string, "");
    if txt.is_empty() {
        return;
    }
    let pt = ml.context.text_location;
    let (wx, wy) = mat.apply(pt.x, pt.y);
    if !frame.in_clip(wx, wy) {
        return;
    }
    let h_w = ml.context.text_height.abs() * sc;
    let est_w = estimate_cad_text_width(&txt, h_w.max(1e-3), 0.78);
    let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
    let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
    let cx_ocs = if left_dir && !right_dir {
        pt.x - 0.5 * est_w / sc.max(1e-9)
    } else {
        pt.x + 0.5 * est_w / sc.max(1e-9)
    };
    let (cwx, cwy) = mat.apply(cx_ocs, pt.y);
    let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
    let (rcx, rcy) = frame.rotation.rotate_xy(cwx, cwy);
    sink.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rcx,
        cy: rcy,
        text: txt,
        etype: "MULTILEADER".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(ml.context.text_height * sc),
        handle: meta.handle,
        visual_bbox: None,
    });
}

pub(crate) fn extract_block_tolerance(
    ctx: &DocViewContext<'_>,
    tol: &acadrust::entities::Tolerance,
    meta: EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let txt = crate::protocol::tolerance_display(&ctx.decode_ctx, &tol.text);
    if txt.is_empty() {
        return;
    }
    let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
    if !frame.in_clip(wx, wy) {
        return;
    }
    let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
    sink.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rx,
        cy: ry,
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

pub(crate) fn extract_block_insert_attribs(
    ctx: &DocViewContext<'_>,
    insert_entity: &EntityType,
    sub: &Insert,
    meta: &EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    for att in &sub.attributes {
        if att.flags.invisible || att.common.invisible {
            continue;
        }
        let att_ly =
            DocViewContext::effective_entity_layer(&att.common.layer, &meta.layer, frame.depth + 1);
        if !DocViewContext::effective_entity_visible(insert_entity, att_ly, frame.layer_states) {
            continue;
        }
        sink.referenced_styles
            .insert(att.text_style.to_ascii_lowercase());
        let txt = ctx.decode_ctx.extract_attrib_text(
            ctx.doc,
            att,
            ctx.primary_decode_font(&att.text_style),
        );
        if txt.is_empty() {
            continue;
        }
        let (ox, oy) = attrib_anchor_xy(att);
        let (wx, wy) = mat.apply(ox, oy);
        if !frame.in_clip(wx, wy) {
            continue;
        }
        let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
        let att_h = if !att.common.handle.is_null() {
            Some(format!("{:X}", att.common.handle.value()))
        } else {
            meta.handle.clone()
        };
        let vb = visual_corners_aabb_xf(
            attrib_visual_corners_2d(att, &ctx.decode_ctx),
            Some(mat2d_to_array(mat)),
            frame.rotation.do_rot,
            frame.rotation.cos_a,
            frame.rotation.sin_a,
        );
        let (att_aci, att_rgb) = DocViewContext::resolve_effective_entity_color(
            att.common.color,
            att_ly,
            frame.layer_states,
            (meta.aci, meta.rgb),
        );
        sink.texts.push(TextItem {
            x: rx,
            y: ry,
            cx: rx,
            cy: ry,
            text: txt,
            etype: "ATTRIB".to_string(),
            layer: att_ly.to_string(),
            aci: att_aci,
            rgb: att_rgb,
            height: norm_coord(att.height * sc),
            handle: att_h,
            visual_bbox: vb,
        });
    }
}

pub(crate) fn extract_block_proxy_or_tarch(
    ctx: &DocViewContext<'_>,
    be: &EntityType,
    meta: &EntityStyleMeta,
    mat: SceneMat2D,
    frame: &BlockWalkFrame<'_>,
    sink: &mut BlockWalkSink<'_>,
) {
    let sc = mat.scale_est();
    let decoded_tarch =
        crate::protocol::decode_single_tarch_dxf_entity_scaled(be, ctx.doc.header.dim_scale);
    if let Some(dec) = decoded_tarch.as_ref() {
        if matches!(dec.kind, crate::protocol::TarchEntityKind::Text) {
            if let (Some(center), Some(txt), Some(height)) =
                (dec.center, dec.label.as_ref(), dec.height)
            {
                let txt = txt.trim().to_string();
                if !txt.is_empty() && height.is_finite() && height > 0.0 {
                    let (wx, wy) = mat.apply(center[0], center[1]);
                    if wx.is_finite() && wy.is_finite() && frame.in_clip(wx, wy) {
                        let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
                        let world_h = height * sc;
                        let est_w =
                            estimate_cad_text_width(&txt, world_h.abs().max(1e-3), 0.85);
                        sink.texts.push(TextItem {
                            x: rx,
                            y: ry,
                            cx: rx + 0.5 * est_w,
                            cy: ry,
                            text: txt,
                            etype: dec.dxf_class.clone(),
                            layer: meta.layer.clone(),
                            aci: meta.aci,
                            rgb: meta.rgb,
                            height: norm_coord(world_h),
                            handle: meta.handle.clone(),
                            visual_bbox: None,
                        });
                    }
                }
            }
        }
        return;
    }

    if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(be, &ctx.decode_ctx) {
        if !pf.is_placeholder {
            let p_etype = proxy_text_etype(&pf.class_name);
            for (tx, ty, th, raw_txt) in pf.texts {
                let txt = ctx.decode_ctx.strip_mtext(&raw_txt, "");
                if txt.is_empty() {
                    continue;
                }
                if ctx.proxy_banners.is_proxy_banner(&txt, &pf.class_name) {
                    *sink.proxy_banners_filtered += 1;
                    continue;
                }
                let (wx, wy) = mat.apply(tx, ty);
                if !wx.is_finite() || !wy.is_finite() || !frame.in_clip(wx, wy) {
                    continue;
                }
                let (rx, ry) = frame.rotation.rotate_xy(wx, wy);
                sink.texts.push(TextItem {
                    x: rx,
                    y: ry,
                    cx: rx,
                    cy: ry,
                    text: txt,
                    etype: p_etype.to_string(),
                    layer: meta.layer.clone(),
                    aci: meta.aci,
                    rgb: meta.rgb,
                    height: norm_coord((th * sc).abs()),
                    handle: meta.handle.clone(),
                    visual_bbox: None,
                });
            }
        }
    }
}

pub(crate) fn extract_top_text(
    ctx: &DocViewContext<'_>,
    t: &acadrust::entities::Text,
    meta: EntityStyleMeta,
    anno_mat: Option<SceneMat2D>,
    accum: &mut ExtractionAccum,
) {
    accum.referenced_styles.insert(t.style.to_ascii_lowercase());
    let sfont = ctx.primary_decode_font(&t.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(ctx.doc, t.common.xdictionary_handle, sfont)
        .unwrap_or_else(|| ctx.decode_ctx.decode_text(&t.value, sfont))
        .trim()
        .to_string();
    if txt.is_empty() {
        return;
    }
    let (raw_ox, raw_oy) = text_anchor_ocs(t);
    let (ox, oy) = match anno_mat {
        Some(m) => m.apply(raw_ox, raw_oy),
        None => (raw_ox, raw_oy),
    };
    let (rx, ry) = ctx.rotation.rotate_xy(ox, oy);
    let (raw_cox, raw_coy) = text_entity_visual_center_ocs(t, &txt, &ctx.text_styles);
    let (cox, coy) = match anno_mat {
        Some(m) => m.apply(raw_cox, raw_coy),
        None => (raw_cox, raw_coy),
    };
    let (rcx, rcy) = ctx.rotation.rotate_xy(cox, coy);
    let vb = visual_corners_aabb_xf(
        text_visual_corners_2d(t, &ctx.decode_ctx),
        anno_mat.map(mat2d_to_array),
        ctx.rotation.do_rot,
        ctx.rotation.cos_a,
        ctx.rotation.sin_a,
    );
    let eff_h = match anno_mat {
        Some(m) => t.height * m.scale_est(),
        None => t.height,
    };
    accum.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rcx,
        cy: rcy,
        text: txt,
        etype: "TEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(eff_h),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_top_mtext(
    ctx: &DocViewContext<'_>,
    m: &acadrust::entities::MText,
    meta: EntityStyleMeta,
    anno_mat: Option<SceneMat2D>,
    accum: &mut ExtractionAccum,
) {
    accum.referenced_styles.insert(m.style.to_ascii_lowercase());
    let sfont = ctx.primary_decode_font(&m.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(ctx.doc, m.common.xdictionary_handle, sfont)
        .unwrap_or_else(|| ctx.decode_ctx.strip_mtext(&m.value, sfont));
    if txt.is_empty() {
        return;
    }
    let (ox, oy) = match anno_mat {
        Some(mat) => mat.apply(m.insertion_point.x, m.insertion_point.y),
        None => (m.insertion_point.x, m.insertion_point.y),
    };
    let (rx, ry) = ctx.rotation.rotate_xy(ox, oy);
    let (raw_cox, raw_coy) = mtext_entity_visual_center_wcs(m, &txt, &ctx.text_styles);
    let (cox, coy) = match anno_mat {
        Some(mat) => mat.apply(raw_cox, raw_coy),
        None => (raw_cox, raw_coy),
    };
    let (rcx, rcy) = ctx.rotation.rotate_xy(cox, coy);
    let vb = visual_corners_aabb_xf(
        mtext_visual_corners_2d(m, &ctx.decode_ctx),
        anno_mat.map(mat2d_to_array),
        ctx.rotation.do_rot,
        ctx.rotation.cos_a,
        ctx.rotation.sin_a,
    );
    let eff_h = match anno_mat {
        Some(mat) => m.height * mat.scale_est(),
        None => m.height,
    };
    accum.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rcx,
        cy: rcy,
        text: txt,
        etype: "MTEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(eff_h),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_top_multileader(
    ctx: &DocViewContext<'_>,
    ml: &acadrust::entities::MultiLeader,
    meta: EntityStyleMeta,
    accum: &mut ExtractionAccum,
) {
    if matches!(ml.content_type, acadrust::entities::LeaderContentType::Block) {
        return;
    }
    let txt = ctx.decode_ctx.strip_mtext(&ml.context.text_string, "");
    if txt.is_empty() {
        return;
    }
    let pt = ml.context.text_location;
    let est_w = estimate_cad_text_width(&txt, ml.context.text_height.abs().max(1e-3), 0.78);
    let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
    let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
    let cx_ocs = if left_dir && !right_dir {
        pt.x - 0.5 * est_w
    } else {
        pt.x + 0.5 * est_w
    };
    let (rx, ry) = ctx.rotation.rotate_xy(pt.x, pt.y);
    let (rcx, rcy) = ctx.rotation.rotate_xy(cx_ocs, pt.y);
    accum.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rcx,
        cy: rcy,
        text: txt,
        etype: "MULTILEADER".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(ml.context.text_height),
        handle: meta.handle,
        visual_bbox: None,
    });
}

pub(crate) fn extract_top_tolerance(
    ctx: &DocViewContext<'_>,
    tol: &acadrust::entities::Tolerance,
    meta: EntityStyleMeta,
    accum: &mut ExtractionAccum,
) {
    let txt = crate::protocol::tolerance_display(&ctx.decode_ctx, &tol.text);
    if txt.is_empty() {
        return;
    }
    let (rx, ry) = ctx
        .rotation
        .rotate_xy(tol.insertion_point.x, tol.insertion_point.y);
    accum.texts.push(TextItem {
        x: rx,
        y: ry,
        cx: rx,
        cy: ry,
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

pub(crate) fn extract_top_insert_attribs(
    ctx: &DocViewContext<'_>,
    insert_entity: &EntityType,
    ins: &Insert,
    h_hex_str: &str,
    parent_color: (u16, Option<[u8; 3]>),
    accum: &mut ExtractionAccum,
) {
    for att in &ins.attributes {
        let att_ly = DocViewContext::effective_entity_layer(&att.common.layer, &ins.common.layer, 1);
        if att.flags.invisible
            || att.common.invisible
            || !DocViewContext::effective_entity_visible(insert_entity, att_ly, &ctx.layer_states)
        {
            continue;
        }
        accum
            .referenced_styles
            .insert(att.text_style.to_ascii_lowercase());
        let txt = ctx.decode_ctx.extract_attrib_text(
            ctx.doc,
            att,
            ctx.primary_decode_font(&att.text_style),
        );
        if txt.is_empty() {
            continue;
        }
        let (ox, oy) = attrib_anchor_xy(att);
        let (rx, ry) = ctx.rotation.rotate_xy(ox, oy);
        let att_h = if !att.common.handle.is_null() {
            format!("{:X}", att.common.handle.value())
        } else {
            h_hex_str.to_string()
        };
        let vb = visual_corners_aabb_xf(
            attrib_visual_corners_2d(att, &ctx.decode_ctx),
            None,
            ctx.rotation.do_rot,
            ctx.rotation.cos_a,
            ctx.rotation.sin_a,
        );
        let (att_aci, att_rgb) = DocViewContext::resolve_effective_entity_color(
            att.common.color,
            att_ly,
            &ctx.layer_states,
            parent_color,
        );
        accum.texts.push(TextItem {
            x: rx,
            y: ry,
            cx: rx,
            cy: ry,
            text: txt,
            etype: "ATTRIB".to_string(),
            layer: att_ly.to_owned(),
            aci: att_aci,
            rgb: att_rgb,
            height: norm_coord(att.height),
            handle: Some(att_h),
            visual_bbox: vb,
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
    h_hex_str: &str,
    accum: &mut ExtractionAccum,
) {
    let decoded_tarch =
        crate::protocol::decode_single_tarch_dxf_entity_scaled(e, ctx.doc.header.dim_scale);
    if let Some(dec) = decoded_tarch.as_ref() {
        if matches!(dec.kind, crate::protocol::TarchEntityKind::Text) {
            if let (Some(center), Some(txt), Some(height)) =
                (dec.center, dec.label.as_ref(), dec.height)
            {
                let txt = txt.trim().to_string();
                if !txt.is_empty() && height.is_finite() && height > 0.0 {
                    let (rx, ry) = ctx.rotation.rotate_xy(center[0], center[1]);
                    let est_w = estimate_cad_text_width(&txt, height.abs().max(1e-3), 0.85);
                    accum.texts.push(TextItem {
                        x: rx,
                        y: ry,
                        cx: rx + 0.5 * est_w,
                        cy: ry,
                        text: txt,
                        etype: dec.dxf_class.clone(),
                        layer: meta.layer.clone(),
                        aci: meta.aci,
                        rgb: meta.rgb,
                        height: norm_coord(height),
                        handle: Some(h_hex_str.to_string()),
                        visual_bbox: None,
                    });
                }
            }
        }
        return;
    }

    let is_opaque_proxy = match e {
        EntityType::Unknown(_) => true,
        EntityType::Extended(ext) => {
            matches!(ext.data, acadrust::entities::ExtendedEntityData::Proxy(_))
        }
        _ => false,
    };
    if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &ctx.decode_ctx) {
        if !pf.is_placeholder && (!pf.texts.is_empty() || !pf.polylines.is_empty()) {
            if is_opaque_proxy {
                accum.proxy_fallback_extracted_count += 1;
            }
            let p_etype = proxy_text_etype(&pf.class_name);
            for (tx, ty, th, raw_txt) in pf.texts {
                let txt = ctx.decode_ctx.strip_mtext(&raw_txt, "");
                if txt.is_empty() || !tx.is_finite() || !ty.is_finite() {
                    continue;
                }
                if ctx.proxy_banners.is_proxy_banner(&txt, &pf.class_name) {
                    accum.proxy_banners_filtered += 1;
                    continue;
                }
                let (rx, ry) = ctx.rotation.rotate_xy(tx, ty);
                accum.texts.push(TextItem {
                    x: rx,
                    y: ry,
                    cx: rx,
                    cy: ry,
                    text: txt,
                    etype: p_etype.to_string(),
                    layer: meta.layer.clone(),
                    aci: meta.aci,
                    rgb: meta.rgb,
                    height: norm_coord(th.abs()),
                    handle: Some(h_hex_str.to_string()),
                    visual_bbox: None,
                });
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

pub(crate) fn extract_paperspace_text(
    ctx: &DocViewContext<'_>,
    t: &acadrust::entities::Text,
    meta: EntityStyleMeta,
    ps_styles: &mut HashSet<String>,
    ps_texts: &mut Vec<TextItem>,
) {
    ps_styles.insert(t.style.to_ascii_lowercase());
    let sfont = ctx.primary_decode_font(&t.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(ctx.doc, t.common.xdictionary_handle, sfont)
        .unwrap_or_else(|| ctx.decode_ctx.decode_text(&t.value, sfont))
        .trim()
        .to_string();
    if txt.is_empty() {
        return;
    }
    let (ox, oy) = text_anchor_ocs(t);
    let (cox, coy) = text_entity_visual_center_ocs(t, &txt, &ctx.text_styles);
    let rot = Rotation2D::identity();
    let vb = visual_corners_aabb_xf(
        text_visual_corners_2d(t, &ctx.decode_ctx),
        None,
        rot.do_rot,
        rot.cos_a,
        rot.sin_a,
    );
    ps_texts.push(TextItem {
        x: norm_coord(ox),
        y: norm_coord(oy),
        cx: cox,
        cy: coy,
        text: txt,
        etype: "TEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(t.height),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_paperspace_mtext(
    ctx: &DocViewContext<'_>,
    m: &acadrust::entities::MText,
    meta: EntityStyleMeta,
    ps_styles: &mut HashSet<String>,
    ps_texts: &mut Vec<TextItem>,
) {
    ps_styles.insert(m.style.to_ascii_lowercase());
    let sfont = ctx.primary_decode_font(&m.style);
    let txt = ctx
        .decode_ctx
        .resolve_entity_field_text(ctx.doc, m.common.xdictionary_handle, sfont)
        .unwrap_or_else(|| ctx.decode_ctx.strip_mtext(&m.value, sfont));
    if txt.is_empty() {
        return;
    }
    let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, &ctx.text_styles);
    let rot = Rotation2D::identity();
    let vb = visual_corners_aabb_xf(
        mtext_visual_corners_2d(m, &ctx.decode_ctx),
        None,
        rot.do_rot,
        rot.cos_a,
        rot.sin_a,
    );
    ps_texts.push(TextItem {
        x: norm_coord(m.insertion_point.x),
        y: norm_coord(m.insertion_point.y),
        cx: cox,
        cy: coy,
        text: txt,
        etype: "MTEXT".to_string(),
        layer: meta.layer,
        aci: meta.aci,
        rgb: meta.rgb,
        height: norm_coord(m.height),
        handle: meta.handle,
        visual_bbox: vb,
    });
}

pub(crate) fn extract_paperspace_insert_attribs(
    ctx: &DocViewContext<'_>,
    insert_entity: &EntityType,
    ins: &Insert,
    ph_hex: &str,
    parent_color: (u16, Option<[u8; 3]>),
    ps_styles: &mut HashSet<String>,
    ps_texts: &mut Vec<TextItem>,
) {
    let rot = Rotation2D::identity();
    for att in &ins.attributes {
        let att_ly = DocViewContext::effective_entity_layer(&att.common.layer, &ins.common.layer, 1);
        if att.flags.invisible
            || att.common.invisible
            || !DocViewContext::effective_entity_visible(insert_entity, att_ly, &ctx.layer_states)
        {
            continue;
        }
        ps_styles.insert(att.text_style.to_ascii_lowercase());
        let txt = ctx.decode_ctx.extract_attrib_text(
            ctx.doc,
            att,
            ctx.primary_decode_font(&att.text_style),
        );
        if txt.is_empty() {
            continue;
        }
        let (ox, oy) = attrib_anchor_xy(att);
        let vb = visual_corners_aabb_xf(
            attrib_visual_corners_2d(att, &ctx.decode_ctx),
            None,
            rot.do_rot,
            rot.cos_a,
            rot.sin_a,
        );
        let (att_aci, att_rgb) = DocViewContext::resolve_effective_entity_color(
            att.common.color,
            att_ly,
            &ctx.layer_states,
            parent_color,
        );
        ps_texts.push(TextItem {
            x: norm_coord(ox),
            y: norm_coord(oy),
            cx: ox,
            cy: oy,
            text: txt,
            etype: "ATTRIB".to_string(),
            layer: att_ly.to_owned(),
            aci: att_aci,
            rgb: att_rgb,
            height: norm_coord(att.height),
            handle: Some(ph_hex.to_string()),
            visual_bbox: vb,
        });
    }
}
