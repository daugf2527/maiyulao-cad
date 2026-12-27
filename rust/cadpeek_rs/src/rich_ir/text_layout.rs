//! Place acadrust's decoded MTEXT spans once in local CAD coordinates.
//! Every backend receives the same baseline positions and paragraph grouping.
use crate::lazy_font::LazyFont;
use acadrust::entities::mtext::DrawingDirection;
use acadrust::entities::mtext_format::{
    MTextColor, MTextDocument, MTextLineAlignment, MTextLineSpacing, MTextParagraphAlignment,
    MTextScalar, SpanProperties,
};
use acadrust::entities::{EntityType, LineSpacingStyle, MText};
use acadrust::types::Handle;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Color};
use std::collections::HashMap;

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

/// Wrap text into visual lines using the active renderer font's real glyph advance
/// metrics (`LazyFont::advance_width`) and horizontal `width_factor`.
/// Preserves explicit `\n` breaks, breaks ASCII word tokens on boundaries when they
/// fit on a fresh line, and wraps wide/CJK characters per glyph.
pub(crate) fn wrap_lines_with_font(
    font: Option<&LazyFont>,
    text: &str,
    max_width_em: f64,
    width_factor: f64,
) -> Vec<String> {
    if !max_width_em.is_finite() || max_width_em <= 0.0 {
        return text.split('\n').map(|l| l.trim_end().to_string()).collect();
    }
    let wf = f64::from(horizontal_scale(width_factor)).max(0.25);
    let char_w = |ch: char| advance_em(font, ch) * wf;
    let is_ascii_word = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/');
    let mut lines = Vec::new();
    for raw_para in text.split('\n') {
        let para = raw_para.trim_end_matches('\r');
        if para.is_empty() {
            continue;
        }
        let chars: Vec<char> = para.chars().collect();
        let mut cur = String::new();
        let mut pen = 0.0_f64;
        let mut i = 0usize;
        while i < chars.len() {
            let ch = chars[i];
            if is_ascii_word(ch) {
                let start = i;
                let mut tok_w = 0.0_f64;
                while i < chars.len() && is_ascii_word(chars[i]) {
                    tok_w += char_w(chars[i]);
                    i += 1;
                }
                if !cur.is_empty() && pen + tok_w > max_width_em && tok_w <= max_width_em {
                    lines.push(std::mem::take(&mut cur).trim_end().to_string());
                    pen = 0.0;
                }
                for &wc in &chars[start..i] {
                    let cw = char_w(wc);
                    if !cur.is_empty() && pen + cw > max_width_em {
                        lines.push(std::mem::take(&mut cur).trim_end().to_string());
                        pen = 0.0;
                    }
                    cur.push(wc);
                    pen += cw;
                }
                continue;
            }
            let cw = char_w(ch);
            if !cur.is_empty() && pen + cw > max_width_em {
                lines.push(std::mem::take(&mut cur).trim_end().to_string());
                pen = 0.0;
                if ch == ' ' {
                    i += 1;
                    continue;
                }
            }
            cur.push(ch);
            pen += cw;
            i += 1;
        }
        if !cur.trim_end().is_empty() {
            lines.push(cur.trim_end().to_string());
        }
    }
    lines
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

pub(crate) struct LayoutOpts<'a> {
    pub font: Option<&'a LazyFont>,
    pub linked_column_width: Option<f64>,
}

impl<'a> LayoutOpts<'a> {
    pub(crate) fn new(font: Option<&'a LazyFont>, linked_column_width: Option<f64>) -> Self {
        Self { font, linked_column_width }
    }
}

/// Single-column wrap and alignment width for an `MTEXT`.
///
/// In R2007-R2013 drawings with static/dynamic columns, DXF group 41
/// (`rectangle_width`) may hold the total multi-column span while XDATA
/// group 48 (`column_data.width`) holds the per-column width on the lead
/// entity. Linked continuation entities omit `ACAD_MTEXT_COLUMN_INFO` and
/// inherit the lead entity's column width via `linked_column_width`.
pub(crate) fn effective_wrap_width(m: &MText, linked_column_width: Option<f64>) -> f64 {
    if m.column_data.column_type != 0
        && m.column_data.width.is_finite()
        && m.column_data.width > 0.0
    {
        m.column_data.width
    } else if let Some(w) = linked_column_width.filter(|w| w.is_finite() && *w > 0.0) {
        w
    } else {
        m.rectangle_width
    }
}

/// Map linked continuation `MTEXT` handles (from `ACAD_MTEXT_COLUMNS_BEGIN`
/// .. `ACAD_MTEXT_COLUMNS_END` in a lead entity's `"ACAD"` XDATA) to the
/// lead entity's single-column width.
pub(crate) fn collect_linked_mtext_column_widths(doc: &CadDocument) -> HashMap<Handle, f64> {
    let mut out = HashMap::new();
    for entity in doc.entities() {
        let EntityType::MText(m) = entity else { continue };
        if m.column_data.column_type == 0
            || !m.column_data.width.is_finite()
            || m.column_data.width <= 0.0
        {
            continue;
        }
        for rec in m.common.extended_data.records() {
            if !rec.application_name.eq_ignore_ascii_case("ACAD") {
                continue;
            }
            let mut iter = rec.values.iter();
            while let Some(v) = iter.next() {
                if !matches!(v, XDataValue::String(s) if s == "ACAD_MTEXT_COLUMNS_BEGIN") {
                    continue;
                }
                while let Some(item) = iter.next() {
                    match item {
                        XDataValue::String(s) if s == "ACAD_MTEXT_COLUMNS_END" => break,
                        XDataValue::Integer16(47) => {
                            let _ = iter.next();
                        }
                        XDataValue::Handle(h) if h.value() != 0 => {
                            out.insert(*h, m.column_data.width);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn layout<'a>(
    m: &MText,
    doc: &'a MTextDocument,
    base: f64,
    base_width: f64,
    font: Option<&LazyFont>,
) -> Layout<'a> {
    layout_with_opts(
        m,
        doc,
        base,
        base_width,
        LayoutOpts {
            font,
            linked_column_width: None,
        },
    )
}

struct LayoutParams<'a> {
    font: Option<&'a LazyFont>,
    base: f64,
    base_width: f64,
    wrap_width: f64,
    gutter: f64,
    vertical: bool,
    ax: f64,
    factor: f64,
    line_spacing_style: LineSpacingStyle,
}

struct LayoutCursor {
    down: f64,
    bottom: f64,
    column: f64,
    right: f64,
}

enum ParaUnit<'a> {
    Char {
        ch: char,
        advance: f64,
        height: f64,
        width: f64,
        span_idx: usize,
        properties: &'a SpanProperties,
    },
    Stack {
        st: &'a acadrust::entities::mtext_format::StackingData,
        height: f64,
        width: f64,
        properties: &'a SpanProperties,
    },
}

fn flatten_paragraph_units<'a>(
    params: &LayoutParams<'_>,
    para: &'a acadrust::entities::mtext_format::MTextParagraph,
) -> Vec<ParaUnit<'a>> {
    let mut units = Vec::new();
    for (span_idx, span) in para.spans.iter().enumerate() {
        let properties = &span.properties;
        let height = height_of(properties, params.base);
        let width = properties
            .width_factor
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(params.base_width);
        let scale = height * EM_PER_HEIGHT * f64::from(horizontal_scale(width));
        if let Some(ref st) = span.stacking {
            units.push(ParaUnit::Stack { st, height, width, properties });
            continue;
        }
        for (i, ch) in span.text.char_indices() {
            let advance = advance_em(params.font, ch);
            let advance = if padded_space(span.text.as_bytes(), i) {
                advance.max(0.56)
            } else {
                advance
            } * scale;
            units.push(ParaUnit::Char { ch, advance, height, width, span_idx, properties });
        }
    }
    units
}

fn is_word_unit(unit: &ParaUnit<'_>) -> bool {
    matches!(unit, ParaUnit::Char { ch, .. } if !ch.is_whitespace() && !cad_kernel::is_cjk_break_char(*ch))
}

fn trim_trailing_line_ws(line: &mut [Run<'_>], pen: &mut f64, font: Option<&LazyFont>) {
    for run in line.iter_mut().rev() {
        while let Some(ch) = run.text.chars().next_back() {
            if !ch.is_whitespace() {
                return;
            }
            run.text.pop();
            let scale = run.height * EM_PER_HEIGHT * f64::from(horizontal_scale(run.width));
            *pen = (*pen - advance_em(font, ch) * scale).max(0.0);
        }
    }
}

struct LineEmitState<'a, 'b> {
    runs: &'b mut Vec<Run<'a>>,
    line_begin: usize,
    pen: f64,
    tallest: f64,
    in_run: usize,
    prev_span: Option<usize>,
}

fn push_char_unit<'a>(
    params: &LayoutParams<'_>,
    unit: &ParaUnit<'a>,
    state: &mut LineEmitState<'a, '_>,
    cur: &mut LayoutCursor,
) -> bool {
    let ParaUnit::Char { ch, advance, height, width, span_idx, properties } = *unit else {
        return true;
    };
    if params.vertical || state.prev_span != Some(span_idx) || state.in_run == 0 || state.in_run == RUN_CHARS || state.runs.is_empty() {
        if state.runs.len() >= MAX_RUNS {
            return false;
        }
        state.runs.push(Run {
            text: String::new(),
            x: if params.vertical { cur.column } else { state.pen },
            y: if params.vertical { -cur.down - height } else { 0.0 },
            y_offset: 0.0,
            height,
            width,
            properties,
        });
        state.in_run = 0;
        state.prev_span = Some(span_idx);
    }
    if let Some(run) = state.runs.last_mut() {
        run.text.push(ch);
    }
    state.in_run += 1;
    state.tallest = state.tallest.max(height);
    if params.vertical {
        cur.right = cur.right.max(cur.column + advance);
        cur.bottom = cur.bottom.max(cur.down + height);
    } else {
        state.pen += advance;
    }
    true
}

fn layout_paragraph<'a>(
    params: &LayoutParams<'_>,
    para: &'a acadrust::entities::mtext_format::MTextParagraph,
    runs: &mut Vec<Run<'a>>,
    cur: &mut LayoutCursor,
) -> bool {
    if para.starts_column {
        let column_width = params.wrap_width.max(params.base);
        cur.column += column_width + params.gutter;
        cur.down = 0.0;
    }
    let pp = &para.properties;
    let spacing = pp.line_spacing.unwrap_or(match params.line_spacing_style {
        LineSpacingStyle::Exactly => MTextLineSpacing::Exact(params.factor),
        LineSpacingStyle::AtLeast => MTextLineSpacing::AtLeast(params.factor),
    });
    let align = match pp.alignment {
        Some(MTextParagraphAlignment::Left) => 0.0,
        Some(MTextParagraphAlignment::Center) => 0.5,
        Some(MTextParagraphAlignment::Right) => 1.0,
        _ => params.ax,
    };
    cur.down += pp.spacing_before_distance(params.base).unwrap_or(0.0);
    let column = cur.column;
    let finish_line =
        |line: &mut [Run<'_>], pen: f64, tallest: f64, down: &mut f64, bottom: &mut f64| {
            let h = if tallest > 0.0 {
                tallest
            } else {
                height_of(&para.end_properties, params.base)
            };
            let spacing_h = if matches!(spacing, MTextLineSpacing::Exact(_)) {
                params.base
            } else {
                h
            };
            let baseline = *down + spacing.baseline_offset(spacing_h);
            let left = column + (align - params.ax) * params.wrap_width.max(0.0) - align * pen;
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
            *down += spacing.line_pitch(spacing_h, params.factor);
        };
    let line_begin = runs.len();
    let mut state = LineEmitState { runs, line_begin, pen: 0.0, tallest: 0.0, in_run: 0, prev_span: None };
    let units = flatten_paragraph_units(params, para);
    let wrap_active = !params.vertical && params.wrap_width > 0.0;
    let wrap_now = |st: &mut LineEmitState<'a, '_>, cur: &mut LayoutCursor| {
        trim_trailing_line_ws(&mut st.runs[st.line_begin..], &mut st.pen, params.font);
        finish_line(&mut st.runs[st.line_begin..], st.pen, st.tallest, &mut cur.down, &mut cur.bottom);
        st.pen = 0.0;
        st.tallest = 0.0;
        st.in_run = 0;
        st.prev_span = None;
        st.line_begin = st.runs.len();
    };
    let mut i = 0usize;
    while i < units.len() {
        if wrap_active && is_word_unit(&units[i]) {
            let start = i;
            let mut tok_w = 0.0_f64;
            while i < units.len() && is_word_unit(&units[i]) {
                if let ParaUnit::Char { advance, .. } = units[i] {
                    tok_w += advance;
                }
                i += 1;
            }
            if state.pen > 0.0 && state.pen + tok_w > params.wrap_width {
                wrap_now(&mut state, cur);
            }
            for u in &units[start..i] {
                if let ParaUnit::Char { advance, .. } = *u {
                    if state.pen > 0.0 && state.pen + advance > params.wrap_width {
                        wrap_now(&mut state, cur);
                    }
                }
                if !push_char_unit(params, u, &mut state, cur) {
                    return false;
                }
            }
            continue;
        }
        match units[i] {
            ParaUnit::Stack { st, height, width, properties } => {
                let mut st_cur = (state.pen, state.tallest, cur.down, cur.bottom, cur.right);
                let sctx = StackSpanCtx {
                    st,
                    properties,
                    height,
                    width,
                    vertical: params.vertical,
                    column: cur.column,
                    line_pitch: spacing.line_pitch(height, params.factor),
                };
                if !push_stacked_span(sctx, params.font, state.runs, &mut st_cur) {
                    return false;
                }
                (state.pen, state.tallest, cur.down, cur.bottom, cur.right) = st_cur;
                state.in_run = 0;
                state.prev_span = None;
            }
            ParaUnit::Char { ch, advance, height, .. } => {
                if wrap_active && state.pen > 0.0 && state.pen + advance > params.wrap_width {
                    wrap_now(&mut state, cur);
                    if ch.is_whitespace() {
                        i += 1;
                        continue;
                    }
                }
                if !push_char_unit(params, &units[i], &mut state, cur) {
                    return false;
                }
                if params.vertical {
                    cur.down += spacing.line_pitch(height, params.factor);
                }
            }
        }
        i += 1;
    }
    if params.vertical {
        cur.column += spacing.line_pitch(state.tallest.max(params.base), params.factor);
        cur.down = 0.0;
    } else {
        finish_line(&mut state.runs[state.line_begin..], state.pen, state.tallest, &mut cur.down, &mut cur.bottom);
        cur.down += pp.spacing_after_distance(params.base).unwrap_or(0.0);
    }
    true
}

pub(crate) fn layout_with_opts<'a>(
    m: &MText,
    doc: &'a MTextDocument,
    base: f64,
    base_width: f64,
    opts: LayoutOpts<'_>,
) -> Layout<'a> {
    let attachment = m.attachment_point as i32 - 1;
    let ax = (attachment % 3) as f64 * 0.5;
    let ay = (attachment / 3) as f64 * 0.5;
    let params = LayoutParams {
        font: opts.font,
        base,
        base_width,
        wrap_width: effective_wrap_width(m, opts.linked_column_width),
        gutter: if m.column_data.gutter.is_finite() {
            m.column_data.gutter.max(0.0)
        } else {
            0.0
        },
        vertical: m.drawing_direction == DrawingDirection::TopToBottom,
        ax,
        factor: if m.line_spacing_factor.is_finite() && m.line_spacing_factor > 0.0 {
            m.line_spacing_factor
        } else {
            1.0
        },
        line_spacing_style: m.line_spacing_style,
    };
    let mut runs = Vec::<Run<'a>>::new();
    let mut cur = LayoutCursor { down: 0.0, bottom: 0.0, column: 0.0, right: 0.0 };
    let mut incomplete = false;
    for para in &doc.paragraphs {
        if !layout_paragraph(&params, para, &mut runs, &mut cur) {
            incomplete = true;
            break;
        }
    }
    runs.retain_mut(|run| {
        run.y += ay * cur.bottom;
        if params.vertical {
            run.x -= ax * cur.right;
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

    #[test]
    fn mtext_dynamic_columns_wrap_align_and_advance_use_column_width() {
        let ctx = DocDecodeCtx::default_western();
        let doc = ctx.decode_mtext_spans(r"MMMMMMMMMMMMMMMM\NBB", "");
        let mut m = MText {
            attachment_point: AttachmentPoint::TopRight,
            rectangle_width: 65.0,
            ..MText::default()
        };
        m.column_data.column_type = 2;
        m.column_data.column_count = 3;
        m.column_data.width = 18.9;
        m.column_data.gutter = 4.3;

        let res = layout(&m, &doc, 2.0, 1.0, None);
        assert!(
            res.runs.len() >= 3,
            "first column must wrap at column_data.width=18.9 instead of rectangle_width=65.0, got {} runs",
            res.runs.len()
        );
        let col1_y = res.runs[0].y;
        assert!(
            res.runs.iter().any(|r| r.text.contains('M') && r.y < col1_y),
            "wrapped M run must advance to a lower baseline"
        );
        let col2 = res.runs.iter().find(|r| r.text == "BB").expect("second column run");
        let bb_w = 2.0 * 0.56 * 2.0 * EM_PER_HEIGHT;
        assert!(
            ((col2.x + bb_w) - 23.2).abs() < 1e-6,
            "TopRight col2 right-edge should sit at col1_width+gutter (23.2), got {}",
            col2.x + bb_w
        );
        assert!(
            res.runs[0].x < 0.0 && res.runs[0].x > -18.9,
            "TopRight col1 left edge must stay within column_width=18.9, got {}",
            res.runs[0].x
        );
    }

    #[test]
    fn mtext_linked_continuation_inherits_lead_column_width_and_ignores_invalid() {
        use acadrust::xdata::ExtendedDataRecord;

        let mut cad = CadDocument::new();
        let mut lead = MText::with_value("COL1".to_string(), acadrust::Vector3::ZERO);
        lead.rectangle_width = 320.0;
        lead.column_data.column_type = 2;
        lead.column_data.column_count = 3;
        lead.column_data.width = 100.0;
        lead.column_data.gutter = 10.0;

        let mut cont = MText::with_value("A".repeat(40), acadrust::Vector3::ZERO);
        cont.rectangle_width = 320.0;
        let cont_h = cad.add_entity(EntityType::MText(Box::new(cont.clone()))).unwrap();

        let mut unrelated = MText::with_value("A".repeat(40), acadrust::Vector3::ZERO);
        unrelated.rectangle_width = 320.0;
        unrelated.column_data.width = 10.0; // stale when column_type == 0

        let mut rec = ExtendedDataRecord::new("ACAD");
        rec.values = vec![
            XDataValue::String("ACAD_MTEXT_COLUMNS_BEGIN".to_string()),
            XDataValue::Integer16(47),
            XDataValue::Integer16(3),
            XDataValue::Handle(cont_h),
            XDataValue::Handle(Handle::new(0)),
            XDataValue::String("ACAD_MTEXT_COLUMNS_END".to_string()),
            // Malformed block missing END must terminate cleanly without panicking.
            XDataValue::String("ACAD_MTEXT_COLUMNS_BEGIN".to_string()),
            XDataValue::Integer16(47),
        ];
        lead.common.extended_data.add_record(rec);
        let lead_h = cad.add_entity(EntityType::MText(Box::new(lead))).unwrap();

        let map = collect_linked_mtext_column_widths(&cad);
        assert_eq!(map.get(&cont_h).copied(), Some(100.0));
        assert!(!map.contains_key(&Handle::new(0)));
        assert!(!map.contains_key(&lead_h));

        let ctx = DocDecodeCtx::default_western();
        let parsed = ctx.decode_mtext_spans(&"A".repeat(40), "");
        let cont_layout = layout_with_opts(
            &cont,
            &parsed,
            10.0,
            1.0,
            LayoutOpts {
                font: None,
                linked_column_width: map.get(&cont_h).copied(),
            },
        );
        let other_layout = layout(&unrelated, &parsed, 10.0, 1.0, None);
        assert!(cont_layout.runs.len() >= 2, "linked continuation must wrap at 100.0");
        assert_eq!(other_layout.runs.len(), 1, "unlinked column_type==0 must keep rectangle_width=320.0");
    }

    #[test]
    fn mtext_word_wrap_keeps_words_and_cross_span_tokens_intact_and_breaks_cjk() {
        let ctx = DocDecodeCtx::default_western();
        let mut m = MText::new();
        m.height = 12.0;
        m.rectangle_width = 260.0;
        m.attachment_point = AttachmentPoint::TopLeft;
        let text = "This is one long line without any Enter in it, and it must break by itself at the width of its box";
        let parsed = ctx.decode_mtext_spans(text, "");
        let out = layout(&m, &parsed, 12.0, 1.0, None);
        let mut by_y: std::collections::BTreeMap<i64, String> = std::collections::BTreeMap::new();
        for r in &out.runs {
            by_y.entry((r.y * 100.0).round() as i64).or_default().push_str(&r.text);
        }
        let lines: Vec<String> = by_y.into_values().rev().collect();
        assert!(lines.len() >= 2, "expected wrapping: {lines:?}");
        for w in text.split_whitespace() {
            assert!(
                lines.iter().any(|l| l.split_whitespace().any(|tok| tok == w)),
                "word '{w}' was split across lines: {lines:?}"
            );
        }
        for l in &lines {
            assert!(!l.starts_with(' '), "unexpected leading space: '{l}'");
        }

        // Cross-span word "{\C1;hel}lo" moves together onto line 2 rather than splitting.
        let mut m2 = MText::new();
        m2.height = 10.0;
        m2.rectangle_width = 10.0 * EM_PER_HEIGHT * 0.56 * 8.0;
        m2.attachment_point = AttachmentPoint::TopLeft;
        let parsed2 = ctx.decode_mtext_spans(r"abcd {\C1;hel}lo", "");
        let out2 = layout(&m2, &parsed2, 10.0, 1.0, None);
        let mut ys: Vec<i64> = out2.runs.iter().map(|r| (r.y * 100.0).round() as i64).collect();
        ys.sort();
        ys.dedup();
        assert_eq!(ys.len(), 2, "runs={:?}", out2.runs.iter().map(|r| (&r.text, r.y)).collect::<Vec<_>>());
        let first_y = *ys.iter().max().unwrap();
        let line1: String = out2.runs.iter().filter(|r| (r.y * 100.0).round() as i64 == first_y).map(|r| r.text.as_str()).collect();
        let line2: String = out2.runs.iter().filter(|r| (r.y * 100.0).round() as i64 != first_y).map(|r| r.text.as_str()).collect();
        assert_eq!(line1.trim(), "abcd");
        assert_eq!(line2.trim(), "hello");

        // CJK wraps between characters.
        let mut m3 = MText::new();
        m3.height = 10.0;
        m3.rectangle_width = 10.0 * EM_PER_HEIGHT * 2.5;
        m3.attachment_point = AttachmentPoint::TopLeft;
        let parsed3 = ctx.decode_mtext_spans("\u{4E2D}\u{6587}\u{6D4B}\u{8BD5}\u{6587}\u{672C}", "");
        let out3 = layout(&m3, &parsed3, 10.0, 1.0, None);
        let mut ys3: Vec<i64> = out3.runs.iter().map(|r| (r.y * 100.0).round() as i64).collect();
        ys3.sort();
        ys3.dedup();
        assert_eq!(ys3.len(), 3, "expected 3 CJK lines, got {}", ys3.len());
    }
}
