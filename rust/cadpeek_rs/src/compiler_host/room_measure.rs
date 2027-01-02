//! Expose the CLI's room candidates, including provenance and uncertainty.
use super::{parse_string_list, RegionOpts};
use crate::command_dispatch::{
    execute_measure_rooms, finalize_measure_enrichments, MeasureFinalizeOpts, MeasureFlagSpec,
    MeasureRoomsRequest,
};
use crate::response_envelope::{to_wire_value, ResponseEnvelope};
use crate::{request_doc_id_or_derive, rule_pack_ctx, CadError};
use serde_json::{Map, Value};
use std::path::Path;

// An ignored filter can silently change which physical area the agent reports.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    rooms: bool,
    layout: Option<String>,
    no_rotate: Option<bool>,
    #[serde(alias = "layers")]
    layer: Option<Value>,
    bbox: Option<Value>,
    norm: Option<Value>,
    unit: Option<String>,
    scale: Option<f64>,
    /// Checked with the other counts by `count_options::page_cursor`, which hands the
    /// result to `measure`: one parser, one error for every measure mode.
    #[serde(rename = "limit")]
    _limit: Option<serde::de::IgnoredAny>,
    no_vertices: Option<bool>,
    context: Option<Value>,
    #[serde(alias = "include_hidden_layers")]
    include_hidden: Option<bool>,
    loops: Option<bool>,
    instances: Option<bool>,
    symbols: Option<bool>,
    line_faces: Option<bool>,
    mixed_faces: Option<bool>,
}

/// `limit` is the validated page size from the caller's `page_cursor`; `workspace` bounds the
/// `context` file and the `.maiyulao-context.toml` discovery like the host's other paths.
pub(super) fn measure(
    path: &str,
    args: &Map<String, Value>,
    limit: usize,
    workspace: Option<&Path>,
) -> Result<Value, CadError> {
    let opts: Options = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| CadError::invalid_args(format!("measure rooms: {e}")))?;
    let layout = opts.layout.as_deref().unwrap_or("auto");
    let flags = MeasureFlagSpec {
        layout,
        rooms: opts.rooms,
        loops: opts.loops.unwrap_or(false),
        symbols: opts.symbols.unwrap_or(false),
        instances: opts.instances.unwrap_or(false),
        line_faces: opts.line_faces.unwrap_or(false),
        mixed_faces: opts.mixed_faces.unwrap_or(false),
        unit: opts.unit.as_deref(),
        scale: opts.scale,
        ..Default::default()
    };
    flags.validate()?;
    if opts.include_hidden == Some(true) {
        return Err(CadError::invalid_args("rooms requires visible geometry"));
    }
    let layers = parse_string_list(opts.layer.as_ref());
    if let Some(value) = &opts.layer {
        if layers.is_empty() || value.as_array().is_some_and(|a| a.len() != layers.len()) {
            return Err(CadError::invalid_args("rooms expects nonempty layer names"));
        }
    }
    let region = RegionOpts::from_values(opts.bbox.as_ref(), opts.norm.as_ref())?;
    let context =
        rule_pack_ctx::extract_mcp_context_arg(&serde_json::json!({"context":opts.context}))?;
    let (file, pack) = rule_pack_ctx::resolve_rule_pack_readonly_bounded(
        Path::new(path),
        context.as_deref(),
        workspace,
    )?;
    let (_, _, unit_from_context) =
        rule_pack_ctx::resolve_measure_priors(flags.unit, flags.scale, &pack);
    let auto_rotate = !opts.no_rotate.unwrap_or(false);
    crate::with_request_layout_snapshot(path, layout, || {
        let bbox = region.resolve_for_measure(path, layout, auto_rotate)?;
        let body = execute_measure_rooms(&MeasureRoomsRequest {
            file: path,
            layout,
            auto_rotate,
            layers: &layers,
            bbox: bbox.map(Into::into),
            include_vertices: !opts.no_vertices.unwrap_or(false),
            limit,
            unit: flags.unit,
            scale: flags.scale,
            pack: &pack,
        })?;
        let (_, envelope) = finalize_measure_enrichments(&MeasureFinalizeOpts {
            file: path,
            active_layout: Some(&body.active_layout),
            unit_name: None,
            calibrated_m_per_unit: body.calibrated_m_per_unit,
            region_bbox: bbox,
            skip_block_enrichments: true,
            unit_from_context,
            source_file: file.as_deref(),
            pack: &pack,
            save_context: false,
        })?;
        let result = ResponseEnvelope::with_context(request_doc_id_or_derive(path), body, envelope);
        to_wire_value(&result).map_err(|e| CadError::runtime(e.to_string()))
    })
}

#[cfg(test)]
mod tests {
    use super::Options;
    use serde_json::json;

    /// `limit` is checked by `page_cursor` before these options are read, so they keep it as a
    /// known field of any shape: a bad value is never reported as an unknown field, and an
    /// absent one is no missing field.
    #[test]
    fn limit_is_a_known_option_whatever_its_value() {
        let limits = [
            json!(5),
            json!(0),
            json!(2.0),
            json!(null),
            json!(-1),
            json!(1.5),
            json!("2"),
            json!([]),
            json!({}),
        ];
        for limit in limits {
            let args = json!({"rooms": true, "limit": limit.clone()});
            assert!(serde_json::from_value::<Options>(args).is_ok(), "limit={limit}");
        }
        assert!(serde_json::from_value::<Options>(json!({"rooms": true})).is_ok(), "limit absent");
    }

    /// `deny_unknown_fields` still refuses what room mode does not apply, and names `limit`
    /// among the fields it knows.
    #[test]
    fn options_room_mode_does_not_apply_stay_refused() {
        for key in ["offset", "lmit", "max_files"] {
            let args = json!({"rooms": true, (key): 1});
            let err = serde_json::from_value::<Options>(args).err().map(|e| e.to_string());
            let err = err.unwrap_or_else(|| panic!("{key} accepted in room mode"));
            assert!(err.contains(&format!("unknown field `{key}`")), "{key}: {err}");
            assert!(err.contains("`limit`"), "{key}: {err}");
        }
    }
}
