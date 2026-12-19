//! Field-level optimistic concurrency for `set`: declare the values an edit replaces.
use acadrust::{CadDocument, EntityType, Handle};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedOld {
    value: Option<String>,
    text_override: Option<String>,
    attributes: Option<BTreeMap<String, String>>,
}

/// Fields the same `set` changes. Only these may carry an expected old value.
pub(super) struct Declared<'a> {
    pub value: bool,
    pub text_override: bool,
    pub attributes: Option<&'a BTreeMap<String, String>>,
}

/// "<>" stands for the measured value, the same as no override.
fn same_override(a: &str) -> &str {
    if a == "<>" {
        ""
    } else {
        a
    }
}

fn compare(field: &str, old: &str, actual: &str) -> Result<(), String> {
    if old != actual {
        return Err(format!(
            "expected_old mismatch: {field} expected {old:?} got {actual:?}"
        ));
    }
    Ok(())
}

/// Compare against the entity as it stands at this point of the batch.
pub(super) fn check(
    doc: &CadDocument,
    h: Handle,
    expected: &ExpectedOld,
    declared: Declared,
) -> Result<(), String> {
    if expected.value.is_none() && expected.text_override.is_none() && expected.attributes.is_none()
    {
        return Err("empty expected_old".into());
    }
    if expected.value.is_some() && !declared.value {
        return Err("expected_old.value requires value".into());
    }
    if expected.text_override.is_some() && !declared.text_override {
        return Err("expected_old.text_override requires text_override".into());
    }
    let mut tags = BTreeMap::new();
    if let Some(attributes) = &expected.attributes {
        let changed: Vec<String> = declared
            .attributes
            .into_iter()
            .flat_map(|a| a.keys().map(|t| t.to_uppercase()))
            .collect();
        for (tag, old) in attributes {
            let tag = tag.to_uppercase();
            if tags.insert(tag.clone(), old.as_str()).is_some() {
                return Err(format!("duplicate expected_old attribute tag {tag}"));
            }
            if !changed.contains(&tag) {
                return Err(format!(
                    "expected_old.attributes[{tag}] requires attributes[{tag}]"
                ));
            }
        }
    }
    let e = doc.get_entity(h).ok_or("unknown edit target")?;
    if let Some(old) = &expected.value {
        let EntityType::Text(t) = e else {
            return Err("expected_old.value requires TEXT".into());
        };
        // Accept the stored string or the decoded text query reports.
        let decoded = crate::scene_ir::decoded_text_value(doc, t);
        if old != &t.value && old != &decoded {
            let suffix = if decoded != t.value {
                format!(" (decoded {decoded:?})")
            } else {
                String::new()
            };
            return Err(format!(
                "expected_old mismatch: value expected {old:?} got {:?}{suffix}",
                t.value
            ));
        }
    }
    if let Some(old) = &expected.text_override {
        let EntityType::Dimension(d) = e else {
            return Err("expected_old.text_override requires DIMENSION".into());
        };
        let actual = d.base().text_override().unwrap_or("");
        if same_override(old) != same_override(actual) {
            return Err(format!(
                "expected_old mismatch: text_override expected {old:?} got {actual:?}"
            ));
        }
    }
    if expected.attributes.is_some() {
        let ins = cad_kernel::as_insert(e).ok_or("expected_old.attributes requires INSERT")?;
        for (tag, old) in tags {
            let field = format!("attributes[{tag}]");
            let Some(a) = ins.attributes.iter().find(|a| a.tag.to_uppercase() == tag) else {
                return Err(format!(
                    "expected_old mismatch: {field} expected {old:?} got no attribute"
                ));
            };
            compare(&field, old, &a.value)?;
        }
    }
    Ok(())
}
