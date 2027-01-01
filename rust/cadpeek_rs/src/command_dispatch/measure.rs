//! Typed measurement requests shared by CLI and MCP after transport-specific validation.
use super::{
    apply_measure_context_verified_to_loops, apply_measure_context_verified_to_stats, execute_loops,
    execute_measure_rooms, execute_measure_symbols_at, execute_stats_with, finalize_measure_enrichments,
    JsonOutput, LayoutMeasureRequest, LoopsRequest, MeasureFinalizeOpts, MeasureFlagSpec,
    MeasureRoomsRequest, MeasureSymbolsRequest, MultiLayoutMeasureAggregator, StatsRequest,
};
use crate::error_classify::CadError;
use crate::request_doc_id_or_derive;
use crate::response_envelope::{
    BlockInstancesPageBody, Chain2, Chain3, MeasureFacesExtra, MeasureRoomsBody, MeasureSymbolsBody,
    ResponseEnvelope, TypedAgentEnvelope,
};
use crate::scene_ir::{line_faces, load_or_build_scene_with_rotate, mixed_faces, QueryPage};

type Bounds = Option<(f64, f64, f64, f64)>;

pub struct MeasureRequest<'a> {
    pub flags: MeasureFlagSpec<'a>,
    pub options: LayoutMeasureRequest<'a>,
    pub finalize: MeasureFinalizeOpts<'a>,
    pub offset: usize,
    pub block: Option<&'a str>,
    pub csv_dir: Option<&'a str>,
    pub xlsx: Option<&'a str>,
    pub only: Option<&'a str>,
}

pub struct MeasureRegion<'a> {
    pub layout: &'a str,
    pub reason: Option<&'a str>,
    pub bbox: Bounds,
}

/// Page field instances in report order, retaining their original indices and counts.
/// Unmatched legends have no instances. Give each a trailing summary slot so they
/// remain reachable without displacing any match or bypassing the output limit.
pub(super) fn retain_symbol_page(
    report: &mut crate::symbol_takeoff::SymbolTakeoffReport,
    offset: usize,
    limit: usize,
) -> Option<usize> {
    let end = if limit == 0 {
        usize::MAX
    } else {
        offset.saturating_add(limit)
    };
    // Stable partition keeps legend order within each part, including on a mixed page.
    report.symbols.sort_by_key(|group| group.instances.is_empty());
    let mut position = 0;
    report.symbols.retain_mut(|group| {
        let start = position;
        position += group.instances.len().max(1);
        if position <= offset || start >= end {
            return false;
        }
        group.instances.truncate(end - start);
        group.instances.drain(..offset.saturating_sub(start));
        true
    });
    (end < position).then_some(end)
}

impl<'a> MeasureRequest<'a> {
    pub fn rooms(&self, bbox: Bounds) -> Result<MeasureRoomsBody, CadError> {
        let o = &self.options;
        execute_measure_rooms(&MeasureRoomsRequest {
            file: o.file,
            layout: self.flags.layout,
            auto_rotate: o.auto_rotate,
            layers: o.layers,
            bbox,
            include_vertices: o.include_vertices,
            limit: o.limit,
            unit: self.flags.unit,
            scale: o.scale,
            pack: self.finalize.pack,
        })
    }

    pub fn symbols(&self, bbox: Bounds) -> Result<MeasureSymbolsBody, CadError> {
        let o = &self.options;
        let request = MeasureSymbolsRequest {
            file: o.file,
            layout: self.flags.layout,
            auto_rotate: o.auto_rotate,
            layers: o.layers,
            bbox,
            limit: o.limit,
            unit: self.flags.unit,
            scale: o.scale,
            pack: self.finalize.pack,
        };
        execute_measure_symbols_at(&request, self.offset)
    }

    /// The text CLI shares the JSON path's unit policy before exporting or printing areas,
    /// and gets the same conflict reason so it can warn about the unit source.
    pub fn unit_for_region(
        &self,
        region: &MeasureRegion<'_>,
    ) -> Result<(Option<&'a str>, Option<&'static str>), CadError> {
        let decision = self.options.decide_unit(region.layout, region.bbox, false)?;
        Ok((decision.unit, decision.conflict_reason()))
    }

    /// Text CLI statistics for one region: the same unit decision and export order as
    /// the JSON path, plus the conflict reason to warn about. `UnitDecision` stays
    /// crate-private, so the binary only sees the finished result.
    pub fn stats_for_region(
        &self,
        region: &MeasureRegion<'_>,
    ) -> Result<(crate::dimensions_scale::StatsOutput, Option<&'static str>), CadError> {
        let decision = self.options.decide_unit(region.layout, region.bbox, false)?;
        Ok((self.stats_decided(region.bbox, decision)?, decision.conflict_reason()))
    }

    /// Full statistics with the unit decision and its provenance applied before
    /// `--csv-dir`/`--xlsx` are written, so exports match the JSON and text output.
    pub(crate) fn stats_decided(
        &self,
        bbox: Bounds,
        decision: super::unit_prior::UnitDecision<'a>,
    ) -> Result<crate::dimensions_scale::StatsOutput, CadError> {
        let from_context = self.options.unit_from_context;
        execute_stats_with(&StatsRequest { unit: decision.unit, ..self.stats(bbox) }, |res| {
            decision.report(&mut res.degraded, &mut res.degraded_reasons);
            apply_measure_context_verified_to_stats(res, from_context);
        })
    }

    pub fn loops(&self, bbox: Bounds) -> LoopsRequest<'a> {
        let o = &self.options;
        LoopsRequest {
            file: o.file,
            layout: self.flags.layout,
            auto_rotate: o.auto_rotate,
            layers: o.layers,
            bbox: bbox.map(Into::into),
            min_area: o.min_area,
            include_vertices: o.include_vertices,
            limit: o.limit,
            unit: o.unit,
            scale: o.scale,
            include_nonplot_layers: o.include_nonplot_layers,
            gap_tol: o.gap_tol,
            include_occluded: o.include_occluded,
        }
    }

    pub fn stats(&self, bbox: Bounds) -> StatsRequest<'a> {
        let o = &self.options;
        StatsRequest {
            file: o.file,
            layout: self.flags.layout,
            auto_rotate: o.auto_rotate,
            layer_csv: o.layer_csv,
            bbox,
            unit: o.unit,
            scale: o.scale,
            csv_dir: self.csv_dir,
            xlsx: self.xlsx,
            include_nonplot_layers: o.include_nonplot_layers,
            gap_tol: o.gap_tol,
            include_occluded: o.include_occluded,
            skip_closed_loops: o.skip_closed_loops,
        }
    }

    /// Host INSERT placements one layout's response counts, so `dynamic_bom_variants`
    /// shares the scope of `by_block` (or of the `--instances` rows).
    fn insert_handles(&self, layout: &str, bbox: Bounds, instances: bool) -> Result<Vec<u64>, CadError> {
        let o = &self.options;
        crate::measure_search::measure_insert_handles(
            o.file,
            &crate::measure_search::MeasureInsertScope {
                layout,
                auto_rotate: o.auto_rotate,
                layers: o.layers,
                bbox,
                instances,
                block: self.block,
            },
        )
    }

    /// Union of every layout's counted placements for `--layout all`.
    fn all_insert_handles(
        &self,
        layouts: &[String],
        bounds: &impl Fn(&str) -> Result<Bounds, CadError>,
        instances: bool,
    ) -> Result<Option<Vec<u64>>, CadError> {
        if self.finalize.skip_block_enrichments {
            return Ok(None);
        }
        let mut handles = Vec::new();
        for layout in layouts {
            handles.extend(self.insert_handles(layout, bounds(layout)?, instances)?);
        }
        Ok(Some(handles))
    }

    pub fn instances(&self, region: &MeasureRegion<'_>) -> Result<QueryPage<'a>, CadError> {
        let o = &self.options;
        Ok(QueryPage::load(
            o.file,
            region.layout,
            o.auto_rotate,
            region.bbox.map(Into::into),
            o.layers,
            &[],
            self.block,
            None,
            true,
            self.offset,
            o.limit,
        )?)
    }

    fn faces(
        &self,
        layout: &str,
        bounds: impl FnOnce(&str) -> Result<Bounds, CadError>,
    ) -> Result<MeasureFacesExtra, CadError> {
        if !self.flags.line_faces && !self.flags.mixed_faces {
            return Ok(MeasureFacesExtra::default());
        }
        let o = &self.options;
        let scene = load_or_build_scene_with_rotate(o.file, layout, o.auto_rotate)?;
        let bbox = bounds(layout)?.map(Into::into);
        let opts = line_faces::Options {
            include_nonplot_layers: o.include_nonplot_layers,
            include_occluded: o.include_occluded,
            details: self.flags.loops,
            no_vertices: !o.include_vertices,
            offset: self.offset,
            limit: o.limit,
        };
        Ok(MeasureFacesExtra {
            line_faces: self
                .flags
                .line_faces
                .then(|| line_faces::report(&scene, o.layers, bbox, &opts))
                .transpose()?,
            mixed_faces: self
                .flags
                .mixed_faces
                .then(|| mixed_faces::report(&scene, o.layers, bbox, &opts))
                .transpose()?,
        })
    }

    pub fn write_single<O: JsonOutput>(
        &self,
        region: &MeasureRegion<'_>,
        face_bounds: impl FnOnce(&str) -> Result<Bounds, CadError>,
        output: O,
    ) -> Result<O::Output, CadError> {
        let o = &self.options;
        let bbox = region.bbox;
        let arr = bbox.map(Into::into);
        let finish = |layout: &str, unit: Option<&str>, skip: bool, instances: bool| {
            let inserts = (!skip).then(|| self.insert_handles(layout, bbox, instances)).transpose();
            inserts.and_then(|h| self.finalize.finish(Some(layout), unit, arr, skip, h.as_deref()))
        };
        let id = || request_doc_id_or_derive(o.file);
        if self.flags.symbols {
            let body = self.symbols(bbox)?;
            let (_, context) = finish(&body.active_layout, None, true, false)?;
            return output
                .write("measure symbols result", &ResponseEnvelope::with_context(id(), body, context));
        }
        if self.flags.rooms {
            let body = self.rooms(bbox)?;
            let (_, context) = finish(&body.active_layout, None, true, false)?;
            return output
                .write("measure rooms result", &ResponseEnvelope::with_context(id(), body, context));
        }
        if let Some(mode) = self.only {
            // Block counts and raw layer areas have no physical conversion.
            let decision = if mode == "lengths" {
                o.decide_unit(region.layout, bbox, true)?
            } else {
                super::unit_prior::UnitDecision::unchanged(o.unit, o.unit_from_context)
            };
            let mut result = crate::measure_only_typed(
                o.file,
                self.flags.layout,
                &crate::measure_search::MeasureOnlyOpts {
                    auto_rotate: o.auto_rotate,
                    layers: o.layers,
                    bbox,
                    unit: decision.unit,
                    scale: o.scale,
                    include_nonplot_layers: o.include_nonplot_layers,
                    include_occluded: o.include_occluded,
                    only: mode,
                },
            )?;
            decision.report(&mut result.degraded, &mut result.degraded_reasons);
            // Preserve the compatibility wrapper's JSON map order on the CLI.
            let value = serde_json::to_value(&result).map_err(|e| CadError::runtime(e.to_string()))?;
            // Block enrichments ride only on the projection that counts blocks; `lengths` and
            // `layer-areas` count none, so they carry no variants or duplicate count either.
            let skip = !crate::measure_search::only_counts_blocks(mode);
            let (a, b) = finish(&result.active_layout, Some(&result.units.name), skip, false)?;
            let doc_id = id();
            return output.write(
                "measure_only result",
                &TypedAgentEnvelope::with_doc_id(&value, doc_id.as_deref(), Chain2 { a, b })
                    .with_context_verified(decision.from_context),
            );
        }
        if self.flags.instances && !self.flags.loops {
            let page = self.instances(region)?;
            let result = page.instances()?;
            let (native, context) = finish(&result.active_layout, Some(&result.units.name), self.finalize.skip_block_enrichments, true)?;
            let body = BlockInstancesPageBody::from_instances_result(&result, None, None).with_measure_meta(
                region.reason,
                o.unit_from_context,
                Some(&native),
            );
            return output.write(
                "measure instances result",
                &ResponseEnvelope::with_snapshot(id(), result.snapshot_version.clone(), body, context),
            );
        }
        let decision = o.decide_unit(region.layout, bbox, false)?;
        if self.flags.loops {
            let mut res = execute_loops(&LoopsRequest { unit: decision.unit, ..self.loops(bbox) })?;
            decision.report(&mut res.degraded, &mut res.degraded_reasons);
            apply_measure_context_verified_to_loops(&mut res, o.unit_from_context);
            let (a, b) = finish(&res.active_layout, Some(&res.units.name), self.finalize.skip_block_enrichments, false)?;
            let c = self.faces(&res.active_layout, face_bounds)?;
            let doc_id = id();
            let env = TypedAgentEnvelope::with_doc_id(&res, doc_id.as_deref(), Chain3 { a, b, c });
            return output.write_measure(
                "loops result",
                &env,
                !res.degraded && !res.loops_incomplete && res.total_net_area.is_some_and(f64::is_finite),
            );
        }
        let res = self.stats_decided(bbox, decision)?;
        let (a, b) = finish(&res.active_layout, Some(&res.units.name), self.finalize.skip_block_enrichments, false)?;
        let c = self.faces(&res.active_layout, face_bounds)?;
        let doc_id = id();
        let env = TypedAgentEnvelope::with_doc_id(&res, doc_id.as_deref(), Chain3 { a, b, c });
        output.write_measure(
            "stats result",
            &env,
            !res.degraded && !res.loops_incomplete && res.total_net_area.is_some_and(f64::is_finite),
        )
    }

    pub fn write_all<O: JsonOutput>(
        &self,
        layouts: &[String],
        bounds: impl Fn(&str) -> Result<Bounds, CadError>,
        output: O,
    ) -> Result<O::Output, CadError> {
        let o = &self.options;
        if self.flags.instances && !self.flags.loops {
            let inserts = self.all_insert_handles(layouts, &bounds, true)?;
            let val = self.all_instances(layouts, bounds)?;
            let (a, b) = finalize_measure_enrichments(&MeasureFinalizeOpts {
                insert_handles: inserts.as_deref(),
                ..self.finalize
            })?;
            let doc_id = request_doc_id_or_derive(o.file);
            return output.write(
                "multi-layout instances",
                &TypedAgentEnvelope::with_doc_id(&val, doc_id.as_deref(), Chain2 { a, b })
                    .with_context_verified(o.unit_from_context),
            );
        }
        let mut agg = MultiLayoutMeasureAggregator::new(self.flags.loops);
        let mut data = Vec::with_capacity(layouts.len());
        for layout in layouts {
            data.push(agg.measure_layout(o, layout, bounds(layout)?)?);
        }
        // Each row reports its own source. The summary can only claim context
        // verification if no layout replaced that prior; `into_body` repeats the
        // conflict so the summed totals carry the same warning as the rows.
        let conflict = agg.unit_conflict_reason();
        let inserts = self.all_insert_handles(layouts, &bounds, false)?;
        let (native, context) = finalize_measure_enrichments(&MeasureFinalizeOpts {
            insert_handles: inserts.as_deref(),
            ..self.finalize
        })?;
        let body = agg
            .into_body(data)
            .with_measure_finalize(o.unit_from_context && conflict.is_none(), Some(native));
        output.write(
            "multi-layout measure",
            &ResponseEnvelope::with_context(request_doc_id_or_derive(o.file), body, context),
        )
    }

    pub fn all_instances(
        &self,
        layouts: &[String],
        bounds: impl Fn(&str) -> Result<Bounds, CadError>,
    ) -> Result<serde_json::Value, CadError> {
        let o = &self.options;
        Ok(crate::scene_ir::query_layouts_paged(
            o.file,
            layouts,
            o.auto_rotate,
            o.layers,
            &[],
            self.block,
            None,
            true,
            false,
            false,
            self.offset,
            o.limit,
            |lay| Ok(bounds(lay)?.map(Into::into)),
        )?)
    }
}
