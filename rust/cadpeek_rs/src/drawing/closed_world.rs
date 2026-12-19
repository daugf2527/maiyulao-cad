//! Closed-world check: diff the source against the staged file and require the
//! declared top-level Model handle sets. diff shares the reader with the writer,
//! so this is an invariant, not an independent oracle.
use super::batch::{handle, hex, Batch};
use acadrust::Handle;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedChanges {
    #[serde(default)]
    modified: Vec<String>,
    #[serde(default)]
    added: Vec<String>,
    #[serde(default)]
    removed: Vec<String>,
}

pub(super) struct Resolved {
    modified: BTreeSet<Handle>,
    added: BTreeSet<Handle>,
    removed: BTreeSet<Handle>,
}

impl ExpectedChanges {
    pub(super) fn resolve(&self, batch: &Batch) -> Result<Resolved, String> {
        let set = |name: &str, keys: &[String]| -> Result<BTreeSet<Handle>, String> {
            let mut out = BTreeSet::new();
            for key in keys {
                let h = batch
                    .reference(key)
                    .map_err(|e| format!("InvalidArgs: expected_changes.{name}: {e}"))?;
                if !out.insert(h) {
                    return Err(format!(
                        "InvalidArgs: expected_changes.{name}: duplicate {key}"
                    ));
                }
            }
            Ok(out)
        };
        let resolved = Resolved {
            modified: set("modified", &self.modified)?,
            added: set("added", &self.added)?,
            removed: set("removed", &self.removed)?,
        };
        let named = resolved.named();
        for (i, (a, sa)) in named.iter().enumerate() {
            for (b, sb) in &named[i + 1..] {
                if let Some(&h) = sa.intersection(sb).next() {
                    return Err(format!(
                        "InvalidArgs: expected_changes: {} listed in both {a} and {b}",
                        hex(h)
                    ));
                }
            }
        }
        Ok(resolved)
    }
}

impl Resolved {
    fn named(&self) -> [(&'static str, &BTreeSet<Handle>); 3] {
        [
            ("modified", &self.modified),
            ("added", &self.added),
            ("removed", &self.removed),
        ]
    }
}

/// Handles of the top-level Model entities of `doc`.
pub(super) fn model_handles(doc: &acadrust::CadDocument) -> Result<BTreeSet<Handle>, String> {
    let model = doc
        .block_records
        .get("*Model_Space")
        .ok_or("missing Model")?
        .handle;
    Ok(doc
        .entities()
        .filter(|e| e.common().owner_handle == model)
        .map(|e| e.common().handle)
        .collect())
}

fn listed(set: &BTreeSet<Handle>) -> Vec<String> {
    set.iter().copied().map(hex).collect()
}

pub(super) fn compare(
    source: &str,
    staged: &std::path::Path,
    source_model: &BTreeSet<Handle>,
    staged_model: &BTreeSet<Handle>,
    expected: &Resolved,
) -> Result<Value, String> {
    let staged_str = staged
        .to_str()
        .ok_or("ClosedWorldUnverified: staging path is not UTF-8")?;
    let outcome = crate::topology::diff_impl_opts(
        source, staged_str, /* layout */ "Model",
        /* auto_rotate: compare native coordinates */ false,
        /* tol: diff's scale-adaptive default */ None, /* redline_pdf */ None,
        /* redline_jpg */ None, /* auto_align: a staged copy is never realigned */ false,
    )
    .map_err(|e| format!("ClosedWorldUnverified: diff failed: {e}"))?;
    if outcome.changes_truncated || outcome.total_changes > outcome.changes.len() {
        return Err("ClosedWorldUnverified: diff truncated".into());
    }
    // diff pairs entities by geometry, so a reported pair may join two handles.
    // Classify every reported handle by where it exists instead.
    let mut actual = Resolved {
        modified: BTreeSet::new(),
        added: BTreeSet::new(),
        removed: BTreeSet::new(),
    };
    let reported = outcome
        .changes
        .iter()
        .flat_map(|c| std::iter::once(&c.handle).chain(c.source_handle.as_ref()));
    for s in reported {
        let h = handle(s)
            .map_err(|_| format!("ClosedWorldUnverified: diff reported invalid handle {s}"))?;
        let set = match (source_model.contains(&h), staged_model.contains(&h)) {
            (true, true) => &mut actual.modified,
            (false, true) => &mut actual.added,
            (true, false) => &mut actual.removed,
            (false, false) => {
                return Err(format!(
                    "ClosedWorldUnverified: diff reported unknown handle {}",
                    hex(h)
                ))
            }
        };
        set.insert(h);
    }
    if expected.named() != actual.named() {
        let parts: Vec<String> = expected
            .named()
            .into_iter()
            .zip(actual.named())
            .map(|((name, exp), (_, got))| {
                format!(
                    "{name} expected [{}] got [{}]",
                    listed(exp).join(", "),
                    listed(got).join(", ")
                )
            })
            .collect();
        return Err(format!("ExpectedChangesMismatch: {}", parts.join("; ")));
    }
    Ok(
        json!({"basis":"diff","modified":listed(&actual.modified),"added":listed(&actual.added),
        "removed":listed(&actual.removed),"representation_only":outcome.representation_only_changes.len(),
        "unresolved":outcome.unresolved_a + outcome.unresolved_b}),
    )
}
