//! Complex linetype arc-length stepper for world-space polylines.
//!
//! Expands AutoCAD `LineType` patterns containing embedded text (`---GAS---`, `---煤---`)
//! or embedded shapes (`ZIG`, `BOX`, `CIRC1`, `TRACK1`, `BAT`) into world-space dash
//! polylines, positioned/rotated text anchors, and world-space shape stroke polylines.

use acadrust::tables::{LineType, LineTypeComplexContent, LineTypeElement};
use acadrust::{CadDocument, Handle};
use cad_kernel::ScaleContext;
use cad_shx::{shape_refs::ShapeRef, ShxFontRegistry, ShxStroke};
use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::path::{Path, PathBuf};

/// Maximum pattern repetitions emitted per polyline to prevent DoS on huge entities.
const MAX_REPS: usize = 4096;
const DOT_THRESHOLD: f64 = 1e-9;

/// Source entities, not repeated draws in INSERTs, viewports, or PDF pages.
/// Handles are local to a drawing, including when an XREF reuses a host handle.
#[derive(Clone, Debug, Default)]
pub(crate) struct RepLimitHits(HashMap<PathBuf, HashSet<Handle>>);

impl RepLimitHits {
    pub(crate) fn record(&mut self, drawing: &Path, handle: Handle) {
        if let Some(handles) = self.0.get_mut(drawing) {
            handles.insert(handle);
        } else {
            self.0.insert(drawing.to_owned(), HashSet::from([handle]));
        }
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        for (drawing, handles) in &other.0 {
            self.0.entry(drawing.clone()).or_default().extend(handles);
        }
    }

    pub(crate) fn append_reason(&self, reasons: &mut Vec<String>) {
        let count: usize = self.0.values().map(HashSet::len).sum();
        if count != 0 {
            reasons.push(format!(
                "resource_limit_exceeded(complex_linetype_rep_limit={count})"
            ));
        }
    }
}

/// Embedded text element emitted along a complex linetype path.
#[derive(Debug, Clone)]
pub struct ComplexLinetypeText {
    pub text: String,
    /// An end of the baseline: the left one for `align_x` 0, the right one for 1.
    pub anchor: [f64; 2],
    pub align_x: f32,
    pub height: f64,
    pub rotation_rad: f64,
}

impl ComplexLinetypeText {
    /// The mark leads to the left end of the baseline of a text turned by `rotation_rad`.
    fn new(text: &str, anchor: [f64; 2], height: f64, rotation_rad: f64) -> Self {
        Self { text: text.to_string(), anchor, align_x: 0.0, height, rotation_rad }
    }

    /// The text upside down in the same place: its baseline ends where its top left corner was.
    fn flipped(mut self, rotation_rad: f64) -> Self {
        let (sin, cos) = self.rotation_rad.sin_cos();
        self.anchor[0] -= self.height * sin;
        self.anchor[1] += self.height * cos;
        self.align_x = 1.0;
        self.rotation_rad = rotation_rad;
        self
    }
}

/// Output of expanding a complex linetype along a polyline.
#[derive(Debug, Clone, Default)]
pub struct ComplexLinetypeOutput {
    /// The full path replaces the pattern when it cannot fit the repetition budget.
    pub rep_limited: bool,
    /// Solid dash polylines emitted along the path.
    pub dashes: Vec<Vec<[f64; 2]>>,
    /// Embedded text elements (e.g. `---GAS---`, `---煤---`).
    pub texts: Vec<ComplexLinetypeText>,
    /// Embedded shape stroke polylines (in world coords, e.g. ZIG/BOX/CIRC1/TRACK1).
    pub shape_strokes: Vec<Vec<[f64; 2]>>,
    /// Some of the strokes are placeholders for a shape whose file is missing.
    pub placeholder_shapes: bool,
}

/// Where the shapes of a linetype come from: the styles of its document and the loaded files.
#[derive(Clone, Copy)]
pub struct ShapeFonts<'a> {
    pub doc: &'a CadDocument,
    pub registry: Option<&'a ShxFontRegistry>,
}

/// The strokes of one pattern element before they are placed on the path.
#[derive(Default)]
struct MarkGlyph {
    strokes: Vec<ShxStroke>,
    placeholder: bool,
}

impl MarkGlyph {
    fn of(element: &LineTypeElement, eff_scale: f64, fonts: ShapeFonts<'_>) -> Self {
        let Some(mark) = &element.complex else {
            return Self::default();
        };
        let LineTypeComplexContent::Shape { shape_number } = mark.content else {
            return Self::default();
        };
        if shape_number <= 0 {
            return Self::default();
        }
        let height = mark_height(mark.scale, eff_scale);
        let shape = ShapeRef::of_linetype_mark(fonts.doc, mark, shape_number);
        if let Some(strokes) = shape.strokes(fonts.registry, height) {
            return Self { strokes, placeholder: false };
        }
        let r = 0.5 * height;
        Self {
            strokes: vec![vec![(-r, 0.0), (0.0, r), (r, 0.0), (0.0, -r), (-r, 0.0)]],
            placeholder: true,
        }
    }
}

fn mark_height(scale: f64, eff_scale: f64) -> f64 {
    let scale = if scale.is_finite() { scale.abs() } else { 1.0 };
    (scale * eff_scale).max(1e-3)
}

/// Returns true if `lt` contains at least one element with `complex.is_some()`.
pub fn is_complex_linetype(lt: &LineType) -> bool {
    lt.elements.iter().any(|e| e.complex.is_some())
}

/// Step a complex linetype along a world-space polyline `pts` (supports closed polylines),
/// honoring `ltscale` (`entity_ltscale * global_ltscale`), `complex.absolute_rotation`,
/// `complex.upright` (`U=` auto-flip when angle in `(PI/2, 3*PI/2)`), and `complex.offset`
/// (`[along, perp]`). Caps total emitted repetitions per polyline (`4096`) to prevent DoS.
pub fn expand_complex_linetype(
    pts: &[[f64; 2]],
    closed: bool,
    lt: &LineType,
    ltscale: f64,
    fonts: ShapeFonts<'_>,
) -> ComplexLinetypeOutput {
    if pts.len() < 2 {
        return ComplexLinetypeOutput {
            dashes: if pts.is_empty() {
                Vec::new()
            } else {
                vec![pts.to_vec()]
            },
            ..Default::default()
        };
    }

    let (path, cum_len) = build_path_and_cum_len(pts, closed);
    let total_len = cum_len.last().copied().unwrap_or(0.0);

    if !total_len.is_finite() || total_len <= 1e-9 || !is_complex_linetype(lt) {
        return ComplexLinetypeOutput {
            dashes: if path.len() >= 2 {
                vec![path]
            } else {
                Vec::new()
            },
            ..Default::default()
        };
    }

    let eff_scale = if ltscale.is_finite() && ltscale > 1e-9 {
        ltscale
    } else {
        1.0
    };

    // Dot elements do not advance the cursor and cannot cover any of the path.
    let pattern_len: f64 = lt
        .elements
        .iter()
        .map(|e| {
            if e.length.is_finite() {
                e.length.abs() * eff_scale
            } else {
                0.0
            }
        })
        .filter(|&step| step > DOT_THRESHOLD)
        .sum();

    if !pattern_len.is_finite() || pattern_len <= DOT_THRESHOLD {
        return ComplexLinetypeOutput {
            dashes: vec![path],
            ..Default::default()
        };
    }

    // Decide before allocating any marks. Exactly MAX_REPS complete cycles fit.
    if total_len > pattern_len * MAX_REPS as f64 {
        return ComplexLinetypeOutput {
            dashes: vec![path],
            rep_limited: true,
            ..Default::default()
        };
    }

    let reps = (total_len / pattern_len).ceil() as usize;
    let mut out = ComplexLinetypeOutput::default();
    let glyphs: Vec<MarkGlyph> =
        lt.elements.iter().map(|e| MarkGlyph::of(e, eff_scale, fonts)).collect();
    let mut cursor = 0.0f64;

    let end = total_len + ScaleContext::coord_eq_eps(total_len, 0.0);
    'outer: for _ in 0..reps {
        let start = cursor;
        for (elem, glyph) in lt.elements.iter().zip(&glyphs) {
            let seg_len = if elem.length.is_finite() {
                elem.length * eff_scale
            } else {
                0.0
            };
            // A mark without length still belongs to the pattern that ends with the path.
            let marks_the_end =
                elem.complex.is_some() && seg_len.abs() <= DOT_THRESHOLD && cursor > start;
            if cursor >= total_len - 1e-9 && !marks_the_end {
                break 'outer;
            }

            // The offset of a mark starts where its own element ends.
            let mark_s = cursor + seg_len.abs();
            if let Some(cx) = elem.complex.as_ref().filter(|_| mark_s <= end) {
                if let Some((pos, tangent)) = sample_along_path(&path, &cum_len, mark_s) {
                    let raw_rot = if cx.absolute_rotation {
                        cx.rotation
                    } else {
                        tangent + cx.rotation
                    };
                    let path_rot =
                        normalize_angle_neg_pi_pi(if raw_rot.is_finite() { raw_rot } else { 0.0 });
                    let flip = cx.upright && path_rot.abs() > FRAC_PI_2 + 1e-9;
                    let rot = if flip { path_rot - PI.copysign(path_rot) } else { path_rot };

                    let (sin_t, cos_t) = tangent.sin_cos();
                    let along = if cx.offset[0].is_finite() {
                        cx.offset[0] * eff_scale
                    } else {
                        0.0
                    };
                    let perp = if cx.offset[1].is_finite() {
                        cx.offset[1] * eff_scale
                    } else {
                        0.0
                    };
                    let anchor = [
                        pos[0] + along * cos_t - perp * sin_t,
                        pos[1] + along * sin_t + perp * cos_t,
                    ];
                    match &cx.content {
                        LineTypeComplexContent::Text { text } => {
                            if !text.trim().is_empty() {
                                let height = mark_height(cx.scale, eff_scale);
                                let txt = ComplexLinetypeText::new(text, anchor, height, path_rot);
                                out.texts.push(if flip { txt.flipped(rot) } else { txt });
                            }
                        }
                        LineTypeComplexContent::Shape { .. } => {
                            out.placeholder_shapes |= glyph.placeholder;
                            let (sin_r, cos_r) = rot.sin_cos();
                            for stroke in glyph.strokes.iter().filter(|pl| pl.len() >= 2) {
                                let placed = stroke.iter().map(|&(lx, ly)| {
                                    [
                                        anchor[0] + lx * cos_r - ly * sin_r,
                                        anchor[1] + lx * sin_r + ly * cos_r,
                                    ]
                                });
                                out.shape_strokes.push(placed.collect());
                            }
                        }
                    }
                }
            }

            if seg_len > DOT_THRESHOLD {
                let end_s = (cursor + seg_len).min(total_len);
                if end_s > cursor + 1e-9 {
                    let sub = extract_polyline_interval(&path, &cum_len, cursor, end_s);
                    if sub.len() >= 2 {
                        out.dashes.push(sub);
                    }
                }
                cursor += seg_len;
            } else if seg_len.abs() <= DOT_THRESHOLD {
                // Zero-length element: emit a tiny dot segment unless it only carries a complex mark.
                if elem.complex.is_none() {
                    if let Some((pos, tangent)) = sample_along_path(&path, &cum_len, cursor) {
                        let dot_len = (0.01 * eff_scale)
                            .clamp(1e-4, 0.05)
                            .min((total_len - cursor).max(1e-5));
                        let (sin_t, cos_t) = tangent.sin_cos();
                        out.dashes.push(vec![
                            pos,
                            [pos[0] + cos_t * dot_len, pos[1] + sin_t * dot_len],
                        ]);
                    }
                }
            } else {
                // Negative length: gap/space
                cursor += seg_len.abs();
            }
        }
    }

    out
}

fn build_path_and_cum_len(pts: &[[f64; 2]], closed: bool) -> (Vec<[f64; 2]>, Vec<f64>) {
    let mut path: Vec<[f64; 2]> = pts
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .collect();
    if closed && path.len() >= 2 {
        let first = path[0];
        let last = path[path.len() - 1];
        if (last[0] - first[0]).hypot(last[1] - first[1]) > 1e-12 {
            path.push(first);
        }
    }
    let mut cum_len = Vec::with_capacity(path.len());
    let mut acc = 0.0f64;
    if !path.is_empty() {
        cum_len.push(0.0);
        for w in path.windows(2) {
            acc += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
            cum_len.push(acc);
        }
    }
    (path, cum_len)
}

fn normalize_angle_neg_pi_pi(angle: f64) -> f64 {
    let mut a = angle.rem_euclid(TAU);
    if a > PI {
        a -= TAU;
    }
    a
}

fn segment_tangent(path: &[[f64; 2]], seg_idx: usize) -> f64 {
    let n = path.len();
    if n < 2 {
        return 0.0;
    }
    let max_seg = n - 2;
    let clamped = seg_idx.min(max_seg);
    for idx in clamped..=max_seg {
        let dx = path[idx + 1][0] - path[idx][0];
        let dy = path[idx + 1][1] - path[idx][1];
        if dx * dx + dy * dy > 1e-24 {
            return dy.atan2(dx);
        }
    }
    for idx in (0..clamped).rev() {
        let dx = path[idx + 1][0] - path[idx][0];
        let dy = path[idx + 1][1] - path[idx][1];
        if dx * dx + dy * dy > 1e-24 {
            return dy.atan2(dx);
        }
    }
    0.0
}

fn sample_along_path(path: &[[f64; 2]], cum_len: &[f64], s: f64) -> Option<([f64; 2], f64)> {
    if path.len() < 2 || cum_len.len() != path.len() {
        return None;
    }
    let total = *cum_len.last()?;
    let target = s.clamp(0.0, total);
    let idx = cum_len
        .partition_point(|&d| d < target)
        .saturating_sub(1)
        .min(path.len() - 2);
    let s0 = cum_len[idx];
    let s1 = cum_len[idx + 1];
    let seg_len = s1 - s0;
    let t = if seg_len > 1e-12 {
        ((target - s0) / seg_len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let a = path[idx];
    let b = path[idx + 1];
    let pos = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    let tangent = segment_tangent(path, idx);
    Some((pos, tangent))
}

fn extract_polyline_interval(
    path: &[[f64; 2]],
    cum_len: &[f64],
    start_s: f64,
    end_s: f64,
) -> Vec<[f64; 2]> {
    if path.len() < 2 || cum_len.len() != path.len() || end_s <= start_s + 1e-12 {
        return Vec::new();
    }
    let Some((start_pt, _)) = sample_along_path(path, cum_len, start_s) else {
        return Vec::new();
    };
    let Some((end_pt, _)) = sample_along_path(path, cum_len, end_s) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(4);
    out.push(start_pt);

    let first_mid = cum_len.partition_point(|&d| d <= start_s + 1e-9);
    for (idx, &d) in cum_len.iter().enumerate().skip(first_mid) {
        if d >= end_s - 1e-9 {
            break;
        }
        let pt = path[idx];
        if let Some(&prev) = out.last() {
            if (pt[0] - prev[0]).hypot(pt[1] - prev[1]) > 1e-9 {
                out.push(pt);
            }
        }
    }

    if let Some(&prev) = out.last() {
        if (end_pt[0] - prev[0]).hypot(end_pt[1] - prev[1]) > 1e-9 {
            out.push(end_pt);
        }
    }

    if out.len() >= 2 {
        out
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::tables::{LineTypeComplexData, TextStyle};

    fn make_gas_linetype(upright: bool, absolute_rotation: bool, rotation: f64) -> LineType {
        let mut lt = LineType::new("GAS_LINE");
        lt.add_element(LineTypeElement::dash(2.0));
        let mut gap1 = LineTypeElement::space(0.5);
        gap1.complex = Some(LineTypeComplexData {
            content: LineTypeComplexContent::Text {
                text: "GAS".to_string(),
            },
            scale: 0.4,
            rotation,
            absolute_rotation,
            upright,
            offset: [0.0, -0.2],
            ..LineTypeComplexData::default()
        });
        lt.add_element(gap1);
        lt.add_element(LineTypeElement::space(1.5));
        lt.pattern_length = 4.0;
        lt
    }

    fn no_fonts(doc: &CadDocument) -> ShapeFonts<'_> {
        ShapeFonts { doc, registry: None }
    }

    /// `length` of the element that carries the shape, `x` and `rotation` of the mark, at scale 1.
    fn shape_element(font: Handle, number: i16, [length, x, rotation]: [f64; 3]) -> LineTypeElement {
        let mut element = LineTypeElement::space(length);
        element.complex = Some(LineTypeComplexData {
            content: LineTypeComplexContent::Shape { shape_number: number },
            style_handle: font,
            offset: [x, 0.0],
            rotation,
            ..LineTypeComplexData::default()
        });
        element
    }

    fn doc_with_shape_file(font_file: &str) -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let mut style = TextStyle::new("");
        style.handle = doc.allocate_handle();
        style.font_file = font_file.into();
        style.is_shape_file = true;
        let handle = style.handle;
        doc.text_styles.add_allow_duplicate(style);
        (doc, handle)
    }

    fn linetype_of(elements: Vec<LineTypeElement>) -> LineType {
        let mut lt = LineType::new("FENCE");
        lt.elements = elements;
        lt
    }

    fn assert_near(points: &[[f64; 2]], expected: &[[f64; 2]]) {
        assert_eq!(points.len(), expected.len(), "{points:?}");
        for (p, e) in points.iter().zip(expected) {
            assert!((p[0] - e[0]).hypot(p[1] - e[1]) < 1e-9, "{points:?} != {expected:?}");
        }
    }

    #[test]
    fn test_horizontal_and_corner_gas_linetype() {
        let doc = CadDocument::new();
        let lt = make_gas_linetype(true, false, 0.0);
        assert!(is_complex_linetype(&lt));

        // 10-unit L-shaped polyline: (0,0) -> (5,0) -> (5,5)
        let pts = [[0.0, 0.0], [5.0, 0.0], [5.0, 5.0]];
        let out = expand_complex_linetype(&pts, false, &lt, 1.0, no_fonts(&doc));

        assert_eq!(out.dashes.len(), 3);
        // Texts at the ends of their gap elements, 2.5 and 6.5; the third pattern has no room left.
        assert_eq!(out.texts.len(), 2);
        assert_eq!(out.texts[0].text, "GAS");
        // First dash [0..2], text at 2.5 on the horizontal segment with perp=-0.2 -> (2.5, -0.2)
        assert!((out.texts[0].anchor[0] - 2.5).abs() < 1e-6);
        assert!((out.texts[0].anchor[1] - (-0.2)).abs() < 1e-6);
        assert!((out.texts[0].rotation_rad - 0.0).abs() < 1e-6);
        assert!((out.texts[0].height - 0.4).abs() < 1e-6);

        // Second pattern dash spans [4..6], crossing corner (5,0)!
        assert!(out.dashes[1].len() == 3);
        assert!((out.dashes[1][1][0] - 5.0).abs() < 1e-6);
        assert!((out.dashes[1][1][1] - 0.0).abs() < 1e-6);

        // Second text at 6.5 on the vertical segment (5, 1.5), tangent=+PI/2, perp=-0.2 => x=5.2, y=1.5
        assert!((out.texts[1].anchor[0] - 5.2).abs() < 1e-6);
        assert!((out.texts[1].anchor[1] - 1.5).abs() < 1e-6);
        assert!((out.texts[1].rotation_rad - FRAC_PI_2).abs() < 1e-6);
    }

    #[test]
    fn test_slanted_and_upright_flip() {
        let doc = CadDocument::new();
        // Reverse horizontal line: tangent = PI
        let pts_rev = [[10.0, 0.0], [0.0, 0.0]];
        let lt_upright = make_gas_linetype(true, false, 0.0);
        let out_up = expand_complex_linetype(&pts_rev, false, &lt_upright, 1.0, no_fonts(&doc));
        assert!(!out_up.texts.is_empty());
        assert!(out_up.texts[0].rotation_rad.abs() < 1e-6);

        let lt_raw = make_gas_linetype(false, false, 0.0);
        let out_raw = expand_complex_linetype(&pts_rev, false, &lt_raw, 1.0, no_fonts(&doc));
        assert!((out_raw.texts[0].rotation_rad.abs() - PI).abs() < 1e-6);

        // Reverse diagonal (-1, -1) -> tangent = -3*PI/4 -> upright flips to +PI/4
        let pts_diag = [[10.0, 10.0], [0.0, 0.0]];
        let out_diag = expand_complex_linetype(&pts_diag, false, &lt_upright, 1.0, no_fonts(&doc));
        assert!((out_diag.texts[0].rotation_rad - std::f64::consts::FRAC_PI_4).abs() < 1e-6);

        // Absolute rotation ignores segment tangent
        let lt_abs = make_gas_linetype(false, true, 0.5);
        let out_abs = expand_complex_linetype(&pts_diag, false, &lt_abs, 1.0, no_fonts(&doc));
        assert!((out_abs.texts[0].rotation_rad - 0.5).abs() < 1e-6);
    }

    /// The four corners of a text of the given width.
    fn corners(text: &ComplexLinetypeText, width: f64) -> [[f64; 2]; 4] {
        let (sin, cos) = text.rotation_rad.sin_cos();
        let left = -width * f64::from(text.align_x);
        let mut corners = [(0.0, 0.0), (width, 0.0), (0.0, text.height), (width, text.height)].map(
            |(x, y)| {
                let x = x + left;
                [text.anchor[0] + x * cos - y * sin, text.anchor[1] + x * sin + y * cos]
                    .map(|v| (v * 1e9).round() / 1e9 + 0.0)
            },
        );
        corners.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        corners
    }

    /// Upright text is only turned around, it does not leave the gap (#803).
    #[test]
    fn a_flipped_text_covers_the_same_place() {
        let doc = CadDocument::new();
        let text_on = |pts: [[f64; 2]; 2], upright| {
            let linetype = make_gas_linetype(upright, false, 0.0);
            expand_complex_linetype(&pts, false, &linetype, 1.0, no_fonts(&doc)).texts.remove(0)
        };
        for start in [[10.0, 0.0], [10.0, 10.0], [6.0, 10.0], [10.0, -7.0]] {
            let (raw, upright) = (text_on([start, [0.0; 2]], false), text_on([start, [0.0; 2]], true));
            assert!((raw.rotation_rad - upright.rotation_rad).abs() > 3.0, "{start:?} is not flipped");
            assert_eq!(corners(&raw, 0.9), corners(&upright, 0.9), "{start:?}");
        }
        let forward = text_on([[0.0; 2], [10.0, 0.0]], true);
        assert_eq!(corners(&forward, 0.9), [[2.5, -0.2], [2.5, 0.2], [3.4, -0.2], [3.4, 0.2]]);
    }

    /// The standard box fence: the box fills the gap, on every side of a closed path (#803).
    #[test]
    fn a_box_fills_the_gap_of_its_linetype() {
        let (doc, font) = doc_with_shape_file("ltypeshp.shx");
        let lt = linetype_of(vec![
            LineTypeElement::dash(3.0),
            shape_element(font, 132, [1.0, -1.0, 0.0]),
            LineTypeElement::space(1.0),
            LineTypeElement::dash(5.0),
        ]);
        let square = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let out = expand_complex_linetype(&square, true, &lt, 1.0, no_fonts(&doc));
        assert!(!out.placeholder_shapes);
        assert_eq!(out.shape_strokes.len(), 4);
        assert_near(
            &out.shape_strokes[0],
            &[[3.0, 0.0], [3.0, 1.0], [5.0, 1.0], [5.0, -1.0], [3.0, -1.0], [3.0, 0.0]],
        );
        assert_near(
            &out.shape_strokes[1],
            &[[10.0, 3.0], [9.0, 3.0], [9.0, 5.0], [11.0, 5.0], [11.0, 3.0], [10.0, 3.0]],
        );
        assert_near(&out.dashes[0], &[[0.0, 0.0], [3.0, 0.0]]);
        assert_near(&out.dashes[1], &[[5.0, 0.0], [10.0, 0.0]]);
    }

    /// The mark of the last element belongs to the path when that element ends with it (#803).
    #[test]
    fn a_mark_at_the_very_end_of_the_path_is_drawn() {
        let (doc, font) = doc_with_shape_file("ltypeshp.shx");
        let gap = |length, x| shape_element(font, 132, [length, x, 0.0]);
        let marked_gap = linetype_of(vec![LineTypeElement::dash(10.0), gap(5.0, -4.0)]);
        let marked_dot =
            linetype_of(vec![LineTypeElement::dash(10.0), LineTypeElement::space(5.0), gap(0.0, -4.0)]);
        let square = [[0.0, 0.0], [15.0, 0.0], [15.0, 15.0], [0.0, 15.0]];
        // The lengths of a slanted line add up with rounding errors that grow with the scale.
        for scale in [1e-3, 1.0, 0.1 + 0.2, 1e6 / 3.0] {
            for lt in [&marked_gap, &marked_dot] {
                let marks = |points: &[[f64; 2]], closed| {
                    let points: Vec<_> = points.iter().map(|p| p.map(|v| v * scale)).collect();
                    let out = expand_complex_linetype(&points, closed, lt, scale, no_fonts(&doc));
                    out.shape_strokes.len()
                };
                let start = |length: f64| [[0.0, 0.0], [length * 0.6, length * 0.8]];
                assert_eq!(marks(&start(30.0), false), 2, "{scale}");
                assert_eq!(marks(&start(300.0), false), 20, "{scale}");
                assert_eq!(marks(&start(29.0), false), 1, "{scale}: the second one is beyond the end");
                assert_eq!(marks(&square, true), 4, "{scale}");
            }
        }
        let line = [[0.0, 0.0], [30.0, 0.0]];
        let out = expand_complex_linetype(&line, false, &marked_gap, 1.0, no_fonts(&doc));
        assert_eq!(out.shape_strokes[1][0], [26.0, 0.0]);
    }

    /// The standard zigzag: each half turn joins the peak before it, at any scale (#803).
    #[test]
    fn zigzag_marks_join_into_one_line() {
        let (doc, font) = doc_with_shape_file("ltypeshp.shx");
        let lt = linetype_of(vec![
            shape_element(font, 131, [1.0, -1.0, 0.0]),
            shape_element(font, 131, [2.0, 1.0, PI]),
            LineTypeElement::space(1.0),
        ]);
        for scale in [1.0, 250.0] {
            let line = [[0.0, 0.0], [8.0 * scale, 0.0]];
            let out = expand_complex_linetype(&line, false, &lt, scale, no_fonts(&doc));
            let at = |x: f64, y: f64| [x * scale, y * scale];
            assert_eq!(out.shape_strokes.len(), 4);
            assert_near(&out.shape_strokes[0], &[at(0.0, 0.0), at(1.0, 1.0), at(2.0, 0.0)]);
            assert_near(&out.shape_strokes[1], &[at(4.0, 0.0), at(3.0, -1.0), at(2.0, 0.0)]);
            assert_near(&out.shape_strokes[2], &[at(4.0, 0.0), at(5.0, 1.0), at(6.0, 0.0)]);
        }
    }

    /// Only the shapes of `ltypeshp.shx` have a built-in outline (#803).
    #[test]
    fn a_shape_of_another_file_is_a_placeholder() {
        let line = [[0.0, 0.0], [10.0, 0.0]];
        for (font_file, number, known) in
            [("ltypeshp.shx", 132, true), ("ltypeshp.shx", 135, false), ("other.shx", 132, false)]
        {
            let (doc, font) = doc_with_shape_file(font_file);
            for (style, known) in [(font, known), (Handle::NULL, false)] {
                let mark = shape_element(style, number, [4.0, 0.0, 0.0]);
                let lt = linetype_of(vec![mark, LineTypeElement::space(6.0)]);
                let out = expand_complex_linetype(&line, false, &lt, 1.0, no_fonts(&doc));
                assert_eq!(out.placeholder_shapes, !known, "{font_file} {number} {style:?}");
                assert_eq!(out.shape_strokes.len(), 1);
                if !known {
                    let diamond = [[3.5, 0.0], [4.0, 0.5], [4.5, 0.0], [4.0, -0.5], [3.5, 0.0]];
                    assert_near(&out.shape_strokes[0], &diamond);
                }
            }
        }
    }

    #[test]
    fn test_fallback_and_dos_cap() {
        let doc = CadDocument::new();
        let simple = LineType::dashed();
        assert!(!is_complex_linetype(&simple));
        let pts = [[0.0, 0.0], [10.0, 0.0]];
        let out_simple = expand_complex_linetype(&pts, false, &simple, 1.0, no_fonts(&doc));
        assert_eq!(out_simple.dashes.len(), 1);
        assert!(out_simple.texts.is_empty());

        let lt = make_gas_linetype(true, false, 0.0);
        let at_limit = [[0.0, 0.0], [MAX_REPS as f64 * lt.pattern_length, 0.0]];
        let exact = expand_complex_linetype(&at_limit, false, &lt, 1.0, no_fonts(&doc));
        assert!(!exact.rep_limited);
        assert_eq!(exact.texts.len(), MAX_REPS);
        assert_eq!(exact.dashes.len(), MAX_REPS);

        let huge = [[0.0, 0.0], [1e8, 0.0]];
        let fallback = expand_complex_linetype(&huge, false, &lt, 1.0, no_fonts(&doc));
        assert!(fallback.rep_limited);
        assert_eq!(fallback.dashes, [huge]);
        assert!(fallback.texts.is_empty());

        let over = [at_limit[0], at_limit[1], [at_limit[1][0], 1.0]];
        let solid = expand_complex_linetype(&over, false, &lt, 1.0, no_fonts(&doc));
        assert!(solid.rep_limited);
        assert_eq!(solid.dashes, [over]);
        assert!(solid.texts.is_empty());
        assert!(!expand_complex_linetype(&over, false, &lt, 2.0, no_fonts(&doc)).rep_limited);

        // The closing edge alone puts this shape pattern over budget.
        let shape = linetype_of(vec![
            LineTypeElement::dash(1.0),
            LineTypeElement::space(0.5),
            shape_element(Handle::NULL, 131, [0.0; 3]),
            LineTypeElement::space(0.5),
        ]);
        let triangle = [[0.0, 0.0], [3000.0, 0.0], [3000.0, 4000.0]];
        let closed = expand_complex_linetype(&triangle, true, &shape, 1.0, no_fonts(&doc));
        assert!(closed.rep_limited);
        assert_eq!(
            closed.dashes,
            [[triangle[0], triangle[1], triangle[2], triangle[0]]]
        );
        assert!(closed.shape_strokes.is_empty());
        assert!(!closed.placeholder_shapes, "no mark is drawn, so none is a placeholder");
    }

    #[test]
    fn rep_limit_counts_sources_once_across_pages() {
        let mut hits = RepLimitHits::default();
        let main = Path::new("host.dxf");
        let handle = Handle::new(12);
        hits.record(main, handle);
        hits.record(main, handle);
        let mut page = RepLimitHits::default();
        page.record(main, handle);
        page.record(Path::new("child.dxf"), handle);
        hits.merge(&page);
        let mut reasons = Vec::new();
        hits.append_reason(&mut reasons);
        assert_eq!(
            reasons,
            ["resource_limit_exceeded(complex_linetype_rep_limit=2)"]
        );
    }
}
