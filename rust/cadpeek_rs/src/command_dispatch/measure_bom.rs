//! Match source INSERT metadata to measured placements before page slicing.

use std::collections::{HashMap, HashSet};

use acadrust::CadDocument;
use cad_enablers::DuplicateBlockAnomaly;

use crate::measure_search::{visit_measure_placements, MeasureInsertScope};
use crate::native_enablers_bridge::{
    dynamic_blocks_for_handles, overlapping_block_duplicates, MeasureNativeEnrichments,
};
use crate::CadError;

/// The placements one `measure` response describes: the same layouts, regions, layers and block
/// filter as its rows. The CLI and MCP use it for every response that counts blocks (stats,
/// loops, `--only blocks`, `--instances`, single layout or `--layout all`), PyO3 for its stats,
/// and the script host (`cad.measure`, `doc.measure`) for `instances: true`, single layout or
/// `layout: "all"`, so those entry points report the same variants for the same input.
///
/// Each layout selects its placements with [`visit_measure_placements`]: the predicate
/// `total_inserts`/`by_block` count with, or the `--instances` pager's own filter.
pub(crate) struct PlacementScope<'a> {
    pub layouts: &'a [(&'a str, Option<[f64; 4]>)],
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub instances: bool,
    pub block: Option<&'a str>,
}

/// One host-drawing placement the scope selected, as its scene row reports it.
struct Placement {
    handle: u64,
    handle_hex: String,
    path: Vec<String>,
    space: String,
}

impl PlacementScope<'_> {
    /// [`Self::native`] on the cached document of `path`.
    pub(crate) fn native_for(&self, path: &str) -> Result<MeasureNativeEnrichments, CadError> {
        let cached = crate::load_cad_doc_cached(path)?;
        self.native(path, &cached.doc)
    }

    /// Dynamic BOM variants and overlapping duplicates of the placements in this scope.
    ///
    /// `count` is the number of distinct physical placements (unique `insert_handle_path`): one
    /// Model INSERT seen through N viewports, or listed for Model and its viewports under
    /// `--layout all`, is one variant unit (#6.24 never adds Model and paper twice). The
    /// `insert_handles` / `insert_handle_paths` / `insert_spaces` arrays stay one entry per
    /// scene row, `(space, path)`, so they still join the `--instances` rows one to one.
    pub(crate) fn native(
        &self,
        path: &str,
        doc: &CadDocument,
    ) -> Result<MeasureNativeEnrichments, CadError> {
        let mut placements = Vec::new();
        let mut degraded_reasons: Vec<String> = Vec::new();
        for &(layout, bbox) in self.layouts {
            let scene =
                crate::scene_ir::load_or_build_scene_with_rotate(path, layout, self.auto_rotate)?;
            let scope = MeasureInsertScope {
                layout,
                layers: self.layers,
                bbox: bbox.map(|[x0, y0, x1, y1]| (x0, y0, x1, y1)),
                instances: self.instances,
                block: if self.instances { self.block } else { None },
            };
            let reasons = visit_measure_placements(&scene, &scope, |row| {
                // Never resolve an XREF handle in the host drawing.
                if row.source_document_id == 0 {
                    placements.push(Placement {
                        handle: row.handle,
                        handle_hex: row.handle_hex.clone(),
                        path: row.insert_handle_path.to_vec(),
                        space: row.space.clone(),
                    });
                }
            })?;
            // A scene that left placements unexpanded (unresolved block, depth/cycle limit,
            // MINSERT cap, entity budget) makes the counts below a lower bound: say so.
            for reason in reasons {
                if !degraded_reasons.contains(&reason) {
                    degraded_reasons.push(reason);
                }
            }
        }
        // Evaluate each selected source INSERT once (nested and MINSERT placements repeat it),
        // whatever space or block definition it lives in.
        let infos = dynamic_blocks_for_handles(doc, placements.iter().map(|p| p.handle));
        let mut variants = cad_enablers::group_dynamic_bom_variants_from_instances(&infos);
        let mut by_handle = HashMap::new();
        for (index, variant) in variants.iter_mut().enumerate() {
            for handle in variant.insert_handles.drain(..) {
                by_handle.insert(handle, index);
            }
        }
        for placement in &placements {
            if let Some(&index) = by_handle.get(&placement.handle_hex) {
                // One source INSERT expands to many placements: nested blocks and MINSERT
                // cells differ by path, viewports (and Model under --layout all) by space.
                // Keep both so each entry joins one --instances row.
                let variant = &mut variants[index];
                variant.insert_handles.push(placement.handle_hex.clone());
                variant.insert_handle_paths.push(placement.path.clone());
                variant.insert_spaces.push(placement.space.clone());
            }
        }
        variants.retain_mut(|variant| {
            variant.count = variant.insert_handle_paths.iter().collect::<HashSet<_>>().len();
            variant.count > 0
        });
        // Duplicates are top-level INSERTs: count only the copies the same predicates selected.
        let in_scope: HashSet<&str> = placements.iter().map(|p| p.handle_hex.as_str()).collect();
        // Every layout's own stacks, paper sheets and evaluated dynamic variants included
        // (#1752); the selected handles then keep the copies of this response's layouts.
        let stacks = overlapping_block_duplicates(doc, None);
        let duplicates = extra_copies_in_scope(&stacks, &in_scope);
        Ok(MeasureNativeEnrichments {
            dynamic_bom_variants: (!variants.is_empty()).then_some(variants),
            overlapping_block_duplicates_count: Some(duplicates),
            dynamic_bom_degraded_reasons: (!degraded_reasons.is_empty())
                .then_some(degraded_reasons),
        })
    }
}

/// Extra copies among the selected members of each stack of identical INSERTs.
///
/// The detector reports every copy after the first of a stack as a duplicate of that first INSERT
/// (`original_handle`), whatever layer each copy sits on. Counting per stack (selected members
/// minus one) keeps the answer independent of which copy it saw first: a `--layer` or region that
/// keeps one copy of a pair reports no duplicate, one that keeps two copies reports one.
fn extra_copies_in_scope(duplicates: &[DuplicateBlockAnomaly], in_scope: &HashSet<&str>) -> usize {
    let selected = |handle: &str| usize::from(in_scope.contains(handle));
    let mut stacks: HashMap<&str, usize> = HashMap::new();
    for dup in duplicates {
        let original = dup.original_handle.as_str();
        let members = stacks.entry(original).or_insert_with(|| selected(original));
        *members += selected(&dup.duplicate_handle);
    }
    stacks.values().map(|members| members.saturating_sub(1)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dup(duplicate: &str, original: &str, layer: &str) -> DuplicateBlockAnomaly {
        DuplicateBlockAnomaly {
            block_name: "HYDRANT".into(),
            duplicate_handle: duplicate.into(),
            original_handle: original.into(),
            layer: layer.into(),
            insertion_point: [0.0; 3],
            scale: [1.0; 3],
            rotation: 0.0,
        }
    }

    #[test]
    fn a_stack_counts_its_selected_copies_beyond_the_first() {
        // Stack A1 (layer A) <- B1, B2 (layer B); pair C1 <- C2 (layer C).
        let dups = [dup("B1", "A1", "B"), dup("B2", "A1", "B"), dup("C2", "C1", "C")];
        let count =
            |handles: &[&str]| extra_copies_in_scope(&dups, &handles.iter().copied().collect());
        assert_eq!(count(&["A1", "B1", "B2", "C1", "C2"]), 3);
        // Only one copy of a stack selected: nothing overlaps it, whichever copy that is.
        assert_eq!(count(&["A1"]), 0);
        assert_eq!(count(&["B1"]), 0);
        assert_eq!(count(&["C2"]), 0);
        // The first copy left out (e.g. `--layer B`) still leaves B1 and B2 stacked.
        assert_eq!(count(&["B1", "B2"]), 1);
        assert_eq!(count(&["A1", "B2", "C1"]), 1);
        assert_eq!(count(&[]), 0);
        assert_eq!(extra_copies_in_scope(&[], &["A1"].into_iter().collect()), 0);
    }
}
