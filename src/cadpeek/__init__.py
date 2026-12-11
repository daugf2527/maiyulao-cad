"""卖鱼佬看图王 (Maiyulao CAD) — thin PyO3 JSON wrapper over ``cadpeek._rust_core``."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from . import _rust_core

__version__: str = _rust_core.version()


def _call_json(fn: Any, *args: Any, **kwargs: Any) -> Any:
    return json.loads(fn(*args, **kwargs))


def version() -> str:
    """Return the native Rust engine version string."""
    return _rust_core.version()


def build_id() -> str:
    """Return the deterministic `<git_head_12>-<src_sha256_16>` build identifier."""
    return _rust_core.build_id()


def clear_doc_cache() -> None:
    """Clear the process-level Rust CAD document cache."""
    _rust_core.clear_cache()


def probe_drawing(path: str | Path) -> dict[str, Any]:
    """Probe DWG/DXF version, proxy flags, and file metadata."""
    return _call_json(_rust_core.probe_file, str(path))


def inspect_cad(
    path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, include_occluded: bool = False,
) -> dict[str, Any]:
    """Inspect a DWG/DXF file via the authoritative Rust Scene-IR kernel."""
    return _call_json(
        _rust_core.inspect_file, str(path), layout=layout, auto_rotate=auto_rotate, include_occluded=include_occluded,
    )


def query_entities(
    path: str | Path, *, layout: str = "auto", bbox: tuple[float, float, float, float] | None = None,
    layers: list[str] | None = None, types: list[str] | None = None, block_name: str | None = None,
    include_points: bool = False, offset: int = 0, limit: int = 200, auto_rotate: bool = True,
    include_occluded: bool = False,
) -> dict[str, Any]:
    """Query exact entity coordinates, handles, and properties within a CAD file."""
    return _call_json(
        _rust_core.query_file, str(path), layout=layout, bbox=bbox, layers=layers,
        types=types, block_name=block_name, include_points=include_points, limit=limit,
        auto_rotate=auto_rotate, offset=offset, include_occluded=include_occluded,
    )


def block_instances(
    path: str | Path, *, layout: str = "auto", block_filter: str | None = None,
    bbox: tuple[float, float, float, float] | None = None, layer_filter: str | None = None,
    offset: int = 0, limit: int = 500, auto_rotate: bool = True,
) -> dict[str, Any]:
    """List INSERT block instances with world bbox and decoded attributes."""
    return _call_json(
        _rust_core.block_instances_file, str(path), layout=layout, block_filter=block_filter,
        bbox=bbox, layer_filter=layer_filter, limit=limit, auto_rotate=auto_rotate, offset=offset,
    )


def extract_loops(
    path: str | Path, *, layout: str = "auto", layers: list[str] | None = None,
    bbox: tuple[float, float, float, float] | None = None, min_area: float = 0.0,
    include_vertices: bool = True, limit: int = 200, auto_rotate: bool = True,
    unit: str | None = None, scale: float | None = None, include_nonplot_layers: bool = False,
    gap_tol: float | None = None, include_occluded: bool = False,
) -> dict[str, Any]:
    """Extract deterministic closed contours and overlay net areas."""
    return _call_json(
        _rust_core.loops_file, str(path), layout=layout, layers=layers, bbox=bbox,
        min_area=min_area, include_vertices=include_vertices, limit=limit,
        auto_rotate=auto_rotate, unit=unit, scale=scale, include_nonplot_layers=include_nonplot_layers,
        gap_tol=gap_tol, include_occluded=include_occluded,
    )


def stats_drawing(
    path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    layer_filter: str | None = None, region_bbox: tuple[float, float, float, float] | None = None,
    unit: str | None = None, scale: float | None = None, include_nonplot_layers: bool = False,
    gap_tol: float | None = None, include_occluded: bool = False,
) -> dict[str, Any]:
    """Compute entity, polyline length, block, and closed-area statistics."""
    return _call_json(
        _rust_core.stats_file, str(path), layout=layout, auto_rotate=auto_rotate,
        layer_filter=layer_filter, region_bbox=region_bbox, unit=unit, scale=scale,
        include_nonplot_layers=include_nonplot_layers, gap_tol=gap_tol, include_occluded=include_occluded,
    )


def crop_cad(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None,
    max_px: int = 980, max_kb: int = 98, font_path: str | None = None,
    ctb_path: str | None = None, coord_grid: bool = False,
) -> dict[str, Any]:
    """Render a full drawing or cropped bbox to PNG/JPG."""
    return _call_json(
        _rust_core.render_file, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, max_px=max_px, max_kb=max_kb,
        font_path=font_path, ctb_path=ctb_path, coord_grid=coord_grid,
    )


def export_pdf(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None,
    font_path: str | None = None, ctb_path: str | None = None, coord_grid: bool = False,
) -> dict[str, Any]:
    """Export drawing to multi-layer vector PDF."""
    return _call_json(
        _rust_core.export_pdf_file, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, font_path=font_path, ctb_path=ctb_path, coord_grid=coord_grid,
    )


def export_svg(
    path: str | Path, out_path: str | Path, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", bbox: tuple[float, float, float, float] | None = None,
    max_px: int = 1600, ctb_path: str | None = None,
) -> dict[str, Any]:
    """Export drawing to SVG."""
    return _call_json(
        _rust_core.export_svg_json, str(path), str(out_path), layout=layout, auto_rotate=auto_rotate,
        theme=theme, bbox=bbox, max_px=max_px, ctb_path=ctb_path,
    )


def audit_drawing(
    path: str | Path, *, layout: str = "auto", auto_rotate: bool = True, gap_tol: float | None = None
) -> dict[str, Any]:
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


def annotate_drawing(
    input_path: str | Path, out_path: str | Path, *, notes: list[dict[str, Any]] | None = None,
    include_audit_anomalies: bool = False, layer_name: str | None = None,
    layout: str = "auto", auto_rotate: bool = True,
) -> dict[str, Any]:
    """Write revision clouds and text annotations into a new DWG/DXF copy."""
    return _call_json(
        _rust_core.annotate_review_dxf_json, str(input_path), str(out_path),
        notes_json=json.dumps(notes or [], ensure_ascii=False),
        include_audit_anomalies=include_audit_anomalies, layer_name=layer_name,
        layout=layout, auto_rotate=auto_rotate,
    )


__all__ = [
    "__version__", "_rust_core", "annotate_drawing", "audit_drawing", "block_instances",
    "clear_doc_cache", "crop_cad", "diff_drawings", "export_pdf", "export_svg",
    "extract_loops", "inspect_cad", "probe_drawing", "query_entities", "stats_drawing", "version",
]
