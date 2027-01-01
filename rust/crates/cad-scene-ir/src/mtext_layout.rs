//! Place decoded MTEXT spans in local CAD coordinates, once for drawing and for bounds.
//!
//! Line breaks use [`cad_char_em_advance`], never the advances of the font found on this
//! machine, so the same call gives the same lines and the same box for every font. The font
//! only places the runs along a line. A caller that knows the width of linked columns must
//! pass it for the bounds too.
//!
//! The one exception is a character the style's SHX fonts draw. The backends stroke it with
//! its SHX advance, as AutoCAD does, so that advance places it, breaks its line and bounds it.
//! Bounds and drawing pass the same fonts and get the same lines.
use acadrust::entities::mtext::DrawingDirection;
use acadrust::entities::mtext_format::{
    MTextColor, MTextDocument, MTextLineAlignment, MTextLineSpacing, MTextParagraph,
    MTextParagraphAlignment, MTextScalar, SpanProperties, StackingData, StackingType,
};
use acadrust::entities::{EntityType, LineSpacingStyle, MText};
use acadrust::types::Handle;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Color};
use crate::shx_font::{ShxFontRegistry, ShxTextFonts};
use cad_kernel::{cad_char_em_advance, clamp_mtext_line_spacing_factor, is_cjk_break_char};
use std::collections::HashMap;

mod paragraph;

/// Font em size per unit of CAD text height.
pub const EM_PER_HEIGHT: f64 = 1.28;
/// Width factor of text whose style does not set one.
pub const MTEXT_DEFAULT_WIDTH: f64 = 0.78;
/// Least advance, in em, of a space next to another space.
const PADDED_SPACE_EM: f64 = 0.56;
const NBSP: char = '\u{00A0}';
/// Stacked numerator/denominator height as a fraction of the surrounding text height.
const STACK_TEXT_SCALE: f64 = 0.65;
/// Vertical midpoint of a nominal line of text, in multiples of its height.
const STACK_MID_Y: f64 = 0.50;
/// Half-gap between a horizontal fraction bar and its numerator/denominator boxes.
const STACK_HORIZ_HALF_GAP: f64 = 0.15;
/// Half-gap between numerator and denominator in bar-less tolerance/decimal stacks.
const STACK_LIMIT_HALF_GAP: f64 = 0.08;
/// Vertical half-span of a diagonal fraction bar around `STACK_MID_Y`.
const STACK_DIAG_HALF_DY: f64 = 0.62;
/// Horizontal half-span of a diagonal fraction bar, scaled by `height * horizontal_scale`.
const STACK_DIAG_HALF_DX: f64 = 0.32;
/// Horizontal clearance between each diagonal fraction half and the slash midpoint.
const STACK_DIAG_PAD: f64 = 0.08;
/// Fraction bar stroke thickness in multiples of the stack's nominal text height.
const STACK_BAR_THICKNESS: f64 = 0.06;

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

fn span_color(properties: &SpanProperties) -> Option<Color> {
    if let Some((r, g, b)) = properties.color_rgb {
        return Some(Color::Rgb { r, g, b });
    }
    Some(match properties.color? {
        MTextColor::None => return None,
        MTextColor::Index(i) => Color::from_index(i as i16),
        MTextColor::TrueColor(v) => Color::from_true_color_value(v as i32),
        MTextColor::ByBlock => Color::ByBlock,
        MTextColor::ByLayer => Color::ByLayer,
    })
}

pub struct Run<'a> {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub y_offset: f64,
    pub height: f64,
    pub width: f64,
    pub properties: &'a SpanProperties,
    align_height: f64,
}

impl Run<'_> {
    pub fn color(&self) -> Option<Color> {
        span_color(self.properties)
    }
}

/// A divider stroke for a stacked fraction (`/` horizontal or `#` diagonal),
/// in the same local CAD coordinates as [`Run`], before entity rotation/transform.
#[derive(Debug, Clone)]
pub struct StackBar<'a> {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub thickness: f64,
    pub properties: &'a SpanProperties,
    align_height: f64,
}

impl StackBar<'_> {
    pub fn color(&self) -> Option<Color> {
        span_color(self.properties)
    }
}

pub const MAX_RUNS: usize = 8192;
// Chunk before reaching the raster and PDF single-run safety limit.
pub const RUN_CHARS: usize = 512;

pub struct Layout<'a> {
    pub runs: Vec<Run<'a>>,
    /// Divider bars for stacked fractions (`/` horizontal, `#` diagonal) in local MTEXT coordinates.
    pub bars: Vec<StackBar<'a>>,
    pub incomplete: bool,
    /// Box of the visible text relative to the insertion point, before rotation, as
    /// `[left, bottom, right, top]`. Descenders are left out and blank lines count for the
    /// height. `None` when there is nothing to see. It uses no TrueType font, only the
    /// style's SHX fonts for the characters they stroke.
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

/// The SHX fonts an MTEXT style names, in the registry its backends stroke them from.
#[derive(Clone, Copy)]
pub struct StyleShx<'a> {
    pub registry: &'a ShxFontRegistry,
    /// The style's primary font. A span's own font (`\f`) takes its place, as when drawn.
    pub primary: &'a str,
    pub big_font: &'a str,
}

pub struct LayoutOpts<'a> {
    /// Advance in em of a character in the drawn font. `None` places by the line metric.
    pub font_advance: Option<&'a dyn Fn(char) -> f64>,
    pub linked_column_width: Option<f64>,
    /// The style's SHX fonts. `None` when the caller has none to stroke with.
    pub shx: Option<StyleShx<'a>>,
}

impl<'a> LayoutOpts<'a> {
    fn char_advance(&self, text: &str, i: usize, ch: char) -> Advance {
        let metric = char_advance_em(text, i, cad_char_em_advance(ch));
        let pen = self.font_advance.map_or(metric, |f| char_advance_em(text, i, f(ch)));
        Advance { pen, metric }
    }

    /// Advance of `ch` at `height` and `width`, both as stroked from `shx` when it draws the
    /// character, else on the pen of the drawn font next to the line metric.
    fn sized_char_advance(
        &self,
        shx: Option<ShxTextFonts<'a>>,
        (text, i, ch): (&str, usize, char),
        (height, width): (f64, f64),
    ) -> Advance {
        if let Some(step) = shx.and_then(|fonts| fonts.char_advance(ch, height, width)) {
            return Advance { pen: step, metric: step };
        }
        let scale = height * EM_PER_HEIGHT * f64::from(horizontal_scale(width));
        let em = self.char_advance(text, i, ch);
        Advance { pen: em.pen * scale, metric: em.metric * scale }
    }

    fn text_advance(&self, shx: Option<ShxTextFonts<'a>>, text: &str, height: f64, width: f64) -> Advance {
        let (mut em, mut stroked) = (Advance::default(), 0.0);
        for (i, ch) in text.char_indices() {
            match shx.and_then(|fonts| fonts.char_advance(ch, height, width)) {
                Some(step) => stroked += step,
                None => em += self.char_advance(text, i, ch),
            }
        }
        let scale = height * EM_PER_HEIGHT * f64::from(horizontal_scale(width));
        Advance { pen: em.pen * scale + stroked, metric: em.metric * scale + stroked }
    }

    /// The SHX fonts a span is drawn with, `None` when none of them is loaded.
    fn span_shx(&self, properties: &SpanProperties) -> Option<ShxTextFonts<'a>> {
        let shx = self.shx?;
        let primary = properties
            .font
            .as_ref()
            .map(|f| f.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(shx.primary);
        shx.registry.text_fonts((primary, shx.big_font))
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

/// Direction of the text baseline. Defined once in `cad-kernel`.
pub use cad_kernel::mtext_rotation;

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
    paragraph: paragraph::Paragraph,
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
        if let Some(ref st) = span.stacking {
            units.push(ParaUnit::Stack { st, height, width, properties });
            continue;
        }
        let shx = params.opts.span_shx(properties);
        // Measured as it is drawn, so that neighbouring spaces get the same advance there.
        let drawn: String = span.text.chars().map(glyph).collect();
        for (ch, (i, drawn_ch)) in span.text.chars().zip(drawn.char_indices()) {
            let advance = params.opts.sized_char_advance(shx, (&drawn, i, drawn_ch), (height, width));
            units.push(ParaUnit::Char { ch, advance, height, width, span_idx, properties });
        }
    }
    units
}

/// A non-breaking space only differs from a space in where the line may break.
fn glyph(ch: char) -> char {
    if ch == NBSP || ch == '\t' { ' ' } else { ch }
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

fn line_align_shift(align: Option<MTextLineAlignment>, line_h: f64, item_h: f64) -> f64 {
    match align.unwrap_or_default() {
        MTextLineAlignment::Bottom => 0.0,
        MTextLineAlignment::Middle => 0.5 * (line_h - item_h),
        MTextLineAlignment::Top => line_h - item_h,
    }
}

struct DiagonalMetrics {
    num_x: f64,
    den_x: f64,
    bar_x0: f64,
    bar_x1: f64,
    slot: f64,
}

fn diagonal_metrics(num_w: f64, den_w: f64, pad: f64, slash_half_dx: f64) -> DiagonalMetrics {
    let mid = (num_w + pad).max(slash_half_dx);
    let num_x = mid - pad - num_w;
    let den_x = mid + pad;
    let bar_x0 = mid - slash_half_dx;
    let bar_x1 = mid + slash_half_dx;
    let slot = (den_x + den_w).max(bar_x1);
    DiagonalMetrics { num_x, den_x, bar_x0, bar_x1, slot }
}

struct StackGeometry {
    slot: Advance,
    num_x: f64,
    num_off: f64,
    den_x: f64,
    den_off: f64,
    bar: Option<([f64; 2], [f64; 2])>,
}

fn stack_geometry(
    kind: StackingType,
    height: f64,
    width: f64,
    num: Advance,
    den: Advance,
) -> StackGeometry {
    let sub_h = height * STACK_TEXT_SCALE;
    match kind {
        StackingType::Horizontal => {
            let slot = Advance { pen: num.pen.max(den.pen), metric: num.metric.max(den.metric) };
            let bar_y = STACK_MID_Y * height;
            let bar = (slot.pen > 0.0).then_some(([0.0, bar_y], [slot.pen, bar_y]));
            StackGeometry {
                slot,
                num_x: 0.5 * (slot.pen - num.pen),
                num_off: bar_y + STACK_HORIZ_HALF_GAP * height,
                den_x: 0.5 * (slot.pen - den.pen),
                den_off: bar_y - STACK_HORIZ_HALF_GAP * height - sub_h,
                bar,
            }
        }
        StackingType::Diagonal => {
            let wf = f64::from(horizontal_scale(width));
            let pad = STACK_DIAG_PAD * height * wf;
            let slash_half_dx = STACK_DIAG_HALF_DX * height * wf;
            let pen = diagonal_metrics(num.pen, den.pen, pad, slash_half_dx);
            let metric = diagonal_metrics(num.metric, den.metric, pad, slash_half_dx);
            let bar_y0 = (STACK_MID_Y - STACK_DIAG_HALF_DY) * height;
            let bar_y1 = (STACK_MID_Y + STACK_DIAG_HALF_DY) * height;
            StackGeometry {
                slot: Advance { pen: pen.slot, metric: metric.slot },
                num_x: pen.num_x,
                num_off: STACK_MID_Y * height,
                den_x: pen.den_x,
                den_off: STACK_MID_Y * height - sub_h,
                bar: Some(([pen.bar_x0, bar_y0], [pen.bar_x1, bar_y1])),
            }
        }
        StackingType::Limit | StackingType::Decimal => {
            let slot = Advance { pen: num.pen.max(den.pen), metric: num.metric.max(den.metric) };
            let mid = STACK_MID_Y * height;
            StackGeometry {
                slot,
                num_x: 0.5 * (slot.pen - num.pen),
                num_off: mid + STACK_LIMIT_HALF_GAP * height,
                den_x: 0.5 * (slot.pen - den.pen),
                den_off: mid - STACK_LIMIT_HALF_GAP * height - sub_h,
                bar: None,
            }
        }
    }
}

struct MeasuredStack<'a> {
    num_drawn: String,
    den_drawn: String,
    geom: StackGeometry,
    height: f64,
    width: f64,
    properties: &'a SpanProperties,
}

struct LineState<'a, 'b> {
    runs: &'b mut Vec<Run<'a>>,
    bars: &'b mut Vec<StackBar<'a>>,
    line_begin: usize,
    bar_begin: usize,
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
        let origin = cur.column + (rules.align - params.ax) * params.wrap_width.max(0.0)
            - rules.align * cur.paragraph.right;
        // Trailing spaces hang past the text and do not move it.
        let left = origin - rules.align * self.ink_end.pen;
        for run in &mut self.runs[self.line_begin..] {
            let shift = line_align_shift(run.properties.line_align, h, run.align_height);
            run.x += left;
            run.y = shift - baseline + run.y_offset;
            if !run.text.trim().is_empty() {
                include(&mut cur.rise, run.y, run.y + run.height);
            }
        }
        for bar in &mut self.bars[self.bar_begin..] {
            let shift = line_align_shift(bar.properties.line_align, h, bar.align_height);
            let dy = shift - baseline;
            bar.start[0] += left;
            bar.end[0] += left;
            bar.start[1] += dy;
            bar.end[1] += dy;
            let half_t = 0.5 * bar.thickness;
            include(
                &mut cur.rise,
                bar.start[1].min(bar.end[1]) - half_t,
                bar.start[1].max(bar.end[1]) + half_t,
            );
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
        self.bar_begin = self.bars.len();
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
                align_height: height,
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

    fn measured_stack(params: &LayoutParams<'_>, unit: &ParaUnit<'a>) -> Option<MeasuredStack<'a>> {
        let ParaUnit::Stack { st, height, width, properties } = *unit else {
            return None;
        };
        let num_drawn: String = st.numerator.chars().map(glyph).collect();
        let den_drawn: String = st.denominator.chars().map(glyph).collect();
        let has_num = !num_drawn.trim().is_empty();
        let has_den = !den_drawn.trim().is_empty();
        if !has_num && !has_den {
            return None;
        }
        let sub_h = height * STACK_TEXT_SCALE;
        let shx = params.opts.span_shx(properties);
        let advance_of = |text: &str| params.opts.text_advance(shx, text, sub_h, width);
        let num = if has_num { advance_of(&num_drawn) } else { Advance::default() };
        let den = if has_den { advance_of(&den_drawn) } else { Advance::default() };
        let geom = stack_geometry(st.stacking_type, height, width, num, den);
        Some(MeasuredStack { num_drawn, den_drawn, geom, height, width, properties })
    }

    fn push_stack(
        &mut self,
        params: &LayoutParams<'_>,
        unit: &ParaUnit<'a>,
        line_pitch: f64,
        cur: &mut LayoutCursor,
    ) -> bool {
        let Some(MeasuredStack { num_drawn, den_drawn, geom, height, width, properties }) =
            Self::measured_stack(params, unit)
        else {
            return true;
        };
        let sub_h = height * STACK_TEXT_SCALE;
        let x_base = if params.vertical { cur.column } else { self.pos.pen };
        let y_base = if params.vertical { -cur.down - height } else { 0.0 };
        for (visible, text, x_rel, off) in [
            (!num_drawn.trim().is_empty(), num_drawn, geom.num_x, geom.num_off),
            (!den_drawn.trim().is_empty(), den_drawn, geom.den_x, geom.den_off),
        ] {
            if !visible {
                continue;
            }
            let y = if params.vertical { y_base + off } else { 0.0 };
            if params.vertical {
                include(&mut cur.rise, y, y + sub_h);
            }
            let run = Run {
                text,
                x: x_base + x_rel,
                y,
                y_offset: if params.vertical { 0.0 } else { off },
                height: sub_h,
                width,
                properties,
                align_height: height,
            };
            if !self.new_run(run) {
                return false;
            }
        }
        if let Some(([bx0, by0], [bx1, by1])) = geom.bar {
            let thickness = height * STACK_BAR_THICKNESS;
            let bar = StackBar {
                start: [x_base + bx0, y_base + by0],
                end: [x_base + bx1, y_base + by1],
                thickness,
                properties,
                align_height: height,
            };
            if params.vertical {
                let half_t = 0.5 * thickness;
                include(
                    &mut cur.rise,
                    bar.start[1].min(bar.end[1]) - half_t,
                    bar.start[1].max(bar.end[1]) + half_t,
                );
            }
            self.bars.push(bar);
        }
        self.tallest = self.tallest.max(height);
        self.advance_by(params, geom.slot, (height, geom.slot.metric > 0.0), cur);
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
    bars: &mut Vec<StackBar<'a>>,
    cur: &mut LayoutCursor,
) -> bool {
    if para.starts_column {
        cur.column += params.wrap_width.max(params.base) + params.gutter;
        cur.down = 0.0;
    }
    let pp = &para.properties;
    let rules = paragraph_rules(params, para);
    if !params.vertical {
        cur.paragraph.update(para, params.base);
    }
    let mut start = cur.paragraph.first();
    let right = params.wrap_width - cur.paragraph.right;
    cur.down += pp.spacing_before_distance(params.base).unwrap_or(0.0);
    let line_begin = runs.len();
    let bar_begin = bars.len();
    let mut line = LineState {
        runs,
        bars,
        line_begin,
        bar_begin,
        pos: Advance { pen: start, metric: start },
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
        if !params.vertical && matches!(units[i], ParaUnit::Char { ch: '\t', .. }) {
            line.pos = cur.paragraph.tab(line.pos, &units[i + 1..], params);
            line.prev_span = None;
            i += 1;
            continue;
        }
        // A word stays whole. When it is wider than the box it extends beyond it.
        let word_len = units[i..].iter().take_while(|u| is_word_unit(u)).count();
        let token = &units[i..i + word_len.max(1)];
        i += token.len();
        let fits = |x: f64, w: f64| x + w <= right;
        let moves_down = token_width(token).is_some_and(|w| {
            !fits(line.pos.metric, w)
                && (line.ink_start.is_some() || (line.pos.metric > start && fits(cur.paragraph.left, w)))
        });
        if wraps && moves_down {
            line.trim_trailing_spaces();
            line.finish(params, &rules, cur);
            start = cur.paragraph.left;
            line.pos = Advance { pen: start, metric: start };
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
        factor: clamp_mtext_line_spacing_factor(m.line_spacing_factor),
        line_spacing_style: m.line_spacing_style,
    };
    let mut runs = Vec::<Run<'a>>::new();
    let mut bars = Vec::<StackBar<'a>>::new();
    let mut cur = LayoutCursor::default();
    let mut incomplete = false;
    for para in &doc.paragraphs {
        if !layout_paragraph(&params, para, &mut runs, &mut bars, &mut cur) {
            incomplete = true;
            break;
        }
    }
    let up = ay * cur.bottom;
    let back = |right: f64| if params.vertical { ax * right } else { 0.0 };
    let pen_back = back(cur.right.pen);
    runs.retain_mut(|run| {
        run.y += up;
        run.x -= pen_back;
        !run.text.trim().is_empty()
    });
    for bar in &mut bars {
        bar.start[0] -= pen_back;
        bar.end[0] -= pen_back;
        bar.start[1] += up;
        bar.end[1] += up;
    }
    // Blank lines before and after the text count for the height.
    include(&mut cur.rise, -cur.bottom, 0.0);
    let back = back(cur.right.metric);
    let extent = cur.ink.zip(cur.rise).map(|((x0, x1), (y0, y1))| [x0 - back, up + y0, x1 - back, up + y1]);
    Layout { runs, bars, incomplete, extent }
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

    pub(super) fn positioned_runs(m: &MText, font_em: Option<f64>) -> (Vec<(String, f64, f64)>, [f64; 4]) {
        let doc = DocDecodeCtx::default_western().decode_mtext_spans(&m.value, "");
        let advance = |_| font_em.unwrap_or_default();
        let font_advance = font_em.is_some().then_some(&advance as &dyn Fn(char) -> f64);
        let opts = LayoutOpts { font_advance, linked_column_width: None, shx: None };
        let out = layout_mtext(m, &doc, m.height, 1.0, opts);
        assert!(!out.incomplete);
        let runs = out.runs.into_iter().map(|r| (r.text, r.x, r.y)).collect();
        (runs, out.extent.expect("visible text"))
    }

    /// Lines from top to bottom, and the box, for a font of the given advance.
    fn lines(m: &MText, font_em: Option<f64>) -> (Vec<String>, [f64; 4]) {
        let (runs, bounds) = positioned_runs(m, font_em);
        let mut rows: Vec<(f64, String)> = Vec::new();
        for (text, _, y) in runs {
            match rows.last_mut() {
                Some((prev, row)) if *prev == y => row.push_str(&text),
                _ => rows.push((y, text)),
            }
        }
        (rows.into_iter().map(|(_, text)| text).collect(), bounds)
    }

    /// Text font whose glyphs advance 0.9 of the height and whose space advances 0.6: wider
    /// than the line metric, like `romans.shx` or `simplex.shx`.
    fn wide_shx_registry() -> ShxFontRegistry {
        let space: &[u8] = &[0x00, 0x02, 0x60, 0x00];
        let bar: &[u8] = &[0x00, 0x01, 0x80, 0x02, 0x10, 0x00];
        let shapes: Vec<(u16, &[u8])> =
            std::iter::once((0x20, space)).chain((0x21..0x7F).map(|code| (code, bar))).collect();
        let info = b"WIDE\x00\x0a\x02\x00\x00";
        let mut buf = b"AutoCAD-86 shapes 1.1\r\n\x1a".to_vec();
        for v in [0u16, 255, shapes.len() as u16 + 1, 0, info.len() as u16] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for (code, raw) in &shapes {
            buf.extend_from_slice(&code.to_le_bytes());
            buf.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        }
        buf.extend_from_slice(info);
        for (_, raw) in &shapes {
            buf.extend_from_slice(raw);
        }
        let mut reg = ShxFontRegistry::default();
        reg.register_font(crate::shx_font::ShxFont::parse("wide.shx", &buf).expect("wide font"));
        reg
    }

    /// Width of ASCII text stroked with the wide font at `height`.
    fn wide_width(text: &str, height: f64) -> f64 {
        text.chars().map(|ch| (if ch == ' ' { 0.6 } else { 0.9 }) * height).sum()
    }

    /// Runs as `(x, y, text)` and the box, laid out with `shx` as the style's SHX fonts.
    fn shx_runs(m: &MText, shx: Option<StyleShx<'_>>) -> (Vec<(f64, f64, String)>, [f64; 4]) {
        let doc = DocDecodeCtx::default_western().decode_mtext_spans(&m.value, "");
        let opts = LayoutOpts { font_advance: None, linked_column_width: None, shx };
        let out = layout_mtext(m, &doc, m.height, 1.0, opts);
        let runs = out.runs.iter().map(|run| (run.x, run.y, run.text.clone())).collect();
        (runs, out.extent.expect("visible text"))
    }

    /// Each line's text as it is stroked: the runs that share a baseline, in order.
    fn shx_lines(runs: &[(f64, f64, String)]) -> Vec<String> {
        let mut rows: Vec<(f64, String)> = Vec::new();
        for (_, y, text) in runs {
            match rows.last_mut() {
                Some((row_y, row)) if row_y == y => row.push_str(text),
                _ => rows.push((*y, text.clone())),
            }
        }
        rows.into_iter().map(|(_, text)| text.trim_end().to_string()).collect()
    }

    #[test]
    fn shx_text_wraps_places_and_bounds_by_the_advances_it_is_stroked_with() {
        let reg = wide_shx_registry();
        let shx = StyleShx { registry: &reg, primary: "wide.shx", big_font: "" };
        let m = mtext(
            r"FOUNDATION {\C1;VENTILATION} EQUAL TO 300 SQ MM OF NET OPENING FOR EACH {\C3;45700 SQ MM} OF UNDER FLOOR AREA. ALL FOUNDATION TO COMPLY.",
            5.0,
            100.0,
        );
        let (runs, [left, _, right, _]) = shx_runs(&m, Some(shx));
        let lines = shx_lines(&runs);
        assert!(lines.len() > 1, "{lines:?}");
        let widest = lines.iter().map(|line| wide_width(line, m.height)).fold(0.0, f64::max);
        assert!(widest <= m.rectangle_width + 1e-9, "a stroked line leaves its box: {widest} {lines:?}");
        assert_eq!(left, 0.0);
        assert!((right - widest).abs() < 1e-9, "the box is the stroked ink: {right} vs {widest}");
        // Every run starts where the strokes of the run before it on its line end.
        for pair in runs.windows(2).filter(|pair| pair[0].1 == pair[1].1) {
            let end = pair[0].0 + wide_width(&pair[0].2, m.height);
            assert!((pair[1].0 - end).abs() < 1e-9, "{pair:?}");
        }
        assert!(runs.windows(2).any(|pair| pair[0].1 == pair[1].1), "colour spans split lines into runs");

        // The line metric alone breaks later than the SHX strokes need: drawn with them,
        // those lines would leave the box.
        let (metric_runs, _) = shx_runs(&m, None);
        let metric_widest =
            shx_lines(&metric_runs).iter().map(|line| wide_width(line, m.height)).fold(0.0, f64::max);
        assert!(metric_widest > m.rectangle_width, "{metric_widest}");
    }

    #[test]
    fn shx_fonts_or_glyphs_that_are_not_loaded_keep_the_line_metric() {
        let reg = wide_shx_registry();
        let cases = [
            ("AAAA BBBB CCCC DDDD", "missing.shx", ""),
            ("AAAA BBBB CCCC DDDD", "", ""),
            ("\u{4E2D}\u{6587}\u{6D4B}\u{8BD5}\u{6587}", "wide.shx", ""),
        ];
        for (value, primary, big_font) in cases {
            let m = mtext(value, 10.0, 60.0);
            let shx = StyleShx { registry: &reg, primary, big_font };
            assert_eq!(shx_runs(&m, Some(shx)), shx_runs(&m, None), "{value} with {primary:?}");
        }
        // The big font alone strokes ASCII too, as the backends draw it.
        let m = mtext("AAAA", 10.0, 0.0);
        let big_only = StyleShx { registry: &reg, primary: "missing.shx", big_font: "wide.shx" };
        assert!((shx_runs(&m, Some(big_only)).1[2] - wide_width("AAAA", 10.0)).abs() < 1e-9);
    }

    #[test]
    fn a_shx_word_wider_than_the_box_stays_whole_and_stacks_use_shx_advances() {
        let reg = wide_shx_registry();
        let shx = StyleShx { registry: &reg, primary: "wide.shx", big_font: "" };
        let word = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let (runs, [_, _, right, _]) = shx_runs(&mtext(&format!("{word} AB"), 5.0, 50.0), Some(shx));
        assert_eq!(shx_lines(&runs), [word, "AB"]);
        assert!((right - wide_width(word, 5.0)).abs() < 1e-9 && right > 50.0);
        // "12" then a fraction slot as wide as its wider half, both stroked at 0.65 height.
        let (_, [_, _, right, _]) = shx_runs(&mtext(r"12\S1/22;", 10.0, 0.0), Some(shx));
        let expected = wide_width("12", 10.0) + wide_width("22", 10.0 * STACK_TEXT_SCALE);
        assert!((right - expected).abs() < 1e-9, "{right} vs {expected}");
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
            let opts = LayoutOpts { font_advance: None, linked_column_width: None, shx: None };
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
        let opts = LayoutOpts { font_advance: Some(&|_| 0.9), linked_column_width: None, shx: None };
        let out = layout_mtext(&m, &doc, m.height, 1.0, opts);
        assert!((out.runs[0].x + 0.9 * 10.0 * EM_PER_HEIGHT).abs() < 1e-5);
        assert_eq!(out.extent.map(|e| e[2]), Some(0.0));
    }

    #[test]
    fn box_holds_stacks_and_survives_an_infinite_width() {
        let (_, stack) = lines(&mtext(r"12\S1/2;", 10.0, 0.0), None);
        assert!((stack[3] - 3.0).abs() < 1e-9 && (stack[1] + 13.0).abs() < 1e-9, "{stack:?}");
        let finite = lines(&mtext("ABC def", 10.0, 0.0), None);
        assert_eq!(lines(&mtext("ABC def", 10.0, f64::INFINITY), None), finite);
    }

    #[test]
    fn line_spacing_factor_out_of_autocad_range_lays_out_at_the_nearest_valid_one() {
        let mut m = mtext(r"one\Ptwo\Pthree", 10.0, 0.0);
        let mut at = |factor: f64| {
            m.line_spacing_factor = factor;
            lines(&m, None)
        };
        let (top, low, one) = (at(4.0), at(0.25), at(1.0));
        assert_eq!(top.0, ["one", "two", "three"]);
        // A wider valid factor still spreads the lines further apart.
        assert!(top.1[1] < one.1[1] && one.1[1] < low.1[1], "{top:?} {one:?} {low:?}");
        // A damaged file's huge factor lays out as 4, with a finite box, not an inf one.
        for huge in [4.5, 1e6, 1e300, f64::MAX] {
            let out = at(huge);
            assert_eq!(out, top, "{huge}");
            assert!(out.1.iter().all(|v| v.is_finite()), "{huge}");
        }
        // A tiny positive factor lays out as 0.25, so lines never fall onto each other.
        for tiny in [f64::MIN_POSITIVE, 1e-300, 0.1] {
            assert_eq!(at(tiny), low, "{tiny}");
        }
        // No finite positive number: the default 1, not a refusal.
        for bad in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            assert_eq!(at(bad), one, "{bad}");
        }
    }

    fn layout_of(m: &MText, font_em: Option<f64>) -> (MTextDocument, Layout<'static>) {
        let doc = Box::leak(Box::new(
            DocDecodeCtx::default_western().decode_mtext_spans(&m.value, ""),
        ));
        let advance = move |_: char| font_em.unwrap_or_default();
        let font_advance = font_em.is_some().then_some(&advance as &dyn Fn(char) -> f64);
        let opts = LayoutOpts { font_advance, linked_column_width: None, shx: None };
        let out = layout_mtext(m, doc, m.height, 1.0, opts);
        (doc.clone(), out)
    }

    #[test]
    fn horizontal_stacked_fraction_emits_centered_non_overlapping_bar() {
        let m = mtext(r"12\S1/16;", 10.0, 0.0);
        let (_, out) = layout_of(&m, None);
        assert_eq!(out.bars.len(), 1, "horizontal fraction must emit 1 bar");
        let num = out.runs.iter().find(|r| r.text == "1").expect("numerator");
        let den = out.runs.iter().find(|r| r.text == "16").expect("denominator");
        let bar = &out.bars[0];
        // Horizontal bar spanning the wider denominator slot.
        assert!((bar.start[1] - bar.end[1]).abs() < 1e-9, "bar must be horizontal: {bar:?}");
        assert!(bar.end[0] > bar.start[0], "bar must have positive length: {bar:?}");
        assert!((bar.start[0] - den.x).abs() < 1e-9, "bar left must align with slot");
        assert!(num.x > den.x, "narrower numerator must be centered over denominator");
        // Clean vertical clearance on both sides of the bar.
        let half_t = 0.5 * bar.thickness;
        assert!(den.y + den.height < bar.start[1] - half_t, "denominator must not touch bar");
        assert!(bar.start[1] + half_t < num.y, "numerator must not touch bar");
        let gap_top = num.y - bar.start[1];
        let gap_bot = bar.start[1] - (den.y + den.height);
        assert!((gap_top - gap_bot).abs() < 1e-9, "bar must be vertically centered: {gap_top} vs {gap_bot}");
        assert!((bar.thickness - 0.6).abs() < 1e-9);
    }

    #[test]
    fn diagonal_stacked_fraction_emits_ascending_slash_between_halves() {
        let m = mtext(r#"8'-6 \S15#16;""#, 10.0, 0.0);
        let (_, out) = layout_of(&m, None);
        assert_eq!(out.bars.len(), 1, "diagonal fraction must emit 1 bar");
        let num = out.runs.iter().find(|r| r.text == "15").expect("numerator");
        let den = out.runs.iter().find(|r| r.text == "16").expect("denominator");
        let bar = &out.bars[0];
        assert!(bar.end[0] > bar.start[0] && bar.end[1] > bar.start[1], "slash must ascend: {bar:?}");
        assert!(num.x < den.x && num.y > den.y, "numerator must be upper-left of denominator");
        let mid_x = 0.5 * (bar.start[0] + bar.end[0]);
        let mid_y = 0.5 * (bar.start[1] + bar.end[1]);
        let num_w = LayoutOpts { font_advance: None, linked_column_width: None, shx: None }
            .text_advance(None, &num.text, num.height, 1.0)
            .pen;
        assert!(num.x + num_w < mid_x, "numerator must stay left of slash midpoint");
        assert!(den.x > mid_x, "denominator must stay right of slash midpoint");
        assert!(mid_y > den.y && mid_y < num.y + num.height);
        // Extent must be independent of the drawn font.
        let ext_default = out.extent.expect("extent");
        assert_eq!(layout_of(&m, Some(0.35)).1.extent, Some(ext_default));
        assert_eq!(layout_of(&m, Some(0.85)).1.extent, Some(ext_default));
        assert!(bar.start[0] >= ext_default[0] && bar.end[0] <= ext_default[2]);
        assert!(bar.start[1] >= ext_default[1] && bar.end[1] <= ext_default[3]);
    }

    #[test]
    fn tolerance_and_decimal_stacks_emit_no_bar_and_do_not_overlap() {
        for raw in [r"10\S+0.05^-0.02;", r"\S1^2;", r"\S1^ 2;", r"\S3~.4;"] {
            let m = mtext(raw, 10.0, 0.0);
            let (_, out) = layout_of(&m, None);
            assert!(out.bars.is_empty(), "{raw} must not emit a fraction bar: {:?}", out.bars);
            let den = out.runs.last().expect("denominator");
            let num = &out.runs[out.runs.len() - 2];
            assert!(
                num.y > den.y + den.height,
                "{raw}: numerator ({}) must clear denominator top ({})",
                num.y,
                den.y + den.height
            );
        }
    }

    #[test]
    fn stacked_fraction_edge_cases_empty_sides_spaces_color_and_alignments() {
        // Empty numerator or denominator still draws a valid bar inside extent.
        for raw in [r"\S/2;", r"\S1/;", r"\S#2;", r"\S1#;"] {
            let m = mtext(raw, 10.0, 0.0);
            let (_, out) = layout_of(&m, None);
            assert_eq!(out.runs.len(), 1, "{raw}");
            assert_eq!(out.bars.len(), 1, "{raw}");
            let bar = &out.bars[0];
            let ext = out.extent.expect("extent");
            assert!(bar.start[0] >= ext[0] - 1e-9 && bar.end[0] <= ext[2] + 1e-9, "{raw}: {bar:?} vs {ext:?}");
            assert!(bar.start[1] >= ext[1] - 1e-9 && bar.end[1] <= ext[3] + 1e-9, "{raw}: {bar:?} vs {ext:?}");
        }
        // Empty on both sides emits nothing.
        for raw in [r"\S/;", r"\S#;", r"\S / ;"] {
            let m = mtext(raw, 10.0, 0.0);
            let (_, out) = layout_of(&m, None);
            assert!(out.runs.is_empty() && out.bars.is_empty(), "{raw}");
            assert_eq!(out.extent, None, "{raw}");
        }
        // Spaces inside numerator/denominator keep valid bar.
        let (_, spaced) = layout_of(&mtext(r"\S 1 / 2 ;", 10.0, 0.0), None);
        assert_eq!(spaced.runs.len(), 2);
        assert_eq!(spaced.bars.len(), 1);
        assert!(spaced.bars[0].end[0] > spaced.bars[0].start[0]);

        // Inline color and height scaling propagate to the bar.
        let (_, styled) = layout_of(&mtext(r"{\C1;\H0.5x;\S1/2;}", 10.0, 0.0), None);
        assert_eq!(styled.bars.len(), 1);
        assert_eq!(styled.bars[0].color(), Some(Color::from_index(1)));
        assert!((styled.bars[0].thickness - 0.3).abs() < 1e-9);

        // Line alignment (\A0, \A1, \A2) on a mixed-height line keeps bar centered between halves.
        for code in [r"\A0;", r"\A1;", r"\A2;"] {
            let raw = format!(r"{{\H20;BIG}}{code}12\S1/2;");
            let (_, out) = layout_of(&mtext(&raw, 10.0, 0.0), None);
            let num = out.runs.iter().find(|r| r.text == "1").unwrap();
            let den = out.runs.iter().find(|r| r.text == "2").unwrap();
            let bar = &out.bars[0];
            let gap_top = num.y - bar.start[1];
            let gap_bot = bar.start[1] - (den.y + den.height);
            assert!((gap_top - gap_bot).abs() < 1e-9, "{code}: {gap_top} vs {gap_bot}");
        }

        // Attachment points and paragraph alignments shift runs and bars identically.
        for att in [AttachmentPoint::TopLeft, AttachmentPoint::MiddleCenter, AttachmentPoint::BottomRight] {
            for align in ["", r"\pqc;", r"\pqr;"] {
                let mut m = mtext(&format!(r"{align}8'-6 \S1/2;"), 10.0, 120.0);
                m.attachment_point = att;
                let (_, out) = layout_of(&m, None);
                let num = out.runs.iter().find(|r| r.text == "1").unwrap();
                let den = out.runs.iter().find(|r| r.text == "2").unwrap();
                let bar = &out.bars[0];
                assert!(den.y + den.height < bar.start[1] && bar.start[1] < num.y);
                assert!((bar.start[0] - num.x.min(den.x)).abs() < 1e-9);
                assert!(bar.start[0] <= num.x && num.x < bar.end[0]);
            }
        }

        // Vertical drawing direction keeps bar aligned with numerator and denominator.
        let mut mv = mtext(r"A\S1/2;", 10.0, 0.0);
        mv.drawing_direction = DrawingDirection::TopToBottom;
        mv.attachment_point = AttachmentPoint::TopRight;
        let (_, vout) = layout_of(&mv, Some(0.6));
        let vnum = vout.runs.iter().find(|r| r.text == "1").unwrap();
        let vden = vout.runs.iter().find(|r| r.text == "2").unwrap();
        let vbar = &vout.bars[0];
        assert!(vden.y + vden.height < vbar.start[1] && vbar.start[1] < vnum.y);
        assert!((vbar.start[0] - vnum.x.min(vden.x)).abs() < 1e-9);

        // Multi-line wrapped MTEXT places bars on their respective lines.
        let (_, wrapped) = layout_of(&mtext(r"first \S1/2; second \S3#4;", 10.0, 60.0), None);
        assert_eq!(wrapped.bars.len(), 2);
        assert!(wrapped.bars[0].start[1] > wrapped.bars[1].start[1]);
    }
}
