//! DXF roundtrip carriers of ACAD_TABLE, which a DWG from R2010 on does not hold.
//!
//! A DXF file keeps the modern content of a table (cell data types, value and
//! content formats, where each cell's content sits) outside the table record:
//! the table's extension dictionary lists an XRECORD under
//! `ACAD_XREC_ROUNDTRIP` whose `102 ACAD_ROUNDTRIP_2008_TABLE_ENTITY` section
//! points to a TABLECONTENT (360) and a TABLEGEOMETRY (361) object. The reader
//! merges both into the table record. A DWG from R2010 on (AC1024+) stores that
//! content in the table record itself, so in such a file the carriers stand for
//! nothing: AutoCAD discards them once the table is recomposed, and BricsCAD
//! `AUDIT` reports an `AcDbDictionary` error on a table extension dictionary
//! that still lists them (#853).
//!
//! The pinned acadrust drops R2010+ roundtrip records of visual and table
//! styles only (`prepare_roundtrip_records`), never those of a table entity.
//! Only the encoder sees the native form: [`prepare`] drops the carriers from
//! the copy that is written, and [`Native::align`] checks that the saved
//! drawing holds none of them, then puts the model's carriers back into the
//! readback so every later check compares the model with the model, as for
//! annotation storage. Remove this module once acadrust drops them itself.
//!
//! A carrier is dropped only when the table record already holds all it
//! carries: a table that draws all its rows (a whole one, or a broken one
//! whose breaks the record holds and that lists no further tables drawing its
//! parts), whose section points to nothing but its content and geometry
//! object, each at most once, and whose content and geometry objects belong to
//! the record and match the table row for row and cell for cell, as the reader
//! merged them. Any other carrier is written as it is, since dropping it would
//! lose what the record cannot hold or leave an object pointing nowhere. The
//! (possibly empty) extension dictionary stays on the table, as acadrust keeps
//! it for a table style.

use crate::CadError;
use acadrust::{
    entities::Table,
    objects::{DataObjectData, ObjectType, XRecordEntry},
    CadDocument, DxfVersion, EntityType, Handle,
};
use std::collections::HashMap;
use std::ops::Range;

const RECORD_KEY: &str = "ACAD_XREC_ROUNDTRIP";
const MARKER: &str = "ACAD_ROUNDTRIP_2008_TABLE_ENTITY";

fn loss(reason: impl std::fmt::Display) -> CadError {
    CadError::lossy_write_refused(format!("DWG table roundtrip: {reason}"))
}

/// The entries of the table section of a roundtrip record: from its marker to
/// the next section marker, as acadrust reads it.
fn section(entries: &[XRecordEntry]) -> Option<Range<usize>> {
    let start = entries
        .iter()
        .position(|entry| entry.code == 102 && entry.value.as_string() == Some(MARKER))?;
    let end = entries[start + 1..]
        .iter()
        .position(|entry| entry.code == 102)
        .map_or(entries.len(), |offset| start + 1 + offset);
    Some(start..end)
}

/// What the native form of one table leaves out.
#[derive(Debug)]
struct Carrier {
    table: Handle,
    dictionary: Handle,
    record: Handle,
    /// The record holds this table's section only, so it goes as a whole
    /// together with its dictionary entry; otherwise only the section goes.
    whole_record: bool,
    /// The TABLECONTENT and TABLEGEOMETRY objects the record owns.
    owned: Vec<Handle>,
    /// Fields the TABLECONTENT owns. The table names them, and in a DWG the
    /// table owns its fields, so they pass to the table.
    fields: Vec<Handle>,
}

fn cell_count(table: &Table) -> usize {
    table.rows.iter().map(|row| row.cells.len()).sum()
}

/// The content object has the shape of the table, as the reader merged it.
fn same_shape(table: &Table, content: &Table) -> bool {
    content.columns.len() == table.columns.len()
        && content.rows.len() == table.rows.len()
        && content
            .rows
            .iter()
            .zip(&table.rows)
            .all(|(a, b)| a.cells.len() == b.cells.len())
}

/// The objects a table's section points to, by code: its content (360) and
/// geometry (361) object, a null pointer standing for none. The reader merges
/// the first of each. A second one, or a pointer of any other kind (the 330
/// part list of a broken table among them), names an object the table record
/// cannot hold, which would point nowhere or be owned by nothing once the
/// section goes.
fn section_targets(entries: &[XRecordEntry]) -> Option<Vec<(i32, Handle)>> {
    let mut targets: Vec<(i32, Handle)> = Vec::new();
    for entry in entries {
        let pointer = matches!(entry.code, 360 | 361);
        let Some(target) = entry.value.as_handle() else {
            if pointer {
                return None;
            }
            continue;
        };
        if !pointer || targets.iter().any(|(code, _)| *code == entry.code) {
            return None;
        }
        targets.push((entry.code, target));
    }
    targets.retain(|(_, target)| !target.is_null());
    Some(targets)
}

/// A broken table (70 = 1; 2 for a whole one) whose record holds no breaks of
/// its own may have further tables draw rows it does not have, as acadrust's
/// DXF writer reads it (`prepare_table_entity_roundtrip`). One whose record
/// holds its breaks draws all its rows, and an R2010+ table record keeps
/// those breaks itself.
fn has_parts(table: &Table, entries: &[XRecordEntry]) -> bool {
    let flag = entries
        .iter()
        .find(|entry| entry.code == 70)
        .and_then(|entry| entry.value.as_i32());
    flag == Some(1) && table.break_options.is_empty() && table.break_ranges.len() <= 1
}

/// The carrier of `table` when the table record holds everything it carries.
/// `fields_of` lists the fields each object owns.
fn carrier(
    doc: &CadDocument,
    table: &Table,
    fields_of: &HashMap<Handle, Vec<Handle>>,
) -> Option<Carrier> {
    let handle = table.common.handle;
    let dictionary = doc.extension_dictionary_handle(handle)?;
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get(&dictionary) else {
        return None;
    };
    let record = entries.get(RECORD_KEY)?;
    let Some(ObjectType::XRecord(xrecord)) = doc.objects.get(&record) else {
        return None;
    };
    if xrecord.owner != dictionary {
        return None;
    }
    let range = section(&xrecord.entries)?;
    let whole_record = range.start == 0 && range.end == xrecord.entries.len();
    if whole_record && xrecord.xdictionary_handle.is_some() {
        return None;
    }
    let entries = &xrecord.entries[range];
    if has_parts(table, entries) {
        return None;
    }
    let mut owned = Vec::new();
    for (code, target) in section_targets(entries)? {
        let merged = match (code, doc.objects.get(&target)) {
            (360, Some(ObjectType::TableContent(content))) => {
                content.common.owner_handle == record
                    && content.common.xdictionary_handle.is_none()
                    && same_shape(table, content)
            }
            (361, Some(ObjectType::DataObject(object))) => {
                object.owner == record
                    && object.xdictionary_handle.is_none()
                    && matches!(&object.data, DataObjectData::TableGeometry(geometry)
                        if geometry.rows as usize == table.rows.len()
                            && geometry.columns as usize == table.columns.len()
                            && geometry.cells.len() == cell_count(table))
            }
            _ => false,
        };
        if !merged {
            return None;
        }
        owned.push(target);
    }
    let mut fields: Vec<Handle> = owned
        .iter()
        .filter_map(|object| fields_of.get(object))
        .flatten()
        .copied()
        .collect();
    fields.sort_unstable();
    Some(Carrier {
        table: handle,
        dictionary,
        record,
        whole_record,
        owned,
        fields,
    })
}

/// The drawing as an R2010+ DWG holds it, and what it left out.
#[derive(Debug)]
pub(super) struct Native {
    pub doc: CadDocument,
    carriers: Vec<Carrier>,
    /// The copy lives beside the model until its readback is aligned, so it
    /// is charged to the working-set budget, as the annotation storage form is.
    _budget: crate::memory_budget::Reservation<'static>,
}

/// The native form of a drawing written as a DWG from R2010 on, if it differs
/// from the drawing. The copy is reserved before it is made: a drawing whose
/// copy exceeds the working-set budget is refused, never copied unaccounted.
pub(super) fn prepare(doc: &CadDocument) -> Result<Option<Native>, CadError> {
    if doc.version < DxfVersion::AC1024 {
        return Ok(None);
    }
    let tables: Vec<_> = doc
        .entities()
        .filter_map(|entity| match entity {
            EntityType::Table(table) => Some(table),
            _ => None,
        })
        .collect();
    if tables.is_empty() {
        return Ok(None);
    }
    // One pass over the objects, however many tables the drawing has.
    let mut fields_of: HashMap<Handle, Vec<Handle>> = HashMap::new();
    for (field, object) in doc.objects.iter() {
        if let ObjectType::Field(object) = object {
            fields_of.entry(object.owner).or_default().push(*field);
        }
    }
    let mut carriers: Vec<Carrier> = tables
        .into_iter()
        .filter_map(|table| carrier(doc, table, &fields_of))
        .collect();
    // A record or object claimed by two tables belongs to neither alone.
    let mut claims: HashMap<Handle, usize> = HashMap::new();
    for c in &carriers {
        for h in std::iter::once(&c.record).chain(&c.owned) {
            *claims.entry(*h).or_default() += 1;
        }
    }
    carriers.retain(|c| std::iter::once(&c.record).chain(&c.owned).all(|h| claims[h] == 1));
    if carriers.is_empty() {
        return Ok(None);
    }
    carriers.sort_by_key(|c| c.table);
    let budget = crate::memory_budget::reserve_typed(
        "DWG table roundtrip projection",
        crate::doc_loader::estimate_doc_bytes_for_doc(0, doc),
    )?;
    let mut native = doc.clone();
    for c in &carriers {
        strip(&mut native, c);
    }
    Ok(Some(Native {
        doc: native,
        carriers,
        _budget: budget,
    }))
}

fn strip(doc: &mut CadDocument, c: &Carrier) {
    if c.whole_record {
        if let Some(ObjectType::Dictionary(dictionary)) = doc.objects.get_mut(&c.dictionary) {
            dictionary.entries.retain(|(_, h)| *h != c.record);
            dictionary
                .hard_owner_entries
                .retain(|key| !key.eq_ignore_ascii_case(RECORD_KEY));
        }
        doc.objects.remove(&c.record);
    } else if let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&c.record) {
        if let Some(range) = section(&record.entries) {
            record.entries.drain(range);
            record.synchronize_object_references();
        }
    }
    for h in &c.owned {
        doc.objects.remove(h);
    }
    for h in &c.fields {
        if let Some(ObjectType::Field(field)) = doc.objects.get_mut(h) {
            field.owner = c.table;
        }
    }
}

impl Native {
    /// Check that `read`, the saved drawing reopened, holds the native form of
    /// each table, then give it back the carriers of `expected`, the model.
    pub(super) fn align(&self, expected: &CadDocument, read: &mut CadDocument) -> Result<(), CadError> {
        for c in &self.carriers {
            self.check(c, read)?;
        }
        for c in &self.carriers {
            restore(c, expected, read)?;
        }
        Ok(())
    }

    fn check(&self, c: &Carrier, read: &CadDocument) -> Result<(), CadError> {
        if !matches!(read.get_entity(c.table), Some(EntityType::Table(_))) {
            return Err(loss(format!("lost table {}", c.table)));
        }
        let Some(ObjectType::Dictionary(dictionary)) = read.objects.get(&c.dictionary) else {
            return Err(loss(format!("lost extension dictionary of table {}", c.table)));
        };
        let saved = dictionary.get(RECORD_KEY);
        if c.whole_record {
            if saved.is_some() || read.objects.contains_key(&c.record) {
                return Err(loss(format!("roundtrip record kept on table {}", c.table)));
            }
        } else {
            let native = match self.doc.objects.get(&c.record) {
                Some(ObjectType::XRecord(record)) => &record.entries,
                _ => return Err(loss(format!("missing roundtrip record {}", c.record))),
            };
            match read.objects.get(&c.record) {
                Some(ObjectType::XRecord(record))
                    if saved == Some(c.record) && &record.entries == native => {}
                _ => {
                    return Err(loss(format!(
                        "roundtrip record of table {} changed",
                        c.table
                    )))
                }
            }
        }
        if let Some(h) = c.owned.iter().find(|h| read.objects.contains_key(h)) {
            return Err(loss(format!("table roundtrip object {h} kept")));
        }
        for h in &c.fields {
            match read.objects.get(h) {
                Some(ObjectType::Field(field)) if field.owner == c.table => {}
                _ => return Err(loss(format!("field {h} of table {} not owned by it", c.table))),
            }
        }
        Ok(())
    }
}

fn restore(c: &Carrier, expected: &CadDocument, read: &mut CadDocument) -> Result<(), CadError> {
    let missing = |h: Handle| loss(format!("model object {h} missing"));
    let model = expected.objects.get(&c.record).ok_or_else(|| missing(c.record))?;
    if c.whole_record {
        let Some(ObjectType::Dictionary(original)) = expected.objects.get(&c.dictionary) else {
            return Err(missing(c.dictionary));
        };
        let (index, key) = original
            .entries
            .iter()
            .enumerate()
            .find(|(_, (_, h))| *h == c.record)
            .map(|(index, (key, _))| (index, key.clone()))
            .ok_or_else(|| missing(c.record))?;
        let hard_owner = original
            .hard_owner_entries
            .iter()
            .find(|entry| entry.eq_ignore_ascii_case(RECORD_KEY))
            .cloned();
        if let Some(ObjectType::Dictionary(dictionary)) = read.objects.get_mut(&c.dictionary) {
            let at = index.min(dictionary.entries.len());
            dictionary.entries.insert(at, (key, c.record));
            dictionary.hard_owner_entries.extend(hard_owner);
        }
    }
    read.objects.insert(c.record, model.clone());
    for h in &c.owned {
        let object = expected.objects.get(h).ok_or_else(|| missing(*h))?;
        read.objects.insert(*h, object.clone());
    }
    for h in &c.fields {
        let Some(ObjectType::Field(model)) = expected.objects.get(h) else {
            return Err(missing(*h));
        };
        if let Some(ObjectType::Field(field)) = read.objects.get_mut(h) {
            field.owner = model.owner;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
