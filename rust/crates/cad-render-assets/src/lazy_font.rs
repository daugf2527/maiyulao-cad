//! Zero-copy, on-demand OpenType/TrueType/TTC font loader & rasterizer.
//!
//! Replaces eager `fontdue::Font::from_bytes` (which expands all ~65,535 CJK glyph
//! outlines upfront and inflates an 18.6 MiB `NotoSansCJK-Regular.ttc` to ~261 MiB
//! RSS) with zero-copy `ttf-parser` table queries + on-demand `tiny-skia` analytical
//! scanline rasterization. Also shares the backing `krilla::Data` (`Arc<[u8]>`) with
//! vector PDF export so the raw font bytes are only read and stored once.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use tiny_skia::{FillRule, Mask, PathBuilder, Transform};
use ttf_parser::{Face, GlyphId, OutlineBuilder, RawFace, RawFaceTables};
use yoke::{Yoke, Yokeable};

#[derive(Yokeable)]
struct OwnedFace<'a>(Face<'a>);

/// Rasterized / measured glyph bounding box & horizontal advance in pixels.
///
/// Sign conventions match `fontdue::Metrics`:
/// - `xmin`: left edge relative to pen origin (pixels, X right)
/// - `ymin`: bottom edge relative to baseline (pixels, Y UP; descenders are negative)
/// - `width`, `height`: bitmap dimensions in pixels (bitmap row 0 is top `ymin + height`)
/// - `advance_width`: horizontal pen advance in pixels
#[derive(Debug, Clone, Copy, Default)]
pub struct GlyphMetrics {
    pub xmin: i32,
    pub ymin: i32,
    pub width: usize,
    pub height: usize,
    pub advance_width: f32,
}

/// Zero-copy font handle backed by shared `Arc<Vec<u8>>` with a once-parsed `ttf_parser::Face`.
///
/// Constructing a `LazyFont` parses the OpenType/TrueType/TTC directory table once (~20 µs,
/// 0 bytes of glyph outline heap) and yokes the parsed `Face<'_>` directly to the backing
/// `Arc<Vec<u8>>` via `yoke::Yoke`. Every subsequent `lookup_glyph_index`, `advance_width`,
/// `metrics`, and `rasterize` call reads the pre-parsed tables in O(1) without re-parsing the
/// font header, and `krilla_data()` shares the exact same `Arc<Vec<u8>>` with zero copy.
pub struct LazyFont {
    yoked: Yoke<OwnedFace<'static>, Arc<Vec<u8>>>,
    face_index: u32,
    units_per_em: f32,
    pdf: std::sync::OnceLock<Option<krilla::text::Font>>,
}

const COLLECTION_MAGIC: &[u8] = b"ttcf";

fn is_unusable_font(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof)
}

/// Read exactly `len` bytes at `offset`. The buffer grows with the bytes that exist, so a
/// corrupt length cannot allocate more than the file holds.
fn read_at<R: Read + Seek>(source: &mut R, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    source.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    source.by_ref().take(len).read_to_end(&mut buf)?;
    if buf.len() as u64 != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(buf)
}

fn read_u32_at<R: Read + Seek>(source: &mut R, offset: u64) -> io::Result<u32> {
    let bytes = read_at(source, offset, 4)?;
    Ok(bytes.iter().fold(0, |value, byte| (value << 8) | u32::from(*byte)))
}

/// Whether face `face_index` maps `ch` to a real glyph; an error when that face is unusable.
fn probe_face<R: Read + Seek>(source: &mut R, face_index: u32, ch: char) -> io::Result<bool> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let start = if read_at(source, 0, 4)? == COLLECTION_MAGIC {
        if face_index >= read_u32_at(source, 8)? {
            return Err(invalid());
        }
        u64::from(read_u32_at(source, 12 + 4 * u64::from(face_index))?)
    } else if face_index == 0 {
        0
    } else {
        return Err(invalid());
    };

    let header = read_at(source, start, 12)?;
    if header.starts_with(COLLECTION_MAGIC) {
        return Err(invalid()); // a face inside a collection cannot be another collection
    }
    let table_count = u64::from(u16::from_be_bytes([header[4], header[5]]));
    let directory = read_at(source, start, 12 + 16 * table_count)?;
    let raw = RawFace::parse(&directory, 0).map_err(|_| invalid())?;

    let (mut head, mut hhea, mut maxp, mut cmap) = (None, None, None, None);
    for record in raw.table_records {
        let slot = match &record.tag.to_bytes() {
            b"head" => &mut head,
            b"hhea" => &mut hhea,
            b"maxp" => &mut maxp,
            b"cmap" => &mut cmap,
            _ => continue,
        };
        // As in `Face::parse`, a table outside the file counts as absent.
        *slot = match read_at(source, record.offset.into(), record.length.into()) {
            Ok(table) => Some(table),
            Err(e) if is_unusable_font(&e) => None,
            Err(e) => return Err(e),
        };
    }
    let face = Face::from_raw_tables(RawFaceTables {
        head: head.as_deref().unwrap_or_default(),
        hhea: hhea.as_deref().unwrap_or_default(),
        maxp: maxp.as_deref().unwrap_or_default(),
        cmap: cmap.as_deref(),
        ..Default::default()
    })
    .map_err(|_| invalid())?;
    Ok(face.glyph_index(ch).is_some_and(|gid| gid.0 != 0))
}

impl LazyFont {
    /// Construct from owned raw bytes, parsing the OpenType/TTC tables once.
    pub fn from_bytes(bytes: Vec<u8>, face_index: u32) -> Option<Self> {
        let cart = Arc::new(bytes);
        let (yoked, idx): (Yoke<OwnedFace<'static>, Arc<Vec<u8>>>, u32) =
            match Yoke::try_attach_to_cart(Arc::clone(&cart), |buf| {
                Face::parse(buf.as_slice(), face_index).map(OwnedFace)
            }) {
                Ok(y) => (y, face_index),
                Err(_) if face_index != 0 => {
                    let y = Yoke::try_attach_to_cart(cart, |buf| {
                        Face::parse(buf.as_slice(), 0).map(OwnedFace)
                    })
                    .ok()?;
                    (y, 0)
                }
                Err(_) => return None,
            };
        let upem = yoked.get().0.units_per_em();
        if upem == 0 {
            return None;
        }
        Some(Self {
            yoked,
            face_index: idx,
            units_per_em: upem as f32,
            pdf: std::sync::OnceLock::new(),
        })
    }

    /// Whether `data` parses as a font whose first face maps `ch` to a real glyph,
    /// without taking ownership of (or reading all of) the font bytes.
    pub fn bytes_map_char(data: &[u8], ch: char) -> bool {
        Self::bytes_map_char_at(data, 0, ch)
    }

    /// Whether `data` parses as a font whose `face_index` (falling back to face `0`
    /// only when `face_index` itself fails to parse) maps `ch` to a real glyph.
    pub fn bytes_map_char_at(data: &[u8], face_index: u32, ch: char) -> bool {
        Face::parse(data, face_index)
            .or_else(|_| if face_index != 0 { Face::parse(data, 0) } else { Err(ttf_parser::FaceParsingError::NoHeadTable) })
            .is_ok_and(|face| face.glyph_index(ch).is_some_and(|gid| gid.0 != 0))
    }

    /// Same answer as [`Self::bytes_map_char_at`] for a font file that is not in memory,
    /// reading only its table directory and the `head`, `hhea`, `maxp` and `cmap` tables.
    ///
    /// Content that is not a usable font, including a file that shrinks while it is being
    /// read, is `Ok(false)`. `Err` means the file could not be read, so nothing is known.
    pub fn reader_maps_char_at<R: Read + Seek>(
        source: &mut R,
        face_index: u32,
        ch: char,
    ) -> io::Result<bool> {
        let answer = match probe_face(source, face_index, ch) {
            Err(e) if face_index != 0 && is_unusable_font(&e) => probe_face(source, 0, ch),
            other => other,
        };
        match answer {
            Err(e) if is_unusable_font(&e) => Ok(false),
            other => other,
        }
    }

    /// Shared zero-copy backing bytes for `krilla::text::Font::new`.
    #[inline]
    pub fn krilla_data(&self) -> krilla::Data {
        krilla::Data::from(Arc::clone(self.yoked.backing_cart()))
    }

    #[inline]
    pub fn face_index(&self) -> u32 {
        self.face_index
    }

    /// Use the exact face and backing bytes that produced the glyph metrics.
    pub fn pdf_font(&self) -> Option<krilla::text::Font> {
        self.pdf
            .get_or_init(|| krilla::text::Font::new(self.krilla_data(), self.face_index()))
            .clone()
    }

    #[inline]
    fn face(&self) -> &Face<'_> {
        &self.yoked.get().0
    }

    /// Font cap-height divided by `unitsPerEm`, from `OS/2.sCapHeight` or flat-top uppercase
    /// glyphs (`H`, `E`, `F`, `I`, `L`, `T`) with zero vertical overshoot.
    pub fn cap_height_ratio(&self) -> Option<f64> {
        Self::face_cap_height_ratio(self.face())
    }

    /// Parse raw OpenType/TrueType font bytes and compute cap-height / `unitsPerEm`.
    pub fn cap_height_ratio_from_bytes(data: &[u8]) -> Option<f64> {
        Face::parse(data, 0).ok().and_then(|f| Self::face_cap_height_ratio(&f))
    }

    /// Exact horizontal ink span `(min_x, max_x)` of a single-line string at `cap_height`
    /// (`unitsPerEm` scaled by `cap_height / cap_height_ratio`) using `ttf-parser` outlines
    /// and horizontal advances. Returns `None` if `cap_height` is invalid, `cap_height_ratio`
    /// is unavailable, or any non-whitespace glyph is missing (`.notdef`), so callers never
    /// mistake fallback glyph metrics for the requested font.
    pub fn text_box_x_span(&self, text: &str, cap_height: f64) -> Option<(f64, f64)> {
        if !cap_height.is_finite() || cap_height <= 0.0 || text.is_empty() {
            return None;
        }
        let ratio = self.cap_height_ratio()?;
        let face = self.face();
        let upem = f64::from(face.units_per_em());
        let scale = cap_height / (ratio * upem);
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let mut pen_x = 0.0_f64;
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for ch in text.chars() {
            let gid = face.glyph_index(ch).filter(|g| g.0 != 0)?;
            if let Some(bb) = face.glyph_bounding_box(gid) {
                min_x = min_x.min(pen_x + f64::from(bb.x_min));
                max_x = max_x.max(pen_x + f64::from(bb.x_max));
            }
            pen_x += f64::from(face.glyph_hor_advance(gid).unwrap_or(0));
        }
        if min_x.is_finite() && max_x.is_finite() {
            let (lo, hi) = (min_x * scale, max_x * scale);
            (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
        } else {
            let w = pen_x * scale;
            w.is_finite().then_some((0.0, w))
        }
    }

    fn face_cap_height_ratio(face: &Face<'_>) -> Option<f64> {
        let upem = f64::from(face.units_per_em());
        if !upem.is_finite() || upem <= 0.0 {
            return None;
        }
        if let Some(r) = face
            .capital_height()
            .filter(|&h| h > 0)
            .map(|h| f64::from(h) / upem)
            .filter(|r| (0.45..=0.95).contains(r))
        {
            return Some(r);
        }
        for ch in ['H', 'E', 'F', 'I', 'L', 'T'] {
            let Some(gid) = face.glyph_index(ch).filter(|g| g.0 != 0) else {
                continue;
            };
            let Some(bb) = face.glyph_bounding_box(gid) else {
                continue;
            };
            let r = f64::from(bb.y_max) / upem;
            if r.is_finite() && (0.45..=0.95).contains(&r) {
                return Some(r);
            }
        }
        None
    }

    /// Look up the glyph index for `ch` (`0` means missing / `.notdef`).
    #[inline]
    pub fn lookup_glyph_index(&self, ch: char) -> u16 {
        self.face().glyph_index(ch).map(|gid| gid.0).unwrap_or(0)
    }

    /// Fast O(1) horizontal advance width in pixels without computing glyph outlines.
    #[inline]
    pub fn advance_width(&self, ch: char, px: f32) -> f32 {
        if !px.is_finite() || px <= 0.0 {
            return 0.0;
        }
        let px = px.clamp(0.5, 256.0);
        let face = self.face();
        let gid = face.glyph_index(ch).unwrap_or(GlyphId(0));
        let scale = px / self.units_per_em;
        face.glyph_hor_advance(gid)
            .map(|a| (a as f32) * scale)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0)
    }

    /// Measure glyph advance & tight pixel bounding box without allocating a bitmap.
    pub fn metrics(&self, ch: char, px: f32) -> GlyphMetrics {
        if !px.is_finite() || px <= 0.0 {
            return GlyphMetrics::default();
        }
        let px = px.clamp(0.5, 256.0);
        let face = self.face();
        let gid = face.glyph_index(ch).unwrap_or(GlyphId(0));
        let scale = px / self.units_per_em;
        let advance_width = face
            .glyph_hor_advance(gid)
            .map(|a| (a as f32) * scale)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);

        let Some(bb) = face.glyph_bounding_box(gid) else {
            return GlyphMetrics {
                advance_width,
                ..GlyphMetrics::default()
            };
        };
        let xmin = ((bb.x_min as f32) * scale).floor() as i32;
        let ymin = ((bb.y_min as f32) * scale).floor() as i32;
        let xmax = ((bb.x_max as f32) * scale).ceil() as i32;
        let ymax = ((bb.y_max as f32) * scale).ceil() as i32;
        let width = (xmax - xmin).clamp(0, 512) as usize;
        let height = (ymax - ymin).clamp(0, 512) as usize;
        GlyphMetrics {
            xmin,
            ymin,
            width,
            height,
            advance_width,
        }
    }

    /// Lazily outline & anti-alias rasterize a single glyph to an 8-bit alpha coverage bitmap.
    pub fn rasterize(&self, ch: char, px: f32) -> (GlyphMetrics, Vec<u8>) {
        if !px.is_finite() || px <= 0.0 {
            return (GlyphMetrics::default(), Vec::new());
        }
        let px = px.clamp(0.5, 256.0);
        let face = self.face();
        let gid = face.glyph_index(ch).unwrap_or(GlyphId(0));
        let scale = px / self.units_per_em;
        let advance_width = face
            .glyph_hor_advance(gid)
            .map(|a| (a as f32) * scale)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);

        let mut builder = ScaledPathBuilder {
            pb: PathBuilder::new(),
            scale,
        };
        if face.outline_glyph(gid, &mut builder).is_none() {
            return (
                GlyphMetrics {
                    advance_width,
                    ..GlyphMetrics::default()
                },
                Vec::new(),
            );
        }
        let Some(path) = builder.pb.finish() else {
            return (
                GlyphMetrics {
                    advance_width,
                    ..GlyphMetrics::default()
                },
                Vec::new(),
            );
        };
        let bounds = path.bounds();
        if !bounds.left().is_finite()
            || !bounds.right().is_finite()
            || !bounds.top().is_finite()
            || !bounds.bottom().is_finite()
        {
            return (
                GlyphMetrics {
                    advance_width,
                    ..GlyphMetrics::default()
                },
                Vec::new(),
            );
        }
        // `path` coordinates are scaled font units (Y-UP):
        // `bounds.top()` is min Y (bottom of glyph), `bounds.bottom()` is max Y (top of glyph).
        let xmin = bounds.left().floor() as i32;
        let ymin = bounds.top().floor() as i32;
        let xmax = bounds.right().ceil() as i32;
        let ymax = bounds.bottom().ceil() as i32;
        let w = (xmax - xmin).clamp(0, 512) as u32;
        let h = (ymax - ymin).clamp(0, 512) as u32;
        if w == 0 || h == 0 {
            return (
                GlyphMetrics {
                    advance_width,
                    ..GlyphMetrics::default()
                },
                Vec::new(),
            );
        }
        let Some(mut mask) = Mask::new(w, h) else {
            return (
                GlyphMetrics {
                    advance_width,
                    ..GlyphMetrics::default()
                },
                Vec::new(),
            );
        };
        // Map font Y-UP `(fx, fy)` -> bitmap Y-DOWN `(fx - xmin, ymax - fy)`.
        let xf = Transform::from_row(1.0, 0.0, 0.0, -1.0, -(xmin as f32), ymax as f32);
        mask.fill_path(&path, FillRule::Winding, true, xf);
        let metrics = GlyphMetrics {
            xmin,
            ymin,
            width: w as usize,
            height: h as usize,
            advance_width,
        };
        (metrics, mask.data().to_vec())
    }
}

struct ScaledPathBuilder {
    pb: PathBuilder,
    scale: f32,
}

impl OutlineBuilder for ScaledPathBuilder {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(x * self.scale, y * self.scale);
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(x * self.scale, y * self.scale);
    }

    #[inline]
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.pb.quad_to(
            x1 * self.scale,
            y1 * self.scale,
            x * self.scale,
            y * self.scale,
        );
    }

    #[inline]
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.pb.cubic_to(
            x1 * self.scale,
            y1 * self.scale,
            x2 * self.scale,
            y2 * self.scale,
            x * self.scale,
            y * self.scale,
        );
    }

    #[inline]
    fn close(&mut self) {
        self.pb.close();
    }
}
