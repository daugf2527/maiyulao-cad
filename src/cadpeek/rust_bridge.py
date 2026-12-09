# -*- coding: utf-8 -*-
"""cadpeek.rust_bridge — Optional native Rust core (`cadpeek._rust_core`) adapter with safe fallback."""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any

from .telemetry import trace_stage

_RUST_MOD: Any = None
_RUST_CHECKED: bool = False


def _get_rust_mod() -> Any:
    global _RUST_MOD, _RUST_CHECKED
    if not _RUST_CHECKED:
        _RUST_CHECKED = True
        try:
            from . import _rust_core  # type: ignore[attr-defined]

            _RUST_MOD = _rust_core
        except Exception:
            _RUST_MOD = None
    return _RUST_MOD


def rust_core_available() -> bool:
    """Return True if the compiled native `cadpeek._rust_core` PyO3 extension is importable."""
    return _get_rust_mod() is not None


def rust_core_version() -> str | None:
    """Return the version string of `cadpeek._rust_core`, or None if unavailable."""
    mod = _get_rust_mod()
    if mod is None:
        return None
    try:
        return str(mod.version())
    except Exception:
        return "installed"


def clear_rust_doc_cache() -> None:
    """Clear the in-process Rust CadDocument LRU cache if loaded."""
    mod = _get_rust_mod()
    if mod is not None and hasattr(mod, "clear_cache"):
        try:
            mod.clear_cache()
        except Exception:
            pass


def get_engine_mode() -> str:
    """Return active CAD engine mode from CADPEEK_ENGINE (`auto` | `rust` | `ezdxf`)."""
    raw = os.environ.get("CADPEEK_ENGINE", "auto").strip().lower()
    return raw if raw in ("auto", "rust", "ezdxf") else "auto"


def get_render_engine_mode() -> str:
    """Return active CAD render mode from CADPEEK_RENDER_ENGINE (`auto` | `rust` | `pymupdf`)."""
    raw = os.environ.get("CADPEEK_RENDER_ENGINE", "auto").strip().lower()
    return raw if raw in ("auto", "rust", "pymupdf") else "auto"


def _pick_rust_font(font_dirs: list[Path] | list[str] | None = None) -> str | None:
    from .config import find_cjk_fonts

    if font_dirs:
        for d in font_dirs:
            dp = Path(d).expanduser()
            if dp.is_dir():
                for ext in ("*.ttc", "*.ttf", "*.otf"):
                    for fp in sorted(dp.glob(ext)):
                        return str(fp)
    fonts = find_cjk_fonts()
    return str(fonts[0]) if fonts else None


def try_rust_render(
    src_p: Path,
    out_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    theme: str = "color",
    bbox: tuple[float, float, float, float] | None = None,
    max_px: int = 980,
    max_kb: int = 150,
    font_dirs: list[Path] | list[str] | None = None,
    coord_grid: bool = False,
    ctb: str | Path | None = None,
    has_embedded_xrefs: bool = False,
    engine: str = "auto",
) -> dict[str, Any] | None:
    """Render JPEG directly in pure Rust (`tiny-skia` + `fontdue`); return None to fall back to PyMuPDF."""
    eng = (engine or "auto").strip().lower()
    if eng in ("pymupdf", "mpl", "ezdxf"):
        return None
    env_mode = get_render_engine_mode()
    if eng == "auto" and env_mode == "pymupdf":
        return None
    if eng == "auto" and get_engine_mode() == "ezdxf":
        return None
    mod = _get_rust_mod()
    if mod is None or not hasattr(mod, "render_file"):
        return None

    force = eng == "rust" or env_mode == "rust"
    if not force:
        if ctb is not None or has_embedded_xrefs:
            return None

    rust_theme = "dark" if theme == "dark" else ("bw" if theme == "bw" else "light")
    font_path = _pick_rust_font(font_dirs)

    with trace_stage("rust.render", file=src_p.name, theme=rust_theme, engine=eng) as tf:
        try:
            raw = mod.render_file(
                str(src_p),
                str(out_p),
                layout,
                bool(auto_rotate),
                rust_theme,
                tuple(float(v) for v in bbox) if bbox is not None else None,
                int(max_px),
                int(max_kb),
                font_path,
            )
            data = json.loads(raw)
        except (FileNotFoundError, ValueError):
            raise
        except Exception as exc:
            tf["fallback_reason"] = str(exc)[:120]
            out_p.unlink(missing_ok=True)
            if force:
                raise
            return None

        if data.get("recommend_fallback") and not force:
            tf["fallback_reason"] = str(data.get("fallback_reason") or "recommend_fallback")
            out_p.unlink(missing_ok=True)
            return None

        if not (out_p.is_file() and out_p.stat().st_size > 0):
            tf["fallback_reason"] = "empty_output"
            return None

        if coord_grid and isinstance(data.get("bbox"), list) and len(data["bbox"]) == 4:
            from .renderer import add_coord_grid_ruler

            bb = data["bbox"]
            add_coord_grid_ruler(out_p, (float(bb[0]), float(bb[1]), float(bb[2]), float(bb[3])))

        tf.update({
            "width": data.get("width"),
            "height": data.get("height"),
            "size_kb": data.get("size_kb"),
            "prims": data.get("drawn_primitives"),
            "texts": data.get("text_drawn"),
            "doc_cache_hit": data.get("doc_cache_hit"),
            "used_rust": True,
        })
        data["engine"] = "rust"
        return data


def _probe_safe_for_rust(probe: dict[str, Any], force_rust: bool) -> bool:
    if force_rust:
        return True
    if probe.get("tianzheng_suspected"):
        return False
    if int(probe.get("unknown_entities") or 0) > 0:
        return False
    if int(probe.get("skipped_records") or 0) > 0:
        return False
    return True


def try_rust_stats(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    layer_filter: str | None = None,
    region_bbox: tuple[float, float, float, float] | None = None,
) -> dict[str, Any] | None:
    """Run native Rust `stats_file` if enabled and safe; return None to fall back to ODA+ezdxf."""
    mode = get_engine_mode()
    if mode == "ezdxf":
        return None
    mod = _get_rust_mod()
    if mod is None:
        return None
    force = mode == "rust"

    with trace_stage("rust.stats", file=src_p.name, mode=mode) as tf:
        try:
            raw = mod.stats_file(
                str(src_p),
                layout,
                bool(auto_rotate),
                layer_filter,
                region_bbox,
            )
            data = json.loads(raw)
        except (FileNotFoundError, ValueError):
            raise
        except Exception as exc:
            tf["fallback_reason"] = str(exc)[:120]
            if force:
                raise
            return None

        probe = data.get("probe") or {}
        if not _probe_safe_for_rust(probe, force):
            tf["fallback_reason"] = (
                f"probe(tz={probe.get('tianzheng_suspected')},unk={probe.get('unknown_entities')},"
                f"skip={probe.get('skipped_records')})"
            )
            return None

        by_block = data.get("by_block") or []
        by_layer = data.get("by_layer") or []
        vis_ents = int(data.get("total_visible_entities") or 0)
        total_ins = int(data.get("total_inserts") or 0)
        tf.update({
            "vis_entities": vis_ents,
            "unique_blocks": len(by_block),
            "layers": len(by_layer),
            "used_rust": True,
        })
        return {
            "source": str(src_p),
            "layout": data.get("active_layout", "Model"),
            "ucs_rotation_straightened_deg": float(data.get("ucs_deg") or 0.0),
            "engine": "rust",
            "blocks": {
                "total_inserts": total_ins,
                "unique_blocks": len(by_block),
                "by_block": by_block,
                "items": [],
            },
            "layers": {
                "total_layers": len(by_layer),
                "by_layer": by_layer,
            },
            "by_layer": by_layer,
            "summary": {
                "total_visible_entities": vis_ents,
                "total_unique_blocks": len(by_block),
                "total_inserts": total_ins,
                "total_linear_length": float(data.get("total_linear_length") or 0.0),
                "total_closed_area": float(data.get("total_closed_area") or 0.0),
                "tables_count": 0,
                "ring_holes_summary": None,
                "layer_filter": layer_filter,
                "region_bbox": list(region_bbox) if region_bbox is not None else None,
            },
        }


def try_rust_inspect(
    src_p: Path,
    *,
    sig: str,
    layout: str = "auto",
    auto_rotate: bool = True,
    y_tol: float = 6.5,
    cdir: Path,
    force: bool = False,
) -> tuple[dict[str, Any], list[dict[str, Any]], list[dict[str, Any]]] | None:
    """Run native Rust `inspect_file` and build v4-compatible inspect payload + R*Tree rows."""
    mode = get_engine_mode()
    if mode == "ezdxf" and not force:
        return None
    mod = _get_rust_mod()
    if mod is None:
        return None
    force_rust = force or (mode == "rust")

    with trace_stage("rust.inspect", file=src_p.name, mode=mode) as tf:
        try:
            raw = mod.inspect_file(str(src_p), layout, bool(auto_rotate))
            data = json.loads(raw)
        except (FileNotFoundError, ValueError):
            raise
        except Exception as exc:
            tf["fallback_reason"] = str(exc)[:120]
            if force_rust:
                raise
            return None

        probe = data.get("probe") or {}
        if not _probe_safe_for_rust(probe, force_rust):
            tf["fallback_reason"] = (
                f"probe(tz={probe.get('tianzheng_suspected')},unk={probe.get('unknown_entities')},"
                f"skip={probe.get('skipped_records')})"
            )
            return None

        # If drawing has external XREFs and we're in auto mode, fall back so local XREFs can be embedded.
        xrefs = data.get("xrefs") or []
        if xrefs and not force_rust:
            tf["fallback_reason"] = f"xrefs={len(xrefs)}"
            return None

        from .text import aci_label, group_text_rows, stitch_vertical_cjk

        texts = data.get("texts") or []
        dims = data.get("dims") or []
        native_tables = data.get("native_tables") or []
        grid_tables_list = data.get("grid_tables") or []
        tables = list(native_tables) + list(grid_tables_list)
        active_name = data.get("active_layout") or "Model"
        raw_layout = data.get("raw_layout") or active_name
        ucs_deg = float(data.get("ucs_deg") or 0.0)
        vis_ents = int(data.get("visible_entities") or 0)
        layouts = data.get("layouts") or []
        rich_ps = [l for l in layouts if l["raw_name"] != raw_layout and (l["entities"] >= 20 or l["annotations"] >= 5)]

        aci_counts = data.get("aci_counts") or {}
        colors_summary = sorted(
            [
                {"aci": int(k), "label": aci_label(int(k)), "count": int(v)}
                for k, v in aci_counts.items()
            ],
            key=lambda x: -x["count"],
        )
        layers_counts = data.get("layers_counts") or {}
        layers_summary = sorted(
            [{"layer": k, "count": int(v)} for k, v in layers_counts.items()],
            key=lambda x: -x["count"],
        )

        geom: dict[str, Any] = {
            "active_layout": active_name,
            "visible_entities": vis_ents,
            "bbox": data.get("bbox"),
            "entity_types": data.get("entity_types") or {},
            "layers_top": layers_summary[:30],
            "colors_top": colors_summary[:20],
            "layouts": layouts,
        }

        warnings: dict[str, Any] = {}
        wsamples = data.get("warning_samples") or {}
        for k, cnt in (data.get("warning_counts") or {}).items():
            warnings[k] = {"count": int(cnt), "samples": list(wsamples.get(k) or [])[:5]}
        if data.get("has_3d"):
            h3 = data["has_3d"]
            warnings["3D_GEOM"] = {"count": sum(int(v) for v in h3.values()), "types": h3}
        if xrefs:
            warnings["XREF"] = {"count": len(xrefs), "samples": xrefs[:5]}

        entity_rows = [
            {
                "handle": r[0],
                "dxftype": r[1],
                "layer": r[2],
                "aci": int(r[3]),
                "bbox": (float(r[4]), float(r[5]), float(r[6]), float(r[7])),
            }
            for r in (data.get("entity_rows") or [])
        ]

        from .cache_store import SpatialIndexCache

        frames_detected: list[dict[str, Any]] = []
        if hasattr(mod, "frames_file"):
            try:
                fraw = mod.frames_file(str(src_p), layout, bool(auto_rotate), None, None, "light", 980, 150)
                fdata = json.loads(fraw)
                frames_detected = list(fdata.get("frames") or [])
            except Exception:
                frames_detected = []

        db_path = SpatialIndexCache.db_path(cdir, sig, active_name)
        payload: dict[str, Any] = {
            "source": str(src_p),
            "cached_dxf": None,
            "sha16": sig,
            "engine": "rust",
            "active_layout": active_name,
            "ucs_rotation_straightened_deg": ucs_deg,
            "preview_jpg": None,
            "geometry": geom,
            "frames_detected": frames_detected,
            "warnings": warnings,
            "needs_oda_fallback": bool(data.get("needs_oda_fallback", False)),
            "oda_fallback_reason": data.get("oda_fallback_reason"),
            "rich_other_layouts": rich_ps,
            "acad_tables": tables,
            "tables": tables,
            "grid_tables": len(grid_tables_list),
            "design_notes": data.get("design_notes") or [],
            "title_block": data.get("title_block"),
            "vertical_labels": data.get("vertical_labels") or stitch_vertical_cjk(texts),
            "text_count": len(texts),
            "dimension_count": len(dims),
            "dimensions": dims[:150],
            "text_rows": group_text_rows(texts, y_tol=y_tol),
            "probe": probe,
            "assets": {"companion_images": [], "companion_pdfs": []},
            "embedded_xrefs": [],
            "cache_sqlite": str(db_path),
        }

        tf.update({
            "layout": active_name,
            "vis_entities": vis_ents,
            "rtree_rows": len(entity_rows),
            "texts": len(texts),
            "used_rust": True,
        })
        return payload, entity_rows, texts
