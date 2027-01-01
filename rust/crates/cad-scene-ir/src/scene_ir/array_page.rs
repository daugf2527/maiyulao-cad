//! Page-only materialization for a model made of simple arrays. Never
//! publish the partial scene as a snapshot usable by measure or render.
use super::*;
use cad_kernel::expander::grid_cells;
use cad_kernel::InsertCellSe3;

pub(super) type Selection = FxHashMap<Handle, Vec<InsertCellSe3>>;

pub fn instance_mode(
    types: &[String],
    explicit: bool,
    group: Option<&str>,
) -> Result<bool, crate::CadError> {
    let insert = |s: &String| s.eq_ignore_ascii_case("INSERT");
    let instances = explicit || types.iter().any(insert) || group == Some("block_name");
    if instances && !types.iter().all(insert) {
        return Err(crate::CadError::invalid_args(
            "query INSERT instances separately from expanded entity types",
        ));
    }
    Ok(instances)
}

#[derive(Clone, Copy)]
pub(super) struct Request {
    instances: bool,
    offset: usize,
    limit: usize,
}

struct Grid<'a> {
    ins: &'a Insert,
    base: acadrust::Vector3,
    anchor: acadrust::Vector3,
    handle: String,
    count: usize,
}

fn grid<'a>(ctx: &BuildCtx<'_>, e: &'a EntityType) -> Option<Grid<'a>> {
    let ins = cad_kernel::as_insert(e)?;
    let br = cad_kernel::resolve_insert_block(ctx.doc, ins)?;
    let [id] = br.entity_handles.as_slice() else {
        return None;
    };
    let child = ctx.doc.get_entity(*id)?;
    if !cad_kernel::is_ocs_normal_standard_z(ins.normal)
        || ins.block_name.is_empty()
        || ins.common.xdictionary_handle.is_some()
        || ins.common.invisible
        || child.common().invisible
        || !ctx.layers.is_visible(&ins.common.layer, None)
        || !ctx.layers.is_visible(
            &resolve_effective_layer(&child.common().layer, Some(&ins.common.layer)),
            None,
        )
    {
        return None;
    }
    let points = ctx.grid_points(ins, br)?;
    let base_pt = cad_kernel::block_base_point(ctx.doc, &ins.block_name);
    let (corners, clipped) =
        cad_kernel::expand_insert_corner_cells_se3(ins, base_pt, None, MAX_MINSERT_DIM);
    if clipped
        || corners.iter().any(|cell| {
            !cell.mat4.0.iter().all(|v| v.is_finite())
                || points.iter().any(|&p| {
                    let q = cell.mat4.transform_point(p);
                    !crate::coord_is_valid(q.x) || !crate::coord_is_valid(q.y)
                })
        })
    {
        return None;
    }
    Some(Grid {
        ins,
        base: base_pt,
        anchor: *points.first()?,
        handle: format!("{:X}", id.value()),
        count: grid_cells(ins, base_pt)?.len(),
    })
}

struct Rank {
    anchor: (f64, f64),
    grid: usize,
    row: u16,
    col: u16,
}

pub(super) fn plan(
    ctx: &BuildCtx<'_>,
    ordered: &[&EntityType],
    req: Request,
) -> Result<Option<(Selection, usize)>, crate::CadError> {
    let Some(grids) = ordered
        .iter()
        .map(|e| grid(ctx, e))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let mut selected = Selection::default();
    let mut total = 0usize;
    for g in &grids {
        if selected.insert(g.ins.common.handle, Vec::new()).is_some() {
            return Ok(None);
        }
        total = total
            .checked_add(g.count)
            .ok_or_else(|| crate::CadError::resource_limit("grid count"))?;
    }
    let start = req.offset.min(total);
    let end = start.saturating_add(req.limit).min(total);
    if total <= end - start {
        return Ok(None);
    }
    if req.instances {
        // Draw order, then row-major. Skip entire grids in constant time.
        let mut at = 0;
        for g in &grids {
            let from = start.saturating_sub(at).min(g.count);
            let to = end.saturating_sub(at).min(g.count);
            if to > from {
                let cells = grid_cells(g.ins, g.base)
                    .ok_or_else(|| crate::CadError::runtime("Invalid grid"))?;
                selected
                    .entry(g.ins.common.handle)
                    .or_default()
                    .extend(cells.skip(from).take(to - from));
            }
            at += g.count;
        }
    } else if start < end {
        // Spatial order crosses INSERT boundaries. Select just the requested
        // rank interval; the ordinary query sorter orders the surviving rows.
        let _lease = crate::memory_budget::reserve_typed(
            "array query anchors",
            total.saturating_mul(std::mem::size_of::<Rank>()),
        )?;
        let mut ranks = Vec::with_capacity(total);
        for (grid, g) in grids.iter().enumerate() {
            crate::cache_version::check_cancelled_typed()?;
            let cells = grid_cells(g.ins, g.base)
                .ok_or_else(|| crate::CadError::runtime("Invalid grid"))?;
            ranks.extend(cells.map(|cell| {
                let world = Mat4::IDENTITY.mul(&cell.mat4);
                let p = g.anchor;
                Rank {
                    anchor: world.apply_xyz_xy(p.x, p.y, p.z),
                    grid,
                    row: cell.row,
                    col: cell.col,
                }
            }));
        }
        let cmp = |a: &Rank, b: &Rank| {
            let (ga, gb) = (&grids[a.grid], &grids[b.grid]);
            crate::protocol::anchor_order(
                (a.anchor.0, a.anchor.1, &ga.handle),
                (b.anchor.0, b.anchor.1, &gb.handle),
            )
            // Full ties keep scene order (draw order of the grids, then row-major cells), the
            // same tie-breaker the ordinary query sorter applies to a fully built scene.
            .then_with(|| (a.grid, a.row, a.col).cmp(&(b.grid, b.row, b.col)))
        };
        if end < total {
            ranks.select_nth_unstable_by(end, cmp);
        }
        if start != 0 {
            ranks[..end].select_nth_unstable_by(start, cmp);
        }
        // Materialize the page in scene order so its scene indices break ties as the full scene does.
        ranks[start..end].sort_unstable_by_key(|r| (r.grid, r.row, r.col));
        for r in &ranks[start..end] {
            let g = &grids[r.grid];
            selected
                .entry(g.ins.common.handle)
                .or_default()
                .push(InsertCellSe3::new(g.ins, g.base, None, r.row, r.col));
        }
    }
    crate::cad_trace!("query.array_page","instances"=>req.instances,"total"=>total,
        "offset"=>start,"materialized"=>end-start);
    Ok(Some((selected, total)))
}

/// Grouped count bucket emitted by [`QueryPage::counts_typed`].
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum QueryCountBucket {
    ByLayer {
        layer: String,
        count: usize,
    },
    ByType {
        #[serde(rename = "type")]
        entity_type: String,
        count: usize,
    },
    ByBlockName {
        block_name: String,
        count: usize,
    },
}

/// Strongly-typed response for count-only / grouped queries (`--count-only`, `--group-by`).
#[derive(Debug, Clone, Serialize)]
pub struct QueryCountsOutput {
    pub ok: bool,
    pub snapshot_version: Option<String>,
    pub active_layout: String,
    pub total: usize,
    pub count_only: bool,
    pub scope: &'static str,
    pub truncated: bool,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<QueryCountBucket>>,
}

/// Options bundle for [`QueryPage::counts_typed`].
#[derive(Debug, Clone, Copy)]
pub struct QueryCountsOpts<'a> {
    pub auto_rotate: bool,
    pub filter: SceneQueryFilter<'a>,
    pub instances: bool,
    pub group_by: Option<&'a str>,
}

impl Default for QueryCountsOpts<'_> {
    fn default() -> Self {
        Self {
            auto_rotate: true,
            filter: SceneQueryFilter::default(),
            instances: false,
            group_by: None,
        }
    }
}

/// Own the snapshot while the serializer borrows the selected rows.
pub struct QueryPage<'a> {
    pub(super) scene: Arc<NormalizedScene>,
    request: Request,
    total: Option<usize>,
    bbox: Option<[f64; 4]>,
    layers: &'a [String],
    types: &'a [String],
    block: Option<&'a str>,
    text: Option<(&'a str, bool)>,
    /// The drawing of the scene, kept to report the values stored on its objects.
    properties: Option<Arc<crate::doc_loader::CachedCadDoc>>,
    include_raw_text: bool,
}

impl<'a> QueryPage<'a> {
    pub fn load_with_opts(
        file: &str,
        layout: &str,
        rotate: bool,
        filter: &SceneQueryFilter<'a>,
        cursor: PageCursor,
        instances: bool,
    ) -> Result<Self, crate::CadError> {
        Self::load_with_selector(file, crate::LayoutSelector::Selector(layout), rotate, filter, cursor, instances)
    }

    pub fn load_exact_with_opts(
        file: &str,
        raw_layout: &str,
        rotate: bool,
        filter: &SceneQueryFilter<'a>,
        cursor: PageCursor,
        instances: bool,
    ) -> Result<Self, crate::CadError> {
        Self::load_with_selector(file, crate::LayoutSelector::ExactRaw(raw_layout), rotate, filter, cursor, instances)
    }

    fn load_with_selector(
        file: &str,
        selector: crate::LayoutSelector<'_>,
        rotate: bool,
        filter: &SceneQueryFilter<'a>,
        cursor: PageCursor,
        instances: bool,
    ) -> Result<Self, crate::CadError> {
        let request = Request {
            instances,
            offset: cursor.offset,
            limit: cursor.limit,
        };
        let bbox = filter.bbox;
        let layers = filter.layers;
        let types = filter.etypes;
        let block = filter.block_name;
        let text = filter.text_filter;
        let include_hidden_layers = filter.include_hidden_layers;
        let can_page = bbox.is_none()
            && layers.is_empty()
            && types.is_empty()
            && block.is_none()
            && text.is_none()
            && !include_hidden_layers
            && (cursor.limit > 0 || cursor.offset == usize::MAX);
        let window = QueryWindow {
            instances,
            bounds: bbox
                .filter(|b| b.iter().all(|v| v.is_finite()))
                .map(normalize_bbox),
            page: can_page.then_some(request),
            total: Default::default(),
            pruned: Default::default(),
        };
        let scene = cache::load_snapshot_with_selector(
            file,
            selector,
            rotate,
            (can_page || window.bounds.is_some()).then_some(&window),
            include_hidden_layers,
        )?;
        validate_entity_types(&scene, types)?;
        Ok(Self {
            scene,
            request,
            total: window.total.get(),
            bbox,
            layers,
            types,
            block,
            text,
            properties: None,
            include_raw_text: false,
        })
    }

    pub fn with_raw_text(mut self, include: bool) -> Self {
        self.include_raw_text = include;
        self
    }

    /// Report the color, linetype and lineweight stored on the object of each row. `file` and
    /// `layout` are those the page was loaded with. Fails with `InputChanged` when the drawing is
    /// no longer the one the rows were read from.
    pub fn with_properties(
        mut self,
        file: &str,
        layout: &str,
        include: bool,
    ) -> Result<Self, crate::CadError> {
        if include {
            let (doc, ..) = crate::doc_loader::load_versioned_doc_for_layout(file, layout, None)?;
            crate::cache_version::verify_request_snapshot_version_typed(
                Path::new(file),
                self.scene.doc_id(),
            )?;
            self.properties = Some(doc);
        }
        Ok(self)
    }

    /// Objects of an external reference are stored in another drawing and have no such values.
    fn own(&self, document: usize, handle: u64, path: &[String]) -> Option<OwnProperties<'_>> {
        let cached = self.properties.as_ref().filter(|_| document == 0)?;
        own_properties::read_own(&cached.doc, handle, path)
    }

    fn drawing_properties(&self) -> Option<DrawingProperties> {
        self.properties.as_ref().map(|cached| DrawingProperties::of(&cached.doc))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn load(
        file: &str,
        layout: &str,
        rotate: bool,
        bbox: Option<[f64; 4]>,
        layers: &'a [String],
        types: &'a [String],
        block: Option<&'a str>,
        text: Option<(&'a str, bool)>,
        instances: bool,
        offset: usize,
        limit: usize,
    ) -> Result<Self, crate::CadError> {
        Self::load_with_opts(
            file,
            layout,
            rotate,
            &SceneQueryFilter {
                bbox,
                layers,
                etypes: types,
                block_name: block,
                text_filter: text,
                include_occluded: false,
                include_hidden_layers: false,
            },
            PageCursor::new(offset, limit),
            instances,
        )
    }

    fn offset(&self) -> usize {
        if self.total.is_some() {
            0
        } else {
            self.request.offset
        }
    }

    fn cursor(
        &self,
        total: usize,
        returned: usize,
    ) -> Result<(usize, Option<usize>), crate::CadError> {
        let start = self.request.offset.min(total);
        if returned != (total - start).min(self.request.limit) {
            return Err(crate::CadError::runtime(
                "IncompleteQuery: array page did not match planned cardinality",
            ));
        }
        let end = start + returned;
        Ok((start, (end < total).then_some(end)))
    }

    pub fn entities(
        &self,
        points: bool,
        occluded: bool,
    ) -> Result<QueryResult<QueryEntity<'_>>, crate::CadError> {
        self.entity_rows(occluded, |index, entity| {
            let (layer_hidden, layer_frozen) = self.scene.row_hidden_flags(&entity.layer);
            QueryEntity {
                entity,
                include_points: points,
                include_raw_text: self.include_raw_text,
                viewport_ref: source::viewport_ref(&self.scene, index),
                layer_hidden,
                layer_frozen,
                own: self.own(entity.source_document_id, entity.handle, &entity.insert_handle_path),
            }
        })
    }

    /// Strongly-typed count-only / grouped query reusing row filters without building or
    /// ranking serialized entity rows.
    pub fn counts_typed(
        file: &str,
        layout: &str,
        opts: &QueryCountsOpts<'_>,
    ) -> Result<QueryCountsOutput, crate::CadError> {
        let group = opts.group_by;
        if layout.eq_ignore_ascii_case("all")
            || !matches!(group, None | Some("layer" | "block_name" | "type"))
        {
            return Err(crate::CadError::invalid_args(
                "counts require one layout and group_by layer, type or block_name",
            ));
        }
        let instances = opts.instances;
        // Only ungrouped counts may skip entire grids using the page planner.
        let offset = if group.is_none() { usize::MAX } else { 0 };
        let load_filter = SceneQueryFilter {
            bbox: opts.filter.bbox,
            layers: opts.filter.layers,
            etypes: if instances { &[] } else { opts.filter.etypes },
            block_name: opts.filter.block_name,
            text_filter: None,
            include_occluded: opts.filter.include_occluded,
            include_hidden_layers: opts.filter.include_hidden_layers,
        };
        let page = QueryPage::load_with_opts(
            file,
            layout,
            opts.auto_rotate,
            &load_filter,
            PageCursor::new(offset, 0),
            instances,
        )?;
        let scene = &page.scene;
        let mut groups = BTreeMap::<&str, usize>::new();
        let total = if let Some(n) = page.total {
            n
        } else if instances {
            block_instance_page(
                scene,
                opts.filter.block_name,
                opts.filter.bbox,
                opts.filter.layers,
                PageCursor::new(usize::MAX, 0),
                |e| {
                    if let Some(field) = group {
                        let key = match field {
                            "layer" => &*e.layer,
                            "type" => "INSERT",
                            _ => &*e.block_name,
                        };
                        *groups.entry(key).or_default() += 1;
                    }
                },
                |_| (),
            )
            .total
        } else {
            let entity_filter = SceneQueryFilter {
                text_filter: None,
                ..opts.filter
            };
            entity_page(
                scene,
                &entity_filter,
                PageCursor::new(usize::MAX, 0),
                |e| {
                    if let Some(field) = group {
                        *groups
                            .entry(if field == "layer" { &e.layer } else { &e.etype })
                            .or_default() += 1;
                    }
                },
                |_, _| (),
            )?
            .total
        };
        let reasons = if instances { scene.placement_reasons() } else { query_input_reasons(scene) };
        let (group_by, group_rows) = match group {
            Some(field) => {
                let buckets = groups
                    .into_iter()
                    .map(|(key, count)| match field {
                        "layer" => QueryCountBucket::ByLayer {
                            layer: key.to_string(),
                            count,
                        },
                        "type" => QueryCountBucket::ByType {
                            entity_type: key.to_string(),
                            count,
                        },
                        _ => QueryCountBucket::ByBlockName {
                            block_name: key.to_string(),
                            count,
                        },
                    })
                    .collect();
                (Some(field.to_string()), Some(buckets))
            }
            None => (None, None),
        };
        Ok(QueryCountsOutput {
            ok: true,
            snapshot_version: scene.doc_id().map(str::to_owned),
            active_layout: scene.active_layout.clone(),
            total,
            count_only: true,
            scope: if instances { "instances" } else { "entities" },
            truncated: scene.truncated,
            degraded: !reasons.is_empty(),
            degraded_reasons: reasons,
            group_by,
            groups: group_rows,
        })
    }

    /// Reuse the row filters, but do not build, rank or serialize matching rows.
    /// Compatibility JSON-Value wrapper delegating to [`QueryPage::counts_typed`].
    #[allow(clippy::too_many_arguments)]
    pub fn counts(
        file: &str,
        layout: &str,
        rotate: bool,
        bbox: Option<[f64; 4]>,
        layers: &'a [String],
        types: &'a [String],
        block: Option<&'a str>,
        instances: bool,
        occluded: bool,
        group: Option<&str>,
    ) -> Result<serde_json::Value, crate::CadError> {
        let typed = QueryPage::counts_typed(
            file,
            layout,
            &QueryCountsOpts {
                auto_rotate: rotate,
                filter: SceneQueryFilter {
                    bbox,
                    layers,
                    etypes: types,
                    block_name: block,
                    text_filter: None,
                    include_occluded: occluded,
                    include_hidden_layers: false,
                },
                instances,
                group_by: group,
            },
        )?;
        serde_json::to_value(typed).map_err(|e| crate::CadError::runtime(e.to_string()))
    }

    pub(super) fn entity_rows<'b, R>(
        &'b self,
        occluded: bool,
        project: impl Fn(usize, &'b SceneEntity) -> R,
    ) -> Result<QueryResult<R>, crate::CadError> {
        if self.request.instances {
            return Err(crate::CadError::invalid_args("expected entity query"));
        }
        let filter = SceneQueryFilter {
            bbox: self.bbox,
            layers: self.layers,
            etypes: self.types,
            block_name: self.block,
            text_filter: self.text,
            include_occluded: occluded,
            include_hidden_layers: self.scene.include_hidden_layers,
        };
        let mut page = entity_page(
            &self.scene,
            &filter,
            PageCursor::new(self.offset(), self.request.limit),
            |_| {},
            project,
        )?;
        if let Some(total) = self.total {
            (page.offset, page.next_offset) = self.cursor(total, page.returned)?;
            page.total = total;
            page.truncated = page.next_offset.is_some() || self.scene.truncated;
        }
        page.drawing_properties = self.drawing_properties();
        Ok(page)
    }

    pub fn instances(&self) -> Result<BlockInstancesResult<InstanceRow<'_>>, crate::CadError> {
        self.instance_rows(|row| InstanceRow {
            row,
            own: self.own(row.source_document_id, row.handle, &row.insert_handle_path),
        })
    }

    pub(super) fn instance_rows<'b, R>(
        &'b self,
        project: impl Fn(&'b BlockInstanceRow) -> R,
    ) -> Result<BlockInstancesResult<R>, crate::CadError> {
        if !self.request.instances {
            return Err(crate::CadError::invalid_args("expected instance query"));
        }
        let mut page = block_instance_page(
            &self.scene,
            self.block,
            self.bbox,
            self.layers,
            PageCursor::new(self.offset(), self.request.limit),
            |_| {},
            project,
        );
        if let Some(total) = self.total {
            (page.offset, page.next_offset) = self.cursor(total, page.returned)?;
            page.total = total;
            page.truncated = page.next_offset.is_some() || self.scene.truncated;
        }
        page.drawing_properties = self.drawing_properties();
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CadErrorCode;

    fn page(instances: bool, limit: usize) -> QueryPage<'static> {
        let scene = build_normalized_scene_with_hidden_layers(
            &CadDocument::new(),
            None,
            "auto",
            false,
            &[],
            false,
        )
        .unwrap();
        QueryPage {
            scene: Arc::new(scene),
            request: Request {
                instances,
                offset: 2,
                limit,
            },
            total: None,
            bbox: None,
            layers: &[],
            types: &[],
            block: None,
            text: None,
            properties: None,
            include_raw_text: false,
        }
    }

    fn assert_error(error: crate::CadError, code: CadErrorCode, text: &str) {
        assert_eq!((error.code(), error.to_string().as_str()), (code, text));
    }

    #[test]
    fn instances_cannot_be_mixed_with_entity_types() {
        let types = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        for (names, explicit, group, want) in [
            (&["LINE"][..], false, None, false),
            (&[], false, Some("layer"), false),
            (&["insert", "INSERT"], false, None, true),
            (&[], true, None, true),
            (&[], false, Some("block_name"), true),
        ] {
            assert_eq!(
                instance_mode(&types(names), explicit, group),
                Ok(want),
                "{names:?}"
            );
        }
        for (names, explicit, group) in [
            (&["LINE"][..], true, None),
            (&["INSERT", "LINE"], false, None),
            (&["LINE"], false, Some("block_name")),
        ] {
            assert_error(
                instance_mode(&types(names), explicit, group).unwrap_err(),
                CadErrorCode::InvalidArgs,
                "InvalidArgs: query INSERT instances separately from expanded entity types",
            );
        }
    }

    #[test]
    fn a_page_refuses_the_rows_of_the_other_query_kind() {
        assert_error(
            page(true, 0).entities(false, false).err().unwrap(),
            CadErrorCode::InvalidArgs,
            "InvalidArgs: expected entity query",
        );
        assert_error(
            page(false, 0).instances().err().unwrap(),
            CadErrorCode::InvalidArgs,
            "InvalidArgs: expected instance query",
        );
    }

    #[test]
    fn a_page_with_the_wrong_row_count_is_an_error() {
        assert_eq!(page(true, 3).cursor(10, 3), Ok((2, Some(5))));
        assert_eq!(page(true, 3).cursor(4, 2), Ok((2, None)));
        for returned in [0, 2, 4] {
            assert_error(
                page(true, 3).cursor(10, returned).unwrap_err(),
                CadErrorCode::RuntimeError,
                "IncompleteQuery: array page did not match planned cardinality",
            );
        }
    }
}
