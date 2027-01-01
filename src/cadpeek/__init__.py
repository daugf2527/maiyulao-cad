"""卖鱼佬看图王 (Maiyulao CAD) — thin PyO3 JSON wrapper over ``cadpeek._rust_core``.
Unified 4-module API: view (`probe`/`inspect`/`query`/`render`), draw (`create`/`edit`/`annotate`),
pdf (`import_pdf`), qa (`measure`/`audit`/`diff`), plus `help`/`dts`/`cad_eval`."""
import json
from pathlib import Path
from typing import Any
from . import _rust_core

__version__: str = _rust_core.version()
version = _rust_core.version
build_id = _rust_core.build_id

def _call_json(fn: Any, *args: Any, **kwargs: Any) -> Any:
    return json.loads(fn(*args, **kwargs))

def _csv_layers(layers: str | list[str] | None) -> str | None:
    return layers if layers is None or isinstance(layers, str) else ",".join(layers)

def _list_layers(layers: str | list[str] | None) -> list[str] | None:  # a list trims like the CSV form (#1303)
    return layers if layers is None else [p.strip() for p in (layers.split(",") if isinstance(layers, str) else layers) if p.strip()]

# `RenderRequest::validate_and_route` texts (`render_file` has no plot input); pinned to Rust by a test (#1303).
_PLOT_NEEDS_PDF, _STB_NEEDS_PLOT = "plot requires full layout PDF output", "stb_layers requires plot"
def _refuse(route: str, **given: bool) -> None:  # set options a route never reads fail, not vanish (#1303)
    if names := [k for k, v in given.items() if v]: raise ValueError(f"InvalidArgs: {route} does not support {', '.join(names)}")
def _eval_result(code: str) -> Any:  # a failed script raises what the bindings raise for its text (#1303)
    if not (out := cad_eval(code)).get("ok"): _rust_core.raise_cad_error(str(out.get("message") or out))
    return out["result"]

def dts() -> str:
    """Return the built-in compiler.d.ts TypeScript API declaration."""
    return str(_rust_core.compiler_dts())

def cad_eval(
    code: str, *, workspace: str | Path | None = None,
    allow_external_xrefs: bool = False, max_instructions: int | None = None,
) -> dict[str, Any]:
    """Execute JavaScript/TypeScript in-process against the pure-Rust CAD kernel."""
    return _call_json(_rust_core.eval_cad_json, code, None if workspace is None else str(workspace), allow_external_xrefs, max_instructions)

def help(topic: str = "") -> str:
    """Return the compact 4-module API index, or slice compiler.d.ts by module/symbol."""
    return str(_eval_result(f"return cad.help({json.dumps(topic)});"))

def clear_doc_cache() -> None:
    """Clear the process-level Rust CAD document cache."""
    _rust_core.clear_cache()

def probe(path: str | Path) -> dict[str, Any]:
    """Probe DWG/DXF version, proxy flags, and file metadata."""
    return _call_json(_rust_core.probe_file, str(path))

def inspect(path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, include_occluded: bool = False) -> dict[str, Any]:
    """Inspect a DWG/DXF/PDF file via the authoritative Rust Scene-IR kernel."""
    return _call_json(_rust_core.inspect_file, str(path), layout=layout, auto_rotate=auto_rotate, include_occluded=include_occluded)

def query(
    path: str | Path, *, layout: str = "auto", bbox: tuple[float, float, float, float] | None = None,
    layers: str | list[str] | None = None, types: list[str] | None = None, block_name: str | None = None,
    instances: bool = False, include_points: bool = False, offset: int = 0, limit: int | None = None,
    auto_rotate: bool = True, include_occluded: bool = False, source: str | None = None,
    count_only: bool = False, group_by: str | None = None, suggest_links: str | None = None,
    dependencies: str | None = None, include_blocks: bool = False, include_properties: bool = False,
) -> dict[str, Any]:
    """Query entity rows/counts/lineage, or ``instances=True`` for INSERT instances (same flag rules as the CLI)."""
    if instances:  # instance rows carry no points and are never filtered by wipeout occlusion
        _refuse("query instances", include_points=include_points, include_occluded=include_occluded)
        types = ["INSERT", *(t.strip() for t in types or [] if t.strip().upper() not in ("", "INSERT"))]
    return _call_json(
        _rust_core.query_file, str(path), layout=layout, bbox=bbox, layers=_list_layers(layers),
        types=types, block_name=block_name, include_points=include_points,
        limit=(500 if instances else 200) if limit is None else limit, auto_rotate=auto_rotate, offset=offset,
        include_occluded=include_occluded, source=source, count_only=count_only, group_by=group_by,
        suggest_links=suggest_links, dependencies=dependencies, include_blocks=include_blocks, include_properties=include_properties,
    )

def measure(
    path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    layers: str | list[str] | None = None, bbox: tuple[float, float, float, float] | None = None,
    loops: bool = False, rooms: bool = False, min_area: float | None = None, include_vertices: bool = True,
    limit: int | None = None, unit: str | None = None, scale: float | None = None,
    include_nonplot_layers: bool = False, gap_tol: float | None = None,
    include_occluded: bool = False, source: str | None = None,
) -> dict[str, Any]:
    """BOM/length/area stats, closed ``loops=True`` or room takeoff ``rooms=True``; loop/room ``limit`` (200), ``min_area`` (0.0): ``None`` = unset."""
    if rooms:  # every set option goes to the kernel, which refuses what room takeoff cannot use (#1303)
        opts = {k: v for k, v in {"layout": layout, "rooms": True, "no_rotate": not auto_rotate, "layers": _list_layers(layers),
                "bbox": None if bbox is None else list(bbox), "unit": unit, "scale": scale, "limit": limit,
                "no_vertices": not include_vertices, "loops": loops, "min_area": min_area, "gap_tol": gap_tol,
                "source": source, "include_hidden": include_nonplot_layers, "include_occluded": include_occluded}.items()
                if v is not None and v is not False}
        return _eval_result(f"return cad.measure({json.dumps(str(path))}, {json.dumps(opts)});")
    if loops:
        if source is not None: raise ValueError("InvalidArgs: source conflicts with loops")
        return _call_json(
            _rust_core.loops_file, str(path), layout=layout, layers=_list_layers(layers), bbox=bbox,
            min_area=0.0 if min_area is None else min_area, include_vertices=include_vertices, limit=200 if limit is None else limit,
            auto_rotate=auto_rotate, unit=unit, scale=scale, include_nonplot_layers=include_nonplot_layers, gap_tol=gap_tol, include_occluded=include_occluded,
        )
    _refuse("measure without loops/rooms", min_area=min_area is not None, include_vertices=not include_vertices, limit=limit is not None)
    return _call_json(
        _rust_core.stats_file, str(path), layout=layout, auto_rotate=auto_rotate,
        layer_filter=_csv_layers(layers), region_bbox=bbox, unit=unit, scale=scale,
        include_nonplot_layers=include_nonplot_layers, gap_tol=gap_tol, include_occluded=include_occluded, source=source,
    )

def render(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None,
    max_px: int | None = None, max_kb: int | None = None, font_path: str | None = None,
    ctb_path: str | None = None, coord_grid: bool = False, plot: bool = False,
    stb_layers: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Render to PNG/JPG, vector PDF (``.pdf``) or SVG (``.svg``); ``None`` = default ``max_px`` (980, SVG 1600) / ``max_kb`` (98, JPEG only)."""
    suffix = Path(out_path).suffix.lower()
    if suffix != ".pdf" and (plot or stb_layers is not None):  # as `RenderRequest::validate_and_route` (#1303)
        raise ValueError("InvalidArgs: " + (_PLOT_NEEDS_PDF if plot else _STB_NEEDS_PLOT))
    if max_kb is not None and suffix in (".pdf", ".svg"):
        # Same rule, text and order as `refuse_unused_max_kb` after route checks (PNG is refused in Rust, #1643).
        raise ValueError(
            f"InvalidArgs: max_kb only applies to JPEG output; {suffix} output does not use it, "
            "so omit max_kb or render a .jpg"
        )
    if suffix == ".pdf":
        _refuse(".pdf render", max_px=max_px is not None)
        return _call_json(
            _rust_core.export_pdf_file, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
            theme=theme, bbox=bbox, font_path=font_path, ctb_path=ctb_path, coord_grid=coord_grid,
            plot=plot, stb_layers=None if stb_layers is None else json.dumps(stb_layers),
        )
    if suffix == ".svg":
        _refuse(".svg render", font_path=font_path is not None, coord_grid=coord_grid)
        return _call_json(
            _rust_core.export_svg_json, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
            theme=theme, bbox=bbox, max_px=1600 if max_px is None else max_px, ctb_path=ctb_path,
        )
    return _call_json(
        _rust_core.render_file, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, max_px=980 if max_px is None else max_px, max_kb=max_kb,
        font_path=font_path, ctb_path=ctb_path, coord_grid=coord_grid,
    )

def audit(path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, gap_tol: float | None = None, spec: bool = False) -> dict[str, Any]:
    """Audit drawing health. Set spec=True to include the DXF/DWG specification report."""
    return _call_json(_rust_core.audit_file, str(path), layout=layout, auto_rotate=auto_rotate, gap_tol=gap_tol, spec=spec)

def diff(
    path_a: str | Path, path_b: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    tol: float | None = None, redline_pdf: str | None = None, redline_jpg: str | None = None, auto_align: bool = False,
) -> dict[str, Any]:
    """Diff two DWG/DXF drawings semantically and geometrically."""
    return _call_json(
        _rust_core.diff_files, str(path_a), str(path_b), layout=layout, auto_rotate=auto_rotate,
        tol=tol, redline_pdf=redline_pdf, redline_jpg=redline_jpg, auto_align=auto_align,
    )

def create(spec: dict[str, Any], out_path: str | Path) -> dict[str, Any]:
    """Create a new editable Model-space DWG/DXF from an inline drawing specification."""
    return _call_json(_rust_core.create_drawing_json, json.dumps(spec, allow_nan=False), str(out_path))

def edit(path: str | Path, spec: dict[str, Any], out_path: str | Path) -> dict[str, Any]:
    """Apply one versioned Model-space transaction (pass strict=True for lossless refusal)."""
    return _call_json(_rust_core.edit_drawing_json, str(path), json.dumps(spec, allow_nan=False), str(out_path))

def annotate(
    input_path: str | Path, out_path: str | Path, *, notes: list[dict[str, Any]] | None = None,
    include_audit_anomalies: bool = False, layer_name: str | None = None, layout: str = "auto",
    auto_rotate: bool = True, allow_lossy_dwg: bool = True, strict_lossless: bool = False,
) -> dict[str, Any]:
    """Write revision clouds and text annotations into a new DWG/DXF copy."""
    return _call_json(
        _rust_core.annotate_review_dxf_json, str(input_path), str(out_path),
        notes_json=json.dumps(notes or [], ensure_ascii=False), include_audit_anomalies=include_audit_anomalies,
        layer_name=layer_name, layout=layout, auto_rotate=auto_rotate,
        allow_lossy_dwg=allow_lossy_dwg, strict_lossless=strict_lossless,
    )

def import_pdf(pdf_path: str | Path, out_path: str | Path, **opts: Any) -> dict[str, Any]:
    """Materialize one vector PDF page into DWG/DXF (defaults: mode='recover', useSourceIdentity=True)."""
    return _eval_result(f"return cad.importPdf({json.dumps(str(pdf_path))}, {json.dumps(str(out_path))}, {json.dumps(opts)});")

__all__ = [
    "__version__", "_rust_core", "annotate", "audit", "build_id", "cad_eval", "clear_doc_cache", "create", "diff", "dts",
    "edit", "help", "import_pdf", "inspect", "measure", "probe", "query", "render", "version",
]
