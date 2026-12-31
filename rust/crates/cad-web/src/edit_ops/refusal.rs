//! Edit refusal translation (`REASONS`) and blamed-handle extraction
//! (`web/server/editing/refusal.ts`).

use crate::backend::WebError;
use std::collections::HashSet;

const REASONS: &[(&str, fn(&str) -> bool)] = &[
    ("EDIT_XREF", |m| m.contains("external references are unsupported")),
    ("EDIT_NEEDS_ERASE", matches_draw_order_ref),
    ("EDIT_LINKED", |m| {
        m.contains("protected reactor")
            || m.contains("associative HATCH")
            || m.contains("associative hatch")
    }),
    ("EDIT_LOCKED", |m| {
        m.contains("locked layer") || m.contains("locked or missing layer")
    }),
    ("EDIT_PROTECTED", |m| {
        m.contains("protected extension dictionary")
            || m.contains("expected a static XY INSERT")
            || m.contains("source XDATA")
            || m.contains("vertex identifiers or variable widths")
    }),
    ("EDIT_SAME", |m| m.contains("set requires a change")),
    ("EDIT_BLOCK_TEXT", |m| {
        m.contains("single-line attributes")
            || m.contains("constant attribute")
            || m.contains("attribute tag")
            || m.contains("attribute dictionary")
            || m.contains("attribute reactor")
    }),
    ("EDIT_OLD", |m| {
        m.ends_with("value requires TEXT") || m.contains("expected 1..255 printable")
    }),
    ("EDIT_KIND", |m| {
        m.contains("unsupported XY entity")
            || m.contains("value requires TEXT")
            || m.contains("dimension set accepts")
            || m.contains("placement requires LINE")
            || m.contains("expected XY LINE")
            || m.contains("expected LINE")
            || m.contains("degenerate curve segment")
    }),
    ("EDIT_NO_CUT", |m| {
        m.contains("trim needs an interior cut")
            || m.contains("misses target")
            || m.contains("AMBIGUOUS_SNAP")
    }),
    ("EDIT_NO_EDGE", |m| {
        m.contains("extension needs one reachable end") || m.contains("no extendable end")
    }),
    ("EDIT_BREAK", |m| m.contains("break requires distinct interior")),
    ("EDIT_JOIN", |m| {
        m.contains("join requires")
            || m.contains("join needs")
            || m.contains("join exceeds")
            || m.contains("unsupported join")
            || m.contains("degenerate join")
    }),
    ("EDIT_OFFSET", |m| {
        m.contains("offset collapsed")
            || m.contains("offset changed closure")
            || m.contains("offset below")
            || m.contains("invalid radius")
    }),
    ("EDIT_LAYERS", |m| m.contains("lines on the same layer")),
    ("EDIT_NO_CORNER", |m| {
        m.contains("unique corner")
            || m.contains("corner pick")
            || m.contains("AMBIGUOUS_CORNER")
            || m.contains("invalid corner angle")
    }),
    ("EDIT_CORNER_BIG", |m| m.contains("corner exceeds available line")),
    ("EDIT_TOO_FINE", |m| {
        m.contains("coordinate precision")
            || m.contains("safe bounds")
            || m.contains("invalid derived")
            || m.contains("invalid generated")
    }),
    ("EDIT_TOO_MANY", |m| {
        m.contains("generated Model entities")
            || m.contains("geometry budget")
            || m.contains("array requires")
    }),
];

/// Map a CLI/backend refusal error into a UI-friendly `EDIT_*` code when recognized.
pub fn explain(error: WebError) -> WebError {
    if let Some((code, _)) = REASONS.iter().find(|(_, pred)| pred(&error.message)) {
        return WebError::unprocessable(*code, error.message);
    }
    if error.code == "LOSSY_WRITE_REFUSED" {
        return WebError::unprocessable("EDIT_FILE", error.message);
    }
    error
}

/// Extract the handles from `handles` that the CLI/backend message blamed.
/// Returns an empty set when the refusal applies to the whole file rather than specific handles.
pub fn blamed(message: &str, handles: &[String]) -> HashSet<String> {
    if let Some(idx) = extract_operation_index(message) {
        return handles.get(idx).into_iter().cloned().collect();
    }
    let mut known: HashSet<String> = HashSet::new();
    collect_draw_order_targets(message, &mut known);
    collect_associative_hatches(message, &mut known);
    if let Some(h) = extract_single_entity_first(message) {
        known.insert(h.to_string());
    }
    if let Some(edges) = extract_boundary_handles(message) {
        for edge in edges {
            known.insert(edge.to_ascii_uppercase());
        }
    }
    handles
        .iter()
        .filter(|h| known.contains(&h.to_ascii_uppercase()))
        .cloned()
        .collect()
}

fn is_upper_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
}

fn scan_upper_hex(s: &str) -> Option<(&str, &str)> {
    let end = s
        .bytes()
        .position(|b| !matches!(b, b'0'..=b'9' | b'A'..=b'F'))
        .unwrap_or(s.len());
    if end == 0 {
        None
    } else {
        Some(s.split_at(end))
    }
}

fn matches_draw_order_ref(message: &str) -> bool {
    let mut known = HashSet::new();
    collect_prefixed_draw_order_targets(message, "draw order reference from 0x", &mut known);
    !known.is_empty()
}

fn collect_draw_order_targets(rest: &str, out: &mut HashSet<String>) {
    collect_prefixed_draw_order_targets(rest, "reference from 0x", out);
}

fn collect_prefixed_draw_order_targets(
    mut rest: &str,
    prefix: &str,
    out: &mut HashSet<String>,
) {
    while let Some(pos) = rest.find(prefix) {
        let after = &rest[pos + prefix.len()..];
        let Some((_, tail)) = scan_upper_hex(after) else {
            rest = after;
            continue;
        };
        let Some(after_to) = tail.strip_prefix(" to 0x") else {
            rest = tail;
            continue;
        };
        let Some((target_hex, tail2)) = scan_upper_hex(after_to) else {
            rest = after_to;
            continue;
        };
        if tail2.starts_with(" would be invalidated") {
            out.insert(target_hex.to_string());
            rest = tail2;
        } else {
            rest = after_to;
        }
    }
}

fn collect_associative_hatches(mut rest: &str, out: &mut HashSet<String>) {
    const PREFIX: &str = "associative HATCH ";
    while let Some(pos) = rest.find(PREFIX) {
        let after = &rest[pos + PREFIX.len()..];
        if let Some((hex, tail)) = scan_upper_hex(after) {
            out.insert(hex.to_string());
            rest = tail;
        } else {
            rest = after;
        }
    }
}

fn extract_operation_index(message: &str) -> Option<usize> {
    let pos = message.find("operations[")?;
    let after = &message[pos + "operations[".len()..];
    let end = after.find(']')?;
    let digits = &after[..end];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

fn extract_single_entity_first(message: &str) -> Option<&str> {
    let s = message.strip_prefix("LOSSY_WRITE_REFUSED: ").unwrap_or(message);
    let after_entity = s.strip_prefix("entity_")?;
    let paren = after_entity.find('(')?;
    let kind = &after_entity[..paren];
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    let inner = &after_entity[paren + 1..];
    let colon = inner.find(": first=0x")?;
    let count = &inner[..colon];
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after_hex = &inner[colon + ": first=0x".len()..];
    let hex = after_hex.strip_suffix(')')?;
    is_upper_hex(hex).then_some(hex)
}

fn extract_boundary_handles(message: &str) -> Option<Vec<&str>> {
    let pos = message.find("boundary handles [")?;
    let after = &message[pos + "boundary handles [".len()..];
    let end = after.find(']')?;
    let inside = &after[..end];
    if inside.is_empty() {
        return Some(Vec::new());
    }
    Some(inside.split(", ").collect())
}
