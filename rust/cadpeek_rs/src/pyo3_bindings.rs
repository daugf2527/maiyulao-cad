use pyo3::exceptions::{PyFileNotFoundError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use crate::doc_loader::{self, clear_cad_doc_cache};
use crate::error_classify::{CadError, CadErrorCode};
use crate::text_decode::maybe_trim_heap;
use crate::{
    command_dispatch, health_annotate, pdf_export, render, scene_ir, svg_labels, topology,
    BUILD_ID, BUILD_SRC_HASH, CORE_VERSION,
};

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
    let threads = match cad_runtime::runtime_config::RuntimeConfig::from_env().python_threads {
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
    cad_runtime::compute_pool::register_compute_pool(run_on_python_pool, python_pool_threads);
    Ok(POOL.get_or_init(|| pool))
}

fn run_on_python_pool(job: &mut (dyn FnMut() + Send)) {
    if rayon::current_thread_index().is_some() {
        job();
        return;
    }
    match python_pool() {
        Ok(pool) => pool.install(job),
        Err(_) => job(),
    }
}

fn python_pool_threads() -> usize {
    python_pool().map_or(1, rayon::ThreadPool::current_num_threads)
}

fn compute(
    py: Python<'_>,
    verb: &'static str,
    run: impl FnOnce() -> Result<String, String> + Send,
) -> Result<String, String> {
    py.detach(move || {
        check_process()?;
        let context = cad_kernel::request_ctx::RequestContext::capture();
        // Keep outer orchestration, blocking KeyLocks, and ScopedThreadSlot state on the
        // caller's OS thread; pure-CPU parallel phases enter `python_pool` via `cad_runtime::compute_pool`.
        context.run(move || {
            let _trace = crate::cad_trace::IdentityTrace::begin("pyo3", verb);
            let res = python_pool().and_then(|_| run());
            if let Err(ref e) = res {
                // Same classification Python sees via `map_err`, so the span carries a stable code.
                crate::cad_trace::mark_outcome(false, CadError::from_message(e).code().as_str());
            }
            res
        })
    })
}

fn compute_typed(
    py: Python<'_>,
    verb: &'static str,
    run: impl FnOnce() -> Result<String, CadError> + Send,
) -> Result<String, CadError> {
    py.detach(move || {
        check_process().map_err(CadError::runtime)?;
        let context = cad_kernel::request_ctx::RequestContext::capture();
        context.run(move || {
            let _trace = crate::cad_trace::IdentityTrace::begin("pyo3", verb);
            let res = python_pool().map_err(CadError::runtime).and_then(|_| run());
            if let Err(ref e) = res {
                crate::cad_trace::mark_outcome(false, e.code().as_str());
            }
            res
        })
    })
}

fn map_cad_err(err: CadError) -> PyErr {
    let msg = err.to_string();
    match err.code() {
        CadErrorCode::FileNotFound => PyFileNotFoundError::new_err(msg),
        CadErrorCode::InvalidBBox
        | CadErrorCode::InvalidArgs
        | CadErrorCode::EmptyDrawing
        | CadErrorCode::UnsupportedFormat => PyValueError::new_err(msg),
        _ => PyRuntimeError::new_err(msg),
    }
}

fn map_err(e: String) -> PyErr {
    map_cad_err(CadError::from_message(&e))
}

/// Raise what every binding raises for the kernel error `message`, so the facade's `cad.*`
/// script routes (`measure(rooms=True)`, `import_pdf`) fail with the same exception type as
/// its direct routes (#1303).
#[pyfunction]
fn raise_cad_error(message: String) -> PyResult<()> {
    Err(map_err(message))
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
fn probe_file(py: Python<'_>, path: String) -> PyResult<String> {
    let out = compute_typed(py, "probe", || {
        let (_doc, probe) = doc_loader::load_cad_doc_typed(Path::new(&path))?;
        serde_json::to_string(&probe).map_err(|e| CadError::runtime(e.to_string()))
    });
    out.map_err(map_cad_err)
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
    let out = compute_typed(py, "inspect", || {
        let (s, vis) =
            command_dispatch::pyo3_inspect_json(&path, &layout_owned, auto_rotate, include_occluded)?;
        maybe_trim_heap(vis);
        Ok(s)
    });
    out.map_err(map_cad_err)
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
        crate::error_classify::validate_region_bbox_typed(bb).map_err(map_cad_err)?;
    }
    let layout_owned = layout.to_string();
    let out = compute_typed(py, "measure", || {
        let (s, vis) = command_dispatch::pyo3_stats_json(&command_dispatch::Pyo3StatsOpts {
            path: &path,
            layout: &layout_owned,
            auto_rotate,
            layer_filter: layer_filter.as_deref(),
            region_bbox,
            unit: unit.as_deref(),
            scale,
            include_nonplot_layers,
            gap_tol,
            include_occluded,
            source: source.as_deref(),
        })?;
        maybe_trim_heap(vis);
        Ok(s)
    });
    out.map_err(map_cad_err)
}

#[pyfunction]
fn clear_cache(py: Python<'_>) -> PyResult<()> {
    check_process().map_err(map_err)?;
    // Release Python GIL before acquiring global cache mutexes and trimming allocator arenas.
    py.detach(|| {
        clear_cad_doc_cache();
        render::clear_font_caches();
        scene_ir::clear_scene_cache();
    });
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, max_px=980, max_kb=None, font_path=None, ctb_path=None, coord_grid=false))]
fn render_file(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: Option<usize>,
    font_path: Option<String>,
    ctb_path: Option<String>,
    coord_grid: bool,
) -> PyResult<String> {
    // Same rule and message as the CLI and `cad.render`: a PNG is written lossless (#1643).
    command_dispatch::refuse_unused_max_kb(
        max_kb.is_some(),
        command_dispatch::raster_out_is_png(&out_path, None).then_some(".png output"),
    )
    .map_err(map_cad_err)?;
    let max_kb = max_kb.unwrap_or(command_dispatch::DEFAULT_INSPECT_PREVIEW_MAX_KB);
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, "render", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            render::render_scene(&render::RenderSceneOpts {
                path: &path,
                out_path: &out_path,
                layout: &layout_owned,
                auto_rotate,
                theme: &theme_owned,
                bbox_override: bbox,
                max_px,
                max_kb,
                font_path: font_path.as_deref(),
                ctb_path: ctb_path.as_deref(),
                coord_grid,
                revcloud_boxes: &[],
                shx_dir: None,
                layers: None,
                labels_path: None,
                allow_labels_overwrite: false,
                renderer: render::RenderBackend::TinySkia,
            })
            .map(|(outcome, _)| outcome)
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
    let out = compute(py, "export_pdf", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let opts = pdf_export::PdfExportOpts {
                path: &path,
                out_path: &out_path,
                layout: &layout_owned,
                auto_rotate,
                theme: &theme_owned,
                bbox_opt: bbox,
                font_path: font_path.as_deref(),
                ctb_path: ctb_path.as_deref(),
                coord_grid,
                layers: None,
                physical: plot,
                stb_layers: stb_layers.as_deref(),
                shx_dir: None,
                lines_merge: false,
            };
            // Unedited drawings need the request's host version to identify placed blocks.
            crate::with_request_layout_snapshot(&path, &layout_owned, || pdf_export::export_pdf(&opts))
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
#[pyo3(signature = (path, layout="auto", auto_rotate=true, export_dir=None, export_pdf=None, theme="color", max_px=980, max_kb=None))]
fn frames_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    export_dir: Option<String>,
    export_pdf: Option<String>,
    theme: &str,
    max_px: u32,
    max_kb: Option<usize>,
) -> PyResult<String> {
    // Only `export_dir` writes per-frame JPEGs; `export_pdf` alone writes vector PDF only.
    command_dispatch::refuse_unused_max_kb(
        max_kb.is_some(),
        export_dir.is_none().then_some("frames_file without export_dir"),
    )
    .map_err(map_cad_err)?;
    let max_kb = max_kb.unwrap_or(command_dispatch::DEFAULT_INSPECT_PREVIEW_MAX_KB);
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = compute(py, "frames", || {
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
#[pyo3(signature = (path, layout="auto", auto_rotate=true, gap_tol=None, *, spec=false))]
fn audit_file(
    path: &Bound<'_, PyAny>,
    layout: &str,
    auto_rotate: bool,
    gap_tol: Option<f64>,
    spec: bool,
) -> PyResult<String> {
    let py = path.py();
    let path = path.extract::<String>()?;
    let layout_owned = layout.to_string();
    let out = compute_typed(py, "audit", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            command_dispatch::pyo3_audit_json_with_spec(&path, &layout_owned, auto_rotate, gap_tol, spec)
        }));
        match res {
            Err(_) => Err(CadError::runtime(
                "Rust audit panicked safely inside catch_unwind",
            )),
            Ok(result) => result,
        }
    });
    out.map_err(map_cad_err)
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
    let out = compute_typed(py, "diff", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            command_dispatch::execute_diff(command_dispatch::DiffRequest {
                file_a: &path_a,
                file_b: &path_b,
                layout: &layout_owned,
                auto_rotate,
                tol,
                auto_align,
                with_axes: false,
                out: None,
                pdf: redline_pdf.as_deref(),
                jpg: redline_jpg.as_deref(),
                theme: "color",
                ctx: command_dispatch::ContextOpts::default(),
            })
        }));
        match res {
            Err(_) => Err(CadError::runtime(
                "Rust diff panicked safely inside catch_unwind",
            )),
            Ok(Err(e)) => Err(e),
            Ok(Ok((_, val))) => Ok(val.to_string()),
        }
    });
    out.map_err(map_cad_err)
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
    let out = compute(py, "export_svg", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            svg_labels::export_svg(&svg_labels::SvgExportOpts {
                path: &path,
                out_svg_path: &out_path,
                layout: &layout_owned,
                auto_rotate,
                theme: &theme_owned,
                bbox_override: bbox,
                max_px,
                ctb_path: ctb_path.as_deref(),
                layers: None,
                font_path: None,
                shx_dir: None,
            })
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
fn compiler_dts() -> &'static str {
    crate::compiler_host::COMPILER_DTS
}

#[pyfunction]
#[pyo3(signature = (code, workspace=None, allow_external_xrefs=false, max_instructions=None))]
fn eval_cad_json(
    py: Python<'_>,
    code: String,
    workspace: Option<String>,
    allow_external_xrefs: bool,
    max_instructions: Option<usize>,
) -> PyResult<String> {
    // Reject a forked child before touching the lock-backed XREF slot.
    check_process().map_err(map_err)?;
    // Install both true and false before compute captures the request context.
    // Dropping this guard restores the caller's policy, including on errors.
    let _xrefs = crate::fidelity_ext::enter_allow_external_xrefs(allow_external_xrefs);
    let out = compute(py, "eval", move || {
        let mut opts = crate::compiler_host::CompilerEvalOpts {
            workspace: workspace.map(std::path::PathBuf::from),
            filename: "<python-eval>.js".to_owned(),
            ..Default::default()
        };
        if let Some(budget) = max_instructions {
            opts.max_instructions = budget;
        }
        // Python receives a failed script as structured data, not an exception; the span must
        // still close as failed with the same code the CLI records.
        let val = crate::compiler_host::eval_cad_script(&code, &opts).unwrap_or_else(|err| {
            crate::cad_trace::mark_outcome(false, crate::compiler_host::eval_error_code(&err));
            err
        });
        serde_json::to_string(&val).map_err(|e| e.to_string())
    });
    out.map_err(map_err)
}

#[pyfunction]
fn edit_drawing_json(py: Python<'_>, file: &str, spec_json: &str, out_path: &str) -> PyResult<String> {
    compute(py, "edit", || {
        let spec = serde_json::from_str(spec_json).map_err(|e| format!("InvalidArgs: {e}"))?;
        crate::drawing::edit_lossy::edit_extended_cli_compat(file, &spec, out_path, false)
            .map(|value| value.to_string())
            .map_err(String::from)
    }).map_err(map_err)
}

#[pyfunction]
fn create_drawing_json(py: Python<'_>, spec_json: &str, out_path: &str) -> PyResult<String> {
    compute(py, "create", || {
        let spec = serde_json::from_str(spec_json).map_err(|e| format!("InvalidArgs: {e}"))?;
        crate::drawing::create(&spec, out_path).map(|value| value.to_string())
    }).map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (input_path, out_dxf_path, notes_json="[]", include_audit_anomalies=false, layer_name=None, layout="auto", auto_rotate=true, allow_lossy_dwg=true, strict_lossless=false))]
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
    let out = compute(py, "annotate", || {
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
            Ok(Err(e)) => Err(e.into()),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[pyfunction]
#[pyo3(signature = (path, layout="auto", bbox=None, layers=None, types=None, block_name=None, include_points=false, limit=200, auto_rotate=true, offset=0, include_occluded=false, source=None, count_only=false, group_by=None, suggest_links=None, dependencies=None, include_blocks=false, include_properties=false))]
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
    include_properties: bool,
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
    let out = compute_typed(py, "query", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            command_dispatch::pyo3_query_json(&command_dispatch::Pyo3QueryOpts {
                path: &path,
                layout: &layout_owned,
                bbox: bb,
                layers: &layer_vec,
                types: &type_vec,
                block_name: block_name.as_deref(),
                include_points,
                limit,
                auto_rotate,
                offset,
                include_occluded,
                source: source.as_deref(),
                count_only,
                group_by: group_by.as_deref(),
                suggest_links: suggest_links.as_deref(),
                dependencies: dependencies.as_deref(),
                include_blocks,
                include_properties,
            })
        }));
        match res {
            Err(_) => Err(CadError::runtime(
                "Rust query_file panicked safely inside catch_unwind",
            )),
            Ok(result) => result,
        }
    });
    out.map_err(map_cad_err)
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
    let out = compute_typed(py, "block_instances", || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            command_dispatch::pyo3_block_instances_json(&command_dispatch::Pyo3BlockInstancesOpts {
                path: &path,
                layout: &layout_owned,
                auto_rotate,
                block_filter: block_filter.as_deref(),
                bbox: bb,
                layer_filter: layer_filter.as_deref(),
                offset,
                limit,
            })
        }));
        match res {
            Err(_) => Err(CadError::runtime(
                "Rust block_instances_file panicked safely inside catch_unwind",
            )),
            Ok(result) => result,
        }
    });
    out.map_err(map_cad_err)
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
    if layout_owned.eq_ignore_ascii_case("all") {
        return compute_typed(py, "loops", || {
            if let Some(bounds) = bbox {
                crate::error_classify::validate_region_bbox_typed(bounds)?;
            }
            let opts = command_dispatch::Pyo3StatsOpts {
                path: &path,
                layout: &layout_owned,
                auto_rotate,
                layer_filter: None,
                region_bbox: bbox,
                unit: unit.as_deref(),
                scale,
                include_nonplot_layers,
                gap_tol,
                include_occluded,
                source: None,
            };
            let page = command_dispatch::python_layouts::LoopPage {
                layers: &layer_vec,
                min_area,
                include_vertices,
                limit,
            };
            panic::catch_unwind(AssertUnwindSafe(|| {
                crate::with_request_layout_snapshot(&path, &layout_owned, || {
                    command_dispatch::python_layouts::measure(&opts, Some(page))
                })
            }))
            .map_err(|_| CadError::runtime("Rust loops_file panicked safely inside catch_unwind"))?
        })
        .map_err(map_cad_err);
    }
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let unit_owned = unit.clone();
    let out = compute(py, "loops", || {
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
    crate::ensure_domain_hooks_registered();
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(build_id, m)?)?;
    m.add_function(wrap_pyfunction!(build_src_hash, m)?)?;
    m.add_function(wrap_pyfunction!(compiler_dts, m)?)?;
    m.add_function(wrap_pyfunction!(eval_cad_json, m)?)?;
    m.add_function(wrap_pyfunction!(raise_cad_error, m)?)?;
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
    m.add_function(wrap_pyfunction!(export_svg_json, m)?)?;
    m.add_function(wrap_pyfunction!(create_drawing_json, m)?)?;
    m.add_function(wrap_pyfunction!(edit_drawing_json, m)?)?;
    m.add_function(wrap_pyfunction!(annotate_review_dxf_json, m)?)?;
    Ok(())
}
