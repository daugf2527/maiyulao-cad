//! `cad-kernel`: Domain-agnostic CAD geometry, SE(3) transforms, analytic curves,
//! dimensional unit parsing, unified `CanonicalScene` contract, and the single
//! authoritative `INSERT` / `MINSERT` block expander for the entire workspace.
//!
//! Architectural boundary (enforced by Cargo at compile time):
//! `cad-kernel` has ZERO dependencies on domain packs, plugins, enablers, or sidecars.

pub mod canonical_scene;
pub mod curves;
pub mod expander;
pub mod format_units;
pub mod transform;

pub use canonical_scene::{
    CanonicalClipRegion, CanonicalDiagnostics, CanonicalEntity, CanonicalScene,
    CanonicalVisualStyle,
};
pub use expander::{
    as_insert, build_layer_states, check_block_expand, expand_insert_cells, is_insert,
    walk_insert_entities, BlockExpandGuard, InsertCellTransform, LayerState, MAX_BLOCK_DEPTH,
};
pub use format_units::{
    detect_declared_unit_vote_from_texts, parse_dimpost_unit_to_m, DeclaredUnitVote,
};
