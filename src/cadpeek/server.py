# -*- coding: utf-8 -*-
"""Process-isolated FastAPI service for headless CAD inspection, query, cropping & PDF/SVG export."""

from __future__ import annotations

import argparse
import asyncio
import base64
import contextlib
import io
import json
import multiprocessing
import os
import sys
import tempfile
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
from typing import Any

from . import __version__
from .config import get_cache_dir
from .core import (
    annotate_drawing,
    audit_drawing,
    compute_health,
    crop_cad,
    diff_drawings,
    doctor,
    export_pdf,
    export_svg,
    extract_loops,
    inspect_cad,
    list_block_instances,
    query_entities,
    search_cad,
    stats_drawing,
)
from .renderer import _normalize_norm_coords, norm_to_world, world_to_norm

try:
    from fastapi import FastAPI, HTTPException, Request
    from fastapi.responses import Response, StreamingResponse
except ImportError as exc:  # pragma: no cover - optional [server] extra
    FastAPI = None  # type: ignore[assignment]
    HTTPException = None  # type: ignore[assignment]
    Request = None  # type: ignore[assignment]
    Response = None  # type: ignore[assignment]
    StreamingResponse = None  # type: ignore[assignment]
    _SERVER_IMPORT_ERROR: ImportError | None = exc
else:
    _SERVER_IMPORT_ERROR = None


def _require_server_deps() -> None:
    if _SERVER_IMPORT_ERROR is not None or FastAPI is None:
        raise ImportError(
            "FastAPI server support requires optional [server] dependencies. "
            "Install with: pip install 'maiyulao-cad[server]'"
        ) from _SERVER_IMPORT_ERROR


def _apply_worker_limits() -> None:
    """Apply optional RLIMIT_AS memory cap inside Linux worker processes."""
    if not sys.platform.startswith("linux"):
        return
    raw = os.environ.get("CADPEEK_WORKER_MEM_GB", "").strip()
    if not raw:
        return
    try:
        gb = float(raw)
    except ValueError:
        return
    if gb <= 0:
        return
    try:
        import resource

        limit_bytes = int(gb * (1024**3))
        _, hard = resource.getrlimit(resource.RLIMIT_AS)
        if hard != resource.RLIM_INFINITY:
            limit_bytes = min(limit_bytes, hard)
        resource.setrlimit(resource.RLIMIT_AS, (limit_bytes, hard))
    except (ImportError, OSError, ValueError):
        pass


def _worker_inspect(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    payload = inspect_cad(file_path, **kwargs)
    pjpg = payload.get("preview_jpg")
    if pjpg and Path(pjpg).is_file():
        payload["preview_base64"] = base64.b64encode(Path(pjpg).read_bytes()).decode("ascii")
    return payload


def _worker_search(file_path: str, pattern: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return search_cad(file_path, pattern, **kwargs)


def _worker_crop(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    cache_dir = Path(kwargs["cache_dir"])
    info = inspect_cad(
        file_path,
        layout=kwargs.get("layout", "auto"),
        auto_rotate=kwargs.get("auto_rotate", True),
        no_preview=True,
        cache_dir=cache_dir,
    )
    view_bbox = info["geometry"]["bbox"]
    norm_bbox = kwargs.get("norm_bbox")
    bbox = kwargs.get("bbox")
    if norm_bbox is not None:
        if not view_bbox:
            raise ValueError("Cannot resolve norm_bbox: drawing has empty bounding box")
        world_bbox = list(norm_to_world(tuple(norm_bbox), view_bbox))
        eff_norm = list(_normalize_norm_coords(norm_bbox))
    else:
        world_bbox = list(bbox)
        eff_norm = list(world_to_norm(tuple(world_bbox), view_bbox)) if view_bbox else None

    with tempfile.NamedTemporaryFile(suffix=".jpg", delete=False) as tf:
        tmp_jpg = Path(tf.name)
    try:
        out_p = crop_cad(file_path, out=tmp_jpg, **kwargs)
        jpg_bytes = out_p.read_bytes()
    finally:
        tmp_jpg.unlink(missing_ok=True)

    return {
        "world_bbox": world_bbox,
        "norm_bbox": eff_norm,
        "view_bbox": view_bbox,
        "norm_coord_convention": "0..1 top-left",
        "mime_type": "image/jpeg",
        "image_bytes": jpg_bytes,
    }


def _worker_pdf(file_path: str, kwargs: dict[str, Any]) -> bytes:
    _apply_worker_limits()
    with tempfile.NamedTemporaryFile(suffix=".pdf", delete=False) as tf:
        tmp_pdf = Path(tf.name)
    try:
        out_p = export_pdf(file_path, out=tmp_pdf, **kwargs)
        return out_p.read_bytes()
    finally:
        tmp_pdf.unlink(missing_ok=True)


def _worker_svg(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    with tempfile.NamedTemporaryFile(suffix=".svg", delete=False) as tf:
        tmp_svg = Path(tf.name)
    try:
        res = export_svg(file_path, out=tmp_svg, **kwargs)
        res["svg_text"] = tmp_svg.read_text(encoding="utf-8", errors="replace") if tmp_svg.is_file() else ""
        return res
    finally:
        tmp_svg.unlink(missing_ok=True)


def _worker_audit(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return audit_drawing(file_path, **kwargs)


def _worker_stats(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return stats_drawing(file_path, **kwargs)


def _worker_query(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return query_entities(file_path, **kwargs)


def _worker_block_instances(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return list_block_instances(file_path, **kwargs)


def _worker_loops(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return extract_loops(file_path, **kwargs)


def _worker_health(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    return compute_health(file_path, **kwargs)


def _worker_annotate(file_path: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    with tempfile.NamedTemporaryFile(suffix=".dxf", delete=False) as tf:
        tmp_dxf = Path(tf.name)
    try:
        res = annotate_drawing(file_path, tmp_dxf, **kwargs)
        if tmp_dxf.is_file():
            res["dxf_base64"] = base64.b64encode(tmp_dxf.read_bytes()).decode("ascii")
        return res
    finally:
        tmp_dxf.unlink(missing_ok=True)


def _worker_diff(file_old: str, file_new: str, kwargs: dict[str, Any]) -> dict[str, Any]:
    _apply_worker_limits()
    render_redline = bool(kwargs.pop("render_redline", True))
    include_pdf = bool(kwargs.pop("include_pdf", False))
    include_dxf = bool(kwargs.pop("include_dxf", False))
    tmp_jpg: Path | None = None
    tmp_pdf: Path | None = None
    tmp_dxf: Path | None = None
    if render_redline:
        with tempfile.NamedTemporaryFile(suffix=".jpg", delete=False) as tfj:
            tmp_jpg = Path(tfj.name)
    if include_pdf:
        with tempfile.NamedTemporaryFile(suffix=".pdf", delete=False) as tfp:
            tmp_pdf = Path(tfp.name)
    if include_dxf:
        with tempfile.NamedTemporaryFile(suffix=".dxf", delete=False) as tfd:
            tmp_dxf = Path(tfd.name)
    try:
        res = diff_drawings(
            file_old,
            file_new,
            out_dxf=tmp_dxf,
            out_pdf=tmp_pdf,
            out_jpg=tmp_jpg,
            **kwargs,
        )
        if tmp_jpg is not None and tmp_jpg.is_file():
            res["redline_jpg_base64"] = base64.b64encode(tmp_jpg.read_bytes()).decode("ascii")
            res["redline_jpg"] = None
        if tmp_pdf is not None and tmp_pdf.is_file():
            res["redline_pdf_base64"] = base64.b64encode(tmp_pdf.read_bytes()).decode("ascii")
            res["redline_pdf"] = None
        if tmp_dxf is not None and tmp_dxf.is_file():
            res["redline_dxf_base64"] = base64.b64encode(tmp_dxf.read_bytes()).decode("ascii")
            res["redline_dxf"] = None
        return res
    finally:
        if tmp_jpg is not None:
            tmp_jpg.unlink(missing_ok=True)
        if tmp_pdf is not None:
            tmp_pdf.unlink(missing_ok=True)
        if tmp_dxf is not None:
            tmp_dxf.unlink(missing_ok=True)


def _as_bool(val: Any, default: bool = False) -> bool:
    if val is None:
        return default
    if isinstance(val, bool):
        return val
    return str(val).strip().lower() in ("1", "true", "yes", "on")


def _parse_box4(raw: Any, name: str) -> list[float] | None:
    if raw is None or raw == "":
        return None
    if isinstance(raw, (list, tuple)):
        vals = [float(v) for v in raw]
    else:
        vals = [float(v.strip()) for v in str(raw).split(",") if v.strip()]
    if len(vals) != 4:
        raise HTTPException(status_code=400, detail=f"'{name}' must contain exactly 4 numbers")
    return vals


def _parse_str_list(raw: Any) -> list[str] | None:
    if raw is None or raw == "":
        return None
    if isinstance(raw, (list, tuple)):
        vals = [str(v).strip() for v in raw if str(v).strip()]
        return vals or None
    vals = [v.strip() for v in str(raw).split(",") if v.strip()]
    return vals or None


def _worker_timeout() -> float:
    raw = os.environ.get("CADPEEK_WORKER_TIMEOUT", "120").strip()
    try:
        return max(1.0, float(raw))
    except ValueError:
        return 120.0


def _worker_count() -> int:
    raw = os.environ.get("CADPEEK_WORKERS", "2").strip()
    try:
        return max(1, int(raw))
    except ValueError:
        return 2


async def _parse_request_fields(request: Any) -> tuple[dict[str, Any], dict[str, Any]]:
    """Extract scalar fields and uploaded file objects keyed by form field name."""
    ctype = request.headers.get("content-type", "").lower()
    fields: dict[str, Any] = dict(request.query_params)
    uploads: dict[str, Any] = {}

    if "application/json" in ctype:
        body = await request.json()
        if isinstance(body, dict):
            fields.update(body)
    elif "multipart/form-data" in ctype or "application/x-www-form-urlencoded" in ctype:
        form = await request.form()
        for k, v in form.multi_items():
            if hasattr(v, "read"):
                uploads[k] = v
            else:
                fields[k] = v
    return fields, uploads


async def _materialize_upload_or_path(
    upload: Any,
    local_path: Any,
    tmp_dir: Path,
    prefix: str = "",
    missing_detail: str = "Missing CAD 'file' upload or 'path'",
) -> tuple[str, str]:
    if upload is not None:
        raw_name = Path(getattr(upload, "filename", None) or "upload.dxf").name
        ext = Path(raw_name).suffix.lower()
        if ext not in (".dwg", ".dxf"):
            raise HTTPException(status_code=400, detail=f"Unsupported file extension '{ext}'; expected .dwg or .dxf")
        dst = tmp_dir / f"{prefix}{raw_name}"
        data = await upload.read()
        if not data:
            raise HTTPException(status_code=400, detail="Uploaded file is empty")
        dst.write_bytes(data)
        return str(dst), Path(raw_name).stem

    if local_path:
        if os.environ.get("CADPEEK_ALLOW_LOCAL_PATHS", "").strip().lower() not in ("1", "true", "yes"):
            raise HTTPException(
                status_code=403,
                detail="Local file paths are disabled; upload file or set CADPEEK_ALLOW_LOCAL_PATHS=1",
            )
        p = Path(str(local_path)).expanduser().resolve()
        if not p.is_file():
            raise HTTPException(status_code=404, detail=f"File not found: {p}")
        return str(p), p.stem

    raise HTTPException(status_code=400, detail=missing_detail)


async def _extract_input(request: Any, tmp_dir: Path) -> tuple[str, str, dict[str, Any]]:
    """Parse multipart upload, form data, JSON body, or local path into (file_path, stem, params)."""
    fields, uploads = await _parse_request_fields(request)
    upload = uploads.get("file") or (next(iter(uploads.values())) if uploads else None)
    fpath, stem = await _materialize_upload_or_path(upload, fields.get("path"), tmp_dir)
    return fpath, stem, fields


async def _extract_diff_inputs(request: Any, tmp_dir: Path) -> tuple[str, str, dict[str, Any]]:
    """Parse two-file multipart uploads (file_old, file_new) or local paths (path_old, path_new)."""
    fields, uploads = await _parse_request_fields(request)
    up_old = uploads.get("file_old") or uploads.get("old")
    up_new = uploads.get("file_new") or uploads.get("new")
    f_old, _ = await _materialize_upload_or_path(
        up_old, fields.get("path_old"), tmp_dir, prefix="old_",
        missing_detail="Missing 'file_old' upload or 'path_old'",
    )
    f_new, _ = await _materialize_upload_or_path(
        up_new, fields.get("path_new"), tmp_dir, prefix="new_",
        missing_detail="Missing 'file_new' upload or 'path_new'",
    )
    return f_old, f_new, fields


def create_app() -> Any:
    """Build and return the process-isolated cadpeek FastAPI application."""
    _require_server_deps()

    @contextlib.asynccontextmanager
    async def lifespan(app_inst: Any):
        ctx = multiprocessing.get_context("spawn")
        app_inst.state.executor = ProcessPoolExecutor(max_workers=_worker_count(), mp_context=ctx)
        try:
            yield
        finally:
            app_inst.state.executor.shutdown(wait=True)

    app = FastAPI(title="maiyulao-cad", version=__version__, lifespan=lifespan)

    def _get_executor() -> ProcessPoolExecutor:
        ex = getattr(app.state, "executor", None)
        if ex is None:
            ctx = multiprocessing.get_context("spawn")
            ex = ProcessPoolExecutor(max_workers=_worker_count(), mp_context=ctx)
            app.state.executor = ex
        return ex

    async def _run_in_worker(fn, *args):
        loop = asyncio.get_running_loop()
        try:
            return await asyncio.wait_for(
                loop.run_in_executor(_get_executor(), fn, *args),
                timeout=_worker_timeout(),
            )
        except asyncio.TimeoutError as exc:
            raise HTTPException(status_code=504, detail="CAD worker timed out") from exc
        except HTTPException:
            raise
        except FileNotFoundError as exc:
            raise HTTPException(status_code=404, detail=str(exc)) from exc
        except ValueError as exc:
            raise HTTPException(status_code=400, detail=str(exc)) from exc
        except Exception as exc:
            raise HTTPException(status_code=500, detail=str(exc)) from exc

    @app.get("/health")
    async def health() -> dict[str, Any]:
        return doctor()

    @app.post("/v1/inspect")
    async def v1_inspect(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "no_preview": _as_bool(p.get("no_preview"), False),
                "theme": str(p.get("theme", "color")),
                "engine": str(p.get("engine", "auto")),
                "full_hatch": _as_bool(p.get("full_hatch"), False),
                "max_px": int(p.get("max_px", 980)),
                "use_cache": _as_bool(p.get("use_cache"), True),
                "grid": _as_bool(p.get("grid"), False),
                "ctb": p.get("ctb"),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_inspect, fpath, kwargs)

    @app.post("/v1/search")
    async def v1_search(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            pattern = str(p.get("pattern", "")).strip()
            if not pattern:
                raise HTTPException(status_code=400, detail="Missing 'pattern'")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "context": float(p.get("context", p.get("pad", 60.0))),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_search, fpath, pattern, kwargs)

    @app.post("/v1/crop")
    async def v1_crop(request: Request):
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            bbox = _parse_box4(p.get("bbox"), "bbox")
            norm_bbox = _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox")
            if bbox is None and norm_bbox is None:
                raise HTTPException(status_code=400, detail="Either 'bbox' or 'norm_bbox' is required")
            kwargs = {
                "bbox": bbox,
                "norm_bbox": norm_bbox,
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "theme": str(p.get("theme", "color")),
                "engine": str(p.get("engine", "auto")),
                "full_hatch": _as_bool(p.get("full_hatch"), False),
                "max_px": int(p.get("max_px", 1200)),
                "max_kb": int(p.get("max_kb", 150)),
                "grid": _as_bool(p.get("grid"), False),
                "ctb": p.get("ctb"),
                "cache_dir": get_cache_dir(),
            }
            res = await _run_in_worker(_worker_crop, fpath, kwargs)
            img_bytes = res.pop("image_bytes")
            if str(p.get("response_format", "json")).lower() in ("jpeg", "image"):
                return Response(content=img_bytes, media_type="image/jpeg")
            res["image_base64"] = base64.b64encode(img_bytes).decode("ascii")
            return res

    @app.post("/v1/pdf")
    async def v1_pdf(request: Request):
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, stem, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "theme": str(p.get("theme", "color")),
                "engine": str(p.get("engine", "auto")),
                "full_hatch": _as_bool(p.get("full_hatch"), False),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "coord_grid": _as_bool(p.get("grid"), False),
                "ctb": p.get("ctb"),
                "cache_dir": get_cache_dir(),
            }
            pdf_bytes = await _run_in_worker(_worker_pdf, fpath, kwargs)
            return StreamingResponse(
                io.BytesIO(pdf_bytes),
                media_type="application/pdf",
                headers={"Content-Disposition": f'attachment; filename="{stem}.pdf"'},
            )

    @app.post("/v1/svg")
    async def v1_svg(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "theme": str(p.get("theme", "color")),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "max_px": int(p.get("max_px", 1600)),
                "ctb": p.get("ctb"),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_svg, fpath, kwargs)

    @app.post("/v1/audit")
    async def v1_audit(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            sr = p.get("search_radius")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "tol_ratio": float(p.get("tol_ratio", 0.05)),
                "search_radius": float(sr) if sr not in (None, "") else None,
                "gap_tol": float(p.get("gap_tol", 0.5)),
                "layer_filter": p.get("layer_filter") or p.get("layer") or None,
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_audit, fpath, kwargs)

    @app.post("/v1/stats")
    async def v1_stats(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            region_bbox = _parse_box4(p.get("region_bbox") or p.get("bbox"), "region_bbox")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "layer_filter": p.get("layer_filter") or p.get("layer") or None,
                "region_bbox": region_bbox,
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_stats, fpath, kwargs)

    @app.post("/v1/query")
    async def v1_query(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "layers": _parse_str_list(p.get("layers")),
                "etypes": _parse_str_list(p.get("etypes")),
                "block_name": p.get("block_name") or None,
                "include_points": _as_bool(p.get("include_points"), False),
                "limit": int(p.get("limit", 500)),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_query, fpath, kwargs)

    @app.post("/v1/block-instances")
    async def v1_block_instances(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "block_filter": p.get("block_filter") or None,
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "layer_filter": p.get("layer_filter") or p.get("layer") or None,
                "limit": int(p.get("limit", 500)),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_block_instances, fpath, kwargs)

    @app.post("/v1/loops")
    async def v1_loops(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "layers": _parse_str_list(p.get("layers")),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "min_area": float(p.get("min_area", 0.0)),
                "include_vertices": _as_bool(p.get("include_vertices"), False),
                "limit": int(p.get("limit", 200)),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_loops, fpath, kwargs)

    @app.post("/v1/health")
    async def v1_health(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
            }
            return await _run_in_worker(_worker_health, fpath, kwargs)

    @app.post("/v1/annotate")
    async def v1_annotate(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p = await _extract_input(request, Path(td))
            raw_notes = p.get("notes")
            notes = json.loads(raw_notes) if isinstance(raw_notes, str) else raw_notes
            kwargs = {
                "notes": notes,
                "include_audit": _as_bool(p.get("include_audit"), False),
                "layer": p.get("layer") or None,
            }
            return await _run_in_worker(_worker_annotate, fpath, kwargs)

    @app.post("/v1/diff")
    async def v1_diff(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            f_old, f_new, p = await _extract_diff_inputs(request, Path(td))
            raw_tol = p.get("tol")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "tol": float(raw_tol) if raw_tol not in (None, "") else None,
                "ignore_layers": _parse_str_list(p.get("ignore_layers")),
                "max_px": int(p.get("max_px", 1200)),
                "max_kb": int(p.get("max_kb", 150)),
                "render_redline": _as_bool(p.get("render_redline"), True),
                "include_pdf": _as_bool(p.get("include_pdf"), False),
                "include_dxf": _as_bool(p.get("include_dxf"), False),
                "cache_dir": get_cache_dir(),
            }
            return await _run_in_worker(_worker_diff, f_old, f_new, kwargs)

    return app


def main(argv: list[str] | None = None) -> None:
    """Console script entry point for `cadpeek-serve`."""
    try:
        import uvicorn
    except ImportError as exc:
        raise RuntimeError(
            "HTTP server mode requires uvicorn/fastapi. Install with: pip install 'maiyulao-cad[server]'"
        ) from exc
    ap = argparse.ArgumentParser(prog="cadpeek-serve", description=f"maiyulao-cad HTTP API v{__version__}")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--workers", type=int, default=2)
    args = ap.parse_args(argv)
    os.environ["CADPEEK_WORKERS"] = str(args.workers)
    uvicorn.run(
        "cadpeek.server:create_app",
        factory=True,
        host=args.host,
        port=args.port,
        workers=args.workers,
    )


if __name__ == "__main__":
    main()
