//! Interior notes remain available as labels even when they cannot name a room.

/// Match a complete value, so a level code followed by a room identifier stays eligible.
fn is_length(value: &str) -> bool {
    let value = value.trim();
    let number = ["MM", "CM", "M", "毫米", "厘米", "公分", "米"]
        .iter()
        .find_map(|unit| value.strip_suffix(unit))
        .unwrap_or(value)
        .trim_end();
    number
        .strip_prefix('±')
        .unwrap_or(number)
        .trim_start()
        .parse::<f64>()
        .is_ok_and(f64::is_finite)
}

/// The caller has already trimmed the label and uppercased ASCII under the AEC lexicon switch.
pub(super) fn is_interior_note(text: &str) -> bool {
    if let Some((code, value)) = text.split_once([':', '：']) {
        if matches!(code.trim_end(), "LDH" | "MH" | "CH" | "H1" | "H2" | "FL") && is_length(value) {
            return true;
        }
    }
    // A finish can be qualified by a room name (客厅地砖铺贴). An appliance can
    // itself qualify a genuine room name (洗衣机房), so require a whole label there.
    matches!(text, "蒸烤箱" | "冰箱" | "洗衣机" | "下沉")
        || text.strip_prefix("下沉").is_some_and(is_length)
        || ["地砖", "铺贴", "背景墙"]
            .iter()
            .any(|suffix| text.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::super::is_room_name_candidate;

    #[test]
    fn room_name_distinguishes_annotations_from_similar_names() {
        for note in [
            "LDH:2.450",
            "mh： 2.440",
            "CH:2700",
            "H1: +2.45 m",
            "H2:-0.03",
            "FL:±0.000",
            "下沉3公分",
            "下沉 30 毫米",
            "下沉",
            "厨房地砖",
            "地砖",
            "铺贴",
            "客厅地砖铺贴",
            "蒸烤箱",
            "冰箱",
            "洗衣机",
            "背景墙",
        ] {
            assert!(
                super::is_interior_note(&note.to_ascii_uppercase()),
                "{note}"
            );
            if !crate::domain_lexicons_disabled() {
                assert!(is_room_name_candidate(note) <= 0, "{note}");
            }
        }
        for name in [
            "下沉庭院",
            "洗衣机房",
            "地砖展厅",
            "冰箱展示区",
            "Laundry Room",
            "LDH:Studio",
            "H1: Office",
            "FL:2 West",
            "HALL:2",
            "厨房",
            "LDH:NaN",
            "下沉式客厅",
            "家政服务中心",
            "洗衣机间",
            "蒸烤箱展示厅",
            "地砖库",
        ] {
            assert!(is_room_name_candidate(name) > 0, "{name}");
        }
        for name in ["露台", "家政", "庭院"] {
            assert_eq!(
                is_room_name_candidate(name),
                is_room_name_candidate("客厅"),
                "{name}"
            );
        }
    }
}
