//! Production `CustomObjectEnabler` implementations for ObjectDBX-equivalent vertical CAD classes.
//!
//! Provides 4 compile-time zero-copy enablers registered via [`default_enabler_registry`]:
//! 1. [`TarchEnabler`]: TianZheng (TArch) `TCH_*` / `TDB*` / `TARCH*` architectural entities.
//! 2. [`AcadArchEnabler`]: AutoCAD Architecture (`AEC_*`) walls, doors, windows, openings, spaces.
//! 3. [`Civil3dEnabler`]: AutoCAD Civil 3D (`AECC_*`) TIN surfaces, alignments, profiles, pipes.
//! 4. [`Map3dEnabler`]: AutoCAD Map 3D (`DMMAP*`, `ADE_OBJECTDATA`, `ACMAP*`) GIS feature entities.

use acadrust::classes::{arch, civil, map3d};
use acadrust::entities::{EntityType, ExtendedEntityData};
use acadrust::objects::ObjectDataValue;
use acadrust::CadDocument;
use cad_plugin_api::{
    CustomEntityRawView, CustomObjectEnabler, EnablerOutput, EnablerRegistry,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

/// Copy any pre-decoded structured payload injected under `raw.xdata[key]` (first JSON object)
/// into `props` so `CustomObjectEnabler::decode_entity` surfaces full native protocol metrics.
fn merge_structured_xdata(raw: &CustomEntityRawView, xdata_key: &str, props: &mut BTreeMap<String, Value>) {
    if let Some(vals) = raw.xdata.get(xdata_key) {
        for v in vals {
            if let Some(obj) = v.as_object() {
                for (k, val) in obj {
                    props.insert(k.clone(), val.clone());
                }
            }
        }
    }
}

fn classify_tarch_kind(dxf_up: &str, cpp_up: &str) -> &'static str {
    let combined = if !dxf_up.is_empty() { dxf_up } else { cpp_up };
    if combined.contains("WALL") {
        "wall"
    } else if combined.contains("DOOR") || combined.contains("WINDOW") || combined.contains("OPENING") {
        "opening"
    } else if combined.contains("AXIS") || combined.contains("GRID") {
        "axis"
    } else if combined.contains("COLUMN") {
        "column"
    } else if combined.contains("ELEVATION") || combined.contains("LEVEL") {
        "elevation"
    } else if combined.contains("TEXT") || combined.contains("MTEXT") || combined.contains("DIM") {
        "annotation"
    } else if combined.contains("STAIR") {
        "stair"
    } else if combined.contains("SPACE") || combined.contains("ROOM") {
        "space"
    } else {
        "custom_tarch"
    }
}

/// TianZheng (TArch) custom object enabler (`TCH_*` / `TDB*` / `TARCH*`).
#[derive(Debug, Default, Clone, Copy)]
pub struct TarchEnabler;

impl CustomObjectEnabler for TarchEnabler {
    fn id(&self) -> &'static str {
        "enabler-tarch"
    }

    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool {
        let d = dxf_name.trim().to_ascii_uppercase();
        let c = cpp_class_name.trim().to_ascii_uppercase();
        d.starts_with("TCH_")
            || d.starts_with("TDB")
            || d.starts_with("TARCH")
            || c.starts_with("TDB")
            || c.starts_with("TCH_")
            || c.contains("TIANZHENG")
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let d_up = raw.dxf_name.to_ascii_uppercase();
        let c_up = raw.cpp_class_name.to_ascii_uppercase();
        let kind = classify_tarch_kind(&d_up, &c_up);
        let mut props: BTreeMap<String, Value> = BTreeMap::new();
        props.insert("vendor".into(), json!("tarch"));
        props.insert("entity_kind".into(), json!(kind));
        props.insert("dxf_name".into(), json!(raw.dxf_name));
        props.insert("layer".into(), json!(raw.layer));
        props.insert("xdata_apps".into(), json!(raw.xdata.keys().cloned().collect::<Vec<_>>()));
        props.insert("raw_bytes_len".into(), json!(raw.raw_bytes.len()));
        merge_structured_xdata(raw, "__tarch_decoded__", &mut props);

        let mut warnings = Vec::new();
        if raw.raw_graphics_primitives.is_empty()
            && raw.raw_bytes.is_empty()
            && !raw.xdata.contains_key("__tarch_decoded__")
        {
            warnings.push(format!(
                "TarchEnabler: '{}' (handle={:#x}) has no cached proxy graphics or binary payload",
                raw.dxf_name, raw.handle
            ));
        }

        EnablerOutput {
            primitives: raw.raw_graphics_primitives.clone(),
            semantic_props: props,
            warnings,
        }
    }
}

/// AutoCAD Architecture (`AEC_*`) custom object enabler backed by `acadrust::classes::arch`.
#[derive(Debug, Default, Clone, Copy)]
pub struct AcadArchEnabler;

impl CustomObjectEnabler for AcadArchEnabler {
    fn id(&self) -> &'static str {
        "enabler-acad-arch"
    }

    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool {
        let d = dxf_name.trim();
        let d_up = d.to_ascii_uppercase();
        let c = cpp_class_name.trim().to_ascii_uppercase();
        if civil::is_civil_name(d) || d_up.starts_with("AECC_") || c.starts_with("AECCDB") {
            return false;
        }
        arch::is_architecture_name(d) || d_up.starts_with("AEC_") || c.starts_with("AECDB")
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let d_up = raw.dxf_name.to_ascii_uppercase();
        let arch_kind = if d_up.contains("WALL") {
            "wall"
        } else if d_up.contains("DOOR") {
            "door"
        } else if d_up.contains("WINDOW") {
            "window"
        } else if d_up.contains("OPENING") {
            "opening"
        } else if d_up.contains("SPACE") {
            "space"
        } else if d_up.contains("STAIR") {
            "stair"
        } else {
            "aec_object"
        };
        let mut props: BTreeMap<String, Value> = BTreeMap::new();
        props.insert("vendor".into(), json!("autodesk_arch"));
        props.insert("arch_kind".into(), json!(arch_kind));
        props.insert("dxf_name".into(), json!(raw.dxf_name));
        props.insert(
            "cpp_class_name".into(),
            json!(if raw.cpp_class_name.is_empty() {
                arch::cpp_class_name(&raw.dxf_name).unwrap_or("")
            } else {
                raw.cpp_class_name.as_str()
            }),
        );
        props.insert("layer".into(), json!(raw.layer));
        props.insert("xdata_apps".into(), json!(raw.xdata.keys().cloned().collect::<Vec<_>>()));
        merge_structured_xdata(raw, "__acadrust_arch__", &mut props);

        EnablerOutput {
            primitives: raw.raw_graphics_primitives.clone(),
            semantic_props: props,
            warnings: Vec::new(),
        }
    }
}

/// AutoCAD Civil 3D (`AECC_*`) custom object enabler backed by `acadrust::classes::civil`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Civil3dEnabler;

impl CustomObjectEnabler for Civil3dEnabler {
    fn id(&self) -> &'static str {
        "enabler-civil3d"
    }

    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool {
        let d = dxf_name.trim();
        let c = cpp_class_name.trim().to_ascii_uppercase();
        civil::is_civil_name(d)
            || d.to_ascii_uppercase().starts_with("AECC_")
            || c.starts_with("AECCDB")
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let d_up = raw.dxf_name.to_ascii_uppercase();
        let civil_kind = if d_up.contains("SURFACE") || d_up.contains("TIN") {
            "tin_surface"
        } else if d_up.contains("ALIGNMENT") {
            "alignment"
        } else if d_up.contains("PROFILE") {
            "profile"
        } else if d_up.contains("CORRIDOR") {
            "corridor"
        } else if d_up.contains("PIPE") || d_up.contains("STRUCTURE") {
            "pipe_network"
        } else if d_up.contains("PARCEL") {
            "parcel"
        } else {
            "civil_object"
        };
        let mut props: BTreeMap<String, Value> = BTreeMap::new();
        props.insert("vendor".into(), json!("autodesk_civil3d"));
        props.insert("civil_kind".into(), json!(civil_kind));
        props.insert("dxf_name".into(), json!(raw.dxf_name));
        props.insert(
            "cpp_class_name".into(),
            json!(if raw.cpp_class_name.is_empty() {
                civil::cpp_class_name(&raw.dxf_name).unwrap_or("")
            } else {
                raw.cpp_class_name.as_str()
            }),
        );
        props.insert("layer".into(), json!(raw.layer));
        props.insert("xdata_apps".into(), json!(raw.xdata.keys().cloned().collect::<Vec<_>>()));
        merge_structured_xdata(raw, "__acadrust_civil__", &mut props);

        EnablerOutput {
            primitives: raw.raw_graphics_primitives.clone(),
            semantic_props: props,
            warnings: Vec::new(),
        }
    }
}

/// AutoCAD Map 3D (`DMMAP*` / `ADE_OBJECTDATA` / `ACMAP*`) GIS custom object enabler.
#[derive(Debug, Default, Clone, Copy)]
pub struct Map3dEnabler;

impl CustomObjectEnabler for Map3dEnabler {
    fn id(&self) -> &'static str {
        "enabler-map3d"
    }

    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool {
        let d = dxf_name.trim();
        let d_up = d.to_ascii_uppercase();
        let c_up = cpp_class_name.trim().to_ascii_uppercase();
        map3d::cpp_class_name(d).is_some()
            || d_up.starts_with("DMMAP")
            || d_up.starts_with("ADE_OBJECTDATA")
            || d_up.starts_with("ACMAP")
            || c_up.starts_with("ACMAP")
            || c_up.contains("DMMAP")
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let od_tables: Vec<String> = raw
            .xdata
            .keys()
            .filter(|k| {
                let u = k.to_ascii_uppercase();
                u.starts_with("ADE_PROJECTION") || u.starts_with("ADE_") || u.contains("OBJECTDATA")
            })
            .cloned()
            .collect();
        let mut props: BTreeMap<String, Value> = BTreeMap::new();
        props.insert("vendor".into(), json!("autodesk_map3d"));
        props.insert("map_kind".into(), json!("gis_feature"));
        props.insert("dxf_name".into(), json!(raw.dxf_name));
        props.insert(
            "cpp_class_name".into(),
            json!(if raw.cpp_class_name.is_empty() {
                map3d::cpp_class_name(&raw.dxf_name).unwrap_or("")
            } else {
                raw.cpp_class_name.as_str()
            }),
        );
        props.insert("layer".into(), json!(raw.layer));
        props.insert("object_data_apps".into(), json!(od_tables));
        merge_structured_xdata(raw, "__acadrust_map3d__", &mut props);

        EnablerOutput {
            primitives: raw.raw_graphics_primitives.clone(),
            semantic_props: props,
            warnings: Vec::new(),
        }
    }
}

/// Build the deterministic default [`EnablerRegistry`] with all 4 built-in ObjectDBX enablers.
pub fn default_enabler_registry() -> EnablerRegistry {
    let mut reg = EnablerRegistry::new();
    reg.register(TarchEnabler);
    reg.register(AcadArchEnabler);
    reg.register(Civil3dEnabler);
    reg.register(Map3dEnabler);
    reg
}

/// One decoded custom entity sample produced by [`decode_document_custom_entities`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodedCustomEntitySample {
    pub handle: String,
    pub enabler_id: String,
    pub semantic_props: BTreeMap<String, Value>,
}

/// Summary report of all document custom entities decoded through [`default_enabler_registry`]
/// backed by real `acadrust::classes::{arch, civil, map3d}` and `CadDocument::object_data`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentEnablersReport {
    pub matched_total: usize,
    pub by_enabler: BTreeMap<String, usize>,
    pub samples: Vec<DecodedCustomEntitySample>,
}

/// Decode all vertical custom entities in `doc` (`AEC_*`, `AECC_*`, `DMMAP*`/Map 3D `ObjectData`,
/// and `TCH_*`/`TDb*` proxies) using `acadrust::classes::{arch, civil, map3d}` and
/// [`default_enabler_registry`]. Callers may supply an optional `extra_tarch_props` map
/// keyed by entity handle to enrich TianZheng entities with decoded DXF group geometry.
pub fn decode_document_custom_entities(
    doc: &CadDocument,
    extra_tarch_props: &HashMap<u64, Value>,
    max_entities: usize,
    max_samples: usize,
) -> DocumentEnablersReport {
    let od_tables = doc.object_data_tables();
    let table_map: HashMap<acadrust::types::Handle, &acadrust::objects::ObjectDataTable> =
        od_tables.iter().map(|(h, t)| (*h, t)).collect();

    let mut raw_views: Vec<CustomEntityRawView> = Vec::new();
    for ent in doc.entities() {
        if raw_views.len() >= max_entities {
            break;
        }
        let h_val = ent.common().handle.value();
        let layer = ent.common().layer.clone();
        let mut xdata: BTreeMap<String, Vec<Value>> = ent
            .common()
            .extended_data
            .records()
            .iter()
            .map(|rec| (rec.application_name.clone(), Vec::new()))
            .collect();

        if let Some(tarch_val) = extra_tarch_props.get(&h_val) {
            xdata.insert("__tarch_decoded__".to_string(), vec![tarch_val.clone()]);
        }

        // Check Map 3D ObjectData attached to ANY entity (even standard LINE/LWPOLYLINE)
        let od_attachments = doc.object_data(ent.common().handle);
        if !od_attachments.is_empty() {
            let mut records_json = Vec::new();
            for att in &od_attachments {
                if let Some(tbl) = table_map.get(&att.table) {
                    let mut fields_map = serde_json::Map::new();
                    for (f, v) in tbl.fields.iter().zip(&att.values) {
                        let jv = match v {
                            ObjectDataValue::Real(x) => json!(x),
                            ObjectDataValue::Integer(i) => json!(i),
                            ObjectDataValue::Character(s) => json!(s),
                        };
                        fields_map.insert(f.name.clone(), jv);
                    }
                    records_json.push(json!({
                        "table": tbl.name,
                        "values": fields_map,
                    }));
                }
            }
            if !records_json.is_empty() {
                xdata.insert(
                    "__acadrust_map3d__".to_string(),
                    vec![json!({ "object_data_records": records_json })],
                );
            }
        }

        match ent {
            EntityType::Extended(ex) => match &ex.data {
                ExtendedEntityData::Arch(data) => {
                    if let Some(civil_kind) = data.civil_kind() {
                        let mut cobj = serde_json::Map::new();
                        cobj.insert("native_decoded".into(), json!(true));
                        cobj.insert("native_civil_kind".into(), json!(format!("{civil_kind:?}")));
                        if let Some(sname) = data.surface_name() {
                            cobj.insert("surface_name".into(), json!(sname));
                        }
                        if let Some(tin) = data.tin_surface().or_else(|| data.tin_snapshot()) {
                            cobj.insert("tin_vertices".into(), json!(tin.vertices.len()));
                            cobj.insert(
                                "tin_triangles".into(),
                                json!(tin.visible_triangles().count()),
                            );
                        }
                        if let Some(grid) = data.grid_surface() {
                            if let Some((lo, hi)) = grid.elevation_range() {
                                cobj.insert("grid_elevation_range".into(), json!([lo, hi]));
                            }
                        }
                        if let Some(at) = data.alignment_type() {
                            cobj.insert("alignment_type".into(), json!(format!("{at:?}")));
                        }
                        if let Some(st) = data.alignment_start_station() {
                            cobj.insert("alignment_start_station".into(), json!(st));
                        }
                        if let Some(els) = data.alignment_elements() {
                            cobj.insert("alignment_elements".into(), json!(els.len()));
                        }
                        let pvis = data.profile_pvis();
                        if !pvis.is_empty() {
                            cobj.insert("profile_pvi_count".into(), json!(pvis.len()));
                        }
                        if let Some(np) = data.network_part_name() {
                            cobj.insert("network_part_name".into(), json!(np));
                        }
                        if let Some(sp) = data.structure_position() {
                            cobj.insert("structure_position".into(), json!([sp.x, sp.y, sp.z]));
                        }
                        let baselines = data.corridor_baselines();
                        if !baselines.is_empty() {
                            cobj.insert("corridor_baseline_count".into(), json!(baselines.len()));
                        }
                        xdata.insert("__acadrust_civil__".into(), vec![Value::Object(cobj)]);
                    } else {
                        let mut aobj = serde_json::Map::new();
                        aobj.insert("native_decoded".into(), json!(true));
                        aobj.insert("native_arch_kind".into(), json!(format!("{:?}", data.kind)));
                        if let Some(w) = data.straight_wall_geometry() {
                            let dx = w.end.x - w.start.x;
                            let dy = w.end.y - w.start.y;
                            let dz = w.end.z - w.start.z;
                            aobj.insert(
                                "wall_geometry".into(),
                                json!({
                                    "start": [w.start.x, w.start.y, w.start.z],
                                    "end": [w.end.x, w.end.y, w.end.z],
                                    "length": (dx * dx + dy * dy + dz * dz).sqrt(),
                                    "width": w.width,
                                    "height": w.height,
                                }),
                            );
                        }
                        if let Some(op) = arch::door_size(data)
                            .or_else(|| arch::window_size(data))
                            .or_else(|| arch::opening_size(data))
                        {
                            aobj.insert(
                                "opening_size".into(),
                                json!({ "width": op.width, "height": op.height }),
                            );
                        }
                        if let Some(st) = arch::stair_size(data) {
                            aobj.insert(
                                "stair_size".into(),
                                json!({ "run": st.run, "width": st.width, "height": st.height }),
                            );
                        }
                        if let Some(mb) = arch::member_size(data) {
                            aobj.insert(
                                "member_size".into(),
                                json!({ "length": mb.length, "breadth": mb.breadth, "depth": mb.depth }),
                            );
                        }
                        if let Some(mv) = arch::MvBlockRef::decode(data) {
                            aobj.insert(
                                "mvblock".into(),
                                json!({
                                    "name": mv.name,
                                    "guid": mv.guid,
                                    "view_block_count": mv.view_blocks.len(),
                                }),
                            );
                        }
                        let anchored = arch::entities_anchored_to(doc, ent.common().handle);
                        if !anchored.is_empty() {
                            let handles: Vec<String> =
                                anchored.into_iter().map(|h| format!("{:X}", h.value())).collect();
                            aobj.insert("anchored_entity_handles".into(), json!(handles));
                        }
                        xdata.insert("__acadrust_arch__".into(), vec![Value::Object(aobj)]);
                    }
                    raw_views.push(CustomEntityRawView {
                        handle: h_val,
                        dxf_name: data.dxf_name.clone(),
                        cpp_class_name: data.cpp_class_name.clone(),
                        layer,
                        xdata,
                        ..Default::default()
                    });
                }
                ExtendedEntityData::Proxy(p) => {
                    if !p.dxf_subclass.is_empty() {
                        raw_views.push(CustomEntityRawView {
                            handle: h_val,
                            dxf_name: p.dxf_subclass.clone(),
                            cpp_class_name: p.dxf_subclass.clone(),
                            layer,
                            xdata,
                            ..Default::default()
                        });
                    }
                }
                _ => {
                    if xdata.contains_key("__acadrust_map3d__") {
                        raw_views.push(CustomEntityRawView {
                            handle: h_val,
                            dxf_name: "ADE_OBJECTDATA".to_string(),
                            cpp_class_name: "AcMapObjectData".to_string(),
                            layer,
                            xdata,
                            ..Default::default()
                        });
                    }
                }
            },
            EntityType::Unknown(u) => {
                raw_views.push(CustomEntityRawView {
                    handle: h_val,
                    dxf_name: u.dxf_name.clone(),
                    cpp_class_name: u.dxf_name.clone(),
                    layer,
                    xdata,
                    ..Default::default()
                });
            }
            _ => {
                if xdata.contains_key("__acadrust_map3d__") {
                    raw_views.push(CustomEntityRawView {
                        handle: h_val,
                        dxf_name: "ADE_OBJECTDATA".to_string(),
                        cpp_class_name: "AcMapObjectData".to_string(),
                        layer,
                        xdata,
                        ..Default::default()
                    });
                }
            }
        }
    }

    let reg = default_enabler_registry();
    let decoded = reg.decode_batch(&raw_views);
    let mut by_enabler: BTreeMap<String, usize> = BTreeMap::new();
    let mut samples: Vec<DecodedCustomEntitySample> = Vec::new();
    for item in decoded {
        if let Some(eid) = item.enabler_id {
            *by_enabler.entry(eid.clone()).or_insert(0) += 1;
            if samples.len() < max_samples {
                samples.push(DecodedCustomEntitySample {
                    handle: format!("{:X}", item.handle),
                    enabler_id: eid,
                    semantic_props: item.output.semantic_props,
                });
            }
        }
    }
    let matched_total = by_enabler.values().sum();
    DocumentEnablersReport {
        matched_total,
        by_enabler,
        samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cad_plugin_api::CanonicalPrimitiveDto;

    #[test]
    fn test_default_enabler_registry_decodes_all_four_vertical_vendors() {
        let reg = default_enabler_registry();
        assert_eq!(reg.len(), 4);
        assert_eq!(
            reg.ids(),
            vec![
                "enabler-tarch",
                "enabler-acad-arch",
                "enabler-civil3d",
                "enabler-map3d",
            ]
        );

        let batch = vec![
            CustomEntityRawView {
                handle: 0x101,
                dxf_name: "TCH_WALL".into(),
                cpp_class_name: "TDbWall".into(),
                layer: "WALL".into(),
                raw_graphics_primitives: vec![CanonicalPrimitiveDto::Line {
                    start: [0.0, 0.0],
                    end: [3000.0, 0.0],
                    layer: Some("WALL".into()),
                    aci_color: Some(7),
                    lineweight_mm: Some(0.35),
                    linetype: Some("CONTINUOUS".into()),
                }],
                ..Default::default()
            },
            CustomEntityRawView {
                handle: 0x102,
                dxf_name: "AEC_WALL".into(),
                cpp_class_name: "AecDbWall".into(),
                layer: "A-WALL".into(),
                ..Default::default()
            },
            CustomEntityRawView {
                handle: 0x103,
                dxf_name: "AECC_TIN_SURFACE".into(),
                cpp_class_name: "AeccDbSurfaceTin".into(),
                layer: "C-TOPO".into(),
                ..Default::default()
            },
            CustomEntityRawView {
                handle: 0x104,
                dxf_name: "ADE_OBJECTDATA".into(),
                cpp_class_name: "AcMapObjectData".into(),
                layer: "GIS-PARCEL".into(),
                ..Default::default()
            },
        ];

        let decoded = reg.decode_batch(&batch);
        assert_eq!(decoded[0].enabler_id.as_deref(), Some("enabler-tarch"));
        assert_eq!(decoded[0].output.semantic_props["entity_kind"], "wall");
        assert_eq!(decoded[0].output.primitives.len(), 1);

        assert_eq!(decoded[1].enabler_id.as_deref(), Some("enabler-acad-arch"));
        assert_eq!(decoded[1].output.semantic_props["arch_kind"], "wall");

        assert_eq!(decoded[2].enabler_id.as_deref(), Some("enabler-civil3d"));
        assert_eq!(decoded[2].output.semantic_props["civil_kind"], "tin_surface");

        assert_eq!(decoded[3].enabler_id.as_deref(), Some("enabler-map3d"));
        assert_eq!(decoded[3].output.semantic_props["map_kind"], "gis_feature");
    }
}
