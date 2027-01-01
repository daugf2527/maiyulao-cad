//! Keep the decoded label as evidence. Only a structured MTEXT measurement
//! suffix can be removed from a name, never from plan detection.
use super::{room_label_candidate, room_label_score, LabelUse, RoomText, EXPLICIT_NAME_SCORE};
use cad_kernel::format_units::{parse_exact_claimed_area_m2, parse_grouped_decimal};
use cad_plugin_api::RoomLabelRules;

impl RoomText {
    /// The name of a multi-line label comes from one of two grammars:
    /// - a block with any quantity row belongs to the measurement grammar: an MTEXT
    ///   title over well-formed measurement rows is split, anything else (a malformed
    ///   or untagged quantity, a second title, a non-MTEXT entity) stays whole;
    /// - a block without quantities takes its name by line selection, which keeps
    ///   wrapped names (MASTER / BEDROOM, CONFERENCE / ROOM) and skips finishes,
    ///   references and notes.
    pub(super) fn from_label(
        text: &str,
        is_mtext: bool,
        rules: Option<&RoomLabelRules>,
        xy: [f64; 2],
    ) -> Self {
        let text = text.trim();
        let usage = LabelUse::Name(rules);
        let (name, name_score) = match is_mtext.then(|| measured_title(text, rules)).flatten() {
            Some((end, score)) => (&text[..end], score),
            None if has_quantity_row(text) => (text, room_label_score(text, usage)),
            None => room_label_candidate(text, usage),
        };
        // A name spanning lines of a CRLF source keeps plain line feeds, like MTEXT.
        let name = name.replace("\r\n", "\n");
        let name_line = (name != text).then(|| name.into_boxed_str());
        Self { text: text.to_owned(), name_line, name_score, xy }
    }

    pub(super) fn name(&self) -> &str {
        self.name_line.as_deref().unwrap_or(&self.text)
    }
}

/// Whether a multi-line label has a row stating a quantity, well formed or not.
fn has_quantity_row(text: &str) -> bool {
    text.contains(['\n', '\r']) && text.split(['\n', '\r']).any(claims_quantity)
}

/// Area and height tags or units in any spelling the measurement grammar might meet.
const QUANTITY_MARKS: [&str; 7] = ["㎡", "²", "平方米", "平米", "面积", "层高", "净高"];

/// A row claims a quantity when it is a measurement, carries an area or height tag or
/// unit, or glues `m`, `mm` or `m2` to a number (`3m`, `1e3mm`, `1.2.3m2`, `12 m2/h`).
/// Such a row that the measurement grammar rejects must not be dropped as a finish line.
fn claims_quantity(row: &str) -> bool {
    let row = row.trim();
    if row.is_empty() {
        return false;
    }
    if is_measurement(row) || QUANTITY_MARKS.iter().any(|mark| row.contains(mark)) {
        return true;
    }
    let upper = row.to_ascii_uppercase();
    let mut after_number = false;
    for token in upper.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()) {
        let stem = ["M2", "MM", "M"].iter().find_map(|unit| token.strip_suffix(*unit));
        let numeric = |s: &str| s.starts_with(|c: char| c.is_ascii_digit());
        match stem {
            Some("") if after_number => return true,
            Some(value) if numeric(value) => return true,
            _ => {}
        }
        after_number = numeric(token);
    }
    false
}

fn measured_title(text: &str, rules: Option<&RoomLabelRules>) -> Option<(usize, i32)> {
    let (first, rest) = text.split_once(['\n', '\r'])?;
    let title = first.trim_end();
    let mut rows = rest.split(['\n', '\r']).map(str::trim).filter(|s| !s.is_empty());
    if !is_measurement(rows.next()?) || !rows.all(is_measurement) {
        return None;
    }
    // An explicit decision on the original block must survive line extraction.
    if rules.and_then(|r| r.name_preference(text)).is_some() {
        return None;
    }
    let score = room_label_score(title, LabelUse::Name(rules));
    // Do not turn the weak generic text fallback into a name for a list of notes.
    (score == EXPLICIT_NAME_SCORE).then_some((title.len(), score))
}

/// CJK spellings of square metres; the kernel's claimed-area grammar reads them as `㎡`.
const CJK_AREA_UNITS: [&str; 2] = ["平方米", "平米"];
const HEIGHT_TAGS: [&str; 3] = ["层高", "净高", "H"];

/// A measurement row is one whole quantity:
/// - an area claim exactly as `cad_kernel::format_units` reads it (optional `面积`/`S`/`A` tag,
///   optional `=`/`:`/`：`, one decimal, `㎡`/`m²`/`m2` or the CJK `平方米`/`平米`), or
/// - a height: an optional `层高`/`净高`/`H` tag and separator, one decimal and `mm`.
///   Metres count only after a height tag: a bare `3m` row is not stripped.
///
/// Numbers go through the kernel's grouped-decimal grammar, so a room label and an audit
/// claim never disagree on what `1,234.5` or `1.234,5` means.
fn is_measurement(row: &str) -> bool {
    let row = row.trim();
    let area = match CJK_AREA_UNITS.iter().find_map(|unit| row.strip_suffix(*unit)) {
        Some(value) => parse_exact_claimed_area_m2(&format!("{value}㎡")),
        None => parse_exact_claimed_area_m2(row),
    };
    if area.is_some() {
        return true;
    }
    let upper = row.to_ascii_uppercase();
    if let Some(value) = upper.strip_suffix("MM") {
        return is_height(value, false);
    }
    upper.strip_suffix('M').is_some_and(|value| is_height(value, true))
}

fn is_height(value: &str, tag_required: bool) -> bool {
    let value = value.trim();
    let tagged = HEIGHT_TAGS.iter().find_map(|tag| value.strip_prefix(*tag));
    if tag_required && tagged.is_none() {
        return false;
    }
    let n = tagged.unwrap_or(value).trim_start();
    parse_grouped_decimal(n.strip_prefix([':', '：', '=']).unwrap_or(n).trim()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_room_name_respects_label_rules_and_boundaries() {
        let rules = RoomLabelRules {
            exclude_regex: Some(r"^(厨房|OFFICE\n12㎡)$".into()),
            prefer_regex: Some(r"^(101|厨房)$".into()),
        };
        let label = |s| RoomText::from_label(s, true, Some(&rules), [0.; 2]);
        for (text, name) in [
            ("OFFICE 101\r\n18.5m2", "OFFICE 101"),
            ("主卧室\r面积 24 M²", "主卧室"),
            ("会议室\n层高3000mm", "会议室"),
            ("101\n12,5㎡\n净高 2700 MM", "101"),
            ("主卧室\n24㎡\n层高 3000mm\n净高 2900mm", "主卧室"),
            ("主卧室\n面积：24㎡", "主卧室"),
            ("主卧室\n24平米", "主卧室"),
            ("主卧室\n面积 24.5 平方米", "主卧室"),
            ("OFFICE 101\nS=18.5m2\nH=2700mm", "OFFICE 101"),
            ("会议室\n层高3.0m\n净高: 2.7 M", "会议室"),
            // Thousands grouping in either convention is still one quantity.
            ("OFFICE 101\n1,234.5㎡", "OFFICE 101"),
            ("主卧室\n面积 1.234,5 M²", "主卧室"),
            ("OFFICE 101\nS=12,345,678 m2\nH=3,000mm", "OFFICE 101"),
            ("会议室\n层高 1.200.000 MM", "会议室"),
            // The kernel's claimed-area labels, `A` included, mark an area row too.
            ("OFFICE 101\nA = 24 m²", "OFFICE 101"),
            ("主卧室\n面积：1,234.5平米", "主卧室"),
        ] {
            let rt = label(text);
            assert_eq!(rt.name(), name);
            assert!(rt.name_score > 0);
            assert_eq!(rt.text, text);
        }
        for text in [
            "厨房\n12㎡", "OFFICE\n12㎡", "面积\n18.5㎡", "蒸烤箱\n18.5㎡",
            "OFFICE\nKITCHEN\n12㎡", "OFFICE\nsheet 3mm", "OFFICE\n1.2.3m2",
        ] {
            assert!(label(text).name_score <= 0, "{text}");
        }
        let s = "OFFICE\n24㎡";
        assert!(RoomText::from_label(s, false, None, [0.; 2]).name_score <= 0);
        assert!(room_label_score(s, LabelUse::PlanEvidence) <= 0);
        assert_eq!(label("OFFICE 101").name(), "OFFICE 101");
        // Untagged metres, doubled separators, stray words and a tag on the wrong
        // quantity are not measurement rows, so the block is never split.
        for text in [
            "OFFICE\n3m", "OFFICE\n面积::24㎡", "OFFICE\n约24㎡", "OFFICE\n面积24m",
            "OFFICE\nH=24㎡", "OFFICE\nS=2700mm", "OFFICE\n层高=",
            // Malformed grouping: mixed or misplaced separators, short or long groups,
            // a zero-led group, a dangling mark.
            "OFFICE\n1,234,5㎡", "OFFICE\n1.234.5㎡", "OFFICE\n1,234.5.6㎡",
            "OFFICE\n1,23,456㎡", "OFFICE\n1,2345,678㎡", "OFFICE\n01,234.5㎡",
            "OFFICE\n1,234.㎡", "OFFICE\n,234㎡", "OFFICE\n1234,567.8㎡",
            // Kernel-strict tokens: no sign, exponent, glued rate or trailing note.
            "OFFICE\n+24㎡", "OFFICE\n1e3mm", "OFFICE\n12 m2/h", "OFFICE\n24㎡ 南向",
            "OFFICE\n平米", "OFFICE\nH=1,234,5mm",
        ] {
            assert_eq!(label(text).name(), text, "{text}");
        }
        let prefer_block = RoomLabelRules {
            exclude_regex: None,
            prefer_regex: Some(r"^OFFICE\n24㎡$".into()),
        };
        let whole = RoomText::from_label(s, true, Some(&prefer_block), [0.; 2]);
        assert_eq!(whole.name(), s);
        assert_eq!(whole.name_score, EXPLICIT_NAME_SCORE);
    }

    #[test]
    fn quantity_free_labels_take_their_name_by_line_selection() {
        for is_mtext in [true, false] {
            for (text, name) in [
                ("MASTER\nBEDROOM\nHRWD FLOOR", "MASTER\nBEDROOM"),
                ("GUEST\r\nBEDROOM", "GUEST\nBEDROOM"),
                ("CONFERENCE\nROOM\n101", "CONFERENCE\nROOM"),
                ("OFFICE\nSCALE 1:100", "OFFICE"),
                ("卧室\n木地板", "卧室"),
            ] {
                let rt = RoomText::from_label(text, is_mtext, None, [0.; 2]);
                assert_eq!((rt.name(), rt.name_score), (name, EXPLICIT_NAME_SCORE), "{text:?}");
                assert_eq!(rt.text, text);
            }
            // A quantity row the measurement grammar does not split keeps the block whole,
            // so neither a second title nor a malformed quantity is dropped from the name.
            for text in ["OFFICE\nKITCHEN\n12㎡", "OFFICE\nsheet 3mm", "OFFICE\n1.2.3m2"] {
                assert!(RoomText::from_label(text, is_mtext, None, [0.; 2]).name_score <= 0, "{text}");
            }
        }
    }

    #[test]
    fn quantity_rows_are_told_from_room_numbers_and_notes() {
        for row in [
            "24㎡", "面积::24㎡", "层高=", "平米", "3m", "2 M", "S=2700mm", "1e3mm",
            "1.2.3m2", "12 m2/h", "sheet 3mm", "10.0 m²", "H=1,234,5mm",
        ] {
            assert!(claims_quantity(row), "{row}");
        }
        for row in [
            "", "  ", "101", "HRWD FLOOR", "SCALE 1:100", "A-501", "ROOM", "MM", "M2 TYPE",
            "MASTER", "WALK-IN", "ROOM 2B", "木地板",
        ] {
            assert!(!claims_quantity(row), "{row}");
        }
        assert!(!has_quantity_row("OFFICE 3M"));
        assert!(has_quantity_row("OFFICE\r3M"));
    }
}
