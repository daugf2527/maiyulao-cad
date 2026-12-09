# -*- coding: utf-8 -*-
"""cadpeek.rust_bridge — Native Rust core (`cadpeek._rust_core`) adapter with optional legacy fallback."""

from __future__ import annotations

import importlib.util
import inspect
import json
import logging
import os
from collections import defaultdict
from pathlib import Path
from typing import Any

from .telemetry import trace_stage

logger = logging.getLogger(__name__)

_RUST_MOD: Any = None
_RUST_CHECKED: bool = False
_VALID_THEMES = ("light", "dark", "bw", "color")
_CJK_FONT_PRIORITY = (
    "notosanscjk",
    "sourcehansans",
    "wqy",
    "wenquanyi",
    "simsun",
    "simhei",
    "msyh",
    "pingfang",
    "droidsansfallback",
    "cjk",
    "han",
)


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
            logger.debug("clear_rust_doc_cache failed", exc_info=True)


def get_engine_mode() -> str:
    """Return active CAD engine mode from CADPEEK_ENGINE (`auto` | `rust` | `ezdxf`)."""
    raw = os.environ.get("CADPEEK_ENGINE", "auto").strip().lower()
    return raw if raw in ("auto", "rust", "ezdxf") else "auto"


def get_render_engine_mode() -> str:
    """Return active CAD render mode from CADPEEK_RENDER_ENGINE (`auto` | `rust` | `pymupdf`)."""
    raw = os.environ.get("CADPEEK_RENDER_ENGINE", "auto").strip().lower()
    return raw if raw in ("auto", "rust", "pymupdf") else "auto"


def _cjk_font_rank(path: Path) -> tuple[int, int, str] | None:
    norm = path.stem.lower().replace("-", "").replace("_", "").replace(" ", "")
    ext_rank = {".ttc": 0, ".ttf": 1, ".otf": 2}.get(path.suffix.lower(), 3)
    for idx, kw in enumerate(_CJK_FONT_PRIORITY):
        if kw in norm:
            return (idx, ext_rank, path.name.lower())
    return None


def _pick_rust_font(font_dirs: list[Path] | list[str] | None = None) -> str | None:
    from .config import find_cjk_fonts

    if font_dirs:
        cjk_matches: list[tuple[tuple[int, int, str], Path]] = []
        generic_matches: list[tuple[tuple[int, str], Path]] = []
        for d in font_dirs:
            dp = Path(d).expanduser()
            if not dp.is_dir():
                continue
            for ext_idx, ext in enumerate(("*.ttc", "*.ttf", "*.otf")):
                for fp in sorted(dp.glob(ext)):
                    if not fp.is_file():
                        continue
                    rank = _cjk_font_rank(fp)
                    if rank is not None:
                        cjk_matches.append((rank, fp))
                    else:
                        generic_matches.append(((ext_idx, fp.name.lower()), fp))
        if cjk_matches:
            cjk_matches.sort(key=lambda item: item[0])
            return str(cjk_matches[0][1])
        if generic_matches:
            generic_matches.sort(key=lambda item: item[0])
            return str(generic_matches[0][1])
    fonts = find_cjk_fonts()
    return str(fonts[0]) if fonts else None


def _resolve_ctb_arg(ctb: str | Path | None) -> str | None:
    if ctb is None or not str(ctb).strip():
        return None
    from .config import resolve_ctb_path

    resolved = resolve_ctb_path(ctb)
    return str(resolved) if resolved is not None else str(ctb)


def _rust_theme(theme: str | None) -> str:
    """Map public cadpeek theme names to Rust renderer themes.

    ``"color"`` renders colored strokes on a white background, which maps
    explicitly to Rust's ``"light"`` theme. Unknown themes log a warning and
    fall back to ``"light"``.
    """
    if theme is None or not str(theme).strip():
        return "light"
    t = str(theme).strip().lower()
    if t == "dark":
        return "dark"
    if t == "bw":
        return "bw"
    if t in ("light", "color"):
        return "light"
    logger.warning("Unknown render theme %r (valid: %s); falling back to 'light'", theme, _VALID_THEMES)
    return "light"


def _bbox4(bbox: tuple[float, float, float, float] | list[float] | None) -> tuple[float, float, float, float] | None:
    if bbox is None:
        return None
    if len(bbox) != 4:
        raise ValueError("bbox requires 4 numbers: xmin,ymin,xmax,ymax")
    return (float(bbox[0]), float(bbox[1]), float(bbox[2]), float(bbox[3]))


def normalize_frame(frame: dict[str, Any], default_idx: int = 1) -> dict[str, Any]:
    """Normalize Rust DetectedFrame / FrameInfo / legacy frame dict so all keys always exist."""
    out = dict(frame)
    bb = out.get("bbox")
    if isinstance(bb, (list, tuple)) and len(bb) == 4:
        xmin, ymin, xmax, ymax = (float(bb[0]), float(bb[1]), float(bb[2]), float(bb[3]))
    else:
        xmin = float(out.get("xmin", 0.0))
        ymin = float(out.get("ymin", 0.0))
        xmax = float(out.get("xmax", 0.0))
        ymax = float(out.get("ymax", 0.0))
    out["index"] = int(out.get("index", default_idx))
    out["bbox"] = [round(xmin, 2), round(ymin, 2), round(xmax, 2), round(ymax, 2)]
    out["xmin"] = round(xmin, 2)
    out["ymin"] = round(ymin, 2)
    out["xmax"] = round(xmax, 2)
    out["ymax"] = round(ymax, 2)
    out["width"] = round(float(out.get("width", max(0.0, xmax - xmin))), 2)
    out["height"] = round(float(out.get("height", max(0.0, ymax - ymin))), 2)
    out["text_count"] = int(out.get("text_count", 0))
    title = str(out.get("title") or out.get("drawing_title") or out.get("title_hint") or "").strip()
    out["title"] = title
    out["title_hint"] = str(out.get("title_hint") or title)
    return out


def _normalize_vertical_label(v: dict[str, Any]) -> dict[str, Any]:
    out = dict(v)
    bb = out.get("bbox")
    if isinstance(bb, (list, tuple)) and len(bb) == 4:
        out.setdefault("y_bot", float(bb[1]))
        out.setdefault("y_top", float(bb[3]))
    else:
        y = float(out.get("y", 0.0))
        out.setdefault("y_bot", y)
        out.setdefault("y_top", y)
    return out


def _legacy_fallback_available(path: str | Path) -> bool:
    """Return True if optional legacy Python/ezdxf (and ODA for .dwg) fallback is available."""
    try:
        if importlib.util.find_spec("ezdxf") is None:
            return False
    except Exception:
        return False
    if Path(path).suffix.lower() == ".dwg":
        from .config import find_oda_binary

        return find_oda_binary() is not None
    return True


def _probe_is_unsafe(probe: dict[str, Any]) -> bool:
    return (
        bool(probe.get("tianzheng_suspected"))
        or int(probe.get("unknown_entities") or 0) > 0
        or int(probe.get("skipped_records") or 0) > 0
    )


def _probe_safe_for_rust(
    probe: dict[str, Any],
    force_rust: bool,
    path: str | Path | None = None,
) -> bool:
    if force_rust:
        return True
    if not _probe_is_unsafe(probe):
        return True
    if path is not None and not _legacy_fallback_available(path):
        return True
    return False


def _optional_kwargs(fn: Any, **kwargs: Any) -> dict[str, Any]:
    """Pass supported keyword arguments only if accepted by the loaded extension wheel."""
    try:
        params = inspect.signature(fn).parameters
    except (ValueError, TypeError):
        return {}
    if any(p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()):
        return kwargs
    return {k: v for k, v in kwargs.items() if k in params}


def _should_use_rust(engine: str = "auto", *, render: bool = False) -> tuple[Any, bool] | None:
    """Return `(rust_mod, force)` if Rust should run, or None to use legacy Python fallback."""
    eng = (engine or "auto").strip().lower()
    if eng in ("ezdxf", "pymupdf", "mpl"):
        return None
    env_eng = get_engine_mode()
    if eng == "auto" and env_eng == "ezdxf":
        return None
    if render and eng == "auto" and get_render_engine_mode() == "pymupdf":
        return None
    mod = _get_rust_mod()
    if mod is None:
        return None
    force = (eng == "rust") or (env_eng == "rust") or (render and get_render_engine_mode() == "rust")
    return mod, force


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
    del has_embedded_xrefs  # Rust renderer resolves XREFs natively in v8.0.0
    ctx = _should_use_rust(engine, render=True)
    if ctx is None:
        return None
    mod, force = ctx
    if not hasattr(mod, "render_file"):
        return None

    rust_theme = _rust_theme(theme)
    font_path = _pick_rust_font(font_dirs)
    ctb_path = _resolve_ctb_arg(ctb)
    bbox_arg = _bbox4(bbox)

    with trace_stage("rust.render", file=src_p.name, theme=rust_theme, engine=engine) as tf:
        try:
            raw = mod.render_file(
                str(src_p),
                str(out_p),
                layout,
                bool(auto_rotate),
                rust_theme,
                bbox_arg,
                int(max_px),
                int(max_kb),
                font_path,
                ctb_path,
                bool(coord_grid),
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

        probe = data.get("probe") or {}
        probe_unsafe = _probe_is_unsafe(probe)
        rec_fb = bool(data.get("recommend_fallback"))
        if (rec_fb or probe_unsafe) and not force:
            if _legacy_fallback_available(src_p):
                tf["fallback_reason"] = str(data.get("fallback_reason") or "recommend_fallback")
                out_p.unlink(missing_ok=True)
                return None
            data["needs_oda_fallback"] = True
            data.setdefault("oda_fallback_reason", data.get("fallback_reason") or "legacy_fallback_unavailable")
        elif rec_fb or probe_unsafe:
            data["needs_oda_fallback"] = True

        if not (out_p.is_file() and out_p.stat().st_size > 0):
            tf["fallback_reason"] = "empty_output"
            return None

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


def try_rust_stats(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    layer_filter: str | None = None,
    region_bbox: tuple[float, float, float, float] | None = None,
    engine: str = "auto",
) -> dict[str, Any] | None:
    """Run native Rust `stats_file`; return None only when disabled or fallback is needed."""
    ctx = _should_use_rust(engine)
    if ctx is None:
        return None
    mod, force = ctx
    if not hasattr(mod, "stats_file"):
        return None

    with trace_stage("rust.stats", file=src_p.name, mode=engine) as tf:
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
        probe_unsafe = _probe_is_unsafe(probe)
        if not _probe_safe_for_rust(probe, force, path=src_p):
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
        res_stats: dict[str, Any] = {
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
        if probe_unsafe or data.get("needs_oda_fallback"):
            res_stats["needs_oda_fallback"] = True
        return res_stats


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
    """Run native Rust `inspect_file` and build v4-v8 compatible inspect payload + R*Tree rows."""
    mode = get_engine_mode()
    if mode == "ezdxf" and not force:
        return None
    mod = _get_rust_mod()
    if mod is None or not hasattr(mod, "inspect_file"):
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

        try:
            if not isinstance(data, dict):
                raise ValueError(f"Rust inspect_file returned non-dict payload: {type(data).__name__}")

            probe = data.get("probe") or {}
            probe_unsafe = _probe_is_unsafe(probe)
            if not _probe_safe_for_rust(probe, force_rust, path=src_p):
                tf["fallback_reason"] = (
                    f"probe(tz={probe.get('tianzheng_suspected')},unk={probe.get('unknown_entities')},"
                    f"skip={probe.get('skipped_records')})"
                )
                return None

            from .cache_store import SpatialIndexCache
            from .text import aci_label, group_text_rows, stitch_vertical_cjk

            texts = [it for it in (data.get("texts") or []) if isinstance(it, dict)]
            dims = list(data.get("dims") or [])
            native_tables = list(data.get("native_tables") or [])
            grid_tables_list = list(data.get("grid_tables") or [])
            tables = native_tables + grid_tables_list
            active_name = str(data.get("active_layout") or "Model")
            raw_layout = str(data.get("raw_layout") or active_name)
            ucs_deg = float(data.get("ucs_deg") or 0.0)
            vis_ents = int(data.get("visible_entities") or 0)
            layouts = [l for l in (data.get("layouts") or []) if isinstance(l, dict)]
            rich_ps = [
                l
                for l in layouts
                if l.get("raw_name", l.get("name")) != raw_layout
                and (int(l.get("entities") or 0) >= 20 or int(l.get("annotations") or 0) >= 5)
            ]

            aci_counts = data.get("aci_counts") or {}
            colors_summary = sorted(
                [
                    {"aci": int(k), "label": aci_label(int(k)), "count": int(v)}
                    for k, v in (aci_counts.items() if isinstance(aci_counts, dict) else ())
                ],
                key=lambda x: -x["count"],
            )
            layers_counts = data.get("layers_counts") or {}
            layers_summary = sorted(
                [
                    {"layer": str(k), "count": int(v)}
                    for k, v in (layers_counts.items() if isinstance(layers_counts, dict) else ())
                ],
                key=lambda x: -x["count"],
            )
            sample_by_layer: dict[str, list[str]] = defaultdict(list)
            for it in texts:
                t_str = str(it.get("text") or "")
                ly_str = str(it.get("layer") or "0")
                if len(t_str) >= 2 and len(sample_by_layer[ly_str]) < 4 and t_str not in sample_by_layer[ly_str]:
                    sample_by_layer[ly_str].append(t_str[:24])

            layer_legend = [
                {
                    "layer": item["layer"],
                    "color": aci_label(7),
                    "aci": 7,
                    "entities": item["count"],
                    "sample_texts": sample_by_layer.get(item["layer"], []),
                }
                for item in layers_summary[:15]
            ]

            entity_types = data.get("entity_types") or {}
            geom: dict[str, Any] = {
                "active_layout": active_name,
                "visible_entities": vis_ents,
                "hidden_entities_skipped": int(data.get("hidden_entities_skipped") or 0),
                "bbox": data.get("bbox"),
                "entity_types": entity_types,
                "entity_counts": entity_types,
                "layers_top": layers_summary[:30],
                "colors_top": colors_summary[:20],
                "color_distribution": [
                    {"aci": c["aci"], "color": c["label"], "count": c["count"]}
                    for c in colors_summary[:10]
                ],
                "layer_legend": layer_legend,
                "layouts": layouts,
                "concentric_circle_groups": data.get("concentric_circle_groups") or [],
                "ring_block_counts": data.get("ring_block_counts") or [],
            }

            xrefs = list(data.get("xrefs") or [])
            xref_status = list(data.get("xref_status") or [])
            embedded_xrefs = [
                str(x.get("block_name"))
                for x in xref_status
                if isinstance(x, dict) and x.get("found") and x.get("block_name")
            ]

            warnings: dict[str, Any] = {}
            wsamples = data.get("warning_samples") or {}
            wcounts = data.get("warning_counts") or {}
            if isinstance(wcounts, dict):
                for k, cnt in wcounts.items():
                    samples_list = wsamples.get(k) if isinstance(wsamples, dict) else None
                    warnings[k] = {"count": int(cnt), "samples": list(samples_list or [])[:5]}
            h3 = data.get("has_3d")
            if isinstance(h3, dict) and h3:
                warnings["3D_GEOM"] = {"count": sum(int(v) for v in h3.values()), "types": h3}
            if xrefs:
                warnings["XREF"] = {"count": len(xrefs), "samples": xrefs[:5]}

            entity_rows: list[dict[str, Any]] = []
            for r in data.get("entity_rows") or []:
                if isinstance(r, dict):
                    bb = r.get("bbox")
                    if isinstance(bb, (list, tuple)) and len(bb) >= 4:
                        entity_rows.append({
                            "handle": str(r.get("handle", "")),
                            "dxftype": str(r.get("dxftype", "")),
                            "layer": str(r.get("layer", "0")),
                            "aci": int(r.get("aci", 7)),
                            "bbox": (float(bb[0]), float(bb[1]), float(bb[2]), float(bb[3])),
                        })
                elif isinstance(r, (list, tuple)) and len(r) >= 8:
                    entity_rows.append({
                        "handle": str(r[0]),
                        "dxftype": str(r[1]),
                        "layer": str(r[2]),
                        "aci": int(r[3]),
                        "bbox": (float(r[4]), float(r[5]), float(r[6]), float(r[7])),
                    })

            frames_detected: list[dict[str, Any]] = []
            if hasattr(mod, "frames_file"):
                try:
                    fraw = mod.frames_file(str(src_p), layout, bool(auto_rotate), None, None, "light", 980, 150)
                    fdata = json.loads(fraw)
                    frames_detected = [
                        normalize_frame(f, idx)
                        for idx, f in enumerate(fdata.get("frames") or [], 1)
                        if isinstance(f, dict)
                    ]
                except Exception as exc:
                    logger.warning("rust.frames_file failed during inspect for %s: %s", src_p.name, exc)
                    frames_detected = []

            raw_vlabels = data.get("vertical_labels") or stitch_vertical_cjk(texts)
            vlabels = [_normalize_vertical_label(v) for v in raw_vlabels if isinstance(v, dict)]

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
                "needs_oda_fallback": bool(data.get("needs_oda_fallback", False) or probe_unsafe),
                "oda_fallback_reason": data.get("oda_fallback_reason") or (
                    f"probe(tz={probe.get('tianzheng_suspected')},unk={probe.get('unknown_entities')},"
                    f"skip={probe.get('skipped_records')})"
                    if probe_unsafe
                    else None
                ),
                "rich_other_layouts": rich_ps,
                "acad_tables": native_tables,
                "native_tables": native_tables,
                "tables": tables,
                "grid_tables": len(grid_tables_list),
                "grid_tables_list": grid_tables_list,
                "grid_tables_total": int(data.get("grid_tables_total", len(grid_tables_list))),
                "grid_tables_truncated": bool(data.get("grid_tables_truncated", False)),
                "design_notes": data.get("design_notes") or [],
                "title_block": data.get("title_block"),
                "geodata": data.get("geodata"),
                "diagonal_headers": data.get("diagonal_headers") or [],
                "stitched_tables": data.get("stitched_tables") or [],
                "ole_tables": data.get("ole_tables") or [],
                "xref_status": xref_status,
                "missing_shx_fonts": data.get("missing_shx_fonts") or [],
                "vertical_labels": vlabels,
                "text_count": len(texts),
                "dimension_count": len(dims),
                "dimensions": dims[:150],
                "text_rows": group_text_rows(texts, y_tol=y_tol),
                "probe": probe,
                "assets": {"companion_images": [], "companion_pdfs": []},
                "embedded_xrefs": embedded_xrefs,
                "cache_sqlite": str(db_path),
            }
        except Exception as exc:
            logger.warning("Failed to unpack Rust inspect payload for %s: %s", src_p.name, exc, exc_info=True)
            tf["fallback_reason"] = f"unpack_error: {str(exc)[:100]}"
            if force_rust:
                raise
            return None

        tf.update({
            "layout": active_name,
            "vis_entities": vis_ents,
            "rtree_rows": len(entity_rows),
            "texts": len(texts),
            "used_rust": True,
        })
        return payload, entity_rows, texts


def try_rust_pdf(
    src_p: Path,
    out_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    theme: str = "color",
    bbox: tuple[float, float, float, float] | None = None,
    font_dirs: list[Path] | list[str] | None = None,
    ctb: str | Path | None = None,
    coord_grid: bool = False,
    engine: str = "auto",
) -> dict[str, Any] | None:
    """Export vector PDF natively via pure-Rust `krilla` (`export_pdf_file`)."""
    ctx = _should_use_rust(engine, render=True)
    if ctx is None:
        return None
    mod, force = ctx
    if not hasattr(mod, "export_pdf_file"):
        return None

    rust_theme = _rust_theme(theme)
    font_path = _pick_rust_font(font_dirs)
    ctb_path = _resolve_ctb_arg(ctb)
    bbox_arg = _bbox4(bbox)

    with trace_stage("rust.pdf", file=src_p.name, layout=layout, theme=rust_theme) as tf:
        try:
            raw = mod.export_pdf_file(
                str(src_p),
                str(out_p),
                layout,
                bool(auto_rotate),
                rust_theme,
                bbox_arg,
                font_path,
                ctb_path,
                bool(coord_grid),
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

        probe = data.get("probe") or {}
        probe_unsafe = _probe_is_unsafe(probe)
        rec_fb = bool(data.get("recommend_fallback"))
        if (rec_fb or probe_unsafe) and not force and _legacy_fallback_available(src_p):
            tf["fallback_reason"] = str(data.get("fallback_reason") or "recommend_fallback")
            out_p.unlink(missing_ok=True)
            return None
        if rec_fb or probe_unsafe or data.get("needs_oda_fallback"):
            data["needs_oda_fallback"] = True

        if not (out_p.is_file() and out_p.stat().st_size > 0):
            return None
        tf["total_pages"] = data.get("total_pages")
        data["engine"] = "rust"
        return data


def try_rust_frames(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    export_dir: str | Path | None = None,
    pdf: str | Path | None = None,
    theme: str = "color",
    max_px: int = 980,
    max_kb: int = 150,
    font_dirs: list[Path] | list[str] | None = None,
    ctb: str | Path | None = None,
    engine: str = "auto",
) -> dict[str, Any] | None:
    """Detect and optionally export multi-frame drawing sheets natively in Rust."""
    ctx = _should_use_rust(engine)
    if ctx is None:
        return None
    mod, force = ctx
    if not (hasattr(mod, "frames_file") or hasattr(mod, "split_frames_json")):
        return None

    rust_theme = _rust_theme(theme)
    exp_dir = Path(export_dir).expanduser().resolve() if export_dir else None
    pdf_p = Path(pdf).expanduser().resolve() if pdf else None
    font_path = _pick_rust_font(font_dirs)
    ctb_path = _resolve_ctb_arg(ctb)

    with trace_stage("rust.frames", file=src_p.name, layout=layout) as tf:
        try:
            if exp_dir is not None and pdf_p is None and hasattr(mod, "split_frames_json") and (ctb_path or font_path):
                raw = mod.split_frames_json(
                    str(src_p),
                    str(exp_dir),
                    layout,
                    bool(auto_rotate),
                    rust_theme,
                    int(max_px),
                    int(max_kb),
                    False,
                    ctb_path,
                    font_path,
                    False,
                )
                sdata = json.loads(raw)
                probe = sdata.get("probe") or {}
                probe_unsafe = _probe_is_unsafe(probe)
                if not _probe_safe_for_rust(probe, force, path=src_p):
                    tf["fallback_reason"] = "probe_unsafe"
                    return None
                items = sdata.get("items") or []
                frames = [
                    normalize_frame({**(it.get("frame") or {}), "jpg_path": it.get("jpg_path")}, idx)
                    for idx, it in enumerate(items, 1)
                ]
                exported_jpgs = [str(it["jpg_path"]) for it in items if it.get("jpg_path")]
                active_ly = sdata.get("active_layout", "Model")
                ucs_deg = float(sdata.get("ucs_deg") or 0.0)
                exported_pdf = sdata.get("combined_pdf_path")
                truncated = bool(sdata.get("frames_truncated", False))
                total_det = int(sdata.get("total_frames_detected", len(frames)))
                needs_oda_fb = bool(sdata.get("needs_oda_fallback") or probe_unsafe)
            else:
                raw = mod.frames_file(
                    str(src_p),
                    layout,
                    bool(auto_rotate),
                    str(exp_dir) if exp_dir is not None else None,
                    str(pdf_p) if pdf_p is not None else None,
                    rust_theme,
                    int(max_px),
                    int(max_kb),
                )
                fdata = json.loads(raw)
                probe = fdata.get("probe") or {}
                probe_unsafe = _probe_is_unsafe(probe)
                if not _probe_safe_for_rust(probe, force, path=src_p):
                    tf["fallback_reason"] = "probe_unsafe"
                    return None
                frames = [
                    normalize_frame(f, idx)
                    for idx, f in enumerate(fdata.get("frames") or [], 1)
                ]
                exported_jpgs = [str(f["jpg_path"]) for f in frames if f.get("jpg_path")]
                active_ly = fdata.get("active_layout", "Model")
                ucs_deg = float(fdata.get("ucs_deg") or 0.0)
                exported_pdf = fdata.get("pdf_path")
                truncated = bool(fdata.get("frames_truncated", False))
                total_det = int(fdata.get("total_frames_detected", len(frames)))
                needs_oda_fb = bool(fdata.get("needs_oda_fallback") or probe_unsafe)
        except (FileNotFoundError, ValueError):
            raise
        except Exception as exc:
            tf["fallback_reason"] = str(exc)[:120]
            if force:
                raise
            return None

        tf.update({"layout": active_ly, "frames": len(frames), "used_rust": True})
        res_frames: dict[str, Any] = {
            "source": str(src_p),
            "layout": active_ly,
            "ucs_rotation_straightened_deg": ucs_deg,
            "engine": "rust",
            "frames": frames,
            "exported_jpgs": exported_jpgs,
            "exported_pdf": exported_pdf,
            "frames_truncated": truncated,
            "total_frames_detected": total_det,
        }
        if needs_oda_fb:
            res_frames["needs_oda_fallback"] = True
        return res_frames


def try_rust_audit(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    tol_ratio: float = 0.05,
    gap_tol: float = 0.5,
    engine: str = "auto",
) -> dict[str, Any] | None:
    """Run pure-Rust engineering audit (`audit_file`) and normalize into Python audit schema."""
    ctx = _should_use_rust(engine)
    if ctx is None:
        return None
    mod, force = ctx
    if not hasattr(mod, "audit_file"):
        return None

    with trace_stage("rust.audit", file=src_p.name, layout=layout) as tf:
        try:
            raw = mod.audit_file(str(src_p), layout, bool(auto_rotate), float(gap_tol))
            data = json.loads(raw)
        except (FileNotFoundError, ValueError):
            raise
        except Exception as exc:
            tf["fallback_reason"] = str(exc)[:120]
            if force:
                raise
            return None

        probe = data.get("probe") or {}
        probe_unsafe = _probe_is_unsafe(probe)
        if not _probe_safe_for_rust(probe, force, path=src_p):
            tf["fallback_reason"] = (
                f"probe(tz={probe.get('tianzheng_suspected')},unk={probe.get('unknown_entities')},"
                f"skip={probe.get('skipped_records')})"
            )
            return None

        inferred_scale = float(data.get("inferred_scale") or 1.0)
        suspects: list[dict[str, Any]] = []
        for a in data.get("dim_anomalies") or []:
            meas = a.get("measured_cad")
            expected = round(float(meas) * inferred_scale, 3) if meas is not None else None
            shown_val = a.get("parsed_shown")
            dev_pct = None
            if expected and shown_val is not None and abs(expected) > 1e-9:
                dev_pct = round(abs(float(shown_val) - expected) / abs(expected) * 100.0, 2)
            elif a.get("ratio") is not None:
                dev_pct = round(abs(float(a["ratio"]) - 1.0) * 100.0, 2)
            if dev_pct is not None and dev_pct < float(tol_ratio) * 100.0:
                continue
            suspects.append({
                "handle": a.get("handle", ""),
                "layer": a.get("layer", "0"),
                "x": float(a.get("x") or 0.0),
                "y": float(a.get("y") or 0.0),
                "shown": a.get("shown", ""),
                "shown_val": shown_val,
                "expected_val": expected,
                "measured_cad": meas,
                "deviation_pct": dev_pct,
                "is_manual_override": bool(a.get("override_text")),
                "severity": a.get("severity", "medium"),
                "kind": a.get("kind", "mismatch"),
            })

        bindings: list[dict[str, Any]] = []
        for lb in data.get("leader_bindings") or []:
            bindings.append({
                "type": lb.get("leader_type", "LEADER"),
                "leader_type": lb.get("leader_type", "LEADER"),
                "tip": lb.get("tip"),
                "text": lb.get("text", ""),
                "target_handle": lb.get("target_handle"),
                "target_type": lb.get("target_type"),
                "target_layer": lb.get("target_layer"),
                "distance": lb.get("target_distance"),
                "target_distance": lb.get("target_distance"),
            })

        loops_out: list[dict[str, Any]] = []
        for idx, lp in enumerate(data.get("top_loops") or [], 1):
            bb = lp.get("bbox") or [0.0, 0.0, 0.0, 0.0]
            perim = lp.get("perimeter_cad")
            if perim is None and len(bb) == 4:
                perim = round(2.0 * (abs(float(bb[2]) - float(bb[0])) + abs(float(bb[3]) - float(bb[1]))), 2)
            lbl = lp.get("label")
            loops_out.append({
                "loop_id": int(lp.get("index", idx)),
                "source": lp.get("source", "polyline"),
                "layer": lp.get("layer", "0"),
                "area_cad": float(lp.get("area_cad") or 0.0),
                "area_m2": lp.get("area_m2"),
                "perimeter_cad": perim or 0.0,
                "bbox": bb,
                "enclosed_labels": [lbl] if lbl else [],
            })

        insunits_name = data.get("insunits_name") or "unitless"
        area_checks: list[dict[str, Any]] = []
        for idx, chk in enumerate(data.get("area_checks") or [], 1):
            area_checks.append({
                "loop_id": idx,
                "source": chk.get("text", ""),
                "claimed_m2": chk.get("claimed_m2"),
                "computed_m2": chk.get("matched_loop_area_m2"),
                "unit_scale": insunits_name,
                "deviation_pct": chk.get("rel_diff_pct"),
                "status": chk.get("status", "unknown"),
            })

        mismatch_cnt = sum(1 for c in area_checks if c.get("status") == "mismatch")
        active_ly = data.get("active_layout", "Model")
        tf.update({
            "layout": active_ly,
            "suspects": len(suspects),
            "loops": int(data.get("closed_loops_count") or 0),
            "used_rust": True,
        })
        res_audit: dict[str, Any] = {
            "source": str(src_p),
            "layout": active_ly,
            "ucs_rotation_straightened_deg": float(data.get("ucs_deg") or 0.0),
            "engine": "rust",
            "dimensions": {
                "checked_count": int(data.get("total_dims") or 0),
                "inferred_scale": inferred_scale,
                "scale_clusters": data.get("scale_clusters") or [],
                "manual_override_count": sum(1 for s in suspects if s["is_manual_override"]),
                "suspect_count": len(suspects),
                "suspects": suspects,
            },
            "semantic_graph": {
                "graph_stats": {
                    "nodes": len(bindings) * 2,
                    "edges": len(bindings),
                    "connected_components": len(bindings),
                },
                "leader_bindings": bindings,
                "leaders_total": int(data.get("leaders_total", len(bindings))),
                "leaders_truncated": bool(data.get("leaders_truncated", False)),
            },
            "closed_loops": {
                "loop_count": int(data.get("closed_loops_count") or 0),
                "mismatch_count": mismatch_cnt,
                "truncated": bool(data.get("loops_truncated", False)),
                "loops_total": int(data.get("loops_total", len(loops_out))),
                "open_segments_processed": int(data.get("open_segments_processed") or 0),
                "stitched_open_cycles": int(data.get("stitched_open_cycles") or 0),
                "overlay_shapes_count": int(data.get("overlay_shapes_count") or 0),
                "total_net_area_cad": float(data.get("total_net_area_cad") or 0.0),
                "loops": loops_out,
                "area_cross_checks": area_checks,
            },
            "insunits": data.get("insunits"),
            "insunits_name": insunits_name,
        }
        if probe_unsafe or data.get("needs_oda_fallback"):
            res_audit["needs_oda_fallback"] = True
        return res_audit


def _cluster_rust_changes(changes: list[dict[str, Any]]) -> list[dict[str, Any]]:
    clusters: list[dict[str, Any]] = []
    for ch in changes[:200]:
        bb = ch.get("bbox")
        if not isinstance(bb, (list, tuple)) or len(bb) != 4:
            continue
        x0, y0, x1, y1 = (float(bb[0]), float(bb[1]), float(bb[2]), float(bb[3]))
        placed = False
        for cl in clusters:
            cx0, cy0, cx1, cy1 = cl["bbox"]
            pad = max(25.0, max(cx1 - cx0, cy1 - cy0) * 0.25)
            if not (x1 < cx0 - pad or x0 > cx1 + pad or y1 < cy0 - pad or y0 > cy1 + pad):
                cl["bbox"] = [round(min(cx0, x0), 2), round(min(cy0, y0), 2), round(max(cx1, x1), 2), round(max(cy1, y1), 2)]
                cl["count"] += 1
                placed = True
                break
        if not placed:
            clusters.append({
                "bbox": [round(x0, 2), round(y0, 2), round(x1, 2), round(y1, 2)],
                "count": 1,
                "summary": f"{ch.get('status', 'changed')} {ch.get('entity_type', '')}".strip(),
            })
    return clusters


def try_rust_diff(
    src_old: Path,
    src_new: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    tol: float | None = None,
    out_pdf: str | Path | None = None,
    out_jpg: str | Path | None = None,
    auto_align: bool = False,
    engine: str = "auto",
) -> dict[str, Any] | None:
    """Run pure-Rust 3-tier revision diff (`diff_files`) and map into Python diff schema."""
    ctx = _should_use_rust(engine)
    if ctx is None:
        return None
    mod, force = ctx
    if not hasattr(mod, "diff_files"):
        return None

    pdf_p = Path(out_pdf).expanduser().resolve() if out_pdf is not None else None
    jpg_p = Path(out_jpg).expanduser().resolve() if out_jpg is not None else None
    eff_tol = float(tol if tol is not None else 5.0)

    with trace_stage("rust.diff", old=src_old.name, new=src_new.name) as tf:
        try:
            raw = mod.diff_files(
                str(src_old),
                str(src_new),
                layout,
                bool(auto_rotate),
                eff_tol,
                str(pdf_p) if pdf_p is not None else None,
                str(jpg_p) if jpg_p is not None else None,
                bool(auto_align),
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
        probe_unsafe = _probe_is_unsafe(probe)
        if probe_unsafe and not force and _legacy_fallback_available(src_old) and _legacy_fallback_available(src_new):
            tf["fallback_reason"] = "probe_unsafe"
            return None

        changes = data.get("changes") or []
        ly = data.get("layout", "Model")
        counts = {
            "unchanged": int(data.get("unchanged") or 0),
            "added": int(data.get("added") or 0),
            "removed": int(data.get("removed") or 0),
            "modified": int(data.get("modified") or 0),
        }

        block_deltas: dict[str, Any] = {"counts": {}, "changed": []}
        if hasattr(mod, "stats_file"):
            try:
                so = json.loads(mod.stats_file(str(src_old), layout, bool(auto_rotate), None, None))
                sn = json.loads(mod.stats_file(str(src_new), layout, bool(auto_rotate), None, None))
                bo = {r["block"]: int(r["count"]) for r in (so.get("by_block") or [])}
                bn = {r["block"]: int(r["count"]) for r in (sn.get("by_block") or [])}
                for blk in sorted(set(bo) | set(bn)):
                    co, cn = bo.get(blk, 0), bn.get(blk, 0)
                    delta = cn - co
                    block_deltas["counts"][blk] = {"old": co, "new": cn, "delta": delta}
                    if delta != 0:
                        block_deltas["changed"].append({"block": blk, "old": co, "new": cn, "delta": delta})
            except Exception:
                logger.debug("rust.diff stats_file failed", exc_info=True)

        table_diffs: dict[str, Any] = {
            "matched_unchanged": 0,
            "modified_tables": [],
            "added_tables": [],
            "removed_tables": [],
        }
        if hasattr(mod, "inspect_file"):
            try:
                from .diff import _diff_tables

                io = json.loads(mod.inspect_file(str(src_old), layout, bool(auto_rotate)))
                inew = json.loads(mod.inspect_file(str(src_new), layout, bool(auto_rotate)))
                tables_old = list(io.get("native_tables") or []) + list(io.get("grid_tables") or [])
                tables_new = list(inew.get("native_tables") or []) + list(inew.get("grid_tables") or [])
                if tables_old or tables_new:
                    table_diffs = _diff_tables(tables_old, tables_new)
            except Exception:
                logger.debug("rust.diff table_diffs failed", exc_info=True)

        tf.update({**counts, "used_rust": True})
        res_diff: dict[str, Any] = {
            "source_old": str(src_old),
            "source_new": str(src_new),
            "layout_old": ly,
            "layout_new": ly,
            "engine": "rust",
            "redline_pdf": data.get("redline_pdf"),
            "redline_jpg": data.get("redline_jpg"),
            "redline_dxf": None,
            "counts": counts,
            "changes": changes,
            "change_clusters": _cluster_rust_changes(changes),
            "table_diffs": table_diffs,
            "block_deltas": block_deltas,
            "changes_truncated": bool(data.get("changes_truncated", False)),
            "revclouds_truncated": bool(data.get("revclouds_truncated", False)),
            "total_changes": int(data.get("total_changes", len(changes))),
        }
        if data.get("alignment") is not None:
            res_diff["alignment"] = data["alignment"]
        if probe_unsafe or data.get("needs_oda_fallback"):
            res_diff["needs_oda_fallback"] = True
        return res_diff


def try_rust_match_symbol(
    src_p: Path,
    sample_bbox: tuple[float, float, float, float],
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    min_score: float = 0.85,
    allow_scale: bool = False,
    allow_mirror: bool = False,
    layers: list[str] | None = None,
    limit: int = 200,
) -> dict[str, Any]:
    """Run pure-Rust geometric template matcher (`match_symbol_json`)."""
    fn = _require_rust_fn("match_symbol_json")
    raw = fn(
        str(src_p),
        (float(sample_bbox[0]), float(sample_bbox[1]), float(sample_bbox[2]), float(sample_bbox[3])),
        layout,
        bool(auto_rotate),
        float(min_score),
        bool(allow_scale),
        bool(allow_mirror),
        list(layers) if layers else None,
        int(limit),
    )
    return json.loads(raw)


def _require_rust_fn(fn_name: str, alt_name: str | None = None) -> Any:
    mod = _get_rust_mod()
    if mod is None:
        raise RuntimeError("cadpeek._rust_core extension is not available")
    fn = getattr(mod, fn_name, None) or (getattr(mod, alt_name, None) if alt_name else None)
    if fn is None:
        raise RuntimeError(f"cadpeek._rust_core.{fn_name} is not available in this build")
    return fn


def try_rust_query(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    bbox: tuple[float, float, float, float] | None = None,
    layers: list[str] | None = None,
    etypes: list[str] | None = None,
    block_name: str | None = None,
    include_points: bool = False,
    limit: int = 500,
) -> dict[str, Any]:
    """Query normalized scene entities with RTree spatial & attribute filters."""
    fn = _require_rust_fn("query_file")
    opt = _optional_kwargs(fn, auto_rotate=bool(auto_rotate))
    raw = fn(
        str(src_p),
        layout,
        _bbox4(bbox),
        list(layers) if layers else None,
        list(etypes) if etypes else None,
        block_name,
        bool(include_points),
        int(limit),
        **opt,
    )
    return json.loads(raw)


def try_rust_block_instances(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    block_filter: str | None = None,
    bbox: tuple[float, float, float, float] | None = None,
    layer_filter: str | None = None,
    limit: int = 500,
) -> dict[str, Any]:
    """List expanded block & MINSERT instances with ATTRIBs and spatial filter."""
    fn = _require_rust_fn("block_instances_file")
    opt = _optional_kwargs(fn, auto_rotate=bool(auto_rotate))
    raw = fn(
        str(src_p),
        layout,
        block_filter,
        _bbox4(bbox),
        layer_filter,
        int(limit),
        **opt,
    )
    return json.loads(raw)


def try_rust_loops(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    layers: list[str] | None = None,
    bbox: tuple[float, float, float, float] | None = None,
    min_area: float = 0.0,
    include_vertices: bool = False,
    limit: int = 200,
) -> dict[str, Any]:
    """Extract closed polygon loops, net union areas, and contained texts."""
    fn = _require_rust_fn("loops_file")
    opt = _optional_kwargs(fn, auto_rotate=bool(auto_rotate))
    raw = fn(
        str(src_p),
        layout,
        list(layers) if layers else None,
        _bbox4(bbox),
        float(min_area),
        bool(include_vertices),
        int(limit),
        **opt,
    )
    return json.loads(raw)


def try_rust_svg(
    src_p: Path,
    out_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    theme: str = "color",
    bbox: tuple[float, float, float, float] | None = None,
    max_px: int = 1600,
    ctb: str | Path | None = None,
) -> dict[str, Any]:
    """Export layer-grouped vector SVG natively in pure Rust."""
    fn = _require_rust_fn("export_svg_file", "export_svg_json")
    raw = fn(
        str(src_p),
        str(out_p),
        layout,
        bool(auto_rotate),
        _rust_theme(theme),
        _bbox4(bbox),
        int(max_px),
        _resolve_ctb_arg(ctb),
    )
    return json.loads(raw)


def try_rust_health(
    src_p: Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """Compute objective CAD drawing hygiene & structural completeness score (0-100)."""
    fn = _require_rust_fn("health_file", "compute_health_json")
    raw = fn(str(src_p), layout, bool(auto_rotate))
    return json.loads(raw)


def try_rust_annotate(
    src_p: Path,
    out_p: Path,
    *,
    notes: list[dict[str, Any]] | None = None,
    include_audit: bool = False,
    layer: str | None = None,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """Write non-destructive UTF-8 DXF review annotations onto a dedicated layer."""
    fn = _require_rust_fn("annotate_file", "annotate_review_dxf_json")
    notes_json = json.dumps(list(notes or []), ensure_ascii=False)
    opt = _optional_kwargs(fn, layout=layout, auto_rotate=bool(auto_rotate))
    raw = fn(str(src_p), str(out_p), notes_json, bool(include_audit), layer, **opt)
    return json.loads(raw)


def try_rust_axes(src_p: Path, *, layout: str = "auto", auto_rotate: bool = True) -> dict[str, Any]:
    """[AEC Domain] Extract structural axis grid (1..N, A..Z)."""
    fn = _require_rust_fn("axes_json")
    return json.loads(fn(str(src_p), layout, bool(auto_rotate)))


def try_rust_cross_check(src_p: Path, *, layout: str = "auto", auto_rotate: bool = True) -> dict[str, Any]:
    """[AEC Domain] Reconcile Door/Window/Equipment schedules against plan occurrences."""
    fn = _require_rust_fn("cross_check_json")
    return json.loads(fn(str(src_p), layout, bool(auto_rotate)))


def try_rust_overlay_check(
    files: list[Path],
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    base_layers: list[str] | None = None,
    other_layers: list[str] | None = None,
    clash_tol: float = 0.0,
    limit: int = 200,
) -> dict[str, Any]:
    """[AEC Domain] Align 2..N discipline drawings via shared axis grid and detect clashes."""
    fn = _require_rust_fn("overlay_check_json")
    return json.loads(
        fn(
            [str(p) for p in files],
            layout,
            bool(auto_rotate),
            list(base_layers) if base_layers else None,
            list(other_layers) if other_layers else None,
            float(clash_tol),
            int(limit),
        )
    )


def try_rust_pmi(src_p: Path, *, layout: str = "auto", auto_rotate: bool = True) -> dict[str, Any]:
    """[MCAD Domain] Extract GD&T frames, ISO 286 fits, threads, chamfers & roughness."""
    fn = _require_rust_fn("pmi_json")
    return json.loads(fn(str(src_p), layout, bool(auto_rotate)))
