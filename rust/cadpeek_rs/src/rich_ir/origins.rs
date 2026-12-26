//! Source runs follow paint order. Indexed scenes retain the actual ancestry,
//! PDFs retain just a digest of each placement, and plain paint tracks neither.
use acadrust::{entities::Insert, CadDocument};
use cad_kernel::{origin::PaintOrigin, InsertCellSe3};
use std::{ops::Range, path::Path, sync::Arc};
use xxhash_rust::xxh3::Xxh3;

#[derive(Debug, Clone, Default)]
pub(super) struct Origins {
    paths: Vec<(usize, String, String)>,
    pub(super) runs: Runs<(u64, usize)>,
}

impl Origins {
    pub(super) fn path(&self, mut id: usize) -> (Arc<[String]>, Arc<[String]>) {
        let (mut blocks, mut inserts) = (Vec::new(), Vec::new());
        while id != 0 {
            let (parent, name, key) = &self.paths[id - 1];
            blocks.push(name.clone());
            inserts.push(key.clone());
            id = *parent;
        }
        blocks.reverse();
        inserts.reverse();
        (blocks.into(), inserts.into())
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Runs<T>(pub(super) Vec<(Range<usize>, T)>);

impl<T> Runs<T> {
    /// Commit after expansion. Anonymous graphics (dimensions, tables, etc.)
    /// belong to their outer entity. INSERT itself never commits a run.
    pub(super) fn record(&mut self, span: Range<usize>, source: Option<T>) {
        while self.0.last().is_some_and(|(r, _)| r.start >= span.start) {
            self.0.pop();
        }
        if let Some(source) = source {
            self.0.push((span, source));
        }
    }
}

#[derive(Default)]
pub(crate) struct PdfPrimitives {
    pub geometric_strokes: Vec<usize>,
    pub(super) runs: Runs<(&'static str, u128)>,
}

impl PdfPrimitives {
    pub(crate) fn origin(&self, index: usize) -> Option<PaintOrigin> {
        let runs = &self.runs.0;
        let (span, (kind, instance)) = runs.get(runs.partition_point(|(r, _)| r.end <= index))?;
        Some(PaintOrigin {
            kind,
            instance: *instance,
            part: u32::try_from(index.checked_sub(span.start)?).ok()?,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum OriginPath {
    Off,
    Indexed(usize),
    Pdf(u128),
}

// Frame variable-length components explicitly. Zero denotes a missing parent handle.
fn digest(parts: &[&[u8]]) -> u128 {
    let mut h = Xxh3::new();
    for part in parts {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.digest128().max(1)
}

impl OriginPath {
    pub(super) fn pdf(doc: &CadDocument, path: &Path, layout: &str) -> Self {
        let key = path.to_string_lossy();
        // Layout preparation already captured the request identity, including
        // resolved XREF dependencies. In-memory documents may lack a snapshot.
        let snapshot = crate::doc_loader::request_doc_id(&key);
        Self::Pdf(digest(&[
            b"cad.paint.v1",
            snapshot.as_deref().unwrap_or(&key).as_bytes(),
            doc.header.fingerprint_guid.as_bytes(),
            doc.header.version_guid.as_bytes(),
            layout.as_bytes(),
        ]))
    }

    pub(super) fn scoped(self, scope: &[u8], key: &[u8]) -> Self {
        match self {
            Self::Pdf(parent) if parent != 0 => {
                Self::Pdf(digest(&[&parent.to_le_bytes(), scope, key]))
            }
            _ => self,
        }
    }

    pub(super) fn enter(self, index: &mut Origins, ins: &Insert, cell: &InsertCellSe3) -> Self {
        match self {
            Self::Off => Self::Off,
            Self::Indexed(parent) => {
                index
                    .paths
                    .push((parent, ins.block_name.clone(), cell.instance_key(ins)));
                Self::Indexed(index.paths.len())
            }
            Self::Pdf(parent) => {
                if parent == 0 || ins.common.handle.is_null() {
                    return Self::Pdf(0);
                }
                Self::Pdf(digest(&[
                    &parent.to_le_bytes(),
                    b"INSERT",
                    ins.block_name.as_bytes(),
                    &ins.common.handle.value().to_le_bytes(),
                    &cell.row.to_le_bytes(),
                    &cell.col.to_le_bytes(),
                ]))
            }
        }
    }

    pub(super) fn instance(parent: u128, handle: u64) -> u128 {
        // Keep the shared placement prefix compressible. XOR is one-to-one
        // within a placement. Zero is reserved, and the parent's own value
        // cannot occur because a source handle is always nonzero.
        let id = parent ^ u128::from(handle);
        if id == 0 {
            parent
        } else {
            id
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich_ir::{
        build_rich_scene_ir_prepared, normalize::build_for_pdf, PreparedLayout, RichBuildOptions,
    };
    use acadrust::{
        entities::{Dimension, DimensionLinear, Line},
        tables::BlockRecord,
        EntityType, Handle, Vector3,
    };
    use cad_kernel::origin::attach;

    fn block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut br = BlockRecord::new(name);
        br.handle = doc.allocate_handle();
        let handle = br.handle;
        doc.block_records.add(br).unwrap();
        handle
    }

    #[test]
    fn pdf_origin_reserves_zero_and_keeps_sibling_handles_distinct() {
        let values = [1, 2, 3, u64::MAX].map(|handle| OriginPath::instance(2, handle));
        assert!(!values.contains(&0));
        assert_eq!(std::collections::HashSet::from(values).len(), values.len());
    }

    #[test]
    fn pdf_origin_nested_arrays_keep_coincident_instances_and_original_kind() {
        let mut doc = CadDocument::new();
        let outer = block(&mut doc, "outer");
        let inner = block(&mut doc, "inner");
        let mut line = Line::from_points(Vector3::ZERO, Vector3::UNIT_X);
        line.common.owner_handle = inner;
        attach(
            &mut line.common,
            PaintOrigin {
                kind: "LEADER",
                instance: 9,
                part: 7,
            },
        );
        doc.add_entity(EntityType::Line(line)).unwrap();
        let mut array = Insert::new("inner", Vector3::ZERO);
        array.common.owner_handle = outer;
        array.row_count = 2;
        array.column_count = 2;
        array.mark_as_minsert();
        doc.add_entity(EntityType::Insert(array)).unwrap();
        for _ in 0..2 {
            doc.add_entity(EntityType::Insert(Insert::new("outer", Vector3::ZERO)))
                .unwrap();
        }
        let path = Path::new("array.dxf");
        let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
        let build = || {
            let (scene, pdf) =
                build_for_pdf(&doc, path, &prepared, &RichBuildOptions::default(), None);
            assert_eq!(scene.primitives.len(), 8);
            (0..8)
                .map(|i| {
                    let origin = pdf.origin(i).unwrap();
                    assert_eq!((origin.kind, origin.part), ("LEADER", 0));
                    origin.instance
                })
                .collect::<std::collections::BTreeSet<_>>()
        };
        let ids = build();
        assert_eq!(ids.len(), 8);
        assert!(!ids.contains(&0));
        assert_eq!(ids, build());
    }

    #[test]
    fn pdf_origin_dimension_owns_its_graphics_in_both_outputs() {
        let mut doc = CadDocument::new();
        let anonymous = block(&mut doc, "*D1");
        for end in [Vector3::UNIT_X, Vector3::UNIT_Y] {
            let mut line = Line::from_points(Vector3::ZERO, end);
            line.common.owner_handle = anonymous;
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::UNIT_X);
        dim.base.block_name = "*D1".into();
        let handle = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();
        let path = Path::new("dim.dxf");
        let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
        let opts = RichBuildOptions::default();
        let (_, pdf) = build_for_pdf(&doc, path, &prepared, &opts, None);
        let first = pdf.origin(0).unwrap();
        assert_eq!((first.kind, first.part), ("DIMENSION", 0));
        assert_eq!(pdf.origin(1), Some(PaintOrigin { part: 1, ..first }));
        assert_eq!(pdf.origin(2), None);
        let rich = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);
        let handles: Vec<_> = rich
            .canonical_scene()
            .entities
            .iter()
            .map(|e| e.handle)
            .collect();
        assert_eq!(handles, [handle.value(); 2]);
    }

    #[test]
    fn pdf_origin_missing_parent_drops_nested_runs_without_stealing_neighbors() {
        let mut pdf = PdfPrimitives::default();
        pdf.runs.record(0..1, Some(("LINE", 1)));
        pdf.runs.record(1..3, Some(("LINE", 2)));
        pdf.runs.record(1..4, None);
        pdf.runs.record(4..5, Some(("LINE", 3)));
        assert_eq!(pdf.origin(0).unwrap().instance, 1);
        assert!((1..4).all(|i| pdf.origin(i).is_none()));
        assert_eq!(pdf.origin(4).unwrap().instance, 3);
        assert_eq!(pdf.origin(usize::MAX), None);
    }
}
