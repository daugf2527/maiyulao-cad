use acadrust::classes::DxfClass;
use acadrust::entities::{
    EntityCommon, EntityType, ExtendedEntity, ExtendedEntityData, UnknownEntity,
};
use acadrust::objects::ProxyPayload;
use acadrust::types::DxfVersion;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter};
use cad_enablers::inspect_vertical_classes;
use serde_json::json;
use std::io::Cursor;

fn add_proxy(doc: &mut CadDocument, class_id: i32, subclass: &str) {
    use acadrust::entities::ProxyEntityData;
    doc.add_entity(EntityType::Extended(Box::new(ExtendedEntity {
        common: EntityCommon::new(),
        data: ExtendedEntityData::Proxy(ProxyEntityData {
            proxy_id: 498,
            class_id,
            dxf_subclass: subclass.into(),
            version: 0,
            dwg_version: 0,
            maintenance_version: 0,
            from_dxf: false,
            graphics: ProxyPayload::from_bytes(&[8, 0, 0, 0, 0, 0, 0, 0]),
            payload: ProxyPayload::default(),
            text_payload: ProxyPayload::default(),
            object_ids: vec![],
            dxf_data: vec![],
        }),
    })))
    .unwrap();
}

fn register_class(doc: &mut CadDocument, class: DxfClass) -> i32 {
    let name = class.dxf_name.clone();
    doc.classes.add_or_update(class);
    i32::from(doc.classes.get_by_name(&name).unwrap().class_number)
}

#[test]
fn groups_opaque_arch_proxy_classes_after_real_dxf_and_dwg_reads() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let wall = register_class(&mut doc, DxfClass::new_entity("AEC_WALL", "AecDbWall"));
    let door = register_class(&mut doc, DxfClass::new_entity("AEC_DOOR", "AecDbDoor"));
    let civil = register_class(
        &mut doc,
        DxfClass::new_entity("AECC_TIN_SURFACE", "AeccDbTinSurface"),
    );
    for id in [wall, door, wall, civil, 0] {
        add_proxy(&mut doc, id, "");
    }

    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let dwg = DwgWriter::write_to_vec(&doc).unwrap();
    let from_dxf = DxfReader::from_reader(Cursor::new(dxf))
        .unwrap()
        .read()
        .unwrap();
    let from_dwg = DwgReader::from_stream(Cursor::new(dwg)).read().unwrap();
    for (format, read) in [("DXF", from_dxf), ("DWG", from_dwg)] {
        let report = inspect_vertical_classes(&read);
        assert!(
            report.arch_entities.is_empty(),
            "{format}: proxies are not decoded walls"
        );
        assert!(
            read.entities().any(|e| matches!(e, EntityType::Extended(ext)
                if matches!(&ext.data, ExtendedEntityData::Proxy(_)))),
            "{format}: fixture contains opaque proxies"
        );
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(
            value["opaque_arch_entities_by_class"],
            json!({"AEC_DOOR": 1, "AEC_WALL": 2}),
            "{format}"
        );
        assert_eq!(value["has_arch"], true, "{format}");
    }
}

#[test]
fn reports_explicit_names_without_inventing_a_class_or_semantics() {
    let mut doc = CadDocument::new();
    let wall = register_class(&mut doc, DxfClass::new_entity("AEC_WALL", "AecDbWall"));
    let value = serde_json::to_value(inspect_vertical_classes(&doc)).unwrap();
    assert!(value.get("opaque_arch_entities_by_class").is_none());
    assert_eq!(value["has_arch"], false, "registered but unused");

    let style = register_class(&mut doc, DxfClass::new("AEC_WALL_STYLE", "AecDbWallStyle"));
    add_proxy(&mut doc, style, "");
    add_proxy(&mut doc, wall, " AecDbDoor ");
    add_proxy(&mut doc, wall, "ForeignCustom");
    add_proxy(&mut doc, 0, "");
    for name in ["AEC_NEW_ENTITY", "ACAD_PROXY_ENTITY", "DWG_TYPE_867"] {
        doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new(name))))
            .unwrap();
    }
    let value = serde_json::to_value(inspect_vertical_classes(&doc)).unwrap();
    assert_eq!(
        value["opaque_arch_entities_by_class"],
        json!({"AEC_NEW_ENTITY": 1, "AecDbDoor": 1})
    );
    assert_eq!(value["arch_entities"], json!([]));
}
