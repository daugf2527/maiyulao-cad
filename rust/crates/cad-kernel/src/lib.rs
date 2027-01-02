//! `cad-kernel`: Domain-agnostic CAD geometry, SE(3) transforms, analytic curves,
//! dimensional unit parsing, `CanonicalScene` projection contract, and the single
//! authoritative `INSERT` / `MINSERT` block expander for the entire workspace.
//!
//! Architectural boundary (enforced by Cargo at compile time):
//! `cad-kernel` has ZERO dependencies on domain packs, plugins, enablers, or sidecars.

pub mod ablation;
pub mod attribs;
pub mod canonical_scene;
pub mod curves;
pub mod degradation;
mod dynamic_blocks;
pub mod entity_geom;
pub mod expander;
pub mod format_units;
pub mod geom2d;
pub mod hatch_patterns;
pub mod layer_table;
pub mod mat2d;
pub mod matching;
pub mod mtext;
pub mod origin;
pub mod quantity;
pub mod request_ctx;
pub mod scale_context;
pub mod sort_order;
pub mod transform;

pub use ablation::{
    domain_lexicons_disabled, project_consistency_disabled, register_ablation_source,
    AblationSwitches,
};
pub use canonical_scene::{
    canonical_fill_rings, canonical_geometry_metrics, canonical_polygons_area, canonical_polygons_from_rings,
    canonical_polygons_perimeter,
    CanonicalClipRegion, CanonicalDiagnostics, CanonicalEntity, CanonicalGeometry, CanonicalPolygon,
    CanonicalScene, CanonicalVisualStyle,
};
pub use attribs::{fold_insert_attribs, AttribEntry, FoldedAttribs, DUPLICATE_ATTRIB_TAGS_REASON};
pub use curves::ArcStepPolicy;
pub use degradation::DegradationMeta;
pub use dynamic_blocks::{
    block_record_dynamic_definition, dynamic_evaluation_graph, owner_extension_dictionary, resolve_dynamic_definition,
    resolve_dynamic_insert, DynamicBlockIndex, DynamicInsert,
};
pub use geom2d::{
    bbox_from_points, boxes_intersect, contour_signed_area, coord_is_valid, normalize_bbox,
    orient2d, point_in_or_on_polygon, point_in_polygon, polyline_perimeter, ring_edge_crosses,
    round_sig12, signed_walk_area, union_box, xyz_is_valid, MAX_SAFE_COORD,
};
pub use layer_table::{
    build_normalized_layer_table, build_vp_frozen_set, get_ascii_ci, is_dynamic_constraint_layer,
    is_never_plotted_layer, normalize_vp_frozen_names, reported_aci, resolve_effective_layer,
    resolve_effective_layer_at_depth, ExcludedNonplotLayer, LayerTable, NormalizedLayerState,
    PlottableEntity,
};
pub use mat2d::{
    effective_bulge, effective_text_rotation_rad, effective_text_rotation_wcs_rad, ocs_xy,
    KernelMat2D, ReadableTextBaseline,
};
pub use mtext::{
    cad_char_em_advance, clamp_cad_width_factor, clamp_mtext_line_spacing_factor,
    decode_mif_and_unicode_escapes, is_valid_mtext_line_spacing_factor,
    estimate_cad_text_width, estimate_cad_text_width_with_metrics, format_stacking_text,
    is_cjk_break_char, map_unicode_subscript, map_unicode_superscript, mtext_rotation,
    mtext_rotation_deg, parse_mtext_keeping_carets,
    parse_mtext_spans_with_decoder, plain_mtext,
    preprocess_mtext_for_acadrust, preprocess_mtext_syntax, strip_mtext_codes,
    MTextStackMappers,
};
pub use scale_context::{CadUnits, PhysicalMm, ScaleContext};
pub use sort_order::{canonical_traversal, SortOrderIndex};
pub use expander::{
    as_insert, attrib_display_visible, block_base_point, build_layer_states, check_block_expand,
    effective_child_layer, inherits_parent_layer, is_zero_or_empty_layer,
    expand_insert_cells, expand_insert_cells_checked, expand_insert_cells_se3,
    expand_insert_cells_se3_capped, expand_insert_corner_cells_se3, is_insert,
    minsert_attrib_offsets_xy, minsert_grid_dims, minsert_raw_cell_count, resolve_block_record,
    resolve_insert_block, BlockExpandGuard,
    InsertCellSe3, InsertCellTransform, LayerState, WalkControl, MAX_BLOCK_DEPTH, MAX_MINSERT_DIM,
};
pub use format_units::{
    contains_ascii_alpha_token, detect_declared_unit_vote_from_texts, parse_dimpost_unit_to_m,
    parse_explicit_unit_to_meters, DeclaredUnitVote,
};
pub use transform::{
    is_ocs_normal_standard_z, normalize_ocs_normal, normalized_ocs_z, ocs_normal_is_defined,
    ocs_to_wcs_2d, wrap_deg, OrthoCamera3D,
};

/// Canonical DXF entity type label (`"LINE"`, `"LWPOLYLINE"`, `"INSERT"`, etc.).
pub fn dxftype_name(e: &acadrust::EntityType) -> &'static str {
    use acadrust::EntityType;
    // Preserve the query vocabulary where it differs from the native entity name.
    match e {
        EntityType::Dimension(_) => "DIMENSION",
        EntityType::PolyfaceMesh(_) => "POLYFACE",
        EntityType::PolygonMesh(_) => "POLYGONMESH",
        EntityType::Underlay(_) => "UNDERLAY",
        EntityType::Extended(_) => "ACAD_PROXY_ENTITY",
        EntityType::Block(_)
        | EntityType::BlockEnd(_)
        | EntityType::Seqend(_)
        | EntityType::Light(_)
        | EntityType::SectionSymbol(_)
        | EntityType::ViewBorder(_) => "OTHER",
        other if expander::is_insert(other) => "INSERT",
        _ => e.as_entity().entity_type(),
    }
}

#[cfg(test)]
mod tests {
    use super::dxftype_name;
    use acadrust::entities::{BlockEnd, Dimension, DimensionLinear, Insert, PolyfaceMesh, Underlay};
    use acadrust::{EntityType, Vector3};

    #[test]
    fn query_labels_preserve_native_exceptions() {
        let p = Vector3::ZERO;
        let mut grid = Insert::new("grid", p);
        grid.mark_as_minsert();
        let line = EntityType::Line(acadrust::entities::Line::new());
        assert_eq!(dxftype_name(&line), "LINE");
        let dim = Dimension::Linear(DimensionLinear::new(p, Vector3::UNIT_X));
        for (e, expected) in [
            (EntityType::Insert(Box::new(grid)), "INSERT"),
            (EntityType::Dimension(Box::new(dim)), "DIMENSION"),
            (EntityType::PolyfaceMesh(Box::new(PolyfaceMesh::new())), "POLYFACE"),
            (EntityType::Underlay(Box::new(Underlay::pdf())), "UNDERLAY"),
            (EntityType::BlockEnd(BlockEnd::new()), "OTHER"),
        ] {
            assert_ne!(e.as_entity().entity_type(), expected);
            assert_eq!(dxftype_name(&e), expected);
        }
    }
}
