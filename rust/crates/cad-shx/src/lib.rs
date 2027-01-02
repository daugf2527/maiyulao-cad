//! Native pure-Rust AutoCAD `.shx` binary vector font decoder and text layout engine.
//!
//! Supports all three official AutoCAD `.shx` binary formats:
//! - **Shapes 1.0 / 1.1** (`AutoCAD-86 shapes 1.0\r\n\x1a` / `1.1`)
//! - **Unifont 1.0** (`AutoCAD-86 unifont 1.0\r\n\x1a`)
//! - **BigFont 1.0** (`AutoCAD-86 bigfont 1.0\r\n\x1a` — GB2312/GBK/GB18030 CJK double-byte fonts)

use acadrust::{
    entities::{CellStyle, Dimension, Table},
    objects::{ObjectType, RowCellStyle, TableStyle},
    tables::DimStyle,
    xdata::ExtendedData,
    CadDocument, EntityType, Handle, TextStyle,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::PI;
use std::fs;
pub mod builtin_shx;

use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex, OnceLock,
};

const ARC_CIRCLE_SPAN: f64 = PI / 18.0; // 10-degree tessellation step

/// Encoding big-font glyph codes are looked up in first when the drawing names no CJK code page.
fn default_bigfont_encoding() -> &'static encoding_rs::Encoding {
    encoding_rs::GB18030
}

/// Double-byte encoding of a `$DWGCODEPAGE` (`ANSI_932`, `ANSI_936`, `ANSI_949`, `ANSI_950`
/// and their aliases), in which a big font of that drawing numbers its glyphs. `None` for
/// single-byte and unknown code pages, whose drawings carry no code-page big font.
pub fn bigfont_encoding_for_code_page(code_page: &str) -> Option<&'static encoding_rs::Encoding> {
    let cp = code_page.trim().to_ascii_uppercase();
    if cp.contains("932") || cp.contains("SJIS") || cp.contains("SHIFT") {
        Some(encoding_rs::SHIFT_JIS)
    } else if cp.contains("950") || cp.contains("BIG5") {
        Some(encoding_rs::BIG5)
    } else if cp.contains("949") || cp.contains("KSC") || cp.contains("EUC-KR") || cp.contains("EUC_KR") {
        Some(encoding_rs::EUC_KR)
    } else if cp.contains("936") || cp.contains("GB") {
        Some(encoding_rs::GB18030)
    } else {
        None
    }
}

/// Binary container variant of an AutoCAD `.shx` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShxFontKind {
    Shapes,
    Unifont,
    Bigfont,
}

/// Single decoded SHX stroke polyline in baseline-relative coordinates.
pub type ShxStroke = Vec<(f64, f64)>;

/// Structured result of laying out a text string with SHX vector fonts.
#[derive(Debug, Clone, PartialEq)]
pub struct ShxTextLayout {
    pub polylines: Vec<ShxStroke>,
    pub total_width: f64,
    pub missing_glyphs: usize,
    pub missing_chars: Vec<char>,
}

/// Contiguous run of characters missing from SHX fonts, positioned for TTF fallback rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct ShxFallbackSpan {
    pub x_offset: f64,
    pub text: String,
}

/// Contiguous SHX-stroked span for exact baseline-aligned `PDFSHX = 2` searchable overlay text.
#[derive(Debug, Clone, PartialEq)]
pub struct ShxTextSpan {
    pub x_offset: f64,
    pub width: f64,
    pub text: String,
}

/// Hybrid SHX layout combining native single-stroke vector paths with positioned TTF fallback runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ShxHybridLayout {
    pub polylines: Vec<ShxStroke>,
    pub shx_spans: Vec<ShxTextSpan>,
    pub fallback_spans: Vec<ShxFallbackSpan>,
    pub total_width: f64,
}

/// Decoded vector strokes and horizontal advance for a single glyph in target font units.
#[derive(Debug, Clone, PartialEq)]
pub struct ShxGlyphStrokes {
    pub polylines: Vec<Vec<(f64, f64)>>,
    pub advance: f64,
}

/// The primary and big font a text style strokes its characters with.
///
/// The one place that decides which font draws a character and how far it advances, so
/// text layout can place and wrap runs with the steps the SHX backends draw them with.
#[derive(Debug, Clone, Copy)]
pub struct ShxTextFonts<'a> {
    primary: Option<&'a ShxFont>,
    bigfont: Option<&'a ShxFont>,
    /// Encoding big-font glyph codes are looked up in first: the drawing's `$DWGCODEPAGE`
    /// when it names a CJK code page (see [`ShxFontRegistry::for_code_page`]).
    bigfont_encoding: &'static encoding_rs::Encoding,
}

impl ShxTextFonts<'_> {
    /// Glyph of `ch`: ASCII from the primary font first, everything else from the big font first.
    pub fn glyph(&self, ch: char, height: f64, width_factor: f64) -> Option<ShxGlyphStrokes> {
        let decode = |font: Option<&ShxFont>| {
            font.and_then(|f| {
                f.encode_char_with_encoding(ch, self.bigfont_encoding)
                    .and_then(|c| f.decode_glyph(c, height, width_factor))
            })
        };
        if ch.is_ascii() {
            decode(self.primary).or_else(|| decode(self.bigfont))
        } else {
            decode(self.bigfont).or_else(|| decode(self.primary))
        }
    }

    /// Advance of a space. Half the height when neither font has a space glyph.
    pub fn space_advance(&self, height: f64, width_factor: f64) -> f64 {
        self.glyph(' ', height, width_factor)
            .map(|g| g.advance)
            .unwrap_or(0.5 * height * shx_width_factor(width_factor))
    }

    /// How far `ch` moves the pen when it is stroked: its glyph's advance, or the space
    /// advance for a space. `None` when neither font draws it (a fallback font does) and
    /// for tabs and line breaks, which the caller lays out.
    pub fn char_advance(&self, ch: char, height: f64, width_factor: f64) -> Option<f64> {
        if !height.is_finite() || height <= 0.0 || matches!(ch, '\t' | '\r' | '\n') {
            return None;
        }
        if ch == ' ' {
            return Some(self.space_advance(height, width_factor));
        }
        self.glyph(ch, height, width_factor).map(|g| g.advance)
    }

    /// Ink-tight horizontal stroke span `(min_x, max_x)` of `text` laid out left-to-right at
    /// `height` and `width_factor`, matching CAD `textbox` / justification bounds without the
    /// final character's trailing inter-character advance gap.
    ///
    /// Returns `None` for invalid inputs, control separators (`\t`, `\r`, `\n`), or any missing
    /// non-space glyph. Space-only text returns `(0.0, total_space_advance)`.
    pub fn text_box_x_span(&self, text: &str, height: f64, width_factor: f64) -> Option<(f64, f64)> {
        if !height.is_finite() || height <= 0.0 || text.is_empty() {
            return None;
        }
        let wf = shx_width_factor(width_factor);
        let mut pen_x = 0.0_f64;
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for ch in text.chars() {
            if matches!(ch, '\t' | '\r' | '\n') {
                return None;
            }
            if ch == ' ' {
                let space_adv = self.space_advance(height, wf);
                if !space_adv.is_finite() {
                    return None;
                }
                pen_x += space_adv;
                if !pen_x.is_finite() {
                    return None;
                }
                continue;
            }
            let glyph = self.glyph(ch, height, wf)?;
            if !glyph.advance.is_finite() {
                return None;
            }
            for poly in &glyph.polylines {
                for &(x, _y) in poly {
                    let wx = pen_x + x;
                    if !x.is_finite() || !wx.is_finite() {
                        return None;
                    }
                    min_x = min_x.min(wx);
                    max_x = max_x.max(wx);
                }
            }
            pen_x += glyph.advance;
            if !pen_x.is_finite() {
                return None;
            }
        }
        if min_x.is_finite() && max_x.is_finite() {
            Some((min_x, max_x))
        } else if pen_x.is_finite() {
            Some((0.0, pen_x))
        } else {
            None
        }
    }
}

/// Width factor SHX glyphs are scaled by: unset or tiny factors draw at 1.
fn shx_width_factor(width_factor: f64) -> f64 {
    if width_factor.is_finite() && width_factor > 0.05 {
        width_factor
    } else {
        1.0
    }
}

/// Parsed AutoCAD `.shx` vector font or shape file.
///
/// Shapes 1.0/1.1, Unifont 1.0/1.1, and BigFont 1.0/1.1 are all parsed and
/// stroke-evaluated natively by upstream `acadrust::shx::ShxFont`.
#[derive(Debug, Clone)]
pub struct ShxFont {
    pub name: String,
    pub kind: ShxFontKind,
    pub above: f64,
    pub below: f64,
    pub is_bigfont: bool,
    pub info: String,
    has_header_shape0: bool,
    /// Native upstream `acadrust::shx::ShxFont` engine.
    native: acadrust::shx::ShxFont,
    names: HashMap<String, u16>,
}

fn convert_acadrust_shx_strokes(ns: acadrust::shx::ShxStrokes, above: f64) -> ShxGlyphStrokes {
    let mut polylines: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut cur: Vec<(f64, f64)> = Vec::new();
    let flush = |cur: &mut Vec<(f64, f64)>, out: &mut Vec<Vec<(f64, f64)>>| {
        if cur.len() >= 2 {
            out.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    };
    let mut max_x = 0.0f64;
    for st in ns.strokes {
        if !st.pen_down {
            flush(&mut cur, &mut polylines);
            continue;
        }
        let p0 = (st.from[0], st.from[1]);
        let p1 = (st.to[0], st.to[1]);
        if let Some(&last) = cur.last() {
            if (last.0 - p0.0).hypot(last.1 - p0.1) > 1e-6 {
                flush(&mut cur, &mut polylines);
                cur.push(p0);
            }
        } else {
            cur.push(p0);
        }
        if let Some(arc) = st.arc {
            let steps = ((arc.sweep.abs() / ARC_CIRCLE_SPAN).ceil() as usize).clamp(4, 72);
            for k in 1..=steps {
                let ang = arc.start_angle + arc.sweep * (k as f64) / (steps as f64);
                let x = arc.center[0] + arc.radius * ang.cos();
                let y = arc.center[1] + arc.radius * ang.sin();
                if x.is_finite() && y.is_finite() {
                    max_x = max_x.max(x);
                    cur.push((x, y));
                }
            }
        } else {
            max_x = max_x.max(p0.0).max(p1.0);
            cur.push(p1);
        }
    }
    flush(&mut cur, &mut polylines);
    let end_x = if ns.end[0].is_finite() && ns.end[0] > 0.0 {
        ns.end[0]
    } else if max_x > 0.0 {
        max_x + above.max(1.0) * 0.2
    } else {
        above.max(1.0) * 0.6
    };
    ShxGlyphStrokes {
        polylines,
        advance: end_x,
    }
}

impl ShxFont {
    /// Parse an AutoCAD `.shx` binary buffer (Shapes 1.0/1.1 & Unifont 1.0 via `acadrust::shx`).
    pub fn parse(name: impl Into<String>, bytes: &[u8]) -> Result<Self, String> {
        Self::parse_shared(name, Arc::from(bytes))
    }

    /// Zero-copy variant backed by shared bytes (`acadrust::shx::ShxFont::from_shared`).
    pub fn parse_shared(name: impl Into<String>, bytes: Arc<[u8]>) -> Result<Self, String> {
        let name = name.into();
        let (kind, body_offset) = parse_shx_header(&bytes)?;
        if kind == ShxFontKind::Bigfont {
            validate_bigfont_payload_budget(&name, &bytes, body_offset)?;
        }
        let native = acadrust::shx::ShxFont::from_shared(bytes)
            .map_err(|e| format!("acadrust::shx parse failed: {e:?}"))?;
        let mut above = 8.0f64;
        let mut below = 2.0f64;
        let mut info_str = String::new();
        let is_bigfont = kind == ShxFontKind::Bigfont;
        let has_header_shape0 = native.info().is_some() || kind != ShxFontKind::Shapes;
        if let Some(fi) = native.info() {
            info_str = fi.name.clone();
            if fi.above > 0 {
                above = fi.above as f64;
            }
            below = fi.below as f64;
        }
        let mut names = HashMap::new();
        if !is_bigfont {
            for g in native.glyphs() {
                if let Ok(code16) = u16::try_from(g.code) {
                    if !g.name.is_empty() {
                        names.insert(g.name_lossy().to_ascii_uppercase(), code16);
                    }
                }
            }
        }
        Ok(ShxFont {
            name,
            kind,
            above,
            below,
            is_bigfont,
            info: info_str,
            has_header_shape0,
            native,
            names,
        })
    }

    /// Hard per-file byte limit aligned with upstream `acadrust::shx::MAX_FILE_BYTES` (8 MiB).
    const MAX_SHX_FILE_BYTES: u64 = acadrust::shx::MAX_FILE_BYTES as u64;

    /// Load and parse an AutoCAD `.shx` file from disk using bounded I/O (`Read::take`).
    pub fn from_file(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        let file = fs::File::open(path)
            .map_err(|e| format!("Failed to open SHX file '{}': {e}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(Self::MAX_SHX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Failed to read SHX file '{}': {e}", path.display()))?;
        if (bytes.len() as u64) > Self::MAX_SHX_FILE_BYTES {
            return Err(format!(
                "SHX file '{}' exceeds 8 MiB safety limit (>{} bytes)",
                path.display(),
                Self::MAX_SHX_FILE_BYTES
            ));
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        Self::parse_shared(name, Arc::from(bytes))
    }

    /// Number of glyph/shape entries indexed in this font.
    pub fn glyph_count(&self) -> usize {
        self.native.glyphs().len()
    }

    /// O(1) approximate heap bytes retained by this font's zero-copy backing buffer and index.
    fn estimated_bytes(&self) -> usize {
        const NATIVE_RECORD_BYTES: usize = 20;
        let native = self.native.bytes().len()
            + self.native.glyphs().len() * NATIVE_RECORD_BYTES;
        let names = self.names.capacity() * std::mem::size_of::<(String, u16)>()
            + self.names.keys().map(String::capacity).sum::<usize>();
        std::mem::size_of::<Self>() + native + names
    }

    /// Check whether a raw shape/character code is present.
    pub fn has_code(&self, code: u16) -> bool {
        self.native.glyph(code as u32).is_some()
    }

    /// Analyze glyphs `130..=134` directly from this `.shx` font's vector geometry to determine
    /// whether it defines Chinese structural rebar grade symbols (`Φ` circle + vertical/slanted
    /// stem / horizontal grade bars) at those private code points.
    ///
    /// First-principles protocol rule (v5 §4): when an `.shx` file is present, its own glyph
    /// geometry is authoritative — NEVER overridden by filename heuristics.
    pub fn is_rebar_font_by_glyph_geometry(&self) -> bool {
        let mut defined = 0usize;
        let mut rebar_like = 0usize;
        for code in 130u16..=134 {
            let Some(strokes) = self.decode_glyph(code, 10.0, 1.0) else {
                continue;
            };
            defined += 1;
            if glyph_strokes_match_rebar_symbol(&strokes.polylines) {
                rebar_like += 1;
            }
        }
        defined >= 1 && rebar_like >= 1 && rebar_like * 2 >= defined
    }

    /// Lookup a shape number by its compiled ASCII shape name (for Shapes files).
    pub fn code_by_name(&self, shape_name: &str) -> Option<u16> {
        self.names.get(&shape_name.to_ascii_uppercase()).copied()
    }

    /// Map a Unicode scalar `char` to the native 16-bit glyph code in this font using the
    /// specified document code-page encoding (falling back across CJK BigFont code pages).
    pub fn encode_char_with_encoding(
        &self,
        ch: char,
        primary_enc: &'static encoding_rs::Encoding,
    ) -> Option<u16> {
        if self.is_bigfont {
            if ch.is_ascii() {
                let code = ch as u16;
                return self.has_code(code).then_some(code);
            }
            let mut utf8 = [0u8; 4];
            let s = ch.encode_utf8(&mut utf8);
            for enc in [
                primary_enc,
                encoding_rs::GB18030,
                encoding_rs::SHIFT_JIS,
                encoding_rs::BIG5,
                encoding_rs::EUC_KR,
            ] {
                let (encoded, _, had_unmappable) = enc.encode(s);
                if had_unmappable {
                    continue;
                }
                let code = match encoded.as_ref() {
                    [b0] => *b0 as u16,
                    [b0, b1] => ((*b0 as u16) << 8) | (*b1 as u16),
                    _ => continue,
                };
                if self.has_code(code) {
                    return Some(code);
                }
            }
            return None;
        }

        let cp = ch as u32;
        if cp <= u16::MAX as u32 {
            let code = cp as u16;
            if self.has_code(code) {
                return Some(code);
            }
        }
        None
    }

    /// Map a Unicode scalar `char` to the native 16-bit glyph code in this font, looking big-font
    /// codes up in GB18030 first. Drawing code reads codes through
    /// [`ShxFontRegistry::encode_char`], which honors the drawing's `$DWGCODEPAGE` instead.
    pub fn encode_char(&self, ch: char) -> Option<u16> {
        self.encode_char_with_encoding(ch, default_bigfont_encoding())
    }

    /// Decode a glyph by raw code into polylines scaled to `height` and `width_factor`.
    ///
    /// Coordinates use CAD +Y-up baseline space (`y = 0` baseline, `y = height` cap height).
    pub fn decode_glyph(
        &self,
        code: u16,
        height: f64,
        width_factor: f64,
    ) -> Option<ShxGlyphStrokes> {
        if code == 0 || !height.is_finite() || height <= 0.0 {
            return None;
        }
        let wf = shx_width_factor(width_factor);
        let ns = self.native.strokes(code as u32, false).ok()?;
        if ns.stopped.is_some() && ns.strokes.is_empty() {
            return None;
        }
        let raw_strokes = convert_acadrust_shx_strokes(ns, self.above);

        let is_plain_shape = self.kind == ShxFontKind::Shapes && !self.has_header_shape0;
        let scale_y = if is_plain_shape {
            height
        } else {
            height / self.above.max(1.0)
        };
        let scale_x = scale_y * wf;

        let polylines = raw_strokes
            .polylines
            .into_iter()
            .filter(|pl| pl.len() >= 2)
            .map(|pl| {
                pl.into_iter()
                    .map(|(x, y)| (x * scale_x, y * scale_y))
                    .collect()
            })
            .collect();

        Some(ShxGlyphStrokes {
            polylines,
            advance: raw_strokes.advance * scale_x,
        })
    }

}

/// Cap total referenced BigFont glyph payload bytes (32 MiB) before delegating to
/// `acadrust::shx` so overlapping-offset bombs cannot amplify a tiny file into GiBs.
fn validate_bigfont_payload_budget(
    name: &str,
    full_bytes: &[u8],
    body_offset: usize,
) -> Result<(), String> {
    const MAX_BIGFONT_TOTAL_GLYPH_BYTES: usize = 32 * 1024 * 1024;
    let body = full_bytes
        .get(body_offset..)
        .ok_or_else(|| "BigFont SHX body too short".to_string())?;
    if body.len() < 6 {
        return Err("BigFont SHX body too short".to_string());
    }
    let count = u16::from_le_bytes([body[2], body[3]]) as usize;
    let change_number = u16::from_le_bytes([body[4], body[5]]) as usize;
    let mut off = 6usize.saturating_add(change_number.saturating_mul(4));
    if off > body.len() {
        return Err("BigFont change table truncated".to_string());
    }
    let mut total_glyph_bytes = 0usize;
    for _ in 0..count {
        let Some(rec) = body.get(off..off + 8) else {
            break;
        };
        off += 8;
        let code = u16::from_le_bytes([rec[0], rec[1]]);
        let len = u16::from_le_bytes([rec[2], rec[3]]) as usize;
        let abs_offset = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]) as usize;
        if code == 0 || len == 0 {
            continue;
        }
        let effective_len = full_bytes.len().saturating_sub(abs_offset).min(len);
        if effective_len == 0 {
            continue;
        }
        total_glyph_bytes = total_glyph_bytes.saturating_add(effective_len);
        if total_glyph_bytes > MAX_BIGFONT_TOTAL_GLYPH_BYTES {
            return Err(format!(
                "BigFont '{name}' glyph payload exceeds 32 MiB safety budget (overlapping-offset bomb guard)"
            ));
        }
    }
    Ok(())
}

fn parse_shx_header(bytes: &[u8]) -> Result<(ShxFontKind, usize), String> {
    let limit = bytes.len().min(256);
    let mut term_pos = None;
    for idx in 0..limit {
        if bytes[idx] == 0x1A {
            term_pos = Some(idx);
            break;
        }
    }
    let end = term_pos.ok_or_else(|| "Missing 0x1A header terminator in SHX file".to_string())?;
    let header_str = String::from_utf8_lossy(&bytes[..end]);
    let lower = header_str.trim().to_ascii_lowercase();
    let kind = if lower.contains("unifont") {
        ShxFontKind::Unifont
    } else if lower.contains("bigfont") {
        ShxFontKind::Bigfont
    } else if lower.contains("shapes") {
        ShxFontKind::Shapes
    } else {
        return Err(format!("Unsupported SHX header: '{}'", header_str.trim()));
    };
    Ok((kind, end + 1))
}

// SHX Font Registry & Text Layout
// ---------------------------------------------------------------------------

/// Lazily materialized `.shx` entry keyed by lowercase font basename.
///
/// Indexing stores only candidate file paths; disk reads and binary parsing occur at most once
/// per entry on the first [`Self::get`] call, caching both parsed fonts and negative misses.
#[derive(Debug, Default)]
struct LazyShxSlot {
    paths: Vec<PathBuf>,
    loaded: OnceLock<Option<ShxFont>>,
}

impl LazyShxSlot {
    fn from_path(path: PathBuf) -> Self {
        Self {
            paths: vec![path],
            loaded: OnceLock::new(),
        }
    }

    fn from_loaded(font: ShxFont) -> Self {
        Self {
            paths: Vec::new(),
            loaded: OnceLock::from(Some(font)),
        }
    }

    fn push_fallback_path(&mut self, path: PathBuf) {
        if !self.paths.contains(&path) {
            self.paths.push(path);
        }
    }

    fn get(&self, loaded_bytes: &AtomicUsize) -> Option<&ShxFont> {
        let mut added_bytes = 0usize;
        let opt = self.loaded.get_or_init(|| {
            for path in &self.paths {
                if let Ok(font) = ShxFont::from_file(path) {
                    added_bytes = font.estimated_bytes();
                    return Some(font);
                }
            }
            None
        });
        if added_bytes > 0 {
            loaded_bytes.fetch_add(added_bytes, Ordering::Relaxed);
        }
        opt.as_ref()
    }
}

/// Registry and cache of `.shx` vector fonts keyed by lowercase basename.
#[derive(Debug, Default)]
pub struct ShxFontRegistry {
    slots: HashMap<String, LazyShxSlot>,
    search_dirs: Vec<PathBuf>,
    /// Optional shared base registry (configured + standard dirs) so per-drawing overlays
    /// index only local drawing folders instead of duplicating global `.shx` tables.
    parent: Option<Arc<ShxFontRegistry>>,
    loaded_bytes: AtomicUsize,
    /// Encoding big-font codes are looked up in first, set by [`Self::for_code_page`]; `None`
    /// takes the parent's (GB18030 at the root).
    bigfont_encoding: Option<&'static encoding_rs::Encoding>,
}

impl ShxFontRegistry {
    /// Create a registry populated from the configured SHX directories and standard OS AutoCAD
    /// SHX directories.
    pub fn new() -> Self {
        Self::with_dirs(Vec::<PathBuf>::new())
    }

    /// Create a registry checking `extra_dirs` first (e.g. CLI `--shx-dir`), then the configured
    /// SHX directories ([`register_shx_dir_source`]) and standard OS AutoCAD SHX directories.
    pub fn with_dirs<I, P>(extra_dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut reg = Self::default();
        for d in extra_dirs {
            reg.add_dir(d);
        }
        if let Some((_, dirs)) = configured_shx_dir() {
            for dir in split_shx_dirs(&dirs) {
                reg.add_dir(dir);
            }
        }
        for d in standard_shx_dirs() {
            reg.add_dir(d);
        }
        reg
    }

    /// Create a lightweight overlay registry indexing only `overlay_dirs` and delegating misses
    /// to `parent`.
    fn with_dirs_under<I, P>(parent: Arc<ShxFontRegistry>, overlay_dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut reg = Self {
            parent: Some(parent),
            ..Self::default()
        };
        for d in overlay_dirs {
            reg.add_dir(d);
        }
        reg
    }

    /// Register and lazily index all `.shx` files inside `dir` (no disk reads until queried).
    pub fn add_dir(&mut self, dir: impl AsRef<Path>) {
        let p = dir.as_ref().to_path_buf();
        if !p.is_dir() || self.search_dirs.contains(&p) {
            return;
        }
        self.search_dirs.push(p.clone());
        let Ok(entries) = fs::read_dir(&p) else {
            return;
        };
        let mut candidates: Vec<PathBuf> = entries
            .take(MAX_SHX_DIR_ENTRIES)
            .flatten()
            .filter_map(|e| {
                let fp = e.path();
                let is_shx = fp
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("shx"));
                if !is_shx {
                    return None;
                }
                let is_file = e.file_type().map_or_else(
                    |_| fp.is_file(),
                    |ft| ft.is_file() || (ft.is_symlink() && fp.is_file()),
                );
                is_file.then_some(fp)
            })
            .collect();
        candidates.sort();
        for fp in candidates {
            let Some(stem) = fp.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let key = stem.to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if let Some(slot) = self.slots.get_mut(&key) {
                if slot.loaded.get().is_none() {
                    slot.push_fallback_path(fp);
                }
            } else {
                self.slots.insert(key, LazyShxSlot::from_path(fp));
            }
        }
    }

    fn estimated_bytes(&self) -> usize {
        let slot_overhead = self.slots.len() * std::mem::size_of::<(String, LazyShxSlot)>();
        self.loaded_bytes.load(Ordering::Relaxed) + slot_overhead
    }

    /// Number of unique `.shx` stems indexed directly in this registry layer (before querying).
    pub fn indexed_font_count(&self) -> usize {
        self.slots.len()
    }

    /// Number of `.shx` fonts currently materialized into memory in this registry layer.
    pub fn loaded_font_count(&self) -> usize {
        self.slots
            .values()
            .filter(|slot| matches!(slot.loaded.get(), Some(Some(_))))
            .count()
    }

    /// Insert a pre-parsed `ShxFont` directly (keyed by lowercase basename without `.shx`).
    pub fn register_font(&mut self, font: ShxFont) {
        let key = normalize_shx_key(&font.name);
        if key.is_empty() {
            return;
        }
        let added = font.estimated_bytes();
        let prev = self
            .slots
            .get(&key)
            .and_then(|s| s.loaded.get().and_then(Option::as_ref))
            .map_or(0, ShxFont::estimated_bytes);
        let cur = self.loaded_bytes.load(Ordering::Relaxed);
        self.loaded_bytes
            .store(cur.saturating_sub(prev).saturating_add(added), Ordering::Relaxed);
        self.slots.insert(key, LazyShxSlot::from_loaded(font));
    }

    /// Look up a cached `ShxFont` by filename or basename (case-insensitive, strips Windows/POSIX dirs and `.shx`).
    pub fn get(&self, font_name: &str) -> Option<&ShxFont> {
        let key = normalize_shx_key(font_name);
        if key.is_empty() {
            return None;
        }
        self.get_by_normalized_key(&key)
    }

    fn get_by_normalized_key(&self, key: &str) -> Option<&ShxFont> {
        if let Some(slot) = self.slots.get(key) {
            if let Some(font) = slot.get(&self.loaded_bytes) {
                return Some(font);
            }
        }
        self.parent
            .as_deref()
            .and_then(|parent| parent.get_by_normalized_key(key))
    }

    /// Encoding big-font glyph codes are looked up in first: the one the nearest layer took from
    /// [`Self::for_code_page`], else GB18030.
    pub fn bigfont_encoding(&self) -> &'static encoding_rs::Encoding {
        match (self.bigfont_encoding, self.parent.as_deref()) {
            (Some(enc), _) => enc,
            (None, Some(parent)) => parent.bigfont_encoding(),
            (None, None) => default_bigfont_encoding(),
        }
    }

    /// `registry` reading big-font glyph codes in the encoding of the drawing's `code_page`
    /// (`$DWGCODEPAGE`) first, so a Big5, Shift-JIS or EUC-KR big font is not read at the
    /// GB18030 code of the character, which there numbers another glyph (#1758).
    ///
    /// Returns `registry` itself when it already reads that encoding, otherwise a layer
    /// without fonts of its own over the same fonts: nothing is indexed or parsed again.
    /// Single-byte and unknown code pages read GB18030 first, as before.
    pub fn for_code_page(registry: &Arc<Self>, code_page: &str) -> Arc<Self> {
        let wanted = bigfont_encoding_for_code_page(code_page).unwrap_or_else(default_bigfont_encoding);
        if std::ptr::eq(registry.bigfont_encoding(), wanted) {
            return Arc::clone(registry);
        }
        // Re-layer an encoding-only layer over its parent instead of stacking layers.
        let base = match registry.parent.as_ref() {
            Some(parent) if registry.is_encoding_layer() => Arc::clone(parent),
            _ => Arc::clone(registry),
        };
        if std::ptr::eq(base.bigfont_encoding(), wanted) {
            return base;
        }
        Arc::new(Self {
            parent: Some(base),
            bigfont_encoding: Some(wanted),
            ..Self::default()
        })
    }

    fn is_encoding_layer(&self) -> bool {
        self.bigfont_encoding.is_some() && self.slots.is_empty() && self.search_dirs.is_empty()
    }

    /// Native glyph code of `ch` in `font`, reading big-font codes in
    /// [`Self::bigfont_encoding`] first.
    pub fn encode_char(&self, font: &ShxFont, ch: char) -> Option<u16> {
        font.encode_char_with_encoding(ch, self.bigfont_encoding())
    }

    /// The loaded fonts of a `(primary, big font)` pair, `None` when neither is loaded here.
    /// An empty name is no font.
    pub fn text_fonts(&self, fonts: (&str, &str)) -> Option<ShxTextFonts<'_>> {
        let load = |name: &str| (!name.is_empty()).then(|| self.get(name)).flatten();
        let text_fonts = ShxTextFonts {
            primary: load(fonts.0),
            bigfont: load(fonts.1),
            bigfont_encoding: self.bigfont_encoding(),
        };
        (text_fonts.primary.is_some() || text_fonts.bigfont.is_some()).then_some(text_fonts)
    }

    /// Resolve `(primary_font, big_font)` from an `acadrust::TextStyle`.
    pub fn resolve_text_style<'a>(
        &'a self,
        style: &TextStyle,
    ) -> (Option<&'a ShxFont>, Option<&'a ShxFont>) {
        let primary = self.get(&style.font_file);
        let big = self.get(&style.big_font_file);
        (primary, big)
    }

    /// Return a cached snapshot of the process SHX font registry, unified with
    /// `SHX_REGISTRY_CACHE` so SHX font files are parsed and cached at most once.
    pub fn global_snapshot() -> Arc<Self> {
        cached_shx_registry(None)
    }

    /// Build or reuse a cached registry that automatically discovers `.shx` files bundled in
    /// `doc_dir` (plus case-insensitive `fonts/` and `shx/` subdirectories) without needing
    /// a configured SHX directory (`V6-20`).
    pub fn for_doc_dir(doc_dir: Option<&Path>) -> Arc<Self> {
        cached_shx_registry_for_doc_dir(None, doc_dir)
    }

    /// Directories beside a drawing that hold `.shx` files: `doc_dir` itself plus its
    /// case-insensitive `fonts/` and `shx/` subdirectories (only those containing `.shx`).
    /// Empty when the drawing directory has no bundled SHX fonts.
    pub fn doc_dir_shx_dirs(doc_dir: Option<&Path>) -> Vec<PathBuf> {
        let normalized = match doc_dir {
            Some(d) if d.as_os_str().is_empty() => Some(Path::new(".")),
            other => other,
        };
        let Some(dir) = normalized.filter(|d| d.is_dir()) else {
            return Vec::new();
        };
        let mut local_dirs: Vec<PathBuf> = Vec::new();
        let dir_has_shx = |d: &Path| -> bool {
            fs::read_dir(d)
                .ok()
                .into_iter()
                .flatten()
                .take(MAX_SHX_DIR_ENTRIES)
                .flatten()
                .any(|e| {
                    let p = e.path();
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("shx"))
                })
        };
        if dir_has_shx(dir) {
            local_dirs.push(dir.to_path_buf());
        }
        if let Ok(entries) = fs::read_dir(dir) {
            let mut subdirs: Vec<PathBuf> = entries
                .take(MAX_SHX_DIR_ENTRIES)
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| {
                                n.eq_ignore_ascii_case("fonts") || n.eq_ignore_ascii_case("shx")
                            })
                })
                .collect();
            subdirs.sort();
            for sd in subdirs {
                if dir_has_shx(&sd) {
                    local_dirs.push(sd);
                }
            }
        }
        local_dirs
    }

    /// Layout `text` into world-unit baseline polylines `(strokes, total_width)` using `.shx` fonts.
    ///
    /// Preserves partial SHX strokes whenever at least one glyph is found in the loaded SHX
    /// font(s), advancing past missing characters instead of discarding the entire string.
    /// Returns `None` when neither SHX font is installed OR when zero non-whitespace characters
    /// could be resolved from the SHX font(s).
    pub fn layout_shx_text(
        &self,
        text: &str,
        primary_shx: &str,
        bigfont_shx: &str,
        height: f64,
        width_factor: f64,
    ) -> Option<(Vec<Vec<(f64, f64)>>, f64)> {
        let layout =
            self.layout_shx_text_ex(text, primary_shx, bigfont_shx, height, width_factor)?;
        if layout.polylines.is_empty() && layout.missing_glyphs > 0 {
            return None;
        }
        Some((layout.polylines, layout.total_width))
    }

    /// Extended SHX layout returning strokes, total width, and missing-glyph diagnostics.
    ///
    /// Returns `None` only when inputs are invalid or neither `primary_shx` nor `bigfont_shx`
    /// is loaded in the registry.
    pub fn layout_shx_text_ex(
        &self,
        text: &str,
        primary_shx: &str,
        bigfont_shx: &str,
        height: f64,
        width_factor: f64,
    ) -> Option<ShxTextLayout> {
        if text.is_empty() || !height.is_finite() || height <= 0.0 {
            return None;
        }
        let wf = shx_width_factor(width_factor);
        let text_fonts = self.text_fonts((primary_shx, bigfont_shx))?;

        let mut out_polylines = Vec::new();
        let mut cursor_x = 0.0f64;
        let mut missing_glyphs = 0usize;
        let mut missing_chars = Vec::new();
        let mut seen_missing: HashSet<char> = HashSet::new();

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == ' ' || ch == '\t' {
                let mul = if ch == '\t' { 4.0 } else { 1.0 };
                cursor_x += text_fonts.space_advance(height, wf) * mul;
                continue;
            }

            let Some(glyph) = text_fonts.glyph(ch, height, wf) else {
                missing_glyphs += 1;
                if seen_missing.insert(ch) {
                    missing_chars.push(ch);
                }
                let fallback_adv = if ch.is_ascii() {
                    0.6 * height * wf
                } else {
                    height * wf
                };
                cursor_x += fallback_adv;
                continue;
            };

            for pl in glyph.polylines {
                if pl.len() >= 2 {
                    out_polylines.push(
                        pl.into_iter()
                            .map(|(x, y)| (cursor_x + x, y))
                            .collect(),
                    );
                }
            }
            cursor_x += glyph.advance;
        }

        Some(ShxTextLayout {
            polylines: out_polylines,
            total_width: cursor_x,
            missing_glyphs,
            missing_chars,
        })
    }

    /// Hybrid SHX layout emitting native strokes for covered glyphs and positioned TTF fallback
    /// spans for missing characters. Returns `None` when zero SHX glyphs match at all.
    pub fn layout_shx_hybrid<F>(
        &self,
        text: &str,
        fonts: (&str, &str),
        height_wf: (f64, f64),
        mut fallback_adv: F,
    ) -> Option<ShxHybridLayout>
    where
        F: FnMut(char, f64, f64) -> f64,
    {
        let (height, width_factor) = height_wf;
        if text.is_empty() || !height.is_finite() || height <= 0.0 {
            return None;
        }
        let wf = shx_width_factor(width_factor);
        let text_fonts = self.text_fonts(fonts)?;
        let space_adv = text_fonts.space_advance(height, wf);

        let mut polylines = Vec::new();
        let mut shx_spans = Vec::new();
        let mut fallback_spans = Vec::new();
        let mut cur_shx: Option<(f64, f64, String)> = None;
        let mut cur_span: Option<(f64, String)> = None;
        let flush_shx = |cur: &mut Option<(f64, f64, String)>, out: &mut Vec<ShxTextSpan>| {
            if let Some((x_offset, end_x, text)) = cur.take() {
                if !text.trim().is_empty() && end_x > x_offset {
                    out.push(ShxTextSpan {
                        x_offset,
                        width: end_x - x_offset,
                        text,
                    });
                }
            }
        };
        let flush_span = |cur: &mut Option<(f64, String)>, out: &mut Vec<ShxFallbackSpan>| {
            if let Some((x_offset, text)) = cur.take() {
                if !text.is_empty() {
                    out.push(ShxFallbackSpan { x_offset, text });
                }
            }
        };
        let mut cursor_x = 0.0_f64;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == ' ' || ch == '\t' {
                let adv = space_adv * if ch == '\t' { 4.0 } else { 1.0 };
                if let Some((_, ref mut end_x, ref mut s)) = cur_shx {
                    if ch == '\t' {
                        s.push_str("    ");
                    } else {
                        s.push(' ');
                    }
                    *end_x = cursor_x + adv;
                } else {
                    flush_span(&mut cur_span, &mut fallback_spans);
                }
                cursor_x += adv;
                continue;
            }
            if let Some(glyph) = text_fonts.glyph(ch, height, wf) {
                flush_span(&mut cur_span, &mut fallback_spans);
                for pl in glyph.polylines {
                    if pl.len() >= 2 {
                        polylines.push(pl.into_iter().map(|(x, y)| (cursor_x + x, y)).collect());
                    }
                }
                let entry = cur_shx.get_or_insert_with(|| (cursor_x, cursor_x, String::new()));
                entry.2.push(ch);
                cursor_x += glyph.advance;
                entry.1 = cursor_x;
            } else {
                flush_shx(&mut cur_shx, &mut shx_spans);
                cur_span
                    .get_or_insert_with(|| (cursor_x, String::new()))
                    .1
                    .push(ch);
                let adv = fallback_adv(ch, height, wf);
                cursor_x += if adv.is_finite() && adv > 0.0 {
                    adv
                } else if ch.is_ascii() {
                    0.6 * height * wf
                } else {
                    height * wf
                };
            }
        }
        flush_shx(&mut cur_shx, &mut shx_spans);
        flush_span(&mut cur_span, &mut fallback_spans);
        if polylines.is_empty() {
            return None;
        }
        Some(ShxHybridLayout {
            polylines,
            shx_spans,
            fallback_spans,
            total_width: cursor_x,
        })
    }

    /// Decode a glyph from a loaded `.shx` font if available, falling back to the built-in
    /// single-stroke engineering font when `font_name` is a known single-stroke SHX font.
    pub fn decode_glyph_with_builtin(
        &self,
        font_name: &str,
        ch: char,
        height: f64,
        width_factor: f64,
    ) -> Option<ShxGlyphStrokes> {
        if let Some(font) = self.get(font_name) {
            if let Some(code) = self.encode_char(font, ch) {
                if let Some(strokes) = font.decode_glyph(code, height, width_factor) {
                    return Some(strokes);
                }
            }
        }
        if crate::builtin_shx::is_builtin_single_stroke_font(font_name) {
            return crate::builtin_shx::decode_builtin_char(ch, height, width_factor);
        }
        None
    }
}

/// Entry-count and estimated-byte limits of a process-level LRU cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl CacheLimits {
    /// Remove the oldest (front) entries until `cache` fits both limits.
    ///
    /// The newest entry always stays, even when it exceeds the limits on its own. Evicted
    /// entries are returned so the caller can drop them after releasing the cache lock.
    #[must_use = "drop evicted entries after releasing the cache lock"]
    pub fn evict_oldest<T>(&self, cache: &mut Vec<T>, bytes_of: impl Fn(&T) -> usize) -> Vec<T> {
        let mut bytes = cache.iter().fold(0usize, |sum, entry| sum.saturating_add(bytes_of(entry)));
        let mut excess = 0;
        while cache.len() - excess > 1
            && (cache.len() - excess > self.max_entries || bytes > self.max_bytes)
        {
            bytes = bytes.saturating_sub(bytes_of(&cache[excess]));
            excess += 1;
        }
        cache.drain(..excess).collect()
    }
}

/// Used until the host registers its own limits. The byte limit leaves room for two large
/// registries (with and without `--shx-dir`), which one request can look up alternately.
const DEFAULT_SHX_CACHE_LIMITS: CacheLimits =
    CacheLimits { max_entries: 8, max_bytes: 128 * 1024 * 1024 };

static SHX_CACHE_LIMITS: OnceLock<CacheLimits> = OnceLock::new();

/// Set the process-wide SHX registry cache limits; only the first call takes effect.
/// This crate sits below `cad-runtime`, so the host passes in its `RuntimeConfig` values.
pub fn register_shx_cache_limits(limits: CacheLimits) {
    let _ = SHX_CACHE_LIMITS.set(limits);
}

struct CachedRegistry {
    key: String,
    bytes: usize,
    registry: Arc<ShxFontRegistry>,
}

static SHX_REGISTRY_CACHE: OnceLock<Mutex<Vec<CachedRegistry>>> = OnceLock::new();

fn lock_shx_cache(
    m: &Mutex<Vec<CachedRegistry>>,
) -> std::sync::MutexGuard<'_, Vec<CachedRegistry>> {
    m.lock().unwrap_or_else(|e| {
        let mut g = e.into_inner();
        g.clear();
        g
    })
}

fn configured_shx_dir_key() -> String {
    configured_shx_dir().map_or_else(String::new, |(_, dirs)| dirs.to_string_lossy().into_owned())
}

fn touch_parent_in_cache(cache: &mut Vec<CachedRegistry>, reg: &ShxFontRegistry) {
    let Some(parent) = reg.parent.as_ref() else {
        return;
    };
    if let Some(pos) = cache.iter().position(|e| Arc::ptr_eq(&e.registry, parent)) {
        let entry = cache.remove(pos);
        cache.push(entry);
    }
}

fn cached_shx_registry_hit(cache_key: &str) -> Option<Arc<ShxFontRegistry>> {
    let map = SHX_REGISTRY_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = lock_shx_cache(map);
    let pos = guard.iter().position(|e| e.key == cache_key)?;
    let entry = guard.remove(pos);
    let out = Arc::clone(&entry.registry);
    touch_parent_in_cache(&mut guard, &out);
    guard.push(entry);
    Some(out)
}

fn cached_shx_registry_store(cache_key: String, reg: Arc<ShxFontRegistry>) -> Arc<ShxFontRegistry> {
    let map = SHX_REGISTRY_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let entry = CachedRegistry {
        key: cache_key,
        bytes: reg.estimated_bytes(),
        registry: Arc::clone(&reg),
    };
    let limits = SHX_CACHE_LIMITS.get().unwrap_or(&DEFAULT_SHX_CACHE_LIMITS);
    let evicted = {
        let mut guard = lock_shx_cache(map);
        touch_parent_in_cache(&mut guard, &entry.registry);
        insert_registry(&mut guard, entry, limits)
    };
    drop(evicted);
    reg
}

/// Return a process-cached [`ShxFontRegistry`] keyed by `(configured SHX dirs, extra_dir)`.
pub fn cached_shx_registry(extra_dir: Option<&Path>) -> Arc<ShxFontRegistry> {
    let extra_dir = extra_dir.map(|p| p.components().as_path());
    let env_key = configured_shx_dir_key();
    let extra_key = extra_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cache_key = format!("{env_key}|{extra_key}");
    if let Some(hit) = cached_shx_registry_hit(&cache_key) {
        return hit;
    }
    let reg = Arc::new(match extra_dir {
        Some(dir) => {
            let parent = cached_shx_registry(None);
            ShxFontRegistry::with_dirs_under(parent, [dir])
        }
        None => ShxFontRegistry::new(),
    });
    cached_shx_registry_store(cache_key, reg)
}

/// Insert `entry` as the newest one, returning the entries it replaced or pushed out.
fn insert_registry(
    cache: &mut Vec<CachedRegistry>,
    entry: CachedRegistry,
    limits: &CacheLimits,
) -> Vec<CachedRegistry> {
    let replaced = cache.iter().position(|e| e.key == entry.key).map(|pos| cache.remove(pos));
    cache.push(entry);
    let mut evicted = limits.evict_oldest(cache, |e| e.registry.estimated_bytes().max(e.bytes));
    evicted.extend(replaced);
    evicted
}

/// Parent directory of a drawing path, mapping a bare filename (`"d.dxf"`) to `"."`.
fn drawing_parent_dir(drawing_path: &Path) -> Option<&Path> {
    match drawing_path.parent() {
        Some(p) if p.as_os_str().is_empty() => Some(Path::new(".")),
        other => other,
    }
}

/// Return a process-cached [`ShxFontRegistry`] for rendering `drawing_path`.
///
/// Search order: explicit `extra_dir` (`--shx-dir`), then `.shx` files bundled beside the
/// drawing (its directory plus case-insensitive `fonts/` and `shx/` subdirectories, the same
/// discovery `inspect`/`query` use via [`ShxFontRegistry::for_doc_dir`]), then
/// the configured SHX directories, then the standard directories. When the drawing has no
/// bundled SHX fonts this is exactly [`cached_shx_registry`]. The cache key includes the bundled
/// directories, so registries of different drawing directories are never mixed, and the
/// shared cache keeps its [`CacheLimits`] entry-count and estimated-byte bounds.
const MAX_SHX_DIR_ENTRIES: usize = 4096;
const MAX_DOC_DIR_DISCOVERY_CACHE: usize = 64;

type DirStamp = Vec<(PathBuf, Option<std::time::SystemTime>)>;

struct DocDirDiscoveryEntry {
    canon_dir: PathBuf,
    stamp: DirStamp,
    local_dirs: Vec<PathBuf>,
}

static DOC_DIR_DISCOVERY_CACHE: OnceLock<Mutex<Vec<DocDirDiscoveryEntry>>> = OnceLock::new();

fn dir_mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn stamp_matches(stamp: &[(PathBuf, Option<std::time::SystemTime>)]) -> bool {
    stamp.iter().all(|(p, prev)| dir_mtime(p) == *prev)
}

fn cached_doc_dir_shx_dirs(doc_dir: Option<&Path>) -> Vec<PathBuf> {
    let normalized = match doc_dir {
        Some(d) if d.as_os_str().is_empty() => Some(Path::new(".")),
        other => other,
    };
    let Some(dir) = normalized.filter(|d| d.is_dir()) else {
        return Vec::new();
    };
    let canon_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let cache = DOC_DIR_DISCOVERY_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.iter().position(|e| e.canon_dir == canon_dir) {
            if stamp_matches(&guard[pos].stamp) {
                let entry = guard.remove(pos);
                let out = entry.local_dirs.clone();
                guard.push(entry);
                return out;
            }
            guard.remove(pos);
        }
    }
    let local_dirs = ShxFontRegistry::doc_dir_shx_dirs(Some(&canon_dir));
    let mut stamp: DirStamp = Vec::with_capacity(local_dirs.len() + 1);
    stamp.push((canon_dir.clone(), dir_mtime(&canon_dir)));
    for ld in &local_dirs {
        if ld != &canon_dir {
            stamp.push((ld.clone(), dir_mtime(ld)));
        }
    }
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|e| e.canon_dir != canon_dir);
    guard.push(DocDirDiscoveryEntry {
        canon_dir,
        stamp,
        local_dirs: local_dirs.clone(),
    });
    if guard.len() > MAX_DOC_DIR_DISCOVERY_CACHE {
        let excess = guard.len() - MAX_DOC_DIR_DISCOVERY_CACHE;
        guard.drain(0..excess);
    }
    local_dirs
}

pub fn cached_shx_registry_for_drawing(
    extra_dir: Option<&Path>,
    drawing_path: Option<&Path>,
) -> Arc<ShxFontRegistry> {
    cached_shx_registry_for_doc_dir(extra_dir, drawing_path.and_then(drawing_parent_dir))
}

fn cached_shx_registry_for_doc_dir(
    extra_dir: Option<&Path>,
    doc_dir: Option<&Path>,
) -> Arc<ShxFontRegistry> {
    let extra_dir = extra_dir.map(|p| p.components().as_path());
    let local_dirs = cached_doc_dir_shx_dirs(doc_dir);
    if local_dirs.is_empty() {
        return cached_shx_registry(extra_dir);
    }
    let env_key = configured_shx_dir_key();
    let extra_key = extra_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let local_key = local_dirs
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\u{1}");
    let cache_key = format!("{env_key}|{extra_key}|doc:{local_key}");
    if let Some(hit) = cached_shx_registry_hit(&cache_key) {
        return hit;
    }
    let parent = cached_shx_registry(None);
    let mut overlay_dirs: Vec<&Path> = Vec::with_capacity(local_dirs.len() + 1);
    if let Some(dir) = extra_dir {
        overlay_dirs.push(dir);
    }
    overlay_dirs.extend(local_dirs.iter().map(PathBuf::as_path));
    let reg = Arc::new(ShxFontRegistry::with_dirs_under(parent, overlay_dirs));
    cached_shx_registry_store(cache_key, reg)
}

/// Drop all cached [`ShxFontRegistry`] snapshots (used by memory-pressure trimmers).
pub fn clear_shx_registry_cache() {
    let mut dropped_shx = Vec::new();
    if let Some(m) = SHX_REGISTRY_CACHE.get() {
        let mut g = lock_shx_cache(m);
        dropped_shx = std::mem::take(&mut *g);
    }
    if let Some(m) = DOC_DIR_DISCOVERY_CACHE.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    drop(dropped_shx);
}

fn is_known_shx_stem(stem: &str) -> bool {
    matches!(
        stem,
        "txt"
            | "romans"
            | "romand"
            | "romanc"
            | "romant"
            | "simplex"
            | "duplex"
            | "complex"
            | "triplex"
            | "italic"
            | "italicc"
            | "italict"
            | "monotxt"
            | "isocp"
            | "isocp2"
            | "isocp3"
            | "isoct"
            | "isoct2"
            | "isoct3"
            | "gothice"
            | "gothicg"
            | "gothici"
            | "greeks"
            | "greekc"
            | "scripts"
            | "scriptc"
            | "syastro"
            | "symap"
            | "symath"
            | "symeteo"
            | "symusic"
            | "gbenor"
            | "gbeitc"
            | "gbcbig"
            | "tssdeng"
            | "tssdchn"
            | "hztxt"
            | "hzdx"
            | "china"
            | "ltypeshp"
            | "amgdt"
    )
}

fn shx_ref_exists_on_disk(raw: &str, reg: &ShxFontRegistry) -> bool {
    if reg.get(raw).is_some() {
        return true;
    }
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        return false;
    }
    let p = Path::new(&normalized);
    p.is_file()
}

/// Report referenced `.shx` / BigFont files in `doc.text_styles` that cannot be found on disk
/// using an explicit `ShxFontRegistry` (e.g. `decode_ctx.shx_registry`).
pub fn find_missing_shx_fonts_with_registry(
    doc: &CadDocument,
    reg: &ShxFontRegistry,
) -> Vec<String> {
    missing_shx_fonts(doc, reg, false)
}

/// Only omit unused styles from `inspect` and `render` warnings when all font references are direct.
pub fn find_missing_render_shx_fonts_with_registry(
    doc: &CadDocument,
    reg: &ShxFontRegistry,
) -> Vec<String> {
    missing_shx_fonts(doc, reg, true)
}

/// Apply the render policy with explicit directories layered over a drawing's
/// bundled, configured and system fonts. Leave the shared registry unchanged.
pub fn find_missing_render_shx_fonts_with_dirs(
    doc: &CadDocument,
    registry: &Arc<ShxFontRegistry>,
    extra_dirs: &[PathBuf],
) -> Vec<String> {
    if extra_dirs.is_empty() {
        return find_missing_render_shx_fonts_with_registry(doc, registry);
    }
    let overlay = ShxFontRegistry::with_dirs_under(Arc::clone(registry), extra_dirs);
    find_missing_render_shx_fonts_with_registry(doc, &overlay)
}

fn missing_shx_fonts(doc: &CadDocument, reg: &ShxFontRegistry, render_only: bool) -> Vec<String> {
    // Even a LINE can draw SHX shapes or text via a complex LTYPE (DXF 340).
    let mut direct_only = render_only && !doc.line_types.iter().any(|lt| lt.is_complex());
    let mut used_styles: HashSet<String> = HashSet::new();
    let style_names: HashMap<Handle, &String> = doc
        .text_styles
        .iter()
        .filter(|style| !style.handle.is_null())
        .map(|style| (style.handle, &style.name))
        .collect();
    for e in doc.entities() {
        let style = match e {
            EntityType::Text(t) => {
                if direct_only {
                    direct_only = doc
                        .text_styles
                        .get(&t.style)
                        .is_some_and(|style| style.name.eq_ignore_ascii_case(&t.style));
                }
                &t.style
            }
            EntityType::Line(_) | EntityType::Arc(_) | EntityType::Circle(_)
            | EntityType::Point(_) | EntityType::Ellipse(_) | EntityType::Spline(_)
            | EntityType::LwPolyline(_) | EntityType::Polyline(_) | EntityType::Polyline2D(_)
            | EntityType::Polyline3D(_) | EntityType::Solid(_) | EntityType::Face3D(_)
            | EntityType::Hatch(_) => continue,
            // DIMSTYLE overrides, embedded attributes, inline fonts and other indirect
            // references require the original document-wide check.
            other => {
                direct_only = false;
                record_indirect_styles(doc, other, &style_names, &mut used_styles);
                continue;
            }
        };
        used_styles.insert(style.to_ascii_lowercase());
    }

    let mut missing: BTreeMap<String, String> = BTreeMap::new();
    let mut record_missing = |raw: &str| {
        let label = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
        let key = normalize_shx_key(label);
        if key.is_empty() {
            return;
        }
        let candidate = label.to_string();
        missing
            .entry(key)
            .and_modify(|existing| {
                // Prefer explicit `.shx` lowercase form over bare uppercase stem (e.g. `gbcbig.shx` over `GBCBIG`).
                let cand_shx = candidate.to_ascii_lowercase().ends_with(".shx");
                let cur_shx = existing.to_ascii_lowercase().ends_with(".shx");
                let cand_lower = candidate == candidate.to_ascii_lowercase();
                let cur_lower = *existing == existing.to_ascii_lowercase();
                if (cand_shx && !cur_shx)
                    || (cand_shx == cur_shx && cand_lower && !cur_lower)
                    || (cand_shx == cur_shx && cand_lower == cur_lower && candidate < *existing)
                {
                    *existing = candidate.clone();
                }
            })
            .or_insert(candidate);
    };
    for style in doc.text_styles.iter() {
        let style_used = used_styles.contains(&style.name.to_ascii_lowercase());
        if direct_only && !style_used {
            continue;
        }
        let primary = style.font_file.trim();
        if !primary.is_empty() {
            let lower = primary.to_ascii_lowercase();
            let is_ttf = lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf");
            if !is_ttf {
                let stem = normalize_shx_key(primary);
                let explicit_shx = lower.ends_with(".shx");
                // A bare name means an SHX file. An unused style often holds a leftover one.
                let check_primary = explicit_shx
                    || (style_used && !lower.contains('.'))
                    || (stem != "txt" && is_known_shx_stem(&stem));
                if check_primary && !shx_ref_exists_on_disk(primary, reg) {
                    record_missing(primary);
                }
            }
        }

        let big = style.big_font_file.trim();
        if !big.is_empty() {
            let lower = big.to_ascii_lowercase();
            let is_ttf = lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf");
            if !is_ttf && !shx_ref_exists_on_disk(big, reg) {
                record_missing(big);
            }
        }
    }
    let mut out: Vec<String> = missing.into_values().collect();
    out.sort();
    out
}

/// Report referenced `.shx` / BigFont files in `doc.text_styles` that cannot be found on disk.
struct IndirectStyleRecorder<'a> {
    doc: &'a CadDocument,
    style_names: &'a std::collections::HashMap<Handle, &'a String>,
    used_styles: &'a mut std::collections::HashSet<String>,
}

impl IndirectStyleRecorder<'_> {
    fn record_name(&mut self, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            self.used_styles.insert(trimmed.to_ascii_lowercase());
        }
    }

    fn record_handle(&mut self, handle: Option<Handle>) -> bool {
        if let Some(h) = handle.filter(|h| !h.is_null()) {
            if let Some(name) = self.style_names.get(&h) {
                self.record_name(name);
                return true;
            }
        }
        false
    }

    fn record_dim_style(
        &mut self,
        style_name: &str,
        child_suffix: Option<&str>,
        xdata: &ExtendedData,
    ) {
        let base = child_suffix
            .filter(|_| !style_name.is_empty() && !style_name.contains('$'))
            .and_then(|suffix| self.doc.dim_styles.get(&format!("{style_name}{suffix}")))
            .or_else(|| self.doc.dim_styles.get(style_name));
        if let Some(dim_style) = base {
            let effective = dim_style
                .with_overrides(xdata)
                .unwrap_or_else(|| dim_style.clone());
            if let Some(name) = self.style_names.get(&effective.dimtxsty_handle) {
                self.record_name(name);
            } else if !effective.dimtxsty.trim().is_empty() {
                self.record_name(&effective.dimtxsty);
            }
        } else if let Some(overridden) = DimStyle::standard().with_overrides(xdata) {
            self.record_handle(Some(overridden.dimtxsty_handle));
        }
    }

    fn record_cell_style(&mut self, style: &CellStyle) {
        if !self.record_handle(style.text_style_handle) {
            self.record_name(&style.text_style_name);
        }
    }

    fn record_row_cell_style(&mut self, style: &RowCellStyle) {
        if !self.record_handle(style.text_style_handle) {
            self.record_name(&style.text_style_name);
        }
    }

    fn record_table_style(&mut self, table_style: &TableStyle) {
        self.record_row_cell_style(&table_style.data_row_style);
        if !table_style.header_suppressed {
            self.record_row_cell_style(&table_style.header_row_style);
        }
        if !table_style.title_suppressed {
            self.record_row_cell_style(&table_style.title_row_style);
        }
        if let Some(modern) = &table_style.modern_style {
            self.record_handle(Some(modern.cell_style.content_format.text_style));
        }
        for (_, ov) in &table_style.modern_overrides {
            self.record_handle(Some(ov.cell_style.content_format.text_style));
        }
    }

    fn record_table(&mut self, table: &Table) {
        if let Some(handle) = table.table_style_handle.filter(|h| !h.is_null()) {
            if let Some(ObjectType::TableStyle(ts)) = self.doc.objects.get(&handle) {
                self.record_table_style(ts);
            }
        }
        if let Some(ov) = &table.legacy_style_override {
            for handle in &ov.text_style_handles {
                self.record_handle(Some(*handle));
            }
            for name in &ov.text_style_names {
                self.record_name(name);
            }
        }
        if let Some(base_style) = &table.base_style {
            self.record_cell_style(base_style);
        }
        for row in &table.rows {
            if let Some(style) = &row.style {
                self.record_cell_style(style);
            }
            for cell in &row.cells {
                if let Some(style) = &cell.style {
                    self.record_cell_style(style);
                }
                for content in &cell.contents {
                    if !self.record_handle(content.text_style_handle) {
                        self.record_name(&content.text_style_name);
                    }
                }
            }
        }
    }
}

fn dim_family_suffix(dimension: &Dimension) -> Option<&'static str> {
    match dimension {
        Dimension::Linear(_) | Dimension::Aligned(_) => Some("$0"),
        Dimension::Angular2Ln(_) | Dimension::Angular3Pt(_) => Some("$2"),
        Dimension::Diameter(_) => Some("$3"),
        Dimension::Radius(_) | Dimension::LargeRadial(_) => Some("$4"),
        Dimension::Ordinate(_) => Some("$6"),
        Dimension::Arc(_) => None,
    }
}

/// Record text style names used indirectly via annotation styles, overrides, and tables.
fn record_indirect_styles<'a>(
    doc: &'a CadDocument,
    entity: &EntityType,
    style_names: &std::collections::HashMap<Handle, &'a String>,
    used_styles: &mut std::collections::HashSet<String>,
) {
    let mut recorder = IndirectStyleRecorder {
        doc,
        style_names,
        used_styles,
    };
    match entity {
        EntityType::MText(m) => recorder.record_name(&m.style),
        EntityType::Dimension(d) => {
            let base = d.base();
            recorder.record_dim_style(
                &base.style_name,
                dim_family_suffix(d),
                &base.common.extended_data,
            );
        }
        EntityType::Leader(leader) => {
            recorder.record_dim_style(
                &leader.dimension_style,
                Some("$7"),
                &leader.common.extended_data,
            );
        }
        EntityType::MultiLeader(ml) => {
            if let Some(handle) = ml.style_handle.filter(|h| !h.is_null()) {
                if let Some(ObjectType::MultiLeaderStyle(mls)) = doc.objects.get(&handle) {
                    recorder.record_handle(mls.text_style_handle);
                }
            }
            recorder.record_handle(ml.text_style_handle);
            recorder.record_handle(ml.context.text_style_handle);
        }
        EntityType::Table(table) => recorder.record_table(table),
        EntityType::AttributeEntity(a) => recorder.record_name(&a.text_style),
        EntityType::AttributeDefinition(a) => recorder.record_name(&a.text_style),
        _ => {}
    }
}

pub fn find_missing_shx_fonts(doc: &CadDocument, extra_dirs: &[PathBuf]) -> Vec<String> {
    let reg = ShxFontRegistry::with_dirs(extra_dirs);
    find_missing_shx_fonts_with_registry(doc, &reg)
}

/// Geometric signature check for Chinese structural rebar grade glyphs (`Φ` / `ΦⅠ..Ⅳ`):
/// verifies that decoded vector strokes contain BOTH a curved/closed ring (`O` loop of `Φ`)
/// AND a crossing/vertical/diagonal bar stroke (`|` stem or grade bar).
fn glyph_strokes_match_rebar_symbol(polylines: &[Vec<(f64, f64)>]) -> bool {
    if polylines.is_empty() {
        return false;
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    let mut total_segs = 0usize;
    for pl in polylines {
        if pl.len() < 2 {
            continue;
        }
        total_segs += pl.len() - 1;
        for &(x, y) in pl {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if total_segs < 4 || !min_x.is_finite() {
        return false;
    }
    let gw = max_x - min_x;
    let gh = max_y - min_y;
    if gw < 1.5 || gh < 3.5 {
        return false;
    }

    let mut has_loop_or_ring = false;
    let mut has_long_stem = false;
    let mut ring_center: Option<(f64, f64)> = None;

    for pl in polylines {
        if pl.len() < 2 {
            continue;
        }
        let (mut px0, mut py0, mut px1, mut py1) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        let mut path_len = 0.0_f64;
        for &(x, y) in pl {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        let mut total_turn = 0.0_f64;
        for i in 0..(pl.len() - 1) {
            let d = (pl[i + 1].0 - pl[i].0).hypot(pl[i + 1].1 - pl[i].1);
            path_len += d;
            if i + 2 < pl.len() {
                let u = (pl[i + 1].0 - pl[i].0, pl[i + 1].1 - pl[i].1);
                let v = (pl[i + 2].0 - pl[i + 1].0, pl[i + 2].1 - pl[i + 1].1);
                let lu = u.0.hypot(u.1);
                let lv = v.0.hypot(v.1);
                if lu > 1e-6 && lv > 1e-6 {
                    let cos_a = ((u.0 * v.0 + u.1 * v.1) / (lu * lv)).clamp(-1.0, 1.0);
                    total_turn += cos_a.acos();
                }
            }
        }
        let diag = (px1 - px0).hypot(py1 - py0);
        let end_dist = (pl[pl.len() - 1].0 - pl[0].0).hypot(pl[pl.len() - 1].1 - pl[0].1);

        // Ring / closed circle component (`O` part of `Φ`)
        if pl.len() >= 5 && diag >= gh * 0.25 && (end_dist <= diag * 0.35 || total_turn >= 4.2) {
            has_loop_or_ring = true;
            ring_center = Some((0.5 * (px0 + px1), 0.5 * (py0 + py1)));
        }
        // Straight vertical/slanted stem (`|` part of `Φ` spanning >= 50% of glyph height)
        let chord = end_dist;
        if chord >= gh * 0.50 && path_len <= chord * 1.15 && (py1 - py0) >= gh * 0.45 {
            has_long_stem = true;
        }
    }

    // Also allow two semicircular arcs forming a full ring across two polylines
    if !has_loop_or_ring && polylines.len() >= 3 {
        let curved_count = polylines
            .iter()
            .filter(|pl| {
                if pl.len() < 4 {
                    return false;
                }
                let mut turn = 0.0;
                for i in 0..(pl.len() - 2) {
                    let u = (pl[i + 1].0 - pl[i].0, pl[i + 1].1 - pl[i].1);
                    let v = (pl[i + 2].0 - pl[i + 1].0, pl[i + 2].1 - pl[i + 1].1);
                    let lu = u.0.hypot(u.1);
                    let lv = v.0.hypot(v.1);
                    if lu > 1e-6 && lv > 1e-6 {
                        turn += ((u.0 * v.0 + u.1 * v.1) / (lu * lv))
                            .clamp(-1.0, 1.0)
                            .acos();
                    }
                }
                turn >= 2.0
            })
            .count();
        if curved_count >= 2 {
            has_loop_or_ring = true;
        }
    }

    let _ = ring_center;
    has_loop_or_ring && has_long_stem
}

fn normalize_shx_key(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".shx").unwrap_or(&lower).to_string()
}

/// Environment variable that configures extra SHX directories, and its raw path-list value.
pub type ShxDirSetting = (&'static str, std::ffi::OsString);

static SHX_DIR_SOURCE: OnceLock<fn() -> Option<ShxDirSetting>> = OnceLock::new();

/// Set where the configured SHX directories come from; only the first call takes effect.
/// This crate sits below `cad-runtime`, so the host passes in its `RuntimeConfig` reader.
/// `source` runs on every lookup, so a changed setting applies to the next registry.
pub fn register_shx_dir_source(source: fn() -> Option<ShxDirSetting>) {
    let _ = SHX_DIR_SOURCE.set(source);
}

/// The configured SHX directories, shared by SHX lookup and the `doctor` font diagnostics (#133).
fn configured_shx_dir() -> Option<ShxDirSetting> {
    SHX_DIR_SOURCE.get().and_then(|source| source())
}

/// One SHX search directory as reported by `doctor` font diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShxSearchDirReport {
    pub path: PathBuf,
    /// Name of the variable that configured it, or `default`.
    pub source: &'static str,
    pub exists: bool,
    /// File names with a `.shx` extension (any case) directly inside the directory, sorted.
    pub shx_files: Vec<String>,
}

/// Read-only list of the SHX directories a registry built without `--shx-dir` searches, in
/// search order: every non-empty configured entry (split like the registry splits it), then the
/// standard OS directories. Also returns the variable name and value that configured them.
/// Directories that do not exist are kept with `exists = false`. Nothing is created or written. Drawing-directory discovery
/// (`for_doc_dir`) is per drawing and therefore not listed here.
pub fn shx_search_dir_report() -> (Option<(&'static str, String)>, Vec<ShxSearchDirReport>) {
    let setting = configured_shx_dir().filter(|(_, v)| !v.to_string_lossy().trim().is_empty());
    let mut out: Vec<ShxSearchDirReport> = Vec::new();
    let mut push = |dir: PathBuf, source: &'static str| {
        if out.iter().any(|d| d.path == dir) {
            return;
        }
        let exists = dir.is_dir();
        let mut shx_files: Vec<String> = Vec::new();
        if exists {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.take(MAX_SHX_DIR_ENTRIES).flatten() {
                    let fp = entry.path();
                    let is_shx = fp
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("shx"));
                    if is_shx && fp.is_file() {
                        shx_files.push(entry.file_name().to_string_lossy().into_owned());
                    }
                }
            }
        }
        shx_files.sort();
        out.push(ShxSearchDirReport { path: dir, source, exists, shx_files });
    };
    if let Some((name, value)) = &setting {
        for dir in split_shx_dirs(value) {
            push(dir, name);
        }
    }
    for d in standard_shx_dirs() {
        push(d, "default");
    }
    (setting.map(|(name, value)| (name, value.to_string_lossy().into_owned())), out)
}

/// Split a configured SHX path list into directories using the platform path-list separator
/// (`;` on Windows, `:` elsewhere); non-Windows platforms also accept `;`.
fn split_shx_dirs(value: &std::ffi::OsStr) -> Vec<PathBuf> {
    std::env::split_paths(value)
        .flat_map(|dir| {
            let dir = dir.to_string_lossy().into_owned();
            if cfg!(windows) {
                vec![dir]
            } else {
                dir.split(';').map(str::to_owned).collect()
            }
        })
        .filter_map(|part| {
            let trimmed = part.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        })
        .collect()
}

/// Every installed `<program_files>/Autodesk/AutoCAD*/Fonts` directory, newest product name first.
#[cfg(any(target_os = "windows", test))]
fn autocad_font_dirs(program_files: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(program_files.join("Autodesk")) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("AutoCAD"))
        .map(|entry| entry.path().join("Fonts"))
        .filter(|dir| dir.is_dir())
        .collect();
    dirs.sort_by(|a, b| b.cmp(a));
    dirs
}

fn standard_shx_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::home_dir() {
        dirs.push(home.join(".local/share/cadpeek/shx"));
        dirs.push(home.join(".local/share/fonts/shx"));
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
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Program Files"));
        dirs.extend(autocad_font_dirs(&program_files));
    }
    dirs
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn build_unifont_shx(info: &str, above: u8, below: u8, modes: u8, glyphs: &[(u16, &[u8])]) -> Vec<u8> {
        let mut buf = b"AutoCAD-86 unifont 1.0\r\n\x1a".to_vec();
        let count = (glyphs.len() + 1) as u32;
        buf.extend_from_slice(&count.to_le_bytes());

        let mut info_block = info.as_bytes().to_vec();
        info_block.push(0);
        info_block.push(above);
        info_block.push(below);
        info_block.push(modes);
        info_block.push(0);
        buf.extend_from_slice(&(info_block.len() as u16).to_le_bytes());
        buf.extend_from_slice(&info_block);

        for &(code, raw) in glyphs {
            buf.extend_from_slice(&code.to_le_bytes());
            buf.extend_from_slice(&(raw.len() as u16).to_le_bytes());
            buf.extend_from_slice(raw);
        }
        buf
    }

    fn build_bigfont_shx(
        info: &str,
        above: u8,
        below: u8,
        modes: u8,
        glyphs: &[(u16, &[u8])],
    ) -> Vec<u8> {
        let mut buf = b"AutoCAD-86 bigfont 1.0\r\n\x1a".to_vec();
        let mut info_block = info.as_bytes().to_vec();
        info_block.push(0);
        info_block.push(above);
        info_block.push(below);
        info_block.push(modes);
        info_block.push(0);

        let all_count = glyphs.len() + 1;
        buf.extend_from_slice(&8u16.to_le_bytes()); // item_len
        buf.extend_from_slice(&(all_count as u16).to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // change_number = 1
        buf.extend_from_slice(&0x8140u16.to_le_bytes());
        buf.extend_from_slice(&0xFEFEu16.to_le_bytes());

        let dir_start = buf.len();
        let mut data_offset = dir_start + all_count * 8;
        let mut data_blobs = Vec::new();

        // Entry 0: info block
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(info_block.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(data_offset as u32).to_le_bytes());
        data_offset += info_block.len();
        data_blobs.extend_from_slice(&info_block);

        for &(code, raw) in glyphs {
            buf.extend_from_slice(&code.to_le_bytes());
            buf.extend_from_slice(&(raw.len() as u16).to_le_bytes());
            buf.extend_from_slice(&(data_offset as u32).to_le_bytes());
            data_offset += raw.len();
            data_blobs.extend_from_slice(raw);
        }
        buf.extend_from_slice(&data_blobs);
        buf
    }

    fn build_shapes_shx(info: &str, above: u8, below: u8, modes: u8, shapes: &[(u16, &[u8])]) -> Vec<u8> {
        let mut buf = b"AutoCAD-86 shapes 1.1\r\n\x1a".to_vec();
        let mut info_block = info.as_bytes().to_vec();
        info_block.push(0);
        info_block.push(above);
        info_block.push(below);
        info_block.push(modes);
        info_block.push(0);

        let count = (shapes.len() + 1) as u16;
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&255u16.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());

        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(info_block.len() as u16).to_le_bytes());
        for &(code, raw) in shapes {
            buf.extend_from_slice(&code.to_le_bytes());
            buf.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        }
        buf.extend_from_slice(&info_block);
        for &(_, raw) in shapes {
            buf.extend_from_slice(raw);
        }
        buf
    }

    #[test]
    fn test_unifont_opcodes_01_to_0e_and_vectors() {
        // Subshape 100: draw east 2 units (0x20), end
        let sub100: &[u8] = &[0x00, 0x20, 0x00];
        // Glyph 'A' (0x41):
        // 0x0E + skipped 0x08(5,5), 0x04(2) scale*2, 0x05 push, 0x44 north 4*2=8,
        // 0x06 pop, 0x03(2) scale/2=1, 0x08(2,0), 0x09(1,1, 1,-1, 0,0),
        // 0x07(0x00, 0x64) subshape 100, 0x02 pen up, 0x08(2,0) terminal advance, 0x00
        let glyph_a: &[u8] = &[
            0x00, // empty shape name
            0x0E, 0x08, 5, 5, // vertical-only skip in horizontal mode
            0x04, 2, // scale = 2
            0x05, // push (0,0)
            0x44, // len=4, dir=4 (north) -> (0, 8)
            0x06, // pop (0,0)
            0x03, 2, // scale = 1
            0x08, 2, 0, // (2, 0)
            0x09, 1, 1, 1, (-1i8) as u8, 0, 0, // -> (3,1) -> (4,0)
            0x07, 0x00, 100, // subshape 100 -> draws (4,0)->(6,0)
            0x02, // pen up
            0x08, 2, 0, // advance to x=8
            0x00,
        ];
        // Glyph 'B' (0x42): octant arc (0x0A), fractional arc (0x0B), bulge arc (0x0C), multi bulge (0x0D)
        let glyph_b: &[u8] = &[
            0x00,
            0x0A, 4, 0x02, // octant arc r=4, start=0, span=2 (90 deg CCW -> (0, 4) from (-4,0) center)
            0x0B, 0, 0, 0, 2, 0x02, // fractional arc r=2, 90 deg CCW
            0x0C, 4, 0, 127, // semicircle bulge=127
            0x0D, 2, 0, 0, 2, 0, (-64i8) as u8, 0, 0, // two bulge arcs terminated by (0,0)
            0x00,
        ];

        let bin = build_unifont_shx("Test Unifont", 10, 2, 0, &[(0x41, glyph_a), (0x42, glyph_b), (100, sub100)]);
        let font = ShxFont::parse("romans", &bin).expect("parse unifont");
        assert_eq!(font.kind, ShxFontKind::Unifont);
        assert_eq!(font.above, 10.0);
        assert_eq!(font.below, 2.0);
        assert!(!font.is_bigfont);

        let a = font.decode_glyph(0x41, 10.0, 1.0).expect("decode A");
        assert!(a.polylines.len() >= 2, "got {} polylines", a.polylines.len());
        assert!((a.advance - 8.0).abs() < 1e-6, "got advance {}", a.advance);
        // First polyline went from (0,0) to (0,8); subsequent connected stroke + subshape 100 reaches (6,0)
        assert_eq!(a.polylines[0], vec![(0.0, 0.0), (0.0, 8.0)]);
        assert!(
            a.polylines
                .iter()
                .flatten()
                .any(|&(x, y)| (x - 6.0).abs() < 1e-6 && y.abs() < 1e-6),
            "subshape 100 endpoint (6,0) missing: {:?}",
            a.polylines
        );

        let b = font.decode_glyph(0x42, 10.0, 1.0).expect("decode B");
        assert!(!b.polylines.is_empty());
        assert!(b.polylines[0].len() > 10, "arcs should be finely tessellated");
    }

    #[test]
    fn test_bigfont_gbk_lookup_and_registry_fallback() {
        // '相' in GB18030/GBK is 0xCFE0
        let (enc, _, unmap) = encoding_rs::GB18030.encode("相");
        assert!(!unmap && enc.len() == 2);
        let gbk_code = ((enc[0] as u16) << 8) | (enc[1] as u16);

        // BigFont parent glyph: prefixed by [hi, lo, 0], pen down, draw box, pen up + advance
        let xiang_bytes: Vec<u8> = vec![
            enc[0], enc[1], 0x00, // bigfont header prefix
            0x01, // pen down
            0x80, // east 8
            0x84, // north 8
            0x88, // west 8
            0x8C, // south 8
            0x02, // pen up
            0x08, 10, 0, // advance 10
            0x00,
        ];
        let big_bin = build_bigfont_shx("Test BigFont", 10, 0, 0, &[(gbk_code, &xiang_bytes)]);
        let big = ShxFont::parse("hztxt", &big_bin).expect("parse bigfont");
        assert!(big.is_bigfont);
        assert_eq!(big.encode_char('相'), Some(gbk_code));

        // Primary unifont with only 'A'
        let glyph_a: &[u8] = &[0x00, 0x01, 0x84, 0x02, 0x08, 6, 0, 0x00];
        let uni_bin = build_unifont_shx("Test Romans", 10, 2, 0, &[(0x41, glyph_a)]);
        let uni = ShxFont::parse("romans", &uni_bin).expect("parse unifont");

        let mut reg = ShxFontRegistry::default();
        reg.register_font(uni);
        reg.register_font(big);

        let mut style = TextStyle::new("HZ");
        style.font_file = "C:\\AutoCAD\\Fonts\\ROMANS.SHX".to_string();
        style.big_font_file = "hztxt.shx".to_string();
        let (p, b) = reg.resolve_text_style(&style);
        assert!(p.is_some() && b.is_some());

        // Mixed ASCII + CJK covered across primary + bigfont
        let (strokes, total_w) = reg
            .layout_shx_text("A 相", "romans.shx", "hztxt.shx", 10.0, 0.8)
            .expect("mixed SHX layout should succeed");
        assert!(!strokes.is_empty());
        assert!(total_w > 12.0);

        // Mixed ASCII + missing CJK: keep resolved 'A' strokes instead of discarding entire string
        let (partial_strokes, partial_w) = reg
            .layout_shx_text("A缺", "romans.shx", "hztxt.shx", 10.0, 1.0)
            .expect("partial SHX layout should preserve available glyphs");
        assert!(!partial_strokes.is_empty());
        assert!(partial_w > 10.0);

        let ex = reg
            .layout_shx_text_ex("A缺", "romans.shx", "hztxt.shx", 10.0, 1.0)
            .expect("extended SHX layout should return diagnostics");
        assert_eq!(ex.missing_glyphs, 1);
        assert_eq!(ex.missing_chars, vec!['缺']);

        // When ZERO characters exist in SHX, layout_shx_text returns None for fontdue fallback
        assert!(reg
            .layout_shx_text("缺", "romans.shx", "hztxt.shx", 10.0, 1.0)
            .is_none());

        // Missing font triggers clean None fallback
        assert!(reg
            .layout_shx_text("A", "nonexistent.shx", "", 10.0, 1.0)
            .is_none());
    }

    #[test]
    fn test_bigfont_subshapes_keep_strokes_at_shape_end() {
        // GB2312 一 and 二 both draw an equivalent primitive. The first
        // primitive ends the shape with the pen down; the second explicitly
        // lifts the pen first. Both forms have completed the same stroke.
        let one = [0x00, 0x07, 0x03, 0x02, 0x08, 10, 0, 0x00];
        let two = [0x00, 0x07, 0x04, 0x02, 0x08, 10, 0, 0x00];
        let pen_down_at_end = [0x00, 0x01, 0x80, 0x84, 0x00];
        let pen_up_at_end = [0x00, 0x01, 0x80, 0x84, 0x02, 0x00];
        let bytes = build_bigfont_shx(
            "Synthetic GB2312",
            10,
            0,
            0,
            &[
                (0x03, &pen_down_at_end),
                (0x04, &pen_up_at_end),
                (0xD2BB, &one),
                (0xB6FE, &two),
            ],
        );
        let font = ShxFont::parse("synthetic_gb2312", &bytes).expect("parse BigFont");

        let one = font
            .decode_glyph(font.encode_char('一').expect("GB2312 一"), 10.0, 1.0)
            .expect("decode 一");
        let two = font
            .decode_glyph(font.encode_char('二').expect("GB2312 二"), 10.0, 1.0)
            .expect("decode 二");
        assert_eq!(
            two.polylines,
            vec![vec![(0.0, 0.0), (8.0, 0.0), (8.0, 8.0)]]
        );
        assert_eq!(one, two);

        let mut registry = ShxFontRegistry::default();
        registry.register_font(font);
        let layout = registry
            .layout_shx_text_ex("一二四", "", "SYNTHETIC_GB2312.SHX", 10.0, 1.0)
            .expect("layout BigFont");
        assert_eq!(layout.polylines.len(), 2);
        assert_eq!(layout.missing_glyphs, 1);
        assert_eq!(layout.missing_chars, vec!['四']);
        assert_eq!(layout.total_width, 46.0);
    }

    /// `(x extent, y extent)` of a glyph's strokes.
    fn stroke_extent(polylines: &[Vec<(f64, f64)>]) -> (f64, f64) {
        let pts = || polylines.iter().flatten();
        let span = |v: Vec<f64>| {
            v.iter().copied().fold(f64::NEG_INFINITY, f64::max) - v.iter().copied().fold(f64::INFINITY, f64::min)
        };
        (span(pts().map(|p| p.0).collect()), span(pts().map(|p| p.1).collect()))
    }

    #[test]
    fn bigfont_codes_follow_the_drawing_code_page() {
        // #1758: a Big5 / Shift-JIS / EUC-KR big font numbers its glyphs in its own code page.
        // The GB18030 code of the same character is another glyph of that font; reading it
        // first drew that glyph (here a wide bar) in place of the character (an upright).
        let upright: &[u8] = &[0x00, 0x01, 0x84, 0x02, 0x08, 6, (-8i8) as u8, 0x00];
        let bar: &[u8] = &[0x00, 0x02, 0x08, 0, 4, 0x01, 0x08, 40, 0, 0x02, 0x08, 10, (-4i8) as u8, 0x00];
        let code_in = |enc: &'static encoding_rs::Encoding, ch: char| {
            let mut utf8 = [0u8; 4];
            let (bytes, _, unmappable) = enc.encode(ch.encode_utf8(&mut utf8));
            assert!(!unmappable && bytes.len() == 2, "{ch} in {}", enc.name());
            u16::from_be_bytes([bytes[0], bytes[1]])
        };
        for (code_page, enc, ch) in [
            ("ANSI_950", encoding_rs::BIG5, '中'),
            ("ANSI_932", encoding_rs::SHIFT_JIS, '門'),
            ("ANSI_949", encoding_rs::EUC_KR, '中'),
        ] {
            let native = code_in(enc, ch);
            let gb = code_in(encoding_rs::GB18030, ch);
            assert_ne!(native, gb, "{code_page}");
            let bytes = build_bigfont_shx("Synthetic CJK", 8, 0, 0, &[(native, upright), (gb, bar)]);
            let mut reg = ShxFontRegistry::default();
            reg.register_font(ShxFont::parse("bf_t", &bytes).expect("parse big font"));
            let base = Arc::new(reg);
            let text = ch.to_string();

            let drawing = ShxFontRegistry::for_code_page(&base, code_page);
            assert!(std::ptr::eq(drawing.bigfont_encoding(), enc), "{code_page}");
            let font = drawing.get("bf_t").expect("big font through the code-page layer");
            assert_eq!(drawing.encode_char(font, ch), Some(native), "{code_page}");
            let glyph = drawing
                .text_fonts(("", "bf_t"))
                .and_then(|fonts| fonts.glyph(ch, 8.0, 1.0))
                .expect("glyph");
            assert_eq!(stroke_extent(&glyph.polylines), (0.0, 8.0), "{code_page} strokes");
            assert_eq!(glyph.advance, 6.0, "{code_page} advance");
            let layout = drawing.layout_shx_text_ex(&text, "", "bf_t", 8.0, 1.0).expect("layout");
            assert_eq!(stroke_extent(&layout.polylines), (0.0, 8.0), "{code_page} layout");
            assert_eq!(layout.total_width, 6.0, "{code_page} width");
            let builtin = drawing.decode_glyph_with_builtin("bf_t", ch, 8.0, 1.0).expect("glyph");
            assert_eq!(stroke_extent(&builtin.polylines), (0.0, 8.0), "{code_page} builtin path");

            // A drawing without a CJK code page keeps reading GB18030 first.
            for plain in ["ANSI_1252", "", "UTF-8"] {
                assert!(Arc::ptr_eq(&ShxFontRegistry::for_code_page(&base, plain), &base), "{plain:?}");
            }
            assert_eq!(base.encode_char(font, ch), Some(gb));
            assert_eq!(font.encode_char(ch), Some(gb));
            // Switching code page re-layers over the same fonts instead of stacking layers.
            assert!(Arc::ptr_eq(&ShxFontRegistry::for_code_page(&drawing, "ANSI_1252"), &base));
            assert!(Arc::ptr_eq(&ShxFontRegistry::for_code_page(&drawing, code_page), &drawing));
            let other = ShxFontRegistry::for_code_page(&drawing, "ANSI_936");
            assert!(std::ptr::eq(other.bigfont_encoding(), encoding_rs::GB18030));
            assert!(Arc::ptr_eq(&other, &base), "GB18030 is the base's own encoding");
        }
    }

    #[test]
    fn code_page_names_map_to_their_big_font_encoding() {
        for (page, enc) in [
            ("ANSI_932", Some(encoding_rs::SHIFT_JIS)),
            (" ansi_950 ", Some(encoding_rs::BIG5)),
            ("ANSI_949", Some(encoding_rs::EUC_KR)),
            ("ANSI_936", Some(encoding_rs::GB18030)),
            ("GB2312", Some(encoding_rs::GB18030)),
            ("BIG5", Some(encoding_rs::BIG5)),
            ("ANSI_1252", None),
            ("ANSI_1251", None),
            ("", None),
        ] {
            assert_eq!(bigfont_encoding_for_code_page(page).map(encoding_rs::Encoding::name), enc.map(encoding_rs::Encoding::name), "{page:?}");
        }
    }

    #[test]
    fn test_bigfont_leading_nul_empty_name_decodes_strokes_and_advance() {
        // Real BricsCAD gbcbig.shx records begin with a single 0x00 empty-name
        // terminator before bytecode; delegating to acadrust::shx skips the name
        // cleanly instead of stopping at byte 0 with empty geometry.
        let glyph: &[u8] = &[0x00, 0x01, 0x80, 0x84, 0x02, 0x08, 10, 0, 0x00];
        let bin = build_bigfont_shx("Test EmptyName", 10, 0, 0, &[(0xC8AB, glyph)]);
        let font = ShxFont::parse("gbcbig", &bin).expect("parse empty-name bigfont");
        let g = font.decode_glyph(0xC8AB, 10.0, 1.0).expect("decode glyph");
        assert!(!g.polylines.is_empty(), "leading NUL name must not swallow glyph strokes");
        assert!(g.advance > 0.0, "expected positive advance, got {}", g.advance);
    }

    #[test]
    fn render_ignores_unused_style_but_preserves_complex_linetype_fonts() {
        use acadrust::entities::Line;
        use acadrust::tables::{LineType, LineTypeElement};

        let mut doc = CadDocument::new();
        let reg = ShxFontRegistry::default();
        let mut style = TextStyle::new("Symbols");
        let handle = doc.allocate_handle();
        style.handle = handle;
        style.font_file = "missing_symbols.shx".into();
        style.big_font_file = "missing_symbols_big.shx".into();
        doc.text_styles.add(style).unwrap();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(line.clone())).unwrap();
        let inventory = find_missing_shx_fonts_with_registry(&doc, &reg);
        assert_eq!(inventory, ["missing_symbols.shx", "missing_symbols_big.shx"]);
        assert!(find_missing_render_shx_fonts_with_registry(&doc, &reg).is_empty());

        let mut pattern = LineType::new("SymbolsLine");
        let mut element = LineTypeElement::dash(1.0);
        element.complex_mut().style_handle = handle;
        pattern.add_element(element);
        doc.line_types.add(pattern).unwrap();
        line.common.linetype = "SymbolsLine".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
        assert_eq!(find_missing_render_shx_fonts_with_registry(&doc, &reg), inventory);
    }

    #[test]
    fn render_ignores_unused_styles_beside_a_hatch() {
        use acadrust::entities::{Hatch, Text};

        let mut doc = CadDocument::new();
        let reg = ShxFontRegistry::default();
        for name in ["used", "unused"] {
            let mut style = TextStyle::new(name);
            style.font_file = format!("missing_{name}.shx");
            doc.text_styles.add(style).unwrap();
        }
        doc.add_entity(EntityType::Hatch(Box::new(Hatch::solid()))).unwrap();
        assert!(find_missing_render_shx_fonts_with_registry(&doc, &reg).is_empty());
        let inventory = find_missing_shx_fonts_with_registry(&doc, &reg);
        assert_eq!(inventory, ["missing_unused.shx", "missing_used.shx"]);

        let mut text = Text::default();
        text.style = "used".into();
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        assert_eq!(find_missing_render_shx_fonts_with_registry(&doc, &reg), ["missing_used.shx"]);
    }

    #[test]
    fn used_style_with_a_bare_font_name_is_checked() {
        use acadrust::entities::{Dimension, DimensionLinear, Text};
        use acadrust::tables::DimStyle;
        use acadrust::types::Vector3;

        let reg = ShxFontRegistry::default();
        let missing_with = |entity: Option<EntityType>| {
            let mut doc = CadDocument::new();
            let mut style = TextStyle::new("NOTE");
            style.handle = doc.allocate_handle();
            style.font_file = "absent_bare".into();
            let mut dim_style = DimStyle::new("D1");
            dim_style.dimtxsty_handle = style.handle;
            doc.text_styles.add(style).unwrap();
            doc.dim_styles.add(dim_style).unwrap();
            if let Some(entity) = entity {
                doc.add_entity(entity).unwrap();
            }
            find_missing_render_shx_fonts_with_registry(&doc, &reg)
        };

        let mut text = Text::default();
        text.style = "NOTE".into();
        let mut dimension = DimensionLinear::new(Vector3::ZERO, Vector3::ZERO);
        dimension.base.style_name = "D1".into();
        for entity in [
            EntityType::Text(Box::new(text)),
            EntityType::Dimension(Box::new(Dimension::Linear(dimension))),
        ] {
            assert_eq!(missing_with(Some(entity.clone())), ["absent_bare"], "{entity:?}");
        }
        assert!(missing_with(None).is_empty());
    }

    #[test]
    fn indirect_annotations_and_dimstyle_overrides_check_missing_shx_fonts() {
        use acadrust::entities::{
            CellContent, CellStyle, Dimension, DimensionLinear, DimensionRadius, Leader,
            MultiLeader, Table, TableCell, TableRow,
        };
        use acadrust::objects::{MultiLeaderStyle, ObjectType, TableStyle};
        use acadrust::tables::DimStyle;
        use acadrust::types::Vector3;
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        let make_doc = || {
            let mut doc = CadDocument::new();
            let ok_h = doc.allocate_handle();
            let mut ok_ts = TextStyle::new("OK_STYLE");
            ok_ts.handle = ok_h;
            ok_ts.font_file = "arial.ttf".into();
            doc.text_styles.add(ok_ts).unwrap();

            let missing_h = doc.allocate_handle();
            let mut missing_ts = TextStyle::new("NOTE");
            missing_ts.handle = missing_h;
            missing_ts.font_file = "absent_bare".into();
            doc.text_styles.add(missing_ts).unwrap();

            // Unallocated Handle::NULL text style must not hijack Handle::NULL lookups.
            let mut unallocated_ts = TextStyle::new("NULL_UNUSED");
            unallocated_ts.font_file = "null_unused_bare".into();
            doc.text_styles.add(unallocated_ts).unwrap();

            let mut ok_dim = DimStyle::new("OK_DIM");
            ok_dim.dimtxsty_handle = ok_h;
            ok_dim.dimtxsty = "OK_STYLE".into();
            doc.dim_styles.add(ok_dim).unwrap();

            let mut name_only_dim = DimStyle::new("NAME_ONLY_MISSING");
            name_only_dim.dimtxsty_handle = Handle::NULL;
            name_only_dim.dimtxsty = "NOTE".into();
            doc.dim_styles.add(name_only_dim).unwrap();

            let mut child_dim = DimStyle::new("CHILD_MISSING$0");
            child_dim.dimtxsty_handle = missing_h;
            child_dim.dimtxsty = "NOTE".into();
            doc.dim_styles.add(child_dim).unwrap();

            let mut parent_ok_dim = DimStyle::new("CHILD_MISSING");
            parent_ok_dim.dimtxsty_handle = ok_h;
            parent_ok_dim.dimtxsty = "OK_STYLE".into();
            doc.dim_styles.add(parent_ok_dim).unwrap();

            (doc, ok_h, missing_h)
        };

        let missing_for = |doc: &CadDocument| {
            find_missing_shx_fonts_with_registry(doc, &ShxFontRegistry::new())
        };
        let add_and_check = |doc: &mut CadDocument, entity: EntityType| -> Vec<String> {
            doc.add_entity(entity).unwrap();
            missing_for(doc)
        };

        // 1. DimStyle fallback by dimtxsty name when handle is NULL.
        let (mut doc, ok_h, missing_h) = make_doc();
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::ZERO);
        dim.base.style_name = "NAME_ONLY_MISSING".into();
        assert_eq!(
            add_and_check(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dim)))),
            ["absent_bare"]
        );

        // 2. XDATA ACAD/DSTYLE 340 override: OK -> missing triggers; missing -> OK suppresses.
        let dstyle_rec = |txsty_h| {
            let mut rec = ExtendedDataRecord::new("ACAD");
            rec.add_value(XDataValue::String("DSTYLE".into()));
            rec.add_value(XDataValue::ControlString("{".into()));
            rec.add_value(XDataValue::Integer16(340));
            rec.add_value(XDataValue::Handle(txsty_h));
            rec.add_value(XDataValue::ControlString("}".into()));
            rec
        };
        let (mut doc, _, _) = make_doc();
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::ZERO);
        dim.base.style_name = "OK_DIM".into();
        dim.base.common.extended_data.add_record(dstyle_rec(missing_h));
        assert_eq!(
            add_and_check(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dim)))),
            ["absent_bare"]
        );

        let (mut doc, _, _) = make_doc();
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::ZERO);
        dim.base.style_name = "NAME_ONLY_MISSING".into();
        dim.base.common.extended_data.add_record(dstyle_rec(ok_h));
        assert!(
            add_and_check(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dim))))
                .is_empty()
        );

        // 3. Child DimStyle <style>$0 for linear vs base style for radial.
        let (mut doc, _, _) = make_doc();
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::ZERO);
        dim.base.style_name = "CHILD_MISSING".into();
        assert_eq!(
            add_and_check(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dim)))),
            ["absent_bare"]
        );

        let (mut doc, _, _) = make_doc();
        let mut dim = DimensionRadius::default();
        dim.base.style_name = "CHILD_MISSING".into();
        assert!(
            add_and_check(&mut doc, EntityType::Dimension(Box::new(Dimension::Radius(dim))))
                .is_empty()
        );

        // 4. Leader child DimStyle $7 and negative baseline.
        let (mut doc, _, _) = make_doc();
        let mut leader_child = DimStyle::new("OK_DIM$7");
        leader_child.dimtxsty_handle = missing_h;
        doc.dim_styles.add(leader_child).unwrap();
        let mut leader = Leader::new();
        leader.dimension_style = "OK_DIM".into();
        assert_eq!(add_and_check(&mut doc, EntityType::Leader(Box::new(leader))), ["absent_bare"]);

        let (mut doc, _, _) = make_doc();
        let mut leader = Leader::new();
        leader.dimension_style = "OK_DIM".into();
        assert!(add_and_check(&mut doc, EntityType::Leader(Box::new(leader))).is_empty());

        // 5. MultiLeader via text_style_handle, context.text_style_handle, and MultiLeaderStyle.
        for (apply_missing, expected) in [
            (true, vec!["absent_bare".to_string()]),
            (false, Vec::new()),
        ] {
            let target_h = if apply_missing { missing_h } else { ok_h };

            let (mut doc, _, _) = make_doc();
            let mut ml = MultiLeader::new();
            ml.text_style_handle = Some(target_h);
            assert_eq!(
                add_and_check(&mut doc, EntityType::MultiLeader(Box::new(ml))),
                expected
            );

            let (mut doc, _, _) = make_doc();
            let mut ml = MultiLeader::new();
            ml.context.text_style_handle = Some(target_h);
            assert_eq!(
                add_and_check(&mut doc, EntityType::MultiLeader(Box::new(ml))),
                expected
            );

            let (mut doc, _, _) = make_doc();
            let mls_h = doc.allocate_handle();
            let mut mls = MultiLeaderStyle::standard();
            mls.handle = mls_h;
            mls.text_style_handle = Some(target_h);
            doc.objects
                .insert(mls_h, ObjectType::MultiLeaderStyle(Box::new(mls)));
            let mut ml = MultiLeader::new();
            ml.style_handle = Some(mls_h);
            assert_eq!(
                add_and_check(&mut doc, EntityType::MultiLeader(Box::new(ml))),
                expected
            );
        }

        // 6. Table via TableStyle (ignoring suppressed rows), cell contents, and styles.
        let (mut doc, _, _) = make_doc();
        let ts_h = doc.allocate_handle();
        let mut ts = TableStyle::new("Custom");
        ts.handle = ts_h;
        ts.data_row_style.text_style_name = "OK_STYLE".into();
        ts.header_row_style.text_style_name = "OK_STYLE".into();
        ts.title_row_style.text_style_name = "NOTE".into();
        ts.title_suppressed = true;
        doc.objects.insert(ts_h, ObjectType::TableStyle(Box::new(ts)));
        let mut tbl = Table::default();
        tbl.table_style_handle = Some(ts_h);
        assert!(add_and_check(&mut doc, EntityType::Table(Box::new(tbl))).is_empty());

        let (mut doc, _, _) = make_doc();
        let ts_h = doc.allocate_handle();
        let mut ts = TableStyle::new("MissingDataStyle");
        ts.handle = ts_h;
        ts.header_suppressed = true;
        ts.title_suppressed = true;
        ts.data_row_style.text_style_handle = Some(missing_h);
        doc.objects.insert(ts_h, ObjectType::TableStyle(Box::new(ts)));
        let mut tbl = Table::default();
        tbl.table_style_handle = Some(ts_h);
        assert_eq!(
            add_and_check(&mut doc, EntityType::Table(Box::new(tbl))),
            ["absent_bare"]
        );

        // Handle takes precedence over default/stale text_style_name ("Standard").
        let (mut doc, _, _) = make_doc();
        let ts_h = doc.allocate_handle();
        let mut ts = TableStyle::new("OkHandleOverridesDefaultName");
        ts.handle = ts_h;
        ts.header_suppressed = true;
        ts.title_suppressed = true;
        ts.data_row_style.text_style_handle = Some(ok_h);
        doc.objects.insert(ts_h, ObjectType::TableStyle(Box::new(ts)));
        let mut tbl = Table::default();
        tbl.table_style_handle = Some(ts_h);
        assert!(add_and_check(&mut doc, EntityType::Table(Box::new(tbl))).is_empty());

        let (mut doc, _, _) = make_doc();
        let mut content = CellContent::default();
        content.text_style_name = "NOTE".into();
        let mut cell = TableCell::default();
        cell.contents.push(content);
        let mut row = TableRow::default();
        row.cells.push(cell);
        let mut tbl = Table::default();
        tbl.rows.push(row);
        assert_eq!(
            add_and_check(&mut doc, EntityType::Table(Box::new(tbl))),
            ["absent_bare"]
        );

        let (mut doc, _, _) = make_doc();
        let mut cs = CellStyle::default();
        cs.text_style_handle = Some(missing_h);
        let mut tbl = Table::default();
        tbl.base_style = Some(cs);
        assert_eq!(
            add_and_check(&mut doc, EntityType::Table(Box::new(tbl))),
            ["absent_bare"]
        );
    }

    #[test]
    fn test_find_missing_shx_fonts_reports_missing_and_ignores_ttf() {
        let mut doc = CadDocument::new();
        let mut st_shx = TextStyle::new("MY_SHX");
        st_shx.font_file = "C:\\CAD\\Fonts\\missing_romans.shx".to_string();
        st_shx.big_font_file = "missing_hztxt.shx".to_string();
        doc.text_styles.add(st_shx).unwrap();

        let mut st_ttf = TextStyle::new("MY_TTF");
        st_ttf.font_file = "arial.ttf".to_string();
        doc.text_styles.add(st_ttf).unwrap();

        let missing = find_missing_shx_fonts(&doc, &[]);
        assert_eq!(
            missing,
            vec![
                "missing_hztxt.shx".to_string(),
                "missing_romans.shx".to_string(),
            ]
        );
    }

    #[test]
    fn test_shapes_1_1_and_subshape_depth_guard() {
        // Recursive self-calling subshape 1 -> 1 must never overflow stack (guarded by acadrust::shx)
        let self_rec: &[u8] = &[b'R', b'E', b'C', 0x00, 0x07, 1, 0x20, 0x00];
        let sub_leaf: &[u8] = &[b'L', b'E', b'A', b'F', 0x00, 0x40, 0x00];
        let parent: &[u8] = &[b'P', b'A', b'R', 0x00, 0x07, 2, 0x24, 0x00];
        let bin = build_shapes_shx("Shapes 1.1", 8, 2, 0, &[(1, self_rec), (2, sub_leaf), (3, parent)]);
        let font = ShxFont::parse("ltypeshp", &bin).expect("parse shapes 1.1");
        assert_eq!(font.kind, ShxFontKind::Shapes);
        assert_eq!(font.code_by_name("rec"), Some(1));
        assert!(font.decode_glyph(1, 8.0, 1.0).is_none());
        let g = font.decode_glyph(3, 8.0, 1.0).expect("valid nested subshape decode");
        assert!(!g.polylines.is_empty());
    }

    /// Text font whose glyphs advance 0.9 of the height and whose space advances 0.6.
    fn wide_text_font(name: &str) -> ShxFont {
        let space: &[u8] = &[0x00, 0x02, 0x60, 0x00];
        let bar: &[u8] = &[0x00, 0x01, 0x80, 0x02, 0x10, 0x00];
        let mut shapes = vec![(0x20u16, space)];
        shapes.extend((0x21u16..0x7F).map(|code| (code, bar)));
        ShxFont::parse(name, &build_shapes_shx("WIDE", 10, 2, 0, &shapes)).expect("wide font")
    }

    #[test]
    fn char_advances_add_up_to_the_width_the_hybrid_layout_strokes() {
        let mut reg = ShxFontRegistry::default();
        reg.register_font(wide_text_font("wide.shx"));
        let fonts = reg.text_fonts(("wide.shx", "")).expect("loaded font");
        let (h, wf) = (5.0, 0.8);
        let fallback = 0.5 * h * wf;
        for text in ["AB C\u{4E2D}D", "  X  ", "\u{4E2D}A"] {
            let hybrid = reg
                .layout_shx_hybrid(text, ("wide.shx", ""), (h, wf), |_, _, _| fallback)
                .expect("strokes");
            let sum: f64 = text.chars().map(|ch| fonts.char_advance(ch, h, wf).unwrap_or(fallback)).sum();
            assert!((sum - hybrid.total_width).abs() < 1e-9, "{text:?}: {sum} vs {}", hybrid.total_width);
        }
        assert!((fonts.char_advance('A', h, wf).unwrap() - 0.9 * h * wf).abs() < 1e-9);
        assert!((fonts.char_advance(' ', h, wf).unwrap() - 0.6 * h * wf).abs() < 1e-9);
        // An unset width factor strokes at 1, as `decode_glyph` does.
        assert!((fonts.char_advance('A', h, 0.0).unwrap() - 0.9 * h).abs() < 1e-9);
        // Characters the fonts do not stroke are left to the caller.
        assert_eq!(fonts.char_advance('\u{4E2D}', h, wf), None);
        assert_eq!(fonts.char_advance('\t', h, wf), None);
        assert_eq!(fonts.char_advance('\n', h, wf), None);
        assert_eq!(fonts.char_advance('A', 0.0, wf), None);
        assert_eq!(fonts.char_advance('A', f64::NAN, wf), None);
        // Either face alone is enough; no loaded face is no fonts.
        assert!(reg.text_fonts(("", "wide.shx")).is_some());
        assert!(reg.text_fonts(("", "")).is_none());
        assert!(reg.text_fonts(("missing.shx", "")).is_none());
        assert!(reg.text_fonts(("txt", "")).is_none());
    }

    #[test]
    fn hybrid_layout_requires_a_loaded_shx_face() {
        let reg = ShxFontRegistry::default();
        let layout = |name: &str| reg.layout_shx_hybrid("ABC", (name, ""), (2.0, 1.0), |_, h, _| h);
        assert!(layout("txt").is_none());
        assert!(layout("txt.ttf").is_none());
        assert!(layout("unknown.shx").is_none());
        assert!(layout("simplex.SHX").is_none());
    }

    #[test]
    fn test_decode_glyph_with_builtin_fallback() {
        let reg = ShxFontRegistry::default();
        let g = reg
            .decode_glyph_with_builtin("romans.shx", 'A', 2.0, 1.0)
            .expect("romans.shx should fall back to builtin");
        assert!(!g.polylines.is_empty());
        assert!(g.advance > 0.0);

        assert!(reg
            .decode_glyph_with_builtin("romans.shx", '中', 2.0, 1.0)
            .is_none());
        assert!(reg
            .decode_glyph_with_builtin("arial.ttf", 'A', 2.0, 1.0)
            .is_none());
    }

    #[test]
    fn test_rebar_glyph_geometry_classifier_authoritative_over_filename() {
        // Synthesize a rebar glyph (circle via opcode 0x0A octant full circle + vertical stem)
        // placed at codes 130..=132 inside a font with a generic filename "custom_gb.shx".
        let rebar_glyph: Vec<u8> = vec![
            0x00, // unifont no-name
            0x02, 0x08, 4, 2, // pen up, move to (4, 2)
            0x01, // pen down
            0x0A, 3, 0x00, // full octant circle r=3
            0x02, 0x08, 0, (-2i8) as u8, // move to bottom of stem
            0x01, 0x08, 0, 10, // vertical stem height 10
            0x02, 0x08, 6, 0,
            0x00,
        ];
        let bin_rebar = build_unifont_shx(
            "Custom Rebar",
            10,
            2,
            0,
            &[(130, &rebar_glyph), (131, &rebar_glyph), (132, &rebar_glyph)],
        );
        let f_rebar = ShxFont::parse("custom_gb", &bin_rebar).expect("parse custom rebar shx");
        assert!(f_rebar.is_rebar_font_by_glyph_geometry());

        // Synthesize a non-rebar font named "tssd_fake.shx" whose codes 130..=132 are simple short commas.
        let comma_glyph: Vec<u8> = vec![
            0x00, 0x01, 0x08, 1, 2, 0x02, 0x08, 3, 0, 0x00,
        ];
        let bin_plain = build_unifont_shx(
            "Plain Punctuation",
            10,
            2,
            0,
            &[(130, &comma_glyph), (131, &comma_glyph), (132, &comma_glyph)],
        );
        let f_plain = ShxFont::parse("tssd_fake", &bin_plain).expect("parse plain shx");
        assert!(!f_plain.is_rebar_font_by_glyph_geometry());

        let mut reg = ShxFontRegistry::default();
        reg.register_font(f_rebar);
        reg.register_font(f_plain);

        assert!(reg
            .get("custom_gb.shx")
            .is_some_and(ShxFont::is_rebar_font_by_glyph_geometry));
        assert!(reg
            .get("tssd_fake.shx")
            .is_some_and(|f| !f.is_rebar_font_by_glyph_geometry()));
        assert!(reg.get("tssdeng.shx").is_none());
    }

    #[test]
    fn configured_shx_dirs_split_platform_path_lists() {
        use std::path::PathBuf;
        if cfg!(windows) {
            assert_eq!(
                split_shx_dirs(std::ffi::OsStr::new(r"C:\CAD\Fonts; D:\cad fonts ;;")),
                vec![PathBuf::from(r"C:\CAD\Fonts"), PathBuf::from(r"D:\cad fonts")]
            );
        } else {
            assert_eq!(
                split_shx_dirs(std::ffi::OsStr::new(" /a/fonts :/b;/c ;; ")),
                vec![PathBuf::from("/a/fonts"), PathBuf::from("/b"), PathBuf::from("/c")]
            );
        }
    }

    #[test]
    fn autocad_font_dirs_lists_every_installed_release() {
        let root = tempfile::tempdir().unwrap();
        let autodesk = root.path().join("Autodesk");
        for name in ["AutoCAD 2021", "AutoCAD 2027", "AutoCAD LT 2026", "Revit 2027"] {
            std::fs::create_dir_all(autodesk.join(name).join("Fonts")).unwrap();
        }
        std::fs::create_dir_all(autodesk.join("AutoCAD 2019")).unwrap();
        assert_eq!(
            autocad_font_dirs(root.path()),
            vec![
                autodesk.join("AutoCAD LT 2026").join("Fonts"),
                autodesk.join("AutoCAD 2027").join("Fonts"),
                autodesk.join("AutoCAD 2021").join("Fonts"),
            ]
        );
        assert!(autocad_font_dirs(&root.path().join("missing")).is_empty());
    }

    fn registry_entry(key: &str, glyph_bytes: usize) -> CachedRegistry {
        let mut glyph = vec![0x10u8; glyph_bytes];
        glyph[0] = 0; // empty Unifont shape name
        let mut registry = ShxFontRegistry::default();
        for (name, bin) in [
            ("uni", build_unifont_shx("u", 10, 2, 0, &[(0x41, &glyph)])),
            ("big", build_bigfont_shx("b", 10, 2, 0, &[(0xB0A1, &glyph)])),
        ] {
            registry.register_font(ShxFont::parse(name, &bin).unwrap());
        }
        let bytes = registry.estimated_bytes();
        CachedRegistry { key: key.into(), bytes, registry: Arc::new(registry) }
    }

    #[test]
    fn shx_registry_cache_evicts_to_limits_and_keeps_borrowed_registries_usable() {
        const GLYPH: usize = 10_000;
        let size = registry_entry("size", GLYPH).bytes;
        // Both the native and the BigFont glyph payloads are charged, with modest overhead.
        assert!((2 * GLYPH..3 * GLYPH).contains(&size), "{size}");

        let keys = |cache: &[CachedRegistry]| cache.iter().map(|e| e.key.clone()).collect::<Vec<_>>();
        let limits = CacheLimits { max_entries: 3, max_bytes: 2 * size };
        let mut cache = Vec::new();
        let first = registry_entry("a", GLYPH);
        let borrowed = Arc::clone(&first.registry);
        drop(insert_registry(&mut cache, first, &limits));
        for key in ["b", "b", "c"] {
            drop(insert_registry(&mut cache, registry_entry(key, GLYPH), &limits));
            assert!(cache.iter().map(|e| e.bytes).sum::<usize>() <= limits.max_bytes);
        }
        assert_eq!(keys(&cache), ["b", "c"]);
        assert_eq!(Arc::strong_count(&borrowed), 1);
        assert!(borrowed.get("big.shx").is_some_and(|font| font.has_code(0xB0A1)));

        for key in ["d", "e", "f", "g"] {
            drop(insert_registry(&mut cache, registry_entry(key, 1), &limits));
            assert!(cache.len() <= limits.max_entries);
        }
        assert_eq!(keys(&cache), ["e", "f", "g"]);

        // The newest registry stays even under limits nothing can satisfy.
        let zero = CacheLimits { max_entries: 0, max_bytes: 0 };
        assert_eq!(insert_registry(&mut cache, registry_entry("h", GLYPH), &zero).len(), 3);
        assert_eq!(keys(&cache), ["h"]);
    }

    #[test]
    fn find_missing_shx_fonts_deduplicates_stem_and_prefers_lowercase_shx() {
        use acadrust::tables::TextStyle;
        let mut doc = CadDocument::new();
        let mut s1 = TextStyle::new("S1");
        s1.font_file = "SIMPLEX".to_string();
        s1.big_font_file = "GBCBIG".to_string();
        let mut s2 = TextStyle::new("S2");
        s2.font_file = "simplex.shx".to_string();
        s2.big_font_file = "gbcbig.shx".to_string();
        let mut s3 = TextStyle::new("S3");
        s3.font_file = "SIMPLEX.SHX".to_string();
        let _ = doc.text_styles.add(s1);
        let _ = doc.text_styles.add(s2);
        let _ = doc.text_styles.add(s3);

        let reg = ShxFontRegistry::default();
        let missing = find_missing_shx_fonts_with_registry(&doc, &reg);
        assert_eq!(missing, vec!["gbcbig.shx".to_string(), "simplex.shx".to_string()]);
    }
}

#[cfg(test)]
mod drawing_dir_registry_tests {
    use super::*;

    fn write_font(dir: &Path, name: &str) {
        fs::create_dir_all(dir).expect("create font dir");
        fs::write(dir.join(name), acadrust::render::acadrust_shx()).expect("write shx");
    }

    #[test]
    fn drawing_beside_shx_is_found_and_kept_per_drawing_directory() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("drawing_a");
        let b = tmp.path().join("drawing_b");
        let c = tmp.path().join("drawing_c");
        write_font(&a.join("Fonts"), "beside_a_only.shx");
        write_font(&b.join("shx"), "beside_b_only.shx");
        fs::create_dir_all(&c).expect("create c");
        let doc_a = a.join("a.dxf");
        let doc_b = b.join("b.dxf");
        let doc_c = c.join("c.dxf");

        let reg_a = cached_shx_registry_for_drawing(None, Some(&doc_a));
        assert!(reg_a.get("beside_a_only.shx").is_some(), "fonts/ beside drawing A");
        assert!(reg_a.get("beside_b_only").is_none());

        let reg_b = cached_shx_registry_for_drawing(None, Some(&doc_b));
        assert!(reg_b.get("beside_b_only").is_some(), "shx/ beside drawing B");
        assert!(
            reg_b.get("beside_a_only").is_none(),
            "drawing B must not reuse drawing A's cached registry"
        );

        // Cached hit returns the same registry for the same drawing directory.
        let reg_a2 = cached_shx_registry_for_drawing(None, Some(&a.join("other.dxf")));
        assert!(Arc::ptr_eq(&reg_a, &reg_a2));

        // A drawing without bundled SHX fonts keeps the plain registry behaviour.
        let reg_c = cached_shx_registry_for_drawing(None, Some(&doc_c));
        assert!(reg_c.get("beside_a_only").is_none());
        assert!(reg_c.get("beside_b_only").is_none());
        assert!(Arc::ptr_eq(&reg_c, &cached_shx_registry(None)));

        // Explicit --shx-dir still applies together with the drawing directory.
        let explicit = tmp.path().join("explicit");
        write_font(&explicit, "explicit_only.shx");
        let reg_ax = cached_shx_registry_for_drawing(Some(&explicit), Some(&doc_a));
        assert!(reg_ax.get("explicit_only").is_some());
        assert!(reg_ax.get("beside_a_only").is_some());

        // Overlay registries share the process base registry instead of duplicating all global entries.
        let global_reg = cached_shx_registry(None);
        assert!(Arc::ptr_eq(
            reg_a.parent.as_ref().expect("doc A overlay shares global parent"),
            &global_reg
        ));
        assert!(Arc::ptr_eq(
            reg_b.parent.as_ref().expect("doc B overlay shares global parent"),
            &global_reg
        ));
        assert!(Arc::ptr_eq(
            reg_ax.parent.as_ref().expect("explicit overlay shares global parent"),
            &global_reg
        ));
    }

    #[test]
    fn registry_indexes_paths_lazily_and_handles_corrupt_shadow_and_concurrency() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let hi = tmp.path().join("hi");
        let lo = tmp.path().join("lo");
        write_font(&hi, "used.shx");
        write_font(&hi, "untouched.shx");
        fs::write(hi.join("corrupt_only.shx"), b"not an shx binary").unwrap();
        fs::write(hi.join("shadowed.shx"), b"corrupt higher priority").unwrap();
        write_font(&lo, "shadowed.shx");
        write_font(&lo, "shared.shx");

        let reg = Arc::new(ShxFontRegistry::with_dirs([&hi, &lo]));
        assert!(reg.indexed_font_count() >= 5);
        assert_eq!(reg.loaded_font_count(), 0, "add_dir must not parse any SHX file eagerly");
        let cold_bytes = reg.estimated_bytes();

        // Only queried valid fonts materialize; untouched and corrupt entries stay unloaded.
        assert!(reg.get("used.shx").is_some());
        assert_eq!(reg.loaded_font_count(), 1);
        assert!(reg.estimated_bytes() > cold_bytes);
        assert!(reg.get("corrupt_only.shx").is_none());
        assert_eq!(reg.loaded_font_count(), 1);

        // Corrupt higher-priority file falls back cleanly to valid lower-priority file.
        assert!(reg.get("shadowed.shx").is_some());
        assert_eq!(reg.loaded_font_count(), 2);

        // Concurrent queries load shared.shx and account loaded_bytes exactly once.
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let ptrs: Vec<usize> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let r = Arc::clone(&reg);
                    let b = Arc::clone(&barrier);
                    s.spawn(move || {
                        b.wait();
                        let font = r.get("shared.shx").expect("shared font loads");
                        font as *const ShxFont as usize
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(ptrs.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(reg.loaded_font_count(), 3);
    }
}
