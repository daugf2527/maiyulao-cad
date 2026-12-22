//! Native pure-Rust AutoCAD `.shx` binary vector font decoder and text layout engine.
//!
//! Supports all three official AutoCAD `.shx` binary formats:
//! - **Shapes 1.0 / 1.1** (`AutoCAD-86 shapes 1.0\r\n\x1a` / `1.1`)
//! - **Unifont 1.0** (`AutoCAD-86 unifont 1.0\r\n\x1a`)
//! - **BigFont 1.0** (`AutoCAD-86 bigfont 1.0\r\n\x1a` — GB2312/GBK/GB18030 CJK double-byte fonts)

use acadrust::{CadDocument, EntityType, TextStyle};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::{FRAC_PI_4, PI};
use std::fs;
pub mod builtin_shx;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_SUBSHAPE_DEPTH: usize = 8;
const ARC_CIRCLE_SPAN: f64 = PI / 18.0; // 10-degree tessellation step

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

/// Decoded vector strokes and horizontal advance for a single glyph in target font units.
#[derive(Debug, Clone, PartialEq)]
pub struct ShxGlyphStrokes {
    pub polylines: Vec<Vec<(f64, f64)>>,
    pub advance: f64,
}

/// Parsed AutoCAD `.shx` vector font or shape file.
///
/// Shapes 1.0/1.1 and Unifont 1.0 are parsed and stroke-evaluated natively by
/// `acadrust::shx::ShxFont` (upstream engine); BigFont 1.0 retains the verified
/// Autodesk 4-byte escape-range container reader for CJK GBK/Big5/Shift-JIS fonts.
#[derive(Debug, Clone)]
pub struct ShxFont {
    pub name: String,
    pub kind: ShxFontKind,
    pub above: f64,
    pub below: f64,
    pub is_bigfont: bool,
    pub is_extended: bool,
    pub vertical_dual_mode: bool,
    pub info: String,
    has_header_shape0: bool,
    /// Native upstream `acadrust::shx::ShxFont` backing Shapes 1.0/1.1 & Unifont 1.0.
    native: Option<acadrust::shx::ShxFont>,
    /// Raw BigFont glyph bytecode definitions (only populated when `is_bigfont == true`).
    glyphs: HashMap<u16, Vec<u8>>,
    names: HashMap<String, u16>,
    /// File-level uniform BigFont record-prefix byte pair `[prefix, 0x00]`
    /// (e.g. HZTXT.SHX: all 7023 glyph records start with `30 00`). Stripped
    /// before bytecode interpretation; the horizontal advance still comes from
    /// the interpreter's own cursor / subshape-2 cell-advance mechanism, NOT
    /// from the prefix byte (verified against real HZTXT.SHX: glyph strokes span
    /// ~107 font units while the prefix byte reads 48).
    /// Detected only when the font's glyph records unanimously share the same
    /// first byte followed by 0x00 — never guessed per-glyph, so a 1-stroke
    /// glyph beginning `[vector, 0x00]` in a non-uniform font can never be
    /// misclassified.
    bigfont_width_header: Option<u8>,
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
        let name = name.into();
        let (kind, body_offset) = parse_shx_header(bytes)?;
        match kind {
            ShxFontKind::Shapes | ShxFontKind::Unifont => {
                let native = acadrust::shx::ShxFont::parse(bytes)
                    .map_err(|e| format!("acadrust::shx parse failed: {e:?}"))?;
                let mut above = 8.0f64;
                let mut below = 2.0f64;
                let mut info_str = String::new();
                let has_header_shape0 = native.info().is_some() || kind == ShxFontKind::Unifont;
                if let Some(fi) = native.info() {
                    info_str = fi.name.clone();
                    if fi.above > 0 {
                        above = fi.above as f64;
                    }
                    below = fi.below as f64;
                }
                let mut names = HashMap::new();
                for g in native.glyphs() {
                    if let Ok(code16) = u16::try_from(g.code) {
                        if !g.name.is_empty() {
                            names.insert(g.name_lossy().to_ascii_uppercase(), code16);
                        }
                    }
                }
                Ok(ShxFont {
                    name,
                    kind,
                    above,
                    below,
                    is_bigfont: false,
                    is_extended: false,
                    vertical_dual_mode: false,
                    info: info_str,
                    has_header_shape0,
                    native: Some(native),
                    glyphs: HashMap::new(),
                    names,
                    bigfont_width_header: None,
                })
            }
            ShxFontKind::Bigfont => parse_bigfont_body(name, bytes, body_offset),
        }
    }

    /// Hard per-file byte limit (32 MiB) when loading untrusted `.shx` files from disk.
    const MAX_SHX_FILE_BYTES: u64 = 32 * 1024 * 1024;

    /// Load and parse an AutoCAD `.shx` file from disk.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let meta = fs::metadata(path)
            .map_err(|e| format!("Failed to stat SHX file '{}': {e}", path.display()))?;
        if meta.len() > Self::MAX_SHX_FILE_BYTES {
            return Err(format!(
                "SHX file '{}' exceeds 32 MiB safety limit ({} bytes)",
                path.display(),
                meta.len()
            ));
        }
        let bytes = fs::read(path)
            .map_err(|e| format!("Failed to read SHX file '{}': {e}", path.display()))?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        Self::parse(name, &bytes)
    }

    /// Number of glyph/shape entries indexed in this font.
    pub fn glyph_count(&self) -> usize {
        if let Some(ref native) = self.native {
            native.glyphs().count()
        } else {
            self.glyphs.len()
        }
    }

    /// Check whether a raw shape/character code is present.
    pub fn has_code(&self, code: u16) -> bool {
        if let Some(ref native) = self.native {
            native.glyph(code as u32).is_some()
        } else {
            self.glyphs.contains_key(&code)
        }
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
                return self.glyphs.contains_key(&code).then_some(code);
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
                if self.glyphs.contains_key(&code) {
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

    /// Map a Unicode scalar `char` to the native 16-bit glyph code in this font.
    pub fn encode_char(&self, ch: char) -> Option<u16> {
        self.encode_char_with_encoding(ch, encoding_rs::GB18030)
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
        let wf = if width_factor.is_finite() && width_factor > 0.05 {
            width_factor
        } else {
            1.0
        };
        let raw_strokes = if let Some(ref native) = self.native {
            let ns = native.strokes(code as u32, false).ok()?;
            if ns.stopped.is_some() && ns.strokes.is_empty() {
                return None;
            }
            convert_acadrust_shx_strokes(ns, self.above)
        } else {
            let raw = self.glyphs.get(&code)?;
            let bytecode = self.prepare_glyph_bytecode(code, raw);
            self.interpret_bigfont_bytecode(bytecode, false, 0)
        };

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

    fn prepare_glyph_bytecode<'a>(&self, code: u16, data: &'a [u8]) -> &'a [u8] {
        if self.is_bigfont && code > 0xFF && data.len() >= 2 {
            let hi = (code >> 8) as u8;
            let lo = (code & 0xFF) as u8;
            if data[0] == hi && data[1] == lo {
                let mut start = 2;
                if data.get(start) == Some(&0) {
                    start += 1;
                }
                return &data[start..];
            }
            if let Some(w) = self.bigfont_width_header {
                if data.len() > 2 && data[0] == w && data[1] == 0 {
                    return &data[2..];
                }
            }
        }
        if self.is_bigfont && code <= 0xFF && data.len() > 2 {
            if let Some(w) = self.bigfont_width_header {
                if data[0] == w && data[1] == 0 {
                    return &data[2..];
                }
            }
        }
        data
    }

    fn interpret_bigfont_bytecode(
        &self,
        data: &[u8],
        initial_pen_down: bool,
        depth: usize,
    ) -> ShxGlyphStrokes {
        let mut st = InterpState::new(initial_pen_down);
        let mut i = 0usize;
        while i < data.len() {
            let cb = data[i];
            if cb <= 0x0F {
                i = self.exec_special(cb, data, i, &mut st, depth);
            } else {
                st.pending_terminal_advance = false;
                let len = ((cb & 0xF0) >> 4) as f64;
                let dir = cb & 0x0F;
                let (vx, vy) = compass_direction_vec(dir);
                st.cur_x += vx * len * st.scale;
                st.cur_y += vy * len * st.scale;
                st.push_cur_if_pen_down();
            }
            i += 1;
        }
        st.finalize_advance();
        st.finish(self.above)
    }

    fn exec_special(
        &self,
        cmd: u8,
        data: &[u8],
        index: usize,
        st: &mut InterpState,
        depth: usize,
    ) -> usize {
        let mut i = index;
        match cmd {
            0x00 => {
                // End of shape definition
                st.finalize_advance();
                st.flush_polyline();
                st.pen_down = false;
                return data.len(); // terminate loop cleanly
            }
            0x01 => {
                // Pen down
                st.pending_terminal_advance = false;
                if !st.pen_down {
                    st.current_polyline.push((st.cur_x, st.cur_y));
                    st.pen_down = true;
                }
            }
            0x02 => {
                // Pen up
                st.pen_down = false;
                st.flush_polyline();
            }
            0x03 => {
                // Divide vector lengths by next byte
                st.pending_terminal_advance = false;
                if i + 1 < data.len() {
                    i += 1;
                    let denom = data[i] as f64;
                    if denom > 0.0 {
                        st.scale /= denom;
                    }
                }
            }
            0x04 => {
                // Multiply vector lengths by next byte
                st.pending_terminal_advance = false;
                if i + 1 < data.len() {
                    i += 1;
                    let factor = data[i] as f64;
                    if factor > 0.0 {
                        st.scale *= factor;
                    }
                }
            }
            0x05 => {
                // Push current location onto stack (max 4 entries in AutoCAD, allow up to 16 safely)
                st.pending_terminal_advance = false;
                if st.stack.len() < 16 {
                    st.stack.push((st.cur_x, st.cur_y));
                }
            }
            0x06 => {
                // Pop current location from stack
                st.pending_terminal_advance = false;
                if let Some((px, py)) = st.stack.pop() {
                    st.cur_x = px;
                    st.cur_y = py;
                    st.flush_polyline();
                    if st.pen_down {
                        st.current_polyline.push((st.cur_x, st.cur_y));
                    }
                }
            }
            0x07 => {
                // Draw subshape
                st.pending_terminal_advance = false;
                i = self.exec_subshape(data, i, st, depth);
            }
            0x08 => {
                // Single X-Y signed displacement
                if i + 2 < data.len() {
                    let dx = (data[i + 1] as i8) as f64 * st.scale;
                    let dy = (data[i + 2] as i8) as f64 * st.scale;
                    i += 2;
                    st.cur_x += dx;
                    st.cur_y += dy;
                    if st.pen_down {
                        st.current_polyline.push((st.cur_x, st.cur_y));
                    } else {
                        st.pending_terminal_advance = true;
                    }
                } else {
                    i = data.len();
                }
            }
            0x09 => {
                // Multiple X-Y displacements terminated by (0, 0)
                while i + 2 < data.len() {
                    let dx_raw = data[i + 1] as i8;
                    let dy_raw = data[i + 2] as i8;
                    i += 2;
                    if dx_raw == 0 && dy_raw == 0 {
                        break;
                    }
                    st.cur_x += (dx_raw as f64) * st.scale;
                    st.cur_y += (dy_raw as f64) * st.scale;
                    if st.pen_down {
                        st.current_polyline.push((st.cur_x, st.cur_y));
                    } else {
                        st.pending_terminal_advance = true;
                    }
                }
            }
            0x0A => {
                // Octant arc: (radius: u8, octant_spec: i8)
                st.pending_terminal_advance = false;
                if i + 2 < data.len() {
                    let radius = (data[i + 1] as f64) * st.scale;
                    let flag = data[i + 2] as i8;
                    i += 2;
                    let start_oct = ((flag as u8 & 0x70) >> 4) as f64;
                    let count_raw = (flag as u8 & 0x07) as usize;
                    let oct_count = if count_raw == 0 { 8 } else { count_raw };
                    let is_cw = flag < 0;

                    let start_ang = start_oct * FRAC_PI_4;
                    let span = (oct_count as f64) * FRAC_PI_4;
                    let end_ang = if is_cw {
                        start_ang - span
                    } else {
                        start_ang + span
                    };
                    let cx = st.cur_x - radius * start_ang.cos();
                    let cy = st.cur_y - radius * start_ang.sin();
                    let pts = tessellate_arc(cx, cy, radius, start_ang, end_ang, is_cw);
                    if st.pen_down && !pts.is_empty() {
                        if !st.current_polyline.is_empty() {
                            st.current_polyline.pop();
                        }
                        st.current_polyline.extend_from_slice(&pts);
                    }
                    if let Some(&(ex, ey)) = pts.last() {
                        st.cur_x = ex;
                        st.cur_y = ey;
                    }
                } else {
                    i = data.len();
                }
            }
            0x0B => {
                // Fractional arc: (start_off, end_off, high_r, low_r, octant_spec)
                st.pending_terminal_advance = false;
                if i + 5 < data.len() {
                    let start_off = data[i + 1] as f64;
                    let end_off = data[i + 2] as f64;
                    let hr = data[i + 3] as f64;
                    let lr = data[i + 4] as f64;
                    let flag = data[i + 5] as i8;
                    i += 5;

                    let radius = (hr * 256.0 + lr) * st.scale;
                    let n1 = ((flag as u8 & 0x70) >> 4) as f64;
                    let mut n2 = (flag as u8 & 0x07) as i32;
                    if n2 == 0 {
                        n2 = 8;
                    }
                    if end_off != 0.0 {
                        n2 -= 1;
                    }
                    let is_cw = flag < 0;
                    let sign = if is_cw { -1.0 } else { 1.0 };
                    let start_ang = FRAC_PI_4 * n1 + (FRAC_PI_4 * start_off / 256.0) * sign;
                    let end_ang =
                        FRAC_PI_4 * n1 + (FRAC_PI_4 * (n2 as f64) + FRAC_PI_4 * end_off / 256.0) * sign;

                    let cx = st.cur_x - radius * start_ang.cos();
                    let cy = st.cur_y - radius * start_ang.sin();
                    let pts = tessellate_arc(cx, cy, radius, start_ang, end_ang, is_cw);
                    if st.pen_down && !pts.is_empty() {
                        if !st.current_polyline.is_empty() {
                            st.current_polyline.pop();
                        }
                        st.current_polyline.extend_from_slice(&pts);
                    }
                    if let Some(&(ex, ey)) = pts.last() {
                        st.cur_x = ex;
                        st.cur_y = ey;
                    }
                } else {
                    i = data.len();
                }
            }
            0x0C => {
                // Single bulge arc: (dx: i8, dy: i8, bulge: i8)
                st.pending_terminal_advance = false;
                if i + 3 < data.len() {
                    let dx = (data[i + 1] as i8) as f64 * st.scale;
                    let dy = (data[i + 2] as i8) as f64 * st.scale;
                    let bulge_raw = (data[i + 3] as i8).max(-127);
                    i += 3;
                    apply_bulge_segment(st, dx, dy, (bulge_raw as f64) / 127.0);
                } else {
                    i = data.len();
                }
            }
            0x0D => {
                // Multiple bulge arcs terminated by (0, 0)
                st.pending_terminal_advance = false;
                while i + 2 < data.len() {
                    let dx_raw = data[i + 1] as i8;
                    let dy_raw = data[i + 2] as i8;
                    if dx_raw == 0 && dy_raw == 0 {
                        i += 2;
                        break;
                    }
                    if i + 3 >= data.len() {
                        i = data.len();
                        break;
                    }
                    let bulge_raw = (data[i + 3] as i8).max(-127);
                    i += 3;
                    let dx = (dx_raw as f64) * st.scale;
                    let dy = (dy_raw as f64) * st.scale;
                    apply_bulge_segment(st, dx, dy, (bulge_raw as f64) / 127.0);
                }
            }
            0x0E => {
                // Vertical-only next command flag: skip next command in horizontal mode
                st.pending_terminal_advance = false;
                if !self.vertical_dual_mode && i + 1 < data.len() {
                    i = self.skip_bigfont_command(data, i + 1);
                }
            }
            _ => {}
        }
        i
    }

    fn exec_subshape(
        &self,
        data: &[u8],
        index: usize,
        st: &mut InterpState,
        depth: usize,
    ) -> usize {
        let mut i = index;
        st.flush_polyline();

        if i + 1 >= data.len() {
            return data.len();
        }
        i += 1;
        if self.vertical_dual_mode && data[i] == 0x8E {
            return i;
        }
        if self.vertical_dual_mode && data[i] == 0x8F {
            return (i + 1).min(data.len().saturating_sub(1));
        }
        let mut ox = st.cur_x;
        let mut oy = st.cur_y;
        let mut sub_w = st.scale * self.above;
        let mut sub_h = sub_w;
        let first = data[i] as u16;
        let sub_code = if first == 0 {
            // Extended BigFont primitive: 7, 0, code_hi, code_lo, ox, oy, [w], h
            let needed = if self.is_extended { 6 } else { 5 };
            if i + needed >= data.len() {
                return data.len();
            }
            let code = ((data[i + 1] as u16) << 8) | (data[i + 2] as u16);
            ox = ((data[i + 3] as i8) as f64) * st.scale;
            oy = ((data[i + 4] as i8) as f64) * st.scale;
            if self.is_extended {
                sub_w = (data[i + 5] as f64) * st.scale;
                sub_h = (data[i + 6] as f64) * st.scale;
                i += 6;
            } else {
                sub_h = (data[i + 5] as f64) * st.scale;
                sub_w = sub_h;
                i += 5;
            }
            code
        } else {
            first
        };

        if sub_code == 0 || depth >= MAX_SUBSHAPE_DEPTH {
            return i;
        }
        let Some(sub_raw) = self.glyphs.get(&sub_code) else {
            return i;
        };
        let sub_bytes = self.prepare_glyph_bytecode(sub_code, sub_raw);
        let sub = self.interpret_bigfont_bytecode(sub_bytes, false, depth + 1);
        let (min_x, min_y, max_x, max_y) = polylines_bbox(&sub.polylines);
        let bw = (max_x - min_x).max(0.0);
        let bh = (max_y - min_y).max(0.0);
        let sx = if bw > 1e-9 { sub_w / bw } else { st.scale };
        let sy = if bh > 1e-9 { sub_h / bh } else { st.scale };
        let base_x = if bw > 1e-9 { min_x } else { 0.0 };
        let base_y = if bh > 1e-9 { min_y } else { 0.0 };

        for pl in sub.polylines {
            if pl.len() >= 2 {
                st.polylines.push(
                    pl.into_iter()
                        .map(|(px, py)| (ox + (px - base_x) * sx, oy + (py - base_y) * sy))
                        .collect(),
                );
            }
        }
        // BigFont code #2 is the horizontal cell advance marker in hztxt/gbcbig.
        if sub_code == 2 {
            let cell_adv = sub.advance * sx;
            if cell_adv > st.cur_x {
                st.cur_x = cell_adv;
            }
            st.has_explicit_advance = true;
        }
        st.current_polyline.clear();
        i
    }

    fn skip_bigfont_command(&self, data: &[u8], index: usize) -> usize {
        if index >= data.len() {
            return index;
        }
        let cb = data[index];
        match cb {
            0x00 | 0x01 | 0x02 | 0x05 | 0x06 | 0x0E => index,
            0x03 | 0x04 => (index + 1).min(data.len().saturating_sub(1)),
            0x07 => {
                let next = index + 1;
                if next >= data.len() {
                    return data.len().saturating_sub(1);
                }
                if self.vertical_dual_mode && data[next] == 0x8E {
                    return next;
                }
                if self.vertical_dual_mode && data[next] == 0x8F {
                    return (next + 1).min(data.len().saturating_sub(1));
                }
                if data[next] == 0 {
                    let extra = if self.is_extended { 6 } else { 5 };
                    (next + extra).min(data.len().saturating_sub(1))
                } else {
                    next
                }
            }
            0x08 => (index + 2).min(data.len().saturating_sub(1)),
            0x09 => {
                let mut i = index;
                while i + 2 < data.len() {
                    let x = data[i + 1];
                    let y = data[i + 2];
                    i += 2;
                    if x == 0 && y == 0 {
                        break;
                    }
                }
                i
            }
            0x0A => (index + 2).min(data.len().saturating_sub(1)),
            0x0B => (index + 5).min(data.len().saturating_sub(1)),
            0x0C => (index + 3).min(data.len().saturating_sub(1)),
            0x0D => {
                let mut i = index;
                while i + 2 < data.len() {
                    let x = data[i + 1];
                    let y = data[i + 2];
                    if x == 0 && y == 0 {
                        i += 2;
                        break;
                    }
                    if i + 3 >= data.len() {
                        return data.len().saturating_sub(1);
                    }
                    i += 3;
                }
                i
            }
            _ => index,
        }
    }
}

struct InterpState {
    cur_x: f64,
    cur_y: f64,
    scale: f64,
    pen_down: bool,
    current_polyline: Vec<(f64, f64)>,
    polylines: Vec<Vec<(f64, f64)>>,
    stack: Vec<(f64, f64)>,
    has_explicit_advance: bool,
    pending_terminal_advance: bool,
}

impl InterpState {
    fn new(initial_pen_down: bool) -> Self {
        let mut current_polyline = Vec::new();
        if initial_pen_down {
            current_polyline.push((0.0, 0.0));
        }
        Self {
            cur_x: 0.0,
            cur_y: 0.0,
            scale: 1.0,
            pen_down: initial_pen_down,
            current_polyline,
            polylines: Vec::new(),
            stack: Vec::new(),
            has_explicit_advance: false,
            pending_terminal_advance: false,
        }
    }

    fn push_cur_if_pen_down(&mut self) {
        if self.pen_down {
            self.current_polyline.push((self.cur_x, self.cur_y));
        }
    }

    fn flush_polyline(&mut self) {
        if self.current_polyline.len() >= 2 {
            self.polylines.push(std::mem::take(&mut self.current_polyline));
        } else {
            self.current_polyline.clear();
        }
    }

    fn has_ink(&self) -> bool {
        self.current_polyline.len() >= 2 || self.polylines.iter().any(|pl| pl.len() >= 2)
    }

    fn finalize_advance(&mut self) {
        if !self.pending_terminal_advance {
            return;
        }
        if self.cur_x.abs() > 1e-6 || !self.has_ink() {
            self.has_explicit_advance = true;
        }
    }

    fn finish(mut self, above: f64) -> ShxGlyphStrokes {
        self.flush_polyline();
        let (_, _, max_x, _) = polylines_bbox(&self.polylines);
        let advance = if self.has_explicit_advance || self.cur_x > 1e-6 {
            self.cur_x.max(0.0)
        } else if !self.polylines.is_empty() && max_x > 0.0 {
            max_x + 0.2 * above.max(1.0)
        } else {
            0.5 * above.max(1.0)
        };
        ShxGlyphStrokes {
            polylines: self.polylines,
            advance,
        }
    }
}

/// AutoCAD 16-direction octant-box unit vector table (`dir = 0..15`).
fn compass_direction_vec(dir: u8) -> (f64, f64) {
    match dir & 0x0F {
        0 => (1.0, 0.0),
        1 => (1.0, 0.5),
        2 => (1.0, 1.0),
        3 => (0.5, 1.0),
        4 => (0.0, 1.0),
        5 => (-0.5, 1.0),
        6 => (-1.0, 1.0),
        7 => (-1.0, 0.5),
        8 => (-1.0, 0.0),
        9 => (-1.0, -0.5),
        10 => (-1.0, -1.0),
        11 => (-0.5, -1.0),
        12 => (0.0, -1.0),
        13 => (0.5, -1.0),
        14 => (1.0, -1.0),
        _ => (1.0, -0.5),
    }
}

fn tessellate_arc(
    cx: f64,
    cy: f64,
    radius: f64,
    start_ang: f64,
    end_ang: f64,
    is_cw: bool,
) -> Vec<(f64, f64)> {
    let start_pt = (cx + radius * start_ang.cos(), cy + radius * start_ang.sin());
    let end_pt = (cx + radius * end_ang.cos(), cy + radius * end_ang.sin());
    if radius.abs() < 1e-9 {
        return vec![start_pt, end_pt];
    }
    let included = (end_ang - start_ang).abs();
    let num_segs = ((included / ARC_CIRCLE_SPAN).floor() as usize).max(1);
    let mut pts = Vec::with_capacity(num_segs + 1);
    pts.push(start_pt);
    for s in 1..num_segs {
        let t = (s as f64) / (num_segs as f64);
        let ang = if is_cw {
            start_ang - t * included
        } else {
            start_ang + t * included
        };
        pts.push((cx + radius * ang.cos(), cy + radius * ang.sin()));
    }
    pts.push(end_pt);
    pts
}

fn apply_bulge_segment(st: &mut InterpState, dx: f64, dy: f64, bulge_raw: f64) {
    let bulge = bulge_raw.clamp(-1.0, 1.0);
    let sx = st.cur_x;
    let sy = st.cur_y;
    let ex = sx + dx;
    let ey = sy + dy;
    st.cur_x = ex;
    st.cur_y = ey;

    if !st.pen_down {
        return;
    }
    if bulge.abs() < 1e-6 {
        st.current_polyline.push((ex, ey));
        return;
    }

    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        return;
    }
    let is_cw = bulge < 0.0;
    let theta = 4.0 * bulge.abs().atan();
    let half_sin = (theta / 2.0).sin();
    if half_sin.abs() < 1e-9 {
        st.current_polyline.push((ex, ey));
        return;
    }
    let radius = chord / (2.0 * half_sin);
    let mid_x = sx + 0.5 * dx;
    let mid_y = sy + 0.5 * dy;
    let nx = -dy / chord;
    let ny = dx / chord;
    let offset = (radius * (theta / 2.0).cos()).abs();
    let (cx, cy) = if is_cw {
        (mid_x - nx * offset, mid_y - ny * offset)
    } else {
        (mid_x + nx * offset, mid_y + ny * offset)
    };

    let start_ang = (sy - cy).atan2(sx - cx);
    let mut end_ang = (ey - cy).atan2(ex - cx);
    if is_cw {
        if end_ang >= start_ang {
            end_ang -= 2.0 * PI;
        }
    } else if end_ang <= start_ang {
        end_ang += 2.0 * PI;
    }
    let pts = tessellate_arc(cx, cy, radius, start_ang, end_ang, is_cw);
    if pts.len() > 1 {
        st.current_polyline.extend_from_slice(&pts[1..]);
    }
}

fn polylines_bbox(polylines: &[Vec<(f64, f64)>]) -> (f64, f64, f64, f64) {
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for pl in polylines {
        for &(x, y) in pl {
            xmin = xmin.min(x);
            ymin = ymin.min(y);
            xmax = xmax.max(x);
            ymax = ymax.max(y);
        }
    }
    if !xmin.is_finite() {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (xmin, ymin, xmax, ymax)
    }
}

// ---------------------------------------------------------------------------
// Binary SHX Container Parsers (Shapes 1.0/1.1, Unifont 1.0, BigFont 1.0)
// ---------------------------------------------------------------------------

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let s = bytes
        .get(off..off + 2)
        .ok_or_else(|| format!("Unexpected EOF reading u16 at {off}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let s = bytes
        .get(off..off + 4)
        .ok_or_else(|| format!("Unexpected EOF reading u32 at {off}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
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

fn parse_bigfont_body(name: String, full_bytes: &[u8], body_offset: usize) -> Result<ShxFont, String> {
    let body = &full_bytes[body_offset..];
    if body.len() < 6 {
        return Err("BigFont SHX body too short".to_string());
    }
    let _item_len = read_u16_le(body, 0)?;
    let count = read_u16_le(body, 2)? as usize;
    let change_number = read_u16_le(body, 4)? as usize;

    let mut off = 6usize + change_number.saturating_mul(4);
    if off > body.len() {
        return Err("BigFont change table truncated".to_string());
    }

    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        if off + 8 > body.len() {
            break;
        }
        let code = read_u16_le(body, off)?;
        let len = read_u16_le(body, off + 2)? as usize;
        let abs_offset = read_u32_le(body, off + 4)? as usize;
        off += 8;
        if code != 0 || len != 0 || abs_offset != 0 {
            items.push((code, len, abs_offset));
        }
    }

    let mut glyphs = HashMap::new();
    let mut info = String::new();
    let mut above = 8.0f64;
    let mut below = 2.0f64;
    let mut is_extended = false;
    let mut vertical_dual_mode = false;

    // Cap total copied BigFont glyph bytes (32 MiB) to stop overlapping-offset OOM bombs
    // (a 580 KB file declaring 65535 entries pointing to the same 65535-byte slice -> 4.29 GiB).
    const MAX_BIGFONT_TOTAL_GLYPH_BYTES: usize = 32 * 1024 * 1024;
    let mut total_glyph_bytes = 0usize;

    for (code, len, abs_offset) in items {
        let end = abs_offset.saturating_add(len);
        if end > full_bytes.len() || len == 0 {
            continue;
        }
        let raw = &full_bytes[abs_offset..end];
        if code == 0 {
            if let Some(nul) = raw.iter().position(|&b| b == 0) {
                info = String::from_utf8_lossy(&raw[..nul]).to_string();
                let mut m = nul + 1;
                while m < raw.len() && raw[m] == 0 {
                    m += 1;
                }
                let rem = raw.len().saturating_sub(m);
                if rem >= 5
                    || (rem == 4 && raw[m + 1] == 0 && raw[m + 3] > 0 && raw[m + 3] != raw[m])
                {
                    above = (raw[m] as f64).max(1.0);
                    below = 0.0;
                    is_extended = true;
                } else if rem == 4 {
                    above = (raw[m] as f64).max(1.0);
                    below = raw[m + 1] as f64;
                    is_extended = false;
                } else if rem == 3 {
                    above = (raw[m] as f64).max(1.0);
                    below = 0.0;
                    let modes = raw[m + 1];
                    vertical_dual_mode = modes == 2;
                    is_extended = vertical_dual_mode;
                }
            }
            continue;
        }
        total_glyph_bytes = total_glyph_bytes.saturating_add(raw.len());
        if total_glyph_bytes > MAX_BIGFONT_TOTAL_GLYPH_BYTES {
            return Err(format!(
                "BigFont '{name}' glyph payload exceeds 32 MiB safety budget (overlapping-offset bomb guard)"
            ));
        }
        glyphs.insert(code, raw.to_vec());
    }

    // File-level width-header detection: real-world bigfont files either carry a
    // uniform `[width, 0x00]` record header on every CJK glyph (HZTXT.SHX /
    // AllInOneBig.shx: 7023/7023 records start `30 00`) or none at all. Require
    // unanimity across a minimum sample so per-glyph coincidences can never
    // trigger stripping.
    let mut voters = 0usize;
    let mut width_byte: Option<u8> = None;
    let mut unanimous = true;
    for (&code, raw) in glyphs.iter() {
        if code <= 0xFF || raw.len() < 3 {
            continue;
        }
        voters += 1;
        match width_byte {
            None => {
                // Only vector bytes (0x10+) are single-byte complete instructions:
                // a 0x00 after them is unambiguously shape end, and a glyph truly
                // consisting of `[vector, 0x00]` is inkless either way. Opcode bytes
                // (0x00-0x0F) carry operand bytes, so e.g. a glyph starting with a
                // vertical pen-up displacement `08 00 yy` must never be mistaken
                // for a record prefix.
                if raw[1] == 0 && raw[0] >= 0x10 {
                    width_byte = Some(raw[0]);
                } else {
                    unanimous = false;
                    break;
                }
            }
            Some(w) => {
                if raw[0] != w || raw[1] != 0 {
                    unanimous = false;
                    break;
                }
            }
        }
    }
    let bigfont_width_header = if unanimous && voters >= 8 {
        width_byte
    } else {
        None
    };

    Ok(ShxFont {
        name,
        kind: ShxFontKind::Bigfont,
        above,
        below,
        is_bigfont: true,
        is_extended,
        vertical_dual_mode,
        info,
        has_header_shape0: true,
        native: None,
        glyphs,
        names: HashMap::new(),
        bigfont_width_header,
    })
}

// ---------------------------------------------------------------------------
// SHX Font Registry & Text Layout
// ---------------------------------------------------------------------------

/// Registry and cache of `.shx` vector fonts keyed by lowercase basename.
#[derive(Debug, Default)]
pub struct ShxFontRegistry {
    fonts: HashMap<String, ShxFont>,
    search_dirs: Vec<PathBuf>,
}

impl ShxFontRegistry {
    /// Create a registry populated from `CADPEEK_SHX_DIR` and standard OS AutoCAD SHX directories.
    pub fn new() -> Self {
        Self::with_dirs(Vec::<PathBuf>::new())
    }

    /// Create a registry checking `extra_dirs` first (e.g. CLI `--shx-dir`), then `CADPEEK_SHX_DIR`
    /// and standard OS AutoCAD SHX directories.
    pub fn with_dirs<I, P>(extra_dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut reg = Self::default();
        for d in extra_dirs {
            reg.add_dir(d);
        }
        if let Some(env_dirs) = cadpeek_shx_dir_env() {
            for dir in shx_dirs_from_env(&env_dirs) {
                reg.add_dir(dir);
            }
        }
        for d in standard_shx_dirs() {
            reg.add_dir(d);
        }
        reg
    }

    /// Register and eagerly index all `.shx` files inside `dir`.
    pub fn add_dir(&mut self, dir: impl AsRef<Path>) {
        let p = dir.as_ref().to_path_buf();
        if !p.is_dir() || self.search_dirs.contains(&p) {
            return;
        }
        self.search_dirs.push(p.clone());
        let Ok(entries) = fs::read_dir(&p) else {
            return;
        };
        for entry in entries.flatten() {
            let fp = entry.path();
            let is_shx = fp
                .extension()
                .and_then(|s| s.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("shx"))
                .unwrap_or(false);
            if !is_shx || !fp.is_file() {
                continue;
            }
            if let Some(stem) = fp.file_stem().and_then(|s| s.to_str()) {
                let key = stem.to_ascii_lowercase();
                if self.fonts.contains_key(&key) {
                    continue;
                }
                if let Ok(font) = ShxFont::from_file(&fp) {
                    self.fonts.insert(key, font);
                }
            }
        }
    }

    /// Insert a pre-parsed `ShxFont` directly (keyed by lowercase basename without `.shx`).
    pub fn register_font(&mut self, font: ShxFont) {
        let key = normalize_shx_key(&font.name);
        if !key.is_empty() {
            self.fonts.insert(key, font);
        }
    }

    /// Look up a cached `ShxFont` by filename or basename (case-insensitive, strips Windows/POSIX dirs and `.shx`).
    pub fn get(&self, font_name: &str) -> Option<&ShxFont> {
        let key = normalize_shx_key(font_name);
        if key.is_empty() {
            return None;
        }
        self.fonts.get(&key)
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

    /// Build or reuse a registry that automatically discovers `.shx` files bundled in
    /// `doc_dir` (plus case-insensitive `fonts/` and `shx/` subdirectories) without needing
    /// `CADPEEK_SHX_DIR` (`V6-20`).
    pub fn for_doc_dir(doc_dir: Option<&Path>) -> Arc<Self> {
        let local_dirs = Self::doc_dir_shx_dirs(doc_dir);
        if local_dirs.is_empty() {
            return Self::global_snapshot();
        }
        Arc::new(Self::with_dirs(&local_dirs))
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
        let wf = if width_factor.is_finite() && width_factor > 0.05 {
            width_factor
        } else {
            1.0
        };
        let primary = self.get(primary_shx);
        let bigfont = self.get(bigfont_shx);
        if primary.is_none() && bigfont.is_none() {
            return None;
        }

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
                let space_adv = primary
                    .and_then(|f| f.encode_char(' ').and_then(|c| f.decode_glyph(c, height, wf)))
                    .or_else(|| {
                        bigfont.and_then(|f| {
                            f.encode_char(' ').and_then(|c| f.decode_glyph(c, height, wf))
                        })
                    })
                    .map(|g| g.advance)
                    .unwrap_or(0.5 * height * wf);
                cursor_x += space_adv * mul;
                continue;
            }

            let glyph = if ch.is_ascii() {
                primary
                    .and_then(|f| f.encode_char(ch).and_then(|c| f.decode_glyph(c, height, wf)))
                    .or_else(|| {
                        bigfont.and_then(|f| {
                            f.encode_char(ch).and_then(|c| f.decode_glyph(c, height, wf))
                        })
                    })
            } else {
                bigfont
                    .and_then(|f| f.encode_char(ch).and_then(|c| f.decode_glyph(c, height, wf)))
                    .or_else(|| {
                        primary.and_then(|f| {
                            f.encode_char(ch).and_then(|c| f.decode_glyph(c, height, wf))
                        })
                    })
            };

            let Some(glyph) = glyph else {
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
            if let Some(code) = font.encode_char(ch) {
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

const MAX_SHX_CACHE_ENTRIES: usize = 8;

static SHX_REGISTRY_CACHE: OnceLock<Mutex<Vec<(String, Arc<ShxFontRegistry>)>>> =
    OnceLock::new();

fn lock_shx_cache(
    m: &Mutex<Vec<(String, Arc<ShxFontRegistry>)>>,
) -> std::sync::MutexGuard<'_, Vec<(String, Arc<ShxFontRegistry>)>> {
    m.lock().unwrap_or_else(|e| {
        let mut g = e.into_inner();
        g.clear();
        g
    })
}

fn shx_env_dir_key() -> String {
    std::env::var("CADPEEK_SHX_DIR").unwrap_or_default()
}

/// Return a process-cached [`ShxFontRegistry`] keyed by `(CADPEEK_SHX_DIR, extra_dir)`.
pub fn cached_shx_registry(extra_dir: Option<&Path>) -> Arc<ShxFontRegistry> {
    let env_key = shx_env_dir_key();
    let extra_key = extra_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cache_key = format!("{env_key}|{extra_key}");
    let map = SHX_REGISTRY_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut guard = lock_shx_cache(map);
        if let Some(pos) = guard.iter().position(|(k, _)| k == &cache_key) {
            let entry = guard.remove(pos);
            let out = Arc::clone(&entry.1);
            guard.push(entry);
            return out;
        }
    }
    let reg = Arc::new(match extra_dir {
        Some(dir) => ShxFontRegistry::with_dirs([dir]),
        None => ShxFontRegistry::new(),
    });
    let evicted = {
        let mut guard = lock_shx_cache(map);
        let mut ev = Vec::new();
        if let Some(pos) = guard.iter().position(|(k, _)| k == &cache_key) {
            ev.push(guard.remove(pos));
        }
        while guard.len() >= MAX_SHX_CACHE_ENTRIES {
            ev.push(guard.remove(0));
        }
        guard.push((cache_key, Arc::clone(&reg)));
        ev
    };
    drop(evicted);
    reg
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
/// `CADPEEK_SHX_DIR`, then the standard directories. When the drawing has no bundled SHX
/// fonts this is exactly [`cached_shx_registry`]. The cache key includes the bundled
/// directories, so registries of different drawing directories are never mixed, and the
/// shared cache keeps its `MAX_SHX_CACHE_ENTRIES` bound.
pub fn cached_shx_registry_for_drawing(
    extra_dir: Option<&Path>,
    drawing_path: Option<&Path>,
) -> Arc<ShxFontRegistry> {
    let local_dirs = ShxFontRegistry::doc_dir_shx_dirs(drawing_path.and_then(drawing_parent_dir));
    if local_dirs.is_empty() {
        return cached_shx_registry(extra_dir);
    }
    let env_key = shx_env_dir_key();
    let extra_key = extra_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let local_key = local_dirs
        .iter()
        .map(|d| {
            fs::canonicalize(d)
                .unwrap_or_else(|_| d.clone())
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>()
        .join("\u{1}");
    let cache_key = format!("{env_key}|{extra_key}|doc:{local_key}");
    let map = SHX_REGISTRY_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut guard = lock_shx_cache(map);
        if let Some(pos) = guard.iter().position(|(k, _)| k == &cache_key) {
            let entry = guard.remove(pos);
            let out = Arc::clone(&entry.1);
            guard.push(entry);
            return out;
        }
    }
    let mut dirs: Vec<&Path> = Vec::with_capacity(local_dirs.len() + 1);
    if let Some(dir) = extra_dir {
        dirs.push(dir);
    }
    dirs.extend(local_dirs.iter().map(PathBuf::as_path));
    let reg = Arc::new(ShxFontRegistry::with_dirs(dirs));
    let evicted = {
        let mut guard = lock_shx_cache(map);
        let mut ev = Vec::new();
        if let Some(pos) = guard.iter().position(|(k, _)| k == &cache_key) {
            ev.push(guard.remove(pos));
        }
        while guard.len() >= MAX_SHX_CACHE_ENTRIES {
            ev.push(guard.remove(0));
        }
        guard.push((cache_key, Arc::clone(&reg)));
        ev
    };
    drop(evicted);
    reg
}

/// Drop all cached [`ShxFontRegistry`] snapshots (used by memory-pressure trimmers).
pub fn clear_shx_registry_cache() {
    let mut dropped_shx = Vec::new();
    if let Some(m) = SHX_REGISTRY_CACHE.get() {
        let mut g = lock_shx_cache(m);
        dropped_shx = std::mem::take(&mut *g);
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
    let mut used_styles: HashSet<String> = HashSet::new();
    for e in doc.entities() {
        match e {
            EntityType::Text(t) => {
                used_styles.insert(t.style.to_ascii_lowercase());
            }
            EntityType::MText(m) => {
                used_styles.insert(m.style.to_ascii_lowercase());
            }
            EntityType::Dimension(d) => {
                used_styles.insert(d.base().style_name.to_ascii_lowercase());
            }
            EntityType::AttributeEntity(a) => {
                used_styles.insert(a.text_style.to_ascii_lowercase());
            }
            EntityType::AttributeDefinition(a) => {
                used_styles.insert(a.text_style.to_ascii_lowercase());
            }
            _ => {}
        }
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
        let primary = style.font_file.trim();
        if !primary.is_empty() {
            let lower = primary.to_ascii_lowercase();
            let is_ttf = lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf");
            if !is_ttf {
                let stem = normalize_shx_key(primary);
                let explicit_shx = lower.ends_with(".shx");
                let check_primary = explicit_shx
                    || (!stem.is_empty()
                        && is_known_shx_stem(&stem)
                        && (stem != "txt" || style_used));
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

/// The raw `CADPEEK_SHX_DIR` value, read in one place so SHX lookup and the `doctor` font
/// diagnostics (#133) share a single environment read.
fn cadpeek_shx_dir_env() -> Option<std::ffi::OsString> {
    std::env::var_os("CADPEEK_SHX_DIR")
}

/// One SHX search directory as reported by `doctor` font diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShxSearchDirReport {
    pub path: PathBuf,
    /// `CADPEEK_SHX_DIR` or `default`.
    pub source: &'static str,
    pub exists: bool,
    /// File names with a `.shx` extension (any case) directly inside the directory, sorted.
    pub shx_files: Vec<String>,
}

/// Read-only list of the SHX directories a registry built without `--shx-dir` searches, in
/// search order: every non-empty `CADPEEK_SHX_DIR` entry (split like the registry splits it),
/// then the standard OS directories. Directories that do not exist are kept with
/// `exists = false`. Nothing is created or written. Drawing-directory discovery
/// (`for_doc_dir`) is per drawing and therefore not listed here.
pub fn shx_search_dir_report() -> (Option<String>, Vec<ShxSearchDirReport>) {
    let env_value = cadpeek_shx_dir_env()
        .map(|v| v.to_string_lossy().into_owned())
        .filter(|v| !v.trim().is_empty());
    let mut out: Vec<ShxSearchDirReport> = Vec::new();
    let mut push = |dir: PathBuf, source: &'static str| {
        if out.iter().any(|d| d.path == dir) {
            return;
        }
        let exists = dir.is_dir();
        let mut shx_files: Vec<String> = Vec::new();
        if exists {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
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
    if let Some(v) = cadpeek_shx_dir_env().filter(|_| env_value.is_some()) {
        for dir in shx_dirs_from_env(&v) {
            push(dir, "CADPEEK_SHX_DIR");
        }
    }
    for d in standard_shx_dirs() {
        push(d, "default");
    }
    (env_value, out)
}

/// Split a `CADPEEK_SHX_DIR` value into directories using the platform path-list separator
/// (`;` on Windows, `:` elsewhere); non-Windows platforms also accept `;`.
fn shx_dirs_from_env(value: &std::ffi::OsStr) -> Vec<PathBuf> {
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
        let one = [0x07, 0x03, 0x02, 0x08, 10, 0, 0x00];
        let two = [0x07, 0x04, 0x02, 0x08, 10, 0, 0x00];
        let pen_down_at_end = [0x01, 0x80, 0x84, 0x00];
        let pen_up_at_end = [0x01, 0x80, 0x84, 0x02, 0x00];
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
            vec![vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)]]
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
        assert_eq!(layout.total_width, 30.0);
    }

    #[test]
    fn test_bigfont_width_header_uniform_file_decodes_strokes() {
        // Real-world HZTXT.SHX: every glyph record unanimously starts with the
        // same `[0x30, 0x00]` record prefix. File-level unanimity gates the strip,
        // so decode must yield the strokes following the prefix.
        let stroke: &[u8] = &[0x01, 0x84, 0x02, 0x00]; // pen down, north 8, pen up, end
        let mut glyphs: Vec<(u16, &[u8])> = Vec::new();
        let mut owned: Vec<Vec<u8>> = Vec::new();
        for i in 0..8u16 {
            let mut rec = vec![0x30, 0x00];
            rec.extend_from_slice(stroke);
            owned.push(rec);
            let _ = i;
        }
        for (i, rec) in owned.iter().enumerate() {
            glyphs.push((0xD2BB + i as u16, rec.as_slice()));
        }
        let bin = build_bigfont_shx("Test WidthHdr", 10, 0, 0, &glyphs);
        let font = ShxFont::parse("hztxt", &bin).expect("parse uniform width-header bigfont");
        let g = font.decode_glyph(0xD2BB, 10.0, 1.0).expect("decode glyph");
        assert!(
            !g.polylines.is_empty(),
            "uniform width-header glyph must produce strokes, not empty geometry"
        );
        assert!(
            g.advance > 0.0,
            "advance must come from cursor travel / subshape mechanism, got {}",
            g.advance
        );
    }

    #[test]
    fn test_bigfont_width_header_not_guessed_in_nonuniform_file() {
        // A font whose glyph records do NOT unanimously share a width header must
        // never have `[vector, 0x00]`-leading glyphs stripped: a 1-stroke glyph
        // starting with vector byte 0x1A followed by more bytecode is legitimate
        // drawing data, and even a `[0x10, 0x00]` start must survive intact.
        let plain: &[u8] = &[0x01, 0x84, 0x02, 0x00];
        let tricky: &[u8] = &[0x10, 0x00, 0x01, 0x84, 0x02, 0x00];
        let mut owned: Vec<Vec<u8>> = Vec::new();
        for _ in 0..7 {
            owned.push(plain.to_vec());
        }
        owned.push(tricky.to_vec());
        let glyphs: Vec<(u16, &[u8])> = owned
            .iter()
            .enumerate()
            .map(|(i, r)| (0xD2BB + i as u16, r.as_slice()))
            .collect();
        let bin = build_bigfont_shx("Test NonUniform", 10, 0, 0, &glyphs);
        let font = ShxFont::parse("mixed", &bin).expect("parse non-uniform bigfont");
        assert!(
            font.bigfont_width_header.is_none(),
            "non-uniform file must not acquire a width-header flag"
        );
    }

    #[test]
    fn test_bigfont_width_header_unanimity_broken_by_one_dissenter() {
        // 7 records with `[0x30, 0x00]` + 1 without: unanimity is broken, so the
        // file must not be treated as width-headed even though most records match.
        let hdr_stroke: &[u8] = &[0x30, 0x00, 0x01, 0x84, 0x02, 0x00];
        let bare_stroke: &[u8] = &[0x01, 0x84, 0x02, 0x00];
        let mut owned: Vec<Vec<u8>> = Vec::new();
        for _ in 0..7 {
            owned.push(hdr_stroke.to_vec());
        }
        owned.push(bare_stroke.to_vec());
        let glyphs: Vec<(u16, &[u8])> = owned
            .iter()
            .enumerate()
            .map(|(i, r)| (0xD2BB + i as u16, r.as_slice()))
            .collect();
        let bin = build_bigfont_shx("Test Dissenter", 10, 0, 0, &glyphs);
        let font = ShxFont::parse("dissenter", &bin).expect("parse dissenter bigfont");
        assert!(
            font.bigfont_width_header.is_none(),
            "one dissenting record must disable the file-level width header"
        );
    }

    #[test]
    fn test_bigfont_opcode_first_glyphs_never_acquire_prefix() {
        // Review scenario: a font where every glyph legitimately starts with a
        // vertical pen-up displacement `08 00 yy` (opcode 0x08 with x operand 0x00).
        // The 0x00 is an operand byte, not a shape terminator — treating `08 00` as
        // a record prefix would eat the displacement and misalign all bytecode.
        let vert_move: &[u8] = &[0x08, 0x00, 40, 0x01, 0x84, 0x02, 0x00];
        let owned: Vec<Vec<u8>> = (0..8).map(|_| vert_move.to_vec()).collect();
        let glyphs: Vec<(u16, &[u8])> = owned
            .iter()
            .enumerate()
            .map(|(i, r)| (0xD2BB + i as u16, r.as_slice()))
            .collect();
        let bin = build_bigfont_shx("Test OpcodeFirst", 10, 0, 0, &glyphs);
        let font = ShxFont::parse("opcode_first", &bin).expect("parse opcode-first bigfont");
        assert!(
            font.bigfont_width_header.is_none(),
            "opcode-first glyph records must never be read as a record prefix"
        );
        let g = font.decode_glyph(0xD2BB, 10.0, 1.0).expect("decode glyph");
        assert!(
            !g.polylines.is_empty(),
            "opcode-first glyph must keep its strokes"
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
    fn shx_dir_env_splits_platform_path_lists() {
        use std::path::PathBuf;
        if cfg!(windows) {
            assert_eq!(
                shx_dirs_from_env(std::ffi::OsStr::new(r"C:\CAD\Fonts; D:\cad fonts ;;")),
                vec![PathBuf::from(r"C:\CAD\Fonts"), PathBuf::from(r"D:\cad fonts")]
            );
        } else {
            assert_eq!(
                shx_dirs_from_env(std::ffi::OsStr::new(" /a/fonts :/b;/c ;; ")),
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
    }
}
