//! The one admission rule for proxy annotation text.
//!
//! Render (`labels-json`), inspect and scene IR all decide from this rule whether a
//! proxy carries real annotation text. When it carries none, every consumer falls back
//! to the decoded label, so the three outputs agree on extreme input.

use super::ProxyFallback;
use crate::decode_ctx::DocDecodeCtx;
use crate::scene_ir::{ProxyBannerRegistry, SceneMat2D};

/// Below this a length or scale counts as zero.
const DEGENERATE_LEN: f64 = 1e-12;
/// Height synthesized from the proxy extent when the stream gives the text none.
const SYNTH_HEIGHT_OF_EXTENT: f64 = 0.15;
/// A proxy text never stands taller than this share of the proxy extent.
const MAX_HEIGHT_OF_EXTENT: f64 = 0.25;

/// Whether a proxy text is an application stub label drawn next to real strokes.
pub fn should_skip_proxy_stub_text(trimmed: &str, is_placeholder: bool, has_polylines: bool) -> bool {
    !is_placeholder
        && has_polylines
        && (trimmed.contains("(Aec") || trimmed.contains("Proxy") || trimmed.contains("AcDb"))
}

/// World height of a proxy text, capped by the proxy extent height `bbox_h` (world units).
pub fn cap_proxy_text_height(th: f64, scale_est: f64, bbox_h: Option<f64>) -> f64 {
    let extent = bbox_h.filter(|bh| bh.is_finite() && *bh > DEGENERATE_LEN);
    let raw = if th.is_finite() && th.abs() > DEGENERATE_LEN {
        th.abs() * scale_est
    } else {
        extent.map_or(0.0, |bh| bh * SYNTH_HEIGHT_OF_EXTENT)
    };
    extent.map_or(raw, |bh| raw.min(bh * MAX_HEIGHT_OF_EXTENT))
}

/// One proxy annotation placed in world space.
#[derive(Debug, Clone, PartialEq)]
pub struct ProxyAnnotation {
    /// Position in [`ProxyFallback::texts`], so sub ids and raw text stay addressable.
    pub index: usize,
    /// Plain text with MTEXT codes removed and outer whitespace trimmed.
    pub text: String,
    pub anchor_world: [f64; 2],
    /// Finite and positive.
    pub height_world: f64,
    /// Baseline angle after the placement transform.
    pub rotation_rad: f64,
}

/// The proxy annotations that every consumer emits.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProxyAnnotations {
    pub texts: Vec<ProxyAnnotation>,
    /// Class banners removed (inspect reports them as diagnostics).
    pub banners_filtered: usize,
}

impl ProxyFallback {
    /// Place the real annotation texts of this proxy with `mat`.
    ///
    /// A text is dropped when it is empty, a class banner, an application stub,
    /// or when its anchor, height or angle is not usable (non-finite or zero height).
    pub fn annotations(
        &self,
        mat: &SceneMat2D,
        decode: &DocDecodeCtx,
        banners: &ProxyBannerRegistry,
    ) -> ProxyAnnotations {
        let mut out = ProxyAnnotations::default();
        if self.is_placeholder {
            return out;
        }
        let scale = mat.scale_est();
        let extent_h = self.bounds.map(|((_, y0), (_, y1))| (y1 - y0).abs() * scale);
        let has_polylines = !self.polylines.is_empty();
        // The stream gives a 2D anchor with no baseline angle: the baseline follows the placement.
        let rotation_rad = cad_kernel::mat2d::effective_text_rotation_rad(mat, 1.0, 0.0);
        for (index, (x, y, h, raw)) in self.texts.iter().enumerate() {
            let clean = decode.strip_mtext(raw, "");
            let text = clean.trim();
            if text.is_empty() {
                continue;
            }
            if banners.is_proxy_banner(text, &self.class_name) {
                out.banners_filtered += 1;
                continue;
            }
            if should_skip_proxy_stub_text(text, self.is_placeholder, has_polylines) {
                continue;
            }
            let (wx, wy) = mat.apply(*x, *y);
            let height_world = cap_proxy_text_height(*h, scale, extent_h);
            let usable = wx.is_finite()
                && wy.is_finite()
                && height_world.is_finite()
                && height_world > 0.0
                && rotation_rad.is_finite();
            // An unusable proxy text must not suppress the decoded label.
            if !usable {
                continue;
            }
            out.texts.push(ProxyAnnotation {
                index,
                text: text.to_string(),
                anchor_world: [wx, wy],
                height_world,
                rotation_rad,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::FRAC_PI_2;

    fn fallback(texts: Vec<(f64, f64, f64, String)>, polylines: bool) -> ProxyFallback {
        ProxyFallback {
            class_name: "CUSTOM_NOTE".into(),
            polylines: if polylines { vec![vec![(0., 0.), (40., 0.)]] } else { Vec::new() },
            texts,
            bounds: Some(((0., 0.), (40., 8.))),
            is_placeholder: false,
            placeholder_label: None,
        }
    }

    fn place(pf: &ProxyFallback, mat: &SceneMat2D) -> ProxyAnnotations {
        pf.annotations(mat, &DocDecodeCtx::default_western(), &ProxyBannerRegistry::default())
    }

    fn rotation_90(tx: f64, ty: f64) -> SceneMat2D {
        SceneMat2D { a: 0., b: -1., c: 1., d: 0., tx, ty }
    }

    #[test]
    fn real_text_is_placed_rotated_and_capped() {
        let pf = fallback(vec![(10., 2., 20., r"{\C1; W1 }".into())], true);
        let out = place(&pf, &rotation_90(100., 0.));
        assert_eq!(out.texts.len(), 1);
        let ann = &out.texts[0];
        assert_eq!(ann.index, 0);
        assert_eq!(ann.text, "W1");
        assert!((ann.anchor_world[0] - 98.).abs() < 1e-10, "{ann:?}");
        assert!((ann.anchor_world[1] - 10.).abs() < 1e-10, "{ann:?}");
        assert!((ann.rotation_rad - FRAC_PI_2).abs() < 1e-10);
        // 20 tall in an 8 tall proxy: capped to a quarter of the extent.
        assert!((ann.height_world - 2.).abs() < 1e-10);
    }

    #[test]
    fn unusable_texts_are_not_annotations() {
        let pf = fallback(
            vec![
                (f64::NAN, 0., 2., "NAN_X".into()),
                (0., f64::INFINITY, 2., "INF_Y".into()),
                (1., 1., 2., "AcDbStubLabel".into()),
                (1., 1., 2., "Wall (AecArchBase)".into()),
                (1., 1., 2., "   ".into()),
                (1., 1., 2., r"{\C1;}".into()),
            ],
            true,
        );
        assert!(place(&pf, &SceneMat2D::identity()).texts.is_empty());

        // No height and a flat extent leave nothing to draw.
        let mut flat = fallback(vec![(1., 1., 0., "Z1".into())], false);
        flat.bounds = Some(((0., 1.), (40., 1.)));
        assert!(place(&flat, &SceneMat2D::identity()).texts.is_empty());
        flat.bounds = None;
        assert!(place(&flat, &SceneMat2D::identity()).texts.is_empty());

        // A collapsed placement has no usable height either.
        let ok = fallback(vec![(1., 1., 2., "W1".into())], false);
        let collapsed = SceneMat2D { a: 0., b: 0., c: 0., d: 0., tx: 0., ty: 0. };
        assert!(place(&ok, &collapsed).texts.is_empty());
        let infinite = SceneMat2D { a: f64::INFINITY, b: 0., c: 0., d: 1., tx: 0., ty: 0. };
        assert!(place(&ok, &infinite).texts.is_empty());

        let mut placeholder = ok.clone();
        placeholder.is_placeholder = true;
        assert_eq!(place(&placeholder, &SceneMat2D::identity()), ProxyAnnotations::default());
    }

    #[test]
    fn stub_words_are_real_text_without_strokes_and_heights_fall_back_to_extent() {
        let pf = fallback(
            vec![(1., 1., 0., "AcDbStubLabel".into()), (2., 2., f64::NAN, "Room 101".into())],
            false,
        );
        let out = place(&pf, &SceneMat2D::identity());
        let texts: Vec<_> = out.texts.iter().map(|a| (a.index, a.text.as_str())).collect();
        assert_eq!(texts, [(0, "AcDbStubLabel"), (1, "Room 101")]);
        // 15% of the 8 tall extent.
        assert!(out.texts.iter().all(|a| (a.height_world - 1.2).abs() < 1e-10));
    }

    #[test]
    fn height_cap_edges() {
        assert!((cap_proxy_text_height(20.0, 1.0, Some(8.0)) - 2.0).abs() < 1e-10);
        assert!((cap_proxy_text_height(0.003, 1.0, Some(0.2)) - 0.003).abs() < 1e-12);
        assert!((cap_proxy_text_height(-4.0, 0.5, None) - 2.0).abs() < 1e-12);
        assert_eq!(cap_proxy_text_height(0.0, 1.0, None), 0.0);
        assert_eq!(cap_proxy_text_height(f64::NAN, 1.0, Some(f64::NAN)), 0.0);
        assert!((cap_proxy_text_height(3.0, 1.0, Some(f64::INFINITY)) - 3.0).abs() < 1e-12);
    }
}
