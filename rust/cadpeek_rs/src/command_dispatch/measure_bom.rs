//! Match source INSERT metadata to measured placements before page slicing.

use std::collections::HashMap;
use std::sync::Arc;

use cad_plugin_api::DynamicBomVariant;

use crate::cache_version::FileVersion;
use crate::doc_loader::CachedCadDoc;
use crate::scene_ir::{block_instance_page, load_scene_snapshot, PageCursor};
use crate::CadError;

pub(super) struct PlacementScope<'a> {
    pub layouts: &'a [(&'a str, Option<[f64; 4]>)],
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub instances: bool,
    pub block: Option<&'a str>,
}

impl PlacementScope<'_> {
    pub(super) fn variants(
        &self,
        path: &str,
        cached: &Arc<CachedCadDoc>,
        version: FileVersion,
    ) -> Result<Vec<DynamicBomVariant>, CadError> {
        // Resolve parameters once per source INSERT, even for repeated nested blocks.
        // Static drawings (including large paged grids) need no additional scene.
        let doc = &cached.doc;
        let mut variants =
            cad_enablers::group_dynamic_bom_variants_from_entities(doc, doc.entities());
        if variants.is_empty() {
            return Ok(variants);
        }
        let mut by_handle = HashMap::new();
        for (index, variant) in variants.iter_mut().enumerate() {
            variant.insert_handle_paths.clear();
            variant.insert_spaces.clear();
            for handle in variant.insert_handles.drain(..) {
                by_handle.insert(handle, index);
            }
        }
        for &(layout, bbox) in self.layouts {
            let scene =
                load_scene_snapshot(path, layout, self.auto_rotate, Some((cached, version)))?;
            // Use the instance pager's exact layer, block and spatial predicates.
            // Its observer sees every match, including rows before/after the page.
            block_instance_page(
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
        }
        variants.retain_mut(|variant| {
            variant.count = variant.insert_handles.len();
            variant.count > 0
        });
        Ok(variants)
    }
}
