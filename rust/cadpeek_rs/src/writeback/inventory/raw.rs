//! Observe records before the document builder attaches children or recomposes annotations.
use crate::CadError;
use acadrust::{
    io::dwg::{
        dwg_reader::DwgFileHeaderInfo,
        dwg_stream_readers::{
            handle_reader::read_handles,
            object_reader::{common::*, tables, DwgObjectReader, EntityCommonData},
        },
    },
    CadDocument, DwgReader, DxfError, DxfVersion, Handle,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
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
    /// Ownerless SEQEND handle to the data it carries beyond its sequence role.
    orphan_payload: BTreeMap<u64, &'static str>,
    /// Owner missing from `AcDb:Handles` to the lowest VERTEX record still naming it.
    orphan_vertices: BTreeMap<u64, u64>,
}

fn locate(reader: &DwgObjectReader, h: u64) -> Option<usize> {
    reader.offset_for(h).and_then(|p| usize::try_from(p).ok())
}

fn describe(e: impl std::fmt::Display) -> CadError {
    CadError::lossy_write_refused(e.to_string())
}

/// What a SEQEND carries beyond closing its sequence. The builder drops an
/// ownerless marker whole, so any of these would vanish with it.
fn payload(data: &EntityCommonData) -> Option<&'static str> {
    if !data.common.eed_raw.is_empty() {
        Some("EED")
    } else if !data.reactors.is_empty() {
        Some("reactors")
    } else if data.xdictionary_handle.is_some_and(|h| h != 0) {
        Some("an extension dictionary")
    } else if data.has_graphic || data.graphic_data.as_ref().is_some_and(|g| !g.is_empty()) {
        Some("graphic data")
    } else {
        None
    }
}

const VERTEX_KINDS: [i16; 5] = [
    OBJ_VERTEX_2D,
    OBJ_VERTEX_3D,
    OBJ_VERTEX_MESH,
    OBJ_VERTEX_PFACE,
    OBJ_VERTEX_PFACE_FACE,
];

impl Records {
    fn collect(&mut self, reader: &DwgObjectReader, h: u64) -> Result<(), CadError> {
        let pos = locate(reader, h)
            .ok_or_else(|| CadError::lossy_write_refused(format!("missing record at {h:X}")))?;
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
                    return Err(CadError::lossy_write_refused(
                        "multiple LAYER_CONTROL records",
                    ));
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
                    return Err(CadError::lossy_write_refused(format!(
                        "multiple SEQENDs on polyline or mesh {owner:X}"
                    )));
                }
                if matches!(parent, OBJ_INSERT | OBJ_MINSERT)
                    && self.ends.insert(owner, h).is_some()
                {
                    return Err(CadError::lossy_write_refused(format!(
                        "multiple SEQENDs on INSERT {owner:X}"
                    )));
                }
            } else {
                // The document builder attaches this marker to nothing and drops it.
                self.orphan_ends.insert(h, owner);
                if let Some(what) = payload(&data) {
                    self.orphan_payload.insert(h, what);
                }
            }
            data.common.handle
        };
        bits.check_error().map_err(describe)?;
        if id != h {
            return Err(CadError::lossy_write_refused(format!(
                "handle {h:X} resolves to {id:X}"
            )));
        }
        Ok(())
    }

    /// Note a VERTEX that names the missing owner of an ownerless SEQEND. The
    /// builder drops such a vertex with the marker, so the sequence is no residue.
    fn collect_orphan_vertex(
        &mut self,
        reader: &DwgObjectReader,
        h: u64,
        owners: &BTreeSet<u64>,
    ) -> Result<(), CadError> {
        let Some(pos) = locate(reader, h) else {
            return Ok(());
        };
        let kind = reader.type_code_at(pos).map_err(describe)?;
        if !VERTEX_KINDS.contains(&kind) {
            return Ok(());
        }
        let (_, mut bits) = reader.read_record_at(pos).map_err(describe)?;
        let owner = reader.read_common_entity_data(&mut bits, kind).owner_handle;
        bits.check_error().map_err(describe)?;
        if owners.contains(&owner) {
            self.orphan_vertices
                .entry(owner)
                .and_modify(|v| *v = (*v).min(h))
                .or_insert(h);
        }
        Ok(())
    }

    fn verify(
        mut self,
        doc: &CadDocument,
        removed: &[Handle],
        source: bool,
    ) -> Result<(), CadError> {
        verify_linetypes(self.linetypes, doc)?;
        let order = self
            .order
            .ok_or_else(|| CadError::lossy_write_refused("missing LAYER_CONTROL"))?;
        let mut removed = removed.iter().peekable();
        let mut layers = doc.layers.iter();
        for h in order.into_iter().filter(|h| *h != 0) {
            let name = self
                .layers
                .remove(&h)
                .ok_or_else(|| CadError::lossy_write_refused(format!("missing LAYER {h:X}")))?;
            if removed.next_if(|id| id.value() == h).is_some() {
                continue;
            }
            if !layers
                .next()
                .is_some_and(|l| l.handle.value() == h && l.name == name)
            {
                return Err(CadError::lossy_write_refused(format!(
                    "LAYER_CONTROL mismatch at {h:X}"
                )));
            }
        }
        if layers.next().is_some() || !self.layers.is_empty() || removed.next().is_some() {
            return Err(CadError::lossy_write_refused("LAYER inventory mismatch"));
        }
        // An ownerless SEQEND in the source never reached the model, so rewriting
        // without it loses nothing only when the marker is all there is: no model
        // owner it could attach to, no data of its own, and no surviving vertex
        // of the same sequence. Anything the encoder emitted ownerless is broken.
        for (h, owner) in &self.orphan_ends {
            let id = Handle::from(*owner);
            if !source || doc.get_entity(id).is_some() || doc.objects.contains_key(&id) {
                return Err(CadError::lossy_write_refused(format!(
                    "SEQEND {h:X} owner {owner:X} absent from handle map"
                )));
            }
            if let Some(what) = self.orphan_payload.get(h) {
                return Err(CadError::lossy_write_refused(format!(
                    "SEQEND {h:X} owner {owner:X} absent from handle map carries {what}"
                )));
            }
            if let Some(v) = self.orphan_vertices.get(owner) {
                return Err(CadError::lossy_write_refused(format!(
                    "SEQEND {h:X} owner {owner:X} absent from handle map still closes VERTEX {v:X}"
                )));
            }
        }
        // The owner field is the only link the document builder follows, so a
        // damaged one also strands the marker of a surviving sequence head.
        // While any head lacks its own SEQEND, a stray marker may be that
        // head's, and rewriting would rehandle it and drop its EED and reactors.
        if let Some((h, owner)) = self.orphan_ends.first_key_value() {
            if let Some(head) = doc.entities().find(|e| unterminated(e)) {
                return Err(CadError::lossy_write_refused(format!(
                    "SEQEND {h:X} owner {owner:X} may belong to unterminated sequence {:X}",
                    head.common().handle.value()
                )));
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
                return Err(CadError::lossy_write_refused(format!(
                    "SEQEND mismatch on polyline or mesh {owner:X}: raw {end:?}, model {expected:?}"
                )));
            }
        }
        if let Some((owner, h)) = self.polyline_ends.first_key_value() {
            return Err(CadError::lossy_write_refused(format!(
                "unaccounted SEQEND {h:X} on polyline or mesh {owner:X}"
            )));
        }
        // The encoder may allocate new child handles only where the
        // caller supplied none. Preserve every explicit child identity.
        let mut generated = BTreeMap::<u64, usize>::new();
        for i in doc.entities().filter_map(cad_kernel::as_insert) {
            let owner = i.common.handle.value();
            let end = self.ends.remove(&owner);
            let expected = i.seqend_handle.filter(|h| !h.is_null()).map(|h| h.value());
            if expected.map_or_else(|| end.is_some() != i.has_attributes(), |h| end != Some(h)) {
                return Err(CadError::lossy_write_refused(format!(
                    "SEQEND mismatch on INSERT {owner:X}: raw {end:?}, model {expected:?}"
                )));
            }
            for att in &i.attributes {
                let h = att.common.handle.value();
                if att.common.handle.is_null() {
                    *generated.entry(owner).or_default() += 1;
                } else if self.attributes.remove(&h) != Some(owner) {
                    return Err(CadError::lossy_write_refused(format!(
                        "ATTRIB owner mismatch at {h:X}"
                    )));
                }
            }
        }
        if let Some((owner, h)) = self.ends.first_key_value() {
            return Err(CadError::lossy_write_refused(format!(
                "unaccounted SEQEND {h:X} on INSERT {owner:X}"
            )));
        }
        for (h, owner) in self.attributes {
            let Some(n) = generated.get_mut(&owner).filter(|n| **n > 0) else {
                return Err(CadError::lossy_write_refused(format!(
                    "unaccounted ATTRIB {h:X} owned by {owner:X}"
                )));
            };
            *n -= 1;
        }
        if generated.values().any(|n| *n != 0) {
            return Err(CadError::lossy_write_refused("missing generated ATTRIB"));
        }
        Ok(())
    }
}

pub(super) fn verify(
    mut input: DwgReader<File>,
    doc: &CadDocument,
    removed: &[Handle],
    source: bool,
) -> Result<(), CadError> {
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

fn object_reader(
    mut input: DwgReader<File>,
    header: &DwgFileHeaderInfo,
    version: DxfVersion,
    map: HandleMap,
) -> Result<DwgObjectReader, CadError> {
    let bytes = input
        .get_section_buffer("AcDb:AcDbObjects", header)
        .map_err(describe)?;
    DwgObjectReader::with_encoding(
        bytes,
        version,
        map,
        acadrust::io::dxf::code_page::encoding_from_dwg_code_page(header.code_page),
    )
    .map_err(describe)
}

fn records_from(
    input: DwgReader<File>,
    header: &DwgFileHeaderInfo,
    version: DxfVersion,
    map: HandleMap,
) -> Result<Records, CadError> {
    let reader = object_reader(input, header, version, map)?;
    let mut records = Records::default();
    for h in reader.handles() {
        records.collect(&reader, h)?;
    }
    // Vertices are only read back when a sequence lost its owner, which keeps
    // the common inventory pass free of per-vertex decoding.
    if !records.orphan_ends.is_empty() {
        let owners = records.orphan_ends.values().copied().collect::<BTreeSet<_>>();
        for h in reader.handles() {
            records.collect_orphan_vertex(&reader, h, &owners)?;
        }
    }
    Ok(records)
}

// A name lookup hides distinct legacy records sharing the same display name.
fn verify_linetypes(mut records: BTreeMap<u64, String>, doc: &CadDocument) -> Result<(), CadError> {
    for lt in doc.line_types.iter() {
        let h = lt.handle.value();
        if records.remove(&h).as_ref() != Some(&lt.name) {
            return Err(CadError::lossy_write_refused(format!(
                "LTYPE identity mismatch at {h:X}"
            )));
        }
    }
    if let Some((h, _)) = records.first_key_value() {
        return Err(CadError::lossy_write_refused(format!(
            "unaccounted LTYPE {h:X}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cad_runtime::error_classify::CadErrorCode;

    #[track_caller]
    fn refused(result: Result<(), CadError>, message: &str) {
        let e = result.unwrap_err();
        assert_eq!(
            (e.code(), e.message()),
            (CadErrorCode::LossyWriteRefused, message)
        );
    }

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
        refused(
            verify_linetypes(rows.clone(), &doc),
            &format!("unaccounted LTYPE {id:X}"),
        );
        doc.line_types.add_allow_duplicate(extra);
        assert!(verify_linetypes(rows.clone(), &doc).is_ok());
        let name = rows.remove(&id).unwrap();
        rows.insert(doc.allocate_handle().value(), name);
        refused(
            verify_linetypes(rows, &doc),
            &format!("LTYPE identity mismatch at {id:X}"),
        );
    }

    /// One native 3D polyline sequence: its head, SEQEND and vertex handles.
    #[derive(Clone)]
    struct Sequence {
        owner: u64,
        end: u64,
        vertices: Vec<u64>,
    }

    impl Sequence {
        /// Every record the sequence writes, head first.
        fn records(&self) -> Vec<u64> {
            let mut all = vec![self.owner, self.end];
            all.extend(&self.vertices);
            all
        }

        /// The head and its vertices without the SEQEND, as a damaged map that
        /// lost a whole sequence except its marker.
        fn without_end(&self) -> Vec<u64> {
            let mut all = vec![self.owner];
            all.extend(&self.vertices);
            all
        }
    }

    /// Native 3D polylines with their source model and sequence handles.
    fn polylines_source(
        dir: &std::path::Path,
        count: usize,
    ) -> (std::path::PathBuf, CadDocument, Vec<Sequence>) {
        use acadrust::{entities::Polyline3D, DwgWriter, EntityType, Vector3};
        let src = dir.join("orphan.dwg");
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let owners = (0..count)
            .map(|_| {
                let line = Polyline3D::from_points(vec![Vector3::ZERO, Vector3::UNIT_Z]);
                doc.add_entity(EntityType::Polyline3D(Box::new(line))).unwrap()
            })
            .collect::<Vec<_>>();
        std::fs::write(&src, DwgWriter::write_to_vec(&doc).unwrap()).unwrap();
        let loaded = DwgReader::from_file(&src).unwrap().read().unwrap();
        let sequences = owners
            .into_iter()
            .map(|owner| {
                let Some(EntityType::Polyline3D(p)) = loaded.get_entity(owner) else {
                    panic!("test polyline missing");
                };
                let vertices = p.vertices.iter().map(|v| v.handle.value()).collect::<Vec<_>>();
                assert_eq!(vertices.len(), 2, "native vertex records");
                Sequence {
                    owner: owner.value(),
                    end: p.seqend_handle.expect("native SEQEND").value(),
                    vertices,
                }
            })
            .collect();
        (src, loaded, sequences)
    }

    /// A native 3D polyline with its source model and sequence handles.
    fn polyline_source(dir: &std::path::Path) -> (std::path::PathBuf, CadDocument, Sequence) {
        let (src, loaded, mut sequences) = polylines_source(dir, 1);
        (src, loaded, sequences.remove(0))
    }

    /// The native handle map of `path`, rebased onto the objects section.
    fn native_map(path: &std::path::Path, version: DxfVersion) -> HandleMap {
        read_handle_map(&mut DwgReader::from_file(path).unwrap(), version)
            .unwrap()
            .1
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

    /// The model the builder makes from a map without `seq`: the sequence is gone.
    fn without(loaded: &CadDocument, seq: &Sequence) -> CadDocument {
        let mut model = loaded.clone();
        assert!(model.remove_entity(Handle::from(seq.owner)).is_some());
        model
    }

    #[test]
    fn ownerless_seqend_is_registered_residue_when_the_model_dropped_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, seq) = polyline_source(dir.path());
        let intact = records_without(&src, loaded.version, &[]);
        assert!(intact.orphan_ends.is_empty() && intact.orphan_vertices.is_empty());
        let records = records_without(&src, loaded.version, &seq.without_end());
        assert_eq!(records.orphan_ends, BTreeMap::from([(seq.end, seq.owner)]));
        assert!(records.orphan_payload.is_empty() && records.orphan_vertices.is_empty());
        assert!(records.polyline_ends.is_empty());
        records.verify(&without(&loaded, &seq), &[], true).unwrap();
    }

    #[test]
    fn ownerless_seqend_names_both_handles_when_it_is_a_real_loss() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, seq) = polyline_source(dir.path());
        let (owner, end) = (seq.owner, seq.end);
        let expected = format!("SEQEND {end:X} owner {owner:X} absent from handle map");
        // The model still holds the owner, so the native sequence is broken.
        refused(
            records_without(&src, loaded.version, &seq.without_end()).verify(&loaded, &[], true),
            &expected,
        );
        // Encoder output never may carry an ownerless marker, even with no model owner.
        let records = records_without(&src, loaded.version, &seq.without_end());
        refused(records.verify(&without(&loaded, &seq), &[], false), &expected);
        // A marker missing from the map is a sequence mismatch, never residue.
        let unmarked = records_without(&src, loaded.version, &[end]);
        assert!(unmarked.orphan_ends.is_empty());
        assert!(unmarked.verify(&loaded, &[], true).is_err());
    }

    /// Vertices that still name the missing head would be dropped with the
    /// marker, so the sequence is lost geometry rather than residue.
    #[test]
    fn ownerless_seqend_is_refused_while_its_vertices_survive() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, seq) = polyline_source(dir.path());
        let model = without(&loaded, &seq);
        let first = *seq.vertices.iter().min().unwrap();
        let records = records_without(&src, loaded.version, &[seq.owner]);
        assert_eq!(records.orphan_vertices, BTreeMap::from([(seq.owner, first)]));
        refused(
            records.verify(&model, &[], true),
            &format!(
                "SEQEND {:X} owner {:X} absent from handle map still closes VERTEX {first:X}",
                seq.end, seq.owner
            ),
        );
        // One surviving vertex is enough to refuse.
        let last = *seq.vertices.iter().max().unwrap();
        let records = records_without(&src, loaded.version, &[seq.owner, first]);
        assert_eq!(records.orphan_vertices, BTreeMap::from([(seq.owner, last)]));
        assert!(records.verify(&model, &[], true).is_err());
    }

    #[test]
    fn payload_names_what_an_ownerless_seqend_would_lose() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, seq) = polyline_source(dir.path());
        let mut input = DwgReader::from_file(&src).unwrap();
        let (header, map) = read_handle_map(&mut input, loaded.version).unwrap();
        let reader = object_reader(input, &header, loaded.version, map).unwrap();
        let (_, mut bits) = reader
            .read_record_at(locate(&reader, seq.end).unwrap())
            .unwrap();
        let bare = reader.read_common_entity_data(&mut bits, OBJ_SEQEND);
        assert_eq!(bare.common.handle, seq.end);
        assert_eq!(payload(&bare), None);
        let mut eed = bare.clone();
        eed.common.eed_raw.push((0x12, vec![0]));
        assert_eq!(payload(&eed), Some("EED"));
        let mut reactors = bare.clone();
        reactors.reactors.push(0x2A);
        assert_eq!(payload(&reactors), Some("reactors"));
        let mut xdict = bare.clone();
        xdict.xdictionary_handle = Some(0x2B);
        assert_eq!(payload(&xdict), Some("an extension dictionary"));
        xdict.xdictionary_handle = Some(0);
        assert_eq!(payload(&xdict), None);
        let mut graphic_flag = bare.clone();
        graphic_flag.has_graphic = true;
        assert_eq!(payload(&graphic_flag), Some("graphic data"));
        let mut graphic_bytes = bare.clone();
        graphic_bytes.graphic_data = Some(vec![0x01]);
        assert_eq!(payload(&graphic_bytes), Some("graphic data"));
        graphic_bytes.graphic_data = Some(Vec::new());
        assert_eq!(payload(&graphic_bytes), None);
    }

    #[test]
    fn ownerless_seqend_with_data_of_its_own_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, seq) = polyline_source(dir.path());
        let model = without(&loaded, &seq);
        for what in ["EED", "reactors", "an extension dictionary", "graphic data"] {
            let mut records = records_without(&src, loaded.version, &seq.without_end());
            records.orphan_payload.insert(seq.end, what);
            refused(
                records.verify(&model, &[], true),
                &format!(
                    "SEQEND {:X} owner {:X} absent from handle map carries {what}",
                    seq.end, seq.owner
                ),
            );
        }
    }

    /// Rewriting a source whose map lost a whole sequence but its marker drops,
    /// of the records that map lists, only the registered marker: every other
    /// record a plain rewrite of the intact model keeps survives, and the
    /// staged output passes its own inventory.
    #[test]
    fn rewrite_past_ownerless_seqend_drops_only_that_marker() {
        use acadrust::DwgWriter;
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, sequences) = polylines_source(dir.path(), 2);
        let [gone, kept] = [sequences[0].clone(), sequences[1].clone()];
        let damaged = {
            let mut map = native_map(&src, loaded.version);
            for h in gone.without_end() {
                assert!(map.remove(&h).is_some());
            }
            map.into_keys().collect::<BTreeSet<_>>()
        };
        let model = without(&loaded, &gone);
        records_without(&src, loaded.version, &gone.without_end())
            .verify(&model, &[], true)
            .unwrap();
        let write = |name: &str, doc: &CadDocument| {
            let path = dir.path().join(name);
            std::fs::write(&path, DwgWriter::write_to_vec(doc).unwrap()).unwrap();
            path
        };
        let plain = native_map(&write("plain.dwg", &loaded), loaded.version);
        let staged = write("staged.dwg", &model);
        verify(DwgReader::from_file(&staged).unwrap(), &model, &[], false).unwrap();
        let out = native_map(&staged, loaded.version);
        let lost = damaged
            .iter()
            .filter(|h| plain.contains_key(*h) && !out.contains_key(*h))
            .copied()
            .collect::<BTreeSet<_>>();
        assert_eq!(lost, BTreeSet::from([gone.end]));
        for h in kept.records() {
            assert!(out.contains_key(&h), "{h:X} of the kept sequence lost");
        }
    }

    /// A head whose SEQEND the builder could not attach must not let a stray
    /// marker pass as residue: its owner field may be the damaged link.
    #[test]
    fn ownerless_seqend_is_refused_while_a_surviving_head_lacks_its_seqend() {
        let dir = tempfile::tempdir().unwrap();
        let (src, loaded, sequences) = polylines_source(dir.path(), 2);
        let [gone, head] = [sequences[0].clone(), sequences[1].clone()];
        let mut model = without(&loaded, &gone);
        // Without the unterminated head the same stray marker is residue.
        records_without(&src, loaded.version, &gone.without_end())
            .verify(&model, &[], true)
            .unwrap();
        let p = match model.get_entity_mut(Handle::from(head.owner)) {
            Some(acadrust::EntityType::Polyline3D(p)) => p,
            _ => panic!("test polyline missing"),
        };
        p.seqend_handle = None;
        // The head's own marker is gone too, so its sequence alone compares None == None.
        let mut lost = gone.without_end();
        lost.push(head.end);
        let records = records_without(&src, loaded.version, &lost);
        assert_eq!(records.orphan_ends, BTreeMap::from([(gone.end, gone.owner)]));
        assert!(records.polyline_ends.is_empty());
        refused(
            records.verify(&model, &[], true),
            &format!(
                "SEQEND {:X} owner {:X} may belong to unterminated sequence {:X}",
                gone.end, gone.owner, head.owner
            ),
        );
    }

    #[test]
    fn unterminated_covers_every_sequence_head_without_its_own_seqend() {
        use acadrust::{entities::Polyline3D, EntityType, Vector3};
        let mut line = Polyline3D::from_points(vec![Vector3::ZERO, Vector3::UNIT_Z]);
        assert!(unterminated(&EntityType::Polyline3D(Box::new(line.clone()))));
        line.seqend_handle = Some(Handle::NULL);
        assert!(unterminated(&EntityType::Polyline3D(Box::new(line.clone()))));
        line.seqend_handle = Some(Handle::from(0x2A_u64));
        assert!(!unterminated(&EntityType::Polyline3D(Box::new(line))));
        // An INSERT without attributes carries no sequence at all.
        let insert = acadrust::entities::Insert::new("B", Vector3::ZERO);
        assert!(!insert.has_attributes());
        assert!(!unterminated(&EntityType::Insert(Box::new(insert))));
    }
}
