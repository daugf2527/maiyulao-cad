//! Built-in royalty-free single-stroke engineering vector font and `ltypeshp` symbols.
//!
//! Powered directly by upstream `acadrust::render::acadrust_shx()` (Shapes 1.0, cap height 72,
//! tabular digits) decoded through `acadrust::shx::ShxFont`, eliminating ~700 lines of
//! hand-authored ASCII glyph tables while retaining Chinese structural rebar grade symbols
//! (`Φ`, `\u{0082}..=\u{0086}`, `Ⅰ..Ⅴ`) and AutoCAD `ltypeshp` complex linetype shapes (`130..=134`).

use crate::shx_font::{ShxFont, ShxGlyphStrokes};
use std::f64::consts::TAU;
use std::sync::OnceLock;

fn acadrust_builtin_font() -> Option<&'static ShxFont> {
    static FONT: OnceLock<Option<ShxFont>> = OnceLock::new();
    FONT.get_or_init(|| ShxFont::parse("acadrust.shx", acadrust::render::acadrust_shx()).ok())
        .as_ref()
}

/// Check whether a font filename refers to a known single-stroke Latin/engineering SHX font
/// (e.g. `simplex`, `romans`, `txt`, `isocp`, `monotxt`, `gdt`, `ltypeshp`).
pub fn is_builtin_single_stroke_font(font_name: &str) -> bool {
    let base = font_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(font_name)
        .trim();
    if base.is_empty() {
        return false;
    }
    let lower = base.to_ascii_lowercase();
    if lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf") {
        return false;
    }
    let stem = lower.strip_suffix(".shx").unwrap_or(&lower);
    matches!(
        stem,
        "txt"
            | "simplex"
            | "romans"
            | "romand"
            | "romanc"
            | "romant"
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
            | "gdt"
            | "amgdt"
            | "ltypeshp"
            | "tssdeng"
            | "gbenor"
            | "gbeitc"
    )
}

/// Decode a built-in single-stroke engineering glyph.
///
/// Primary path delegates directly to upstream `acadrust::render::acadrust_shx()` (full ASCII +
/// engineering Latin + `° ± Ø ø ² ³` + tabular numerals). Only domain-specific rebar grade symbols
/// (`Φ/φ`, `\u{0082}..=\u{0086}`, `Ⅰ..Ⅴ`) fall back to the compact supplemental stroke table.
/// Returns `None` for CJK or unsupported Unicode chars so caller falls back to TTF/BigFont.
pub fn decode_builtin_char(ch: char, height: f64, width_factor: f64) -> Option<ShxGlyphStrokes> {
    if !height.is_finite() || height <= 0.0 {
        return None;
    }
    let wf = if width_factor.is_finite() && width_factor > 0.05 {
        width_factor
    } else {
        1.0
    };

    if ch == ' ' {
        return Some(ShxGlyphStrokes {
            polylines: Vec::new(),
            advance: 0.60 * height * wf,
        });
    }

    // 1. Upstream `acadrust::render::acadrust_shx()` via `acadrust::shx::ShxFont`.
    let code_u32 = ch as u32;
    if code_u32 <= u16::MAX as u32 {
        if let Some(font) = acadrust_builtin_font() {
            if let Some(mut g) = font.decode_glyph(code_u32 as u16, height, wf) {
                g.polylines.retain(|pl| pl.len() >= 2);
                g.advance = g.advance.max(0.25 * height * wf);
                if !g.polylines.is_empty() {
                    return Some(g);
                }
            }
        }
    }

    // 2. Supplemental Chinese structural rebar & engineering symbols not in Shapes 1.0 ASCII.
    let (raw_polylines, raw_advance) = supplemental_engineering_glyph(ch)?;
    let scale_y = height;
    let scale_x = height * wf;
    let polylines = raw_polylines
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
        advance: raw_advance * scale_x,
    })
}

/// Decode standard `ltypeshp` complex linetype shapes by `shape_number` (`130=TRACK1`, `131=ZIG`,
/// `132=BOX`, `133=CIRC1`, `134=BAT`, fallback diamond for other positive numbers).
pub fn decode_builtin_ltype_shape(shape_number: i16, scale: f64) -> Option<ShxGlyphStrokes> {
    if shape_number <= 0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }

    let (raw_polylines, raw_advance): (Vec<Vec<(f64, f64)>>, f64) = match shape_number {
        130 => (vec![vec![(0.0, -0.5), (0.0, 0.5)]], 0.5),
        131 => (
            vec![vec![(0.0, 0.0), (0.25, 0.5), (0.75, -0.5), (1.0, 0.0)]],
            1.0,
        ),
        132 => (
            vec![vec![
                (-0.5, -0.5),
                (0.5, -0.5),
                (0.5, 0.5),
                (-0.5, 0.5),
                (-0.5, -0.5),
            ]],
            1.0,
        ),
        133 => (vec![circle_pts(0.0, 0.0, 0.5, 24)], 1.0),
        134 => {
            let mut top = arc_pts(-0.25, 0.25, 0.25, 0.25, 180.0, 0.0, 12);
            let bot = arc_pts(0.25, -0.25, 0.25, 0.25, 180.0, 360.0, 12);
            top.extend(bot);
            (vec![top], 1.0)
        }
        _ => (
            vec![vec![
                (-0.5, 0.0),
                (0.0, 0.5),
                (0.5, 0.0),
                (0.0, -0.5),
                (-0.5, 0.0),
            ]],
            1.0,
        ),
    };

    let polylines = raw_polylines
        .into_iter()
        .filter(|pl| pl.len() >= 2)
        .map(|pl| pl.into_iter().map(|(x, y)| (x * scale, y * scale)).collect())
        .collect();

    Some(ShxGlyphStrokes {
        polylines,
        advance: raw_advance * scale,
    })
}

fn arc_pts(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_deg: f64,
    end_deg: f64,
    steps: usize,
) -> Vec<(f64, f64)> {
    let n = steps.max(2);
    let mut pts = Vec::with_capacity(n + 1);
    let s_rad = start_deg.to_radians();
    let e_rad = end_deg.to_radians();
    for i in 0..=n {
        let t = (i as f64) / (n as f64);
        let a = s_rad + (e_rad - s_rad) * t;
        pts.push((cx + rx * a.cos(), cy + ry * a.sin()));
    }
    pts
}

fn circle_pts(cx: f64, cy: f64, r: f64, steps: usize) -> Vec<(f64, f64)> {
    let n = steps.max(8);
    let mut pts = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let a = TAU * (i as f64) / (n as f64);
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
    pts
}

fn supplemental_engineering_glyph(ch: char) -> Option<(Vec<Vec<(f64, f64)>>, f64)> {
    let out: (Vec<Vec<(f64, f64)>>, f64) = match ch {
        'Ø' | 'ø' => (
            vec![
                circle_pts(0.38, 0.50, 0.28, 16),
                vec![(0.10, 0.0), (0.66, 1.0)],
            ],
            0.76,
        ),
        '°' => (vec![circle_pts(0.24, 0.84, 0.12, 12)], 0.50),
        '±' => (
            vec![
                vec![(0.12, 0.60), (0.64, 0.60)],
                vec![(0.38, 0.34), (0.38, 0.86)],
                vec![(0.12, 0.16), (0.64, 0.16)],
            ],
            0.76,
        ),
        '²' => {
            let mut s = arc_pts(0.24, 0.86, 0.12, 0.12, 160.0, -30.0, 8);
            s.push((0.12, 0.56));
            s.push((0.36, 0.56));
            (vec![s], 0.50)
        }
        '³' => {
            let mut s = arc_pts(0.24, 0.88, 0.11, 0.10, 150.0, -90.0, 8);
            s.extend(arc_pts(0.24, 0.68, 0.11, 0.10, 90.0, -150.0, 8));
            (vec![s], 0.50)
        }
        'Φ' | 'φ' | '\u{0082}' => (
            vec![
                circle_pts(0.38, 0.50, 0.26, 16),
                vec![(0.38, 0.0), (0.38, 1.0)],
            ],
            0.76,
        ),
        '\u{0083}' => (
            vec![
                circle_pts(0.38, 0.54, 0.24, 16),
                vec![(0.38, 0.14), (0.38, 1.0)],
                vec![(0.12, 0.0), (0.64, 0.0)],
            ],
            0.76,
        ),
        '\u{0084}' => (
            vec![
                circle_pts(0.38, 0.54, 0.24, 16),
                vec![(0.30, 0.14), (0.30, 1.0)],
                vec![(0.46, 0.14), (0.46, 1.0)],
                vec![(0.12, 0.0), (0.64, 0.0)],
            ],
            0.76,
        ),
        '\u{0085}' => (
            vec![
                circle_pts(0.38, 0.54, 0.24, 16),
                vec![(0.30, 0.14), (0.30, 1.0)],
                vec![(0.46, 0.14), (0.46, 1.0)],
                vec![(0.12, 0.0), (0.64, 0.0)],
                vec![(0.56, 0.94), (0.72, 0.94)],
            ],
            0.80,
        ),
        '\u{0086}' => (
            vec![
                circle_pts(0.38, 0.50, 0.26, 16),
                vec![(0.30, 0.0), (0.30, 1.0)],
                vec![(0.46, 0.0), (0.46, 1.0)],
                vec![(0.14, 0.0), (0.62, 0.0)],
                vec![(0.14, 1.0), (0.62, 1.0)],
            ],
            0.78,
        ),
        'Ⅰ' => (
            vec![
                vec![(0.18, 1.0), (0.58, 1.0)],
                vec![(0.38, 0.0), (0.38, 1.0)],
                vec![(0.18, 0.0), (0.58, 0.0)],
            ],
            0.76,
        ),
        'Ⅱ' => (
            vec![
                vec![(0.14, 1.0), (0.62, 1.0)],
                vec![(0.28, 0.0), (0.28, 1.0)],
                vec![(0.48, 0.0), (0.48, 1.0)],
                vec![(0.14, 0.0), (0.62, 0.0)],
            ],
            0.76,
        ),
        'Ⅲ' => (
            vec![
                vec![(0.10, 1.0), (0.70, 1.0)],
                vec![(0.22, 0.0), (0.22, 1.0)],
                vec![(0.40, 0.0), (0.40, 1.0)],
                vec![(0.58, 0.0), (0.58, 1.0)],
                vec![(0.10, 0.0), (0.70, 0.0)],
            ],
            0.80,
        ),
        'Ⅳ' => (
            vec![
                vec![(0.10, 1.0), (0.30, 1.0)],
                vec![(0.20, 0.0), (0.20, 1.0)],
                vec![(0.10, 0.0), (0.30, 0.0)],
                vec![(0.38, 1.0), (0.53, 0.0), (0.68, 1.0)],
            ],
            0.80,
        ),
        'Ⅴ' => (
            vec![vec![(0.12, 1.0), (0.38, 0.0), (0.64, 1.0)]],
            0.76,
        ),
        _ => return None,
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_printable_ascii_and_engineering_symbols() {
        let space = decode_builtin_char(' ', 2.0, 1.0).expect("space supported");
        assert!(space.polylines.is_empty());
        assert!((space.advance - 1.2).abs() < 1e-6);

        for code in 0x21u8..=0x7Eu8 {
            let ch = code as char;
            let glyph = decode_builtin_char(ch, 1.0, 1.0)
                .unwrap_or_else(|| panic!("ASCII 0x{code:02X} ('{ch}') must decode"));
            assert!(
                !glyph.polylines.is_empty(),
                "ASCII '{ch}' should have non-empty polylines"
            );
            assert!(
                glyph.polylines.iter().all(|pl| pl.len() >= 2),
                "ASCII '{ch}' polylines must all have >=2 vertices"
            );
            assert!(
                (0.20..=1.25).contains(&glyph.advance),
                "ASCII '{ch}' advance {} out of 0.20..=1.25",
                glyph.advance
            );
        }

        let extra_symbols = [
            'Ø', 'ø', '°', '±', '²', '³', 'Φ', 'φ', '\u{0082}', '\u{0083}', '\u{0084}',
            '\u{0085}', '\u{0086}', 'Ⅰ', 'Ⅱ', 'Ⅲ', 'Ⅳ', 'Ⅴ',
        ];
        for ch in extra_symbols {
            let glyph = decode_builtin_char(ch, 3.0, 0.8)
                .unwrap_or_else(|| panic!("symbol '{ch}' must decode"));
            assert!(!glyph.polylines.is_empty());
            assert!(glyph.advance > 0.0);
        }

        assert!(decode_builtin_char('中', 2.5, 1.0).is_none());
        assert!(decode_builtin_char('A', 0.0, 1.0).is_none());
        assert!(decode_builtin_char('A', -1.0, 1.0).is_none());
    }

    #[test]
    fn test_ltypeshp_builtin_shapes() {
        for num in [130, 131, 132, 133, 134, 200] {
            let shape = decode_builtin_ltype_shape(num, 2.5)
                .unwrap_or_else(|| panic!("shape {num} must decode"));
            assert!(!shape.polylines.is_empty());
            assert!(shape.polylines.iter().all(|pl| pl.len() >= 2));
            assert!(shape.advance > 0.0);
        }
        assert!(decode_builtin_ltype_shape(0, 1.0).is_none());
        assert!(decode_builtin_ltype_shape(-5, 1.0).is_none());
    }

    #[test]
    fn test_builtin_font_name_matching() {
        assert!(is_builtin_single_stroke_font("simplex.shx"));
        assert!(is_builtin_single_stroke_font("C:\\AutoCAD\\Fonts\\ROMANS.SHX"));
        assert!(is_builtin_single_stroke_font("txt"));
        assert!(is_builtin_single_stroke_font("isocp.shx"));
        assert!(is_builtin_single_stroke_font("ltypeshp"));
        assert!(!is_builtin_single_stroke_font("arial.ttf"));
        assert!(!is_builtin_single_stroke_font("gbcbig.shx"));
        assert!(!is_builtin_single_stroke_font(""));
    }
}
