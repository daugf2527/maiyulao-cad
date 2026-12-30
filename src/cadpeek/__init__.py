"""卖鱼佬看图王 (Maiyulao CAD) — thin PyO3 JSON wrapper over ``cadpeek._rust_core``."""

import json
from pathlib import Path
from typing import Any

from . import _rust_core

__version__: str = _rust_core.version()
version = _rust_core.version
build_id = _rust_core.build_id


def _call_json(fn: Any, *args: Any, **kwargs: Any) -> Any:
    return json.loads(fn(*args, **kwargs))

def dts() -> str:
    """Return the built-in compiler.d.ts TypeScript API declaration."""
    return str(_rust_core.compiler_dts())

def eval_cad(code: str, *, workspace: str | Path | None = None, allow_external_xrefs: bool = False, max_instructions: int | None = None) -> dict[str, Any]:
    """Execute JavaScript/TypeScript in-process against the full v13 pure-Rust CAD kernel."""
    return _call_json(_rust_core.eval_cad_json, code, None if workspace is None else str(workspace), allow_external_xrefs, max_instructions)

cad_eval = eval_cad

def import_pdf(pdf_path: str | Path, out_path: str | Path, **opts: Any) -> dict[str, Any]:
    """Materialize a vector PDF page into DWG/DXF via the embedded v13 kernel."""
    return eval_cad(f"return cad.importPdf({json.dumps(str(pdf_path))}, {json.dumps(str(out_path))}, {json.dumps(opts)});")["result"]

def measure_rooms(path: str | Path, **opts: Any) -> dict[str, Any]:
    """Extract enclosed room candidates and schedule reconciliation via the v13 kernel."""
    return eval_cad(f"return cad.measure({json.dumps(str(path))}, {json.dumps({**opts, 'rooms': True})});")["result"]

def clear_doc_cache() -> None:
    """Clear the process-level Rust CAD document cache."""
    _rust_core.clear_cache()

def probe_drawing(path: str | Path) -> dict[str, Any]:
    """Probe DWG/DXF version, proxy flags, and file metadata."""
    return _call_json(_rust_core.probe_file, str(path))

def inspect_cad(path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, include_occluded: bool = False) -> dict[str, Any]:
    """Inspect a DWG/DXF/PDF file via the authoritative Rust Scene-IR kernel."""
    return _call_json(_rust_core.inspect_file, str(path), layout=layout, auto_rotate=auto_rotate, include_occluded=include_occluded)

def query_entities(
    path: str | Path, *, layout: str = "auto", bbox: tuple[float, float, float, float] | None = None,
    layers: list[str] | None = None, types: list[str] | None = None, block_name: str | None = None,
    include_points: bool = False, offset: int = 0, limit: int = 200, auto_rotate: bool = True,
    include_occluded: bool = False, source: str | None = None, count_only: bool = False,
    group_by: str | None = None, suggest_links: str | None = None, dependencies: str | None = None,
    include_blocks: bool = False, include_properties: bool = False,
) -> dict[str, Any]:
    """Query rows, counts, lineage or dependencies."""
    return _call_json(
        _rust_core.query_file, str(path), layout=layout, bbox=bbox, layers=layers, types=types,
        block_name=block_name, include_points=include_points, limit=limit, auto_rotate=auto_rotate,
        offset=offset, include_occluded=include_occluded, source=source, count_only=count_only,
        group_by=group_by, suggest_links=suggest_links, dependencies=dependencies,
        include_blocks=include_blocks, include_properties=include_properties,
    )

def block_instances(
    path: str | Path, *, layout: str = "auto", block_filter: str | None = None,
    bbox: tuple[float, float, float, float] | None = None, layer_filter: str | None = None,
    offset: int = 0, limit: int = 500, auto_rotate: bool = True,
) -> dict[str, Any]:
    """List INSERT block instances with world bbox and decoded attributes.

    layer_filter is a comma-separated, case-insensitive layer list (same as CLI --layer).
    """
    return _call_json(
        _rust_core.block_instances_file, str(path), layout=layout, block_filter=block_filter,
        bbox=bbox, layer_filter=layer_filter, limit=limit, auto_rotate=auto_rotate, offset=offset,
    )

def extract_loops(
    path: str | Path, *, layout: str = "auto", layers: list[str] | None = None,
    bbox: tuple[float, float, float, float] | None = None, min_area: float = 0.0,
    include_vertices: bool = True, limit: int = 200, auto_rotate: bool = True, unit: str | None = None,
    scale: float | None = None, include_nonplot_layers: bool = False, gap_tol: float | None = None,
    include_occluded: bool = False,
) -> dict[str, Any]:
    """Extract deterministic closed contours and overlay net areas."""
    return _call_json(
        _rust_core.loops_file, str(path), layout=layout, layers=layers, bbox=bbox, min_area=min_area,
        include_vertices=include_vertices, limit=limit, auto_rotate=auto_rotate, unit=unit, scale=scale,
        include_nonplot_layers=include_nonplot_layers, gap_tol=gap_tol, include_occluded=include_occluded,
    )

def stats_drawing(
    path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, layer_filter: str | None = None,
    region_bbox: tuple[float, float, float, float] | None = None, unit: str | None = None,
    scale: float | None = None, include_nonplot_layers: bool = False, gap_tol: float | None = None,
    include_occluded: bool = False, source: str | None = None,
) -> dict[str, Any]:
    """Compute drawing statistics or measure an exact source_ref from query_entities."""
    return _call_json(
        _rust_core.stats_file, str(path), layout=layout, auto_rotate=auto_rotate,
        layer_filter=layer_filter, region_bbox=region_bbox, unit=unit, scale=scale,
        include_nonplot_layers=include_nonplot_layers, gap_tol=gap_tol, include_occluded=include_occluded, source=source,
    )

def crop_cad(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None, max_px: int = 980,
    max_kb: int = 98, font_path: str | None = None, ctb_path: str | None = None, coord_grid: bool = False,
) -> dict[str, Any]:
    """Render a full drawing or cropped bbox to PNG/JPG."""
    return _call_json(
        _rust_core.render_file, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, max_px=max_px, max_kb=max_kb, font_path=font_path, ctb_path=ctb_path, coord_grid=coord_grid,
    )

def export_pdf(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None, font_path: str | None = None,
    ctb_path: str | None = None, coord_grid: bool = False, plot: bool = False, stb_layers: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Export a vector PDF, optionally at native paper size."""
    return _call_json(
        _rust_core.export_pdf_file, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, font_path=font_path, ctb_path=ctb_path, coord_grid=coord_grid,
        plot=plot, stb_layers=None if stb_layers is None else json.dumps(stb_layers),
    )

def export_svg(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None, max_px: int = 1600, ctb_path: str | None = None,
) -> dict[str, Any]:
    """Export drawing to SVG."""
    return _call_json(
        _rust_core.export_svg_json, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, max_px=max_px, ctb_path=ctb_path,
    )

def audit_drawing(path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, gap_tol: float | None = None) -> dict[str, Any]:
    """Audit dimension overrides, closed loops, and leader bindings."""
    return _call_json(_rust_core.audit_file, str(path), layout=layout, auto_rotate=auto_rotate, gap_tol=gap_tol)

def diff_drawings(
    path_a: str | Path, path_b: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    tol: float | None = None, redline_pdf: str | None = None, redline_jpg: str | None = None, auto_align: bool = False,
) -> dict[str, Any]:
    """Diff two DWG/DXF drawings semantically and geometrically."""
    return _call_json(
        _rust_core.diff_files, str(path_a), str(path_b), layout=layout, auto_rotate=auto_rotate,
        tol=tol, redline_pdf=redline_pdf, redline_jpg=redline_jpg, auto_align=auto_align,
    )

def create_drawing(spec: dict[str, Any], out_path: str | Path) -> dict[str, Any]:
    """Create a new editable Model-space DWG/DXF from an inline drawing specification."""
    return _call_json(_rust_core.create_drawing_json, json.dumps(spec, allow_nan=False), str(out_path))

def edit_drawing(path: str | Path, spec: dict[str, Any], out_path: str | Path) -> dict[str, Any]:
    """Apply one versioned Model-space transaction (non-strict fallback by default; pass strict=True to enforce lossless refusal)."""
    return _call_json(_rust_core.edit_drawing_json, str(path), json.dumps(spec, allow_nan=False), str(out_path))

def annotate_drawing(
    input_path: str | Path, out_path: str | Path, *, notes: list[dict[str, Any]] | None = None,
    include_audit_anomalies: bool = False, layer_name: str | None = None, layout: str = "auto",
    auto_rotate: bool = True, allow_lossy_dwg: bool = True, strict_lossless: bool = False,
) -> dict[str, Any]:
    """Write revision clouds and text annotations into a new DWG/DXF copy (non-strict by default)."""
    return _call_json(
        _rust_core.annotate_review_dxf_json, str(input_path), str(out_path),
        notes_json=json.dumps(notes or [], ensure_ascii=False), include_audit_anomalies=include_audit_anomalies,
        layer_name=layer_name, layout=layout, auto_rotate=auto_rotate,
        allow_lossy_dwg=allow_lossy_dwg, strict_lossless=strict_lossless,
    )

__all__ = [
    "__version__", "_rust_core", "annotate_drawing", "audit_drawing", "block_instances", "cad_eval",
    "clear_doc_cache", "create_drawing", "crop_cad", "diff_drawings", "dts", "edit_drawing", "eval_cad",
    "export_pdf", "export_svg", "extract_loops", "import_pdf", "inspect_cad", "measure_rooms",
    "probe_drawing", "query_entities", "stats_drawing", "version",
]
