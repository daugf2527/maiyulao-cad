//! Python's multi-layout selectors use the same layout lists, cursors and
//! aggregation as the CLI. Keep the result inside the caller's request snapshot.
use super::{
    audit_all_layouts, build_audit_enablers_and_envelope, inspect_all_layouts_streaming_envelope,
    measure::MeasureRequest, query, rule_pack_ctx, with_drawing_spec, AuditLayoutBuildOpts,
    AuditNativeOpts, CadError, ContextOpts, EnvelopeFinalizeOpts, InspectRequest, JsonOutput,
    LayoutMeasureRequest, MeasureFinalizeOpts, MeasureFlagSpec, Pyo3QueryOpts, Pyo3StatsOpts,
    QueryFinalizeOpts, ResponseEnvelope, RulePack, DEFAULT_INSPECT_MAX_TEXTS,
};
use cad_scene_ir::scene_ir::{PageCursor, QueryExecOpts, SceneQueryFilter};
use serde::Serialize;
use std::path::Path;

struct PythonJson;

impl JsonOutput for PythonJson {
    type Output = String;
    const DEGRADE_AXES: bool = false;

    fn write(self, label: &str, value: &impl Serialize) -> Result<String, CadError> {
        serde_json::to_string(value)
            .map_err(|e| CadError::runtime(format!("Failed serializing {label}: {e}")))
    }
}

pub(super) fn inspect(
    file: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Result<(String, usize), CadError> {
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(Path::new(file), None)?;
    let cached = crate::load_cad_doc_cached(file)?;
    let req = InspectRequest {
        file,
        layout: "all",
        auto_rotate,
        fields: None,
        full: false,
        include_entities: false,
        include_occluded,
        max_texts: DEFAULT_INSPECT_MAX_TEXTS,
        budget_tokens: None,
        sheet_set: None,
        out: None,
        recursive: false,
        max_files: None,
        preview: None,
        max_kb: None,
        ctx: ContextOpts::default(),
    };
    let (primary, result) =
        inspect_all_layouts_streaming_envelope(&req, &cached, source_file.as_deref(), &pack, true)?;
    Ok((
        PythonJson.write("multi-layout inspect", &result)?,
        primary.visible_entities,
    ))
}

pub(super) fn query_rows(
    opts: &Pyo3QueryOpts<'_>,
    instances: bool,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<String, CadError> {
    let exec = QueryExecOpts {
        auto_rotate: opts.auto_rotate,
        filter: SceneQueryFilter {
            layers: opts.layers,
            etypes: if instances { &[] } else { opts.types },
            block_name: opts.block_name,
            include_occluded: opts.include_occluded,
            ..Default::default()
        },
        cursor: PageCursor::new(opts.offset, opts.limit),
        include_points: opts.include_points,
        include_raw_text: false,
        instances,
    };
    let (_, rows) = query::query_all_layouts(opts.path, &exec, |_| Ok(opts.bbox))?;
    query::QueryResponse {
        finalize: QueryFinalizeOpts {
            file: opts.path,
            layout: "all",
            auto_rotate: opts.auto_rotate,
            instances,
            source_file,
            pack,
            save_context: false,
        },
        expected: None,
        with_axes: false,
        include_blocks: opts.include_blocks,
    }
    .write_map(rows, PythonJson)
}

pub(crate) struct LoopPage<'a> {
    pub layers: &'a [String],
    pub min_area: f64,
    pub include_vertices: bool,
    pub limit: usize,
}

pub(crate) fn measure(
    opts: &Pyo3StatsOpts<'_>,
    loops: Option<LoopPage<'_>>,
) -> Result<String, CadError> {
    let file = opts.path;
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(Path::new(file), None)?;
    let (unit, scale, unit_from_context) =
        rule_pack_ctx::resolve_measure_priors(opts.unit, opts.scale, &pack);
    let flags = MeasureFlagSpec {
        layout: "all",
        loops: loops.is_some(),
        has_gap_tol: opts.gap_tol.is_some(),
        unit: opts.unit,
        scale: opts.scale,
        gap_tol: opts.gap_tol,
        min_area: loops.as_ref().map(|page| page.min_area),
        ..Default::default()
    };
    flags.validate()?;
    let layers = crate::scene_ir::split_layer_filter_csv(opts.layer_filter);
    let page = loops.unwrap_or(LoopPage {
        layers: &layers,
        min_area: 0.0,
        include_vertices: false,
        limit: 0,
    });
    let request = MeasureRequest {
        flags,
        options: LayoutMeasureRequest {
            file,
            auto_rotate: opts.auto_rotate,
            layers: page.layers,
            layer_csv: opts.layer_filter,
            min_area: page.min_area,
            include_vertices: page.include_vertices,
            limit: page.limit,
            unit,
            scale,
            include_nonplot_layers: opts.include_nonplot_layers,
            gap_tol: opts.gap_tol,
            include_occluded: opts.include_occluded,
            unit_from_context,
            scale_from_context: opts.scale.is_none() && scale.is_some(),
            skip_closed_loops: false,
        },
        finalize: MeasureFinalizeOpts {
            file,
            active_layout: Some("all"),
            unit_name: None,
            calibrated_m_per_unit: None,
            region_bbox: opts.region_bbox.map(Into::into),
            skip_block_enrichments: false,
            unit_from_context,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
        },
        offset: 0,
        block: None,
        csv_dir: None,
        xlsx: None,
        only: None,
    };
    let layouts = crate::list_target_layouts_for_all_file(file)?;
    request.write_all(&layouts, |_| Ok(opts.region_bbox), PythonJson)
}

pub(super) fn audit(
    opts: AuditLayoutBuildOpts<'_>,
    gap_tol: Option<f64>,
    spec: bool,
    source_file: Option<&Path>,
) -> Result<String, CadError> {
    let path = Path::new(opts.file);
    let (mut body, signals, metrics) = audit_all_layouts(opts, gap_tol, false, true, |_| Ok(None))?;
    let (native, context) = build_audit_enablers_and_envelope(
        opts.file,
        &signals,
        &metrics,
        &AuditNativeOpts {
            dwg_path: Some(path),
            ..Default::default()
        },
        &EnvelopeFinalizeOpts {
            target_path: path,
            source_file,
            pack: opts.pack,
            save_context: false,
            fields_filter: None,
        },
        true,
    )?;
    body.native = Some(&native);
    let result = ResponseEnvelope::with_context(
        crate::request_doc_id_or_derive(opts.file),
        with_drawing_spec(body, path, spec)?,
        context.unwrap_or_default(),
    );
    PythonJson.write("multi-layout audit", &result)
}
