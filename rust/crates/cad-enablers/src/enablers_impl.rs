//! Production `CustomObjectEnabler` implementations for ObjectDBX-equivalent vertical CAD classes.
//!
//! Provides 4 compile-time zero-copy enablers registered via [`default_enabler_registry`]:
//! 1. [`TarchEnabler`]: TianZheng (TArch) `TCH_*` / `TDB*` / `TARCH*` architectural entities.
//! 2. [`AcadArchEnabler`]: AutoCAD Architecture (`AEC_*`) walls, doors, windows, openings, spaces.
//! 3. [`Civil3dEnabler`]: AutoCAD Civil 3D (`AECC_*`) TIN surfaces, alignments, profiles, pipes.
//! 4. [`Map3dEnabler`]: AutoCAD Map 3D (`DMMAP*`, `ADE_OBJECTDATA`, `ACMAP*`) GIS feature entities.

use crate::vertical_classes::is_architecture_name;
use acadrust::classes::aec;
use acadrust::classes::aec::arch::ArchKind;
use acadrust::classes::aec::civil::CivilKind;
use acadrust::classes::aec::{arch, civil};
use acadrust::classes::map3d;
use acadrust::entities::proxy_graphics::{
    CheckedProxyGraphicRecord, CheckedProxyGraphics, ProxyGraphicCommand,
};
use acadrust::entities::{EntityType, ExtendedEntityData};
use acadrust::objects::ObjectDataValue;
use acadrust::CadDocument;
use cad_plugin_api::{
    CanonicalPrimitiveDto, CustomEntityRawView, CustomObjectEnabler, EnablerOutput, EnablerRegistry,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

/// Single source of truth for TianZheng Architecture (`TCH_*` / `TDb*` / `TArch`) class names.
pub fn is_tarch_class_name(name: &str) -> bool {
    let up = name.trim().to_ascii_uppercase();
    up.starts_with("TCH_")
        || up.starts_with("TDB")
        || up.starts_with("TARCH")
        || up.contains("TARCH")
        || up.contains("TIANZHENG")
}

/// Extract drawable canonical primitives from an AcGi proxy graphics stream via
/// `acadrust::entities::proxy_graphics::CheckedProxyGraphics`.
///
/// `ProxyGraphicCommand::Extents` (bounding-box-only placeholders) are explicitly excluded so
/// proxy bounding boxes are NEVER counted as usable geometry primitives.
fn extract_proxy_primitives_from_acgi(
    bytes: &[u8],
    layer: &str,
    max_prims: usize,
) -> Vec<CanonicalPrimitiveDto> {
    if bytes.is_empty() || max_prims == 0 {
        return Vec::new();
    }
    let Ok(checked) = CheckedProxyGraphics::decode_checked(bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rec in checked.records {
        if out.len() >= max_prims {
            break;
        }
        match rec {
            CheckedProxyGraphicRecord::UnicodeText(ut) => {
                if !ut.text.trim().is_empty()
                    && ut.position.x.is_finite()
                    && ut.position.y.is_finite()
                {
                    out.push(CanonicalPrimitiveDto::Text {
                        position: [ut.position.x, ut.position.y],
                        content: ut.text,
                        height: ut.height.abs(),
                        rotation_rad: 0.0,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                    });
                }
            }
            CheckedProxyGraphicRecord::Command(cmd) => match cmd {
            ProxyGraphicCommand::Extents(_) => {
                // Proxy extents are placeholder bounding boxes, never drawable/measurable geometry.
            }
            ProxyGraphicCommand::Circle { center, radius, .. }
                if center.x.is_finite()
                    && center.y.is_finite()
                    && radius.is_finite()
                    && radius > 0.0 =>
            {
                out.push(CanonicalPrimitiveDto::Circle {
                    center: [center.x, center.y],
                    radius,
                    layer: Some(layer.to_string()),
                    aci_color: None,
                    lineweight_mm: None,
                    linetype: None,
                });
            }
            ProxyGraphicCommand::CircularArc {
                center,
                radius,
                start_direction,
                sweep_angle,
                ..
            } if center.x.is_finite()
                && center.y.is_finite()
                && radius.is_finite()
                && radius > 0.0
                && sweep_angle.is_finite() =>
            {
                let start_ang = start_direction.y.atan2(start_direction.x);
                out.push(CanonicalPrimitiveDto::Arc {
                    center: [center.x, center.y],
                    radius,
                    start_angle_rad: start_ang,
                    end_angle_rad: start_ang + sweep_angle,
                    layer: Some(layer.to_string()),
                    aci_color: None,
                    lineweight_mm: None,
                    linetype: None,
                });
            }
            ProxyGraphicCommand::Polyline(pts)
            | ProxyGraphicCommand::PolylineWithNormal { vertices: pts, .. } => {
                let p2: Vec<[f64; 2]> = pts
                    .into_iter()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                    .map(|p| [p.x, p.y])
                    .collect();
                if p2.len() >= 2 {
                    out.push(CanonicalPrimitiveDto::Polyline2D {
                        points: p2,
                        bulges: Vec::new(),
                        closed: false,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                        lineweight_mm: None,
                        linetype: None,
                    });
                }
            }
            ProxyGraphicCommand::Polygon(pts) => {
                let p2: Vec<[f64; 2]> = pts
                    .into_iter()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                    .map(|p| [p.x, p.y])
                    .collect();
                if p2.len() >= 3 {
                    out.push(CanonicalPrimitiveDto::Polyline2D {
                        points: p2,
                        bulges: Vec::new(),
                        closed: true,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                        lineweight_mm: None,
                        linetype: None,
                    });
                }
            }
            ProxyGraphicCommand::LwPolyline(lwp) => {
                let p2: Vec<[f64; 2]> = lwp
                    .points
                    .iter()
                    .copied()
                    .filter(|[x, y]| x.is_finite() && y.is_finite())
                    .collect();
                if p2.len() >= 2 {
                    let closed = (lwp.flags & 0x01) != 0;
                    out.push(CanonicalPrimitiveDto::Polyline2D {
                        points: p2,
                        bulges: lwp.bulges.clone(),
                        closed,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                        lineweight_mm: None,
                        linetype: None,
                    });
                }
            }
            ProxyGraphicCommand::Shell { vertices, .. }
            | ProxyGraphicCommand::Mesh { vertices, .. } => {
                let p2: Vec<[f64; 2]> = vertices
                    .into_iter()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                    .map(|p| [p.x, p.y])
                    .collect();
                if p2.len() >= 2 {
                    out.push(CanonicalPrimitiveDto::Polyline2D {
                        points: p2,
                        bulges: Vec::new(),
                        closed: false,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                        lineweight_mm: None,
                        linetype: None,
                    });
                }
            }
            ProxyGraphicCommand::StyledUnicodeText(txt) => {
                if !txt.text.trim().is_empty()
                    && txt.position.x.is_finite()
                    && txt.position.y.is_finite()
                {
                    out.push(CanonicalPrimitiveDto::Text {
                        position: [txt.position.x, txt.position.y],
                        content: txt.text,
                        height: txt.height.abs(),
                        rotation_rad: 0.0,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                    });
                }
            }
            ProxyGraphicCommand::LegacyText(txt) => {
                let s = String::from_utf8_lossy(&txt.text).trim().to_string();
                if !s.is_empty() && txt.position.x.is_finite() && txt.position.y.is_finite() {
                    out.push(CanonicalPrimitiveDto::Text {
                        position: [txt.position.x, txt.position.y],
                        content: s,
                        height: txt.height.abs(),
                        rotation_rad: 0.0,
                        layer: Some(layer.to_string()),
                        aci_color: None,
                    });
                }
            }
            _ => {}
            },
            _ => {}
        }
    }
    out
}

fn arch_kind_label(dxf_name: &str) -> &'static str {
    if let Some(k) = arch::kind_of(dxf_name) {
        return match k {
            ArchKind::Wall => "wall",
            ArchKind::Door => "door",
            ArchKind::Window => "window",
            ArchKind::Opening => "opening",
            ArchKind::Space => "space",
            ArchKind::Stair => "stair",
            ArchKind::Railing => "railing",
            ArchKind::Slab => "slab",
            ArchKind::RoofSlab | ArchKind::Roof => "roof",
            ArchKind::CurtainWall | ArchKind::CurtainWallUnit => "curtain_wall",
            ArchKind::WindowAssembly => "window_assembly",
            ArchKind::ColumnGrid | ArchKind::CeilingGrid | ArchKind::LayoutGrid => "grid",
            ArchKind::MultiViewBlock | ArchKind::MaskBlock => "mvblock",
            ArchKind::Dimension => "dimension",
            ArchKind::Schedule => "schedule",
            ArchKind::Zone | ArchKind::Area | ArchKind::AreaGroup => "area",
            _ => "aec_object",
        };
    }
    let d_up = dxf_name.to_ascii_uppercase();
    if d_up.contains("WALL") {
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
    }
}

fn civil_kind_label(dxf_name: &str) -> &'static str {
    if let Some(k) = civil::kind_of(dxf_name) {
        match k {
            CivilKind::TinSurface => return "tin_surface",
            CivilKind::GridSurface => return "grid_surface",
            CivilKind::Alignment => return "alignment",
            CivilKind::Profile | CivilKind::ProfileView => return "profile",
            CivilKind::Corridor | CivilKind::Assembly | CivilKind::Subassembly => {
                return "corridor"
            }
            CivilKind::Parcel => return "parcel",
            CivilKind::SampleLineGroup => return "sample_line_group",
            CivilKind::Label => return "label",
            CivilKind::Other => {}
        }
    }
    let d_up = dxf_name.to_ascii_uppercase();
    if d_up.contains("SURFACE") || d_up.contains("TIN") {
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
    }
}

fn geometry_status_from_flags(has_native_geom: bool, usable_primitives: usize) -> &'static str {
    if has_native_geom {
        "native_decoded"
    } else if usable_primitives > 0 {
        "proxy_graphics_only"
    } else {
        "metadata_only"
    }
}

/// Shared capability descriptor separating the three orthogonal dimensions of custom-object
/// decoding:
/// 1. **Recognition**: identifying vendor/kind/enabler for the class.
/// 2. **Semantics**: extracting structured business/GIS attributes (e.g. Map3D ObjectData).
/// 3. **Geometry**: extracting exact native geometry or drawable proxy primitives that can be
///    rendered or measured.
pub struct EnablerOutputSpec<'a> {
    pub enabler_name: &'a str,
    pub enabler_id: &'a str,
    pub vendor: &'a str,
    pub kind_field: &'a str,
    pub kind_value: &'a str,
    pub cpp_fallback: Option<&'a str>,
    pub xdata_payload_key: &'a str,
    pub has_semantics: bool,
    pub semantics_source: Option<&'a str>,
    pub has_native_geometry: bool,
}

pub fn build_enabler_output(
    raw: &CustomEntityRawView,
    spec: EnablerOutputSpec<'_>,
    mut extra_props: BTreeMap<String, Value>,
) -> EnablerOutput {
    let mut props: BTreeMap<String, Value> = BTreeMap::new();
    props.insert("vendor".into(), json!(spec.vendor));
    props.insert(spec.kind_field.into(), json!(spec.kind_value));
    props.insert("dxf_name".into(), json!(raw.dxf_name));
    if let Some(cpp_fb) = spec.cpp_fallback {
        props.insert(
            "cpp_class_name".into(),
            json!(if raw.cpp_class_name.is_empty() {
                cpp_fb
            } else {
                raw.cpp_class_name.as_str()
            }),
        );
    }
    props.insert("layer".into(), json!(raw.layer));
    props.append(&mut extra_props);
    merge_structured_xdata(raw, spec.xdata_payload_key, &mut props);

    let usable_primitives = raw.raw_graphics_primitives.len();
    let geometry_status = geometry_status_from_flags(spec.has_native_geometry, usable_primitives);
    let geometry_axis_status = if spec.has_native_geometry {
        "native_exact"
    } else if usable_primitives > 0 {
        "proxy_graphics_only"
    } else {
        "none"
    };
    let semantics_status = if spec.has_semantics {
        "extracted"
    } else {
        "none"
    };
    let measurable = spec.has_native_geometry || usable_primitives > 0;

    props.insert("geometry_status".into(), json!(geometry_status));
    props.insert("semantics_status".into(), json!(semantics_status));
    props.insert("usable_primitives".into(), json!(usable_primitives));
    props.insert(
        "capabilities".into(),
        json!({
            "recognition": {
                "status": "matched",
                "vendor": spec.vendor,
                "kind": spec.kind_value,
                "enabler_id": spec.enabler_id,
            },
            "semantics": {
                "status": semantics_status,
                "source": spec.semantics_source,
            },
            "geometry": {
                "status": geometry_axis_status,
                "usable_primitives": usable_primitives,
                "measurable": measurable,
            },
        }),
    );

    let mut warnings = Vec::new();
    if geometry_status == "metadata_only" {
        if spec.has_semantics {
            warnings.push(format!(
                "{}: '{}' (handle={:#x}) extracted semantic attributes only; no native geometry or drawable proxy primitives (metadata_only)",
                spec.enabler_name, raw.dxf_name, raw.handle
            ));
        } else {
            warnings.push(format!(
                "{}: '{}' (handle={:#x}) has no native geometry or drawable proxy primitives (metadata_only)",
                spec.enabler_name, raw.dxf_name, raw.handle
            ));
        }
    }

    EnablerOutput {
        primitives: raw.raw_graphics_primitives.clone(),
        semantic_props: props,
        warnings,
    }
}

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

pub fn classify_tarch_kind(dxf_up: &str, cpp_up: &str) -> &'static str {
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
        is_tarch_class_name(dxf_name) || is_tarch_class_name(cpp_class_name)
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let d_up = raw.dxf_name.to_ascii_uppercase();
        let c_up = raw.cpp_class_name.to_ascii_uppercase();
        let kind = classify_tarch_kind(&d_up, &c_up);
        let mut extra = BTreeMap::new();
        extra.insert(
            "xdata_apps".into(),
            json!(raw.xdata.keys().cloned().collect::<Vec<_>>()),
        );
        extra.insert("raw_bytes_len".into(), json!(raw.raw_bytes.len()));
        let has_native = raw.xdata.contains_key("__tarch_decoded__");
        build_enabler_output(
            raw,
            EnablerOutputSpec {
                enabler_name: "TarchEnabler",
                enabler_id: self.id(),
                vendor: "tarch",
                kind_field: "entity_kind",
                kind_value: kind,
                cpp_fallback: None,
                xdata_payload_key: "__tarch_decoded__",
                has_semantics: has_native,
                semantics_source: has_native.then_some("tarch_dxf_groups"),
                has_native_geometry: has_native,
            },
            extra,
        )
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
        is_architecture_name(d) || d_up.starts_with("AEC_") || c.starts_with("AECDB")
    }

    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput {
        let arch_kind = arch_kind_label(&raw.dxf_name);
        let mut extra = BTreeMap::new();
        extra.insert(
            "xdata_apps".into(),
            json!(raw.xdata.keys().cloned().collect::<Vec<_>>()),
        );
        let mut peek = BTreeMap::new();
        merge_structured_xdata(raw, "__acadrust_arch__", &mut peek);
        let has_native_geom = peek.get("wall_geometry").is_some()
            || peek.get("opening_size").is_some()
            || peek.get("stair_size").is_some()
            || peek.get("member_size").is_some()
            || peek.get("mvblock").is_some()
            || peek
                .get("profile_count")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                > 0;
        let has_semantics = has_native_geom || peek.contains_key("anchored_entity_handles") || peek.contains_key("native_arch_kind");
        build_enabler_output(
            raw,
            EnablerOutputSpec {
                enabler_name: "AcadArchEnabler",
                enabler_id: self.id(),
                vendor: "autodesk_arch",
                kind_field: "arch_kind",
                kind_value: arch_kind,
                cpp_fallback: Some(arch::cpp_class_name(&raw.dxf_name).unwrap_or("")),
                xdata_payload_key: "__acadrust_arch__",
                has_semantics,
                semantics_source: has_semantics.then_some("acadrust_arch"),
                has_native_geometry: has_native_geom,
            },
            extra,
        )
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
        let civil_kind = civil_kind_label(&raw.dxf_name);
        let mut extra = BTreeMap::new();
        extra.insert(
            "xdata_apps".into(),
            json!(raw.xdata.keys().cloned().collect::<Vec<_>>()),
        );
        let mut peek = BTreeMap::new();
        merge_structured_xdata(raw, "__acadrust_civil__", &mut peek);
        let has_native_geom = peek.get("tin_vertices").is_some()
            || peek.get("grid_elevation_range").is_some()
            || peek.get("alignment_elements").is_some()
            || peek.get("profile_pvi_count").is_some()
            || peek.get("structure_position").is_some()
            || peek.get("corridor_baseline_count").is_some();
        let has_semantics = has_native_geom
            || peek.contains_key("surface_name")
            || peek.contains_key("network_part_name")
            || peek.contains_key("alignment_type");
        build_enabler_output(
            raw,
            EnablerOutputSpec {
                enabler_name: "Civil3dEnabler",
                enabler_id: self.id(),
                vendor: "autodesk_civil3d",
                kind_field: "civil_kind",
                kind_value: civil_kind,
                cpp_fallback: Some(civil::cpp_class_name(&raw.dxf_name).unwrap_or("")),
                xdata_payload_key: "__acadrust_civil__",
                has_semantics,
                semantics_source: has_semantics.then_some("acadrust_civil"),
                has_native_geometry: has_native_geom,
            },
            extra,
        )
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
        let mut extra = BTreeMap::new();
        extra.insert("object_data_apps".into(), json!(od_tables));
        let mut peek = BTreeMap::new();
        merge_structured_xdata(raw, "__acadrust_map3d__", &mut peek);
        let has_object_data = peek
            .get("object_data_records")
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        // ObjectData records provide GIS semantic attributes ONLY — never native geometry.
        // Geometry is strictly determined by drawable primitives (never conflated with ObjectData).
        build_enabler_output(
            raw,
            EnablerOutputSpec {
                enabler_name: "Map3dEnabler",
                enabler_id: self.id(),
                vendor: "autodesk_map3d",
                kind_field: "map_kind",
                kind_value: "gis_feature",
                cpp_fallback: Some(map3d::cpp_class_name(&raw.dxf_name).unwrap_or("")),
                xdata_payload_key: "__acadrust_map3d__",
                has_semantics: has_object_data,
                semantics_source: has_object_data.then_some("map3d_object_data"),
                has_native_geometry: false,
            },
            extra,
        )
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub geometry_status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub semantics_status: String,
    #[serde(default)]
    pub measurable: bool,
    #[serde(default)]
    pub usable_primitives: usize,
    #[serde(default)]
    pub has_proxy_graphics: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlap_enablers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub semantic_props: BTreeMap<String, Value>,
}

/// Sample of a custom/proxy/unknown entity that did not match any built-in enabler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnmatchedCustomEntitySample {
    pub handle: String,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub source: String,
    pub has_proxy_graphics: bool,
    pub usable_primitives: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Whole-drawing per-DXF-class custom entity decode counts (never capped at `max_samples`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomClassDecodeStats {
    pub total: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub native_decoded: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub proxy_graphics_only: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub metadata_only: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_by_cap: usize,
}

fn normalize_class_key(dxf_name: &str, cpp_class_name: &str) -> String {
    let raw = if !dxf_name.trim().is_empty() {
        dxf_name.trim()
    } else if !cpp_class_name.trim().is_empty() {
        cpp_class_name.trim()
    } else {
        "UNKNOWN"
    };
    raw.to_ascii_uppercase()
}

fn record_decoded_class_stat(
    by_dxf_class: &mut BTreeMap<String, CustomClassDecodeStats>,
    by_geometry_status: &mut BTreeMap<String, usize>,
    class_key: String,
    geometry_status: &str,
) {
    *by_geometry_status
        .entry(geometry_status.to_string())
        .or_insert(0) += 1;
    let stat = by_dxf_class.entry(class_key).or_default();
    stat.total += 1;
    match geometry_status {
        "native_decoded" => stat.native_decoded += 1,
        "proxy_graphics_only" => stat.proxy_graphics_only += 1,
        _ => stat.metadata_only += 1,
    }
}

#[derive(Default)]
struct OverflowEnablerCounts {
    by_enabler: BTreeMap<String, usize>,
    matched_by_class: BTreeMap<String, usize>,
    unmatched_total: usize,
    unmatched_by_class: BTreeMap<String, usize>,
}

/// Summary report of all document custom entities decoded through [`default_enabler_registry`]
/// backed by real `acadrust::classes::{arch, civil, map3d}` and `CadDocument::object_data`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentEnablersReport {
    pub matched_total: usize,
    pub by_enabler: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_geometry_status: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_dxf_class: BTreeMap<String, CustomClassDecodeStats>,
    pub samples: Vec<DecodedCustomEntitySample>,
    #[serde(default)]
    pub unmatched_total: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unmatched_by_class: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched_samples: Vec<UnmatchedCustomEntitySample>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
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
    let reg = default_enabler_registry();
    decode_document_custom_entities_with_registry(
        doc,
        &reg,
        extra_tarch_props,
        max_entities,
        max_samples,
    )
}

/// Default cap on custom entities deeply decoded into full raw views (bounds memory/CPU).
/// Entities beyond this cap are still counted by enabler match without full payload decoding.
pub const DEFAULT_MAX_ENABLER_ENTITIES: usize = 20_000;
/// Default cap on sample records retained in `DocumentEnablersReport::{samples, unmatched_samples}`.
pub const DEFAULT_MAX_ENABLER_SAMPLES: usize = 16;

fn count_overflow_custom_entity(
    doc: &CadDocument,
    ent: &EntityType,
    reg: &EnablerRegistry,
    counts: &mut OverflowEnablerCounts,
) {
    let has_od = !doc.object_data(ent.common().handle).is_empty();
    let lookup_names = match ent {
        EntityType::Extended(ex) => match &ex.data {
            other if other.toolset_record().is_some() => other
                .toolset_record()
                .map(|(_, data)| (data.dxf_name.as_str(), data.cpp_class_name.as_str())),
            ExtendedEntityData::Proxy(p) => {
                let dxf_name = if !p.dxf_subclass.trim().is_empty() {
                    p.dxf_subclass.trim()
                } else {
                    "ACAD_PROXY_ENTITY"
                };
                Some((dxf_name, dxf_name))
            }
            ExtendedEntityData::RegisteredClass(r) => {
                let dxf_name = if !r.dxf_name.trim().is_empty() {
                    r.dxf_name.trim()
                } else {
                    r.cpp_class_name.trim()
                };
                if dxf_name.is_empty() && !has_od {
                    None
                } else if dxf_name.is_empty() {
                    Some(("ADE_OBJECTDATA", r.cpp_class_name.as_str()))
                } else {
                    Some((dxf_name, r.cpp_class_name.as_str()))
                }
            }
            _ => has_od.then_some(("ADE_OBJECTDATA", "AcMapObjectData")),
        },
        EntityType::Unknown(u) => Some((u.dxf_name.as_str(), u.dxf_name.as_str())),
        _ => has_od.then_some(("ADE_OBJECTDATA", "AcMapObjectData")),
    };
    if let Some((dxf_name, cpp_name)) = lookup_names {
        let cls_key = normalize_class_key(dxf_name, cpp_name);
        if let Some(enabler) = reg.lookup(dxf_name, cpp_name) {
            *counts.by_enabler.entry(enabler.id().to_string()).or_insert(0) += 1;
            *counts.matched_by_class.entry(cls_key).or_insert(0) += 1;
        } else {
            counts.unmatched_total += 1;
            *counts.unmatched_by_class.entry(cls_key).or_insert(0) += 1;
        }
    }
}

struct EnablerReportContext {
    sources: Vec<&'static str>,
    map3d_sidecars: Vec<Option<Value>>,
    overflow: OverflowEnablerCounts,
    max_samples: usize,
    truncated: bool,
}

fn build_enablers_report(
    decoded: Vec<cad_plugin_api::BatchDecodeRecord>,
    ctx: EnablerReportContext,
) -> DocumentEnablersReport {
    let mut by_enabler: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_geometry_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_dxf_class: BTreeMap<String, CustomClassDecodeStats> = BTreeMap::new();
    let mut samples: Vec<DecodedCustomEntitySample> = Vec::new();
    let mut unmatched_total: usize = 0;
    let mut unmatched_by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut unmatched_samples: Vec<UnmatchedCustomEntitySample> = Vec::new();
    for ((item, src), sidecar_od) in decoded
        .into_iter()
        .zip(ctx.sources.into_iter())
        .zip(ctx.map3d_sidecars.into_iter())
    {
        let usable_primitives = item.output.primitives.len();
        let has_proxy_graphics = usable_primitives > 0;
        let cls_key = normalize_class_key(&item.dxf_name, &item.cpp_class_name);
        if let Some(eid) = item.enabler_id {
            *by_enabler.entry(eid.clone()).or_insert(0) += 1;
            let mut props = item.output.semantic_props;
            let mut overlap_enablers: Vec<String> = if item.matched_enabler_ids.len() > 1 {
                item.matched_enabler_ids
            } else {
                Vec::new()
            };
            if eid != "enabler-map3d" {
                if let Some(od_val) = sidecar_od {
                    props.insert("map3d_object_data".into(), od_val);
                    if overlap_enablers.is_empty() {
                        overlap_enablers.push(eid.clone());
                    }
                    if !overlap_enablers.iter().any(|x| x == "enabler-map3d") {
                        overlap_enablers.push("enabler-map3d".to_string());
                    }
                }
            }
            let geometry_status = props
                .get("geometry_status")
                .and_then(Value::as_str)
                .unwrap_or("metadata_only")
                .to_string();
            record_decoded_class_stat(
                &mut by_dxf_class,
                &mut by_geometry_status,
                cls_key,
                &geometry_status,
            );
            let semantics_status = props
                .get("semantics_status")
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_string();
            let measurable = props
                .get("capabilities")
                .and_then(|c| c.get("geometry"))
                .and_then(|g| g.get("measurable"))
                .and_then(Value::as_bool)
                .unwrap_or(geometry_status != "metadata_only");
            if samples.len() < ctx.max_samples {
                samples.push(DecodedCustomEntitySample {
                    handle: format!("{:X}", item.handle),
                    enabler_id: eid,
                    source: src.to_string(),
                    geometry_status,
                    semantics_status,
                    measurable,
                    usable_primitives,
                    has_proxy_graphics,
                    overlap_enablers,
                    warnings: item.output.warnings,
                    semantic_props: props,
                });
            }
        } else {
            unmatched_total += 1;
            *unmatched_by_class.entry(cls_key).or_insert(0) += 1;
            if unmatched_samples.len() < ctx.max_samples {
                unmatched_samples.push(UnmatchedCustomEntitySample {
                    handle: format!("{:X}", item.handle),
                    dxf_name: item.dxf_name,
                    cpp_class_name: item.cpp_class_name,
                    source: src.to_string(),
                    has_proxy_graphics,
                    usable_primitives,
                    warnings: item.output.warnings,
                });
            }
        }
    }
    for (k, v) in ctx.overflow.by_enabler {
        *by_enabler.entry(k).or_insert(0) += v;
    }
    for (k, v) in ctx.overflow.matched_by_class {
        let stat = by_dxf_class.entry(k).or_default();
        stat.total += v;
        stat.skipped_by_cap += v;
    }
    for (k, v) in ctx.overflow.unmatched_by_class {
        *unmatched_by_class.entry(k).or_insert(0) += v;
    }
    unmatched_total += ctx.overflow.unmatched_total;
    let matched_total = by_enabler.values().sum();
    DocumentEnablersReport {
        matched_total,
        by_enabler,
        by_geometry_status,
        by_dxf_class,
        samples,
        unmatched_total,
        unmatched_by_class,
        unmatched_samples,
        truncated: ctx.truncated,
    }
}

/// Decode all vertical custom entities in `doc` using a caller-supplied [`EnablerRegistry`]
/// so production hosts can inject domain-complete enabler implementations (single registry truth).
pub fn decode_document_custom_entities_with_registry(
    doc: &CadDocument,
    reg: &EnablerRegistry,
    extra_tarch_props: &HashMap<u64, Value>,
    max_entities: usize,
    max_samples: usize,
) -> DocumentEnablersReport {
    let od_tables = doc.object_data_tables();
    let table_map: HashMap<acadrust::types::Handle, &acadrust::objects::ObjectDataTable> =
        od_tables.iter().map(|(h, t)| (*h, t)).collect();

    let mut raw_views: Vec<CustomEntityRawView> = Vec::new();
    let doc_unit_scale =
        cad_plugin_api::rule_pack::mm_to_drawing_units_from_insunits(doc.header.insertion_units);
    let mut sources: Vec<&'static str> = Vec::new();
    let mut map3d_sidecars: Vec<Option<Value>> = Vec::new();
    let mut overflow = OverflowEnablerCounts::default();
    let mut truncated = false;
    for ent in doc.entities() {
        if raw_views.len() >= max_entities {
            truncated = true;
            count_overflow_custom_entity(doc, ent, reg, &mut overflow);
            continue;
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

        // Check Map 3D ObjectData attached to ANY entity (even standard LINE/LWPOLYLINE or AEC/Civil)
        let mut attached_od: Option<Value> = None;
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
                let od_val = Value::Array(records_json);
                attached_od = Some(od_val.clone());
                xdata.insert(
                    "__acadrust_map3d__".to_string(),
                    vec![json!({ "object_data_records": od_val })],
                );
            }
        }

        let common_proxy_prims = ent
            .common()
            .graphic_data
            .as_deref()
            .map(|b| extract_proxy_primitives_from_acgi(b, &layer, 256))
            .unwrap_or_default();

        match ent {
            EntityType::Extended(ex) => match &ex.data {
                other if other.toolset_record().is_some() => {
                    let Some((_, data)) = other.toolset_record() else {
                        continue;
                    };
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
                        aobj.insert("native_arch_kind".into(), json!(format!("{:?}", arch::kind_of(&data.dxf_name).unwrap_or(ArchKind::Other))));
                        if !data.profiles.is_empty() {
                            aobj.insert("profile_count".into(), json!(data.profiles.len()));
                        }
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
                        if let Some(mv) = aec::MvBlockRef::decode(data) {
                            aobj.insert(
                                "mvblock".into(),
                                json!({
                                    "name": mv.name,
                                    "guid": mv.guid,
                                    "view_block_count": mv.view_blocks.len(),
                                }),
                            );
                        }
                        let anchored = aec::entities_anchored_to(doc, ent.common().handle);
                        if !anchored.is_empty() {
                            let handles: Vec<String> =
                                anchored.into_iter().map(|h| format!("{:X}", h.value())).collect();
                            aobj.insert("anchored_entity_handles".into(), json!(handles));
                        }
                        xdata.insert("__acadrust_arch__".into(), vec![Value::Object(aobj)]);
                    }
                    let mut prims = common_proxy_prims;
                    if prims.is_empty() {
                        for prof in &data.profiles {
                            let p2: Vec<[f64; 2]> = prof
                                .iter()
                                .filter(|v| v.x.is_finite() && v.y.is_finite())
                                .map(|v| [v.x, v.y])
                                .collect();
                            if p2.len() >= 2 {
                                prims.push(CanonicalPrimitiveDto::Polyline2D {
                                    points: p2,
                                    bulges: Vec::new(),
                                    closed: false,
                                    layer: Some(layer.clone()),
                                    aci_color: None,
                                    lineweight_mm: None,
                                    linetype: None,
                                });
                            }
                        }
                    }
                    raw_views.push(CustomEntityRawView {
                        handle: h_val,
                        dxf_name: data.dxf_name.clone(),
                        cpp_class_name: data.cpp_class_name.clone(),
                        layer,
                        raw_graphics_primitives: prims,
                        xdata,
                        raw_bytes: Vec::new(),
                        ..Default::default()
                    });
                    sources.push("extended_arch");
                    map3d_sidecars.push(attached_od);
                }
                ExtendedEntityData::Proxy(p) => {
                    let proxy_bytes = p.graphics.data();
                    let mut prims = extract_proxy_primitives_from_acgi(&proxy_bytes, &layer, 256);
                    if prims.is_empty() {
                        prims = common_proxy_prims;
                    }
                    let dxf_name = if !p.dxf_subclass.trim().is_empty() {
                        p.dxf_subclass.trim().to_string()
                    } else {
                        "ACAD_PROXY_ENTITY".to_string()
                    };
                    let raw_bytes_cap = proxy_bytes.len().min(4096);
                    raw_views.push(CustomEntityRawView {
                        handle: h_val,
                        dxf_name: dxf_name.clone(),
                        cpp_class_name: dxf_name,
                        layer,
                        raw_graphics_primitives: prims,
                        xdata,
                        raw_bytes: proxy_bytes[..raw_bytes_cap].to_vec(),
                        dxf_codes: p.dxf_data.clone(),
                        dim_scale: Some(doc.header.dim_scale),
                        entity_mode: ent.common().entity_mode,
                        unit_scale: doc_unit_scale,
                        ..Default::default()
                    });
                    sources.push("extended_proxy");
                    map3d_sidecars.push(attached_od);
                }
                ExtendedEntityData::RegisteredClass(r) => {
                    let dxf_name = if !r.dxf_name.trim().is_empty() {
                        r.dxf_name.trim().to_string()
                    } else {
                        r.cpp_class_name.trim().to_string()
                    };
                    if !dxf_name.is_empty() || attached_od.is_some() {
                        raw_views.push(CustomEntityRawView {
                            handle: h_val,
                            dxf_name: if dxf_name.is_empty() {
                                "ADE_OBJECTDATA".to_string()
                            } else {
                                dxf_name
                            },
                            cpp_class_name: r.cpp_class_name.clone(),
                            layer,
                            raw_graphics_primitives: common_proxy_prims,
                            xdata,
                            raw_bytes: Vec::new(),
                            ..Default::default()
                        });
                        sources.push("extended_registered_class");
                        map3d_sidecars.push(attached_od);
                    }
                }
                _ => {
                    if xdata.contains_key("__acadrust_map3d__") {
                        raw_views.push(CustomEntityRawView {
                            handle: h_val,
                            dxf_name: "ADE_OBJECTDATA".to_string(),
                            cpp_class_name: "AcMapObjectData".to_string(),
                            layer,
                            raw_graphics_primitives: common_proxy_prims,
                            xdata,
                            raw_bytes: Vec::new(),
                            ..Default::default()
                        });
                        sources.push("object_data_attachment");
                        map3d_sidecars.push(None);
                    }
                }
            },
            EntityType::Unknown(u) => {
                raw_views.push(CustomEntityRawView {
                    handle: h_val,
                    dxf_name: u.dxf_name.clone(),
                    cpp_class_name: u.dxf_name.clone(),
                    layer,
                    raw_graphics_primitives: common_proxy_prims,
                    xdata,
                    raw_bytes: u.raw_dwg_data.clone().unwrap_or_default(),
                    dxf_codes: u.raw_dxf_codes.clone().unwrap_or_default(),
                    dim_scale: Some(doc.header.dim_scale),
                    entity_mode: u.common.entity_mode,
                    dwg_source_version: u.dwg_source_version.map(|v| v.as_str().to_string()),
                    dwg_handle_bits: u.dwg_handle_bits,
                    unit_scale: doc_unit_scale,
                });
                sources.push("unknown_entity");
                map3d_sidecars.push(attached_od);
            }
            _ => {
                if xdata.contains_key("__acadrust_map3d__") {
                    raw_views.push(CustomEntityRawView {
                        handle: h_val,
                        dxf_name: "ADE_OBJECTDATA".to_string(),
                        cpp_class_name: "AcMapObjectData".to_string(),
                        layer,
                        raw_graphics_primitives: Vec::new(),
                        xdata,
                        raw_bytes: Vec::new(),
                        ..Default::default()
                    });
                    sources.push("object_data_attachment");
                    map3d_sidecars.push(None);
                }
            }
        }
    }

    let decoded = reg.decode_batch(&raw_views);
    build_enablers_report(
        decoded,
        EnablerReportContext {
            sources,
            map3d_sidecars,
            overflow,
            max_samples,
            truncated,
        },
    )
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

    fn build_acgi_stream(records: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (rtype, payload) in records {
            let rec_size = (8 + payload.len()) as u32;
            body.extend_from_slice(&rec_size.to_le_bytes());
            body.extend_from_slice(&rtype.to_le_bytes());
            body.extend_from_slice(payload);
        }
        let total_size = (8 + body.len()) as u32;
        let rec_count = records.len() as u32;
        let mut out = Vec::with_capacity(total_size as usize);
        out.extend_from_slice(&total_size.to_le_bytes());
        out.extend_from_slice(&rec_count.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Carries #1399: an `UnknownEntity` (no proxy graphics) must hand its opaque DWG merged-stream
    /// bitstream to the enabler view unchanged, so class-specific TArch adapters can decode it.
    /// Absent `raw_dwg_data` must stay empty rather than being fabricated.
    #[test]
    fn test_unknown_tarch_dwg_record_raw_bytes_reach_enabler_view() {
        use acadrust::entities::UnknownEntity;

        let mut doc = CadDocument::new();
        let mut with_raw = UnknownEntity::new("TCH_TEXT");
        with_raw.raw_dwg_data = Some(vec![0xA5, 0x5A, 0x13, 0x37]);
        with_raw.dwg_handle_bits = 17;
        doc.add_entity(EntityType::Unknown(Box::new(with_raw))).unwrap();
        doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("TCH_TEXT"))))
            .unwrap();

        let rep = decode_document_custom_entities(&doc, &HashMap::new(), 100, 16);
        assert_eq!(rep.matched_total, 2);
        assert_eq!(rep.samples.len(), 2);
        let mut lens: Vec<u64> = rep
            .samples
            .iter()
            .map(|s| {
                assert_eq!(s.enabler_id, "enabler-tarch");
                assert_eq!(s.source, "unknown_entity");
                // Opaque bytes alone are never promoted to semantics or measurable geometry.
                assert_eq!(s.geometry_status, "metadata_only");
                assert_eq!(s.semantics_status, "none");
                assert!(!s.measurable);
                s.semantic_props["raw_bytes_len"]
                    .as_u64()
                    .expect("raw_bytes_len must be reported")
            })
            .collect();
        lens.sort_unstable();
        assert_eq!(lens, vec![0, 4]);
    }
    #[test]
    fn test_phase5_enabler_overlap_precedence_no_match_no_native_and_proxy_fallback() {
        use acadrust::entities::{
            EntityCommon, ExtendedEntity, ProxyEntityData, UnknownEntity,
        };
        use acadrust::objects::ProxyPayload;

        let reg = default_enabler_registry();

        // 1. Civil 3D must NOT be hijacked by AcadArch even though `is_architecture_name` matches `AEC*`
        assert_eq!(
            reg.lookup_all("AECC_TIN_SURFACE", "AeccDbSurfaceTin"),
            vec!["enabler-civil3d"]
        );
        assert_eq!(
            reg.lookup_all("AEC_WALL", "AecDbWall"),
            vec!["enabler-acad-arch"]
        );

        // 2. Deliberate overlap (TCH_WALL + AecDbWall): deterministic precedence picks enabler-tarch
        //    and emits an explicit overlap warning + full matched_enabler_ids list.
        let overlap_raw = CustomEntityRawView {
            handle: 0x201,
            dxf_name: "TCH_WALL".into(),
            cpp_class_name: "AecDbWall".into(),
            layer: "WALL".into(),
            ..Default::default()
        };
        let overlap_rec = reg.decode_entity(&overlap_raw);
        assert_eq!(overlap_rec.enabler_id.as_deref(), Some("enabler-tarch"));
        assert_eq!(
            overlap_rec.matched_enabler_ids,
            vec!["enabler-tarch", "enabler-acad-arch"]
        );
        assert!(overlap_rec
            .output
            .warnings
            .iter()
            .any(|w| w.contains("Overlapping CustomObjectEnablers")));

        // 3. No-native-geometry & no-proxy-graphics => ALL 4 enablers report metadata_only + non-empty warning
        for (dxf, cpp, expected_id) in [
            ("TCH_WALL", "TDbWall", "enabler-tarch"),
            ("AEC_WALL", "AecDbWall", "enabler-acad-arch"),
            ("AECC_TIN_SURFACE", "AeccDbSurfaceTin", "enabler-civil3d"),
            ("DMMAP", "AcMapDMMap", "enabler-map3d"),
        ] {
            let empty_raw = CustomEntityRawView {
                handle: 0x300,
                dxf_name: dxf.into(),
                cpp_class_name: cpp.into(),
                layer: "0".into(),
                ..Default::default()
            };
            let rec = reg.decode_entity(&empty_raw);
            assert_eq!(rec.enabler_id.as_deref(), Some(expected_id));
            assert_eq!(rec.output.semantic_props["geometry_status"], "metadata_only");
            assert_eq!(rec.output.semantic_props["usable_primitives"], 0);
            assert!(
                !rec.output.warnings.is_empty(),
                "{expected_id} must warn when metadata_only"
            );
        }

        // 4. Document-level provenance: Extents-only proxy vs drawable Polygon proxy vs unmatched unknown
        let mut ext_payload = Vec::new();
        for v in [0.0_f64, 0.0, 0.0, 100.0, 50.0, 0.0] {
            ext_payload.extend_from_slice(&v.to_le_bytes());
        }
        let extents_only_stream = build_acgi_stream(&[(1, ext_payload.clone())]);

        let mut poly_payload = Vec::new();
        poly_payload.extend_from_slice(&4u32.to_le_bytes());
        for (x, y) in [(0.0_f64, 0.0_f64), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)] {
            poly_payload.extend_from_slice(&x.to_le_bytes());
            poly_payload.extend_from_slice(&y.to_le_bytes());
            poly_payload.extend_from_slice(&0.0_f64.to_le_bytes());
        }
        let drawable_stream = build_acgi_stream(&[(1, ext_payload), (7, poly_payload)]);

        let mut doc = CadDocument::new();
        // (a) Matched TArch proxy with ONLY Extents -> metadata_only, usable_primitives=0
        let p_ext = EntityType::Extended(Box::new(ExtendedEntity {
            common: EntityCommon::default(),
            data: ExtendedEntityData::Proxy(ProxyEntityData {
                proxy_id: 498,
                class_id: 500,
                dxf_subclass: "TDbWall".into(),
                version: 0,
                dwg_version: 0,
                maintenance_version: 0,
                from_dxf: false,
                graphics: ProxyPayload::from_bytes(&extents_only_stream),
                payload: ProxyPayload::default(),
                text_payload: ProxyPayload::default(),
                object_ids: Vec::new(),
                dxf_data: Vec::new(),
            }),
        }));
        doc.add_entity(p_ext).unwrap();

        // (b) Unmatched vendor proxy with drawable Polygon -> unmatched_samples with has_proxy_graphics=true, usable_primitives=1
        let p_unmatched = EntityType::Extended(Box::new(ExtendedEntity {
            common: EntityCommon::default(),
            data: ExtendedEntityData::Proxy(ProxyEntityData {
                proxy_id: 498,
                class_id: 501,
                dxf_subclass: "VENDOR_XYZ_WIDGET".into(),
                version: 0,
                dwg_version: 0,
                maintenance_version: 0,
                from_dxf: false,
                graphics: ProxyPayload::from_bytes(&drawable_stream),
                payload: ProxyPayload::default(),
                text_payload: ProxyPayload::default(),
                object_ids: Vec::new(),
                dxf_data: Vec::new(),
            }),
        }));
        doc.add_entity(p_unmatched).unwrap();

        // (c) Unmatched bare UnknownEntity with no proxy graphics
        doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("CUSTOM_BARE_FOO"))))
            .unwrap();

        let rep = decode_document_custom_entities(&doc, &HashMap::new(), 100, 16);
        assert_eq!(rep.matched_total, 1);
        assert_eq!(rep.samples[0].enabler_id, "enabler-tarch");
        assert_eq!(rep.samples[0].source, "extended_proxy");
        assert_eq!(rep.samples[0].geometry_status, "metadata_only");
        assert_eq!(rep.samples[0].usable_primitives, 0);
        assert!(!rep.samples[0].has_proxy_graphics);
        assert!(!rep.samples[0].warnings.is_empty());

        assert_eq!(rep.unmatched_total, 2);
        assert_eq!(rep.unmatched_samples.len(), 2);
        let u_proxy = rep
            .unmatched_samples
            .iter()
            .find(|u| u.dxf_name == "VENDOR_XYZ_WIDGET")
            .unwrap();
        assert_eq!(u_proxy.source, "extended_proxy");
        assert!(u_proxy.has_proxy_graphics);
        assert_eq!(u_proxy.usable_primitives, 1);
        assert!(u_proxy
            .warnings
            .iter()
            .any(|w| w.contains("fell back to 1 raw proxy primitives")));

        let u_bare = rep
            .unmatched_samples
            .iter()
            .find(|u| u.dxf_name == "CUSTOM_BARE_FOO")
            .unwrap();
        assert_eq!(u_bare.source, "unknown_entity");
        assert!(!u_bare.has_proxy_graphics);
        assert_eq!(u_bare.usable_primitives, 0);
        assert!(u_bare
            .warnings
            .iter()
            .any(|w| w.contains("no proxy graphics present")));
    }

    #[test]
    fn test_enabler_three_axis_capabilities_separates_map3d_semantics_from_geometry() {
        let reg = default_enabler_registry();
        let mut xdata = BTreeMap::new();
        xdata.insert(
            "__acadrust_map3d__".to_string(),
            vec![json!({
                "object_data_records": [
                    { "table": "PARCELS", "values": { "PARCEL_ID": "P-042", "ZONE": "R1" } }
                ]
            })],
        );
        let raw = CustomEntityRawView {
            handle: 0x420,
            dxf_name: "ADE_OBJECTDATA".into(),
            cpp_class_name: "AcMapObjectData".into(),
            layer: "GIS-PARCEL".into(),
            xdata,
            raw_graphics_primitives: Vec::new(),
            raw_bytes: Vec::new(),
            ..Default::default()
        };
        let rec = reg.decode_entity(&raw);
        assert_eq!(rec.enabler_id.as_deref(), Some("enabler-map3d"));
        let caps = &rec.output.semantic_props["capabilities"];
        assert_eq!(caps["recognition"]["status"], "matched");
        assert_eq!(caps["recognition"]["vendor"], "autodesk_map3d");
        assert_eq!(caps["semantics"]["status"], "extracted");
        assert_eq!(caps["semantics"]["source"], "map3d_object_data");
        assert_eq!(caps["geometry"]["status"], "none");
        assert_eq!(caps["geometry"]["measurable"], false);
        assert_eq!(caps["geometry"]["usable_primitives"], 0);
        // Backward-compatible top-level field MUST NOT falsely claim native_decoded geometry
        assert_eq!(rec.output.semantic_props["geometry_status"], "metadata_only");
        assert_eq!(rec.output.semantic_props["semantics_status"], "extracted");
        assert!(
            rec.output.warnings.iter().any(|w| w.contains("semantic attributes only")),
            "warnings={:?}",
            rec.output.warnings
        );
    }

    #[test]
    fn test_decode_cap_counts_all_entities_while_bounding_samples() {
        use acadrust::entities::UnknownEntity;
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("TCH_WALL"))))
            .unwrap();
        doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("CUSTOM_FOO"))))
            .unwrap();
        for _ in 0..4 {
            doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("TCH_WALL"))))
                .unwrap();
        }
        for _ in 0..2 {
            doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("CUSTOM_FOO"))))
                .unwrap();
        }
        let rep = decode_document_custom_entities(&doc, &HashMap::new(), 2, 1);
        assert!(rep.truncated);
        assert_eq!(rep.matched_total, 5);
        assert_eq!(rep.by_enabler.get("enabler-tarch"), Some(&5));
        assert_eq!(rep.by_geometry_status.get("metadata_only"), Some(&1));
        assert_eq!(
            rep.by_dxf_class.get("TCH_WALL"),
            Some(&CustomClassDecodeStats {
                total: 5,
                native_decoded: 0,
                proxy_graphics_only: 0,
                metadata_only: 1,
                skipped_by_cap: 4,
            })
        );
        assert_eq!(rep.unmatched_total, 3);
        assert_eq!(rep.unmatched_by_class.get("CUSTOM_FOO"), Some(&3));
        assert_eq!(rep.samples.len(), 1);
        assert_eq!(rep.unmatched_samples.len(), 1);
    }

    #[test]
    fn test_full_per_class_counts_never_truncated_by_max_samples() {
        use acadrust::entities::UnknownEntity;
        let mut doc = CadDocument::new();
        for _ in 0..20 {
            doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("TCH_WALL"))))
                .unwrap();
        }
        for _ in 0..5 {
            doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("TCH_PIPE"))))
                .unwrap();
        }
        for _ in 0..3 {
            doc.add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("VENDOR_BAR"))))
                .unwrap();
        }
        let rep = decode_document_custom_entities(&doc, &HashMap::new(), 100, 1);
        assert!(!rep.truncated);
        assert_eq!(rep.samples.len(), 1);
        assert_eq!(rep.unmatched_samples.len(), 1);
        assert_eq!(rep.matched_total, 25);
        assert_eq!(rep.by_dxf_class.get("TCH_WALL").map(|s| s.total), Some(20));
        assert_eq!(rep.by_dxf_class.get("TCH_PIPE").map(|s| s.total), Some(5));
        assert_eq!(rep.unmatched_total, 3);
        assert_eq!(rep.unmatched_by_class.get("VENDOR_BAR"), Some(&3));
    }
}
