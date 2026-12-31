//! Canonical entity type normalization and query type-filter matching.

use std::collections::HashSet;

#[inline]
pub fn canonical_entity_type(raw: &str) -> &str {
    match raw {
        "dim" => "dimension",
        "mleader" => "multileader",
        "native_table" => "acad_table",
        other => other,
    }
}

pub fn entity_matches_type_filter(actual_etype: &str, allowed_types: &HashSet<String>) -> bool {
    entity_matches_type_filter_with_text(actual_etype, Some("_"), allowed_types)
}

pub fn entity_matches_type_filter_with_text(
    actual_etype: &str,
    text: Option<&str>,
    allowed_types: &HashSet<String>,
) -> bool {
    if allowed_types.is_empty() {
        return true;
    }
    let actual = actual_etype.trim().to_ascii_lowercase();
    let canonical = canonical_entity_type(&actual);
    if allowed_types.contains("any_text")
        && matches!(
            canonical,
            "text"
                | "mtext"
                | "attrib"
                | "tolerance"
                | "multileader"
                | "acad_table_cell"
                | "acad_table_field"
                | "acad_proxy_text"
                | "vertical_label"
                | "callout_cluster"
                | "design_note"
        )
    {
        if matches!(canonical, "multileader" | "tolerance" | "acad_proxy_text")
            && !text.is_some_and(|s| !s.trim().is_empty())
        {
            return false;
        }
        return true;
    }
    allowed_types.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        let want = canonical_entity_type(&low);
        want == canonical || want == actual
    })
}
