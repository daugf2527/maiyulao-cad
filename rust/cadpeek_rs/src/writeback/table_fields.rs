//! FIELD links of ACAD_TABLE text cells in a DXF (#1323).
//!
//! A table read from a DWG before R2010 links the FIELD of a text cell (a
//! formula such as `Sum(I3:I9)`, or any other field) by the cell's own value
//! handle (ODA Open Design Specification 20.4.96.1). Its contents hold no
//! link: an R2004 cell has none, an R2007 cell one CELL_VALUE whose cached
//! value is often empty (93 = 3). A DXF of any version keeps that link as
//! group 344 of the cell, which the reader gives back as the field handle of
//! the cell's first content. The pinned acadrust DXF writer writes 344 from
//! that field handle only and never reads the value handle, so a DWG saved as
//! DXF lost every such cell, and no check noticed: the cell's own text is
//! empty on both sides.
//!
//! [`prepare`] gives the copy that is written the form the DXF reader gives
//! back: the first content of each such text cell links the FIELD itself, and
//! a cell with no contents gets one field content, as the reader makes it.
//! The cached value stays, so an R2007+ DXF still writes the CELL_VALUE the
//! drawing had. [`verify`] checks, on every DXF written, that each FIELD a
//! text cell of the model links is still linked by the same cell of the saved
//! drawing, whichever of the two forms either side holds it in, and refuses
//! the write otherwise. Remove [`prepare`] once acadrust writes the value
//! handle itself; [`verify`] stays as the gate.
//!
//! A DWG before R2010 writes the value handle as it is, so it needs neither.
//! An R2010+ DWG written from such a table (only the upgrade of an R2004
//! drawing, itself reported as lossy) has no place for the value handle
//! either; that needs the encoder to write a field content and is left to
//! acadrust.

use crate::CadError;
use acadrust::{
    entities::{CellContent, CellType, TableCell, TableCellContentType},
    objects::ObjectType,
    CadDocument, EntityType, Handle,
};

fn is_field(doc: &CadDocument, handle: Handle) -> bool {
    matches!(doc.objects.get(&handle), Some(ObjectType::Field(_)))
}

/// The FIELD a text cell of `doc` links, as DXF group 344 holds it: the field
/// handle of its first content, else (a cell from a DWG before R2010) its
/// value handle. A handle that names no FIELD links nothing.
fn linked_field(doc: &CadDocument, cell: &TableCell) -> Option<Handle> {
    if cell.cell_type != CellType::Text {
        return None;
    }
    cell.contents
        .first()
        .and_then(|content| content.field_handle)
        .or(cell.value_handle)
        .filter(|handle| is_field(doc, *handle))
}

/// The FIELD only the value handle of a text cell links, which the DXF
/// writer leaves out.
fn unwritten_link(doc: &CadDocument, cell: &TableCell) -> Option<Handle> {
    let written = cell
        .contents
        .first()
        .is_some_and(|content| content.field_handle.is_some());
    if written {
        return None;
    }
    linked_field(doc, cell)
}

fn link(cell: &mut TableCell, field: Handle) {
    match cell.contents.first_mut() {
        Some(content) => content.field_handle = Some(field),
        None => {
            let mut content = CellContent::new();
            content.content_type = TableCellContentType::Field;
            content.field_handle = Some(field);
            cell.contents.push(content);
        }
    }
}

/// The drawing a DXF is written from, its legacy FIELD links where the DXF
/// writer reads them.
#[derive(Debug)]
pub(super) struct Linked {
    pub doc: CadDocument,
    /// The copy lives beside the model until its readback is checked, so it
    /// is charged to the working-set budget, as the DWG table native form is.
    _budget: crate::memory_budget::Reservation<'static>,
}

/// The copy of `doc` to write as a DXF, if a text cell of it links its FIELD
/// by its value handle alone. The copy is reserved before it is made: a
/// drawing whose copy exceeds the working-set budget is refused, never copied
/// unaccounted.
pub(super) fn prepare(doc: &CadDocument) -> Result<Option<Linked>, CadError> {
    let tables: Vec<Handle> = doc
        .entities()
        .filter_map(|entity| match entity {
            EntityType::Table(table) => Some(table),
            _ => None,
        })
        .filter(|table| {
            table
                .rows
                .iter()
                .flat_map(|row| &row.cells)
                .any(|cell| unwritten_link(doc, cell).is_some())
        })
        .map(|table| table.common.handle)
        .collect();
    if tables.is_empty() {
        return Ok(None);
    }
    let budget = crate::memory_budget::reserve_typed(
        "DXF table field links",
        crate::doc_loader::estimate_doc_bytes_for_doc(0, doc),
    )?;
    let mut linked = doc.clone();
    for handle in tables {
        let Some(EntityType::Table(table)) = linked.get_entity_mut(handle) else {
            continue;
        };
        for cell in table.rows.iter_mut().flat_map(|row| row.cells.iter_mut()) {
            if let Some(field) = unwritten_link(doc, cell) {
                link(cell, field);
            }
        }
    }
    Ok(Some(Linked {
        doc: linked,
        _budget: budget,
    }))
}

/// Refuses `read`, the saved DXF reopened, when a text cell of `expected`, the
/// model, links a FIELD that the same cell of the saved table no longer does.
/// A table the saved drawing lost is the geometry check's to report.
pub(super) fn verify(expected: &CadDocument, read: &CadDocument) -> Result<(), CadError> {
    for entity in expected.entities() {
        let EntityType::Table(table) = entity else {
            continue;
        };
        let handle = table.common.handle;
        let Some(EntityType::Table(saved)) = read.get_entity(handle) else {
            continue;
        };
        for (r, row) in table.rows.iter().enumerate() {
            for (c, cell) in row.cells.iter().enumerate() {
                let Some(field) = linked_field(expected, cell) else {
                    continue;
                };
                let kept = saved
                    .rows
                    .get(r)
                    .and_then(|row| row.cells.get(c))
                    .and_then(|cell| linked_field(read, cell));
                if kept != Some(field) {
                    return Err(CadError::lossy_write_refused(format!(
                        "DXF table field link: cell ({r}, {c}) of table {handle} lost FIELD {field}"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
