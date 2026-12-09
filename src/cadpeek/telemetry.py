# -*- coding: utf-8 -*-
"""cadpeek.telemetry — Lightweight structured stage telemetry & stderr/JSONL logger.

Zero third-party dependencies (stdlib only) so warm-cache CLI fast paths remain unaffected.
Logs ALWAYS go to stderr (never stdout) so `--json` and MCP stdio streams stay 100% clean.
"""

from __future__ import annotations

import contextlib
import json
import logging
import os
import sys
import threading
import time
from pathlib import Path
from typing import Any, Iterator

LOGGER_NAME = "cadpeek"
_LOCK = threading.RLock()
_TRACE_FILE: Path | None = None
_CAPTURE_ENABLED: bool = False
_CAPTURED_EVENTS: list[dict[str, Any]] = []
_MAX_CAPTURED: int = 2000
_PAGE_SIZE: int = os.sysconf("SC_PAGE_SIZE") if hasattr(os, "sysconf") else 4096

_logger = logging.getLogger(LOGGER_NAME)
if not _logger.handlers:
    _logger.addHandler(logging.NullHandler())
_logger.propagate = False


def current_rss_mb() -> float:
    """Return current process resident set size (RSS) in MiB using /proc/self/statm."""
    try:
        raw = Path("/proc/self/statm").read_text(encoding="ascii").split()
        if len(raw) >= 2:
            return round((int(raw[1]) * _PAGE_SIZE) / (1024.0 * 1024.0), 2)
    except Exception:
        pass
    return 0.0


def _active_trace_file() -> Path | None:
    if _TRACE_FILE is not None:
        return _TRACE_FILE
    env_p = os.environ.get("CADPEEK_TRACE_LOG", "").strip()
    return Path(env_p).expanduser() if env_p else None


def _ensure_env_configured() -> None:
    """Auto-enable stderr handler if CADPEEK_LOG_LEVEL is set in environment."""
    env_lvl = os.environ.get("CADPEEK_LOG_LEVEL", "").strip().upper()
    if not env_lvl:
        return
    has_stream = any(isinstance(h, logging.StreamHandler) for h in _logger.handlers)
    if not has_stream:
        configure_logging(level=env_lvl)


def configure_logging(
    level: str | int | None = None,
    trace_file: str | Path | None = None,
) -> logging.Logger:
    """Configure the cadpeek logger (stderr only) and optional JSONL trace output."""
    global _TRACE_FILE
    with _LOCK:
        if trace_file is not None:
            _TRACE_FILE = Path(trace_file).expanduser().resolve()
            _TRACE_FILE.parent.mkdir(parents=True, exist_ok=True)

        if level is not None:
            if isinstance(level, str):
                lvl = getattr(logging, level.upper(), logging.INFO)
            else:
                lvl = int(level)
            _logger.setLevel(lvl)
            if not any(isinstance(h, logging.StreamHandler) for h in _logger.handlers):
                sh = logging.StreamHandler(sys.stderr)
                sh.setFormatter(logging.Formatter("%(asctime)s %(levelname)s [%(name)s] %(message)s", "%H:%M:%S"))
                _logger.addHandler(sh)
    return _logger


def set_trace_capture(enabled: bool, *, clear: bool = True) -> None:
    """Enable/disable in-memory stage event capture for programmatic profiling & tests."""
    global _CAPTURE_ENABLED
    with _LOCK:
        _CAPTURE_ENABLED = bool(enabled)
        if clear:
            _CAPTURED_EVENTS.clear()


def get_trace_events(*, clear: bool = False) -> list[dict[str, Any]]:
    """Return captured in-memory stage events (optionally clearing the buffer)."""
    with _LOCK:
        out = list(_CAPTURED_EVENTS)
        if clear:
            _CAPTURED_EVENTS.clear()
        return out


def _fmt_val(v: Any) -> str:
    if isinstance(v, float):
        return f"{v:.2f}"
    if isinstance(v, str) and (" " in v or len(v) > 64):
        s = v if len(v) <= 64 else f"...{v[-61:]}"
        return f'"{s}"'
    return str(v)


def _emit_event(event: dict[str, Any], is_error: bool) -> None:
    _ensure_env_configured()
    trace_p = _active_trace_file()
    log_enabled = _logger.isEnabledFor(logging.ERROR if is_error else logging.INFO)

    if not log_enabled and trace_p is None and not _CAPTURE_ENABLED:
        return

    if _CAPTURE_ENABLED:
        with _LOCK:
            if len(_CAPTURED_EVENTS) < _MAX_CAPTURED:
                _CAPTURED_EVENTS.append(dict(event))

    if trace_p is not None:
        try:
            trace_p.parent.mkdir(parents=True, exist_ok=True)
            with _LOCK:
                with open(trace_p, "a", encoding="utf-8") as fh:
                    fh.write(json.dumps(event, ensure_ascii=False) + "\n")
        except Exception:
            pass

    if log_enabled:
        stage = event["stage"]
        ms = event["ms"]
        rss = event["rss_mb"]
        drss = event["rss_delta_mb"]
        sign = "+" if drss >= 0 else ""
        extras = " ".join(
            f"{k}={_fmt_val(v)}"
            for k, v in event.items()
            if k not in ("ts", "stage", "ms", "rss_mb", "rss_delta_mb", "ok") and v is not None
        )
        msg = f"stage={stage} ms={ms:.1f} rss={rss:.1f}MB({sign}{drss:.1f}) ok={event['ok']}"
        if extras:
            msg = f"{msg} {extras}"
        if is_error:
            _logger.error(msg)
        else:
            _logger.info(msg)


@contextlib.contextmanager
def trace_stage(stage: str, **initial_fields: Any) -> Iterator[dict[str, Any]]:
    """Measure wall-clock time & RSS delta for a pipeline stage and emit a structured log record."""
    _ensure_env_configured()
    active = (
        _CAPTURE_ENABLED
        or _active_trace_file() is not None
        or _logger.isEnabledFor(logging.INFO)
        or _logger.isEnabledFor(logging.ERROR)
    )
    fields: dict[str, Any] = dict(initial_fields)
    if not active:
        yield fields
        return

    t0 = time.perf_counter()
    rss0 = current_rss_mb()
    err_msg: str | None = None
    try:
        yield fields
    except BaseException as exc:
        err_msg = f"{type(exc).__name__}: {exc}"
        raise
    finally:
        dt_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        rss1 = current_rss_mb()
        ev: dict[str, Any] = {
            "ts": round(time.time(), 3),
            "stage": stage,
            "ms": dt_ms,
            "rss_mb": rss1,
            "rss_delta_mb": round(rss1 - rss0, 2),
            "ok": err_msg is None,
            **fields,
        }
        if err_msg is not None:
            ev["error"] = err_msg
        _emit_event(ev, is_error=(err_msg is not None))
