//! Built-in royalty-free single-stroke engineering vector font and `ltypeshp` symbols.
//!
//! Provides deterministic, zero-external-file fallback strokes for standard single-stroke
//! Latin/engineering SHX fonts (`simplex`, `romans`, `txt`, `isocp`, `monotxt`, `gdt`,
//! `ltypeshp`, etc.) as well as printable ASCII (`0x20..=0x7E`), engineering symbols
//! (`Ø`, `ø`, `°`, `±`, `²`, `³`), rebar grade symbols (`Φ`, `\u{0082}..=\u{0086}`), and
//! standard `ltypeshp` complex linetype shapes (`130..=134`).
//!
//! Coordinate convention:
//! - Baseline at `y = 0.0`, uppercase cap height `y = 1.0`, descenders down to `y = -0.28`.
//! - Unscaled horizontal `advance` in `[0.55, 0.85]`.

use crate::shx_font::ShxGlyphStrokes;
use std::f64::consts::TAU;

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

/// Decode a built-in single-stroke engineering glyph (ASCII 32..=126 + Ø ° ± ² ³ + rebar symbols).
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

    let (raw_polylines, raw_advance) = raw_glyph_strokes(ch)?;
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
        // 130: TRACK1 — perpendicular crossbar centered on line
        130 => (vec![vec![(0.0, -0.5), (0.0, 0.5)]], 0.5),
        // 131: ZIG — zigzag wave unit
        131 => (
            vec![vec![
                (0.0, 0.0),
                (0.25, 0.5),
                (0.75, -0.5),
                (1.0, 0.0),
            ]],
            1.0,
        ),
        // 132: BOX — centered square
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
        // 133: CIRC1 — centered circle
        133 => (vec![circle_pts(0.0, 0.0, 0.5, 24)], 1.0),
        // 134: BAT — batting insulation S-wave loop
        134 => {
            let mut top = arc_pts(-0.25, 0.25, 0.25, 0.25, 180.0, 0.0, 12);
            let bot = arc_pts(0.25, -0.25, 0.25, 0.25, 180.0, 360.0, 12);
            top.extend(bot);
            (vec![top], 1.0)
        }
        // Fallback diamond for any other positive shape number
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
        .map(|pl| {
            pl.into_iter()
                .map(|(x, y)| (x * scale, y * scale))
                .collect()
        })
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

fn dot_poly(cx: f64, cy: f64, r: f64) -> Vec<(f64, f64)> {
    vec![
        (cx - r, cy),
        (cx, cy + r),
        (cx + r, cy),
        (cx, cy - r),
        (cx - r, cy),
    ]
}

fn raw_glyph_strokes(ch: char) -> Option<(Vec<Vec<(f64, f64)>>, f64)> {
    let out: (Vec<Vec<(f64, f64)>>, f64) = match ch {
        ' ' => (Vec::new(), 0.60),
        '!' => (
            vec![vec![(0.28, 1.0), (0.28, 0.25)], dot_poly(0.28, 0.05, 0.03)],
            0.56,
        ),
        '"' => (
            vec![
                vec![(0.20, 1.0), (0.20, 0.72)],
                vec![(0.38, 1.0), (0.38, 0.72)],
            ],
            0.58,
        ),
        '#' => (
            vec![
                vec![(0.22, 0.0), (0.32, 1.0)],
                vec![(0.46, 0.0), (0.56, 1.0)],
                vec![(0.10, 0.65), (0.66, 0.65)],
                vec![(0.06, 0.35), (0.62, 0.35)],
            ],
            0.72,
        ),
        '$' => {
            let mut s = arc_pts(0.35, 0.72, 0.23, 0.18, 25.0, 255.0, 10);
            s.extend(arc_pts(0.35, 0.32, 0.23, 0.20, 75.0, -160.0, 10));
            (vec![s, vec![(0.35, 1.02), (0.35, -0.08)]], 0.70)
        }
        '%' => (
            vec![
                vec![(0.12, 0.0), (0.62, 1.0)],
                circle_pts(0.22, 0.84, 0.12, 12),
                circle_pts(0.52, 0.16, 0.12, 12),
            ],
            0.74,
        ),
        '&' => {
            let mut loop_path = arc_pts(0.30, 0.80, 0.14, 0.18, 0.0, 260.0, 10);
            loop_path.extend(vec![(0.58, 0.0)]);
            let mut body = arc_pts(0.32, 0.26, 0.22, 0.26, 110.0, 340.0, 12);
            body.push((0.58, 0.45));
            (vec![loop_path, body], 0.72)
        }
        '\'' => (vec![vec![(0.28, 1.0), (0.24, 0.72)]], 0.56),
        '(' => (vec![arc_pts(0.46, 0.50, 0.24, 0.56, 120.0, 240.0, 12)], 0.58),
        ')' => (vec![arc_pts(0.12, 0.50, 0.24, 0.56, 60.0, -60.0, 12)], 0.58),
        '*' => (
            vec![
                vec![(0.35, 0.25), (0.35, 0.85)],
                vec![(0.10, 0.40), (0.60, 0.70)],
                vec![(0.10, 0.70), (0.60, 0.40)],
            ],
            0.70,
        ),
        '+' => (
            vec![
                vec![(0.10, 0.50), (0.60, 0.50)],
                vec![(0.35, 0.25), (0.35, 0.75)],
            ],
            0.70,
        ),
        ',' => (
            vec![vec![(0.30, 0.08), (0.30, 0.0), (0.20, -0.16)]],
            0.56,
        ),
        '-' => (vec![vec![(0.10, 0.50), (0.56, 0.50)]], 0.66),
        '.' => (vec![dot_poly(0.28, 0.04, 0.035)], 0.56),
        '/' => (vec![vec![(0.08, 0.0), (0.54, 1.0)]], 0.62),

        // Digits 0..=9
        '0' => (
            vec![
                arc_pts(0.35, 0.50, 0.25, 0.50, 0.0, 360.0, 20),
                vec![(0.18, 0.16), (0.52, 0.84)],
            ],
            0.70,
        ),
        '1' => (
            vec![
                vec![(0.18, 0.82), (0.35, 1.0), (0.35, 0.0)],
                vec![(0.16, 0.0), (0.54, 0.0)],
            ],
            0.66,
        ),
        '2' => {
            let mut p = arc_pts(0.35, 0.74, 0.25, 0.26, 175.0, -15.0, 12);
            p.push((0.10, 0.0));
            p.push((0.60, 0.0));
            (vec![p], 0.70)
        }
        '3' => {
            let top = arc_pts(0.34, 0.75, 0.24, 0.25, 150.0, -90.0, 12);
            let bot = arc_pts(0.34, 0.25, 0.24, 0.25, 90.0, -155.0, 12);
            (vec![top, bot], 0.70)
        }
        '4' => (
            vec![
                vec![(0.48, 0.0), (0.48, 1.0), (0.08, 0.34), (0.62, 0.34)],
            ],
            0.70,
        ),
        '5' => {
            let mut p = vec![(0.56, 1.0), (0.14, 1.0), (0.12, 0.58)];
            p.extend(arc_pts(0.34, 0.31, 0.25, 0.31, 120.0, -155.0, 14));
            (vec![p], 0.70)
        }
        '6' => {
            let mut p = arc_pts(0.35, 0.72, 0.24, 0.28, 35.0, 180.0, 10);
            p.extend(arc_pts(0.35, 0.30, 0.24, 0.30, 180.0, 540.0, 18));
            (vec![p], 0.70)
        }
        '7' => (
            vec![vec![(0.10, 1.0), (0.60, 1.0), (0.24, 0.0)]],
            0.70,
        ),
        '8' => (
            vec![
                arc_pts(0.35, 0.75, 0.21, 0.25, 0.0, 360.0, 16),
                arc_pts(0.35, 0.25, 0.25, 0.25, 0.0, 360.0, 16),
            ],
            0.70,
        ),
        '9' => {
            let mut p = arc_pts(0.35, 0.70, 0.24, 0.30, 0.0, 360.0, 18);
            p.extend(arc_pts(0.35, 0.28, 0.24, 0.28, 0.0, -145.0, 10));
            (vec![p], 0.70)
        }

        ':' => (
            vec![dot_poly(0.28, 0.62, 0.035), dot_poly(0.28, 0.06, 0.035)],
            0.56,
        ),
        ';' => (
            vec![
                dot_poly(0.28, 0.62, 0.035),
                vec![(0.28, 0.08), (0.28, 0.0), (0.18, -0.16)],
            ],
            0.56,
        ),
        '<' => (
            vec![vec![(0.56, 0.80), (0.12, 0.50), (0.56, 0.20)]],
            0.70,
        ),
        '=' => (
            vec![
                vec![(0.10, 0.62), (0.60, 0.62)],
                vec![(0.10, 0.38), (0.60, 0.38)],
            ],
            0.70,
        ),
        '>' => (
            vec![vec![(0.12, 0.80), (0.56, 0.50), (0.12, 0.20)]],
            0.70,
        ),
        '?' => {
            let mut p = arc_pts(0.34, 0.74, 0.22, 0.26, 175.0, -35.0, 12);
            p.push((0.34, 0.28));
            (vec![p, dot_poly(0.34, 0.04, 0.035)], 0.68)
        }
        '@' => {
            let inner = arc_pts(0.41, 0.48, 0.16, 0.20, 20.0, 360.0, 14);
            let mut wrap = vec![(0.57, 0.68), (0.57, 0.30)];
            wrap.extend(arc_pts(0.41, 0.50, 0.32, 0.48, -35.0, 300.0, 20));
            (vec![inner, wrap], 0.82)
        }

        // Uppercase A..=Z
        'A' => (
            vec![
                vec![(0.06, 0.0), (0.36, 1.0), (0.66, 0.0)],
                vec![(0.17, 0.35), (0.55, 0.35)],
            ],
            0.72,
        ),
        'B' => {
            let mut top = vec![(0.10, 1.0), (0.38, 1.0)];
            top.extend(arc_pts(0.38, 0.76, 0.22, 0.24, 90.0, -90.0, 10));
            top.push((0.10, 0.52));
            let mut bot = vec![(0.10, 0.52), (0.40, 0.52)];
            bot.extend(arc_pts(0.40, 0.26, 0.24, 0.26, 90.0, -90.0, 10));
            bot.push((0.10, 0.0));
            (vec![vec![(0.10, 0.0), (0.10, 1.0)], top, bot], 0.72)
        }
        'C' => (
            vec![arc_pts(0.40, 0.50, 0.30, 0.50, 40.0, 320.0, 18)],
            0.74,
        ),
        'D' => {
            let mut p = vec![(0.10, 0.0), (0.10, 1.0), (0.34, 1.0)];
            p.extend(arc_pts(0.34, 0.50, 0.32, 0.50, 90.0, -90.0, 14));
            p.push((0.10, 0.0));
            (vec![p], 0.74)
        }
        'E' => (
            vec![
                vec![(0.60, 1.0), (0.10, 1.0), (0.10, 0.0), (0.60, 0.0)],
                vec![(0.10, 0.52), (0.48, 0.52)],
            ],
            0.70,
        ),
        'F' => (
            vec![
                vec![(0.60, 1.0), (0.10, 1.0), (0.10, 0.0)],
                vec![(0.10, 0.52), (0.48, 0.52)],
            ],
            0.68,
        ),
        'G' => {
            let mut p = arc_pts(0.40, 0.50, 0.30, 0.50, 40.0, 345.0, 18);
            p.push((0.68, 0.44));
            p.push((0.44, 0.44));
            (vec![p], 0.76)
        }
        'H' => (
            vec![
                vec![(0.10, 0.0), (0.10, 1.0)],
                vec![(0.62, 0.0), (0.62, 1.0)],
                vec![(0.10, 0.52), (0.62, 0.52)],
            ],
            0.72,
        ),
        'I' => (
            vec![
                vec![(0.28, 0.0), (0.28, 1.0)],
                vec![(0.14, 1.0), (0.42, 1.0)],
                vec![(0.14, 0.0), (0.42, 0.0)],
            ],
            0.56,
        ),
        'J' => {
            let mut p = vec![(0.54, 1.0), (0.54, 0.28)];
            p.extend(arc_pts(0.32, 0.28, 0.22, 0.28, 0.0, -170.0, 12));
            (vec![p], 0.66)
        }
        'K' => (
            vec![
                vec![(0.10, 0.0), (0.10, 1.0)],
                vec![(0.60, 1.0), (0.10, 0.42)],
                vec![(0.26, 0.60), (0.62, 0.0)],
            ],
            0.70,
        ),
        'L' => (
            vec![vec![(0.10, 1.0), (0.10, 0.0), (0.58, 0.0)]],
            0.66,
        ),
        'M' => (
            vec![vec![
                (0.08, 0.0),
                (0.08, 1.0),
                (0.42, 0.20),
                (0.76, 1.0),
                (0.76, 0.0),
            ]],
            0.84,
        ),
        'N' => (
            vec![vec![(0.10, 0.0), (0.10, 1.0), (0.62, 0.0), (0.62, 1.0)]],
            0.72,
        ),
        'O' => (
            vec![arc_pts(0.38, 0.50, 0.30, 0.50, 0.0, 360.0, 22)],
            0.76,
        ),
        'P' => {
            let mut p = vec![(0.10, 0.0), (0.10, 1.0), (0.38, 1.0)];
            p.extend(arc_pts(0.38, 0.74, 0.24, 0.26, 90.0, -90.0, 12));
            p.push((0.10, 0.48));
            (vec![p], 0.70)
        }
        'Q' => (
            vec![
                arc_pts(0.38, 0.50, 0.30, 0.50, 0.0, 360.0, 22),
                vec![(0.44, 0.24), (0.70, -0.06)],
            ],
            0.76,
        ),
        'R' => {
            let mut p = vec![(0.10, 0.0), (0.10, 1.0), (0.38, 1.0)];
            p.extend(arc_pts(0.38, 0.74, 0.24, 0.26, 90.0, -90.0, 12));
            p.push((0.10, 0.48));
            (vec![p, vec![(0.36, 0.48), (0.64, 0.0)]], 0.72)
        }
        'S' => {
            let mut p = arc_pts(0.36, 0.74, 0.24, 0.26, 30.0, 260.0, 12);
            p.extend(arc_pts(0.36, 0.26, 0.26, 0.26, 80.0, -155.0, 12));
            (vec![p], 0.72)
        }
        'T' => (
            vec![
                vec![(0.06, 1.0), (0.66, 1.0)],
                vec![(0.36, 1.0), (0.36, 0.0)],
            ],
            0.72,
        ),
        'U' => {
            let mut p = vec![(0.10, 1.0), (0.10, 0.32)];
            p.extend(arc_pts(0.36, 0.32, 0.26, 0.32, 180.0, 360.0, 12));
            p.push((0.62, 1.0));
            (vec![p], 0.72)
        }
        'V' => (vec![vec![(0.06, 1.0), (0.36, 0.0), (0.66, 1.0)]], 0.72),
        'W' => (
            vec![vec![
                (0.06, 1.0),
                (0.22, 0.0),
                (0.42, 0.72),
                (0.62, 0.0),
                (0.78, 1.0),
            ]],
            0.84,
        ),
        'X' => (
            vec![
                vec![(0.08, 1.0), (0.62, 0.0)],
                vec![(0.08, 0.0), (0.62, 1.0)],
            ],
            0.70,
        ),
        'Y' => (
            vec![
                vec![(0.08, 1.0), (0.35, 0.50), (0.62, 1.0)],
                vec![(0.35, 0.50), (0.35, 0.0)],
            ],
            0.70,
        ),
        'Z' => (
            vec![vec![(0.08, 1.0), (0.62, 1.0), (0.08, 0.0), (0.62, 0.0)]],
            0.70,
        ),

        '[' => (
            vec![vec![(0.44, 1.0), (0.22, 1.0), (0.22, -0.05), (0.44, -0.05)]],
            0.58,
        ),
        '\\' => (vec![vec![(0.08, 1.0), (0.54, 0.0)]], 0.62),
        ']' => (
            vec![vec![(0.14, 1.0), (0.36, 1.0), (0.36, -0.05), (0.14, -0.05)]],
            0.58,
        ),
        '^' => (
            vec![vec![(0.14, 0.72), (0.35, 1.0), (0.56, 0.72)]],
            0.70,
        ),
        '_' => (vec![vec![(0.04, -0.10), (0.66, -0.10)]], 0.70),
        '`' => (vec![vec![(0.22, 1.0), (0.34, 0.76)]], 0.58),

        // Lowercase a..=z (x-height 0.68, ascender 1.0, descender -0.28)
        'a' => {
            let top = arc_pts(0.34, 0.50, 0.22, 0.18, 135.0, 0.0, 8);
            let stem = vec![(0.56, 0.50), (0.56, 0.0)];
            let mut bowl = arc_pts(0.33, 0.18, 0.23, 0.18, 35.0, 330.0, 14);
            bowl.push((0.56, 0.12));
            (vec![top, stem, bowl], 0.68)
        }
        'b' => (
            vec![
                vec![(0.10, 1.0), (0.10, 0.0)],
                arc_pts(0.34, 0.34, 0.24, 0.34, 180.0, -180.0, 18),
            ],
            0.68,
        ),
        'c' => (
            vec![arc_pts(0.36, 0.34, 0.24, 0.34, 38.0, 322.0, 16)],
            0.64,
        ),
        'd' => (
            vec![
                vec![(0.56, 1.0), (0.56, 0.0)],
                arc_pts(0.33, 0.34, 0.23, 0.34, 0.0, 360.0, 18),
            ],
            0.68,
        ),
        'e' => {
            let mut p = vec![(0.10, 0.36), (0.56, 0.36)];
            p.extend(arc_pts(0.33, 0.34, 0.23, 0.34, 6.0, 320.0, 18));
            (vec![p], 0.66)
        }
        'f' => {
            let mut p = arc_pts(0.40, 0.84, 0.14, 0.16, 20.0, 180.0, 8);
            p.push((0.26, 0.0));
            (vec![p, vec![(0.12, 0.66), (0.44, 0.66)]], 0.56)
        }
        'g' => {
            let bowl = arc_pts(0.33, 0.34, 0.23, 0.34, 0.0, 360.0, 18);
            let mut tail = vec![(0.56, 0.66), (0.56, -0.08)];
            tail.extend(arc_pts(0.33, -0.08, 0.23, 0.20, 0.0, -165.0, 10));
            (vec![bowl, tail], 0.68)
        }
        'h' => {
            let mut arch = vec![(0.10, 0.44)];
            arch.extend(arc_pts(0.33, 0.44, 0.23, 0.24, 180.0, 0.0, 10));
            arch.push((0.56, 0.0));
            (vec![vec![(0.10, 1.0), (0.10, 0.0)], arch], 0.68)
        }
        'i' => (
            vec![
                vec![(0.28, 0.66), (0.28, 0.0)],
                dot_poly(0.28, 0.88, 0.035),
            ],
            0.55,
        ),
        'j' => {
            let mut p = vec![(0.38, 0.66), (0.38, -0.10)];
            p.extend(arc_pts(0.24, -0.10, 0.14, 0.18, 0.0, -170.0, 8));
            (vec![p, dot_poly(0.38, 0.88, 0.035)], 0.56)
        }
        'k' => (
            vec![
                vec![(0.10, 1.0), (0.10, 0.0)],
                vec![(0.54, 0.66), (0.10, 0.26)],
                vec![(0.24, 0.38), (0.56, 0.0)],
            ],
            0.64,
        ),
        'l' => (
            vec![vec![(0.28, 1.0), (0.28, 0.06), (0.36, 0.0)]],
            0.55,
        ),
        'm' => {
            let p1 = vec![(0.08, 0.66), (0.08, 0.0)];
            let mut p2 = arc_pts(0.25, 0.46, 0.17, 0.22, 180.0, 0.0, 8);
            p2.push((0.42, 0.0));
            let mut p3 = arc_pts(0.59, 0.46, 0.17, 0.22, 180.0, 0.0, 8);
            p3.push((0.76, 0.0));
            (vec![p1, p2, p3], 0.82)
        }
        'n' => {
            let mut arch = arc_pts(0.33, 0.46, 0.23, 0.22, 180.0, 0.0, 10);
            arch.push((0.56, 0.0));
            (vec![vec![(0.10, 0.66), (0.10, 0.0)], arch], 0.68)
        }
        'o' => (
            vec![arc_pts(0.34, 0.34, 0.24, 0.34, 0.0, 360.0, 18)],
            0.68,
        ),
        'p' => (
            vec![
                vec![(0.10, 0.66), (0.10, -0.28)],
                arc_pts(0.34, 0.34, 0.24, 0.34, 0.0, 360.0, 18),
            ],
            0.68,
        ),
        'q' => (
            vec![
                vec![(0.56, 0.66), (0.56, -0.28)],
                arc_pts(0.33, 0.34, 0.23, 0.34, 0.0, 360.0, 18),
            ],
            0.68,
        ),
        'r' => {
            let arch = arc_pts(0.34, 0.44, 0.20, 0.24, 180.0, 20.0, 10);
            (vec![vec![(0.14, 0.66), (0.14, 0.0)], arch], 0.58)
        }
        's' => {
            let mut p = arc_pts(0.33, 0.51, 0.21, 0.17, 25.0, 260.0, 10);
            p.extend(arc_pts(0.33, 0.17, 0.22, 0.17, 80.0, -155.0, 10));
            (vec![p], 0.64)
        }
        't' => {
            let mut p = vec![(0.28, 0.92), (0.28, 0.10)];
            p.extend(arc_pts(0.38, 0.10, 0.10, 0.10, 180.0, 330.0, 6));
            (vec![p, vec![(0.12, 0.66), (0.48, 0.66)]], 0.58)
        }
        'u' => {
            let mut p = vec![(0.10, 0.66), (0.10, 0.22)];
            p.extend(arc_pts(0.33, 0.22, 0.23, 0.22, 180.0, 360.0, 10));
            p.push((0.56, 0.66));
            (vec![p, vec![(0.56, 0.66), (0.56, 0.0)]], 0.68)
        }
        'v' => (vec![vec![(0.08, 0.66), (0.33, 0.0), (0.58, 0.66)]], 0.66),
        'w' => (
            vec![vec![
                (0.06, 0.66),
                (0.22, 0.0),
                (0.40, 0.52),
                (0.58, 0.0),
                (0.74, 0.66),
            ]],
            0.80,
        ),
        'x' => (
            vec![
                vec![(0.08, 0.66), (0.56, 0.0)],
                vec![(0.08, 0.0), (0.56, 0.66)],
            ],
            0.64,
        ),
        'y' => (
            vec![
                vec![(0.08, 0.66), (0.34, 0.0)],
                vec![(0.58, 0.66), (0.20, -0.28)],
            ],
            0.66,
        ),
        'z' => (
            vec![vec![(0.08, 0.66), (0.56, 0.66), (0.08, 0.0), (0.56, 0.0)]],
            0.64,
        ),

        '{' => (
            vec![vec![
                (0.42, 1.0),
                (0.30, 0.94),
                (0.30, 0.58),
                (0.18, 0.50),
                (0.30, 0.42),
                (0.30, 0.06),
                (0.42, 0.0),
            ]],
            0.60,
        ),
        '|' => (vec![vec![(0.28, 1.04), (0.28, -0.14)]], 0.56),
        '}' => (
            vec![vec![
                (0.18, 1.0),
                (0.30, 0.94),
                (0.30, 0.58),
                (0.42, 0.50),
                (0.30, 0.42),
                (0.30, 0.06),
                (0.18, 0.0),
            ]],
            0.60,
        ),
        '~' => {
            let mut p = arc_pts(0.22, 0.52, 0.14, 0.10, 160.0, 0.0, 8);
            p.extend(arc_pts(0.48, 0.52, 0.14, 0.10, 180.0, 340.0, 8));
            (vec![p], 0.70)
        }

        // Engineering symbols
        'Ø' | '∅' | '⌀' => (
            vec![
                circle_pts(0.38, 0.50, 0.32, 22),
                vec![(0.10, 0.04), (0.66, 0.96)],
            ],
            0.76,
        ),
        'ø' => (
            vec![
                circle_pts(0.34, 0.34, 0.25, 18),
                vec![(0.10, 0.0), (0.58, 0.68)],
            ],
            0.68,
        ),
        '°' => (vec![circle_pts(0.28, 0.85, 0.13, 14)], 0.56),
        '±' => (
            vec![
                vec![(0.12, 0.58), (0.58, 0.58)],
                vec![(0.35, 0.35), (0.35, 0.81)],
                vec![(0.12, 0.14), (0.58, 0.14)],
            ],
            0.70,
        ),
        '²' => {
            let mut p = arc_pts(0.30, 0.86, 0.14, 0.14, 175.0, -15.0, 8);
            p.push((0.16, 0.50));
            p.push((0.44, 0.50));
            (vec![p], 0.60)
        }
        '³' => {
            let top = arc_pts(0.29, 0.87, 0.13, 0.13, 150.0, -90.0, 8);
            let bot = arc_pts(0.29, 0.62, 0.13, 0.13, 90.0, -155.0, 8);
            (vec![top, bot], 0.60)
        }

        // Rebar grade symbols: Φ (HPB300 / Grade I) and 0x82..=0x86
        'Φ' | 'φ' | 'ϕ' | '\u{0082}' => (
            vec![
                circle_pts(0.38, 0.50, 0.30, 22),
                vec![(0.38, 0.0), (0.38, 1.0)],
            ],
            0.76,
        ),
        '\u{0083}' => (
            vec![
                circle_pts(0.38, 0.54, 0.28, 20),
                vec![(0.38, 0.10), (0.38, 1.0)],
                vec![(0.12, 0.04), (0.64, 0.04)],
            ],
            0.76,
        ),
        '\u{0084}' => (
            vec![
                circle_pts(0.38, 0.54, 0.28, 20),
                vec![(0.32, 0.10), (0.32, 1.0)],
                vec![(0.44, 0.10), (0.44, 1.0)],
                vec![(0.12, 0.04), (0.64, 0.04)],
            ],
            0.76,
        ),
        '\u{0085}' => (
            vec![
                circle_pts(0.38, 0.56, 0.27, 20),
                vec![(0.38, 0.14), (0.38, 1.0)],
                vec![(0.12, 0.08), (0.64, 0.08)],
                vec![(0.12, 0.0), (0.64, 0.0)],
            ],
            0.76,
        ),
        '\u{0086}' => (
            vec![
                circle_pts(0.34, 0.50, 0.28, 20),
                vec![(0.34, 0.0), (0.34, 1.0)],
                vec![(0.58, 0.68), (0.58, 0.98), (0.72, 0.90), (0.58, 0.82), (0.72, 0.68)],
            ],
            0.78,
        ),
        'Ⅰ' => (
            vec![
                vec![(0.20, 1.0), (0.50, 1.0)],
                vec![(0.35, 0.0), (0.35, 1.0)],
                vec![(0.20, 0.0), (0.50, 0.0)],
            ],
            0.70,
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
                (0.55..=0.85).contains(&glyph.advance),
                "ASCII '{ch}' advance {} out of 0.55..=0.85",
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
