//! Place decoded MTEXT spans in local CAD coordinates, once for drawing and for bounds.
//!
//! Line breaks use [`cad_char_em_advance`], never the advances of the font found on this
//! machine, so the same call gives the same lines and the same box for every font. The font
//! only places the runs along a line. A caller that knows the width of linked columns must
//! pass it for the bounds too.
use acadrust::entities::mtext::DrawingDirection;
use acadrust::entities::mtext_format::{
    MTextColor, MTextDocument, MTextLineAlignment, MTextLineSpacing, MTextParagraph,
    MTextParagraphAlignment, MTextScalar, SpanProperties, StackingData,
};
use acadrust::entities::{EntityType, LineSpacingStyle, MText};
use acadrust::types::Handle;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Color};
use cad_kernel::{cad_char_em_advance, is_cjk_break_char};
use std::collections::HashMap;

/// Font em size per unit of CAD text height.
pub const EM_PER_HEIGHT: f64 = 1.28;
/// Width factor of text whose style does not set one.
pub const MTEXT_DEFAULT_WIDTH: f64 = 0.78;
/// Least advance, in em, of a space next to another space.
const PADDED_SPACE_EM: f64 = 0.56;
const NBSP: char = '\u{00A0}';

pub fn horizontal_scale(width_factor: f64) -> f32 {
    // resolve_style_wf_h already supplies a CAD style or a narrow fallback.
    // Applying a second narrowing factor here used to detach ink from boxes.
    (width_factor as f32).clamp(0.25, 2.0)
}

pub fn padded_space<T: Copy + PartialEq + From<u8>>(chars: &[T], i: usize) -> bool {
    let space = T::from(b' ');
    chars[i] == space && ((i > 0 && chars[i - 1] == space) || chars.get(i + 1) == Some(&space))
}

/// Advance of a whole text in em, with `advance` for each character.
pub fn text_advance_em(text: &str, advance: impl Fn(char) -> f64) -> f64 {
    text.char_indices().map(|(i, ch)| char_advance_em(text, i, advance(ch))).sum()
}

fn char_advance_em(text: &str, i: usize, advance: f64) -> f64 {
    if padded_space(text.as_bytes(), i) {
        advance.max(PADDED_SPACE_EM)
    } else {
        advance
    }
}

pub struct Run<'a> {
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

pub const MAX_RUNS: usize = 8192;
// Chunk before reaching the raster and PDF single-run safety limit.
pub const RUN_CHARS: usize = 512;

pub struct Layout<'a> {
    pub runs: Vec<Run<'a>>,
    pub incomplete: bool,
    /// Box of the visible text relative to the insertion point, before rotation, as
    /// `[left, bottom, right, top]`. Descenders are left out and blank lines count for the
    /// height. `None` when there is nothing to see. It does not use the font.
    pub extent: Option<[f64; 4]>,
}

/// An advance of the drawn font next to the one that decides line breaks and bounds.
#[derive(Clone, Copy, Default)]
struct Advance {
    pen: f64,
    metric: f64,
}

impl std::ops::AddAssign for Advance {
    fn add_assign(&mut self, other: Self) {
        self.pen += other.pen;
        self.metric += other.metric;
    }
}

pub struct LayoutOpts<'a> {
    /// Advance in em of a character in the drawn font. `None` places by the line metric.
    pub font_advance: Option<&'a dyn Fn(char) -> f64>,
    pub linked_column_width: Option<f64>,
}

impl LayoutOpts<'_> {
    fn char_advance(&self, text: &str, i: usize, ch: char) -> Advance {
        let metric = char_advance_em(text, i, cad_char_em_advance(ch));
        let pen = self.font_advance.map_or(metric, |f| char_advance_em(text, i, f(ch)));
        Advance { pen, metric }
    }

    fn text_advance(&self, text: &str, scale: f64) -> Advance {
        let mut sum = Advance::default();
        for (i, ch) in text.char_indices() {
            sum += self.char_advance(text, i, ch);
        }
        Advance { pen: sum.pen * scale, metric: sum.metric * scale }
    }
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

/// Single-column wrap and alignment width for an `MTEXT`.
///
/// In R2007-R2013 drawings with static/dynamic columns, DXF group 41
/// (`rectangle_width`) may hold the total multi-column span while XDATA
/// group 48 (`column_data.width`) holds the per-column width on the lead
/// entity. Linked continuation entities omit `ACAD_MTEXT_COLUMN_INFO` and
/// inherit the lead entity's column width via `linked_column_width`.
pub fn effective_wrap_width(m: &MText, linked_column_width: Option<f64>) -> f64 {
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
pub fn collect_linked_mtext_column_widths(doc: &CadDocument) -> HashMap<Handle, f64> {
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

/// Direction of the text baseline: the X axis stored in a DWG, otherwise the angle.
pub fn mtext_rotation(m: &MText) -> f64 {
    m.dwg_x_direction
        .filter(|dir| dir.x.abs() + dir.y.abs() > 1e-12)
        .map_or(m.rotation, |dir| dir.y.atan2(dir.x))
}

struct LayoutParams<'a> {
    opts: LayoutOpts<'a>,
    base: f64,
    base_width: f64,
    wrap_width: f64,
    gutter: f64,
    vertical: bool,
    ax: f64,
    factor: f64,
    line_spacing_style: LineSpacingStyle,
}

#[derive(Default)]
struct LayoutCursor {
    down: f64,
    bottom: f64,
    column: f64,
    right: Advance,
    /// Horizontal and vertical range of the visible text.
    ink: Option<(f64, f64)>,
    rise: Option<(f64, f64)>,
}

fn include(range: &mut Option<(f64, f64)>, lo: f64, hi: f64) {
    *range = Some(range.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
}

enum ParaUnit<'a> {
    Char {
        ch: char,
        advance: Advance,
        height: f64,
        width: f64,
        span_idx: usize,
        properties: &'a SpanProperties,
    },
    Stack {
        st: &'a StackingData,
        height: f64,
        width: f64,
        properties: &'a SpanProperties,
    },
}

fn flatten_paragraph_units<'a>(params: &LayoutParams<'_>, para: &'a MTextParagraph) -> Vec<ParaUnit<'a>> {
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
        // Measured as it is drawn, so that neighbouring spaces get the same advance there.
        let drawn: String = span.text.chars().map(glyph).collect();
        for (ch, (i, drawn_ch)) in span.text.chars().zip(drawn.char_indices()) {
            let em = params.opts.char_advance(&drawn, i, drawn_ch);
            let advance = Advance { pen: em.pen * scale, metric: em.metric * scale };
            units.push(ParaUnit::Char { ch, advance, height, width, span_idx, properties });
        }
    }
    units
}

/// A non-breaking space only differs from a space in where the line may break.
fn glyph(ch: char) -> char {
    if ch == NBSP { ' ' } else { ch }
}

fn is_breaking_space(ch: char) -> bool {
    ch.is_whitespace() && ch != NBSP
}

fn is_word_unit(unit: &ParaUnit<'_>) -> bool {
    matches!(unit, ParaUnit::Char { ch, .. } if !is_breaking_space(*ch) && !is_cjk_break_char(*ch))
}

/// Width that must fit on the line. Spaces hang past the edge and a stack stays with the
/// text before it, so neither starts a line.
fn token_width(token: &[ParaUnit<'_>]) -> Option<f64> {
    token.iter().try_fold(0.0, |sum, unit| match unit {
        ParaUnit::Char { ch, advance, .. } if !is_breaking_space(*ch) => Some(sum + advance.metric),
        _ => None,
    })
}

/// How the lines of one paragraph are spaced and aligned.
struct LineRules {
    spacing: MTextLineSpacing,
    align: f64,
    blank_height: f64,
}

struct LineState<'a, 'b> {
    runs: &'b mut Vec<Run<'a>>,
    line_begin: usize,
    pos: Advance,
    /// Where the first visible character starts, and `pos` after the last one.
    ink_start: Option<f64>,
    ink_end: Advance,
    tallest: f64,
    in_run: usize,
    prev_span: Option<usize>,
}

impl<'a> LineState<'a, '_> {
    fn new_run(&mut self, run: Run<'a>) -> bool {
        if self.runs.len() >= MAX_RUNS {
            return false;
        }
        self.runs.push(run);
        true
    }

    /// The next line starts with a word, so the spaces before it are not drawn.
    fn trim_trailing_spaces(&mut self) {
        for run in self.runs[self.line_begin..].iter_mut().rev() {
            let kept = run.text.trim_end_matches(is_breaking_space).len();
            run.text.truncate(kept);
            if kept > 0 {
                break;
            }
        }
    }

    fn finish(&mut self, params: &LayoutParams<'_>, rules: &LineRules, cur: &mut LayoutCursor) {
        let h = if self.tallest > 0.0 { self.tallest } else { rules.blank_height };
        let spacing_h = if matches!(rules.spacing, MTextLineSpacing::Exact(_)) { params.base } else { h };
        let baseline = cur.down + rules.spacing.baseline_offset(spacing_h);
        let origin = cur.column + (rules.align - params.ax) * params.wrap_width.max(0.0);
        // Trailing spaces hang past the text and do not move it.
        let left = origin - rules.align * self.ink_end.pen;
        for run in &mut self.runs[self.line_begin..] {
            let shift = match run.properties.line_align.unwrap_or_default() {
                MTextLineAlignment::Bottom => 0.0,
                MTextLineAlignment::Middle => 0.5 * (h - run.height),
                MTextLineAlignment::Top => h - run.height,
            };
            run.x += left;
            run.y = shift - baseline + run.y_offset;
            if !run.text.trim().is_empty() {
                include(&mut cur.rise, run.y, run.y + run.height);
            }
        }
        if let Some(start) = self.ink_start.take() {
            let left = origin - rules.align * self.ink_end.metric;
            include(&mut cur.ink, left + start, left + self.ink_end.metric);
        }
        cur.bottom = cur.bottom.max(baseline);
        cur.down += rules.spacing.line_pitch(spacing_h, params.factor);
        self.pos = Advance::default();
        self.ink_end = Advance::default();
        self.tallest = 0.0;
        self.in_run = 0;
        self.prev_span = None;
        self.line_begin = self.runs.len();
    }

    fn push_char(&mut self, params: &LayoutParams<'_>, unit: &ParaUnit<'a>, cur: &mut LayoutCursor) -> bool {
        let ParaUnit::Char { ch, advance, height, width, span_idx, properties } = *unit else {
            return true;
        };
        if params.vertical || self.prev_span != Some(span_idx) || self.in_run == 0 || self.in_run == RUN_CHARS {
            let run = Run {
                text: String::new(),
                x: if params.vertical { cur.column } else { self.pos.pen },
                y: if params.vertical { -cur.down - height } else { 0.0 },
                y_offset: 0.0,
                height,
                width,
                properties,
            };
            if !self.new_run(run) {
                return false;
            }
            self.in_run = 0;
            self.prev_span = Some(span_idx);
        }
        if let Some(run) = self.runs.last_mut() {
            run.text.push(glyph(ch));
        }
        self.in_run += 1;
        self.tallest = self.tallest.max(height);
        self.advance_by(params, advance, (height, !ch.is_whitespace()), cur);
        true
    }

    fn advance_by(
        &mut self,
        params: &LayoutParams<'_>,
        advance: Advance,
        (height, visible): (f64, bool),
        cur: &mut LayoutCursor,
    ) {
        if params.vertical {
            cur.right.pen = cur.right.pen.max(cur.column + advance.pen);
            cur.right.metric = cur.right.metric.max(cur.column + advance.metric);
            cur.bottom = cur.bottom.max(cur.down + height);
            if visible {
                include(&mut cur.ink, cur.column, cur.column + advance.metric);
            }
            return;
        }
        let start = self.pos.metric;
        self.pos += advance;
        if visible {
            self.ink_start.get_or_insert(start);
            self.ink_end = self.pos;
        }
    }

    fn push_stack(
        &mut self,
        params: &LayoutParams<'_>,
        unit: &ParaUnit<'a>,
        line_pitch: f64,
        cur: &mut LayoutCursor,
    ) -> bool {
        let ParaUnit::Stack { st, height, width, properties } = *unit else {
            return true;
        };
        let sub_h = height * 0.65;
        let sub_scale = sub_h * EM_PER_HEIGHT * f64::from(horizontal_scale(width));
        let num = params.opts.text_advance(&st.numerator, sub_scale);
        let den = params.opts.text_advance(&st.denominator, sub_scale);
        let slot = Advance { pen: num.pen.max(den.pen), metric: num.metric.max(den.metric) };
        let x_base = if params.vertical { cur.column } else { self.pos.pen };
        for (text, own, off) in [
            (&st.numerator, num.pen, height * 0.45),
            (&st.denominator, den.pen, -height * 0.10),
        ] {
            if text.is_empty() {
                continue;
            }
            let y = if params.vertical { -cur.down - sub_h + off } else { 0.0 };
            if params.vertical {
                include(&mut cur.rise, y, y + sub_h);
            }
            let run = Run {
                text: text.clone(),
                x: x_base + 0.5 * (slot.pen - own),
                y,
                y_offset: if params.vertical { 0.0 } else { off },
                height: sub_h,
                width,
                properties,
            };
            if !self.new_run(run) {
                return false;
            }
        }
        self.tallest = self.tallest.max(height);
        self.advance_by(params, slot, (height, slot.metric > 0.0), cur);
        if params.vertical {
            cur.down += line_pitch;
        }
        self.in_run = 0;
        self.prev_span = None;
        true
    }
}

fn paragraph_rules(params: &LayoutParams<'_>, para: &MTextParagraph) -> LineRules {
    let pp = &para.properties;
    LineRules {
        spacing: pp.line_spacing.unwrap_or(match params.line_spacing_style {
            LineSpacingStyle::Exactly => MTextLineSpacing::Exact(params.factor),
            LineSpacingStyle::AtLeast => MTextLineSpacing::AtLeast(params.factor),
        }),
        align: match pp.alignment {
            Some(MTextParagraphAlignment::Left) => 0.0,
            Some(MTextParagraphAlignment::Center) => 0.5,
            Some(MTextParagraphAlignment::Right) => 1.0,
            _ => params.ax,
        },
        blank_height: height_of(&para.end_properties, params.base),
    }
}

fn layout_paragraph<'a>(
    params: &LayoutParams<'_>,
    para: &'a MTextParagraph,
    runs: &mut Vec<Run<'a>>,
    cur: &mut LayoutCursor,
) -> bool {
    if para.starts_column {
        cur.column += params.wrap_width.max(params.base) + params.gutter;
        cur.down = 0.0;
    }
    let pp = &para.properties;
    let rules = paragraph_rules(params, para);
    cur.down += pp.spacing_before_distance(params.base).unwrap_or(0.0);
    let line_begin = runs.len();
    let mut line = LineState {
        runs,
        line_begin,
        pos: Advance::default(),
        ink_start: None,
        ink_end: Advance::default(),
        tallest: 0.0,
        in_run: 0,
        prev_span: None,
    };
    let units = flatten_paragraph_units(params, para);
    let wraps = !params.vertical && params.wrap_width > 0.0;
    let mut i = 0usize;
    while i < units.len() {
        // A word stays whole. When it is wider than the box it extends beyond it.
        let word_len = units[i..].iter().take_while(|u| is_word_unit(u)).count();
        let token = &units[i..i + word_len.max(1)];
        i += token.len();
        let fits = |start: f64, w: f64| start + w <= params.wrap_width;
        let moves_down = token_width(token).is_some_and(|w| {
            !fits(line.pos.metric, w) && (line.ink_start.is_some() || fits(0.0, w))
        });
        if wraps && moves_down {
            line.trim_trailing_spaces();
            line.finish(params, &rules, cur);
        }
        for unit in token {
            let placed = match *unit {
                ParaUnit::Stack { height, .. } => {
                    line.push_stack(params, unit, rules.spacing.line_pitch(height, params.factor), cur)
                }
                ParaUnit::Char { height, .. } => {
                    let placed = line.push_char(params, unit, cur);
                    if params.vertical {
                        cur.down += rules.spacing.line_pitch(height, params.factor);
                    }
                    placed
                }
            };
            if !placed {
                if !params.vertical {
                    line.finish(params, &rules, cur);
                }
                return false;
            }
        }
    }
    if params.vertical {
        cur.column += rules.spacing.line_pitch(line.tallest.max(params.base), params.factor);
        cur.down = 0.0;
    } else {
        line.finish(params, &rules, cur);
        cur.down += pp.spacing_after_distance(params.base).unwrap_or(0.0);
    }
    true
}

pub fn layout_mtext<'a>(
    m: &MText,
    doc: &'a MTextDocument,
    base: f64,
    base_width: f64,
    opts: LayoutOpts<'_>,
) -> Layout<'a> {
    let attachment = m.attachment_point as i32 - 1;
    let ax = (attachment % 3) as f64 * 0.5;
    let wrap_width = effective_wrap_width(m, opts.linked_column_width);
    let ay = (attachment / 3) as f64 * 0.5;
    let params = LayoutParams {
        base,
        base_width,
        wrap_width: if wrap_width.is_finite() { wrap_width } else { 0.0 },
        opts,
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
    let mut cur = LayoutCursor::default();
    let mut incomplete = false;
    for para in &doc.paragraphs {
        if !layout_paragraph(&params, para, &mut runs, &mut cur) {
            incomplete = true;
            break;
        }
    }
    let up = ay * cur.bottom;
    let back = |right: f64| if params.vertical { ax * right } else { 0.0 };
    runs.retain_mut(|run| {
        run.y += up;
        run.x -= back(cur.right.pen);
        !run.text.trim().is_empty()
    });
    // Blank lines before and after the text count for the height.
    include(&mut cur.rise, -cur.bottom, 0.0);
    let back = back(cur.right.metric);
    let extent = cur.ink.zip(cur.rise).map(|((x0, x1), (y0, y1))| [x0 - back, up + y0, x1 - back, up + y1]);
    Layout { runs, incomplete, extent }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_ctx::DocDecodeCtx;
    use acadrust::entities::mtext::AttachmentPoint;

    fn mtext(value: &str, height: f64, width: f64) -> MText {
        let mut m = MText::with_value(value.to_string(), acadrust::Vector3::ZERO);
        m.attachment_point = AttachmentPoint::TopLeft;
        m.height = height;
        m.rectangle_width = width;
        m
    }

    /// Lines from top to bottom, and the box, for a font of the given advance.
    fn lines(m: &MText, font_em: Option<f64>) -> (Vec<String>, [f64; 4]) {
        let doc = DocDecodeCtx::default_western().decode_mtext_spans(&m.value, "");
        let advance = |_| font_em.unwrap_or_default();
        let font_advance = font_em.is_some().then_some(&advance as &dyn Fn(char) -> f64);
        let opts = LayoutOpts { font_advance, linked_column_width: None };
        let out = layout_mtext(m, &doc, m.height, 1.0, opts);
        let mut rows: Vec<((f64, f64), String)> = Vec::new();
        for run in &out.runs {
            match rows.last_mut() {
                Some(((_, y), text)) if *y == run.y => text.push_str(&run.text),
                _ => rows.push(((run.x, run.y), run.text.clone())),
            }
        }
        (rows.into_iter().map(|(_, text)| text).collect(), out.extent.expect("visible text"))
    }

    fn single_line_height(m: &MText, count: usize) -> f64 {
        let pitch = MTextLineSpacing::AtLeast(1.0).line_pitch(m.height, 1.0);
        m.height + (count - 1) as f64 * pitch
    }

    #[test]
    fn a_word_wider_than_the_box_stays_whole() {
        let m = mtext(r"31-10-2026\P1:1000", 2.63, 1.8);
        let (text, [left, bottom, right, top]) = lines(&m, None);
        assert_eq!(text, ["31-10-2026", "1:1000"]);
        assert_eq!((left, top), (0.0, 0.0));
        assert!((bottom + single_line_height(&m, 2)).abs() < 1e-9);
        assert!(right > m.rectangle_width, "the box follows the text, got {right}");
        // Its trailing space does not open an empty line, nor does a leading one.
        assert_eq!(lines(&mtext(" 31-10-2026 ", 2.63, 1.8), None).1[1], -2.63);
    }

    #[test]
    fn spaces_break_and_non_breaking_spaces_do_not() {
        let width = 9.0 * 0.58 * 10.0 * EM_PER_HEIGHT;
        assert_eq!(lines(&mtext(r"aaaa bbbb cccc", 10.0, width), None).0, ["aaaa bbbb", "cccc"]);
        assert_eq!(lines(&mtext(r"aaaa bbbb\~cccc", 10.0, width), None).0, ["aaaa", "bbbb cccc"]);
        let cjk = lines(&mtext("\u{4E2D}\u{6587}\u{6D4B}\u{8BD5}\u{6587}", 10.0, 2.5 * 10.0 * EM_PER_HEIGHT), None);
        assert_eq!(cjk.0, ["\u{4E2D}\u{6587}", "\u{6D4B}\u{8BD5}", "\u{6587}"]);
    }

    #[test]
    fn breaks_and_box_do_not_depend_on_the_font() {
        let m = mtext(
            "This is one long line without any Enter in it, and it must break by itself at the width of its box",
            12.0,
            260.0,
        );
        let by_metric = lines(&m, None);
        assert!(by_metric.0.len() > 1);
        assert_eq!(by_metric, lines(&m, Some(0.3)));
        assert_eq!(by_metric, lines(&m, Some(0.9)));
        assert!((by_metric.1[1] + single_line_height(&m, by_metric.0.len())).abs() < 1e-9);
        assert!(by_metric.1[2] <= m.rectangle_width);
    }

    #[test]
    fn box_covers_mixed_heights_and_paragraph_spacing() {
        let mut m = mtext(r"{\H2;tiny}\Pnormal 0\Pnormal 1\Pnormal 2", 10.0, 0.0);
        let mixed = lines(&m, None).1;
        assert!(mixed[1] < -(2.0 + 2.0 * 50.0 / 3.0 + 10.0), "{mixed:?}");
        m.value = r"\pb2;one\Ptwo\Pthree".into();
        let spaced = lines(&m, None).1;
        m.value = r"one\Ptwo\Pthree".into();
        assert!(spaced[1] < lines(&m, None).1[1], "{spaced:?}");
        // Two relative heights multiply.
        m.value = r"\H2x;\H2x;A".into();
        assert_eq!(lines(&m, None).1[1], -40.0);
    }

    #[test]
    fn box_covers_every_column() {
        let mut m = mtext(r"left\Nright", 10.0, 250.0);
        m.column_data.column_type = 1;
        m.column_data.column_count = 2;
        m.column_data.width = 120.0;
        m.column_data.gutter = 10.0;
        let (_, [left, _, right, _]) = lines(&m, None);
        assert!(left == 0.0 && right > 130.0, "{left} {right}");
    }

    #[test]
    fn box_follows_attachment_and_paragraph_alignment() {
        let mut m = mtext("AB", 10.0, 100.0);
        let width = lines(&m, None).1[2];
        m.attachment_point = AttachmentPoint::BottomRight;
        assert_eq!(lines(&m, None).1, [-width, 0.0, 0.0, 10.0]);
        m.value = r"\pql;AB".into();
        assert_eq!(lines(&m, None).1, [-100.0, 0.0, width - 100.0, 10.0]);
    }

    #[test]
    fn trailing_spaces_do_not_move_aligned_text() {
        for attachment in [AttachmentPoint::TopCenter, AttachmentPoint::TopRight] {
            let mut m = mtext("one two AAAA", 20.0, 120.0);
            m.attachment_point = attachment;
            let plain = lines(&m, Some(0.5));
            m.value.push_str(&" ".repeat(12));
            assert_eq!(lines(&m, Some(0.5)).1, plain.1);
        }
    }

    #[test]
    fn non_breaking_spaces_are_as_wide_as_drawn_and_not_visible() {
        let layout_of = |value: &str| {
            let m = mtext(value, 10.0, 0.0);
            let doc = DocDecodeCtx::default_western().decode_mtext_spans(value, "");
            let opts = LayoutOpts { font_advance: None, linked_column_width: None };
            let out = layout_mtext(&m, &doc, m.height, 1.0, opts);
            (out.runs.iter().map(|run| (run.text.clone(), run.x)).collect::<Vec<_>>(), out.extent)
        };
        let nbsp = "A\u{A0}\u{A0}\u{A0}X{\\C1;B}";
        assert_eq!(layout_of(nbsp), layout_of(&nbsp.replace('\u{A0}', " ")));
        assert_eq!(layout_of(r"\~").1, None);
    }

    #[test]
    fn a_word_that_fits_moves_below_leading_spaces() {
        let m = mtext(&format!("{}one two", " ".repeat(12)), 20.0, 60.0);
        let (text, [_, bottom, right, _]) = lines(&m, None);
        assert_eq!(text, ["one", "two"]);
        assert!(right <= m.rectangle_width && (bottom + single_line_height(&m, 3)).abs() < 1e-9);
    }

    #[test]
    fn vertical_text_is_aligned_by_its_drawn_width() {
        let mut m = mtext("mmm", 10.0, 0.0);
        m.drawing_direction = DrawingDirection::TopToBottom;
        m.attachment_point = AttachmentPoint::TopRight;
        let doc = DocDecodeCtx::default_western().decode_mtext_spans(&m.value, "");
        let opts = LayoutOpts { font_advance: Some(&|_| 0.9), linked_column_width: None };
        let out = layout_mtext(&m, &doc, m.height, 1.0, opts);
        assert!((out.runs[0].x + 0.9 * 10.0 * EM_PER_HEIGHT).abs() < 1e-5);
        assert_eq!(out.extent.map(|e| e[2]), Some(0.0));
    }

    #[test]
    fn box_holds_stacks_and_survives_an_infinite_width() {
        let (_, stack) = lines(&mtext(r"12\S1/2;", 10.0, 0.0), None);
        assert!((stack[3] - 1.0).abs() < 1e-9 && (stack[1] + 11.0).abs() < 1e-9, "{stack:?}");
        let finite = lines(&mtext("ABC def", 10.0, 0.0), None);
        assert_eq!(lines(&mtext("ABC def", 10.0, f64::INFINITY), None), finite);
    }
}
