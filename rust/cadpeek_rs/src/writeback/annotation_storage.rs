//! AC1021 can store a single-scale annotation in place on a scale layer.
//! Editing uses the recomposed model. Only the encoder sees the storage
//! representation. Require complete groups and explicit label-only edits.
use crate::CadError;
use acadrust::{
    io::dwg::DwgReadOptions, objects::ObjectType, CadDocument, DwgReader, DxfVersion, EntityType,
    Handle,
};
use std::{collections::HashSet, path::Path};

fn loss(reason: impl std::fmt::Display) -> CadError {
    CadError::lossy_write_refused(format!("DWG annotation storage: {reason}"))
}

pub(super) struct Storage {
    pub doc: CadDocument,
    leaves: Vec<(Handle, Handle)>,
    ids: HashSet<Handle>,
    labels: HashSet<Handle>,
    _budget: crate::memory_budget::Reservation<'static>,
}

fn record(doc: &CadDocument) -> Option<Handle> {
    doc.named_objects_dictionary()?.get("ACDB_RECOMPOSE_DATA")
}

pub(super) fn prepare(
    path: &Path,
    original: &CadDocument,
    working: &CadDocument,
    labels: &HashSet<Handle>,
) -> Result<Option<Storage>, CadError> {
    let layers: HashSet<_> = original
        .recomposed_layer_handles()
        .iter()
        .copied()
        .collect();
    if layers.is_empty()
        || original.version != DxfVersion::AC1021
        || original.dwg_source_version != Some(original.version)
        || working.version != original.version
    {
        if !labels.is_empty() {
            return Err(loss("missing annotation storage"));
        }
        return Ok(None);
    }
    if !super::annotation_labels::exclusive(original, labels) {
        return Err(loss("shared or invalid annotation context"));
    }
    let size = std::fs::metadata(path).map_err(loss)?.len();
    let _read = crate::memory_budget::reading(size, true)?;
    let limit = cad_runtime::runtime_config::RuntimeConfig::from_env().max_dwg_decompressed_bytes();
    let options = DwgReadOptions::default().with_max_decompressed_bytes(limit);
    let mut reader = DwgReader::from_file_with_options(path, options).map_err(loss)?;
    let mut copies = Vec::new();
    // Keep these copies out of recomposition without touching membership
    // in the working document. Never publish the visitor's partial document.
    let stored = reader
        .read_visiting(|_, e| {
            if e.common().layer_handle.is_some_and(|h| layers.contains(&h)) {
                copies.push(e);
                None
            } else {
                Some(e)
            }
        })
        .map_err(loss)?;
    if labels.is_empty()
        && !copies.iter().any(|e| {
            // Text-only scale layers need the same inverse projection as
            // dimensions, even when an unrelated entity is being edited.
            match (e, original.get_entity(e.common().handle)) {
                (EntityType::Dimension(_), Some(EntityType::Dimension(_))) => true,
                // DXF / older DWG keep annotativeness only in the XDATA.
                (EntityType::MText(_), Some(EntityType::MText(m))) => {
                    super::mtext_is_annotative(m)
                }
                _ => false,
            }
        })
    {
        return Ok(None);
    }
    if !stored.recomposed_layer_handles().is_empty() || stored.version != original.version {
        return Err(loss("mixed annotation representations"));
    }
    let budget = crate::memory_budget::reserve_typed(
        "annotation storage projection",
        crate::doc_loader::estimate_doc_bytes_for_doc(size, working),
    )?;
    let mut doc = working.clone();
    let mut ids = HashSet::new();
    for mut e in copies {
        let h = e.common().handle;
        let before = original
            .get_entity(h)
            .ok_or_else(|| loss("multi-scale copy"))?;
        let after = working
            .get_entity(h)
            .ok_or_else(|| loss("lost annotation"))?;
        if labels.contains(&h) {
            let leaf = super::annotation_labels::single_scale_label(original, before)
                .ok_or_else(|| loss("invalid annotation context"))?;
            if stored.objects.contains_key(&leaf)
                || e.common().xdictionary_handle != before.common().xdictionary_handle
                || !super::annotation_labels::project(before, after, &mut e)
            {
                return Err(loss(format!("unsafe annotation edit at {h}")));
            }
        } else if after != before {
            return Err(loss(format!("changed annotation {h}")));
        }
        if !ids.insert(h)
            || e.common().owner_handle != before.common().owner_handle
            || std::mem::discriminant(&e) != std::mem::discriminant(before)
            || doc.replace_entity_arc(h, e.into()).is_none()
        {
            return Err(loss(format!("changed annotation {h}")));
        }
    }
    if !labels.is_subset(&ids) {
        return Err(loss("missing in-place annotation representation"));
    }
    restore_layers(&mut doc, original, &stored, &layers)?;
    let leaves = restore_objects(&mut doc, original, &stored, &ids, &layers)?;
    Ok(Some(Storage {
        doc,
        leaves,
        ids,
        labels: labels.clone(),
        _budget: budget,
    }))
}

fn restore_layers(
    doc: &mut CadDocument,
    original: &CadDocument,
    stored: &CadDocument,
    layers: &HashSet<Handle>,
) -> Result<(), CadError> {
    let mut table = stored.layers.clone();
    let mut current = doc.layers.iter();
    let mut visible = stored.layers.iter().filter(|l| !layers.contains(&l.handle));
    for old in original.layers.iter() {
        if current.next() != Some(old) || visible.next() != Some(old) {
            return Err(loss("layer table changed"));
        }
    }
    if visible.next().is_some()
        || table.iter().count() != original.layers.iter().count() + layers.len()
    {
        return Err(loss("incomplete scale layers"));
    }

    for layer in current {
        table.add(layer.clone()).map_err(loss)?;
    }
    doc.layers = table;
    for &layer in layers {
        restore_side_data(doc, stored, layer, true);
    }
    for e in stored.entities() {
        let EntityType::Viewport(vp) = e else {
            continue;
        };
        if !vp.frozen_layers.iter().any(|h| layers.contains(h)) {
            continue;
        }
        let h = e.common().handle;
        if doc.get_entity(h) != original.get_entity(h) {
            return Err(loss("viewport edited"));
        }
        let Some(EntityType::Viewport(target)) = doc.get_entity_mut(h) else {
            return Err(loss("missing viewport"));
        };
        if !vp
            .frozen_layers
            .iter()
            .filter(|l| !layers.contains(l))
            .eq(target.frozen_layers.iter())
        {
            return Err(loss("viewport freezes changed"));
        }
        target.frozen_layers.clone_from(&vp.frozen_layers);
    }
    Ok(())
}

fn restore_objects(
    doc: &mut CadDocument,
    original: &CadDocument,
    stored: &CadDocument,
    ids: &HashSet<Handle>,
    layers: &HashSet<Handle>,
) -> Result<Vec<(Handle, Handle)>, CadError> {
    let key = record(stored).ok_or_else(|| loss("missing recompose record"))?;
    if record(original) != Some(key) || record(doc) != Some(key) {
        return Err(loss("recompose record changed"));
    }
    let mut leaves = Vec::new();
    let mut managers = HashSet::new();
    let mut seen = HashSet::new();
    for (&h, obj) in &original.objects {
        if stored.objects.contains_key(&h) {
            continue;
        }
        let ObjectType::ObjectContextData(leaf) = obj else {
            return Err(loss("missing stored object"));
        };
        let manager = leaf.owner_handle;
        let entity = original
            .object_owner(manager)
            .and_then(|m| original.object_owner(m))
            .and_then(|x| original.object_owner(x))
            .ok_or_else(|| loss("missing annotation owner"))?;
        if !ids.contains(&entity)
            || !seen.insert(entity)
            || !managers.insert(manager)
            || doc.objects.get(&h) != Some(obj)
            || doc.objects.get(&leaf.scale) != original.objects.get(&leaf.scale)
        {
            return Err(loss("ambiguous or modified context"));
        }
        doc.objects.remove(&h);
        leaves.push((manager, h));
    }
    if seen != *ids {
        return Err(loss("incomplete annotation contexts"));
    }
    for (&h, obj) in &stored.objects {
        let old = original.objects.get(&h);
        if old == Some(obj) {
            continue;
        }
        let scale_data = old.is_none()
            && (stored.object_owner(h).is_some_and(|v| layers.contains(&v))
                || stored
                    .object_owner(h)
                    .and_then(|v| stored.object_owner(v))
                    .is_some_and(|v| layers.contains(&v)));
        if doc.objects.get(&h) != old || !(h == key || managers.contains(&h) || scale_data) {
            return Err(loss(format!("unexpected object change at {h}")));
        }
        doc.objects.insert(h, obj.clone());
        restore_side_data(doc, stored, h, false);
    }
    Ok(leaves)
}

/// Recomposition forgets what the document keeps beside a record it drops
/// (extension dictionary, reactors, XDATA). Carry that back with each record
/// taken from the stored form: a scale layer without its
/// `AcadAnnotativeDecomposition` XDATA no longer reads back as a scale layer.
/// An object keeps its extension dictionary in its own fields.
fn restore_side_data(doc: &mut CadDocument, stored: &CadDocument, h: Handle, record: bool) {
    if record {
        if let Some(dictionary) = stored.extension_dictionary_handle(h) {
            doc.set_extension_dictionary(h, dictionary);
        }
    }
    for &reactor in stored.object_reactors(h) {
        doc.add_object_reactor(h, reactor);
    }
    match stored.object_xdata(h) {
        Some(xdata) => {
            doc.object_xdata.insert(h, xdata.clone());
        }
        None => {
            doc.object_xdata.remove(&h);
        }
    }
}

impl Storage {
    /// Recomposition allocates fresh context IDs after HANDSEED. Match only
    /// leaves absent on disk, by unchanged owner, dictionary key and full data.
    pub fn align(&self, expected: &CadDocument, read: &mut CadDocument) -> Result<(), CadError> {
        if expected.recomposed_layer_handles() != read.recomposed_layer_handles() {
            return Err(loss("scale layer inventory changed"));
        }
        if !super::annotation_labels::exclusive(read, &self.labels) {
            return Err(loss("invalid annotation context after reopening"));
        }
        for &id in &self.ids {
            let a = expected
                .get_entity(id)
                .ok_or_else(|| loss("missing annotation"))?;
            let b = read.get_entity(id).ok_or_else(|| loss("lost annotation"))?;
            for app in ["ACAD", "AcadAnnotative"] {
                if a.common().extended_data.get_record(app)
                    != b.common().extended_data.get_record(app)
                {
                    return Err(loss(format!("changed {app} data on {id}")));
                }
            }
        }
        let mut moves = Vec::new();
        for &(owner, to) in &self.leaves {
            let Some(ObjectType::Dictionary(dict)) = read.objects.get(&owner) else {
                return Err(loss("missing context dictionary"));
            };
            let [(key, from)] = dict.entries.as_slice() else {
                return Err(loss("invalid context count"));
            };
            let Some(ObjectType::Dictionary(old)) = expected.objects.get(&owner) else {
                return Err(loss("missing original dictionary"));
            };
            if old.get(key) != Some(to) || old.entries.len() != 1 {
                return Err(loss("context key changed"));
            }
            let Some(ObjectType::ObjectContextData(leaf)) = read.objects.get(from) else {
                return Err(loss("missing context"));
            };
            let mut normalized = leaf.clone();
            normalized.handle = to;
            if leaf.handle != *from
                || leaf.owner_handle != owner
                || expected.objects.get(&to) != Some(&ObjectType::ObjectContextData(normalized))
            {
                return Err(loss("context payload changed"));
            }
            moves.push((owner, *from, to));
        }
        let known = super::fidelity::collect_known_handles(read);
        let synthesized: HashSet<_> = moves.iter().map(|(_, from, _)| *from).collect();
        if moves
            .iter()
            .any(|(_, _, to)| known.contains(to) && !synthesized.contains(to))
        {
            return Err(loss("context handle already in use"));
        }
        let mut leaves = Vec::new();
        for (owner, from, to) in moves {
            let Some(ObjectType::ObjectContextData(mut leaf)) = read.objects.remove(&from) else {
                return Err(loss("duplicate context"));
            };
            let Some(ObjectType::Dictionary(dict)) = read.objects.get_mut(&owner) else {
                return Err(loss("lost context owner"));
            };
            for (_, value) in &mut dict.entries {
                *value = to;
            }
            leaf.handle = to;
            leaves.push((to, leaf));
        }
        for (h, leaf) in leaves {
            if read.get_entity(h).is_some()
                || read
                    .objects
                    .insert(h, ObjectType::ObjectContextData(leaf))
                    .is_some()
            {
                return Err(loss("context handle collision"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::objects::{Dictionary, ObjectContextData, ObjectContextKind};

    fn sample() -> (Storage, CadDocument, CadDocument) {
        let mut original = CadDocument::new();
        let manager = original.allocate_handle();
        let old = original.allocate_handle();
        let fresh = original.allocate_handle();
        let scale = original.allocate_handle();
        let mut read = original.clone();
        for (doc, handle) in [(&mut original, old), (&mut read, fresh)] {
            let mut dict = Dictionary::new();
            dict.handle = manager;
            dict.add_entry("*A1", handle);
            doc.objects.insert(manager, ObjectType::Dictionary(dict));
            let leaf = ObjectContextData {
                handle,
                owner_handle: manager,
                reactors: vec![manager],
                xdictionary_handle: None,
                class_version: 3,
                has_file_to_extension_dictionary: true,
                uses_legacy_mleader_context_base: false,
                is_default: true,
                scale,
                kind: ObjectContextKind::AnnotScale,
            };
            doc.objects
                .insert(handle, ObjectType::ObjectContextData(Box::new(leaf)));
        }
        let storage = Storage {
            doc: CadDocument::new(),
            leaves: vec![(manager, old)],
            ids: HashSet::new(),
            labels: HashSet::new(),
            _budget: crate::memory_budget::reserve_typed("context test", 0).unwrap(),
        };
        (storage, original, read)
    }

    #[test]
    fn only_the_generated_context_id_may_differ() {
        let (storage, expected, mut read) = sample();
        storage.align(&expected, &mut read).unwrap();
        assert_eq!(expected.objects, read.objects);
    }

    #[test]
    fn context_scale_changes_cannot_be_hidden_by_alignment() {
        let (storage, expected, mut read) = sample();
        let changed = read.allocate_handle();
        for object in read.objects.values_mut() {
            if let ObjectType::ObjectContextData(leaf) = object {
                leaf.scale = changed;
            }
        }
        assert!(storage.align(&expected, &mut read).is_err());
    }

    #[test]
    fn occupied_context_id_is_never_reassigned() {
        let (storage, expected, mut read) = sample();
        let (_, old) = storage.leaves[0];
        read.objects
            .insert(old, ObjectType::Dictionary(Dictionary::new()));
        assert!(storage.align(&expected, &mut read).is_err());
        assert!(matches!(
            read.objects.get(&old),
            Some(ObjectType::Dictionary(_))
        ));
    }

    #[test]
    fn edited_layer_cannot_be_replaced_by_the_stored_table() {
        let source = CadDocument::new();
        let mut working = source.clone();
        working.layers.get_mut("0").unwrap().is_plottable =
            !source.layers.get("0").unwrap().is_plottable;
        assert!(restore_layers(&mut working, &source, &source, &HashSet::new()).is_err());
    }
}
