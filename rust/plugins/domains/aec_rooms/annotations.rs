//! Room label RulePack regressions. No project terms are embedded in production code.
#[cfg(test)]
mod tests {
    use super::super::{room_label_score, LabelUse};
    use cad_plugin_api::RulePack;

    #[test]
    fn room_label_lines_use_strong_matches_without_promoting_notes() -> Result<(), String> {
        use super::super::room_label_candidate;
        for label in ["CLOSET\nHRWD FLOOR", "CLOSET\n10.0 m²", "CLOSET\nOFFICE"] {
            for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
                assert_eq!(room_label_candidate(label, usage), ("CLOSET", 100));
            }
        }
        assert_eq!(room_label_candidate("MECHANICAL EQUIPMENT ROOM", LabelUse::Name(None)).1, 100);
        for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
            for label in ["厨房\n12.5 m²", "厨房\n水泥地面做法"] {
                assert_eq!(room_label_candidate(label, usage), ("厨房", 100));
            }
            for note in [
                "MUSHROOM\nSPECIFICATION CODE 1234", "MUSHROOM（白）\nSPECIFICATION CODE 1234",
                "房间\n面积", "卫生间\n做法", "SURFACE FINISH MATCHES MUSHROOM",
                "REFER TO ROOM FINISH SCHEDULE", "UNRELATED SPECIFICATION\nHRWD FLOOR",
            ] {
                assert!(room_label_candidate(note, usage).1 < 0);
            }
        }
        let pack = RulePack::from_toml_str(
            "[takeoff.room_labels]\nexclude_regex = '^CLOSET$'\nprefer_regex = '^101$'",
        )?;
        let name = LabelUse::Name(pack.takeoff.room_labels.as_ref());
        assert_eq!(room_label_candidate("OFFICE\n101", name), ("101", 100));
        assert_eq!(room_label_candidate("101\n面积", name), ("101", 100));
        assert!(room_label_candidate("CLOSET\nHRWD FLOOR", name).1 < 0);
        assert_eq!(room_label_candidate("CLOSET\nOFFICE", name), ("OFFICE", 100));
        assert_eq!(room_label_candidate("CLOSET\n101", LabelUse::PlanEvidence), ("CLOSET", 100));
        Ok(())
    }

    #[test]
    fn wrapped_drawing_references_are_not_room_names_or_wall_evidence() -> Result<(), String> {
        use super::super::room_label_candidate;
        for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
            for note in [
                "REFER TO ROOM\nFINISH SCHEDULE",
                "Refer to\nRoom Finish Schedule",
                "SEE OFFICE\nFLOOR FINISH SPECIFICATION",
                "ROOM FINISH SCHEDULE\nROOM NUMBER",
                "ROOM FINISH\nSCHEDULE\nROOM NUMBER",
                "Room\nFinish Schedule\nRoom Number",
                "FINISHES\nSee: OFFICE",
            ] {
                assert!(room_label_candidate(note, usage).1 < 0, "{note}");
            }
            for tag in ["OFFICE\nREFER TO FINISH SCHEDULE", "OFFICE\nSee room schedule"] {
                assert_eq!(room_label_candidate(tag, usage), ("OFFICE", 100));
            }
            assert_eq!(room_label_candidate("SEELEY ROOM\nFLOOR FINISH", usage), ("SEELEY ROOM", 100));
        }
        let pack = RulePack::from_toml_str("[takeoff.room_labels]\nprefer_regex = '^101$'")?;
        let name = LabelUse::Name(pack.takeoff.room_labels.as_ref());
        assert_eq!(room_label_candidate("SEE OFFICE\n101", name), ("101", 100));
        Ok(())
    }

    #[test]
    fn room_label_lines_keep_abbreviated_and_wrapped_names() {
        use super::super::room_label_candidate;
        for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
            for (label, name) in [
                ("CONFERENCE\nROOM", "CONFERENCE\nROOM"),
                ("MECHANICAL\nROOM\nHRWD FLOOR", "MECHANICAL\nROOM"),
                ("UTILITY\nROOM\nVCT FLOOR", "UTILITY\nROOM"),
                ("BATH\nROOMS", "BATH\nROOMS"),
                ("ELEVATOR\nHRWD FLOOR", "ELEVATOR"),
                ("CONF.\nHRWD FLOOR", "CONF."),
                ("STAIRS\nHRWD FLOOR", "STAIRS"),
                ("ROOM\n101", "ROOM"),
            ] {
                assert_eq!(room_label_candidate(label, usage), (name, 100), "{label}");
            }
            for note in [
                "NORTH ELEVATION\nSCALE 1:100",
                "CONFIDENTIAL\nSPECIFICATION CODE 1234",
                "MECHANISM\nSPECIFICATION CODE 1234",
                "SEE A-501\nROOM",
            ] {
                assert!(room_label_candidate(note, usage).1 < 0, "{note}");
            }
        }
    }

    #[test]
    fn long_single_line_references_are_not_room_names_or_wall_evidence() {
        use super::super::room_label_candidate;
        for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
            for note in [
                "SEE ENLARGED PLAN FOR TOILET",
                "Refer to enlarged plan for toilet",
                "FOR FINISHES, SEE TYP. TOILET",
                "REFER ENLARGED PLANS FOR STAIRS",
            ] {
                assert!(note.chars().count() > 24, "{note}");
                assert!(room_label_candidate(note, usage).1 < 0, "{note}");
            }
        }
        // A long noun phrase can name a room, but never counts as wall evidence.
        for label in [
            "MECHANICAL EQUIPMENT ROOM",
            "MECHANICAL EQUIPMENT ROOMS",
            "MECHANICAL EQUIPMENT ROOM.",
            "MEN'S AND WOMEN'S TOILETS",
        ] {
            assert!(label.chars().count() > 24, "{label}");
            assert_eq!(room_label_candidate(label, LabelUse::Name(None)), (label, 100));
            assert!(room_label_candidate(label, LabelUse::PlanEvidence).1 < 0, "{label}");
            assert!(room_label_score(label, LabelUse::PlanEvidence) < 0, "{label}");
        }
    }

    #[test]
    fn long_instructions_ending_in_room_words_are_not_room_names_or_wall_evidence() {
        use super::super::room_label_candidate;
        for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
            for note in [
                "PROVIDE GRAB BARS AT EVERY TOILET",
                "WATERPROOFING REQUIRED AT ALL TOILETS",
                "Install exhaust fan in each bathroom",
                "MECHANICAL EQUIPMENT ROOM (TYP.)",
                "ACOUSTIC CEILING PANELS THROUGHOUT THE OFFICE",
                "NOTE:\nPROVIDE GRAB BARS AT EVERY TOILET",
                "GRAB BARS AT\nEVERY TOILET",
            ] {
                assert!(room_label_candidate(note, usage).1 < 0, "{note}");
            }
            // A note on its own line neither names the room nor joins its name.
            for (label, name) in [
                ("OFFICE\nPROVIDE GRAB BARS AT EVERY TOILET", "OFFICE"),
                ("TYP.\nTOILET", "TOILET"),
                ("NOTE\nTOILET", "TOILET"),
            ] {
                assert_eq!(room_label_candidate(label, usage), (name, 100), "{label}");
            }
        }
    }

    #[test]
    fn wrapped_qualifiers_stay_in_the_room_name() {
        use super::super::room_label_candidate;
        for usage in [LabelUse::Name(None), LabelUse::PlanEvidence] {
            for (label, name) in [
                ("MASTER\nBEDROOM", "MASTER\nBEDROOM"),
                ("GUEST\nBEDROOM", "GUEST\nBEDROOM"),
                ("MASTER\nBEDROOM\nHRWD FLOOR", "MASTER\nBEDROOM"),
                ("WALK-IN\nCLOSET\nHRWD FLOOR", "WALK-IN\nCLOSET"),
                ("MASTER\nBATH\nROOM", "MASTER\nBATH\nROOM"),
                ("101\nMASTER\nBEDROOM", "MASTER\nBEDROOM"),
                // Numbers, areas and attributes are not qualifiers.
                ("101\nBEDROOM", "BEDROOM"),
                ("12.5 m²\nBEDROOM", "BEDROOM"),
                ("面积\n卧室", "卧室"),
                // The joined name keeps the 24-character limit of a label.
                ("EXECUTIVE LEADERSHIP\nOFFICE", "OFFICE"),
                // A bare ROOM takes only the same qualifiers as any room word.
                ("STAFF\nROOM", "STAFF\nROOM"),
                ("WALK-IN\nROOM", "WALK-IN\nROOM"),
                ("TYP.\nROOM", "ROOM"),
                ("NOTE\nROOM", "ROOM"),
                ("PROVIDE GRAB BARS AT\nROOM", "ROOM"),
                ("12.5M2\nROOM", "ROOM"),
                ("A-501\nROOM", "ROOM"),
                ("面积\nROOM", "ROOM"),
                ("EXECUTIVE LEADERSHIP\nROOM", "ROOM"),
            ] {
                assert_eq!(room_label_candidate(label, usage), (name, 100), "{label}");
            }
        }
        let pack = RulePack::from_toml_str("[takeoff.room_labels]\nexclude_regex = '^MASTER$'")
            .expect("room label rules");
        let name = LabelUse::Name(pack.takeoff.room_labels.as_ref());
        assert_eq!(room_label_candidate("MASTER\nBEDROOM", name), ("BEDROOM", 100));
    }

    #[test]
    fn single_line_english_matching_uses_word_boundaries_and_project_rules_win() -> Result<(), String> {
        for word in ["SHALLOW", "BROOM", "MUSHROOM", "SHOPPING", "CONFIDENTIAL", "ELEVATION"] {
            assert!(
                room_label_score(word, LabelUse::Name(None)) < 100,
                "{word} must not match room keyword"
            );
            assert!(
                room_label_score(word, LabelUse::PlanEvidence) < 100,
                "{word} must not match room keyword as evidence"
            );
        }
        assert_eq!(room_label_score("ROOM 101", LabelUse::Name(None)), 100);
        assert_eq!(room_label_score("OFFICE", LabelUse::Name(None)), 100);
        // Explicit project rules override built-in shape heuristics for <=24-char labels.
        let pack = RulePack::from_toml_str("[takeoff.room_labels]\nprefer_regex = '^SHALLOW$'")?;
        let name = LabelUse::Name(pack.takeoff.room_labels.as_ref());
        assert_eq!(room_label_score("SHALLOW", name), 100);
        Ok(())
    }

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
        let empty = RulePack::from_toml_str("[takeoff.room_labels]\nexclude_regex = ''")?;
        let empty = empty.takeoff.room_labels.as_ref().ok_or("missing room label rules")?;
        assert_eq!(empty.name_preference("Vent"), None);
        assert!(RulePack::default().takeoff.is_empty());
        for pattern in ["[".to_string(), "x".repeat(2049)] {
            let raw = format!("[takeoff.room_labels]\nexclude_regex = '{pattern}'");
            let err = RulePack::from_toml_str(&raw).unwrap_err();
            assert!(err.contains("takeoff.room_labels.exclude_regex"), "{err}");
        }
        Ok(())
    }

    #[test]
    fn explicit_room_label_rules_precede_builtin_shape_heuristics() -> Result<(), String> {
        let pack = RulePack::from_toml_str(
            "[takeoff.room_labels]\nexclude_regex = '^(B2|12\\.5m2)$'\nprefer_regex = '^(WC|B1|B2|101|2F)$'",
        )?;
        let rules = pack.takeoff.room_labels.as_ref().ok_or("missing room label rules")?;
        let named = |text: &str| room_label_score(text, LabelUse::Name(Some(rules)));
        let builtin = |text: &str| room_label_score(text, LabelUse::Name(None));
        // Declared short codes and room numbers are valid names for this project.
        for name in ["WC", "B1", "101", " 2F "] {
            assert!(builtin(name) <= 0, "{name}");
            assert!(named(name) > 0, "{name}");
        }
        // Exclusions still win, and the evidence score never reads project rules.
        assert!(named("B2") <= 0);
        assert!(named("12.5m2") <= 0);
        assert_eq!(
            room_label_score("WC", LabelUse::PlanEvidence),
            builtin("WC"),
        );
        // Unmatched labels keep the built-in result; blank and overlong text stay rejected.
        for text in ["A", "12.5", "3000x2400", "厨房", "Office", "   "] {
            assert_eq!(named(text), builtin(text), "{text}");
        }
        let long = "WC".repeat(13);
        let pack = RulePack::from_toml_str("[takeoff.room_labels]\nprefer_regex = '^(WC)+$'")?;
        let rules = pack.takeoff.room_labels.as_ref().ok_or("missing room label rules")?;
        assert!(room_label_score(&long, LabelUse::Name(Some(rules))) < 0);
        Ok(())
    }
}
