use super::*;
use acadrust::{
    entities::{BreakOptionFlags, TableBreakRange},
    objects::{Field, XRecordValue},
    DwgReader, DwgWriter, DxfReader, DxfWriter, Vector3,
};

/// The drawing as a DXF of its version reads back.
fn reread_dxf(doc: &CadDocument) -> CadDocument {
    let mut bytes = Vec::new();
    DxfWriter::new(doc)
        .write_to_writer(std::io::Cursor::new(&mut bytes))
        .unwrap();
    DxfReader::from_reader(std::io::Cursor::new(bytes))
        .unwrap()
        .read()
        .unwrap()
}

/// A drawing with `table` alone, written as a DXF of `version` and read
/// back, whatever that DXF carries.
fn table_through_dxf(version: DxfVersion, table: Table) -> (CadDocument, Handle) {
    let mut doc = CadDocument::with_version(version);
    let handle = doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
    (reread_dxf(&doc), handle)
}

fn whole_table() -> Table {
    let mut table = Table::new(Vector3::new(10.0, 20.0, 0.0), 2, 3);
    table.rows[0].cells[0].set_text("A1");
    table.rows[1].cells[2].set_text("C2");
    table
}

/// A table broken into two parts, both drawn by this table: its breaks
/// range over its own rows only.
fn broken_table() -> Table {
    let mut table = Table::new(Vector3::new(0.0, 0.0, 0.0), 3, 2);
    table.rows[0].cells[0].set_text("A1");
    table.rows[2].cells[1].set_text("B3");
    table.break_options = BreakOptionFlags::ENABLE_BREAKS | BreakOptionFlags::REPEAT_TOP_LABELS;
    table.break_spacing = 5.0;
    table.break_ranges = vec![
        TableBreakRange {
            position: Vector3::new(0.0, 0.0, 0.0),
            start_row: 0,
            end_row: 1,
        },
        TableBreakRange {
            position: Vector3::new(40.0, 0.0, 0.0),
            start_row: 2,
            end_row: 2,
        },
    ];
    table
}

fn through_dxf(version: DxfVersion) -> (CadDocument, Handle) {
    table_through_dxf(version, whole_table())
}

/// A drawing with `table` alone, as a DXF of `version` reads: the table
/// has its roundtrip carrier. acadrust writes the carrier from R2007
/// (AC1021) on only, so `version` must be one of those.
fn with_carrier(version: DxfVersion, table: Table) -> (CadDocument, Handle) {
    assert!(
        version >= DxfVersion::AC1021,
        "{version:?}: a DXF before R2007 has no table roundtrip carrier"
    );
    let (doc, handle) = table_through_dxf(version, table);
    assert!(record_of(&doc, handle).is_some(), "the DXF must carry the table roundtrip record");
    (doc, handle)
}

fn from_dxf(version: DxfVersion) -> (CadDocument, Handle) {
    with_carrier(version, whole_table())
}

fn record_of(doc: &CadDocument, table: Handle) -> Option<Handle> {
    let dictionary = doc.extension_dictionary_handle(table)?;
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get(&dictionary) else {
        return None;
    };
    let record = entries.get(RECORD_KEY)?;
    match doc.objects.get(&record) {
        Some(ObjectType::XRecord(x)) if section(&x.entries).is_some() => Some(record),
        _ => None,
    }
}

fn table_objects(doc: &CadDocument) -> usize {
    doc.objects
        .values()
        .filter(|o| match o {
            ObjectType::TableContent(_) => true,
            ObjectType::DataObject(d) => matches!(d.data, DataObjectData::TableGeometry(_)),
            _ => false,
        })
        .count()
}

fn reopen(doc: &CadDocument) -> CadDocument {
    let bytes = DwgWriter::write_to_vec(doc).unwrap();
    DwgReader::from_stream(std::io::Cursor::new(bytes))
        .read()
        .unwrap()
}

fn xrecord_mut(doc: &mut CadDocument, table: Handle) -> &mut acadrust::objects::XRecord {
    let record = record_of(doc, table).expect("roundtrip record");
    match doc.objects.get_mut(&record) {
        Some(ObjectType::XRecord(x)) => x,
        _ => unreachable!(),
    }
}

/// Adds `entry` to the table's section, which is the whole of its record.
fn push_to_section(doc: &mut CadDocument, table: Handle, entry: XRecordEntry) {
    xrecord_mut(doc, table).entries.push(entry);
}

/// The value under `code` in the table's section.
fn section_entry(doc: &CadDocument, table: Handle, code: i32) -> Option<XRecordValue> {
    let record = record_of(doc, table)?;
    let Some(ObjectType::XRecord(x)) = doc.objects.get(&record) else {
        return None;
    };
    let range = section(&x.entries)?;
    x.entries[range]
        .iter()
        .find(|e| e.code == code)
        .map(|e| e.value.clone())
}

fn content_of(doc: &CadDocument, table: Handle) -> Handle {
    section_entry(doc, table, 360)
        .and_then(|value| value.as_handle())
        .expect("content pointer")
}

fn owner_of(doc: &CadDocument, h: Handle) -> Option<Handle> {
    match doc.objects.get(&h) {
        Some(ObjectType::Field(f)) => Some(f.owner),
        _ => None,
    }
}

fn add_field(doc: &mut CadDocument, owner: Handle) -> Handle {
    let handle = doc.allocate_handle();
    let field = Field {
        handle,
        owner,
        ..Field::default()
    };
    doc.objects.insert(handle, ObjectType::Field(Box::new(field)));
    handle
}

#[test]
fn r2010_dwg_drops_whole_table_roundtrip_carrier() {
    for version in [DxfVersion::AC1024, DxfVersion::AC1027, DxfVersion::AC1032] {
        let (doc, table) = from_dxf(version);
        let objects = table_objects(&doc);
        assert_eq!(objects, 2, "{version:?}: content and geometry objects");
        // The pinned acadrust writes the carrier as it is (the upstream
        // half of #853). Once this fails, acadrust drops it itself and
        // this module can go.
        assert!(record_of(&reopen(&doc), table).is_some(), "{version:?}");

        let native = prepare(&doc).unwrap().expect("a merged whole table has a native form");
        assert!(record_of(&native.doc, table).is_none(), "{version:?}");
        assert_eq!(table_objects(&native.doc), 0, "{version:?}");
        // Nothing else changes, the table record keeps its content and
        // its extension dictionary, and the model is untouched.
        assert_eq!(native.doc.objects.len() + 3, doc.objects.len(), "{version:?}");
        assert_eq!(native.doc.get_entity(table), doc.get_entity(table), "{version:?}");
        assert!(record_of(&doc, table).is_some());

        let mut read = reopen(&native.doc);
        assert!(record_of(&read, table).is_none(), "{version:?}: saved without carrier");
        assert_eq!(table_objects(&read), 0, "{version:?}");
        let Some(EntityType::Table(saved)) = read.get_entity(table) else {
            panic!("{version:?}: table lost");
        };
        assert_eq!(saved.rows[0].cells[0].text_value(), "A1");
        assert_eq!(saved.rows[1].cells[2].text_value(), "C2");

        native.align(&doc, &mut read).unwrap();
        assert_eq!(record_of(&read, table), record_of(&doc, table), "{version:?}");
        assert_eq!(table_objects(&read), objects, "{version:?}");
        let dictionary = doc.extension_dictionary_handle(table).unwrap();
        assert_eq!(read.objects.get(&dictionary), doc.objects.get(&dictionary), "{version:?}");
    }
}

#[test]
fn fields_of_the_content_pass_to_the_table() {
    let (mut doc, table) = from_dxf(DxfVersion::AC1027);
    let content = content_of(&doc, table);
    let handle = add_field(&mut doc, content);
    // Control: a field the content does not own (here, one of the named
    // object dictionary's field list) is no carrier and keeps its owner.
    let foreign_owner = doc.header.named_objects_dict_handle;
    let other = add_field(&mut doc, foreign_owner);

    let native = prepare(&doc).unwrap().unwrap();
    assert_eq!(owner_of(&native.doc, handle), Some(table));
    assert_eq!(owner_of(&native.doc, other), Some(foreign_owner));
    // The model itself is never touched.
    assert_eq!(owner_of(&doc, handle), Some(content));

    let mut read = native.doc.clone();
    native.align(&doc, &mut read).unwrap();
    assert_eq!(owner_of(&read, handle), Some(content));
    assert_eq!(owner_of(&read, other), Some(foreign_owner));

    // A saved drawing whose field was not passed to the table is refused.
    let mut stale = native.doc.clone();
    if let Some(ObjectType::Field(f)) = stale.objects.get_mut(&handle) {
        f.owner = content;
    }
    let err = native.align(&doc, &mut stale).unwrap_err();
    assert!(err.to_string().contains("not owned by it"), "{err}");
}

#[test]
fn every_table_of_a_large_drawing_passes_its_own_fields() {
    const TABLES: usize = 64;
    let mut doc = CadDocument::with_version(DxfVersion::AC1027);
    for i in 0..TABLES {
        let mut table = Table::new(Vector3::new(i as f64 * 100.0, 0.0, 0.0), 1, 1);
        table.rows[0].cells[0].set_text(&format!("T{i}"));
        doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
    }
    let mut doc = reread_dxf(&doc);
    let tables: Vec<Handle> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Table(t) => Some(t.common.handle),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), TABLES);
    let fields: Vec<(Handle, Handle, Handle)> = tables
        .iter()
        .map(|&table| {
            let content = content_of(&doc, table);
            (table, content, add_field(&mut doc, content))
        })
        .collect();

    let native = prepare(&doc).unwrap().expect("every table is whole");
    assert_eq!(native.carriers.len(), TABLES);
    assert_eq!(table_objects(&native.doc), 0);
    for &(table, _, field) in &fields {
        assert!(record_of(&native.doc, table).is_none());
        assert_eq!(owner_of(&native.doc, field), Some(table), "{field}");
    }
    let mut read = native.doc.clone();
    native.align(&doc, &mut read).unwrap();
    for &(table, content, field) in &fields {
        assert_eq!(record_of(&read, table), record_of(&doc, table));
        assert_eq!(owner_of(&read, field), Some(content), "{field}");
    }
}

#[test]
fn only_an_r2010_dwg_leaves_the_carrier_out() {
    // A DXF before R2007 has no carrier at all (acadrust writes it from
    // AC1021 on), so there is nothing to leave out.
    let (doc, table) = through_dxf(DxfVersion::AC1018);
    assert!(record_of(&doc, table).is_none());
    assert_eq!(table_objects(&doc), 0);
    assert!(prepare(&doc).unwrap().is_none());

    // An R2007 drawing has the carrier, and a DWG before R2010 keeps it:
    // its table record has no room for the modern content.
    let (doc, table) = from_dxf(DxfVersion::AC1021);
    assert_eq!(table_objects(&doc), 2);
    assert!(prepare(&doc).unwrap().is_none());

    // Control: the very same drawing saved as R2010 has its carrier left
    // out, so the version alone decides.
    let mut r2010 = doc.clone();
    r2010.version = DxfVersion::AC1024;
    let native = prepare(&r2010).unwrap().expect("an R2010 DWG holds the table content itself");
    assert!(record_of(&native.doc, table).is_none());
    assert_eq!(table_objects(&native.doc), 0);
}

#[test]
fn carriers_the_table_record_cannot_hold_are_kept() {
    // A content object the reader could not merge (another shape).
    let (mut doc, _) = from_dxf(DxfVersion::AC1027);
    for object in doc.objects.values_mut() {
        if let ObjectType::TableContent(content) = object {
            content.rows.pop();
        }
    }
    assert!(prepare(&doc).unwrap().is_none());
    // A table marked broken whose record holds no breaks of its own: further
    // tables may draw rows it does not have, whatever integer holds the mark.
    for mark in [XRecordValue::Int16(1), XRecordValue::Int32(1)] {
        let (mut doc, table) = from_dxf(DxfVersion::AC1027);
        let flag = xrecord_mut(&mut doc, table)
            .entries
            .iter_mut()
            .find(|e| e.code == 70)
            .unwrap();
        flag.value = mark;
        assert!(prepare(&doc).unwrap().is_none());
    }
    // A content object some other record owns.
    let (mut doc, _) = from_dxf(DxfVersion::AC1027);
    for object in doc.objects.values_mut() {
        if let ObjectType::TableContent(content) = object {
            content.common.owner_handle = Handle::NULL;
        }
    }
    assert!(prepare(&doc).unwrap().is_none());
}

#[test]
fn a_record_with_other_sections_keeps_them() {
    let (mut doc, table) = from_dxf(DxfVersion::AC1027);
    let record = record_of(&doc, table).unwrap();
    let Some(ObjectType::XRecord(x)) = doc.objects.get_mut(&record) else {
        unreachable!()
    };
    x.entries.push(XRecordEntry::string(102, "ACAD_ROUNDTRIP_OTHER"));
    x.entries.push(XRecordEntry::int32(90, 7));
    let native = prepare(&doc).unwrap().unwrap();
    let Some(ObjectType::XRecord(kept)) = native.doc.objects.get(&record) else {
        panic!("record with another section must stay");
    };
    assert_eq!(
        kept.entries,
        vec![
            XRecordEntry::string(102, "ACAD_ROUNDTRIP_OTHER"),
            XRecordEntry::int32(90, 7)
        ]
    );
    assert_eq!(table_objects(&native.doc), 0);
    let mut read = native.doc.clone();
    native.align(&doc, &mut read).unwrap();
    assert_eq!(read.objects.get(&record), doc.objects.get(&record));
    // The other section survives a real save as it was left.
    let mut saved = reopen(&native.doc);
    native.align(&doc, &mut saved).unwrap();
    assert_eq!(saved.objects.get(&record), doc.objects.get(&record));
    assert_eq!(table_objects(&saved), table_objects(&doc));
}

#[test]
fn a_broken_table_drawing_all_its_rows_drops_its_carrier() {
    let (doc, table) = with_carrier(DxfVersion::AC1027, broken_table());
    assert_eq!(
        section_entry(&doc, table, 70).and_then(|v| v.as_i32()),
        Some(1),
        "the DXF must mark the table broken"
    );
    let Some(EntityType::Table(model)) = doc.get_entity(table) else {
        panic!("table lost");
    };
    assert!(!model.break_options.is_empty(), "the reader must merge the breaks");

    let native = prepare(&doc).unwrap().expect("the record holds the breaks and every row");
    assert!(record_of(&native.doc, table).is_none());
    assert_eq!(table_objects(&native.doc), 0);
    let mut read = reopen(&native.doc);
    let Some(EntityType::Table(saved)) = read.get_entity(table) else {
        panic!("table lost");
    };
    assert_eq!(saved.break_options, model.break_options);
    assert_eq!(saved.break_ranges, model.break_ranges);
    assert_eq!(saved.rows[2].cells[1].text_value(), "B3");
    native.align(&doc, &mut read).unwrap();
    assert_eq!(record_of(&read, table), record_of(&doc, table));

    // A part list (330) names further tables drawing rows of this one.
    let mut listed = doc.clone();
    push_to_section(&mut listed, table, XRecordEntry::handle(330, table));
    assert!(prepare(&listed).unwrap().is_none());
}

#[test]
fn a_section_pointing_past_its_content_and_geometry_keeps_its_carrier() {
    let (doc, table) = from_dxf(DxfVersion::AC1027);
    let content = content_of(&doc, table);
    let dictionary = doc.extension_dictionary_handle(table).unwrap();
    // A second content object, a pointer of another kind, and a content
    // pointer that points nowhere would each be left dangling.
    for extra in [
        XRecordEntry::handle(360, content),
        XRecordEntry::handle(340, dictionary),
        XRecordEntry::int32(361, 0),
    ] {
        let mut doc = doc.clone();
        push_to_section(&mut doc, table, extra);
        assert!(prepare(&doc).unwrap().is_none());
    }
    // Control: the section as the DXF has it.
    assert!(prepare(&doc).unwrap().is_some());
}

#[test]
fn align_refuses_a_saved_drawing_that_kept_the_carrier() {
    let (doc, table) = from_dxf(DxfVersion::AC1027);
    let native = prepare(&doc).unwrap().unwrap();
    let mut read = reopen(&doc);
    let err = native.align(&doc, &mut read).unwrap_err();
    assert!(err.to_string().contains("roundtrip record kept"), "{err}");
    assert!(record_of(&read, table).is_some());
}

#[test]
fn dxf_sourced_table_saves_as_r2010_dwg_without_carrier() {
    let (doc, table) = from_dxf(DxfVersion::AC1027);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("table.dwg");
    super::super::publish_document_checked_typed(
        &out,
        true,
        super::super::PublishMode::CreateNew,
        None,
        &doc,
        |read| {
            let issues = super::super::writeback_differences(&doc, read);
            assert!(issues.is_empty(), "{issues:?}");
            Ok(())
        },
    )
    .unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert!(record_of(&saved, table).is_none());
    assert_eq!(table_objects(&saved), 0);
    assert!(matches!(saved.get_entity(table), Some(EntityType::Table(_))));
}

#[test]
fn the_native_copy_is_charged_to_the_memory_budget() {
    let (doc, table) = from_dxf(DxfVersion::AC1024);
    let estimate = crate::doc_loader::estimate_doc_bytes_for_doc(0, &doc);
    assert!(estimate > 0, "a drawing with a table has a resident size");
    let native = prepare(&doc).unwrap().expect("a merged whole table has a native form");
    // Other tests may hold reservations of their own, never fewer.
    assert!(
        crate::memory_budget::current_total_reserved() >= estimate,
        "the copy must stay charged while it lives"
    );
    assert!(record_of(&native.doc, table).is_none());
}

#[test]
fn a_native_copy_over_the_budget_is_refused_before_it_is_made() {
    let (doc, _) = from_dxf(DxfVersion::AC1027);
    let err = crate::memory_budget::with_test_limit(1, || prepare(&doc))
        .expect_err("a one-byte budget holds no copy of the drawing");
    assert!(matches!(err, CadError::ResourceLimit { memory_budget: true, .. }), "{err:?}");
    assert!(err.to_string().contains("DWG table roundtrip projection"), "{err}");
    // The same drawing is copied once the budget holds it.
    assert!(prepare(&doc).unwrap().is_some());
}

#[test]
fn a_drawing_without_carriers_to_drop_reserves_nothing() {
    // Nothing is copied, so even a one-byte budget is enough.
    let (r2007, _) = from_dxf(DxfVersion::AC1021);
    let empty = CadDocument::with_version(DxfVersion::AC1027);
    crate::memory_budget::with_test_limit(1, || {
        assert!(prepare(&r2007).unwrap().is_none());
        assert!(prepare(&empty).unwrap().is_none());
    });
}

#[test]
fn a_budget_refusal_fails_the_dwg_write_and_publishes_nothing() {
    let (doc, _) = from_dxf(DxfVersion::AC1027);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("table.dwg");
    let err = crate::memory_budget::with_test_limit(1, || {
        super::super::publish_document_checked_typed(
            &out,
            true,
            super::super::PublishMode::CreateNew,
            None,
            &doc,
            |_| Ok(()),
        )
    })
    .expect_err("the native copy does not fit a one-byte budget");
    assert!(matches!(err, CadError::ResourceLimit { memory_budget: true, .. }), "{err:?}");
    assert!(err.to_string().contains("DWG table roundtrip projection"), "{err}");
    assert!(!out.exists(), "a refused write must leave no drawing behind");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "no staged file is left");
}
