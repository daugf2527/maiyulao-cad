//! Observe records before the document builder attaches children or recomposes annotations.
use acadrust::{
    io::dwg::dwg_stream_readers::{
        handle_reader::read_handles,
        object_reader::{common::*, tables, DwgObjectReader},
    },
    CadDocument, DwgReader, DxfVersion, Handle,
};
use std::{collections::BTreeMap, fs::File};

#[derive(Default)]
struct Records {
    order: Option<Vec<u64>>,
    layers: BTreeMap<u64, String>,
    linetypes: BTreeMap<u64, String>,
    ends: BTreeMap<u64, u64>,
    polyline_ends: BTreeMap<u64, u64>,
    attributes: BTreeMap<u64, u64>,
    /// SEQEND handle to an owner handle that `AcDb:Handles` does not list.
    orphan_ends: BTreeMap<u64, u64>,
}

fn locate(reader: &DwgObjectReader, h: u64) -> Option<usize> {
    reader.offset_for(h).and_then(|p| usize::try_from(p).ok())
}

fn describe(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Records {
    fn collect(&mut self, reader: &DwgObjectReader, h: u64) -> Result<(), String> {
        let pos = locate(reader, h)
            .ok_or_else(|| format!("missing record at {h:X}"))?;
        let kind = reader.type_code_at(pos).map_err(describe)?;
        if !matches!(
            kind,
            OBJ_LAYER_CONTROL | OBJ_LAYER | OBJ_LTYPE | OBJ_ATTRIB | OBJ_SEQEND
        ) {
            return Ok(());
        }
        let (_, mut bits) = reader.read_record_at(pos).map_err(describe)?;
        let id = if matches!(kind, OBJ_LAYER_CONTROL | OBJ_LAYER | OBJ_LTYPE) {
            let data = reader.read_common_non_entity_data(&mut bits, kind);
            if kind == OBJ_LAYER_CONTROL {
                let order = tables::read_table_control(&mut bits).entry_handles;
                if self.order.replace(order).is_some() {
                    return Err("multiple LAYER_CONTROL records".into());
                }
            } else if kind == OBJ_LTYPE {
                let lt = tables::read_linetype(&mut bits, reader.version());
                self.linetypes.insert(h, lt.name);
            } else {
                let layer = tables::read_layer(&mut bits, reader.version(), reader.dxf_version());
                self.layers.insert(h, layer.name);
            }
            data.common.handle
        } else {
            let data = reader.read_common_entity_data(&mut bits, kind);
            let owner = data.owner_handle;
            if kind == OBJ_ATTRIB {
                self.attributes.insert(h, owner);
            } else if let Some(pos) = locate(reader, owner) {
                let parent = reader.type_code_at(pos).map_err(describe)?;
                if matches!(parent, OBJ_POLYLINE_3D | OBJ_POLYLINE_MESH)
                    && self.polyline_ends.insert(owner, h).is_some()
                {
                    return Err(format!("multiple SEQENDs on polyline or mesh {owner:X}"));
                }
                if matches!(parent, OBJ_INSERT | OBJ_MINSERT)
                    && self.ends.insert(owner, h).is_some()
                {
                    return Err(format!("multiple SEQENDs on INSERT {owner:X}"));
                }
            } else {
                // The document builder attaches this marker to nothing and drops it.
                self.orphan_ends.insert(h, owner);
            }
            data.common.handle
        };
        bits.check_error().map_err(describe)?;
        if id != h {
            return Err(format!("handle {h:X} resolves to {id:X}"));
        }
        Ok(())
    }

    fn verify(mut self, doc: &CadDocument, removed: &[Handle], source: bool) -> Result<(), String> {
        verify_linetypes(self.linetypes, doc)?;
        let order = self.order.ok_or("missing LAYER_CONTROL")?;
        let mut removed = removed.iter().peekable();
        let mut layers = doc.layers.iter();
        for h in order.into_iter().filter(|h| *h != 0) {
            let name = self
                .layers
                .remove(&h)
                .ok_or_else(|| format!("missing LAYER {h:X}"))?;
            if removed.next_if(|id| id.value() == h).is_some() {
                continue;
            }
            if !layers
                .next()
                .is_some_and(|l| l.handle.value() == h && l.name == name)
            {
                return Err(format!("LAYER_CONTROL mismatch at {h:X}"));
            }
        }
        if layers.next().is_some() || !self.layers.is_empty() || removed.next().is_some() {
            return Err("LAYER inventory mismatch".into());
        }
        // An ownerless SEQEND in the source never reached the model, so rewriting
        // without it loses nothing. One the model can still attach to, or one
        // the encoder emitted, is a broken sequence rather than residue.
        for (h, owner) in &self.orphan_ends {
            let id = Handle::from(*owner);
            if !source || doc.get_entity(id).is_some() || doc.objects.contains_key(&id) {
                return Err(format!("SEQEND {h:X} owner {owner:X} absent from handle map"));
            }
        }
        for entity in doc.entities() {
            let marker = match entity {
                acadrust::EntityType::Polyline3D(p) => p.seqend_handle,
                acadrust::EntityType::PolygonMesh(m) => m.seqend_handle,
                _ => continue,
            };
            let owner = entity.common().handle.value();
            let end = self.polyline_ends.remove(&owner);
            let expected = marker.filter(|h| !h.is_null()).map(|h| h.value());
            // Only a new sequence without an assigned handle can acquire one at staging.
            let matches = if source || expected.is_some() {
                end == expected
            } else {
                end.is_some()
            };
            if !matches {
                return Err(format!(
                    "SEQEND mismatch on polyline or mesh {owner:X}: raw {end:?}, model {expected:?}"
                ));
            }
        }
        if let Some((owner, h)) = self.polyline_ends.first_key_value() {
            return Err(format!(
                "unaccounted SEQEND {h:X} on polyline or mesh {owner:X}"
            ));
        }
        // The encoder may allocate new child handles only where the
        // caller supplied none. Preserve every explicit child identity.
        let mut generated = BTreeMap::<u64, usize>::new();
        for i in doc.entities().filter_map(cad_kernel::as_insert) {
            let owner = i.common.handle.value();
            let end = self.ends.remove(&owner);
            let expected = i.seqend_handle.filter(|h| !h.is_null()).map(|h| h.value());
            if expected.map_or_else(|| end.is_some() != i.has_attributes(), |h| end != Some(h)) {
                return Err(format!(
                    "SEQEND mismatch on INSERT {owner:X}: raw {end:?}, model {expected:?}"
                ));
            }
            for att in &i.attributes {
                let h = att.common.handle.value();
                if att.common.handle.is_null() {
                    *generated.entry(owner).or_default() += 1;
                } else if self.attributes.remove(&h) != Some(owner) {
                    return Err(format!("ATTRIB owner mismatch at {h:X}"));
                }
            }
        }
        if let Some((owner, h)) = self.ends.first_key_value() {
            return Err(format!("unaccounted SEQEND {h:X} on INSERT {owner:X}"));
        }
        for (h, owner) in self.attributes {
            let Some(n) = generated.get_mut(&owner).filter(|n| **n > 0) else {
                return Err(format!("unaccounted ATTRIB {h:X} owned by {owner:X}"));
            };
            *n -= 1;
        }
        if generated.values().any(|n| *n != 0) {
            return Err("missing generated ATTRIB".into());
        }
        Ok(())
    }
}

pub(super) fn verify(
    input: DwgReader<File>,
    doc: &CadDocument,
    removed: &[Handle],
    source: bool,
) -> Result<(), String> {
    read_records(input, doc.version, |_| true)?
        .verify(doc, removed, source)
}

/// `keep` filters the native handle map; tests use it to model a damaged map.
fn read_records(
    mut input: DwgReader<File>,
    version: DxfVersion,
    keep: impl Fn(u64) -> bool,
) -> Result<Records, String> {
    let header = input.read_file_header().map_err(describe)?;
    if DxfVersion::parse(&header.version_string) != Some(version) {
        return Err("native version changed".into());
    }
    let mut map = read_handles(
        &input
            .get_section_buffer("AcDb:Handles", &header)
            .map_err(describe)?,
    )
    .map_err(describe)?;
    map.retain(|h, _| keep(*h));
    for pos in map.values_mut() {
        *pos = pos
            .checked_sub(header.objects_base_offset)
            .ok_or("invalid object offset")?;
    }
    let bytes = input
        .get_section_buffer("AcDb:AcDbObjects", &header)
        .map_err(describe)?;
    let reader = DwgObjectReader::with_encoding(
        bytes,
        version,
        map,
        acadrust::io::dxf::code_page::encoding_from_dwg_code_page(header.code_page),
    )
    .map_err(describe)?;
    let mut records = Records::default();
    for h in reader.handles() {
        records.collect(&reader, h)?;
    }
    Ok(records)
}

// A name lookup hides distinct legacy records sharing the same display name.
fn verify_linetypes(mut records: BTreeMap<u64, String>, doc: &CadDocument) -> Result<(), String> {
    for lt in doc.line_types.iter() {
        let h = lt.handle.value();
        if records.remove(&h).as_ref() != Some(&lt.name) {
            return Err(format!("LTYPE identity mismatch at {h:X}"));
        }
    }
    if let Some((h, _)) = records.first_key_value() {
        return Err(format!("unaccounted LTYPE {h:X}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linetype_identity_requires_both_handle_and_name() {
        let mut doc = CadDocument::new();
        let mut rows = doc
            .line_types
            .iter()
            .map(|lt| (lt.handle.value(), lt.name.clone()))
            .collect::<BTreeMap<_, _>>();
        assert!(verify_linetypes(rows.clone(), &doc).is_ok());
        let mut extra = doc.line_types.get("Continuous").unwrap().clone();
        extra.handle = doc.allocate_handle();
        let id = extra.handle.value();
        rows.insert(id, extra.name.clone());
        assert!(verify_linetypes(rows.clone(), &doc).is_err());
        doc.line_types.add_allow_duplicate(extra);
        assert!(verify_linetypes(rows.clone(), &doc).is_ok());
        let name = rows.remove(&id).unwrap();
        rows.insert(doc.allocate_handle().value(), name);
        assert!(verify_linetypes(rows, &doc).is_err());
    }

    /// A native 3D polyline with its source model, owner handle and SEQEND handle.
    fn polyline_source(dir: &std::path::Path) -> (std::path::PathBuf, CadDocument, u64, u64) {
        use acadrust::{entities::Polyline3D, DwgWriter, EntityType, Vector3};
        let src = dir.join("orphan.dwg");
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let line = Polyline3D::from_points(vec![Vector3::ZERO, Vector3::UNIT_Z]);
        let owner = doc.add_entity(EntityType::Polyline3D(line)).unwrap();
        std::fs::write(&src, DwgWriter::write_to_vec(&doc).unwrap()).unwrap();
        let loaded = DwgReader::from_file(&src).unwrap().read().unwrap();
        let Some(EntityType::Polyline3D(p)) = loaded.get_entity(owner) else {
            panic!("test polyline missing");
        };
        let end = p.seqend_handle.expect("native SEQEND").value();
        (src, loaded, owner.value(), end)
    }

    fn records_without(src: &std::path::Path, version: DxfVersion, gone: u64) -> Records {
        let input = DwgReader::from_file(src).unwrap();
        read_records(input, version, |h| h != gone).unwrap()
    }

    #[test]
    fn ownerless_seqend_is_registered_residue_when_the_model_dropped_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, owner, end) = polyline_source(dir.path());
        let intact = read_records(DwgReader::from_file(&src).unwrap(), loaded.version, |_| true);
        assert!(intact.unwrap().orphan_ends.is_empty());
        let mut dropped = loaded.clone();
        assert!(dropped.remove_entity(Handle::from(owner)).is_some());
        let records = records_without(&src, loaded.version, owner);
        assert_eq!(records.orphan_ends, BTreeMap::from([(end, owner)]));
        assert!(records.polyline_ends.is_empty());
        records.verify(&dropped, &[], true).unwrap();
    }

    #[test]
    fn ownerless_seqend_names_both_handles_when_it_is_a_real_loss() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, owner, end) = polyline_source(dir.path());
        let expected = format!("SEQEND {end:X} owner {owner:X} absent from handle map");
        // The model still holds the owner, so the native sequence is broken.
        let err = records_without(&src, loaded.version, owner)
            .verify(&loaded, &[], true)
            .unwrap_err();
        assert_eq!(err, expected);
        // Encoder output never may carry an ownerless marker, even with no model owner.
        let mut dropped = loaded.clone();
        assert!(dropped.remove_entity(Handle::from(owner)).is_some());
        let records = records_without(&src, loaded.version, owner);
        assert_eq!(records.verify(&dropped, &[], false).unwrap_err(), expected);
        // A marker missing from the map is a sequence mismatch, never residue.
        let unmarked = records_without(&src, loaded.version, end);
        assert!(unmarked.orphan_ends.is_empty());
        assert!(unmarked.verify(&loaded, &[], true).is_err());
    }
}
