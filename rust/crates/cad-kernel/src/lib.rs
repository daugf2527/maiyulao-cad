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
pub mod expander;
pub mod format_units;
pub mod scale_context;
pub mod transform;

pub use ablation::{domain_lexicons_disabled, project_consistency_disabled};
pub use canonical_scene::{
    CanonicalClipRegion, CanonicalDiagnostics, CanonicalEntity, CanonicalScene,
    CanonicalVisualStyle,
};
pub use curves::ArcStepPolicy;
pub use degradation::DegradationMeta;
pub use scale_context::{CadUnits, PhysicalMm, ScaleContext};
pub use expander::{
    as_insert, block_base_point, build_layer_states, check_block_expand, compose_mat2d,
    effective_child_layer, expand_insert_cells, expand_insert_cells_checked,
    expand_insert_cells_se3, expand_insert_cells_se3_capped,
    expand_insert_corner_cells_se3, is_insert, minsert_grid_dims, minsert_raw_cell_count,
    resolve_block_record, resolve_insert_block, walk_entity_dag_with_ctx, walk_entity_dag_with_mat4,
    walk_insert_entities, walk_insert_entities_rec, BlockExpandGuard, DagWalkOpts, InsertCellSe3,
    InsertCellTransform, LayerState, WalkControl, MAX_BLOCK_DEPTH, MAX_MINSERT_DIM,
};
pub use format_units::{
    detect_declared_unit_vote_from_texts, parse_dimpost_unit_to_m, DeclaredUnitVote,
};
pub use transform::{
    is_ocs_normal_standard_z, normalize_ocs_normal, normalized_ocs_z, ocs_to_wcs_2d,
};
