//! Vertical ObjectDBX class inspection backed by `acadrust::classes::{arch, civil, map3d}`.
//!
//! Exposes structured summaries of registered classes, instantiated entities, and
//! dictionary objects for:
//! - AutoCAD Architecture (`AEC_*` walls, doors, windows, openings, stairs, spaces)
//! - Civil 3D (`AECC_*` TIN surfaces, alignments, profiles, corridors, pipe networks, parcels)
//! - AutoCAD Map 3D (`DMMAP*` / `MAP*` display management and feature-source schemas)

use acadrust::classes::{arch, civil, map3d};
use acadrust::entities::{EntityType, ExtendedEntityData};
use acadrust::objects::ObjectType;
use acadrust::CadDocument;
use serde::{Deserialize, Serialize};

/// A vertical ObjectDBX class entry registered in `doc.classes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisteredVerticalClass {
    pub domain: String,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub application_name: String,
    pub instance_count: i32,
    pub is_an_entity: bool,
    pub was_zombie: bool,
}

/// Straight-wall geometry extracted from an `AEC_WALL` via `ArchEntityData::straight_wall_geometry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallGeometrySummary {
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub length: f64,
    pub width: f64,
    pub height: f64,
}

/// Door / window / opening dimensions extracted via `acadrust::classes::arch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpeningSizeSummary {
    pub width: f64,
    pub height: f64,
}

/// Structured summary of an AutoCAD Architecture (`AEC_*`) entity instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchEntitySummary {
    pub handle: String,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub kind: String,
    pub layer: String,
    pub schema: Option<i16>,
    pub origin: Option<[f64; 3]>,
    pub strings: Vec<String>,
    pub profile_count: usize,
    pub wall_geometry: Option<WallGeometrySummary>,
    pub opening_size: Option<OpeningSizeSummary>,
}

/// Structured summary of a Civil 3D (`AECC_*`) entity instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CivilEntitySummary {
    pub handle: String,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub kind: String,
    pub layer: String,
    pub tin_vertex_count: Option<usize>,
    pub tin_triangle_count: Option<usize>,
    pub alignment_type: Option<String>,
    pub alignment_start_station: Option<f64>,
    pub profile_count: usize,
    pub strings: Vec<String>,
}

/// Structured summary of a vertical dictionary/style object (`AEC_*`, `AECC_*`, or Map 3D).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalObjectSummary {
    pub handle: String,
    pub domain: String,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub kind: String,
}

/// Complete vertical ObjectDBX summary across AutoCAD Architecture, Civil 3D, and Map 3D.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalClassesReport {
    pub has_arch: bool,
    pub has_civil3d: bool,
    pub has_map3d: bool,
    pub registered_arch_classes: Vec<RegisteredVerticalClass>,
    pub registered_civil_classes: Vec<RegisteredVerticalClass>,
    pub registered_map3d_classes: Vec<RegisteredVerticalClass>,
    pub arch_entities: Vec<ArchEntitySummary>,
    pub civil_entities: Vec<CivilEntitySummary>,
    pub vertical_objects: Vec<VerticalObjectSummary>,
}

/// Inspect `doc.classes`, `doc.entities()`, and `doc.objects` using
/// `acadrust::classes::{arch, civil, map3d}` to summarize all vertical
/// AutoCAD Architecture, Civil 3D, and Map 3D schemas and instances.
pub fn inspect_vertical_classes(doc: &CadDocument) -> VerticalClassesReport {
    let mut registered_arch_classes = Vec::new();
    let mut registered_civil_classes = Vec::new();
    let mut registered_map3d_classes = Vec::new();

    for cls in doc.classes.iter() {
        let dxf = cls.dxf_name.as_str();
        if civil::is_civil_name(dxf) {
            registered_civil_classes.push(RegisteredVerticalClass {
                domain: "civil3d".to_string(),
                dxf_name: cls.dxf_name.clone(),
                cpp_class_name: if cls.cpp_class_name.is_empty() {
                    civil::cpp_class_name(dxf).unwrap_or("").to_string()
                } else {
                    cls.cpp_class_name.clone()
                },
                application_name: cls.application_name.clone(),
                instance_count: cls.instance_count,
                is_an_entity: cls.is_an_entity,
                was_zombie: cls.was_zombie,
            });
        } else if arch::is_architecture_name(dxf) {
            registered_arch_classes.push(RegisteredVerticalClass {
                domain: "arch".to_string(),
                dxf_name: cls.dxf_name.clone(),
                cpp_class_name: if cls.cpp_class_name.is_empty() {
                    arch::cpp_class_name(dxf).unwrap_or("").to_string()
                } else {
                    cls.cpp_class_name.clone()
                },
                application_name: cls.application_name.clone(),
                instance_count: cls.instance_count,
                is_an_entity: cls.is_an_entity,
                was_zombie: cls.was_zombie,
            });
        } else if map3d::cpp_class_name(dxf).is_some()
            || cls
                .application_name
                .to_ascii_lowercase()
                .contains("acmap")
        {
            registered_map3d_classes.push(RegisteredVerticalClass {
                domain: "map3d".to_string(),
                dxf_name: cls.dxf_name.clone(),
                cpp_class_name: if cls.cpp_class_name.is_empty() {
                    map3d::cpp_class_name(dxf).unwrap_or("").to_string()
                } else {
                    cls.cpp_class_name.clone()
                },
                application_name: cls.application_name.clone(),
                instance_count: cls.instance_count,
                is_an_entity: cls.is_an_entity,
                was_zombie: cls.was_zombie,
            });
        }
    }

    let mut arch_entities = Vec::new();
    let mut civil_entities = Vec::new();

    for entity in doc.entities() {
        let handle = format!("{:X}", entity.common().handle.value());
        let layer = entity.common().layer.clone();

        match entity {
            EntityType::Extended(ext) => {
                if let ExtendedEntityData::Arch(data) = &ext.data {
                    if let Some(civil_kind) = data.civil_kind() {
                        let decoded = data.decode();
                        let tin = data.tin_surface().or_else(|| data.tin_snapshot());
                        let alignment_type = data.alignment_type().map(|t| format!("{t:?}"));
                        let alignment_start_station = data.alignment_start_station();
                        civil_entities.push(CivilEntitySummary {
                            handle,
                            dxf_name: data.dxf_name.clone(),
                            cpp_class_name: if data.cpp_class_name.is_empty() {
                                civil::cpp_class_name(&data.dxf_name)
                                    .unwrap_or("")
                                    .to_string()
                            } else {
                                data.cpp_class_name.clone()
                            },
                            kind: format!("{civil_kind:?}"),
                            layer,
                            tin_vertex_count: tin.as_ref().map(|t| t.vertices.len()),
                            tin_triangle_count: tin
                                .as_ref()
                                .map(|t| t.visible_triangles().count()),
                            alignment_type,
                            alignment_start_station,
                            profile_count: data.profiles.len(),
                            strings: decoded.strings,
                        });
                    } else {
                        let decoded = data.decode();
                        let wall_geometry = data.straight_wall_geometry().map(|w| {
                            let dx = w.end.x - w.start.x;
                            let dy = w.end.y - w.start.y;
                            let dz = w.end.z - w.start.z;
                            WallGeometrySummary {
                                start: [w.start.x, w.start.y, w.start.z],
                                end: [w.end.x, w.end.y, w.end.z],
                                length: (dx * dx + dy * dy + dz * dz).sqrt(),
                                width: w.width,
                                height: w.height,
                            }
                        });
                        let opening_size = arch::door_size(data)
                            .or_else(|| arch::window_size(data))
                            .or_else(|| arch::opening_size(data))
                            .map(|sz| OpeningSizeSummary {
                                width: sz.width,
                                height: sz.height,
                            });
                        let origin = decoded
                            .placement
                            .as_ref()
                            .map(|p| [p.origin.x, p.origin.y, p.origin.z]);
                        arch_entities.push(ArchEntitySummary {
                            handle,
                            dxf_name: data.dxf_name.clone(),
                            cpp_class_name: if data.cpp_class_name.is_empty() {
                                arch::cpp_class_name(&data.dxf_name)
                                    .unwrap_or("")
                                    .to_string()
                            } else {
                                data.cpp_class_name.clone()
                            },
                            kind: format!("{:?}", data.kind),
                            layer,
                            schema: decoded.schema,
                            origin,
                            strings: decoded.strings,
                            profile_count: data.profiles.len(),
                            wall_geometry,
                            opening_size,
                        });
                    }
                }
            }
            EntityType::Unknown(u) => {
                if let Some(ck) = civil::kind_of(&u.dxf_name) {
                    civil_entities.push(CivilEntitySummary {
                        handle,
                        dxf_name: u.dxf_name.clone(),
                        cpp_class_name: civil::cpp_class_name(&u.dxf_name)
                            .unwrap_or("")
                            .to_string(),
                        kind: format!("{ck:?}"),
                        layer,
                        tin_vertex_count: None,
                        tin_triangle_count: None,
                        alignment_type: None,
                        alignment_start_station: None,
                        profile_count: 0,
                        strings: Vec::new(),
                    });
                } else if let Some(ak) = arch::kind_of(&u.dxf_name) {
                    arch_entities.push(ArchEntitySummary {
                        handle,
                        dxf_name: u.dxf_name.clone(),
                        cpp_class_name: arch::cpp_class_name(&u.dxf_name)
                            .unwrap_or("")
                            .to_string(),
                        kind: format!("{ak:?}"),
                        layer,
                        schema: None,
                        origin: None,
                        strings: Vec::new(),
                        profile_count: 0,
                        wall_geometry: None,
                        opening_size: None,
                    });
                }
            }
            _ => {}
        }
    }

    let mut vertical_objects = Vec::new();
    let mut obj_keys: Vec<_> = doc.objects.keys().copied().collect();
    obj_keys.sort_by_key(|h| h.value());

    for h in obj_keys {
        let Some(obj) = doc.objects.get(&h) else {
            continue;
        };
        let handle = format!("{:X}", h.value());
        match obj {
            ObjectType::Arch(arch_obj) => {
                if let Some(ck) = civil::object_kind_of(&arch_obj.dxf_name) {
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "civil3d".to_string(),
                        dxf_name: arch_obj.dxf_name.clone(),
                        cpp_class_name: arch_obj.cpp_class_name.clone(),
                        kind: format!("{ck:?}"),
                    });
                } else {
                    let ak = arch::kind_of(&arch_obj.dxf_name).unwrap_or(arch::ArchKind::Other);
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "arch".to_string(),
                        dxf_name: arch_obj.dxf_name.clone(),
                        cpp_class_name: arch_obj.cpp_class_name.clone(),
                        kind: format!("{ak:?}"),
                    });
                }
            }
            ObjectType::Unknown { type_name, .. } => {
                if let Some(cpp) = map3d::cpp_class_name(type_name) {
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "map3d".to_string(),
                        dxf_name: type_name.clone(),
                        cpp_class_name: cpp.to_string(),
                        kind: "Map3dObject".to_string(),
                    });
                } else if let Some(ck) = civil::object_kind_of(type_name) {
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "civil3d".to_string(),
                        dxf_name: type_name.clone(),
                        cpp_class_name: civil::cpp_class_name(type_name).unwrap_or("").to_string(),
                        kind: format!("{ck:?}"),
                    });
                } else if let Some(ak) = arch::kind_of(type_name) {
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "arch".to_string(),
                        dxf_name: type_name.clone(),
                        cpp_class_name: arch::cpp_class_name(type_name).unwrap_or("").to_string(),
                        kind: format!("{ak:?}"),
                    });
                }
            }
            _ => {}
        }
    }

    vertical_objects.sort_by(|a, b| {
        (&a.domain, &a.dxf_name, &a.handle).cmp(&(&b.domain, &b.dxf_name, &b.handle))
    });

    let has_arch = !registered_arch_classes.is_empty()
        || !arch_entities.is_empty()
        || vertical_objects.iter().any(|o| o.domain == "arch");
    let has_civil3d = !registered_civil_classes.is_empty()
        || !civil_entities.is_empty()
        || vertical_objects.iter().any(|o| o.domain == "civil3d");
    let has_map3d = !registered_map3d_classes.is_empty()
        || vertical_objects.iter().any(|o| o.domain == "map3d")
        || !doc.object_data_tables().is_empty();

    VerticalClassesReport {
        has_arch,
        has_civil3d,
        has_map3d,
        registered_arch_classes,
        registered_civil_classes,
        registered_map3d_classes,
        arch_entities,
        civil_entities,
        vertical_objects,
    }
}
