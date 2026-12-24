//! `cad.render(path, out, opts)` and `doc.render(out, opts)`: the options of the `render` command
//! that draw one picture. An option that scripts cannot use is refused, because ignoring it would
//! return another picture than the one asked for.

use super::doc_handle::{parse_bbox_opt, parse_string_list};
use crate::command_dispatch::{
    execute_pdf_render, execute_raster_render, execute_svg_render, PdfRenderOutput,
    PdfRenderRequest, RasterRenderOutput, RasterRenderRequest, SvgRenderRequest,
};
use crate::scene_ir::source::{run as run_source, Action};
use serde_json::{Map, Value};
use std::path::Path;

/// Options of the `render` command that change the picture or the files written, and that read or
/// write other paths or several files.
const COMMAND_ONLY: [&str; 10] = [
    "ctb",
    "export_cad_dir",
    "font",
    "labels_json",
    "plot",
    "preview",
    "shx_dir",
    "split_frames",
    "stb_layers",
    "tiles",
];

/// `cad.render`: the region of `norm` and the picture come from one version of the file.
pub(super) fn render_file(
    path: &str,
    out_path: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let layout = opts.and_then(|o| o.get("layout")).and_then(Value::as_str).unwrap_or("auto");
    crate::with_request_layout_snapshot(path, layout, || call_render_in_process(path, out_path, opts))
}

pub(super) fn call_render_in_process(
    path: &str,
    out_path: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let get = |name: &str| opts.and_then(|o| o.get(name)).filter(|v| !v.is_null());
    let flag = |name: &str| get(name).and_then(Value::as_bool).unwrap_or(false);
    let region = |name: &str| {
        parse_bbox_opt(get(name))
            .map(|r| r.map(|[a, b, c, d]| (a, b, c, d)))
            .map_err(|e| e.replace("bbox", name))
    };
    if let Some(name) = COMMAND_ONLY
        .into_iter()
        .find(|name| get(name).is_some_and(|v| *v != Value::Bool(false)))
    {
        return Err(format!(
            "InvalidArgs: render in a script does not support '{name}'; use the render command for it"
        ));
    }
    let layout = get("layout").and_then(Value::as_str).unwrap_or("auto");
    let auto_rotate = !flag("no_rotate");
    let theme = get("theme").and_then(Value::as_str).unwrap_or("color");
    let bbox = region("bbox")?;
    let norm = region("norm")?;
    let layers = parse_string_list(get("layer").or_else(|| get("layers")));
    let layers = (!layers.is_empty()).then_some(layers.as_slice());
    let grid = flag("grid");
    let max_px = get("max_px").and_then(Value::as_u64).map(|n| n as u32);

    if let Some(source) = get("source") {
        if grid || bbox.is_some() || norm.is_some() || layers.is_some() {
            return Err(
                "InvalidArgs: source draws one item alone; omit bbox, norm, layer and grid".to_owned()
            );
        }
        let source = source
            .as_str()
            .ok_or("InvalidArgs: source must be the source_ref of an item")?;
        let action = Action::Render {
            out: out_path,
            max_px: max_px.unwrap_or(1200),
            render: crate::render::render_source_entity_highlight,
        };
        return run_source(path, layout, auto_rotate, source, action);
    }

    let ext = Path::new(out_path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let result = match ext.as_str() {
        "pdf" => {
            let out = execute_pdf_render(&PdfRenderRequest {
                file: path,
                out: out_path,
                layout,
                auto_rotate,
                theme,
                bbox,
                norm,
                full_norm_unbounded: false,
                ctb: None,
                grid,
                font: None,
                split_frames: false,
                layers,
                plot: false,
                stb_layers: None,
            })?;
            match out {
                PdfRenderOutput::Document(res) => serde_json::to_value(res),
                PdfRenderOutput::SplitFrames(res) => serde_json::to_value(res),
            }
        }
        "svg" if grid => {
            return Err(
                "InvalidArgs: grid is not drawn in .svg output; render a .png, .jpg or .pdf".to_owned()
            );
        }
        "svg" => serde_json::to_value(execute_svg_render(&SvgRenderRequest {
            file: path,
            out: out_path,
            layout,
            auto_rotate,
            theme,
            bbox,
            norm,
            max_px: max_px.unwrap_or(1600),
            ctb: None,
            font: None,
            layers,
        })?),
        _ => {
            let out = execute_raster_render(&RasterRenderRequest {
                file: path,
                out: out_path,
                layout,
                auto_rotate,
                theme,
                bbox,
                norm,
                max_px: max_px.unwrap_or(1200),
                max_kb: get("max_kb").and_then(Value::as_u64).map_or(100, |n| n as usize),
                ctb: None,
                grid,
                font: None,
                split_frames: false,
                split_frames_pdf: false,
                shx_dir: None,
                labels_json: None,
                allow_labels_overwrite: false,
                revclouds: &[],
                layers,
                renderer: crate::render::RenderBackend::TinySkia,
            })?;
            match out {
                RasterRenderOutput::Image(res, _labels) => serde_json::to_value(res),
                RasterRenderOutput::SplitFrames(res) => serde_json::to_value(res),
            }
        }
    };
    result.map_err(|e| e.to_string())
}
