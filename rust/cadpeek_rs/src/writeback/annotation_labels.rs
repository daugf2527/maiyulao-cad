//! An AC1021 annotation may have one direct on-disk representation.
//! The dictionary is only a candidate. Staging must also find that same
//! handle on a consumed scale layer and prove the context was synthesized.
use acadrust::{
    entities::Dimension,
    objects::{ObjectContextKind, ObjectType},
    CadDocument, DxfVersion, EntityType, Handle,
};

fn child(doc: &CadDocument, owner: Handle, id: Handle, key: &str) -> Option<Handle> {
    let ObjectType::Dictionary(dict) = doc.objects.get(&id)? else {
        return None;
    };
    let [(name, child)] = dict.entries.as_slice() else {
        return None;
    };
    (dict.handle == id
        && dict.owner == owner
        && dict.reactors.is_empty()
        && dict.xdictionary_handle.is_none()
        && key == name)
        .then_some(*child)
}

pub(crate) fn single_scale_label(doc: &CadDocument, entity: &EntityType) -> Option<Handle> {
    let c = entity.common();
    if doc.version != DxfVersion::AC1021
        || doc.dwg_source_version != Some(doc.version)
        || doc.recomposed_layer_handles().is_empty()
        || c.owner_handle != doc.block_records.get("*Model_Space")?.handle
        || doc.layers.get(&c.layer)?.is_locked()
        || !c.reactors.is_empty()
    {
        return None;
    }
    let root = c.xdictionary_handle?;
    let manager = child(doc, c.handle, root, "AcDbContextDataManager")?;
    let scales = child(doc, root, manager, "ACDB_ANNOTATIONSCALES")?;
    let id = child(doc, manager, scales, "*A1")?;
    let ObjectType::ObjectContextData(leaf) = doc.objects.get(&id)? else {
        return None;
    };
    if leaf.handle != id
        || leaf.owner_handle != scales
        || leaf.reactors != [scales]
        || leaf.xdictionary_handle.is_some()
        || !leaf.is_default
        || !matches!(doc.objects.get(&leaf.scale), Some(ObjectType::Scale(s)) if s.handle == leaf.scale)
    {
        return None;
    }
    match (entity, &leaf.kind) {
        (EntityType::MText(t), ObjectContextKind::MText(_))
            if t.is_annotative && !t.value.contains("%<") =>
        {
            Some(id)
        }
        (EntityType::Dimension(d), ObjectContextKind::Dim(ctx))
            if matches!(d.as_ref(), Dimension::Linear(_))
                && doc.block_records.get(&d.base().block_name)?.handle == ctx.block =>
        {
            Some(id)
        }
        _ => None,
    }
}

/// A second entity can point at the same extension dictionary without
/// being its owner. Also check context blocks outside the active scale.
pub(super) fn exclusive(doc: &CadDocument, labels: &std::collections::HashSet<Handle>) -> bool {
    use std::collections::HashMap;
    if labels.is_empty() {
        return true;
    }
    let mut roots = HashMap::new();
    let mut blocks = HashMap::new();
    for &id in labels {
        let Some(entity) = doc.get_entity(id) else {
            return false;
        };
        let Some(leaf) = single_scale_label(doc, entity) else {
            return false;
        };
        roots.insert(entity.common().xdictionary_handle, id);
        if let Some(ObjectType::ObjectContextData(data)) = doc.objects.get(&leaf) {
            if let ObjectContextKind::Dim(ctx) = &data.kind {
                blocks.insert(ctx.block, leaf);
            }
        }
    }
    doc.entities().all(|entity| {
        let c = entity.common();
        roots
            .get(&c.xdictionary_handle)
            .is_none_or(|&owner| owner == c.handle)
    }) && doc.objects.iter().all(|(id, obj)| {
        if let ObjectType::ObjectContextData(data) = obj {
            if let ObjectContextKind::Dim(ctx) = &data.kind {
                return blocks.get(&ctx.block).is_none_or(|leaf| leaf == id);
            }
        }
        true
    })
}

/// Replay only the content change, retaining the original storage layer and
/// raw EED. A retained raw entity record would silently write the old label.
pub(super) fn project(before: &EntityType, after: &EntityType, stored: &mut EntityType) -> bool {
    let mut expected = before.clone();
    match (&mut expected, after, &mut *stored) {
        (EntityType::MText(a), EntityType::MText(b), EntityType::MText(raw))
            if a.value == raw.value && !b.value.contains("%<") =>
        {
            a.value.clone_from(&b.value);
            raw.value.clone_from(&b.value);
        }
        (EntityType::Dimension(a), EntityType::Dimension(b), EntityType::Dimension(raw))
            if matches!(raw.as_ref(), Dimension::Linear(_))
                && a.base().block_name == raw.base().block_name
                && a.base().text_override() == raw.base().text_override() =>
        {
            let Some(value) = b.base().text_override() else {
                return false;
            };
            a.base_mut().set_text_override(Some(value.to_owned()));
            raw.base_mut().set_text_override(Some(value.to_owned()));
        }
        _ => return false,
    }
    expected.common_mut().raw_record = None;
    stored.common_mut().raw_record = None;
    &expected == after
}

/// A value-only edit can reuse native context geometry. Require one
/// unshared dictionary chain, one default and one leaf per real scale.
/// Dimension contexts also need private, distinct display blocks.
pub(crate) fn context_blocks(doc: &CadDocument, entity: &EntityType) -> Option<Vec<Handle>> {
    use std::collections::HashSet;
    let c = entity.common();
    let root = c.xdictionary_handle?;
    if doc.version < DxfVersion::AC1021
        || doc.dwg_source_version != Some(doc.version)
        || c.owner_handle != doc.block_records.get("*Model_Space")?.handle
        || doc.layers.get(&c.layer)?.is_locked()
        || !c.reactors.is_empty()
        || c.extended_data.get_record("AcadAnnotative").is_none()
        || doc
            .entities()
            .any(|e| e.common().handle != c.handle && e.common().xdictionary_handle == Some(root))
    {
        return None;
    }
    let manager = child(doc, c.handle, root, "AcDbContextDataManager")?;
    let scales = child(doc, root, manager, "ACDB_ANNOTATIONSCALES")?;
    let ObjectType::Dictionary(dict) = doc.objects.get(&scales)? else {
        return None;
    };
    if dict.handle != scales
        || dict.owner != manager
        || !dict.reactors.is_empty()
        || dict.xdictionary_handle.is_some()
        || dict.entries.len() < 2
    {
        return None;
    }
    let mut seen = HashSet::new();
    let mut blocks = Vec::new();
    let mut defaults = 0;
    for (name, id) in &dict.entries {
        let ObjectType::ObjectContextData(leaf) = doc.objects.get(id)? else {
            return None;
        };
        if leaf.handle != *id
            || leaf.owner_handle != scales
            || leaf.reactors != [scales]
            || leaf.xdictionary_handle.is_some()
            || !seen.insert(leaf.scale)
            || dict.get(name) != Some(*id)
            || !matches!(doc.objects.get(&leaf.scale), Some(ObjectType::Scale(s)) if s.handle == leaf.scale)
        {
            return None;
        }
        defaults += usize::from(leaf.is_default);
        match (entity, &leaf.kind) {
            (EntityType::Text(t), ObjectContextKind::Text { .. }) if !t.value.contains("%<") => {}
            (EntityType::Dimension(d), ObjectContextKind::Dim(ctx)) => {
                if ctx.block.is_null()
                    || blocks.contains(&ctx.block)
                    || (leaf.is_default
                        && doc.block_records.get(&d.base().block_name)?.handle != ctx.block)
                {
                    return None;
                }
                blocks.push(ctx.block);
            }
            _ => return None,
        }
    }
    if defaults != 1
        || doc.objects.values().any(|obj| {
            matches!(obj, ObjectType::ObjectContextData(leaf)
            if matches!(&leaf.kind, ObjectContextKind::Dim(ctx) if blocks.contains(&ctx.block))
                && leaf.owner_handle != scales)
        })
    {
        return None;
    }
    Some(blocks)
}

/// Native contexts are reused for multi-scale labels. New generated
/// identities are handled separately by the single-scale storage path.
pub(crate) fn verify_contexts(
    original: &CadDocument,
    saved: &CadDocument,
    edited: &std::collections::HashSet<Handle>,
) -> Result<(), crate::CadError> {
    for &id in edited {
        let Some(before) = original.get_entity(id) else {
            continue;
        };
        let Some(blocks) = context_blocks(original, before) else {
            continue;
        };
        let fail =
            || crate::CadError::lossy_write_refused(format!("annotation context changed at {id}"));
        let after = saved.get_entity(id).ok_or_else(fail)?;
        if context_blocks(saved, after).as_ref() != Some(&blocks) {
            return Err(fail());
        }
        let root = before.common().xdictionary_handle.ok_or_else(fail)?;
        let manager = child(original, id, root, "AcDbContextDataManager").ok_or_else(fail)?;
        let scales = child(original, root, manager, "ACDB_ANNOTATIONSCALES").ok_or_else(fail)?;
        let Some(ObjectType::Dictionary(dict)) = original.objects.get(&scales) else {
            return Err(fail());
        };
        for (_, h) in &dict.entries {
            let Some(ObjectType::ObjectContextData(ctx)) = original.objects.get(h) else {
                return Err(fail());
            };
            if saved.objects.get(h) != original.objects.get(h)
                || saved.objects.get(&ctx.scale) != original.objects.get(&ctx.scale)
            {
                return Err(fail());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::DwgReader;

    fn drawing() -> CadDocument {
        DwgReader::from_file(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg"
        ))
        .unwrap()
        .read()
        .unwrap()
    }

    #[test]
    fn only_the_owned_single_context_is_eligible() {
        let mut doc = drawing();
        let text = doc.get_entity_arc(Handle::new(0xc25)).unwrap();
        let leaf = single_scale_label(&doc, &text).unwrap();
        let scales = doc.object_owner(leaf).unwrap();
        let Some(ObjectType::Dictionary(dict)) = doc.objects.get_mut(&scales) else {
            panic!("missing context dictionary")
        };
        dict.add_entry("*A2", Handle::NULL);
        assert!(single_scale_label(&doc, &text).is_none());
        let Some(ObjectType::Dictionary(dict)) = doc.objects.get_mut(&scales) else {
            panic!("missing context dictionary")
        };
        dict.entries.pop();
        dict.owner = Handle::NULL;
        assert!(single_scale_label(&doc, &text).is_none());
    }

    #[test]
    fn a_second_reference_to_the_extension_dictionary_blocks_edits() {
        let mut doc = drawing();
        let text = Handle::new(0xc25);
        let labels = [text].into_iter().collect();
        assert!(exclusive(&doc, &labels));
        let root = doc.get_entity(text).unwrap().common().xdictionary_handle;
        doc.get_entity_mut(Handle::new(0x977))
            .unwrap()
            .common_mut()
            .xdictionary_handle = root;
        assert!(!exclusive(&doc, &labels));
    }

    #[test]
    fn a_label_edit_cannot_smuggle_geometry_changes() {
        let doc = drawing();
        let before = doc.get_entity(Handle::new(0xc25)).unwrap();
        let mut after = before.clone();
        let EntityType::MText(m) = &mut after else {
            panic!("expected MTEXT")
        };
        m.value = "Revision".to_owned();
        m.insertion_point.x += 1.;
        assert!(!project(before, &after, &mut before.clone()));
    }
}
