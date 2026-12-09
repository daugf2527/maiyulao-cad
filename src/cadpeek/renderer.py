# -*- coding: utf-8 -*-
"""cadpeek.renderer — Phase 2 high-fidelity rendering, WCAG 255-ACI contrast, CTB, and DisplayList slicing."""

from __future__ import annotations

import contextlib
import io
import logging
import math
import tempfile
import zlib
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from ezdxf.math import Matrix44

from .config import find_cjk_fonts
from .telemetry import trace_stage

DARK_INK: tuple[int, int, int] = (22, 27, 34)
LIGHT_INK: tuple[int, int, int] = (232, 236, 242)
_WCAG_DARKEN_CACHE: dict[tuple[tuple[int, int, int], float, float], tuple[int, int, int]] = {}
_WCAG_BRIGHTEN_CACHE: dict[tuple[tuple[int, int, int], float, float], tuple[int, int, int]] = {}


def relative_luminance(rgb: tuple[int, int, int]) -> float:
    """Compute WCAG 2.x relative luminance in [0.0, 1.0] for an 8-bit sRGB tuple."""
    def _lin(ch: int) -> float:
        s = max(0, min(255, int(ch))) / 255.0
        return s / 12.92 if s <= 0.04045 else ((s + 0.055) / 1.055) ** 2.4

    r, g, b = rgb
    return 0.2126 * _lin(r) + 0.7152 * _lin(g) + 0.0722 * _lin(b)


def contrast_ratio_on_white(rgb: tuple[int, int, int]) -> float:
    """Compute WCAG contrast ratio against pure white (255, 255, 255)."""
    return 1.05 / (relative_luminance(rgb) + 0.05)


def contrast_ratio_on_black(rgb: tuple[int, int, int]) -> float:
    """Compute WCAG contrast ratio against pure black (0, 0, 0)."""
    return (relative_luminance(rgb) + 0.05) / 0.05


def wcag_brighten_rgb(
    rgb: tuple[int, int, int],
    min_rel_lum: float = 0.16,
    min_contrast: float = 3.5,
) -> tuple[int, int, int]:
    """Keep light colors intact; hue-preservingly lift dark colors (e.g. dark blue/black) on black background."""
    r = max(0, min(255, int(rgb[0])))
    g = max(0, min(255, int(rgb[1])))
    b = max(0, min(255, int(rgb[2])))

    if r < 35 and g < 35 and b < 35 and (max(r, g, b) - min(r, g, b)) <= 18:
        return LIGHT_INK

    target_lum = max(min_rel_lum, (max(1.0, min_contrast) * 0.05) - 0.05)
    if relative_luminance((r, g, b)) >= target_lum:
        return (r, g, b)

    lo, hi = 0.0, 1.0
    for _ in range(24):
        mid = 0.5 * (lo + hi)
        cand = (
            int(round(r + (255 - r) * mid)),
            int(round(g + (255 - g) * mid)),
            int(round(b + (255 - b) * mid)),
        )
        if relative_luminance(cand) >= target_lum:
            hi = mid
        else:
            lo = mid

    return (
        min(255, int(round(r + (255 - r) * hi))),
        min(255, int(round(g + (255 - g) * hi))),
        min(255, int(round(b + (255 - b) * hi))),
    )


def wcag_darken_rgb(
    rgb: tuple[int, int, int],
    max_rel_lum: float = 0.42,
    min_contrast: float = 2.6,
) -> tuple[int, int, int]:
    """Keep dark colors intact; hue-preservingly darken light colors for crisp white-paper contrast."""
    r = max(0, min(255, int(rgb[0])))
    g = max(0, min(255, int(rgb[1])))
    b = max(0, min(255, int(rgb[2])))

    if r > 225 and g > 225 and b > 225 and (max(r, g, b) - min(r, g, b)) <= 24:
        return DARK_INK

    target_lum = min(max_rel_lum, (1.05 / max(1.0, min_contrast)) - 0.05)
    if relative_luminance((r, g, b)) <= target_lum:
        return (r, g, b)

    lo, hi = 0.0, 1.0
    for _ in range(24):
        mid = 0.5 * (lo + hi)
        cand = (int(round(r * mid)), int(round(g * mid)), int(round(b * mid)))
        if relative_luminance(cand) <= target_lum:
            lo = mid
        else:
            hi = mid

    out = (int(round(r * lo)), int(round(g * lo)), int(round(b * lo)))
    if relative_luminance(out) > target_lum:
        out = (int(r * lo), int(g * lo), int(b * lo))
    return out


_MAX_CTB_DECOMPRESSED_BYTES = 16 * 1024 * 1024


def _decompress_ctb_text(raw: bytes) -> str | None:
    """Extract plot style text from zlib-compressed or plain-text AutoCAD CTB bytes."""
    if not raw:
        return None

    # Try AutoCAD 60-byte header offset first, then scan common zlib headers (handles 64-bit ezdxf 72B header too)
    candidate_offsets: list[int] = []
    if len(raw) > 60:
        candidate_offsets.append(60)
    for marker in (b"\x78\x9c", b"\x78\x01", b"\x78\xda"):
        pos = raw.find(marker)
        if pos != -1 and pos not in candidate_offsets:
            candidate_offsets.append(pos)

    for offset in candidate_offsets:
        dobj = zlib.decompressobj()
        try:
            data = dobj.decompress(raw[offset:], _MAX_CTB_DECOMPRESSED_BYTES + 1)
        except zlib.error:
            continue
        if len(data) > _MAX_CTB_DECOMPRESSED_BYTES or dobj.unconsumed_tail:
            raise ValueError("CTB decompressed stream exceeds 16 MB safety limit")
        text = data.rstrip(b"\x00").decode("utf-8", errors="replace")
        if "plot_style" in text or "aci_table" in text:
            return text

    if b"plot_style" in raw or b"aci_table" in raw:
        return raw.decode("utf-8", errors="replace")
    return None


def parse_ctb(path: str | Path) -> dict[int, dict[str, Any]]:
    """Parse an AutoCAD plain-text or zlib-compressed .ctb file into an ACI override dict."""
    p = Path(path)
    if not p.is_file():
        return {}
    try:
        from ezdxf.addons import acadctb

        text = _decompress_ctb_text(p.read_bytes())
        if not text:
            return {}
        cleaned = "\n".join(ln for ln in text.splitlines() if ln.strip())
        styles = acadctb.ColorDependentPlotStyles()
        styles.parse(cleaned)
    except Exception:
        return {}

    result: dict[int, dict[str, Any]] = {}
    for aci in range(1, 256):
        try:
            st = styles[aci]
            rgb = st.color
            lw_mm = float(st.get_lineweight()) if st.lineweight else 0.0
            grayscale = bool(st.grayscale)
            screen = int(st.screen)
        except Exception:
            continue
        if rgb is not None or lw_mm > 0.0 or grayscale or screen != 100:
            result[aci] = {
                "rgb": tuple(int(c) for c in rgb) if rgb is not None else None,
                "lineweight_mm": lw_mm if lw_mm > 0.0 else None,
                "grayscale": grayscale,
                "screen": screen,
            }
    return result


def _snap_dxf_lineweight(lw_mm: float) -> int:
    from ezdxf.lldxf import const as dxf_const

    target = int(round(lw_mm * 100.0))
    return min(dxf_const.VALID_DXF_LINEWEIGHTS, key=lambda v: abs(v - target))


def _apply_doc_contrast(
    doc,
    *,
    mode: str,
    ctb_map: dict[int, Any] | None = None,
    lum_bound: float = 0.42,
    min_contrast: float = 2.6,
    only_handles: set[str] | None = None,
) -> None:
    """Shared contrast remapper for white ('light') and black ('dark') paper themes."""
    from ezdxf.colors import aci2rgb

    is_dark = mode == "dark"
    aci_rgb_map: dict[int, tuple[int, int, int]] = {}
    aci_lw_map: dict[int, int] = {}
    lum_key = round(float(lum_bound), 6)
    con_key = round(float(min_contrast), 6)
    cache = _WCAG_BRIGHTEN_CACHE if is_dark else _WCAG_DARKEN_CACHE

    def _memo_adjust(rgb: tuple[int, int, int]) -> tuple[int, int, int]:
        key = (rgb, lum_key, con_key)
        res = cache.get(key)
        if res is None:
            res = (
                wcag_brighten_rgb(rgb, min_rel_lum=lum_bound, min_contrast=min_contrast)
                if is_dark
                else wcag_darken_rgb(rgb, max_rel_lum=lum_bound, min_contrast=min_contrast)
            )
            if len(cache) < 8192:
                cache[key] = res
        return res

    for aci in range(1, 256):
        ctb_entry = ctb_map.get(aci) if ctb_map else None
        ctb_rgb: tuple[int, int, int] | None = None
        ctb_gray = False
        ctb_lw: float | None = None
        if isinstance(ctb_entry, tuple) and len(ctb_entry) >= 3:
            ctb_rgb = (int(ctb_entry[0]), int(ctb_entry[1]), int(ctb_entry[2]))
        elif isinstance(ctb_entry, dict):
            raw_rgb = ctb_entry.get("rgb")
            if raw_rgb is not None:
                ctb_rgb = (int(raw_rgb[0]), int(raw_rgb[1]), int(raw_rgb[2]))
            ctb_gray = bool(ctb_entry.get("grayscale", False))
            ctb_lw = ctb_entry.get("lineweight_mm")

        if ctb_lw is not None and float(ctb_lw) > 0.0:
            aci_lw_map[aci] = _snap_dxf_lineweight(float(ctb_lw))

        if ctb_rgb is not None:
            base = ctb_rgb
            forced = True
        elif not is_dark and aci in (7, 255):
            aci_rgb_map[aci] = DARK_INK
            continue
        elif is_dark and aci == 7:
            aci_rgb_map[aci] = LIGHT_INK
            continue
        else:
            base = tuple(int(c) for c in aci2rgb(aci))
            forced = False

        if ctb_gray:
            lum_g = int(round(0.299 * base[0] + 0.587 * base[1] + 0.114 * base[2]))
            base = (lum_g, lum_g, lum_g)
            forced = True

        adjusted = _memo_adjust(base)
        if forced or adjusted != base:
            aci_rgb_map[aci] = adjusted

    def _apply_obj(obj) -> None:
        if obj.dxf.hasattr("true_color"):
            cur = tuple(int(c) for c in obj.rgb)
            adj = _memo_adjust(cur)
            if adj != cur:
                obj.rgb = adj
            return

        aci = getattr(obj.dxf, "color", 256)
        if aci in aci_rgb_map:
            try:
                obj.rgb = aci_rgb_map[aci]
            except Exception:
                pass
        if aci in aci_lw_map:
            try:
                obj.dxf.lineweight = aci_lw_map[aci]
            except Exception:
                pass

    for ly in doc.layers:
        if ly.is_off() or ly.is_frozen() or ly.dxf.color < 0:
            continue
        _apply_obj(ly)

    def _tweak_single_entity(e) -> str:
        dxftype = e.dxftype()
        if dxftype == "WIPEOUT":
            return dxftype
        _apply_obj(e)
        if dxftype == "MTEXT":
            txt = e.text
            if not is_dark and ("\\C7;" in txt or "\\C255;" in txt or "\\c16777215;" in txt):
                e.text = (
                    txt.replace("\\C7;", "\\C0;")
                    .replace("\\C255;", "\\C0;")
                    .replace("\\c16777215;", "\\c0;")
                )
            elif is_dark and ("\\C0;" in txt or "\\c0;" in txt):
                e.text = txt.replace("\\C0;", "\\C7;").replace("\\c0;", "\\c16777215;")
        elif dxftype == "INSERT" and getattr(e, "attribs", None):
            for att in e.attribs:
                _apply_obj(att)
        return dxftype

    if only_handles is not None:
        entitydb = doc.entitydb
        ref_blocks: set[str] = set()
        for h in only_handles:
            e = entitydb.get(h)
            if e is None:
                continue
            dt = _tweak_single_entity(e)
            if dt == "INSERT":
                bname = getattr(e.dxf, "name", None)
                if bname:
                    ref_blocks.add(bname)
            elif dt in ("DIMENSION", "ACAD_TABLE"):
                gname = getattr(e.dxf, "geometry", None)
                if gname:
                    ref_blocks.add(gname)

        seen_blocks: set[str] = set()
        queue = list(ref_blocks)
        while queue:
            bname = queue.pop()
            if not bname or bname in seen_blocks:
                continue
            seen_blocks.add(bname)
            blk = doc.blocks.get(bname)
            if blk is None:
                continue
            for be in blk:
                dt = _tweak_single_entity(be)
                if dt == "INSERT":
                    sub_name = getattr(be.dxf, "name", None)
                    if sub_name and sub_name not in seen_blocks:
                        queue.append(sub_name)
                elif dt in ("DIMENSION", "ACAD_TABLE"):
                    gname = getattr(be.dxf, "geometry", None)
                    if gname and gname not in seen_blocks:
                        queue.append(gname)
        return

    for ly in doc.layouts:
        for e in ly:
            _tweak_single_entity(e)
    for blk in doc.blocks:
        for e in blk:
            _tweak_single_entity(e)


def darken_doc_for_white_paper(
    doc,
    ctb_map: dict[int, Any] | None = None,
    max_rel_lum: float = 0.42,
    min_contrast: float = 2.6,
    only_handles: set[str] | None = None,
) -> None:
    """Adaptively remap all 1..255 ACI, TrueColor, and optional CTB styles for white paper."""
    _apply_doc_contrast(
        doc, mode="light", ctb_map=ctb_map, lum_bound=max_rel_lum,
        min_contrast=min_contrast, only_handles=only_handles,
    )


def brighten_doc_for_dark_paper(
    doc,
    ctb_map: dict[int, Any] | None = None,
    min_rel_lum: float = 0.16,
    min_contrast: float = 3.5,
    only_handles: set[str] | None = None,
) -> None:
    """Adaptively brighten dark ACI/TrueColor lines (e.g. dark blue/black) for black paper."""
    _apply_doc_contrast(
        doc, mode="dark", ctb_map=ctb_map, lum_bound=min_rel_lum,
        min_contrast=min_contrast, only_handles=only_handles,
    )


def _unpack_bbox(view_bbox: dict | tuple[float, float, float, float]) -> tuple[float, float, float, float, float, float]:
    if isinstance(view_bbox, dict):
        xmin = float(view_bbox["xmin"])
        ymin = float(view_bbox["ymin"])
        xmax = float(view_bbox["xmax"])
        ymax = float(view_bbox["ymax"])
    else:
        xmin, ymin, xmax, ymax = (float(v) for v in view_bbox)
    width = max(xmax - xmin, 1e-12)
    height = max(ymax - ymin, 1e-12)
    return xmin, ymin, xmax, ymax, width, height


def _normalize_norm_coords(norm_coords: tuple[float, ...] | list[float]) -> tuple[float, ...]:
    """Normalize canonical [0..1] or legacy [0..1000] coordinates into clamped [0..1] fractions."""
    vals = [float(v) for v in norm_coords]
    if any(v > 1.0 for v in vals):
        vals = [v / 1000.0 for v in vals]
    return tuple(max(0.0, min(1.0, v)) for v in vals)


def world_to_norm(
    coords: tuple[float, ...] | list[float],
    view_bbox: dict | tuple[float, float, float, float],
    *,
    scale: float = 1.0,
) -> tuple[float, ...]:
    """Map CAD world point (x, y) or box (xmin, ymin, xmax, ymax) into top-left [0..1] space."""
    xmin, _, _, ymax, width, height = _unpack_bbox(view_bbox)
    s = float(scale)
    if len(coords) == 2:
        x, y = float(coords[0]), float(coords[1])
        return (((x - xmin) / width) * s, ((ymax - y) / height) * s)
    if len(coords) == 4:
        wx0, wy0, wx1, wy1 = (float(v) for v in coords)
        x_lo, x_hi = min(wx0, wx1), max(wx0, wx1)
        y_lo, y_hi = min(wy0, wy1), max(wy0, wy1)
        return (
            ((x_lo - xmin) / width) * s,
            ((ymax - y_hi) / height) * s,
            ((x_hi - xmin) / width) * s,
            ((ymax - y_lo) / height) * s,
        )
    raise ValueError(f"Expected 2 or 4 coordinates, got {len(coords)}")


def norm_to_world(
    norm_coords: tuple[float, ...] | list[float],
    view_bbox: dict | tuple[float, float, float, float],
) -> tuple[float, ...]:
    """Map top-left [0..1] (or legacy 0..1000) normalized point or box back to CAD world coords."""
    xmin, _, _, ymax, width, height = _unpack_bbox(view_bbox)
    vals = _normalize_norm_coords(norm_coords)

    if len(vals) == 2:
        nx, ny = vals
        return (xmin + nx * width, ymax - ny * height)
    if len(vals) == 4:
        nx0, ny0, nx1, ny1 = vals
        x_lo, x_hi = min(nx0, nx1), max(nx0, nx1)
        y_top, y_bot = min(ny0, ny1), max(ny0, ny1)
        return (
            xmin + x_lo * width,
            ymax - y_bot * height,
            xmin + x_hi * width,
            ymax - y_top * height,
        )
    raise ValueError(f"Expected 2 or 4 coordinates, got {len(norm_coords)}")


def _load_pil_font(size: int):
    from PIL import ImageFont

    candidates = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ] + [str(p) for p in find_cjk_fonts()]
    for fp in candidates:
        if Path(fp).is_file():
            try:
                return ImageFont.truetype(fp, size=size)
            except Exception:
                continue
    return ImageFont.load_default()


def _fmt_world_tick(val: float, span: float) -> str:
    if span >= 100.0:
        return f"{val:.0f}"
    if span >= 10.0:
        return f"{val:.1f}"
    return f"{val:.2f}"


def add_coord_grid_ruler(
    img_path: str | Path,
    view_bbox: dict | tuple[float, float, float, float],
    divisions: int = 4,
) -> Path:
    """Overlay crisp border CAD coordinate ticks, translucent grid lines, and A1..D4 cell tags."""
    from PIL import Image, ImageDraw

    p = Path(img_path)
    divs = max(1, min(26, int(divisions)))
    xmin, ymin, xmax, ymax, width, height = _unpack_bbox(view_bbox)

    with Image.open(p) as base_im:
        base_rgba = base_im.convert("RGBA")

    w, h = base_rgba.size
    overlay = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)
    font = _load_pil_font(max(11, min(16, int(min(w, h) * 0.022))))

    grid_color = (30, 90, 170, 72)
    pill_bg = (255, 255, 255, 205)
    pill_border = (30, 90, 170, 130)
    text_color = (22, 27, 34, 240)
    cell_color = (25, 70, 140, 210)

    def _draw_badge(x: float, y: float, text: str, fg: tuple[int, int, int, int]) -> None:
        tb = draw.textbbox((0, 0), text, font=font)
        tw, th = tb[2] - tb[0], tb[3] - tb[1]
        pad_x, pad_y = 4, 2
        bx0 = max(2.0, min(float(w - tw - pad_x * 2 - 2), x))
        by0 = max(2.0, min(float(h - th - pad_y * 2 - 2), y))
        draw.rectangle(
            [bx0, by0, bx0 + tw + pad_x * 2, by0 + th + pad_y * 2],
            fill=pill_bg,
            outline=pill_border,
            width=1,
        )
        draw.text((bx0 + pad_x - tb[0], by0 + pad_y - tb[1]), text, font=font, fill=fg)

    for i in range(1, divs):
        px = w * i / divs
        py = h * i / divs
        draw.line([(px, 0), (px, h)], fill=grid_color, width=1)
        draw.line([(0, py), (w, py)], fill=grid_color, width=1)

    for i in range(divs + 1):
        frac = i / divs
        wx = xmin + width * frac
        wy = ymax - height * frac
        px = min(w - 4, max(2, int(round(w * frac))))
        py = min(h - 4, max(2, int(round(h * frac))))
        if i < divs:
            _draw_badge(px + 3, 3, _fmt_world_tick(wx, width), text_color)
            _draw_badge(3, py + (20 if i == 0 else 3), _fmt_world_tick(wy, height), text_color)

    for col in range(divs):
        col_lbl = chr(ord("A") + col)
        for row in range(divs):
            cell_x = w * col / divs + 6
            cell_y = h * row / divs + (24 if row == 0 else 6)
            if col == 0:
                cell_x += 44
            _draw_badge(cell_x, cell_y, f"{col_lbl}{row + 1}", cell_color)

    merged = Image.alpha_composite(base_rgba, overlay).convert("RGB")
    ext = p.suffix.lower()
    if ext in (".jpg", ".jpeg"):
        merged.save(p, "JPEG", quality=86, optimize=True)
    else:
        merged.save(p)
    return p


def make_fast_pymupdf_backend():
    """Return a PyMuPdfBackend subclass that commits every 500 shapes to avoid O(N^2) slowdown."""
    from ezdxf.addons.drawing.pymupdf import PyMuPdfBackend, PyMuPdfRenderBackend

    class FastPyMuPdfRenderBackend(PyMuPdfRenderBackend):
        def __init__(self, page, settings, flush_every: int = 500):
            super().__init__(page, settings)
            self._flush_every = flush_every
            self._ops = 0

        def _maybe_flush(self) -> None:
            self._ops += 1
            if self._ops >= self._flush_every:
                self.content_shape.commit()
                self.content_shape = self.page.new_shape()
                self._ops = 0

        def finish_line(self, shape, properties, close) -> None:
            super().finish_line(shape, properties, close)
            self._maybe_flush()

        def finish_filling(self, shape, properties) -> None:
            super().finish_filling(shape, properties)
            self._maybe_flush()

    class FastPyMuPdfBackend(PyMuPdfBackend):
        def make_backend(self, page, settings):
            return FastPyMuPdfRenderBackend(page, settings)

    return FastPyMuPdfBackend


_FAST_PYMUPDF_BACKEND: Any = None


def _get_fast_pymupdf_backend():
    global _FAST_PYMUPDF_BACKEND
    if _FAST_PYMUPDF_BACKEND is None:
        _FAST_PYMUPDF_BACKEND = make_fast_pymupdf_backend()
    return _FAST_PYMUPDF_BACKEND


def __getattr__(name: str) -> Any:
    if name == "FastPyMuPdfBackend":
        cls = _get_fast_pymupdf_backend()
        globals()["FastPyMuPdfBackend"] = cls
        return cls
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


def record_layout_pymupdf(
    doc,
    layout_obj,
    theme: str = "color",
    rot_mat: Matrix44 | None = None,
    mega_fast: bool = False,
    full_hatch: bool = False,
    vis_count: int = 0,
    spatial_handles: set[str] | None = None,
    hatching_timeout: float = 1.5,
    min_hatch_line_distance: float = 0.4,
    preserve_hatch_and_lines: bool = True,
):
    """Record layout vector commands, preserving full hatch/line fidelity in spatial crop mode."""
    from ezdxf.addons.drawing import Frontend, RenderContext
    from ezdxf.addons.drawing.config import (
        BackgroundPolicy,
        ColorPolicy,
        Configuration,
        HatchPolicy,
        LinePolicy,
    )

    if theme == "color":
        bg_pol, col_pol = BackgroundPolicy.WHITE, ColorPolicy.COLOR
    elif theme == "dark":
        bg_pol, col_pol = BackgroundPolicy.BLACK, ColorPolicy.COLOR
    else:
        bg_pol, col_pol = BackgroundPolicy.WHITE, ColorPolicy.BLACK

    if spatial_handles is not None:
        if preserve_hatch_and_lines:
            # Local spatial crop: never downgrade hatches or dashed lines regardless of total vis_count
            hatch_pol = HatchPolicy.NORMAL
            line_pol = LinePolicy.ACCURATE
            eff_min_hatch_dist = 0.0001
            eff_timeout = max(float(hatching_timeout), 5.0)
        else:
            # Macro LOD overview: keep fast hatch/line policy so large hatches never hang PyMuPDF
            downgrade = not full_hatch
            hatch_pol = HatchPolicy.IGNORE if downgrade else HatchPolicy.NORMAL
            line_pol = LinePolicy.SOLID if downgrade else LinePolicy.ACCURATE
            eff_min_hatch_dist = float(min_hatch_line_distance)
            eff_timeout = min(float(hatching_timeout), 0.5) if downgrade else float(hatching_timeout)
        handles_set = set(spatial_handles)
    else:
        downgrade = bool(mega_fast or (vis_count > 60000 and not full_hatch))
        hatch_pol = HatchPolicy.IGNORE if downgrade else HatchPolicy.NORMAL
        line_pol = LinePolicy.SOLID if downgrade else LinePolicy.ACCURATE
        eff_min_hatch_dist = float(min_hatch_line_distance)
        eff_timeout = float(hatching_timeout)
        handles_set = None

    backend_cls = _get_fast_pymupdf_backend()
    rec = backend_cls()
    cfg = Configuration(
        background_policy=bg_pol,
        color_policy=col_pol,
        hatch_policy=hatch_pol,
        line_policy=line_pol,
        hatching_timeout=eff_timeout,
        min_hatch_line_distance=eff_min_hatch_dist,
        min_lineweight=0.18,
        lineweight_scaling=0.8,
    )
    buf = io.StringIO()
    ez_logger = logging.getLogger("ezdxf")
    prev_level = ez_logger.level
    ez_logger.setLevel(logging.ERROR)
    try:
        with contextlib.redirect_stdout(buf):
            ctx = RenderContext(doc)
            if handles_set is not None:
                sub_entities = [e for e in layout_obj if getattr(e.dxf, "handle", None) in handles_set]
                ctx.set_current_layout(layout_obj)
                fe = Frontend(ctx, rec, config=cfg)
                fe.set_background(ctx.current_layout_properties.background_color)
                fe.parent_stack = []
                fe.draw_entities(sub_entities)
                fe.pipeline.finalize()
            else:
                Frontend(ctx, rec, config=cfg).draw_layout(layout_obj, finalize=True)
    finally:
        ez_logger.setLevel(prev_level)

    if rot_mat is not None:
        player = rec.player()
        player.transform(rot_mat)
        rec2 = backend_cls()
        player.replay(rec2)
        return rec2
    return rec


def replay_region_to_pdf_bytes(
    rec,
    target_bbox: tuple[float, float, float, float] | None = None,
    output_layers: bool = True,
    inplace: bool = False,
) -> bytes:
    """Replay a recorded layout (or target bounding box) into vector PDF bytes."""
    from ezdxf.addons.drawing import layout as dlayout
    from ezdxf.math import BoundingBox2d

    backend_cls = _get_fast_pymupdf_backend()
    if inplace:
        cloned = rec
    else:
        cloned = backend_cls()
        rec.player().copy().replay(cloned)

    rb = None
    w_mm, h_mm = 420, 297
    if target_bbox is not None:
        xmin, ymin, xmax, ymax = target_bbox
        rb = BoundingBox2d([(xmin, ymin), (xmax, ymax)])
        if (ymax - ymin) > (xmax - xmin) * 1.15:
            w_mm, h_mm = 297, 420
    else:
        bb = cloned.player().bbox()
        if bb.has_data and bb.size.y > bb.size.x * 1.15:
            w_mm, h_mm = 297, 420

    page = dlayout.Page(w_mm, h_mm, dlayout.Units.mm, margins=dlayout.Margins.all(4))
    settings = dlayout.Settings(fit_page=True, crop_at_margins=True, output_layers=output_layers)
    try:
        return cloned.get_pdf_bytes(page, settings=settings, render_box=rb)
    except ValueError as exc:
        if "empty bounding box" not in str(exc).lower():
            raise
        import pymupdf

        blank = pymupdf.open()
        blank.new_page(width=w_mm * 72.0 / 25.4, height=h_mm * 72.0 / 25.4)
        out_bytes = blank.tobytes()
        blank.close()
        return out_bytes


def _save_pixmap_jpg(pix, out_path: Path, max_kb: int) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    for q in (84, 76, 68, 60, 52):
        pix.pil_save(str(out_path), format="JPEG", quality=q, optimize=True)
        if out_path.stat().st_size <= max_kb * 1024:
            break
    return out_path


def pdf_bytes_to_jpg_regions(
    pdf_bytes: bytes,
    clip_rects_or_paths,
    max_px: int = 980,
    max_kb: int = 98,
) -> list[Path]:
    """Slice one PDF page via a single pymupdf.DisplayList into multiple bounded-size JPEG files."""
    import pymupdf

    if isinstance(clip_rects_or_paths, dict):
        items = [(rect, Path(p)) for p, rect in clip_rects_or_paths.items()]
    else:
        items = []
        for entry in clip_rects_or_paths:
            if isinstance(entry, (str, Path)):
                items.append((None, Path(entry)))
            else:
                a, b = entry
                if isinstance(a, (str, Path)):
                    items.append((b, Path(a)))
                else:
                    items.append((a, Path(b)))

    out_paths: list[Path] = []
    pdf_doc = pymupdf.open(stream=pdf_bytes, filetype="pdf")
    try:
        pg = pdf_doc[0]
        dl = pg.get_displaylist()
        page_rect = dl.rect
        for clip_rect, out_path in items:
            if clip_rect is None:
                clip = page_rect
            else:
                clip = pymupdf.Rect(clip_rect) & page_rect
                if clip.is_empty or clip.width <= 0 or clip.height <= 0:
                    clip = page_rect
            max_scale = 24.0 if clip_rect is not None else 3.0
            scale = min(max_px / max(1.0, max(clip.width, clip.height)), max_scale)
            pix = dl.get_pixmap(matrix=pymupdf.Matrix(scale, scale), alpha=False, clip=clip)
            out_paths.append(_save_pixmap_jpg(pix, out_path, max_kb=max_kb))
    finally:
        pdf_doc.close()
    return out_paths


def world_bbox_to_pdf_rect(
    sub_bbox: tuple[float, float, float, float],
    full_bbox: tuple[float, float, float, float],
    page_rect: Any,
    margin_mm: float = 4.0,
) -> tuple[float, float, float, float]:
    """Map a CAD world bbox inside full_bbox onto PyMuPDF page coordinates (origin top-left)."""
    fx0, fy0, fx1, fy1 = full_bbox
    sx0, sy0, sx1, sy1 = sub_bbox
    fw = max(fx1 - fx0, 1e-6)
    fh = max(fy1 - fy0, 1e-6)
    margin_pt = margin_mm * 72.0 / 25.4
    pw = max(float(page_rect.width) - 2.0 * margin_pt, 1.0)
    ph = max(float(page_rect.height) - 2.0 * margin_pt, 1.0)
    scale = min(pw / fw, ph / fh)
    drawn_w = fw * scale
    drawn_h = fh * scale
    ox = margin_pt + 0.5 * (pw - drawn_w)
    oy = margin_pt + 0.5 * (ph - drawn_h)

    px0 = ox + (sx0 - fx0) * scale
    px1 = ox + (sx1 - fx0) * scale
    py0 = oy + (fy1 - sy1) * scale
    py1 = oy + (fy1 - sy0) * scale
    return (min(px0, px1), min(py0, py1), max(px0, px1), max(py0, py1))


pdf_bytes_to_jpg_displaylist = pdf_bytes_to_jpg_regions


def pdf_bytes_to_jpg(
    pdf_bytes: bytes,
    out_path: str | Path,
    max_px: int = 980,
    max_kb: int = 98,
) -> Path:
    """Rasterize a single-page PDF byte stream into a bounded-size JPEG via DisplayList."""
    return pdf_bytes_to_jpg_regions(pdf_bytes, [(None, Path(out_path))], max_px=max_px, max_kb=max_kb)[0]


def _render_matplotlib(
    doc,
    layout_obj,
    out_path: Path,
    fmt: str = "pdf",
    theme: str = "color",
    target_bbox=None,
    max_px: int = 980,
    max_kb: int = 98,
) -> Path:
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from ezdxf.addons.drawing import Frontend, RenderContext
    from ezdxf.addons.drawing.config import BackgroundPolicy, ColorPolicy, Configuration
    from ezdxf.addons.drawing.matplotlib import MatplotlibBackend
    from matplotlib import font_manager
    from PIL import Image

    for fp in find_cjk_fonts():
        try:
            font_manager.fontManager.addfont(str(fp))
        except Exception:
            pass
    plt.rcParams["font.sans-serif"] = ["Noto Sans CJK SC", "Noto Sans CJK JP", "WenQuanYi Zen Hei", "DejaVu Sans"]
    plt.rcParams["axes.unicode_minus"] = False

    if theme == "color":
        bg_pol, col_pol, face = BackgroundPolicy.WHITE, ColorPolicy.COLOR, "white"
    elif theme == "dark":
        bg_pol, col_pol, face = BackgroundPolicy.BLACK, ColorPolicy.COLOR, "black"
    else:
        bg_pol, col_pol, face = BackgroundPolicy.WHITE, ColorPolicy.BLACK, "white"

    fig = plt.figure(figsize=(16.54, 11.69), dpi=180 if fmt == "pdf" else 150, facecolor=face)
    ax = fig.add_axes([0.02, 0.02, 0.96, 0.96], facecolor=face)
    cfg = Configuration(background_policy=bg_pol, color_policy=col_pol, min_lineweight=0.18, lineweight_scaling=0.8)
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        Frontend(RenderContext(doc), MatplotlibBackend(ax), config=cfg).draw_layout(layout_obj, finalize=True)
    if target_bbox is not None:
        xmin, ymin, xmax, ymax = target_bbox
        ax.set_xlim(xmin, xmax)
        ax.set_ylim(ymin, ymax)
        ax.set_aspect("equal", adjustable="box")

    out_path.parent.mkdir(parents=True, exist_ok=True)
    if fmt == "pdf":
        fig.savefig(str(out_path), format="pdf", bbox_inches="tight", pad_inches=0.12, facecolor=face)
        plt.close(fig)
        return out_path

    with tempfile.NamedTemporaryFile(suffix=".png", delete=False) as tf:
        tmp_png = Path(tf.name)
    try:
        fig.savefig(str(tmp_png), format="png", dpi=160, bbox_inches="tight", pad_inches=0.06, facecolor=face)
        plt.close(fig)
        im = Image.open(tmp_png).convert("RGB")
        im.thumbnail((max_px, max_px), Image.Resampling.LANCZOS)
        for q in (84, 76, 68, 60, 52):
            im.save(str(out_path), "JPEG", quality=q, optimize=True)
            if out_path.stat().st_size <= max_kb * 1024:
                break
    finally:
        tmp_png.unlink(missing_ok=True)
    return out_path


def render_layout(
    doc,
    layout_obj,
    out_path: str | Path,
    fmt: str = "pdf",
    theme: str = "color",
    engine: str = "pymupdf",
    bbox=None,
    smart_bbox=None,
    rot_mat: Matrix44 | None = None,
    vis_count: int = 0,
    full_hatch: bool = False,
    max_px: int = 980,
    max_kb: int = 98,
    spatial_handles: set[str] | None = None,
    ctb_map: dict[int, Any] | None = None,
    hatching_timeout: float = 1.5,
    min_hatch_line_distance: float = 0.4,
    coord_grid: bool = False,
    grid_divisions: int = 4,
    preserve_hatch_and_lines: bool = True,
) -> Path:
    """Render a CAD layout (or spatial-filtered crop) to PDF or bounded JPEG."""
    import time

    out_p = Path(out_path)
    mode = "crop" if bbox is not None else ("pdf" if fmt == "pdf" else "overview")
    with trace_stage(
        "render.layout",
        mode=mode,
        theme=theme,
        engine=engine,
        fmt=fmt,
        vis_count=vis_count,
        spatial_handles=(len(spatial_handles) if spatial_handles is not None else "all"),
        preserve_hf=preserve_hatch_and_lines,
    ) as tf:
        contrast_tag = f"{theme}:{id(ctb_map) if ctb_map else 'none'}:full"
        already_full = getattr(doc, "_cadpeek_contrast_tag", None) == contrast_tag
        tf["contrast_cached"] = already_full
        t_c = time.perf_counter()
        if not already_full:
            if theme == "color":
                darken_doc_for_white_paper(doc, ctb_map=ctb_map, only_handles=spatial_handles)
                if spatial_handles is None:
                    doc._cadpeek_contrast_tag = contrast_tag
            elif theme == "dark":
                brighten_doc_for_dark_paper(doc, ctb_map=ctb_map, only_handles=spatial_handles)
                if spatial_handles is None:
                    doc._cadpeek_contrast_tag = contrast_tag
        tf["contrast_ms"] = round((time.perf_counter() - t_c) * 1000.0, 1)

        target_bbox = bbox
        if target_bbox is None and smart_bbox is not None:
            pad_x = max(1.0, smart_bbox["width"] * 0.025)
            pad_y = max(1.0, smart_bbox["height"] * 0.025)
            target_bbox = (
                smart_bbox["xmin"] - pad_x,
                smart_bbox["ymin"] - pad_y,
                smart_bbox["xmax"] + pad_x,
                smart_bbox["ymax"] + pad_y,
            )

        if engine == "mpl":
            t_m = time.perf_counter()
            res = _render_matplotlib(
                doc, layout_obj, out_p, fmt=fmt, theme=theme,
                target_bbox=target_bbox, max_px=max_px, max_kb=max_kb,
            )
            tf["mpl_ms"] = round((time.perf_counter() - t_m) * 1000.0, 1)
        else:
            mega_fast = bool(
                vis_count > 60000
                and not full_hatch
                and (spatial_handles is None or not preserve_hatch_and_lines)
            )
            tf["mega_fast"] = mega_fast
            t_rec = time.perf_counter()
            rec = record_layout_pymupdf(
                doc,
                layout_obj,
                theme=theme,
                rot_mat=rot_mat,
                mega_fast=mega_fast,
                full_hatch=full_hatch,
                vis_count=vis_count,
                spatial_handles=spatial_handles,
                hatching_timeout=hatching_timeout,
                min_hatch_line_distance=min_hatch_line_distance,
                preserve_hatch_and_lines=preserve_hatch_and_lines,
            )
            tf["record_ms"] = round((time.perf_counter() - t_rec) * 1000.0, 1)

            # JPEG previews/crops never need PDF OCG optional-content layers (major speedup on dense drawings).
            output_layers = (
                False if fmt != "pdf"
                else (True if (spatial_handles is not None and preserve_hatch_and_lines) else (not mega_fast))
            )
            t_rep = time.perf_counter()
            pdf_bytes = replay_region_to_pdf_bytes(rec, target_bbox=target_bbox, output_layers=output_layers, inplace=True)
            tf["replay_ms"] = round((time.perf_counter() - t_rep) * 1000.0, 1)

            out_p.parent.mkdir(parents=True, exist_ok=True)
            if fmt == "pdf":
                out_p.write_bytes(pdf_bytes)
                res = out_p
            else:
                t_ras = time.perf_counter()
                res = pdf_bytes_to_jpg(pdf_bytes, out_p, max_px=max_px, max_kb=max_kb)
                tf["raster_ms"] = round((time.perf_counter() - t_ras) * 1000.0, 1)

        if coord_grid and fmt != "pdf" and target_bbox is not None:
            t_g = time.perf_counter()
            add_coord_grid_ruler(res, target_bbox, divisions=grid_divisions)
            tf["grid_ms"] = round((time.perf_counter() - t_g) * 1000.0, 1)

        if res.is_file():
            tf["out_kb"] = round(res.stat().st_size / 1024.0, 1)
        return res
