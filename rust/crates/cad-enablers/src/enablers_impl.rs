//! Production `CustomObjectEnabler` implementations for ObjectDBX-equivalent vertical CAD classes.
//!
//! Provides 4 compile-time zero-copy enablers registered via [`default_enabler_registry`]:
//! 1. [`TarchEnabler`]: TianZheng (TArch) `TCH_*` / `TDB*` / `TARCH*` architectural entities.
//! 2. [`AcadArchEnabler`]: AutoCAD Architecture (`AEC_*`) walls, doors, windows, openings, spaces.
//! 3. [`Civil3dEnabler`]: AutoCAD Civil 3D (`AECC_*`) TIN surfaces, alignments, profiles, pipes.
//! 4. [`Map3dEnabler`]: AutoCAD Map 3D (`DMMAP*`, `ADE_OBJECTDATA`, `ACMAP*`) GIS feature entities.

use acadrust::classes::{arch, civil, map3d};
use cad_plugin_api::{
    CustomEntityRawView, CustomObjectEnabler, EnablerOutput, EnablerRegistry,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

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

        let mut warnings = Vec::new();
        if raw.raw_graphics_primitives.is_empty() && raw.raw_bytes.is_empty() {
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
