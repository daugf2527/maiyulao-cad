# -*- coding: utf-8 -*-
"""Process-isolated FastAPI service for headless CAD inspection, query, cropping & PDF/SVG export."""

from __future__ import annotations

import argparse
import asyncio
import base64
import contextlib
import io
import json
import math
import multiprocessing
import os
import pickle
import re
import sys
import tempfile
import time
import urllib.parse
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


def _allow_local_paths() -> bool:
    return os.environ.get("CADPEEK_ALLOW_LOCAL_PATHS", "").strip().lower() in ("1", "true", "yes")


def _apply_worker_limits(*, xref_sandbox: str | None = None) -> None:
    """Apply XREF sandbox policy and optional RLIMIT_AS memory cap inside Linux worker processes."""
    if xref_sandbox is not None:
        os.environ["CADPEEK_XREF_SANDBOX"] = xref_sandbox
    elif not _allow_local_paths():
        os.environ["CADPEEK_XREF_SANDBOX"] = "disabled"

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
        cur_soft, hard = resource.getrlimit(resource.RLIMIT_AS)
        if hard != resource.RLIM_INFINITY:
            limit_bytes = min(limit_bytes, hard)
        if cur_soft != limit_bytes:
            resource.setrlimit(resource.RLIMIT_AS, (limit_bytes, hard))
    except (ImportError, OSError, ValueError):
        pass


class _WorkerRemoteError(RuntimeError):
    """Exception raised when a warm worker returns an error tuple."""

    def __init__(self, exc_name: str, msg: str) -> None:
        super().__init__(msg)
        self.exc_name = exc_name
        self.msg = msg


def _warm_worker_loop(conn: Any, default_xref_sandbox: str | None) -> None:
    """Long-lived worker loop reusing Python imports and Rust in-process caches across requests."""
    base_xref_sandbox = os.environ.get("CADPEEK_XREF_SANDBOX")
    _apply_worker_limits(xref_sandbox=default_xref_sandbox)

    def _restore_safe_sandbox() -> None:
        if not _allow_local_paths():
            os.environ["CADPEEK_XREF_SANDBOX"] = "disabled"
        elif base_xref_sandbox is not None:
            os.environ["CADPEEK_XREF_SANDBOX"] = base_xref_sandbox
        else:
            os.environ.pop("CADPEEK_XREF_SANDBOX", None)

    try:
        while True:
            try:
                req = conn.recv()
            except (EOFError, BrokenPipeError, OSError):
                break
            if req is None:
                break

            fn, args, kwargs, xref_sandbox = req
            if xref_sandbox is not None:
                os.environ["CADPEEK_XREF_SANDBOX"] = xref_sandbox
            elif not _allow_local_paths():
                os.environ["CADPEEK_XREF_SANDBOX"] = "disabled"
            else:
                _restore_safe_sandbox()

            try:
                val = fn(*args, **(kwargs or {}))
                payload: tuple[Any, ...] = ("ok", val)
            except Exception as exc:
                payload = ("err", (type(exc).__name__, str(exc)))
            except BaseException as exc:
                try:
                    conn.send(("err", (type(exc).__name__, str(exc))))
                except Exception:
                    pass
                break
            finally:
                _restore_safe_sandbox()

            try:
                conn.send(payload)
            except (EOFError, BrokenPipeError, OSError):
                break
    finally:
        try:
            conn.close()
        except Exception:
            pass


def _spawn_worker_entry(fn: Any, args: tuple[Any, ...], res_path: str, xref_sandbox: str | None) -> None:
    """Isolated spawned child process entry point writing result/error to `res_path`."""
    _apply_worker_limits(xref_sandbox=xref_sandbox)
    try:
        val = fn(*args)
        payload: tuple[Any, ...] = ("ok", val)
    except BaseException as exc:
        payload = ("err", type(exc).__name__, str(exc))
    with open(res_path, "wb") as f:
        pickle.dump(payload, f, protocol=pickle.HIGHEST_PROTOCOL)


def _terminate_and_reap(proc: Any) -> None:
    """Forcefully terminate, kill if necessary, and join a child worker process."""
    try:
        if proc.is_alive():
            proc.terminate()
            proc.join(timeout=1.0)
        if proc.is_alive():
            proc.kill()
            proc.join(timeout=2.0)
    except Exception:
        pass


async def _await_conn_ready(conn: Any, proc: Any, timeout: float) -> None:
    """Wait asynchronously until a Pipe Connection has data or EOF without blocking the event loop."""
    if conn.poll():
        return
    loop = asyncio.get_running_loop()
    fut: asyncio.Future[None] = loop.create_future()
    fd: int | None = None
    reader_added = False
    try:
        fd = conn.fileno()
    except Exception:
        fd = None

    if fd is not None:
        def _on_ready() -> None:
            if not fut.done():
                fut.set_result(None)

        try:
            loop.add_reader(fd, _on_ready)
            reader_added = True
        except (NotImplementedError, RuntimeError, ValueError, OSError):
            reader_added = False

    try:
        if reader_added:
            if (conn.poll() or (proc is not None and not proc.is_alive())) and not fut.done():
                fut.set_result(None)
            await asyncio.wait_for(fut, timeout=timeout)
        else:
            async def _poll() -> None:
                while not conn.poll():
                    if proc is not None and not proc.is_alive():
                        break
                    await asyncio.sleep(0.01)

            await asyncio.wait_for(_poll(), timeout=timeout)
    finally:
        if reader_added and fd is not None:
            try:
                loop.remove_reader(fd)
            except Exception:
                pass


class _WorkerSlot:
    """Single reusable warm worker slot holding a spawned Process and duplex Pipe."""

    __slots__ = ("slot_id", "proc", "parent_conn")

    def __init__(self, slot_id: int) -> None:
        self.slot_id = slot_id
        self.proc: Any = None
        self.parent_conn: Any = None


class _WarmWorkerPool:
    """Lazy N-slot warm spawn worker pool with per-slot timeout kill & recovery."""

    def __init__(self, size: int | None = None, timeout: float | None = None) -> None:
        self.size = max(1, int(size if size is not None else _worker_count()))
        self.default_timeout = float(timeout if timeout is not None else _worker_timeout())
        self._ctx = multiprocessing.get_context("spawn")
        self._slots: list[_WorkerSlot] = [_WorkerSlot(i) for i in range(self.size)]
        self._queue: asyncio.Queue[_WorkerSlot] | None = None
        self._queue_loop: asyncio.AbstractEventLoop | None = None
        self._in_flight = 0
        self._closed = False

    def active_pids(self) -> list[int]:
        return [
            int(s.proc.pid)
            for s in self._slots
            if s.proc is not None and s.proc.is_alive() and s.proc.pid is not None
        ]

    def _get_queue(self) -> asyncio.Queue[_WorkerSlot]:
        loop = asyncio.get_running_loop()
        if self._queue is None or (self._queue_loop is not loop and self._in_flight == 0):
            q: asyncio.Queue[_WorkerSlot] = asyncio.Queue(maxsize=self.size)
            for slot in self._slots:
                q.put_nowait(slot)
            self._queue = q
            self._queue_loop = loop
        return self._queue

    def _destroy_slot(self, slot: _WorkerSlot) -> None:
        proc = slot.proc
        conn = slot.parent_conn
        slot.proc = None
        slot.parent_conn = None
        if proc is not None:
            _terminate_and_reap(proc)
        if conn is not None:
            try:
                conn.close()
            except Exception:
                pass

    def _spawn_slot(self, slot: _WorkerSlot) -> None:
        self._destroy_slot(slot)
        parent_conn, child_conn = self._ctx.Pipe(duplex=True)
        default_sandbox = None if _allow_local_paths() else "disabled"
        proc = self._ctx.Process(
            target=_warm_worker_loop,
            args=(child_conn, default_sandbox),
            daemon=True,
        )
        proc.start()
        child_conn.close()
        slot.proc = proc
        slot.parent_conn = parent_conn

    async def run(
        self,
        fn: Any,
        *args: Any,
        kwargs: dict[str, Any] | None = None,
        xref_sandbox: str | None = None,
        timeout: float | None = None,
    ) -> Any:
        if self._closed:
            raise RuntimeError("Worker pool is shut down")
        q = self._get_queue()
        slot = await q.get()
        self._in_flight += 1
        eff_timeout = float(timeout if timeout is not None else self.default_timeout)
        req = (fn, args, kwargs or {}, xref_sandbox)
        try:
            if self._closed:
                raise RuntimeError("Worker pool is shut down")
            loop = asyncio.get_running_loop()
            if slot.proc is None or not slot.proc.is_alive() or slot.parent_conn is None:
                await loop.run_in_executor(None, self._spawn_slot, slot)

            try:
                slot.parent_conn.send(req)
            except (BrokenPipeError, EOFError, OSError):
                await loop.run_in_executor(None, self._spawn_slot, slot)
                slot.parent_conn.send(req)

            deadline = time.monotonic() + eff_timeout
            try:
                await _await_conn_ready(slot.parent_conn, slot.proc, timeout=eff_timeout)
                rem = max(min(0.25, eff_timeout), deadline - time.monotonic())
                resp = await asyncio.wait_for(
                    loop.run_in_executor(None, slot.parent_conn.recv),
                    timeout=rem,
                )
            except asyncio.TimeoutError:
                self._destroy_slot(slot)
                raise
            except (EOFError, BrokenPipeError, OSError) as exc:
                exitcode = slot.proc.exitcode if slot.proc is not None else None
                self._destroy_slot(slot)
                raise RuntimeError(f"CAD worker exited unexpectedly (exitcode={exitcode})") from exc
            except BaseException:
                self._destroy_slot(slot)
                raise

            if not isinstance(resp, tuple) or not resp:
                self._destroy_slot(slot)
                raise RuntimeError(f"Invalid CAD worker response: {resp!r}")

            status = resp[0]
            if status == "ok":
                return resp[1]
            exc_info = resp[1] if len(resp) > 1 else ("RuntimeError", "Unknown worker error")
            if isinstance(exc_info, tuple) and len(exc_info) >= 2:
                exc_name, msg = str(exc_info[0]), str(exc_info[1])
            elif len(resp) >= 3:
                exc_name, msg = str(resp[1]), str(resp[2])
            else:
                exc_name, msg = "RuntimeError", str(exc_info)
            raise _WorkerRemoteError(exc_name, msg)
        finally:
            self._in_flight -= 1
            q.put_nowait(slot)

    def shutdown(self) -> None:
        self._closed = True
        for slot in self._slots:
            proc = slot.proc
            conn = slot.parent_conn
            if conn is not None and proc is not None and proc.is_alive():
                try:
                    conn.send(None)
                    proc.join(timeout=0.5)
                except Exception:
                    pass
            self._destroy_slot(slot)


async def _await_process_exit(proc: Any, timeout: float) -> None:
    """Wait for a multiprocessing.Process to exit without blocking the event loop."""
    if not proc.is_alive():
        return
    loop = asyncio.get_running_loop()
    fut: asyncio.Future[None] = loop.create_future()
    sentinel = getattr(proc, "sentinel", None)
    reader_added = False
    if sentinel is not None:
        def _on_ready() -> None:
            if not fut.done():
                fut.set_result(None)

        try:
            loop.add_reader(sentinel, _on_ready)
            reader_added = True
        except (NotImplementedError, RuntimeError, ValueError):
            reader_added = False

    try:
        if reader_added:
            if not proc.is_alive() and not fut.done():
                fut.set_result(None)
            await asyncio.wait_for(fut, timeout=timeout)
        else:
            async def _poll() -> None:
                while proc.is_alive():
                    await asyncio.sleep(0.01)

            await asyncio.wait_for(_poll(), timeout=timeout)
    finally:
        if reader_added and sentinel is not None:
            try:
                loop.remove_reader(sentinel)
            except Exception:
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


def _as_int(val: Any, default: int, name: str) -> int:
    if val is None or val == "":
        return default
    try:
        return int(val)
    except (TypeError, ValueError) as exc:
        raise HTTPException(status_code=400, detail=f"Invalid integer parameter '{name}': {val!r}") from exc


def _as_float(val: Any, default: float | None, name: str) -> float | None:
    if val is None or val == "":
        return default
    try:
        v = float(val)
    except (TypeError, ValueError) as exc:
        raise HTTPException(status_code=400, detail=f"Invalid float parameter '{name}': {val!r}") from exc
    if not math.isfinite(v):
        raise HTTPException(status_code=400, detail=f"Non-finite float parameter '{name}': {val!r}")
    return v


def _parse_box4(raw: Any, name: str) -> list[float] | None:
    if raw is None or raw == "":
        return None
    try:
        if isinstance(raw, (list, tuple)):
            vals = [float(v) for v in raw]
        else:
            vals = [float(v.strip()) for v in str(raw).split(",") if v.strip()]
    except (TypeError, ValueError) as exc:
        raise HTTPException(status_code=400, detail=f"Invalid '{name}' coordinates: {exc}") from exc
    if len(vals) != 4 or not all(math.isfinite(v) for v in vals):
        raise HTTPException(status_code=400, detail=f"'{name}' must contain exactly 4 finite numbers")
    return vals


def _parse_str_list(raw: Any) -> list[str] | None:
    if raw is None or raw == "":
        return None
    if isinstance(raw, (list, tuple)):
        vals = [str(v).strip() for v in raw if str(v).strip()]
        return vals or None
    vals = [v.strip() for v in str(raw).split(",") if v.strip()]
    return vals or None


def _validate_ctb_param(raw_ctb: Any) -> str | None:
    if raw_ctb is None or not str(raw_ctb).strip():
        return None
    if not _allow_local_paths():
        raise HTTPException(
            status_code=403,
            detail="Local CTB paths are disabled; set CADPEEK_ALLOW_LOCAL_PATHS=1",
        )
    from .config import resolve_ctb_path

    ctb_str = str(raw_ctb).strip()
    resolved = resolve_ctb_path(ctb_str)
    if resolved is None or not resolved.is_file():
        raise HTTPException(status_code=404, detail=f"CTB file not found: {ctb_str}")
    return str(resolved)


def _safe_content_disposition(stem: str, ext: str = ".pdf") -> str:
    cleaned = re.sub(r'[\r\n"\\/\x00-\x1f\x7f]+', "_", str(stem or "output")).strip(" ._")
    if not cleaned:
        cleaned = "output"
    utf8_name = f"{cleaned}{ext}"
    ascii_stem = re.sub(r"[^A-Za-z0-9._-]+", "_", cleaned).strip("._") or "output"
    ascii_name = f"{ascii_stem}{ext}"
    encoded = urllib.parse.quote(utf8_name, safe="")
    return f'attachment; filename="{ascii_name}"; filename*=UTF-8\'\'{encoded}'


def _max_upload_bytes() -> int:
    raw = os.environ.get("CADPEEK_MAX_UPLOAD_MB", "100").strip()
    try:
        mb = float(raw)
    except ValueError:
        mb = 100.0
    if mb <= 0:
        mb = 100.0
    return max(1, int(mb * 1024 * 1024))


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
        try:
            body = await request.json()
        except Exception as exc:
            raise HTTPException(status_code=400, detail=f"Invalid JSON request body: {exc}") from exc
        if isinstance(body, dict):
            fields.update(body)
        else:
            raise HTTPException(status_code=400, detail="JSON request body must be an object")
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
) -> tuple[str, str, bool]:
    if upload is not None:
        raw_name = Path(getattr(upload, "filename", None) or "upload.dxf").name
        ext = Path(raw_name).suffix.lower()
        if ext not in (".dwg", ".dxf"):
            raise HTTPException(status_code=400, detail=f"Unsupported file extension '{ext}'; expected .dwg or .dxf")
        orig_stem = Path(raw_name).stem or "upload"
        safe_stem = re.sub(r"[^A-Za-z0-9._-]+", "_", orig_stem).strip("._") or "upload"
        dst = tmp_dir / f"{prefix}{safe_stem}{ext}"
        max_bytes = _max_upload_bytes()
        total = 0
        chunk_size = 1024 * 1024
        try:
            with open(dst, "wb") as out_f:
                while True:
                    chunk = await upload.read(chunk_size)
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > max_bytes:
                        raise HTTPException(
                            status_code=413,
                            detail=f"Uploaded file exceeds CADPEEK_MAX_UPLOAD_MB limit ({max_bytes} bytes)",
                        )
                    out_f.write(chunk)
        except HTTPException:
            dst.unlink(missing_ok=True)
            raise
        if total == 0:
            dst.unlink(missing_ok=True)
            raise HTTPException(status_code=400, detail="Uploaded file is empty")
        return str(dst), orig_stem, True

    if local_path:
        if not _allow_local_paths():
            raise HTTPException(
                status_code=403,
                detail="Local file paths are disabled; upload file or set CADPEEK_ALLOW_LOCAL_PATHS=1",
            )
        p = Path(str(local_path)).expanduser().resolve()
        if not p.is_file():
            raise HTTPException(status_code=404, detail=f"File not found: {p}")
        return str(p), p.stem, False

    raise HTTPException(status_code=400, detail=missing_detail)


async def _extract_input(request: Any, tmp_dir: Path) -> tuple[str, str, dict[str, Any], bool]:
    """Parse multipart upload, form data, JSON body, or local path into (file_path, stem, params, is_upload)."""
    fields, uploads = await _parse_request_fields(request)
    upload = uploads.get("file") or (next(iter(uploads.values())) if uploads else None)
    fpath, stem, is_upload = await _materialize_upload_or_path(upload, fields.get("path"), tmp_dir)
    return fpath, stem, fields, is_upload


async def _extract_diff_inputs(request: Any, tmp_dir: Path) -> tuple[str, str, dict[str, Any], bool]:
    """Parse two-file multipart uploads (file_old, file_new) or local paths (path_old, path_new)."""
    fields, uploads = await _parse_request_fields(request)
    up_old = uploads.get("file_old") or uploads.get("old")
    up_new = uploads.get("file_new") or uploads.get("new")
    f_old, _, up1 = await _materialize_upload_or_path(
        up_old, fields.get("path_old"), tmp_dir, prefix="old_",
        missing_detail="Missing 'file_old' upload or 'path_old'",
    )
    f_new, _, up2 = await _materialize_upload_or_path(
        up_new, fields.get("path_new"), tmp_dir, prefix="new_",
        missing_detail="Missing 'file_new' upload or 'path_new'",
    )
    return f_old, f_new, fields, (up1 or up2)


def create_app() -> Any:
    """Build and return the process-isolated cadpeek FastAPI application."""
    _require_server_deps()

    @contextlib.asynccontextmanager
    async def lifespan(app_inst: Any):
        prev_sandbox = os.environ.get("CADPEEK_XREF_SANDBOX")
        if not _allow_local_paths():
            os.environ["CADPEEK_XREF_SANDBOX"] = "disabled"
        pool = _WarmWorkerPool(size=_worker_count(), timeout=_worker_timeout())
        app_inst.state.worker_pool = pool
        try:
            yield
        finally:
            pool.shutdown()
            if prev_sandbox is None:
                os.environ.pop("CADPEEK_XREF_SANDBOX", None)
            else:
                os.environ["CADPEEK_XREF_SANDBOX"] = prev_sandbox

    app = FastAPI(title="maiyulao-cad", version=__version__, lifespan=lifespan)

    def _get_pool() -> _WarmWorkerPool:
        pool = getattr(app.state, "worker_pool", None)
        if pool is None or getattr(pool, "_closed", False):
            pool = _WarmWorkerPool(size=_worker_count(), timeout=_worker_timeout())
            app.state.worker_pool = pool
        return pool

    async def _run_in_worker(fn, *args, xref_sandbox: str | None = None):
        pool = _get_pool()
        try:
            return await pool.run(fn, *args, xref_sandbox=xref_sandbox, timeout=_worker_timeout())
        except asyncio.TimeoutError as exc:
            raise HTTPException(status_code=504, detail="CAD worker timed out") from exc
        except _WorkerRemoteError as exc:
            if exc.exc_name == "FileNotFoundError":
                raise HTTPException(status_code=404, detail=exc.msg) from exc
            if exc.exc_name in ("ValueError", "_InvalidRegexError", "InvalidRegexError", "error", "JSONDecodeError"):
                raise HTTPException(status_code=400, detail=exc.msg) from exc
            raise HTTPException(status_code=500, detail=exc.msg) from exc
        except RuntimeError as exc:
            raise HTTPException(status_code=500, detail=str(exc)) from exc

    @app.get("/health")
    async def health() -> dict[str, Any]:
        return doctor()

    @app.post("/v1/inspect")
    async def v1_inspect(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            ctb = _validate_ctb_param(p.get("ctb"))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "no_preview": _as_bool(p.get("no_preview"), False),
                "theme": str(p.get("theme", "color")),
                "engine": str(p.get("engine", "auto")),
                "full_hatch": _as_bool(p.get("full_hatch"), False),
                "max_px": _as_int(p.get("max_px"), 980, "max_px"),
                "use_cache": _as_bool(p.get("use_cache"), True),
                "grid": _as_bool(p.get("grid"), False),
                "ctb": ctb,
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_inspect, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/search")
    async def v1_search(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            pattern = str(p.get("pattern", "")).strip()
            if not pattern:
                raise HTTPException(status_code=400, detail="Missing 'pattern'")
            ctx_val = _as_float(p.get("context") if p.get("context") not in (None, "") else p.get("pad"), 60.0, "context")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "context": ctx_val if ctx_val is not None else 60.0,
                "regex": _as_bool(p.get("regex"), True),
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_search, fpath, pattern, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/crop")
    async def v1_crop(request: Request):
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            bbox = _parse_box4(p.get("bbox"), "bbox")
            norm_bbox = _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox")
            if bbox is None and norm_bbox is None:
                raise HTTPException(status_code=400, detail="Either 'bbox' or 'norm_bbox' is required")
            ctb = _validate_ctb_param(p.get("ctb"))
            kwargs = {
                "bbox": bbox,
                "norm_bbox": norm_bbox,
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "theme": str(p.get("theme", "color")),
                "engine": str(p.get("engine", "auto")),
                "full_hatch": _as_bool(p.get("full_hatch"), False),
                "max_px": _as_int(p.get("max_px"), 1200, "max_px"),
                "max_kb": _as_int(p.get("max_kb"), 150, "max_kb"),
                "grid": _as_bool(p.get("grid"), False),
                "ctb": ctb,
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            res = await _run_in_worker(_worker_crop, fpath, kwargs, xref_sandbox=eff_sandbox)
            img_bytes = res.pop("image_bytes")
            if str(p.get("response_format", "json")).lower() in ("jpeg", "image"):
                return Response(content=img_bytes, media_type="image/jpeg")
            res["image_base64"] = base64.b64encode(img_bytes).decode("ascii")
            return res

    @app.post("/v1/pdf")
    async def v1_pdf(request: Request):
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, stem, p, is_upload = await _extract_input(request, Path(td))
            ctb = _validate_ctb_param(p.get("ctb"))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "theme": str(p.get("theme", "color")),
                "engine": str(p.get("engine", "auto")),
                "full_hatch": _as_bool(p.get("full_hatch"), False),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "coord_grid": _as_bool(p.get("grid"), False),
                "ctb": ctb,
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            pdf_bytes = await _run_in_worker(_worker_pdf, fpath, kwargs, xref_sandbox=eff_sandbox)
            return StreamingResponse(
                io.BytesIO(pdf_bytes),
                media_type="application/pdf",
                headers={"Content-Disposition": _safe_content_disposition(stem, ".pdf")},
            )

    @app.post("/v1/svg")
    async def v1_svg(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            ctb = _validate_ctb_param(p.get("ctb"))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "theme": str(p.get("theme", "color")),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "max_px": _as_int(p.get("max_px"), 1600, "max_px"),
                "ctb": ctb,
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_svg, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/audit")
    async def v1_audit(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            tol_ratio = _as_float(p.get("tol_ratio"), 0.05, "tol_ratio")
            gap_tol = _as_float(p.get("gap_tol"), 0.5, "gap_tol")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "tol_ratio": tol_ratio if tol_ratio is not None else 0.05,
                "search_radius": _as_float(p.get("search_radius"), None, "search_radius"),
                "gap_tol": gap_tol if gap_tol is not None else 0.5,
                "layer_filter": p.get("layer_filter") or p.get("layer") or None,
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_audit, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/stats")
    async def v1_stats(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            region_bbox = _parse_box4(p.get("region_bbox") or p.get("bbox"), "region_bbox")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "layer_filter": p.get("layer_filter") or p.get("layer") or None,
                "region_bbox": region_bbox,
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_stats, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/query")
    async def v1_query(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "layers": _parse_str_list(p.get("layers")),
                "etypes": _parse_str_list(p.get("etypes")),
                "block_name": p.get("block_name") or None,
                "include_points": _as_bool(p.get("include_points"), False),
                "limit": _as_int(p.get("limit"), 500, "limit"),
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_query, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/block-instances")
    async def v1_block_instances(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "block_filter": p.get("block_filter") or None,
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "layer_filter": p.get("layer_filter") or p.get("layer") or None,
                "limit": _as_int(p.get("limit"), 500, "limit"),
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_block_instances, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/loops")
    async def v1_loops(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            min_area = _as_float(p.get("min_area"), 0.0, "min_area")
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "layers": _parse_str_list(p.get("layers")),
                "bbox": _parse_box4(p.get("bbox"), "bbox"),
                "norm_bbox": _parse_box4(p.get("norm_bbox") or p.get("norm"), "norm_bbox"),
                "min_area": min_area if min_area is not None else 0.0,
                "include_vertices": _as_bool(p.get("include_vertices"), False),
                "limit": _as_int(p.get("limit"), 200, "limit"),
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_loops, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/health")
    async def v1_health(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_health, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/annotate")
    async def v1_annotate(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            fpath, _, p, is_upload = await _extract_input(request, Path(td))
            raw_notes = p.get("notes")
            if isinstance(raw_notes, str):
                if not raw_notes.strip():
                    notes = []
                else:
                    try:
                        notes = json.loads(raw_notes)
                    except (json.JSONDecodeError, ValueError) as exc:
                        raise HTTPException(status_code=400, detail=f"Invalid JSON in 'notes': {exc}") from exc
            else:
                notes = raw_notes
            if notes is not None and not isinstance(notes, list):
                raise HTTPException(status_code=400, detail="'notes' must be a JSON array")
            kwargs = {
                "notes": notes,
                "include_audit": _as_bool(p.get("include_audit"), False),
                "layer": p.get("layer") or None,
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_annotate, fpath, kwargs, xref_sandbox=eff_sandbox)

    @app.post("/v1/diff")
    async def v1_diff(request: Request) -> dict[str, Any]:
        with tempfile.TemporaryDirectory(prefix="cadpeek_srv_") as td:
            f_old, f_new, p, is_upload = await _extract_diff_inputs(request, Path(td))
            kwargs = {
                "layout": str(p.get("layout", "auto")),
                "auto_rotate": _as_bool(p.get("auto_rotate"), True),
                "tol": _as_float(p.get("tol"), None, "tol"),
                "ignore_layers": _parse_str_list(p.get("ignore_layers")),
                "max_px": _as_int(p.get("max_px"), 1200, "max_px"),
                "max_kb": _as_int(p.get("max_kb"), 150, "max_kb"),
                "render_redline": _as_bool(p.get("render_redline"), True),
                "include_pdf": _as_bool(p.get("include_pdf"), False),
                "include_dxf": _as_bool(p.get("include_dxf"), False),
                "cache_dir": get_cache_dir(),
            }
            eff_sandbox = "disabled" if (is_upload or not _allow_local_paths()) else None
            return await _run_in_worker(_worker_diff, f_old, f_new, kwargs, xref_sandbox=eff_sandbox)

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
    os.environ["CADPEEK_WORKERS"] = str(max(1, args.workers))
    uvicorn.run(
        "cadpeek.server:create_app",
        factory=True,
        host=args.host,
        port=args.port,
        workers=1,
    )


if __name__ == "__main__":
    main()
