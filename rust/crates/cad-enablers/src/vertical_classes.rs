//! Vertical ObjectDBX class inspection backed by `acadrust::classes::{arch, civil, map3d}`.
//!
//! Exposes structured summaries of registered classes, instantiated entities, and
//! dictionary objects for:
//! - AutoCAD Architecture (`AEC_*` walls, doors, windows, openings, stairs, spaces)
//! - Civil 3D (`AECC_*` TIN surfaces, alignments, profiles, corridors, pipe networks, parcels)
//! - AutoCAD Map 3D (`DMMAP*` / `MAP*` display management and feature-source schemas)

use acadrust::classes::aec;
use acadrust::classes::aec::{arch, civil};
use acadrust::classes::map3d;
use acadrust::entities::{EntityType, ExtendedEntityData};
use acadrust::objects::ObjectType;
use acadrust::CadDocument;

/// Whether a DXF class name is of the AEC family: `AEC*`, `AAEC*` or `ABST_*`,
/// trimmed and case-insensitive.
///
/// Broader than `acadrust::classes::toolset_of` on purpose: it also takes the
/// `AECC_*` (Civil) and `AECIDB*` (Raster) names, so every caller rules Civil
/// out on its own first. Shared by the class inspection here and
/// [`crate::enablers_impl::AcadArchEnabler`].
pub(crate) fn is_architecture_name(dxf_name: &str) -> bool {
    let upper = dxf_name.trim().to_ascii_uppercase();
    upper.starts_with("AEC") || upper.starts_with("AAEC") || upper.starts_with("ABST_")
}
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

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

/// Stair dimensions extracted via `acadrust::classes::arch::stair_size`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StairSizeSummary {
    pub run: f64,
    pub width: f64,
    pub height: f64,
}

/// Structural member (beam/column) dimensions extracted via `acadrust::classes::arch::member_size`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberSizeSummary {
    pub length: f64,
    pub breadth: f64,
    pub depth: f64,
}

/// Multi-View Block reference summary extracted via `acadrust::classes::arch::MvBlockRef::decode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MvBlockRefSummary {
    pub name: String,
    pub guid: String,
    pub definition_handle: String,
    pub view_block_count: usize,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stair_size: Option<StairSizeSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_size: Option<MemberSizeSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mvblock: Option<MvBlockRefSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchored_entity_handles: Vec<String>,
}

/// Structured summary of a Civil 3D (`AECC_*`) entity instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CivilEntitySummary {
    pub handle: String,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub kind: String,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_name: Option<String>,
    pub tin_vertex_count: Option<usize>,
    pub tin_triangle_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_elevation_range: Option<[f64; 2]>,
    pub alignment_type: Option<String>,
    pub alignment_start_station: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment_element_count: Option<usize>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub alignment_geometry_points_count: usize,
    pub profile_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub profile_pvi_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub profile_polyline_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_part_name: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub pipe_part_field_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure_position: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub corridor_baseline_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corridor_point_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_stormwater: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_parcel_segment: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_grading: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub label_stations: Vec<f64>,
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
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub cogo_point_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub point_group_count: usize,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// Continuous connected wall chain extracted via `acadrust::classes::arch::continuous_walls`
/// and `continuous_wall_outline` (matching `acadrust/examples/architecture.rs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuousWallChainSummary {
    pub segment_handles: Vec<String>,
    pub width: f64,
    pub height: f64,
    pub centerline_points: Vec<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outline_points: Vec<[f64; 3]>,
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
    /// Document-wide counts by retained source class for opaque Architecture
    /// entities only. These names do not indicate that geometry or semantic
    /// fields were decoded.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub opaque_arch_entities_by_class: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continuous_wall_chains: Vec<ContinuousWallChainSummary>,
    pub civil_entities: Vec<CivilEntitySummary>,
    pub vertical_objects: Vec<VerticalObjectSummary>,
}

fn classify_toolset_object(
    handle: String,
    arch_obj: &acadrust::classes::ToolsetObject,
) -> VerticalObjectSummary {
    let cogo_point_count = arch_obj.cogo_points().len();
    let point_group_count = arch_obj.point_group_numbers().len();
    if let Some(ck) = civil::object_kind_of(&arch_obj.dxf_name) {
        VerticalObjectSummary {
            handle,
            domain: "civil3d".to_string(),
            dxf_name: arch_obj.dxf_name.clone(),
            cpp_class_name: arch_obj.cpp_class_name.clone(),
            kind: format!("{ck:?}"),
            cogo_point_count,
            point_group_count,
        }
    } else if let Some(cpp) = map3d::cpp_class_name(&arch_obj.dxf_name) {
        VerticalObjectSummary {
            handle,
            domain: "map3d".to_string(),
            dxf_name: arch_obj.dxf_name.clone(),
            cpp_class_name: if arch_obj.cpp_class_name.is_empty() {
                cpp.to_string()
            } else {
                arch_obj.cpp_class_name.clone()
            },
            kind: "Map3dObject".to_string(),
            cogo_point_count,
            point_group_count,
        }
    } else {
        let ak = arch::kind_of(&arch_obj.dxf_name).unwrap_or(arch::ArchKind::Other);
        VerticalObjectSummary {
            handle,
            domain: "arch".to_string(),
            dxf_name: arch_obj.dxf_name.clone(),
            cpp_class_name: arch_obj.cpp_class_name.clone(),
            kind: format!("{ak:?}"),
            cogo_point_count,
            point_group_count,
        }
    }
}

/// Inspect `doc.classes`, `doc.entities()`, and `doc.objects` using
/// `acadrust::classes::{aec::{arch, civil}, map3d}` to summarize all vertical
/// AutoCAD Architecture, Civil 3D, and Map 3D schemas and instances.
pub fn inspect_vertical_classes(doc: &CadDocument) -> VerticalClassesReport {
    let mut registered_arch_classes = Vec::new();
    let mut registered_civil_classes = Vec::new();
    let mut registered_map3d_classes = Vec::new();
    let mut proxy_class_names = HashMap::new();

    for cls in doc.classes.iter() {
        let dxf = cls.dxf_name.as_str();
        // acadrust resolves DXF group 91 into the document's class numbers
        // while loading. An object-only or ambiguous class ID is not a name.
        if cls.class_number >= 500 {
            proxy_class_names
                .entry(i32::from(cls.class_number))
                .and_modify(|name| *name = None)
                .or_insert(cls.is_an_entity.then_some(dxf));
        }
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
        } else if is_architecture_name(dxf) {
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
    let mut opaque_arch_entities_by_class = BTreeMap::new();

    for entity in doc.entities() {
        let opaque_class = match entity {
            EntityType::Unknown(unknown) => Some(unknown.dxf_name.as_str()),
            EntityType::Extended(ext) => match &ext.data {
                ExtendedEntityData::Proxy(proxy) => {
                    let stored_name = proxy.dxf_subclass.trim();
                    if stored_name.is_empty() {
                        proxy_class_names.get(&proxy.class_id).copied().flatten()
                    } else {
                        Some(stored_name)
                    }
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(name) = opaque_class.map(str::trim).filter(|name| {
            is_architecture_name(name) && !civil::is_civil_name(name)
        }) {
            *opaque_arch_entities_by_class
                .entry(name.to_string())
                .or_insert(0) += 1;
        }

        let handle = format!("{:X}", entity.common().handle.value());
        let layer = entity.common().layer.clone();

        match entity {
            EntityType::Extended(ext) => {
                if let Some((_, data)) = ext.data.toolset_record() {
                    if let Some(civil_kind) = data.civil_kind() {
                        let decoded = data.decode();
                        let tin = data.tin_surface().or_else(|| data.tin_snapshot());
                        let grid_elevation_range = data
                            .grid_surface()
                            .and_then(|g| g.elevation_range())
                            .map(|(lo, hi)| [lo, hi]);
                        let alignment_type = data.alignment_type().map(|t| format!("{t:?}"));
                        let alignment_start_station = data.alignment_start_station();
                        let alignment_element_count =
                            data.alignment_elements().map(|els| els.len());
                        let alignment_geometry_points_count =
                            data.alignment_geometry_points().len();
                        let profile_pvi_count = data.profile_pvis().len();
                        let profile_polyline_count = data.profile_polylines().len();
                        let network_part_name = data.network_part_name();
                        let pipe_part_field_count = data.pipe_part_fields().len();
                        let structure_position = data
                            .structure_position()
                            .map(|p| [p.x, p.y, p.z]);
                        let corridor_baseline_count = data.corridor_baselines().len();
                        let mut corridor_point_codes = data.corridor_point_codes();
                        corridor_point_codes.truncate(32);
                        let has_stormwater = data.stormwater().is_some();
                        let has_parcel_segment = data.parcel_segment_geometry().is_some();
                        let has_grading = data.grading().is_some();
                        let mut label_stations = data.label_stations();
                        label_stations.truncate(32);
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
                            surface_name: data.surface_name(),
                            tin_vertex_count: tin.as_ref().map(|t| t.vertices.len()),
                            tin_triangle_count: tin
                                .as_ref()
                                .map(|t| t.visible_triangles().count()),
                            grid_elevation_range,
                            alignment_type,
                            alignment_start_station,
                            alignment_element_count,
                            alignment_geometry_points_count,
                            profile_count: data.profiles.len(),
                            profile_pvi_count,
                            profile_polyline_count,
                            network_part_name,
                            pipe_part_field_count,
                            structure_position,
                            corridor_baseline_count,
                            corridor_point_codes,
                            has_stormwater,
                            has_parcel_segment,
                            has_grading,
                            label_stations,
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
                        let stair_size = arch::stair_size(data).map(|st| StairSizeSummary {
                            run: st.run,
                            width: st.width,
                            height: st.height,
                        });
                        let member_size = arch::member_size(data).map(|mb| MemberSizeSummary {
                            length: mb.length,
                            breadth: mb.breadth,
                            depth: mb.depth,
                        });
                        let mvblock = aec::MvBlockRef::decode(data).map(|mv| MvBlockRefSummary {
                            name: mv.name,
                            guid: mv.guid,
                            definition_handle: format!("{:X}", mv.definition.value()),
                            view_block_count: mv.view_blocks.len(),
                        });
                        let anchored_entity_handles: Vec<String> =
                            aec::entities_anchored_to(doc, entity.common().handle)
                                .into_iter()
                                .map(|ah| format!("{:X}", ah.value()))
                                .collect();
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
                            kind: format!("{:?}", arch::kind_of(&data.dxf_name).unwrap_or(arch::ArchKind::Other)),
                            layer,
                            schema: decoded.schema,
                            origin,
                            strings: decoded.strings,
                            profile_count: data.profiles.len(),
                            wall_geometry,
                            opening_size,
                            stair_size,
                            member_size,
                            mvblock,
                            anchored_entity_handles,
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
                        surface_name: None,
                        tin_vertex_count: None,
                        tin_triangle_count: None,
                        grid_elevation_range: None,
                        alignment_type: None,
                        alignment_start_station: None,
                        alignment_element_count: None,
                        alignment_geometry_points_count: 0,
                        profile_count: 0,
                        profile_pvi_count: 0,
                        profile_polyline_count: 0,
                        network_part_name: None,
                        pipe_part_field_count: 0,
                        structure_position: None,
                        corridor_baseline_count: 0,
                        corridor_point_codes: Vec::new(),
                        has_stormwater: false,
                        has_parcel_segment: false,
                        has_grading: false,
                        label_stations: Vec::new(),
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
                        stair_size: None,
                        member_size: None,
                        mvblock: None,
                        anchored_entity_handles: Vec::new(),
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
            other if other.toolset_record().is_some() => {
                if let Some((_, arch_obj)) = other.toolset_record() {
                    vertical_objects.push(classify_toolset_object(handle, arch_obj));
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
                        cogo_point_count: 0,
                        point_group_count: 0,
                    });
                } else if let Some(ck) = civil::object_kind_of(type_name) {
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "civil3d".to_string(),
                        dxf_name: type_name.clone(),
                        cpp_class_name: civil::cpp_class_name(type_name).unwrap_or("").to_string(),
                        kind: format!("{ck:?}"),
                        cogo_point_count: 0,
                        point_group_count: 0,
                    });
                } else if let Some(ak) = arch::kind_of(type_name) {
                    vertical_objects.push(VerticalObjectSummary {
                        handle,
                        domain: "arch".to_string(),
                        dxf_name: type_name.clone(),
                        cpp_class_name: arch::cpp_class_name(type_name).unwrap_or("").to_string(),
                        kind: format!("{ak:?}"),
                        cogo_point_count: 0,
                        point_group_count: 0,
                    });
                }
            }
            _ => {}
        }
    }

    vertical_objects.sort_by(|a, b| {
        (&a.domain, &a.dxf_name, &a.handle).cmp(&(&b.domain, &b.dxf_name, &b.handle))
    });

    // Require real entity/object instances (or `instance_count > 0`) so stale 0-instance
    // template class registrations in non-AEC drawings never cause false-positive domain flags.
    let has_arch = !arch_entities.is_empty()
        || !opaque_arch_entities_by_class.is_empty()
        || vertical_objects.iter().any(|o| o.domain == "arch")
        || registered_arch_classes.iter().any(|c| c.instance_count > 0);
    let has_civil3d = !civil_entities.is_empty()
        || vertical_objects.iter().any(|o| o.domain == "civil3d")
        || registered_civil_classes.iter().any(|c| c.instance_count > 0);
    let has_map3d = vertical_objects.iter().any(|o| o.domain == "map3d")
        || registered_map3d_classes.iter().any(|c| c.instance_count > 0)
        || !doc.object_data_tables().is_empty();

    // Extract connected wall chains & exact wall outlines via `acadrust::classes::arch::continuous_walls`
    let continuous_wall_chains: Vec<ContinuousWallChainSummary> = arch::continuous_walls(doc)
        .into_iter()
        .map(|chain| {
            let outline_points = arch::continuous_wall_outline(&chain.points, chain.width)
                .unwrap_or_default()
                .into_iter()
                .map(|p| [p.x, p.y, p.z])
                .collect();
            ContinuousWallChainSummary {
                segment_handles: chain
                    .handles
                    .into_iter()
                    .map(|h| format!("{:X}", h.value()))
                    .collect(),
                width: chain.width,
                height: chain.height,
                centerline_points: chain.points.into_iter().map(|p| [p.x, p.y, p.z]).collect(),
                outline_points,
            }
        })
        .collect();

    VerticalClassesReport {
        has_arch,
        has_civil3d,
        has_map3d,
        registered_arch_classes,
        registered_civil_classes,
        registered_map3d_classes,
        arch_entities,
        opaque_arch_entities_by_class,
        continuous_wall_chains,
        civil_entities,
        vertical_objects,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_architecture_name_keeps_the_whole_aec_prefix_family() {
        // Narrower `toolset_of` would call these Raster, Civil and Mep; the
        // class inspection and the AcadArch enabler still take them as AEC.
        for name in [
            "AEC_WALL",
            "AECS_MEMBER",
            "AECB_DUCT",
            "ABST_PIPE",
            "AAEC_BASE",
            "AECIDBIMAGEDEF",
            "AECC_TIN_SURFACE",
            "AEC_VENDOR_UNKNOWN",
            "  aec_wall \t",
            "abst_x",
        ] {
            assert!(is_architecture_name(name), "{name:?} is of the AEC family");
        }
        for name in ["", "   ", "AE", "ABST", "ABSTX", "TCH_WALL", "ACPP_PIPE", "XAEC_WALL"] {
            assert!(!is_architecture_name(name), "{name:?} is not of the AEC family");
        }
        // Civil is ruled out by the callers, not here.
        let arch = crate::enablers_impl::AcadArchEnabler;
        use cad_plugin_api::CustomObjectEnabler;
        assert!(arch.matches_dxf_class("AECIDBIMAGEDEF", ""));
        assert!(arch.matches_dxf_class("ABST_PIPE", ""));
        assert!(!arch.matches_dxf_class("AECC_TIN_SURFACE", ""));
    }

    #[test]
    fn test_stage3_arch_continuous_wall() {
        // Native Arch wall creation + `continuous_walls` + `continuous_wall_outline`
        let doc = acadrust::classes::aec::arch::wall(
            acadrust::types::Vector3::new(0.0, 0.0, 0.0),
            acadrust::types::Vector3::new(5000.0, 0.0, 0.0),
            240.0,
            3000.0,
            None,
        )
        .expect("create arch wall doc");
        let rep = inspect_vertical_classes(&doc);
        assert!(rep.has_arch);
        assert_eq!(rep.continuous_wall_chains.len(), 1);
        assert!((rep.continuous_wall_chains[0].width - 240.0).abs() < 1e-6);
        assert!(rep.continuous_wall_chains[0].outline_points.len() >= 4);
    }
}
