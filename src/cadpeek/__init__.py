# -*- coding: utf-8 -*-
"""cadpeek — Standalone CAD (.dwg / .dxf) vision & engineering extraction SDK."""

from __future__ import annotations

from importlib import import_module
from typing import Any

__version__ = "4.0.0"
__all__ = [
    "__version__",
    "inspect_cad",
    "search_cad",
    "crop_cad",
    "export_frames",
    "export_pdf",
    "audit_drawing",
    "stats_drawing",
    "diff_drawings",
    "ensure_dxf",
    "decode_cad_text",
    "doctor",
    "clear_doc_cache",
    "configure_logging",
    "set_trace_capture",
    "get_trace_events",
    "rust_core_available",
    "rust_core_version",
    "SpatialIndexCache",
    "norm_to_world",
    "world_to_norm",
]

_LAZY_EXPORTS: dict[str, tuple[str, str]] = {
    "SpatialIndexCache": (".cache_store", "SpatialIndexCache"),
    "audit_drawing": (".core", "audit_drawing"),
    "clear_doc_cache": (".core", "clear_doc_cache"),
    "configure_logging": (".telemetry", "configure_logging"),
    "crop_cad": (".core", "crop_cad"),
    "decode_cad_text": (".core", "decode_cad_text"),
    "diff_drawings": (".core", "diff_drawings"),
    "doctor": (".core", "doctor"),
    "ensure_dxf": (".core", "ensure_dxf"),
    "export_frames": (".core", "export_frames"),
    "export_pdf": (".core", "export_pdf"),
    "get_trace_events": (".telemetry", "get_trace_events"),
    "inspect_cad": (".core", "inspect_cad"),
    "rust_core_available": (".rust_bridge", "rust_core_available"),
    "rust_core_version": (".rust_bridge", "rust_core_version"),
    "search_cad": (".core", "search_cad"),
    "set_trace_capture": (".telemetry", "set_trace_capture"),
    "stats_drawing": (".core", "stats_drawing"),
    "norm_to_world": (".renderer", "norm_to_world"),
    "world_to_norm": (".renderer", "world_to_norm"),
}


def __getattr__(name: str) -> Any:
    target = _LAZY_EXPORTS.get(name)
    if target is None:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    mod_name, attr_name = target
    val = getattr(import_module(mod_name, __name__), attr_name)
    globals()[name] = val
    return val


def __dir__() -> list[str]:
    return sorted(set(globals()) | set(__all__))
