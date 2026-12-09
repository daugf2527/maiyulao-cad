# -*- coding: utf-8 -*-
r"""Chinese engineering CAD text decoding, streaming \M+5 conversion, and font/style normalization."""

from __future__ import annotations

import contextlib
import io
import logging
import math
import os
import re
import tempfile
from pathlib import Path
from typing import Any

from .config import find_font_dirs, primary_cjk_font_name

_SCANNED_FONT_DIRS: set[str] = set()

ACI_NAMES: dict[int, str] = {
    1: "红(Red)",
    2: "黄(Yellow)",
    3: "绿(Green)",
    4: "青(Cyan)",
    5: "蓝(Blue)",
    6: "品红(Magenta)",
    7: "黑/白(Default)",
    8: "深灰(DarkGray)",
    9: "浅灰(LightGray)",
}

# Chinese structural CAD rebar SHX glyph codes (tssdeng / hztxt / sjqy convention)
REBAR_CODES: dict[str, str] = {
    "%%130": "Φ(Ⅰ)",  # HPB300 一级钢
    "%%131": "Φ(Ⅱ)",  # HRB335 二级钢
    "%%132": "Φ(Ⅲ)",  # HRB400 三级钢
    "%%133": "Φ(Ⅳ)",  # HRB500 四级钢
    "%%134": "Φ(R)",   # 冷轧带肋钢筋
}

_M5_PATTERN = re.compile(r"(?<!\\)((?:\\\\)*)\\[Mm]\+5([0-9A-Fa-f]{4})")
_UNICODE_PATTERN = re.compile(r"\\[Uu]\+([0-9A-Fa-f]{4})")
_UNDERLINE_OVERLINE_RE = re.compile(r"%%[uUoO]")
_MTEXT_FMT_RE = re.compile(r"\\[fFHWCQATp][^;]*;")
_MTEXT_TOGGLE_RE = re.compile(r"\\[LlOoKk]")
_TTF_EXTS = (".ttf", ".otf", ".ttc")


def aci_label(aci: int) -> str:
    """Return human-readable Chinese/English label for an AutoCAD Color Index."""
    a = abs(int(aci))
    if a in ACI_NAMES:
        return ACI_NAMES[a]
    if 10 <= a <= 24:
        return f"红系(ACI {a})"
    if 25 <= a <= 49:
        return f"橙黄系(ACI {a})"
    if 50 <= a <= 119:
        return f"绿系(ACI {a})"
    if 120 <= a <= 179:
        return f"青蓝系(ACI {a})"
    if 180 <= a <= 239:
        return f"紫品红系(ACI {a})"
    if 240 <= a <= 255:
        return f"灰系(ACI {a})"
    return f"ACI {a}"


def _decode_m5_match(match: re.Match[str]) -> str:
    return match.group(1) + bytes.fromhex(match.group(2)).decode("gbk", errors="replace")


def _decode_unicode_match(match: re.Match[str]) -> str:
    cp = int(match.group(1), 16)
    if 0xD800 <= cp <= 0xDFFF or cp > 0x10FFFF:
        return match.group(0)
    return chr(cp)


def _replace_rebar_and_symbols(s: str) -> str:
    if not s or "%%" not in s:
        return s or ""
    for code, repl in REBAR_CODES.items():
        if code in s:
            s = s.replace(code, repl)
    s = _UNDERLINE_OVERLINE_RE.sub("", s)
    return (
        s.replace("%%%", "%")
        .replace("%%c", "Ø")
        .replace("%%C", "Ø")
        .replace("%%d", "°")
        .replace("%%D", "°")
        .replace("%%p", "±")
        .replace("%%P", "±")
    )


def decode_cad_text(s: str) -> str:
    """Decode GBK \\M+5, Unicode \\U+, MTEXT formatting, and %% rebar/CAD symbols."""
    if not s:
        return ""
    if "M+5" in s or "m+5" in s:
        s = _M5_PATTERN.sub(_decode_m5_match, s)
    if "\\U+" in s or "\\u+" in s:
        s = _UNICODE_PATTERN.sub(_decode_unicode_match, s)
    s = s.replace("\\P", "\n").replace("\\~", " ")
    s = _MTEXT_FMT_RE.sub("", s)
    s = _MTEXT_TOGGLE_RE.sub("", s)
    s = s.replace("{", "").replace("}", "")
    return _replace_rebar_and_symbols(s)


def decode_mtext_preserve_layout(s: str) -> str:
    """Decode GBK/Unicode/rebar escapes inside MTEXT while keeping line breaks & formatting."""
    if not s:
        return ""
    if "M+5" in s or "m+5" in s:
        s = _M5_PATTERN.sub(_decode_m5_match, s)
    if "\\U+" in s or "\\u+" in s:
        s = _UNICODE_PATTERN.sub(_decode_unicode_match, s)
    return _replace_rebar_and_symbols(s)


def convert_dxf_m5_streaming(src_dxf: Path, dst_dxf: Path) -> None:
    """Stream DXF line-by-line converting \\M+5XXXX GBK hex escapes into UTF-8 atomically."""
    src_dxf = Path(src_dxf)
    dst_dxf = Path(dst_dxf)
    dst_dxf.parent.mkdir(parents=True, exist_ok=True)

    fd, tmp_name = tempfile.mkstemp(
        prefix=f".tmp_{dst_dxf.stem}_",
        suffix=".dxf",
        dir=str(dst_dxf.parent),
    )
    os.close(fd)
    tmp_path = Path(tmp_name)
    try:
        with (
            open(src_dxf, "r", encoding="utf-8", errors="replace", newline="") as fin,
            open(tmp_path, "w", encoding="utf-8", newline="") as fout,
        ):
            for line in fin:
                if "M+5" in line or "m+5" in line:
                    line = _M5_PATTERN.sub(_decode_m5_match, line)
                fout.write(line)
        os.replace(tmp_path, dst_dxf)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _index_shx_files(font_dirs: list[Path]) -> dict[str, Path]:
    """Build a lowercase filename -> Path index of .shx files across font_dirs."""
    shx_map: dict[str, Path] = {}
    for d in font_dirs:
        if not d.is_dir():
            continue
        try:
            for item in d.rglob("*"):
                if item.is_file() and item.suffix.lower() == ".shx":
                    shx_map.setdefault(item.name.lower(), item)
        except OSError:
            continue
    return shx_map


def _is_valid_single_byte_shx(shx_path: Path) -> bool:
    """Return True only for supported single-byte/unifont SHX; reject AutoCAD BigFonts."""
    from ezdxf.fonts import shapefile

    try:
        with open(shx_path, "rb") as f:
            header = f.read(64)
    except OSError:
        return False
    if header.startswith(b"AutoCAD-86 bigfont") or b"bigfont" in header.lower():
        return False
    try:
        shapefile.readfile(str(shx_path))
        return True
    except (shapefile.UnsupportedShapeFile, shapefile.ShapeFileException, Exception):
        return False


def _resolve_shx_candidate(clean_font: str, shx_index: dict[str, Path]) -> Path | None:
    key = clean_font.lower()
    if key in shx_index:
        return shx_index[key]
    if not key.endswith(".shx"):
        return shx_index.get(f"{key}.shx")
    return None


def apply_font_styles(doc: Any, font_dirs: list[Path] | None = None) -> dict[str, Any]:
    """Normalize DXF text styles safely: preserve valid TTF/single-SHX & width; fall back BigFont/missing."""
    from ezdxf.fonts.fonts import font_manager

    dirs = list(font_dirs) if font_dirs is not None else find_font_dirs()
    for d in dirs:
        if d.is_dir():
            key = str(d.resolve())
            if key not in _SCANNED_FONT_DIRS:
                try:
                    font_manager.scan_folder(d)
                    _SCANNED_FONT_DIRS.add(key)
                except Exception:
                    pass

    shx_index = _index_shx_files(dirs)
    shx_validity_cache: dict[Path, bool] = {}
    cjk_font = primary_cjk_font_name()

    preserved: list[str] = []
    fallback: list[str] = []
    bigfonts_cleared: list[str] = []

    for st in doc.styles:
        style_name = st.dxf.name
        raw_font = (getattr(st.dxf, "font", "") or "").strip()
        raw_big = (getattr(st.dxf, "bigfont", "") or "").strip()
        clean_font = Path(raw_font.replace("\\", "/")).name if raw_font else ""

        if raw_big:
            st.dxf.bigfont = ""
            bigfonts_cleared.append(style_name)
            if clean_font.lower().endswith(_TTF_EXTS) and font_manager.has_font(clean_font):
                preserved.append(style_name)
            else:
                st.dxf.font = cjk_font
                if abs(float(getattr(st.dxf, "width", 1.0)) - 1.0) < 1e-3:
                    st.dxf.width = 0.78
                fallback.append(style_name)
            continue

        if not clean_font:
            st.dxf.bigfont = ""
            st.dxf.font = cjk_font
            fallback.append(style_name)
            continue

        if clean_font.lower().endswith(_TTF_EXTS):
            if font_manager.has_font(clean_font):
                preserved.append(style_name)
            else:
                st.dxf.bigfont = ""
                st.dxf.font = cjk_font
                fallback.append(style_name)
            continue

        shx_path = _resolve_shx_candidate(clean_font, shx_index)
        if shx_path is not None:
            valid = shx_validity_cache.get(shx_path)
            if valid is None:
                valid = _is_valid_single_byte_shx(shx_path)
                shx_validity_cache[shx_path] = valid
            if valid:
                preserved.append(style_name)
            else:
                st.dxf.bigfont = ""
                st.dxf.font = cjk_font
                bigfonts_cleared.append(style_name)
                fallback.append(style_name)
            continue

        if not clean_font.lower().endswith(".shx") and font_manager.has_font(clean_font):
            preserved.append(style_name)
        else:
            st.dxf.bigfont = ""
            st.dxf.font = cjk_font
            fallback.append(style_name)

    return {
        "fallback_font": cjk_font,
        "preserved": preserved,
        "fallback": fallback,
        "bigfonts_cleared": bigfonts_cleared,
        "scanned_dirs": [str(d) for d in dirs],
    }


def _capture_mleader_hint(ml: Any, ves: list[Any], layer: str) -> dict[str, Any]:
    """Capture MULTILEADER handle, layer, decoded text & leader vertices before explosion."""
    ctx = getattr(ml, "context", None)
    mc = getattr(ctx, "mtext", None) if ctx is not None else None
    decoded_text = ""
    if mc is not None and getattr(mc, "default_content", ""):
        decoded_text = re.sub(r"\s+", " ", decode_cad_text(mc.default_content)).strip()
    if not decoded_text:
        for ve in ves:
            vt = ve.dxftype()
            if vt == "MTEXT":
                try:
                    raw = ve.plain_text()
                except Exception:
                    raw = getattr(ve, "text", "") or ""
                decoded_text = re.sub(r"\s+", " ", decode_cad_text(raw)).strip()
            elif vt == "TEXT":
                decoded_text = decode_cad_text(getattr(ve.dxf, "text", "")).strip()
            if decoded_text:
                break

    text_xy: tuple[float, float] | None = None
    arrow_pts: list[tuple[float, float]] = []
    for ve in ves:
        vt = ve.dxftype()
        if vt in ("MTEXT", "TEXT") and text_xy is None:
            ins = getattr(ve.dxf, "insert", None)
            if ins is not None:
                text_xy = (float(ins.x), float(ins.y))
        elif vt == "HATCH":
            try:
                h_pts: list[tuple[float, float]] = []
                for hp in getattr(ve, "paths", ()) or ():
                    if hasattr(hp, "vertices"):
                        h_pts.extend((float(v[0]), float(v[1])) for v in hp.vertices)
                    elif hasattr(hp, "edges"):
                        for ed in hp.edges:
                            s = getattr(ed, "start", None)
                            if s is not None:
                                h_pts.append((float(s[0]), float(s[1])))
                if h_pts:
                    arrow_pts.append((sum(p[0] for p in h_pts) / len(h_pts), sum(p[1] for p in h_pts) / len(h_pts)))
            except Exception:
                pass
        elif vt == "SOLID":
            try:
                s_pts = [(float(p.x), float(p.y)) for p in ve.wcs_vertices()]
                if s_pts:
                    arrow_pts.append((sum(p[0] for p in s_pts) / len(s_pts), sum(p[1] for p in s_pts) / len(s_pts)))
            except Exception:
                pass

    paths: list[list[tuple[float, float]]] = []
    for leader in getattr(ctx, "leaders", ()) or ():
        for line in getattr(leader, "lines", ()) or ():
            pts = [(float(v[0]), float(v[1])) for v in getattr(line, "vertices", ()) or ()]
            if len(pts) >= 2:
                paths.append(pts)
    if not paths:
        raw_segs: list[list[tuple[float, float]]] = []
        for ve in ves:
            vt = ve.dxftype()
            if vt == "LINE":
                p0 = (float(ve.dxf.start.x), float(ve.dxf.start.y))
                p1 = (float(ve.dxf.end.x), float(ve.dxf.end.y))
                if math.hypot(p1[0] - p0[0], p1[1] - p0[1]) > 1e-6:
                    raw_segs.append([p0, p1])
            elif vt == "LWPOLYLINE":
                pts = [(float(p[0]), float(p[1])) for p in ve.get_points()]
                if len(pts) >= 2:
                    raw_segs.append(pts)
            elif vt == "POLYLINE":
                try:
                    pts = [(float(p[0]), float(p[1])) for p in ve.points()]
                except Exception:
                    pts = []
                if len(pts) >= 2:
                    raw_segs.append(pts)
        # Keep non-degenerate leader polylines/lines; orient each path so index 0 is arrow tip
        if raw_segs:
            anchor = arrow_pts[0] if arrow_pts else None
            # Pick longest path(s) if multiple (skipping tiny arrowhead triangles if longer leader line exists)
            seg_lens = [
                sum(math.hypot(seg[i + 1][0] - seg[i][0], seg[i + 1][1] - seg[i][1]) for i in range(len(seg) - 1))
                for seg in raw_segs
            ]
            max_len = max(seg_lens)
            for seg, slen in zip(raw_segs, seg_lens):
                if slen < max_len * 0.25 and max_len > 1.0:
                    continue
                if anchor is not None:
                    d0 = math.hypot(seg[0][0] - anchor[0], seg[0][1] - anchor[1])
                    d1 = math.hypot(seg[-1][0] - anchor[0], seg[-1][1] - anchor[1])
                    if d1 < d0:
                        seg = list(reversed(seg))
                elif text_xy is not None:
                    d0 = math.hypot(seg[0][0] - text_xy[0], seg[0][1] - text_xy[1])
                    d1 = math.hypot(seg[-1][0] - text_xy[0], seg[-1][1] - text_xy[1])
                    if d0 < d1:
                        seg = list(reversed(seg))
                paths.append(seg)
            # If multiple paths came from exploded leader leg + text underline, keep the one closest to arrowhead (or farthest from text)
            if len(paths) > 1:
                if anchor is not None:
                    paths.sort(key=lambda s: math.hypot(s[0][0] - anchor[0], s[0][1] - anchor[1]))
                    paths = [paths[0]]
                elif text_xy is not None:
                    paths.sort(key=lambda s: -math.hypot(s[0][0] - text_xy[0], s[0][1] - text_xy[1]))
                    paths = [paths[0]]

    return {
        "handle": str(getattr(ml.dxf, "handle", "") or ""),
        "layer": layer,
        "invisible": bool(getattr(ml.dxf, "invisible", 0)),
        "decoded_text": decoded_text,
        "vertices": [pt for path in paths for pt in path],
        "paths": paths,
        "exploded_handles": [],
    }


def explode_multileaders_in_layout(doc: Any, layout_obj: Any) -> None:
    """Replace MULTILEADER entities with decoded virtual TEXT/MTEXT entities while preserving leader hints."""
    mls = list(layout_obj.query("MULTILEADER"))
    if not mls:
        return
    hints_map = getattr(doc, "_cadpeek_mleader_hints", None)
    if not isinstance(hints_map, dict):
        hints_map = {}
        doc._cadpeek_mleader_hints = hints_map
    layout_hints = hints_map.setdefault(layout_obj.name, [])

    cjk_style = next((st.dxf.name for st in doc.styles), "Standard")
    ez_log = logging.getLogger("ezdxf")
    prev_level = ez_log.level
    ez_log.setLevel(logging.ERROR)
    try:
        for ml in mls:
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                try:
                    ves = list(ml.virtual_entities())
                except Exception:
                    ves = []
            if not ves:
                continue
            ly = str(getattr(ml.dxf, "layer", "0") or "0")
            col = getattr(ml.dxf, "color", 256)
            hint = _capture_mleader_hint(ml, ves, ly)

            for ve in ves:
                vt = ve.dxftype()
                if vt == "TEXT":
                    ve.dxf.text = decode_cad_text(ve.dxf.text)
                    ve.dxf.style = cjk_style
                elif vt == "MTEXT":
                    ve.text = decode_mtext_preserve_layout(ve.text)
                    ve.dxf.style = cjk_style
                if not ve.dxf.hasattr("layer"):
                    ve.dxf.layer = ly
                if not ve.dxf.hasattr("color"):
                    ve.dxf.color = col
                try:
                    layout_obj.add_entity(ve)
                    eh = str(getattr(ve.dxf, "handle", "") or "")
                    if eh:
                        hint["exploded_handles"].append(eh)
                except Exception:
                    pass
            try:
                layout_obj.delete_entity(ml)
                layout_hints.append(hint)
            except Exception:
                pass
    finally:
        ez_log.setLevel(prev_level)


def load_decoded_doc(dxf_path: Path, font_dirs: list[Path] | None = None) -> Any:
    """Read a DXF file, normalize font styles cleanly, decode text entities, and explode MULTILEADERs."""
    import time
    import ezdxf
    from .telemetry import trace_stage

    dxf_mb = round(dxf_path.stat().st_size / (1024.0 * 1024.0), 2) if dxf_path.exists() else 0.0
    with trace_stage("doc.load_decoded", dxf=dxf_path.name, dxf_mb=dxf_mb) as tf:
        t0 = time.perf_counter()
        doc = ezdxf.readfile(str(dxf_path))
        tf["ezdxf_read_ms"] = round((time.perf_counter() - t0) * 1000.0, 1)

        t1 = time.perf_counter()
        apply_font_styles(doc, font_dirs=font_dirs)
        tf["font_style_ms"] = round((time.perf_counter() - t1) * 1000.0, 1)

        t2 = time.perf_counter()
        def _fix_container(container: Any) -> None:
            for e in container.query("TEXT MTEXT ATTRIB ATTDEF MULTILEADER"):
                t = e.dxftype()
                if t in ("TEXT", "ATTRIB", "ATTDEF"):
                    e.dxf.text = decode_cad_text(e.dxf.text)
                elif t == "MTEXT":
                    e.text = decode_mtext_preserve_layout(e.text)
                elif t == "MULTILEADER":
                    try:
                        mc = e.context.mtext
                        if mc and mc.default_content:
                            mc.default_content = decode_mtext_preserve_layout(mc.default_content)
                    except Exception:
                        pass

        for ly in doc.layouts:
            _fix_container(ly)
        for blk in doc.blocks:
            _fix_container(blk)
        tf["text_decode_ms"] = round((time.perf_counter() - t2) * 1000.0, 1)

        t3 = time.perf_counter()
        for ly in doc.layouts:
            explode_multileaders_in_layout(doc, ly)
        tf["mleader_explode_ms"] = round((time.perf_counter() - t3) * 1000.0, 1)
        hints_map = getattr(doc, "_cadpeek_mleader_hints", None) or {}
        tf["exploded_mleaders"] = sum(len(v) for v in hints_map.values())
        tf["layouts"] = len(doc.layouts)
        tf["blocks"] = len(doc.blocks)
        return doc


def group_text_rows(items: list[dict[str, Any]], y_tol: float = 6.5) -> list[dict[str, Any]]:
    """Group extracted text items by Y proximity into left-to-right table/label rows."""
    rows: list[dict[str, Any]] = []
    for it in sorted(items, key=lambda d: (-d["y"], d["x"])):
        if rows and abs(rows[-1]["y"] - it["y"]) <= y_tol:
            rows[-1]["cells"].append(it)
        else:
            rows.append({"y": it["y"], "cells": [it]})
    out: list[dict[str, Any]] = []
    for r in rows:
        cells = sorted(r["cells"], key=lambda c: c["x"])
        out.append({
            "y": r["y"],
            "x_min": cells[0]["x"],
            "x_max": cells[-1]["x"],
            "line": "  |  ".join(c["text"] for c in cells),
        })
    return out


def stitch_vertical_cjk(texts: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Stitch vertically-aligned single-CJK-character TEXT entities into readable labels."""
    singles = [
        t for t in texts
        if t["type"] == "TEXT" and len(t["text"]) == 1 and "\u4e00" <= t["text"] <= "\u9fff"
    ]
    if len(singles) < 3:
        return []
    singles.sort(key=lambda t: (t["x"], -t["y"]))
    used: set[int] = set()
    stitched: list[dict[str, Any]] = []
    for i, a in enumerate(singles):
        if i in used:
            continue
        col = [i]
        h = a.get("height") or 0.0
        x_tol = max(1.5, h * 0.6) if h > 0 else 5.0
        for j in range(i + 1, len(singles)):
            if j in used:
                continue
            b = singles[j]
            if abs(b["x"] - a["x"]) > x_tol:
                if b["x"] - a["x"] > x_tol:
                    break
                continue
            prev = singles[col[-1]]
            dy = prev["y"] - b["y"]
            max_dy = max(h * 3.5, 25.0) if h > 0 else 30.0
            if 0.2 < dy <= max_dy:
                col.append(j)
        if len(col) >= 3:
            dys = [singles[col[k]]["y"] - singles[col[k + 1]]["y"] for k in range(len(col) - 1)]
            med = sorted(dys)[len(dys) // 2]
            if all(0.4 * med <= d <= 2.2 * med for d in dys):
                for idx in col:
                    used.add(idx)
                word = "".join(singles[idx]["text"] for idx in col)
                stitched.append({
                    "text": word,
                    "x": singles[col[0]]["x"],
                    "y_top": singles[col[0]]["y"],
                    "y_bot": singles[col[-1]]["y"],
                    "layer": singles[col[0]]["layer"],
                })
    return stitched
