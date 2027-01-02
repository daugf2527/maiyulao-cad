//! Pure-Rust headless 2D CAD rasterizer (`tiny-skia` + zero-copy `ttf-parser` lazy glyph rasterizer)
//! consuming the single unified `RichSceneIR` frontend (`rich_ir::normalize`).
//!
//! Zero C/C++ library dependencies -> 100% ABI-safe inside CPython alongside PyMuPDF/GEOS/NumPy.
//! Includes real-time 255-ACI WCAG light/dark contrast LUT (zero document mutation),
//! `.ctb` plot-style support, SHX + CJK TTF text, dense-GIS label de-confliction,
//! clipped vector hatches, embedded `RasterImage`s, and adaptive JPEG compression.

pub use crate::render_vello::RenderBackend;
use crate::ctb::CtbMap;
use crate::rich_ir::{
    build_rich_scene_ir_prepared_with_font, PreparedLayout, ResolvedColor, RichBuildOptions, RichFillRule,
    GradientFillMeta, RichPrimitive, RichSceneIR, StyleEntry,
};
use crate::rot_xy;
use acadrust::{CadDocument, Color, Handle};
use crate::lazy_font::{GlyphMetrics as Metrics, LazyFont as Font};
use serde::Serialize;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tiny_skia::{
    BlendMode, Color as SkColor, FillRule, FilterQuality, LineCap, LineJoin, Mask, Paint,
    PathBuilder, Pixmap, PixmapPaint, PixmapRef, Stroke, StrokeDash, Transform,
};

// ---------------------------------------------------------------------------
// Global CJK Font cache + SHX Registry cache + CadDocument cache wrapper
// ---------------------------------------------------------------------------
struct CachedFont {
    source: String,
    requested_face: u32,
    version: Option<crate::cache_version::FileVersion>,
    bytes: usize,
    font: Arc<Font>,
}

static FONT_CACHE: OnceLock<Mutex<Vec<CachedFont>>> = OnceLock::new();
static FONT_BUILD_LOCKS: crate::cache_version::KeyLocks = crate::cache_version::KeyLocks::new();
static FONT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Serialize, Clone, Default, Debug)]
pub struct MissingGlyphsReport {
    pub count: usize,
    pub unique_chars: usize,
    pub samples: Vec<String>,
    pub font_used: Option<String>,
    /// Human-actionable remediation hint (install/pass a covering font).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
    /// True when some missing chars are dropped inside SHX-stroke layout — passing
    /// a TTF cannot recover those; only the real SHX font files can.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shx_dropped: bool,
}

pub(crate) const RASTER_MIN_TEXT_PX_H: f64 = 1.5;

/// `true` when the full-image raster replaces a run's glyphs with a greeking bar
/// (`draw_text_styled_u` / `draw_text_with_shx` compare the same f32 em height).
#[inline]
pub(crate) fn raster_greeks_text(em_px: f64) -> bool {
    (em_px as f32) < RASTER_MIN_TEXT_PX_H as f32
}

/// World width of a greeked TTF run: the primary font's em advances, the same estimate
/// the raster strokes its greeking bar with, so the labels sidecar boxes that bar (#1366).
pub(crate) fn greeking_ttf_width_world(font: &Font, text: &str, height_world: f64, width_factor: f64) -> f64 {
    height_world.abs()
        * crate::rich_ir::text_layout::EM_PER_HEIGHT
        * f64::from(crate::rich_ir::text_layout::horizontal_scale(width_factor))
        * text.chars().map(|ch| font.advance_width(ch, 1.0) as f64).sum::<f64>()
}

/// Advance of a character the run's SHX fonts lack: the primary TTF, else the first fallback
/// font covering it (the chain the raster draws the fallback span with), else the SHX engine's
/// fixed `0.6·h·wf` (ASCII) / `1.0·h·wf` estimate. With no primary TTF the raster draws no
/// fallback span, so the fixed estimate applies.
pub(crate) fn shx_missing_char_advance(
    font: Option<&Font>,
    fallbacks: &[Arc<Font>],
    ch: char,
    h: f64,
    wf: f64,
) -> f64 {
    let ttf = font.and_then(|pf| {
        if pf.lookup_glyph_index(ch) != 0 {
            Some(pf)
        } else {
            fallbacks.iter().find(|fb| fb.lookup_glyph_index(ch) != 0).map(Arc::as_ref)
        }
    });
    ttf.map(|ff| {
        let em = (h * crate::rich_ir::text_layout::EM_PER_HEIGHT) as f32;
        (ff.advance_width(ch, em) * (wf as f32)) as f64
    })
    .unwrap_or(if ch.is_ascii() { 0.6 * h * wf } else { h * wf })
}

/// Hybrid SHX layout the raster strokes a run with (same tab expansion, same missing-glyph
/// advances), shared by `draw_text_with_shx` and the labels sidecar so both size the run,
/// its alignment shift and its greeking bar identically (#1366). `None` when the run names no
/// SHX font or no SHX glyph strokes at all; callers then take the TTF path.
pub(crate) fn layout_shx_for_raster(
    reg: &crate::shx_font::ShxFontRegistry,
    placement: &TextPlacement<'_>,
    font: Option<&Font>,
    fallbacks: &[Arc<Font>],
) -> Option<crate::shx_font::ShxHybridLayout> {
    let TextPlacement { text, height_world, width_factor, primary_font, big_font, .. } = *placement;
    if primary_font.is_empty() && big_font.is_empty() {
        return None;
    }
    let expanded_owned: Option<String> = (text.contains('\t') || text.contains('\r'))
        .then(|| expand_single_line_tabs(text, 512).into_iter().collect());
    let shx_text = expanded_owned.as_deref().unwrap_or(text);
    reg.layout_shx_hybrid(
        shx_text,
        (primary_font, big_font),
        (height_world.abs(), width_factor),
        |ch, h, wf| shx_missing_char_advance(font, fallbacks, ch, h, wf),
    )
}

pub(crate) const MISSING_GLYPHS_REMEDIATION: &str =
    "install a font covering these characters or pass --font / set MAIYULAO_CAD_FONT";

pub(crate) const MISSING_GLYPHS_REMEDIATION_SHX: &str =
    "some characters are dropped inside SHX-stroke layout which TTF substitution cannot reach: provide the referenced .shx font files in the drawing directory (or fonts or shx subfolder), via --shx-dir, or MAIYULAO_SHX_DIR / CADPEEK_SHX_DIR (and/or pass --font for non-SHX text)";

pub(crate) fn missing_glyphs_degraded_reason(mg: &MissingGlyphsReport) -> String {
    format!("missing_font_glyphs({}chars x{})", mg.unique_chars, mg.count)
}

pub(crate) fn merge_missing_glyphs(
    reports: impl IntoIterator<Item = MissingGlyphsReport>,
) -> Option<MissingGlyphsReport> {
    let mut total_count = 0usize;
    let mut uniq: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut font_used: Option<String> = None;
    let mut shx_dropped_any = false;
    for r in reports {
        if r.count == 0 {
            continue;
        }
        total_count += r.count;
        shx_dropped_any |= r.shx_dropped;
        if font_used.is_none() {
            font_used = r.font_used;
        }
        for s in r.samples {
            uniq.insert(s);
        }
    }
    if total_count == 0 {
        return None;
    }
    let unique_chars = uniq.len();
    let samples: Vec<String> = uniq.into_iter().take(16).collect();
    Some(MissingGlyphsReport {
        count: total_count,
        unique_chars,
        samples,
        font_used,
        remediation: Some(
            if shx_dropped_any {
                MISSING_GLYPHS_REMEDIATION_SHX
            } else {
                MISSING_GLYPHS_REMEDIATION
            }
            .to_string(),
        ),
        shx_dropped: shx_dropped_any,
    })
}

pub(crate) fn load_fallback_fonts(exclude_source: Option<&str>) -> Vec<Arc<Font>> {
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/arphic/uming.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuMathTeXGyre.ttf",
        "/Library/Fonts/Arial Unicode.ttf",
        "/System/Library/Fonts/PingFang.ttc",
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\arial.ttf",
    ];
    let mut out: Vec<Arc<Font>> = Vec::new();
    for path in CANDIDATES {
        if out.len() >= 4 {
            break;
        }
        if exclude_source.is_some_and(|ex| ex == *path) {
            continue;
        }
        if let Some((f, used)) = load_font_with_source(Some(path)) {
            if exclude_source.is_some_and(|ex| ex == used) {
                continue;
            }
            if !out.iter().any(|prev| Arc::ptr_eq(prev, &f)) {
                out.push(f);
            }
        }
    }
    out
}

pub(crate) fn scan_ir_missing_glyphs(
    ir: &RichSceneIR,
    font: Option<&Font>,
    font_source: Option<&str>,
    shx_reg: Option<&crate::shx_font::ShxFontRegistry>,
    raster_cull: Option<(f64, f64)>,
) -> Option<MissingGlyphsReport> {
    let fallbacks = load_fallback_fonts(font_source);
    let ttf_cov = |ch: char| {
        font.is_some_and(|f| f.lookup_glyph_index(ch) != 0)
            || fallbacks.iter().any(|f| f.lookup_glyph_index(ch) != 0)
    };
    let mut total_missing = 0usize;
    let mut shx_dropped = false;
    let mut uniq: std::collections::BTreeSet<char> = std::collections::BTreeSet::new();
    for prim in &ir.primitives {
        if let RichPrimitive::PositionedText(d) = prim {
            if let Some((px_scale, min_px)) = raster_cull {
                let px_h = d.height_world.abs()
                    * px_scale
                    * crate::rich_ir::text_layout::EM_PER_HEIGHT;
                if px_h < min_px {
                    continue;
                }
            }
            let shx_cov = |ch: char| {
                shx_reg.is_some_and(|reg| {
                    let has_glyph = |name: &str| {
                        !name.is_empty()
                            && reg
                                .get(name)
                                .and_then(|f| f.encode_char(ch).and_then(|c| f.decode_glyph(c, 1.0, 1.0)))
                                .is_some()
                    };
                    has_glyph(&d.primary_font) || has_glyph(&d.big_font)
                })
            };
            let any_shx = shx_reg.is_some()
                && d.text
                    .chars()
                    .any(|ch| !ch.is_whitespace() && !ch.is_control() && shx_cov(ch));
            for ch in d.text.chars() {
                if ch.is_whitespace() || ch.is_control() {
                    continue;
                }
                let missing = !((any_shx && shx_cov(ch)) || ttf_cov(ch));
                if missing {
                    total_missing += 1;
                    uniq.insert(ch);
                    if any_shx {
                        shx_dropped = true;
                    }
                }
            }
        }
    }
    if total_missing == 0 {
        return None;
    }
    let unique_chars = uniq.len();
    let samples: Vec<String> = uniq.into_iter().take(16).map(|c| c.to_string()).collect();
    Some(MissingGlyphsReport {
        count: total_missing,
        unique_chars,
        samples,
        font_used: font_source.map(String::from),
        remediation: Some(
            if shx_dropped {
                MISSING_GLYPHS_REMEDIATION_SHX
            } else {
                MISSING_GLYPHS_REMEDIATION
            }
            .to_string(),
        ),
        shx_dropped,
    })
}

fn lock_vec_cache<T>(m: &Mutex<Vec<T>>) -> std::sync::MutexGuard<'_, Vec<T>> {
    m.lock().unwrap_or_else(|e| {
        let mut g = e.into_inner();
        g.clear();
        g
    })
}

#[cfg(test)]
pub(crate) use cad_shx::cached_shx_registry;
pub(crate) use cad_shx::cached_shx_registry_for_drawing;

pub(crate) fn build_text_style_font_map(doc: &CadDocument) -> HashMap<String, (String, String)> {
    let mut m = HashMap::with_capacity(doc.text_styles.len() + 1);
    for ts in doc.text_styles.iter() {
        m.insert(
            ts.name.to_ascii_lowercase(),
            (ts.font_file.clone(), ts.big_font_file.clone()),
        );
    }
    crate::text_decode::alias_empty_text_style_to_standard(&mut m);
    m
}

pub fn clear_rust_doc_cache() {
    crate::clear_cad_doc_cache();
}

pub(crate) fn clear_typeface_cache() {
    let dropped_fonts = {
        let mut g = lock_vec_cache(FONT_CACHE.get_or_init(Mutex::default));
        FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::mem::take(&mut *g)
    };
    drop(dropped_fonts);
    lock_font_misses(&FONTS_WITHOUT_CJK).clear();
}

pub fn clear_font_caches() {
    clear_typeface_cache();
    cad_shx::clear_shx_registry_cache();
}

pub use crate::doc_loader::load_cached_doc;

fn font_cache_limits() -> cad_shx::CacheLimits {
    let cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
    cad_shx::CacheLimits { max_entries: cfg.font_cache_entries, max_bytes: cfg.font_cache_bytes() }
}

/// Insert `entry` as the newest one, returning the entries it replaced or pushed out.
fn insert_cached_font(
    cache: &mut Vec<CachedFont>,
    entry: CachedFont,
    limits: &cad_shx::CacheLimits,
) -> Vec<CachedFont> {
    let replaced = cache
        .iter()
        .position(|e| e.source == entry.source && e.requested_face == entry.requested_face)
        .map(|pos| cache.remove(pos));
    cache.push(entry);
    let mut evicted = limits.evict_oldest(cache, |e| e.bytes);
    evicted.extend(replaced);
    evicted
}

pub(crate) fn load_font_with_source_checked(
    font_path: Option<&str>,
) -> (Option<(Arc<Font>, String)>, Option<String>) {
    let explicit = font_path.map(str::trim).filter(|s| !s.is_empty());
    let loaded = load_font_with_source(explicit);
    let warning = if let Some(req) = explicit {
        let matched = loaded.as_ref().is_some_and(|(_, used)| {
            used == req
                || Path::new(used).canonicalize().ok() == Path::new(req).canonicalize().ok()
        });
        if matched {
            None
        } else {
            Some(format!("font_unavailable({req})"))
        }
    } else {
        None
    };
    (loaded, warning)
}

pub(crate) fn load_font_with_source(font_path: Option<&str>) -> Option<(Arc<Font>, String)> {
    use crate::cache_version::{FileVersion, MAX_LOAD_ATTEMPTS};
    let cache = FONT_CACHE.get_or_init(|| {
        crate::ensure_cache_eviction_hooks_registered();
        Mutex::new(Vec::new())
    });
    // Resolve again so a newly installed, higher-priority font replaces a fallback.
    for _ in 0..MAX_LOAD_ATTEMPTS {
        let source = select_font_source(font_path)?;
        let key = FONT_BUILD_LOCKS.acquire(&source.path);
        let _guard = crate::cache_version::wait_for_key(&key).ok()?;
        let matches = |entry: &CachedFont| {
            entry.source == source.path && entry.requested_face == source.index
        };
        let (generation, cached) = {
            let g = lock_vec_cache(cache);
            (FONT_GENERATION.load(std::sync::atomic::Ordering::Relaxed),
             g.iter().find(|e| matches(e)).map(|e| (e.version, Arc::clone(&e.font))))
        };
        let path = Path::new(&source.path);
        let version = if source.embedded.is_some() {
            None
        } else {
            Some(FileVersion::read(path, cached.as_ref().and_then(|(v, _)| *v)).ok()?)
        };
        if let Some((old, font)) = cached {
            if version == old {
                let mut g = lock_vec_cache(cache);
                if let Some(pos) = g.iter().position(|e| Arc::ptr_eq(&e.font, &font)) {
                    let entry = g.remove(pos);
                    g.push(entry);
                }
                return Some((font, source.path));
            }
        }
        let bytes = source.read()?;
        if version.is_some_and(|v| !v.unchanged(path)) {
            continue;
        }
        let font_bytes = bytes.len();
        // `LazyFont::from_bytes` falls back to face 0 internally without cloning the TTC buffer.
        let font = Font::from_bytes(bytes, source.index).map(Arc::new)?;
        let limits = font_cache_limits();
        let evicted = {
            let mut g = lock_vec_cache(cache);
            if FONT_GENERATION.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return Some((font, source.path));
            }
            let entry = CachedFont {
                source: source.path.clone(),
                requested_face: source.index,
                version,
                bytes: font_bytes,
                font: Arc::clone(&font),
            };
            insert_cached_font(&mut g, entry, &limits)
        };
        drop(evicted);
        return Some((font, source.path));
    }
    None
}

pub(crate) fn load_font(font_path: Option<&str>) -> Option<Arc<Font>> {
    load_font_with_source(font_path).map(|(f, _)| f)
}

/// Load a TTF/OTF font matching `style_font` by exact path or case-insensitive basename under
/// configured font scan roots. Never substitutes a fallback font, so callers measuring real
/// DXF text-style widths never mistake another typeface's metrics for the requested style.
pub(crate) fn load_exact_style_font(style_font: &str) -> Option<Arc<Font>> {
    let req = style_font.trim();
    if req.is_empty() {
        return None;
    }
    let req_path = Path::new(req);
    let exact_path = if req_path.is_file() {
        Some(req.to_owned())
    } else {
        let wanted = req_path.file_name()?.to_str()?.to_ascii_lowercase();
        let cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
        let roots = font_scan_roots(&cfg);
        discover_fonts_in_dirs(&roots).into_iter().find(|p| {
            Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase() == wanted)
        })
    }?;
    let (font, used) = load_font_with_source(Some(&exact_path))?;
    let matched = used == exact_path
        || Path::new(&used).canonicalize().ok() == Path::new(&exact_path).canonicalize().ok();
    matched.then_some(font)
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
    // WCAG 2.1 §1.4.11 non-text contrast (>= 3.0:1 against white paper L = 1.0).
    const WCAG_LIGHT_CONTRAST: f64 = 3.0;
    if let Some(aci) = aci_opt {
        match aci {
            // ACI 2 yellow -> warm CAD gold (3.04:1 on white) instead of muddy dark olive.
            2 => return (184, 134, 11),
            7 | 255 => return (22, 27, 34),
            8 => return (108, 108, 108),
            9 => return (142, 142, 142),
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
    if max_c - min_c <= 22 {
        if min_c >= 242 {
            return (22, 27, 34);
        }
        if lum > 0.55 {
            let f = 0.72;
            return (
                ((rgb.0 as f64) * f).round().clamp(0.0, 175.0) as u8,
                ((rgb.1 as f64) * f).round().clamp(0.0, 175.0) as u8,
                ((rgb.2 as f64) * f).round().clamp(0.0, 175.0) as u8,
            );
        }
        return rgb;
    }
    if (1.05 / (lum + 0.05)) >= WCAG_LIGHT_CONTRAST {
        return rgb;
    }
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let r = ((rgb.0 as f64) * mid).round() as u8;
        let g = ((rgb.1 as f64) * mid).round() as u8;
        let b = ((rgb.2 as f64) * mid).round() as u8;
        if (1.05 / (rel_lum(r, g, b) + 0.05)) >= WCAG_LIGHT_CONTRAST {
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
        ((rgb.0 as f64) + (255.0 - rgb.0 as f64) * hi)
            .round()
            .clamp(0.0, 255.0) as u8,
        ((rgb.1 as f64) + (255.0 - rgb.1 as f64) * hi)
            .round()
            .clamp(0.0, 255.0) as u8,
        ((rgb.2 as f64) + (255.0 - rgb.2 as f64) * hi)
            .round()
            .clamp(0.0, 255.0) as u8,
    )
}

/// Font directories to scan, user directories first (XDG precedence).
fn font_scan_roots(cfg: &cad_runtime::runtime_config::RuntimeConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(xdg) = cfg.xdg_data_home.as_deref().filter(|v| !v.is_empty()) {
        roots.push(Path::new(xdg).join("fonts"));
    }
    if let Some(home) = cfg.home_dir.as_deref().filter(|v| !v.is_empty()) {
        roots.push(Path::new(home).join(".local/share/fonts"));
        roots.push(Path::new(home).join(".fonts"));
    }
    roots.push(PathBuf::from("/usr/local/share/fonts"));
    roots.push(PathBuf::from("/usr/share/fonts"));
    roots
}

/// List the TrueType/OpenType fonts under `roots`, most likely CJK text font first.
///
/// File names only order the result; callers must verify glyph coverage.
pub fn discover_fonts_in_dirs(roots: &[PathBuf]) -> Vec<String> {
    const CJK_HINTS: [&str; 15] = [
        "notosanscjk",
        "notoserifcjk",
        "notosanssc",
        "sourcehansans",
        "sourcehanserif",
        "wqy",
        "msyh",
        "simhei",
        "simsun",
        "pingfang",
        "uming",
        "ukai",
        "fangsong",
        "kaiti",
        "droidsansfallback",
    ];
    let mut fonts: Vec<String> = roots.iter().flat_map(|root| list_font_files(root)).collect();
    // Stable sort: equal keys keep root precedence, then shallow-first order.
    fonts.sort_by_cached_key(|path| {
        let stem = Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let hint = CJK_HINTS.iter().position(|h| stem.contains(h)).unwrap_or(CJK_HINTS.len());
        // Without this, `-Black`/`-Bold` sort ahead of the regular weight.
        let is_regular = stem.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == "regular");
        (hint, !is_regular)
    });
    fonts
}

/// Breadth-first listing of the font files under one root.
///
/// The entry budget is per root so a large system directory cannot starve the others.
/// Directories are tracked by canonical path, so symlink cycles are entered only once.
fn list_font_files(root: &Path) -> Vec<String> {
    const MAX_DEPTH: usize = 3;
    const MAX_ENTRIES: usize = 4096;
    let mut fonts = Vec::new();
    let mut remaining = MAX_ENTRIES;
    let mut seen = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front().filter(|_| remaining > 0) {
        if !fs::canonicalize(&dir).is_ok_and(|real| seen.insert(real)) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> =
            entries.take(remaining).filter_map(|e| e.ok().map(|e| e.path())).collect();
        remaining -= paths.len();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                if depth < MAX_DEPTH {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }
            let is_font = path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                ["ttc", "ttf", "otf"].iter().any(|known| ext.eq_ignore_ascii_case(known))
            });
            if let Some(path) = path.to_str().filter(|_| is_font) {
                fonts.push(path.to_string());
            }
        }
    }
    fonts
}

/// Face index 2 (Simplified Chinese) only applies to TrueType collections;
/// a single-face .otf/.ttf has exactly one face at index 0, and requesting
/// index 2 makes the font loader reject the file entirely (losing all CJK glyphs).
fn cjk_face_index_for_path(path: &str) -> u32 {
    let is_collection = path
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ttc"));
    if is_collection && path.contains("NotoSansCJK") {
        2
    } else {
        0
    }
}

/// Largest font file that is read into memory.
const MAX_FONT_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone)]
struct FontSource {
    path: String,
    index: u32,
    embedded: Option<&'static [u8]>,
}

impl FontSource {
    /// `None` for a file that [`Self::read`] would reject, so that selection moves on to the
    /// next candidate instead of ending with no font at all.
    fn file(path: String) -> Option<Self> {
        let metadata = fs::metadata(&path).ok()?;
        let size_ok = (1..=MAX_FONT_FILE_BYTES).contains(&metadata.len());
        if !metadata.is_file() || !size_ok || fs::File::open(&path).is_err() {
            return None;
        }
        let index = cjk_face_index_for_path(&path);
        Some(Self { path, index, embedded: None })
    }

    fn read(&self) -> Option<Vec<u8>> {
        if let Some(data) = self.embedded {
            return Some(data.to_vec());
        }
        use std::io::Read;
        let file = fs::File::open(&self.path).ok()?;
        let mut buf = Vec::new();
        file.take(MAX_FONT_FILE_BYTES + 1).read_to_end(&mut buf).ok()?;
        if (buf.len() as u64) > MAX_FONT_FILE_BYTES {
            return None;
        }
        Some(buf)
    }

    /// Whether the font parses and maps `ch` to a real glyph; `Err` if it cannot be read.
    ///
    /// Reads the few tables this needs instead of mapping the file: a mapped font that is
    /// truncated during the scan raises `SIGBUS`, which `catch_unwind` cannot stop.
    fn probe_char(&self, ch: char) -> std::io::Result<bool> {
        if let Some(data) = self.embedded {
            return Ok(Font::bytes_map_char_at(data, self.index, ch));
        }
        Font::reader_maps_char_at(&mut fs::File::open(&self.path)?, self.index, ch)
    }

    fn maps_char(&self, ch: char) -> bool {
        self.probe_char(ch).unwrap_or(false)
    }

    fn probe_cjk(&self) -> std::io::Result<bool> {
        self.probe_char('中')
    }

    fn covers_cjk(&self) -> bool {
        self.probe_cjk().unwrap_or(false)
    }
}

/// Metadata that changes when a font file is replaced, rewritten or made readable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FontStamp {
    size: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FontStamp {
    fn read(path: &str) -> Option<Self> {
        let m = fs::metadata(path).ok()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            size: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })
    }
}

type FontMisses = std::collections::BTreeMap<String, FontStamp>;

/// Scanned font files known not to cover CJK, so that a machine without a Chinese font does
/// not open and parse every installed font again each time a font is selected.
static FONTS_WITHOUT_CJK: Mutex<FontMisses> = Mutex::new(FontMisses::new());

fn lock_font_misses(misses: &Mutex<FontMisses>) -> std::sync::MutexGuard<'_, FontMisses> {
    misses.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// First of `scanned` for which `probe` finds CJK coverage, skipping the files in `misses`
/// that have not changed since. A file that could not be read is probed again next time.
fn first_cjk_font(
    scanned: &[String],
    misses: &Mutex<FontMisses>,
    probe: impl Fn(&FontSource) -> std::io::Result<bool>,
) -> Option<FontSource> {
    // One full scan: five roots of at most 4096 entries each.
    const MAX_MISSES: usize = 5 * 4096;
    scanned.iter().find_map(|path| {
        // Taken before probing: a file still being written then differs on the next call.
        let stamp = FontStamp::read(path)?;
        if lock_font_misses(misses).get(path) == Some(&stamp) {
            return None;
        }
        let source = FontSource::file(path.clone())?;
        match probe(&source) {
            Ok(true) => return Some(source),
            Ok(false) => {
                let mut known = lock_font_misses(misses);
                if known.len() >= MAX_MISSES {
                    known.clear();
                }
                known.insert(path.clone(), stamp);
            }
            Err(_) => {}
        }
        None
    })
}

pub fn load_font_bytes_with_source(font_path: Option<&str>) -> Option<(Vec<u8>, u32, String)> {
    let source = select_font_source(font_path)?;
    Some((source.read()?, source.index, source.path))
}

fn select_font_source(font_path: Option<&str>) -> Option<FontSource> {
    select_font_source_traced(font_path).map(|(source, _)| source)
}

/// Same selection as [`select_font_source`], also returning where the chosen font came from:
/// `explicit`, `env:MAIYULAO_CAD_FONT`, `env:CADPEEK_CJK_FONT`, `system`, `scanned`,
/// `embedded` or `latin-fallback`.
fn select_font_source_traced(
    font_path: Option<&str>,
) -> Option<(FontSource, &'static str)> {
    let cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
    let mut candidates: Vec<(String, &'static str)> = Vec::with_capacity(28);
    if let Some(p) = font_path {
        if !p.is_empty() {
            candidates.push((p.to_string(), "explicit"));
        }
    }
    for (p, key) in cfg.font_paths.iter().zip(cfg.font_path_sources.iter()) {
        let origin = if *key == "MAIYULAO_CAD_FONT" {
            "env:MAIYULAO_CAD_FONT"
        } else {
            "env:CADPEEK_CJK_FONT"
        };
        candidates.push((p.clone(), origin));
    }
    for p in [
        // Linux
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
    ] {
        candidates.push((p.to_string(), "system"));
    }
    if let Some(found) = candidates
        .into_iter()
        .find_map(|(p, origin)| FontSource::file(p).map(|s| (s, origin)))
    {
        return Some(found);
    }
    select_fallback_font_source(
        &font_scan_roots(&cfg),
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "C:\\Windows\\Fonts\\arial.ttf",
            "/system/fonts/Roboto-Regular.ttf",
        ],
    )
}

/// Fallback once no well-known CJK font path exists: scanned CJK font, embedded CJK font,
/// well-known Latin font, then any scanned Latin font so Latin text and digits still render.
fn select_fallback_font_source(
    roots: &[PathBuf],
    latin_paths: &[&str],
) -> Option<(FontSource, &'static str)> {
    let scanned = discover_fonts_in_dirs(roots);
    if let Some(source) = first_cjk_font(&scanned, &FONTS_WITHOUT_CJK, FontSource::probe_cjk) {
        return Some((source, "scanned"));
    }
    #[cfg(feature = "embedded-cjk-font")]
    {
        const EMBEDDED_CJK_BYTES: &[u8] =
            include_bytes!(concat!(env!("OUT_DIR"), "/embedded_cjk_font.bin"));
        const EMBEDDED_CJK_IDX_STR: &str =
            include_str!(concat!(env!("OUT_DIR"), "/embedded_cjk_font_idx.txt"));
        if !EMBEDDED_CJK_BYTES.is_empty() {
            let idx = EMBEDDED_CJK_IDX_STR.trim().parse::<u32>().unwrap_or(0);
            return Some((
                FontSource {
                    embedded: Some(EMBEDDED_CJK_BYTES),
                    index: idx,
                    path: "<embedded-cjk-font>".to_string(),
                },
                "embedded",
            ));
        }
    }
    latin_paths
        .iter()
        .find_map(|path| FontSource::file((*path).to_string()))
        .or_else(|| scanned.into_iter().filter_map(FontSource::file).find(|s| s.maps_char('A')))
        .map(|source| (source, "latin-fallback"))
}

/// Read-only description of the TTF/OTF/TTC font rendering selects when `--font` is not given.
#[derive(Debug, Clone)]
pub struct FontSelectionReport {
    pub path: String,
    pub source: &'static str,
    pub face_index: u32,
    pub covers_cjk: bool,
}

pub fn diagnose_font_selection() -> Option<FontSelectionReport> {
    let (source, origin) = select_font_source_traced(None)?;
    Some(FontSelectionReport {
        covers_cjk: source.covers_cjk(),
        path: source.path.clone(),
        source: origin,
        face_index: source.index,
    })
}

pub fn load_font_bytes(font_path: Option<&str>) -> Option<(Vec<u8>, u32)> {
    load_font_bytes_with_source(font_path).map(|(b, i, _)| (b, i))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThemeMode {
    Light,
    Dark,
    Bw,
}

impl ThemeMode {
    /// Unified theme parser shared across raster JPG/PNG, PDF, SVG, and GIS tile backends.
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" | "black" => Self::Dark,
            "bw" | "mono" | "monochrome" | "grayscale" | "greyscale" => Self::Bw,
            _ => Self::Light,
        }
    }
}

pub(crate) struct PaletteLut {
    pub(crate) theme: ThemeMode,
    aci_rgb: [(u8, u8, u8); 256],
    aci_fill_rgb: [(u8, u8, u8); 256],
    aci_lw_mul: [f32; 256],
    aci_lw_explicit: [bool; 256],
    /// Base color a `.ctb` style forces on an ACI (explicit RGB, grayscale or screening),
    /// for shaded 3D solids that keep their own theme tint when no plot style touches them.
    aci_ctb_solid_rgb: [Option<(u8, u8, u8)>; 256],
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
        let mut lw_explicit = [false; 256];
        let mut ctb_solid = [None; 256];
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
                        let g = (0.299 * (raw.0 as f64)
                            + 0.587 * (raw.1 as f64)
                            + 0.114 * (raw.2 as f64))
                            .round() as u8;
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
                        lw_mul[i as usize] = (mm / 0.25).clamp(0.55, 2.11 / 0.25);
                        lw_explicit[i as usize] = true;
                    }
                    // ACI 7 keeps its theme contrast color unless the style names an RGB,
                    // matching how `fill_lut` treats it below.
                    if forced_rgb || (i != 7 && (st.grayscale || st.screen < 100)) {
                        ctb_solid[i as usize] = Some(raw);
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
            fill_lut[i as usize] = match theme {
                ThemeMode::Bw => {
                    let g = (0.299 * (raw.0 as f64)
                        + 0.587 * (raw.1 as f64)
                        + 0.114 * (raw.2 as f64))
                        .round() as u8;
                    if i == 7 {
                        (22, 27, 34)
                    } else {
                        (g, g, g)
                    }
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
        Self {
            theme,
            aci_rgb: lut,
            aci_fill_rgb: fill_lut,
            aci_lw_mul: lw_mul,
            aci_lw_explicit: lw_explicit,
            aci_ctb_solid_rgb: ctb_solid,
        }
    }

    /// Base RGB the loaded `.ctb` assigns to a shaded 3D solid of ACI `idx`, or `None`
    /// when no plot style changes that color (the solid then keeps its own tint).
    pub(crate) fn ctb_solid_rgb(&self, idx: u8) -> Option<[u8; 3]> {
        self.aci_ctb_solid_rgb[idx as usize].map(|(r, g, b)| [r, g, b])
    }

    pub(crate) fn resolve_resolved(&self, color: ResolvedColor) -> (u8, u8, u8) {
        match color {
            ResolvedColor::FixedRgb([r, g, b]) => (r, g, b),
            _ if self.theme == ThemeMode::Bw => (22, 27, 34),
            ResolvedColor::Aci(idx) => self.aci_rgb[idx as usize],
            ResolvedColor::Rgb([r, g, b]) => match self.theme {
                ThemeMode::Light => light_stroke_adjust((r, g, b), None),
                ThemeMode::Dark => wcag_brighten((r, g, b)),
                ThemeMode::Bw => (22, 27, 34),
            },
        }
    }

    pub(crate) fn resolve_fill_resolved(&self, color: ResolvedColor) -> (u8, u8, u8) {
        match color {
            ResolvedColor::FixedRgb([r, g, b]) => (r, g, b),
            ResolvedColor::Aci(idx) => self.aci_fill_rgb[idx as usize],
            ResolvedColor::Rgb([r, g, b]) => match self.theme {
                ThemeMode::Bw => {
                    let g = (0.299 * (r as f64) + 0.587 * (g as f64) + 0.114 * (b as f64)).round()
                        as u8;
                    (g, g, g)
                }
                _ => (r, g, b),
            },
        }
    }

    pub(crate) fn effective_lw_mul(&self, style: &StyleEntry) -> f32 {
        // ISO/AutoCAD default lineweight is 0.25 mm (`acadrust-0.6.9` does not expose `$LWDEFAULT`);
        // DXF ISO lineweights span [0.00 mm hairline, 2.11 mm max].
        const DEFAULT_LW_MM: f64 = 0.25;
        const MAX_LW_MM: f64 = 2.11;
        let aci = match style.color {
            ResolvedColor::Aci(idx) => idx as usize,
            ResolvedColor::Rgb(_) | ResolvedColor::FixedRgb(_) => 7,
        };
        let mut lw_mul = self.aci_lw_mul[aci];
        if !self.aci_lw_explicit[aci] {
            if let Some(mm_x100) = style.lineweight_mm_x100 {
                let mm = (mm_x100 as f64) / 100.0;
                if mm == 0.0 {
                    lw_mul = 0.55;
                } else if mm > 0.0 {
                    lw_mul = (mm / DEFAULT_LW_MM).clamp(0.55, MAX_LW_MM / DEFAULT_LW_MM) as f32;
                }
            }
        }
        lw_mul
    }
}

/// Transform a local CAD text rotation angle by entity OCS mirror (`normal_z < -1e-12`)
/// and parent `Mat2D` rotation/reflection.
#[inline]
pub(crate) fn effective_text_rot(local_rot: f64, entity_normal_z: f64, mat: &Mat2D) -> f64 {
    let ocs_rot = if entity_normal_z.is_finite() && entity_normal_z < -1e-12 {
        -local_rot
    } else {
        local_rot
    };
    let vx = mat.a * ocs_rot.cos() + mat.b * ocs_rot.sin();
    let vy = mat.c * ocs_rot.cos() + mat.d * ocs_rot.sin();
    if vx.abs() + vy.abs() < 1e-12 {
        ocs_rot
    } else {
        vy.atan2(vx)
    }
}

// ---------------------------------------------------------------------------
// 2D Affine Transform Stack & Shared Viewport / Linetype / Text Helpers
// ---------------------------------------------------------------------------
pub(crate) type Mat2D = crate::scene_ir::SceneMat2D;

#[inline]
pub(crate) fn is_renderable_ps_viewport(vp: &acadrust::entities::Viewport) -> bool {
    crate::scene_ir::is_renderable_ps_viewport(vp)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Viewport {
    xmin: f64,
    ymax: f64,
    pub(crate) scale: f64,
    ox: f64,
    oy: f64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
}

pub(crate) fn overview_frame((x0,y0,x1,y1): (f64,f64,f64,f64)) -> (f64,f64,f64,f64) {
    let w = (x1-x0).abs();
    let h = (y1-y0).abs();
    let min_pad = w.max(h).max(1e-9) * 0.005;
    let px = (w * 0.025).max(min_pad);
    let py = (h * 0.025).max(min_pad);
    (x0-px, y0-py, x1+px, y1+py)
}

/// Invert the default overview in the already UCS-normalized drawing frame.
pub fn overview_window(bbox: (f64,f64,f64,f64), [u0,v0,u1,v1]: [f64;4]) -> (f64,f64,f64,f64) {
    let vp = Viewport::new(overview_frame(bbox), 1200, 0.);
    let x = |u: f64| vp.xmin + (u * f64::from(vp.width) - vp.ox) / vp.scale;
    let y = |v: f64| vp.ymax - (v * f64::from(vp.height) - vp.oy) / vp.scale;
    (x(u0.min(u1)), y(v0.max(v1)), x(u0.max(u1)), y(v0.min(v1)))
}

impl Viewport {
    pub(crate) fn new(bbox: (f64, f64, f64, f64), max_px: u32, ucs_deg: f64) -> Self {
        let bw = (bbox.2 - bbox.0).max(1e-6);
        let bh = (bbox.3 - bbox.1).max(1e-6);
        let max_px = max_px.clamp(8, 4096);
        let min_dim = (max_px.min(8)) as f64;
        let aspect = bw / bh;
        let (w, h) = if aspect >= 1.0 {
            (
                max_px,
                ((max_px as f64) / aspect)
                    .round()
                    .clamp(min_dim, max_px as f64) as u32,
            )
        } else {
            (
                ((max_px as f64) * aspect)
                    .round()
                    .clamp(min_dim, max_px as f64) as u32,
                max_px,
            )
        };
        Self::from_rendered([bbox.0, bbox.1, bbox.2, bbox.3], w, h, ucs_deg)
    }

    /// Reconstruct a projection from the actual output dimensions, including rounding.
    pub(crate) fn from_rendered(bbox: [f64; 4], w: u32, h: u32, ucs_deg: f64) -> Self {
        let bw = (bbox[2] - bbox[0]).abs().max(1e-6);
        let bh = (bbox[3] - bbox[1]).abs().max(1e-6);
        let max_px = w.max(h).clamp(8, 4096);
        let margin = if max_px >= 64 {
            0.025
        } else {
            0.0
        };
        let avail_w = (f64::from(w) * (1. - 2. * margin)).max(1.0);
        let avail_h = (f64::from(h) * (1. - 2. * margin)).max(1.0);
        let scale = (avail_w / bw).min(avail_h / bh);
        let ox = 0.5 * (f64::from(w) - bw * scale);
        let oy = 0.5 * (f64::from(h) - bh * scale);
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        Self {
            xmin: bbox[0].min(bbox[2]),
            ymax: bbox[1].max(bbox[3]),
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
    pub(crate) fn ucs_rad(&self) -> f64 {
        if self.do_rot { -self.sin_a.atan2(self.cos_a) } else { 0.0 }
    }

    pub(crate) fn pixel_mapping(&self, width: u32, height: u32) -> PixelMapping {
        let (cos, sin) = if self.do_rot { (self.cos_a, self.sin_a) } else { (1., 0.) };
        let (x, y) = rot_xy(self.xmin, self.ymax, cos, -sin);
        let (px, py) = self.to_px_f64(x, y);
        // JPEG downsampling rounds each dimension independently.
        let sx = f64::from(width) / f64::from(self.width);
        let sy = f64::from(height) / f64::from(self.height);
        let dx = self.scale * sx;
        let dy = -self.scale * sy;
        PixelMapping {
            scene_anchor: [x, y],
            pixel_anchor: [px * sx, py * sy],
            pixel_basis: [[dx * cos, -dx * sin], [dy * sin, dy * cos]],
        }
    }
}

/// Unified world-to-pixel projection interface shared by full-image (`render.rs`)
/// and deep-zoom / geospatial tile (`tiles.rs`) rasterizers.
pub(crate) trait PixelProjector {
    fn dims(&self) -> (u32, u32);
    fn px_scale(&self) -> f64;
    fn to_px_f64(&self, wx: f64, wy: f64) -> (f64, f64);

    #[inline]
    fn to_px(&self, wx: f64, wy: f64) -> (f32, f32) {
        let (px, py) = self.to_px_f64(wx, wy);
        (
            px.clamp(-100_000.0, 100_000.0) as f32,
            py.clamp(-100_000.0, 100_000.0) as f32,
        )
    }

    #[inline]
    fn clip_rect(&self) -> [f64; 4] {
        let (w, h) = self.dims();
        [-256.0, -256.0, w as f64 + 256.0, h as f64 + 256.0]
    }

    #[inline]
    fn extra_rot_rad(&self) -> f64 {
        let (x0, y0) = self.to_px_f64(0.0, 0.0);
        let (x1, y1) = self.to_px_f64(1.0, 0.0);
        (-(y1 - y0)).atan2(x1 - x0)
    }

    /// Screen-space text rotation (radians, clockwise in Y-down pixel space) for a world angle.
    fn screen_text_rot_rad(&self, world_rot_rad: f64) -> f64;
}

impl PixelProjector for Viewport {
    #[inline]
    fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    fn px_scale(&self) -> f64 {
        self.scale
    }

    #[inline]
    fn to_px_f64(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (rx, ry) = if self.do_rot {
            rot_xy(wx, wy, self.cos_a, self.sin_a)
        } else {
            (wx, wy)
        };
        (
            self.ox + (rx - self.xmin) * self.scale,
            self.oy + (self.ymax - ry) * self.scale,
        )
    }

    #[inline]
    fn screen_text_rot_rad(&self, world_rot_rad: f64) -> f64 {
        -(world_rot_rad - self.ucs_rad())
    }
}

/// Liang-Barsky 2D segment clip in `f64` so long lines crossing the viewport keep exact slope
/// before conversion to `f32` (never distorting angles by per-endpoint coordinate clamping).
#[inline]
pub(crate) fn clip_segment_f64(
    p0: (f64, f64),
    p1: (f64, f64),
    rect: [f64; 4],
) -> Option<((f64, f64), (f64, f64))> {
    if !p0.0.is_finite() || !p0.1.is_finite() || !p1.0.is_finite() || !p1.1.is_finite() {
        return None;
    }
    let [xmin, ymin, xmax, ymax] = rect;
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    for (p, q) in [
        (-dx, p0.0 - xmin),
        (dx, xmax - p0.0),
        (-dy, p0.1 - ymin),
        (dy, ymax - p0.1),
    ] {
        if p.abs() < 1e-18 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    Some((
        (p0.0 + t0 * dx, p0.1 + t0 * dy),
        (p0.0 + t1 * dx, p0.1 + t1 * dy),
    ))
}

/// Borrow the projected points when safe, otherwise reuse one buffer for clipped runs.
/// Only the untouched path retains its original line joins and closing command.
pub(crate) fn for_each_clipped_run(
    pts: &[(f64, f64)],
    closed: bool,
    rect: [f64; 4],
    mut emit: impl FnMut(&[(f64, f64)], bool),
) {
    if pts.len() < 2 {
        return;
    }
    let safe = [
        rect[0] - 4096.0,
        rect[1] - 4096.0,
        rect[2] + 4096.0,
        rect[3] + 4096.0,
    ];
    let all_safe = pts.iter().all(|&(x, y)| {
        x.is_finite() && y.is_finite() && x >= safe[0] && x <= safe[2] && y >= safe[1] && y <= safe[3]
    });
    if all_safe {
        return emit(pts, closed);
    }
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };
    let mut run: Vec<(f64, f64)> = Vec::new();
    for i in 0..seg_count {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let Some((ca, cb)) = clip_segment_f64(a, b, rect) else {
            continue;
        };
        if let Some(&(lx, ly)) = run.last() {
            if (lx - ca.0).abs() <= 1e-4 && (ly - ca.1).abs() <= 1e-4 {
                run.push(cb);
                continue;
            }
            emit(&run, false);
            run.clear();
        }
        run.extend([ca, cb]);
    }
    if !run.is_empty() {
        emit(&run, false);
    }
}

/// Keep paths near the viewport intact; clip only oversized coordinates before rasterization.
pub(crate) fn clip_polygon_f64(ring: &[(f64, f64)], rect: [f64; 4]) -> std::borrow::Cow<'_, [(f64, f64)]> {
    clip_polygon_with_margin_f64(ring, rect, 4096.0)
}

/// Sutherland–Hodgman intersection with a rectangle, without the render safety margin.
pub(crate) fn intersect_polygon_rect_f64(
    ring: &[(f64, f64)],
    rect: [f64; 4],
) -> std::borrow::Cow<'_, [(f64, f64)]> {
    clip_polygon_with_margin_f64(ring, rect, 0.0)
}

/// An output space text is culled in: the world-to-output projection together with the
/// smallest clipped extent, in that space's own unit, still counted as visible. The unit
/// belongs to the space (raster pixels, PDF points), never to the shared culler (#1426).
pub(crate) trait ClipSpace {
    fn project(&self, wx: f64, wy: f64) -> (f64, f64);
    fn min_visible_extent(&self) -> f64;
}

impl<S: ClipSpace + ?Sized> ClipSpace for &S {
    #[inline]
    fn project(&self, wx: f64, wy: f64) -> (f64, f64) {
        (**self).project(wx, wy)
    }

    #[inline]
    fn min_visible_extent(&self) -> f64 {
        (**self).min_visible_extent()
    }
}

impl ClipSpace for Viewport {
    #[inline]
    fn project(&self, wx: f64, wy: f64) -> (f64, f64) {
        self.to_px_f64(wx, wy)
    }

    /// Half a raster pixel: a sliver thinner than that lights no pixel (`--labels-json` rule).
    #[inline]
    fn min_visible_extent(&self) -> f64 {
        0.5
    }
}

/// Positive polygons of each primitive's clip chain, projected once into one output space.
/// Normalization culls paper viewports with a deliberately loose box, so model text beyond a
/// viewport edge still arrives carrying that viewport's clip. `--labels-json`, SVG, PDF and the
/// web binary all ask this one question, and text entirely outside its clip is never written,
/// rather than kept hidden but searchable (#1426). It stays a conservative box test, not a glyph
/// coverage test: partly visible text is kept and the clip itself trims it. The culler owns its
/// space, so the cached polygons can never be projected by one mapping and queried by another.
pub(crate) struct ClipChainCuller<'a, S: ClipSpace> {
    space: S,
    regions: &'a [crate::rich_ir::ClipRegion],
    projected: Vec<std::cell::OnceCell<Vec<(f64, f64)>>>,
}

impl<'a, S: ClipSpace> ClipChainCuller<'a, S> {
    pub(crate) fn new(space: S, regions: &'a [crate::rich_ir::ClipRegion]) -> Self {
        Self {
            space,
            regions,
            projected: (0..regions.len()).map(|_| std::cell::OnceCell::new()).collect(),
        }
    }

    /// Intersect `bbox` (in the culler's output space) with each positive clip polygon, not
    /// with its outer bounds: concave viewport cutouts would otherwise keep invisible text.
    ///
    /// The sliver rule only judges what a clip cut away: an axis is dropped when clipping
    /// left it below the space's visible extent *and* below its own unclipped size. A run
    /// that is tiny to begin with but wholly inside its clip is kept exactly as unclipped
    /// text of the same size is, since vector output can be zoomed and searched.
    pub(crate) fn clipped_bounds(&self, bbox: [f64; 4], clip_id: Option<u32>) -> Option<[f64; 4]> {
        let min_extent = self.space.min_visible_extent();
        let min_w = min_extent.min(bbox[2] - bbox[0]);
        let min_h = min_extent.min(bbox[3] - bbox[1]);
        self.clip_chain_bounds(bbox, clip_id, |w, h| !(w < min_w || h < min_h))
    }

    /// The part of `bbox` inside every positive clip of `clip_id`, however thin, with no
    /// sliver rule. `None` only when no part with positive area survives.
    ///
    /// For occlusion, not culling: a run clipped to 0.3 px is still painted ink, so a test
    /// that certifies a label as hidden must see it even where [`Self::clipped_bounds`]
    /// would drop it as text (#1469).
    pub(crate) fn visible_part(&self, bbox: [f64; 4], clip_id: Option<u32>) -> Option<[f64; 4]> {
        let has_area = |w: f64, h: f64| w > 0.0 && h > 0.0;
        if !has_area(bbox[2] - bbox[0], bbox[3] - bbox[1]) {
            return None;
        }
        self.clip_chain_bounds(bbox, clip_id, has_area)
    }

    /// The space the culler projects its clip polygons into.
    pub(crate) fn space(&self) -> &S {
        &self.space
    }

    /// Shrink `bbox` clip by clip along the chain, giving up as soon as `keep(width, height)`
    /// rejects the remaining bounds. The bounds only shrink, so `keep` sees each step's result.
    fn clip_chain_bounds(
        &self,
        mut bbox: [f64; 4],
        clip_id: Option<u32>,
        keep: impl Fn(f64, f64) -> bool,
    ) -> Option<[f64; 4]> {
        for id in crate::rich_ir::clip_chain(self.regions, clip_id) {
            let reg = &self.regions[id as usize];
            if reg.inverted || reg.polygon_world.len() < 3 {
                continue;
            }
            let polygon = self.projected[id as usize].get_or_init(|| {
                reg.polygon_world.iter().map(|p| self.space.project(p[0], p[1])).collect()
            });
            let intersection = intersect_polygon_rect_f64(polygon, bbox);
            if intersection.len() < 3 {
                return None;
            }
            bbox = intersection.iter().fold(
                [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
                |[x0, y0, x1, y1], &(x, y)| [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
            );
            if !keep(bbox[2] - bbox[0], bbox[3] - bbox[1]) {
                return None;
            }
        }
        Some(bbox)
    }

    /// Whether conservative text run bounds, already limited to the page, reach the
    /// visible part of their clip chain.
    pub(crate) fn keeps_run(&self, run: tiny_skia::Rect, clip_id: Option<u32>) -> bool {
        let bbox = [run.left(), run.top(), run.right(), run.bottom()].map(f64::from);
        self.clipped_bounds(bbox, clip_id).is_some()
    }
}

fn clip_polygon_with_margin_f64(
    ring: &[(f64, f64)],
    rect: [f64; 4],
    margin: f64,
) -> std::borrow::Cow<'_, [(f64, f64)]> {
    use std::borrow::Cow;
    if ring.len() < 3 {
        return Cow::Borrowed(&[]);
    }
    let safe = [
        rect[0] - margin,
        rect[1] - margin,
        rect[2] + margin,
        rect[3] + margin,
    ];
    let all_safe = ring.iter().all(|&(x, y)| {
        x.is_finite() && y.is_finite() && x >= safe[0] && x <= safe[2] && y >= safe[1] && y <= safe[3]
    });
    if all_safe {
        return Cow::Borrowed(ring);
    }
    let mut cur: Vec<(f64, f64)> = ring
        .iter()
        .copied()
        .filter(|&(x, y)| x.is_finite() && y.is_finite())
        .collect();
    if cur.len() < 3 {
        return Cow::Borrowed(&[]);
    }
    let [xmin, ymin, xmax, ymax] = rect;
    for edge in 0..4u8 {
        if cur.len() < 3 {
            return Cow::Borrowed(&[]);
        }
        let inside = |p: (f64, f64)| -> bool {
            match edge {
                0 => p.0 >= xmin,
                1 => p.0 <= xmax,
                2 => p.1 >= ymin,
                _ => p.1 <= ymax,
            }
        };
        let intersect = |a: (f64, f64), b: (f64, f64)| -> (f64, f64) {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            match edge {
                0 => {
                    let t = if dx.abs() > 1e-18 { (xmin - a.0) / dx } else { 0.0 };
                    (xmin, a.1 + t * dy)
                }
                1 => {
                    let t = if dx.abs() > 1e-18 { (xmax - a.0) / dx } else { 0.0 };
                    (xmax, a.1 + t * dy)
                }
                2 => {
                    let t = if dy.abs() > 1e-18 { (ymin - a.1) / dy } else { 0.0 };
                    (a.0 + t * dx, ymin)
                }
                _ => {
                    let t = if dy.abs() > 1e-18 { (ymax - a.1) / dy } else { 0.0 };
                    (a.0 + t * dx, ymax)
                }
            }
        };
        let mut next = Vec::with_capacity(cur.len() + 4);
        let Some(&last_pt) = cur.last() else {
            return Cow::Borrowed(&[]);
        };
        let mut prev = last_pt;
        let mut prev_in = inside(prev);
        for &curr in &cur {
            let curr_in = inside(curr);
            if curr_in {
                if !prev_in {
                    next.push(intersect(prev, curr));
                }
                next.push(curr);
            } else if prev_in {
                next.push(intersect(prev, curr));
            }
            prev = curr;
            prev_in = curr_in;
        }
        cur = next;
    }
    if cur.len() >= 3 { Cow::Owned(cur) } else { Cow::Borrowed(&[]) }
}

pub(crate) fn build_linetype_tables(
    doc: &CadDocument,
) -> (HashMap<String, Vec<f64>>, HashMap<Handle, String>) {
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

fn strip_linetype_xref_prefix(lt_lower: &str) -> &str {
    let trimmed = lt_lower.trim();
    let after_pipe = trimmed.rsplit('|').next().unwrap_or(trimmed);
    after_pipe.rsplit("$0$").next().unwrap_or(after_pipe).trim()
}

/// Optional domain-registered hook resolving non-ASCII/localized linetype names when the
/// `LTYPE` table carries no dash-element array (`Some(None)` = solid, `Some(Some(vec))` = dash).
pub type LinetypeNameFallbackFn = fn(&str) -> Option<Option<Vec<f32>>>;

static LINETYPE_NAME_FALLBACK: std::sync::OnceLock<LinetypeNameFallbackFn> =
    std::sync::OnceLock::new();

pub fn register_linetype_name_fallback(f: LinetypeNameFallbackFn) {
    let _ = LINETYPE_NAME_FALLBACK.set(f);
}

/// Keep an explicitly solid line distinct from a dash pattern we could not resolve.
pub(crate) enum DashPattern {
    Solid,
    Dashes(Vec<f32>),
    Unresolved,
}

fn solid_linetype(name: &str) -> bool {
    matches!(name, "" | "continuous" | "continous" | "solid" | "bylayer" | "byblock")
}

/// Whether a name draws solid before any `LTYPE` lookup, with the same
/// spellings and xref prefixes as `resolve_linetype_pattern`.
pub(crate) fn is_solid_linetype_name(name: &str) -> bool {
    solid_linetype(&strip_linetype_xref_prefix(name).to_ascii_lowercase())
}

fn name_fallback_dash_px(lt_lower: &str, scale: f32) -> DashPattern {
    let base = strip_linetype_xref_prefix(lt_lower);
    if solid_linetype(base) {
        return DashPattern::Solid;
    }
    if crate::domain_lexicons_disabled() {
        return DashPattern::Unresolved;
    }
    crate::ensure_domain_hooks_registered();
    match LINETYPE_NAME_FALLBACK.get().and_then(|hook| hook(base)) {
        Some(Some(v)) if (scale - 1.0).abs() <= 1e-6 => DashPattern::Dashes(v),
        Some(Some(v)) => DashPattern::Dashes(v.into_iter().map(|x| x * scale).collect()),
        Some(None) => DashPattern::Solid,
        None => DashPattern::Unresolved,
    }
}

/// Shared linetype scaling context across raster (`render.rs`), SVG (`svg_labels.rs`),
/// and PDF (`pdf_export.rs`) vector backends.
#[derive(Clone, Copy)]
pub(crate) struct LinetypeScaleCtx<'a> {
    pub(crate) linetypes: &'a HashMap<String, Vec<f64>>,
    pub(crate) lt_lower: &'a str,
    pub(crate) world_lt_scale: f64,
    pub(crate) pt_per_world_unit: f64,
    pub(crate) stroke_width_pt: f32,
    pub(crate) path_len_pt: f64,
    pub(crate) paper_space_linetype_scaling: bool,
    pub(crate) measurement_metric: bool,
    pub(crate) fallback_scale: f32,
}

struct RasterFill<'a> {
    rgba: (u8, u8, u8, u8),
    blend_mode: BlendMode,
    rule: RichFillRule,
    gradient: Option<&'a GradientFillMeta>,
    anti_alias: bool,
}

/// Shared stroke appearance primitive across raster (`render.rs`) and SVG (`svg_labels.rs`) backends.
#[derive(Clone, Copy)]
pub(crate) struct StrokeStyle<'a> {
    pub(crate) rgb: (u8, u8, u8),
    pub(crate) alpha: u8,
    pub(crate) width: f32,
    pub(crate) dash: Option<&'a [f32]>,
    pub(crate) force_butt_cap: bool,
}

/// Shared text placement primitive across raster (`render.rs`), SVG/labels (`svg_labels.rs`),
/// and PDF (`pdf_export.rs`) backends.
#[derive(Clone, Copy)]
pub(crate) struct TextPlacement<'a> {
    pub(crate) text: &'a str,
    pub(crate) anchor_world: [f64; 2],
    pub(crate) height_world: f64,
    pub(crate) rot_rad: f64,
    pub(crate) width_factor: f64,
    pub(crate) align_x: f32,
    pub(crate) align_y: f32,
    pub(crate) underlined: bool,
    pub(crate) primary_font: &'a str,
    pub(crate) big_font: &'a str,
    pub(crate) alpha: u8,
}

impl<'a> TextPlacement<'a> {
    #[inline]
    pub(crate) fn from_rich(pt: &'a crate::rich_ir::PositionedTextData, alpha: u8) -> Self {
        Self {
            text: pt.text.as_str(),
            anchor_world: pt.anchor_world,
            height_world: pt.height_world,
            rot_rad: pt.rotation_rad,
            width_factor: pt.width_factor,
            align_x: pt.align_x,
            align_y: pt.align_y,
            underlined: pt.underlined,
            primary_font: pt.primary_font.as_str(),
            big_font: pt.big_font.as_str(),
            alpha,
        }
    }
}

/// Shared read-only resources passed when constructing raster scene emitters.
#[derive(Clone, Copy)]
pub(crate) struct RenderResources<'a> {
    pub(crate) ir: &'a RichSceneIR,
    pub(crate) lut: &'a PaletteLut,
    pub(crate) shx_registry: &'a Arc<crate::shx_font::ShxFontRegistry>,
    pub(crate) font: Option<&'a Arc<Font>>,
}

/// Vector-medium linetype dash resolver (PDF / SVG / PNG / Tiles) obeying the AutoCAD 4-variable linetype
/// protocol (`$LTSCALE`, `$CELTSCALE`, `$PSLTSCALE`, `$MEASUREMENT`) and physical stroke-gap
/// resolvability (`max_gap_pt > max(0.03 pt, 0.35 * stroke_width_pt)` and `cycles <= 10_000`).
pub(crate) fn resolve_linetype_dash_vector(ctx: &LinetypeScaleCtx<'_>) -> Option<Vec<f32>> {
    match resolve_linetype_pattern(ctx) {
        DashPattern::Dashes(v) => Some(v),
        DashPattern::Solid | DashPattern::Unresolved => None,
    }
}

pub(crate) fn resolve_linetype_pattern(ctx: &LinetypeScaleCtx<'_>) -> DashPattern {
    let trimmed = ctx.lt_lower.trim();
    if solid_linetype(trimmed) {
        return DashPattern::Solid;
    }
    let elems_opt = ctx.linetypes.get(trimmed).or_else(|| {
        let base = strip_linetype_xref_prefix(trimmed);
        if base != trimmed {
            ctx.linetypes.get(base)
        } else {
            None
        }
    });
    if let Some(elems) = elems_opt {
        return elems_to_vector_dash_vec(elems, ctx);
    }
    name_fallback_dash_px(trimmed, ctx.fallback_scale)
}

/// One cycle of an `LTYPE` pattern as alternating `(pen_down, is_dot, world_length)` runs that
/// start with pen-down, plus the world length a dot is drawn at. This is the part of
/// [`elems_to_vector_dash_vec`] that no scale, zoom or backend changes: `Err(Solid)` for a
/// pattern that never lifts or never lowers the pen, `Err(Unresolved)` for one that cannot be
/// brought into a dash/gap cycle or whose lengths all vanish.
fn normalize_linetype_cycle(elems: &[f64]) -> Result<(Vec<(bool, bool, f64)>, f64), DashPattern> {
    let mut norm: Vec<(bool, bool, f64)> = Vec::with_capacity(elems.len() + 1);
    for &v in elems {
        if !v.is_finite() {
            return Err(DashPattern::Unresolved);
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
    // Authoritative solid check: no pen-down/pen-up alternation -> strictly solid.
    if norm.len() < 2 {
        return Err(DashPattern::Solid);
    }
    // Cyclic normalization: if the pattern begins with a gap, rotate it to the end and
    // coalesce with a trailing gap so [gap, dash, gap] becomes [dash, gap1+gap2].
    if !norm[0].0 {
        let first = norm.remove(0);
        if let Some(last) = norm.last_mut() {
            if last.0 == first.0 {
                last.2 += first.2;
                last.1 = last.1 && first.1;
            } else {
                norm.push(first);
            }
        } else {
            norm.push(first);
        }
    }
    // Odd-length alternating sequence starts and ends with a dash: coalesce cyclically
    // into the leading dash instead of inventing a synthetic gap.
    if norm.len() % 2 == 1 && norm.len() >= 3 {
        if let Some(tail) = norm.pop() {
            if let Some(first) = norm.first_mut() {
                if first.0 == tail.0 {
                    first.2 += tail.2;
                    first.1 = first.1 && tail.1;
                } else {
                    norm.push(tail);
                }
            }
        }
    }
    if norm.len() < 2 || norm.len() % 2 != 0 {
        return Err(DashPattern::Unresolved);
    }
    let min_nz_world = norm
        .iter()
        .filter(|x| !x.1 && x.2 > 1e-12)
        .map(|x| x.2)
        .fold(f64::INFINITY, f64::min);
    if !min_nz_world.is_finite() {
        return Err(DashPattern::Unresolved);
    }
    Ok((norm, min_nz_world * 0.24))
}

/// Whether a resolved linetype name can draw a gap at any scale, in any backend. `false` for
/// the solid spellings and for an `LTYPE` pattern that [`normalize_linetype_cycle`] rejects
/// (no gap, no dash, or only vanishing lengths): every backend then strokes it solid, exactly
/// like `CONTINUOUS`. A name with no `LTYPE` entry follows the same name fallback as
/// [`resolve_linetype_pattern`].
pub(crate) fn linetype_can_dash(linetypes: &HashMap<String, Vec<f64>>, name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if solid_linetype(&lower) {
        return false;
    }
    let base = strip_linetype_xref_prefix(&lower);
    match linetypes.get(lower.as_str()).or_else(|| linetypes.get(base)) {
        Some(elems) => normalize_linetype_cycle(elems).is_ok(),
        None => matches!(name_fallback_dash_px(&lower, 1.0), DashPattern::Dashes(_)),
    }
}

fn elems_to_vector_dash_vec(elems: &[f64], ctx: &LinetypeScaleCtx<'_>) -> DashPattern {
    let LinetypeScaleCtx {
        world_lt_scale,
        pt_per_world_unit,
        stroke_width_pt,
        path_len_pt,
        paper_space_linetype_scaling,
        measurement_metric,
        ..
    } = *ctx;
    let (norm, dot_world) = match normalize_linetype_cycle(elems) {
        Ok(cycle) => cycle,
        Err(pattern) => return pattern,
    };
    if !world_lt_scale.is_finite()
        || world_lt_scale <= 0.0
        || !pt_per_world_unit.is_finite()
        || pt_per_world_unit <= 0.0
    {
        return DashPattern::Unresolved;
    }
    let min_gap_pt = (0.03_f64).max(0.35 * (stroke_width_pt.max(0.05) as f64));

    let eval_at_scale = |scale_pt: f64| -> Option<Vec<f32>> {
        let mut raw: Vec<(bool, f64)> = Vec::with_capacity(norm.len());
        for &(is_dash, is_dot, alen) in &norm {
            let w = if is_dot { dot_world } else { alen };
            raw.push((is_dash && is_dot, w * scale_pt));
        }
        let period: f64 = raw.iter().map(|x| x.1).sum();
        let max_gap: f64 = raw
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 2 == 1)
            .map(|(_, &(_, v))| v)
            .fold(0.0_f64, f64::max);
        let cycles = if path_len_pt.is_finite() && path_len_pt > 0.0 && period > 1e-12 {
            path_len_pt / period
        } else {
            0.0
        };
        if !period.is_finite()
            || period <= 0.0
            || period > 10_000.0
            || max_gap <= min_gap_pt
            || cycles > 10_000.0
        {
            return None;
        }
        let mut arr: Vec<f32> = Vec::with_capacity(raw.len());
        for (idx, &(is_dot, v)) in raw.iter().enumerate() {
            let is_gap = idx % 2 == 1;
            let val = if is_dot {
                (v as f32).clamp(0.25, 1.5)
            } else if is_gap {
                (v as f32).max(0.03)
            } else {
                (v as f32).max(0.05)
            };
            arr.push(val);
        }
        if arr.len() >= 2 && arr.len() % 2 == 0 && arr.iter().all(|v| v.is_finite() && *v > 0.0) {
            Some(arr)
        } else {
            None
        }
    };

    if let Some(arr) = eval_at_scale(world_lt_scale * pt_per_world_unit) {
        return DashPattern::Dashes(arr);
    }
    // AutoCAD ModelSpace Fit-to-Page paper-space linetype scaling (`$PSLTSCALE == 1`):
    // When a large real-world ModelSpace drawing (e.g. 60m building plan plotted shrunk onto
    // an A3 sheet so `pt_per_world_unit < 0.5`) uses standard `.lin` definitions authored in
    // paper units (mm for metric `$MEASUREMENT=1`, in for imperial `$MEASUREMENT=0`), evaluate
    // the pattern in paper units (`beta_paper`) while still enforcing physical resolvability.
    if paper_space_linetype_scaling && pt_per_world_unit < 0.5 {
        let beta_paper = if measurement_metric {
            72.0 / 25.4
        } else {
            72.0
        };
        if let Some(arr) = eval_at_scale(world_lt_scale * beta_paper) {
            return DashPattern::Dashes(arr);
        }
    }
    DashPattern::Unresolved
}

// ---------------------------------------------------------------------------
// Stateless Raster Backend consuming `RichSceneIR`
// ---------------------------------------------------------------------------

/// Shared `tiny-skia` raster drawing engine parameterized by `PixelProjector`,
/// used by both full-frame and tile rendering.
pub(crate) struct RasterCanvas<'a, 'b, P: PixelProjector> {
    pub(crate) ir: &'a RichSceneIR,
    pub(crate) proj: &'a P,
    pub(crate) lut: &'a PaletteLut,
    pub(crate) shx_registry: &'a Arc<crate::shx_font::ShxFontRegistry>,
    pub(crate) pixmap: Pixmap,
    pub(crate) font: Option<&'a Arc<Font>>,
    pub(crate) fallback_fonts: Vec<Arc<Font>>,
    pub(crate) glyph_cache: &'b mut HashMap<(char, u16), (Metrics, Vec<u8>)>,
    pub(crate) stroke_w: f32,
    pub(crate) min_stroke_w: f32,
    pub(crate) min_text_px_h: f32,
    pub(crate) max_text_px_h: f32,
    pub(crate) shx_stroke_mul: f32,
    pub(crate) transparent_bg: bool,
    pub(crate) respect_stroke_alpha: bool,
    pub(crate) label_occ: Option<(Vec<u8>, usize, usize)>,
    pub(crate) halo_rgb: (u8, u8, u8),
    pub(crate) scratch_mask: Option<Mask>,
    pub(crate) drawn: usize,
    pub(crate) text_drawn: usize,
    pub(crate) text_greeked: usize,
    pub(crate) fill_fallbacks: usize,
}

const MAX_RASTER_CLIP_MASK_SLOTS: usize = 8;

enum CachedClipMask {
    /// Clip region lies completely outside viewport -> skip primitive without allocating a Mask.
    Empty,
    /// Unclipped (e.g. inverted hole completely outside viewport, or degenerate <3-vertex polygon).
    Unclipped,
    /// Active tiny-skia clip mask + tight pixel bounding box.
    Masked(Mask, (f32, f32, f32, f32)),
}

pub(crate) struct RasterEmitter<'a, 'b, P: PixelProjector = Viewport> {
    pub(crate) canvas: RasterCanvas<'a, 'b, P>,
    clip_lru: Vec<(u32, CachedClipMask)>,
    slots: usize,
    tile: bool,
}

/// Expand `\t` to 4-column tab stops and strip `\r` on a single line before passing
/// characters to `fontdue` (prevents `fontdue #167` missing-glyph `[□]` tofu boxes).
pub(crate) fn expand_single_line_tabs(text: &str, max_chars: usize) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len().min(max_chars));
    for ch in text.chars() {
        if out.len() >= max_chars {
            break;
        }
        match ch {
            '\n' => break,
            '\r' => continue,
            '\t' => {
                let spaces = 4 - (out.len() % 4);
                for _ in 0..spaces {
                    if out.len() >= max_chars {
                        break;
                    }
                    out.push(' ');
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

const MAX_GLYPH_CACHE_ENTRIES: usize = 8_192;
const MAX_GLYPH_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// Compute the visual pixel bounds & render single-line styled text with `fontdue`.
/// Unified dash-pattern resolver returning raw pixel dash lengths for both
/// `tiny-skia` (`render.rs`/`tiles.rs`) and `vello_cpu` (`render_vello.rs`).
pub(crate) fn resolve_ir_dash_vec(
    ir: &RichSceneIR,
    style: &StyleEntry,
    force_solid: bool,
    explicit_dash_px: Option<[f32; 2]>,
    px_scale: f64,
    stroke_w: f32,
) -> Option<Vec<f32>> {
    if let Some([a, b]) = explicit_dash_px {
        return Some(vec![a, b]);
    }
    if force_solid {
        return None;
    }
    resolve_linetype_dash_vector(&LinetypeScaleCtx {
        linetypes: &ir.linetypes,
        lt_lower: style.linetype_name.as_str(),
        world_lt_scale: style.world_lt_scale(),
        pt_per_world_unit: px_scale,
        stroke_width_pt: stroke_w,
        path_len_pt: 0.0,
        paper_space_linetype_scaling: ir.paper_space_linetype_scaling,
        measurement_metric: ir.measurement_metric,
        fallback_scale: 1.0,
    })
}

/// Unified `tiny-skia` stroke dash resolver shared by `render.rs` and `tiles.rs`,
/// honoring `$PSLTSCALE` (`paper_space_linetype_scaling`) and `$MEASUREMENT` (`measurement_metric`).
pub(crate) fn resolve_ir_skia_dash(
    ir: &RichSceneIR,
    style: &StyleEntry,
    force_solid: bool,
    explicit_dash_px: Option<[f32; 2]>,
    px_scale: f64,
    stroke_w: f32,
) -> Option<StrokeDash> {
    resolve_ir_dash_vec(ir, style, force_solid, explicit_dash_px, px_scale, stroke_w)
        .and_then(|arr| StrokeDash::new(arr, 0.0))
}

/// Shared RGB8 -> JPEG encoder powered by `image::codecs::jpeg::JpegEncoder` (eliminates duplicate `jpeg-encoder` crate).
pub(crate) fn encode_rgb_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>, String> {
    let mut buf = Vec::with_capacity(65536);
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("jpeg encode failed: {e}"))?;
    Ok(buf)
}

/// RGBA8 -> JPEG encoder (note: `image 0.25` `JpegEncoder` rejects `ExtendedColorType::Rgba8` at runtime,
/// so we pack RGB8 cleanly in a single shared helper for both `render.rs` and `tiles.rs`).
pub(crate) fn encode_rgba_jpeg(rgba: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>, String> {
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    encode_rgb_jpeg(&rgb, w, h, quality)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_projected(
    pixmap: &mut Pixmap, proj: &impl PixelProjector, pts: &[[f64; 2]], closed: bool,
    rgb: (u8, u8, u8), alpha: u8, width: f32, dash: Option<StrokeDash>, clip_mask: Option<&Mask>,
) -> usize {
    stroke_projected_styled(
        pixmap,
        proj,
        pts,
        closed,
        &StrokeStyle {
            rgb,
            alpha,
            width,
            dash: None,
            force_butt_cap: false,
        },
        dash,
        clip_mask,
    )
}

pub(crate) fn stroke_projected_styled(
    pixmap: &mut Pixmap,
    proj: &impl PixelProjector,
    pts: &[[f64; 2]],
    closed: bool,
    style: &StrokeStyle<'_>,
    dash: Option<StrokeDash>,
    clip_mask: Option<&Mask>,
) -> usize {
    let mut drawn = 0;
    if pts.len() < 2 {
        return 0;
    }
    let clip_rect = proj.clip_rect();
    crate::fidelity_ext::for_each_polyline_chunk(pts, closed, 4096, |chunk, chunk_closed| {
        let raw: Vec<(f64, f64)> = chunk
            .iter()
            .map(|p| proj.to_px_f64(p[0], p[1]))
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .collect();
        let mut pb = PathBuilder::new();
        for_each_clipped_run(&raw, chunk_closed, clip_rect, |run, keep_closed| {
            pb.move_to(run[0].0 as f32, run[0].1 as f32);
            for &(px, py) in &run[1..] {
                pb.line_to(px as f32, py as f32);
            }
            if keep_closed {
                pb.close();
            }
        });
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(SkColor::from_rgba8(
                style.rgb.0,
                style.rgb.1,
                style.rgb.2,
                style.alpha,
            ));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: style.width,
                line_cap: if dash.is_some() || style.force_butt_cap {
                    LineCap::Butt
                } else {
                    LineCap::Round
                },
                line_join: LineJoin::Round,
                dash: dash.clone(),
                ..Stroke::default()
            };
            pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), clip_mask);
            drawn += 1;
        }
    });
    drawn
}

impl<'a, 'b, P: PixelProjector> RasterCanvas<'a, 'b, P> {
    fn resolve_dash(
        &self,
        style: &StyleEntry,
        force_solid: bool,
        explicit_dash_px: Option<[f32; 2]>,
    ) -> Option<StrokeDash> {
        resolve_ir_skia_dash(
            self.ir,
            style,
            force_solid,
            explicit_dash_px,
            self.proj.px_scale(),
            self.stroke_w,
        )
    }

    pub(crate) fn stroke_world_pts(
        &mut self,
        pts: &[[f64; 2]],
        closed: bool,
        style: &StrokeStyle<'_>,
        dash: Option<StrokeDash>,
        clip_mask: Option<&Mask>,
    ) {
        let resolved = StrokeStyle {
            width: (self.stroke_w * style.width).max(self.min_stroke_w),
            ..*style
        };
        self.drawn += stroke_projected_styled(
            &mut self.pixmap,
            self.proj,
            pts,
            closed,
            &resolved,
            dash,
            clip_mask,
        );
    }

    pub(crate) fn stroke_segments(
        &mut self,
        segments: &[([f64; 2], [f64; 2])],
        hatch_clip: Option<&(Vec<Vec<[f64; 2]>>, RichFillRule)>,
        style: &StrokeStyle<'_>,
        dash: Option<StrokeDash>,
        outer_mask: Option<&Mask>,
    ) {
        let (rgb, alpha, width_mul) = (style.rgb, style.alpha, style.width);
        if segments.is_empty() {
            return;
        }
        let clip_rect = self.proj.clip_rect();
        let local_hatch_mask: Option<Mask> = if let Some((loops, rule)) = hatch_clip {
            let mut bpb = PathBuilder::new();
            let mut any_b = false;
            for ring in loops {
                if ring.len() < 3 {
                    continue;
                }
                let raw: Vec<(f64, f64)> = ring
                    .iter()
                    .take(65536)
                    .map(|p| self.proj.to_px_f64(p[0], p[1]))
                    .collect();
                let clipped = clip_polygon_f64(&raw, clip_rect);
                if clipped.len() < 3 {
                    continue;
                }
                bpb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
                for &(px, py) in &clipped[1..] {
                    bpb.line_to(px as f32, py as f32);
                }
                bpb.close();
                any_b = true;
            }
            if !any_b {
                return;
            }
            let Some(bpath) = bpb.finish() else {
                return;
            };
            let (pw, ph) = (self.pixmap.width(), self.pixmap.height());
            let mut hmask = match self.scratch_mask.take() {
                Some(mut m) if m.width() == pw && m.height() == ph => {
                    m.clear();
                    m
                }
                _ => match Mask::new(pw, ph) {
                    Some(m) => m,
                    None => return,
                },
            };
            let sk_rule = match rule {
                RichFillRule::EvenOdd => FillRule::EvenOdd,
                RichFillRule::Winding => FillRule::Winding,
            };
            hmask.fill_path(&bpath, sk_rule, true, Transform::identity());
            if let Some(outer) = outer_mask {
                for (m, &o) in hmask.data_mut().iter_mut().zip(outer.data().iter()) {
                    *m = ((*m as u16 * o as u16 + 127) / 255) as u8;
                }
            }
            Some(hmask)
        } else {
            None
        };

        let mut paint = Paint::default();
        paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha));
        paint.anti_alias = true;
        let is_hatch = hatch_clip.is_some();
        let stroke = Stroke {
            width: if is_hatch {
                (self.stroke_w * width_mul).max(0.45)
            } else {
                (self.stroke_w * width_mul).max(self.min_stroke_w)
            },
            line_cap: if is_hatch || dash.is_some() {
                LineCap::Butt
            } else {
                LineCap::Round
            },
            line_join: LineJoin::Round,
            dash,
            ..Stroke::default()
        };
        let eff_mask = local_hatch_mask.as_ref().or(outer_mask);
        for chunk in segments.chunks(4096) {
            let mut pb = PathBuilder::new();
            let mut any = false;
            for &(a, b) in chunk {
                let p0 = self.proj.to_px_f64(a[0], a[1]);
                let p1 = self.proj.to_px_f64(b[0], b[1]);
                if let Some((c0, c1)) = clip_segment_f64(p0, p1, clip_rect) {
                    pb.move_to(c0.0 as f32, c0.1 as f32);
                    pb.line_to(c1.0 as f32, c1.1 as f32);
                    any = true;
                }
            }
            if any {
                if let Some(path) = pb.finish() {
                    self.pixmap
                        .stroke_path(&path, &paint, &stroke, Transform::identity(), eff_mask);
                    self.drawn += 1;
                }
            }
        }
        if let Some(hmask) = local_hatch_mask {
            self.scratch_mask = Some(hmask);
        }
    }

    fn fill_contours(
        &mut self,
        contours: &[Vec<[f64; 2]>],
        fill: RasterFill<'_>,
        clip_mask: Option<&Mask>,
    ) {
        let (red, green, blue, alpha) = fill.rgba;
        let clip_rect = self.proj.clip_rect();
        let mut pb = PathBuilder::new();
        let mut any = false;
        let (mut gx0, mut gy0, mut gx1, mut gy1) =
            (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for ring in contours {
            if ring.len() < 3 {
                continue;
            }
            let raw: Vec<(f64, f64)> = ring
                .iter()
                .take(65536)
                .map(|p| self.proj.to_px_f64(p[0], p[1]))
                .collect();
            let clipped = clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 {
                continue;
            }
            let x0 = clipped[0].0 as f32;
            let y0 = clipped[0].1 as f32;
            gx0 = gx0.min(x0);
            gy0 = gy0.min(y0);
            gx1 = gx1.max(x0);
            gy1 = gy1.max(y0);
            pb.move_to(x0, y0);
            for &(px, py) in &clipped[1..] {
                let fx = px as f32;
                let fy = py as f32;
                gx0 = gx0.min(fx);
                gy0 = gy0.min(fy);
                gx1 = gx1.max(fx);
                gy1 = gy1.max(fy);
                pb.line_to(fx, fy);
            }
            pb.close();
            any = true;
        }
        if !any {
            return;
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.anti_alias = fill.anti_alias;
            paint.blend_mode = fill.blend_mode;
            let mut used_grad = false;
            if let Some(g) = fill.gradient {
                if let Some(shader) = Self::build_skia_gradient(
                    g,
                    self.lut,
                    [gx0, gy0, gx1, gy1],
                    self.proj.extra_rot_rad(),
                    alpha,
                ) {
                    paint.shader = shader;
                    used_grad = true;
                }
            }
            if !used_grad {
                paint.set_color(SkColor::from_rgba8(red, green, blue, alpha));
            }
            let sk_rule = match fill.rule {
                RichFillRule::EvenOdd => FillRule::EvenOdd,
                RichFillRule::Winding => FillRule::Winding,
            };
            self.pixmap
                .fill_path(&path, &paint, sk_rule, Transform::identity(), clip_mask);
            self.drawn += 1;
        }
    }

    fn build_skia_gradient(
        g: &crate::rich_ir::GradientFillMeta,
        lut: &PaletteLut,
        bounds: [f32; 4],
        extra_rot_rad: f64,
        alpha: u8,
    ) -> Option<tiny_skia::Shader<'static>> {
        let [gx0, gy0, gx1, gy1] = bounds;
        if !(gx0 < gx1 && gy0 < gy1) {
            return None;
        }
        let stops: Vec<tiny_skia::GradientStop> = g
            .effective_stops()
            .into_iter()
            .map(|(pos, col)| {
                let c = lut.resolve_fill_resolved(col);
                tiny_skia::GradientStop::new(pos, SkColor::from_rgba8(c.0, c.1, c.2, alpha))
            })
            .collect();
        let cx = (gx0 + gx1) * 0.5;
        let cy = (gy0 + gy1) * 0.5;
        let half = (((gx1 - gx0) * 0.5).hypot((gy1 - gy0) * 0.5)).max(1.0);
        if g.kind.is_radial() {
            let center = tiny_skia::Point::from_xy(cx, cy);
            tiny_skia::RadialGradient::new(
                center,
                0.0,
                center,
                half,
                stops,
                tiny_skia::SpreadMode::Pad,
                Transform::identity(),
            )
        } else {
            let ang_px = -(g.angle_rad + extra_rot_rad);
            let dx = (ang_px.cos() as f32) * half;
            let dy = (ang_px.sin() as f32) * half;
            tiny_skia::LinearGradient::new(
                tiny_skia::Point::from_xy(cx - dx, cy - dy),
                tiny_skia::Point::from_xy(cx + dx, cy + dy),
                stops,
                tiny_skia::SpreadMode::Pad,
                Transform::identity(),
            )
        }
    }

    pub(crate) fn draw_raster_quad(
        &mut self,
        spec: &crate::rich_ir::raster_vpclip::RasterQuadSpec,
        decoded: &crate::rich_ir::raster_vpclip::DecodedRasterImage,
        outer_mask: Option<&Mask>,
    ) {
        let Some(src_ref) =
            PixmapRef::from_bytes(&decoded.rgba_premul, decoded.width, decoded.height)
        else {
            return;
        };
        let Some([a, ky, kx, d, tl_px, tl_py]) =
            spec.placement_f32(decoded, |x, y| self.proj.to_px_f64(x, y))
        else {
            return;
        };
        let xform = Transform::from_row(a, ky, kx, d, tl_px, tl_py);
        let paint = PixmapPaint {
            opacity: (spec.alpha as f32) / 255.0,
            blend_mode: BlendMode::SourceOver,
            quality: FilterQuality::Bilinear,
        };

        let used_scratch = if let Some(ref poly) = spec.clip_polygon {
            if poly.len() >= 3 {
                let (mw, mh) = self.proj.dims();
                let mut pb = PathBuilder::new();
                let raw: Vec<_> = poly.iter().map(|p| self.proj.to_px_f64(p[0], p[1])).collect();
                let clipped = clip_polygon_f64(&raw, self.proj.clip_rect());
                if clipped.len() < 3 && !spec.clip_inverted {
                    return;
                }
                if let Some((&(x,y), rest)) = clipped.split_first() {
                    pb.move_to(x as f32, y as f32);
                    for &(x,y) in rest {
                        pb.line_to(x as f32, y as f32);
                    }
                }
                pb.close();
                if let Some(clip_path) = pb.finish() {
                    let m = self
                        .scratch_mask
                        .as_mut()
                        .filter(|existing| existing.width() == mw && existing.height() == mh);
                    let m = match m {
                        Some(existing) => {
                            existing.data_mut().fill(0);
                            Some(existing)
                        }
                        None => {
                            self.scratch_mask = Mask::new(mw, mh);
                            self.scratch_mask.as_mut()
                        }
                    };
                    if let Some(m) = m {
                        m.fill_path(&clip_path, FillRule::Winding, true, Transform::identity());
                        if spec.clip_inverted {
                            m.invert();
                        }
                        if let Some(outer) = outer_mask {
                            for (a_b, &b_b) in m.data_mut().iter_mut().zip(outer.data().iter()) {
                                *a_b = ((*a_b as u16 * b_b as u16) / 255) as u8;
                            }
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        let eff_mask = if used_scratch {
            self.scratch_mask.as_ref()
        } else {
            outer_mask
        };
        self.pixmap.draw_pixmap(0, 0, src_ref, &paint, xform, eff_mask);
        self.drawn += 1;
    }

    pub(crate) fn draw_text_styled_u(
        &mut self,
        placement: &TextPlacement<'_>,
        rgb: (u8, u8, u8),
        clip_mask: Option<&Mask>,
        clip_rect_opt: Option<(f32, f32, f32, f32)>,
    ) {
        let TextPlacement { text, anchor_world: [wx, wy], height_world, rot_rad, width_factor, align_x, align_y, underlined, alpha: text_alpha, .. } = *placement;
        let Some(font) = self.font else { return; };
        if text.is_empty() || text_alpha == 0 { return; }
        let px_h = (height_world.abs() * self.proj.px_scale() * crate::rich_ir::text_layout::EM_PER_HEIGHT) as f32;
        if px_h < self.min_text_px_h {
            let est_w = greeking_ttf_width_world(font, text, height_world, width_factor);
            self.emit_text_greeking_bar(placement, est_w, rgb, clip_mask);
            return;
        }
        let max_h = self.max_text_px_h;
        let px_h = px_h.clamp(3.0, max_h);
        let quant_h = (px_h.round() as u16).clamp(3, max_h as u16);
        let wf = crate::rich_ir::text_layout::horizontal_scale(width_factor);
        let (x, y) = self.proj.to_px_f64(wx, wy);
        let (base_x, base_y) = (x as f32, y as f32);
        let w = self.pixmap.width() as i32;
        let h = self.pixmap.height() as i32;

        let eff_rot = self.proj.screen_text_rot_rad(rot_rad);
        let rotated = eff_rot.abs() > 0.02;
        let cos_r = eff_rot.cos() as f32;
        let sin_r = eff_rot.sin() as f32;

        let chars = expand_single_line_tabs(text, 512);
        if chars.is_empty() {
            return;
        }
        if self.glyph_cache.len() > MAX_GLYPH_CACHE_ENTRIES
            || self
                .glyph_cache
                .values()
                .map(|(_, b)| b.len() + 64)
                .sum::<usize>()
                > MAX_GLYPH_CACHE_BYTES
        {
            self.glyph_cache.clear();
        }
        let resolve_font = |ch: char| -> &Font {
            if font.lookup_glyph_index(ch) != 0 {
                return font.as_ref();
            }
            self.fallback_fonts
                .iter()
                .find(|fb| fb.lookup_glyph_index(ch) != 0)
                .map_or(font.as_ref(), Arc::as_ref)
        };
        let mut total_w = 0.0f32;
        let cad_adv = |i, adv| crate::rich_ir::text_layout::pixel_advance(&chars, i, adv, quant_h, wf);
        for (i, &ch) in chars.iter().enumerate() {
            let adv = if let Some((m, _)) = self.glyph_cache.get(&(ch, quant_h)) {
                m.advance_width
            } else {
                resolve_font(ch).advance_width(ch, quant_h as f32)
            };
            total_w += cad_adv(i, adv);
        }

        let mut pen_x = -total_w * align_x;
        let y_shift = px_h * 0.85 * align_y;
        let bounds = |pad| crate::rich_ir::text_layout::run_bounds(
            (base_x, base_y), total_w, px_h, (align_x, align_y),
            if rotated { eff_rot.to_degrees() as f32 } else { 0. }, pad,
        );
        let (x0, y0, x1, y1) = clip_rect_opt.unwrap_or((0., 0., w as f32, h as f32));
        let Some(window) = tiny_skia::Rect::from_ltrb(x0, y0, x1, y1) else { return; };
        if bounds(px_h * wf.max(1.) + 2.).and_then(|r| r.intersect(&window)).is_none() {
            return;
        }

        if let Some((ref mut grid, gw_cells, gh_cells)) = self.label_occ {
            let Some(r) = bounds(3.).and_then(|r| r.intersect(&window)) else { return; };
            let (sx0, sy0, sx1, sy1) = (r.left(), r.top(), r.right(), r.bottom());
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

        for &ch in &chars {
            self.glyph_cache
                .entry((ch, quant_h))
                .or_insert_with(|| resolve_font(ch).rasterize(ch, quant_h as f32));
        }

        let use_halo = self.label_occ.is_some();
        let halo_rgb = self.halo_rgb;
        let transparent_bg = self.transparent_bg;
        let mut drawn_any = false;
        let clip_data: Option<&[u8]> = clip_mask.map(|m| m.data());
        let data = self.pixmap.data_mut();
        let stride = (w as usize) * 4;

        if use_halo {
            let mut hpen_x = -total_w * align_x;
            for (i, &ch) in chars.iter().enumerate() {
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
                                (
                                    base_x + lx * cos_r - ly * sin_r,
                                    base_y + lx * sin_r + ly * cos_r,
                                )
                            } else {
                                (base_x + lx, base_y + ly)
                            };
                            let ix = sx.round() as i32;
                            let iy = sy.round() as i32;
                            let a = ((cov as u32) * 215 * (text_alpha as u32)) / (255 * 255);
                            for &(dx, dy) in &[
                                (-1, 0),
                                (1, 0),
                                (0, -1),
                                (0, 1),
                                (-1, -1),
                                (1, -1),
                                (-1, 1),
                                (1, 1),
                            ] {
                                let nx = ix + dx;
                                let ny = iy + dy;
                                if nx >= 0 && nx < w && ny >= 0 && ny < h {
                                    let pidx = (ny as usize) * (w as usize) + (nx as usize);
                                    let eff_a = if let Some(cd) = clip_data {
                                        let cm = cd[pidx] as u32;
                                        if cm == 0 {
                                            continue;
                                        }
                                        (a * cm) / 255
                                    } else {
                                        a
                                    };
                                    let eff_inv = 255 - eff_a;
                                    let idx = (ny as usize) * stride + (nx as usize) * 4;
                                    let dr = data[idx] as u32;
                                    let dg = data[idx + 1] as u32;
                                    let db = data[idx + 2] as u32;
                                    if transparent_bg {
                                        let da = data[idx + 3] as u32;
                                        let out_a = eff_a + (da * eff_inv + 127) / 255;
                                        data[idx] = ((halo_rgb.0 as u32 * eff_a + dr * eff_inv + 127) / 255).min(255) as u8;
                                        data[idx + 1] = ((halo_rgb.1 as u32 * eff_a + dg * eff_inv + 127) / 255).min(255) as u8;
                                        data[idx + 2] = ((halo_rgb.2 as u32 * eff_a + db * eff_inv + 127) / 255).min(255) as u8;
                                        data[idx + 3] = out_a.min(255) as u8;
                                    } else {
                                        data[idx] = ((halo_rgb.0 as u32 * eff_a + dr * eff_inv) / 255) as u8;
                                        data[idx + 1] =
                                            ((halo_rgb.1 as u32 * eff_a + dg * eff_inv) / 255) as u8;
                                        data[idx + 2] =
                                            ((halo_rgb.2 as u32 * eff_a + db * eff_inv) / 255) as u8;
                                        data[idx + 3] = 255;
                                    }
                                }
                            }
                        }
                    }
                }
                hpen_x += cad_adv(i, metrics.advance_width);
            }
        }

        for (i, &ch) in chars.iter().enumerate() {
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
                            (
                                base_x + lx * cos_r - ly * sin_r,
                                base_y + lx * sin_r + ly * cos_r,
                            )
                        } else {
                            (base_x + lx, base_y + ly)
                        };
                        let ix = sx.round() as i32;
                        let iy = sy.round() as i32;
                        if ix >= 0 && ix < w && iy >= 0 && iy < h {
                            let p_idx = (iy as usize) * (w as usize) + (ix as usize);
                            let eff_cov = if let Some(cd) = clip_data {
                                (cov as u32 * cd[p_idx] as u32) / 255
                            } else {
                                cov as u32
                            };
                            if eff_cov < 12 {
                                continue;
                            }
                            let idx = (iy as usize) * stride + (ix as usize) * 4;
                            let sa = (eff_cov * (text_alpha as u32) + 127) / 255;
                            if sa == 0 { continue; }
                            let inv = 255 - sa;
                            if transparent_bg {
                                // Porter-Duff SourceOver in premultiplied RGBA (transparent-tile safe)
                                let sr = (rgb.0 as u32 * sa) / 255;
                                let sg = (rgb.1 as u32 * sa) / 255;
                                let sb = (rgb.2 as u32 * sa) / 255;
                                data[idx] = (sr + (data[idx] as u32 * inv) / 255).min(255) as u8;
                                data[idx + 1] =
                                    (sg + (data[idx + 1] as u32 * inv) / 255).min(255) as u8;
                                data[idx + 2] =
                                    (sb + (data[idx + 2] as u32 * inv) / 255).min(255) as u8;
                                data[idx + 3] =
                                    (sa + (data[idx + 3] as u32 * inv) / 255).min(255) as u8;
                            } else {
                                let dr = data[idx] as u32;
                                let dg = data[idx + 1] as u32;
                                let db = data[idx + 2] as u32;
                                data[idx] = ((rgb.0 as u32 * sa + dr * inv) / 255) as u8;
                                data[idx + 1] = ((rgb.1 as u32 * sa + dg * inv) / 255) as u8;
                                data[idx + 2] = ((rgb.2 as u32 * sa + db * inv) / 255) as u8;
                                data[idx + 3] = 255;
                            }
                            drawn_any = true;
                        }
                    }
                }
            }
            pen_x += cad_adv(i, metrics.advance_width);
        }

        if underlined && total_w > 1.5 {
            let ux0 = -total_w * align_x;
            let ux1 = ux0 + total_w;
            let uy = y_shift + (px_h * 0.14).max(1.2);
            let (sx0, sy0) = if rotated {
                (
                    base_x + ux0 * cos_r - uy * sin_r,
                    base_y + ux0 * sin_r + uy * cos_r,
                )
            } else {
                (base_x + ux0, base_y + uy)
            };
            let (sx1, sy1) = if rotated {
                (
                    base_x + ux1 * cos_r - uy * sin_r,
                    base_y + ux1 * sin_r + uy * cos_r,
                )
            } else {
                (base_x + ux1, base_y + uy)
            };
            let mut pb = PathBuilder::new();
            pb.move_to(sx0, sy0);
            pb.line_to(sx1, sy1);
            if let Some(p) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, text_alpha));
                paint.anti_alias = true;
                let st = Stroke {
                    width: (px_h * 0.075).clamp(0.75, 2.2),
                    ..Stroke::default()
                };
                self.pixmap
                    .stroke_path(&p, &paint, &st, Transform::identity(), clip_mask);
            }
        }
        if drawn_any {
            self.text_drawn += 1;
            self.drawn += 1;
        }
    }

    fn emit_text_greeking_bar(
        &mut self,
        placement: &TextPlacement<'_>,
        total_w_world: f64,
        rgb: (u8, u8, u8),
        clip_mask: Option<&Mask>,
    ) {
        let Some((p0, p1, bar_w_px, alpha)) =
            compute_text_greeking_bar(placement, total_w_world, self.proj.px_scale())
        else {
            return;
        };
        let style = StrokeStyle {
            rgb,
            alpha,
            width: bar_w_px,
            dash: None,
            force_butt_cap: true,
        };
        self.drawn += stroke_projected_styled(
            &mut self.pixmap,
            self.proj,
            &[p0, p1],
            false,
            &style,
            None,
            clip_mask,
        );
        self.text_greeked += 1;
    }

    fn polyline_hits_clip_mask(&self, wpts: &[[f64; 2]], clip_mask: Option<&Mask>) -> bool {
        if wpts.len() < 2 {
            return false;
        }
        let (pw, ph) = self.proj.dims();
        let w = pw as usize;
        let h = ph as usize;
        let Some(mask) = clip_mask else {
            let mut hit = false;
            let raw: Vec<(f64, f64)> = wpts
                .iter()
                .map(|p| self.proj.to_px_f64(p[0], p[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            for_each_clipped_run(&raw, false, self.proj.clip_rect(), |run, _| {
                if !run.is_empty() {
                    hit = true;
                }
            });
            return hit;
        };
        let mdata = mask.data();
        for seg in wpts.windows(2) {
            let (x0, y0) = self.proj.to_px_f64(seg[0][0], seg[0][1]);
            let (x1, y1) = self.proj.to_px_f64(seg[1][0], seg[1][1]);
            if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                continue;
            }
            let steps = (((x1 - x0).hypot(y1 - y0) / 2.0).ceil() as usize).clamp(1, 64);
            for s in 0..=steps {
                let t = (s as f64) / (steps as f64);
                let ix = (x0 + (x1 - x0) * t).round() as i32;
                let iy = (y0 + (y1 - y0) * t).round() as i32;
                if ix >= 0 && iy >= 0 && (ix as usize) < w && (iy as usize) < h {
                    if mdata[(iy as usize) * w + (ix as usize)] >= 12 {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(crate) fn draw_text_with_shx(
        &mut self,
        placement: &TextPlacement<'_>,
        rgb: (u8, u8, u8),
        clip_mask: Option<&Mask>,
        clip_rect_opt: Option<(f32, f32, f32, f32)>,
    ) {
        let TextPlacement {
            text,
            anchor_world: [wx, wy],
            height_world,
            rot_rad,
            align_x,
            align_y,
            underlined,
            alpha: text_alpha,
            ..
        } = *placement;
        if text.is_empty() || text_alpha == 0 {
            return;
        }
        let h_abs = height_world.abs();
        if let Some(hybrid) = layout_shx_for_raster(
            self.shx_registry,
            placement,
            self.font.map(Arc::as_ref),
            &self.fallback_fonts,
        ) {
            let total_w = hybrid.total_width;
            let em_px = (h_abs
                * self.proj.px_scale()
                * crate::rich_ir::text_layout::EM_PER_HEIGHT) as f32;
            if em_px < self.min_text_px_h {
                self.emit_text_greeking_bar(placement, total_w, rgb, clip_mask);
                return;
            }
            let dx = -total_w * (align_x as f64);
            let dy = -h_abs * (align_y as f64);
            let cr = rot_rad.cos();
            let sr = rot_rad.sin();
            let shx_style = StrokeStyle {
                rgb,
                alpha: text_alpha,
                width: self.shx_stroke_mul,
                dash: None,
                force_butt_cap: false,
            };
            let prev_drawn = self.drawn;
            let prev_text_drawn = self.text_drawn;
            let mut visible_stroke = false;
            for poly in &hybrid.polylines {
                if poly.len() < 2 {
                    continue;
                }
                let wpts: Vec<[f64; 2]> = poly
                    .iter()
                    .map(|&(lx, ly)| {
                        let rx = lx + dx;
                        let ry = ly + dy;
                        [wx + rx * cr - ry * sr, wy + rx * sr + ry * cr]
                    })
                    .collect();
                if self.polyline_hits_clip_mask(&wpts, clip_mask) {
                    visible_stroke = true;
                    self.stroke_world_pts(&wpts, false, &shx_style, None, clip_mask);
                }
            }
            for span in &hybrid.fallback_spans {
                let rx = dx + span.x_offset;
                let span_anchor = [wx + rx * cr - dy * sr, wy + rx * sr + dy * cr];
                let span_pl = TextPlacement {
                    text: &span.text,
                    anchor_world: span_anchor,
                    align_x: 0.0,
                    align_y: 0.0,
                    primary_font: "",
                    big_font: "",
                    underlined: false,
                    ..*placement
                };
                self.draw_text_styled_u(&span_pl, rgb, clip_mask, clip_rect_opt);
            }
            if underlined && total_w > 1e-6 {
                let uy = dy - h_abs * 0.14;
                let u0 = [wx + dx * cr - uy * sr, wy + dx * sr + uy * cr];
                let ux1 = dx + total_w;
                let u1 = [wx + ux1 * cr - uy * sr, wy + ux1 * sr + uy * cr];
                if self.polyline_hits_clip_mask(&[u0, u1], clip_mask) {
                    visible_stroke = true;
                    self.stroke_world_pts(&[u0, u1], false, &shx_style, None, clip_mask);
                }
            }
            let visible_fallback = self.text_drawn > prev_text_drawn;
            self.drawn = prev_drawn;
            self.text_drawn = prev_text_drawn;
            if visible_stroke || visible_fallback {
                self.text_drawn += 1;
                self.drawn += 1;
            }
            return;
        }
        self.draw_text_styled_u(placement, rgb, clip_mask, clip_rect_opt);
    }

    fn emit_filled_contours(
        &mut self,
        prim: &RichPrimitive,
        contours: &[Vec<[f64; 2]>],
        fill_rule: RichFillRule,
        use_fill_palette: bool,
        alpha_override: Option<u8>,
        gradient: Option<&GradientFillMeta>,
        style: &StyleEntry,
        clip_mask: Option<&Mask>,
    ) {
        let rings = crate::rich_ir::paint_fill_rings(
            contours, prim.canonical_geometry(), &mut self.fill_fallbacks,
        );
        let contours = rings.as_ref();
        let rgb = if use_fill_palette {
            self.lut.resolve_fill_resolved(style.color)
        } else {
            self.lut.resolve_resolved(style.color)
        };
        self.fill_contours(
            contours,
            RasterFill {
                rgba: (rgb.0, rgb.1, rgb.2, alpha_override.unwrap_or(style.alpha)),
                blend_mode: BlendMode::SourceOver,
                rule: fill_rule,
                gradient,
                anti_alias: true,
            },
            clip_mask,
        );
    }

    fn emit_wipeout_mask(
        &mut self,
        prim: &RichPrimitive,
        polygon: &[[f64; 2]],
        clip_mask: Option<&Mask>,
    ) {
        let canonical = prim
            .canonical_geometry()
            .map(|geometry| cad_kernel::canonical_fill_rings(&geometry));
        let polygon = canonical
            .as_deref()
            .and_then(|rings| rings.first())
            .map_or(polygon, Vec::as_slice);
        let (rgba, blend_mode) = if self.transparent_bg {
            ((0, 0, 0, 255), BlendMode::DestinationOut)
        } else if self.lut.theme == ThemeMode::Dark {
            ((0, 0, 0, 255), BlendMode::SourceOver)
        } else {
            ((255, 255, 255, 255), BlendMode::SourceOver)
        };
        self.fill_contours(
            std::slice::from_ref(&polygon.to_vec()),
            RasterFill {
                rgba,
                blend_mode,
                rule: RichFillRule::EvenOdd,
                gradient: None,
                // Adjacent masks must agree on which one covers each sample.
                // Two half-covered edges blended separately leave 25% of the ink.
                anti_alias: false,
            },
            clip_mask,
        );
    }

    pub(crate) fn emit_primitive(
        &mut self,
        prim: &RichPrimitive,
        clip_mask: Option<&Mask>,
        clip_rect_opt: Option<(f32, f32, f32, f32)>,
    ) {
        let Some(style) = self.ir.styles.get(prim.style_id()) else {
            return;
        };
        let base_lw = self.lut.effective_lw_mul(style);
        let stroke_alpha = if self.respect_stroke_alpha {
            style.alpha
        } else {
            255
        };

        match prim {
            RichPrimitive::StrokePolyline {
                pts,
                closed,
                width_mul,
                constant_width_world,
                force_solid,
                explicit_dash_px,
                ..
            } => {
                let rgb = self.lut.resolve_resolved(style.color);
                let is_wide = *constant_width_world > 1e-6;
                let (pw, ph) = self.proj.dims();
                let max_mul = (pw.max(ph) as f32 / self.stroke_w.max(0.2)).max(6.0);
                let eff_mul = if is_wide {
                    let cw_px = (*constant_width_world * self.proj.px_scale()) as f32;
                    clamp_wide_stroke_mul(cw_px / self.stroke_w.max(0.2), base_lw * *width_mul, max_mul)
                } else {
                    base_lw * *width_mul
                };
                let dash = self.resolve_dash(style, *force_solid, *explicit_dash_px);
                self.stroke_world_pts(
                    pts,
                    *closed,
                    &StrokeStyle {
                        rgb,
                        alpha: stroke_alpha,
                        width: eff_mul,
                        dash: None,
                        force_butt_cap: is_wide,
                    },
                    dash,
                    clip_mask,
                );
            }
            RichPrimitive::Circle {
                center,
                radius,
                width_mul,
                force_solid,
                ..
            } => {
                let r = radius.abs();
                let r_px = r * self.proj.px_scale();
                if r_px < 0.25 && self.transparent_bg {
                    return;
                }
                let rgb = self.lut.resolve_resolved(style.color);
                let dash = self.resolve_dash(style, *force_solid, None);
                let (cx_px, cy_px) = self.proj.to_px_f64(center[0], center[1]);
                let cr = self.proj.clip_rect();
                // Fast analytical 4-cubic-Bézier circle when cleanly inside viewport (avoids `#196` huge-path AA overflow).
                if cx_px.is_finite()
                    && cy_px.is_finite()
                    && r_px.is_finite()
                    && r_px >= 0.25
                    && cx_px - r_px >= cr[0]
                    && cx_px + r_px <= cr[2]
                    && cy_px - r_px >= cr[1]
                    && cy_px + r_px <= cr[3]
                {
                    if let Some(path) = PathBuilder::from_circle(cx_px as f32, cy_px as f32, r_px as f32) {
                        let mut paint = Paint::default();
                        paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, stroke_alpha));
                        paint.anti_alias = true;
                        let stroke = Stroke {
                            width: (self.stroke_w * base_lw * *width_mul).max(self.min_stroke_w),
                            line_cap: if dash.is_some() { LineCap::Butt } else { LineCap::Round },
                            line_join: LineJoin::Round,
                            dash,
                            ..Stroke::default()
                        };
                        self.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), clip_mask);
                        self.drawn += 1;
                        return;
                    }
                }
                let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps);
                for s in 0..steps {
                    let a = TAU * (s as f64) / (steps as f64);
                    pts.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
                }
                self.stroke_world_pts(
                    &pts,
                    true,
                    &StrokeStyle {
                        rgb,
                        alpha: stroke_alpha,
                        width: base_lw * *width_mul,
                        dash: None,
                        force_butt_cap: false,
                    },
                    dash,
                    clip_mask,
                );
            }
            RichPrimitive::StrokeSegments(seg_data) => {
                let crate::rich_ir::StrokeSegmentsData {
                    segments,
                    width_mul,
                    force_solid,
                    hatch_clip_loops,
                    ..
                } = seg_data.as_ref();
                let rgb = self.lut.resolve_resolved(style.color);
                let dash = self.resolve_dash(style, *force_solid, None);
                let alpha = if hatch_clip_loops.is_some() {
                    style.alpha
                } else {
                    stroke_alpha
                };
                let eff_mul = if hatch_clip_loops.is_some() {
                    *width_mul
                } else {
                    base_lw * *width_mul
                };
                self.stroke_segments(
                    segments,
                    hatch_clip_loops.as_ref(),
                    &StrokeStyle {
                        rgb,
                        alpha,
                        width: eff_mul,
                        dash: None,
                        force_butt_cap: false,
                    },
                    dash,
                    clip_mask,
                );
            }
            RichPrimitive::FilledContours {
                contours,
                fill_rule,
                use_fill_palette,
                alpha_override,
                gradient,
                ..
            } => self.emit_filled_contours(
                prim,
                contours,
                *fill_rule,
                *use_fill_palette,
                *alpha_override,
                gradient.as_deref(),
                style,
                clip_mask,
            ),
            RichPrimitive::WipeoutMask { polygon, .. } => {
                self.emit_wipeout_mask(prim, polygon, clip_mask);
            }
            RichPrimitive::RasterQuad(rq) => {
                self.draw_raster_quad(&rq.spec, &rq.decoded, clip_mask);
            }
            RichPrimitive::PointMarker { pos, .. } => {
                let rgb = self.lut.resolve_resolved(style.color);
                let d = 1.6 / self.proj.px_scale().max(1e-9);
                let pt_style = StrokeStyle {
                    rgb,
                    alpha: stroke_alpha,
                    width: 0.75,
                    dash: None,
                    force_butt_cap: false,
                };
                self.stroke_world_pts(
                    &[[pos[0] - d, pos[1]], [pos[0] + d, pos[1]]],
                    false,
                    &pt_style,
                    None,
                    clip_mask,
                );
                self.stroke_world_pts(
                    &[[pos[0], pos[1] - d], [pos[0], pos[1] + d]],
                    false,
                    &pt_style,
                    None,
                    clip_mask,
                );
            }
            RichPrimitive::PositionedText(pt_data) => {
                let rgb = self.lut.resolve_resolved(style.color);
                let placement = TextPlacement::from_rich(pt_data.as_ref(), style.alpha);
                self.draw_text_with_shx(&placement, rgb, clip_mask, clip_rect_opt);
            }
        }
    }
}

impl<'a, 'b> RasterEmitter<'a, 'b> {
    pub(crate) fn new(
        res: RenderResources<'a>,
        vp: &'a Viewport,
        pixmap: Pixmap,
        glyph_cache: &'b mut HashMap<(char, u16), (Metrics, Vec<u8>)>,
        dense_labels: bool,
    ) -> Self {
        let RenderResources {
            ir,
            lut,
            shx_registry,
            font,
        } = res;
        let label_occ = if dense_labels {
            let gw = ((vp.width as usize) + 3) / 4;
            let gh = ((vp.height as usize) + 3) / 4;
            Some((vec![0u8; gw.max(1) * gh.max(1)], gw.max(1), gh.max(1)))
        } else {
            None
        };
        let halo_rgb = if lut.theme == ThemeMode::Dark {
            (0, 0, 0)
        } else {
            (255, 255, 255)
        };
        Self {
            canvas: RasterCanvas {
                ir,
                proj: vp,
                lut,
                shx_registry,
                pixmap,
                font,
                fallback_fonts: load_fallback_fonts(None),
                glyph_cache,
                stroke_w: 0.95,
                min_stroke_w: 0.55,
                min_text_px_h: RASTER_MIN_TEXT_PX_H as f32,
                max_text_px_h: 112.0,
                shx_stroke_mul: 0.72,
                transparent_bg: false,
                respect_stroke_alpha: true,
                label_occ,
                halo_rgb,
                scratch_mask: None,
                drawn: 0,
                text_drawn: 0,
                text_greeked: 0,
                fill_fallbacks: 0,
            },
            clip_lru: Vec::with_capacity(MAX_RASTER_CLIP_MASK_SLOTS),
            slots: MAX_RASTER_CLIP_MASK_SLOTS,
            tile: false,
        }
    }
}

impl<'a, 'b, P: PixelProjector> RasterEmitter<'a, 'b, P> {
    pub(crate) fn for_tile(canvas: RasterCanvas<'a, 'b, P>, slots: usize) -> Self {
        Self { canvas, clip_lru: Vec::new(), slots, tile: true }
    }

    fn build_clip_mask_for(&self, clip_id: u32) -> CachedClipMask {
        let clips = &self.canvas.ir.clips;
        let mut state = CachedClipMask::Unclipped;
        for id in crate::rich_ir::clip_chain(clips, Some(clip_id)) {
            let reg = &clips[id as usize];
            if reg.polygon_world.len() >= 3 {
                state = self.intersect_region(reg, state);
                if matches!(state, CachedClipMask::Empty) {
                    break;
                }
            }
        }
        state
    }

    fn intersect_region(
        &self,
        reg: &crate::rich_ir::ClipRegion,
        parent: CachedClipMask,
    ) -> CachedClipMask {
        let vp = self.canvas.proj;
        let (width, height) = vp.dims();
        let (pw, ph) = (width as f32, height as f32);
        let clip_rect = vp.clip_rect();
        let raw_ring: Vec<(f64, f64)> = reg
            .polygon_world
            .iter()
            .map(|p| vp.to_px_f64(p[0], p[1]))
            .collect();
        let clipped = clip_polygon_f64(&raw_ring, clip_rect);
        if clipped.len() < 3 {
            return if reg.inverted {
                parent
            } else {
                CachedClipMask::Empty
            };
        }

        let mut pb = PathBuilder::new();
        let (x0, y0) = (clipped[0].0 as f32, clipped[0].1 as f32);
        pb.move_to(x0, y0);
        let (mut bx0, mut by0, mut bx1, mut by1) = (x0, y0, x0, y0);
        for &(cx, cy) in &clipped[1..] {
            let (px, py) = (cx as f32, cy as f32);
            pb.line_to(px, py);
            bx0 = bx0.min(px);
            by0 = by0.min(py);
            bx1 = bx1.max(px);
            by1 = by1.max(py);
        }
        pb.close();

        if bx1 < 0.0 || bx0 > pw || by1 < 0.0 || by0 > ph {
            return if reg.inverted {
                parent
            } else {
                CachedClipMask::Empty
            };
        }

        let (Some(cpath), Some(mut mask)) = (pb.finish(), Mask::new(width, height)) else {
            return if reg.inverted { parent } else { CachedClipMask::Empty };
        };
        // Keep subpixel coverage on tiles and crisp axis-aligned image edges.
        let aa = self.tile || reg.polygon_world.len() != 4;
        mask.fill_path(&cpath, FillRule::Winding, aa, Transform::identity());
        if reg.inverted {
            mask.invert();
        }
        let mut rect = if reg.inverted {
            (0.0, 0.0, pw, ph)
        } else {
            (
                bx0.clamp(0.0, pw),
                by0.clamp(0.0, ph),
                bx1.clamp(0.0, pw),
                by1.clamp(0.0, ph),
            )
        };
        if let CachedClipMask::Masked(ref outer, orect) = parent {
            let rounding = if self.tile { 127 } else { 0 };
            for (m, &o) in mask.data_mut().iter_mut().zip(outer.data().iter()) {
                *m = ((*m as u16 * o as u16 + rounding) / 255) as u8;
            }
            rect = (
                rect.0.max(orect.0),
                rect.1.max(orect.1),
                rect.2.min(orect.2),
                rect.3.min(orect.3),
            );
            if rect.2 <= rect.0 || rect.3 <= rect.1 {
                return CachedClipMask::Empty;
            }
        }
        CachedClipMask::Masked(mask, rect)
    }

    fn resolve_clip_idx(&mut self, clip_id: u32) -> usize {
        if let Some(pos) = self.clip_lru.iter().position(|(id, _)| *id == clip_id) {
            if pos + 1 != self.clip_lru.len() {
                let entry = self.clip_lru.remove(pos);
                self.clip_lru.push(entry);
            }
            return self.clip_lru.len() - 1;
        }
        let built = self.build_clip_mask_for(clip_id);
        if self.clip_lru.len() >= self.slots {
            self.clip_lru.remove(0);
        }
        self.clip_lru.push((clip_id, built));
        self.clip_lru.len() - 1
    }

    pub(crate) fn emit_primitive(&mut self, prim: &RichPrimitive) {
        if let Some(id) = prim.clip_id() {
            let idx = self.resolve_clip_idx(id);
            match &self.clip_lru[idx].1 {
                CachedClipMask::Empty => (),
                CachedClipMask::Unclipped => self.canvas.emit_primitive(prim, None, None),
                CachedClipMask::Masked(m, r) => {
                    self.canvas.emit_primitive(prim, Some(m), (!self.tile).then_some(*r));
                }
            }
        } else {
            self.canvas.emit_primitive(prim, None, None);
        }
    }
}

impl RasterEmitter<'_, '_> {
    pub(crate) fn emit_all(&mut self) {
        for prim in &self.canvas.ir.primitives {
            self.emit_primitive(prim);
        }
    }

    fn draw_coord_grid_ruler(&mut self, bbox: (f64, f64, f64, f64), divs: usize) {
        let w = self.canvas.pixmap.width() as f32;
        let h = self.canvas.pixmap.height() as f32;
        let divs = divs.clamp(2, 8);
        let span_x = (bbox.2 - bbox.0).abs().max(1e-6);
        let span_y = (bbox.3 - bbox.1).abs().max(1e-6);

        let mut line_paint = Paint::default();
        line_paint.set_color(SkColor::from_rgba8(30, 90, 170, 72));
        line_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };

        for i in 1..divs {
            let fx = (i as f32) / (divs as f32);
            let mut pb = PathBuilder::new();
            pb.move_to(w * fx, 0.0);
            pb.line_to(w * fx, h);
            if let Some(p) = pb.finish() {
                self.canvas
                    .pixmap
                    .stroke_path(&p, &line_paint, &stroke, Transform::identity(), None);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, h * fx);
            pb.line_to(w, h * fx);
            if let Some(p) = pb.finish() {
                self.canvas
                    .pixmap
                    .stroke_path(&p, &line_paint, &stroke, Transform::identity(), None);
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
        let badge_h_world = (11.0 / self.canvas.proj.scale.max(1e-9)).max(1e-4);
        for i in 0..divs {
            let frac = (i as f64) / (divs as f64);
            let wx = bbox.0 + span_x * frac;
            let wy = bbox.3 - span_y * frac;
            let tick_x = fmt_tick(wx, span_x);
            self.canvas.draw_text_styled_u(
                &TextPlacement {
                    text: &tick_x,
                    anchor_world: [wx + span_x * 0.008, bbox.1 + span_y * 0.012],
                    height_world: badge_h_world,
                    rot_rad: 0.0,
                    width_factor: 0.85,
                    align_x: 0.0,
                    align_y: 0.0,
                    underlined: false,
                    primary_font: "",
                    big_font: "",
                    alpha: 255,
                },
                (25, 70, 140),
                None,
                None,
            );
            let tick_y = fmt_tick(wy, span_y);
            self.canvas.draw_text_styled_u(
                &TextPlacement {
                    text: &tick_y,
                    anchor_world: [bbox.0 + span_x * 0.008, wy - span_y * 0.015],
                    height_world: badge_h_world,
                    rot_rad: 0.0,
                    width_factor: 0.85,
                    align_x: 0.0,
                    align_y: 1.0,
                    underlined: false,
                    primary_font: "",
                    big_font: "",
                    alpha: 255,
                },
                (25, 70, 140),
                None,
                None,
            );
        }
        for col in 0..divs {
            let col_ch = (b'A' + (col as u8)) as char;
            for row in 0..divs {
                let cx = bbox.0 + span_x * ((col as f64) + 0.06) / (divs as f64);
                let cy = bbox.3 - span_y * ((row as f64) + 0.16) / (divs as f64);
                let tag = format!("{col_ch}{}", row + 1);
                self.canvas.draw_text_styled_u(
                    &TextPlacement {
                        text: &tag,
                        anchor_world: [cx, cy],
                        height_world: badge_h_world,
                        rot_rad: 0.0,
                        width_factor: 0.85,
                        align_x: 0.0,
                        align_y: 1.0,
                        underlined: false,
                        primary_font: "",
                        big_font: "",
                        alpha: 255,
                    },
                    (25, 70, 140),
                    None,
                    None,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public APIs & Outcome Struct
// ---------------------------------------------------------------------------

/// Final image coordinates, x right and y down, in pixels from the upper left.
/// pixel = pixel_anchor + pixel_basis * (scene_xy - scene_anchor), row-major.
#[derive(Serialize)]
pub struct PixelMapping {
    pub scene_anchor: [f64; 2],
    pub pixel_anchor: [f64; 2],
    pub pixel_basis: [[f64; 2]; 2],
}

/// Shared analytical text-greeking bar for sub-legibility text runs across raster & Vello backends.
/// Returns `Some((world_p0, world_p1, bar_width_px, alpha))` conserving glyph ink energy.
pub(crate) fn compute_text_greeking_bar(
    placement: &TextPlacement<'_>,
    total_w_world: f64,
    px_scale: f64,
) -> Option<([f64; 2], [f64; 2], f32, u8)> {
    // Average sans/SHX glyph ink fill fraction over `(advance x cap_height)`.
    const AVG_GLYPH_INK_DENSITY: f64 = 0.45;
    let h_abs = placement.height_world.abs();
    if !(h_abs.is_finite() && total_w_world.is_finite() && px_scale.is_finite() && px_scale > 0.0) {
        return None;
    }
    let cap_px = h_abs * px_scale;
    if cap_px < 0.15 {
        return None;
    }
    let w_px = total_w_world * px_scale;
    if w_px < 1.0 {
        return None;
    }
    let bar_w_px = cap_px.clamp(0.55, 1.5) as f32;
    let area_ratio = (cap_px / f64::from(bar_w_px)).min(1.0);
    let base_alpha = (AVG_GLYPH_INK_DENSITY * area_ratio * 255.0)
        .round()
        .clamp(16.0, 140.0);
    if placement.alpha == 0 {
        return None;
    }
    let alpha = ((base_alpha * f64::from(placement.alpha)) / 255.0).round() as u8;
    let dx = -total_w_world * f64::from(placement.align_x);
    let y_mid = h_abs * (0.5 - f64::from(placement.align_y));
    let (sr, cr) = placement.rot_rad.sin_cos();
    let [wx, wy] = placement.anchor_world;
    let p0 = [wx + dx * cr - y_mid * sr, wy + dx * sr + y_mid * cr];
    let x1 = dx + total_w_world;
    let p1 = [wx + x1 * cr - y_mid * sr, wy + x1 * sr + y_mid * cr];
    Some((p0, p1, bar_w_px, alpha))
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
    #[serde(flatten)]
    pub mapping: PixelMapping,
    pub doc_cache_hit: bool,
    pub visible_entities: usize,
    pub drawn_primitives: usize,
    pub text_drawn: usize,
    #[serde(default)]
    pub text_greeked: usize,
    pub unsupported_count: usize,
    pub unsupported_kinds: Vec<String>,
    pub recommend_fallback: bool,
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_glyphs: Option<MissingGlyphsReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_source: Option<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_backend_fallback: Option<String>,
}

// tiny-skia #203: explicitly choose fast PNG compression for batch output.
pub(crate) fn encode_rgba_png(pixmap: &Pixmap) -> Result<Vec<u8>, String> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::{ExtendedColorType, ImageEncoder};
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut output = Vec::new();
    let rgba;
    let pixels = if pixmap.pixels().iter().all(|p| p.alpha() == 255) {
        pixmap.data()
    } else {
        rgba = pixmap.clone().take_demultiplied();
        &rgba[..]
    };
    PngEncoder::new_with_quality(&mut output, CompressionType::Fast, FilterType::Adaptive)
        .write_image(pixels, w, h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("encode png failed: {e}"))?;
    Ok(output)
}

/// Resolve a raster render output path against an explicit `format`
/// (`png` | `jpg` | `jpeg`). The returned path's extension always matches
/// the bytes `encode_pixmap` will write, so downstream readers that check
/// extension against magic bytes never see a mismatch. Without an explicit
/// format the path is returned unchanged and its extension decides.
pub fn resolve_raster_out_path(out: &str, format: Option<&str>) -> Result<String, String> {
    let Some(format) = format else {
        return Ok(out.to_string());
    };
    let ext = match format.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpg",
        other => {
            return Err(format!(
                "InvalidFormat: unsupported raster format '{other}' (expected png, jpg, or jpeg)"
            ))
        }
    };
    let mut path = std::path::PathBuf::from(out);
    path.set_extension(ext);
    Ok(path.to_string_lossy().into_owned())
}

fn encode_pixmap(pixmap: &Pixmap, out_path: &Path, max_kb: usize) -> Result<(f64, u32, u32), String> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
    }
    let w = pixmap.width();
    let h = pixmap.height();
    match out_path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("png") => {
            let bytes = encode_rgba_png(pixmap)?;
            fs::write(out_path, &bytes).map_err(|e| format!("write png failed: {e}"))?;
            return Ok(((bytes.len() as f64 / 1024.0 * 10.0).round() / 10.0, w, h));
        }
        // JPEG bytes are only written to .jpg/.jpeg (or extensionless) paths;
        // anything else would produce a file whose extension lies about its
        // contents, which strict image readers reject.
        Some(ext) if !ext.eq_ignore_ascii_case("jpg") && !ext.eq_ignore_ascii_case("jpeg") => {
            return Err(format!(
                "InvalidFormat: unsupported raster output extension '.{ext}' (expected .png, .jpg, or .jpeg)"
            ));
        }
        _ => {}
    }
    let src = pixmap.data();
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in src.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    let max_bytes = max_kb.saturating_mul(1024);
    let mut best = Vec::new();
    let mut out_w = w;
    let mut out_h = h;
    for &q in &[84u8, 76, 68, 60, 52, 44, 36, 28, 22] {
        best = encode_rgb_jpeg(&rgb, w, h, q)?;
        if max_bytes == 0 || best.len() <= max_bytes {
            break;
        }
    }
    if max_bytes > 0 && best.len() > max_bytes && w >= 64 && h >= 64 {
        // Gentle 0.75x bilinear (`FilterType::Triangle`) downsample preserves 1px CAD hairlines.
        let nw = (((w as f64) * 0.75).round() as u32).max(32);
        let nh = (((h as f64) * 0.75).round() as u32).max(32);
        if let Some(img) = image::RgbImage::from_raw(w, h, rgb) {
            let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
            out_w = nw;
            out_h = nh;
            for &q in &[56u8, 44, 32, 24] {
                best = encode_rgb_jpeg(resized.as_raw(), out_w, out_h, q)?;
                if best.len() <= max_bytes {
                    break;
                }
            }
        }
    }
    fs::write(out_path, &best).map_err(|e| format!("write jpg failed: {e}"))?;
    Ok((
        ((best.len() as f64) / 1024.0 * 10.0).round() / 10.0,
        out_w,
        out_h,
    ))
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

/// Compute the outlier-trimmed robust viewport bounding box `(xmin, ymin, xmax, ymax)`
/// using the unified `PreparedLayout` framing logic.
pub fn compute_robust_bbox_for_doc(
    doc: &CadDocument,
    path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<(f64, f64, f64, f64), String> {
    Ok(compute_robust_bbox_with_shx_dir(doc, path, layout_arg, auto_rotate, None)?)
}

/// The sheet a render with this SHX search directory frames, so a `--norm` window is a fraction
/// of the same sheet that is painted.
pub fn compute_robust_bbox_with_shx_dir(
    doc: &CadDocument,
    path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dir: Option<&str>,
) -> Result<(f64, f64, f64, f64), crate::CadError> {
    let frame = crate::rich_ir::normalize::RenderFrame { auto_rotate, need_bbox: true, shx_dir };
    let prepared = PreparedLayout::prepare_render(doc, path, layout_arg, frame)?;
    prepared.smart_bbox.ok_or_else(|| {
        crate::CadError::from("EmptyFile: no drawable entities or non-empty bounding box in layout".to_string())
    })
}

/// Strongly-typed options for raster rendering ([`render_scene`]).
#[derive(Clone, Copy)]
pub struct RenderSceneOpts<'a> {
    pub path: &'a str,
    pub out_path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox_override: Option<(f64, f64, f64, f64)>,
    pub max_px: u32,
    pub max_kb: usize,
    pub font_path: Option<&'a str>,
    pub ctb_path: Option<&'a str>,
    pub coord_grid: bool,
    pub revcloud_boxes: &'a [(f64, f64, f64, f64, [u8; 3])],
    pub shx_dir: Option<&'a str>,
    pub layers: Option<&'a [String]>,
    pub labels_path: Option<&'a str>,
    pub allow_labels_overwrite: bool,
    pub renderer: RenderBackend,
}

/// Strongly-typed options for pure-memory PNG raster rendering ([`render_scene_to_png_bytes`]).
#[derive(Clone, Copy)]
pub struct RenderMemOpts<'a> {
    pub path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox_override: Option<(f64, f64, f64, f64)>,
    pub max_px: u32,
    pub font_path: Option<&'a str>,
    pub ctb_path: Option<&'a str>,
    pub coord_grid: bool,
    pub revcloud_boxes: &'a [(f64, f64, f64, f64, [u8; 3])],
    pub shx_dir: Option<&'a str>,
    pub layers: Option<&'a [String]>,
    pub renderer: RenderBackend,
}

impl<'a> From<&RenderSceneOpts<'a>> for RenderMemOpts<'a> {
    fn from(opts: &RenderSceneOpts<'a>) -> Self {
        Self {
            path: opts.path,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            theme: opts.theme,
            bbox_override: opts.bbox_override,
            max_px: opts.max_px,
            font_path: opts.font_path,
            ctb_path: opts.ctb_path,
            coord_grid: opts.coord_grid,
            revcloud_boxes: opts.revcloud_boxes,
            shx_dir: opts.shx_dir,
            layers: opts.layers,
            renderer: opts.renderer,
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
    render_scene(&RenderSceneOpts {
        path: path_str,
        out_path: out_path_str,
        layout: layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        ctb_path: None,
        coord_grid: false,
        revcloud_boxes: &[],
        shx_dir: None,
        layers: None,
        labels_path: None,
        allow_labels_overwrite: false,
        renderer: RenderBackend::TinySkia,
    })
    .map(|(outcome, _)| outcome)
}

#[allow(clippy::too_many_arguments)]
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
    render_scene(&RenderSceneOpts {
        path: path_str,
        out_path: out_path_str,
        layout: layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        ctb_path,
        coord_grid,
        revcloud_boxes: &[],
        shx_dir: None,
        layers: None,
        labels_path: None,
        allow_labels_overwrite: false,
        renderer: RenderBackend::TinySkia,
    })
    .map(|(outcome, _)| outcome)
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
    render_scene(&RenderSceneOpts {
        path: path_str,
        out_path: out_path_str,
        layout: layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        ctb_path,
        coord_grid,
        revcloud_boxes,
        shx_dir: None,
        layers: None,
        labels_path: None,
        allow_labels_overwrite: false,
        renderer: RenderBackend::TinySkia,
    })
    .map(|(outcome, _)| outcome)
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
    render_scene(&RenderSceneOpts {
        path: path_str,
        out_path: out_path_str,
        layout: layout_arg,
        auto_rotate,
        theme,
        bbox_override,
        max_px,
        max_kb,
        font_path,
        ctb_path,
        coord_grid,
        revcloud_boxes,
        shx_dir,
        layers: None,
        labels_path: None,
        allow_labels_overwrite: false,
        renderer: RenderBackend::TinySkia,
    })
    .map(|(outcome, _)| outcome)
}

fn canonicalize_target_for_compare(p: &Path) -> Option<PathBuf> {
    if let Ok(c) = fs::canonicalize(p) {
        return Some(c);
    }
    let file_name = p.file_name()?;
    let parent = match p.parent() {
        Some(par) if !par.as_os_str().is_empty() => par,
        _ => Path::new("."),
    };
    Some(fs::canonicalize(parent).ok()?.join(file_name))
}

fn paths_refer_to_same_target(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (
        canonicalize_target_for_compare(a),
        canonicalize_target_for_compare(b),
    ) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => false,
    }
}

/// Read-only shared rendering resources hoisted once per host drawing so multi-frame exports
/// (`split-frames`) prepare `PreparedLayout`, CTB palette, SHX registry, and TrueType font once
/// and rasterize every frame in parallel with zero repeated layout preparation.
pub(crate) struct PreparedFrameRenderBatch<'a> {
    pub doc: &'a CadDocument,
    pub path: &'a Path,
    pub prepared: PreparedLayout<'a>,
    pub theme_mode: ThemeMode,
    pub lut: PaletteLut,
    pub font: Option<Arc<Font>>,
    pub shx_reg: Arc<crate::shx_font::ShxFontRegistry>,
    pub shx_dir: Option<String>,
    pub max_px: u32,
    pub max_kb: usize,
    pub coord_grid: bool,
}

pub(crate) struct PreparedFrameBatchOpts<'a> {
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub max_px: u32,
    pub max_kb: usize,
    pub font_path: Option<&'a str>,
    pub ctb_path: Option<&'a str>,
    pub coord_grid: bool,
    pub shx_dir: Option<&'a str>,
}

impl<'a> PreparedFrameRenderBatch<'a> {
    pub(crate) fn prepare(
        doc: &'a CadDocument,
        path: &'a Path,
        opts: &PreparedFrameBatchOpts<'_>,
    ) -> Result<Self, String> {
        crate::error_classify::validate_theme(opts.theme)?;
        let theme_mode = ThemeMode::parse(opts.theme);
        let prepared = PreparedLayout::prepare_render(doc, path, opts.layout, crate::rich_ir::normalize::RenderFrame {
            auto_rotate: opts.auto_rotate, need_bbox: false, shx_dir: opts.shx_dir,
        })?;
        let ctb_map = match opts.ctb_path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(cp) => crate::ctb::parse_ctb_file_checked(Path::new(cp)).ok(),
            None => None,
        };
        let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());
        let (font_pair, _) = load_font_with_source_checked(opts.font_path);
        let font = font_pair.map(|(f, _)| f);
        let shx_reg = cached_shx_registry_for_drawing(
            opts.shx_dir.filter(|s| !s.trim().is_empty()).map(Path::new),
            Some(path),
        );
        Ok(Self {
            doc,
            path,
            prepared,
            theme_mode,
            lut,
            font,
            shx_reg,
            shx_dir: opts.shx_dir.map(String::from),
            max_px: opts.max_px,
            max_kb: opts.max_kb,
            coord_grid: opts.coord_grid,
        })
    }

    /// Rasterize a single frame crop using the shared read-only [`PreparedLayout`] and resources.
    /// Returns how many fills fell back to their source contours, for the caller's diagnostics.
    pub(crate) fn render_frame_jpg(
        &self,
        out_path_str: &str,
        bbox: (f64, f64, f64, f64),
    ) -> Result<usize, String> {
        if !(bbox.0.is_finite() && bbox.1.is_finite() && bbox.2.is_finite() && bbox.3.is_finite()) {
            return Err("InvalidBBox: bbox coordinates must be finite numbers".to_string());
        }
        let target_bbox = self.prepared.framed_bbox(Some(bbox)).ok_or_else(|| {
            "EmptyFile: no drawable entities or non-empty bounding box in layout".to_string()
        })?;
        let vp = Viewport::new(target_bbox, self.max_px, self.prepared.ucs_deg);
        let _canvas = crate::memory_budget::reserve(
            "raster canvas",
            (vp.width as usize).saturating_mul(vp.height as usize).saturating_mul(12),
        )?;
        let mut pixmap =
            Pixmap::new(vp.width, vp.height).ok_or_else(|| "Failed to allocate Pixmap".to_string())?;
        let bg = if self.theme_mode == ThemeMode::Dark {
            SkColor::from_rgba8(0, 0, 0, 255)
        } else {
            SkColor::from_rgba8(255, 255, 255, 255)
        };
        pixmap.fill(bg);
        let ir_opts = RichBuildOptions {
            px_per_unit: vp.scale,
            cull_bbox: Some([target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3]),
            view_span_world: ((vp.width.max(vp.height) as f64) / vp.scale.max(1e-9)) * 2.0,
            allow_subpixel_cull: true,
            allow_mega_guard: false,
            allow_raster_lod: true,
            text_only: false,
            expand_complex_linetypes: true,
            generate_hatch_patterns: true,
            decode_rasters: true,
            shx_dir: self.shx_dir.clone(),
            layer_filter: None,
            include_nonplot: false,
            skip_acis_wireframe: false,
            shaded_3d_handles: None,
        };
        let ir = build_rich_scene_ir_prepared_with_font(
            self.doc,
            self.path,
            &self.prepared,
            &ir_opts,
            self.font.as_deref(),
        );
        ir.check_publish_limits()?;
        let mut glyph_cache = HashMap::with_capacity(256);
        let mut emitter = RasterEmitter::new(
            RenderResources {
                ir: &ir,
                lut: &self.lut,
                shx_registry: &self.shx_reg,
                font: self.font.as_ref(),
            },
            &vp,
            pixmap,
            &mut glyph_cache,
            self.prepared.visible_texts > 4_000,
        );
        emitter.emit_all();
        if self.coord_grid {
            emitter.draw_coord_grid_ruler(target_bbox, 4);
        }
        encode_pixmap(&emitter.canvas.pixmap, Path::new(out_path_str), self.max_kb)?;
        Ok(emitter.canvas.fill_fallbacks)
    }
}

/// SHX registry for a render of `path`: explicit `--shx-dir`, then SHX fonts bundled beside
/// the drawing (same discovery as `inspect`/`query`), then the configured SHX directories and standard dirs.
fn shx_registry_for_render(
    shx_dir: Option<&str>,
    path: &Path,
) -> Arc<crate::shx_font::ShxFontRegistry> {
    cached_shx_registry_for_drawing(
        shx_dir.filter(|s| !s.trim().is_empty()).map(Path::new),
        Some(path),
    )
}

/// Composite 3D ACIS solids when no layer filter is active and return `(tris, shaded_handles)`.
fn composite_3d_layer(
    doc: &CadDocument,
    raw_layout: &str,
    vp: &Viewport,
    lut: &PaletteLut,
    pixmap: &mut Pixmap,
) -> Result<(usize, Option<std::collections::HashSet<acadrust::types::Handle>>), String> {
    let out = crate::render_3d_zbuf::composite_3d_solids_zbuf(doc, raw_layout, vp, lut, pixmap)?;
    let handles = (!out.shaded_handles.is_empty()).then_some(out.shaded_handles);
    Ok((out.tris, handles))
}

/// Fail fast before any rendering or image write: an output path that must be refused aborts
/// the whole command up front, otherwise the caller loses the pre-existing image at `out` even
/// though the command reports an error.
fn check_scene_outputs(
    source: &Path,
    out: &str,
    labels_path: Option<&str>,
    allow_labels_overwrite: bool,
) -> Result<(), crate::CadError> {
    crate::writeback::refuse_source_overwrite(&[source], Path::new(out))?;
    let Some(lp) = labels_path else {
        return Ok(());
    };
    // The image and the labels export cannot share one path: whichever is
    // written second destroys the first, so reject the combination before
    // either write happens.
    if paths_refer_to_same_target(Path::new(lp), Path::new(out)) {
        return Err(crate::CadError::invalid_args(format!(
            "InvalidArgs: InvalidArgument: labels_json path {lp} must differ from the image output path"
        )));
    }
    crate::writeback::refuse_source_overwrite(&[source], Path::new(lp))?;
    crate::svg_labels::check_labels_out_writable(Path::new(lp), allow_labels_overwrite)?;
    Ok(())
}

struct RenderedSceneResult {
    pixmap: Pixmap,
    vp: Viewport,
    ir: RichSceneIR,
    font: Option<Arc<Font>>,
    shx_reg: Arc<crate::shx_font::ShxFontRegistry>,
    out_bb: [f64; 4],
    doc_cache_hit: bool,
    visible_entities: usize,
    drawn_primitives: usize,
    text_drawn: usize,
    text_greeked: usize,
    fallback_reason: Option<String>,
    missing_glyphs: Option<MissingGlyphsReport>,
    font_source: Option<String>,
    degraded: bool,
    degraded_reasons: Vec<String>,
    active_backend: &'static str,
    backend_fallback: Option<String>,
    _canvas: crate::memory_budget::Reservation<'static>,
}

impl RenderedSceneResult {
    fn into_outcome(self, out_path: String, width: u32, height: u32, size_kb: f64) -> RenderOutcome {
        RenderOutcome {
            ok: true,
            out_path,
            layout: self.ir.active_layout,
            width,
            height,
            size_kb,
            bbox: self.out_bb,
            mapping: self.vp.pixel_mapping(width, height),
            doc_cache_hit: self.doc_cache_hit,
            visible_entities: self.visible_entities,
            drawn_primitives: self.drawn_primitives,
            text_drawn: self.text_drawn,
            text_greeked: self.text_greeked,
            unsupported_count: self.ir.unsupported_count,
            unsupported_kinds: self.ir.unsupported_kinds.iter().map(|s| (*s).to_string()).collect(),
            recommend_fallback: self.fallback_reason.is_some(),
            fallback_reason: self.fallback_reason,
            missing_glyphs: self.missing_glyphs,
            font_source: self.font_source,
            degraded: self.degraded,
            degraded_reasons: self.degraded_reasons,
            render_backend: Some(self.active_backend.to_string()),
            render_backend_fallback: self.backend_fallback,
        }
    }
}

fn validate_bbox_override(bbox_override: Option<(f64, f64, f64, f64)>) -> Result<(), crate::CadError> {
    if let Some(b) = bbox_override {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(crate::CadError::invalid_bbox(
                "InvalidBBox: bbox coordinates must be finite numbers",
            ));
        }
    }
    Ok(())
}

fn compute_scene_and_target_bboxes(
    prepared: &PreparedLayout<'_>,
    bbox_override: Option<(f64, f64, f64, f64)>,
) -> Result<((f64, f64, f64, f64), (f64, f64, f64, f64)), crate::CadError> {
    let scene_bbox = if let Some(b) = bbox_override {
        (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3))
    } else {
        prepared.smart_bbox.ok_or_else(|| {
            crate::CadError::empty_drawing(
                "EmptyFile: no drawable entities or non-empty bounding box in layout",
            )
        })?
    };
    let target_bbox = prepared.framed_bbox(bbox_override).ok_or_else(|| {
        crate::CadError::empty_drawing(
            "EmptyFile: no drawable entities or non-empty bounding box in layout",
        )
    })?;
    Ok((scene_bbox, target_bbox))
}

fn resolve_initial_fallback_reason(probe: &crate::ProbeInfo) -> Option<String> {
    if probe.tianzheng_suspected {
        Some("tianzheng_suspected".to_string())
    } else if probe.unknown_entities > 0 {
        Some(format!("unknown_entities={}", probe.unknown_entities))
    } else {
        None
    }
}

fn resolve_post_render_fallback_reason(
    mut fallback_reason: Option<String>,
    ir: &RichSceneIR,
    drawn_no_3d: usize,
    zbuf_3d_tris: usize,
    visible_entities: usize,
) -> Option<String> {
    if fallback_reason.is_none() && ir.unsupported_count > 0 {
        for &k in &ir.unsupported_kinds {
            if matches!(k, "IMAGE" | "UNDERLAY" | "UNKNOWN") {
                fallback_reason = Some(format!("unsupported_{k}"));
                break;
            }
            if k == "3DSOLID"
                && ((ir.unsupported_count >= 5
                    && ir.unsupported_count * 2 >= visible_entities.max(1))
                    || (ir.unsupported_count >= 10 && drawn_no_3d < ir.unsupported_count))
            {
                fallback_reason = Some("unsupported_3DSOLID".to_string());
                break;
            }
        }
    }
    if fallback_reason.is_none()
        && drawn_no_3d == 0
        && zbuf_3d_tris == 0
        && visible_entities > 0
    {
        fallback_reason = Some("zero_drawn_primitives".to_string());
    }
    fallback_reason
}

fn load_raster_ctb(ctb_path: Option<&str>, degraded_reasons: &mut Vec<String>) -> Option<CtbMap> {
    match ctb_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(cp) => match crate::ctb::parse_ctb_file_checked(Path::new(cp)) {
            Ok(m) => Some(m),
            Err(err) => {
                degraded_reasons.push(format!("ctb_unreadable({cp}: {err})"));
                None
            }
        },
        None => None,
    }
}

fn alloc_bg_pixmap(width: u32, height: u32, theme_mode: ThemeMode) -> Result<Pixmap, crate::CadError> {
    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| crate::CadError::runtime("Failed to allocate Pixmap"))?;
    let bg = if theme_mode == ThemeMode::Dark {
        SkColor::from_rgba8(0, 0, 0, 255)
    } else {
        SkColor::from_rgba8(255, 255, 255, 255)
    };
    pixmap.fill(bg);
    Ok(pixmap)
}

fn parse_layer_filter_set(layers: Option<&[String]>) -> Option<std::collections::HashSet<String>> {
    layers.and_then(|ls| {
        let s: std::collections::HashSet<String> = ls
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if s.is_empty() { None } else { Some(s) }
    })
}

fn paint_revcloud_boxes(
    emitter: &mut RasterEmitter<'_, '_>,
    revcloud_boxes: &[(f64, f64, f64, f64, [u8; 3])],
) {
    // Draw wavy scalloped CAD revision clouds + tinted highlights for `diff --jpg`
    for &(rx0, ry0, rx1, ry1, rgb_col) in revcloud_boxes {
        let (px0, py0) = emitter.canvas.proj.to_px(rx0, ry0);
        let (px1, py1) = emitter.canvas.proj.to_px(rx1, ry1);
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
                emitter.canvas.pixmap.fill_path(
                    &p,
                    &fpaint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                let mut spaint = Paint::default();
                spaint.set_color(SkColor::from_rgba8(rgb_col[0], rgb_col[1], rgb_col[2], 235));
                spaint.anti_alias = true;
                let st = Stroke {
                    width: 2.0,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                emitter.canvas.pixmap.stroke_path(
                    &p,
                    &spaint,
                    &st,
                    Transform::identity(),
                    None,
                );
            }
        }
    }
}

struct RasterEmitInput<'a> {
    resources: RenderResources<'a>,
    vp: &'a Viewport,
    target_bbox: (f64, f64, f64, f64),
    dense_labels: bool,
    has_zbuf_3d: bool,
    renderer: RenderBackend,
    revcloud_boxes: &'a [(f64, f64, f64, f64, [u8; 3])],
    coord_grid: bool,
}

struct RasterEmitOutput {
    pixmap: Pixmap,
    drawn_no_3d: usize,
    fill_fallbacks: usize,
    text_drawn: usize,
    text_greeked: usize,
    active_backend: &'static str,
    backend_fallback: Option<String>,
}

fn execute_raster_emit(pixmap: Pixmap, input: &RasterEmitInput<'_>) -> RasterEmitOutput {
    let mut glyph_cache = HashMap::with_capacity(256);
    let mut emitter = RasterEmitter::new(
        input.resources,
        input.vp,
        pixmap,
        &mut glyph_cache,
        input.dense_labels,
    );
    let (active_backend, backend_fallback) =
        crate::render_vello::render_ir_with_backend_composited(
            &mut emitter,
            input.renderer,
            input.has_zbuf_3d,
        );
    paint_revcloud_boxes(&mut emitter, input.revcloud_boxes);
    if input.coord_grid {
        emitter.draw_coord_grid_ruler(input.target_bbox, 4);
    }
    RasterEmitOutput {
        pixmap: emitter.canvas.pixmap,
        drawn_no_3d: emitter.canvas.drawn,
        fill_fallbacks: emitter.canvas.fill_fallbacks,
        text_drawn: emitter.canvas.text_drawn,
        text_greeked: emitter.canvas.text_greeked,
        active_backend,
        backend_fallback,
    }
}

fn render_scene_pixmap(opts: &RenderMemOpts<'_>) -> Result<RenderedSceneResult, crate::CadError> {
    validate_bbox_override(opts.bbox_override)?;
    let path = Path::new(opts.path);
    let (doc, mut probe, doc_hit) = load_cached_doc(path)?;
    let need_bbox = opts.bbox_override.is_none();
    // The prepared artifact cache keys on the SHX directory too, so a zoom or crop reuses it.
    let prepared = PreparedLayout::prepare_render_cached(&doc, path, opts.layout, crate::rich_ir::normalize::RenderFrame {
        auto_rotate: opts.auto_rotate, need_bbox, shx_dir: opts.shx_dir,
    })?;
    // Project onto the sheet actually rendered, so an all-pages cache entry reports its scale.
    probe.project_layout(&prepared.raw_layout);
    let (scene_bbox, target_bbox) =
        compute_scene_and_target_bboxes(&prepared, opts.bbox_override)?;
    let initial_fallback = resolve_initial_fallback_reason(&probe);

    crate::error_classify::validate_theme_typed(opts.theme)?;
    let theme_mode = ThemeMode::parse(opts.theme);
    let mut degraded_reasons: Vec<String> = Vec::new();
    let ctb_map = load_raster_ctb(opts.ctb_path, &mut degraded_reasons);
    let vp = Viewport::new(target_bbox, opts.max_px, prepared.ucs_deg);
    let canvas_budget = crate::memory_budget::reserve_typed(
        "raster canvas",
        (vp.width as usize).saturating_mul(vp.height as usize).saturating_mul(12),
    )?;
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());
    let mut pixmap = alloc_bg_pixmap(vp.width, vp.height, theme_mode)?;

    let layer_filter = parse_layer_filter_set(opts.layers);
    let (zbuf_3d_tris, shaded_3d_handles) = if opts.layers.is_none() {
        composite_3d_layer(&doc, &prepared.raw_layout, &vp, &lut, &mut pixmap)?
    } else {
        (0, None)
    };
    let ir_opts = RichBuildOptions {
        px_per_unit: vp.scale,
        cull_bbox: Some([target_bbox.0, target_bbox.1, target_bbox.2, target_bbox.3]),
        view_span_world: ((vp.width.max(vp.height) as f64) / vp.scale.max(1e-9)) * 2.0,
        allow_subpixel_cull: true,
        allow_raster_lod: true,
        shx_dir: opts.shx_dir.map(String::from),
        layer_filter,
        skip_acis_wireframe: zbuf_3d_tris > 0,
        shaded_3d_handles,
        ..RichBuildOptions::default()
    };
    let (font_pair, font_warn) = load_font_with_source_checked(opts.font_path);
    if let Some(w) = font_warn {
        degraded_reasons.push(w);
    }
    let font_source = font_pair.as_ref().map(|(_, s)| s.clone());
    let ir = build_rich_scene_ir_prepared_with_font(
        &doc,
        path,
        &prepared,
        &ir_opts,
        font_pair.as_ref().map(|(f, _)| f.as_ref()),
    );
    ir.check_publish_limits()?;
    let font = font_pair.map(|(f, _)| f);
    let shx_reg = shx_registry_for_render(opts.shx_dir, path);
    let missing_glyphs = scan_ir_missing_glyphs(
        &ir,
        font.as_ref().map(|f| f.as_ref()),
        font_source.as_deref(),
        Some(shx_reg.as_ref()),
        Some((vp.scale, RASTER_MIN_TEXT_PX_H)),
    );
    let emit_out = execute_raster_emit(
        pixmap,
        &RasterEmitInput {
            resources: RenderResources {
                ir: &ir,
                lut: &lut,
                shx_registry: &shx_reg,
                font: font.as_ref(),
            },
            vp: &vp,
            target_bbox,
            dense_labels: prepared.visible_texts > 4_000,
            has_zbuf_3d: zbuf_3d_tris > 0,
            renderer: opts.renderer,
            revcloud_boxes: opts.revcloud_boxes,
            coord_grid: opts.coord_grid,
        },
    );
    crate::rich_ir::report_fill_fallbacks(emit_out.fill_fallbacks, &mut degraded_reasons);
    let fallback_reason = resolve_post_render_fallback_reason(
        initial_fallback,
        &ir,
        emit_out.drawn_no_3d,
        zbuf_3d_tris,
        prepared.visible_entities,
    );
    let drawn_primitives = emit_out.drawn_no_3d.saturating_add(zbuf_3d_tris);
    ir.wide_dash_fallbacks.append_reasons(&mut degraded_reasons);
    let out_bb = crate::round_bbox4_like_inspect([
        scene_bbox.0,
        scene_bbox.1,
        scene_bbox.2,
        scene_bbox.3,
    ]);
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc, path);
    ir.hatch_limits.append_reason(&mut degraded_reasons);
    crate::append_render_doc_degraded_reasons(
        &mut degraded_reasons,
        &doc,
        &probe,
        &xref_status,
        opts.shx_dir,
        Some(path),
        ir.block_skips(),
    );
    ir.linetype_rep_limits.append_reason(&mut degraded_reasons);
    if let Some(mg) = &missing_glyphs {
        degraded_reasons.push(missing_glyphs_degraded_reason(mg));
    }
    Ok(RenderedSceneResult {
        pixmap: emit_out.pixmap,
        vp,
        ir,
        font,
        shx_reg,
        out_bb,
        doc_cache_hit: doc_hit,
        visible_entities: prepared.visible_entities,
        drawn_primitives,
        text_drawn: emit_out.text_drawn,
        text_greeked: emit_out.text_greeked,
        fallback_reason,
        missing_glyphs,
        font_source,
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        active_backend: emit_out.active_backend,
        backend_fallback: emit_out.backend_fallback,
        _canvas: canvas_budget,
    })
}

/// Pure-memory PNG scene renderer encoding RGBA pixels via [`encode_rgba_png`] with zero temp files.
pub fn render_scene_to_png_bytes(
    opts: &RenderMemOpts<'_>,
) -> Result<(RenderOutcome, Vec<u8>), crate::CadError> {
    crate::ensure_domain_hooks_registered();
    let rendered = render_scene_pixmap(opts)?;
    let bytes = encode_rgba_png(&rendered.pixmap)?;
    let final_w = rendered.pixmap.width();
    let final_h = rendered.pixmap.height();
    let size_kb = (bytes.len() as f64 / 1024.0 * 10.0).round() / 10.0;
    let outcome = rendered.into_outcome(String::new(), final_w, final_h, size_kb);
    Ok((outcome, bytes))
}

/// Unified raster scene renderer (with optional synchronized label sidecar export).
pub fn render_scene(
    render_opts: &RenderSceneOpts<'_>,
) -> Result<(RenderOutcome, Option<crate::svg_labels::LabelsExportOutcome>), String> {
    let render_started = std::time::Instant::now();
    crate::ensure_domain_hooks_registered();
    validate_bbox_override(render_opts.bbox_override).map_err(String::from)?;
    let path = Path::new(render_opts.path);
    check_scene_outputs(
        path,
        render_opts.out_path,
        render_opts.labels_path,
        render_opts.allow_labels_overwrite,
    )?;
    let mem_opts = RenderMemOpts::from(render_opts);
    let rendered = render_scene_pixmap(&mem_opts).map_err(String::from)?;
    let (size_kb, final_w, final_h) = encode_pixmap(
        &rendered.pixmap,
        Path::new(render_opts.out_path),
        render_opts.max_kb,
    )?;
    let labels = render_opts
        .labels_path
        .map(|lp| {
            crate::svg_labels::export_labels_from_scene_opts(
                crate::svg_labels::LabelSceneExportOpts {
                    out_json_path: lp,
                    ir: &rendered.ir,
                    vp: rendered.vp,
                    rendered_dims: (final_w, final_h),
                    rendered_bbox: rendered.out_bb,
                    font: rendered.font.clone(),
                    shx_registry: rendered.shx_reg.clone(),
                    allow_overwrite: render_opts.allow_labels_overwrite,
                },
            )
        })
        .transpose()?;
    crate::cad_flow_step!(
        "render.out",
        format!(
            "{}->{},{}x{}",
            crate::cad_trace::compact_path(render_opts.path),
            crate::cad_trace::compact_path(render_opts.out_path),
            final_w,
            final_h
        ),
        format!("prims={},kb={size_kb}", rendered.drawn_primitives)
    );
    let outcome = rendered.into_outcome(
        render_opts.out_path.to_string(),
        final_w,
        final_h,
        size_kb,
    );
    emit_render_summary(&outcome, render_started.elapsed().as_millis() as u64);
    Ok((outcome, labels))
}

fn emit_render_summary(outcome: &RenderOutcome, elapsed_ms: u64) {
    if !crate::cad_trace::is_enabled() {
        return;
    }
    crate::cad_trace::emit(
        "render.summary",
        serde_json::json!({
            "backend": outcome.render_backend,
            "layout": outcome.layout,
            "visible_entities": outcome.visible_entities,
            "drawn_primitives": outcome.drawn_primitives,
            "text_drawn": outcome.text_drawn,
            "text_greeked": outcome.text_greeked,
            "unsupported_count": outcome.unsupported_count,
            "degraded": outcome.degraded,
            "degraded_reasons": outcome.degraded_reasons,
            "elapsed_ms": elapsed_ms,
        }),
    );
}

/// Render a single isolated model/paper/viewport source entity highlight PNG for
/// `scene_ir::source::run` so `scene_ir::source` stays free of `tiny-skia` / `render`.
pub fn render_source_entity_highlight(
    input: &crate::scene_ir::source::HighlightInput<'_>,
) -> Result<serde_json::Value, String> {
    let e = input.entity;
    let out = input.out;
    let max_px = input.max_px;
    if !out.to_ascii_lowercase().ends_with(".png") || !(32..=4096).contains(&max_px) {
        return Err("InvalidArgs: source highlight requires PNG, 32..4096 px".into());
    }
    if e.points.len() < 2 || !crate::scene_ir::source::is_highlightable(e) {
        return Err("UnsupportedSource: highlight requires a native curve or polyline".into());
    }
    let [x, y, u, v] = e.bbox;
    let span = (u - x).max(v - y);
    if span <= 0. || !span.is_finite() {
        return Err("EmptyProjection: no XY extent".into());
    }
    let margin = span * 0.08;
    let bbox = [x - margin, y - margin, u + margin, v + margin];
    let vp = Viewport::new((bbox[0], bbox[1], bbox[2], bbox[3]), max_px, 0.);
    let (w, h) = vp.dims();
    let _lease = crate::memory_budget::reserve("source highlight", w as usize * h as usize * 12)?;
    let mut pix = Pixmap::new(w, h).ok_or("ResourceLimit: source highlight")?;
    pix.fill(SkColor::WHITE);
    let mut stroke = |points: &[[f64; 2]], closed| {
        stroke_projected(
            &mut pix,
            &vp,
            points,
            closed,
            (211, 55, 25),
            255,
            2.,
            None,
            None,
        )
    };
    let (drawn, samples) = if let Some(paths) = input.clipped_paths {
        (
            paths.iter().map(|p| stroke(p, false)).sum::<usize>(),
            paths.iter().map(Vec::len).sum::<usize>(),
        )
    } else if e.hatch_paths.is_some() {
        (e.hatch_rings().map(|ring| stroke(ring, true)).sum(), e.points.len())
    } else {
        (stroke(&e.points, e.closed), e.points.len())
    };
    if drawn == 0 || !pix.pixels().iter().any(|p| p.green() < 255) {
        return Err("EmptyProjection: no visible ink".into());
    }
    let bytes = encode_rgba_png(&pix)?;
    fs::write(out, &bytes).map_err(|e| e.to_string())?;
    let mapping = vp.pixel_mapping(w, h);
    Ok(serde_json::json!({
        "scope": "isolated_model_geometry",
        "out": out,
        "bbox": bbox,
        "width": w,
        "height": h,
        "scene_anchor": mapping.scene_anchor,
        "pixel_anchor": mapping.pixel_anchor,
        "pixel_basis": mapping.pixel_basis,
        "pixel_scale": [vp.scale, -vp.scale],
        "sample_count": samples,
        "bytes": bytes.len(),
    }))
}

/// Clamp a wide polyline stroke multiplier into `[min(base_mul, max_mul), max_mul]`
/// without panicking when `base_mul > max_mul` (e.g. `effective_lw_mul > 6.0` on a
/// small canvas) or when any input is non-finite.
pub(crate) fn clamp_wide_stroke_mul(cw_mul: f32, base_mul: f32, max_mul: f32) -> f32 {
    let hi = if max_mul.is_finite() {
        max_mul.max(0.0)
    } else {
        0.0
    };
    let lo = if base_mul.is_finite() {
        base_mul.max(0.0).min(hi)
    } else {
        0.0
    };
    if cw_mul.is_finite() {
        cw_mul.clamp(lo, hi)
    } else {
        lo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fidelity_ext::{cap_proxy_text_height, should_skip_proxy_stub_text};
    use acadrust::entities::{Circle, Insert, Line};
    use acadrust::tables::BlockRecord;
    use acadrust::{DxfWriter, EntityType, Vector3};

    #[test]
    fn text_style_font_map_reads_an_empty_style_name_as_standard() {
        let mut doc = CadDocument::new();
        {
            let st = doc.text_styles.get_mut("Standard").expect("Standard");
            st.font_file = "tssdeng.shx".to_string();
            st.big_font_file = "gbcbig.shx".to_string();
        }
        let m = build_text_style_font_map(&doc);
        let want = ("tssdeng.shx".to_string(), "gbcbig.shx".to_string());
        assert_eq!(m.get(""), Some(&want));
        assert_eq!(m.get("standard"), Some(&want));
        assert_eq!(crate::inspect_engine::resolve_primary_style_font(&m, ""), "tssdeng.shx");
    }

    #[test]
    fn fast_png_matches_skia_for_opaque_and_premultiplied_colors() {
        for alphas in [[255, 255, 255, 255], [0, 1, 128, 255]] {
            let mut pixmap = Pixmap::new(2, 2).unwrap();
            for (pixel, alpha) in pixmap.pixels_mut().iter_mut().zip(alphas) {
                *pixel = tiny_skia::ColorU8::from_rgba(37, 182, 249, alpha).premultiply();
            }
            let decode = |bytes: &[u8]| image::load_from_memory(bytes).unwrap().into_rgba8();
            let actual = decode(&encode_rgba_png(&pixmap).unwrap());
            assert_eq!(actual, decode(&pixmap.encode_png().unwrap()));
            assert_eq!(actual.pixels().map(|p| p[3]).collect::<Vec<_>>(), alphas);
        }
    }

    #[test]
    fn encode_pixmap_bytes_match_output_extension() {
        let dir = tempfile::tempdir().unwrap();
        let mut pixmap = Pixmap::new(4, 4).unwrap();
        pixmap.fill(SkColor::from_rgba8(255, 255, 255, 255));

        let png_path = dir.path().join("out.png");
        encode_pixmap(&pixmap, &png_path, 100).unwrap();
        assert_eq!(&fs::read(&png_path).unwrap()[..4], b"\x89PNG");

        let jpg_path = dir.path().join("out.jpg");
        encode_pixmap(&pixmap, &jpg_path, 100).unwrap();
        assert_eq!(&fs::read(&jpg_path).unwrap()[..2], b"\xff\xd8");

        // Unknown extensions must not silently receive JPEG bytes.
        let webp_path = dir.path().join("out.webp");
        assert!(encode_pixmap(&pixmap, &webp_path, 100).is_err());
        assert!(!webp_path.exists());
    }

    #[test]
    fn resolve_raster_out_path_honors_explicit_format() {
        assert_eq!(resolve_raster_out_path("out.jpg", Some("png")).unwrap(), "out.png");
        assert_eq!(resolve_raster_out_path("out.png", Some("jpeg")).unwrap(), "out.jpg");
        assert_eq!(resolve_raster_out_path("out", Some("PNG")).unwrap(), "out.png");
        assert_eq!(resolve_raster_out_path("out.png", None).unwrap(), "out.png");
        assert!(resolve_raster_out_path("out.png", Some("webp")).is_err());
    }

    #[test]
    fn font_cache_rechecks_fallback_and_same_size_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user.ttf");
        let custom = path.to_str();
        let Some((mut bytes, _, _)) = load_font_bytes_with_source(None) else {
            return;
        };
        let (_, fallback) = load_font_with_source(custom).unwrap();
        assert_ne!(fallback, custom.unwrap());
        bytes.push(0);
        fs::write(&path, &bytes).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let (old, source) = load_font_with_source(custom).unwrap();
        assert_eq!(source, custom.unwrap());
        assert!(old.pdf_font().is_some());
        *bytes.last_mut().unwrap() = 1;
        fs::write(&path, &bytes).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        let (new, _) = load_font_with_source(custom).unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
        assert!(new.pdf_font().is_some());
    }

    #[test]
    fn font_cache_evicts_to_limits_and_keeps_borrowed_fonts_usable() {
        let Some((data, index, _)) = load_font_bytes_with_source(None) else {
            return;
        };
        let font = || Arc::new(Font::from_bytes(data.clone(), index).unwrap());
        let entry = |source: &str, bytes, font| CachedFont {
            source: source.into(), requested_face: 0, version: None, bytes, font,
        };
        let limits = cad_shx::CacheLimits { max_entries: 3, max_bytes: 100 };
        let sources = |cache: &[CachedFont]| cache.iter().map(|e| e.source.clone()).collect::<Vec<_>>();

        let mut cache = Vec::new();
        let borrowed = font();
        drop(insert_cached_font(&mut cache, entry("a", 60, Arc::clone(&borrowed)), &limits));
        drop(insert_cached_font(&mut cache, entry("b", 60, font()), &limits));
        assert_eq!(sources(&cache), ["b"]);
        assert_eq!(Arc::strong_count(&borrowed), 1);
        assert_ne!(borrowed.lookup_glyph_index('A'), 0);

        // Replacing a source must not count its old bytes against the budget.
        drop(insert_cached_font(&mut cache, entry("x", 40, font()), &limits));
        drop(insert_cached_font(&mut cache, entry("b", 60, font()), &limits));
        assert_eq!(sources(&cache), ["x", "b"]);
        for source in ["c", "d", "e"] {
            drop(insert_cached_font(&mut cache, entry(source, 20, font()), &limits));
            assert!(cache.len() <= limits.max_entries);
            assert!(cache.iter().map(|e| e.bytes).sum::<usize>() <= limits.max_bytes);
        }
        assert_eq!(sources(&cache), ["c", "d", "e"]);

        // The newest font stays even when it is larger than the whole budget.
        drop(insert_cached_font(&mut cache, entry("huge", 500, font()), &limits));
        assert_eq!(sources(&cache), ["huge"]);
    }

    #[test]
    fn clear_font_caches_releases_fonts_and_shx_registries() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::downgrade(&cached_shx_registry(Some(dir.path())));
        let path = dir.path().join("user.ttf");
        let font = load_font_bytes_with_source(None).map(|(bytes, _, _)| {
            fs::write(&path, bytes).unwrap();
            let (font, source) = load_font_with_source(path.to_str()).unwrap();
            assert_eq!(Some(source.as_str()), path.to_str());
            Arc::downgrade(&font)
        });
        clear_font_caches();
        assert!(registry.upgrade().is_none());
        assert!(font.is_none_or(|font| font.upgrade().is_none()));
    }

    #[test]
    fn polygon_projection_borrows_safe_rings_and_cuts_large_coordinates() {
        let rect = [0., 0., 16., 16.];
        let safe = [(-4., 3.), (4., 8.), (20., 7.)];
        assert_eq!(clip_polygon_f64(&safe, rect).as_ptr(), safe.as_ptr());
        let large = [(-1e8, 4.), (1e8, 4.), (1e8, 12.), (-1e8, 12.)];
        let clipped = clip_polygon_f64(&large, rect);
        assert_eq!(clipped.len(), 4);
        for corner in [(0., 4.), (16., 4.), (16., 12.), (0., 12.)] {
            assert!(clipped.contains(&corner));
        }
    }

    #[test]
    fn exact_polygon_rect_intersection_respects_concave_cutout() {
        let clip = [(0., 0.), (20., 0.), (20., 10.), (10., 10.), (10., 20.), (0., 20.)];
        let outside = [12., 12., 18., 18.];
        assert!(!clip_polygon_f64(&clip, outside).is_empty()); // Render margin retains the path.
        assert!(intersect_polygon_rect_f64(&clip, outside).is_empty());

        let inside = [2., 12., 8., 18.];
        let straddling = [8., 12., 18., 18.];
        for (box_, expected_right) in [(inside, 8.), (straddling, 10.)] {
            let polygon = intersect_polygon_rect_f64(&clip, box_);
            for corner in [
                (box_[0], 12.), (expected_right, 12.),
                (expected_right, 18.), (box_[0], 18.),
            ] {
                assert!(polygon.contains(&corner));
            }
            assert_eq!(polygon.len(), 4);
        }

        // A box that only touches the cut edge contributes no positive-width coverage.
        let touching = intersect_polygon_rect_f64(&clip, [10., 12., 18., 18.]);
        assert!(touching.iter().all(|&(x, _)| x == 10.));
    }

    #[test]
    fn clipped_runs_borrow_safe_paths_and_keep_disconnected_strokes_open() {
        let rect = [0., 0., 16., 16.];
        let safe = [(-4096., 3.), (4., 8.), (4112., 7.)];
        for closed in [false, true] {
            let mut calls = 0;
            for_each_clipped_run(&safe, closed, rect, |run, close| {
                assert!(std::ptr::eq(run, &safe[..]));
                assert_eq!(close, closed);
                calls += 1;
            });
            assert_eq!(calls, 1);
        }
        let outside = [(-8192., 4.), (8., 4.), (8192., 4.), (8192., 12.), (-8192., 12.)];
        let mut runs = Vec::new();
        for_each_clipped_run(&outside, true, rect, |run, close| {
            assert!(!close);
            runs.push(run.to_vec());
        });
        assert_eq!(runs, [vec![(0., 4.), (8., 4.), (16., 4.)], vec![(16., 12.), (0., 12.)]]);
        for empty in [&outside[..0], &outside[..1], &outside[2..4]] {
            for_each_clipped_run(empty, false, rect, |_, _| panic!("unexpected stroke"));
        }
    }

    #[test]
    fn thin_viewport_keeps_world_bounds_inside_raster() {
        for (w, h) in [(300., 1.), (1., 300.), (30., 1.), (1., 30.)] {
            for edge in [64, 512, 2048, 4096] {
                let vp = Viewport::new((0., 0., w, h), edge, 0.);
                for (x, y) in [(0., 0.), (w, h)] {
                    let (u, v) = vp.to_px_f64(x, y);
                    assert!((0.0..vp.width as f64).contains(&u), "x={u}, width={}", vp.width);
                    assert!((0.0..vp.height as f64).contains(&v), "y={v}, height={}", vp.height);
                }
            }
        }
    }

    #[test]
    fn pixel_projection_round_trips_rotated_and_mirrored_bounds() {
        let bounds = (-42.0, -13.0, 54.0, 21.0);
        for max_px in [8, 63, 64, 1057, 4096] {
            for ucs in [0.0, 35.0, -90.0, 180.0] {
                let vp = Viewport::new(bounds, max_px, ucs);
                let rebuilt = Viewport::from_rendered(
                    [bounds.2, bounds.3, bounds.0, bounds.1], vp.width, vp.height, ucs,
                );
                for x in [bounds.0, bounds.2] {
                    for y in [bounds.1, bounds.3] {
                        let (wx, wy) = rot_xy(x, y, vp.cos_a, -vp.sin_a);
                        let (px, py) = vp.to_px_f64(wx, wy);
                        assert_eq!(rebuilt.to_px_f64(wx, wy), (px, py));
                        for (w, h) in [(vp.width, vp.height), (317, 95)] {
                            let map = vp.pixel_mapping(w, h);
                            let world = [wx - map.scene_anchor[0], wy - map.scene_anchor[1]];
                            let expected = [px * w as f64 / vp.width as f64, py * h as f64 / vp.height as f64];
                            for (i, [a, b]) in map.pixel_basis.iter().enumerate() {
                                let value = map.pixel_anchor[i] + a * world[0] + b * world[1];
                                assert!((value - expected[i]).abs() < 1e-9);
                            }
                        }
                        assert!((vp.xmin + (px - vp.ox) / vp.scale - x).abs() < 1e-10);
                        assert!((vp.ymax - (py - vp.oy) / vp.scale - y).abs() < 1e-10);
                    }
                }
                assert!((vp.screen_text_rot_rad(ucs.to_radians())).abs() < 1e-10);
            }
        }
    }

    #[test]
    fn test_proxy_stub_text_filter_and_height_cap() {
        assert!(should_skip_proxy_stub_text(
            "AecDbWall (AecArchBase70)",
            false,
            true
        ));
        assert!(should_skip_proxy_stub_text("AcDbProxyEntity", false, true));
        assert!(should_skip_proxy_stub_text(
            "Custom Proxy Label",
            false,
            true
        ));
        assert!(!should_skip_proxy_stub_text("Room 101", false, true));
        assert!(!should_skip_proxy_stub_text(
            "[PROXY: AcDbWall]",
            true,
            true
        ));
        assert!(!should_skip_proxy_stub_text(
            "AecDbWall (AecArchBase70)",
            false,
            false
        ));

        assert!((cap_proxy_text_height(20.0, 1.0, Some(8.0)) - 2.0).abs() < 1e-6);
        assert!((cap_proxy_text_height(5.0, 1.0, Some(0.2)) - 0.05).abs() < 1e-6);
        assert!((cap_proxy_text_height(0.003, 1.0, Some(0.2)) - 0.003).abs() < 1e-9);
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
        pdoc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        DxfWriter::new(&pdoc).write_to_file(&parent_dxf).unwrap();

        let (outcome, _) = render_scene(&RenderSceneOpts {
            path: parent_dxf.to_str().unwrap(),
            out_path: out_jpg.to_str().unwrap(),
            layout: "Model",
            auto_rotate: true,
            theme: "light",
            bbox_override: None,
            max_px: 800,
            max_kb: 120,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            revcloud_boxes: &[],
            shx_dir: None,
            layers: None,
            labels_path: None,
            allow_labels_overwrite: false,
            renderer: RenderBackend::TinySkia,
        })
        .unwrap();

        assert!(
            outcome.bbox[0] <= 0.0 && outcome.bbox[2] >= 240.0,
            "bbox={:?}",
            outcome.bbox
        );
        assert!(
            outcome.bbox[1] <= 0.0 && outcome.bbox[3] >= 340.0,
            "bbox={:?}",
            outcome.bbox
        );
        assert!(outcome.drawn_primitives >= 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cjk_face_index_only_for_ttc_collections() {
        assert_eq!(cjk_face_index_for_path("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"), 2);
        assert_eq!(cjk_face_index_for_path("/home/u/.local/share/fonts/NotoSansCJKsc-Regular.otf"), 0);
        assert_eq!(cjk_face_index_for_path("C:\\Windows\\Fonts\\msyh.TTC"), 0);
        assert_eq!(cjk_face_index_for_path("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"), 0);
    }

    #[test]
    fn installed_latin_font_lacks_cjk_coverage() {
        for latin in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ] {
            if let Some(source) = FontSource::file(latin.to_string()) {
                assert!(!source.covers_cjk(), "{latin} must not pass CJK coverage validation");
                assert!(source.maps_char('A'), "{latin} must stay usable as a Latin fallback");
            }
        }
    }

    /// Smallest sfnt `ttf-parser` accepts, mapping only `ch` (to glyph 1).
    fn minimal_font(ch: char) -> Vec<u8> {
        let mut cmap = Vec::new();
        for v in [0u16, 1, 3, 10, 0, 12, 12, 0] {
            cmap.extend(v.to_be_bytes()); // one (Windows, full Unicode) format 12 subtable at 12
        }
        for v in [28u32, 0, 1, ch as u32, ch as u32, 1] {
            cmap.extend(v.to_be_bytes());
        }
        let mut head = vec![0u8; 54];
        head[..4].copy_from_slice(&[0, 1, 0, 0]);
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[..4].copy_from_slice(&[0, 1, 0, 0]);
        let maxp = vec![0, 0, 0x50, 0, 0, 2];

        let tables = [(b"cmap", cmap), (b"head", head), (b"hhea", hhea), (b"maxp", maxp)];
        let mut out = vec![0, 1, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0];
        let mut offset = 12 + 16 * tables.len();
        for (tag, data) in &tables {
            out.extend(*tag);
            for v in [0, offset as u32, data.len() as u32] {
                out.extend(v.to_be_bytes());
            }
            offset += data.len();
        }
        out.extend(tables.into_iter().flat_map(|(_, data)| data));
        out
    }

    fn write_font(path: &Path, bytes: &[u8]) -> String {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn fallback_path(roots: &[PathBuf], latin: &[&str]) -> Option<String> {
        select_fallback_font_source(roots, latin).map(|(s, _)| s.path)
    }

    #[test]
    fn font_scan_accepts_cjk_coverage_not_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // Best-looking names, none usable: Latin-only, corrupt, empty, and a directory.
        write_font(&root.join("NotoSansCJK-Regular.ttc"), &minimal_font('A'));
        write_font(&root.join("wqy-zenhei.ttc"), b"not a font");
        write_font(&root.join("simhei.ttf"), b"");
        fs::create_dir(root.join("msyh.ttf")).unwrap();
        // `fc-match` used to find CJK fonts whose name is not in the hint list.
        let unhinted = write_font(&root.join("lxgw/LXGWWenKai-Regular.ttf"), &minimal_font('中'));
        let roots = [root];
        assert_eq!(fallback_path(&roots, &[]).as_deref(), Some(unhinted.as_str()));

        let hinted = write_font(&roots[0].join("arphic/ukai.ttc"), &minimal_font('中'));
        assert_eq!(fallback_path(&roots, &[]).as_deref(), Some(hinted.as_str()));
    }

    /// A TrueType collection holding `fonts` one after another.
    fn font_collection(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"ttcf\0\x01\0\0".to_vec();
        out.extend((fonts.len() as u32).to_be_bytes());
        let mut base = (12 + 4 * fonts.len()) as u32;
        for font in fonts {
            out.extend(base.to_be_bytes());
            base += font.len() as u32;
        }
        for font in fonts {
            let base = out.len() as u32;
            let mut font = font.clone();
            let tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
            for record in font[12..12 + 16 * tables].chunks_exact_mut(16) {
                let offset = u32::from_be_bytes(record[8..12].try_into().unwrap());
                record[8..12].copy_from_slice(&(base + offset).to_be_bytes());
            }
            out.extend(font);
        }
        out
    }

    #[test]
    fn reading_a_font_in_parts_answers_like_reading_it_whole() {
        let single = minimal_font('中');
        let collection = font_collection(&[minimal_font('A'), minimal_font('中')]);
        let in_parts = |data: &[u8], index, ch| {
            Font::reader_maps_char_at(&mut std::io::Cursor::new(data), index, ch).unwrap()
        };
        assert!(in_parts(&single, 0, '中') && !in_parts(&single, 0, 'A'));
        assert!(in_parts(&collection, 1, '中') && !in_parts(&collection, 0, '中'));
        // An index past the last face falls back to the first one.
        assert!(in_parts(&single, 2, '中') && in_parts(&collection, 2, 'A'));

        // Cut off at any byte, both ways agree and neither fails.
        for font in [&single, &collection] {
            for len in 0..=font.len() {
                for (index, ch) in [(0, 'A'), (0, '中'), (1, '中'), (2, 'A')] {
                    let data = &font[..len];
                    let whole = Font::bytes_map_char_at(data, index, ch);
                    assert_eq!(in_parts(data, index, ch), whole, "{len} bytes, {index}, {ch}");
                }
            }
        }
    }

    #[test]
    fn a_font_that_shrinks_or_fails_while_it_is_read_is_not_fatal() {
        use std::io::{Cursor, Error, Read, Result, Seek, SeekFrom};
        /// Serves `reads` reads, then acts as a truncated file or as a failing disk.
        struct Unstable {
            data: Cursor<Vec<u8>>,
            reads: usize,
            failure: Option<std::io::ErrorKind>,
        }
        impl Read for Unstable {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
                if self.reads == 0 {
                    return self.failure.map_or(Ok(0), |kind| Err(Error::from(kind)));
                }
                self.reads -= 1;
                self.data.read(buf)
            }
        }
        impl Seek for Unstable {
            fn seek(&mut self, pos: SeekFrom) -> Result<u64> {
                self.data.seek(pos)
            }
        }
        let probe = |reads, failure| {
            let mut font = Unstable { data: Cursor::new(minimal_font('中')), reads, failure };
            Font::reader_maps_char_at(&mut font, 0, '中')
        };
        assert!(probe(usize::MAX, None).unwrap());
        for reads in 0..4 {
            assert!(!probe(reads, None).unwrap());
            assert!(probe(reads, Some(std::io::ErrorKind::Other)).is_err());
        }
    }

    #[test]
    fn fonts_without_cjk_are_probed_once_until_they_change() {
        let dir = tempfile::tempdir().unwrap();
        let latin = write_font(&dir.path().join("latin.ttf"), &minimal_font('A'));
        let corrupt = write_font(&dir.path().join("corrupt.ttf"), b"not a font");
        let misses = Mutex::new(FontMisses::new());
        let probed = Mutex::new(Vec::new());
        let find = |scanned: &[String]| {
            let found = first_cjk_font(scanned, &misses, |source| {
                probed.lock().unwrap().push(source.path.clone());
                source.probe_cjk()
            });
            (found.map(|s| s.path), std::mem::take(&mut *probed.lock().unwrap()))
        };

        let mut scanned = vec![latin.clone(), corrupt.clone()];
        assert_eq!(find(&scanned), (None, vec![latin.clone(), corrupt.clone()]));
        assert_eq!(find(&scanned), (None, vec![]));

        // Overwriting a known file in place does not touch its directory, and must count.
        write_font(Path::new(&corrupt), &minimal_font('中'));
        assert_eq!(find(&scanned), (Some(corrupt.clone()), vec![corrupt.clone()]));
        write_font(Path::new(&corrupt), b"broken again");
        assert_eq!(find(&scanned), (None, vec![corrupt]));

        // A newly installed font is the only one that needs probing.
        let added = write_font(&dir.path().join("added.ttf"), &minimal_font('中'));
        scanned.push(added.clone());
        assert_eq!(find(&scanned), (Some(added.clone()), vec![added]));
    }

    #[test]
    fn a_font_that_could_not_be_read_is_probed_again() {
        let dir = tempfile::tempdir().unwrap();
        let font = write_font(&dir.path().join("font.ttf"), &minimal_font('中'));
        let misses = Mutex::new(FontMisses::new());
        let scanned = [font.clone()];
        let failed = first_cjk_font(&scanned, &misses, |_| Err(std::io::ErrorKind::Other.into()));
        assert!(failed.is_none());
        let found = first_cjk_font(&scanned, &misses, FontSource::probe_cjk);
        assert_eq!(found.map(|s| s.path), Some(font));
    }

    #[test]
    fn a_font_over_the_size_limit_does_not_hide_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let resize = |path: &str, len| {
            fs::File::options().write(true).open(path).unwrap().set_len(len).unwrap();
        };
        // The name puts it first, as for the 120 MB collection Source Han Sans ships.
        let large = write_font(&dir.path().join("SourceHanSans.ttc"), &minimal_font('中'));
        let usable = write_font(&dir.path().join("other.ttf"), &minimal_font('中'));
        let roots = [dir.path().to_path_buf()];
        resize(&large, MAX_FONT_FILE_BYTES + 1);
        assert_eq!(fallback_path(&roots, &[]).as_deref(), Some(usable.as_str()));

        // Asked for by name: report it and draw with the default font.
        if let Some((_, default)) = load_font_with_source(None) {
            let (loaded, warning) = load_font_with_source_checked(Some(&large));
            assert_eq!(loaded.map(|(_, source)| source), Some(default));
            assert_eq!(warning, Some(format!("font_unavailable({large})")));
        }

        resize(&large, MAX_FONT_FILE_BYTES);
        assert_eq!(fallback_path(&roots, &[]).as_deref(), Some(large.as_str()));
    }

    #[test]
    fn font_scan_prefers_regular_weight() {
        let dir = tempfile::tempdir().unwrap();
        for weight in ["Black", "Bold", "Irregular", "Regular", "Thin"] {
            let name = format!("NotoSansCJK-{weight}.ttc");
            write_font(&dir.path().join(name), &minimal_font('中'));
        }
        let picked = fallback_path(&[dir.path().to_path_buf()], &[]).unwrap();
        assert!(picked.ends_with("NotoSansCJK-Regular.ttc"), "{picked}");
    }

    #[test]
    fn missing_system_cjk_font_falls_back_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let empty = [dir.path().join("missing"), dir.path().to_path_buf()];
        let embedded = cfg!(feature = "embedded-cjk-font");
        assert_eq!(fallback_path(&empty, &["/missing/latin.ttf"]).is_some(), embedded);
        if embedded {
            return;
        }
        // Symbol-only fonts are not a Latin fallback; any scanned Latin font is.
        write_font(&dir.path().join("Emoji.ttf"), &minimal_font('\u{1F600}'));
        assert_eq!(fallback_path(&empty, &[]), None);
        let scanned = write_font(&dir.path().join("Some-Latin.ttf"), &minimal_font('A'));
        assert_eq!(fallback_path(&empty, &[]).as_deref(), Some(scanned.as_str()));
        // A well-known Latin path still outranks an arbitrary scanned one.
        let known = write_font(&dir.path().join("known/latin.dat"), &minimal_font('A'));
        assert_eq!(fallback_path(&empty, &[&known]).as_deref(), Some(known.as_str()));
    }

    #[test]
    fn font_scan_budget_is_per_root_and_depth_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let (crowded, small) = (dir.path().join("crowded"), dir.path().join("small"));
        fs::create_dir_all(&crowded).unwrap();
        for i in 0..4100 {
            fs::write(crowded.join(format!("{i}.ttf")), b"").unwrap();
        }
        let reachable = write_font(&small.join("1/2/3/a.ttf"), b"x");
        write_font(&small.join("1/2/3/4/too-deep.ttf"), b"x");
        assert_eq!(discover_fonts_in_dirs(std::slice::from_ref(&crowded)).len(), 4096);
        let fonts = discover_fonts_in_dirs(&[crowded, small]);
        assert_eq!(fonts.len(), 4097);
        assert!(fonts.contains(&reachable));
    }

    #[cfg(unix)]
    #[test]
    fn font_scan_enters_symlink_cycles_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fonts");
        // Shallow enough to be listed again through `a/z` and `b/z` without the guard.
        let font = write_font(&root.join("z/a.ttf"), b"x");
        for link in ["a", "b"] {
            std::os::unix::fs::symlink(&root, root.join(link)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("missing"), root.join("dangling.ttf")).unwrap();
        let fonts = discover_fonts_in_dirs(std::slice::from_ref(&root));
        assert_eq!(fonts.iter().filter(|f| f.ends_with("a.ttf")).collect::<Vec<_>>(), [&font]);
        assert_eq!(fallback_path(&[root], &[]).is_some(), cfg!(feature = "embedded-cjk-font"));
    }

    #[test]
    fn font_scan_roots_follow_runtime_config() {
        let system = ["/usr/local/share/fonts", "/usr/share/fonts"].map(PathBuf::from);
        let roots = |xdg: &'static str, home: &'static str| {
            font_scan_roots(&cad_runtime::runtime_config::RuntimeConfig::from_lookup(|k| match k {
                "XDG_DATA_HOME" => Some(xdg),
                "HOME" => Some(home),
                _ => None,
            }))
        };
        assert_eq!(roots("", ""), system);
        let user = ["/x/fonts", "/h/.local/share/fonts", "/h/.fonts"].map(PathBuf::from);
        assert_eq!(roots("/x", "/h"), [&user[..], &system[..]].concat());
    }

    #[test]
    fn test_fontdue_0x80_0x100_engineering_symbols_regression_issue_169() {
        // Guard against `fontdue #169` (wrong glyphs returned for U+0080..U+0100 on certain TTC cmap tables).
        if let Some(font) = load_font(None) {
            for ch in ['\u{00B0}', '\u{00B1}', '\u{00B2}', '\u{00B3}', '\u{00D7}', '\u{00D8}'] {
                let gid = font.lookup_glyph_index(ch);
                assert!(gid != 0, "system font missing glyph for U+{:04X} ('{ch}')", ch as u32);
                let (m, bmp) = font.rasterize(ch, 24.0);
                assert!(
                    m.advance_width > 0.0 && m.width > 0 && m.height > 0 && bmp.iter().any(|&v| v > 0),
                    "U+{:04X} ('{ch}') rasterized empty",
                    ch as u32
                );
            }
        }
    }

    #[test]
    fn effective_lw_mul_preserves_hairline_and_thick_dxf_weights() {
        let lut = PaletteLut::new(ThemeMode::Light);
        let mk = |mm_x100: Option<u16>| crate::rich_ir::StyleEntry {
            layer_name: "0".to_string(),
            color: ResolvedColor::Aci(7),
            alpha: 255,
            lineweight_mm_x100: mm_x100,
            linetype_name: "continuous".to_string(),
            linetype_scale_bits: crate::rich_ir::StyleEntry::encode_lt_scale(1.0),
        };
        assert!((lut.effective_lw_mul(&mk(Some(0))) - 0.55).abs() < 1e-4);
        assert!((lut.effective_lw_mul(&mk(Some(25))) - 1.0).abs() < 1e-4);
        assert!((lut.effective_lw_mul(&mk(Some(100))) - 4.0).abs() < 1e-4);
        assert!((lut.effective_lw_mul(&mk(Some(211))) - (2.11 / 0.25) as f32).abs() < 1e-4);
    }

    #[test]
    fn wide_bulged_lwpolyline_emits_filled_contours() {
        let mut doc = acadrust::CadDocument::new();
        let mut lp = acadrust::entities::LwPolyline::default();
        lp.constant_width = 4.0;
        lp.vertices = vec![
            acadrust::entities::LwVertex {
                location: acadrust::types::Vector2::new(0.0, 0.0),
                bulge: 0.5,
                start_width: 0.0,
                end_width: 0.0,
                vertex_id: 0,
            },
            acadrust::entities::LwVertex {
                location: acadrust::types::Vector2::new(100.0, 0.0),
                bulge: 0.0,
                start_width: 0.0,
                end_width: 0.0,
                vertex_id: 1,
            },
        ];
        doc.add_entity(acadrust::EntityType::LwPolyline(lp)).unwrap();
        let ir = crate::rich_ir::build_rich_scene_ir(
            &doc,
            std::path::Path::new("/tmp/wide_bulge.dwg"),
            "Model",
            false,
            None,
        )
        .unwrap();
        let filled = ir
            .primitives
            .iter()
            .filter(|p| matches!(p, RichPrimitive::FilledContours { .. }))
            .count();
        let stroked = ir
            .primitives
            .iter()
            .filter(|p| matches!(p, RichPrimitive::StrokePolyline { .. }))
            .count();
        assert!(filled >= 1, "expected FilledContours for wide bulged LwPolyline");
        assert_eq!(stroked, 0, "expected no redundant round-capped centerline stroke");
    }

    #[test]
    fn shx_missing_char_advance_follows_the_raster_font_chain() {
        let (h, wf) = (2.0, 0.8);
        // No primary TTF: the raster draws no fallback span, so the SHX engine's fixed estimate
        // applies even when fallback fonts exist.
        let fallbacks = load_fallback_fonts(None);
        for fb in [&[][..], &fallbacks[..]] {
            assert_eq!(shx_missing_char_advance(None, fb, 'A', h, wf), 0.6 * h * wf);
            assert_eq!(shx_missing_char_advance(None, fb, '中', h, wf), h * wf);
        }
        let Some(font) = load_font(None) else { return };
        let em = (h * crate::rich_ir::text_layout::EM_PER_HEIGHT) as f32;
        for ch in ['A', '中', '\u{10FFFF}'] {
            let covering = if font.lookup_glyph_index(ch) != 0 {
                Some(font.as_ref())
            } else {
                fallbacks.iter().find(|f| f.lookup_glyph_index(ch) != 0).map(Arc::as_ref)
            };
            let want = covering.map_or(if ch.is_ascii() { 0.6 * h * wf } else { h * wf }, |f| {
                (f.advance_width(ch, em) * (wf as f32)) as f64
            });
            assert_eq!(shx_missing_char_advance(Some(font.as_ref()), &fallbacks, ch, h, wf), want, "{ch:?}");
        }
    }

    #[test]
    fn text_greeking_bar_conserves_energy_and_respects_bounds() {
        let mk = |h: f64| TextPlacement {
            text: "NOTE",
            anchor_world: [10.0, 20.0],
            height_world: h,
            rot_rad: 0.0,
            width_factor: 1.0,
            align_x: 0.0,
            align_y: 0.0,
            underlined: false,
            primary_font: "",
            big_font: "",
            alpha: 255,
        };
        // Below 0.15 px cap height -> suppressed completely.
        assert!(compute_text_greeking_bar(&mk(0.10), 10.0, 1.0).is_none());
        // Sub-1px total width -> suppressed completely.
        assert!(compute_text_greeking_bar(&mk(0.50), 0.8, 1.0).is_none());
        // Legible-silhouette sub-glyph run (0.5 px tall, 20 px wide) -> soft alpha bar.
        let (p0, p1, bar_w, alpha) =
            compute_text_greeking_bar(&mk(0.50), 20.0, 1.0).expect("greeking bar expected");
        assert!((p0[0] - 10.0).abs() < 1e-6 && (p1[0] - 30.0).abs() < 1e-6);
        assert!((p0[1] - 20.25).abs() < 1e-6 && (p1[1] - 20.25).abs() < 1e-6);
        assert!((bar_w - 0.55).abs() < 1e-4);
        assert!(alpha > 60 && alpha < 140, "unexpected alpha={alpha}");
        // Taller 1.1 px run just under min_text_px_h=1.5 -> darker than 0.5 px run.
        let (_, _, bar_w2, alpha2) =
            compute_text_greeking_bar(&mk(1.10), 20.0, 1.0).expect("greeking bar expected");
        assert!((bar_w2 - 1.10).abs() < 1e-4);
        assert!(alpha2 >= alpha, "taller greeked run must not be fainter than shorter run");
    }

    #[test]
    fn full_frame_respects_stroke_alpha_on_tiny_skia_and_vello() {
        let make_doc = |transparency: acadrust::types::Transparency| {
            let mut doc = acadrust::CadDocument::new();
            let mut line = acadrust::entities::Line::from_coords(0.0, 50.0, 0.0, 100.0, 50.0, 0.0);
            line.common.color = acadrust::types::Color::Rgb { r: 0, g: 0, b: 0 };
            line.common.transparency = transparency;
            doc.add_entity(acadrust::EntityType::Line(line)).unwrap();
            let mut txt = acadrust::entities::Text::with_value(
                "WATERMARK".to_string(),
                acadrust::types::Vector3::new(10.0, 10.0, 0.0),
            )
            .with_height(15.0);
            txt.common.color = acadrust::types::Color::Rgb { r: 0, g: 0, b: 0 };
            txt.common.transparency = transparency;
            doc.add_entity(acadrust::EntityType::Text(Box::new(txt))).unwrap();
            doc
        };
        let render_min_luma = |doc: &acadrust::CadDocument, backend: RenderBackend| {
            let dir = std::env::temp_dir().join(format!(
                "cadpeek_alpha_{}_{}",
                std::process::id(),
                backend.as_str()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let dxf = dir.join("in.dxf");
            let png = dir.join("out.png");
            acadrust::DxfWriter::new(doc).write_to_file(&dxf).unwrap();
            let path_s = dxf.to_string_lossy();
            let out_s = png.to_string_lossy();
            let (outcome, _) = render_scene(&RenderSceneOpts {
                path: &path_s,
                out_path: &out_s,
                layout: "Model",
                auto_rotate: false,
                theme: "light",
                bbox_override: None,
                max_px: 200,
                max_kb: 0,
                font_path: None,
                ctb_path: None,
                coord_grid: false,
                revcloud_boxes: &[],
                shx_dir: None,
                layers: None,
                labels_path: None,
                allow_labels_overwrite: false,
                renderer: backend,
            })
            .unwrap();
            assert!(outcome.ok);
            let img = image::open(&png).unwrap().to_rgba8();
            let min_luma = img
                .pixels()
                .map(|p| p[0].min(p[1]).min(p[2]))
                .min()
                .unwrap_or(255);
            let _ = std::fs::remove_dir_all(&dir);
            min_luma
        };
        let opaque = make_doc(acadrust::types::Transparency::OPAQUE);
        let semi = make_doc(acadrust::types::Transparency::Explicit(204));
        let backends: &[RenderBackend] = if cfg!(feature = "vello-experimental") {
            &[RenderBackend::TinySkia, RenderBackend::Vello]
        } else {
            &[RenderBackend::TinySkia]
        };
        for &backend in backends {
            let luma_opaque = render_min_luma(&opaque, backend);
            let luma_semi = render_min_luma(&semi, backend);
            assert!(
                luma_semi > luma_opaque.saturating_add(100),
                "backend={backend:?}: expected semi-transparent stroke/text to be much lighter than opaque (opaque={luma_opaque}, semi={luma_semi})"
            );
        }
    }

    #[test]
    fn clamp_wide_stroke_mul_handles_inverted_and_non_finite_bounds() {
        assert_eq!(clamp_wide_stroke_mul(10.0, 2.0, 8.0), 8.0);
        assert_eq!(clamp_wide_stroke_mul(1.0, 2.0, 8.0), 2.0);
        // Previously panicked when `base_lw * width_mul` (e.g. 8.44) > `max_mul` (6.0).
        assert_eq!(clamp_wide_stroke_mul(12.0, 8.44, 6.0), 6.0);
        assert_eq!(clamp_wide_stroke_mul(3.0, 8.44, 6.0), 6.0);
        assert_eq!(clamp_wide_stroke_mul(f32::NAN, 8.44, 6.0), 6.0);
        assert_eq!(clamp_wide_stroke_mul(5.0, f32::NAN, 6.0), 5.0);
        assert_eq!(clamp_wide_stroke_mul(5.0, 2.0, f32::NAN), 0.0);
    }

    #[test]
    fn render_scene_to_png_bytes_matches_png_file_and_writes_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let dxf = dir.path().join("scene.dxf");
        let png = dir.path().join("scene.png");
        let mut doc = acadrust::CadDocument::new();
        doc.add_entity(acadrust::EntityType::Line(
            acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 120.0, 60.0, 0.0),
        ))
        .unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
        let dxf_s = dxf.to_string_lossy();
        let png_s = png.to_string_lossy();
        let (mem_out, mem_bytes) = render_scene_to_png_bytes(&RenderMemOpts {
            path: &dxf_s,
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            bbox_override: None,
            max_px: 300,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            revcloud_boxes: &[],
            shx_dir: None,
            layers: None,
            renderer: RenderBackend::TinySkia,
        })
        .unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let (file_out, _) = render_scene(&RenderSceneOpts {
            path: &dxf_s,
            out_path: &png_s,
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            bbox_override: None,
            max_px: 300,
            max_kb: 0,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            revcloud_boxes: &[],
            shx_dir: None,
            layers: None,
            labels_path: None,
            allow_labels_overwrite: false,
            renderer: RenderBackend::TinySkia,
        })
        .unwrap();
        assert_eq!(mem_bytes, std::fs::read(&png).unwrap());
        assert_eq!(mem_out.width, file_out.width);
        assert_eq!(mem_out.height, file_out.height);
        assert_eq!(mem_out.bbox, file_out.bbox);
    }

    fn clip(points: &[[f64; 2]], inverted: bool, parent_clip: Option<u32>) -> crate::rich_ir::ClipRegion {
        crate::rich_ir::ClipRegion { polygon_world: points.to_vec(), inverted, parent_clip }
    }

    fn run(l: f32, t: f32, r: f32, b: f32) -> tiny_skia::Rect {
        tiny_skia::Rect::from_ltrb(l, t, r, b).expect("valid run")
    }

    /// A test output space: world points scaled by `scale`, slivers measured in its own unit.
    #[derive(Clone, Copy)]
    struct ScaledSpace {
        scale: f64,
        min_extent: f64,
    }

    impl ClipSpace for ScaledSpace {
        fn project(&self, wx: f64, wy: f64) -> (f64, f64) {
            (self.scale * wx, self.scale * wy)
        }

        fn min_visible_extent(&self) -> f64 {
            self.min_extent
        }
    }

    const SAME: ScaledSpace = ScaledSpace { scale: 1., min_extent: 0.5 };

    #[test]
    fn clip_chain_culler_drops_text_only_when_it_misses_the_visible_clip() {
        // An L-shaped viewport: the top-right quarter of its bounding box is cut away.
        let concave = [[0., 0.], [200., 0.], [200., 100.], [100., 100.], [100., 200.], [0., 200.]];
        let regions = [clip(&concave, false, None)];
        let culler = ClipChainCuller::new(SAME, &regions);
        assert!(culler.keeps_run(run(20., 20., 60., 30.), Some(0)));
        // Partly visible text is kept for the clip to trim, on a straight edge and at the notch.
        assert!(culler.keeps_run(run(190., 20., 230., 30.), Some(0)));
        assert!(culler.keeps_run(run(80., 150., 130., 160.), Some(0)));
        // Wholly outside, past an edge or inside the notch of the bounding box (#1426).
        assert!(!culler.keeps_run(run(230., 20., 280., 30.), Some(0)));
        assert!(!culler.keeps_run(run(20., -60., 60., -40.), Some(0)));
        assert!(!culler.keeps_run(run(120., 120., 160., 135.), Some(0)));
        // Unclipped text and an unknown clip id keep the old page-only behavior.
        assert!(culler.keeps_run(run(230., 20., 280., 30.), None));
        assert!(culler.keeps_run(run(230., 20., 280., 30.), Some(9)));
        assert_eq!(
            culler.clipped_bounds([190., 20., 230., 30.], Some(0)),
            Some([190., 20., 200., 30.]),
        );
    }

    #[test]
    fn clip_chain_culler_follows_the_parent_chain_and_ignores_inverted_holes() {
        let square = |a: f64, b: f64| [[a, a], [b, a], [b, b], [a, b]];
        let regions = [
            clip(&square(0., 10.), false, None),
            clip(&square(5., 20.), false, Some(0)),
            clip(&square(0., 10.), true, None),
        ];
        let culler = ClipChainCuller::new(SAME, &regions);
        assert!(culler.keeps_run(run(6., 6., 8., 8.), Some(1)));
        // Inside the nested clip but outside its parent viewport.
        assert!(!culler.keeps_run(run(12., 12., 15., 15.), Some(1)));
        // An inverted XCLIP hole stays a conservative keep; the clip path still hides it.
        assert!(culler.keeps_run(run(2., 2., 4., 4.), Some(2)));
        // A projection maps world clips into the run's own output space.
        let scaled = ClipChainCuller::new(ScaledSpace { scale: 2., min_extent: 0.5 }, &regions);
        assert!(scaled.keeps_run(run(14., 14., 16., 16.), Some(0)));
        assert!(!scaled.keeps_run(run(24., 24., 30., 30.), Some(0)));
    }

    #[test]
    fn clip_chain_culler_measures_slivers_in_its_own_space_unit() {
        // The run overlaps the clip edge at x = 10 by 0.4 world units.
        let regions = [clip(&[[0., 0.], [10., 0.], [10., 10.], [0., 10.]], false, None)];
        // A 0.4-unit sliver is below the 0.5 rule of a pixel space but above a finer space's rule.
        let sliver = run(9.6, 2., 14., 4.);
        assert!(!ClipChainCuller::new(SAME, &regions).keeps_run(sliver, Some(0)));
        let fine = ScaledSpace { scale: 1., min_extent: 0.25 };
        assert!(ClipChainCuller::new(fine, &regions).keeps_run(sliver, Some(0)));
        // An overlap exactly at the space's threshold is visible; a coarser threshold drops it.
        let half = run(9.5, 2., 14., 4.);
        assert!(ClipChainCuller::new(SAME, &regions).keeps_run(half, Some(0)));
        let coarse = ScaledSpace { scale: 1., min_extent: 0.6 };
        assert!(!ClipChainCuller::new(coarse, &regions).keeps_run(half, Some(0)));
        // At 2x the clip edge sits at x = 20 and the overlap is measured after projection.
        let doubled = ClipChainCuller::new(ScaledSpace { scale: 2., min_extent: 0.5 }, &regions);
        assert!(doubled.keeps_run(run(19.4, 4., 28., 8.), Some(0)));
        assert!(!doubled.keeps_run(run(19.6, 4., 28., 8.), Some(0)));
        // A run wholly past the edge has no clipped bounds in any space.
        assert_eq!(ClipChainCuller::new(fine, &regions).clipped_bounds([20., 20., 30., 30.], Some(0)), None);
    }

    #[test]
    fn clip_chain_culler_keeps_tiny_runs_the_clip_does_not_cut() {
        let square = |a: f64, b: f64| [[a, a], [b, a], [b, b], [a, b]];
        let regions = [clip(&square(0., 10.), false, None), clip(&square(1., 9.), false, Some(0))];
        let culler = ClipChainCuller::new(SAME, &regions);
        // Thinner than the half-unit rule on both axes, wholly inside every clip of the chain:
        // kept, like the same run without a clip (#1426 review).
        let tiny = run(4., 4., 4.3, 4.2);
        assert!(culler.keeps_run(tiny, None));
        assert!(culler.keeps_run(tiny, Some(0)));
        assert!(culler.keeps_run(tiny, Some(1)));
        assert_eq!(culler.clipped_bounds([4., 4., 4.3, 4.2], Some(1)), Some([4., 4., 4.3, 4.2]));
        // Only one axis tiny, the other far inside: still kept.
        assert!(culler.keeps_run(run(2., 4., 7., 4.1), Some(1)));
        // A tiny run the clip does cut is judged again: its clipped sliver is below both the
        // rule and its own size, so it is dropped.
        assert!(!culler.keeps_run(run(8.8, 4., 9.1, 4.2), Some(1)));
        // A normal run cut to a sliver keeps the old rule.
        assert!(!culler.keeps_run(run(8.7, 4., 14., 6.), Some(1)));
        assert!(culler.keeps_run(run(8.5, 4., 14., 6.), Some(1)));
    }

    #[test]
    fn clip_chain_culler_visible_part_keeps_every_sliver_with_area() {
        let square = |a: f64, b: f64| [[a, a], [b, a], [b, b], [a, b]];
        let regions = [clip(&square(0., 10.), false, None), clip(&square(1., 9.), false, Some(0))];
        let culler = ClipChainCuller::new(SAME, &regions);
        // A run cut to 0.3 units: dropped as text, still visible ink for occlusion (#1469).
        let cut = [8.7, 4., 14., 6.];
        assert_eq!(culler.clipped_bounds(cut, Some(1)), None);
        let [x0, y0, x1, y1] = culler.visible_part(cut, Some(1)).unwrap();
        assert!((x0 - 8.7).abs() < 1e-12 && (x1 - 9.).abs() < 1e-12 && y0 == 4. && y1 == 6.);
        // Touching the edge, wholly outside, degenerate or non-finite boxes have no ink.
        assert_eq!(culler.visible_part([9., 4., 14., 6.], Some(1)), None);
        assert_eq!(culler.visible_part([9.5, 4., 14., 6.], Some(1)), None);
        assert_eq!(culler.visible_part([4., 4., 4., 6.], Some(1)), None);
        assert_eq!(culler.visible_part([4., 4., 3., 6.], None), None);
        assert_eq!(culler.visible_part([f64::NAN, 4., 5., 6.], None), None);
        // No clip chain: the box comes back unchanged however small.
        assert_eq!(culler.visible_part([4., 4., 4.01, 4.01], None), Some([4., 4., 4.01, 4.01]));
    }
}
