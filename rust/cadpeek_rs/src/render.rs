//! Pure-Rust headless 2D CAD rasterizer (`tiny-skia` + `fontdue` + `jpeg-encoder`).
//!
//! Zero C/C++ library dependencies -> 100% ABI-safe inside CPython alongside PyMuPDF/GEOS/NumPy.
//! Includes real-time 255-ACI WCAG light/dark contrast LUT (zero document mutation),
//! viewport culling, sub-pixel LOD, recursive INSERT/DIMENSION/TABLE rendering, and CJK text.

use crate::ctb::{parse_ctb_file, CtbMap};
use crate::hatch_table::{
    build_var_width_quads, extract_mtext_inline_aci, fit_table_cell_lines,
    generate_hatch_pattern_segments, MergedTableLayout,
};
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline, compute_block_bboxes,
    compute_smart_bbox_rs, decode_cad_text_rs, decode_cad_text_with_font_rs, detect_ucs_deg,
    entity_bbox_rotated_indexed, entity_is_visible, expand_insert_boxes_for_smart_bbox,
    format_dim_override_text, is_finite_box, ocs_xy, parse_mtext_leading_hw,
    resolve_active_layout, resolve_insert_xclip_wcs, resolve_insert_xclip_wcs_indexed,
    resolve_style_wf_h,
    resolve_table_cell_text, rot_xy, strip_mtext_formatting, text_anchor_ocs, LayerState,
    ProbeInfo, XClipMap,
};
use acadrust::entities::attribute_definition::{HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign};
use acadrust::entities::hatch::{BoundaryEdge, HatchStyleType};
use acadrust::entities::mtext::AttachmentPoint;
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::types::Transparency;
use acadrust::{CadDocument, Color, EntityType, Handle, LineWeight};
use fontdue::{Font, FontSettings, Metrics};
use jpeg_encoder::{ColorType, Encoder};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use tiny_skia::{
    Color as SkColor, FillRule, LineCap, LineJoin, Mask, Paint, PathBuilder, Pixmap, Rect, Stroke,
    StrokeDash, Transform,
};

// ---------------------------------------------------------------------------
// Global CJK Font cache + Single-slot immutable CadDocument cache
// ---------------------------------------------------------------------------
static FONT_CACHE: OnceLock<Mutex<HashMap<String, Arc<Font>>>> = OnceLock::new();
static SHX_REGISTRY_CACHE: OnceLock<Mutex<HashMap<String, Arc<crate::shx_font::ShxFontRegistry>>>> =
    OnceLock::new();

pub(crate) fn cached_shx_registry(extra_dir: Option<&Path>) -> Arc<crate::shx_font::ShxFontRegistry> {
    let env_key = std::env::var("CADPEEK_SHX_DIR").unwrap_or_default();
    let extra_key = extra_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cache_key = format!("{env_key}|{extra_key}");
    let map = SHX_REGISTRY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = map.lock() {
        if let Some(reg) = guard.get(&cache_key) {
            return Arc::clone(reg);
        }
    }
    let reg = Arc::new(match extra_dir {
        Some(dir) => crate::shx_font::ShxFontRegistry::with_dirs([dir]),
        None => crate::shx_font::ShxFontRegistry::new(),
    });
    if let Ok(mut guard) = map.lock() {
        guard.insert(cache_key, Arc::clone(&reg));
    }
    reg
}

pub(crate) fn build_text_style_font_map(doc: &CadDocument) -> HashMap<String, (String, String)> {
    let mut m = HashMap::with_capacity(doc.text_styles.len());
    for ts in doc.text_styles.iter() {
        m.insert(
            ts.name.to_ascii_lowercase(),
            (ts.font_file.clone(), ts.big_font_file.clone()),
        );
    }
    m
}

pub fn clear_rust_doc_cache() {
    crate::clear_cad_doc_cache();
}

pub fn load_cached_doc(path: &Path) -> Result<(Arc<CadDocument>, ProbeInfo, bool), String> {
    let key_path = path.to_string_lossy();
    let (cached, hit) = crate::load_cad_doc_cached_with_hit(&key_path)?;
    Ok((Arc::clone(&cached.doc), cached.probe.clone(), hit))
}

pub(crate) fn load_font(font_path: Option<&str>) -> Option<Arc<Font>> {
    let candidates: Vec<String> = if let Some(p) = font_path {
        vec![
            p.to_string(),
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".to_string(),
            "/usr/share/fonts/truetype/arphic/uming.ttc".to_string(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".to_string(),
        ]
    } else {
        vec![
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".to_string(),
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc".to_string(),
            "/usr/share/fonts/truetype/arphic/uming.ttc".to_string(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".to_string(),
        ]
    };

    let cache = FONT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    for cand in candidates {
        if let Ok(g) = cache.lock() {
            if let Some(f) = g.get(&cand) {
                return Some(Arc::clone(f));
            }
        }
        let p = Path::new(&cand);
        if !p.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(p) else { continue };
        // In NotoSansCJK-Regular.ttc, collection_index 2 is Simplified Chinese (SC), fallback to 0
        let idx = if cand.contains("NotoSansCJK") { 2 } else { 0 };
        let font_res = Font::from_bytes(
            bytes.as_slice(),
            FontSettings {
                collection_index: idx,
                scale: 40.0,
                ..FontSettings::default()
            },
        )
        .or_else(|_| {
            Font::from_bytes(
                bytes.as_slice(),
                FontSettings {
                    collection_index: 0,
                    scale: 40.0,
                    ..FontSettings::default()
                },
            )
        });
        if let Ok(font) = font_res {
            let arc = Arc::new(font);
            if let Ok(mut g) = cache.lock() {
                g.insert(cand, Arc::clone(&arc));
            }
            return Some(arc);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// WCAG 255-ACI & TrueColor Real-Time Contrast LUT (zero doc mutation!)
// ---------------------------------------------------------------------------
fn rel_lum(r: u8, g: u8, b: u8) -> f64 {
    let lin = |ch: u8| {
        let s = (ch as f64) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// Gentle light-theme stroke adjustment: preserves intentional CAD light-grays
/// (ACI 8/9/250..254 & neutral RGB grays) and true chromatic hues, only gently toning
/// unreadable near-white or neon yellow/cyan strokes so hairlines stay authentically light.
fn light_stroke_adjust(rgb: (u8, u8, u8), aci_opt: Option<u8>) -> (u8, u8, u8) {
    if let Some(aci) = aci_opt {
        match aci {
            7 | 255 => return (22, 27, 34),
            8 => return (128, 128, 128),
            9 => return (168, 168, 168),
            250 => return (58, 58, 58),
            251 => return (96, 96, 96),
            252 => return (136, 136, 136),
            253 => return (172, 172, 172),
            254 => return (196, 196, 196),
            _ => {}
        }
    }
    let max_c = rgb.0.max(rgb.1).max(rgb.2);
    let min_c = rgb.0.min(rgb.1).min(rgb.2);
    let lum = rel_lum(rgb.0, rgb.1, rgb.2);
    // Neutral / near-gray RGB: keep light gray intact, only cap pure white so it stays visible
    if max_c - min_c <= 22 {
        if min_c >= 242 {
            return (22, 27, 34);
        }
        if lum > 0.72 {
            let f = 0.82;
            return (
                ((rgb.0 as f64) * f).round().clamp(0.0, 210.0) as u8,
                ((rgb.1 as f64) * f).round().clamp(0.0, 210.0) as u8,
                ((rgb.2 as f64) * f).round().clamp(0.0, 210.0) as u8,
            );
        }
        return rgb;
    }
    // Chromatic stroke: leave normal colors untouched; only gently tone neon yellow/cyan (lum > 0.62)
    if lum <= 0.62 {
        return rgb;
    }
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    for _ in 0..8 {
        let mid = 0.5 * (lo + hi);
        let r = ((rgb.0 as f64) * mid).round() as u8;
        let g = ((rgb.1 as f64) * mid).round() as u8;
        let b = ((rgb.2 as f64) * mid).round() as u8;
        if rel_lum(r, g, b) <= 0.56 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (
        ((rgb.0 as f64) * lo).round().clamp(0.0, 255.0) as u8,
        ((rgb.1 as f64) * lo).round().clamp(0.0, 255.0) as u8,
        ((rgb.2 as f64) * lo).round().clamp(0.0, 255.0) as u8,
    )
}

#[inline]
pub(crate) fn transparency_to_alpha_u8(t: Transparency) -> u8 {
    match t {
        Transparency::Explicit(val) => 255u8.saturating_sub(val).max(16),
        _ => 255,
    }
}

#[inline]
pub(crate) fn transparency_to_alpha_f32(t: Transparency) -> f32 {
    (transparency_to_alpha_u8(t) as f32) / 255.0
}

fn wcag_brighten(rgb: (u8, u8, u8)) -> (u8, u8, u8) {
    let lum = rel_lum(rgb.0, rgb.1, rgb.2);
    let contrast = (lum + 0.05) / 0.05;
    if lum >= 0.16 && contrast >= 3.5 {
        return rgb;
    }
    if rgb.0.max(rgb.1).max(rgb.2) < 16 {
        return (232, 236, 242);
    }
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let r = ((rgb.0 as f64) + (255.0 - rgb.0 as f64) * mid).round() as u8;
        let g = ((rgb.1 as f64) + (255.0 - rgb.1 as f64) * mid).round() as u8;
        let b = ((rgb.2 as f64) + (255.0 - rgb.2 as f64) * mid).round() as u8;
        let l = rel_lum(r, g, b);
        if l >= 0.16 && ((l + 0.05) / 0.05) >= 3.5 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    (
        ((rgb.0 as f64) + (255.0 - rgb.0 as f64) * hi).round().clamp(0.0, 255.0) as u8,
        ((rgb.1 as f64) + (255.0 - rgb.1 as f64) * hi).round().clamp(0.0, 255.0) as u8,
        ((rgb.2 as f64) + (255.0 - rgb.2 as f64) * hi).round().clamp(0.0, 255.0) as u8,
    )
}

pub fn load_font_bytes(font_path: Option<&str>) -> Option<(Vec<u8>, u32)> {
    let mut candidates: Vec<String> = Vec::with_capacity(24);
    if let Some(p) = font_path {
        if !p.is_empty() {
            candidates.push(p.to_string());
        }
    }
    for env_k in ["MAIYULAO_CAD_FONT", "CADPEEK_CJK_FONT"] {
        if let Ok(v) = std::env::var(env_k) {
            if !v.is_empty() {
                candidates.push(v);
            }
        }
    }
    // Cross-platform native CJK & Latin fallback font paths: Linux, macOS, Windows, Android
    for p in [
        // Linux (Ubuntu/Debian/Arch/Fedora/Alpine)
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/arphic/uming.ttc",
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/Library/Fonts/Arial Unicode.ttf",
        // Windows
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
        "C:\\Windows\\Fonts\\Deng.ttf",
        // Android
        "/system/fonts/NotoSansCJK-Regular.ttc",
        "/system/fonts/NotoSansSC-Regular.otf",
        "/system/fonts/DroidSansFallback.ttf",
        // Latin fallbacks
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/system/fonts/Roboto-Regular.ttf",
    ] {
        candidates.push(p.to_string());
    }
    for cand in candidates {
        let p = Path::new(&cand);
        if !p.is_file() {
            continue;
        }
        if let Ok(bytes) = fs::read(p) {
            if !bytes.is_empty() {
                let idx = if cand.contains("NotoSansCJK") { 2 } else { 0 };
                return Some((bytes, idx));
            }
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThemeMode {
    Light,
    Dark,
    Bw,
}

pub(crate) struct PaletteLut {
    pub(crate) theme: ThemeMode,
    aci_rgb: [(u8, u8, u8); 256],
    aci_fill_rgb: [(u8, u8, u8); 256],
    aci_lw_mul: [f32; 256],
}

impl PaletteLut {
    #[allow(dead_code)]
    pub(crate) fn new(theme: ThemeMode) -> Self {
        Self::new_with_ctb(theme, None)
    }

    pub(crate) fn new_with_ctb(theme: ThemeMode, ctb: Option<&CtbMap>) -> Self {
        let mut lut = [(22, 27, 34); 256];
        let mut fill_lut = [(22, 27, 34); 256];
        let mut lw_mul = [1.0f32; 256];
        for i in 1u8..=255 {
            let mut raw = Color::Index(i).rgb().unwrap_or((255, 255, 255));
            let mut forced_rgb = false;
            if let Some(map) = ctb {
                if let Some(st) = map.get(&(i as u16)) {
                    if let Some(c_rgb) = st.rgb {
                        raw = c_rgb;
                        forced_rgb = true;
                    }
                    if st.grayscale {
                        let g = (0.299 * (raw.0 as f64) + 0.587 * (raw.1 as f64) + 0.114 * (raw.2 as f64)).round() as u8;
                        raw = (g, g, g);
                    }
                    if st.screen < 100 {
                        let bg = if theme == ThemeMode::Dark { 0.0 } else { 255.0 };
                        let s = (st.screen as f64) / 100.0;
                        raw = (
                            ((raw.0 as f64) * s + bg * (1.0 - s)).round() as u8,
                            ((raw.1 as f64) * s + bg * (1.0 - s)).round() as u8,
                            ((raw.2 as f64) * s + bg * (1.0 - s)).round() as u8,
                        );
                    }
                    if let Some(mm) = st.lineweight_mm {
                        lw_mul[i as usize] = (mm / 0.25).clamp(0.55, 3.2);
                    }
                }
            }
            lut[i as usize] = match theme {
                ThemeMode::Bw => (22, 27, 34),
                ThemeMode::Light => {
                    if forced_rgb {
                        raw
                    } else {
                        light_stroke_adjust(raw, Some(i))
                    }
                }
                ThemeMode::Dark => {
                    if !forced_rgb && (i == 7 || i == 250) {
                        (232, 236, 242)
                    } else {
                        wcag_brighten(raw)
                    }
                }
            };
            // Solid fills keep true CAD colors (only invert foreground ACI 7 on light / dark)
            fill_lut[i as usize] = match theme {
                ThemeMode::Bw => {
                    let g = (0.299 * (raw.0 as f64) + 0.587 * (raw.1 as f64) + 0.114 * (raw.2 as f64)).round() as u8;
                    if i == 7 { (22, 27, 34) } else { (g, g, g) }
                }
                ThemeMode::Light => {
                    if !forced_rgb && i == 7 {
                        (22, 27, 34)
                    } else {
                        raw
                    }
                }
                ThemeMode::Dark => {
                    if !forced_rgb && i == 7 {
                        (232, 236, 242)
                    } else {
                        raw
                    }
                }
            };
        }
        lut[0] = match theme {
            ThemeMode::Dark => (232, 236, 242),
            _ => (22, 27, 34),
        };
        fill_lut[0] = lut[0];
        Self { theme, aci_rgb: lut, aci_fill_rgb: fill_lut, aci_lw_mul: lw_mul }
    }

    pub(crate) fn resolve(
        &self,
        color: Color,
        layer: &str,
        layer_states: &HashMap<String, LayerState>,
        parent_rgb: (u8, u8, u8),
    ) -> (u8, u8, u8) {
        if self.theme == ThemeMode::Bw {
            return (22, 27, 34);
        }
        match color {
            Color::ByBlock => parent_rgb,
            Color::ByLayer | Color::None => {
                let aci = layer_states
                    .get(&layer.to_ascii_lowercase())
                    .map(|ls| ls.aci)
                    .unwrap_or(7)
                    .min(255) as usize;
                self.aci_rgb[aci]
            }
            Color::Index(idx) => self.aci_rgb[idx as usize],
            Color::Rgb { r, g, b } => match self.theme {
                ThemeMode::Light => light_stroke_adjust((r, g, b), None),
                ThemeMode::Dark => wcag_brighten((r, g, b)),
                ThemeMode::Bw => (22, 27, 34),
            },
        }
    }

    /// Resolve fill color for SOLID / GRADIENT hatches preserving authentic CAD true colors
    /// (e.g. off-white `#ecece7` walls and olive `#61993b` grass on `canteen.dwg`).
    pub(crate) fn resolve_fill(
        &self,
        color: Color,
        layer: &str,
        layer_states: &HashMap<String, LayerState>,
        parent_rgb: (u8, u8, u8),
    ) -> (u8, u8, u8) {
        match color {
            Color::ByBlock => parent_rgb,
            Color::ByLayer | Color::None => {
                let aci = layer_states
                    .get(&layer.to_ascii_lowercase())
                    .map(|ls| ls.aci)
                    .unwrap_or(7)
                    .min(255) as usize;
                self.aci_fill_rgb[aci]
            }
            Color::Index(idx) => self.aci_fill_rgb[idx as usize],
            Color::Rgb { r, g, b } => match self.theme {
                ThemeMode::Bw => {
                    let g = (0.299 * (r as f64) + 0.587 * (g as f64) + 0.114 * (b as f64)).round() as u8;
                    (g, g, g)
                }
                _ => (r, g, b),
            },
        }
    }

    pub(crate) fn lw_mul(&self, color: Color, layer: &str, layer_states: &HashMap<String, LayerState>) -> f32 {
        let aci = match color {
            Color::Index(idx) => idx as usize,
            Color::ByLayer | Color::None => layer_states
                .get(&layer.to_ascii_lowercase())
                .map(|ls| ls.aci)
                .unwrap_or(7)
                .min(255) as usize,
            _ => 7,
        };
        self.aci_lw_mul[aci]
    }
}

/// Transform a local CAD text rotation angle by entity OCS mirror (`normal.z < -0.999`)
/// and parent `Mat2D` rotation/reflection.
#[inline]
pub(crate) fn effective_text_rot(local_rot: f64, entity_normal_z: f64, mat: &Mat2D) -> f64 {
    let ocs_rot = if entity_normal_z < -0.999 { -local_rot } else { local_rot };
    let vx = mat.a * ocs_rot.cos() + mat.b * ocs_rot.sin();
    let vy = mat.c * ocs_rot.cos() + mat.d * ocs_rot.sin();
    if vx.abs() + vy.abs() < 1e-12 {
        ocs_rot
    } else {
        vy.atan2(vx)
    }
}

// ---------------------------------------------------------------------------
// 2D Affine Transform Stack & Viewport Mapping
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
pub(crate) struct Mat2D {
    pub(crate) a: f64,
    pub(crate) b: f64,
    pub(crate) c: f64,
    pub(crate) d: f64,
    pub(crate) tx: f64,
    pub(crate) ty: f64,
}

impl Mat2D {
    pub(crate) fn identity() -> Self {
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
    pub(crate) fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.b * y + self.tx, self.c * x + self.d * y + self.ty)
    }

    pub(crate) fn mul(&self, rhs: &Mat2D) -> Mat2D {
        Mat2D {
            a: self.a * rhs.a + self.b * rhs.c,
            b: self.a * rhs.b + self.b * rhs.d,
            c: self.c * rhs.a + self.d * rhs.c,
            d: self.c * rhs.b + self.d * rhs.d,
            tx: self.a * rhs.tx + self.b * rhs.ty + self.tx,
            ty: self.c * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    pub(crate) fn from_insert(ix: f64, iy: f64, sx: f64, sy: f64, rot_rad: f64) -> Self {
        let cr = rot_rad.cos();
        let sr = rot_rad.sin();
        Self {
            a: cr * sx,
            b: -sr * sy,
            c: sr * sx,
            d: cr * sy,
            tx: ix,
            ty: iy,
        }
    }

    pub(crate) fn scale_est(&self) -> f64 {
        let sx = self.a.hypot(self.c);
        let sy = self.b.hypot(self.d);
        0.5 * (sx + sy)
    }
}

pub(crate) fn viewport_model_to_paper_mat(vp: &acadrust::entities::Viewport) -> Mat2D {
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
    Mat2D {
        a,
        b,
        c,
        d,
        tx: vp.center.x - (a * mcx + b * mcy),
        ty: vp.center.y - (c * mcx + d * mcy),
    }
}

pub(crate) fn is_renderable_ps_viewport(vp: &acadrust::entities::Viewport) -> bool {
    vp.id >= 2
        && vp.status.is_on
        && vp.width.is_finite()
        && vp.height.is_finite()
        && vp.view_height.is_finite()
        && vp.width > 1e-6
        && vp.height > 1e-6
        && vp.view_height > 1e-6
}

struct Viewport {
    xmin: f64,
    ymin: f64,
    xmax: f64,
    ymax: f64,
    scale: f64,
    ox: f64,
    oy: f64,
    width: u32,
    height: u32,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
}

impl Viewport {
    fn new(bbox: (f64, f64, f64, f64), max_px: u32, ucs_deg: f64) -> Self {
        let bw = (bbox.2 - bbox.0).max(1e-6);
        let bh = (bbox.3 - bbox.1).max(1e-6);
        let max_px = max_px.clamp(8, 4096);
        let min_dim = (max_px.min(8)) as f64;
        let margin = if max_px >= 64 {
            ((max_px as f64) * 0.025).clamp(4.0, 28.0)
        } else {
            0.0
        };
        let aspect = bw / bh;
        let (w, h) = if aspect >= 1.0 {
            (max_px, ((max_px as f64) / aspect).round().clamp(min_dim, max_px as f64) as u32)
        } else {
            (((max_px as f64) * aspect).round().clamp(min_dim, max_px as f64) as u32, max_px)
        };
        let avail_w = ((w as f64) - 2.0 * margin).max(1.0);
        let avail_h = ((h as f64) - 2.0 * margin).max(1.0);
        let scale = (avail_w / bw).min(avail_h / bh);
        let ox = margin + 0.5 * (avail_w - bw * scale);
        let oy = margin + 0.5 * (avail_h - bh * scale);
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        Self {
            xmin: bbox.0,
            ymin: bbox.1,
            xmax: bbox.2,
            ymax: bbox.3,
            scale,
            ox,
            oy,
            width: w,
            height: h,
            do_rot,
            cos_a: rad.cos(),
            sin_a: rad.sin(),
        }
    }

    #[inline]
    fn to_px(&self, wx: f64, wy: f64) -> (f32, f32) {
        let (rx, ry) = if self.do_rot {
            rot_xy(wx, wy, self.cos_a, self.sin_a)
        } else {
            (wx, wy)
        };
        // Clamp to [-1e5, 1e5] px to permanently prevent tiny-skia #196 (AlphaRuns::break_run > i32::MAX panic)
        let px = (self.ox + (rx - self.xmin) * self.scale).clamp(-100_000.0, 100_000.0);
        let py = (self.oy + (self.ymax - ry) * self.scale).clamp(-100_000.0, 100_000.0);
        (px as f32, py as f32)
    }

    #[inline]
    fn box_intersects(&self, b: (f64, f64, f64, f64)) -> bool {
        !(b.2 < self.xmin || b.0 > self.xmax || b.3 < self.ymin || b.1 > self.ymax)
    }
}

// ---------------------------------------------------------------------------
// Tessellation & Text Blitting
// ---------------------------------------------------------------------------
pub(crate) fn append_bulge_arc(
    pts: &mut Vec<(f64, f64)>,
    p0: (f64, f64),
    p1: (f64, f64),
    bulge: f64,
    px_scale: f64,
) {
    if bulge.abs() < 1e-6 {
        pts.push(p1);
        return;
    }
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        pts.push(p1);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_h = half.sin();
    if sin_h.abs() < 1e-9 {
        pts.push(p1);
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
    let arc_px = r * theta.abs() * px_scale;
    let steps = ((arc_px / 3.0).ceil() as usize).clamp(4, 48);
    for s in 1..=steps {
        let a = a0 + theta * (s as f64) / (steps as f64);
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
}

struct RenderCtx<'a> {
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    text_styles: HashMap<String, (f64, f64)>,
    text_style_fonts: HashMap<String, (String, String)>,
    shx_registry: Arc<crate::shx_font::ShxFontRegistry>,
    xref_map: HashMap<String, &'a crate::fidelity_ext::ResolvedXref>,
    xclip_map: XClipMap,
    linetypes: HashMap<String, Vec<f64>>,
    lt_by_handle: HashMap<Handle, String>,
    global_lt_scale: f64,
    vp: &'a Viewport,
    lut: &'a PaletteLut,
    pixmap: Pixmap,
    clip_mask: Option<Mask>,
    clip_rect_px: Option<(f32, f32, f32, f32)>,
    vp_frozen_layers: HashSet<String>,
    font: Option<Arc<Font>>,
    glyph_cache: HashMap<(char, u16), (Metrics, Vec<u8>)>,
    stroke_w: f32,
    subpixel_cull: bool,
    /// Screen-space 4px occupancy grid for de-conflicting ultra-dense GIS map labels (>4000 texts).
    /// None on normal engineering drawings so 100% of annotations are always drawn.
    label_occ: Option<(Vec<u8>, usize, usize)>,
    halo_rgb: (u8, u8, u8),
    drawn: usize,
    text_drawn: usize,
    viewport_rendered: bool,
    unsupported_count: usize,
    unsupported_kinds: Vec<&'static str>,
}

pub(crate) fn build_linetype_tables(doc: &CadDocument) -> (HashMap<String, Vec<f64>>, HashMap<Handle, String>) {
    let mut by_name = HashMap::with_capacity(doc.line_types.len());
    let mut by_handle = HashMap::with_capacity(doc.line_types.len());
    for lt in doc.line_types.iter() {
        let key = lt.name.to_ascii_lowercase();
        let elems: Vec<f64> = lt.elements.iter().map(|el| el.length).collect();
        by_name.insert(key.clone(), elems);
        if !lt.handle.is_null() {
            by_handle.insert(lt.handle, key);
        }
    }
    (by_name, by_handle)
}

pub(crate) fn name_fallback_dash_px(lt_lower: &str) -> Option<Vec<f32>> {
    if lt_lower.is_empty()
        || lt_lower == "continuous"
        || lt_lower == "bylayer"
        || lt_lower == "byblock"
    {
        return None;
    }
    if lt_lower.contains("phantom") || lt_lower.contains("divide") || lt_lower.contains("iso05") || lt_lower.contains("iso09") {
        return Some(vec![11.0, 3.0, 2.0, 3.0, 2.0, 3.0]);
    }
    if lt_lower.contains("center") || lt_lower.contains("centre") || lt_lower.contains("axis") || lt_lower.contains("axes") || lt_lower.contains("iso04") || lt_lower.contains("iso08") {
        return Some(vec![12.0, 3.2, 2.4, 3.2]);
    }
    if lt_lower.contains("dashdot") || lt_lower.contains("border") || lt_lower.contains("chain") || lt_lower.contains("iso10") || lt_lower.contains("dianhua") {
        return Some(vec![9.0, 3.2, 1.6, 3.2]);
    }
    if lt_lower.contains("dot") || lt_lower.contains("dote") || lt_lower.contains("iso07") {
        return Some(vec![1.5, 3.6]);
    }
    if lt_lower.contains("dash") || lt_lower.contains("hidden") || lt_lower.contains("iso02") || lt_lower.contains("iso03") || lt_lower.contains("xuxian") || lt_lower.contains("jis") {
        return Some(vec![7.0, 4.0]);
    }
    // Any other custom non-continuous linetype name (e.g. `1161`, `kaiwa1`) -> crisp dashed fallback
    Some(vec![6.0, 3.5])
}

pub(crate) fn elems_to_dash_vec(elems: &[f64], px_per_unit: f64) -> Option<Vec<f32>> {
    if elems.len() < 2 {
        return None;
    }
    // Normalize into alternating (is_dash, is_dot, abs_world_len) merging consecutive same-polarity entries
    let mut norm: Vec<(bool, bool, f64)> = Vec::with_capacity(elems.len() + 1);
    for &v in elems {
        if !v.is_finite() {
            return None;
        }
        let is_dash = v >= 0.0;
        let is_dot = v == 0.0;
        let alen = v.abs();
        if let Some(last) = norm.last_mut() {
            if last.0 == is_dash {
                last.2 += alen;
                last.1 = last.1 && is_dot;
                continue;
            }
        }
        norm.push((is_dash, is_dot, alen));
    }
    if norm.len() < 2 {
        return None;
    }
    // Rotate leading gap to the end so index 0 is always a dash/dot
    if !norm[0].0 {
        let first = norm.remove(0);
        norm.push(first);
    }
    if norm.len() % 2 == 1 {
        let tail = norm.last().map(|x| x.2).unwrap_or(1.0);
        norm.push((false, false, tail.max(0.5)));
    }
    // Find minimum non-zero world length so 0.0 dots stay strictly shorter than their neighboring gaps!
    let min_nz_world = norm
        .iter()
        .filter(|x| !x.1 && x.2 > 1e-9)
        .map(|x| x.2)
        .fold(f64::INFINITY, f64::min);
    let dot_world = if min_nz_world.is_finite() {
        min_nz_world * 0.24
    } else {
        0.25
    };
    let mut raw: Vec<(bool, f64)> = Vec::with_capacity(norm.len());
    for &(is_dash, is_dot, alen) in &norm {
        let w = if is_dot { dot_world } else { alen };
        raw.push((is_dash && is_dot, w * px_per_unit));
    }
    let period: f64 = raw.iter().map(|x| x.1).sum();
    if !period.is_finite() || period <= 1e-9 {
        return None;
    }
    let rescale = if period < 6.0 {
        9.5 / period
    } else if period > 36.0 {
        22.0 / period
    } else {
        1.0
    };
    let mut arr: Vec<f32> = Vec::with_capacity(raw.len());
    for (idx, &(is_dot, v)) in raw.iter().enumerate() {
        let scaled = (v * rescale) as f32;
        let is_gap = idx % 2 == 1;
        let clamped = if is_gap {
            scaled.clamp(2.2, 18.0)
        } else if is_dot {
            scaled.clamp(1.0, 2.0)
        } else {
            scaled.clamp(1.4, 24.0)
        };
        arr.push(clamped);
    }
    if arr.len() >= 2 && arr.len() % 2 == 0 && arr.iter().all(|v| v.is_finite() && *v >= 0.9) {
        Some(arr)
    } else {
        None
    }
}

fn elems_to_screen_dash(elems: &[f64], px_per_unit: f64) -> Option<StrokeDash> {
    elems_to_dash_vec(elems, px_per_unit).and_then(|arr| StrokeDash::new(arr, 0.0))
}

fn should_skip_proxy_stub_text(trimmed: &str, is_placeholder: bool, has_polylines: bool) -> bool {
    !is_placeholder
        && has_polylines
        && (trimmed.contains("(Aec") || trimmed.contains("Proxy") || trimmed.contains("AcDb"))
}

/// Wrap MTEXT raw content into visual lines matching `render_file_ex` line-breaking.
pub(crate) fn wrap_mtext_lines(raw: &str, h_eff: f64, wf: f64, rect_w: f64) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for part in raw.split("\\P").flat_map(|p| p.split(['\r', '\n'])) {
        let clean = strip_mtext_formatting(part);
        if clean.is_empty() {
            continue;
        }
        // Wrap line when MTEXT rectangle_width is set (using inherited style wf, no double 1.12*1.05 bloat!)
        if rect_w > 1e-3 && h_eff > 1e-6 {
            let char_w = h_eff * wf;
            let max_cols = ((rect_w / char_w.max(1e-6)).floor() as usize).max(2);
            let chars: Vec<char> = clean.chars().collect();
            if chars.len() > max_cols && chars.len() <= 4000 {
                let mut cur = String::new();
                let mut col_units = 0.0f64;
                for ch in chars {
                    let cw = if matches!(ch, '²' | '³' | '¹' | '⁰' | '⁴'..='⁹' | '⁺' | '⁻') {
                        0.42
                    } else if ch.is_ascii() {
                        0.58
                    } else {
                        1.00
                    };
                    if !cur.is_empty() && (col_units + cw) * char_w > rect_w * 1.03 {
                        lines.push(cur);
                        cur = String::new();
                        col_units = 0.0;
                    }
                    cur.push(ch);
                    col_units += cw;
                }
                if !cur.is_empty() {
                    lines.push(cur);
                }
                continue;
            }
        }
        lines.push(clean);
    }
    lines.truncate(48);
    lines
}

fn cap_proxy_text_height(th: f64, scale_est: f64, bbox_h: Option<f64>) -> f64 {
    let max_h = match bbox_h {
        Some(bh) if bh.is_finite() => (bh * 0.25).max(0.5),
        _ => f64::INFINITY,
    };
    (th.abs().max(0.5) * scale_est).min(max_h)
}

impl<'a> RenderCtx<'a> {
    fn style_font_name(&self, style: &str) -> &str {
        self.text_style_fonts
            .get(&style.to_ascii_lowercase())
            .map(|(p, b)| if !p.is_empty() { p.as_str() } else { b.as_str() })
            .unwrap_or("")
    }

    fn resolve_entity_linetype_name(&self, e: &EntityType, eff_layer: &str, parent_lt: &str) -> String {
        let c = e.common();
        let raw = if !c.linetype.is_empty() {
            c.linetype.to_ascii_lowercase()
        } else if let Some(h) = c.linetype_handle {
            self.lt_by_handle.get(&h).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        if raw == "byblock" {
            return parent_lt.to_string();
        }
        if raw.is_empty() || raw == "bylayer" {
            return self
                .layer_states
                .get(&eff_layer.to_ascii_lowercase())
                .map(|ls| ls.linetype.to_ascii_lowercase())
                .unwrap_or_else(|| "continuous".to_string());
        }
        raw
    }

    fn resolve_stroke_dash(&self, lt_lower: &str, ent_scale: f64, px_scale: f64) -> Option<StrokeDash> {
        if lt_lower.is_empty() || lt_lower == "continuous" || lt_lower == "bylayer" || lt_lower == "byblock" {
            return None;
        }
        let eff_scale = (ent_scale.abs().max(1e-4)) * self.global_lt_scale * px_scale;
        if let Some(elems) = self.linetypes.get(lt_lower) {
            if let Some(d) = elems_to_screen_dash(elems, eff_scale) {
                return Some(d);
            }
        }
        name_fallback_dash_px(lt_lower).and_then(|arr| StrokeDash::new(arr, 0.0))
    }

    fn note_unsupported(&mut self, kind: &'static str) {
        self.unsupported_count += 1;
        if !self.unsupported_kinds.contains(&kind) {
            self.unsupported_kinds.push(kind);
        }
    }

    fn draw_raster_image_placeholder(&mut self, img: &acadrust::entities::RasterImage, mat: Mat2D) {
        let w_px = img.size.x;
        let h_px = img.size.y;
        if !(w_px.is_finite() && h_px.is_finite() && w_px > 0.0 && h_px > 0.0) {
            return;
        }
        let ux = img.u_vector.x * w_px;
        let uy = img.u_vector.y * w_px;
        let vx = img.v_vector.x * h_px;
        let vy = img.v_vector.y * h_px;
        let p0 = mat.apply(img.insertion_point.x, img.insertion_point.y);
        let p1 = mat.apply(img.insertion_point.x + ux, img.insertion_point.y + uy);
        let p2 = mat.apply(img.insertion_point.x + ux + vx, img.insertion_point.y + uy + vy);
        let p3 = mat.apply(img.insertion_point.x + vx, img.insertion_point.y + vy);

        let border_rgb = (138, 152, 172);
        let cross_rgb = (206, 214, 224);
        let dash = StrokeDash::new(vec![6.0, 4.0], 0.0);
        self.stroke_world_pts_dashed(&[p0, p1, p2, p3], true, border_rgb, 1.0, dash);
        self.stroke_world_pts(&[p0, p2], false, cross_rgb, 0.7);
        self.stroke_world_pts(&[p1, p3], false, cross_rgb, 0.7);

        // Draw compact centered placeholder label when the box spans >= 44px on screen
        let (s0x, s0y) = self.vp.to_px(p0.0, p0.1);
        let (s1x, s1y) = self.vp.to_px(p1.0, p1.1);
        let (s3x, s3y) = self.vp.to_px(p3.0, p3.1);
        let sw = (s1x - s0x).hypot(s1y - s0y);
        let sh = (s3x - s0x).hypot(s3y - s0y);
        if sw >= 44.0 && sh >= 22.0 {
            let mut fname = img.file_path.trim().to_string();
            if fname.is_empty() {
                if let Some(dh) = img.definition_handle {
                    if let Some(acadrust::objects::ObjectType::ImageDefinition(def)) = self.doc.objects.get(&dh) {
                        fname = def.file_name.trim().to_string();
                    }
                }
            }
            let base = fname
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("IMAGE");
            let label = format!("[IMAGE: {}]", base);
            let cx = 0.25 * (p0.0 + p1.0 + p2.0 + p3.0);
            let cy = 0.25 * (p0.1 + p1.1 + p2.1 + p3.1);
            let target_px = (sw / (label.chars().count().max(6) as f32 * 0.72)).clamp(8.0, 14.0).min(sh * 0.35);
            let h_world = (target_px as f64) / (self.vp.scale.max(1e-9) * 1.28);
            self.draw_text_styled(&label, cx, cy, h_world, 0.0, 0.85, 0.5, 0.5, (110, 125, 145));
        }
    }

    fn stroke_world_pts(&mut self, pts: &[(f64, f64)], closed: bool, rgb: (u8, u8, u8), width_mul: f32) {
        self.stroke_world_pts_dashed(pts, closed, rgb, width_mul, None);
    }

    fn stroke_world_pts_dashed(
        &mut self,
        pts: &[(f64, f64)],
        closed: bool,
        rgb: (u8, u8, u8),
        width_mul: f32,
        dash: Option<StrokeDash>,
    ) {
        if pts.len() < 2 {
            return;
        }
        crate::fidelity_ext::for_each_polyline_chunk(pts, closed, 4096, |chunk, chunk_closed| {
            self.stroke_world_chunk_dashed(chunk, chunk_closed, rgb, width_mul, dash.as_ref());
        });
    }

    fn stroke_world_chunk_dashed(
        &mut self,
        pts: &[(f64, f64)],
        closed: bool,
        rgb: (u8, u8, u8),
        width_mul: f32,
        dash: Option<&StrokeDash>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::new();
        let mut moved = false;
        for &(wx, wy) in pts {
            let (px, py) = self.vp.to_px(wx, wy);
            if !px.is_finite() || !py.is_finite() {
                continue;
            }
            if !moved {
                pb.move_to(px, py);
                moved = true;
            } else {
                pb.line_to(px, py);
            }
        }
        if !moved {
            return;
        }
        if closed {
            pb.close();
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, 255));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: (self.stroke_w * width_mul).max(0.55),
                line_cap: if dash.is_some() { LineCap::Butt } else { LineCap::Round },
                line_join: LineJoin::Round,
                dash: dash.cloned(),
                ..Stroke::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), self.clip_mask.as_ref());
            self.drawn += 1;
        }
    }

    fn stroke_world_edges(
        &mut self,
        edges: &[((f64, f64), (f64, f64))],
        mat: Mat2D,
        rgb: (u8, u8, u8),
        width_mul: f32,
        dash: Option<StrokeDash>,
    ) {
        if edges.is_empty() {
            return;
        }
        let mut paint = Paint::default();
        paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, 255));
        paint.anti_alias = true;
        let stroke = Stroke {
            width: (self.stroke_w * width_mul).max(0.55),
            line_cap: if dash.is_some() { LineCap::Butt } else { LineCap::Round },
            line_join: LineJoin::Round,
            dash,
            ..Stroke::default()
        };
        for chunk in edges.chunks(4096) {
            let mut pb = PathBuilder::new();
            let mut any = false;
            for &(p0, p1) in chunk {
                let w0 = mat.apply(p0.0, p0.1);
                let w1 = mat.apply(p1.0, p1.1);
                let (s0x, s0y) = self.vp.to_px(w0.0, w0.1);
                let (s1x, s1y) = self.vp.to_px(w1.0, w1.1);
                if s0x.is_finite() && s0y.is_finite() && s1x.is_finite() && s1y.is_finite() {
                    pb.move_to(s0x, s0y);
                    pb.line_to(s1x, s1y);
                    any = true;
                }
            }
            if any {
                if let Some(path) = pb.finish() {
                    self.pixmap
                        .stroke_path(&path, &paint, &stroke, Transform::identity(), self.clip_mask.as_ref());
                    self.drawn += 1;
                }
            }
        }
    }

    fn draw_proxy_fallback_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        rgb: (u8, u8, u8),
        lw_mul: f32,
        dash: Option<StrokeDash>,
    ) -> bool {
        let Some(pf) = crate::fidelity_ext::extract_proxy_fallback(e) else {
            return false;
        };
        if !pf.polylines.is_empty() || !pf.texts.is_empty() {
            for poly in &pf.polylines {
                if poly.len() >= 2 {
                    let wpts: Vec<(f64, f64)> = poly.iter().map(|&(x, y)| mat.apply(x, y)).collect();
                    self.stroke_world_pts_dashed(&wpts, false, rgb, lw_mul, dash.clone());
                }
            }
            let bbox_h = pf
                .bounds
                .map(|((_, y0), (_, y1))| (y1 - y0).abs() * mat.scale_est());
            let has_polylines = !pf.polylines.is_empty();
            for (tx, ty, th, txt) in &pf.texts {
                let trimmed = txt.trim();
                if trimmed.is_empty()
                    || should_skip_proxy_stub_text(trimmed, pf.is_placeholder, has_polylines)
                {
                    continue;
                }
                let (wx, wy) = mat.apply(*tx, *ty);
                let h = cap_proxy_text_height(*th, mat.scale_est(), bbox_h);
                self.draw_text_styled(trimmed, wx, wy, h, 0.0, 0.85, 0.0, 0.0, rgb);
            }
            return true;
        }
        if let Some(((x0, y0), (x1, y1))) = pf.bounds {
            let p0 = mat.apply(x0, y0);
            let p1 = mat.apply(x1, y0);
            let p2 = mat.apply(x1, y1);
            let p3 = mat.apply(x0, y1);
            let box_dash = StrokeDash::new(vec![5.0, 4.0], 0.0);
            self.stroke_world_pts_dashed(&[p0, p1, p2, p3], true, (138, 152, 172), 0.9, box_dash);
            let (s0x, s0y) = self.vp.to_px(p0.0, p0.1);
            let (s1x, s1y) = self.vp.to_px(p1.0, p1.1);
            let (s3x, s3y) = self.vp.to_px(p3.0, p3.1);
            let sw = (s1x - s0x).hypot(s1y - s0y);
            let sh = (s3x - s0x).hypot(s3y - s0y);
            if sw >= 40.0 && sh >= 18.0 {
                let label = pf
                    .placeholder_label
                    .unwrap_or_else(|| format!("[PROXY: {}]", pf.class_name));
                let cx = 0.25 * (p0.0 + p1.0 + p2.0 + p3.0);
                let cy = 0.25 * (p0.1 + p1.1 + p2.1 + p3.1);
                let target_px = (sw / (label.chars().count().max(6) as f32 * 0.72))
                    .clamp(7.5, 13.0)
                    .min(sh * 0.38);
                let h_world = (target_px as f64) / (self.vp.scale.max(1e-9) * 1.28);
                self.draw_text_styled(&label, cx, cy, h_world, 0.0, 0.85, 0.5, 0.5, (110, 125, 145));
            }
        }
        false
    }

    fn fill_world_polys(&mut self, loops: &[Vec<(f64, f64)>], rgb: (u8, u8, u8), alpha: u8) {
        self.fill_world_polys_rule(loops, rgb, alpha, FillRule::EvenOdd);
    }

    fn fill_world_polys_rule(
        &mut self,
        loops: &[Vec<(f64, f64)>],
        rgb: (u8, u8, u8),
        alpha: u8,
        rule: FillRule,
    ) {
        let mut pb = PathBuilder::new();
        let mut any = false;
        for pts in loops {
            if pts.len() < 3 {
                continue;
            }
            let (x0, y0) = self.vp.to_px(pts[0].0, pts[0].1);
            if !x0.is_finite() || !y0.is_finite() {
                continue;
            }
            pb.move_to(x0, y0);
            let limit = pts.len().min(65536);
            for &(wx, wy) in &pts[1..limit] {
                let (px, py) = self.vp.to_px(wx, wy);
                if px.is_finite() && py.is_finite() {
                    pb.line_to(px, py);
                }
            }
            pb.close();
            any = true;
        }
        if !any {
            return;
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha));
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, rule, Transform::identity(), self.clip_mask.as_ref());
            self.drawn += 1;
        }
    }

    #[allow(dead_code)]
    fn draw_text_line(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        rgb: (u8, u8, u8),
    ) {
        self.draw_text_styled_u(text, wx, wy, height_world, rot_rad, 0.85, 0.0, 0.0, false, rgb);
    }

    fn draw_text_styled(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32,
        align_y: f32,
        rgb: (u8, u8, u8),
    ) {
        self.draw_text_styled_u(text, wx, wy, height_world, rot_rad, width_factor, align_x, align_y, false, rgb);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_styled_u(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32, // 0.0 = left, 0.5 = center, 1.0 = right
        align_y: f32, // 0.0 = baseline, 0.5 = middle, 1.0 = top
        underlined: bool,
        rgb: (u8, u8, u8),
    ) {
        if text.is_empty() || self.font.is_none() {
            return;
        }
        // CAD text height is cap height (~0.74 of TTF em-square) -> scale by 1.28x to match AutoCAD/ezdxf
        let px_h = (height_world.abs() * self.vp.scale * 1.28) as f32;
        if px_h < 1.5 {
            return;
        }
        let px_h = px_h.clamp(3.0, 112.0);
        let quant_h = (px_h.round() as u16).clamp(3, 112);
        let wf = (width_factor as f32).clamp(0.35, 1.8);
        let (base_x, base_y) = self.vp.to_px(wx, wy);
        let w = self.pixmap.width() as i32;
        let h = self.pixmap.height() as i32;
        if base_x < -500.0 || base_x > (w as f32) + 500.0 || base_y < -250.0 || base_y > (h as f32) + 250.0 {
            return;
        }
        if let Some((cx0, cy0, cx1, cy1)) = self.clip_rect_px {
            if base_x < cx0 - 60.0 || base_x > cx1 + 60.0 || base_y < cy0 - 60.0 || base_y > cy1 + 60.0 {
                return;
            }
        }

        let ucs_rad = if self.vp.do_rot { -self.vp.sin_a.atan2(self.vp.cos_a) } else { 0.0 };
        let eff_rot = -(rot_rad - ucs_rad);
        let rotated = eff_rot.abs() > 0.03;
        let cos_r = eff_rot.cos() as f32;
        let sin_r = eff_rot.sin() as f32;

        let Some(font) = self.font.as_ref().map(Arc::clone) else {
            return;
        };
        let chars: Vec<char> = text.chars().take(512).take_while(|&c| c != '\r' && c != '\n').collect();
        if chars.is_empty() {
            return;
        }
        // Pre-populate glyph cache & compute total advance width for alignment
        let mut total_w = 0.0f32;
        for &ch in &chars {
            let (m, _) = self
                .glyph_cache
                .entry((ch, quant_h))
                .or_insert_with(|| font.rasterize(ch, quant_h as f32));
            total_w += m.advance_width * wf;
        }

        let mut pen_x = -total_w * align_x;
        let y_shift = px_h * 0.85 * align_y;

        // Ultra-dense GIS map label collision avoidance (active only when vis_text_count > 4000)
        if let Some((ref mut grid, gw_cells, gh_cells)) = self.label_occ {
            let pad_px = 3.0f32;
            let lx0 = -total_w * align_x - pad_px;
            let lx1 = lx0 + total_w + 2.0 * pad_px;
            let ly0 = y_shift - px_h * 0.95 - pad_px;
            let ly1 = y_shift + px_h * 0.20 + pad_px;
            let (sx0, sy0, sx1, sy1) = if rotated {
                let corners = [(lx0, ly0), (lx1, ly0), (lx1, ly1), (lx0, ly1)];
                let mut mnx = f32::INFINITY;
                let mut mny = f32::INFINITY;
                let mut mxx = f32::NEG_INFINITY;
                let mut mxy = f32::NEG_INFINITY;
                for (cx, cy) in corners {
                    let rx = base_x + cx * cos_r - cy * sin_r;
                    let ry = base_y + cx * sin_r + cy * cos_r;
                    mnx = mnx.min(rx);
                    mny = mny.min(ry);
                    mxx = mxx.max(rx);
                    mxy = mxy.max(ry);
                }
                (mnx, mny, mxx, mxy)
            } else {
                (base_x + lx0, base_y + ly0, base_x + lx1, base_y + ly1)
            };
            if sx1 < 0.0 || sy1 < 0.0 || sx0 >= w as f32 || sy0 >= h as f32 {
                return;
            }
            let gx0 = ((sx0.max(0.0) as usize) / 4).min(gw_cells - 1);
            let gy0 = ((sy0.max(0.0) as usize) / 4).min(gh_cells - 1);
            let gx1 = ((sx1.max(0.0) as usize) / 4).min(gw_cells - 1);
            let gy1 = ((sy1.max(0.0) as usize) / 4).min(gh_cells - 1);
            for gy in gy0..=gy1 {
                let row_off = gy * gw_cells;
                for gx in gx0..=gx1 {
                    if grid[row_off + gx] != 0 {
                        return;
                    }
                }
            }
            for gy in gy0..=gy1 {
                let row_off = gy * gw_cells;
                for gx in gx0..=gx1 {
                    grid[row_off + gx] = 1;
                }
            }
        }

        let use_halo = self.label_occ.is_some();
        let halo_rgb = self.halo_rgb;
        let mut drawn_any = false;
        let clip_mask = self.clip_mask.take();
        let clip_data = clip_mask.as_ref().map(|m| m.data());
        let data = self.pixmap.data_mut();
        let stride = (w as usize) * 4;

        // Pass 1 (ultra-dense GIS maps only): 1px white/dark halo so map labels stay crisp over dense buildings/roads
        if use_halo {
            let mut hpen_x = -total_w * align_x;
            for &ch in &chars {
                let (metrics, bitmap) = &self.glyph_cache[&(ch, quant_h)];
                let gw = metrics.width;
                let gh = metrics.height;
                if gw > 0 && gh > 0 {
                    let gx0 = hpen_x + (metrics.xmin as f32) * wf;
                    let gy0 = -(metrics.ymin as f32 + gh as f32) + y_shift;
                    for row in 0..gh {
                        for col in 0..gw {
                            let cov = bitmap[row * gw + col];
                            if cov < 24 {
                                continue;
                            }
                            let lx = gx0 + (col as f32) * wf;
                            let ly = gy0 + row as f32;
                            let (sx, sy) = if rotated {
                                (base_x + lx * cos_r - ly * sin_r, base_y + lx * sin_r + ly * cos_r)
                            } else {
                                (base_x + lx, base_y + ly)
                            };
                            let ix = sx.round() as i32;
                            let iy = sy.round() as i32;
                            let a = ((cov as u32) * 215) / 255;
                            let inv = 255 - a;
                            for &(dx, dy) in &[(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
                                let nx = ix + dx;
                                let ny = iy + dy;
                                if nx >= 0 && nx < w && ny >= 0 && ny < h {
                                    let idx = (ny as usize) * stride + (nx as usize) * 4;
                                    let dr = data[idx] as u32;
                                    let dg = data[idx + 1] as u32;
                                    let db = data[idx + 2] as u32;
                                    data[idx] = ((halo_rgb.0 as u32 * a + dr * inv) / 255) as u8;
                                    data[idx + 1] = ((halo_rgb.1 as u32 * a + dg * inv) / 255) as u8;
                                    data[idx + 2] = ((halo_rgb.2 as u32 * a + db * inv) / 255) as u8;
                                    data[idx + 3] = 255;
                                }
                            }
                        }
                    }
                }
                hpen_x += metrics.advance_width * wf;
            }
        }

        for ch in chars {
            let (metrics, bitmap) = &self.glyph_cache[&(ch, quant_h)];
            let gw = metrics.width;
            let gh = metrics.height;
            if gw > 0 && gh > 0 {
                let gx0 = pen_x + (metrics.xmin as f32) * wf;
                let gy0 = -(metrics.ymin as f32 + gh as f32) + y_shift;
                for row in 0..gh {
                    for col in 0..gw {
                        let cov = bitmap[row * gw + col];
                        if cov < 12 {
                            continue;
                        }
                        let lx = gx0 + (col as f32) * wf;
                        let ly = gy0 + row as f32;
                        let (sx, sy) = if rotated {
                            (base_x + lx * cos_r - ly * sin_r, base_y + lx * sin_r + ly * cos_r)
                        } else {
                            (base_x + lx, base_y + ly)
                        };
                        let ix = sx.round() as i32;
                        let iy = sy.round() as i32;
                        if ix >= 0 && ix < w && iy >= 0 && iy < h {
                            let p_idx = (iy as usize) * (w as usize) + (ix as usize);
                            let eff_cov = if let Some(cd) = clip_data {
                                ((cov as u32 * cd[p_idx] as u32) / 255) as u32
                            } else {
                                cov as u32
                            };
                            if eff_cov < 12 {
                                continue;
                            }
                            let idx = (iy as usize) * stride + (ix as usize) * 4;
                            let a = eff_cov;
                            let inv = 255 - a;
                            let dr = data[idx] as u32;
                            let dg = data[idx + 1] as u32;
                            let db = data[idx + 2] as u32;
                            data[idx] = ((rgb.0 as u32 * a + dr * inv) / 255) as u8;
                            data[idx + 1] = ((rgb.1 as u32 * a + dg * inv) / 255) as u8;
                            data[idx + 2] = ((rgb.2 as u32 * a + db * inv) / 255) as u8;
                            data[idx + 3] = 255;
                            drawn_any = true;
                        }
                    }
                }
            }
            pen_x += metrics.advance_width * wf;
        }
        self.clip_mask = clip_mask;
        if underlined && total_w > 1.5 {
            let ux0 = -total_w * align_x;
            let ux1 = ux0 + total_w;
            let uy = y_shift + (px_h * 0.14).max(1.2);
            let (sx0, sy0) = if rotated {
                (base_x + ux0 * cos_r - uy * sin_r, base_y + ux0 * sin_r + uy * cos_r)
            } else {
                (base_x + ux0, base_y + uy)
            };
            let (sx1, sy1) = if rotated {
                (base_x + ux1 * cos_r - uy * sin_r, base_y + ux1 * sin_r + uy * cos_r)
            } else {
                (base_x + ux1, base_y + uy)
            };
            let mut pb = PathBuilder::new();
            pb.move_to(sx0, sy0);
            pb.line_to(sx1, sy1);
            if let Some(p) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, 255));
                paint.anti_alias = true;
                let st = Stroke {
                    width: (px_h * 0.075).clamp(0.75, 2.2),
                    ..Stroke::default()
                };
                self.pixmap
                    .stroke_path(&p, &paint, &st, Transform::identity(), self.clip_mask.as_ref());
            }
        }
        if drawn_any {
            self.text_drawn += 1;
            self.drawn += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_with_style(
        &mut self,
        style_name: &str,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32,
        align_y: f32,
        underlined: bool,
        rgb: (u8, u8, u8),
    ) {
        if text.is_empty() {
            return;
        }
        let h_abs = height_world.abs();
        let shx_pair = self
            .text_style_fonts
            .get(&style_name.to_ascii_lowercase())
            .map(|(p, b)| (p.as_str(), b.as_str()));
        if let Some((primary_shx, bigfont_shx)) = shx_pair {
            if !primary_shx.is_empty() || !bigfont_shx.is_empty() {
                if let Some((polylines, total_w)) = self.shx_registry.layout_shx_text(
                    text,
                    primary_shx,
                    bigfont_shx,
                    h_abs,
                    width_factor,
                ) {
                    if h_abs * self.vp.scale < 1.5 {
                        return;
                    }
                    let dx = -total_w * (align_x as f64);
                    let dy = -h_abs * (align_y as f64);
                    let cr = rot_rad.cos();
                    let sr = rot_rad.sin();
                    let mut any = false;
                    for poly in &polylines {
                        if poly.len() < 2 {
                            continue;
                        }
                        let wpts: Vec<(f64, f64)> = poly
                            .iter()
                            .map(|&(lx, ly)| {
                                let rx = lx + dx;
                                let ry = ly + dy;
                                (wx + rx * cr - ry * sr, wy + rx * sr + ry * cr)
                            })
                            .collect();
                        self.stroke_world_pts(&wpts, false, rgb, 0.72);
                        any = true;
                    }
                    if underlined && total_w > 0.0 {
                        let uy = dy - h_abs * 0.14;
                        let u0 = (wx + dx * cr - uy * sr, wy + dx * sr + uy * cr);
                        let ux1 = dx + total_w;
                        let u1 = (wx + ux1 * cr - uy * sr, wy + ux1 * sr + uy * cr);
                        self.stroke_world_pts(&[u0, u1], false, rgb, 0.72);
                    }
                    if any {
                        self.text_drawn += 1;
                        self.drawn += 1;
                    }
                    return;
                }
            }
        }
        self.draw_text_styled_u(
            text,
            wx,
            wy,
            height_world,
            rot_rad,
            width_factor,
            align_x,
            align_y,
            underlined,
            rgb,
        );
    }

    fn draw_block(
        &mut self,
        bname: &str,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if depth >= 8 || bname.is_empty() || stack.iter().any(|s| s == bname) {
            return;
        }
        let br_opt = self.doc.block_records.get(bname);
        let is_xref_or_empty = br_opt
            .map(|br| br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty())
            .unwrap_or(true);
        if is_xref_or_empty {
            if let Some(xref) = self.xref_map.get(&bname.to_ascii_lowercase()).copied() {
                let eff_mat = if let Some(br) = br_opt {
                    if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
                        mat.mul(&Mat2D::from_insert(
                            -br.base_point.x,
                            -br.base_point.y,
                            1.0,
                            1.0,
                            0.0,
                        ))
                    } else {
                        mat
                    }
                } else {
                    mat
                };
                let child_xref_map: HashMap<String, &'a crate::fidelity_ext::ResolvedXref> = xref
                    .children
                    .iter()
                    .map(|c| (c.block_name.to_ascii_lowercase(), c))
                    .collect();
                let (child_lt, child_lt_h) = build_linetype_tables(&xref.doc);
                let child_ts_fonts = build_text_style_font_map(&xref.doc);
                let old_doc = self.doc;
                let old_ls = self.layer_states;
                let old_ts = std::mem::replace(&mut self.text_styles, xref.text_styles.clone());
                let old_ts_fonts = std::mem::replace(&mut self.text_style_fonts, child_ts_fonts);
                let old_lt = std::mem::replace(&mut self.linetypes, child_lt);
                let old_lt_h = std::mem::replace(&mut self.lt_by_handle, child_lt_h);
                let old_xref_map = std::mem::replace(&mut self.xref_map, child_xref_map);
                let old_xclip_map = std::mem::replace(&mut self.xclip_map, XClipMap::from_doc(&xref.doc));
                let old_lt_scale = self.global_lt_scale;

                self.doc = &xref.doc;
                self.layer_states = &xref.layer_states;
                self.global_lt_scale = xref.doc.header.linetype_scale.abs().max(1e-4);

                stack.push(bname.to_string());
                if let Some(mbr) = xref.doc.block_records.get("*Model_Space") {
                    for h in &mbr.entity_handles {
                        if let Some(xe) = xref.doc.get_entity(*h) {
                            self.draw_entity(xe, eff_mat, parent_rgb, parent_lt, parent_layer, depth + 1, stack);
                        }
                    }
                }
                stack.pop();

                self.doc = old_doc;
                self.layer_states = old_ls;
                self.text_styles = old_ts;
                self.text_style_fonts = old_ts_fonts;
                self.linetypes = old_lt;
                self.lt_by_handle = old_lt_h;
                self.xref_map = old_xref_map;
                self.xclip_map = old_xclip_map;
                self.global_lt_scale = old_lt_scale;
                return;
            }
        }

        let Some(br) = br_opt else {
            return;
        };
        let eff_mat = if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
            mat.mul(&Mat2D::from_insert(-br.base_point.x, -br.base_point.y, 1.0, 1.0, 0.0))
        } else {
            mat
        };
        stack.push(bname.to_string());
        for h in &br.entity_handles {
            if let Some(be) = self.doc.get_entity(*h) {
                self.draw_entity(be, eff_mat, parent_rgb, parent_lt, parent_layer, depth + 1, stack);
            }
        }
        stack.pop();
    }

    fn draw_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        let c = e.common();
        if c.invisible {
            return;
        }
        let eff_layer: String = if depth > 0 && (c.layer.is_empty() || c.layer == "0") && !parent_layer.is_empty() {
            parent_layer.to_string()
        } else {
            c.layer.clone()
        };
        let eff_layer_lower = eff_layer.to_ascii_lowercase();
        if !self.layer_states.get(&eff_layer_lower).map(|ls| ls.visible).unwrap_or(true) {
            return;
        }
        if !self.vp_frozen_layers.is_empty() && self.vp_frozen_layers.contains(&eff_layer_lower) {
            return;
        }
        let rgb = self.lut.resolve(c.color, &eff_layer, self.layer_states, parent_rgb);
        let mut lw_mul = self.lut.lw_mul(c.color, &eff_layer, self.layer_states);
        if (lw_mul - 1.0).abs() <= 0.02 {
            let mm = match c.line_weight {
                LineWeight::ByLayer => self
                    .layer_states
                    .get(&eff_layer_lower)
                    .and_then(|ls| ls.lineweight_mm),
                LineWeight::Value(_) => c.line_weight.millimeters(),
                _ => None,
            };
            if let Some(m) = mm.filter(|&v| v > 0.0) {
                lw_mul = (m / 0.25).clamp(0.55, 2.8) as f32;
            }
        }
        let px_scale = self.vp.scale * mat.scale_est();
        let lt_name = self.resolve_entity_linetype_name(e, &eff_layer, parent_lt);
        let dash = self.resolve_stroke_dash(&lt_name, c.linetype_scale, px_scale);
        let alpha_u8 = transparency_to_alpha_u8(c.transparency);

        match e {
            EntityType::Line(l) => {
                let p0 = mat.apply(l.start.x, l.start.y);
                let p1 = mat.apply(l.end.x, l.end.y);
                let b = (p0.0.min(p1.0), p0.1.min(p1.1), p0.0.max(p1.0), p0.1.max(p1.1));
                if self.subpixel_cull && (b.2 - b.0) * self.vp.scale < 0.3 && (b.3 - b.1) * self.vp.scale < 0.3 {
                    return;
                }
                self.stroke_world_pts_dashed(&[p0, p1], false, rgb, lw_mul, dash);
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    return;
                }
                let n = lp.vertices.len();
                let segs = if lp.is_closed { n } else { n - 1 };
                let has_var_w = lp
                    .vertices
                    .iter()
                    .any(|v| v.start_width > 1e-6 || v.end_width > 1e-6);
                let has_bulge = lp.vertices.iter().any(|v| v.bulge.abs() > 1e-6);
                if has_var_w && !has_bulge && lp.constant_width <= 1e-6 {
                    let wverts: Vec<(f64, f64, f64, f64)> = lp
                        .vertices
                        .iter()
                        .map(|v| {
                            let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                            let (wx, wy) = mat.apply(ox, oy);
                            (wx, wy, v.start_width * mat.scale_est(), v.end_width * mat.scale_est())
                        })
                        .collect();
                    let quads = build_var_width_quads(&wverts, lp.is_closed);
                    if !quads.is_empty() {
                        self.fill_world_polys(&quads, rgb, alpha_u8);
                    }
                    let center_pts: Vec<(f64, f64)> = wverts.iter().map(|v| (v.0, v.1)).collect();
                    self.stroke_world_pts_dashed(&center_pts, lp.is_closed, rgb, lw_mul, dash);
                    return;
                }
                let mir_bulge = if lp.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut local_pts: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
                let p_first = ocs_xy(lp.normal.z, lp.vertices[0].location.x, lp.vertices[0].location.y);
                local_pts.push(p_first);
                for i in 0..segs {
                    let v0 = &lp.vertices[i];
                    let v1 = &lp.vertices[(i + 1) % n];
                    let p0 = ocs_xy(lp.normal.z, v0.location.x, v0.location.y);
                    let p1 = ocs_xy(lp.normal.z, v1.location.x, v1.location.y);
                    append_bulge_arc(&mut local_pts, p0, p1, v0.bulge * mir_bulge, px_scale);
                }
                let world_pts: Vec<(f64, f64)> = local_pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                let eff_mul = if lp.constant_width > 1e-6 {
                    let cw_px = (lp.constant_width * px_scale) as f32;
                    (cw_px / self.stroke_w.max(0.2)).clamp(lw_mul, 6.0)
                } else {
                    lw_mul
                };
                self.stroke_world_pts_dashed(&world_pts, lp.is_closed, rgb, eff_mul, dash);
            }
            EntityType::Polyline2D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let n = p.vertices.len();
                let closed = p.flags.is_closed();
                let segs = if closed { n } else { n - 1 };
                let mir_bulge = if p.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut pts = Vec::with_capacity(n + 8);
                pts.push(ocs_xy(p.normal.z, p.vertices[0].location.x, p.vertices[0].location.y));
                for i in 0..segs {
                    let v0 = &p.vertices[i];
                    let v1 = &p.vertices[(i + 1) % n];
                    let p0 = ocs_xy(p.normal.z, v0.location.x, v0.location.y);
                    let p1 = ocs_xy(p.normal.z, v1.location.x, v1.location.y);
                    append_bulge_arc(
                        &mut pts,
                        p0,
                        p1,
                        v0.bulge * mir_bulge,
                        px_scale,
                    );
                }
                let wpts: Vec<(f64, f64)> = pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                self.stroke_world_pts_dashed(&wpts, closed, rgb, lw_mul, dash);
            }
            EntityType::Polyline3D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let wpts: Vec<(f64, f64)> = p
                    .vertices
                    .iter()
                    .map(|v| mat.apply(v.position.x, v.position.y))
                    .collect();
                self.stroke_world_pts_dashed(&wpts, p.flags.closed, rgb, lw_mul, dash);
            }
            EntityType::Polyline(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let wpts: Vec<(f64, f64)> = p
                    .vertices
                    .iter()
                    .map(|v| mat.apply(v.location.x, v.location.y))
                    .collect();
                self.stroke_world_pts_dashed(&wpts, p.flags.is_closed(), rgb, lw_mul, dash);
            }
            EntityType::Circle(ci) => {
                let r = ci.radius.abs();
                let r_px = r * px_scale;
                if self.subpixel_cull && r_px < 0.25 {
                    return;
                }
                let (cx, cy) = ocs_xy(ci.normal.z, ci.center.x, ci.center.y);
                let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps);
                for s in 0..steps {
                    let a = TAU * (s as f64) / (steps as f64);
                    pts.push(mat.apply(cx + r * a.cos(), cy + r * a.sin()));
                }
                self.stroke_world_pts_dashed(&pts, true, rgb, lw_mul, dash);
            }
            EntityType::Arc(ar) => {
                let r = ar.radius.abs();
                let raw_diff = ar.end_angle - ar.start_angle;
                let mut sweep = raw_diff.rem_euclid(TAU);
                if sweep < 1e-6 {
                    // Degenerate zero-length ARC (start_angle == end_angle): skip instead of drawing a phantom 360° circle
                    if raw_diff.abs() < 1e-4 {
                        return;
                    }
                    sweep = TAU;
                }
                let arc_px = r * sweep * px_scale;
                if self.subpixel_cull && arc_px < 0.3 {
                    return;
                }
                let steps = ((arc_px / 3.0).ceil() as usize).clamp(6, 64);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let a = ar.start_angle + sweep * (s as f64) / (steps as f64);
                    let (ox, oy) = ocs_xy(
                        ar.normal.z,
                        ar.center.x + r * a.cos(),
                        ar.center.y + r * a.sin(),
                    );
                    pts.push(mat.apply(ox, oy));
                }
                self.stroke_world_pts_dashed(&pts, false, rgb, lw_mul, dash);
            }
            EntityType::Ellipse(el) => {
                let a_len = el.major_axis.x.hypot(el.major_axis.y);
                if a_len < 1e-9 {
                    return;
                }
                let b_len = a_len * el.minor_axis_ratio.abs();
                let rot = el.major_axis.y.atan2(el.major_axis.x);
                let (cr, sr) = (rot.cos(), rot.sin());
                let mut sweep = el.end_parameter - el.start_parameter;
                if sweep <= 1e-9 {
                    sweep += TAU;
                }
                let steps = (((a_len * sweep * px_scale) / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
                    let lx = a_len * t.cos();
                    let ly = b_len * t.sin();
                    let wx = el.center.x + lx * cr - ly * sr;
                    let wy = el.center.y + lx * sr + ly * cr;
                    pts.push(mat.apply(wx, wy));
                }
                self.stroke_world_pts_dashed(&pts, (sweep - TAU).abs() < 1e-3, rgb, lw_mul, dash);
            }
            EntityType::Spline(sp) => {
                let eval_pts = crate::eval_spline_2d(sp);
                if eval_pts.len() >= 2 {
                    let wpts: Vec<(f64, f64)> =
                        eval_pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                    self.stroke_world_pts_dashed(&wpts, false, rgb, lw_mul, dash);
                }
            }
            EntityType::MLine(ml) => {
                if ml.vertices.len() >= 2 {
                    let wpts: Vec<(f64, f64)> = ml
                        .vertices
                        .iter()
                        .map(|v| mat.apply(v.position.x, v.position.y))
                        .collect();
                    self.stroke_world_pts_dashed(&wpts, (ml.flags.bits() & 2) != 0, rgb, lw_mul, dash);
                }
            }
            EntityType::Solid(so) => {
                // AutoCAD SOLID uses bow-tie order: 1, 2, 4, 3
                let fill_rgb = self.lut.resolve_fill(c.color, &eff_layer, self.layer_states, parent_rgb);
                let p0 = ocs_xy(so.normal.z, so.first_corner.x, so.first_corner.y);
                let p1 = ocs_xy(so.normal.z, so.second_corner.x, so.second_corner.y);
                let p2 = ocs_xy(so.normal.z, so.fourth_corner.x, so.fourth_corner.y);
                let p3 = ocs_xy(so.normal.z, so.third_corner.x, so.third_corner.y);
                let quad = vec![
                    mat.apply(p0.0, p0.1),
                    mat.apply(p1.0, p1.1),
                    mat.apply(p2.0, p2.1),
                    mat.apply(p3.0, p3.1),
                ];
                self.fill_world_polys(&[quad], fill_rgb, alpha_u8);
            }
            EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_)
            | EntityType::Face3D(_) => {
                let edges = crate::fidelity_ext::collect_mesh_wireframe_edges(e);
                self.stroke_world_edges(&edges, mat, rgb, lw_mul, dash);
            }
            EntityType::Hatch(h) => {
                if self.subpixel_cull && h.paths.len() > 2048 {
                    return;
                }
                let mut loops: Vec<Vec<(f64, f64)>> = Vec::new();
                let mut ocs_xmin = f64::INFINITY;
                let mut ocs_ymin = f64::INFINITY;
                let mut ocs_xmax = f64::NEG_INFINITY;
                let mut ocs_ymax = f64::NEG_INFINITY;
                let mut push_ocs = |lx: f64, ly: f64, pts: &mut Vec<(f64, f64)>| {
                    ocs_xmin = ocs_xmin.min(lx);
                    ocs_ymin = ocs_ymin.min(ly);
                    ocs_xmax = ocs_xmax.max(lx);
                    ocs_ymax = ocs_ymax.max(ly);
                    let (ox, oy) = ocs_xy(h.normal.z, lx, ly);
                    pts.push(mat.apply(ox, oy));
                };
                for path in h.paths.iter().take(2048) {
                    let mut pts: Vec<(f64, f64)> = Vec::new();
                    for edge in &path.edges {
                        match edge {
                            BoundaryEdge::Line(le) => {
                                if pts.is_empty() {
                                    push_ocs(le.start.x, le.start.y, &mut pts);
                                }
                                push_ocs(le.end.x, le.end.y, &mut pts);
                            }
                            BoundaryEdge::Polyline(pe) => {
                                let n = pe.vertices.len();
                                if n >= 2 {
                                    let segs = if pe.is_closed { n } else { n - 1 };
                                    let mut local = Vec::with_capacity(n + 4);
                                    local.push((pe.vertices[0].x, pe.vertices[0].y));
                                    for i in 0..segs {
                                        let v0 = &pe.vertices[i];
                                        let v1 = &pe.vertices[(i + 1) % n];
                                        append_bulge_arc(
                                            &mut local,
                                            (v0.x, v0.y),
                                            (v1.x, v1.y),
                                            v0.z,
                                            px_scale,
                                        );
                                    }
                                    for (lx, ly) in local {
                                        push_ocs(lx, ly, &mut pts);
                                    }
                                }
                            }
                            BoundaryEdge::CircularArc(ca) => {
                                let mut sweep = (ca.end_angle - ca.start_angle).rem_euclid(TAU);
                                if sweep < 1e-6 {
                                    sweep = TAU;
                                }
                                let steps = ((sweep * 8.0).ceil() as usize).clamp(3, 24);
                                for s in 0..=steps {
                                    let a = if ca.counter_clockwise {
                                        ca.start_angle + sweep * (s as f64) / (steps as f64)
                                    } else {
                                        -ca.start_angle - sweep * (s as f64) / (steps as f64)
                                    };
                                    push_ocs(
                                        ca.center.x + ca.radius * a.cos(),
                                        ca.center.y + ca.radius * a.sin(),
                                        &mut pts,
                                    );
                                }
                            }
                            BoundaryEdge::EllipticArc(ea) => {
                                let a_len = ea.major_axis_endpoint.x.hypot(ea.major_axis_endpoint.y);
                                if a_len > 1e-9 {
                                    let b_len = a_len * ea.minor_axis_ratio.abs();
                                    let rot = ea.major_axis_endpoint.y.atan2(ea.major_axis_endpoint.x);
                                    let (cr, sr) = (rot.cos(), rot.sin());
                                    let mut sweep = (ea.end_angle - ea.start_angle).rem_euclid(TAU);
                                    if sweep < 1e-6 {
                                        sweep = TAU;
                                    }
                                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 24);
                                    for s in 0..=steps {
                                        let t = if ea.counter_clockwise {
                                            ea.start_angle + sweep * (s as f64) / (steps as f64)
                                        } else {
                                            -ea.start_angle - sweep * (s as f64) / (steps as f64)
                                        };
                                        let ex = a_len * t.cos();
                                        let ey = b_len * t.sin();
                                        push_ocs(
                                            ea.center.x + ex * cr - ey * sr,
                                            ea.center.y + ex * sr + ey * cr,
                                            &mut pts,
                                        );
                                    }
                                }
                            }
                            BoundaryEdge::Spline(se) => {
                                for cp in &se.control_points {
                                    push_ocs(cp.x, cp.y, &mut pts);
                                }
                            }
                        }
                    }
                    if pts.len() >= 3 {
                        loops.push(pts);
                    }
                }
                if !loops.is_empty() {
                    let fill_rule = match h.style {
                        HatchStyleType::Ignore => FillRule::Winding,
                        _ => FillRule::EvenOdd,
                    };
                    if h.is_solid || h.gradient_color.enabled {
                        let fill_rgb = if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
                            self.lut.resolve_fill(
                                h.gradient_color.colors[0].color,
                                &eff_layer,
                                self.layer_states,
                                parent_rgb,
                            )
                        } else {
                            self.lut.resolve_fill(c.color, &eff_layer, self.layer_states, parent_rgb)
                        };
                        self.fill_world_polys_rule(&loops, fill_rgb, alpha_u8, fill_rule);
                    } else if let Some(pat_segs) = generate_hatch_pattern_segments(
                        h,
                        (ocs_xmin, ocs_ymin, ocs_xmax, ocs_ymax),
                        px_scale,
                        3500,
                    ) {
                        // Build clipped Mask from hatch boundary loops and stroke real vector hatch lines!
                        let mut bpb = PathBuilder::new();
                        let mut any_b = false;
                        for pts in &loops {
                            if pts.len() < 3 {
                                continue;
                            }
                            let (x0, y0) = self.vp.to_px(pts[0].0, pts[0].1);
                            if !x0.is_finite() || !y0.is_finite() {
                                continue;
                            }
                            bpb.move_to(x0, y0);
                            for &(wx, wy) in &pts[1..pts.len().min(65536)] {
                                let (px, py) = self.vp.to_px(wx, wy);
                                if px.is_finite() && py.is_finite() {
                                    bpb.line_to(px, py);
                                }
                            }
                            bpb.close();
                            any_b = true;
                        }
                        if any_b {
                            if let Some(bpath) = bpb.finish() {
                                if let Some(mut hmask) = Mask::new(self.pixmap.width(), self.pixmap.height()) {
                                    hmask.fill_path(&bpath, fill_rule, true, Transform::identity());
                                    if let Some(ref outer) = self.clip_mask {
                                        let od = outer.data();
                                        let hd = hmask.data_mut();
                                        for (m, &o) in hd.iter_mut().zip(od.iter()) {
                                            *m = ((*m as u16 * o as u16) / 255) as u8;
                                        }
                                    }
                                    let mut lpb = PathBuilder::new();
                                    let mut any_l = false;
                                    for ((x0, y0), (x1, y1)) in pat_segs {
                                        let (ox0, oy0) = ocs_xy(h.normal.z, x0, y0);
                                        let (ox1, oy1) = ocs_xy(h.normal.z, x1, y1);
                                        let (wx0, wy0) = mat.apply(ox0, oy0);
                                        let (wx1, wy1) = mat.apply(ox1, oy1);
                                        let (px0, py0) = self.vp.to_px(wx0, wy0);
                                        let (px1, py1) = self.vp.to_px(wx1, wy1);
                                        if px0.is_finite() && py0.is_finite() && px1.is_finite() && py1.is_finite() {
                                            lpb.move_to(px0, py0);
                                            lpb.line_to(px1, py1);
                                            any_l = true;
                                        }
                                    }
                                    if any_l {
                                        if let Some(lpath) = lpb.finish() {
                                            let mut paint = Paint::default();
                                            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha_u8));
                                            paint.anti_alias = true;
                                            let st = Stroke {
                                                width: (self.stroke_w * 0.62).max(0.45),
                                                line_cap: LineCap::Butt,
                                                ..Stroke::default()
                                            };
                                            self.pixmap.stroke_path(
                                                &lpath,
                                                &paint,
                                                &st,
                                                Transform::identity(),
                                                Some(&hmask),
                                            );
                                            self.drawn += 1;
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        // Sub-pixel dense pattern fallback: subtle wash
                        self.fill_world_polys(&loops, rgb, 36);
                    }
                }
            }
            EntityType::Leader(ld) => {
                if ld.vertices.len() >= 2 {
                    let wpts: Vec<(f64, f64)> = ld
                        .vertices
                        .iter()
                        .map(|v| {
                            let (ox, oy) = ocs_xy(ld.normal.z, v.x, v.y);
                            mat.apply(ox, oy)
                        })
                        .collect();
                    self.stroke_world_pts(&wpts, false, rgb, 1.0);
                }
            }
            EntityType::MultiLeader(ml) => {
                for root in &ml.context.leader_roots {
                    let conn = mat.apply(root.connection_point.x, root.connection_point.y);
                    for line in &root.lines {
                        let mut wpts: Vec<(f64, f64)> =
                            line.points.iter().map(|p| mat.apply(p.x, p.y)).collect();
                        if !wpts.is_empty() {
                            let last = wpts[wpts.len() - 1];
                            if (last.0 - conn.0).hypot(last.1 - conn.1) > 1e-6 {
                                wpts.push(conn);
                            }
                            if wpts.len() >= 2 {
                                self.stroke_world_pts(&wpts, false, rgb, 1.0);
                                // Small arrowhead at tip wpts[0]
                                let tip = wpts[0];
                                let nxt = wpts[1];
                                let dx = nxt.0 - tip.0;
                                let dy = nxt.1 - tip.1;
                                let d = dx.hypot(dy);
                                if d > 1e-6 {
                                    let alen = (5.0 / self.vp.scale.max(1e-9)).min(d * 0.35);
                                    let ux = dx / d;
                                    let uy = dy / d;
                                    let px = -uy;
                                    let py = ux;
                                    let base_x = tip.0 + ux * alen;
                                    let base_y = tip.1 + uy * alen;
                                    let aw = alen * 0.32;
                                    self.fill_world_polys(
                                        &[vec![
                                            tip,
                                            (base_x + px * aw, base_y + py * aw),
                                            (base_x - px * aw, base_y - py * aw),
                                        ]],
                                        rgb,
                                        255,
                                    );
                                }
                            }
                        }
                    }
                    // Dogleg landing segment
                    let ld = root.landing_distance.abs();
                    if ld > 1e-6 {
                        let end = mat.apply(
                            root.connection_point.x + root.direction.x * ld,
                            root.connection_point.y + root.direction.y * ld,
                        );
                        self.stroke_world_pts(&[conn, end], false, rgb, 1.0);
                    }
                }
                let txt = strip_mtext_formatting(&ml.context.text_string);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(ml.context.text_location.x, ml.context.text_location.y);
                    self.draw_text_styled(
                        &txt,
                        wx,
                        wy,
                        ml.context.text_height * mat.scale_est(),
                        0.0,
                        0.78,
                        0.0,
                        0.5,
                        rgb,
                    );
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                if !base.block_name.is_empty() && self.doc.block_records.get(&base.block_name).is_some() {
                    self.draw_block(&base.block_name, mat, rgb, &lt_name, &eff_layer, depth, stack);
                } else {
                    let ov = decode_cad_text_rs(&base.text).trim().to_string();
                    let shown = format_dim_override_text(&ov, d.measurement());
                    let (wx, wy) = mat.apply(base.text_middle_point.x, base.text_middle_point.y);
                    let trot = effective_text_rot(base.text_rotation, 1.0, &mat);
                    self.draw_text_styled(&shown, wx, wy, 2.5 * mat.scale_est(), trot, 0.8, 0.5, 0.5, rgb);
                }
            }
            EntityType::Table(tb) => {
                let has_blk = !tb.block_name.is_empty()
                    && self
                        .doc
                        .block_records
                        .get(&tb.block_name)
                        .map(|br| !br.entity_handles.is_empty())
                        .unwrap_or(false);
                if has_blk {
                    let tmat = mat.mul(&Mat2D::from_insert(
                        tb.insertion_point.x,
                        tb.insertion_point.y,
                        1.0,
                        1.0,
                        0.0,
                    ));
                    self.draw_block(&tb.block_name, tmat, rgb, &lt_name, &eff_layer, depth, stack);
                } else if let Some(layout) = MergedTableLayout::from_table(tb) {
                    // Merged-cell-aware geometric rendering of ACAD_TABLE grid + FIELD-resolved cell texts
                    for (x0, x1, y) in layout.horiz_segments() {
                        self.stroke_world_pts(&[mat.apply(x0, y), mat.apply(x1, y)], false, rgb, 0.85);
                    }
                    for (x, y0, y1) in layout.vert_segments() {
                        self.stroke_world_pts(&[mat.apply(x, y0), mat.apply(x, y1)], false, rgb, 0.85);
                    }
                    let base_ch = layout.base_text_height(tb);

                    for (ri, row) in tb.rows.iter().enumerate() {
                        for (ci, cell) in row.cells.iter().enumerate() {
                            let Some((rx0, ry_top, rx1, ry_bot)) = layout.anchor_rect(ri, ci) else {
                                continue;
                            };
                            let ctxt = resolve_table_cell_text(self.doc, cell);
                            if !ctxt.is_empty() {
                                let cw = (rx1 - rx0).abs().max(1.0);
                                let rh = (ry_top - ry_bot).abs().max(1.0);
                                let cx = 0.5 * (rx0 + rx1);
                                let cy = 0.5 * (ry_top + ry_bot);
                                let wf = 0.80f64;
                                let (eff_ch, wrapped) = fit_table_cell_lines(&ctxt, cw, rh, base_ch, wf);
                                let line_step = eff_ch * 1.24;
                                let n_l = wrapped.len() as f64;
                                for (li, line) in wrapped.iter().enumerate() {
                                    let dy = ((n_l - 1.0) * 0.5 - (li as f64)) * line_step;
                                    let (wx, wy) = mat.apply(cx, cy + dy);
                                    self.draw_text_styled(
                                        line,
                                        wx,
                                        wy,
                                        eff_ch * mat.scale_est(),
                                        0.0,
                                        wf,
                                        0.5,
                                        0.5,
                                        rgb,
                                    );
                                }
                            }
                        }
                    }
                } else {
                    self.note_unsupported("ACAD_TABLE_EMPTY");
                }
            }
            EntityType::Text(t) => {
                let underlined = cad_text_has_underline(&t.value);
                let txt = decode_cad_text_with_font_rs(&t.value, self.style_font_name(&t.style))
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    let v_align_default = match t.vertical_alignment {
                        TextVerticalAlignment::Top => 1.0f32,
                        TextVerticalAlignment::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (base_wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &t.style,
                        Some(t.width_factor),
                        t.height,
                        0.88,
                    );
                    let (wf, align_x, align_y) = match t.horizontal_alignment {
                        TextHorizontalAlignment::Center => (base_wf, 0.5f32, v_align_default),
                        TextHorizontalAlignment::Middle => (base_wf, 0.5f32, 0.5f32),
                        TextHorizontalAlignment::Right => (base_wf, 1.0f32, v_align_default),
                        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
                            let p0 = t.insertion_point;
                            let p1 = t.alignment_point.unwrap_or(p0);
                            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
                            let n_ch = txt.chars().count().max(1) as f64;
                            let fit_wf = if span > 1e-3 && eff_h > 1e-6 {
                                (span / (n_ch * eff_h * 0.92)).clamp(0.4, 1.4)
                            } else {
                                base_wf
                            };
                            (fit_wf, 0.0f32, v_align_default)
                        }
                        _ => (base_wf, 0.0f32, v_align_default),
                    };
                    let (ox, oy) = text_anchor_ocs(t);
                    let (wx, wy) = mat.apply(ox, oy);
                    let trot = effective_text_rot(t.rotation, t.normal.z, &mat);
                    self.draw_text_with_style(
                        &t.style,
                        &txt,
                        wx,
                        wy,
                        eff_h * mat.scale_est(),
                        trot,
                        wf,
                        align_x,
                        align_y,
                        underlined,
                        rgb,
                    );
                }
            }
            EntityType::MText(m) => {
                let underlined = cad_text_has_underline(&m.value);
                let raw = decode_cad_text_with_font_rs(&m.value, self.style_font_name(&m.style));
                // Inherit TextStyle.width_factor & fixed_height, then apply leading \H/\W overrides
                let (base_wf, base_h) = resolve_style_wf_h(&self.text_styles, &m.style, None, m.height, 0.78);
                let (h_eff, wf) = parse_mtext_leading_hw(&raw, base_h, base_wf);

                let mtext_rgb = if let Some(aci) = extract_mtext_inline_aci(&raw) {
                    let oc = match aci {
                        0 => acadrust::types::Color::ByBlock,
                        256 => acadrust::types::Color::ByLayer,
                        idx => acadrust::types::Color::from_index(idx),
                    };
                    self.lut.resolve(oc, &eff_layer, self.layer_states, parent_rgb)
                } else {
                    rgb
                };

                let lines = wrap_mtext_lines(&raw, h_eff, wf, m.rectangle_width);
                if lines.is_empty() {
                    return;
                }
                let (align_x, v_mode) = match m.attachment_point {
                    AttachmentPoint::TopLeft => (0.0f32, 0u8),
                    AttachmentPoint::TopCenter => (0.5f32, 0u8),
                    AttachmentPoint::TopRight => (1.0f32, 0u8),
                    AttachmentPoint::MiddleLeft => (0.0f32, 1u8),
                    AttachmentPoint::MiddleCenter => (0.5f32, 1u8),
                    AttachmentPoint::MiddleRight => (1.0f32, 1u8),
                    AttachmentPoint::BottomLeft => (0.0f32, 2u8),
                    AttachmentPoint::BottomCenter => (0.5f32, 2u8),
                    AttachmentPoint::BottomRight => (1.0f32, 2u8),
                };
                let h_world = h_eff * mat.scale_est();
                let line_step = h_eff * 1.32;
                let n_lines = lines.len() as f64;
                let cr = m.rotation.cos();
                let sr = m.rotation.sin();
                let mrot = effective_text_rot(m.rotation, m.normal.z, &mat);
                for (li, line) in lines.iter().enumerate() {
                    let local_dy = match v_mode {
                        0 => -((li as f64) + 0.5) * line_step,
                        1 => ((n_lines - 1.0) * 0.5 - (li as f64)) * line_step,
                        _ => ((n_lines - 1.0) - (li as f64) + 0.5) * line_step,
                    };
                    let lx = m.insertion_point.x - local_dy * sr;
                    let ly = m.insertion_point.y + local_dy * cr;
                    let (wx, wy) = mat.apply(lx, ly);
                    self.draw_text_with_style(&m.style, line, wx, wy, h_world, mrot, wf, align_x, 0.5, underlined, mtext_rgb);
                }
            }
            EntityType::AttributeEntity(att) => {
                if att.flags.invisible {
                    return;
                }
                let underlined = cad_text_has_underline(&att.value);
                let txt = decode_cad_text_with_font_rs(&att.value, self.style_font_name(&att.text_style))
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    let (wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &att.text_style,
                        Some(att.width_factor),
                        att.height,
                        0.88,
                    );
                    let v_align = match att.vertical_alignment {
                        AttVAlign::Top => 1.0f32,
                        AttVAlign::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (align_x, align_y, use_ap) = match att.horizontal_alignment {
                        AttHAlign::Center => (0.5f32, v_align, true),
                        AttHAlign::Middle => (0.5f32, 0.5f32, true),
                        AttHAlign::Right => (1.0f32, v_align, true),
                        _ => (0.0f32, v_align, matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle)),
                    };
                    let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
                    let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
                    let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
                    let (wx, wy) = mat.apply(ox, oy);
                    let arot = effective_text_rot(att.rotation, att.normal.z, &mat);
                    self.draw_text_with_style(
                        &att.text_style,
                        &txt,
                        wx,
                        wy,
                        eff_h * mat.scale_est(),
                        arot,
                        wf,
                        align_x,
                        align_y,
                        underlined,
                        rgb,
                    );
                }
            }
            EntityType::Tolerance(tol) => {
                let txt = strip_mtext_formatting(&tol.text);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                    let rot = effective_text_rot(tol.direction.y.atan2(tol.direction.x), 1.0, &mat);
                    self.draw_text_styled(&txt, wx, wy, 3.0 * mat.scale_est(), rot, 0.85, 0.0, 0.5, rgb);
                }
            }
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                let d = 1.6 / self.vp.scale.max(1e-9);
                self.stroke_world_pts(&[(wx - d, wy), (wx + d, wy)], false, rgb, 0.75);
                self.stroke_world_pts(&[(wx, wy - d), (wx, wy + d)], false, rgb, 0.75);
            }
            EntityType::Ray(r) => {
                let dlen = r.direction.x.hypot(r.direction.y);
                if dlen > 1e-9 {
                    let span = ((self.vp.width as f64).max(self.vp.height as f64) / self.vp.scale.max(1e-9)) * 2.0;
                    let p0 = mat.apply(r.base_point.x, r.base_point.y);
                    let p1 = mat.apply(
                        r.base_point.x + (r.direction.x / dlen) * span,
                        r.base_point.y + (r.direction.y / dlen) * span,
                    );
                    self.stroke_world_pts_dashed(&[p0, p1], false, rgb, lw_mul * 0.75, dash);
                }
            }
            EntityType::XLine(xl) => {
                let dlen = xl.direction.x.hypot(xl.direction.y);
                if dlen > 1e-9 {
                    let span = ((self.vp.width as f64).max(self.vp.height as f64) / self.vp.scale.max(1e-9)) * 2.0;
                    let ux = xl.direction.x / dlen;
                    let uy = xl.direction.y / dlen;
                    let p0 = mat.apply(xl.base_point.x - ux * span, xl.base_point.y - uy * span);
                    let p1 = mat.apply(xl.base_point.x + ux * span, xl.base_point.y + uy * span);
                    self.stroke_world_pts_dashed(&[p0, p1], false, rgb, lw_mul * 0.75, dash);
                }
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() >= 3 {
                    let poly: Vec<(f64, f64)> = verts.iter().map(|v| mat.apply(v.x, v.y)).collect();
                    let bg_rgb = if self.lut.theme == ThemeMode::Dark {
                        (0, 0, 0)
                    } else {
                        (255, 255, 255)
                    };
                    self.fill_world_polys(&[poly], bg_rgb, 255);
                }
            }
            EntityType::Insert(ins) => {
                let old_mask = self.clip_mask.take();
                let old_rect = self.clip_rect_px.take();
                let mut skip_by_xclip = false;
                if let Some((cx0, cy0, cx1, cy1)) =
                    resolve_insert_xclip_wcs_indexed(self.doc, &self.xclip_map, ins)
                {
                    let corners_w = [
                        mat.apply(cx0, cy0),
                        mat.apply(cx1, cy0),
                        mat.apply(cx1, cy1),
                        mat.apply(cx0, cy1),
                    ];
                    let corners_px: Vec<(f32, f32)> = corners_w
                        .iter()
                        .map(|&(wx, wy)| self.vp.to_px(wx, wy))
                        .collect();
                    let mut rx0 = f32::INFINITY;
                    let mut ry0 = f32::INFINITY;
                    let mut rx1 = f32::NEG_INFINITY;
                    let mut ry1 = f32::NEG_INFINITY;
                    let mut pb = PathBuilder::new();
                    pb.move_to(corners_px[0].0, corners_px[0].1);
                    for &(px, py) in &corners_px {
                        rx0 = rx0.min(px);
                        ry0 = ry0.min(py);
                        rx1 = rx1.max(px);
                        ry1 = ry1.max(py);
                    }
                    for &(px, py) in &corners_px[1..] {
                        pb.line_to(px, py);
                    }
                    pb.close();
                    let pw = self.pixmap.width() as f32;
                    let ph = self.pixmap.height() as f32;
                    if rx1 < 0.0 || rx0 > pw || ry1 < 0.0 || ry0 > ph {
                        skip_by_xclip = true;
                    } else if let (Some(cpath), Some(mut xmask)) =
                        (pb.finish(), Mask::new(self.pixmap.width(), self.pixmap.height()))
                    {
                        xmask.fill_path(&cpath, FillRule::Winding, false, Transform::identity());
                        if let Some(ref outer) = old_mask {
                            for (m, &o) in xmask.data_mut().iter_mut().zip(outer.data().iter()) {
                                *m = ((*m as u16 * o as u16) / 255) as u8;
                            }
                        }
                        self.clip_mask = Some(xmask);
                        self.clip_rect_px = Some(match old_rect {
                            Some((ox0, oy0, ox1, oy1)) => {
                                (rx0.max(ox0), ry0.max(oy0), rx1.min(ox1), ry1.min(oy1))
                            }
                            None => (rx0, ry0, rx1, ry1),
                        });
                    } else {
                        self.clip_mask = old_mask.clone();
                        self.clip_rect_px = old_rect;
                    }
                } else {
                    self.clip_mask = old_mask.clone();
                    self.clip_rect_px = old_rect;
                }

                if !skip_by_xclip {
                    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                    let cols = ins.column_count.max(1).min(100) as usize;
                    let rows = ins.row_count.max(1).min(100) as usize;
                    let cr = ins.rotation.cos();
                    let sr = ins.rotation.sin();
                    let eff_sx = mir * ins.x_scale();
                    let eff_rot = mir * ins.rotation;
                    for r in 0..rows {
                        for c in 0..cols {
                            let gx = (c as f64) * ins.column_spacing;
                            let gy = (r as f64) * ins.row_spacing;
                            let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
                            let oy = ins.insert_point.y + gx * sr + gy * cr;
                            let sub_mat = mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
                            self.draw_block(&ins.block_name, sub_mat, rgb, &lt_name, &eff_layer, depth, stack);
                        }
                    }
                }
                self.clip_mask = old_mask;
                self.clip_rect_px = old_rect;

                for att in &ins.attributes {
                    if att.flags.invisible {
                        continue;
                    }
                    let underlined = cad_text_has_underline(&att.value);
                    let txt = decode_cad_text_with_font_rs(&att.value, self.style_font_name(&att.text_style))
                        .trim()
                        .to_string();
                    if !txt.is_empty() {
                        let (wf, eff_h) = resolve_style_wf_h(
                            &self.text_styles,
                            &att.text_style,
                            Some(att.width_factor),
                            att.height,
                            0.88,
                        );
                        let v_align = match att.vertical_alignment {
                            AttVAlign::Top => 1.0f32,
                            AttVAlign::Middle => 0.5f32,
                            _ => 0.0f32,
                        };
                        let (align_x, align_y, use_ap) = match att.horizontal_alignment {
                            AttHAlign::Center => (0.5f32, v_align, true),
                            AttHAlign::Middle => (0.5f32, 0.5f32, true),
                            AttHAlign::Right => (1.0f32, v_align, true),
                            _ => (0.0f32, v_align, matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle)),
                        };
                        let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
                        let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
                        let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
                        let a_layer = if (att.common.layer.is_empty() || att.common.layer == "0") && !eff_layer.is_empty() {
                            eff_layer.as_str()
                        } else {
                            att.common.layer.as_str()
                        };
                        let a_rgb = self.lut.resolve(att.common.color, a_layer, self.layer_states, rgb);
                        let (wx, wy) = mat.apply(ox, oy);
                        let arot = effective_text_rot(att.rotation, att.normal.z, &mat);
                        self.draw_text_with_style(
                            &att.text_style,
                            &txt,
                            wx,
                            wy,
                            eff_h * mat.scale_est(),
                            arot,
                            wf,
                            align_x,
                            align_y,
                            underlined,
                            a_rgb,
                        );
                    }
                }
            }
            EntityType::Solid3D(_)
            | EntityType::Surface(_) => self.note_unsupported("3DSOLID"),
            EntityType::Viewport(_) => {
                if !self.viewport_rendered {
                    self.note_unsupported("VIEWPORT");
                }
            }
            EntityType::RasterImage(img) => {
                self.note_unsupported("IMAGE");
                self.draw_raster_image_placeholder(img, mat);
            }
            EntityType::Ole2Frame(_) => self.note_unsupported("OLE2FRAME"),
            EntityType::Underlay(_) => self.note_unsupported("UNDERLAY"),
            EntityType::Extended(_) => {
                self.draw_proxy_fallback_entity(e, mat, rgb, lw_mul, dash);
            }
            EntityType::Unknown(_) => {
                if !self.draw_proxy_fallback_entity(e, mat, rgb, lw_mul, dash) {
                    self.note_unsupported("UNKNOWN");
                }
            }
            _ => {}
        }
    }
}

#[derive(Serialize)]
pub struct RenderOutcome {
    pub ok: bool,
    pub out_path: String,
    pub layout: String,
    pub width: u32,
    pub height: u32,
    pub size_kb: f64,
    pub bbox: [f64; 4],
    pub doc_cache_hit: bool,
    pub visible_entities: usize,
    pub drawn_primitives: usize,
    pub text_drawn: usize,
    pub unsupported_count: usize,
    pub unsupported_kinds: Vec<String>,
    pub recommend_fallback: bool,
    pub fallback_reason: Option<String>,
}

fn encode_pixmap_jpeg(pixmap: &Pixmap, out_path: &Path, max_kb: usize) -> Result<f64, String> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let w = pixmap.width() as u16;
    let h = pixmap.height() as u16;
    // Convert premultiplied RGBA to RGB (alpha is always 255 on opaque canvas)
    let src = pixmap.data();
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in src.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    let max_bytes = max_kb * 1024;
    let mut best = Vec::new();
    for &q in &[84u8, 76, 68, 60, 52] {
        let mut buf = Vec::with_capacity(65536);
        let enc = Encoder::new(&mut buf, q);
        enc.encode(&rgb, w, h, ColorType::Rgb)
            .map_err(|e| format!("jpeg encode failed: {e}"))?;
        best = buf;
        if best.len() <= max_bytes {
            break;
        }
    }
    fs::write(out_path, &best).map_err(|e| format!("write jpg failed: {e}"))?;
    Ok(((best.len() as f64) / 1024.0 * 10.0).round() / 10.0)
}

fn draw_coord_grid_ruler(ctx: &mut RenderCtx<'_>, bbox: (f64, f64, f64, f64), divs: usize) {
    let w = ctx.pixmap.width() as f32;
    let h = ctx.pixmap.height() as f32;
    let divs = divs.clamp(2, 8);
    let span_x = (bbox.2 - bbox.0).abs().max(1e-6);
    let span_y = (bbox.3 - bbox.1).abs().max(1e-6);

    let mut line_paint = Paint::default();
    line_paint.set_color(SkColor::from_rgba8(30, 90, 170, 72));
    line_paint.anti_alias = true;
    let stroke = Stroke { width: 1.0, ..Stroke::default() };

    for i in 1..divs {
        let fx = (i as f32) / (divs as f32);
        let mut pb = PathBuilder::new();
        pb.move_to(w * fx, 0.0);
        pb.line_to(w * fx, h);
        if let Some(p) = pb.finish() {
            ctx.pixmap.stroke_path(&p, &line_paint, &stroke, Transform::identity(), None);
        }
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, h * fx);
        pb.line_to(w, h * fx);
        if let Some(p) = pb.finish() {
            ctx.pixmap.stroke_path(&p, &line_paint, &stroke, Transform::identity(), None);
        }
    }

    let fmt_tick = |val: f64, span: f64| -> String {
        if span >= 100.0 {
            format!("{val:.0}")
        } else if span >= 10.0 {
            format!("{val:.1}")
        } else {
            format!("{val:.2}")
        }
    };
    let badge_h_world = (11.0 / ctx.vp.scale.max(1e-9)).max(1e-4);
    for i in 0..divs {
        let frac = (i as f64) / (divs as f64);
        let wx = bbox.0 + span_x * frac;
        let wy = bbox.3 - span_y * frac;
        // X-coordinate tick along bottom edge, Y-coordinate tick along left edge
        ctx.draw_text_styled(&fmt_tick(wx, span_x), wx + span_x * 0.008, bbox.1 + span_y * 0.012, badge_h_world, 0.0, 0.85, 0.0, 0.0, (25, 70, 140));
        ctx.draw_text_styled(&fmt_tick(wy, span_y), bbox.0 + span_x * 0.008, wy - span_y * 0.015, badge_h_world, 0.0, 0.85, 0.0, 1.0, (25, 70, 140));
    }
    for col in 0..divs {
        let col_ch = (b'A' + (col as u8)) as char;
        for row in 0..divs {
            let cx = bbox.0 + span_x * ((col as f64) + 0.06) / (divs as f64);
            let cy = bbox.3 - span_y * ((row as f64) + 0.16) / (divs as f64);
            let tag = format!("{col_ch}{}", row + 1);
            ctx.draw_text_styled(&tag, cx, cy, badge_h_world, 0.0, 0.85, 0.0, 1.0, (25, 70, 140));
        }
    }
}

pub fn render_file_impl(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    bbox_override: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: usize,
    font_path: Option<&str>,
) -> Result<RenderOutcome, String> {
    render_file_ex(
        path_str,
        out_path_str,
        layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        None,
        false,
    )
}

/// Build a scalloped (wavy-arc) CAD revision cloud polyline around a screen-space rectangle.
pub(crate) fn scalloped_revcloud_pts(lx: f32, ty: f32, rx: f32, by: f32) -> Vec<(f32, f32)> {
    let corners = [(lx, ty), (rx, ty), (rx, by), (lx, by)];
    let perim = 2.0 * ((rx - lx).abs() + (by - ty).abs());
    let arc_len = (perim / 20.0).clamp(6.0, 18.0);
    let mut out = Vec::new();
    for i in 0..4 {
        let p0 = corners[i];
        let p1 = corners[(i + 1) % 4];
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let edge_len = dx.hypot(dy);
        let n_arcs = (edge_len / arc_len).round().max(2.0) as usize;
        // Outward normal for CW rectangle in Y-down coords: (dy, -dx) / len
        let nx = dy / edge_len.max(1e-4);
        let ny = -dx / edge_len.max(1e-4);
        for a in 0..n_arcs {
            let t0 = a as f32 / n_arcs as f32;
            let t1 = (a + 1) as f32 / n_arcs as f32;
            let a0 = (p0.0 + dx * t0, p0.1 + dy * t0);
            let a1 = (p0.0 + dx * t1, p0.1 + dy * t1);
            let chord = (a1.0 - a0.0).hypot(a1.1 - a0.1);
            let bulge_h = chord * 0.34;
            for s in 0..6 {
                let f = s as f32 / 6.0;
                let sin_f = (std::f32::consts::PI * f).sin();
                let px = a0.0 + (a1.0 - a0.0) * f + nx * bulge_h * sin_f;
                let py = a0.1 + (a1.1 - a0.1) * f + ny * bulge_h * sin_f;
                out.push((px, py));
            }
        }
    }
    out
}

fn collect_xref_insert_boxes(
    parent_doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    xref_map: &HashMap<String, &crate::fidelity_ext::ResolvedXref>,
    parent_mat: Mat2D,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    if depth >= 8 || stack.iter().any(|s| s == &ins.block_name) {
        return;
    }
    let Some(xref) = xref_map.get(&ins.block_name.to_ascii_lowercase()).copied() else {
        return;
    };
    let br_opt = parent_doc.block_records.get(&ins.block_name);
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let cols = ins.column_count.max(1).min(100) as usize;
    let rows = ins.row_count.max(1).min(100) as usize;
    let cr = ins.rotation.cos();
    let sr = ins.rotation.sin();
    let eff_sx = mir * ins.x_scale();
    let eff_rot = mir * ins.rotation;

    let child_xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = xref
        .children
        .iter()
        .map(|c| (c.block_name.to_ascii_lowercase(), c))
        .collect();
    let xref_blk_bboxes = compute_block_bboxes(&xref.doc, &xref.layer_states);
    let xref_xclip = XClipMap::from_doc(&xref.doc);
    let xclip_box = if depth == 0 {
        resolve_insert_xclip_wcs(parent_doc, ins)
    } else {
        None
    };
    let msp_ents: Vec<&EntityType> = xref
        .doc
        .block_records
        .get("*Model_Space")
        .map(|br| {
            br.entity_handles
                .iter()
                .filter_map(|h| xref.doc.get_entity(*h))
                .collect()
        })
        .unwrap_or_default();

    let row_idxs: Vec<usize> = if rows > 1 { vec![0, rows - 1] } else { vec![0] };
    let col_idxs: Vec<usize> = if cols > 1 { vec![0, cols - 1] } else { vec![0] };

    stack.push(ins.block_name.clone());
    for &r in &row_idxs {
        for &c in &col_idxs {
            let gx = (c as f64) * ins.column_spacing;
            let gy = (r as f64) * ins.row_spacing;
            let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
            let oy = ins.insert_point.y + gx * sr + gy * cr;
            let sub_mat = parent_mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
            let eff_mat = if let Some(br) = br_opt {
                if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
                    sub_mat.mul(&Mat2D::from_insert(-br.base_point.x, -br.base_point.y, 1.0, 1.0, 0.0))
                } else {
                    sub_mat
                }
            } else {
                sub_mat
            };

            for &xe in &msp_ents {
                if !entity_is_visible(xe, &xref.layer_states) {
                    continue;
                }
                if let EntityType::Insert(sub_ins) = xe {
                    if child_xref_map.contains_key(&sub_ins.block_name.to_ascii_lowercase()) {
                        let mut sub_out = Vec::new();
                        collect_xref_insert_boxes(
                            &xref.doc,
                            sub_ins,
                            &child_xref_map,
                            eff_mat,
                            cos_a,
                            sin_a,
                            do_rot,
                            depth + 1,
                            stack,
                            &mut sub_out,
                        );
                        if !sub_out.is_empty() {
                            out.extend(sub_out);
                            continue;
                        }
                    }
                }
                if let Some((bx0, by0, bx1, by1)) =
                    entity_bbox_rotated_indexed(&xref.doc, xe, &xref_blk_bboxes, Some(&xref_xclip), 1.0, 0.0, false)
                {
                    let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                    let mut xmin = f64::INFINITY;
                    let mut ymin = f64::INFINITY;
                    let mut xmax = f64::NEG_INFINITY;
                    let mut ymax = f64::NEG_INFINITY;
                    for (cx, cy) in corners {
                        let (wx, wy) = eff_mat.apply(cx, cy);
                        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                        xmin = xmin.min(rx);
                        ymin = ymin.min(ry);
                        xmax = xmax.max(rx);
                        ymax = ymax.max(ry);
                    }
                    if is_finite_box((xmin, ymin, xmax, ymax)) {
                        let mut wb = (xmin, ymin, xmax, ymax);
                        if let Some((cx0, cy0, cx1, cy1)) = xclip_box {
                            let cpts = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)];
                            let mut cxmin = f64::INFINITY;
                            let mut cymin = f64::INFINITY;
                            let mut cxmax = f64::NEG_INFINITY;
                            let mut cymax = f64::NEG_INFINITY;
                            for (px, py) in cpts {
                                let (rx, ry) = if do_rot { rot_xy(px, py, cos_a, sin_a) } else { (px, py) };
                                cxmin = cxmin.min(rx);
                                cymin = cymin.min(ry);
                                cxmax = cxmax.max(rx);
                                cymax = cymax.max(ry);
                            }
                            let ix0 = wb.0.max(cxmin);
                            let iy0 = wb.1.max(cymin);
                            let ix1 = wb.2.min(cxmax);
                            let iy1 = wb.3.min(cymax);
                            if ix1 < ix0 || iy1 < iy0 {
                                continue;
                            }
                            wb = (ix0, iy0, ix1, iy1);
                        }
                        out.push(wb);
                    }
                }
            }
        }
    }
    stack.pop();
}

/// Compute the outlier-trimmed robust viewport bounding box `(xmin, ymin, xmax, ymax)`
/// using the exact same visible-entity, XREF, viewport, and `compute_smart_bbox_rs` logic
/// as `render_file_ex`.
pub(crate) fn compute_robust_bbox_for_doc(
    doc: &CadDocument,
    path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<(f64, f64, f64, f64), String> {
    let layer_states = build_layer_states(doc);
    let (raw_layout, _br_h, ents, _layouts) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let xclip_map = XClipMap::from_doc(doc);
    let resolved_xrefs = crate::fidelity_ext::resolve_xrefs_rs(doc, path, 4);
    let xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();

    let mut vis_count = 0usize;
    let mut boxes = Vec::new();
    let mut xref_boxes_all = Vec::new();
    let mut ps_viewports: Vec<&acadrust::entities::Viewport> = Vec::new();
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        vis_count += 1;
        if let EntityType::Viewport(vpe) = e {
            if is_renderable_ps_viewport(vpe) {
                ps_viewports.push(vpe);
            }
        }
        let eb_opt = entity_bbox_rotated_indexed(doc, e, &blk_bboxes, Some(&xclip_map), cos_a, sin_a, do_rot);
        let mut pushed_xref = false;
        if let EntityType::Insert(ins) = e {
            let tiny_or_none = eb_opt
                .map(|b| (b.2 - b.0).abs() < 1e-6 && (b.3 - b.1).abs() < 1e-6)
                .unwrap_or(true);
            if tiny_or_none && xref_map.contains_key(&ins.block_name.to_ascii_lowercase()) {
                let mut xboxes = Vec::new();
                let mut xstack = Vec::new();
                collect_xref_insert_boxes(
                    doc,
                    ins,
                    &xref_map,
                    Mat2D::identity(),
                    cos_a,
                    sin_a,
                    do_rot,
                    0,
                    &mut xstack,
                    &mut xboxes,
                );
                if !xboxes.is_empty() {
                    boxes.extend(xboxes.iter().copied());
                    xref_boxes_all.extend(xboxes);
                    pushed_xref = true;
                }
            }
        }
        if !pushed_xref {
            if let Some(eb) = eb_opt {
                boxes.push(eb);
            }
        }
    }
    if !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        for vpe in &ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            boxes.push((vpe.center.x - hw, vpe.center.y - hh, vpe.center.x + hw, vpe.center.y + hh));
        }
    }
    if vis_count <= 4 {
        let mut expanded = Vec::new();
        for &e in &ents {
            if !entity_is_visible(e, &layer_states) {
                continue;
            }
            if let EntityType::Insert(ins) = e {
                if resolve_insert_xclip_wcs_indexed(doc, &xclip_map, ins).is_none() {
                    expand_insert_boxes_for_smart_bbox(
                        doc,
                        ins,
                        &layer_states,
                        cos_a,
                        sin_a,
                        do_rot,
                        0,
                        &mut expanded,
                    );
                }
            }
        }
        if expanded.len() >= 12 {
            boxes = expanded;
            boxes.extend(xref_boxes_all);
        }
    }
    Ok(if let Some(sb) = compute_smart_bbox_rs(&boxes) {
        (sb.xmin, sb.ymin, sb.xmax, sb.ymax)
    } else {
        (0.0, 0.0, 100.0, 100.0)
    })
}

pub fn render_file_ex(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    bbox_override: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: usize,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
    coord_grid: bool,
) -> Result<RenderOutcome, String> {
    render_file_with_revclouds(
        path_str,
        out_path_str,
        layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        ctb_path,
        coord_grid,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_file_with_revclouds(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    bbox_override: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: usize,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
    coord_grid: bool,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
) -> Result<RenderOutcome, String> {
    render_file_with_options(
        path_str,
        out_path_str,
        layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        ctb_path,
        coord_grid,
        revcloud_boxes,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_file_with_options(
    path_str: &str,
    out_path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    bbox_override: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: usize,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
    coord_grid: bool,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
    shx_dir: Option<&str>,
) -> Result<RenderOutcome, String> {
    if let Some(b) = bbox_override {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err("InvalidBBox: bbox coordinates must be finite numbers".to_string());
        }
    }
    let path = Path::new(path_str);
    let (doc, probe, doc_hit) = load_cached_doc(path)?;
    let layer_states = build_layer_states(&doc);
    let (raw_layout, _br_h, ents, _layouts) = resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(&doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let xclip_map = XClipMap::from_doc(&doc);
    let resolved_xrefs = crate::fidelity_ext::resolve_xrefs_rs(&doc, path, 4);
    let xref_map: HashMap<String, &crate::fidelity_ext::ResolvedXref> = resolved_xrefs
        .iter()
        .map(|x| (x.block_name.to_ascii_lowercase(), x))
        .collect();

    let mut vis_count = 0usize;
    let mut vis_text_count = 0usize;
    let mut boxes = Vec::new();
    let mut xref_boxes_all = Vec::new();
    let mut ps_viewports: Vec<&acadrust::entities::Viewport> = Vec::new();
    let mut has_image = false;
    let mut has_underlay = false;
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        vis_count += 1;
        match e {
            EntityType::Text(_) | EntityType::MText(_) => vis_text_count += 1,
            EntityType::Viewport(vpe) => {
                if is_renderable_ps_viewport(vpe) {
                    ps_viewports.push(vpe);
                }
            }
            EntityType::RasterImage(_) => has_image = true,
            EntityType::Underlay(_) => has_underlay = true,
            _ => {}
        }
        if bbox_override.is_none() {
            let eb_opt = entity_bbox_rotated_indexed(&doc, e, &blk_bboxes, Some(&xclip_map), cos_a, sin_a, do_rot);
            let mut pushed_xref = false;
            if let EntityType::Insert(ins) = e {
                let tiny_or_none = eb_opt
                    .map(|b| (b.2 - b.0).abs() < 1e-6 && (b.3 - b.1).abs() < 1e-6)
                    .unwrap_or(true);
                if tiny_or_none && xref_map.contains_key(&ins.block_name.to_ascii_lowercase()) {
                    let mut xboxes = Vec::new();
                    let mut xstack = Vec::new();
                    collect_xref_insert_boxes(
                        &doc,
                        ins,
                        &xref_map,
                        Mat2D::identity(),
                        cos_a,
                        sin_a,
                        do_rot,
                        0,
                        &mut xstack,
                        &mut xboxes,
                    );
                    if !xboxes.is_empty() {
                        boxes.extend(xboxes.iter().copied());
                        xref_boxes_all.extend(xboxes);
                        pushed_xref = true;
                    }
                }
            }
            if !pushed_xref {
                if let Some(eb) = eb_opt {
                    boxes.push(eb);
                }
            }
        }
    }
    // Include PaperSpace active viewport frames in framing bbox so viewport-only sheets (e.g. colorwh.dwg) frame tightly
    if bbox_override.is_none() && !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        for vpe in &ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            boxes.push((vpe.center.x - hw, vpe.center.y - hh, vpe.center.x + hw, vpe.center.y + hh));
        }
    }
    if bbox_override.is_none() && vis_count <= 4 {
        let mut expanded = Vec::new();
        for &e in &ents {
            if !entity_is_visible(e, &layer_states) {
                continue;
            }
            if let EntityType::Insert(ins) = e {
                if resolve_insert_xclip_wcs_indexed(&doc, &xclip_map, ins).is_none() {
                    expand_insert_boxes_for_smart_bbox(
                        &doc,
                        ins,
                        &layer_states,
                        cos_a,
                        sin_a,
                        do_rot,
                        0,
                        &mut expanded,
                    );
                }
            }
        }
        if expanded.len() >= 12 {
            boxes = expanded;
            boxes.extend(xref_boxes_all);
        }
    }

    let mut fallback_reason: Option<String> = None;
    if probe.tianzheng_suspected {
        fallback_reason = Some("tianzheng_suspected".to_string());
    } else if probe.unknown_entities > 0 {
        fallback_reason = Some(format!("unknown_entities={}", probe.unknown_entities));
    } else if has_image {
        fallback_reason = Some("unsupported_IMAGE".to_string());
    } else if has_underlay {
        fallback_reason = Some("unsupported_UNDERLAY".to_string());
    }

    let target_bbox = if let Some(b) = bbox_override {
        (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3))
    } else if let Some(sb) = compute_smart_bbox_rs(&boxes) {
        let max_dim = sb.width.max(sb.height).max(1e-9);
        let px = (sb.width * 0.025).max(max_dim * 0.005);
        let py = (sb.height * 0.025).max(max_dim * 0.005);
        (sb.xmin - px, sb.ymin - py, sb.xmax + px, sb.ymax + py)
    } else {
        (0.0, 0.0, 100.0, 100.0)
    };

    let theme_mode = match theme {
        "dark" => ThemeMode::Dark,
        "bw" => ThemeMode::Bw,
        _ => ThemeMode::Light,
    };
    let ctb_map = ctb_path.map(|cp| parse_ctb_file(Path::new(cp))).filter(|m| !m.is_empty());
    let vp = Viewport::new(target_bbox, max_px, ucs_deg);
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());
    let mut pixmap = Pixmap::new(vp.width, vp.height).ok_or_else(|| "Failed to allocate Pixmap".to_string())?;
    let bg = if theme_mode == ThemeMode::Dark {
        SkColor::from_rgba8(0, 0, 0, 255)
    } else {
        SkColor::from_rgba8(255, 255, 255, 255)
    };
    pixmap.fill(bg);

    let font = load_font(font_path);
    let stroke_w = 0.95f32;
    let (linetypes, lt_by_handle) = build_linetype_tables(&doc);
    let global_lt_scale = doc.header.linetype_scale.abs().max(1e-4);
    let mut ctx = RenderCtx {
        doc: &doc,
        layer_states: &layer_states,
        text_styles: build_text_style_map(&doc),
        text_style_fonts: build_text_style_font_map(&doc),
        shx_registry: cached_shx_registry(shx_dir.filter(|s| !s.trim().is_empty()).map(Path::new)),
        xref_map,
        xclip_map: xclip_map.clone(),
        linetypes,
        lt_by_handle,
        global_lt_scale,
        vp: &vp,
        lut: &lut,
        pixmap,
        clip_mask: None,
        clip_rect_px: None,
        vp_frozen_layers: HashSet::new(),
        font,
        glyph_cache: HashMap::with_capacity(256),
        stroke_w,
        subpixel_cull: vis_count > 60_000,
        label_occ: if vis_text_count > 4_000 {
            let gw = ((vp.width as usize) + 3) / 4;
            let gh = ((vp.height as usize) + 3) / 4;
            Some((vec![0u8; gw.max(1) * gh.max(1)], gw.max(1), gh.max(1)))
        } else {
            None
        },
        halo_rgb: if theme_mode == ThemeMode::Dark { (0, 0, 0) } else { (255, 255, 255) },
        drawn: 0,
        text_drawn: 0,
        viewport_rendered: false,
        unsupported_count: 0,
        unsupported_kinds: Vec::new(),
    };

    let default_rgb = match theme_mode {
        ThemeMode::Dark => (232, 236, 242),
        _ => (22, 27, 34),
    };
    let mut stack = Vec::new();

    // Render ModelSpace through each active PaperSpace VIEWPORT (clipped with tiny-skia Mask!)
    if !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        let layer_name_by_handle: HashMap<Handle, String> = doc
            .layers
            .iter()
            .map(|ly| (ly.handle, ly.name.clone()))
            .collect();
        let msp_ents: Vec<&EntityType> = doc
            .block_records
            .get("*Model_Space")
            .map(|br| {
                br.entity_handles
                    .iter()
                    .filter_map(|h| doc.get_entity(*h))
                    .collect()
            })
            .unwrap_or_default();

        for vpe in &ps_viewports {
            let hw = vpe.width * 0.5;
            let hh = vpe.height * 0.5;
            let (px0, py0) = vp.to_px(vpe.center.x - hw, vpe.center.y + hh);
            let (px1, py1) = vp.to_px(vpe.center.x + hw, vpe.center.y - hh);
            let rx0 = px0.min(px1).clamp(0.0, vp.width as f32);
            let ry0 = py0.min(py1).clamp(0.0, vp.height as f32);
            let rx1 = px0.max(px1).clamp(0.0, vp.width as f32);
            let ry1 = py0.max(py1).clamp(0.0, vp.height as f32);
            if rx1 - rx0 < 1.0 || ry1 - ry0 < 1.0 {
                continue;
            }
            if let Some(mut mask) = Mask::new(vp.width, vp.height) {
                if let Some(rect) = Rect::from_ltrb(rx0, ry0, rx1, ry1) {
                    let clip_path = PathBuilder::from_rect(rect);
                    mask.fill_path(&clip_path, FillRule::Winding, false, Transform::identity());
                    ctx.clip_mask = Some(mask);
                    ctx.clip_rect_px = Some((rx0, ry0, rx1, ry1));
                }
            }
            ctx.vp_frozen_layers.clear();
            for fh in &vpe.frozen_layers {
                if let Some(lname) = layer_name_by_handle.get(fh) {
                    ctx.vp_frozen_layers.insert(lname.to_ascii_lowercase());
                }
            }
            let vp_mat = viewport_model_to_paper_mat(vpe);
            let old_subpixel = ctx.subpixel_cull;
            ctx.subpixel_cull = msp_ents.len() > 60_000;
            let drawn_before = ctx.drawn;
            for &me in &msp_ents {
                ctx.draw_entity(me, vp_mat, default_rgb, "continuous", "", 0, &mut stack);
            }
            if ctx.drawn > drawn_before {
                ctx.viewport_rendered = true;
            }
            ctx.subpixel_cull = old_subpixel;
            ctx.clip_mask = None;
            ctx.clip_rect_px = None;
            ctx.vp_frozen_layers.clear();
        }
    }

    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        if let Some(eb) = entity_bbox_rotated_indexed(&doc, e, &blk_bboxes, Some(&xclip_map), cos_a, sin_a, do_rot) {
            if !vp.box_intersects(eb) {
                continue;
            }
            if ctx.subpixel_cull
                && !matches!(
                    e,
                    EntityType::Text(_)
                        | EntityType::MText(_)
                        | EntityType::AttributeEntity(_)
                        | EntityType::Tolerance(_)
                        | EntityType::Table(_)
                        | EntityType::Dimension(_)
                        | EntityType::MultiLeader(_)
                        | EntityType::Point(_)
                        | EntityType::Ray(_)
                        | EntityType::XLine(_)
                )
                && (eb.2 - eb.0) * vp.scale < 0.35
                && (eb.3 - eb.1) * vp.scale < 0.35
            {
                continue;
            }
        }
        ctx.draw_entity(e, Mat2D::identity(), default_rgb, "continuous", "", 0, &mut stack);
    }

    // Draw wavy scalloped CAD revision clouds + tinted highlights for `diff --jpg`
    for &(rx0, ry0, rx1, ry1, rgb_col) in revcloud_boxes {
        let (px0, py0) = ctx.vp.to_px(rx0, ry0);
        let (px1, py1) = ctx.vp.to_px(rx1, ry1);
        let lx = px0.min(px1) - 6.0;
        let rx = px0.max(px1) + 6.0;
        let ty = py0.min(py1) - 6.0;
        let by = py0.max(py1) + 6.0;
        let cloud_pts = scalloped_revcloud_pts(lx, ty, rx, by);
        if cloud_pts.len() >= 3 {
            let mut pb = PathBuilder::new();
            pb.move_to(cloud_pts[0].0, cloud_pts[0].1);
            for &(cx, cy) in &cloud_pts[1..] {
                pb.line_to(cx, cy);
            }
            pb.close();
            if let Some(p) = pb.finish() {
                let mut fpaint = Paint::default();
                fpaint.set_color(SkColor::from_rgba8(rgb_col[0], rgb_col[1], rgb_col[2], 36));
                fpaint.anti_alias = true;
                ctx.pixmap.fill_path(&p, &fpaint, FillRule::Winding, Transform::identity(), None);
                let mut spaint = Paint::default();
                spaint.set_color(SkColor::from_rgba8(rgb_col[0], rgb_col[1], rgb_col[2], 235));
                spaint.anti_alias = true;
                let st = Stroke {
                    width: 2.0,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                ctx.pixmap.stroke_path(&p, &spaint, &st, Transform::identity(), None);
            }
        }
    }

    if coord_grid {
        draw_coord_grid_ruler(&mut ctx, target_bbox, 4);
    }

    if fallback_reason.is_none() && ctx.unsupported_count > 0 {
        for &k in &ctx.unsupported_kinds {
            if matches!(k, "IMAGE" | "UNDERLAY" | "UNKNOWN") {
                fallback_reason = Some(format!("unsupported_{k}"));
                break;
            }
            if k == "3DSOLID"
                && ((ctx.unsupported_count >= 5 && ctx.unsupported_count * 2 >= vis_count.max(1))
                    || (ctx.unsupported_count >= 10 && ctx.drawn < ctx.unsupported_count))
            {
                fallback_reason = Some("unsupported_3DSOLID".to_string());
                break;
            }
        }
    }
    if fallback_reason.is_none() && ctx.drawn == 0 && vis_count > 0 {
        fallback_reason = Some("zero_drawn_primitives".to_string());
    }

    let size_kb = encode_pixmap_jpeg(&ctx.pixmap, Path::new(out_path_str), max_kb)?;
    Ok(RenderOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        layout: decode_cad_text_rs(&raw_layout),
        width: vp.width,
        height: vp.height,
        size_kb,
        bbox: [target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3],
        doc_cache_hit: doc_hit,
        visible_entities: vis_count,
        drawn_primitives: ctx.drawn,
        text_drawn: ctx.text_drawn,
        unsupported_count: ctx.unsupported_count,
        unsupported_kinds: ctx.unsupported_kinds.into_iter().map(String::from).collect(),
        recommend_fallback: fallback_reason.is_some(),
        fallback_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Insert, Line};
    use acadrust::tables::BlockRecord;
    use acadrust::{DxfWriter, Vector3};

    #[test]
    fn test_proxy_stub_text_filter_and_height_cap() {
        assert!(should_skip_proxy_stub_text("AecDbWall (AecArchBase70)", false, true));
        assert!(should_skip_proxy_stub_text("AcDbProxyEntity", false, true));
        assert!(should_skip_proxy_stub_text("Custom Proxy Label", false, true));
        assert!(!should_skip_proxy_stub_text("Room 101", false, true));
        assert!(!should_skip_proxy_stub_text("[PROXY: AcDbWall]", true, true));
        assert!(!should_skip_proxy_stub_text("AecDbWall (AecArchBase70)", false, false));

        assert!((cap_proxy_text_height(20.0, 1.0, Some(8.0)) - 2.0).abs() < 1e-6);
        assert!((cap_proxy_text_height(5.0, 1.0, Some(0.2)) - 0.5).abs() < 1e-6);
        assert!((cap_proxy_text_height(1.2, 1.0, Some(10.0)) - 1.2).abs() < 1e-6);
    }

    #[test]
    fn test_xref_auto_bbox_frames_child_geometry() {
        let dir = std::env::temp_dir().join(format!("cadpeek_rs_xref_bbox_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let child_dxf = dir.join("child.dxf");
        let parent_dxf = dir.join("parent.dxf");
        let out_jpg = dir.join("out.jpg");

        let mut cdoc = CadDocument::new();
        let mut circle = Circle::default();
        circle.center = Vector3::new(200.0, 300.0, 0.0);
        circle.radius = 40.0;
        cdoc.add_entity(EntityType::Circle(circle)).unwrap();
        DxfWriter::new(&cdoc).write_to_file(&child_dxf).unwrap();

        let mut pdoc = CadDocument::new();
        let mut br = BlockRecord::new("CHILD_XREF");
        br.flags.is_xref = true;
        br.xref_path = "child.dxf".to_string();
        pdoc.block_records.add(br).unwrap();

        let mut line = Line::default();
        line.start = Vector3::new(0.0, 0.0, 0.0);
        line.end = Vector3::new(10.0, 10.0, 0.0);
        pdoc.add_entity(EntityType::Line(line)).unwrap();

        let ins = Insert::new("CHILD_XREF", Vector3::new(0.0, 0.0, 0.0));
        pdoc.add_entity(EntityType::Insert(ins)).unwrap();
        DxfWriter::new(&pdoc).write_to_file(&parent_dxf).unwrap();

        let outcome = render_file_ex(
            parent_dxf.to_str().unwrap(),
            out_jpg.to_str().unwrap(),
            "Model",
            true,
            "light",
            None,
            800,
            120,
            None,
            None,
            false,
        )
        .unwrap();

        assert!(outcome.bbox[0] <= 0.0 && outcome.bbox[2] >= 240.0, "bbox={:?}", outcome.bbox);
        assert!(outcome.bbox[1] <= 0.0 && outcome.bbox[3] >= 340.0, "bbox={:?}", outcome.bbox);
        assert!(outcome.drawn_primitives >= 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
