//! Observe records before the document builder attaches children or recomposes annotations.
use crate::CadError;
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
}

fn offset(reader: &DwgObjectReader, h: u64) -> Result<usize, CadError> {
    reader
        .offset_for(h)
        .and_then(|p| usize::try_from(p).ok())
        .ok_or_else(|| CadError::lossy_write_refused(format!("missing record at {h:X}")))
}

fn describe(e: impl std::fmt::Display) -> CadError {
    CadError::lossy_write_refused(e.to_string())
}

impl Records {
    fn collect(&mut self, reader: &DwgObjectReader, h: u64) -> Result<(), CadError> {
        let pos = offset(reader, h)?;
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
            } else {
                let parent = reader
                    .type_code_at(offset(reader, owner)?)
                    .map_err(describe)?;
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
    let header = input.read_file_header().map_err(describe)?;
    if DxfVersion::parse(&header.version_string) != Some(doc.version) {
        return Err(CadError::lossy_write_refused("native version changed"));
    }
    let mut map = read_handles(
        &input
            .get_section_buffer("AcDb:Handles", &header)
            .map_err(describe)?,
    )
    .map_err(describe)?;
    for pos in map.values_mut() {
        *pos = pos
            .checked_sub(header.objects_base_offset)
            .ok_or_else(|| CadError::lossy_write_refused("invalid object offset"))?;
    }
    let bytes = input
        .get_section_buffer("AcDb:AcDbObjects", &header)
        .map_err(describe)?;
    let reader = DwgObjectReader::with_encoding(
        bytes,
        doc.version,
        map,
        acadrust::io::dxf::code_page::encoding_from_dwg_code_page(header.code_page),
    )
    .map_err(describe)?;
    let mut records = Records::default();
    for h in reader.handles() {
        records.collect(&reader, h)?;
    }
    records.verify(doc, removed, source)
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
}
