#![allow(unused_imports)]
use acadrust::{CadDocument, EntityType};
use pyo3::exceptions::{PyFileNotFoundError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;

use crate::*;

// Do not configure or implicitly initialize the embedding application's global
// Rayon pool. Child processes created by fork cannot reuse the parent's threads.
fn check_process() -> Result<(), String> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static OWNER: AtomicU32 = AtomicU32::new(0);
    let pid = std::process::id();
    match OWNER.compare_exchange(0, pid, Ordering::Relaxed, Ordering::Relaxed) {
        Err(parent) if parent != pid => Err(
            "CAD worker threads cannot survive fork. Start a fresh process with spawn.".into(),
        ),
        _ => Ok(()),
    }
}

fn python_pool() -> Result<&'static rayon::ThreadPool, String> {
    use std::sync::{Mutex, OnceLock};
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());

    if let Some(pool) = POOL.get() {
        return Ok(pool);
    }
    // Serialize builders, not CAD work. A failed attempt leaves POOL empty for retry.
    let _guard = INIT.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(pool) = POOL.get() {
        return Ok(pool);
    }
    let threads = match std::env::var("CADPEEK_PYTHON_THREADS") {
        Ok(raw) => raw.trim().parse::<usize>().ok()
            .filter(|n| (1..=rayon::max_num_threads()).contains(n))
            .ok_or_else(|| "Invalid CADPEEK_PYTHON_THREADS".to_owned())?,
        Err(std::env::VarError::NotPresent) =>
            std::thread::available_parallelism().map_or(2, usize::from).clamp(2, 4),
        Err(_) => return Err("Invalid CADPEEK_PYTHON_THREADS".into()),
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .stack_size(8 * 1024 * 1024)
        .thread_name(|i| format!("cadpeek-py-{i}"))
        .build()
        .map_err(|e| format!("CAD Python pool initialization failed: {e}"))?;
    crate::cad_trace!("runtime.python_pool", "threads" => pool.current_num_threads());
    Ok(POOL.get_or_init(|| pool))
}

fn compute(
    py: Python<'_>,
    run: impl FnOnce() -> Result<String, String> + Send,
) -> Result<String, String> {
    py.allow_threads(move || {
        check_process()?;
        let pool = python_pool()?;
        let context = crate::mcp_stdio::RequestContext::capture();
        pool.install(move || context.run(run))
    })
}

fn map_err(e: String) -> PyErr {
    let classified = crate::error_classify::classify_error_message(&e);
    if classified.code == "FILE_NOT_FOUND" {
        PyFileNotFoundError::new_err(e)
    } else if classified.code.starts_with("INVALID_")
        || classified.code == "EMPTY_DRAWING"
        || classified.code == "UNSUPPORTED_FORMAT"
        || e.starts_with("Layout '")
    {
        PyValueError::new_err(e)
    } else {
        PyRuntimeError::new_err(e)
    }
}

// ---------------------------------------------------------------------------
// PyO3 Module Exports (enabled only with `--features python`)
// ---------------------------------------------------------------------------
#[pyfunction]
fn version() -> &'static str {
    CORE_VERSION
}

#[pyfunction]
fn build_id() -> &'static str {
    BUILD_ID
}

#[pyfunction]
fn build_src_hash() -> &'static str {
    BUILD_SRC_HASH
}

#[pyfunction]
fn build_git_head() -> &'static str {
    BUILD_GIT_HEAD
}

#[pyfunction]
fn probe_file(py: Python<'_>, path: String) -> PyResult<String> {
    let out = compute(py, || {
        let (_doc, probe) = load_cad_doc(Path::new(&path))?;
        serde_json::to_string(&probe).map_err(|e| e.to_string())
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, include_occluded=false))]
fn inspect_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = inspect_impl_with_opts(&path, &layout_owned, auto_rotate, include_occluded)?;
        let vis = res.visible_entities;
        let s = serde_json::to_string(&res).map_err(|e| e.to_string())?;
        drop(res);
        maybe_trim_heap(vis);
        Ok(s)
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, layer_filter=None, region_bbox=None, unit=None, scale=None, include_nonplot_layers=false, gap_tol=None, include_occluded=false, source=None))]
#[allow(clippy::too_many_arguments)]
fn stats_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    layer_filter: Option<String>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit: Option<String>,
    scale: Option<f64>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
    source: Option<String>,
) -> PyResult<String> {
    if let Some(bb) = region_bbox {
        crate::error_classify::validate_region_bbox(bb).map_err(map_err)?;
    }
    let layout_owned = layout.to_string();
    let unit_owned = unit.clone();
    let out = compute(py, || {
        if let Some(selector) = source {
            if layer_filter.is_some() || region_bbox.is_some() || unit.is_some() || scale.is_some()
                || include_nonplot_layers || gap_tol.is_some() || include_occluded
            {
                return Err("InvalidArgs: source conflicts with measurement filters or overrides".into());
            }
            let value = scene_ir::source::run(&path, &layout_owned, auto_rotate, &selector,
                scene_ir::source::Action::Measure)?;
            return serde_json::to_string(&value).map_err(|e| e.to_string());
        }
        let res = stats_impl_with_all_opts(
            &path,
            &layout_owned,
            auto_rotate,
            layer_filter.as_deref(),
            region_bbox,
            unit_owned.as_deref(),
            scale,
            include_nonplot_layers,
            gap_tol,
            include_occluded,
        )?;
        let vis = res.total_visible_entities;
        let s = serde_json::to_string(&res).map_err(|e| e.to_string())?;
        drop(res);
        maybe_trim_heap(vis);
        Ok(s)
    });
    out.map_err(map_err)
}

#[pyfunction]
fn clear_cache(py: Python<'_>) -> PyResult<()> {
    check_process().map_err(map_err)?;
    // Release Python GIL before acquiring global cache mutexes and trimming allocator arenas.
    py.allow_threads(|| {
        clear_cad_doc_cache();
        render::clear_font_caches();
        scene_ir::clear_scene_cache();
    });
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, max_px=980, max_kb=98, font_path=None, ctb_path=None, coord_grid=false))]
fn render_file(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: usize,
    font_path: Option<String>,
    ctb_path: Option<String>,
    coord_grid: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            render::render_file_ex(
                &path,
                &out_path,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                bbox,
                max_px,
                max_kb,
                font_path.as_deref(),
                ctb_path.as_deref(),
                coord_grid,
            )
        }));
        match res {
            Err(_) => Err("Rust renderer panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => {
                let vis = outcome.visible_entities;
                let s = serde_json::to_string(&outcome).map_err(|e| e.to_string())?;
                maybe_trim_heap(vis);
                Ok(s)
            }
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, font_path=None, ctb_path=None, coord_grid=false,plot=false,stb_layers=None))]
fn export_pdf_file(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    font_path: Option<String>,
    ctb_path: Option<String>,
    coord_grid: bool,
    plot: bool,
    stb_layers: Option<String>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            pdf_export::export_pdf_options(
                &path,
                &out_path,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                bbox,
                font_path.as_deref(),
                ctb_path.as_deref(),
                coord_grid,
                None,
                plot,
                stb_layers.as_deref(),
            )
        }));
        match res {
            Err(_) => Err("Rust PDF exporter panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => {
                let s = serde_json::to_string(&outcome).map_err(|e| e.to_string())?;
                Ok(s)
            }
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, export_dir=None, export_pdf=None, theme="color", max_px=980, max_kb=98))]
fn frames_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    export_dir: Option<String>,
    export_pdf: Option<String>,
    theme: &str,
    max_px: u32,
    max_kb: usize,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            topology::frames_impl(
                &path,
                &layout_owned,
                auto_rotate,
                export_dir.as_deref(),
                export_pdf.as_deref(),
                &theme_owned,
                max_px,
                max_kb,
            )
        }));
        match res {
            Err(_) => Err("Rust frames panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, gap_tol=None))]
fn audit_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    gap_tol: Option<f64>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| match gap_tol {
            Some(gt) => topology::audit_impl_ex(&path, &layout_owned, auto_rotate, gt),
            None => topology::audit_impl(&path, &layout_owned, auto_rotate),
        }));
        match res {
            Err(_) => Err("Rust audit panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path_a, path_b, layout="auto", auto_rotate=true, tol=None, redline_pdf=None, redline_jpg=None, auto_align=false))]
#[allow(clippy::too_many_arguments)]
fn diff_files(
    py: Python<'_>,
    path_a: String,
    path_b: String,
    layout: &str,
    auto_rotate: bool,
    tol: Option<f64>,
    redline_pdf: Option<String>,
    redline_jpg: Option<String>,
    auto_align: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            topology::diff_impl_opts(
                &path_a,
                &path_b,
                &layout_owned,
                auto_rotate,
                tol,
                redline_pdf.as_deref(),
                redline_jpg.as_deref(),
                auto_align,
            )
        }));
        match res {
            Err(_) => Err("Rust diff panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, out_dir, layout="auto", auto_rotate=true, theme="color", min_zoom=0, max_zoom=4, tile_size=256, format="png", epsg=None, font_path=None, ctb_path=None, gcps=None))]
#[allow(clippy::too_many_arguments)]
fn generate_tiles_json(
    py: Python<'_>,
    path: String,
    out_dir: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    min_zoom: u32,
    max_zoom: u32,
    tile_size: u32,
    format: &str,
    epsg: Option<u32>,
    font_path: Option<String>,
    ctb_path: Option<String>,
    gcps: Option<Vec<String>>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let format_owned = format.to_string();
    let mut parsed_gcps = Vec::new();
    if let Some(raw_gcps) = gcps {
        for raw in raw_gcps {
            parsed_gcps.push(tiles::parse_gcp_arg(&raw).map_err(map_err)?);
        }
    }
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            tiles::generate_tiles_with_opts_rs(
                &path,
                &out_dir,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                min_zoom,
                max_zoom,
                tile_size,
                &format_owned,
                epsg,
                font_path.as_deref(),
                ctb_path.as_deref(),
                None,
                &parsed_gcps,
            )
        }));
        match res {
            Err(_) => Err("Rust tile generator panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, sample_bbox, layout="auto", auto_rotate=true, min_score=0.85, allow_scale=false, allow_mirror=false, layers=None, limit=200))]
#[allow(clippy::too_many_arguments)]
fn match_symbol_json(
    py: Python<'_>,
    path: String,
    sample_bbox: (f64, f64, f64, f64),
    layout: &str,
    auto_rotate: bool,
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    layers: Option<Vec<String>>,
    limit: usize,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let layer_vec = layers.unwrap_or_default();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            symbol_match::match_symbol_file_rs(
                &path,
                [sample_bbox.0, sample_bbox.1, sample_bbox.2, sample_bbox.3],
                &layout_owned,
                auto_rotate,
                min_score,
                allow_scale,
                allow_mirror,
                &layer_vec,
                limit,
            )
        }));
        match res {
            Err(_) => Err("Rust match_symbol panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, export_cad_dir, cad_format="dwg", layout="auto", auto_rotate=true))]
fn export_frames_cad_json(
    py: Python<'_>,
    path: String,
    export_cad_dir: String,
    cad_format: &str,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let fmt_owned = cad_format.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::export_frames_unified_with_cad_rs(
                &path,
                &layout_owned,
                auto_rotate,
                None,
                None,
                Some(&export_cad_dir),
                &fmt_owned,
                "color",
                980,
                98,
                None,
                None,
                false,
            )
        }));
        match res {
            Err(_) => Err("Rust export_frames_cad panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn axes_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::aec::extract_axis_grid_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust axes panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn cross_check_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::aec::cross_check_schedule_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust cross_check panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (files, layout="auto", auto_rotate=true, base_layers=None, other_layers=None, clash_tol=0.0, limit=200))]
#[allow(clippy::too_many_arguments)]
fn overlay_check_json(
    py: Python<'_>,
    files: Vec<String>,
    layout: &str,
    auto_rotate: bool,
    base_layers: Option<Vec<String>>,
    other_layers: Option<Vec<String>>,
    clash_tol: f64,
    limit: usize,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let bl = base_layers.unwrap_or_default();
    let ol = other_layers.unwrap_or_default();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::aec::overlay_check_rs(&files, &layout_owned, auto_rotate, &bl, &ol, clash_tol, limit)
        }));
        match res {
            Err(_) => Err("Rust overlay_check panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn pmi_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::mcad::extract_pmi_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust pmi panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn detect_frames_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::detect_frames_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust detect_frames panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, out_dir, layout="auto", auto_rotate=true, theme="color", max_px=1200, max_kb=150, export_pdf=false, ctb_path=None, font_path=None, grid=false))]
#[allow(clippy::too_many_arguments)]
fn split_frames_json(
    py: Python<'_>,
    path: String,
    out_dir: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    export_pdf: bool,
    ctb_path: Option<String>,
    font_path: Option<String>,
    grid: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::split_frames_export_rs(
                &path,
                &out_dir,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                max_px,
                max_kb,
                export_pdf,
                ctb_path.as_deref(),
                font_path.as_deref(),
                grid,
            )
        }));
        match res {
            Err(_) => Err("Rust split_frames panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (input_dir, out_dir, recursive=false, layout="auto", auto_rotate=true, max_files=None))]
fn batch_catalog_json(
    py: Python<'_>,
    input_dir: String,
    out_dir: String,
    recursive: bool,
    layout: &str,
    auto_rotate: bool,
    max_files: Option<usize>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::batch_catalog_rs(
                &input_dir,
                &out_dir,
                recursive,
                &layout_owned,
                auto_rotate,
                max_files,
            )
        }));
        match res {
            Err(_) => Err("Rust batch_catalog panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (catalog_dir, query, is_regex=false, limit=50))]
fn search_catalog_json(
    py: Python<'_>,
    catalog_dir: String,
    query: String,
    is_regex: bool,
    limit: usize,
) -> PyResult<String> {
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::search_catalog_rs(&catalog_dir, &query, is_regex, limit)
        }));
        match res {
            Err(_) => Err("Rust search_catalog panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, max_px=1600, ctb_path=None))]
#[allow(clippy::too_many_arguments)]
fn export_svg_json(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    ctb_path: Option<String>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            svg_labels::export_svg_rs(
                &path,
                &out_path,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                bbox,
                max_px,
                ctb_path.as_deref(),
            )
        }));
        match res {
            Err(_) => Err("Rust export_svg panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, out_json_path, rendered_width, rendered_height, rendered_bbox, layout="auto", auto_rotate=true, bbox=None, layers=None, font_path=None, shx_dir=None))]
#[allow(clippy::too_many_arguments)]
fn export_labels_json(
    py: Python<'_>,
    path: String,
    out_json_path: String,
    rendered_width: u32,
    rendered_height: u32,
    rendered_bbox: (f64, f64, f64, f64),
    layout: &str,
    auto_rotate: bool,
    bbox: Option<(f64, f64, f64, f64)>,
    layers: Option<Vec<String>>,
    font_path: Option<String>,
    shx_dir: Option<String>,
) -> PyResult<String> {
    if rendered_width == 0 || rendered_height == 0 {
        return Err(map_err(
            "InvalidArgs: rendered_width and rendered_height must be > 0".to_string(),
        ));
    }
    let rb = crate::error_classify::validate_region_bbox(rendered_bbox).map_err(map_err)?;
    let validated_bb = match bbox {
        Some(b) => {
            let arr = crate::error_classify::validate_region_bbox(b).map_err(map_err)?;
            Some((arr[0], arr[1], arr[2], arr[3]))
        }
        None => None,
    };
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            svg_labels::export_labels_json_with_opts_rs(
                &path,
                &out_json_path,
                &layout_owned,
                auto_rotate,
                validated_bb,
                rendered_width,
                rendered_height,
                rb,
                layers.as_deref(),
                font_path.as_deref(),
                shx_dir.as_deref(),
            )
        }));
        match res {
            Err(_) => Err("Rust export_labels panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn compute_health_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            health_annotate::compute_health_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust compute_health panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
fn edit_drawing_json(py: Python<'_>, file: &str, spec_json: &str, out_path: &str) -> PyResult<String> {
    compute(py, || {
        let spec = serde_json::from_str(spec_json).map_err(|e| format!("InvalidArgs: {e}"))?;
        crate::drawing::edit(file, &spec, out_path).map(|value| value.to_string())
    }).map_err(map_err)
}

#[pyfunction]
fn create_drawing_json(py: Python<'_>, spec_json: &str, out_path: &str) -> PyResult<String> {
    compute(py, || {
        let spec = serde_json::from_str(spec_json).map_err(|e| format!("InvalidArgs: {e}"))?;
        crate::drawing::create(&spec, out_path).map(|value| value.to_string())
    }).map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (input_path, out_dxf_path, notes_json="[]", include_audit_anomalies=false, layer_name=None, layout="auto", auto_rotate=true, allow_lossy_dwg=false, strict_lossless=false))]
#[allow(clippy::too_many_arguments)]
fn annotate_review_dxf_json(
    py: Python<'_>,
    input_path: String,
    out_dxf_path: String,
    notes_json: &str,
    include_audit_anomalies: bool,
    layer_name: Option<String>,
    layout: &str,
    auto_rotate: bool,
    allow_lossy_dwg: bool,
    strict_lossless: bool,
) -> PyResult<String> {
    let trimmed = notes_json.trim();
    let notes: Vec<health_annotate::ReviewAnnotation> = if trimmed.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(trimmed)
            .map_err(|e| PyValueError::new_err(format!("Invalid notes_json: {e}")))?
    };
    let layout_owned = layout.to_string();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            health_annotate::annotate_review_dxf_with_strict_opts(
                &input_path,
                &out_dxf_path,
                &notes,
                include_audit_anomalies,
                layer_name.as_deref(),
                &layout_owned,
                auto_rotate,
                allow_lossy_dwg,
                strict_lossless,
            )
        }));
        match res {
            Err(_) => Err("Rust annotate_review_dxf panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", bbox=None, layers=None, types=None, block_name=None, include_points=false, limit=200, auto_rotate=true, offset=0, include_occluded=false, source=None, count_only=false, group_by=None, suggest_links=None, dependencies=None, include_blocks=false))]
#[allow(clippy::too_many_arguments)]
fn query_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    layers: Option<Vec<String>>,
    types: Option<Vec<String>>,
    block_name: Option<String>,
    include_points: bool,
    limit: usize,
    auto_rotate: bool,
    offset: usize,
    include_occluded: bool,
    source: Option<String>,
    count_only: bool,
    group_by: Option<String>,
    suggest_links: Option<String>,
    dependencies: Option<String>,
    include_blocks: bool,
) -> PyResult<String> {
    if let Some(b) = bbox {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(PyValueError::new_err(
                "InvalidBBox: bbox coordinates must be finite",
            ));
        }
    }
    let layout_owned = layout.to_string();
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let layer_vec = layers.unwrap_or_default();
    let type_vec = types.unwrap_or_default();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            if let Some(key) = dependencies.as_ref().or(suggest_links.as_ref()) {
                let filters = bb.is_some()
                    || (dependencies.is_some() && suggest_links.is_some())
                    || !layer_vec.is_empty()
                    || !type_vec.is_empty()
                    || block_name.is_some()
                    || include_points
                    || include_occluded
                    || include_blocks
                    || count_only
                    || group_by.is_some()
                    || source.is_some()
                    || offset != 0
                    || limit != 200;
                let query = if dependencies.is_some() { drawing::dependencies } else { drawing::suggest_links };
                return query(&path, key, &layout_owned, filters)
                    .map(|v| v.to_string());
            }
            if let Some(selector) = source {
                if bb.is_some() || !layer_vec.is_empty() || !type_vec.is_empty()
                    || block_name.is_some() || include_points || include_occluded || include_blocks || count_only || group_by.is_some()
                {
                    return Err("InvalidArgs: source conflicts with query filters".into());
                }
                let value = scene_ir::source::run(&path, &layout_owned, auto_rotate, &selector,
                    scene_ir::source::Action::Query { offset, limit })?;
                return serde_json::to_string(&value).map_err(|e| e.to_string());
            }
            let instances = scene_ir::instance_mode(&type_vec,false,group_by.as_deref())?;
            if include_blocks && (!instances || count_only || group_by.is_some()) {
                return Err("InvalidArgs: include_blocks requires INSERT instance mode".into());
            }
            if count_only || group_by.is_some() {
                if offset != 0 { return Err("InvalidArgs: counts do not accept offset".into()); }
                return scene_ir::QueryPage::counts(&path,&layout_owned,auto_rotate,bb,&layer_vec,&type_vec,
                    block_name.as_deref(),instances,include_occluded,group_by.as_deref()).map(|v|v.to_string());
            }
            let query = scene_ir::QueryPage::load(&path, &layout_owned, auto_rotate, bb,
                &layer_vec, if instances { &[] } else { &type_vec }, block_name.as_deref(), None, instances, offset, limit)?;
            if instances {
                let res = query.instances()?;
                if include_blocks {
                    let mut val = serde_json::to_value(&res).map_err(|e| e.to_string())?;
                    let ref_names: Vec<String> = res
                        .instances
                        .iter()
                        .map(|r| {
                            if !r.raw_block_name.is_empty() {
                                r.raw_block_name.clone()
                            } else {
                                r.block_name.clone()
                            }
                        })
                        .collect();
                    if let Ok(cached) = doc_loader::load_cad_doc_cached(&path) {
                        if let Some(obj) = val.as_object_mut() {
                            v7_bridge::attach_query_instances_blocks(obj, &cached.doc, &ref_names);
                        }
                    }
                    return serde_json::to_string(&val).map_err(|e| e.to_string());
                }
                return serde_json::to_string(&res).map_err(|e|e.to_string());
            }
            let page = query.entities(include_points, include_occluded)?;
            serde_json::to_string(&page).map_err(|e| e.to_string())
        }));
        match res {
            Err(_) => Err("Rust query_file panicked safely inside catch_unwind".to_string()),
            Ok(result) => result,
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", block_filter=None, bbox=None, layer_filter=None, limit=500, auto_rotate=true, offset=0))]
#[allow(clippy::too_many_arguments)]
fn block_instances_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    block_filter: Option<String>,
    bbox: Option<(f64, f64, f64, f64)>,
    layer_filter: Option<String>,
    limit: usize,
    auto_rotate: bool,
    offset: usize,
) -> PyResult<String> {
    if let Some(b) = bbox {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(PyValueError::new_err(
                "InvalidBBox: bbox coordinates must be finite",
            ));
        }
    }
    let layout_owned = layout.to_string();
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            scene_ir::list_block_instances_rs_paged(
                &path,
                &layout_owned,
                auto_rotate,
                block_filter.as_deref(),
                bb,
                layer_filter.as_deref(),
                offset,
                limit,
            )
        }));
        match res {
            Err(_) => {
                Err("Rust block_instances_file panicked safely inside catch_unwind".to_string())
            }
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", layers=None, bbox=None, min_area=0.0, include_vertices=true, limit=200, auto_rotate=true, unit=None, scale=None, include_nonplot_layers=false, gap_tol=None, include_occluded=false))]
#[allow(clippy::too_many_arguments)]
fn loops_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    layers: Option<Vec<String>>,
    bbox: Option<(f64, f64, f64, f64)>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    auto_rotate: bool,
    unit: Option<String>,
    scale: Option<f64>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
) -> PyResult<String> {
    if let Some(b) = bbox {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(PyValueError::new_err(
                "InvalidBBox: bbox coordinates must be finite",
            ));
        }
    }
    let layout_owned = layout.to_string();
    let layer_vec = layers.unwrap_or_default();
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let unit_owned = unit.clone();
    let out = compute(py, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            scene_ir::extract_closed_loops_rs_with_all_opts(
                &path,
                &layout_owned,
                auto_rotate,
                &layer_vec,
                bb,
                min_area,
                include_vertices,
                limit,
                unit_owned.as_deref(),
                scale,
                include_nonplot_layers,
                gap_tol,
                include_occluded,
            )
        }));
        match res {
            Err(_) => Err("Rust loops_file panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(build_id, m)?)?;
    m.add_function(wrap_pyfunction!(build_src_hash, m)?)?;
    m.add_function(wrap_pyfunction!(build_git_head, m)?)?;
    m.add_function(wrap_pyfunction!(clear_cache, m)?)?;
    m.add_function(wrap_pyfunction!(probe_file, m)?)?;
    m.add_function(wrap_pyfunction!(inspect_file, m)?)?;
    m.add_function(wrap_pyfunction!(stats_file, m)?)?;
    m.add_function(wrap_pyfunction!(query_file, m)?)?;
    m.add_function(wrap_pyfunction!(block_instances_file, m)?)?;
    m.add_function(wrap_pyfunction!(loops_file, m)?)?;
    m.add_function(wrap_pyfunction!(render_file, m)?)?;
    m.add_function(wrap_pyfunction!(export_pdf_file, m)?)?;
    m.add_function(wrap_pyfunction!(frames_file, m)?)?;
    m.add_function(wrap_pyfunction!(audit_file, m)?)?;
    m.add_function(wrap_pyfunction!(diff_files, m)?)?;
    m.add_function(wrap_pyfunction!(generate_tiles_json, m)?)?;
    m.add_function(wrap_pyfunction!(match_symbol_json, m)?)?;
    m.add_function(wrap_pyfunction!(export_frames_cad_json, m)?)?;
    m.add_function(wrap_pyfunction!(axes_json, m)?)?;
    m.add_function(wrap_pyfunction!(cross_check_json, m)?)?;
    m.add_function(wrap_pyfunction!(overlay_check_json, m)?)?;
    m.add_function(wrap_pyfunction!(pmi_json, m)?)?;
    m.add_function(wrap_pyfunction!(detect_frames_json, m)?)?;
    m.add_function(wrap_pyfunction!(split_frames_json, m)?)?;
    m.add_function(wrap_pyfunction!(batch_catalog_json, m)?)?;
    m.add_function(wrap_pyfunction!(search_catalog_json, m)?)?;
    m.add_function(wrap_pyfunction!(export_svg_json, m)?)?;
    m.add_function(wrap_pyfunction!(export_labels_json, m)?)?;
    m.add_function(wrap_pyfunction!(compute_health_json, m)?)?;
    m.add_function(wrap_pyfunction!(create_drawing_json, m)?)?;
    m.add_function(wrap_pyfunction!(edit_drawing_json, m)?)?;
    m.add_function(wrap_pyfunction!(annotate_review_dxf_json, m)?)?;
    Ok(())
}
