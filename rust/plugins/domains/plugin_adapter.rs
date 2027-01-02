//! Adapter connecting vertical industry plugins (`rust/plugins/domains/`) to the
//! domain-agnostic host plugin bus (`crate::plugin_host`).

use std::any::Any;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

use acadrust::CadDocument;
use cad_plugin_api::{AnalyzerRegistry, EnablerRegistry, RulePack};
use serde_json::{Map, Value};

use super::{
    aec, aec_rebar, aec_rooms, compute_audit_domain_payload, default_domain_analyzer_registry,
    default_enabler_registry, mcad, project_consistency, room_reconcile, tarch,
    VirtualRoomsMeta,
};
use crate::error_classify::CadError;
use crate::plugin_host::{
    AuditDomainPayload, BoxedPointLocator, DomainAuditFilter, DomainAuditResult, DomainPluginHost,
    MeasureRoomsArgs, OpaqueProjectFacts, OverlayCheckArgs, ProjectFactsAcc, SpatialPointLocator,
};
use crate::project_audit::SheetTitleCandidate;
use crate::response_envelope::MeasureRoomsBody;
use crate::InspectOutput;

impl SpatialPointLocator for aec::AxisGrid {
    fn has_grid(&self) -> bool {
        aec::AxisGrid::has_grid(self)
    }

    fn locate_point_desc(&self, x: f64, y: f64) -> Option<String> {
        self.locate_point(x, y).map(|loc| loc.description)
    }

    fn summary(&self) -> crate::plugin_host::AxisGridSummary {
        crate::plugin_host::AxisGridSummary {
            x_axes: self.x_axes.len(),
            y_axes: self.y_axes.len(),
            intersections: self.intersections.len(),
        }
    }

    fn clone_box(&self) -> Box<dyn SpatialPointLocator> {
        Box::new(self.clone())
    }
}

impl ProjectFactsAcc for project_consistency::ProjectFacts {
    fn extend_box(&mut self, other: Box<dyn Any + Send + Sync>) {
        if let Ok(typed) = other.downcast::<project_consistency::ProjectFacts>() {
            self.extend(*typed);
        }
    }

    fn check_json(&self, truncated: bool) -> Value {
        if truncated {
            serde_json::json!(project_consistency::check_truncated_members(self))
        } else {
            serde_json::json!(project_consistency::check(self))
        }
    }

    fn as_any_box(self: Box<Self>) -> Box<dyn Any + Send + Sync> {
        self
    }
}

fn new_project_facts_plugin() -> OpaqueProjectFacts {
    Box::new(project_consistency::ProjectFacts::default())
}

fn collect_member_facts_plugin(
    rel_path: &str,
    doc: &CadDocument,
    inspect: &InspectOutput,
    candidates: &[SheetTitleCandidate],
) -> OpaqueProjectFacts {
    Box::new(project_consistency::collect_member_facts(
        rel_path, doc, inspect, candidates,
    ))
}

fn extract_point_locator_plugin(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<BoxedPointLocator, CadError> {
    let grid = aec::extract_axis_grid_rs_with_pack(file, layout, auto_rotate, pack)
        .map_err(CadError::runtime)?;
    Ok(Box::new(grid))
}

fn compute_audit_domain_plugin(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    filter: &DomainAuditFilter<'_>,
) -> Result<DomainAuditResult, CadError> {
    let dom = compute_audit_domain_payload(
        file,
        layout,
        auto_rotate,
        domain,
        &super::DomainAuditFilter {
            bbox_filter: filter.bbox_filter,
            layers: filter.layers,
            pack: filter.pack,
            precomputed_inspect: filter.precomputed_inspect,
            precomputed_scene: filter.precomputed_scene,
        },
    )
    .map_err(CadError::runtime)?;
    let mut entries = Map::new();
    if let Some(aec_payload) = dom.payload.aec {
        let val = serde_json::to_value(aec_payload)
            .map_err(|e| CadError::runtime(format!("Failed serializing AEC audit payload: {e}")))?;
        entries.insert("aec".to_string(), val);
    }
    if let Some(mcad_payload) = dom.payload.mcad {
        let val = serde_json::to_value(mcad_payload)
            .map_err(|e| CadError::runtime(format!("Failed serializing MCAD audit payload: {e}")))?;
        entries.insert("mcad".to_string(), val);
    }
    Ok(DomainAuditResult {
        payload: AuditDomainPayload { entries },
        axis_grid: dom.axis_grid.map(|g| Box::new(g) as BoxedPointLocator),
        filtered_axis_grid: dom
            .filtered_axis_grid
            .map(|g| Box::new(g) as BoxedPointLocator),
        door_min_clear_width_mm: dom.door_min_clear_width_mm,
        extra_degraded_reasons: dom.extra_degraded_reasons,
    })
}

fn format_rooms_human_summary(
    active_layout: &str,
    rooms_count: usize,
    total_area_m2: Option<f64>,
    meta: &VirtualRoomsMeta,
    rooms: &[aec_rooms::VirtualRoom],
    rec: Option<&room_reconcile::RoomScheduleReconciliation>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Rooms Layout: {} | count={} | total_area_m2={:?} | wall_pairs={} | bridges={}",
        active_layout,
        rooms_count,
        total_area_m2,
        meta.wall_pairs_detected,
        meta.virtual_bridges_inserted,
    );
    for r in rooms {
        let area = r
            .area_m2
            .map(|v| format!("{v:.3}"))
            .unwrap_or_else(|| "None".to_string());
        let _ = writeln!(
            out,
            "  #{:2} area_m2={:<8} bridges={} name={:?} labels={:?}",
            r.id, area, r.virtual_bridges_used, r.name, r.labels
        );
    }
    if let Some(rec) = rec {
        let _ = writeln!(
            out,
            "Schedule Reconciliation: tables={} | matched={}/{} | within_2%={} | within_5%={} | standalone_1to1={}",
            rec.schedule_tables_found,
            rec.rooms_matched,
            rec.scheduled_rooms_total,
            rec.rooms_within_2_pct,
            rec.rooms_within_5_pct,
            rec.standalone_one_to_one_matched,
        );
        for cap in &rec.capacity_checks {
            let _ = writeln!(
                out,
                "  Capacity [{}]: declared={} actual={} diff={} ({})",
                cap.room_label, cap.declared_seats, cap.actual_blocks, cap.diff, cap.status
            );
        }
    }
    out
}

/// Serve one `--limit` page of an already complete, already window-selected list and
/// return `(total, truncated)`.
///
/// This is ordinary pagination: nothing was lost upstream, so a page never marks the
/// report degraded, never sets the collection-level `door_openings_truncated` flag and
/// never emits a reason code. Budget caps that drop inputs report their own codes, and
/// collection loss stays in `rooms_meta`.
fn page_after_window<T>(items: &mut Vec<T>, limit: usize) -> (usize, bool) {
    let total = items.len();
    let truncated = limit > 0 && total > limit;
    if truncated {
        items.truncate(limit);
    }
    (total, truncated)
}

fn execute_measure_rooms_plugin(args: &MeasureRoomsArgs<'_>) -> Result<MeasureRoomsBody, CadError> {
    let units = crate::rule_pack_ctx::MeasureUnits::with_context(args.unit, args.scale, &args.pack.context)?;
    let cached = crate::load_cad_doc_cached(args.file)?;
    let (active_layout, _, _) =
        crate::resolve_measure_layout_with_reason(&cached.doc, args.layout, cached.layer_states())?;
    let layer_set: HashSet<String> = args
        .layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let cached_scene =
        crate::scene_ir::load_or_build_scene_with_rotate(args.file, &active_layout, args.auto_rotate)
            .ok();
    let cached_inspect = crate::inspect_impl(args.file, &active_layout, args.auto_rotate).ok();
    let decoded = tarch::decode_tarch_entities(&cached.doc);
    let axis_grid_opt = aec::extract_axis_grid_with_doc(
        &cached.doc,
        Path::new(args.file),
        &active_layout,
        args.auto_rotate,
        Some(&decoded),
        None,
    )
    .ok()
    .filter(|g| g.has_grid());
    let excluded_table_bboxes = cached_inspect
        .as_ref()
        .map(|ins| {
            room_reconcile::collect_excluded_table_bboxes(
                &ins.native_tables,
                &ins.grid_tables,
                Some(args.pack),
            )
        })
        .unwrap_or_default();
    let mut vr = aec_rooms::extract_rooms_on_layers_with_context(
        &cached.doc,
        args.file,
        &active_layout,
        args.auto_rotate,
        &aec_rooms::RoomExtractContext {
            scene: cached_scene.as_deref(),
            axis_grid: axis_grid_opt.as_ref(),
            excluded_table_bboxes: &excluded_table_bboxes,
            selected: &layer_set,
            predecoded_tarch: Some(&decoded),
            pack: Some(args.pack),
            units,
        },
    )
    .map_err(CadError::runtime)?;
    if let Some((x0, y0, x1, y1)) = args.bbox {
        vr.retain_in_window([x0, y0, x1, y1]);
    }
    let rec = match (cached_inspect.as_ref(), cached_scene.as_ref()) {
        (Some(ins), Some(sc)) => {
            let block_pts: Vec<room_reconcile::PlanBlockPoint<'_>> = sc
                .block_instances
                .iter()
                .map(room_reconcile::PlanBlockPoint::from)
                .collect();
            room_reconcile::reconcile_rooms_with_pack(
                &vr.virtual_rooms,
                &ins.native_tables,
                &ins.grid_tables,
                &block_pts,
                Some(args.pack),
            )
        }
        _ => room_reconcile::reconcile_rooms_for_file(
            args.file,
            &active_layout,
            args.auto_rotate,
            &vr.virtual_rooms,
            Some(args.pack),
        ),
    };
    let room_reconciliation = (rec.schedule_tables_found > 0).then_some(rec);
    let (total, truncated) = page_after_window(&mut vr.virtual_rooms, args.limit);
    if !args.include_vertices {
        for r in &mut vr.virtual_rooms {
            r.vertices.clear();
            r.holes.clear();
            r.net_polygons.clear();
            r.area_evidence = None;
        }
    }
    let returned = vr.virtual_rooms.len();
    let (door_openings_total, door_openings_truncated) =
        page_after_window(&mut vr.door_openings, args.limit);
    let meta = VirtualRoomsMeta::from_report(&vr);
    let human_summary = format_rooms_human_summary(
        &active_layout,
        total,
        vr.virtual_rooms_total_area_m2,
        &meta,
        &vr.virtual_rooms,
        room_reconciliation.as_ref(),
    );
    let mut degraded_reasons = vr.degradation.degraded_reasons.clone();
    // An all-pages cache entry serves this sheet too; report the sheet's own scale evidence.
    crate::dimensions_scale::append_pdf_degraded_reasons(
        &mut degraded_reasons,
        &cached.probe.for_layout(&active_layout),
    );
    let degraded = vr.degradation.degraded || !degraded_reasons.is_empty();
    let degraded_hints =
        crate::response_envelope::degraded_hints_from_strings(&degraded_reasons);
    let rooms_meta = serde_json::to_value(&meta)
        .map_err(|e| CadError::runtime(format!("Failed serializing rooms_meta: {e}")))?;
    let rooms = vr
        .virtual_rooms
        .into_iter()
        .map(|r| serde_json::to_value(r).map_err(|e| CadError::runtime(e.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    let door_openings = vr
        .door_openings
        .into_iter()
        .map(|d| serde_json::to_value(d).map_err(|e| CadError::runtime(e.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    let room_reconciliation = room_reconciliation
        .map(|r| serde_json::to_value(r).map_err(|e| CadError::runtime(e.to_string())))
        .transpose()?;
    Ok(MeasureRoomsBody {
        active_layout,
        total,
        returned,
        truncated,
        rooms_count: total,
        rooms_total_area_m2: vr.virtual_rooms_total_area_m2,
        calibrated_m_per_unit: crate::measure_search::drawing_calibrated_m_per_unit(
            (!vr.unit_inferred).then_some(vr.unit_to_mm / 1000.0),
            &vr.scale_source,
        ),
        rooms_meta,
        rooms,
        door_openings_total,
        door_openings_returned: door_openings.len(),
        door_openings_truncated,
        door_openings,
        room_reconciliation,
        human_summary,
        degraded,
        degraded_reasons,
        degraded_hints,
    })
}

fn execute_axes_plugin(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    locate: Option<(f64, f64)>,
    pack: Option<&RulePack>,
) -> Result<(String, Value), CadError> {
    #[derive(serde::Serialize)]
    struct AxisGridWithLocated<'a> {
        #[serde(flatten)]
        grid: &'a aec::AxisGrid,
        #[serde(skip_serializing_if = "Option::is_none")]
        located: Option<&'a aec::AxisLocation>,
    }

    let grid = aec::extract_axis_grid_rs_with_pack(file, layout, auto_rotate, pack)
        .map_err(CadError::runtime)?;
    let located = locate.and_then(|(x, y)| grid.locate_point(x, y));
    let mut summary = String::new();
    let _ = writeln!(
        summary,
        "Axes [{}]: {} X-axes, {} Y-axes, {} intersections",
        grid.layout,
        grid.x_axes.len(),
        grid.y_axes.len(),
        grid.intersections.len()
    );
    match (locate, located.as_ref()) {
        (_, Some(loc)) => {
            let _ = writeln!(summary, "Located: {}", loc.description);
        }
        // The JSON omits `located` when the point cannot be placed; say why instead of silence
        // (e.g. an oblique/arc-only grid has no X/Y axis to describe the point against).
        (Some((x, y)), None) => {
            let reason = grid.locate_unresolved_reason(x, y).unwrap_or("原因未知");
            let _ = writeln!(summary, "Located: 未定位 ({reason})");
        }
        (None, None) => {}
    }
    let val = serde_json::to_value(&AxisGridWithLocated {
        grid: &grid,
        located: located.as_ref(),
    })
    .map_err(|e| CadError::runtime(format!("Failed serializing axis grid: {e}")))?;
    Ok((summary, val))
}

fn execute_cross_check_plugin(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<(String, Value), CadError> {
    let rep = aec::cross_check_schedule_rs_with_pack(file, layout, auto_rotate, pack)
        .map_err(CadError::runtime)?;
    let mut summary = String::new();
    let _ = writeln!(
        summary,
        "CrossCheck [{}]: tables={} items={} match={} missing={} extra={}",
        rep.layout,
        rep.schedule_tables_found,
        rep.items_checked,
        rep.matched,
        rep.plan_missing,
        rep.plan_extra
    );
    for it in rep.items.iter().take(30) {
        let _ = writeln!(
            summary,
            "  [{}] {} table={} plan={} delta={:+}",
            it.status, it.code, it.table_qty, it.plan_qty, it.delta
        );
    }
    let val = serde_json::to_value(&rep)
        .map_err(|e| CadError::runtime(format!("Failed serializing cross_check result: {e}")))?;
    Ok((summary, val))
}

fn execute_overlay_check_plugin(args: &OverlayCheckArgs<'_>) -> Result<(String, Value), CadError> {
    let rep = aec::overlay_check_rs_with_pack(&aec::OverlayCheckOpts {
        files: args.files,
        layout_arg: args.layout,
        auto_rotate: args.auto_rotate,
        base_layers: args.base_layers,
        other_layers: args.other_layers,
        clash_tol: args.clash_tol,
        limit: args.limit,
        pack: args.pack,
    })
    .map_err(CadError::runtime)?;
    let mut summary = String::new();
    let _ = writeln!(
        summary,
        "OverlayCheck base={} axes={}x{} clashes={}",
        rep.base_file, rep.base_axes[0], rep.base_axes[1], rep.total_clashes
    );
    for al in &rep.alignments {
        let _ = writeln!(
            summary,
            "  Align {}: aligned={} matches={} scale={:?} rot={:?}deg rms={:?}",
            al.file, al.aligned, al.matched_intersections, al.scale, al.rotation_deg, al.rms_error
        );
    }
    let val = serde_json::to_value(&rep)
        .map_err(|e| CadError::runtime(format!("Failed serializing overlay_check result: {e}")))?;
    Ok((summary, val))
}

fn execute_pmi_plugin(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<(String, Value), CadError> {
    let rep = mcad::extract_pmi_rs_with_pack(file, layout, auto_rotate, pack)
        .map_err(CadError::runtime)?;
    let mut summary = String::new();
    let _ = writeln!(
        summary,
        "PMI [{}]: GD&T={} ISO286={} Threads={} Chamfers={} Roughness={}",
        rep.layout,
        rep.gdt_count,
        rep.iso286_count,
        rep.thread_count,
        rep.chamfer_count,
        rep.roughness_count
    );
    let val = serde_json::to_value(&rep)
        .map_err(|e| CadError::runtime(format!("Failed serializing pmi result: {e}")))?;
    Ok((summary, val))
}

fn enabler_registry_plugin() -> EnablerRegistry {
    default_enabler_registry()
}

fn analyzer_registry_plugin() -> AnalyzerRegistry {
    default_domain_analyzer_registry()
}

/// Register all built-in vertical domain plugins into the host plugin bus.
pub fn install_plugin_host() {
    crate::plugin_host::register_domain_plugin_host(DomainPluginHost {
        default_enabler_registry: enabler_registry_plugin,
        default_domain_analyzer_registry: analyzer_registry_plugin,
        extract_point_locator: extract_point_locator_plugin,
        compute_audit_domain: compute_audit_domain_plugin,
        execute_measure_rooms: execute_measure_rooms_plugin,
        execute_axes: execute_axes_plugin,
        execute_cross_check: execute_cross_check_plugin,
        execute_overlay_check: execute_overlay_check_plugin,
        execute_pmi: execute_pmi_plugin,
        new_project_facts: new_project_facts_plugin,
        collect_member_facts: collect_member_facts_plugin,
        measure_rebar_marks: aec_rebar::measure_rebar_marks,
    });
}

#[cfg(test)]
mod tests {
    use super::page_after_window;

    #[test]
    fn a_page_reports_its_window_total_without_losing_order() {
        let mut items: Vec<u32> = (0..7).collect();
        assert_eq!(page_after_window(&mut items, 3), (7, true));
        assert_eq!(items, [0, 1, 2]);

        let mut exact: Vec<u32> = (0..3).collect();
        assert_eq!(page_after_window(&mut exact, 3), (3, false));
        assert_eq!(exact, [0, 1, 2]);

        let mut unlimited: Vec<u32> = (0..7).collect();
        assert_eq!(page_after_window(&mut unlimited, 0), (7, false));
        assert_eq!(unlimited.len(), 7);

        let mut empty: Vec<u32> = Vec::new();
        assert_eq!(page_after_window(&mut empty, 1), (0, false));
    }
}
