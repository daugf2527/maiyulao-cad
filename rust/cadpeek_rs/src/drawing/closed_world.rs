//! Closed-world check: require the declared handle sets of Model and the
//! sheets. added and removed come from the source and staged handle sets; modified comes from
//! the readback and must agree with diff. diff shares the reader with the
//! writer, so this is an invariant, not an independent oracle.
use super::{
    batch::{handle, hex, Batch},
    layout_space,
};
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

mod supports;

pub(super) struct Resolved {
    supports: supports::Supports,
    modified: BTreeSet<Handle>,
    added: BTreeSet<Handle>,
    removed: BTreeSet<Handle>,
}

impl ExpectedChanges {
    pub(super) fn resolve(&self, batch: &Batch) -> Result<Resolved, crate::CadError> {
        if !batch.reordered.is_empty() {
            return Err(crate::CadError::closed_world_unverified(
                "diff does not compare the draw order",
            ));
        }
        let set = |name: &str, keys: &[String]| -> Result<BTreeSet<Handle>, crate::CadError> {
            let mut out = BTreeSet::new();
            for key in keys {
                // A group, such as a center mark's id, stands for each of its objects.
                let handles = batch.references(key).map_err(|e| {
                    crate::CadError::invalid_args(format!("expected_changes.{name}: {}", e.message()))
                })?;
                for h in handles {
                    if !out.insert(h) {
                        return Err(crate::CadError::invalid_args(format!(
                            "expected_changes.{name}: duplicate {key}"
                        )));
                    }
                }
            }
            Ok(out)
        };
        let resolved = Resolved {
            supports: Default::default(),
            modified: set("modified", &self.modified)?,
            added: set("added", &self.added)?,
            removed: set("removed", &self.removed)?,
        };
        let named = resolved.named();
        for (i, (a, sa)) in named.iter().enumerate() {
            for (b, sb) in &named[i + 1..] {
                if let Some(&h) = sa.intersection(sb).next() {
                    return Err(crate::CadError::invalid_args(format!(
                        "expected_changes: {} listed in both {a} and {b}",
                        hex(h)
                    )));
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

fn listed(set: &BTreeSet<Handle>) -> Vec<String> {
    set.iter().copied().map(hex).collect()
}

/// diff facts the closed-world check relies on.
#[derive(Default)]
struct DiffEvidence {
    /// file_b handles of listed `modified` items.
    modified: Vec<String>,
    /// Surviving handles reported as added after a far move or split.
    moved: Vec<String>,
    /// diff's total modified count; listed items stop at DIFF_CHANGES_LIMIT.
    modified_total: usize,
    listed_changes: usize,
    total_changes: usize,
    representation_only: usize,
    unresolved: usize,
}

impl DiffEvidence {
    /// Every layout is compared on its own: diff only looks at one.
    fn add(&mut self, other: Self) {
        self.modified.extend(other.modified);
        self.moved.extend(other.moved);
        self.modified_total += other.modified_total;
        self.listed_changes += other.listed_changes;
        self.total_changes += other.total_changes;
        self.representation_only += other.representation_only;
        self.unresolved += other.unresolved;
    }

    fn new(
        outcome: &crate::topology::DiffOutcome,
        source: &BTreeSet<Handle>,
        staged: &BTreeSet<Handle>,
        supports: &supports::Supports,
    ) -> Self {
        let listed = |status: &'static str| outcome.changes.iter().filter(move |c| c.status == status);
        // A split can pair the old geometry with its longer, newly allocated
        // child. The original must then also appear as an added geometry.
        // Require both diff records and the actual handle-set transition.
        let mut displaced: BTreeSet<&String> = listed("removed")
            .filter_map(|c| c.source_handle.as_ref())
            .collect();
        for item in listed("modified") {
            if let (Some(old), Ok(new)) = (&item.source_handle, handle(&item.handle)) {
                if staged.contains(&new) && !source.contains(&new)
                    && handle(old).is_ok_and(|h| source.contains(&h) && staged.contains(&h))
                {
                    displaced.insert(old);
                }
            }
        }
        // A reconnect can spatially pair one changed support with its
        // neighbour. Follow only complete chains on the verified LINEs,
        // from an actual removal to an actual addition.
        let lines = &supports.reconnected;
        let member = |s: &String| handle(s).is_ok_and(|h| lines.contains(&h));
        let mut pending: Vec<_> = displaced.iter().copied().filter(|s| member(s)).collect();
        while let Some(end) = pending.pop() {
            for item in listed("modified").filter(|c| c.entity_type == "LINE" && &c.handle == end) {
                if let Some(old) = item.source_handle.as_ref().filter(|s| member(s)) {
                    if displaced.insert(old) {
                        pending.push(old);
                    }
                }
            }
        }
        DiffEvidence {
            modified: listed("modified").map(|c| supports.destination(c)).collect(),
            moved: listed("added")
                .filter(|c| displaced.contains(&c.handle))
                .map(|c| c.handle.clone())
                .collect(),
            modified_total: outcome.modified,
            listed_changes: outcome.changes.len(),
            total_changes: outcome.total_changes,
            representation_only: outcome.representation_only_changes.len(),
            unresolved: outcome.unresolved_a + outcome.unresolved_b,
        }
    }
}

/// What an edit left in the staged file, collected while it was read back.
#[derive(Default)]
pub(super) struct Staged {
    /// Objects on Model and the sheets, in the source and in the staged file.
    pub source: BTreeSet<Handle>,
    pub staged: BTreeSet<Handle>,
    pub modified: BTreeSet<Handle>,
    /// Model, and each sheet that the edit changed.
    pub layouts: Vec<String>,
}

impl Staged {
    pub(super) fn before(
        original: &acadrust::CadDocument,
        working: &acadrust::CadDocument,
        batch: &Batch,
    ) -> Self {
        let model = layout_space::model(original);
        let sheets = layout_space::touched(original, working, batch);
        let sheets = sheets.into_keys().filter(|space| Some(*space) != model);
        Self {
            source: layout_space::handles(original),
            layouts: std::iter::once("Model".to_owned())
                .chain(sheets.map(|space| layout_space::name(original, space)))
                .collect(),
            ..Self::default()
        }
    }

    pub(super) fn read(&mut self, read: &acadrust::CadDocument, modified: BTreeSet<Handle>) {
        self.staged = layout_space::handles(read);
        self.modified = modified;
    }
}

pub(super) fn compare(
    source: &str,
    staged: &std::path::Path,
    facts: &Staged,
    expected: &Resolved,
) -> Result<Value, crate::CadError> {
    let staged_str = staged
        .to_str()
        .ok_or_else(|| crate::CadError::closed_world_unverified("staging path is not UTF-8"))?;
    let mut evidence = DiffEvidence::default();
    for layout in &facts.layouts {
        let outcome = crate::topology::diff_impl_opts(
            source, staged_str, layout,
            /* auto_rotate: compare native coordinates */ false,
            /* tol: diff's scale-adaptive default */ None, /* redline_pdf */ None,
            /* redline_jpg */ None, /* auto_align: a staged copy is never realigned */ false,
        )
        .map_err(|e| crate::CadError::closed_world_unverified(format!("diff failed: {e}")))?;
        evidence.add(DiffEvidence::new(&outcome, &facts.source, &facts.staged, &expected.supports));
    }
    judge(&facts.source, &facts.staged, &facts.modified, &evidence, expected)
}

/// added/removed are the handle-set differences of Model and the sheets; diff pairs
/// entities by geometry and cannot tell them. modified is the readback's set and
/// must agree with what diff reports on shared handles. Whether the edit can be
/// confirmed is decided before the declaration is compared.
fn judge(
    source_model: &BTreeSet<Handle>,
    staged_model: &BTreeSet<Handle>,
    readback_modified: &BTreeSet<Handle>,
    diff: &DiffEvidence,
    expected: &Resolved,
) -> Result<Value, crate::CadError> {
    let limit = crate::topology::DIFF_CHANGES_LIMIT;
    if diff.unresolved > 0 {
        return Err(crate::CadError::closed_world_unverified(format!(
            "diff could not resolve {} curves",
            diff.unresolved
        )));
    }
    if diff.modified.len() < diff.modified_total {
        return Err(crate::CadError::closed_world_unverified(format!(
            "diff listed {} of {} modified entities (limit {limit}); split the batch",
            diff.modified.len(),
            diff.modified_total
        )));
    }
    let mut diff_modified = BTreeSet::new();
    for s in diff.modified.iter().chain(&diff.moved) {
        let h = handle(s).map_err(|_| {
            crate::CadError::closed_world_unverified(format!("diff reported invalid handle {s}"))
        })?;
        if !staged_model.contains(&h) {
            return Err(crate::CadError::closed_world_unverified(format!(
                "diff reported unknown handle {}",
                hex(h)
            )));
        }
        // A new entity paired with a removed one is covered by the set difference.
        if source_model.contains(&h) {
            diff_modified.insert(h);
        }
    }
    // Subdivision can register as a HATCH geometry change. Only accept
    // paths independently reconstructed and proved topologically equal
    // by reference_changes. A moved support is never a subdivision.
    let links = &expected.supports.references;
    if let Some(keep) = expected.supports.merged {
        if diff_modified != BTreeSet::from([keep]) || diff.listed_changes < diff.total_changes {
            return Err(crate::CadError::closed_world_unverified("unexpected geometry change during HATCH merge"));
        }
    } else if !links.is_empty() && (!links.is_subset(source_model) || !links.is_subset(staged_model)
        || !diff.moved.is_empty() || !diff_modified.is_subset(&expected.supports.subdivided)
        || diff.listed_changes < diff.total_changes)
    {
        return Err(crate::CadError::closed_world_unverified("unexpected geometry change during rebind"));
    }
    let released = &expected.supports.released;
    diff_modified.extend(links.union(released));
    if diff_modified != *readback_modified {
        if diff.listed_changes < diff.total_changes {
            return Err(crate::CadError::closed_world_unverified(format!(
                "diff listed {} of {} changes (limit {limit}); split the batch",
                diff.listed_changes, diff.total_changes
            )));
        }
        return Err(crate::CadError::closed_world_unverified(format!(
            "readback modified [{}] but diff modified [{}]",
            listed(readback_modified).join(", "),
            listed(&diff_modified).join(", ")
        )));
    }
    let actual = Resolved {
        supports: Default::default(),
        modified: diff_modified,
        added: staged_model.difference(source_model).copied().collect(),
        removed: source_model.difference(staged_model).copied().collect(),
    };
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
        return Err(crate::CadError::expected_changes_mismatch(parts.join("; ")));
    }
    let basis = if links.is_empty() && released.is_empty() { "readback+diff" } else { "readback+diff+references" };
    Ok(json!({"basis":basis,"modified":listed(&actual.modified),
        "added":listed(&actual.added),"removed":listed(&actual.removed),
        "representation_only":diff.representation_only}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(handles: &[u64]) -> BTreeSet<Handle> {
        handles.iter().copied().map(Handle::new).collect()
    }

    fn strings(handles: &[&str]) -> Vec<String> {
        handles.iter().map(|h| h.to_string()).collect()
    }

    /// One modified entity 0x33 that diff lists.
    fn evidence() -> DiffEvidence {
        DiffEvidence {
            modified: strings(&["33"]),
            moved: Vec::new(),
            modified_total: 1,
            listed_changes: 1,
            total_changes: 1,
            representation_only: 0,
            unresolved: 0,
        }
    }

    fn declared(modified: &[u64], added: &[u64], removed: &[u64]) -> Resolved {
        Resolved {
            supports: Default::default(),
            modified: set(modified),
            added: set(added),
            removed: set(removed),
        }
    }

    fn run(diff: &DiffEvidence, readback: &[u64], expected: &Resolved) -> Result<Value, String> {
        judge(&set(&[0x32, 0x33]), &set(&[0x32, 0x33]), &set(readback), diff, expected)
            .map_err(String::from)
    }

    #[test]
    fn exact_declaration_reports_json() {
        let v = run(&evidence(), &[0x33], &declared(&[0x33], &[], &[])).unwrap();
        assert_eq!(
            v,
            json!({"basis":"readback+diff","modified":["33"],"added":[],"removed":[],
                   "representation_only":0})
        );
    }

    #[test]
    fn unresolved_curves_refuse() {
        let diff = DiffEvidence {
            unresolved: 1,
            ..evidence()
        };
        assert_eq!(
            run(&diff, &[0x33], &declared(&[0x33], &[], &[])).unwrap_err(),
            "ClosedWorldUnverified: diff could not resolve 1 curves"
        );
    }

    #[test]
    fn unlisted_modified_refuses() {
        let diff = DiffEvidence {
            modified_total: 2,
            ..evidence()
        };
        assert_eq!(
            run(&diff, &[0x33], &declared(&[0x33], &[], &[])).unwrap_err(),
            "ClosedWorldUnverified: diff listed 1 of 2 modified entities (limit 500); split the batch"
        );
    }

    #[test]
    fn unknown_diff_handle_refuses() {
        let diff = DiffEvidence {
            modified: strings(&["99"]),
            ..evidence()
        };
        assert_eq!(
            run(&diff, &[0x33], &declared(&[0x33], &[], &[])).unwrap_err(),
            "ClosedWorldUnverified: diff reported unknown handle 99"
        );
    }

    #[test]
    fn invalid_diff_handle_refuses() {
        let diff = DiffEvidence {
            modified: strings(&["zz"]),
            ..evidence()
        };
        assert_eq!(
            run(&diff, &[], &declared(&[], &[], &[])).unwrap_err(),
            "ClosedWorldUnverified: diff reported invalid handle zz"
        );
    }

    /// diff pairs a new entity with a removed one: the set difference reports both.
    #[test]
    fn staged_only_diff_handle_is_ignored() {
        let diff = DiffEvidence {
            modified: strings(&["40"]),
            ..evidence()
        };
        let v = judge(
            &set(&[0x32, 0x33]),
            &set(&[0x32, 0x40]),
            &set(&[]),
            &diff,
            &declared(&[], &[0x40], &[0x33]),
        )
        .unwrap();
        assert_eq!(v["added"], json!(["40"]));
        assert_eq!(v["removed"], json!(["33"]));
        assert_eq!(v["modified"], json!([]));
    }

    #[test]
    fn far_move_counts_as_modified() {
        let diff = DiffEvidence {
            modified: Vec::new(),
            moved: strings(&["33"]),
            modified_total: 0,
            listed_changes: 2,
            total_changes: 2,
            ..evidence()
        };
        let v = run(&diff, &[0x33], &declared(&[0x33], &[], &[])).unwrap();
        assert_eq!(v["modified"], json!(["33"]));
    }

    #[test]
    fn truncated_changes_refuse_when_diff_disagrees() {
        let diff = DiffEvidence {
            modified: Vec::new(),
            modified_total: 0,
            listed_changes: 500,
            total_changes: 600,
            ..evidence()
        };
        assert_eq!(
            run(&diff, &[0x33], &declared(&[0x33], &[], &[])).unwrap_err(),
            "ClosedWorldUnverified: diff listed 500 of 600 changes (limit 500); split the batch"
        );
    }

    #[test]
    fn readback_and_diff_disagree() {
        let diff = DiffEvidence {
            modified: Vec::new(),
            modified_total: 0,
            ..evidence()
        };
        assert_eq!(
            run(&diff, &[0x33], &declared(&[0x33], &[], &[])).unwrap_err(),
            "ClosedWorldUnverified: readback modified [33] but diff modified []"
        );
    }

    /// The verifiability checks run before the declaration is compared.
    #[test]
    fn unverified_wins_over_mismatch() {
        let diff = DiffEvidence {
            unresolved: 2,
            ..evidence()
        };
        assert!(run(&diff, &[0x33], &declared(&[], &[], &[]))
            .unwrap_err()
            .starts_with("ClosedWorldUnverified:"));
    }

    #[test]
    fn mismatch_lists_all_three_sets() {
        assert_eq!(
            judge(
                &set(&[0x32, 0x33]),
                &set(&[0x33, 0x40]),
                &set(&[0x33]),
                &evidence(),
                &declared(&[], &[], &[]),
            )
            .unwrap_err()
            .to_string(),
            "ExpectedChangesMismatch: modified expected [] got [33]; added expected [] got [40]; removed expected [] got [32]"
        );
    }
}
