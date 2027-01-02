//! Drawn-font side of the MTEXT layout in `cad_scene_ir::mtext_layout`.
//! Every backend receives the same baseline positions and paragraph grouping.
use crate::lazy_font::LazyFont;
use acadrust::entities::mtext_format::MTextDocument;
use acadrust::entities::MText;
use cad_scene_ir::mtext_layout::{self, padded_space};
pub(crate) use cad_scene_ir::mtext_layout::StyleShx;
pub(crate) use cad_scene_ir::mtext_layout::{
    collect_linked_mtext_column_widths, horizontal_scale, mtext_rotation, Layout, EM_PER_HEIGHT,
    MTEXT_DEFAULT_WIDTH,
};

/// Text drawn as part of a complex linetype is dropped below this screen em height.
pub(crate) const LINETYPE_TEXT_MIN_PX_H: f64 = 1.5;
/// With subpixel / mega culling active, text is dropped below this screen em height.
pub(crate) const SUBPIXEL_TEXT_MIN_PX_H: f64 = 0.35;

/// Screen em height in pixels of a text run with cap height `height_world`.
#[inline]
pub(crate) fn screen_em_px(height_world: f64, px_per_unit: f64) -> f64 {
    height_world.abs() * px_per_unit * EM_PER_HEIGHT
}

/// The one size cull shared by the binary draw stream, the SVG text emitter and
/// the labels sidecar, so a run is never drawn while its label is dropped (#1366).
/// `cull_tiny` is the emitter's subpixel / mega-guard state.
#[inline]
pub(crate) fn text_run_culled(etype: &str, px_h: f64, cull_tiny: bool) -> bool {
    !(px_h.is_finite() && px_h > 0.0)
        || (etype == "LINETYPE" && px_h < LINETYPE_TEXT_MIN_PX_H)
        || (cull_tiny && px_h < SUBPIXEL_TEXT_MIN_PX_H)
}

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

fn advance_em(font: Option<&LazyFont>, ch: char) -> f64 {
    // Work in em units. Measuring at the drawing height would hit the
    // rasterizer's pixel-size clamp on very large or small CAD drawings.
    font.map(|f| f.advance_width(ch, 1.0) as f64)
        .unwrap_or(if ch.is_ascii() { 0.56 } else { 1.0 })
}

pub(crate) fn line_advance_em(font: Option<&LazyFont>, text: &str) -> f64 {
    mtext_layout::text_advance_em(text, |ch| advance_em(font, ch))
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

pub(crate) fn pixel_advance(chars: &[char], i: usize, advance: f32, height: u16, wf: f32) -> f32 {
    let advance = if padded_space(chars, i) {
        advance.max(f32::from(height) * 0.56)
    } else {
        advance
    };
    advance * wf
}

pub(crate) struct LayoutOpts<'a> {
    pub font: Option<&'a LazyFont>,
    pub linked_column_width: Option<f64>,
    /// The style's SHX fonts, from the registry the backends stroke text with.
    pub shx: Option<StyleShx<'a>>,
}

impl<'a> LayoutOpts<'a> {
    pub(crate) fn new(
        font: Option<&'a LazyFont>,
        linked_column_width: Option<f64>,
        shx: Option<StyleShx<'a>>,
    ) -> Self {
        Self { font, linked_column_width, shx }
    }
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
            shx: None,
        },
    )
}

pub(crate) fn layout_with_opts<'a>(
    m: &MText,
    doc: &'a MTextDocument,
    base: f64,
    base_width: f64,
    opts: LayoutOpts<'_>,
) -> Layout<'a> {
    let font_advance = |ch| advance_em(opts.font, ch);
    let opts = mtext_layout::LayoutOpts {
        font_advance: Some(&font_advance),
        linked_column_width: opts.linked_column_width,
        shx: opts.shx,
    };
    mtext_layout::layout_mtext(m, doc, base, base_width, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_ctx::DocDecodeCtx;
    use acadrust::entities::mtext::{AttachmentPoint, DrawingDirection};
    use acadrust::entities::EntityType;
    use acadrust::types::Handle;
    use acadrust::xdata::XDataValue;
    use acadrust::{CadDocument, Color};
    use cad_scene_ir::mtext_layout::{MAX_RUNS, RUN_CHARS};

    #[test]
    fn text_run_cull_keeps_small_text_unless_linetype_or_subpixel() {
        for px_h in [0.2, 0.35, 1.0, 1.49, 1.5, 1.92, 40.0] {
            assert!(!text_run_culled("TEXT", px_h, false), "TEXT {px_h}px");
            assert!(!text_run_culled("MTEXT", px_h, false), "MTEXT {px_h}px");
        }
        assert!(text_run_culled("LINETYPE", 1.49, false));
        assert!(!text_run_culled("LINETYPE", 1.5, false));
        assert!(text_run_culled("TEXT", 0.34, true));
        assert!(!text_run_culled("TEXT", 0.35, true));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(text_run_culled("TEXT", bad, false), "{bad}");
        }
        let px = screen_em_px(-2.5, 0.5);
        assert!((px - 2.5 * 0.5 * EM_PER_HEIGHT).abs() < 1e-12);
    }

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
        let doc = ctx.decode_mtext_spans(r"MMMM MMMM MMMM\NBB", "");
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

        let mut cont = MText::with_value("AAAAAAAAA ".repeat(4), acadrust::Vector3::ZERO);
        cont.rectangle_width = 320.0;
        let cont_h = cad.add_entity(EntityType::MText(Box::new(cont.clone()))).unwrap();

        let mut unrelated = MText::with_value("AAAAAAAAA ".repeat(4), acadrust::Vector3::ZERO);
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
        let parsed = ctx.decode_mtext_spans(&"AAAAAAAAA ".repeat(4), "");
        let cont_layout = layout_with_opts(
            &cont,
            &parsed,
            10.0,
            1.0,
            LayoutOpts {
                font: None,
                linked_column_width: map.get(&cont_h).copied(),
                shx: None,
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
