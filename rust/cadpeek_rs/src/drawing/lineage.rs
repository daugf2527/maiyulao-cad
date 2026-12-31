//! Drawing-local entity history. Handles locate live native objects, while
//! immutable IDs distinguish successive occupants of the same handle.
//! Only topology changes need records. Geometry and styling stay in the CAD.
use crate::{cache_version::FileVersion, CadError};
use acadrust::{CadDocument, Handle};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_128;

#[cfg(feature = "agent-compiler")]
mod query;
pub(crate) mod area;
mod compare;
pub(crate) use compare::compare;
pub use compare::LineageDiff;
mod resolve;
pub(crate) mod pdf;
mod storage;
mod targets;
mod recording;
pub(super) use recording::trace_edit;
#[cfg(feature = "agent-compiler")]
pub(crate) use recording::trace_import;
pub(super) use targets::Targets;

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Op {
    Add,
    Copy,
    Array,
    Mirror,
    Offset,
    Fillet,
    Chamfer,
    Break,
    Trim,
    Join,
    Blockify,
    MergeHatches,
    Explode,
    Delete,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    op: Op,
    inputs: Vec<u64>,
    outputs: Vec<u64>,
}

impl Event {
    pub(crate) fn new(op: Op, inputs: &[Handle], outputs: &[Handle]) -> Self {
        Self {
            op,
            inputs: inputs.iter().map(|h| h.value()).collect(),
            outputs: outputs.iter().map(|h| h.value()).collect(),
        }
    }

    fn validate(&self) -> Result<(), CadError> {
        use Op::*;
        let valid = match (self.op, self.inputs.as_slice(), self.outputs.as_slice()) {
            (Add, [], [_])
            | (Copy | Mirror | Offset, [_], [_])
            | (Array, [_], [_, ..])
            | (Fillet | Chamfer, [_, _], [_])
            | (Delete, [_], []) => true,
            (Break | Trim, [first], [a, _]) => first == a,
            (Join, [first, _, ..], [out]) => first == out || !self.inputs.contains(out),
            (Blockify, [_, ..], [out]) => !self.inputs.contains(out),
            (MergeHatches, [keep, _], [out]) => keep == out,
            (Explode, [src], [_, ..]) => !self.outputs.contains(src),
            _ => false,
        };
        if !valid
            || self.inputs.contains(&0)
            || self.outputs.contains(&0)
            || self.inputs.iter().collect::<HashSet<_>>().len() != self.inputs.len()
        {
            return Err(bad("invalid transition"));
        }
        Ok(())
    }

    fn retires(&self) -> bool {
        matches!(
            self.op,
            Op::Break | Op::Trim | Op::Join | Op::Blockify | Op::MergeHatches | Op::Explode | Op::Delete
        )
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Revision {
    nonce: u128,
    events: Vec<Event>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    root: u128,
    revisions: Vec<Revision>,
}

fn bad(reason: &str) -> CadError {
    CadError::lossy_write_refused(format!("Invalid entity lineage: {reason}"))
}

fn nonce() -> Result<u128, CadError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| CadError::runtime(format!("entity identity: {e}")))?;
    Ok(u128::from_le_bytes(bytes))
}

/// Within one namespace the nonzero native keys map one-to-one. Keep the
/// common prefix so that PDF marked content can still compress repeated keys.
/// When key == scope the usual XOR result is zero. Scope itself is available
/// because the key zero is never issued.
pub(crate) fn scoped(scope: u128, key: u128) -> u128 {
    let id = scope ^ key;
    if id == 0 {
        scope
    } else {
        id
    }
}

fn prefix(scope: u128, ordinal: u64) -> u128 {
    let mut key = [0u8; 24];
    key[..16].copy_from_slice(&scope.to_le_bytes());
    key[16..].copy_from_slice(&ordinal.to_le_bytes());
    xxh3_128(&key)
}

struct Node {
    handle: u64,
    #[cfg(feature = "agent-compiler")]
    op: Option<Op>,
    #[cfg(feature = "agent-compiler")]
    parents: Vec<u128>,
    retired: Option<Op>,
}

pub(crate) struct Index {
    root: u128,
    // Untouched native entities are implicit roots, even on very large drawings.
    sources: pdf::Sources,
    current: HashMap<u64, u128>,
    nodes: HashMap<u128, Node>,
    budget: Option<crate::memory_budget::Reservation<'static>>,
}

impl Index {
    pub(crate) fn from_version(version: FileVersion) -> Self {
        Self::new(seed(version))
    }
    fn new(root: u128) -> Self {
        Self {
            root,
            sources: pdf::Sources::default(),
            current: HashMap::new(),
            nodes: HashMap::new(),
            budget: None,
        }
    }

    pub(crate) fn root(&self) -> u128 {
        self.root
    }

    pub(crate) fn id(&self, h: Handle) -> u128 {
        self.current
            .get(&h.value())
            .copied()
            .unwrap_or_else(|| scoped(prefix(self.root(), 0), h.value().into()))
    }

    fn replay(journal: &Journal) -> Result<Self, CadError> {
        Self::replay_observed(journal, |_, _, _, _, _| {})
    }

    fn replay_observed(
        journal: &Journal,
        mut observe: impl FnMut(&Self, usize, u128, u64, &Event),
    ) -> Result<Self, CadError> {
        let mut index = Self::new(journal.root);
        let mut count = 0usize;
        for revision in &journal.revisions {
            for event in &revision.events {
                count = count
                    .saturating_add(event.inputs.len())
                    .saturating_add(event.outputs.len());
            }
        }
        let bytes = count.saturating_mul(
            std::mem::size_of::<(u128, Node)>() + std::mem::size_of::<(u64, u128)>(),
        );
        index.budget = Some(crate::memory_budget::reserve_typed(
            "entity lineage index",
            bytes,
        )?);
        let mut revisions = HashSet::from([journal.root]);
        for revision in &journal.revisions {
            let number = revisions.len() - 1;
            if revision.events.is_empty() || !revisions.insert(revision.nonce) {
                return Err(bad("empty or duplicate revision"));
            }
            for (n, event) in revision.events.iter().enumerate() {
                crate::cache_version::check_cancelled_typed()?;
                observe(&index, number, revision.nonce, n as u64 + 1, event);
                index.apply(event, revision.nonce, n as u64 + 1)?;
            }
        }
        Ok(index)
    }

    fn apply(&mut self, event: &Event, scope: u128, ordinal: u64) -> Result<(), CadError> {
        event.validate()?;
        #[cfg(feature = "agent-compiler")]
        let mut parents = Vec::with_capacity(event.inputs.len());
        for &h in &event.inputs {
            let id = self.id(Handle::new(h));
            let node = self.nodes.entry(id).or_insert_with(|| Node {
                handle: h,
                #[cfg(feature = "agent-compiler")]
                op: None,
                #[cfg(feature = "agent-compiler")]
                parents: Vec::new(),
                retired: None,
            });
            if node.handle != h || node.retired.is_some() {
                return Err(bad("retired or ambiguous input"));
            }
            self.current.insert(h, id);
            #[cfg(feature = "agent-compiler")]
            parents.push(id);
            if event.retires() {
                node.retired = Some(event.op);
            }
        }
        let namespace = prefix(scope, ordinal);
        for &h in &event.outputs {
            if self.current.contains_key(&h)
                && !(event.retires()
                    && event.inputs.first() == Some(&h)
                    && event.outputs.first() == Some(&h))
            {
                return Err(bad("occupied output handle"));
            }
            let id = scoped(namespace, h.into());
            let node = Node {
                handle: h,
                #[cfg(feature = "agent-compiler")]
                op: Some(event.op),
                #[cfg(feature = "agent-compiler")]
                parents: parents.clone(),
                retired: None,
            };
            if self.nodes.insert(id, node).is_some() {
                return Err(bad("repeated identity"));
            }
            self.current.insert(h, id);
        }
        Ok(())
    }

    fn check_live(&self, doc: &CadDocument) -> Result<(), CadError> {
        for (&h, id) in &self.current {
            let node = self.nodes.get(id).ok_or_else(|| bad("unknown entity"))?;
            if doc.get_entity(Handle::new(h)).is_some() != node.retired.is_none() {
                return Err(bad(&format!("drawing and history disagree at {h:X}")));
            }
        }
        Ok(())
    }

    pub(crate) fn persisted(doc: &CadDocument) -> Result<Option<Self>, CadError> {
        let Some(journal) = storage::read(doc)? else {
            return Ok(None);
        };
        let mut index = Self::replay(&journal)?;
        index.sources = pdf::read(doc)?;
        index.check_live(doc)?;
        Ok(Some(index))
    }
}

fn seed(version: FileVersion) -> u128 {
    xxh3_128(version.token().as_bytes())
}

/// A new drawing has no source version. Give independent creations distinct
/// namespaces, including when both happen to allocate exactly the same handles.
pub(crate) fn initialize(doc: &mut CadDocument) -> Result<(), CadError> {
    if storage::record(doc)?.is_some() {
        return Err(bad("already initialized"));
    }
    storage::write(
        doc,
        &Journal {
            root: nonce()?,
            revisions: vec![],
        },
    )
}

pub(super) fn created(
    doc: &mut CadDocument,
    batch: &mut super::batch::Batch,
) -> Result<(), CadError> {
    initialize(doc)?;
    if !batch.lineage.is_empty() {
        append(doc, None, std::mem::take(&mut batch.lineage))?;
    }
    Ok(())
}

/// Freeze an existing file's content identity on first edit or re-encode.
/// The source snapshot is the host file only, independent of path or XREFs.
pub(crate) fn append(
    doc: &mut CadDocument,
    version: Option<FileVersion>,
    events: Vec<Event>,
) -> Result<(), CadError> {
    let mut journal = match storage::read(doc)? {
        Some(journal) => journal,
        None if doc.version < acadrust::DxfVersion::AC1021 => return Ok(()),
        None => Journal {
            root: seed(version.ok_or_else(|| bad("missing source version"))?),
            revisions: vec![],
        },
    };
    if !events.is_empty() {
        journal.revisions.push(Revision {
            nonce: nonce()?,
            events,
        });
    }
    Index::replay(&journal)?.check_live(doc)?;
    storage::write(doc, &journal)
}

pub(crate) fn verify(expected: &CadDocument, saved: &CadDocument) -> Result<(), CadError> {
    let Some(a) = storage::record(expected)? else {
        return Ok(());
    };
    let b = storage::record(saved)?.ok_or_else(|| bad("missing record after saving"))?;
    if a.handle != b.handle || a.entries != b.entries {
        return Err(bad("record changed after saving"));
    }
    pdf::verify(expected, saved)?;
    area::verify(expected, saved)?;
    Index::persisted(saved)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::objects::ObjectType;

    #[test]
    fn lineage_rejects_duplicate_outputs_dead_inputs_and_cycles() {
        let a = Handle::new(1);
        let b = Handle::new(2);
        let mut index = Index::new(9);
        index
            .apply(&Event::new(Op::Delete, &[a], &[]), 10, 1)
            .unwrap();
        assert!(index
            .apply(&Event::new(Op::Copy, &[a], &[b]), 10, 2)
            .is_err());
        for event in [
            Event::new(Op::Break, &[a], &[a, a]),
            Event::new(Op::Join, &[a, a], &[b]),
            Event::new(Op::Copy, &[a], &[a]),
            Event::new(Op::Add, &[], &[Handle::NULL]),
        ] {
            assert!(Index::new(9).apply(&event, 10, 1).is_err());
        }
    }

    #[test]
    fn lineage_refuses_missing_or_corrupt_history_on_writeback() {
        let mut doc = CadDocument::new();
        let mut lost = doc.clone();
        initialize(&mut doc).unwrap();
        assert!(verify(&doc, &lost).is_err());
        lost = doc.clone();
        let h = storage::record(&lost).unwrap().unwrap().handle;
        let Some(ObjectType::XRecord(record)) = lost.objects.get_mut(&h) else {
            panic!()
        };
        record.entries.truncate(1);
        record.add_string(1, r#"{"root":2,"revisions":[]}"#);
        assert!(Index::persisted(&lost).is_err());
        assert!(append(&mut lost, None, vec![]).is_err());
        assert!(verify(&doc, &lost).is_err());
    }
}
