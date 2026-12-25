//! Case-insensitive layer visibility, plot-flag, and `VPFROZEN` resolution table.
//!
//! Built directly from the single canonical [`crate::build_layer_states`] map and
//! [`crate::effective_child_layer`] block-layer inheritance rule.

use crate::expander::LayerState;
use acadrust::entities::Viewport;
use acadrust::{CadDocument, Handle};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

/// Normalized per-layer visibility, plottability, and color state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NormalizedLayerState {
    pub visible: bool,
    pub frozen: bool,
    pub off: bool,
    pub plottable: bool,
    pub aci: i16,
    pub true_color: Option<(u8, u8, u8)>,
}

/// ACI reported for a resolved color: the nearest palette entry for a true color, else `aci`.
///
/// Scene rows and layer states keep ACI 7 as the placeholder for an RGB or color book color.
/// Output reports the nearest ACI instead, so callers that read only `aci` or `color` still get a
/// close color, and the exact value goes in a separate `rgb` field.
#[inline]
pub fn reported_aci(aci: u16, rgb: Option<[u8; 3]>) -> u16 {
    match rgb {
        Some([r, g, b]) => u16::from(acadrust::types::nearest_aci(r, g, b)),
        None => aci,
    }
}

/// Summary of a non-plotting layer (`Defpoints` or `Layer.is_plottable == false`) excluded from
/// default area/loop calculations, exposed so exclusions are always visible and reversible.
#[derive(Debug, Clone, Serialize)]
pub struct ExcludedNonplotLayer {
    pub layer: String,
    pub entities: usize,
    pub length: f64,
}

/// Read-only projection of an entity's effective layer and source non-plot flag, allowing
/// [`LayerTable::is_entity_plottable`] and [`LayerTable::measure_entity`] to operate uniformly
/// across scene-entity representations without coupling `cad-kernel` to downstream crates.
pub trait PlottableEntity {
    fn entity_layer(&self) -> &str;
    fn is_nonplot_in_source(&self) -> bool;
}

/// Zero-alloc stack-buffer ASCII case-insensitive lookup in a lowercase-keyed `HashMap`.
#[inline]
pub fn get_ascii_ci<'a, V>(map: &'a HashMap<String, V>, key: &str) -> Option<&'a V> {
    if key.len() <= 128 && key.is_ascii() {
        let mut buf = [0u8; 128];
        for (dst, &src) in buf.iter_mut().zip(key.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(low) = std::str::from_utf8(&buf[..key.len()]) {
            return map.get(low);
        }
    }
    if !key.bytes().any(|b| b.is_ascii_uppercase()) {
        map.get(key)
    } else {
        map.get(&key.to_ascii_lowercase())
    }
}

/// Case-insensitive layer lookup table keyed by `name.to_ascii_lowercase()`.
#[derive(Debug, Clone, Default)]
pub struct LayerTable {
    pub states: HashMap<String, NormalizedLayerState>,
    pub canonical_names: HashMap<String, String>,
}

impl LayerTable {
    /// Derive [`LayerTable`] directly from the single canonical [`crate::build_layer_states`] map
    /// without re-scanning `doc.layers`.
    pub fn from_layer_states(layer_states: &HashMap<String, LayerState>) -> Self {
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
        Self::from_layer_states(&crate::build_layer_states(doc))
    }

    pub fn get(&self, name: &str) -> Option<&NormalizedLayerState> {
        get_ascii_ci(&self.states, name)
    }

    pub fn canonical_name<'a>(&'a self, name: &'a str) -> &'a str {
        get_ascii_ci(&self.canonical_names, name)
            .map(|s| s.as_str())
            .unwrap_or(name)
    }

    pub fn is_visible(&self, layer_name: &str, vp_frozen: Option<&HashSet<String>>) -> bool {
        self.hidden_reason(layer_name, vp_frozen).is_none()
    }

    pub fn hidden_reason(
        &self,
        layer_name: &str,
        vp_frozen: Option<&HashSet<String>>,
    ) -> Option<&'static str> {
        if let Some(vf) = vp_frozen {
            if !vf.is_empty() {
                if layer_name.len() <= 128 && layer_name.is_ascii() {
                    let mut buf = [0u8; 128];
                    for (dst, &src) in buf.iter_mut().zip(layer_name.as_bytes()) {
                        *dst = src.to_ascii_lowercase();
                    }
                    if let Ok(low) = std::str::from_utf8(&buf[..layer_name.len()]) {
                        if vf.contains(low) {
                            return Some("viewport_frozen");
                        }
                    }
                } else if vf.contains(&layer_name.to_ascii_lowercase()) {
                    return Some("viewport_frozen");
                }
            }
        }
        self.get(layer_name)
            .filter(|s| !s.visible)
            .map(|_| "layer_hidden")
    }

    /// Returns `false` for `Defpoints` (always non-plotting in AutoCAD) and any layer with
    /// `Layer.is_plottable == false`.
    pub fn is_plottable(&self, layer_name: &str) -> bool {
        if layer_name.eq_ignore_ascii_case("defpoints") {
            return false;
        }
        self.get(layer_name).map(|s| s.plottable).unwrap_or(true)
    }

    #[inline]
    pub fn is_entity_plottable(&self, ent: &impl PlottableEntity) -> bool {
        !ent.is_nonplot_in_source() && self.is_plottable(ent.entity_layer())
    }

    /// Call after applying the layer filter, so an explicit selection overrides plot flags.
    #[inline]
    pub fn measure_entity(
        &self,
        ent: &impl PlottableEntity,
        include_nonplot: bool,
        selected: bool,
    ) -> bool {
        include_nonplot || selected || self.is_entity_plottable(ent)
    }
}

pub fn build_normalized_layer_table(doc: &CadDocument) -> LayerTable {
    LayerTable::from_doc(doc)
}

/// Resolve an entity's effective layer at explicit block recursion `depth` via canonical
/// [`crate::effective_child_layer`] (falling back to `"0"` when the resolved layer name is empty).
#[inline]
pub fn resolve_effective_layer_at_depth(
    ent_layer: &str,
    parent_layer: Option<&str>,
    depth: usize,
) -> String {
    let resolved = crate::effective_child_layer(ent_layer, parent_layer.unwrap_or(""), depth);
    if resolved.is_empty() {
        "0".to_string()
    } else {
        resolved.to_string()
    }
}

/// Resolve an entity's effective layer: entities on layer `"0"` (or empty) inside a block
/// (`parent_layer.is_some()`) inherit `parent_layer` via [`crate::effective_child_layer`].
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

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::tables::Layer;

    struct DummyEnt<'a>(&'a str, bool);
    impl PlottableEntity for DummyEnt<'_> {
        fn entity_layer(&self) -> &str {
            self.0
        }
        fn is_nonplot_in_source(&self) -> bool {
            self.1
        }
    }

    #[test]
    fn reported_aci_uses_nearest_palette_entry_for_true_color() {
        assert_eq!(reported_aci(30, None), 30);
        assert_eq!(reported_aci(7, Some([255, 0, 0])), 1);
        assert_eq!(reported_aci(7, Some([255, 255, 255])), 7);
        // 16744448 (0xFF8000) is closest to ACI 30 (255, 127, 0).
        assert_eq!(reported_aci(7, Some([255, 128, 0])), 30);
    }

    #[test]
    fn layer_visibility_plottability_and_vp_frozen() {
        let mut doc = CadDocument::new();
        let mut wall = Layer::new("A-WALL");
        wall.is_plottable = true;
        doc.layers.add(wall).expect("add A-WALL");

        let mut hidden = Layer::new("HIDDEN_LY");
        hidden.flags.frozen = true;
        doc.layers.add(hidden).expect("add HIDDEN_LY");

        let mut nonplot = Layer::new("NOPLOT");
        nonplot.is_plottable = false;
        doc.layers.add(nonplot).expect("add NOPLOT");

        let lt = build_normalized_layer_table(&doc);
        assert_eq!(lt.canonical_name("a-wall"), "A-WALL");
        assert!(lt.is_visible("a-wall", None));
        assert!(!lt.is_visible("hidden_ly", None));
        assert_eq!(lt.hidden_reason("hidden_ly", None), Some("layer_hidden"));

        let vpf = normalize_vp_frozen_names(["A-WALL"]);
        assert!(!lt.is_visible("a-wall", Some(&vpf)));
        assert_eq!(lt.hidden_reason("a-wall", Some(&vpf)), Some("viewport_frozen"));

        assert!(!lt.is_plottable("Defpoints"));
        assert!(!lt.is_plottable("NOPLOT"));
        assert!(lt.is_plottable("A-WALL"));

        assert!(lt.measure_entity(&DummyEnt("A-WALL", false), false, false));
        assert!(!lt.measure_entity(&DummyEnt("A-WALL", true), false, false));
        assert!(lt.measure_entity(&DummyEnt("NOPLOT", false), false, true));
        assert!(lt.measure_entity(&DummyEnt("NOPLOT", false), true, false));
        assert_eq!(resolve_effective_layer("0", Some("A-WALL")), "A-WALL");
        assert_eq!(resolve_effective_layer("", None), "0");
    }
}
