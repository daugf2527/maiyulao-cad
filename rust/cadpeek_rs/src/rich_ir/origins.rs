//! Source runs follow paint order. Indexed scenes retain the actual ancestry,
//! PDFs retain just a digest of each placement, and plain paint tracks neither.
mod catalog;
use crate::drawing::lineage::{scoped, Index};
use acadrust::{entities::Insert, CadDocument, Handle};
use cad_kernel::{origin::PaintOrigin, InsertCellSe3};
use std::{ops::Range, path::Path, sync::Arc};
use xxhash_rust::xxh3::Xxh3;

#[derive(Debug, Clone, Default)]
pub(super) struct Origins {
    paths: Vec<(usize, String, String)>,
    pub(super) runs: Runs<(u64, usize, usize)>,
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
    pub(crate) placements: crate::pdf_origin::Placements,
    pub geometric_strokes: Vec<usize>,
    pub(crate) instances: Option<Vec<crate::origin_index::OriginInstance>>,
    pub(crate) walk_limited: bool,
    pub arcs: Vec<(usize, cad_kernel::transform::ProjectedArc)>,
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
    Indexed { path: usize, source_document_id: usize },
    Pdf {
        scope: u128,
        source: usize,
        path: usize,
    },
}

// Frame variable-length components explicitly. Zero is reserved for unplaced model entities.
fn digest(parts: &[&[u8]]) -> u128 {
    let mut h = Xxh3::new();
    for part in parts {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.digest128().max(1)
}

// Prepared XREF IDs start at one and stay local to this normalization. They
// only select the source document, and never enter a persisted identity.
const HOST: usize = 0;

#[derive(Default)]
pub(super) struct Sources {
    pub(super) track_placements: bool,
    placements: crate::pdf_origin::Placements,
    host: Option<Index>,
    catalog: Option<Box<catalog::Catalog>>,
    xrefs: std::collections::HashMap<usize, Result<Option<Index>, crate::CadError>>,
    pub(super) invalid: bool,
}

impl Sources {
    pub(super) fn host(&mut self, doc: &CadDocument, path: &Path, layout: &str) -> OriginPath {
        let key = path.to_string_lossy();
        self.host = match Index::persisted(doc) {
            Ok(index) => index
                .or_else(|| crate::doc_loader::request_host_version(&key).map(Index::from_version)),
            Err(error) => {
                self.invalid = true;
                crate::cad_trace!("render.lineage", "reason"=>error.to_string());
                return OriginPath::Off;
            }
        };
        if let Some(index) = &self.host {
            // For a native model entity, PDF instance == query lineage ID.
            // Other spaces and placements have separate namespaces.
            let scope = if layout.eq_ignore_ascii_case("Model") {
                0
            } else {
                digest(&[b"LAYOUT", &index.root().to_le_bytes(), layout.as_bytes()])
            };
            return OriginPath::Pdf {
                scope,
                source: HOST,
                path: 0,
            };
        }
        // Unversioned in-memory documents keep the original V1 namespace.
        let snapshot = crate::doc_loader::request_doc_id(&key);
        let scope = digest(&[
            b"cad.paint.v1",
            snapshot.as_deref().unwrap_or(&key).as_bytes(),
            doc.header.fingerprint_guid.as_bytes(),
            doc.header.version_guid.as_bytes(),
            layout.as_bytes(),
        ]);
        OriginPath::Pdf {
            scope,
            source: HOST,
            path: 0,
        }
    }

    pub(super) fn xref(
        &mut self,
        path: OriginPath,
        source: usize,
        xref: &crate::fidelity_ext::ResolvedXref,
    ) -> OriginPath {
        if let OriginPath::Indexed { path, .. } = path {
            return OriginPath::Indexed {
                path,
                source_document_id: source,
            };
        }
        let OriginPath::Pdf {
            scope,
            path: parent,
            ..
        } = path
        else {
            return path;
        };
        let index = self
            .xrefs
            .entry(source)
            .or_insert_with(|| Index::persisted(&xref.doc));
        let scope = match index {
            Ok(Some(index)) => {
                digest(&[&scope.to_le_bytes(), b"XREF", &index.root().to_le_bytes()])
            }
            Ok(None) => digest(&[&scope.to_le_bytes(), b"XREF", xref.raw_xref_path.as_bytes()]),
            Err(error) => {
                self.invalid = true;
                crate::cad_trace!("render.lineage", "reason"=>error.to_string());
                return OriginPath::Off;
            }
        };
        let path = if let Some(catalog) = &mut self.catalog {
            let Some(slot) = catalog.external(parent, &xref.resolved_path) else {
                self.invalid = true;
                return OriginPath::Off;
            };
            slot
        } else {
            0
        };
        OriginPath::Pdf {
            scope,
            source,
            path,
        }
    }

    fn index(&self, source: usize) -> Option<&Index> {
        if source == HOST {
            return self.host.as_ref();
        }
        self.xrefs.get(&source)?.as_ref().ok()?.as_ref()
    }

    pub(super) fn instance(&self, scope: u128, source: usize, handle: Handle) -> u128 {
        let id = self
            .index(source)
            .map_or_else(|| u128::from(handle.value()), |index| index.id(handle));
        scoped(scope, id)
    }
}

impl OriginPath {
    pub(super) fn viewport(self, sources: &mut Sources, vp: &acadrust::entities::Viewport) -> Self {
        let Self::Pdf {
            scope,
            source,
            path,
        } = self
        else {
            return self;
        };
        let h = vp.common.handle;
        let placed = if let Some(index) = sources.index(source) {
            digest(&[
                &scope.to_le_bytes(),
                b"VIEWPORT",
                &index.id(h).to_le_bytes(),
            ])
        } else {
            digest(&[&scope.to_le_bytes(), b"VIEWPORT", &h.value().to_le_bytes()])
        };
        let scope = digest(&[&placed.to_le_bytes(), b"VP_ID", &vp.id.to_le_bytes()]);
        let path = sources.catalog.as_mut().map_or(0, |ledger| {
            ledger.push(path, catalog::Step::Viewport(h.value(), vp.id))
        });
        Self::Pdf {
            scope,
            source,
            path,
        }
    }

    pub(super) fn enter(
        self,
        index: &mut Origins,
        ins: &Insert,
        cell: &InsertCellSe3,
        sources: &mut Sources,
    ) -> Self {
        match self {
            Self::Off => Self::Off,
            Self::Indexed { path: parent, source_document_id } => {
                index
                    .paths
                    .push((parent, ins.block_name.clone(), cell.instance_key(ins)));
                Self::Indexed { path: index.paths.len(), source_document_id }
            }
            Self::Pdf {
                scope,
                source,
                path,
            } => {
                let handle = ins.common.handle;
                if handle.is_null() {
                    return Self::Off;
                }
                let id = sources.index(source).map(|i| i.id(handle));
                let lineage = id.map(u128::to_le_bytes);
                let native = handle.value().to_le_bytes();
                let parent = scope;
                let scope = digest(&[
                    &scope.to_le_bytes(),
                    b"INSERT",
                    ins.block_name.as_bytes(),
                    lineage
                        .as_ref()
                        .map_or(native.as_slice(), |id| id.as_slice()),
                    &cell.row.to_le_bytes(),
                    &cell.col.to_le_bytes(),
                ]);
                if sources.track_placements && source == HOST
                    && (parent == 0 || sources.placements.contains_key(&parent))
                {
                    let mut ancestors = sources.placements.get(&parent)
                        .map_or_else(Vec::new, |p| p.to_vec());
                    ancestors.push(scope);
                    sources.placements.insert(scope, ancestors.into());
                }
                let path = sources
                    .catalog
                    .as_mut()
                    .map_or(0, |ledger| ledger.placement(path, ins, cell, id));
                Self::Pdf {
                    scope,
                    source,
                    path,
                }
            }
        }
    }
}

pub(super) fn log_placements(rows: Vec<crate::origin_index::OriginInstance>) {
    for row in rows {
        row.trace("render.placement");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drawing::lineage::{append, initialize, Event, Op};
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

    fn first_instance(doc: &CadDocument, file: &str) -> u128 {
        let path = Path::new(file);
        let prepared = PreparedLayout::prepare(doc, path, "Model", false, false).unwrap();
        let (_, pdf) = build_for_pdf(doc, path, &prepared, &RichBuildOptions::default(), None);
        pdf.origin(0).unwrap().instance
    }

    fn add_line(doc: &mut CadDocument) -> Handle {
        doc.add_entity(EntityType::Line(Line::from_points(
            Vector3::ZERO,
            Vector3::UNIT_X,
        )))
        .unwrap()
    }

    #[test]
    fn lineage_model_identity_survives_movement_and_save_as_but_not_a_split() {
        let mut doc = CadDocument::new();
        let first = add_line(&mut doc);
        initialize(&mut doc).unwrap();
        let original = first_instance(&doc, "before.dwg");
        assert_eq!(original, Index::persisted(&doc).unwrap().unwrap().id(first));
        let Some(EntityType::Line(line)) = doc.get_entity_mut(first) else {
            panic!("missing test line")
        };
        line.start.y += 4.;
        line.end.y += 4.;
        assert_eq!(first_instance(&doc, "after.dxf"), original);
        let other = add_line(&mut doc);
        let split = Event::new(Op::Break, &[first], &[first, other]);
        append(&mut doc, None, vec![split]).unwrap();
        let replacement = first_instance(&doc, "split.dwg");
        let current = Index::persisted(&doc).unwrap().unwrap();
        assert_ne!(replacement, original);
        assert_eq!(replacement, current.id(first));
        assert_ne!(replacement, current.id(other));
    }

    #[test]
    fn lineage_viewport_placement_is_separate_from_the_model_and_sibling_viewports() {
        let mut doc = CadDocument::new();
        let handle = add_line(&mut doc);
        initialize(&mut doc).unwrap();
        let mut sources = Sources::default();
        let sheet = sources.host(&doc, Path::new("host.dwg"), "Sheet1");
        let mut vp = acadrust::entities::Viewport::new();
        vp.id = 2;
        let ids = [doc.allocate_handle(), doc.allocate_handle()].map(|h| {
            vp.common.handle = h;
            let OriginPath::Pdf { scope, source, .. } = sheet.viewport(&mut sources, &vp) else {
                panic!("missing viewport identity")
            };
            sources.instance(scope, source, handle)
        });
        assert_ne!(ids[0], ids[1]);
        assert!(!ids.contains(&sources.instance(0, HOST, handle)));
    }

    #[test]
    fn lineage_external_and_host_handles_use_different_documents() {
        let mut doc = CadDocument::new();
        let handle = add_line(&mut doc);
        initialize(&mut doc).unwrap();
        let mut external = CadDocument::new();
        assert_eq!(handle, add_line(&mut external));
        initialize(&mut external).unwrap();
        let mut sources = Sources::default();
        let host = sources.host(&doc, Path::new("host.dwg"), "Model");
        let child = crate::fidelity_ext::ResolvedXref {
            block_name: "outside".into(),
            raw_xref_path: "external.dwg".into(),
            resolved_path: "external.dwg".into(),
            is_overlay: false,
            decode_ctx: crate::decode_ctx::DocDecodeCtx::from_doc(&external, None),
            doc: Arc::new(external),
            layer_states: Default::default(),
            text_styles: Default::default(),
            children: Vec::new(),
        };
        sources.collect(std::slice::from_ref(&child), None);
        let placed = sources.xref(host, 1, &child);
        let OriginPath::Pdf { scope, source, .. } = placed else {
            panic!()
        };
        let id = sources.instance(scope, source, handle);
        let xref = Index::persisted(&child.doc).unwrap().unwrap();
        assert_eq!(sources.index(source).unwrap().id(handle), xref.id(handle));
        let entity = child.doc.get_entity(handle).unwrap();
        let mut pdf = PdfPrimitives::default();
        placed.record(&mut sources, &mut pdf, 0..1, (entity.common(), "LINE", "0"));
        let rows = sources.finish().unwrap();
        assert_eq!(rows[0].xref_depth, 1);
        assert_eq!(rows[0].source_document_id, 1);
        assert_eq!(rows[0].instance, format!("{id:032x}"));
        assert_eq!(
            rows[0].lineage_id,
            Some(format!("{:032x}", xref.id(handle)))
        );
        assert_ne!(id, sources.instance(scope, HOST, handle));
        assert_ne!(id, sources.instance(0, HOST, handle));
    }

    #[test]
    fn pdf_origin_reserves_zero_and_keeps_sibling_handles_distinct() {
        let values = [1, 2, 3, u128::MAX].map(|handle| scoped(2, handle));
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
        initialize(&mut doc).unwrap();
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

        let options = RichBuildOptions::default();
        let indexed = |source| {
            crate::rich_ir::normalize::build_for_index(&doc, path, &prepared, &options, source)
                .1
                .instances
                .unwrap()
        };
        let rows = indexed(None);
        assert_eq!(rows.len(), 8);
        for row in &rows {
            let id = u128::from_str_radix(&row.instance, 16).unwrap();
            assert!(ids.contains(&id));
            assert_eq!(row.block_path, ["outer", "inner"]);
            assert_eq!(row.insert_handle_path.len(), 2);
            let cell = &row.placements[1];
            assert_eq!(
                row.insert_handle_path[1],
                format!("{}[{},{}]", cell.handle, cell.row, cell.col)
            );
            assert_eq!(row.lineage_id, rows[0].lineage_id);
            assert!(row.lineage_id.is_some());
            assert_eq!(row.pdf_origin.unwrap().part, 7);
            assert_eq!((row.kind, row.source_type), ("LEADER", "LINE"));
        }
        let roots = rows
            .iter()
            .map(|r| &r.placements[0].lineage_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(roots.len(), 2);
        let selected = *ids.first().unwrap();
        let filtered = indexed(Some(selected));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].instance, format!("{selected:032x}"));
    }

    #[test]
    fn dimension_block_ocs_places_render_bounds_and_query_graphics_together() {
        use cad_kernel::entity_geom::dimension::extract_dimension_geometry;

        // The definition points are already in WCS. Only the anonymous block
        // takes the OCS insertion offset and its block base point.
        for (normal, x, y0, y1) in [
            (Vector3::new(0., 0., -1.), -1., 7., 27.),
            (Vector3::UNIT_Z, 1., 7., 27.),
            (Vector3::UNIT_Y, -1., 13., 13.),
        ] {
            let mut doc = CadDocument::new();
            let mut br = BlockRecord::new("*D1");
            br.handle = doc.allocate_handle();
            br.flags.anonymous = true;
            br.base_point = Vector3::new(2., 3., 0.);
            let mut line = Line::from_points(br.base_point, Vector3::new(102., 23., 0.));
            line.common.owner_handle = br.handle;
            doc.block_records.add(br).unwrap();
            doc.add_entity(EntityType::Line(line)).unwrap();

            let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::new(90. * x, 0., 0.));
            dim.base.block_name = "*D1".into();
            dim.base.normal = normal;
            dim.base.insertion_point = Vector3::new(5., 7., 3.);
            dim.base.text_middle_point = Vector3::new(50., 20., 10.);
            let handle = doc
                .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
                .unwrap();
            let entity = doc.get_entity(handle).unwrap();
            let EntityType::Dimension(d) = entity else { unreachable!() };
            let path = Path::new("dim.dxf");
            let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
            let rich = build_rich_scene_ir_prepared(&doc, path, &prepared, &RichBuildOptions::default());
            let (a, b) = (5.0_f64 * x, 105.0_f64 * x);
            assert_eq!(rich.primitives.len(), 1);
            assert_eq!(rich.primitives[0].world_bbox(), Some([a.min(b), y0, a.max(b), y1]));
            let linked_columns = cad_scene_ir::mtext_layout::LinkedColumnWidths::new();
            let bounds = cad_scene_ir::dimension_bounds_2d(&doc, &linked_columns, entity, d, |u, v| (u, v)).unwrap();
            assert_eq!(bounds, Some((b.min(0.), 0., b.max(0.), y1)));
            let identity = |u, v| Some([u, v]);
            let geometry = extract_dimension_geometry(&doc, d, 90., None, true, identity, identity);
            assert_eq!(geometry.defpoint2, Some([90. * x, 0.]));
            assert_eq!(geometry.graphics.unwrap().lines, [[[a, y0], [b, y1]]]);
        }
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
        let indexed =
            crate::rich_ir::normalize::build_for_index(&doc, path, &prepared, &opts, None)
                .1
                .instances
                .unwrap();
        assert_eq!(indexed.len(), 1);
        assert_eq!(indexed[0].instance, format!("{:032x}", first.instance));
        assert_eq!(indexed[0].part_count, 2);
        assert!(indexed[0].placements.is_empty());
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
    fn pdf_dimension_tick_keeps_its_outline_only_in_dimension_placements() {
        use crate::rich_ir::RichPrimitive;
        use acadrust::{entities::LwPolyline, Vector2};

        let mut doc = CadDocument::new();
        let arrow = block(&mut doc, "shared");
        let graphics = block(&mut doc, "*D1");
        let mut tick = LwPolyline::from_points(vec![Vector2::new(0., 0.), Vector2::new(20., 20.)]);
        tick.constant_width = 4.;
        tick.common.owner_handle = arrow;
        doc.add_entity(EntityType::LwPolyline(tick)).unwrap();
        let mut nested = Insert::new("shared", Vector3::ZERO);
        nested.common.owner_handle = graphics;
        doc.add_entity(EntityType::Insert(nested)).unwrap();
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::UNIT_X);
        dim.base.block_name = "*D1".into();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();
        doc.add_entity(EntityType::Insert(Insert::new("shared", Vector3::UNIT_X)))
            .unwrap();

        let path = Path::new("ticks.dxf");
        let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
        let (scene, pdf) = build_for_pdf(&doc, path, &prepared, &RichBuildOptions::default(), None);
        assert_eq!(scene.primitives.len(), 2);
        assert_eq!(pdf.geometric_strokes.len(), 1);
        for (i, primitive) in scene.primitives.iter().enumerate() {
            match pdf.origin(i).unwrap().kind {
                "DIMENSION" => assert!(matches!(primitive, RichPrimitive::FilledContours { .. })),
                "LWPOLYLINE" => {
                    assert!(matches!(primitive, RichPrimitive::StrokePolyline { .. }));
                    assert_eq!(pdf.geometric_strokes, [i]);
                }
                kind => panic!("unexpected origin {kind}"),
            }
        }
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
