//! `cad-kernel`: Domain-agnostic CAD geometry, SE(3) transforms, analytic curves,
//! dimensional unit parsing, `CanonicalScene` projection contract, and the single
//! authoritative `INSERT` / `MINSERT` block expander for the entire workspace.
//!
//! Architectural boundary (enforced by Cargo at compile time):
//! `cad-kernel` has ZERO dependencies on domain packs, plugins, enablers, or sidecars.

pub mod ablation;
pub mod canonical_scene;
pub mod curves;
pub mod degradation;
pub mod entity_geom;
pub mod expander;
pub mod format_units;
pub mod geom2d;
pub mod hatch_patterns;
pub mod layer_table;
pub mod mat2d;
pub mod mtext;
pub mod request_ctx;
pub mod scale_context;
pub mod sort_order;
pub mod transform;

pub use ablation::{
    domain_lexicons_disabled, project_consistency_disabled, register_ablation_source,
    AblationSwitches,
};
pub use canonical_scene::{
    CanonicalClipRegion, CanonicalDiagnostics, CanonicalEntity, CanonicalScene,
    CanonicalVisualStyle,
};
pub use curves::ArcStepPolicy;
pub use degradation::DegradationMeta;
pub use geom2d::{
    bbox_from_points, boxes_intersect, contour_signed_area, coord_is_valid, normalize_bbox,
    orient2d, point_in_or_on_polygon, point_in_polygon, polyline_perimeter, ring_edge_crosses,
    round_sig12, signed_walk_area, union_box, MAX_SAFE_COORD,
};
pub use layer_table::{
    build_normalized_layer_table, build_vp_frozen_set, get_ascii_ci, normalize_vp_frozen_names,
    reported_aci, resolve_effective_layer, resolve_effective_layer_at_depth, ExcludedNonplotLayer, LayerTable,
    NormalizedLayerState, PlottableEntity,
};
pub use mat2d::{
    effective_bulge, effective_text_rotation_rad, effective_text_rotation_wcs_rad, ocs_xy,
    KernelMat2D,
};
pub use mtext::{
    cad_char_em_advance, clamp_cad_width_factor, decode_mif_and_unicode_escapes,
    estimate_cad_text_width, estimate_cad_text_width_with_metrics, format_stacking_text,
    map_unicode_subscript, map_unicode_superscript, parse_mtext_keeping_carets,
    parse_mtext_spans_with_decoder, plain_mtext,
    preprocess_mtext_for_acadrust, preprocess_mtext_syntax, strip_mtext_codes, MTextStackMappers,
};
pub use scale_context::{CadUnits, PhysicalMm, ScaleContext};
pub use sort_order::{canonical_traversal, SortOrderIndex};
pub use expander::{
    as_insert, block_base_point, build_layer_states, check_block_expand, effective_child_layer,
    expand_insert_cells, expand_insert_cells_checked, expand_insert_cells_se3,
    expand_insert_cells_se3_capped, expand_insert_corner_cells_se3, is_insert, minsert_grid_dims,
    minsert_raw_cell_count, resolve_block_record, resolve_insert_block, BlockExpandGuard,
    InsertCellSe3, InsertCellTransform, LayerState, WalkControl, MAX_BLOCK_DEPTH, MAX_MINSERT_DIM,
};
pub use format_units::{
    detect_declared_unit_vote_from_texts, parse_dimpost_unit_to_m, parse_explicit_unit_to_meters,
    DeclaredUnitVote,
};
pub use transform::{
    is_ocs_normal_standard_z, normalize_ocs_normal, normalized_ocs_z, ocs_to_wcs_2d, OrthoCamera3D,
};

/// Canonical DXF entity type label (`"LINE"`, `"LWPOLYLINE"`, `"INSERT"`, etc.).
pub fn dxftype_name(e: &acadrust::EntityType) -> &'static str {
    use acadrust::EntityType;
    match e {
        EntityType::Point(_) => "POINT",
        EntityType::Line(_) => "LINE",
        EntityType::Circle(_) => "CIRCLE",
        EntityType::Arc(_) => "ARC",
        EntityType::Ellipse(_) => "ELLIPSE",
        EntityType::Polyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline3D(_) => {
            "POLYLINE"
        }
        EntityType::LwPolyline(_) => "LWPOLYLINE",
        EntityType::Text(_) => "TEXT",
        EntityType::MText(_) => "MTEXT",
        EntityType::Spline(_) => "SPLINE",
        EntityType::Helix(_) => "HELIX",
        EntityType::Dimension(_) => "DIMENSION",
        EntityType::Hatch(_) => "HATCH",
        EntityType::Solid(_) => "SOLID",
        EntityType::Face3D(_) => "3DFACE",
        other if expander::is_insert(other) => "INSERT",
        EntityType::Ray(_) => "RAY",
        EntityType::XLine(_) => "XLINE",
        EntityType::Viewport(_) => "VIEWPORT",
        EntityType::AttributeDefinition(_) => "ATTDEF",
        EntityType::AttributeEntity(_) => "ATTRIB",
        EntityType::Leader(_) => "LEADER",
        EntityType::MultiLeader(_) => "MULTILEADER",
        EntityType::MLine(_) => "MLINE",
        EntityType::Mesh(_) => "MESH",
        EntityType::RasterImage(_) => "IMAGE",
        EntityType::Solid3D(_) => "3DSOLID",
        EntityType::Region(_) => "REGION",
        EntityType::Body(_) => "BODY",
        EntityType::Surface(_) => "SURFACE",
        EntityType::Table(_) => "ACAD_TABLE",
        EntityType::Tolerance(_) => "TOLERANCE",
        EntityType::PolyfaceMesh(_) => "POLYFACE",
        EntityType::Wipeout(_) => "WIPEOUT",
        EntityType::Shape(_) => "SHAPE",
        EntityType::Underlay(_) => "UNDERLAY",
        EntityType::Ole2Frame(_) => "OLE2FRAME",
        EntityType::PolygonMesh(_) => "POLYGONMESH",
        EntityType::Extended(_) => "ACAD_PROXY_ENTITY",
        EntityType::Unknown(_) => "UNKNOWN",
        _ => "OTHER",
    }
}
