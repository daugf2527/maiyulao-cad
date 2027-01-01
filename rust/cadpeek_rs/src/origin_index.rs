//! Reverse lookup for V1 PDF marks. Index queries and traced exports capture
//! placement metadata. Ordinary exports keep the compact primitive runs.
use crate::{rich_ir::PreparedLayout, CadError};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct Placement {
    pub handle: String,
    pub lineage_id: Option<String>,
    pub block: String,
    pub row: u16,
    pub col: u16,
    pub source_document_id: usize,
}

#[derive(Debug, Serialize)]
pub struct OriginInstance {
    pub instance: String,
    pub kind: &'static str,
    pub handle: String,
    pub source_type: &'static str,
    pub layer: String,
    pub lineage_id: Option<String>,
    pub source_document_id: usize,
    pub insert_handle_path: Vec<String>,
    pub block_path: Vec<String>,
    pub placements: Vec<Placement>,
    pub viewport_handle: Option<String>,
    pub viewport_id: Option<i16>,
    pub xref_depth: usize,
    /// Indexed primitive slots, not a claim that each was painted.
    pub part_count: usize,
    /// Previous export, when this input is itself a returned DWG.
    pub pdf_origin: Option<cad_kernel::origin::PaintOrigin>,
}

impl OriginInstance {
    /// Keep the complete placement chain without copying user-provided block names.
    pub(crate) fn trace(&self, stage: &str) {
        let placements: Vec<_> = self
            .placements
            .iter()
            .map(|p| {
                serde_json::json!({
                    "handle":p.handle, "lineage_id":p.lineage_id, "row":p.row, "col":p.col,
                    "source_document_id":p.source_document_id
                })
            })
            .collect();
        crate::cad_trace::emit_entity(
            stage,
            &self.instance,
            serde_json::json!({
                "handle":self.handle, "lineage_id":self.lineage_id, "kind":self.kind,
                "insert_handle_path":self.insert_handle_path, "count":self.part_count,
                "parent":self.placements.first().and_then(|p|p.lineage_id.as_deref()),
                "placements":placements, "source_document_id":self.source_document_id,
                "xref_depth":self.xref_depth, "viewport_handle":self.viewport_handle,
                "viewport_id":self.viewport_id, "pdf_origin":self.pdf_origin
            }),
        );
    }
}

#[derive(Debug, Serialize)]
pub struct OriginIndex {
    pub snapshot_version: String,
    pub layout: String,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub unsupported_count: usize,
    pub instances: Vec<OriginInstance>,
}

fn parse_instance(text: &str) -> Result<u128, CadError> {
    let invalid = || CadError::invalid_args("expected a nonzero 32-digit hex PDF instance");
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    u128::from_str_radix(text, 16)
        .ok()
        .filter(|value| *value != 0)
        .ok_or_else(invalid)
}

/// Follow the same layout, draw order, visibility and part numbering as a
/// default, uncropped single-page PDF. Repeated runs remain separate.
pub fn build(path: &str, layout: &str, source: Option<&str>) -> Result<OriginIndex, CadError> {
    let filter = source.map(parse_instance).transpose()?;
    if layout.eq_ignore_ascii_case("all") {
        return Err(CadError::invalid_args("origin index requires one layout"));
    }
    crate::doc_loader::with_request_layout_snapshot(path, layout, || {
        let (loaded, _, _) = crate::doc_loader::load_versioned_doc(path, None)?;
        let file = Path::new(path);
        let doc = &loaded.doc;
        let prepared = PreparedLayout::prepare(doc, file, layout, true, true)?;
        let snapshot = crate::cache_version::verify_request_snapshot_version_typed(file, None)?;
        let opts = crate::pdf_export::origin_options(&prepared)?;
        let (scene, pdf) =
            crate::rich_ir::normalize::build_for_index(doc, file, &prepared, &opts, filter);
        scene.check_publish_limits()?;
        if pdf.walk_limited {
            return Err(CadError::resource_limit(
                "PDF origin index traversal exceeded the array or entity limit",
            ));
        }
        let instances = pdf.instances.ok_or_else(|| {
            CadError::parse_error("invalid drawing lineage during PDF origin lookup")
        })?;
        crate::cache_version::verify_file_snapshot_version_typed(file, Some(&snapshot))?;
        Ok(OriginIndex {
            snapshot_version: snapshot,
            layout: scene.active_layout,
            depth_truncated_count: scene.depth_truncated_count,
            cycle_refs_count: scene.cycle_refs_count,
            unsupported_count: scene.unsupported_count,
            instances,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_pdf_instance_selection() {
        assert_eq!(
            parse_instance("0000000000000000000000000000000A").unwrap(),
            10
        );
        for bad in [
            "",
            "A3",
            "+000000000000000000000000000000A",
            "00000000000000000000000000000000",
        ] {
            assert!(parse_instance(bad).is_err());
        }
    }
}
