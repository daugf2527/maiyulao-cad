//! Thin re-export shim forwarding canonical layer-table resolution to `cad_kernel::layer_table`.
use super::SceneEntity;

pub use cad_kernel::layer_table::{
    build_normalized_layer_table, build_vp_frozen_set, normalize_vp_frozen_names,
    resolve_effective_layer, resolve_effective_layer_at_depth, ExcludedNonplotLayer, LayerTable,
    NormalizedLayerState, PlottableEntity,
};

impl PlottableEntity for SceneEntity {
    #[inline]
    fn entity_layer(&self) -> &str {
        &self.layer
    }

    #[inline]
    fn is_nonplot_in_source(&self) -> bool {
        self.nonplot_in_source
    }
}
