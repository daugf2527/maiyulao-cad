//! `cad.render(path, out, opts)` and `doc.render(out, opts)`: the options of the `render` command
//! that draw one picture. An option that scripts cannot use is refused, because ignoring it would
//! return another picture than the one asked for. (`max_px` is still clamped to 8..=4096 by the
//! renderer, the same range as the CLI's `--max-px`.)

use super::doc_handle::{parse_region_opt, parse_string_list};
use crate::command_dispatch::{
    execute_pdf_render, execute_raster_render, execute_svg_render, PdfRenderOutput,
    PdfRenderRequest, RasterRenderOutput, RasterRenderRequest, SvgRenderRequest,
};
use crate::scene_ir::source::{from_options, Action};
use serde_json::{Map, Value};
use std::path::Path;

/// Options of the `render` command that change the picture or the files written, and that read or
/// write other paths or several files. A script's output path alone picks the encoder and the
/// raster backend is fixed, so `format` and `renderer` would be dropped here (#1736).
const COMMAND_ONLY: [&str; 12] = [
    "ctb",
    "export_cad_dir",
    "font",
    "format",
    "labels_json",
    "plot",
    "preview",
    "renderer",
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
    let region =
        |name: &str| parse_region_opt(opts, name).map(|r| r.map(|[a, b, c, d]| (a, b, c, d)));
    if let Some(name) = COMMAND_ONLY
        .into_iter()
        .find(|name| get(name).is_some_and(|v| *v != Value::Bool(false)))
    {
        // `format`/`renderer` are refused even when they name what the script would get anyway
        // (e.g. `format: "png"` with a `.png` path), so say what decides them instead.
        let how = match name {
            "format" => "the output extension (.png, .jpg, .svg, .pdf) picks the format",
            "renderer" => "scripts always use the built-in raster backend",
            _ => "use the render command for it",
        };
        return Err(format!("InvalidArgs: render in a script does not support '{name}'; {how}"));
    }
    let layout = super::count_options::str_option(opts, "layout")?.unwrap_or("auto");
    let auto_rotate = !super::count_options::bool_option(opts, "no_rotate")?;
    let theme = super::count_options::str_option(opts, "theme")?.unwrap_or("color");
    let bbox = region("bbox")?;
    let norm = region("norm")?;
    let layers = parse_string_list(get("layer").or_else(|| get("layers")));
    let layers = (!layers.is_empty()).then_some(layers.as_slice());
    let grid = super::count_options::bool_option(opts, "grid")?;
    let max_px = super::count_options::pixel_option(opts, "max_px")?;
    let max_kb = super::count_options::count_option(opts, "max_kb")?;
    let ext = Path::new(out_path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // Same rule as the `render` command: only a JPEG output reads `max_kb`, and a `source`
    // highlight is always a PNG. Checked before any branch returns.
    // A script passes no `format`, so the raster branch writes PNG exactly when
    // `raster_out_is_png` says so; reuse it instead of a second extension check.
    let non_jpeg_output = if get("source").is_some() {
        Some("source")
    } else {
        match ext.as_str() {
            "pdf" => Some(".pdf output"),
            "svg" => Some(".svg output"),
            _ if crate::command_dispatch::raster_out_is_png(out_path, None) => Some(".png output"),
            _ => None,
        }
    };
    crate::command_dispatch::refuse_unused_max_kb(max_kb.is_some(), non_jpeg_output)?;

    if let Some(args) = opts.filter(|_| get("source").is_some()) {
        let action = Action::Render {
            out: out_path,
            max_px: max_px.unwrap_or(1200),
            render: crate::render::render_source_entity_highlight,
        };
        return from_options(path, args, action).map_err(String::from);
    }

    let result = match ext.as_str() {
        "pdf" => {
            // A vector page has no pixel size, the same rule as the Python `render` (#1303).
            if max_px.is_some() {
                return Err(
                    "InvalidArgs: max_px does not apply to .pdf output; omit max_px or render a .jpg, .png or .svg"
                        .to_owned(),
                );
            }
            let out = execute_pdf_render(&PdfRenderRequest {
                file: path,
                out: out_path,
                layout,
                auto_rotate,
                theme,
                bbox,
                norm,
                grid,
                layers,
                ..Default::default()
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
            layers,
            ..Default::default()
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
                max_kb: max_kb.unwrap_or(crate::command_dispatch::DEFAULT_RENDER_MAX_KB),
                grid,
                layers,
                ..Default::default()
            })?;
            match out {
                RasterRenderOutput::Image(res, _labels) => serde_json::to_value(res),
                RasterRenderOutput::SplitFrames(res) => serde_json::to_value(res),
            }
        }
    };
    result.map_err(|e| e.to_string())
}
