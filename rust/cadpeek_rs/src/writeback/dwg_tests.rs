use super::*;
use acadrust::{entities::Insert, objects::ObjectType, tables::BlockRecord, EntityType, Vector3};

#[test]
fn dwg_snapshot_is_exact_and_never_clobbers_or_copies_a_changed_source() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.dwg");
    let out = dir.path().join("copy.dwg");
    let bytes = DwgWriter::write_to_vec(&CadDocument::new()).unwrap();
    fs::write(&src, &bytes).unwrap();
    let version = crate::cache_version::FileVersion::read(&src, None).unwrap();
    let copy = || publish_dwg_snapshot(&src, &out, version, bytes.len() as u64);
    copy().unwrap();
    assert_eq!(fs::read(&out).unwrap(), bytes);
    fs::write(&out, b"existing").unwrap();
    assert!(copy().is_err());
    assert_eq!(fs::read(&out).unwrap(), b"existing");
    fs::remove_file(&out).unwrap();
    fs::write(&src, vec![0; bytes.len()]).unwrap();
    assert!(copy().is_err());
    assert!(!out.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn dwg_rejects_style_loss_and_layer_reordering() {
    let mut doc = CadDocument::new();
    let mut layer = acadrust::tables::Layer::new("Z");
    layer.handle = doc.allocate_handle();
    doc.layers.add(layer).unwrap();
    let mut changed = doc.clone();
    let zero = changed.layers.remove("0").unwrap();
    changed.layers.add(zero).unwrap();
    assert!(dwg::verify(&doc, &changed).is_err());
    let mut changed = doc.clone();
    changed
        .objects
        .retain(|_, o| !matches!(o, ObjectType::MultiLeaderStyle(_)));
    assert!(dwg::verify(&doc, &changed).is_err());
    assert!(dwg::verify(&doc, &doc).is_ok());
}

#[test]
fn dwg_anonymous_insert_requires_same_family_identity_and_transform() {
    let make = |name: &str, id: u64| {
        let mut d = CadDocument::new();
        let mut br = BlockRecord::new(name);
        br.handle = acadrust::Handle::from(id);
        br.flags.anonymous = true;
        d.block_records.add(br).unwrap();
        (d, EntityType::Insert(Box::new(Insert::new(name, Vector3::ZERO))))
    };
    let (doc, a) = make("*U12", 500);
    for (name, h, ok) in [
        ("*U16", 500, true),
        ("*X16", 500, false),
        ("*U16", 501, false),
        ("*U16x", 500, false),
    ] {
        let (other, mut b) = make(name, h);
        assert_eq!(same_entity_geometry(&doc, &other, &a, &b), ok);
        if let EntityType::Insert(i) = &mut b {
            i.rotation = 1.0;
        }
        assert!(!same_entity_geometry(&doc, &other, &a, &b));
    }
}

#[test]
fn dwg_table_style_only_allows_removal_of_stale_bit() {
    use acadrust::objects::{TableStyle, TableStyleFlags};
    let mut original = TableStyle::standard();
    original.flags = TableStyleFlags::from_bits_retain(8);
    original.modern_unknown_long1 = 8;
    let object = |s: TableStyle| ObjectType::TableStyle(Box::new(s));
    let mut clean = original.clone();
    clean.flags = TableStyleFlags::empty();
    clean.modern_unknown_long1 = 0;
    let before = object(original);
    let after = object(clean.clone());
    assert!(dwg::same_style(Some(&before), Some(&after), acadrust::DxfVersion::AC1024));
    assert!(!dwg::same_style(Some(&after), Some(&before), acadrust::DxfVersion::AC1024));
    clean.modern_unknown_long1 = 8;
    let legacy = object(clean.clone());
    assert!(dwg::same_style(Some(&before), Some(&legacy), acadrust::DxfVersion::AC1021));
    assert!(!dwg::same_style(Some(&before), Some(&legacy), acadrust::DxfVersion::AC1024));
    clean.horizontal_margin += 1.0;
    assert!(!dwg::same_style(Some(&before), Some(&object(clean.clone())), acadrust::DxfVersion::AC1021));
    clean.modern_unknown_long1 = 0;
    assert!(!dwg::same_style(Some(&before), Some(&object(clean)), acadrust::DxfVersion::AC1024));
}

#[test]
fn named_table_rows_resolve_only_the_unchanged_default_text_style() {
    use acadrust::{objects::TableStyle, DwgReader, DxfVersion, Handle};
    fn style(doc: &mut CadDocument, h: Handle) -> &mut TableStyle {
        let Some(ObjectType::TableStyle(s)) = doc.objects.get_mut(&h) else {
            panic!()
        };
        s
    }
    for version in [DxfVersion::AC1027, DxfVersion::AC1032] {
        let sample = CadDocument::with_version(version);
        let roundtrip = |doc: &CadDocument| {
            DwgReader::from_stream(std::io::Cursor::new(DwgWriter::write_to_vec(doc).unwrap()))
                .read()
                .unwrap()
        };
        let mut doc = roundtrip(&sample);
        let h = doc
            .objects
            .values()
            .find_map(|o| match o {
                ObjectType::TableStyle(s) if s.name == "Standard" => Some(s.handle),
                _ => None,
            })
            .unwrap();
        let src = style(&mut doc, h);
        for (_, cell) in &mut src.modern_overrides {
            cell.cell_style.content_format.text_style = Handle::NULL;
        }
        src.set_all_text_styles("Standard", None);
        doc.text_styles.get_mut("Standard").unwrap().last_height = 0.0;
        let out = roundtrip(&doc);
        assert!(r12::same_style_reference(&doc, &out, h));
        assert!(!r12::same_style_reference(&out, &doc, h));

        let mut changed = out.clone();
        style(&mut changed, h).data_row_style.text_style_handle = None;
        assert!(!r12::same_style_reference(&doc, &changed, h));
        let mut changed = out.clone();
        style(&mut changed, h).modern_overrides[0]
            .1
            .cell_style
            .content_format
            .text_style = h;
        assert!(!r12::same_style_reference(&doc, &changed, h));
        let mut changed = out.clone();
        style(&mut changed, h).horizontal_margin += 1.0;
        assert!(!r12::same_style_reference(&doc, &changed, h));
        let mut changed = out.clone();
        changed.text_styles.get_mut("Standard").unwrap().font_file = "other.shx".into();
        assert!(!r12::same_style_reference(&doc, &changed, h));
        let mut explicit = doc.clone();
        style(&mut explicit, h).modern_overrides[0]
            .1
            .cell_style
            .content_format
            .property_override_flags =
            acadrust::objects::TableCellStylePropertyFlags::TEXT_STYLE.bits();
        assert!(!r12::same_style_reference(
            &explicit,
            &roundtrip(&explicit),
            h
        ));
        style(&mut doc, h).modern_overrides[0]
            .1
            .cell_style
            .content_format
            .text_style = h;
        assert!(!r12::same_style_reference(&doc, &out, h));
    }
}

#[test]
fn incomplete_dwg_source_blocks_reencoding_even_when_readback_would_match() {
    use crate::doc_loader::ProbeInfo;
    assert!(!incomplete_source(&ProbeInfo::default()));
    for probe in [
        ProbeInfo { skipped_records: 1, ..Default::default() },
        ProbeInfo { recovered_errors: 1, ..Default::default() },
        ProbeInfo { invalid_entities: 1, ..Default::default() },
        ProbeInfo { unknown_entities: 1, ..Default::default() },
    ] {
        assert!(incomplete_source(&probe));
    }
}

#[test]
fn dwg_rejects_changed_code_page_even_when_text_decodes_identically() {
    let mut doc = CadDocument::new();
    doc.header.code_page = "ANSI_936".into();
    let mut saved = doc.clone();
    assert!(dwg::verify(&doc, &saved).is_ok());
    for page in ["GB2312", "ANSI_1252"] {
        saved.header.code_page = page.into();
        assert!(dwg::verify(&doc, &saved).is_err());
    }
}

/// Every inventory refusal names its stage once and keeps one error class. Returns the cause.
#[track_caller]
fn inventory_refusal(result: Result<(), crate::CadError>, stage: &str) -> String {
    let e = result.unwrap_err();
    assert_eq!(e.code(), cad_runtime::error_classify::CadErrorCode::LossyWriteRefused);
    let text = e.to_string();
    let why = text
        .strip_prefix(&format!("LOSSY_WRITE_REFUSED: DWG {stage} inventory: "))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(!why.is_empty() && !why.contains("LOSSY_WRITE_REFUSED") && !why.contains("inventory: "));
    why.to_owned()
}

#[test]
fn raw_inventory_detects_loss_even_when_both_high_level_models_agree() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.dwg");
    let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1024);
    let mut layer = acadrust::tables::Layer::new("Unused @ 1");
    layer.handle = doc.allocate_handle();
    let layer_id = layer.handle.value();
    doc.layers.add(layer).unwrap();
    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    let mut insert = Insert::new("TAG", Vector3::ZERO);
    let end = doc.allocate_handle();
    insert.seqend_handle = Some(end);
    let owner = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    fs::write(&src, DwgWriter::write_to_vec(&doc).unwrap()).unwrap();
    let original = acadrust::DwgReader::from_file(&src).unwrap().read().unwrap();
    inventory::source(&src, &original).unwrap();
    let mut changed = original.clone();
    changed.layers.remove("Unused @ 1").unwrap();
    assert!(dwg::verify(&changed, &changed).is_ok());
    assert_eq!(
        inventory_refusal(inventory::source(&src, &changed), "source"),
        format!("LAYER_CONTROL mismatch at {layer_id:X}")
    );
    let mut changed = original.clone();
    let Some(EntityType::Insert(i)) = changed.get_entity_mut(owner) else {
        panic!("test INSERT missing");
    };
    i.seqend_handle = None;
    assert_eq!(
        inventory_refusal(inventory::source(&src, &changed), "source"),
        format!(
            "SEQEND mismatch on INSERT {:X}: raw Some({}), model None",
            owner.value(),
            end.value()
        )
    );
    let out = dir.path().join("changed.dwg");
    let mut tx = WritebackTransaction::new(&out, true, PublishMode::CreateNew);
    tx.stage_document(&changed, |_| Ok(())).unwrap();
    let staged = inventory::staged(tx.staged_path().unwrap(), &original);
    assert_eq!(
        inventory_refusal(staged, "staged"),
        format!(
            "SEQEND mismatch on INSERT {:X}: raw None, model Some({})",
            owner.value(),
            end.value()
        )
    );
    drop(tx);
    assert!(!out.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    fs::write(&src, b"AC1024").unwrap();
    inventory_refusal(inventory::source(&src, &original), "source");
}

#[test]
fn native_3d_polyline_marker_cannot_be_renumbered() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("polyline.dwg");
    let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1032);
    let line = acadrust::entities::Polyline3D::from_points(vec![Vector3::ZERO, Vector3::UNIT_Z]);
    let h = doc.add_entity(EntityType::Polyline3D(Box::new(line))).unwrap();
    fs::write(&src, DwgWriter::write_to_vec(&doc).unwrap()).unwrap();
    let mut loaded = acadrust::DwgReader::from_file(&src).unwrap().read().unwrap();
    inventory::source(&src, &loaded).unwrap();
    let replacement = loaded.allocate_handle();
    if let Some(EntityType::Polyline3D(p)) = loaded.get_entity_mut(h) {
        p.seqend_handle = Some(replacement);
    }
    assert!(inventory::staged(&src, &loaded).is_err());
    if let Some(EntityType::Polyline3D(p)) = loaded.get_entity_mut(h) {
        p.seqend_handle = None;
    }
    assert!(inventory::source(&src, &loaded).is_err());
}

#[test]
fn native_mesh_marker_cannot_be_renumbered_or_forgotten() {
    use acadrust::entities::polygon_mesh::{PolygonMesh, PolygonMeshVertex};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("mesh.dwg");
    let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1015);
    let mut mesh = PolygonMesh::new();
    mesh.m_vertex_count = 2;
    mesh.n_vertex_count = 2;
    mesh.vertices = [
        Vector3::ZERO,
        Vector3::UNIT_X,
        Vector3::UNIT_Y,
        Vector3::UNIT_X + Vector3::UNIT_Y,
    ]
    .into_iter()
    .map(PolygonMeshVertex::at)
    .collect();
    let h = doc.add_entity(EntityType::PolygonMesh(mesh)).unwrap();
    fs::write(&src, DwgWriter::write_to_vec(&doc).unwrap()).unwrap();
    let mut loaded = acadrust::DwgReader::from_file(&src)
        .unwrap()
        .read()
        .unwrap();
    inventory::source(&src, &loaded).unwrap();
    inventory::staged(&src, &loaded).unwrap();
    let replacement = loaded.allocate_handle();
    for marker in [Some(replacement), None] {
        if let Some(EntityType::PolygonMesh(m)) = loaded.get_entity_mut(h) {
            m.seqend_handle = marker;
        }
        assert!(inventory::source(&src, &loaded).is_err());
        if marker.is_some() {
            assert!(inventory::staged(&src, &loaded).is_err());
        }
    }
}

#[test]
fn r12_uses_ordered_layer_indices_but_never_remaps_stored_entities() {
    let mut d = CadDocument::with_version(acadrust::DxfVersion::AC1009);
    d.dwg_source_version = Some(d.version);
    for name in ["A", "B"] {
        let mut layer = acadrust::tables::Layer::new(name);
        layer.handle = d.allocate_handle();
        d.layers.add(layer).unwrap();
    }
    let h = d.add_entity(EntityType::Line(acadrust::entities::Line::new())).unwrap();
    let mut saved = d.clone();
    let shifted = saved.allocate_handle();
    saved.layers.get_mut("A").unwrap().handle = shifted;
    assert!(dwg::verify(&d, &saved).is_ok());
    saved.dwg_source_version = None;
    assert!(dwg::verify(&d, &saved).is_err());
    saved.dwg_source_version = Some(d.version);
    let layer = saved.layers.remove("A").unwrap();
    saved.layers.add(layer).unwrap();
    assert!(dwg::verify(&d, &saved).is_err());

    let mut moved = d.clone();
    moved.get_entity_mut(h).unwrap().common_mut().layer = "B".into();
    assert!(!writeback_differences(&d, &moved).is_empty());
    let mut reassigned = d.clone();
    let paper = d.block_records.get("*Paper_Space").unwrap().handle;
    reassigned.get_entity_mut(h).unwrap().common_mut().owner_handle = paper;
    assert!(!writeback_differences(&d, &reassigned).is_empty());
}

#[test]
fn dwg_mleader_proxy_requires_exact_type_payload_and_references() {
    use acadrust::objects::{ProxyObject, ProxyPayload};
    let mut doc = CadDocument::new();
    let (id, owner) = doc.objects.iter().find_map(|(id, obj)| match obj {
        ObjectType::MultiLeaderStyle(s) => Some((*id, s.owner_handle)),
        _ => None,
    }).unwrap();
    let proxy = ProxyObject {
        handle: id,
        owner,
        dxf_subclass: "cn:AcDbMLeaderStyle".into(),
        payload: ProxyPayload::from_bytes(&[0x55]),
        ..Default::default()
    };
    let object = |p| ObjectType::ProxyObject(Box::new(p));
    doc.objects.insert(id, object(proxy.clone()));
    assert!(dwg::verify(&doc, &doc).is_ok());
    for p in [
        ProxyObject { payload: ProxyPayload::from_bytes(&[0x54]), ..proxy.clone() },
        ProxyObject { reactors: vec![owner], ..proxy.clone() },
        ProxyObject { dxf_subclass: "cn:AcDbMLeaderStyleOther".into(), ..proxy.clone() },
        ProxyObject { from_dxf: true, ..proxy },
    ] {
        let mut changed = doc.clone();
        changed.objects.insert(id, object(p));
        assert!(dwg::verify(&doc, &changed).is_err());
    }
    for class in ["cn:AcDbMLeaderStyleOther", "AcDbTableStyle"] {
        doc.objects.insert(id, object(ProxyObject {
            handle: id, owner, dxf_subclass: class.into(), ..Default::default()
        }));
        assert!(dwg::verify(&doc, &doc).is_err());
    }
}
