//! Share paged query responses without materializing CLI rows as JSON values.
use super::{finalize_query_context_and_enrich, JsonOutput, QueryFinalizeOpts};
use crate::block_defs::{extract_referenced_block_definitions, BlockDefinitionOut};
use crate::cache_version::verify_request_snapshot_version_typed;
use crate::plugin_host::{extract_point_locator_with_pack, locate_items_with_locator};
use crate::elicitation_eval::ContextEnvelope;
use crate::error_classify::CadError;
use crate::response_envelope::{BlockInstancesPageBody, QueryPageBody, ResponseEnvelope, TypedAgentEnvelope};
use crate::scene_ir::{query_layouts_paged_typed, InstanceRow, QueryExecOpts, QueryPage};
use crate::{geometry_core::list_target_layouts_with_hidden, load_cad_doc_cached};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

#[derive(Serialize)]
struct QueryMapExtra {
    #[serde(skip_serializing_if = "Option::is_none")]
    blocks: Option<Vec<BlockDefinitionOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dynamic_blocks: Option<Vec<cad_plugin_api::DynamicBlockInstanceInfo>>,
    #[serde(flatten)]
    context: ContextEnvelope,
}

/// Dynamic definitions describe the drawing, independently of the current
/// instance page. Compiler payloads carry no query summary, so reuse the CLI's
/// enrichment only when that layout and rotation already built it, and otherwise
/// read the definitions from the request's document instead of building the summary.
#[cfg(feature = "agent-compiler")]
pub(crate) fn with_dynamic_blocks<T: Serialize>(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    page: T,
) -> Result<impl Serialize, CadError> {
    let cached = (!layout.eq_ignore_ascii_case("all"))
        .then(|| crate::elicitation_eval::peek_cached_query_enrich(file, layout, auto_rotate))
        .flatten();
    let blocks = match cached {
        Some(entry) => entry.dynamic_blocks.clone(),
        None => cad_enablers::extract_all_dynamic_blocks(&load_cad_doc_cached(file)?.doc),
    };
    let extra = QueryMapExtra {
        blocks: None,
        dynamic_blocks: (!blocks.is_empty()).then_some(blocks),
        context: ContextEnvelope::default(),
    };
    Ok(crate::response_envelope::Chain2 { a: page, b: extra })
}

pub(super) fn instance_blocks(file: &str, rows: &[InstanceRow<'_>]) -> Option<Vec<BlockDefinitionOut>> {
    let names: Vec<_> = rows
        .iter()
        .map(|r| if r.raw_block_name.is_empty() { r.block_name.clone() } else { r.raw_block_name.clone() })
        .collect();
    load_cad_doc_cached(file).ok().map(|cached| extract_referenced_block_definitions(&cached.doc, &names))
}

pub fn query_all_layouts(
    file: &str,
    opts: &QueryExecOpts<'_>,
    bounds: impl FnMut(&str) -> Result<Option<[f64; 4]>, CadError>,
) -> Result<(usize, Value), CadError> {
    let names = {
        let cached = load_cad_doc_cached(file)?;
        list_target_layouts_with_hidden(
            &cached.doc,
            cached.layer_states(),
            opts.filter.include_hidden_layers,
        )
    };
    let typed = query_layouts_paged_typed(file, &names, opts, bounds)?;
    let val = serde_json::to_value(typed)
        .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout query: {e}")))?;
    Ok((names.len(), val))
}

pub struct QueryResponse<'a> {
    pub finalize: QueryFinalizeOpts<'a>,
    pub expected: Option<&'a str>,
    pub with_axes: bool,
    pub include_blocks: bool,
}

impl QueryResponse<'_> {
    pub fn load_page<'a>(
        &self,
        opts: &QueryExecOpts<'a>,
        properties: bool,
    ) -> Result<QueryPage<'a>, CadError> {
        let req = &self.finalize;
        let mut filter = opts.filter;
        if opts.instances {
            filter.include_occluded = false;
        }
        Ok(QueryPage::load_with_opts(
            req.file,
            req.layout,
            opts.auto_rotate,
            &filter,
            opts.cursor,
            opts.instances,
        )?
        .with_raw_text(opts.include_raw_text)
        .with_properties(req.file, req.layout, properties)?)
    }

    fn identity(&self) -> Result<String, CadError> {
        verify_request_snapshot_version_typed(Path::new(self.finalize.file), self.expected)
    }

    pub fn write_map<O: JsonOutput>(&self, mut val: Value, output: O) -> Result<O::Output, CadError> {
        let opts = &self.finalize;
        if Path::new(opts.file).is_dir() {
            let context = crate::elicitation_eval::finalize_context_only(
                &crate::elicitation_eval::EnvelopeFinalizeOpts {
                    target_path: Path::new(opts.file),
                    source_file: opts.source_file,
                    pack: opts.pack,
                    save_context: opts.save_context,
                    fields_filter: None,
                },
            )?;
            return output.write("catalog query", &TypedAgentEnvelope::with_doc_id(&val, None, &context));
        }
        let id = self.identity()?;
        if self.with_axes && opts.layout.eq_ignore_ascii_case("all") {
            crate::plugin_host::attach_axis_locations_for_layout_or_all_with_pack(
                &mut val,
                opts.file,
                "all",
                opts.auto_rotate,
                Some(opts.pack),
            );
        }
        let blocks = if opts.instances && self.include_blocks {
            let names: Vec<_> = val
                .get("instances")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    r.get("raw_block_name").or_else(|| r.get("block_name")).and_then(Value::as_str)
                })
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            load_cad_doc_cached(opts.file)
                .ok()
                .map(|cached| extract_referenced_block_definitions(&cached.doc, &names))
        } else {
            None
        };
        let missing: Vec<_> = val
            .get("missing_shx_fonts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .collect();
        let (dynamic_blocks, context) = finalize_query_context_and_enrich(&missing, opts)?;
        let extra = QueryMapExtra { blocks, dynamic_blocks, context };
        let env = TypedAgentEnvelope::with_doc_id(&val, Some(&id), extra).with_snapshot_version(Some(&id));
        output.write("multi-layout query", &env)
    }

    pub fn write_page<O: JsonOutput>(
        &self,
        page: &QueryPage<'_>,
        opts: &QueryExecOpts<'_>,
        output: O,
    ) -> Result<O::Output, CadError> {
        let finalize = &self.finalize;
        let axes = || {
            self.with_axes
                .then(|| {
                    extract_point_locator_with_pack(
                        finalize.file,
                        finalize.layout,
                        finalize.auto_rotate,
                        Some(finalize.pack),
                    )
                })
                .transpose()
        };
        if opts.instances {
            let res = page.instances()?;
            let blocks =
                self.include_blocks.then(|| instance_blocks(finalize.file, &res.instances)).flatten();
            let id = self.identity()?;
            let (dynamic, context) = finalize_query_context_and_enrich(&[], finalize)?;
            let grid = axes();
            let body = match grid {
                Ok(Some(grid)) => {
                    let rows = locate_items_with_locator(&res.instances, grid.as_ref());
                    let body = BlockInstancesPageBody::from_instances_result_mapped(
                        &res,
                        &rows,
                        blocks.as_deref(),
                        dynamic.as_deref(),
                    )
                    .with_axis_grid_summary(Some(grid.summary()));
                    return output.write(
                        "block instances",
                        &ResponseEnvelope::with_snapshot(Some(id.clone()), Some(id), body, context),
                    );
                }
                axes => {
                    let mut body = BlockInstancesPageBody::from_instances_result(
                        &res,
                        blocks.as_deref(),
                        dynamic.as_deref(),
                    );
                    if let Err(err) = axes {
                        if !O::DEGRADE_AXES {
                            return Err(err.into());
                        }
                        body.push_degraded_reason(format!("with_axes_unavailable({err})"));
                    }
                    body
                }
            };
            return output.write(
                "block instances",
                &ResponseEnvelope::with_snapshot(Some(id.clone()), Some(id), body, context),
            );
        }
        let res = page.entities(opts.include_points, opts.filter.include_occluded)?;
        let id = self.identity()?;
        let (_, context) = finalize_query_context_and_enrich(&res.missing_shx_fonts, finalize)?;
        let pattern = opts.filter.text_filter.map(|(p, _)| p);
        let grid = axes();
        let mut body = QueryPageBody::from_query_result(&res, pattern);
        match grid {
            Ok(Some(grid)) => {
                let rows = locate_items_with_locator(&res.entities, grid.as_ref());
                let body = QueryPageBody::from_query_result_mapped(&res, &rows, pattern)
                    .with_axis_grid_summary(Some(grid.summary()));
                return output.write(
                    "query result",
                    &ResponseEnvelope::with_snapshot(Some(id.clone()), Some(id), body, context),
                );
            }
            Err(err) if O::DEGRADE_AXES => body.push_degraded_reason(format!("with_axes_unavailable({err})")),
            Err(err) => return Err(err.into()),
            Ok(None) => {}
        }
        output.write(
            "query result",
            &ResponseEnvelope::with_snapshot(Some(id.clone()), Some(id), body, context),
        )
    }
}
