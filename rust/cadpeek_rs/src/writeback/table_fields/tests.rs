use super::*;
use acadrust::{entities::Table, objects::Field, DxfReader, DxfVersion, DxfWriter, Vector3};

/// The cell of the test table whose FIELD is linked.
const CELL: (usize, usize) = (1, 1);

fn reread(doc: &CadDocument) -> CadDocument {
    let mut bytes = Vec::new();
    DxfWriter::new(doc)
        .write_to_writer(std::io::Cursor::new(&mut bytes))
        .unwrap();
    DxfReader::from_reader(std::io::Cursor::new(bytes))
        .unwrap()
        .read()
        .unwrap()
}

fn table_of(doc: &CadDocument, handle: Handle) -> &Table {
    match doc.get_entity(handle) {
        Some(EntityType::Table(table)) => &**table,
        _ => panic!("table {handle} missing"),
    }
}

fn cell_mut(doc: &mut CadDocument, handle: Handle) -> &mut TableCell {
    match doc.get_entity_mut(handle) {
        Some(EntityType::Table(table)) => &mut table.rows[CELL.0].cells[CELL.1],
        _ => unreachable!("the test table"),
    }
}

fn linked(doc: &CadDocument, handle: Handle) -> Option<Handle> {
    linked_field(doc, &table_of(doc, handle).rows[CELL.0].cells[CELL.1])
}

/// A FIELD as AutoCAD keeps a table formula, owned by the table.
fn add_field(doc: &mut CadDocument, owner: Handle) -> Handle {
    let handle = doc.allocate_handle();
    let field = Field {
        handle,
        owner,
        evaluator_id: "AcExpr".into(),
        code: "\\AcExpr (Sum(I3:I9))".into(),
        value_string: "$8028.00".into(),
        ..Field::default()
    };
    doc.objects.insert(handle, ObjectType::Field(Box::new(field)));
    handle
}

/// A drawing as a DWG before R2010 reads: a table whose cell (1, 1) links a
/// FIELD by its value handle alone. With `cached` the cell has the one
/// CELL_VALUE content of an R2007 DWG, its cached value empty; without it the
/// cell has no contents, as in an R2004 DWG. Returns the drawing, the table
/// and the FIELD.
fn legacy(version: DxfVersion, cached: bool) -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::with_version(version);
    let mut table = Table::new(Vector3::new(0.0, 0.0, 0.0), 2, 2);
    table.rows[0].cells[0].set_text("TOTAL");
    let handle = doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
    let field = add_field(&mut doc, handle);
    let cell = cell_mut(&mut doc, handle);
    cell.cell_type = CellType::Text;
    cell.contents.clear();
    if cached {
        let mut content = CellContent::new();
        content.content_type = TableCellContentType::Value;
        cell.contents.push(content);
    }
    cell.value_handle = Some(field);
    (doc, handle, field)
}

const DXF_VERSIONS: [DxfVersion; 3] = [DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1027];

#[test]
fn a_dxf_of_each_version_keeps_the_field_a_legacy_cell_links() {
    for version in DXF_VERSIONS {
        for cached in [false, true] {
            let (doc, table, field) = legacy(version, cached);
            assert_eq!(linked(&doc, table), Some(field), "{version:?}: the model links its FIELD");
            let copy = prepare(&doc).unwrap().expect("a legacy link needs the written form");
            let saved = reread(&copy.doc);
            assert_eq!(linked(&saved, table), Some(field), "{version:?} cached={cached}");
            assert!(
                matches!(saved.objects.get(&field), Some(ObjectType::Field(_))),
                "{version:?}: the FIELD itself is saved"
            );
            verify(&doc, &saved).unwrap();
            // The model is left as it was: only the written copy changed.
            let cell = &table_of(&doc, table).rows[CELL.0].cells[CELL.1];
            assert_eq!(cell.contents.len(), usize::from(cached), "{version:?}");
            assert!(cell.contents.iter().all(|c| c.field_handle.is_none()), "{version:?}");
        }
    }
}

#[test]
fn the_pinned_writer_drops_the_link_and_the_gate_refuses_it() {
    // If acadrust writes the value handle itself, this fails: remove `prepare`
    // then and keep `verify`.
    for version in DXF_VERSIONS {
        let (doc, table, field) = legacy(version, true);
        let saved = reread(&doc);
        assert_eq!(linked(&saved, table), None, "{version:?}");
        let err = verify(&doc, &saved).expect_err("a lost FIELD link must refuse the write");
        assert!(matches!(err, CadError::LossyWriteRefused(_)), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("DXF table field link") && text.contains(&field.to_string()), "{text}");
    }
}

#[test]
fn the_cached_value_of_a_linked_cell_is_kept() {
    let (mut doc, table, field) = legacy(DxfVersion::AC1021, true);
    cell_mut(&mut doc, table).contents[0].value.text = "$8028.00".into();
    let copy = prepare(&doc).unwrap().expect("written form");
    let content = &table_of(&copy.doc, table).rows[CELL.0].cells[CELL.1].contents[0];
    assert_eq!(content.field_handle, Some(field));
    assert_eq!(content.content_type, TableCellContentType::Value);
    assert_eq!(content.value.text, "$8028.00");
}

#[test]
fn drawings_without_an_unwritten_link_are_not_copied() {
    // Nothing is copied, so even a one-byte budget is enough.
    let empty = CadDocument::with_version(DxfVersion::AC1027);
    let mut plain = CadDocument::with_version(DxfVersion::AC1021);
    let mut table = Table::new(Vector3::new(0.0, 0.0, 0.0), 2, 2);
    table.rows[0].cells[0].set_text("A1");
    plain.add_entity(EntityType::Table(Box::new(table))).unwrap();
    // A cell whose content already links its FIELD is written as it is.
    let (mut modern, table, field) = legacy(DxfVersion::AC1027, true);
    cell_mut(&mut modern, table).contents[0].field_handle = Some(field);
    // A block cell's value handle is its block record, never a FIELD link.
    let (mut block, table_b, _) = legacy(DxfVersion::AC1021, false);
    cell_mut(&mut block, table_b).cell_type = CellType::Block;
    // A value handle that names no FIELD links nothing.
    let (mut dangling, table_d, field_d) = legacy(DxfVersion::AC1021, true);
    dangling.objects.remove(&field_d);
    let dangling_cell = &table_of(&dangling, table_d).rows[CELL.0].cells[CELL.1];
    assert_eq!(dangling_cell.value_handle, Some(field_d), "the cell still names the lost FIELD");
    assert_eq!(linked(&dangling, table_d), None, "a handle that names no FIELD links nothing");
    let (mut entity, table_e, _) = legacy(DxfVersion::AC1021, true);
    cell_mut(&mut entity, table_e).value_handle = Some(table_e);
    crate::memory_budget::with_test_limit(1, || {
        for (name, doc) in [
            ("empty", &empty),
            ("plain", &plain),
            ("modern", &modern),
            ("block", &block),
            ("dangling", &dangling),
            ("entity", &entity),
        ] {
            assert!(prepare(doc).unwrap().is_none(), "{name}");
        }
    });
    // None of them has a link the gate could miss.
    for doc in [&empty, &plain, &modern, &block, &dangling, &entity] {
        verify(doc, &reread(doc)).unwrap();
    }
}

#[test]
fn a_copy_over_the_budget_is_refused_before_it_is_made() {
    let (doc, _, _) = legacy(DxfVersion::AC1021, true);
    let err = crate::memory_budget::with_test_limit(1, || prepare(&doc))
        .expect_err("a one-byte budget holds no copy of the drawing");
    assert!(matches!(err, CadError::ResourceLimit { memory_budget: true, .. }), "{err:?}");
    assert!(err.to_string().contains("DXF table field links"), "{err}");
    assert!(prepare(&doc).unwrap().is_some());
}

#[test]
fn a_legacy_table_saved_as_dxf_keeps_its_field_cells() {
    for version in DXF_VERSIONS {
        let (doc, table, field) = legacy(version, true);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("table.dxf");
        super::super::publish_document_checked_typed(
            &out,
            false,
            super::super::PublishMode::CreateNew,
            None,
            &doc,
            |_| Ok(()),
        )
        .unwrap();
        let saved = DxfReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(linked(&saved, table), Some(field), "{version:?}");
    }
}
