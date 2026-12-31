//! Horizontal paragraph distances are measured from the current column, not the previous run.
use super::{Advance, LayoutParams, LineState, MTextParagraph, ParaUnit};
use acadrust::entities::mtext_format::TabStop;

#[derive(Default)]
pub(super) struct Paragraph {
    in_heights: bool,
    indent: f64,
    pub(super) left: f64,
    pub(super) right: f64,
    stops: Vec<(f64, TabStop)>,
}

impl Paragraph {
    // An omitted setting carries over across \P. Explicit zero clears it.
    // As in acadrust's formatted paragraph layout, x applies to subsequent
    // settings and does not rescale any distances already in drawing units.
    pub(super) fn update(&mut self, para: &MTextParagraph, base: f64) {
        let p = &para.properties;
        self.in_heights |= p.in_text_heights;
        let scale = if self.in_heights { base } else { 1.0 };
        let distance = |v: f64| (v * scale).is_finite().then_some(v * scale);
        self.indent = p.first_line_indent.and_then(distance).unwrap_or(self.indent);
        self.left = p.left_margin.and_then(distance).unwrap_or(self.left);
        self.right = p.right_margin.and_then(distance).unwrap_or(self.right);
        if !p.tab_stops.is_empty() {
            self.stops.clear();
            for &stop in &p.tab_stops {
                if let Some(x) = distance(stop.position()).filter(|x| *x > 0.0) {
                    self.stops.push((x, stop));
                }
            }
            self.stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
    }

    pub(super) fn first(&self) -> f64 {
        self.left + self.indent
    }

    pub(super) fn tab(
        &self,
        pos: Advance,
        following: &[ParaUnit<'_>],
        params: &LayoutParams<'_>,
    ) -> Advance {
        // Pick the same stop in both paths, even if the drawing font is substituted.
        let i = self.stops.partition_point(|(x, _)| *x <= pos.metric);
        if let Some(&(x, stop)) = self.stops.get(i) {
            let offset = field_offset(stop, following, params);
            return Advance {
                metric: (x - offset.metric).max(pos.metric),
                pen: (x - offset.pen).max(pos.pen),
            };
        }
        // A hanging label returns to its margin before using the four-height grid.
        let step = 4.0 * params.base;
        let x = if pos.metric < self.left {
            self.left
        } else if step.is_finite() && step > 0.0 {
            ((pos.metric / step).floor() + 1.0) * step
        } else {
            return pos;
        };
        Advance { metric: x, pen: x.max(pos.pen) }
    }
}

fn field_offset(stop: TabStop, following: &[ParaUnit<'_>], params: &LayoutParams<'_>) -> Advance {
    let decimal = match stop {
        TabStop::Left(_) => return Advance::default(),
        TabStop::Decimal(_) => Some('.'),
        TabStop::DecimalWithCharacter { character, .. } => Some(character),
        _ => None,
    };
    let mut size = Advance::default();
    for unit in following {
        match *unit {
            ParaUnit::Char { ch, .. } if ch == '\t' || decimal == Some(ch) => break,
            ParaUnit::Char { advance, .. } => size += advance,
            ParaUnit::Stack { .. } => {
                if let Some(stack) = LineState::measured_stack(params, unit) {
                    size += stack.geom.slot;
                }
            }
        }
    }
    if matches!(stop, TabStop::Center(_)) {
        size.metric *= 0.5;
        size.pen *= 0.5;
    }
    size
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn positions(raw: &str, width: f64) -> (Vec<(String, f64, f64)>, [f64; 4]) {
        let mut m = MText::with_value(raw.to_owned(), acadrust::Vector3::ZERO);
        m.attachment_point = acadrust::entities::mtext::AttachmentPoint::TopLeft;
        m.height = 2.5;
        m.rectangle_width = width;
        super::super::tests::positioned_runs(&m, None)
    }

    #[test]
    fn numbered_paragraphs_keep_the_tab_and_continuation_aligned() {
        let (runs, bounds) = positions(r"\pxi-3,l3,t3;1.\tAAAA BBBB CCCC DDDD EEEE FFFF\P2.\tGGGG", 40.);
        assert_eq!(runs[0].0, "1.");
        assert_eq!(runs[0].1, 0.);
        assert_eq!(runs[1].1, 7.5);
        assert_eq!(runs[1].2, runs[0].2);
        assert!(runs[2].2 < runs[1].2);
        assert_eq!(runs[2].1, 7.5);
        let end = runs.len();
        assert_eq!(runs[end - 2].0, "2.");
        assert_eq!(runs[end - 2].1, 0.);
        assert_eq!(runs[end - 1].1, 7.5);
        assert_eq!(bounds[0], 0.);
        assert!(bounds[2] <= 40.);
    }

    #[test]
    fn margins_reduce_wrapping_space_and_move_the_ink() {
        let (_, plain) = positions("AAAA BBBB", 0.);
        let (runs, bounds) = positions(r"\pi1,l3,r4;AAAA BBBB", plain[2] + 5.);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].1, 4.);
        assert_eq!(runs[1].1, 3.);
        assert_eq!(bounds[0], 3.);
        assert!(bounds[1] < plain[1]);
        let (_, right) = positions(r"\pqr,l3,r4;A", 40.);
        assert!((right[2] - 36.).abs() < 1e-9);
    }

    #[test]
    fn tabs_use_explicit_stops_then_the_height_grid_and_respect_reset() {
        let (runs, _) = positions(r"\pt16,8;A\tB\tC\tD\P\ptz;E\tF", 0.);
        assert_eq!(runs.iter().map(|r| r.1).collect::<Vec<_>>(), [0., 8., 16., 20., 0., 10.]);
        let (runs, _) = positions(r"\pxi-3,l3;1.\tA\P\pi0,l0;B", 0.);
        assert_eq!(runs[1].1, 7.5);
        assert_eq!(runs[2].1, 0.);
    }

    #[test]
    fn aligned_tabs_measure_only_the_following_field() {
        let (_, single) = positions("A", 0.);
        let (_, digits) = positions("12", 0.);
        let (runs, _) = positions(r"\ptc10,r20,D.30;\tAA\tA\t12.34", 0.);
        assert_eq!(runs.len(), 3);
        assert!((runs[0].1 + single[2] - 10.).abs() < 1e-9);
        assert!((runs[1].1 + single[2] - 20.).abs() < 1e-9);
        assert!((runs[2].1 + digits[2] - 30.).abs() < 1e-9);
    }

    #[test]
    fn aligned_lines_sit_between_the_indented_start_and_the_right_margin() {
        let (_, word) = positions("AAAA", 0.);
        let w = word[2];
        // The first line has 1.5 words of room, the continuation 1.5 words plus the indent.
        let width = 3. + 2. + 1.5 * w + 4.;
        let (runs, _) = positions(r"\pqc,i2,l3,r4;AAAA AAAA", width);
        assert_eq!(runs.len(), 2);
        assert!(runs[1].2 < runs[0].2);
        assert_eq!(runs[0].0, "AAAA");
        assert!((runs[0].1 + 0.5 * w - 0.5 * (3. + 2. + width - 4.)).abs() < 1e-9);
        assert!((runs[1].1 + 0.5 * w - 0.5 * (3. + width - 4.)).abs() < 1e-9);
        let (runs, _) = positions(r"\pqr,i2,l3,r4;AAAA AAAA", width);
        assert_eq!(runs.len(), 2);
        assert!(runs[1].2 < runs[0].2);
        for run in &runs {
            assert!((run.1 + w - (width - 4.)).abs() < 1e-9);
        }
    }

    #[test]
    fn omitted_stops_carry_over_and_a_trailing_tab_adds_no_ink() {
        let (runs, _) = positions(r"\pt16;A\tB\PC\tD", 0.);
        assert_eq!(runs.iter().map(|r| r.1).collect::<Vec<_>>(), [0., 16., 0., 16.]);
        let (_, single) = positions("A", 0.);
        // A tab as the last unit measures an empty field and draws nothing.
        for raw in [r"A\t", r"\ptr20;A\t", r"\ptc10,r20;A\t\t"] {
            let (runs, bounds) = positions(raw, 0.);
            assert_eq!(runs.len(), 1, "{raw}");
            assert_eq!(bounds[2], single[2], "{raw}");
        }
        let (runs, _) = positions(r"A\t\P\tB", 0.);
        assert_eq!(runs.iter().map(|r| r.1).collect::<Vec<_>>(), [0., 10.]);
    }
}
