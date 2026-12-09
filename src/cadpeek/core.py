# -*- coding: utf-8 -*-
"""cadpeek.core — Orchestrator routing CAD operations through pure-Rust `_rust_core` with optional legacy fallback."""

from __future__ import annotations

import json
import logging
import math
import os
import re
import shutil
import sqlite3
import sys
import tempfile
import threading
import time
from collections import Counter, OrderedDict, defaultdict
from pathlib import Path
from typing import TYPE_CHECKING, Any, NamedTuple

from .cache_store import SpatialIndexCache, ensure_dxf, file_sha256, prune_cache
from .config import (
    find_cjk_fonts,
    find_font_dirs,
    find_oda_binary,
    get_cache_dir,
    get_cache_max_bytes,
    primary_cjk_font_name,
    resolve_ctb_path,
)
from .renderer import norm_to_world, pdf_bytes_to_jpg_regions, render_layout
from .telemetry import trace_stage
from .text import (
    aci_label,
    apply_font_styles,
    decode_cad_text,
    decode_mtext_preserve_layout,
    group_text_rows,
    load_decoded_doc,
    stitch_vertical_cjk,
)

if TYPE_CHECKING:
    from ezdxf.math import Matrix44

logger = logging.getLogger(__name__)


class PreparedDoc(NamedTuple):
    src: Path
    dxf_path: Path
    sig: str
    doc: Any
    layer_states: dict[str, dict]
    layout: Any
    ucs_deg: float
    rot_mat: Matrix44 | None
    probe: dict[str, Any]
    assets: dict[str, Any]
    embedded_xrefs: list[str]


def _validate_src_file(file: str | Path) -> Path:
    src_p = Path(file).expanduser().resolve()
    if not src_p.exists():
        raise FileNotFoundError(f"File not found: {src_p}")
    if src_p.stat().st_size == 0:
        raise ValueError(f"Empty / corrupted 0-byte CAD file: {src_p}")
    return src_p


def _legacy_ezdxf_available() -> bool:
    try:
        import importlib.util

        return importlib.util.find_spec("ezdxf") is not None
    except Exception:
        logger.debug("_legacy_ezdxf_available check failed", exc_info=True)
        return False


def _require_legacy_deps(*pkgs: str) -> None:
    """Raise a clear RuntimeError if optional `[legacy]` Python dependencies are missing."""
    import importlib.util

    missing: list[str] = []
    for pkg in pkgs:
        try:
            if importlib.util.find_spec(pkg) is None:
                missing.append(pkg)
        except Exception:
            missing.append(pkg)
    if missing:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package(s): {', '.join(missing)}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        )


class _InvalidRegexError(re.error, ValueError):
    """Regex syntax error compatible with both `re.error` and `ValueError` callers."""


def _compile_search_pattern(pattern: str, regex: bool = True) -> tuple[str, re.Pattern[str]]:
    eff_pattern = pattern if regex else re.escape(pattern)
    try:
        return eff_pattern, re.compile(eff_pattern, re.IGNORECASE)
    except re.error as exc:
        raise _InvalidRegexError(f"Invalid regex pattern: {exc.msg}", exc.pattern, exc.pos) from exc


def _merge_font_dirs(font_dirs: list[Path] | list[str] | None) -> list[Path] | None:
    if font_dirs is None:
        return None
    seen, out = set(), []
    for p in [Path(d).expanduser() for d in font_dirs] + find_font_dirs():
        rp = p.resolve() if p.exists() else p
        if rp not in seen:
            seen.add(rp)
            out.append(p)
    return out


def _load_ctb_map(ctb: str | Path | None) -> dict[int, dict[str, Any]] | None:
    p = resolve_ctb_path(ctb)
    if p is None:
        return None
    from .renderer import parse_ctb

    return parse_ctb(p)


def detect_ucs_rotation_deg(doc, layout_obj, layer_states: dict) -> float:
    """Detect rotated ModelSpace custom UCS ($UCSXDIR) when visible texts align with it."""
    from .geometry import entity_visible

    if layout_obj.name != "Model":
        return 0.0
    ux = doc.header.get("$UCSXDIR", None)
    if ux is None:
        return 0.0
    try:
        ang = math.degrees(math.atan2(float(ux[1]), float(ux[0]))) % 360.0
    except Exception:
        logger.debug("Invalid $UCSXDIR in layout %s", layout_obj.name, exc_info=True)
        return 0.0
    if not (1.0 <= ang <= 359.0):
        return 0.0
    vis_rots = [
        round(float(getattr(e.dxf, "rotation", 0.0)) % 360.0)
        for e in layout_obj
        if entity_visible(e, layer_states) and e.dxftype() in ("TEXT", "MTEXT")
    ]
    if not vis_rots:
        return 0.0
    near_ucs = sum(1 for r in vis_rots if min(abs(r - ang), 360 - abs(r - ang)) <= 5.0)
    near_zero = sum(1 for r in vis_rots if min(r, 360 - r) <= 5.0)
    return round(ang, 2) if near_ucs >= max(3, int(len(vis_rots) * 0.45)) and near_ucs > near_zero else 0.0


def resolve_layout(doc, layout_arg: str, layer_states: dict):
    """Resolve explicit layout name or auto-select ModelSpace / richest PaperSpace."""
    from .geometry import entity_visible

    if layout_arg and layout_arg.lower() != "auto":
        for ly in doc.layouts:
            if ly.name == layout_arg or decode_cad_text(ly.name) == layout_arg:
                return ly
        raise ValueError(f"Layout '{layout_arg}' not found. Available: {[decode_cad_text(l.name) for l in doc.layouts]}")
    msp = doc.modelspace()
    ann = ("TEXT", "MTEXT", "DIMENSION", "ACAD_TABLE", "INSERT")
    if sum(1 for e in msp if entity_visible(e, layer_states) and e.dxftype() in ann) == 0:
        best_ps = max((l for l in doc.layouts if l.name != "Model"), key=lambda l: len(l), default=None)
        if best_ps is not None and len(best_ps) > 0:
            return best_ps
    return msp


_DOC_MEM_LOCK = threading.RLock()
_DOC_MEM_CACHE: OrderedDict[tuple[Any, ...], tuple[Any, dict[str, Any], list[str], dict[str, Any]]] = OrderedDict()


def _mem_cache_limit() -> int:
    raw = os.environ.get("CADPEEK_MEM_CACHE_DOCS", "2").strip()
    try:
        return max(0, int(raw))
    except ValueError:
        return 2


def clear_doc_cache() -> None:
    """Clear both in-process parsed DXF LRU cache and native Rust document LRU cache."""
    with _DOC_MEM_LOCK:
        _DOC_MEM_CACHE.clear()
    from .rust_bridge import clear_rust_doc_cache

    clear_rust_doc_cache()


def _doc_cache_key(
    sig: str,
    dxf_path: Path,
    eff_fonts: list[Path] | None,
    embed_xrefs: bool,
    cache_slot: str,
) -> tuple[Any, ...] | None:
    try:
        st = dxf_path.stat()
    except OSError:
        return None
    font_key = tuple(str(p) for p in eff_fonts) if eff_fonts is not None else None
    return (str(sig), str(dxf_path), st.st_size, font_key, bool(embed_xrefs), str(cache_slot))


def _promote_doc_cache_slot(
    sig: str,
    dxf_path: Path,
    eff_fonts: list[Path] | None,
    embed_xrefs: bool,
    from_slot: str,
    to_slot: str,
) -> None:
    if from_slot == to_slot:
        return
    limit = _mem_cache_limit()
    k_from = _doc_cache_key(sig, dxf_path, eff_fonts, embed_xrefs, from_slot)
    k_to = _doc_cache_key(sig, dxf_path, eff_fonts, embed_xrefs, to_slot)
    if k_from is None:
        return
    with _DOC_MEM_LOCK:
        val = _DOC_MEM_CACHE.pop(k_from, None)
        if val is not None and k_to is not None and limit > 0:
            _DOC_MEM_CACHE[k_to] = val
            _DOC_MEM_CACHE.move_to_end(k_to)
            while len(_DOC_MEM_CACHE) > limit:
                _DOC_MEM_CACHE.popitem(last=False)


def prepare_doc_and_layout(
    src: str | Path,
    layout_arg: str = "auto",
    auto_rotate: bool = True,
    cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None,
    embed_xrefs: bool = True,
    cache_slot: str = "raw",
) -> PreparedDoc:
    """Legacy ezdxf path: probe DWG, convert/cache DXF, decode text/fonts, embed XREFs, resolve layout/UCS."""
    _require_legacy_deps("ezdxf")
    try:
        from ezdxf.math import Matrix44
    except ImportError as exc:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package: {exc.name or 'ezdxf'}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        ) from exc

    from .geometry import get_layer_states
    from .xrefs import embed_local_xrefs, find_companion_assets, probe_dwg_header

    src_p = _validate_src_file(src)
    xref_sandbox = os.environ.get("CADPEEK_XREF_SANDBOX", "").strip()
    xref_sandbox_lower = xref_sandbox.lower()
    eff_embed_xrefs = bool(embed_xrefs) and xref_sandbox_lower != "disabled"
    with trace_stage("doc.prepare", file=src_p.name, cache_slot=cache_slot) as tf:
        probe = probe_dwg_header(src_p)
        tf["dwg_ver"] = probe.get("version_code") or src_p.suffix.lower()
        tf["tianzheng"] = bool(probe.get("tianzheng_suspected"))
        dxf_path, sig = ensure_dxf(src_p, cache_dir=cache_dir)
        eff_fonts = _merge_font_dirs(font_dirs)

        limit = _mem_cache_limit()
        cache_key = _doc_cache_key(sig, dxf_path, eff_fonts, eff_embed_xrefs, cache_slot) if limit > 0 else None
        cached_entry = None
        if cache_key is not None:
            with _DOC_MEM_LOCK:
                cached_entry = _DOC_MEM_CACHE.get(cache_key)
                if cached_entry is not None:
                    _DOC_MEM_CACHE.move_to_end(cache_key)

        tf["mem_cache_hit"] = cached_entry is not None
        if cached_entry is not None:
            doc, assets, embedded_xrefs, meta = cached_entry
        else:
            try:
                doc = load_decoded_doc(dxf_path, font_dirs=eff_fonts)
            except ImportError as exc:
                raise RuntimeError(
                    f"Legacy CAD fallback requires missing optional package: {exc.name or 'ezdxf'}. "
                    "Install optional extras: pip install maiyulao-cad[legacy]"
                ) from exc
            assets = find_companion_assets(src_p, doc)
            embedded_xrefs = []
            if eff_embed_xrefs:
                t_xr = time.perf_counter()
                sdir = src_p.parent
                if xref_sandbox_lower.startswith("strict:"):
                    strict_dir = Path(xref_sandbox[7:]).expanduser().resolve()
                    search_dirs = [strict_dir] if strict_dir.is_dir() else []
                else:
                    search_dirs = [sdir, sdir / "xref", sdir / "XREF", sdir / "images"]
                embedded_xrefs = embed_local_xrefs(
                    doc,
                    search_dirs,
                    convert_dwg_fn=lambda p: ensure_dxf(p, cache_dir=cache_dir)[0],
                )
                if embedded_xrefs:
                    for bname in embedded_xrefs:
                        for be in doc.blocks.get(bname) or ():
                            if be.dxftype() in ("TEXT", "ATTRIB", "ATTDEF"):
                                be.dxf.text = decode_cad_text(be.dxf.text)
                            elif be.dxftype() == "MTEXT":
                                be.text = decode_mtext_preserve_layout(be.text)
                    apply_font_styles(doc, font_dirs=eff_fonts)
                tf["xref_ms"] = round((time.perf_counter() - t_xr) * 1000.0, 1)
            meta = {"layer_states": get_layer_states(doc), "layouts": {}, "ucs": {}}
            if cache_key is not None and limit > 0:
                dxf_size = dxf_path.stat().st_size if dxf_path.exists() else 0
                with _DOC_MEM_LOCK:
                    if dxf_size > 50 * 1024 * 1024:
                        _DOC_MEM_CACHE.clear()
                    _DOC_MEM_CACHE[cache_key] = (doc, assets, embedded_xrefs, meta)
                    _DOC_MEM_CACHE.move_to_end(cache_key)
                    while len(_DOC_MEM_CACHE) > limit:
                        _DOC_MEM_CACHE.popitem(last=False)

        tf["embedded_xrefs"] = len(embedded_xrefs)
        layer_states = meta["layer_states"]
        ly = meta["layouts"].get(layout_arg)
        if ly is None:
            ly = resolve_layout(doc, layout_arg, layer_states)
            meta["layouts"][layout_arg] = ly
        if auto_rotate:
            ucs_deg = meta["ucs"].get(ly.name)
            if ucs_deg is None:
                ucs_deg = detect_ucs_rotation_deg(doc, ly, layer_states)
                meta["ucs"][ly.name] = ucs_deg
        else:
            ucs_deg = 0.0
        rot_mat = Matrix44.z_rotate(-math.radians(ucs_deg)) if abs(ucs_deg) > 1.0 else None
        tf["layout"] = decode_cad_text(ly.name)
        tf["ucs_deg"] = ucs_deg
        return PreparedDoc(src_p, dxf_path, sig, doc, layer_states, ly, ucs_deg, rot_mat, probe, assets, embedded_xrefs)


def _extract_dim_entry(doc, e, ly: str, aci: int, rot_mat: Matrix44 | None) -> dict[str, Any] | None:
    from .geometry import rot_pt

    ov = decode_cad_text(getattr(e.dxf, "text", "").strip())
    try:
        meas = e.get_measurement()
        meas_val = round(float(meas), 3) if isinstance(meas, (int, float)) else None
    except Exception:
        logger.debug("Dimension get_measurement failed on layer %s", ly, exc_info=True)
        meas_val = None
    shown = ""
    gname = getattr(e.dxf, "geometry", None)
    if gname and gname in doc.blocks:
        for be in doc.blocks.get(gname):
            if be.dxftype() == "MTEXT":
                shown = re.sub(r"\s+", " ", decode_cad_text(be.plain_text())).strip()
                break
            if be.dxftype() == "TEXT":
                shown = decode_cad_text(be.dxf.text).strip()
                break
    shown = shown or (ov if (ov and ov != "<>") else (str(meas_val) if meas_val is not None else ""))
    if not shown:
        return None
    rx, ry = rot_pt(float(e.dxf.text_midpoint.x), float(e.dxf.text_midpoint.y), rot_mat)
    return {"x": round(rx, 2), "y": round(ry, 2), "shown": shown, "override": ov, "measured_cad": meas_val, "layer": ly, "aci": aci}


def extract_content(doc, layout_obj, layer_states: dict, rot_mat: Matrix44 | None = None) -> dict[str, Any]:
    """Legacy ezdxf extractor: texts, dimensions, ACAD_TABLEs, LINE+TEXT grid tables, vertical labels & warnings."""
    from .geometry import (
        entity_aci,
        entity_visible,
        extract_grid_tables,
        ocs_pt_2d,
        rot_pt,
        silent_virtual_entities,
    )

    texts, dims, native_tables = [], [], []
    warnings: dict[str, list[Any]] = defaultdict(list)

    def _txt(rx: float, ry: float, txt: str, et: str, ly: str, aci: int, h: float = 0.0) -> dict[str, Any]:
        return {"x": round(rx, 2), "y": round(ry, 2), "text": txt, "type": et, "layer": ly, "aci": aci, "height": round(h, 2)}

    def visit(entities, depth: int = 0, parent_aci: int | None = None) -> None:
        if depth > 6:
            return
        for e in entities:
            if not entity_visible(e, layer_states):
                continue
            t, ly, aci = e.dxftype(), getattr(e.dxf, "layer", "0"), entity_aci(e, layer_states, parent_aci=parent_aci)
            if t == "TEXT" and (txt := decode_cad_text(e.dxf.text).strip()):
                rx, ry = rot_pt(*ocs_pt_2d(e, float(e.dxf.insert.x), float(e.dxf.insert.y)), rot_mat)
                texts.append(_txt(rx, ry, txt, t, ly, aci, float(getattr(e.dxf, "height", 0.0))))
            elif t == "MTEXT" and (txt := re.sub(r"\s+", " ", decode_cad_text(e.plain_text())).strip()):
                rx, ry = rot_pt(float(e.dxf.insert.x), float(e.dxf.insert.y), rot_mat)
                texts.append(_txt(rx, ry, txt, t, ly, aci, float(getattr(e.dxf, "char_height", 0.0))))
            elif t == "MULTILEADER":
                try:
                    mc = e.context.mtext
                    if mc and mc.default_content and (txt := re.sub(r"\s+", " ", decode_cad_text(mc.default_content)).strip()):
                        texts.append(_txt(*rot_pt(float(mc.insert.x), float(mc.insert.y), rot_mat), txt, t, ly, aci))
                except Exception:
                    logger.debug("Failed to extract MULTILEADER text on layer %s", ly, exc_info=True)
            elif t == "ACAD_TABLE":
                t_cells = [
                    _txt(
                        *(rot_pt(float(ve.dxf.insert.x), float(ve.dxf.insert.y), rot_mat) if ve.dxftype() == "MTEXT"
                          else rot_pt(*ocs_pt_2d(ve, float(ve.dxf.insert.x), float(ve.dxf.insert.y)), rot_mat)),
                        txt, "ACAD_TABLE_CELL", ly, aci,
                    )
                    for ve in silent_virtual_entities(e)
                    if (ve.dxftype() == "MTEXT" and (txt := re.sub(r"\s+", " ", decode_cad_text(ve.plain_text())).strip()))
                    or (ve.dxftype() == "TEXT" and (txt := decode_cad_text(ve.dxf.text).strip()))
                ]
                if t_cells:
                    xs, ys = [c["x"] for c in t_cells], [c["y"] for c in t_cells]
                    native_tables.append({
                        "source": "acad_table", "layer": ly,
                        "bbox": [round(min(xs), 1), round(min(ys), 1), round(max(xs), 1), round(max(ys), 1)],
                        "cell_count": len(t_cells), "rows": [r["line"] for r in group_text_rows(t_cells, y_tol=2.5)],
                    })
                    texts.extend(t_cells)
            elif t == "DIMENSION" and (d_entry := _extract_dim_entry(doc, e, ly, aci, rot_mat)):
                dims.append(d_entry)
            elif t == "INSERT":
                for a in e.attribs:
                    if txt := decode_cad_text(a.dxf.text).strip():
                        texts.append(_txt(
                            *rot_pt(float(a.dxf.insert.x), float(a.dxf.insert.y), rot_mat),
                            txt, "ATTRIB", a.dxf.layer, entity_aci(a, layer_states, parent_aci=aci),
                        ))
                blk = doc.blocks.get(e.dxf.name)
                if blk and any(be.dxftype() in ("TEXT", "MTEXT", "INSERT", "MULTILEADER", "ACAD_TABLE", "DIMENSION") for be in blk):
                    visit(silent_virtual_entities(e), depth + 1, parent_aci=aci)
            elif t in ("OLE2FRAME", "IMAGE", "UNDERLAY", "PDFUNDERLAY", "WIPEOUT"):
                info: dict[str, Any] = {"layer": ly}
                if t == "IMAGE" and (h := getattr(e.dxf, "image_def_handle", None)) and h in doc.entitydb:
                    info["filename"] = getattr(doc.entitydb[h].dxf, "filename", "")
                if hasattr(e.dxf, "insert"):
                    info["pos"] = [round(v, 1) for v in rot_pt(float(e.dxf.insert.x), float(e.dxf.insert.y), rot_mat)]
                warnings[t].append(info)
            elif t in ("3DSOLID", "3DFACE", "MESH", "SURFACE", "POLYFACE"):
                warnings["3D_GEOM"].append(t)

    visit(layout_obj)
    if xrefs := [b.name for b in doc.blocks if getattr(b.block, "is_xref", False)]:
        warnings["XREF"] = xrefs

    texts.sort(key=lambda d: (-d["y"], d["x"]))
    dedup: list[dict[str, Any]] = []
    cell_size = 0.5
    grid_buckets: dict[tuple[int, int, str], list[tuple[float, float]]] = defaultdict(list)
    for it in texts:
        x = float(it["x"])
        y = float(it["y"])
        txt = it["text"]
        gx = math.floor(x / cell_size)
        gy = math.floor(y / cell_size)
        dup = False
        for dx in (-1, 0, 1):
            for dy in (-1, 0, 1):
                for ox, oy in grid_buckets.get((gx + dx, gy + dy, txt), ()):
                    if abs(x - ox) < cell_size and abs(y - oy) < cell_size:
                        dup = True
                        break
                if dup:
                    break
            if dup:
                break
        if not dup:
            grid_buckets[(gx, gy, txt)].append((x, y))
            dedup.append(it)
    dims.sort(key=lambda d: (-d["y"], d["x"]))

    grid_tables = extract_grid_tables(
        doc, layout_obj, layer_states, dedup, rot_mat=rot_mat,
        native_table_bboxes=[t["bbox"] for t in native_tables],
    )
    return {
        "texts": dedup, "dims": dims, "tables": native_tables + grid_tables, "grid_tables": len(grid_tables),
        "vertical_labels": stitch_vertical_cjk(dedup),
        "warnings": {
            k: ({"count": len(v), "samples": v[:5]} if k != "3D_GEOM" else {"count": len(v), "types": dict(Counter(v))})
            for k, v in warnings.items()
        },
    }


def _write_json_atomic(path: Path, data: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".tmp_{path.stem}_", suffix=".json", dir=str(path.parent))
    os.close(fd)
    tmp_path = Path(tmp_name)
    try:
        tmp_path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _default_preview_path(cdir: Path, sig: str, layout_name: str, theme: str, ucs_deg: float, grid: bool) -> Path:
    ly_tag = re.sub(r"[^A-Za-z0-9_-]", "_", layout_name)[:20]
    return cdir / f"{sig}_v4_{ly_tag}{f'_{theme}' if theme != 'color' else ''}{f'_r{int(round(ucs_deg))}' if abs(ucs_deg) > 1.0 else ''}{'_grid' if grid else ''}_preview.jpg"


def _build_entity_rows(doc, layout_obj, layer_states: dict, rot_mat: Matrix44 | None) -> list[dict[str, Any]]:
    from .geometry import compute_block_local_bboxes, entity_aci, entity_bbox_2d, entity_visible

    blk_cache = compute_block_local_bboxes(doc, layer_states=layer_states)
    rows: list[dict[str, Any]] = []
    for e in layout_obj:
        if entity_visible(e, layer_states) and (handle := getattr(e.dxf, "handle", None)):
            if (eb := entity_bbox_2d(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=blk_cache)) is not None:
                rows.append({"handle": str(handle), "dxftype": e.dxftype(), "layer": getattr(e.dxf, "layer", "0"), "aci": entity_aci(e, layer_states), "bbox": eb})
    return rows


def _overview_lod_args(
    db_path: Path,
    geom: dict[str, Any],
    engine: str,
    full_hatch: bool,
) -> tuple[set[str] | None, bool]:
    bbox = geom.get("bbox")
    vis_count = int(geom.get("visible_entities") or 0)
    if engine == "pymupdf" and vis_count > 100000 and not full_hatch and bbox:
        min_span = max(float(bbox["width"]), float(bbox["height"])) * 0.0004
        handles = SpatialIndexCache.query_overview_handles(db_path, min_span)
        if handles:
            return handles, False
    return None, True


def _resolve_world_bbox_arg(
    file: str | Path,
    bbox: tuple[float, float, float, float] | list[float] | None,
    norm_bbox: tuple[float, float, float, float] | list[float] | None,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None,
) -> tuple[float, float, float, float] | None:
    if bbox is not None and norm_bbox is not None:
        raise ValueError("Provide either bbox or norm_bbox, not both")
    if norm_bbox is not None:
        if len(norm_bbox) != 4:
            raise ValueError("norm_bbox requires 4 numbers: u0,v0,u1,v1 ([0..1] top-left)")
        info = inspect_cad(
            file, layout=layout, auto_rotate=auto_rotate, no_preview=True, cache_dir=cache_dir, font_dirs=font_dirs
        )
        view_bbox = (info.get("geometry") or {}).get("bbox")
        if not view_bbox:
            raise ValueError("Cannot resolve norm_bbox: drawing has empty bounding box")
        wb = norm_to_world(tuple(float(v) for v in norm_bbox), view_bbox)
        return (min(wb[0], wb[2]), min(wb[1], wb[3]), max(wb[0], wb[2]), max(wb[1], wb[3]))
    if bbox is not None:
        if len(bbox) != 4:
            raise ValueError("bbox requires 4 numbers: xmin,ymin,xmax,ymax")
        x0, y0, x1, y1 = (float(v) for v in bbox)
        return (min(x0, x1), min(y0, y1), max(x0, x1), max(y0, y1))
    return None


def inspect_cad(
    file: str | Path, *, layout: str = "auto", auto_rotate: bool = True, preview: str | Path | None = None,
    no_preview: bool = False, theme: str = "color", engine: str = "auto", full_hatch: bool = False,
    y_tol: float = 6.5, max_px: int = 980, use_cache: bool = True, cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None, ctb: str | Path | None = None, grid: bool = False,
) -> dict[str, Any]:
    """Inspect a .dwg/.dxf, persist R*Tree SQLite index, and return full structured payload."""
    src_p = _validate_src_file(file)
    cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
    cdir.mkdir(parents=True, exist_ok=True)
    with trace_stage("inspect.pipeline", file=src_p.name, theme=theme, no_preview=no_preview) as tf:
        sig, ctb_map = file_sha256(src_p), _load_ctb_map(ctb)
        from .rust_bridge import _legacy_fallback_available, get_engine_mode, try_rust_inspect, try_rust_render

        if use_cache:
            cached, db_path = SpatialIndexCache.try_load_cached_inspect(cdir, sig, layout, auto_rotate, y_tol)
            if cached is not None and db_path is not None:
                tf["sqlite_cache_hit"] = True
                tf["vis_entities"] = (cached.get("geometry") or {}).get("visible_entities", 0)
                cached.pop("_cache_opts", None)
                cached["cache_sqlite"] = str(db_path)
                if no_preview:
                    cached["preview_jpg"] = None
                    return cached
                preview_path = Path(preview).expanduser().resolve() if preview else _default_preview_path(
                    cdir, sig, cached["active_layout"], theme, cached["ucs_rotation_straightened_deg"], grid
                )
                if not (preview_path.is_file() and preview_path.stat().st_size > 0):
                    tf["preview_rendered"] = True
                    rust_rendered = try_rust_render(
                        src_p, preview_path, layout=cached["active_layout"], auto_rotate=auto_rotate,
                        theme=theme, max_px=max_px, font_dirs=font_dirs, coord_grid=grid, ctb=ctb,
                        has_embedded_xrefs=bool(cached.get("embedded_xrefs")), engine=engine,
                    )
                    if rust_rendered is None:
                        fallback_eng = "mpl" if engine == "mpl" else "pymupdf"
                        _require_legacy_deps("ezdxf", *(() if fallback_eng == "mpl" else ("pymupdf",)))
                        render_slot = f"render:{theme}:{ctb or ''}"
                        prep = prepare_doc_and_layout(
                            src_p, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs, cache_slot=render_slot
                        )
                        geom = cached["geometry"]
                        lod_handles, preserve_hf = _overview_lod_args(db_path, geom, fallback_eng, full_hatch)
                        render_layout(
                            prep.doc, prep.layout, preview_path, fmt="jpg", theme=theme, engine=fallback_eng,
                            smart_bbox=geom["bbox"], rot_mat=prep.rot_mat, vis_count=geom["visible_entities"],
                            full_hatch=full_hatch, max_px=max_px, spatial_handles=lod_handles,
                            ctb_map=ctb_map, coord_grid=grid, preserve_hatch_and_lines=preserve_hf,
                        )
                else:
                    tf["preview_rendered"] = False
                cached["preview_jpg"] = str(preview_path)
                return cached

        tf["sqlite_cache_hit"] = False
        eng_mode = get_engine_mode()
        want_rust_inspect = (eng_mode != "ezdxf") and (engine != "ezdxf")
        if want_rust_inspect:
            rust_res = try_rust_inspect(
                src_p, sig=sig, layout=layout, auto_rotate=auto_rotate, y_tol=y_tol, cdir=cdir,
                force=(eng_mode == "rust" or engine == "rust"),
            )
            if rust_res is not None:
                payload, entity_rows, texts = rust_res
                active_name = payload["active_layout"]
                db_path = Path(payload["cache_sqlite"])
                preview_path = None if no_preview else (
                    Path(preview).expanduser().resolve() if preview
                    else _default_preview_path(cdir, sig, active_name, theme, payload["ucs_rotation_straightened_deg"], grid)
                )
                rust_render_ok = True
                if preview_path is not None and (preview or not (preview_path.is_file() and preview_path.stat().st_size > 0)):
                    rust_rendered = try_rust_render(
                        src_p, preview_path, layout=active_name, auto_rotate=auto_rotate,
                        theme=theme, max_px=max_px, font_dirs=font_dirs, coord_grid=grid, ctb=ctb,
                        engine="rust" if engine == "rust" else engine,
                    )
                    if rust_rendered is None:
                        rust_render_ok = False
                if rust_render_ok or not _legacy_fallback_available(src_p):
                    payload["preview_jpg"] = str(preview_path) if (preview_path and preview_path.is_file()) else None
                    t_sq = time.perf_counter()
                    cache_payload = {**payload, "_cache_opts": {"auto_rotate": bool(auto_rotate), "y_tol": float(y_tol)}}
                    SpatialIndexCache.write_atomic(db_path, sig, active_name, entity_rows, texts, cache_payload)
                    if layout.lower() == "auto":
                        _write_json_atomic(cdir / f"{sig}_auto_layout.json", {"layout": active_name})
                    tf["sqlite_write_ms"] = round((time.perf_counter() - t_sq) * 1000.0, 1)
                    tf.update({
                        "engine": "rust",
                        "layout": active_name,
                        "vis_entities": payload["geometry"]["visible_entities"],
                        "rtree_rows": len(entity_rows),
                        "texts": len(texts),
                    })
                    prune_cache(cdir, get_cache_max_bytes())
                    return payload

        _require_legacy_deps("ezdxf", "shapely")
        from .geometry import analyze_geometry_and_colors, detect_frames

        prep = prepare_doc_and_layout(src_p, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs, cache_slot="raw")

        t_ex = time.perf_counter()
        content = extract_content(prep.doc, prep.layout, prep.layer_states, rot_mat=prep.rot_mat)
        tf["extract_ms"] = round((time.perf_counter() - t_ex) * 1000.0, 1)
        texts, dims, tables = content["texts"], content["dims"], content["tables"]

        t_gm = time.perf_counter()
        geom = analyze_geometry_and_colors(prep.doc, prep.layout, prep.layer_states, texts, rot_mat=prep.rot_mat)
        tf["geom_ms"] = round((time.perf_counter() - t_gm) * 1000.0, 1)

        t_fr = time.perf_counter()
        frames = detect_frames(prep.doc, prep.layout, prep.layer_states, texts, rot_mat=prep.rot_mat) if geom["visible_entities"] < 150000 else []
        tf["frames_ms"] = round((time.perf_counter() - t_fr) * 1000.0, 1)
        rich_ps = [l for l in geom["layouts"] if l["raw_name"] != prep.layout.name and (l["entities"] >= 20 or l["annotations"] >= 5)]

        active_name = geom["active_layout"]
        db_path = SpatialIndexCache.db_path(cdir, prep.sig, active_name)
        t_rt = time.perf_counter()
        entity_rows = _build_entity_rows(prep.doc, prep.layout, prep.layer_states, prep.rot_mat)
        tf["rtree_rows_ms"] = round((time.perf_counter() - t_rt) * 1000.0, 1)

        preview_path = None if no_preview else (
            Path(preview).expanduser().resolve() if preview
            else _default_preview_path(cdir, prep.sig, active_name, theme, prep.ucs_deg, grid)
        )

        payload: dict[str, Any] = {
            "source": str(prep.src), "cached_dxf": str(prep.dxf_path), "sha16": prep.sig,
            "active_layout": active_name, "ucs_rotation_straightened_deg": prep.ucs_deg,
            "preview_jpg": str(preview_path) if preview_path else None,
            "geometry": geom, "frames_detected": frames, "warnings": content["warnings"],
            "rich_other_layouts": rich_ps, "acad_tables": tables, "tables": tables,
            "grid_tables": content["grid_tables"], "vertical_labels": content["vertical_labels"],
            "text_count": len(texts), "dimension_count": len(dims), "dimensions": dims[:150],
            "text_rows": group_text_rows(texts, y_tol=y_tol),
            "probe": prep.probe, "assets": prep.assets, "embedded_xrefs": prep.embedded_xrefs, "cache_sqlite": str(db_path),
        }

        t_sq = time.perf_counter()
        cache_payload = {**payload, "_cache_opts": {"auto_rotate": bool(auto_rotate), "y_tol": float(y_tol)}}
        SpatialIndexCache.write_atomic(db_path, prep.sig, active_name, entity_rows, texts, cache_payload)
        if layout.lower() == "auto":
            _write_json_atomic(cdir / f"{prep.sig}_auto_layout.json", {"layout": active_name})
        tf["sqlite_write_ms"] = round((time.perf_counter() - t_sq) * 1000.0, 1)

        tf.update({
            "layout": active_name,
            "vis_entities": geom["visible_entities"],
            "rtree_rows": len(entity_rows),
            "texts": len(texts),
            "dims": len(dims),
            "tables": len(tables),
            "frames": len(frames),
        })

        if preview_path is not None and (preview or not preview_path.exists()):
            rust_rendered = try_rust_render(
                prep.src, preview_path, layout=active_name, auto_rotate=auto_rotate,
                theme=theme, max_px=max_px, font_dirs=font_dirs, coord_grid=grid, ctb=ctb,
                has_embedded_xrefs=bool(prep.embedded_xrefs), engine=engine,
            )
            if rust_rendered is None:
                fallback_eng = "mpl" if engine == "mpl" else "pymupdf"
                if theme in ("color", "dark"):
                    _promote_doc_cache_slot(
                        prep.sig, prep.dxf_path, _merge_font_dirs(font_dirs), True, "raw", f"render:{theme}:{ctb or ''}"
                    )
                lod_handles, preserve_hf = _overview_lod_args(db_path, geom, fallback_eng, full_hatch)
                render_layout(
                    prep.doc, prep.layout, preview_path, fmt="jpg", theme=theme, engine=fallback_eng,
                    smart_bbox=geom["bbox"], rot_mat=prep.rot_mat, vis_count=geom["visible_entities"],
                    full_hatch=full_hatch, max_px=max_px, spatial_handles=lod_handles,
                    ctb_map=ctb_map, coord_grid=grid, preserve_hatch_and_lines=preserve_hf,
                )
        prune_cache(cdir, get_cache_max_bytes())
        return payload


def search_cad(
    file: str | Path, pattern: str, *, layout: str = "auto", auto_rotate: bool = True,
    context: float = 60.0, pad: float | None = None, cache_dir: Path | None = None,
    regex: bool = True,
) -> dict[str, Any]:
    """Query indexed SQLite texts, vertical labels, dimensions & tables via regex or literal substring."""
    eff_pattern, pat = _compile_search_pattern(pattern, regex=regex)
    with trace_stage("search.sqlite", file=Path(file).name, pattern=pattern, regex=regex) as tf:
        cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
        eff_pad = float(pad if pad is not None else context)
        info = inspect_cad(file, layout=layout, auto_rotate=auto_rotate, no_preview=True, cache_dir=cdir)
        active_layout, src_str = info["active_layout"], info["source"]
        ly_opt = f' --layout "{active_layout}"' if active_layout != "Model" else ""
        mk_cmd = lambda x0, y0, x1, y1: f'cadpeek crop "{src_str}"{ly_opt} --bbox={x0:.1f},{y0:.1f},{x1:.1f},{y1:.1f}'

        text_hits = [{**h, "type": h.get("etype", "TEXT"), "crop_cmd": mk_cmd(h["x"] - eff_pad, h["y"] - eff_pad, h["x"] + eff_pad, h["y"] + eff_pad)}
                     for h in SpatialIndexCache.search_texts(Path(info["cache_sqlite"]), eff_pattern)]
        vertical_hits = [v for v in info.get("vertical_labels", []) if pat.search(v.get("text", ""))]
        dim_hits = [d for d in info.get("dimensions", []) if pat.search(d.get("shown", ""))]
        table_hits = [tb for tb in info.get("tables", []) if any(pat.search(r) for r in tb.get("rows", []))]

        def _vert_cmd(v: dict[str, Any]) -> str:
            bb = v.get("bbox")
            yb = float(v.get("y_bot", bb[1] if isinstance(bb, (list, tuple)) and len(bb) == 4 else v.get("y", 0.0)))
            yt = float(v.get("y_top", bb[3] if isinstance(bb, (list, tuple)) and len(bb) == 4 else v.get("y", 0.0)))
            return mk_cmd(float(v["x"]) - eff_pad, yb - eff_pad, float(v["x"]) + eff_pad, yt + eff_pad)

        first_cmd: str | None = (
            text_hits[0]["crop_cmd"] if text_hits else
            _vert_cmd(vertical_hits[0]) if vertical_hits else
            mk_cmd(*(v + d for v, d in zip(table_hits[0]["bbox"], (-eff_pad, -eff_pad, eff_pad, eff_pad)))) if table_hits else None
        )
        tf.update({
            "text_hits": len(text_hits),
            "vertical_hits": len(vertical_hits),
            "dim_hits": len(dim_hits),
            "table_hits": len(table_hits),
        })
        return {
            "source": src_str, "layout": active_layout, "pattern": pattern, "pad": eff_pad, "context": eff_pad,
            "text_hits": text_hits, "vertical_hits": vertical_hits, "dim_hits": dim_hits, "table_hits": table_hits, "crop_cmd": first_cmd,
        }


def crop_cad(
    file: str | Path, bbox: tuple[float, float, float, float] | list[float] | None = None,
    out: str | Path | None = None, *, norm_bbox: tuple[float, float, float, float] | list[float] | None = None,
    layout: str = "auto", auto_rotate: bool = True, theme: str = "color", engine: str = "auto",
    full_hatch: bool = False, max_px: int = 1200, max_kb: int = 150, cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None, ctb: str | Path | None = None, grid: bool = False,
) -> Path:
    """Render a high-fidelity local JPEG crop using Rust direct renderer (with safe PyMuPDF fallback)."""
    if bbox is None and norm_bbox is None:
        raise ValueError("Either bbox or norm_bbox must be provided")
    with trace_stage("crop.pipeline", file=Path(file).name, theme=theme) as tf:
        cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
        info = inspect_cad(file, layout=layout, auto_rotate=auto_rotate, no_preview=True, cache_dir=cdir, font_dirs=font_dirs)

        if norm_bbox is not None:
            if len(norm_bbox) != 4:
                raise ValueError("norm_bbox requires 4 numbers: u0,v0,u1,v1 ([0..1] top-left)")
            if not (view_bbox := info["geometry"]["bbox"]):
                raise ValueError("Cannot resolve norm_bbox: drawing has empty bounding box")
            world_bbox = norm_to_world(tuple(float(v) for v in norm_bbox), view_bbox)
        else:
            assert bbox is not None
            if len(bbox) != 4:
                raise ValueError("bbox requires 4 numbers: xmin,ymin,xmax,ymax")
            world_bbox = tuple(float(v) for v in bbox)

        x0, x1 = min(world_bbox[0], world_bbox[2]), max(world_bbox[0], world_bbox[2])
        y0, y1 = min(world_bbox[1], world_bbox[3]), max(world_bbox[1], world_bbox[3])
        src_p = Path(file).expanduser().resolve()
        out_p = Path(out).expanduser().resolve() if out else (cdir / f"{info['sha16']}_v4_crop_{int(x0)}_{int(y0)}.jpg")

        from .rust_bridge import try_rust_render

        rust_rendered = try_rust_render(
            src_p, out_p, layout=info["active_layout"], auto_rotate=auto_rotate, theme=theme,
            bbox=(x0, y0, x1, y1), max_px=max_px, max_kb=max_kb, font_dirs=font_dirs,
            coord_grid=grid, ctb=ctb, has_embedded_xrefs=bool(info.get("embedded_xrefs")),
            engine=engine,
        )
        if rust_rendered is not None:
            tf.update({"engine": "rust", "size_kb": rust_rendered.get("size_kb")})
            return out_p

        mx, my = max(1.0, (x1 - x0) * 0.15), max(1.0, (y1 - y0) * 0.15)
        db_path = Path(info["cache_sqlite"])
        crop_bbox = (x0 - mx, y0 - my, x1 + mx, y1 + my)
        t_q = time.perf_counter()
        spatial_handles = SpatialIndexCache.query_handles_in_bbox(db_path, *crop_bbox)
        raw_hits = len(spatial_handles)
        preserve_hatch_and_lines = True
        lod_downgraded = False
        if raw_hits > 15000 and not full_hatch:
            preserve_hatch_and_lines = False
            lod_downgraded = True
            spatial_handles = SpatialIndexCache.query_overview_handles(
                db_path, min_span=max(x1 - x0, y1 - y0) * 0.0004, bbox=crop_bbox
            )
        tf.update({
            "rtree_query_ms": round((time.perf_counter() - t_q) * 1000.0, 1),
            "raw_handles": raw_hits,
            "final_handles": len(spatial_handles),
            "lod_downgraded": lod_downgraded,
        })

        fallback_eng = "mpl" if engine == "mpl" else "pymupdf"
        _require_legacy_deps("ezdxf", *(() if fallback_eng == "mpl" else ("pymupdf",)))
        render_slot = f"render:{theme}:{ctb or ''}"
        prep = prepare_doc_and_layout(file, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs, cache_slot=render_slot)
        vis_count = int(info.get("geometry", {}).get("visible_entities") or 0)
        return render_layout(
            prep.doc, prep.layout, out_p, fmt="jpg", theme=theme, engine=fallback_eng, bbox=(x0, y0, x1, y1),
            rot_mat=prep.rot_mat, vis_count=vis_count, full_hatch=full_hatch, max_px=max_px, max_kb=max_kb,
            spatial_handles=spatial_handles, ctb_map=_load_ctb_map(ctb), coord_grid=grid,
            preserve_hatch_and_lines=preserve_hatch_and_lines,
        )


def export_pdf(
    file: str | Path, out: str | Path | None = None, *, layout: str = "auto", auto_rotate: bool = True,
    theme: str = "color", engine: str = "auto", full_hatch: bool = False, use_cache: bool = False,
    cache_dir: Path | None = None, font_dirs: list[Path] | list[str] | None = None, ctb: str | Path | None = None,
    bbox: tuple[float, float, float, float] | list[float] | None = None,
    norm_bbox: tuple[float, float, float, float] | list[float] | None = None,
    coord_grid: bool = False,
) -> Path:
    """Export searchable vector PDF (pure-Rust krilla by default, with optional legacy PyMuPDF fallback)."""
    src = _validate_src_file(file)
    out_p = Path(out).expanduser().resolve() if out else src.with_suffix(".pdf")
    if use_cache and out_p.exists() and out_p.stat().st_size > 0:
        return out_p

    resolved_bbox = _resolve_world_bbox_arg(
        src, bbox, norm_bbox, layout=layout, auto_rotate=auto_rotate, cache_dir=cache_dir, font_dirs=font_dirs
    )

    from .rust_bridge import try_rust_pdf

    rust_pdf = try_rust_pdf(
        src,
        out_p,
        layout=layout,
        auto_rotate=auto_rotate,
        theme=theme,
        bbox=resolved_bbox,
        font_dirs=font_dirs,
        ctb=ctb,
        coord_grid=coord_grid,
        engine=engine,
    )
    if rust_pdf is not None:
        return out_p

    _require_legacy_deps("ezdxf", "pymupdf")
    try:
        import pymupdf
        from ezdxf.math import Matrix44
    except ImportError as exc:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package: {exc.name or 'ezdxf/pymupdf'}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        ) from exc

    from .geometry import compute_smart_bbox, entity_visible
    from .renderer import (
        brighten_doc_for_dark_paper,
        darken_doc_for_white_paper,
        record_layout_pymupdf,
        render_layout,
        replay_region_to_pdf_bytes,
    )

    ctb_map = _load_ctb_map(ctb)
    render_slot = f"render:{theme}:{ctb or ''}"
    fallback_eng = "mpl" if engine == "mpl" else "pymupdf"
    if layout.lower() == "all":
        prep = prepare_doc_and_layout(src, "Model", auto_rotate, cache_dir=cache_dir, font_dirs=font_dirs, cache_slot=render_slot)
        if theme == "color":
            darken_doc_for_white_paper(prep.doc, ctb_map=ctb_map)
        elif theme == "dark":
            brighten_doc_for_dark_paper(prep.doc, ctb_map=ctb_map)
        merged = pymupdf.open()
        ps_rich = [l for l in prep.doc.layouts if l.name != "Model" and len(l) >= 15]
        ordered = ps_rich + ([prep.doc.modelspace()] if len(prep.doc.modelspace()) >= 5 else []) or [prep.doc.modelspace()]
        for ly in ordered:
            ucs_deg = detect_ucs_rotation_deg(prep.doc, ly, prep.layer_states) if auto_rotate else 0.0
            rot_mat = Matrix44.z_rotate(-math.radians(ucs_deg)) if abs(ucs_deg) > 1.0 else None
            sb, _ = compute_smart_bbox(prep.doc, ly, prep.layer_states, rot_mat=rot_mat)
            tb = (sb["xmin"] - max(1.0, sb["width"] * 0.025), sb["ymin"] - max(1.0, sb["height"] * 0.025),
                  sb["xmax"] + max(1.0, sb["width"] * 0.025), sb["ymax"] + max(1.0, sb["height"] * 0.025)) if sb else None
            vis_count = sum(1 for e in ly if entity_visible(e, prep.layer_states))
            mega_fast = vis_count > 60000 and not full_hatch
            rec = record_layout_pymupdf(prep.doc, ly, theme=theme, rot_mat=rot_mat, mega_fast=mega_fast, full_hatch=full_hatch, vis_count=vis_count)
            with pymupdf.open(stream=replay_region_to_pdf_bytes(rec, target_bbox=tb, output_layers=(not mega_fast), inplace=True), filetype="pdf") as sub:
                merged.insert_pdf(sub)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        merged.save(str(out_p))
        merged.close()
        return out_p

    prep = prepare_doc_and_layout(src, layout, auto_rotate, cache_dir=cache_dir, font_dirs=font_dirs, cache_slot=render_slot)
    smart_bbox, _ = compute_smart_bbox(prep.doc, prep.layout, prep.layer_states, rot_mat=prep.rot_mat)
    vis_count = sum(1 for e in prep.layout if entity_visible(e, prep.layer_states))
    return render_layout(
        prep.doc, prep.layout, out_p, fmt="pdf", theme=theme, engine=fallback_eng, bbox=resolved_bbox,
        smart_bbox=smart_bbox, rot_mat=prep.rot_mat, vis_count=vis_count, full_hatch=full_hatch,
        ctb_map=ctb_map, coord_grid=coord_grid,
    )


def export_frames(
    file: str | Path, *, layout: str = "auto", auto_rotate: bool = True, export_dir: str | Path | None = None,
    pdf: str | Path | None = None, theme: str = "color", max_px: int = 980, max_kb: int = 150,
    cache_dir: Path | None = None, font_dirs: list[Path] | list[str] | None = None,
    ctb: str | Path | None = None, engine: str = "auto",
) -> dict[str, Any]:
    """Detect rectangular frames and optionally export each frame to JPG and/or multi-page PDF."""
    src_p = _validate_src_file(file)
    from .rust_bridge import try_rust_frames

    rust_frames = try_rust_frames(
        src_p,
        layout=layout,
        auto_rotate=auto_rotate,
        export_dir=export_dir,
        pdf=pdf,
        theme=theme,
        max_px=max_px,
        max_kb=max_kb,
        font_dirs=font_dirs,
        ctb=ctb,
        engine=engine,
    )
    if rust_frames is not None:
        return rust_frames

    _require_legacy_deps("ezdxf", "shapely", "pymupdf")
    try:
        import pymupdf
    except ImportError as exc:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package: {exc.name or 'pymupdf'}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        ) from exc

    from .geometry import detect_frames, entity_visible
    from .renderer import (
        brighten_doc_for_dark_paper,
        darken_doc_for_white_paper,
        pdf_bytes_to_jpg,
        record_layout_pymupdf,
        replay_region_to_pdf_bytes,
        world_bbox_to_pdf_rect,
    )

    with trace_stage("frames.pipeline", file=src_p.name, theme=theme) as tf:
        prep = prepare_doc_and_layout(src_p, layout, auto_rotate, cache_dir=cache_dir, font_dirs=font_dirs)
        active_layout = prep.layout
        active_rot = prep.rot_mat
        content = extract_content(prep.doc, active_layout, prep.layer_states, rot_mat=active_rot)
        frames = detect_frames(prep.doc, active_layout, prep.layer_states, content["texts"], rot_mat=active_rot)

        if layout.lower() == "auto" and active_layout.name == "Model" and len(frames) <= 1:
            best_ps: tuple[Any, Any, list[dict[str, Any]]] | None = None
            for ps_ly in prep.doc.layouts:
                if ps_ly.name == "Model" or len(ps_ly) < 20:
                    continue
                ps_content = extract_content(prep.doc, ps_ly, prep.layer_states, rot_mat=None)
                ps_frames = detect_frames(prep.doc, ps_ly, prep.layer_states, ps_content["texts"], rot_mat=None)
                if len(ps_frames) >= 2:
                    if best_ps is None or (len(ps_frames), len(ps_ly)) > (len(best_ps[2]), len(best_ps[0])):
                        best_ps = (ps_ly, None, ps_frames)
            if best_ps is not None:
                active_layout, active_rot, frames = best_ps

        exported_jpgs, exported_pdf = [], None
        use_displaylist_batch = False

        if frames and (export_dir or pdf):
            if theme in ("color", "dark"):
                _promote_doc_cache_slot(
                    prep.sig, prep.dxf_path, _merge_font_dirs(font_dirs), True, "raw", f"render:{theme}:{ctb or ''}"
                )
            ctb_map = _load_ctb_map(ctb)
            if theme == "color":
                darken_doc_for_white_paper(prep.doc, ctb_map=ctb_map)
            elif theme == "dark":
                brighten_doc_for_dark_paper(prep.doc, ctb_map=ctb_map)
            vis_count = sum(1 for e in active_layout if entity_visible(e, prep.layer_states))
            mega_fast = vis_count > 60000
            rec = record_layout_pymupdf(prep.doc, active_layout, theme=theme, rot_mat=active_rot, mega_fast=mega_fast, vis_count=vis_count)
            merged_pdf = pymupdf.open() if pdf else None
            exp_dir = Path(export_dir).expanduser().resolve() if export_dir else None
            if exp_dir:
                exp_dir.mkdir(parents=True, exist_ok=True)

            frame_boxes = [
                (
                    f["xmin"] - f["width"] * 0.015,
                    f["ymin"] - f["height"] * 0.015,
                    f["xmax"] + f["width"] * 0.015,
                    f["ymax"] + f["height"] * 0.015,
                )
                for f in frames
            ]
            if exp_dir and len(frames) >= 2:
                ux0 = min(b[0] for b in frame_boxes)
                uy0 = min(b[1] for b in frame_boxes)
                ux1 = max(b[2] for b in frame_boxes)
                uy1 = max(b[3] for b in frame_boxes)
                max_fw = max(max(float(f["width"]), 1e-6) for f in frames)
                max_fh = max(max(float(f["height"]), 1e-6) for f in frames)
                if (ux1 - ux0) <= max_fw * 4.5 and (uy1 - uy0) <= max_fh * 4.5:
                    use_displaylist_batch = True
                    union_bbox = (ux0, uy0, ux1, uy1)
                    union_pdf = replay_region_to_pdf_bytes(
                        rec, target_bbox=union_bbox, output_layers=False, inplace=(merged_pdf is None)
                    )
                    with pymupdf.open(stream=union_pdf, filetype="pdf") as udoc:
                        page_rect = udoc[0].rect
                    clip_items = [
                        (
                            world_bbox_to_pdf_rect(tb, union_bbox, page_rect),
                            exp_dir / f"{prep.src.stem}_frame{f['index']:02d}.jpg",
                        )
                        for f, tb in zip(frames, frame_boxes)
                    ]
                    saved = pdf_bytes_to_jpg_regions(union_pdf, clip_items, max_px=max_px)
                    exported_jpgs.extend(str(p) for p in saved)

            if (exp_dir and not use_displaylist_batch) or merged_pdf is not None:
                for f, tb in zip(frames, frame_boxes):
                    pdf_bytes = replay_region_to_pdf_bytes(rec, target_bbox=tb, output_layers=(not mega_fast))
                    if exp_dir and not use_displaylist_batch:
                        jpg = exp_dir / f"{prep.src.stem}_frame{f['index']:02d}.jpg"
                        pdf_bytes_to_jpg(pdf_bytes, jpg, max_px=max_px)
                        exported_jpgs.append(str(jpg))
                    if merged_pdf is not None:
                        with pymupdf.open(stream=pdf_bytes, filetype="pdf") as sub:
                            merged_pdf.insert_pdf(sub)
            if merged_pdf is not None:
                out_pdf = Path(pdf).expanduser().resolve()
                out_pdf.parent.mkdir(parents=True, exist_ok=True)
                merged_pdf.save(str(out_pdf))
                merged_pdf.close()
                exported_pdf = str(out_pdf)

        tf.update({
            "layout": decode_cad_text(active_layout.name),
            "frames": len(frames),
            "displaylist_batch": use_displaylist_batch,
            "exported_jpgs": len(exported_jpgs),
        })
        return {"source": str(prep.src), "layout": decode_cad_text(active_layout.name), "frames": frames, "exported_jpgs": exported_jpgs, "exported_pdf": exported_pdf}


def audit_drawing(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    tol_ratio: float = 0.05,
    search_radius: float | None = None,
    gap_tol: float = 0.5,
    layer_filter: str | None = None,
    cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None,
    engine: str = "auto",
) -> dict[str, Any]:
    """Run engineering dimension, leader->entity semantic graph & closed-loop audit (pure-Rust by default)."""
    src_p = _validate_src_file(file)
    from .rust_bridge import try_rust_audit

    rust_audit = try_rust_audit(
        src_p, layout=layout, auto_rotate=auto_rotate, tol_ratio=tol_ratio, gap_tol=gap_tol, engine=engine
    )
    if rust_audit is not None:
        return rust_audit

    _require_legacy_deps("ezdxf", "shapely", "networkx")
    try:
        from .audit import audit_cad

        cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
        prep = prepare_doc_and_layout(src_p, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs, cache_slot="raw")
        content = extract_content(prep.doc, prep.layout, prep.layer_states, rot_mat=prep.rot_mat)
        res = audit_cad(
            prep.doc,
            prep.layout,
            prep.layer_states,
            content["texts"],
            content["dims"],
            content["tables"],
            rot_mat=prep.rot_mat,
            tol_ratio=tol_ratio,
            search_radius=search_radius,
            gap_tol=gap_tol,
            layer_filter=layer_filter,
        )
    except ImportError as exc:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package: {exc.name or 'ezdxf/shapely/networkx'}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        ) from exc
    return {
        "source": str(prep.src),
        "layout": decode_cad_text(prep.layout.name),
        "ucs_rotation_straightened_deg": prep.ucs_deg,
        **res,
    }


def stats_drawing(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    layer_filter: str | None = None,
    region_bbox: tuple[float, float, float, float] | list[float] | None = None,
    csv_dir: str | Path | None = None,
    csv_prefix: str = "stats",
    cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None,
    engine: str = "auto",
) -> dict[str, Any]:
    """Compute exact block, layer length/area & ring statistics with optional UTF-8-SIG CSV export."""
    from .stats import export_stats_csv

    norm_region: tuple[float, float, float, float] | None = None
    if region_bbox is not None:
        if len(region_bbox) != 4:
            raise ValueError("region_bbox requires 4 numbers: xmin,ymin,xmax,ymax")
        norm_region = (
            float(region_bbox[0]),
            float(region_bbox[1]),
            float(region_bbox[2]),
            float(region_bbox[3]),
        )

    src_p = _validate_src_file(file)
    from .rust_bridge import get_engine_mode, try_rust_stats

    eng_mode = get_engine_mode()
    if eng_mode != "ezdxf" and engine != "ezdxf":
        rust_stats = try_rust_stats(
            src_p,
            layout=layout,
            auto_rotate=auto_rotate,
            layer_filter=layer_filter,
            region_bbox=norm_region,
            engine=engine,
        )
        if rust_stats is not None:
            csv_files = (
                export_stats_csv(rust_stats, Path(csv_dir).expanduser().resolve(), prefix=csv_prefix)
                if csv_dir is not None
                else None
            )
            rust_stats["csv_files"] = csv_files
            return rust_stats

    _require_legacy_deps("ezdxf", "shapely")
    try:
        from .geometry import analyze_geometry_and_colors
        from .stats import compute_drawing_stats

        cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
        prep = prepare_doc_and_layout(src_p, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs, cache_slot="raw")
        content = extract_content(prep.doc, prep.layout, prep.layer_states, rot_mat=prep.rot_mat)
        geom = analyze_geometry_and_colors(
            prep.doc, prep.layout, prep.layer_states, content["texts"], rot_mat=prep.rot_mat
        )
        stats = compute_drawing_stats(
            prep.doc,
            prep.layout,
            prep.layer_states,
            content,
            geom=geom,
            rot_mat=prep.rot_mat,
            layer_filter=layer_filter,
            region_bbox=norm_region,
        )
    except ImportError as exc:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package: {exc.name or 'ezdxf/shapely'}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        ) from exc
    csv_files = (
        export_stats_csv(stats, Path(csv_dir).expanduser().resolve(), prefix=csv_prefix)
        if csv_dir is not None
        else None
    )
    return {
        "source": str(prep.src),
        "layout": decode_cad_text(prep.layout.name),
        "ucs_rotation_straightened_deg": prep.ucs_deg,
        "csv_files": csv_files,
        **stats,
    }


def diff_drawings(
    file_old: str | Path,
    file_new: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    tol: float | None = None,
    auto_align: bool = False,
    ignore_layers: set[str] | list[str] | tuple[str, ...] | None = None,
    out_pdf: str | Path | None = None,
    out_jpg: str | Path | None = None,
    out_dxf: str | Path | None = None,
    max_px: int = 1200,
    max_kb: int = 150,
    cache_dir: Path | None = None,
    font_dirs: list[Path] | list[str] | None = None,
    engine: str = "auto",
) -> dict[str, Any]:
    """Compare two .dwg/.dxf revisions geometrically/semantically and optionally render redline PDF/JPG/DXF."""
    src_old = _validate_src_file(file_old)
    src_new = _validate_src_file(file_new)

    from .rust_bridge import _legacy_fallback_available, try_rust_diff

    need_legacy_only = (
        bool(out_dxf is not None or ignore_layers)
        and engine == "auto"
        and _legacy_fallback_available(src_old)
        and _legacy_fallback_available(src_new)
    )
    if not need_legacy_only:
        rust_diff = try_rust_diff(
            src_old,
            src_new,
            layout=layout,
            auto_rotate=auto_rotate,
            tol=tol,
            out_pdf=out_pdf,
            out_jpg=out_jpg,
            auto_align=auto_align,
            engine=engine,
        )
        if rust_diff is not None:
            return rust_diff

    _require_legacy_deps("ezdxf", "shapely")
    try:
        from .diff import diff_cad_docs, render_redline_pdf_and_jpg
        from .geometry import analyze_geometry_and_colors
    except ImportError as exc:
        raise RuntimeError(
            f"Legacy CAD fallback requires missing optional package: {exc.name or 'ezdxf/shapely'}. "
            "Install optional extras: pip install maiyulao-cad[legacy]"
        ) from exc

    with trace_stage("diff.pipeline", old=src_old.name, new=src_new.name) as tf:
        cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
        prep_old = prepare_doc_and_layout(src_old, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs)
        prep_new = prepare_doc_and_layout(src_new, layout, auto_rotate, cache_dir=cdir, font_dirs=font_dirs)
        t_ex = time.perf_counter()
        content_old = extract_content(prep_old.doc, prep_old.layout, prep_old.layer_states, rot_mat=prep_old.rot_mat)
        content_new = extract_content(prep_new.doc, prep_new.layout, prep_new.layer_states, rot_mat=prep_new.rot_mat)
        geom_old = analyze_geometry_and_colors(
            prep_old.doc, prep_old.layout, prep_old.layer_states, content_old["texts"], rot_mat=prep_old.rot_mat
        )
        geom_new = analyze_geometry_and_colors(
            prep_new.doc, prep_new.layout, prep_new.layer_states, content_new["texts"], rot_mat=prep_new.rot_mat
        )
        tf["extract_both_ms"] = round((time.perf_counter() - t_ex) * 1000.0, 1)
        ignored = set(ignore_layers) if ignore_layers else None
        t_df = time.perf_counter()
        diff_res = diff_cad_docs(
            prep_old.doc, prep_old.layout, prep_old.layer_states,
            prep_new.doc, prep_new.layout, prep_new.layer_states,
            content_old=content_old, content_new=content_new,
            geom_old=geom_old, geom_new=geom_new,
            rot_old=prep_old.rot_mat, rot_new=prep_new.rot_mat,
            tol=tol, ignore_layers=ignored,
        )
        tf["compare_ms"] = round((time.perf_counter() - t_df) * 1000.0, 1)
        cnts = diff_res.get("counts") or {}
        tf.update({
            "unchanged": cnts.get("unchanged", 0),
            "added": cnts.get("added", 0),
            "removed": cnts.get("removed", 0),
            "modified": cnts.get("modified", 0),
        })

        redline_info: dict[str, Any] | None = None
        if out_pdf is not None or out_jpg is not None or out_dxf is not None:
            t_rl = time.perf_counter()
            boxes = [b for b in (geom_old.get("bbox"), geom_new.get("bbox")) if isinstance(b, dict)]
            union_bbox: dict[str, float] | None = None
            if boxes:
                xmin = min(float(b["xmin"]) for b in boxes)
                ymin = min(float(b["ymin"]) for b in boxes)
                xmax = max(float(b["xmax"]) for b in boxes)
                ymax = max(float(b["ymax"]) for b in boxes)
                union_bbox = {
                    "xmin": xmin, "ymin": ymin, "xmax": xmax, "ymax": ymax,
                    "width": xmax - xmin, "height": ymax - ymin,
                }
            pdf_p = Path(out_pdf).expanduser().resolve() if out_pdf is not None else None
            jpg_p = Path(out_jpg).expanduser().resolve() if out_jpg is not None else None
            dxf_p = Path(out_dxf).expanduser().resolve() if out_dxf is not None else None
            redline_info = render_redline_pdf_and_jpg(
                prep_old.doc, prep_old.layout,
                prep_new.doc, prep_new.layout,
                diff_res,
                out_pdf=pdf_p,
                out_jpg=jpg_p,
                out_dxf=dxf_p,
                smart_bbox=union_bbox,
                rot_old=prep_old.rot_mat,
                rot_new=prep_new.rot_mat,
                max_px=max_px,
                max_kb=max_kb,
            )
            tf["redline_ms"] = round((time.perf_counter() - t_rl) * 1000.0, 1)
            tf["revclouds"] = redline_info.get("revcloud_count", 0)

        return {
            "source_old": str(prep_old.src),
            "source_new": str(prep_new.src),
            "layout_old": decode_cad_text(prep_old.layout.name),
            "layout_new": decode_cad_text(prep_new.layout.name),
            "redline_pdf": redline_info.get("pdf") if redline_info else None,
            "redline_jpg": redline_info.get("jpg") if redline_info else None,
            "redline_dxf": redline_info.get("dxf") if redline_info else None,
            **diff_res,
        }


def query_entities(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    bbox: tuple[float, float, float, float] | list[float] | None = None,
    norm_bbox: tuple[float, float, float, float] | list[float] | None = None,
    layers: list[str] | None = None,
    etypes: list[str] | None = None,
    block_name: str | None = None,
    include_points: bool = False,
    limit: int = 500,
    cache_dir: Path | None = None,
) -> dict[str, Any]:
    """Query normalized CAD entities with RTree spatial & layer/type/block filters."""
    src_p = _validate_src_file(file)
    resolved_bbox = _resolve_world_bbox_arg(
        src_p, bbox, norm_bbox, layout=layout, auto_rotate=auto_rotate, cache_dir=cache_dir
    )
    from .rust_bridge import try_rust_query

    return try_rust_query(
        src_p,
        layout=layout,
        auto_rotate=auto_rotate,
        bbox=resolved_bbox,
        layers=layers,
        etypes=etypes,
        block_name=block_name,
        include_points=include_points,
        limit=limit,
    )


def list_block_instances(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    block_filter: str | None = None,
    bbox: tuple[float, float, float, float] | list[float] | None = None,
    norm_bbox: tuple[float, float, float, float] | list[float] | None = None,
    layer_filter: str | None = None,
    limit: int = 500,
    cache_dir: Path | None = None,
) -> dict[str, Any]:
    """List expanded block & MINSERT instances with ATTRIBs and RTree spatial filter."""
    src_p = _validate_src_file(file)
    resolved_bbox = _resolve_world_bbox_arg(
        src_p, bbox, norm_bbox, layout=layout, auto_rotate=auto_rotate, cache_dir=cache_dir
    )
    from .rust_bridge import try_rust_block_instances

    return try_rust_block_instances(
        src_p,
        layout=layout,
        auto_rotate=auto_rotate,
        block_filter=block_filter,
        bbox=resolved_bbox,
        layer_filter=layer_filter,
        limit=limit,
    )


def extract_loops(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    layers: list[str] | None = None,
    bbox: tuple[float, float, float, float] | list[float] | None = None,
    norm_bbox: tuple[float, float, float, float] | list[float] | None = None,
    min_area: float = 0.0,
    include_vertices: bool = False,
    limit: int = 200,
    cache_dir: Path | None = None,
) -> dict[str, Any]:
    """Extract closed polygon loops, net union areas, and contained texts."""
    src_p = _validate_src_file(file)
    resolved_bbox = _resolve_world_bbox_arg(
        src_p, bbox, norm_bbox, layout=layout, auto_rotate=auto_rotate, cache_dir=cache_dir
    )
    from .rust_bridge import try_rust_loops

    return try_rust_loops(
        src_p,
        layout=layout,
        auto_rotate=auto_rotate,
        layers=layers,
        bbox=resolved_bbox,
        min_area=min_area,
        include_vertices=include_vertices,
        limit=limit,
    )


def export_svg(
    file: str | Path,
    out: str | Path | None = None,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    theme: str = "color",
    bbox: tuple[float, float, float, float] | list[float] | None = None,
    norm_bbox: tuple[float, float, float, float] | list[float] | None = None,
    max_px: int = 1600,
    ctb: str | Path | None = None,
    cache_dir: Path | None = None,
) -> dict[str, Any]:
    """Export layer-grouped vector SVG via pure-Rust engine."""
    src_p = _validate_src_file(file)
    out_p = Path(out).expanduser().resolve() if out else src_p.with_suffix(".svg")
    resolved_bbox = _resolve_world_bbox_arg(
        src_p, bbox, norm_bbox, layout=layout, auto_rotate=auto_rotate, cache_dir=cache_dir
    )
    from .rust_bridge import try_rust_svg

    return try_rust_svg(
        src_p,
        out_p,
        layout=layout,
        auto_rotate=auto_rotate,
        theme=theme,
        bbox=resolved_bbox,
        max_px=max_px,
        ctb=ctb,
    )


def compute_health(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """Compute objective 0-100 CAD drawing hygiene & completeness score."""
    src_p = _validate_src_file(file)
    from .rust_bridge import try_rust_health

    return try_rust_health(src_p, layout=layout, auto_rotate=auto_rotate)


def annotate_drawing(
    file: str | Path,
    out: str | Path,
    *,
    notes: list[dict[str, Any]] | None = None,
    include_audit: bool = False,
    layer: str | None = None,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """Write non-destructive UTF-8 DXF review callouts onto a dedicated layer."""
    src_p = _validate_src_file(file)
    out_p = Path(out).expanduser().resolve()
    from .rust_bridge import try_rust_annotate

    return try_rust_annotate(
        src_p,
        out_p,
        notes=notes,
        include_audit=include_audit,
        layer=layer,
        layout=layout,
        auto_rotate=auto_rotate,
    )


def match_symbol(
    file_path: str | Path,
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
    """Find all rotated/mirrored/scaled copies of an exploded geometric symbol inside `sample_bbox`."""
    src_p = _validate_src_file(file_path)
    from .rust_bridge import try_rust_match_symbol

    return try_rust_match_symbol(
        src_p,
        sample_bbox,
        layout=layout,
        auto_rotate=auto_rotate,
        min_score=min_score,
        allow_scale=allow_scale,
        allow_mirror=allow_mirror,
        layers=layers,
        limit=limit,
    )


def extract_axes(
    file_path: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """[AEC Domain] Extract structural axis grid (1..N, A..Z) and grid intersections."""
    src_p = _validate_src_file(file_path)
    from .rust_bridge import try_rust_axes

    return try_rust_axes(src_p, layout=layout, auto_rotate=auto_rotate)


def cross_check_schedule(
    file_path: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """[AEC Domain] Reconcile door/window/equipment schedule tables against plan occurrences."""
    src_p = _validate_src_file(file_path)
    from .rust_bridge import try_rust_cross_check

    return try_rust_cross_check(src_p, layout=layout, auto_rotate=auto_rotate)


def overlay_check(
    file_paths: list[str | Path],
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    base_layers: list[str] | None = None,
    other_layers: list[str] | None = None,
    clash_tol: float = 0.0,
    limit: int = 200,
) -> dict[str, Any]:
    """[AEC Domain] Align 2..N discipline drawings by shared axis grid and detect spatial clashes."""
    src_ps = [_validate_src_file(p) for p in file_paths]
    from .rust_bridge import try_rust_overlay_check

    return try_rust_overlay_check(
        src_ps,
        layout=layout,
        auto_rotate=auto_rotate,
        base_layers=base_layers,
        other_layers=other_layers,
        clash_tol=clash_tol,
        limit=limit,
    )


def extract_pmi(
    file_path: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
) -> dict[str, Any]:
    """[MCAD Domain] Extract GD&T frames, ISO 286 fits, threads, chamfers & roughness."""
    src_p = _validate_src_file(file_path)
    from .rust_bridge import try_rust_pmi

    return try_rust_pmi(src_p, layout=layout, auto_rotate=auto_rotate)


def doctor() -> dict[str, Any]:
    """Self-diagnose pure-Rust core, SQLite R*Tree, fonts, cache & optional legacy tools."""
    oda, xvfb, fonts, fdirs, cdir = find_oda_binary(), shutil.which("xvfb-run"), find_cjk_fonts(), find_font_dirs(), get_cache_dir()
    cache_ok = False
    try:
        cdir.mkdir(parents=True, exist_ok=True)
        tf = cdir / ".write_test"
        tf.write_text("ok", encoding="utf-8")
        tf.unlink(missing_ok=True)
        cache_ok = True
    except Exception:
        logger.debug("Cache directory writability check failed for %s", cdir, exc_info=True)
        cache_ok = False

    rtree_ok = False
    try:
        con = sqlite3.connect(":memory:")
        con.execute("CREATE VIRTUAL TABLE _t USING rtree(id, x0, x1, y0, y1)")
        con.close()
        rtree_ok = True
    except Exception:
        logger.debug("SQLite R*Tree check failed", exc_info=True)
        rtree_ok = False

    deps: dict[str, str | None] = {}
    for mod in ("ezdxf", "pymupdf", "PIL", "shapely", "networkx", "matplotlib", "mcp", "fastapi", "uvicorn"):
        try:
            m = __import__(mod)
            deps[mod] = getattr(m, "__version__", getattr(m, "VersionBind", "installed"))
        except Exception:
            logger.debug("Optional dependency %s unavailable", mod, exc_info=True)
            deps[mod] = None

    from .rust_bridge import rust_core_available, rust_core_version

    has_rust = rust_core_available()
    legacy_ok = bool(deps["ezdxf"] and deps["pymupdf"] and deps["PIL"] and deps["shapely"] and deps["networkx"])
    ok = bool((has_rust or legacy_ok) and rtree_ok and cache_ok)
    return {
        "ok": ok,
        "runtime": "pure-rust" if has_rust else "legacy-python",
        "oda_required": False,
        "xvfb_required": False,
        "legacy_python_required": False,
        "python": sys.version.split()[0],
        "python_executable": sys.executable,
        "rust_core": rust_core_version(),
        "rust_renderer": has_rust,
        "dependencies": deps,
        "sqlite_rtree": rtree_ok,
        "oda_binary": str(oda) if oda else None,
        "xvfb_run": xvfb,
        "cjk_fonts": [str(f) for f in fonts[:4]],
        "font_dirs": [str(d) for d in fdirs],
        "primary_cjk_font": primary_cjk_font_name(),
        "cache_dir": str(cdir),
        "cache_writable": cache_ok,
    }
