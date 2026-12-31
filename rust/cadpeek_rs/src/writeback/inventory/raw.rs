//! Observe records before the document builder attaches children or recomposes annotations.
use acadrust::{
    io::dwg::{
        dwg_reader::DwgFileHeaderInfo,
        dwg_stream_readers::{
            handle_reader::read_handles,
            object_reader::{common::*, tables, DwgObjectReader},
        },
    },
    CadDocument, DwgReader, DxfError, DxfVersion, Handle,
};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
};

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
        // The owner field is the only link the document builder follows, so a
        // damaged one also strands the marker of a surviving sequence head.
        // While any head lacks its own SEQEND, a stray marker may be that
        // head's, and rewriting would rehandle it and drop its EED and reactors.
        if let Some((h, owner)) = self.orphan_ends.first_key_value() {
            if let Some(head) = doc.entities().find(|e| unterminated(e)) {
                return Err(format!(
                    "SEQEND {h:X} owner {owner:X} may belong to unterminated sequence {:X}",
                    head.common().handle.value()
                ));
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
    mut input: DwgReader<File>,
    doc: &CadDocument,
    removed: &[Handle],
    source: bool,
) -> Result<(), String> {
    let (header, map) = read_handle_map(&mut input, doc.version).map_err(describe)?;
    records_from(input, &header, doc.version, map)?.verify(doc, removed, source)
}

/// A sequence head the model holds without a SEQEND of its own. A DWG closes
/// every polyline, mesh and attributed INSERT with one.
fn unterminated(entity: &acadrust::EntityType) -> bool {
    use acadrust::EntityType as E;
    let end = match entity {
        E::Polyline2D(p) => p.seqend_handle,
        E::Polyline3D(p) => p.seqend_handle,
        E::PolyfaceMesh(m) => m.seqend_handle,
        E::PolygonMesh(m) => m.seqend_handle,
        E::Insert(i) if i.has_attributes() => i.seqend_handle,
        _ => return false,
    };
    end.is_none_or(|h| h.is_null())
}

type HandleMap = HashMap<u64, i64>;

/// The native handle map, rebased onto the objects section.
fn read_handle_map(
    input: &mut DwgReader<File>,
    version: DxfVersion,
) -> acadrust::Result<(DwgFileHeaderInfo, HandleMap)> {
    let header = input.read_file_header()?;
    if DxfVersion::parse(&header.version_string) != Some(version) {
        return Err(DxfError::InvalidHeader("native version changed".into()));
    }
    let mut map = read_handles(&input.get_section_buffer("AcDb:Handles", &header)?)?;
    for pos in map.values_mut() {
        *pos = pos
            .checked_sub(header.objects_base_offset)
            .ok_or_else(|| DxfError::Parse("invalid object offset".into()))?;
    }
    Ok((header, map))
}

fn records_from(
    mut input: DwgReader<File>,
    header: &DwgFileHeaderInfo,
    version: DxfVersion,
    map: HandleMap,
) -> Result<Records, String> {
    let bytes = input
        .get_section_buffer("AcDb:AcDbObjects", header)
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

    /// Native 3D polylines with their source model and each (owner, SEQEND) handle pair.
    fn polylines_source(
        dir: &std::path::Path,
        count: usize,
    ) -> (std::path::PathBuf, CadDocument, Vec<(u64, u64)>) {
        use acadrust::{entities::Polyline3D, DwgWriter, EntityType, Vector3};
        let src = dir.join("orphan.dwg");
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let owners = (0..count)
            .map(|_| {
                let line = Polyline3D::from_points(vec![Vector3::ZERO, Vector3::UNIT_Z]);
                doc.add_entity(EntityType::Polyline3D(line)).unwrap()
            })
            .collect::<Vec<_>>();
        std::fs::write(&src, DwgWriter::write_to_vec(&doc).unwrap()).unwrap();
        let loaded = DwgReader::from_file(&src).unwrap().read().unwrap();
        let pairs = owners
            .into_iter()
            .map(|owner| {
                let Some(EntityType::Polyline3D(p)) = loaded.get_entity(owner) else {
                    panic!("test polyline missing");
                };
                let end = p.seqend_handle.expect("native SEQEND").value();
                (owner.value(), end)
            })
            .collect();
        (src, loaded, pairs)
    }

    /// A native 3D polyline with its source model, owner handle and SEQEND handle.
    fn polyline_source(dir: &std::path::Path) -> (std::path::PathBuf, CadDocument, u64, u64) {
        let (src, loaded, pairs) = polylines_source(dir, 1);
        let (owner, end) = pairs[0];
        (src, loaded, owner, end)
    }

    /// Records read through a native handle map that lost `gone`, as in a damaged file.
    fn records_without(src: &std::path::Path, version: DxfVersion, gone: &[u64]) -> Records {
        let mut input = DwgReader::from_file(src).unwrap();
        let (header, mut map) = read_handle_map(&mut input, version).unwrap();
        for h in gone {
            assert!(map.remove(h).is_some(), "{h:X} not in the native map");
        }
        records_from(input, &header, version, map).unwrap()
    }

    #[test]
    fn ownerless_seqend_is_registered_residue_when_the_model_dropped_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, owner, end) = polyline_source(dir.path());
        assert!(records_without(&src, loaded.version, &[]).orphan_ends.is_empty());
        let mut dropped = loaded.clone();
        assert!(dropped.remove_entity(Handle::from(owner)).is_some());
        let records = records_without(&src, loaded.version, &[owner]);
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
        let err = records_without(&src, loaded.version, &[owner])
            .verify(&loaded, &[], true)
            .unwrap_err();
        assert_eq!(err, expected);
        // Encoder output never may carry an ownerless marker, even with no model owner.
        let mut dropped = loaded.clone();
        assert!(dropped.remove_entity(Handle::from(owner)).is_some());
        let records = records_without(&src, loaded.version, &[owner]);
        assert_eq!(records.verify(&dropped, &[], false).unwrap_err(), expected);
        // A marker missing from the map is a sequence mismatch, never residue.
        let unmarked = records_without(&src, loaded.version, &[end]);
        assert!(unmarked.orphan_ends.is_empty());
        assert!(unmarked.verify(&loaded, &[], true).is_err());
    }

    /// A head whose SEQEND the builder could not attach must not let a stray
    /// marker pass as residue: its owner field may be the damaged link.
    #[test]
    fn ownerless_seqend_is_refused_while_a_surviving_head_lacks_its_seqend() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, pairs) = polylines_source(dir.path(), 2);
        let [(gone, stray), (head, own)] = [pairs[0], pairs[1]];
        let mut model = loaded.clone();
        assert!(model.remove_entity(Handle::from(gone)).is_some());
        // Without the unterminated head the same stray marker is residue.
        records_without(&src, loaded.version, &[gone])
            .verify(&model, &[], true)
            .unwrap();
        let p = match model.get_entity_mut(Handle::from(head)) {
            Some(acadrust::EntityType::Polyline3D(p)) => p,
            _ => panic!("test polyline missing"),
        };
        p.seqend_handle = None;
        // The head's own marker is gone too, so its sequence alone compares None == None.
        let records = records_without(&src, loaded.version, &[gone, own]);
        assert_eq!(records.orphan_ends, BTreeMap::from([(stray, gone)]));
        assert!(records.polyline_ends.is_empty());
        assert_eq!(
            records.verify(&model, &[], true).unwrap_err(),
            format!("SEQEND {stray:X} owner {gone:X} may belong to unterminated sequence {head:X}")
        );
    }

    #[test]
    fn unterminated_covers_every_sequence_head_without_its_own_seqend() {
        use acadrust::{entities::Polyline3D, EntityType, Vector3};
        let mut line = Polyline3D::from_points(vec![Vector3::ZERO, Vector3::UNIT_Z]);
        assert!(unterminated(&EntityType::Polyline3D(line.clone())));
        line.seqend_handle = Some(Handle::NULL);
        assert!(unterminated(&EntityType::Polyline3D(line.clone())));
        line.seqend_handle = Some(Handle::from(0x2A_u64));
        assert!(!unterminated(&EntityType::Polyline3D(line)));
        // An INSERT without attributes carries no sequence at all.
        let insert = acadrust::entities::Insert::new("B", Vector3::ZERO);
        assert!(!insert.has_attributes());
        assert!(!unterminated(&EntityType::Insert(insert)));
    }
}
