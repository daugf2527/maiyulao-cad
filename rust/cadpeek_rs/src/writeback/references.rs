//! A perfectly faithful serialization of an already dangling link is still
//! a bad edit. Check incoming links on the original, not just the readback.
use acadrust::objects::{AssociativeData, AssociativeObject, ObjectType, SortEntitiesTable};
use acadrust::xdata::{ExtendedData, XDataValue};
use acadrust::{CadDocument, EntityType, Handle};
use std::collections::{BTreeSet, HashSet};

/// The outline that clips a viewport on a sheet. Without it the viewport shows the wrong area.
const VIEWPORT_CLIP: &str = "VIEWPORT clip boundary";

pub(crate) fn dependency(a: &AssociativeObject) -> Option<&acadrust::objects::AssocDependency> {
    match &a.data {
        AssociativeData::Dependency(d) => Some(d),
        AssociativeData::GeomDependency(d) => Some(&d.dependency),
        AssociativeData::ValueDependency(d) => Some(&d.dependency),
        _ => None,
    }
}

/// Traverse stored references, not proximity. A reactor is a notification
/// target; its semantic dependency, if any, points in the other direction.
pub(crate) fn visit_typed(
    doc: &CadDocument,
    deleted: &HashSet<Handle>,
    targets: &HashSet<Handle>,
    mut edge: impl FnMut(Handle, Handle, &str) -> Result<(), crate::CadError>,
) -> Result<(), crate::CadError> {
    let xdata = |owner,
                 data: &ExtendedData,
                 emit: &mut dyn FnMut(Handle, Handle, &str) -> Result<(), crate::CadError>| {
        for r in data.records() {
            for value in &r.values {
                if let XDataValue::Handle(h) = value {
                    emit(
                        owner,
                        *h,
                        if r.application_name == crate::drawing::PARAM_APP {
                            "parameter"
                        } else {
                            "XDATA"
                        },
                    )?;
                }
            }
        }
        Ok::<_, crate::CadError>(())
    };
    for e in doc.entities() {
        let c = e.common();
        let id = c.handle;
        if deleted.contains(&id) {
            continue;
        }
        if let EntityType::Hatch(h) = e {
            for p in &h.paths {
                for &to in &p.boundary_handles {
                    edge(id, to, "HATCH boundary")?;
                }
            }
        }
        if let EntityType::Viewport(v) = e {
            edge(id, v.clip_boundary_handle, VIEWPORT_CLIP)?;
        }
        if let EntityType::Leader(l) = e {
            edge(id, l.annotation_handle, "LEADER annotation")?;
        }
        for &to in &c.reactors {
            edge(id, to, "reactor")?;
        }
        if let Some(to) = c.xdictionary_handle {
            edge(id, to, "extension_dictionary")?;
        }
        xdata(id, &c.extended_data, &mut edge)?;
        if let Some(ins) = cad_kernel::as_insert(e) {
            if let Some(block) = crate::expander::resolve_insert_block(doc, ins) {
                edge(id, block.handle, "block_definition")?;
            }
            for attr in &ins.attributes {
                let a = &attr.common;
                edge(id, a.handle, "attribute")?;
                for &to in &a.reactors {
                    edge(a.handle, to, "reactor")?;
                }
                xdata(a.handle, &a.extended_data, &mut edge)?;
            }
        }
    }
    let mut targets: Vec<_> = targets.iter().copied().collect();
    targets.sort_unstable();
    for (id, obj) in crate::iter_object_entries_deterministic(doc) {
        match obj {
            ObjectType::Associative(a) => {
                crate::cache_version::check_cancelled_typed()?;
                for &h in &targets {
                    if a.references_handle(h) {
                        edge(id, h, &a.dxf_name)?;
                    }
                }
            }
            ObjectType::XRecord(r) => {
                if !r.entries_complete && !deleted.is_empty() {
                    return Err(crate::CadError::lossy_write_refused(format!(
                        "incomplete XRECORD {id}"
                    )));
                }
                for h in r
                    .entries
                    .iter()
                    .filter_map(|v| v.value.as_handle())
                    .chain(r.object_references.iter().map(|r| r.handle))
                    .chain(r.reactors.iter().copied())
                {
                    edge(id, h, "XRECORD")?;
                }
            }
            ObjectType::Dictionary(d) => {
                for h in d.values() {
                    edge(id, h, "dictionary")?;
                }
            }
            ObjectType::Group(g) => {
                for &h in &g.entities {
                    edge(id, h, "GROUP")?;
                }
            }
            ObjectType::SortEntitiesTable(t) => {
                for e in t.entries() {
                    edge(id, e.entity_handle, "draw order")?;
                }
            }
            _ => {}
        }
    }
    let mut objects: Vec<_> = doc.object_xdata.iter().collect();
    objects.sort_unstable_by_key(|(&id, _)| id);
    for (id, data) in objects {
        xdata(*id, data, &mut edge)?;
    }
    Ok(())
}

/// Take the entries of `deleted` off one draw order table.
fn remove_entries(table: &mut SortEntitiesTable, deleted: &BTreeSet<Handle>) {
    let mut changed = false;
    for &h in deleted {
        changed |= table.remove_entry(h).is_some();
    }
    if !changed {
        return;
    }
    // Drop the same entries (331 entity, 5 key) from the groups the table was read with. Once
    // those no longer match, the DXF writer gives every entity of the block a new key.
    if let Some(codes) = &mut table.raw_dxf_codes {
        let mut drop_key = false;
        codes.retain(|(code, value)| match code {
            331 => {
                drop_key = u64::from_str_radix(value.trim(), 16)
                    .is_ok_and(|h| deleted.contains(&Handle::new(h)));
                !drop_key
            }
            5 => !std::mem::take(&mut drop_key),
            _ => true,
        });
    }
}

/// Deleting an entity also deletes its place in the draw order. The other entries keep their
/// keys, so the order of the remaining entities does not change.
pub(crate) fn remove_draw_order_entries(doc: &mut CadDocument, deleted: &HashSet<Handle>) {
    if deleted.is_empty() {
        return;
    }
    // `remove_entry` moves the last entry into the gap: sort for a reproducible result.
    let deleted: BTreeSet<Handle> = deleted.iter().copied().collect();
    for obj in doc.objects.values_mut() {
        if let ObjectType::SortEntitiesTable(table) = obj {
            remove_entries(table, &deleted);
        }
    }
}

pub(crate) fn blocks_modification(doc: &CadDocument, owner: Handle, kind: &str) -> bool {
    kind == "HATCH boundary"
        || kind == VIEWPORT_CLIP
        || matches!(doc.objects.get(&owner), Some(ObjectType::Associative(_)))
}

/// Source links explicitly accounted for by a verified association edit.
/// A retired edge has an exact owner, target AND kind. A coincident XDATA
/// or other reference to the same pair must continue to block deletion.
pub(crate) struct VerifiedLinks<'a> {
    pub dimensions: &'a HashSet<(Handle, Handle)>,
    pub retired: &'a std::collections::HashMap<(Handle, Handle), &'static str>,
}

pub(crate) fn check_references_typed(
    doc: &CadDocument,
    deleted: &HashSet<Handle>,
    modified: &HashSet<Handle>,
    propagated_hatches: &HashSet<Handle>,
    links: VerifiedLinks<'_>,
) -> Result<(), crate::CadError> {
    if modified.is_empty() && deleted.is_empty() {
        return Ok(());
    }
    visit_typed(doc, deleted, modified, |owner, target, kind| {
        // `remove_draw_order_entries` takes deleted entities off these tables.
        if kind == "draw order" {
            return Ok(());
        }
        if links.retired.get(&(owner, target)).is_some_and(|&k| k == kind) {
            return Ok(());
        }
        let blocked_mod = modified.contains(&target)
            && blocks_modification(doc, owner, kind)
            && !links.dimensions.contains(&(owner, target))
            && !(kind == "HATCH boundary" && propagated_hatches.contains(&owner));
        if deleted.contains(&target) || blocked_mod {
            return Err(crate::CadError::lossy_write_refused(format!(
                "{kind} reference from {owner} to {target} would be invalidated"
            )));
        }
        Ok(())
    })
}

/// [`check_references_typed`] with no links exempted.
pub(crate) fn check_references(
    doc: &CadDocument,
    deleted: &HashSet<Handle>,
    modified: &HashSet<Handle>,
    propagated_hatches: &HashSet<Handle>,
) -> Result<(), crate::CadError> {
    check_references_typed(doc, deleted, modified, propagated_hatches, VerifiedLinks {
        dimensions: &HashSet::new(),
        retired: &Default::default(),
    })
}

pub(super) fn same_object(a: &ObjectType, b: &ObjectType) -> bool {
    let same = match (a, b) {
        (ObjectType::XRecord(x), ObjectType::XRecord(y)) => {
            x.owner == y.owner
                && x.reactors == y.reactors
                && x.xdictionary_handle == y.xdictionary_handle
                && x.cloning_flags == y.cloning_flags
                && x.entries_complete
                && y.entries_complete
                && x.entries == y.entries
                // DXF reconstructs a reference stream from the typed entries;
                // DWG can store the same links in a separate handle vector.
                && x.get_references() == y.get_references()
        }
        (ObjectType::Group(x), ObjectType::Group(y)) => {
            x.owner == y.owner
                && x.unnamed == y.unnamed
                && (x.unnamed || x.name == y.name)
                && x.description == y.description
                && x.entities == y.entities
                && x.selectable == y.selectable
        }
        (ObjectType::SortEntitiesTable(x), ObjectType::SortEntitiesTable(y)) => {
            x.owner_handle == y.owner_handle && x.block_owner_handle == y.block_owner_handle
        }
        (ObjectType::Dictionary(x), ObjectType::Dictionary(y)) => {
            // Writers may add standard dictionaries, but must not redirect
            // an existing named record or drop an extension dictionary entry.
            x.owner == y.owner
                && x.hard_owner == y.hard_owner
                && x.entries.iter().all(|(k, v)| y.get(k) == Some(*v))
        }
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    };
    if !same && crate::cad_trace::is_enabled() {
        let fields = match (a, b) {
            (ObjectType::XRecord(x), ObjectType::XRecord(y)) => serde_json::json!({
                "xrecord":x.handle.value(),"owner":x.owner!=y.owner,"reactors":x.reactors!=y.reactors,
                "dictionary":x.xdictionary_handle!=y.xdictionary_handle,"flags":x.cloning_flags!=y.cloning_flags,
                "complete":[x.entries_complete,y.entries_complete],"entries":x.entries!=y.entries,
                "references":[x.object_references.len(),y.object_references.len()],
                "codes":x.entries.iter().zip(&y.entries).filter(|(a,b)|a!=b).take(4).map(|(a,b)|[a.code,b.code]).collect::<Vec<_>>() }),
            (ObjectType::Dictionary(x), ObjectType::Dictionary(y)) => serde_json::json!({
                "dictionary":x.handle.value(),"owner":x.owner!=y.owner,"hard":x.hard_owner!=y.hard_owner,
                "entries":x.entries.iter().filter(|(k,v)| y.get(k)!=Some(*v)).count()}),
            (ObjectType::Group(_), ObjectType::Group(_)) => serde_json::json!("group"),
            (ObjectType::SortEntitiesTable(_), ObjectType::SortEntitiesTable(_)) => {
                serde_json::json!("draw_order")
            }
            _ => serde_json::json!("type"),
        };
        crate::cad_trace!("writeback.object_change","fields"=>fields);
    }
    same
}

pub(super) fn same_recompose_record(
    expected: &CadDocument,
    actual: &CadDocument,
    handle: Handle,
    obj: &ObjectType,
    saved: &ObjectType,
) -> bool {
    use acadrust::objects::{XRecord, XRecordValue};
    let Some(expected_rec) = expected
        .named_objects_dictionary()
        .and_then(|d| d.get("ACDB_RECOMPOSE_DATA"))
    else {
        return false;
    };
    if handle != expected_rec || actual.dwg_source_version.is_some() {
        return false;
    }
    let (ObjectType::XRecord(x), ObjectType::XRecord(y)) = (obj, saved) else {
        return false;
    };
    if x.owner != y.owner
        || x.reactors != y.reactors
        || x.xdictionary_handle != y.xdictionary_handle
        || x.cloning_flags != y.cloning_flags
        || !x.entries_complete
        || !y.entries_complete
    {
        return false;
    }
    let parse_handles = |rec: &XRecord| -> Option<Vec<Handle>> {
        let (first, rest) = rec.entries.split_first()?;
        if first.code != 90 || !matches!(first.value, XRecordValue::Int32(1)) {
            return None;
        }
        rest.iter()
            .map(|e| match (e.code, &e.value) {
                (330, XRecordValue::Handle(h)) => Some(*h),
                _ => None,
            })
            .collect()
    };
    let (Some(exp_handles), Some(act_handles)) = (parse_handles(x), parse_handles(y)) else {
        return false;
    };
    let kept_ok = exp_handles.iter().all(|h| {
        let still_alive = expected.objects.contains_key(h) || expected.get_entity(*h).is_some();
        !still_alive || act_handles.contains(h)
    });
    let added_ok = act_handles.iter().all(|h| {
        exp_handles.contains(h)
            || matches!(actual.get_entity(*h), Some(EntityType::Table(_)))
            || matches!(actual.objects.get(h), Some(ObjectType::TableStyle(_)))
    });
    kept_ok && added_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CadError;
    use acadrust::entities::{BoundaryPath, Hatch, Line};
    use acadrust::objects::XRecord;
    use cad_runtime::error_classify::CadErrorCode;

    fn hatch_on_line() -> (CadDocument, Handle, Handle) {
        let mut doc = CadDocument::new();
        let line = doc.add_entity(EntityType::Line(Line::new())).unwrap();
        let mut path = BoundaryPath::new();
        path.boundary_handles.push(line);
        let mut hatch = Hatch::new();
        hatch.paths.push(path);
        let hatch = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
        (doc, hatch, line)
    }

    #[test]
    fn deleting_a_hatch_boundary_is_refused_with_both_handles() {
        let (doc, hatch, line) = hatch_on_line();
        let none = HashSet::new();
        let e = check_references(&doc, &[line].into(), &none, &none).unwrap_err();
        assert_eq!(e.code(), CadErrorCode::LossyWriteRefused);
        // The web editor reads the handles from this sentence.
        assert_eq!(
            e.to_string(),
            format!(
                "LOSSY_WRITE_REFUSED: HATCH boundary reference from 0x{:X} to 0x{:X} would be invalidated",
                hatch.value(),
                line.value()
            )
        );
        assert!(check_references(&doc, &[hatch, line].into(), &none, &none).is_ok());
    }

    #[test]
    fn visit_returns_the_callback_error_unchanged() {
        let (doc, ..) = hatch_on_line();
        let none = HashSet::new();
        let stop = CadError::invalid_args("LOSSY_WRITE_REFUSED is not the class of this text");
        let e = visit_typed(&doc, &HashSet::new(), &none, |_, _, _| Err(stop.clone())).unwrap_err();
        assert_eq!(e, stop);
    }

    #[test]
    fn a_deletion_needs_complete_xrecords() {
        let (mut doc, hatch, _) = hatch_on_line();
        let mut record = XRecord::new();
        record.handle = doc.allocate_handle();
        record.entries_complete = false;
        let id = record.handle;
        doc.objects.insert(id, ObjectType::XRecord(record));
        let none = HashSet::new();
        assert!(check_references(&doc, &none, &[hatch].into(), &none).is_ok());
        let e = check_references(&doc, &[hatch].into(), &none, &none).unwrap_err();
        assert_eq!(e.code(), CadErrorCode::LossyWriteRefused);
        assert_eq!(e.message(), format!("incomplete XRECORD 0x{:X}", id.value()));
    }
}
