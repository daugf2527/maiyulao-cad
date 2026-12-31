//! Match source INSERT metadata to measured placements before page slicing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::cache_version::FileVersion;
use crate::doc_loader::CachedCadDoc;
use crate::native_enablers_bridge::MeasureNativeEnrichments;
use crate::scene_ir::{block_instance_page, load_scene_snapshot, PageCursor};
use crate::CadError;

/// The placements one `measure` response describes: the same layouts, regions, layers and block
/// filter as its rows, shared by the CLI, MCP, PyO3 and the script host (`cad.measure`,
/// `doc.measure`), so every entry point reports the same variants for the same input.
pub(crate) struct PlacementScope<'a> {
    pub layouts: &'a [(&'a str, Option<[f64; 4]>)],
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub instances: bool,
    pub block: Option<&'a str>,
}

impl PlacementScope<'_> {
    /// [`Self::native`] on the cached document of `path`.
    pub(crate) fn native_for(&self, path: &str) -> Result<MeasureNativeEnrichments, CadError> {
        let (cached, _, version) = crate::doc_loader::load_versioned_doc(path, None)?;
        self.native(path, &cached, version)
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
        cached: &Arc<CachedCadDoc>,
        version: FileVersion,
    ) -> Result<MeasureNativeEnrichments, CadError> {
        // Resolve parameters once per source INSERT, even for repeated nested blocks.
        let doc = &cached.doc;
        let mut variants =
            cad_enablers::group_dynamic_bom_variants_from_entities(doc, doc.entities());
        let mut duplicates = cad_enablers::run_smart_block_count(doc).overlapping_duplicates;
        // Static drawings without duplicates (including large paged grids) need no scene.
        if variants.is_empty() && duplicates.is_empty() {
            return Ok(MeasureNativeEnrichments {
                overlapping_block_duplicates_count: Some(0),
                ..Default::default()
            });
        }
        let mut by_handle = HashMap::new();
        for (index, variant) in variants.iter_mut().enumerate() {
            variant.insert_handle_paths.clear();
            variant.insert_spaces.clear();
            for handle in variant.insert_handles.drain(..) {
                by_handle.insert(handle, index);
            }
        }
        let mut in_scope = HashSet::new();
        let mut degraded_reasons = Vec::new();
        for &(layout, bbox) in self.layouts {
            let scene =
                load_scene_snapshot(path, layout, self.auto_rotate, Some((cached, version)))?;
            // Use the instance pager's exact layer, block and spatial predicates.
            // Its observer sees every match, including rows before/after the page.
            let page = block_instance_page(
                &scene,
                self.block,
                bbox,
                self.layers,
                PageCursor {
                    offset: usize::MAX,
                    limit: 0,
                },
                |row| {
                    // Stats count the paper itself, while --instances also reports
                    // viewport placements. Never resolve an XREF handle in the host.
                    if row.source_document_id != 0
                        || (!self.instances
                            && !scene.is_model_space
                            && !row.space.eq_ignore_ascii_case(layout))
                    {
                        return;
                    }
                    in_scope.insert(row.handle_hex.clone());
                    if let Some(&index) = by_handle.get(&row.handle_hex) {
                        // One source INSERT expands to many placements: nested blocks and
                        // MINSERT cells differ by path, viewports (and Model under --layout
                        // all) by space. Keep both so each entry joins one --instances row.
                        let variant = &mut variants[index];
                        variant.insert_handles.push(row.handle_hex.clone());
                        variant.insert_handle_paths.push(row.insert_handle_path.to_vec());
                        variant.insert_spaces.push(row.space.clone());
                    }
                },
                |_| (),
            );
            // A truncated scene (MINSERT cap, block depth or entity budget) never expanded
            // some placements, so the counts below are a lower bound: say so.
            if page.truncated {
                for reason in page.degraded_reasons {
                    if !degraded_reasons.contains(&reason) {
                        degraded_reasons.push(reason);
                    }
                }
            }
        }
        variants.retain_mut(|variant| {
            variant.count =
                variant.insert_handle_paths.iter().collect::<HashSet<_>>().len();
            variant.count > 0
        });
        // Duplicates are top-level INSERTs: keep those the same predicates selected.
        duplicates.retain(|dup| in_scope.contains(&dup.duplicate_handle));
        Ok(MeasureNativeEnrichments {
            dynamic_bom_variants: (!variants.is_empty()).then_some(variants),
            overlapping_block_duplicates_count: Some(duplicates.len()),
            dynamic_bom_degraded_reasons: (!degraded_reasons.is_empty())
                .then_some(degraded_reasons),
        })
    }
}
