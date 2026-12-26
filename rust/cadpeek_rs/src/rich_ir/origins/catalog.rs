//! Optional ancestry ledger for the very same runs that label PDF paint.
//! Path links are immutable and addressed by slot, including coincident cells.
use super::{OriginPath, Runs, Sources};
use crate::origin_index::{OriginInstance, Placement};
use acadrust::entities::EntityCommon;
use cad_kernel::origin::PaintOrigin;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;

pub(super) enum Step {
    Placement(Placement, String),
    External(usize),
    Viewport(u64, i16),
}

pub(super) struct Catalog {
    documents: BTreeMap<PathBuf, usize>,
    /// Slot zero denotes the host layout. All edges point to older slots.
    path: Vec<(usize, Step)>,
    selected: Option<u128>,
    rows: Runs<OriginInstance>,
}

pub(super) struct Leaf<'a> {
    pub(super) common: &'a EntityCommon,
    pub(super) source_type: &'static str,
    pub(super) layer: &'a str,
    pub(super) origin: Option<PaintOrigin>,
    pub(super) instance: u128,
    pub(super) lineage_id: Option<u128>,
}

impl Catalog {
    pub(super) fn new(xrefs: &[crate::fidelity_ext::ResolvedXref], selected: Option<u128>) -> Self {
        let documents = crate::scene_ir::ordered_xref_documents(xrefs)
            .into_keys()
            .enumerate()
            .map(|(i, path)| (path.to_owned(), i + 1))
            .collect();
        Self {
            documents,
            path: Vec::new(),
            selected,
            rows: Runs(Vec::new()),
        }
    }

    pub(super) fn push(&mut self, parent: usize, step: Step) -> usize {
        self.path.push((parent, step));
        self.path.len()
    }

    pub(super) fn external(&mut self, parent: usize, path: &std::path::Path) -> Option<usize> {
        let id = *self.documents.get(path)?;
        Some(self.push(parent, Step::External(id)))
    }

    fn document(&self, mut slot: usize) -> usize {
        while let Some(&(parent, ref edge)) = slot.checked_sub(1).and_then(|i| self.path.get(i)) {
            if let Step::External(id) = edge {
                return *id;
            }
            slot = parent;
        }
        0
    }

    pub(super) fn placement(
        &mut self,
        parent: usize,
        ins: &acadrust::entities::Insert,
        cell: &cad_kernel::InsertCellSe3,
        lineage_id: Option<u128>,
    ) -> usize {
        let item = Placement {
            handle: format!("{:X}", ins.common.handle.value()),
            lineage_id: lineage_id.map(hex),
            block: ins.block_name.clone(),
            row: cell.row,
            col: cell.col,
            source_document_id: self.document(parent),
        };
        self.push(parent, Step::Placement(item, cell.instance_key(ins)))
    }

    fn row(&self, mut slot: usize, leaf: Leaf<'_>, part_count: usize) -> OriginInstance {
        let mut row = OriginInstance {
            instance: hex(leaf.instance),
            kind: leaf.origin.map_or(leaf.source_type, |origin| origin.kind),
            source_type: leaf.source_type,
            layer: leaf.layer.to_owned(),
            handle: format!("{:X}", leaf.common.handle.value()),
            lineage_id: leaf.lineage_id.map(hex),
            source_document_id: self.document(slot),
            placements: Vec::new(),
            block_path: Vec::new(),
            insert_handle_path: Vec::new(),
            viewport_handle: None,
            viewport_id: None,
            xref_depth: 0,
            part_count,
            pdf_origin: leaf.origin,
        };
        while let Some(&(parent, ref edge)) = slot.checked_sub(1).and_then(|i| self.path.get(i)) {
            match edge {
                Step::Placement(item, key) => {
                    row.placements.push(item.clone());
                    row.block_path.push(item.block.clone());
                    row.insert_handle_path.push(key.clone());
                }
                Step::External(_) => row.xref_depth += 1,
                Step::Viewport(handle, id) => {
                    row.viewport_handle = Some(format!("{handle:X}"));
                    row.viewport_id = Some(*id);
                }
            }
            slot = parent;
        }
        row.placements.reverse();
        row.block_path.reverse();
        row.insert_handle_path.reverse();
        row
    }

    pub(super) fn record(&mut self, span: Range<usize>, path: usize, leaf: Option<Leaf<'_>>) {
        // Even an unselected or anonymous parent must erase child runs.
        let row = leaf
            .filter(|l| self.selected.is_none_or(|id| l.instance == id))
            .map(|l| self.row(path, l, span.len()));
        self.rows.record(span, row);
    }

    pub(super) fn finish(self) -> Vec<OriginInstance> {
        self.rows.0.into_iter().map(|(_, row)| row).collect()
    }
}

fn hex(id: u128) -> String {
    format!("{id:032x}")
}

impl Sources {
    pub(in crate::rich_ir) fn collect(
        &mut self,
        xrefs: &[crate::fidelity_ext::ResolvedXref],
        selected: Option<u128>,
    ) {
        self.catalog = Some(Box::new(Catalog::new(xrefs, selected)));
    }

    pub(in crate::rich_ir) fn finish(&mut self) -> Option<Vec<OriginInstance>> {
        if self.invalid {
            return None;
        }
        self.catalog.take().map(|catalog| catalog.finish())
    }
}

impl OriginPath {
    pub(in crate::rich_ir) fn record(
        self,
        sources: &mut Sources,
        pdf: &mut super::PdfPrimitives,
        span: Range<usize>,
        entity: (&EntityCommon, &'static str, &str),
    ) {
        let Self::Pdf {
            scope,
            source,
            path,
        } = self
        else {
            return;
        };
        let (common, source_type, layer) = entity;
        let mark = (!common.handle.is_null()).then(|| {
            let origin = cad_kernel::origin::saved(common);
            let instance = sources.instance(scope, source, common.handle);
            (origin, instance)
        });
        if let (Some((_, instance)), Some(prefix)) = (mark, sources.placements.get(&scope)) {
            pdf.placements.insert(instance, prefix.clone());
        }
        if sources.catalog.is_some() {
            let leaf = mark.map(|(origin, instance)| Leaf {
                common,
                source_type,
                layer,
                origin,
                instance,
                lineage_id: sources.index(source).map(|index| index.id(common.handle)),
            });
            if let Some(catalog) = &mut sources.catalog {
                catalog.record(span.clone(), path, leaf);
            }
        }
        pdf.runs.record(
            span,
            mark.map(|(origin, id)| (origin.map_or(source_type, |saved| saved.kind), id)),
        );
    }
}
