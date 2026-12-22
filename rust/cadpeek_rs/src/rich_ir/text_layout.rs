//! Place acadrust's decoded MTEXT spans once in local CAD coordinates.
//! Every backend receives the same baseline positions and paragraph grouping.
use crate::lazy_font::LazyFont;
use acadrust::entities::mtext::DrawingDirection;
use acadrust::entities::mtext_format::{
    MTextColor, MTextDocument, MTextLineAlignment, MTextLineSpacing, MTextParagraphAlignment,
    MTextScalar, SpanProperties,
};
use acadrust::entities::{LineSpacingStyle, MText};
use acadrust::Color;

pub(crate) const EM_PER_HEIGHT: f64 = 1.28;

/// Conservative run bounds in the output's Y-down coordinate system.
/// An anchor can be outside the window while some glyphs are inside.
pub(crate) fn run_bounds(
    anchor: (f32, f32), advance: f32, em: f32, alignment: (f32, f32),
    degrees: f32, pad: f32,
) -> Option<tiny_skia::Rect> {
    let left = -advance * alignment.0;
    let baseline = em * 0.85 * alignment.1;
    let bounds = tiny_skia::Rect::from_ltrb(
        left - pad, baseline - em * 0.95 - pad,
        left + advance + pad, baseline + em * 0.20 + pad,
    )?;
    let (sin, cos) = degrees.to_radians().sin_cos();
    bounds.transform(tiny_skia::Transform::from_row(cos, sin, -sin, cos, anchor.0, anchor.1))
}

pub(crate) fn horizontal_scale(width_factor: f64) -> f32 {
    // resolve_style_wf_h already supplies a CAD style or a narrow fallback.
    // Applying a second narrowing factor here used to detach ink from boxes.
    (width_factor as f32).clamp(0.25, 2.0)
}

fn advance_em(font: Option<&LazyFont>, ch: char) -> f64 {
    // Work in em units. Measuring at the drawing height would hit the
    // rasterizer's pixel-size clamp on very large or small CAD drawings.
    font.map(|f| f.advance_width(ch, 1.0) as f64)
        .unwrap_or(if ch.is_ascii() { 0.56 } else { 1.0 })
}

pub(crate) fn line_advance_em(font: Option<&LazyFont>, text: &str) -> f64 {
    text.char_indices()
        .map(|(i, ch)| {
            let advance = advance_em(font, ch);
            if padded_space(text.as_bytes(), i) {
                advance.max(0.56)
            } else {
                advance
            }
        })
        .sum()
}

fn padded_space<T: Copy + PartialEq + From<u8>>(chars: &[T], i: usize) -> bool {
    let space = T::from(b' ');
    chars[i] == space && ((i > 0 && chars[i - 1] == space) || chars.get(i + 1) == Some(&space))
}

pub(crate) fn pixel_advance(chars: &[char], i: usize, advance: f32, height: u16, wf: f32) -> f32 {
    let advance = if padded_space(chars, i) {
        advance.max(f32::from(height) * 0.56)
    } else {
        advance
    };
    advance * wf
}

pub(crate) struct Run<'a> {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub y_offset: f64,
    pub height: f64,
    pub width: f64,
    pub properties: &'a SpanProperties,
}

impl Run<'_> {
    pub fn color(&self) -> Option<Color> {
        if let Some((r, g, b)) = self.properties.color_rgb {
            return Some(Color::Rgb { r, g, b });
        }
        Some(match self.properties.color? {
            MTextColor::None => return None,
            MTextColor::Index(i) => Color::from_index(i as i16),
            MTextColor::TrueColor(v) => Color::from_true_color_value(v as i32),
            MTextColor::ByBlock => Color::ByBlock,
            MTextColor::ByLayer => Color::ByLayer,
        })
    }
}

const MAX_RUNS: usize = 8192;
// Chunk before reaching the raster and PDF single-run safety limit.
const RUN_CHARS: usize = 512;
pub(crate) struct Layout<'a> {
    pub runs: Vec<Run<'a>>,
    pub incomplete: bool,
}

struct StackSpanCtx<'a> {
    st: &'a acadrust::entities::mtext_format::StackingData,
    properties: &'a SpanProperties,
    height: f64,
    width: f64,
    vertical: bool,
    column: f64,
    line_pitch: f64,
}

fn push_stacked_span<'a>(
    ctx: StackSpanCtx<'a>,
    font: Option<&LazyFont>,
    runs: &mut Vec<Run<'a>>,
    cur: &mut (f64, f64, f64, f64, f64),
) -> bool {
    let sub_h = ctx.height * 0.65;
    let sub_scale = sub_h * EM_PER_HEIGHT * f64::from(horizontal_scale(ctx.width));
    let num_w = line_advance_em(font, &ctx.st.numerator) * sub_scale;
    let den_w = line_advance_em(font, &ctx.st.denominator) * sub_scale;
    let slot_w = num_w.max(den_w);
    if runs.len() + 2 > MAX_RUNS {
        return false;
    }
    let (pen, tallest, down, bottom, right) = cur;
    let x_base = if ctx.vertical { ctx.column } else { *pen };
    if !ctx.st.numerator.is_empty() {
        let off = ctx.height * 0.45;
        runs.push(Run {
            text: ctx.st.numerator.clone(),
            x: x_base + 0.5 * (slot_w - num_w),
            y: if ctx.vertical { -*down - sub_h + off } else { 0.0 },
            y_offset: if ctx.vertical { 0.0 } else { off },
            height: sub_h,
            width: ctx.width,
            properties: ctx.properties,
        });
    }
    if !ctx.st.denominator.is_empty() {
        let off = -ctx.height * 0.10;
        runs.push(Run {
            text: ctx.st.denominator.clone(),
            x: x_base + 0.5 * (slot_w - den_w),
            y: if ctx.vertical { -*down - sub_h + off } else { 0.0 },
            y_offset: if ctx.vertical { 0.0 } else { off },
            height: sub_h,
            width: ctx.width,
            properties: ctx.properties,
        });
    }
    *tallest = tallest.max(ctx.height);
    if ctx.vertical {
        *right = right.max(ctx.column + slot_w);
        *bottom = bottom.max(*down + ctx.height);
        *down += ctx.line_pitch;
    } else {
        *pen += slot_w;
    }
    true
}

fn height_of(properties: &SpanProperties, base: f64) -> f64 {
    let h = match properties.height {
        Some(MTextScalar::Absolute(h)) => h,
        Some(MTextScalar::Factor(f)) => base * f,
        None => base,
    };
    if h.is_finite() && h > 0.0 {
        h
    } else {
        base
    }
}

pub(crate) fn layout<'a>(
    m: &MText,
    doc: &'a MTextDocument,
    base: f64,
    base_width: f64,
    font: Option<&LazyFont>,
) -> Layout<'a> {
    let mut runs = Vec::<Run<'a>>::new();
    let mut incomplete = false;
    let vertical = m.drawing_direction == DrawingDirection::TopToBottom;
    let attachment = m.attachment_point as i32 - 1;
    let ax = (attachment % 3) as f64 * 0.5;
    let ay = (attachment / 3) as f64 * 0.5;
    let factor = if m.line_spacing_factor.is_finite() && m.line_spacing_factor > 0.0 {
        m.line_spacing_factor
    } else {
        1.0
    };
    let mut down: f64 = 0.0;
    let mut bottom: f64 = 0.0;
    let mut column = 0.0;
    let mut right: f64 = 0.0;
    'paragraph: for para in &doc.paragraphs {
        if para.starts_column {
            let column_width = m.column_data.width.max(m.rectangle_width).max(base);
            column += column_width + m.column_data.gutter;
            down = 0.0;
        }
        let pp = &para.properties;
        let spacing = pp.line_spacing.unwrap_or(match m.line_spacing_style {
            LineSpacingStyle::Exactly => MTextLineSpacing::Exact(factor),
            LineSpacingStyle::AtLeast => MTextLineSpacing::AtLeast(factor),
        });
        let align = match pp.alignment {
            Some(MTextParagraphAlignment::Left) => 0.0,
            Some(MTextParagraphAlignment::Center) => 0.5,
            Some(MTextParagraphAlignment::Right) => 1.0,
            _ => ax,
        };
        let mut line_begin = runs.len();
        let mut pen = 0.0;
        let mut tallest: f64 = 0.0;
        down += pp.spacing_before_distance(base).unwrap_or(0.0);
        let finish_line =
            |line: &mut [Run<'a>], pen: f64, tallest: f64, down: &mut f64, bottom: &mut f64| {
                let h = if tallest > 0.0 {
                    tallest
                } else {
                    height_of(&para.end_properties, base)
                };
                let spacing_h = if matches!(spacing, MTextLineSpacing::Exact(_)) {
                    base
                } else {
                    h
                };
                let baseline = *down + spacing.baseline_offset(spacing_h);
                let left = column + (align - ax) * m.rectangle_width.max(0.0) - align * pen;
                for run in line {
                    let shift = match run.properties.line_align.unwrap_or_default() {
                        MTextLineAlignment::Bottom => 0.0,
                        MTextLineAlignment::Middle => 0.5 * (h - run.height),
                        MTextLineAlignment::Top => h - run.height,
                    };
                    run.x += left;
                    run.y = shift - baseline + run.y_offset;
                }
                *bottom = bottom.max(baseline);
                *down += spacing.line_pitch(spacing_h, factor);
            };
        for span in &para.spans {
            let properties = &span.properties;
            let height = height_of(properties, base);
            let width = properties
                .width_factor
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(base_width);
            let scale = height * EM_PER_HEIGHT * f64::from(horizontal_scale(width));
            if let Some(ref st) = span.stacking {
                let mut cur = (pen, tallest, down, bottom, right);
                let sctx = StackSpanCtx { st, properties, height, width, vertical, column, line_pitch: spacing.line_pitch(height, factor) };
                if !push_stacked_span(sctx, font, &mut runs, &mut cur) { incomplete = true; break 'paragraph; }
                (pen, tallest, down, bottom, right) = cur;
                continue;
            }
            let mut in_run = 0usize;
            for (i, ch) in span.text.char_indices() {
                let advance = advance_em(font, ch);
                let advance = if padded_space(span.text.as_bytes(), i) {
                    advance.max(0.56)
                } else {
                    advance
                } * scale;
                if !vertical
                    && pen > 0.0
                    && m.rectangle_width > 0.0
                    && pen + advance > m.rectangle_width
                {
                    finish_line(
                        &mut runs[line_begin..],
                        pen,
                        tallest,
                        &mut down,
                        &mut bottom,
                    );
                    pen = 0.0;
                    tallest = 0.0;
                    in_run = 0;
                    line_begin = runs.len();
                }
                if vertical || in_run == 0 || in_run == RUN_CHARS || runs.is_empty() {
                    if runs.len() >= MAX_RUNS {
                        incomplete = true;
                        break 'paragraph;
                    }
                    runs.push(Run {
                        text: String::new(),
                        x: if vertical { column } else { pen },
                        y: if vertical { -down - height } else { 0.0 },
                        y_offset: 0.0,
                        height,
                        width,
                        properties,
                    });
                    in_run = 0;
                }
                if let Some(run) = runs.last_mut() {
                    run.text.push(ch);
                }
                in_run += 1;
                tallest = tallest.max(height);
                if vertical {
                    right = right.max(column + advance);
                    bottom = bottom.max(down + height);
                    down += spacing.line_pitch(height, factor);
                } else {
                    pen += advance;
                }
            }
        }
        if vertical {
            column += spacing.line_pitch(tallest.max(base), factor);
            down = 0.0;
        } else {
            finish_line(
                &mut runs[line_begin..],
                pen,
                tallest,
                &mut down,
                &mut bottom,
            );
            down += pp.spacing_after_distance(base).unwrap_or(0.0);
        }
    }
    runs.retain_mut(|run| {
        run.y += ay * bottom;
        if vertical {
            run.x -= ax * right;
        }
        !run.text.trim().is_empty()
    });
    Layout { runs, incomplete }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_ctx::DocDecodeCtx;
    use acadrust::entities::mtext::AttachmentPoint;

    #[test]
    fn aligned_rotated_runs_can_enter_from_outside() {
        let page = tiny_skia::Rect::from_xywh(0., 0., 100., 100.).unwrap();
        for (pos, align, angle, visible) in [
            ((50., 160.), 0., -90., true), ((50., 160.), 0., 90., false),
            ((160., 50.), 1., 0., true), ((160., 50.), 0., 0., false),
            ((-25., 50.), 0.5, 0., true), ((-250., 50.), 0.5, 0., false),
        ] {
            let bounds = run_bounds(pos, 100., 8., (align, 0.), angle, 1.).unwrap();
            assert_eq!(bounds.intersect(&page).is_some(), visible);
        }
    }

    #[test]
    fn mtext_group_scope_and_baseline() {
        let ctx = DocDecodeCtx::default_western();
        let doc = ctx.decode_mtext_spans(r"{\C1;\LRED} {\C3;\H2x;GREEN}{\H5;\W1.5;B}X", "");
        let m = MText {
            attachment_point: AttachmentPoint::TopCenter,
            rectangle_width: 0.0,
            ..MText::default()
        };
        let result = layout(&m, &doc, 4.0, 1.0, None);
        let r = &result.runs;
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].color(), Some(Color::from_index(1)));
        assert_eq!(r[1].color(), Some(Color::from_index(3)));
        assert!(r[0].properties.underline() && !r[1].properties.underline());
        assert_eq!(
            (r[0].height, r[1].height, r[2].height, r[3].height),
            (4., 8., 5., 4.)
        );
        assert_eq!((r[2].width, r[3].width), (1.5, 1.0));
        assert!(r.windows(2).all(|p| p[0].x < p[1].x));
        assert!(r.iter().all(|run| run.y == -8.0));
        assert!(r[0].x < 0.0 && r[3].x > 0.0);
        assert_eq!(r[3].color(), None);
    }

    #[test]
    fn mtext_vertical_preserves_direction_and_offsets() {
        let doc = DocDecodeCtx::default_western().decode_mtext_spans("甲乙丙", "");
        let m = MText {
            drawing_direction: DrawingDirection::TopToBottom,
            attachment_point: AttachmentPoint::BottomLeft,
            ..MText::default()
        };
        let result = layout(&m, &doc, 3.0, 1.0, None);
        let r = &result.runs;
        assert_eq!(r.len(), 3);
        assert_eq!(
            r.iter().map(|run| run.text.as_str()).collect::<String>(),
            "甲乙丙"
        );
        assert!(r.iter().all(|run| run.x == 0.0));
        assert_eq!((r[0].y, r[1].y, r[2].y), (10., 5., 0.));
    }

    #[test]
    fn mtext_long_run_is_split_without_losing_unicode_and_overflow_is_explicit() {
        let ctx = DocDecodeCtx::default_western();
        let text = "甲".repeat(RUN_CHARS * 2 + 1);
        let doc = ctx.decode_mtext_spans(&text, "");
        let mut m = MText {
            rectangle_width: 0.0,
            ..MText::default()
        };
        let result = layout(&m, &doc, 3.0, 1.0, None);
        assert!(!result.incomplete);
        assert_eq!(result.runs.len(), 3);
        assert_eq!(
            result
                .runs
                .iter()
                .map(|r| r.text.as_str())
                .collect::<String>(),
            text
        );
        m.drawing_direction = DrawingDirection::TopToBottom;
        let overflow = ctx.decode_mtext_spans(&"X".repeat(MAX_RUNS + 1), "");
        assert!(layout(&m, &overflow, 3.0, 1.0, None).incomplete);
    }

    #[test]
    fn mtext_stacking_tolerance_emits_numerator_and_denominator_runs() {
        let doc = DocDecodeCtx::default_western().decode_mtext_spans(r"10.0 \S+0.05/-0.02;", "");
        let m = MText {
            attachment_point: AttachmentPoint::TopLeft,
            rectangle_width: 0.0,
            ..MText::default()
        };
        let result = layout(&m, &doc, 4.0, 1.0, None);
        let texts: Vec<&str> = result.runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, vec!["10.0 ", "+0.05", "-0.02"]);
        let num = &result.runs[1];
        let den = &result.runs[2];
        assert!(num.y > den.y, "numerator must sit above denominator: num={:?} den={:?}", num.y, den.y);
        assert!((num.height - 2.6).abs() < 1e-6 && (den.height - 2.6).abs() < 1e-6);

        let mv = MText {
            attachment_point: AttachmentPoint::TopLeft,
            drawing_direction: DrawingDirection::TopToBottom,
            ..MText::default()
        };
        let vres = layout(&mv, &doc, 4.0, 1.0, None);
        let vnum = vres.runs.iter().find(|r| r.text == "+0.05").expect("vertical numerator");
        let vden = vres.runs.iter().find(|r| r.text == "-0.02").expect("vertical denominator");
        assert!(vnum.y > vden.y, "vertical stacked runs must not overlap: vnum={:?} vden={:?}", vnum.y, vden.y);
    }
}
