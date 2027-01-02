//! Complex linetype arc-length stepper for world-space polylines.
//!
//! Expands AutoCAD `LineType` patterns containing embedded text (`---GAS---`, `---煤---`)
//! or embedded shapes (`ZIG`, `BOX`, `CIRC1`, `TRACK1`, `BAT`) into world-space dash
//! polylines, positioned/rotated text anchors, and world-space shape stroke polylines.

use acadrust::tables::{LineType, LineTypeComplexContent};
use acadrust::Handle;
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
    /// Text origin: the end of the carrying element plus the `X=`/`Y=` offset.
    pub anchor: [f64; 2],
    pub height: f64,
    pub rotation_rad: f64,
    /// Horizontal alignment of `anchor` within the run (`0` = left/start, `1` = right/end).
    pub align_x: f32,
    /// Vertical alignment of `anchor` within the run (`0` = baseline, `1` = top).
    pub align_y: f32,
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
}

/// Returns true if `lt` contains at least one element with `complex.is_some()`.
pub fn is_complex_linetype(lt: &LineType) -> bool {
    lt.elements.iter().any(|e| e.complex.is_some())
}

/// Step a complex linetype along a world-space polyline `pts` (supports closed polylines),
/// honoring `ltscale` (`entity_ltscale * global_ltscale`), `complex.absolute_rotation`,
/// `complex.upright` (`U=` auto-flip when angle in `(PI/2, 3*PI/2)`), and `complex.offset`
/// (`[along, perp]`). Caps total emitted repetitions per polyline (`4096`) to prevent DoS.
///
/// Embedded text and shapes follow AutoCAD's "Text in Custom Linetypes" semantics: the
/// descriptor belongs to the element that precedes it, its origin is that element's *end*
/// (`A,.5,-.2,["GAS",…,X=-.1],-.25` puts the origin at `0.5 + 0.2 - 0.1 = 0.6`), and text is
/// laid out from its lower-left baseline corner. A mark whose origin lies past the end of the
/// path is not drawn, so it never overhangs the last segment.
pub fn expand_complex_linetype(
    pts: &[[f64; 2]],
    closed: bool,
    lt: &LineType,
    ltscale: f64,
    shx_reg: Option<&crate::shx_font::ShxFontRegistry>,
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
    let mut pattern_acc = NeumaierSum::default();
    for e in &lt.elements {
        if e.length.is_finite() {
            let step = e.length.abs() * eff_scale;
            if step > DOT_THRESHOLD {
                pattern_acc.add(step);
            }
        }
    }
    let pattern_len = pattern_acc.value();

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
    let path_slack = path_rounding_slack(&path);

    // Compute cursor from cycle index + compensated intra-cycle offset instead of
    // accumulating across hundreds of cycles, avoiding drift without a wide slack.
    'outer: for rep in 0..reps {
        let mut elem_acc = NeumaierSum::default();
        for elem in &lt.elements {
            let cursor = (rep as f64).mul_add(pattern_len, elem_acc.value());
            if cursor >= total_len - (path_slack + end_ulp_slack(total_len, cursor)) {
                break 'outer;
            }

            let seg_len = if elem.length.is_finite() {
                elem.length * eff_scale
            } else {
                0.0
            };
            // Dots and other sub-threshold elements do not advance the cursor.
            let advance = if seg_len.abs() > DOT_THRESHOLD {
                seg_len.abs()
            } else {
                0.0
            };

            if let Some(cx) = &elem.complex {
                let origin_s = cursor + advance;
                // A mark that ends exactly at the path end (e.g. each PLINEGEN=0 segment run,
                // #1268) is drawn; only an origin truly past the end is dropped.
                let origin_slack = path_slack + end_ulp_slack(total_len, origin_s);
                let sample = if origin_s <= total_len + origin_slack {
                    sample_along_path(&path, &cum_len, origin_s.min(total_len))
                } else {
                    None
                };
                if let Some((pos, tangent)) = sample {
                    let raw_rot = if cx.absolute_rotation {
                        cx.rotation
                    } else {
                        tangent + cx.rotation
                    };
                    let mut rot = normalize_angle_neg_pi_pi(if raw_rot.is_finite() {
                        raw_rot
                    } else {
                        0.0
                    });
                    // `U=` turns the text half a revolution about the middle of its box, so it
                    // reads upright yet still fills the same gap: the opposite corner (right/top)
                    // takes the origin instead of the baseline start.
                    let mut flipped = false;
                    if cx.upright && rot.abs() > FRAC_PI_2 + 1e-9 {
                        rot = if rot > 0.0 { rot - PI } else { rot + PI };
                        flipped = true;
                    }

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
                    let cx_scale = if cx.scale.is_finite() {
                        cx.scale.abs()
                    } else {
                        1.0
                    };
                    let elem_height = (cx_scale * eff_scale).max(1e-3);

                    match &cx.content {
                        LineTypeComplexContent::Text { text } => {
                            if !text.trim().is_empty() {
                                out.texts.push(ComplexLinetypeText {
                                    text: text.clone(),
                                    anchor,
                                    height: elem_height,
                                    rotation_rad: rot,
                                    align_x: if flipped { 1.0 } else { 0.0 },
                                    align_y: if flipped { 1.0 } else { 0.0 },
                                });
                            }
                        }
                        LineTypeComplexContent::Shape { shape_number } => {
                            let strokes = if *shape_number > 0 {
                                shx_reg
                                    .and_then(|reg| reg.get("ltypeshp"))
                                    .and_then(|font| {
                                        font.decode_glyph(*shape_number as u16, elem_height, 1.0)
                                    })
                                    .filter(|s| !s.polylines.is_empty())
                                    .or_else(|| {
                                        super::builtin_shx::decode_builtin_ltype_shape(
                                            *shape_number,
                                            elem_height,
                                        )
                                    })
                            } else {
                                None
                            };

                            if let Some(glyph) = strokes {
                                let (sin_r, cos_r) = rot.sin_cos();
                                for pl in glyph.polylines {
                                    if pl.len() < 2 {
                                        continue;
                                    }
                                    let world_pl: Vec<[f64; 2]> = pl
                                        .into_iter()
                                        .map(|(lx, ly)| {
                                            [
                                                anchor[0] + lx * cos_r - ly * sin_r,
                                                anchor[1] + lx * sin_r + ly * cos_r,
                                            ]
                                        })
                                        .collect();
                                    out.shape_strokes.push(world_pl);
                                }
                            }
                        }
                    }
                }
            }

            if seg_len > DOT_THRESHOLD {
                let end_s = (cursor + seg_len).min(total_len);
                if end_s > cursor {
                    let sub = extract_polyline_interval(&path, &cum_len, cursor, end_s);
                    if sub.len() >= 2 {
                        out.dashes.push(sub);
                    }
                }
                elem_acc.add(seg_len);
            } else if seg_len.abs() <= DOT_THRESHOLD {
                // Zero-length element: emit a tiny dot segment unless it only carries a complex mark.
                if elem.complex.is_none() {
                    let rem = total_len - cursor;
                    if rem > 0.0 {
                        if let Some((pos, tangent)) = sample_along_path(&path, &cum_len, cursor) {
                            let dot_len = (0.01 * eff_scale).clamp(1e-4, 0.05).min(rem);
                            let (sin_t, cos_t) = tangent.sin_cos();
                            out.dashes.push(vec![
                                pos,
                                [pos[0] + cos_t * dot_len, pos[1] + sin_t * dot_len],
                            ]);
                        }
                    }
                }
            } else {
                // Negative length: gap/space
                elem_acc.add(seg_len.abs());
            }
        }
    }

    out
}

#[derive(Clone, Copy, Default)]
struct NeumaierSum {
    sum: f64,
    comp: f64,
}

impl NeumaierSum {
    fn add(&mut self, value: f64) {
        let next = self.sum + value;
        if self.sum.abs() >= value.abs() {
            self.comp += (self.sum - next) + value;
        } else {
            self.comp += (value - next) + self.sum;
        }
        self.sum = next;
    }

    fn value(self) -> f64 {
        self.sum + self.comp
    }
}

/// Tight IEEE-754 rounding slack (4 ULPs of the larger operand), never a bare
/// absolute epsilon or a wide arbitrary multiplier that swallows valid dashes.
fn end_ulp_slack(a: f64, b: f64) -> f64 {
    4.0 * f64::EPSILON * a.abs().max(b.abs())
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
    let mut acc = NeumaierSum::default();
    if !path.is_empty() {
        cum_len.push(0.0);
        for w in path.windows(2) {
            acc.add((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]));
            cum_len.push(acc.value());
        }
    }
    (path, cum_len)
}

fn coord_ulp(v: f64) -> f64 {
    let a = v.abs();
    if !a.is_finite() {
        return 0.0;
    }
    let hi = a.next_up();
    if hi.is_finite() {
        hi - a
    } else {
        a - a.next_down()
    }
}

/// Exact per-segment IEEE-754 rounding error bound for `total_len` from vertex coordinates.
///
/// Each endpoint coordinate is rounded by at most `0.5 * ulp(coord)`, so by the triangle
/// inequality each segment's `hypot(dx, dy)` can differ from its exact length by at most
/// `0.5 * hypot(ulp(x0) + ulp(x1), ulp(y0) + ulp(y1))` plus `0.5 * ulp(seg_len)`. Summing per
/// segment avoids inflating a single-segment bound by `k * path.len() * max_coord` and cannot
/// swallow distinguishable overhangs near large offsets.
fn path_rounding_slack(path: &[[f64; 2]]) -> f64 {
    let mut acc = NeumaierSum::default();
    for w in path.windows(2) {
        let ex = 0.5 * (coord_ulp(w[0][0]) + coord_ulp(w[1][0]));
        let ey = 0.5 * (coord_ulp(w[0][1]) + coord_ulp(w[1][1]));
        let seg_len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        acc.add(ex.hypot(ey) + 0.5 * coord_ulp(seg_len));
    }
    acc.value()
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
    use acadrust::tables::{LineTypeComplexData, LineTypeElement};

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

    fn make_shape_linetype(shape_number: i16) -> LineType {
        let mut lt = LineType::new("FENCE");
        lt.add_element(LineTypeElement::dash(1.0));
        lt.add_element(LineTypeElement::space(0.5));
        let mut shp = LineTypeElement::dot();
        shp.complex = Some(LineTypeComplexData {
            content: LineTypeComplexContent::Shape { shape_number },
            scale: 0.5,
            offset: [0.0, 0.0],
            ..LineTypeComplexData::default()
        });
        lt.add_element(shp);
        lt.add_element(LineTypeElement::space(0.5));
        lt.pattern_length = 2.0;
        lt
    }

    #[test]
    fn test_horizontal_and_corner_gas_linetype() {
        let lt = make_gas_linetype(true, false, 0.0);
        assert!(is_complex_linetype(&lt));

        // 10-unit L-shaped polyline: (0,0) -> (5,0) -> (5,5)
        let pts = [[0.0, 0.0], [5.0, 0.0], [5.0, 5.0]];
        let out = expand_complex_linetype(&pts, false, &lt, 1.0, None);

        assert_eq!(out.dashes.len(), 3);
        // The text rides on the 0.5 gap, so its origin is that gap's end: s=2.5 and s=6.5.
        // The third cycle's gap starts at the path end (s=10.0), so it draws no text.
        assert_eq!(out.texts.len(), 2);
        assert_eq!(out.texts[0].text, "GAS");
        // First gap [2..2.5] on the horizontal segment with perp=-0.2 -> (2.5, -0.2)
        assert!((out.texts[0].anchor[0] - 2.5).abs() < 1e-6);
        assert!((out.texts[0].anchor[1] - (-0.2)).abs() < 1e-6);
        assert!((out.texts[0].rotation_rad - 0.0).abs() < 1e-6);
        assert!((out.texts[0].height - 0.4).abs() < 1e-6);
        assert_eq!((out.texts[0].align_x, out.texts[0].align_y), (0.0, 0.0));

        // Second pattern dash spans [4..6], crossing corner (5,0)!
        assert!(out.dashes[1].len() == 3);
        assert!((out.dashes[1][1][0] - 5.0).abs() < 1e-6);
        assert!((out.dashes[1][1][1] - 0.0).abs() < 1e-6);

        // Second text at s=6.5 on the vertical segment (5, 1.5), tangent=+PI/2, perp=-0.2
        // => x=5.2, y=1.5
        assert!((out.texts[1].anchor[0] - 5.2).abs() < 1e-6);
        assert!((out.texts[1].anchor[1] - 1.5).abs() < 1e-6);
        assert!((out.texts[1].rotation_rad - FRAC_PI_2).abs() < 1e-6);
    }

    #[test]
    fn test_slanted_and_upright_flip() {
        // Reverse horizontal line: tangent = PI
        let pts_rev = [[10.0, 0.0], [0.0, 0.0]];
        let lt_upright = make_gas_linetype(true, false, 0.0);
        let out_up = expand_complex_linetype(&pts_rev, false, &lt_upright, 1.0, None);
        assert!(!out_up.texts.is_empty());
        assert!(out_up.texts[0].rotation_rad.abs() < 1e-6);

        let lt_raw = make_gas_linetype(false, false, 0.0);
        let out_raw = expand_complex_linetype(&pts_rev, false, &lt_raw, 1.0, None);
        assert!((out_raw.texts[0].rotation_rad.abs() - PI).abs() < 1e-6);

        // Reverse diagonal (-1, -1) -> tangent = -3*PI/4 -> upright flips to +PI/4
        let pts_diag = [[10.0, 10.0], [0.0, 0.0]];
        let out_diag = expand_complex_linetype(&pts_diag, false, &lt_upright, 1.0, None);
        assert!((out_diag.texts[0].rotation_rad - std::f64::consts::FRAC_PI_4).abs() < 1e-6);

        // Absolute rotation ignores segment tangent
        let lt_abs = make_gas_linetype(false, true, 0.5);
        let out_abs = expand_complex_linetype(&pts_diag, false, &lt_abs, 1.0, None);
        assert!((out_abs.texts[0].rotation_rad - 0.5).abs() < 1e-6);
    }

    #[test]
    fn test_shape_linetypes_zig_and_box_and_closed() {
        let lt_zig = make_shape_linetype(131);
        let pts = [[0.0, 0.0], [4.0, 0.0]];
        let out_zig = expand_complex_linetype(&pts, false, &lt_zig, 1.0, None);
        assert_eq!(out_zig.dashes.len(), 2);
        assert_eq!(out_zig.shape_strokes.len(), 2);
        assert!(out_zig.shape_strokes[0].len() == 4);

        let lt_box = make_shape_linetype(132);
        let rect = [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]];
        let out_box = expand_complex_linetype(&rect, true, &lt_box, 1.0, None);
        // Perimeter = 16, pattern_len = 2 => 8 cycles
        assert_eq!(out_box.shape_strokes.len(), 8);
    }

    #[test]
    fn test_fallback_and_dos_cap() {
        let simple = LineType::dashed();
        assert!(!is_complex_linetype(&simple));
        let pts = [[0.0, 0.0], [10.0, 0.0]];
        let out_simple = expand_complex_linetype(&pts, false, &simple, 1.0, None);
        assert_eq!(out_simple.dashes.len(), 1);
        assert!(out_simple.texts.is_empty());

        let lt = make_gas_linetype(true, false, 0.0);
        let at_limit = [[0.0, 0.0], [MAX_REPS as f64 * lt.pattern_length, 0.0]];
        let exact = expand_complex_linetype(&at_limit, false, &lt, 1.0, None);
        assert!(!exact.rep_limited);
        assert_eq!(exact.texts.len(), MAX_REPS);
        assert_eq!(exact.dashes.len(), MAX_REPS);

        let huge = [[0.0, 0.0], [1e8, 0.0]];
        let fallback = expand_complex_linetype(&huge, false, &lt, 1.0, None);
        assert!(fallback.rep_limited);
        assert_eq!(fallback.dashes, [huge]);
        assert!(fallback.texts.is_empty());

        let over = [at_limit[0], at_limit[1], [at_limit[1][0], 1.0]];
        let solid = expand_complex_linetype(&over, false, &lt, 1.0, None);
        assert!(solid.rep_limited);
        assert_eq!(solid.dashes, [over]);
        assert!(solid.texts.is_empty());
        assert!(!expand_complex_linetype(&over, false, &lt, 2.0, None).rep_limited);

        // The closing edge alone puts this shape pattern over budget.
        let shape = make_shape_linetype(131);
        let triangle = [[0.0, 0.0], [3000.0, 0.0], [3000.0, 4000.0]];
        let closed = expand_complex_linetype(&triangle, true, &shape, 1.0, None);
        assert!(closed.rep_limited);
        assert_eq!(
            closed.dashes,
            [[triangle[0], triangle[1], triangle[2], triangle[0]]]
        );
        assert!(closed.shape_strokes.is_empty());
    }

    #[test]
    fn test_complex_linetype_end_tolerance_and_drift_across_scales() {
        let make_lt = |elems: &[(f64, bool)]| {
            let mut lt = LineType::new("SCALE");
            let mut total = 0.0;
            for &(len, mark) in elems {
                let mut e = if len >= 0.0 {
                    LineTypeElement::dash(len)
                } else {
                    LineTypeElement::space(len)
                };
                if mark {
                    e.complex = Some(LineTypeComplexData {
                        content: LineTypeComplexContent::Text { text: "X".into() },
                        scale: 0.1,
                        ..LineTypeComplexData::default()
                    });
                }
                lt.add_element(e);
                total += len.abs();
            }
            lt.pattern_length = total;
            lt
        };

        // Tiny path: cursor sits at 0.5e-4 < total_len (1.0e-4), gap ends 5e-10 past end.
        // Bare 1e-9 wrongly drew this mark; 4*EPS*total_len rejects it cleanly.
        let tiny_lt = make_lt(&[(0.5e-4, false), (-(0.5e-4 + 5.0e-10), true)]);
        let tiny_out = expand_complex_linetype(&[[0.0, 0.0], [1.0e-4, 0.0]], false, &tiny_lt, 1.0, None);
        assert!(tiny_out.texts.is_empty(), "tiny overhang must not be drawn: {:?}", tiny_out.texts);

        // Huge path (2^47): short dash (1.0) and final gap mark survive, while +1.0 overhang is rejected.
        let big = (1u64 << 47) as f64;
        let big_lt = make_lt(&[(1.0, false), (-(big - 1.0), true)]);
        let big_out = expand_complex_linetype(&[[0.0, 0.0], [big, 0.0]], false, &big_lt, 1.0, None);
        assert_eq!(big_out.dashes.len(), 1);
        assert_eq!(big_out.texts.len(), 1);
        let overhang_lt = make_lt(&[(1.0, false), (-big, true)]);
        assert!(expand_complex_linetype(&[[0.0, 0.0], [big, 0.0]], false, &overhang_lt, 1.0, None).texts.is_empty());

        // Drift resistance: 500 cycles of 0.3/-0.3 (open & closed perimeter 300) and 2000 segments of 0.1.
        let drift_lt = make_lt(&[(0.3, false), (-0.3, true)]);
        let open_out = expand_complex_linetype(&[[0.0, 0.0], [300.0, 0.0]], false, &drift_lt, 1.0, None);
        assert_eq!(open_out.texts.len(), 500);
        let rect = [[0.0, 0.0], [75.0, 0.0], [75.0, 75.0], [0.0, 75.0]];
        let closed_out = expand_complex_linetype(&rect, true, &drift_lt, 1.0, None);
        assert_eq!(closed_out.texts.len(), 500);
        let zigzag: Vec<[f64; 2]> = (0..=2000).map(|i| [(i % 2) as f64 * 0.1, 0.0]).collect();
        let zig_lt = make_lt(&[(0.05, false), (-199.95, true)]);
        assert_eq!(expand_complex_linetype(&zigzag, false, &zig_lt, 1.0, None).texts.len(), 1);

        // Plain dot element must not extend past the path end.
        let dot_lt = make_lt(&[(1.0, false), (0.0, false), (-1.0, true)]);
        let dot_out = expand_complex_linetype(&[[0.0, 0.0], [1.000_000_000_5, 0.0]], false, &dot_lt, 1.0, None);
        assert!(dot_out.dashes.iter().flatten().all(|p| p[0] <= 1.000_000_000_5), "{:?}", dot_out.dashes);

        // Large-offset short segment (offset=1e8, dx=6e-7, LTSCALE=1e-3): a 1.04e-7 overhang
        // exceeds the per-segment IEEE-754 ULP bound (~1.67e-8) and must be rejected (#1363).
        let far_lt = make_lt(&[(2.0e-4, false), (-5.0e-4, true)]);
        let far_pts = [[1.0e8, 0.5e8], [1.0e8 + 6.0e-7, 0.5e8]];
        let far_out = expand_complex_linetype(&far_pts, false, &far_lt, 1.0e-3, None);
        assert!(far_out.texts.is_empty(), "distinguishable overhang at 1e8 must be rejected: {:?}", far_out.texts);
    }

    /// `A,.5,<gap1>,["GAS",STANDARD,S=.1,U=<upright>,X=<x>,Y=-.05],<gap2>` as AutoCAD writes it:
    /// the descriptor sits on the gap that precedes it.
    fn autocad_gas_linetype(gap1: f64, x: f64, gap2: f64, upright: bool) -> LineType {
        let mut lt = LineType::new("GAS_LINE");
        lt.add_element(LineTypeElement::dash(0.5));
        let mut gap = LineTypeElement::space(gap1);
        gap.complex = Some(LineTypeComplexData {
            content: LineTypeComplexContent::Text {
                text: "GAS".to_string(),
            },
            scale: 0.1,
            upright,
            offset: [x, -0.05],
            ..LineTypeComplexData::default()
        });
        lt.add_element(gap);
        lt.add_element(LineTypeElement::space(gap2));
        lt.pattern_length = 0.5 + gap1 + gap2;
        lt
    }

    fn anchors(out: &ComplexLinetypeOutput) -> Vec<[f64; 2]> {
        out.texts.iter().map(|t| t.anchor).collect()
    }

    fn assert_close(actual: [f64; 2], expected: [f64; 2]) {
        assert!(
            (actual[0] - expected[0]).abs() < 1e-9 && (actual[1] - expected[1]).abs() < 1e-9,
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn text_origin_is_the_end_of_its_carrying_gap_and_the_baseline_start() {
        let lt = autocad_gas_linetype(0.2, -0.1, 0.25, false);
        let out = expand_complex_linetype(&[[0.0, 0.0], [4.75, 0.0]], false, &lt, 1.0, None);
        assert_eq!(out.texts.len(), 5);
        for (i, text) in out.texts.iter().enumerate() {
            // 0.5 + 0.2 - 0.1: the text starts inside the 0.5..0.95 gap, clear of the dash.
            assert_close(text.anchor, [0.6 + 0.95 * i as f64, -0.05]);
            assert_eq!((text.align_x, text.align_y), (0.0, 0.0));
        }

        // The Autodesk reference pair: `-.2,[X=-.1],-.2` and `-.1,[X=0],-.3` draw the same text.
        let shifted = autocad_gas_linetype(0.1, 0.0, 0.3, false);
        let pts = [[0.0, 0.0], [3.0, 4.0], [9.0, 4.0]];
        let reference = autocad_gas_linetype(0.2, -0.1, 0.2, false);
        let a = expand_complex_linetype(&pts, false, &reference, 1.0, None);
        let b = expand_complex_linetype(&pts, false, &shifted, 1.0, None);
        assert_eq!(a.texts.len(), b.texts.len());
        for (pa, pb) in anchors(&a).into_iter().zip(anchors(&b)) {
            assert_close(pa, pb);
        }

        // LTSCALE scales the gap and the offsets alike.
        let scaled = expand_complex_linetype(&[[0.0, 0.0], [9.5, 0.0]], false, &lt, 2.0, None);
        assert_close(scaled.texts[0].anchor, [1.2, -0.1]);
        assert!((scaled.texts[0].height - 0.2).abs() < 1e-12);
    }

    #[test]
    fn upright_text_turns_about_its_box_and_keeps_its_gap() {
        // Drawn right to left, the line's tangent is PI.
        let pts = [[4.75, 0.0], [0.0, 0.0]];
        let upright = autocad_gas_linetype(0.2, -0.1, 0.25, true);
        let up = expand_complex_linetype(&pts, false, &upright, 1.0, None);
        // Origin at s=0.6 from the start, i.e. x=4.15; Y=-.05 is the +y side of a reversed line.
        assert_close(up.texts[0].anchor, [4.15, 0.05]);
        assert!(up.texts[0].rotation_rad.abs() < 1e-9);
        // Turned half a revolution, the right/top corner holds the origin, so the box still spans
        // x <= 4.15 and y in [-0.05, 0.05], the same gap the unturned text fills.
        assert_eq!((up.texts[0].align_x, up.texts[0].align_y), (1.0, 1.0));

        let free = autocad_gas_linetype(0.2, -0.1, 0.25, false);
        let raw = expand_complex_linetype(&pts, false, &free, 1.0, None);
        assert_close(raw.texts[0].anchor, [4.15, 0.05]);
        assert!((raw.texts[0].rotation_rad.abs() - PI).abs() < 1e-9);
        assert_eq!((raw.texts[0].align_x, raw.texts[0].align_y), (0.0, 0.0));
    }

    #[test]
    fn text_whose_origin_falls_past_the_path_end_is_not_drawn() {
        let lt = autocad_gas_linetype(0.2, -0.1, 0.25, false);
        // The path stops inside the carrying gap (0.5..0.7): no text to overhang the end.
        let short = expand_complex_linetype(&[[0.0, 0.0], [0.65, 0.0]], false, &lt, 1.0, None);
        assert!(short.texts.is_empty());
        assert_eq!(short.dashes.len(), 1);
        // Once the gap is complete, the text is drawn.
        let full = expand_complex_linetype(&[[0.0, 0.0], [0.75, 0.0]], false, &lt, 1.0, None);
        assert_eq!(full.texts.len(), 1);
        assert_close(full.texts[0].anchor, [0.6, -0.05]);
    }

    #[test]
    fn shape_on_a_gap_matches_the_same_shape_on_a_dot_after_it() {
        // `A,1,-.5,[ZIG],-.5` and `A,1,-.5,0,[ZIG],-.5`: both put the shape at s=1.5.
        let mut on_gap = LineType::new("ZIG_GAP");
        on_gap.add_element(LineTypeElement::dash(1.0));
        let mut gap = LineTypeElement::space(0.5);
        gap.complex = Some(LineTypeComplexData {
            content: LineTypeComplexContent::Shape { shape_number: 131 },
            scale: 0.5,
            ..LineTypeComplexData::default()
        });
        on_gap.add_element(gap);
        on_gap.add_element(LineTypeElement::space(0.5));
        on_gap.pattern_length = 2.0;

        let pts = [[0.0, 0.0], [4.0, 0.0]];
        let a = expand_complex_linetype(&pts, false, &on_gap, 1.0, None);
        let b = expand_complex_linetype(&pts, false, &make_shape_linetype(131), 1.0, None);
        assert!(!a.shape_strokes.is_empty());
        assert_eq!(a.shape_strokes.len(), b.shape_strokes.len());
        for (sa, sb) in a.shape_strokes.iter().zip(&b.shape_strokes) {
            assert_eq!(sa.len(), sb.len());
            for (pa, pb) in sa.iter().zip(sb) {
                assert_close(*pa, *pb);
            }
        }
    }

    /// `cycles` GAS cycles cut off exactly at the last text origin (0.7 into the last cycle),
    /// minus `short` pattern units, drawn at LTSCALE `scale` on a 3-4-5 diagonal through
    /// `(offset, offset / 2)`.
    fn gas_path_ending_at_text(
        cycles: usize,
        scale: f64,
        offset: f64,
        short: f64,
    ) -> [[f64; 2]; 2] {
        let len = ((cycles - 1) as f64 * 0.95 + 0.7 - short) * scale;
        let start = [offset, offset * 0.5];
        [start, [start[0] + len * 0.6, start[1] + len * 0.8]]
    }

    #[test]
    fn text_ending_exactly_at_the_path_end_survives_scale_and_translation() {
        let lt = autocad_gas_linetype(0.2, -0.1, 0.25, false);
        for scale in [1e-3, 1.0, 7.0, 1e3, 1e5] {
            for offset in [0.0, 1e4, 1e7, 3e7, 1e8] {
                for cycles in [1, 2, 10] {
                    let exact = gas_path_ending_at_text(cycles, scale, offset, 0.0);
                    let out = expand_complex_linetype(&exact, false, &lt, scale, None);
                    let case = format!("scale={scale} offset={offset} cycles={cycles}");
                    assert_eq!(out.texts.len(), cycles, "exact end: {case}");
                    // The last origin coincides with the path end, whatever the rounding.
                    let last = out.texts[cycles - 1].anchor;
                    let (ox, oy) = (-0.1 * scale, -0.05 * scale);
                    let end = [
                        exact[1][0] + ox * 0.6 - oy * 0.8,
                        exact[1][1] + ox * 0.8 + oy * 0.6,
                    ];
                    let tol = 1e-12 * (scale * cycles as f64).max(offset).max(1.0);
                    assert!(
                        (last[0] - end[0]).abs() <= tol && (last[1] - end[1]).abs() <= tol,
                        "{last:?} != {end:?}"
                    );

                    // Stop a five-hundredth of the 0.2 gap early and the last text is gone.
                    let short = gas_path_ending_at_text(cycles, scale, offset, 0.2 / 500.0);
                    let out = expand_complex_linetype(&short, false, &lt, scale, None);
                    assert_eq!(out.texts.len(), cycles - 1, "short end: {case}");
                }
            }
        }
    }

    #[test]
    fn text_at_the_end_of_a_long_run_survives_cursor_accumulation() {
        // ~12k summed element lengths: the cursor drifts past any fixed 1e-9 at this length.
        let lt = autocad_gas_linetype(0.2, -0.1, 0.25, false);
        for (scale, offset) in [(7.0, 0.0), (1e5, 0.0), (1.0, 1e8)] {
            let pts = gas_path_ending_at_text(4000, scale, offset, 0.0);
            let out = expand_complex_linetype(&pts, false, &lt, scale, None);
            assert!(!out.rep_limited);
            assert_eq!(out.texts.len(), 4000, "{scale} {offset}");
            let short = gas_path_ending_at_text(4000, scale, offset, 0.2 / 500.0);
            let out = expand_complex_linetype(&short, false, &lt, scale, None);
            assert_eq!(out.texts.len(), 3999, "{scale} {offset}");
        }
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

