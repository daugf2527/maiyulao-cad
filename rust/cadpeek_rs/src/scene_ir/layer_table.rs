//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
#![allow(clippy::all)]
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NormalizedLayerState {
    pub visible: bool,
    pub frozen: bool,
    pub off: bool,
    pub plottable: bool,
    pub aci: i16,
    pub true_color: Option<(u8, u8, u8)>,
}

/// Summary of a non-plotting layer (`Defpoints` or `Layer.is_plottable == false`) excluded from
/// default T5 area/loop calculations, exposed so exclusions are always visible and reversible.
#[derive(Debug, Clone, Serialize)]
pub struct ExcludedNonplotLayer {
    pub layer: String,
    pub entities: usize,
    pub length: f64,
}

/// Case-insensitive layer lookup table keyed by `name.to_ascii_lowercase()`.
#[derive(Debug, Clone, Default)]
pub struct LayerTable {
    pub states: HashMap<String, NormalizedLayerState>,
    pub canonical_names: HashMap<String, String>,
}

impl LayerTable {
    /// Derive [`LayerTable`] directly from the single canonical [`cad_kernel::build_layer_states`] map
    /// without re-scanning `doc.layers`.
    pub fn from_layer_states(layer_states: &HashMap<String, crate::LayerState>) -> Self {
        let mut states = HashMap::with_capacity(layer_states.len() + 2);
        let mut canonical_names = HashMap::with_capacity(layer_states.len() + 2);
        for (key, ls) in layer_states {
            states.insert(
                key.clone(),
                NormalizedLayerState {
                    visible: ls.visible,
                    frozen: ls.frozen,
                    off: ls.off,
                    plottable: ls.plottable,
                    aci: ls.aci as i16,
                    true_color: ls.true_color,
                },
            );
            canonical_names.insert(key.clone(), ls.canonical_name.clone());
        }
        Self {
            states,
            canonical_names,
        }
    }

    pub fn from_doc(doc: &CadDocument) -> Self {
        Self::from_layer_states(&cad_kernel::build_layer_states(doc))
    }

    pub fn get(&self, name: &str) -> Option<&NormalizedLayerState> {
        crate::doc_loader::get_ascii_ci(&self.states, name)
    }

    pub fn canonical_name<'a>(&'a self, name: &'a str) -> &'a str {
        crate::doc_loader::get_ascii_ci(&self.canonical_names, name)
            .map(|s| s.as_str())
            .unwrap_or(name)
    }

    pub fn is_visible(&self, layer_name: &str, vp_frozen: Option<&HashSet<String>>) -> bool {
        self.hidden_reason(layer_name, vp_frozen).is_none()
    }

    pub(crate) fn hidden_reason(&self, layer_name: &str, vp_frozen: Option<&HashSet<String>>) -> Option<&'static str> {
        if let Some(vf) = vp_frozen {
            if !vf.is_empty() {
                if layer_name.len() <= 128 && layer_name.is_ascii() {
                    let mut buf = [0u8; 128];
                    for (dst, &src) in buf.iter_mut().zip(layer_name.as_bytes()) {
                        *dst = src.to_ascii_lowercase();
                    }
                    let low = unsafe { std::str::from_utf8_unchecked(&buf[..layer_name.len()]) };
                    if vf.contains(low) {
                        return Some("viewport_frozen");
                    }
                } else if vf.contains(&layer_name.to_ascii_lowercase()) {
                    return Some("viewport_frozen");
                }
            }
        }
        self.get(layer_name).filter(|s| !s.visible).map(|_| "layer_hidden")
    }

    /// Returns `false` for `Defpoints` (always non-plotting in AutoCAD) and any layer with
    /// `Layer.is_plottable == false`.
    pub fn is_plottable(&self, layer_name: &str) -> bool {
        if layer_name.eq_ignore_ascii_case("defpoints") {
            return false;
        }
        self.get(layer_name).map(|s| s.plottable).unwrap_or(true)
    }

    pub(crate) fn is_entity_plottable(&self, ent: &SceneEntity) -> bool {
        !ent.nonplot_in_source && self.is_plottable(&ent.layer)
    }

    /// Call after applying the layer filter, so an explicit selection overrides plot flags.
    pub(crate) fn measure_entity(&self, ent: &SceneEntity, include_nonplot: bool, selected: bool) -> bool {
        include_nonplot || selected || self.is_entity_plottable(ent)
    }
}

pub fn build_normalized_layer_table(doc: &CadDocument) -> LayerTable {
    LayerTable::from_doc(doc)
}

/// Resolve an entity's effective layer at explicit block recursion `depth` via canonical
/// `cad_kernel::effective_child_layer` (falling back to `"0"` when the resolved layer name is empty).
#[inline]
pub fn resolve_effective_layer_at_depth(
    ent_layer: &str,
    parent_layer: Option<&str>,
    depth: usize,
) -> String {
    let resolved = cad_kernel::effective_child_layer(
        ent_layer,
        parent_layer.unwrap_or(""),
        depth,
    );
    if resolved.is_empty() {
        "0".to_string()
    } else {
        resolved.to_string()
    }
}

/// Resolve an entity's effective layer: entities on layer `"0"` (or empty) inside a block
/// (`parent_layer.is_some()`) inherit `parent_layer` via `cad_kernel::effective_child_layer`.
#[inline]
pub fn resolve_effective_layer(ent_layer: &str, parent_layer: Option<&str>) -> String {
    resolve_effective_layer_at_depth(ent_layer, parent_layer, usize::from(parent_layer.is_some()))
}

/// Build a case-insensitive (lowercased) `VPFROZEN` layer set from a `Viewport`.
pub fn build_vp_frozen_set(doc: &CadDocument, vp: &Viewport) -> HashSet<String> {
    if vp.frozen_layers.is_empty() {
        return HashSet::new();
    }
    let mut handle_to_lower: HashMap<Handle, String> = HashMap::with_capacity(doc.layers.len());
    for ly in doc.layers.iter() {
        handle_to_lower.insert(ly.handle, ly.name.to_ascii_lowercase());
    }
    let mut out = HashSet::with_capacity(vp.frozen_layers.len());
    for fh in &vp.frozen_layers {
        if let Some(name) = handle_to_lower.get(fh) {
            out.insert(name.clone());
        }
    }
    out
}

/// Lowercase an iterator of layer names into a case-insensitive `VPFROZEN` set.
pub fn normalize_vp_frozen_names<'a>(names: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    names.into_iter().map(|s| s.to_ascii_lowercase()).collect()
}
