//! `PDFSHX = 2` SHX vector stroke rendering with invisible searchable text overlay
//! (`opacity = 0`, zero popup comment annotations) and per-character multi-font TTF fallback.

use std::sync::Arc;

use krilla::color::rgb;
use krilla::geom::{PathBuilder, Point, Transform};
use krilla::num::NormalizedF32;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke};
use krilla::surface::Surface;
use krilla::text::{Font as KrillaFont, TextDirection};

use crate::lazy_font::LazyFont;
use crate::render::TextPlacement;
use crate::rich_ir::text_layout;
use cad_shx::ShxFontRegistry;

use super::PdfViewport;

pub(super) struct PdfFontChain<'a> {
    pub primary: Option<(&'a LazyFont, &'a KrillaFont)>,
    pub fallbacks: &'a [(Arc<LazyFont>, KrillaFont)],
}

impl<'a> PdfFontChain<'a> {
    pub(super) fn pick(&self, ch: char) -> Option<(&'a LazyFont, &'a KrillaFont)> {
        if let Some((lf, kf)) = self.primary {
            if lf.lookup_glyph_index(ch) != 0 {
                return Some((lf, kf));
            }
        }
        for (lf, kf) in self.fallbacks {
            if lf.lookup_glyph_index(ch) != 0 {
                return Some((lf.as_ref(), kf));
            }
        }
        self.primary
            .or_else(|| self.fallbacks.first().map(|(l, k)| (l.as_ref(), k)))
    }

    pub(super) fn em_per_cap_height(&self) -> f64 {
        self.primary
            .and_then(|(lf, _)| lf.cap_height_ratio())
            .or_else(|| self.fallbacks.iter().find_map(|(lf, _)| lf.cap_height_ratio()))
            .map(|r| 1.0 / r)
            .unwrap_or(text_layout::EM_PER_HEIGHT)
    }

    pub(super) fn line_width_pt(&self, text: &str, font_pt: f32) -> f32 {
        let mut w = 0.0_f64;
        for ch in text.chars() {
            let adv_em = self
                .pick(ch)
                .map(|(lf, _)| text_layout::line_advance_em(Some(lf), &ch.to_string()))
                .unwrap_or_else(|| if ch.is_ascii() { 0.56 } else { 1.0 });
            w += adv_em * f64::from(font_pt);
        }
        w as f32
    }

    pub(super) fn draw_runs(
        &self,
        surface: &mut Surface<'_>,
        pos: (f32, f32),
        font_pt: f32,
        text: &str,
    ) {
        let (mut cur_x, y) = pos;
        let space_adv = font_pt * 0.56;
        let bytes = text.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            let mut sp = 0usize;
            while idx + sp < bytes.len() && bytes[idx + sp] == b' ' {
                sp += 1;
            }
            if sp >= 2 {
                if let Some((lf, kf)) = self.pick(' ') {
                    let step = (lf.advance_width(' ', 1.0).max(0.56)) * font_pt;
                    for _ in 0..sp {
                        surface.draw_text(
                            Point::from_xy(cur_x, y),
                            kf.clone(),
                            font_pt,
                            " ",
                            false,
                            TextDirection::Auto,
                        );
                        cur_x += step;
                    }
                } else {
                    cur_x += (sp as f32) * space_adv;
                }
                idx += sp;
                continue;
            }
            let seg_start = idx;
            while idx < bytes.len() {
                if bytes[idx] == b' ' && idx + 1 < bytes.len() && bytes[idx + 1] == b' ' {
                    break;
                }
                idx += text[idx..].chars().next().map_or(1, char::len_utf8);
            }
            let seg = &text[seg_start..idx];
            if seg.is_empty() {
                continue;
            }
            let mut run_start = 0usize;
            let mut cur_font: Option<(*const LazyFont, &LazyFont, &KrillaFont)> = None;
            for (b_idx, ch) in seg.char_indices() {
                let picked = self.pick(ch).map(|(l, k)| (l as *const LazyFont, l, k));
                let changed = match (&cur_font, &picked) {
                    (Some((p0, _, _)), Some((p1, _, _))) => p0 != p1,
                    (None, None) => false,
                    _ => true,
                };
                if changed {
                    if let Some((_, lf, kf)) = cur_font {
                        let sub = &seg[run_start..b_idx];
                        if !sub.is_empty() {
                            surface.draw_text(
                                Point::from_xy(cur_x, y),
                                kf.clone(),
                                font_pt,
                                sub,
                                false,
                                TextDirection::Auto,
                            );
                            cur_x += (text_layout::line_advance_em(Some(lf), sub)
                                * f64::from(font_pt)) as f32;
                        }
                    }
                    run_start = b_idx;
                    cur_font = picked;
                }
            }
            if let Some((_, lf, kf)) = cur_font {
                let sub = &seg[run_start..];
                if !sub.is_empty() {
                    surface.draw_text(
                        Point::from_xy(cur_x, y),
                        kf.clone(),
                        font_pt,
                        sub,
                        false,
                        TextDirection::Auto,
                    );
                    cur_x += (text_layout::line_advance_em(Some(lf), sub) * f64::from(font_pt))
                        as f32;
                }
            }
        }
    }
}

pub(super) struct ShxPdfCtx<'a> {
    pub shx_reg: &'a ShxFontRegistry,
    pub chain: &'a PdfFontChain<'a>,
    pub vp: PdfViewport,
    pub rgb_col: (u8, u8, u8),
    pub stroke_w_pt: f32,
    /// Applies to painted strokes and fallback spans. Keep the search overlay invisible.
    pub opacity: NormalizedF32,
    /// Text outside its own clip chain is skipped whole, invisible overlay included (#1426).
    pub text_clip: &'a crate::render::ClipChainCuller<'a, PdfViewport>,
    pub clip_id: Option<u32>,
}

fn emit_shx_strokes(
    surface: &mut Surface<'_>,
    hybrid: &cad_shx::ShxHybridLayout,
    placement: &TextPlacement<'_>,
    ctx: &ShxPdfCtx<'_>,
) {
    let h_abs = placement.height_world.abs();
    let [wx, wy] = placement.anchor_world;
    let dx = -hybrid.total_width * f64::from(placement.align_x);
    let dy = -h_abs * f64::from(placement.align_y);
    let (sr, cr) = placement.rot_rad.sin_cos();
    let mut pb = PathBuilder::new();
    let mut any_stroke = false;
    for poly in &hybrid.polylines {
        if poly.len() < 2 {
            continue;
        }
        let raw: Vec<(f64, f64)> = poly
            .iter()
            .map(|&(lx, ly)| {
                let rx = lx + dx;
                let ry = ly + dy;
                ctx.vp
                    .world_to_pt_f64(wx + rx * cr - ry * sr, wy + rx * sr + ry * cr)
            })
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .collect();
        if raw.len() >= 2 {
            ctx.vp.stroke_points(&raw).add(&mut pb, &raw);
            any_stroke = true;
        }
    }
    if placement.underlined && hybrid.total_width > 1e-6 {
        let uy = dy - h_abs * 0.14;
        let u0 = ctx.vp.world_to_pt_f64(wx + dx * cr - uy * sr, wy + dx * sr + uy * cr);
        let ux1 = dx + hybrid.total_width;
        let u1 = ctx.vp.world_to_pt_f64(wx + ux1 * cr - uy * sr, wy + ux1 * sr + uy * cr);
        if u0.0.is_finite() && u0.1.is_finite() && u1.0.is_finite() && u1.1.is_finite() {
            let seg = [u0, u1];
            ctx.vp.stroke_points(&seg).add(&mut pb, &seg);
            any_stroke = true;
        }
    }
    if any_stroke {
        if let Some(path) = pb.finish() {
            surface.set_fill(None);
            surface.set_stroke(Some(Stroke {
                paint: rgb::Color::new(ctx.rgb_col.0, ctx.rgb_col.1, ctx.rgb_col.2).into(),
                width: ctx.stroke_w_pt,
                miter_limit: 4.0,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                opacity: ctx.opacity,
                dash: None,
            }));
            surface.draw_path(&path);
        }
    }
}

/// Draw an SHX text primitive using `PDFSHX = 2`:
/// 1. Native crisp single-stroke SHX vector geometry for covered glyphs.
/// 2. Visible multi-font TTF fallback spans for characters absent from SHX.
/// 3. Zero-opacity (`ca = 0`) invisible text overlay matching the stroke bounding width so
///    viewers and `pdftotext` search/copy cleanly without generating popup comment annotations.
///
/// Returns `None` when this is not SHX text, `Some(false)` when it is SHX text whose
/// bounds miss the page or its own clip chain (nothing is written), and `Some(true)` once drawn.
pub(super) fn try_emit_pdfshx2(
    surface: &mut Surface<'_>,
    placement: &TextPlacement<'_>,
    cleaned: &str,
    ctx: &ShxPdfCtx<'_>,
) -> Option<bool> {
    if placement.primary_font.is_empty() && placement.big_font.is_empty() {
        return None;
    }
    let h_abs = placement.height_world.abs();
    let em_per_cap = ctx.chain.em_per_cap_height();
    let Some(hybrid) = ctx.shx_reg.layout_shx_hybrid(
        cleaned,
        (placement.primary_font, placement.big_font),
        (h_abs, placement.width_factor),
        |ch, h, wf| {
            let em = (h * em_per_cap) as f32;
            ctx.chain
                .pick(ch)
                .map(|(lf, _)| (lf.advance_width(ch, em) * (wf as f32)) as f64)
                .unwrap_or(if ch.is_ascii() { 0.6 * h * wf } else { h * wf })
        },
    ) else {
        return None;
    };

    let [wx, wy] = placement.anchor_world;
    let dx = -hybrid.total_width * f64::from(placement.align_x);
    let dy = -h_abs * f64::from(placement.align_y);
    let (sr, cr) = placement.rot_rad.sin_cos();
    let font_pt = (h_abs * ctx.vp.scale * em_per_cap) as f32;
    let total_rot = if ctx.vp.do_rot {
        placement.rot_rad + ctx.vp.sin_a.atan2(ctx.vp.cos_a)
    } else {
        placement.rot_rad
    };
    let deg_y_down = -(total_rot.to_degrees() as f32);
    let needs_rot = deg_y_down.abs() > 0.5;
    let wf = text_layout::horizontal_scale(placement.width_factor);

    // Same conservative run bounds as the TTF path; the laid-out width already carries `wf`.
    let (ax, ay) = ctx.vp.world_to_pt_f64(wx, wy);
    let run = text_layout::run_bounds(
        (ax as f32, ay as f32),
        (hybrid.total_width * ctx.vp.scale) as f32,
        font_pt,
        (placement.align_x, placement.align_y),
        if needs_rot { deg_y_down } else { 0. },
        font_pt * wf.max(1.),
    );
    if !ctx.vp.keeps_text_run(ctx.text_clip, run, ctx.clip_id) {
        return Some(false);
    }

    emit_shx_strokes(surface, &hybrid, placement, ctx);

    // Draw visible TTF fallback runs for characters missing from SHX fonts.
    if font_pt > 0.0 && font_pt.is_finite() && ctx.chain.pick('A').is_some() {
        surface.set_stroke(None);
        surface.set_fill(Some(Fill {
            paint: rgb::Color::new(ctx.rgb_col.0, ctx.rgb_col.1, ctx.rgb_col.2).into(),
            opacity: ctx.opacity,
            rule: FillRule::NonZero,
        }));
        for span in &hybrid.fallback_spans {
            let rx = dx + span.x_offset;
            let (sx, sy) = ctx
                .vp
                .world_to_pt_f64(wx + rx * cr - dy * sr, wy + rx * sr + dy * cr);
            let (sx, sy) = (sx as f32, sy as f32);
            if needs_rot {
                surface.push_transform(&Transform::from_rotate_at(deg_y_down, sx, sy));
            }
            if (wf - 1.0).abs() > f32::EPSILON {
                surface.push_transform(&Transform::from_row(wf, 0.0, 0.0, 1.0, sx * (1.0 - wf), 0.0));
            }
            ctx.chain.draw_runs(surface, (sx, sy), font_pt, &span.text);
            if (wf - 1.0).abs() > f32::EPSILON {
                surface.pop();
            }
            if needs_rot {
                surface.pop();
            }
        }

        // PDFSHX = 2 invisible searchable text overlay (opacity = 0, exact stroke baseline origin).
        if !hybrid.shx_spans.is_empty() {
            surface.set_stroke(None);
            surface.set_fill(Some(Fill {
                paint: rgb::Color::new(ctx.rgb_col.0, ctx.rgb_col.1, ctx.rgb_col.2).into(),
                opacity: NormalizedF32::ZERO,
                rule: FillRule::NonZero,
            }));
            for span in &hybrid.shx_spans {
                let lw_est = ctx.chain.line_width_pt(&span.text, font_pt);
                if lw_est <= 1e-3 {
                    continue;
                }
                let rx = dx + span.x_offset;
                let (bx, by) = ctx
                    .vp
                    .world_to_pt_f64(wx + rx * cr - dy * sr, wy + rx * sr + dy * cr);
                let (bx, by) = (bx as f32, by as f32);
                let span_w_pt = (span.width * ctx.vp.scale) as f32;
                let wf_inv = (span_w_pt / lw_est).clamp(0.25, 4.0);
                if needs_rot {
                    surface.push_transform(&Transform::from_rotate_at(deg_y_down, bx, by));
                }
                if (wf_inv - 1.0).abs() > 1e-3 {
                    surface.push_transform(&Transform::from_row(
                        wf_inv,
                        0.0,
                        0.0,
                        1.0,
                        bx * (1.0 - wf_inv),
                        0.0,
                    ));
                }
                ctx.chain.draw_runs(surface, (bx, by), font_pt, &span.text);
                if (wf_inv - 1.0).abs() > 1e-3 {
                    surface.pop();
                }
                if needs_rot {
                    surface.pop();
                }
            }
        }
    }
    Some(true)
}
