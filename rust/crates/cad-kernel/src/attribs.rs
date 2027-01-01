//! The one rule every read surface uses to fold an INSERT's ATTRIB list into `tag -> value`.
//!
//! AutoCAD accepts several ATTRIBs with the same tag in one INSERT (ATTDEF only warns), so a
//! tag map cannot hold every value. Each surface folds with the same rule (the first ATTRIB in
//! the INSERT's own order wins, matching the title-block reader and the properties panel) and
//! keeps the complete ordered list with handles whenever a tag repeats, so no value is lost
//! silently and callers can mark the result degraded.

use serde::Serialize;
use std::collections::btree_map::Entry;
use std::collections::BTreeMap;

/// Degraded-reason prefix for instance lists that hold INSERTs with repeated ATTRIB tags.
pub const DUPLICATE_ATTRIB_TAGS_REASON: &str = "duplicate_attrib_tags";

/// One ATTRIB of an INSERT, in the INSERT's own attribute order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttribEntry {
    pub tag: String,
    pub value: String,
    pub handle_hex: String,
}

impl AttribEntry {
    pub fn new(tag: impl Into<String>, value: impl Into<String>, handle: u64) -> Self {
        Self { tag: tag.into(), value: value.into(), handle_hex: format!("{handle:X}") }
    }
}

/// An INSERT's ATTRIBs folded by [`fold_insert_attribs`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoldedAttribs {
    /// Trimmed tag to the value of the first ATTRIB carrying it.
    pub map: BTreeMap<String, String>,
    /// Every ATTRIB with a tag, in order; filled only when a tag repeats, empty otherwise.
    pub entries: Vec<AttribEntry>,
    /// Each repeated tag once, in first-seen order.
    pub duplicate_tags: Vec<String>,
}

/// Fold ATTRIBs in the INSERT's order. Tags are trimmed and empty tags skipped.
pub fn fold_insert_attribs(items: impl IntoIterator<Item = AttribEntry>) -> FoldedAttribs {
    let mut out = FoldedAttribs::default();
    let mut all = Vec::new();
    for mut item in items {
        let trimmed = item.tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() != item.tag.len() {
            item.tag = trimmed.to_string();
        }
        match out.map.entry(item.tag.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(item.value.clone());
            }
            Entry::Occupied(_) => {
                if !out.duplicate_tags.contains(&item.tag) {
                    out.duplicate_tags.push(item.tag.clone());
                }
            }
        }
        all.push(item);
    }
    if !out.duplicate_tags.is_empty() {
        out.entries = all;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(items: &[(&str, &str, u64)]) -> FoldedAttribs {
        fold_insert_attribs(items.iter().map(|&(t, v, h)| AttribEntry::new(t, v, h)))
    }

    #[test]
    fn repeated_tags_keep_first_value_and_every_entry_in_order() {
        let f = fold(&[
            ("NAME", "ALICE", 0x10),
            ("REV", "A", 0x11),
            (" NAME ", "BOB", 0x12),
            ("REV", "B", 0x13),
            ("REV", "C", 0x14),
        ]);
        assert_eq!(f.map.get("NAME").map(String::as_str), Some("ALICE"));
        assert_eq!(f.map.get("REV").map(String::as_str), Some("A"));
        assert_eq!(f.map.len(), 2);
        assert_eq!(f.duplicate_tags, ["NAME", "REV"]);
        let got: Vec<_> =
            f.entries.iter().map(|e| (e.tag.as_str(), e.value.as_str(), e.handle_hex.as_str())).collect();
        assert_eq!(
            got,
            [("NAME", "ALICE", "10"), ("REV", "A", "11"), ("NAME", "BOB", "12"), ("REV", "B", "13"), ("REV", "C", "14")]
        );
    }

    #[test]
    fn distinct_tags_keep_no_entry_list_and_skip_blank_tags() {
        let f = fold(&[("NAME", "ALICE", 1), ("  ", "LOST", 2), ("name", "lower", 3), ("DATE", "", 4)]);
        assert!(f.duplicate_tags.is_empty());
        assert!(f.entries.is_empty());
        assert_eq!(f.map.len(), 3);
        assert_eq!(f.map.get("name").map(String::as_str), Some("lower"));
        assert_eq!(f.map.get("DATE").map(String::as_str), Some(""));
        assert!(fold(&[]).map.is_empty());
    }

    #[test]
    fn an_empty_first_value_still_wins_over_a_later_one() {
        let f = fold(&[("NAME", "", 1), ("NAME", "BOB", 2)]);
        assert_eq!(f.map.get("NAME").map(String::as_str), Some(""));
        assert_eq!(f.entries.len(), 2);
        assert_eq!(f.entries[1].value, "BOB");
    }
}
