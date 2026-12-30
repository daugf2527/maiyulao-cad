//! Room label RulePack regressions. No project terms are embedded in production code.
#[cfg(test)]
mod tests {
    use super::super::{room_label_score, LabelUse};
    use cad_plugin_api::RulePack;

    #[test]
    fn room_name_distinguishes_annotations_from_similar_names() -> Result<(), String> {
        let pack = RulePack::from_toml_str(include_str!("../../../../examples/room-labels.toml"))?;
        let rules = pack
            .takeoff
            .room_labels
            .as_ref()
            .ok_or("missing room label rules")?;
        let score = |text: &str| room_label_score(text, LabelUse::Name(Some(rules)));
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
            assert_eq!(rules.name_preference(note), Some(false), "{note}");
            assert!(score(note) <= 0, "{note}");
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
            assert!(score(name) > 0, "{name}");
        }
        for name in ["露台", "家政", "庭院"] {
            assert_eq!(rules.name_preference(name), Some(true));
            assert!(score(name) > score("Studio"));
        }
        Ok(())
    }

    #[test]
    fn room_label_rules_are_explicit_validated_and_round_trip() -> Result<(), String> {
        let pack = RulePack::from_json_str(
            r#"{"takeoff":{"room_labels":{
            "exclude_regex":"^Vent$","prefer_regex":"^(Studio|Vent)$"
        }}}"#,
        )?;
        let rules = pack
            .takeoff
            .room_labels
            .as_ref()
            .ok_or("missing room label rules")?;
        assert_eq!(rules.name_preference("Vent"), Some(false));
        assert_eq!(rules.name_preference("Studio"), Some(true));
        assert_eq!(rules.name_preference("Vent Room"), None);
        assert_eq!(rules.name_preference("冰箱"), None);
        assert_eq!(RulePack::from_toml_str(&pack.to_toml_string()?)?, pack);
        assert!(RulePack::default().takeoff.is_empty());
        for pattern in ["[".to_string(), "x".repeat(2049)] {
            let raw = format!("[takeoff.room_labels]\nexclude_regex = '{pattern}'");
            let err = RulePack::from_toml_str(&raw).unwrap_err();
            assert!(err.contains("takeoff.room_labels.exclude_regex"), "{err}");
        }
        Ok(())
    }
}
