//! Keep the decoded label as evidence. Only a structured MTEXT measurement
//! suffix can be removed from a name, never from plan detection.
use super::{room_label_score, LabelUse, RoomText, EXPLICIT_NAME_SCORE};
use cad_plugin_api::RoomLabelRules;

impl RoomText {
    pub(super) fn from_label(
        text: &str,
        is_mtext: bool,
        rules: Option<&RoomLabelRules>,
        xy: [f64; 2],
    ) -> Self {
        let text = text.trim();
        let (name_end, name_score) = if is_mtext {
            measured_title(text, rules)
        } else {
            None
        }
        .unwrap_or_else(|| (text.len(), room_label_score(text, LabelUse::Name(rules))));
        Self { text: text.to_owned(), name_end, name_score, xy }
    }

    pub(super) fn name(&self) -> &str {
        self.text.get(..self.name_end).unwrap_or(&self.text)
    }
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

const AREA_UNITS: [&str; 5] = ["㎡", "M²", "M2", "平方米", "平米"];
const AREA_TAGS: [&str; 2] = ["面积", "S"];
const HEIGHT_TAGS: [&str; 3] = ["层高", "净高", "H"];

/// A measurement row is an optional quantity tag (`面积`, `S`, `层高`, `净高`, `H`),
/// an optional `:` / `：` / `=` separator, one plain decimal and its unit.
/// Metres count only after a height tag: a bare `3m` row is not stripped.
fn is_measurement(row: &str) -> bool {
    let upper = row.trim().to_ascii_uppercase();
    if let Some(value) = AREA_UNITS.iter().find_map(|unit| upper.strip_suffix(*unit)) {
        return is_quantity(value, &AREA_TAGS, false);
    }
    if let Some(value) = upper.strip_suffix("MM") {
        return is_quantity(value, &HEIGHT_TAGS, false);
    }
    upper.strip_suffix('M').is_some_and(|value| is_quantity(value, &HEIGHT_TAGS, true))
}

fn is_quantity(value: &str, tags: &[&str], tag_required: bool) -> bool {
    let value = value.trim();
    let tagged = tags.iter().find_map(|tag| value.strip_prefix(*tag));
    if tag_required && tagged.is_none() {
        return false;
    }
    let n = tagged.unwrap_or(value).trim_start();
    is_plain_number(n.strip_prefix([':', '：', '=']).unwrap_or(n).trim())
}

/// A plain decimal (`24`, `18.5`, `12,5`) or a thousands-grouped value (`1,234.5`,
/// `1.234,5`, `12,345`). Groups of three follow a 1–3 digit lead without a leading
/// zero and share one separator; the decimal mark, if any, is the other one. This is
/// the grouping `cad_kernel::format_units::parse_claimed_area_m2` reads, held to whole
/// tokens so `1.2.3` or `1,234,5` never pass as a quantity.
fn is_plain_number(n: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match n.split_once(['.', ',']) {
        None => return digits(n),
        Some((a, b)) if digits(a) && digits(b) => return true,
        Some(_) => {}
    }
    [(',', '.'), ('.', ',')].into_iter().any(|(group, mark)| {
        let (int, frac) = n.split_once(mark).unwrap_or((n, "0"));
        let mut groups = int.split(group);
        let lead = groups.next().unwrap_or_default();
        int.contains(group)
            && (1..=3).contains(&lead.len())
            && digits(lead)
            && !lead.starts_with('0')
            && groups.all(|g| g.len() == 3 && digits(g))
            && digits(frac)
    })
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
}
