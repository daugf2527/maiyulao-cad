//! Process-level offline review probe hooks (compiled only under `test` or `feature = "test-probes"`).
//! Allows `maiyulao-cad`'s `scene_ir::layer_probe` test harness to drive sensitivity trials
//! without pulling `env::var` or `acadrust/render` into `cad-scene-ir`.

use super::OpenSeg;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

pub type SplineCut = ([[usize; 2]; 2], [f64; 2], [f64; 2]);

#[derive(Clone, Copy)]
pub struct ReviewProbeHooks {
    pub review_option: fn(&str) -> bool,
    pub selected_inputs: fn(&str) -> BTreeMap<usize, String>,
    pub spline_cuts: fn() -> Option<Vec<SplineCut>>,
    pub strict_ends: fn(&[OpenSeg]) -> Option<HashSet<usize>>,
}

static REVIEW_HOOKS: OnceLock<ReviewProbeHooks> = OnceLock::new();

pub fn register_review_hooks(hooks: ReviewProbeHooks) {
    let _ = REVIEW_HOOKS.set(hooks);
}

#[inline]
pub fn review_option(option: &str) -> bool {
    REVIEW_HOOKS
        .get()
        .is_some_and(|h| (h.review_option)(option))
}

#[inline]
pub fn selected_inputs(space: &str) -> BTreeMap<usize, String> {
    REVIEW_HOOKS
        .get()
        .map(|h| (h.selected_inputs)(space))
        .unwrap_or_default()
}

#[inline]
pub fn spline_cuts() -> Option<Vec<SplineCut>> {
    REVIEW_HOOKS.get().and_then(|h| (h.spline_cuts)())
}

#[inline]
pub fn strict_ends(segments: &[OpenSeg]) -> Option<HashSet<usize>> {
    REVIEW_HOOKS.get().and_then(|h| (h.strict_ends)(segments))
}
