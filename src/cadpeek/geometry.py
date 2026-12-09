# -*- coding: utf-8 -*-
r"""
cadpeek.geometry — Self-contained 2D CAD geometry analysis, frame detection,
O(N log N) concentric ring clustering, and hybrid LINE+TEXT grid table extraction.
"""

from __future__ import annotations

import contextlib
import io
import logging
import math
from collections import Counter, defaultdict
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from ezdxf.math import Matrix44
    from shapely import LineString, Polygon

from .text import aci_label, decode_cad_text

_ORTHO_TAN_TOL = math.tan(math.radians(1.5))


def get_layer_states(doc) -> dict[str, dict]:
    """Return visibility and color metadata for every layer in a DXF document."""
    states: dict[str, dict] = {}
    for ly in doc.layers:
        raw_color = ly.dxf.color
        is_off = ly.is_off() or ly.is_frozen() or (raw_color < 0)
        states[ly.dxf.name] = {
            "name": ly.dxf.name,
            "aci": abs(int(raw_color)),
            "color_name": aci_label(raw_color),
            "visible": not is_off,
        }
    return states


def entity_visible(e, layer_states: dict) -> bool:
    """Return True if an entity is visible according to its flag and layer state."""
    if getattr(e.dxf, "invisible", 0):
        return False
    ly = getattr(e.dxf, "layer", "0")
    st = layer_states.get(ly)
    if st is not None and not st["visible"]:
        return False
    return True


def entity_aci(e, layer_states: dict | Any, parent_aci: int | None = None) -> int:
    """Resolve effective AutoCAD Color Index (ACI) for an entity.

    Color 256 resolves via layer; color 0 (ByBlock) resolves to ``parent_aci``
    when provided, or preserves ``0`` instead of silently mapping to ``7``.
    """
    c = getattr(e.dxf, "color", 256)
    if c == 256:
        ly_name = getattr(e.dxf, "layer", "0")
        if isinstance(layer_states, dict):
            st = layer_states.get(ly_name)
            return st["aci"] if st else 7
        if hasattr(layer_states, "layers"):
            ly = layer_states.layers.get(ly_name)
            if ly is not None:
                return abs(int(ly.dxf.color))
        return 7
    if c == 0:
        return abs(int(parent_aci)) if parent_aci is not None else 0
    return abs(int(c))


def ocs_pt_2d(e, x: float, y: float) -> tuple[float, float]:
    """Convert OCS 2D point to WCS when extrusion != (0,0,1) (e.g. mirrored Z=-1)."""
    ext = getattr(e.dxf, "extrusion", None)
    if ext is not None and (abs(float(ext[0])) > 1e-6 or abs(float(ext[1])) > 1e-6 or float(ext[2]) < 0.999999):
        try:
            w = e.ocs().to_wcs((x, y, float(getattr(e.dxf, "elevation", 0.0))))
            return float(w.x), float(w.y)
        except Exception:
            pass
    return x, y


def rot_pt(x: float, y: float, rot_mat: Matrix44 | None) -> tuple[float, float]:
    """Apply optional 2D/4x4 UCS rotation matrix to a WCS point."""
    if rot_mat is None:
        return x, y
    v = rot_mat.transform((x, y, 0.0))
    return float(v.x), float(v.y)


def silent_virtual_entities(e) -> list:
    """Expand virtual_entities() safely with stdout and ezdxf FIELD warning logs suppressed."""
    buf = io.StringIO()
    ez_log = logging.getLogger("ezdxf")
    prev_level = ez_log.level
    ez_log.setLevel(logging.ERROR)
    try:
        with contextlib.redirect_stdout(buf):
            try:
                return list(e.virtual_entities())
            except Exception:
                return []
    finally:
        ez_log.setLevel(prev_level)


def _adaptive_sagitta(pts_hint: Any) -> float:
    if not pts_hint:
        return 0.5
    xs = [float(p[0]) for p in pts_hint]
    ys = [float(p[1]) for p in pts_hint]
    if not xs:
        return 0.5
    span = max(max(xs) - min(xs), max(ys) - min(ys), 1.0)
    return 0.5 if span <= 1000.0 else span * 0.001


def _transform_pts(
    pts: list[tuple[float, float]],
    local_mat: Matrix44 | None = None,
    rot_mat: Matrix44 | None = None,
) -> list[tuple[float, float]]:
    out: list[tuple[float, float]] = []
    for x, y in pts:
        if local_mat is not None:
            v = local_mat.transform((x, y, 0.0))
            x, y = float(v.x), float(v.y)
        out.append(rot_pt(x, y, rot_mat))
    return out


def _bbox_from_pts(pts: list[tuple[float, float]]) -> tuple[float, float, float, float] | None:
    if not pts:
        return None
    xs = [p[0] for p in pts]
    ys = [p[1] for p in pts]
    return (min(xs), min(ys), max(xs), max(ys))


def _arc_sample_pts(e) -> list[tuple[float, float]]:
    cx, cy = float(e.dxf.center.x), float(e.dxf.center.y)
    r = abs(float(e.dxf.radius))
    if r <= 0.0:
        return [ocs_pt_2d(e, cx, cy)]
    sa = float(getattr(e.dxf, "start_angle", 0.0)) % 360.0
    ea = float(getattr(e.dxf, "end_angle", 360.0)) % 360.0
    sweep = (ea - sa) % 360.0
    if sweep == 0.0:
        sweep = 360.0
    angles = [sa, (sa + sweep) % 360.0]
    for card in (0.0, 90.0, 180.0, 270.0):
        delta = (card - sa) % 360.0
        if 0.0 < delta < sweep:
            angles.append(card)
    return [ocs_pt_2d(e, cx + r * math.cos(math.radians(a)), cy + r * math.sin(math.radians(a))) for a in angles]


def _hatch_pts(e) -> list[tuple[float, float]]:
    pts: list[tuple[float, float]] = []
    elev = float(getattr(e.dxf, "elevation", (0.0, 0.0, 0.0))[2] if hasattr(getattr(e.dxf, "elevation", None), "__len__") else getattr(e.dxf, "elevation", 0.0))
    ocs = None
    try:
        ocs = e.ocs()
    except Exception:
        ocs = None

    def to_wcs_xy(x: float, y: float) -> tuple[float, float]:
        if ocs is not None:
            try:
                w = ocs.to_wcs((x, y, elev))
                return float(w.x), float(w.y)
            except Exception:
                pass
        return float(x), float(y)

    try:
        for path in e.paths:
            if hasattr(path, "vertices"):
                for v in path.vertices:
                    pts.append(to_wcs_xy(float(v[0]), float(v[1])))
            elif hasattr(path, "edges"):
                for edge in path.edges:
                    ename = type(edge).__name__
                    if ename == "LineEdge":
                        pts.append(to_wcs_xy(float(edge.start[0]), float(edge.start[1])))
                        pts.append(to_wcs_xy(float(edge.end[0]), float(edge.end[1])))
                    elif ename == "ArcEdge":
                        cx, cy = float(edge.center[0]), float(edge.center[1])
                        r = abs(float(edge.radius))
                        pts.append(to_wcs_xy(cx - r, cy - r))
                        pts.append(to_wcs_xy(cx + r, cy + r))
                    elif ename == "EllipseEdge":
                        cx, cy = float(edge.center[0]), float(edge.center[1])
                        mx, my = float(edge.major_axis[0]), float(edge.major_axis[1])
                        mr = math.hypot(mx, my)
                        pts.append(to_wcs_xy(cx - mr, cy - mr))
                        pts.append(to_wcs_xy(cx + mr, cy + mr))
                    elif ename == "SplineEdge":
                        for cp in getattr(edge, "control_points", ()) or getattr(edge, "fit_points", ()):
                            pts.append(to_wcs_xy(float(cp[0]), float(cp[1])))
    except Exception:
        pass
    return pts


def _primitive_pts_wcs(e, doc=None) -> list[tuple[float, float]]:
    """Collect representative 2D WCS points for a non-INSERT entity."""
    t = e.dxftype()
    if t == "LINE":
        return [(float(e.dxf.start.x), float(e.dxf.start.y)), (float(e.dxf.end.x), float(e.dxf.end.y))]
    if t == "POINT":
        p = e.dxf.location
        return [(float(p.x), float(p.y))]
    if t == "CIRCLE":
        cx, cy = float(e.dxf.center.x), float(e.dxf.center.y)
        r = abs(float(e.dxf.radius))
        ext = getattr(e.dxf, "extrusion", None)
        if ext is not None and (abs(float(ext.x)) > 1e-6 or abs(float(ext.y)) > 1e-6):
            return [
                ocs_pt_2d(e, cx + r * math.cos(a), cy + r * math.sin(a))
                for a in (0.0, math.pi * 0.5, math.pi, math.pi * 1.5)
            ]
        wx, wy = ocs_pt_2d(e, cx, cy)
        return [(wx - r, wy - r), (wx + r, wy + r)]
    if t == "ARC":
        return _arc_sample_pts(e)
    if t == "LWPOLYLINE":
        raw = list(e.get_points())
        if not raw:
            return []
        step = 1 if len(raw) <= 60 else max(1, len(raw) // 30)
        pts = [ocs_pt_2d(e, float(p[0]), float(p[1])) for p in raw[::step]]
        if step > 1:
            pts.append(ocs_pt_2d(e, float(raw[-1][0]), float(raw[-1][1])))
        return pts
    if t == "POLYLINE":
        try:
            return [(float(v.x), float(v.y)) for v in e.points_in_wcs()]
        except Exception:
            return []
    if t == "SPLINE":
        hint = list(getattr(e, "control_points", ()) or ()) or list(getattr(e, "fit_points", ()) or ())
        tol = _adaptive_sagitta(hint)
        try:
            flat = [(float(p.x), float(p.y)) for p in e.flattening(tol)]
            if flat:
                return flat
        except Exception:
            pass
        return [(float(p[0]), float(p[1])) for p in hint]
    if t == "ELLIPSE":
        c = e.dxf.center
        ma = e.dxf.major_axis
        mr = math.hypot(float(ma.x), float(ma.y))
        tol = 0.5 if mr <= 500.0 else mr * 0.002
        try:
            flat = [(float(p.x), float(p.y)) for p in e.flattening(tol)]
            if flat:
                return flat
        except Exception:
            pass
        pts = [(float(c.x), float(c.y))]
        for attr in ("start_point", "end_point"):
            try:
                p = getattr(e, attr)
                pts.append((float(p.x), float(p.y)))
            except Exception:
                pass
        return pts
    if t in ("SOLID", "TRACE", "3DFACE"):
        try:
            return [(float(v.x), float(v.y)) for v in e.wcs_vertices()]
        except Exception:
            pts = []
            for k in ("vtx0", "vtx1", "vtx2", "vtx3"):
                if e.dxf.hasattr(k):
                    v = e.dxf.get(k)
                    pts.append(ocs_pt_2d(e, float(v.x), float(v.y)) if t in ("SOLID", "TRACE") else (float(v.x), float(v.y)))
            return pts
    if t == "HATCH":
        return _hatch_pts(e)
    if t in ("TEXT", "ATTRIB", "ATTDEF"):
        txt = getattr(e.dxf, "text", "") or ""
        if not str(txt).strip():
            return []
        ins = e.dxf.insert
        return [ocs_pt_2d(e, float(ins.x), float(ins.y))]
    if t == "MTEXT":
        try:
            if not e.plain_text().strip():
                return []
        except Exception:
            return []
        ins = e.dxf.insert
        return [(float(ins.x), float(ins.y))]
    if t == "DIMENSION":
        gname = getattr(e.dxf, "geometry", None)
        if doc is not None and gname and gname in doc.blocks:
            pts: list[tuple[float, float]] = []
            for be in doc.blocks.get(gname):
                if not getattr(be.dxf, "invisible", 0) and be.dxftype() != "INSERT":
                    pts.extend(_primitive_pts_wcs(be, doc=doc))
            if pts:
                return pts
        pts = []
        for k in ("defpoint", "defpoint2", "defpoint3", "defpoint4", "defpoint5", "text_midpoint"):
            if e.dxf.hasattr(k):
                p = e.dxf.get(k)
                pts.append((float(p.x), float(p.y)))
        return pts
    if t == "ACAD_TABLE":
        gname = getattr(e.dxf, "geometry", None)
        if doc is not None and gname and gname in doc.blocks:
            ins = getattr(e.dxf, "insert", None)
            ox, oy = (float(ins.x), float(ins.y)) if ins is not None else (0.0, 0.0)
            pts = []
            for be in doc.blocks.get(gname):
                if not getattr(be.dxf, "invisible", 0) and be.dxftype() != "INSERT":
                    for bx, by in _primitive_pts_wcs(be, doc=doc):
                        pts.append((bx + ox, by + oy))
            if pts:
                return pts
        ins = getattr(e.dxf, "insert", None)
        return [(float(ins.x), float(ins.y))] if ins is not None else []
    if t == "MULTILEADER":
        pts = []
        try:
            ctx = e.context
            mc = getattr(ctx, "mtext", None)
            if mc is not None and getattr(mc, "default_content", ""):
                p = mc.insert
                pts.append((float(p.x), float(p.y)))
            for leader in getattr(ctx, "leaders", ()) or ():
                for line in getattr(leader, "lines", ()) or ():
                    for v in getattr(line, "vertices", ()) or ():
                        pts.append((float(v.x), float(v.y)))
        except Exception:
            pass
        return pts
    return []


def compute_block_local_bboxes(
    doc,
    max_depth: int = 6,
    layer_states: dict | None = None,
) -> dict[str, tuple[float, float, float, float]]:
    """Compute and cache the 2D local (xmin, ymin, xmax, ymax) bbox of every block definition once."""
    cache: dict[str, tuple[float, float, float, float]] = {}
    empty: set[str] = set()
    visiting: set[str] = set()

    def _sub_visible(ent) -> bool:
        if getattr(ent.dxf, "invisible", 0):
            return False
        if layer_states is not None:
            ly = getattr(ent.dxf, "layer", "0")
            if ly != "0":
                st = layer_states.get(ly)
                if st is not None and not st["visible"]:
                    return False
        return True

    def resolve(bname: str, depth: int) -> tuple[float, float, float, float] | None:
        if bname in cache:
            return cache[bname]
        if bname in empty or bname in visiting or depth > max_depth:
            return None
        blk = doc.blocks.get(bname)
        if blk is None:
            empty.add(bname)
            return None

        visiting.add(bname)
        pts: list[tuple[float, float]] = []
        try:
            for be in blk:
                if not _sub_visible(be):
                    continue
                if be.dxftype() == "INSERT":
                    sub_box = resolve(be.dxf.name, depth + 1)
                    if sub_box is not None:
                        bx0, by0, bx1, by1 = sub_box
                        m = be.matrix44()
                        for cx, cy in ((bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)):
                            v = m.transform((cx, cy, 0.0))
                            pts.append((float(v.x), float(v.y)))
                    for a in getattr(be, "attribs", ()) or ():
                        if _sub_visible(a):
                            pts.extend(_primitive_pts_wcs(a, doc=doc))
                else:
                    pts.extend(_primitive_pts_wcs(be, doc=doc))
        finally:
            visiting.discard(bname)

        bbox = _bbox_from_pts(pts)
        if bbox is None:
            if depth == 0:
                empty.add(bname)
            return None
        cache[bname] = bbox
        return bbox

    for blk in doc.blocks:
        name = blk.name
        if getattr(blk, "is_layout_block", False) or name.lower().startswith(("*model_space", "*paper_space")):
            continue
        resolve(name, 0)
    return cache


def _insert_corner_pts(
    e,
    rot_mat: Matrix44 | None = None,
    doc=None,
    block_bbox_cache: dict[str, tuple[float, float, float, float]] | None = None,
) -> list[tuple[float, float]]:
    bname = e.dxf.name
    local_box = block_bbox_cache.get(bname) if block_bbox_cache is not None else None
    if local_box is None and block_bbox_cache is None and doc is not None:
        local_box = compute_block_local_bboxes(doc).get(bname)

    pts: list[tuple[float, float]] = []
    if local_box is not None:
        bx0, by0, bx1, by1 = local_box
        m = e.matrix44()
        for cx in (bx0, bx1):
            for cy in (by0, by1):
                v = m.transform((cx, cy, 0.0))
                pts.append(rot_pt(float(v.x), float(v.y), rot_mat))
    elif doc is None:
        for ve in silent_virtual_entities(e):
            if ve.dxftype() == "INSERT":
                pts.extend(_insert_corner_pts(ve, rot_mat=rot_mat, doc=None, block_bbox_cache=None))
            else:
                pts.extend(_transform_pts(_primitive_pts_wcs(ve), rot_mat=rot_mat))

    # Respect XCLIP spatial clipping boundary on INSERT if active (prevents clipped blocks from bloating bboxes)
    try:
        from ezdxf.xclip import XClip

        xc = XClip(e)
        if xc.has_clipping_path and xc.is_clipping_enabled and not xc.is_inverted_clip:
            cp = xc.get_wcs_clipping_path()
            clip_pts = [rot_pt(float(v.x), float(v.y), rot_mat) for v in (cp.vertices or ())]
            clip_bb = _bbox_from_pts(clip_pts)
            raw_bb = _bbox_from_pts(pts)
            if clip_bb is not None and raw_bb is not None:
                ix0 = max(raw_bb[0], clip_bb[0])
                iy0 = max(raw_bb[1], clip_bb[1])
                ix1 = min(raw_bb[2], clip_bb[2])
                iy1 = min(raw_bb[3], clip_bb[3])
                if ix0 <= ix1 and iy0 <= iy1:
                    pts = [(ix0, iy0), (ix1, iy0), (ix1, iy1), (ix0, iy1)]
                else:
                    pts = clip_pts
            elif clip_bb is not None:
                pts = clip_pts
    except Exception:
        pass

    for a in getattr(e, "attribs", ()) or ():
        pts.extend(_transform_pts(_primitive_pts_wcs(a, doc=doc), rot_mat=rot_mat))
    return pts


def entity_bbox_2d(
    e,
    rot_mat: Matrix44 | None = None,
    doc=None,
    block_bbox_cache: dict[str, tuple[float, float, float, float]] | None = None,
) -> tuple[float, float, float, float] | None:
    """Return (xmin, ymin, xmax, ymax) in rotated WCS for any supported entity."""
    if e.dxftype() == "INSERT":
        return _bbox_from_pts(_insert_corner_pts(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=block_bbox_cache))
    pts = _transform_pts(_primitive_pts_wcs(e, doc=doc), rot_mat=rot_mat)
    return _bbox_from_pts(pts)


def compute_smart_bbox(
    doc,
    layout_obj,
    layer_states: dict,
    rot_mat: Matrix44 | None = None,
) -> tuple[dict | None, int]:
    """Compute outlier-resistant 2D bbox from all visible entities with zero [:80] truncation."""
    block_bbox_cache = compute_block_local_bboxes(doc, layer_states=layer_states)
    pts_x: list[float] = []
    pts_y: list[float] = []
    hidden_count = 0

    def add_xy(x: float, y: float) -> None:
        pts_x.append(x)
        pts_y.append(y)

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            hidden_count += 1
            continue
        t = e.dxftype()
        if t == "INSERT":
            cpts = _insert_corner_pts(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=block_bbox_cache)
            if cpts:
                for x, y in cpts:
                    add_xy(x, y)
            else:
                ix, iy = float(e.dxf.insert.x), float(e.dxf.insert.y)
                if not (abs(ix) < 1e-6 and abs(iy) < 1e-6 and e.dxf.name.startswith("*")):
                    rx, ry = rot_pt(*ocs_pt_2d(e, ix, iy), rot_mat)
                    add_xy(rx, ry)
        else:
            raw_pts = _primitive_pts_wcs(e, doc=doc)
            if not raw_pts:
                continue
            for wx, wy in raw_pts:
                rx, ry = rot_pt(wx, wy, rot_mat)
                add_xy(rx, ry)

    if len(pts_x) < 2:
        return None, hidden_count

    sx = sorted(pts_x)
    sy = sorted(pts_y)
    n = len(sx)
    p10_x, p90_x = sx[int(n * 0.10)], sx[min(n - 1, int(n * 0.90))]
    p10_y, p90_y = sy[int(n * 0.10)], sy[min(n - 1, int(n * 0.90))]
    span_x = max(1.0, p90_x - p10_x)
    span_y = max(1.0, p90_y - p10_y)
    fx = [x for x in pts_x if (p10_x - span_x * 1.2) <= x <= (p90_x + span_x * 1.2)] or pts_x
    fy = [y for y in pts_y if (p10_y - span_y * 1.2) <= y <= (p90_y + span_y * 1.2)] or pts_y

    cur_x, cur_y = fx, fy
    for _ in range(5):
        xmin, xmax = min(cur_x), max(cur_x)
        ymin, ymax = min(cur_y), max(cur_y)
        w, h = xmax - xmin, ymax - ymin
        if w <= 1e-3 or h <= 1e-3:
            break
        changed = False
        s = sorted(cur_x)
        max_gap, split_i = max((s[i + 1] - s[i], i) for i in range(len(s) - 1))
        left, right = s[: split_i + 1], s[split_i + 1 :]
        maj = max(len(left), len(right)) / len(s)
        if (w / h > 7.0 and max_gap > w * 0.35) or (max_gap > w * 0.45 and maj >= 0.72) or (max_gap > w * 0.25 and maj >= 0.94):
            cur_x = left if len(left) >= len(right) else right
            changed = True
        s = sorted(cur_y)
        max_gap, split_i = max((s[i + 1] - s[i], i) for i in range(len(s) - 1))
        bot, top = s[: split_i + 1], s[split_i + 1 :]
        maj = max(len(bot), len(top)) / len(s)
        if (h / w > 7.0 and max_gap > h * 0.35) or (max_gap > h * 0.45 and maj >= 0.72) or (max_gap > h * 0.25 and maj >= 0.94):
            cur_y = bot if len(bot) >= len(top) else top
            changed = True
        if not changed:
            break

    xmin, xmax = min(cur_x), max(cur_x)
    ymin, ymax = min(cur_y), max(cur_y)
    if xmax - xmin < 1e-3 or ymax - ymin < 1e-3:
        return None, hidden_count
    return {
        "xmin": round(xmin, 2),
        "ymin": round(ymin, 2),
        "xmax": round(xmax, 2),
        "ymax": round(ymax, 2),
        "width": round(xmax - xmin, 2),
        "height": round(ymax - ymin, 2),
    }, hidden_count


def _rect_poly_if_valid(pts: list[tuple[float, float]], min_dim: float) -> Polygon | None:
    """Validate 4-6 vertex axis-aligned OR rotated rectangle polygon."""
    from shapely import Polygon

    cleaned: list[tuple[float, float]] = []
    for p in pts:
        if not cleaned or math.hypot(p[0] - cleaned[-1][0], p[1] - cleaned[-1][1]) > 1e-3:
            cleaned.append(p)
    if len(cleaned) >= 2 and math.hypot(cleaned[0][0] - cleaned[-1][0], cleaned[0][1] - cleaned[-1][1]) <= 1e-3:
        cleaned.pop()
    if len(cleaned) < 4 or len(cleaned) > 6:
        return None

    poly = Polygon(cleaned)
    if not poly.is_valid:
        poly = poly.buffer(0)
    if poly.is_empty or poly.geom_type != "Polygon" or poly.area <= 0.0:
        return None

    mrr = poly.minimum_rotated_rectangle
    if mrr.area <= 0.0 or (poly.area / mrr.area) < 0.92:
        return None

    rc = list(mrr.exterior.coords)
    if len(rc) < 5:
        return None
    e0 = math.hypot(rc[1][0] - rc[0][0], rc[1][1] - rc[0][1])
    e1 = math.hypot(rc[2][0] - rc[1][0], rc[2][1] - rc[1][1])
    if e0 < min_dim or e1 < min_dim:
        return None
    if max(e0, e1) / max(1e-6, min(e0, e1)) > 4.5:
        return None

    # If 4 exact corners, verify near-90deg corners & opposite edge equality within 2%
    if len(cleaned) == 4:
        edges = []
        for i in range(4):
            ax, ay = cleaned[i]
            bx, by = cleaned[(i + 1) % 4]
            edges.append((bx - ax, by - ay, math.hypot(bx - ax, by - ay)))
        if any(el <= 1e-6 for _, _, el in edges):
            return None
        if abs(edges[0][2] - edges[2][2]) > max(edges[0][2], edges[2][2]) * 0.02:
            return None
        if abs(edges[1][2] - edges[3][2]) > max(edges[1][2], edges[3][2]) * 0.02:
            return None
        for i in range(4):
            ux, uy, ul = edges[i]
            vx, vy, vl = edges[(i + 1) % 4]
            cos_a = abs((ux * vx + uy * vy) / (ul * vl))
            if cos_a > 0.035:  # ~2 deg tolerance
                return None

    return poly


def _block_looks_like_border(
    doc,
    bname: str,
    local_bbox: tuple[float, float, float, float],
    depth: int = 0,
) -> bool:
    """Check whether a block definition actually contains border polylines/lines near its bbox edges."""
    if depth > 2:
        return False
    blk = doc.blocks.get(bname)
    if blk is None:
        return False
    bx0, by0, bx1, by1 = local_bbox
    bw, bh = bx1 - bx0, by1 - by0
    if bw <= 1e-6 or bh <= 1e-6:
        return False
    tol_x, tol_y = bw * 0.06, bh * 0.06
    edge_hits = {"left": False, "right": False, "bottom": False, "top": False}

    def check_seg(x1: float, y1: float, x2: float, y2: float) -> None:
        seg_len = math.hypot(x2 - x1, y2 - y1)
        if abs(y1 - y2) <= tol_y * 0.5 and seg_len >= bw * 0.5:
            ym = 0.5 * (y1 + y2)
            if abs(ym - by0) <= tol_y:
                edge_hits["bottom"] = True
            if abs(ym - by1) <= tol_y:
                edge_hits["top"] = True
        if abs(x1 - x2) <= tol_x * 0.5 and seg_len >= bh * 0.5:
            xm = 0.5 * (x1 + x2)
            if abs(xm - bx0) <= tol_x:
                edge_hits["left"] = True
            if abs(xm - bx1) <= tol_x:
                edge_hits["right"] = True

    for be in blk:
        if getattr(be.dxf, "invisible", 0):
            continue
        bt = be.dxftype()
        if bt == "LWPOLYLINE":
            pts = [ocs_pt_2d(be, float(p[0]), float(p[1])) for p in be.get_points()]
            if len(pts) >= 4:
                xs = [p[0] for p in pts]
                ys = [p[1] for p in pts]
                pw, ph = max(xs) - min(xs), max(ys) - min(ys)
                if pw >= bw * 0.85 and ph >= bh * 0.85:
                    return True
                for i in range(len(pts) - (0 if be.closed else 1)):
                    p1, p2 = pts[i], pts[(i + 1) % len(pts)]
                    check_seg(p1[0], p1[1], p2[0], p2[1])
        elif bt == "LINE":
            check_seg(float(be.dxf.start.x), float(be.dxf.start.y), float(be.dxf.end.x), float(be.dxf.end.y))
        elif bt == "INSERT" and depth < 2:
            sub_blk = doc.blocks.get(be.dxf.name)
            if sub_blk and _block_looks_like_border(doc, be.dxf.name, local_bbox, depth + 1):
                return True

    return sum(edge_hits.values()) >= 3


def detect_frames(
    doc,
    layout_obj,
    layer_states: dict,
    texts: list[dict],
    rot_mat: Matrix44 | None = None,
) -> list[dict]:
    """Detect rectangular drawing sheet frames via closed polylines (incl. rotated), INSERT blocks, and 4-LINE polygons."""
    import shapely
    from shapely import LineString, MultiLineString, Point, Polygon, STRtree

    bbox, _ = compute_smart_bbox(doc, layout_obj, layer_states, rot_mat)
    if not bbox:
        return []
    min_dim = max(bbox["width"], bbox["height"]) * 0.08
    block_bbox_cache = compute_block_local_bboxes(doc, layer_states=layer_states)

    candidates: list[Polygon] = []
    long_lines: list[LineString] = []

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        t = e.dxftype()
        if t == "LWPOLYLINE":
            pts = [rot_pt(*ocs_pt_2d(e, float(p[0]), float(p[1])), rot_mat) for p in e.get_points()]
            if e.closed or (len(pts) >= 5 and math.hypot(pts[0][0] - pts[-1][0], pts[0][1] - pts[-1][1]) < max(1.0, min_dim * 0.01)):
                poly = _rect_poly_if_valid(pts, min_dim)
                if poly is not None:
                    candidates.append(poly)
        elif t == "INSERT":
            local_box = block_bbox_cache.get(e.dxf.name)
            if local_box is None:
                continue
            m = e.matrix44()
            bx0, by0, bx1, by1 = local_box
            corners = []
            for cx, cy in ((bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)):
                v = m.transform((cx, cy, 0.0))
                corners.append(rot_pt(float(v.x), float(v.y), rot_mat))
            poly = _rect_poly_if_valid(corners, min_dim)
            if poly is not None and _block_looks_like_border(doc, e.dxf.name, local_box):
                candidates.append(poly)
        elif t == "LINE":
            p1 = rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat)
            p2 = rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat)
            if math.hypot(p2[0] - p1[0], p2[1] - p1[1]) >= min_dim * 0.5:
                long_lines.append(LineString([p1, p2]))

    # Pattern C: 4 independent LINE segments forming rectangles via C-GEOS snap + node + polygonize
    if len(long_lines) >= 4:
        snap_tol = min(5.0, max(0.2, min_dim * 0.005))
        mls = MultiLineString(long_lines)
        snapped = shapely.snap(mls, mls, snap_tol) if len(long_lines) <= 600 else mls
        noded = shapely.node(snapped)
        for poly in shapely.polygonize([noded]).geoms:
            if poly.area <= 0.0:
                continue
            x0, y0, x1, y1 = poly.bounds
            w, h = x1 - x0, y1 - y0
            if w < min_dim or h < min_dim:
                continue
            if max(w, h) / max(1e-6, min(w, h)) > 4.5:
                continue
            simp = poly.simplify(min(w, h) * 0.005, preserve_topology=True)
            if simp.geom_type == "Polygon" and len(simp.exterior.coords) <= 7:
                if poly.area / max(1e-9, poly.minimum_rotated_rectangle.area) >= 0.92:
                    candidates.append(poly)

    # Deduplicate nested inner/outer & double-border frames (largest outer wins)
    candidates.sort(key=lambda p: -p.area)
    outer: list[Polygon] = []
    for poly in candidates:
        x0, y0, x1, y1 = poly.bounds
        contained = False
        for op in outer:
            ox0, oy0, ox1, oy1 = op.bounds
            pad_x = (ox1 - ox0) * 0.03
            pad_y = (oy1 - oy0) * 0.03
            if x0 >= ox0 - pad_x and y0 >= oy0 - pad_y and x1 <= ox1 + pad_x and y1 <= oy1 + pad_y:
                if op.buffer(max(ox1 - ox0, oy1 - oy0) * 0.03).covers(poly):
                    contained = True
                    break
            if poly.area > 0.0 and (op.intersection(poly).area / poly.area) >= 0.85:
                contained = True
                break
        if not contained:
            outer.append(poly)

    # Spatial index texts for O(log N) lookup
    text_pts = [Point(t["x"], t["y"]) for t in texts]
    text_tree = STRtree(text_pts) if text_pts else None

    frames: list[dict] = []
    for poly in outer:
        x0, y0, x1, y1 = poly.bounds
        inside: list[dict] = []
        if text_tree is not None:
            padded = poly.buffer(1.0)
            for idx in text_tree.query(padded):
                if padded.covers(text_pts[idx]):
                    inside.append(texts[idx])
        if len(inside) < 3:
            continue
        top_texts = sorted(inside, key=lambda t: (-t.get("height", 0), -t["y"]))[:4]
        title_hint = " / ".join(dict.fromkeys(t["text"][:32] for t in top_texts if len(t["text"]) >= 3))[:80]
        frames.append({
            "xmin": round(x0, 2),
            "ymin": round(y0, 2),
            "xmax": round(x1, 2),
            "ymax": round(y1, 2),
            "width": round(x1 - x0, 2),
            "height": round(y1 - y0, 2),
            "text_count": len(inside),
            "title_hint": title_hint,
        })

    if frames:
        avg_h = sum(f["height"] for f in frames) / len(frames)
        frames.sort(key=lambda f: (-round(f["ymax"] / max(1.0, avg_h * 0.5)), f["xmin"]))
        for idx, f in enumerate(frames, 1):
            f["index"] = idx
    return frames


def analyze_circles_and_rings(
    doc,
    layout_obj,
    layer_states: dict,
    circles: list[tuple[float, float, float]] | None = None,
    rot_mat: Matrix44 | None = None,
) -> tuple[list[dict], list[dict]]:
    """Cluster concentric circles in O(N log N) via STRtree (unlimited count) and count leaf INSERT blocks on rings."""
    if circles is None:
        circles = []
        for e in layout_obj:
            if entity_visible(e, layer_states) and e.dxftype() == "CIRCLE":
                wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
                cx, cy = rot_pt(wx, wy, rot_mat)
                circles.append((cx, cy, float(e.dxf.radius)))

    valid = [(cx, cy, r) for cx, cy, r in circles if r > 1.0]
    if len(valid) < 2:
        return [], []

    from shapely import Point, STRtree, box

    pts = [Point(cx, cy) for cx, cy, _ in valid]
    tree = STRtree(pts)
    used: set[int] = set()
    concentric_groups: list[dict] = []

    for i, (cx, cy, r) in enumerate(valid):
        if i in used:
            continue
        tol = max(1.0, r * 0.02)
        cand_idxs = tree.query(box(cx - tol, cy - tol, cx + tol, cy + tol))
        grp = [(i, r)]
        for j in cand_idxs:
            j_int = int(j)
            if j_int == i or j_int in used:
                continue
            cx2, cy2, r2 = valid[j_int]
            if math.hypot(cx - cx2, cy - cy2) <= tol:
                grp.append((j_int, r2))
        if len(grp) >= 2:
            for idx, _ in grp:
                used.add(idx)
            radii = sorted(round(rr, 2) for _, rr in grp)
            concentric_groups.append({"center": [round(cx, 2), round(cy, 2)], "radii_cad": radii})

    ring_block_counts: list[dict] = []
    if not concentric_groups:
        return concentric_groups, ring_block_counts

    blk_has_nested: dict[str, bool] = {}

    def has_nested_inserts(bname: str) -> bool:
        if bname not in blk_has_nested:
            blk = doc.blocks.get(bname)
            blk_has_nested[bname] = bool(blk and any(be.dxftype() == "INSERT" for be in blk))
        return blk_has_nested[bname]

    leaf_blocks: dict[str, list[tuple[float, float]]] = defaultdict(list)

    def walk_inserts(entities, depth: int = 0) -> None:
        if depth > 6:
            return
        for e in entities:
            if not entity_visible(e, layer_states):
                continue
            if e.dxftype() == "INSERT":
                bname = e.dxf.name
                if has_nested_inserts(bname):
                    walk_inserts(silent_virtual_entities(e), depth + 1)
                else:
                    wx, wy = ocs_pt_2d(e, float(e.dxf.insert.x), float(e.dxf.insert.y))
                    px, py = rot_pt(wx, wy, rot_mat)
                    leaf_blocks[bname].append((px, py))

    walk_inserts(layout_obj)

    for bname, bpts in leaf_blocks.items():
        if len(bpts) < 4:
            continue
        b_tree = STRtree([Point(px, py) for px, py in bpts])
        for grp in concentric_groups:
            cx, cy = grp["center"]
            max_r = max(grp["radii_cad"]) * 1.03 + 1.5
            near_idxs = b_tree.query(box(cx - max_r, cy - max_r, cx + max_r, cy + max_r))
            if len(near_idxs) == 0:
                continue
            by_r: dict[float, int] = defaultdict(int)
            for idx in near_idxs:
                px, py = bpts[int(idx)]
                d = round(math.hypot(px - cx, py - cy), 1)
                for rc in grp["radii_cad"]:
                    if abs(d - rc) <= max(1.5, rc * 0.03):
                        by_r[rc] += 1
                        break
            if by_r:
                ring_block_counts.append({
                    "center": grp["center"],
                    "block": bname,
                    "rings": {str(k): v for k, v in sorted(by_r.items())},
                    "total": sum(by_r.values()),
                })

    return concentric_groups, ring_block_counts


def _bbox_iou(a: tuple[float, float, float, float], b: tuple[float, float, float, float]) -> float:
    ix0 = max(a[0], b[0])
    iy0 = max(a[1], b[1])
    ix1 = min(a[2], b[2])
    iy1 = min(a[3], b[3])
    if ix1 <= ix0 or iy1 <= iy0:
        return 0.0
    inter = (ix1 - ix0) * (iy1 - iy0)
    area_a = max(0.0, a[2] - a[0]) * max(0.0, a[3] - a[1])
    area_b = max(0.0, b[2] - b[0]) * max(0.0, b[3] - b[1])
    union = area_a + area_b - inter
    return inter / union if union > 0.0 else 0.0


def _cluster_coords(vals: list[float], tol: float) -> list[float]:
    if not vals:
        return []
    s = sorted(vals)
    clusters: list[list[float]] = [[s[0]]]
    for v in s[1:]:
        if v - clusters[-1][-1] <= tol:
            clusters[-1].append(v)
        else:
            clusters.append([v])
    return [sum(c) / len(c) for c in clusters]


def _nearest_cluster_idx(val: float, centers: list[float]) -> int:
    best_i = 0
    best_d = abs(val - centers[0])
    for i in range(1, len(centers)):
        d = abs(val - centers[i])
        if d < best_d:
            best_d = d
            best_i = i
    return best_i


def _extract_pdf_fallback_tables(pdf_bytes: bytes) -> list[dict]:
    tables: list[dict] = []
    try:
        import pymupdf

        pdf_doc = pymupdf.open(stream=pdf_bytes, filetype="pdf")
        try:
            for page in pdf_doc:
                finder = page.find_tables()
                for tbl in getattr(finder, "tables", ()) or ():
                    raw_grid = tbl.extract()
                    if not raw_grid:
                        continue
                    grid = [[(c or "").strip().replace("\n", " ") for c in row] for row in raw_grid]
                    if len(grid) < 2 or not grid[0] or len(grid[0]) < 2:
                        continue
                    non_empty = sum(1 for row in grid for cell in row if cell)
                    if non_empty < 2:
                        continue
                    rows_str = ["  |  ".join(row).rstrip(" |") for row in grid]
                    tb = getattr(tbl, "bbox", (0.0, 0.0, 0.0, 0.0))
                    tables.append({
                        "source": "pdf_fallback",
                        "layer": "PDF",
                        "bbox": [round(float(tb[0]), 1), round(float(tb[1]), 1), round(float(tb[2]), 1), round(float(tb[3]), 1)],
                        "row_count": len(grid),
                        "col_count": len(grid[0]),
                        "cell_count": sum(len(r) for r in grid),
                        "rows": rows_str,
                        "grid": grid,
                    })
        finally:
            pdf_doc.close()
    except Exception:
        pass
    return tables


def _collect_ortho_segments(
    doc,
    layout_obj,
    layer_states: dict,
    rot_mat: Matrix44 | None,
    max_segs: int = 15000,
) -> list[tuple[LineString, str, bool]]:
    """Collect orthogonal/near-orthogonal segments (LineString, layer, is_horiz)."""
    from shapely import LineString

    segs: list[tuple[LineString, str, bool]] = []

    def add_seg(p1: tuple[float, float], p2: tuple[float, float], ly: str) -> None:
        if len(segs) > max_segs:
            return
        dx = abs(p2[0] - p1[0])
        dy = abs(p2[1] - p1[1])
        length = math.hypot(dx, dy)
        if length < 2.0:
            return
        if dy <= dx * _ORTHO_TAN_TOL:
            segs.append((LineString([p1, p2]), ly, True))
        elif dx <= dy * _ORTHO_TAN_TOL:
            segs.append((LineString([p1, p2]), ly, False))

    def visit(entities, mat: Matrix44 | None, parent_layer: str | None, depth: int) -> None:
        for e in entities:
            if len(segs) > max_segs:
                return
            if depth == 0 and not entity_visible(e, layer_states):
                continue
            if depth > 0 and getattr(e.dxf, "invisible", 0):
                continue
            t = e.dxftype()
            ly = getattr(e.dxf, "layer", "0")
            if depth > 0 and ly == "0" and parent_layer:
                ly = parent_layer
            if t == "LINE":
                p1 = _transform_pts([(float(e.dxf.start.x), float(e.dxf.start.y))], mat, rot_mat)[0]
                p2 = _transform_pts([(float(e.dxf.end.x), float(e.dxf.end.y))], mat, rot_mat)[0]
                add_seg(p1, p2, ly)
            elif t == "LWPOLYLINE":
                pts_raw = list(e.get_points())
                if len(pts_raw) < 2 or len(pts_raw) > 32:
                    continue
                raw = [ocs_pt_2d(e, float(p[0]), float(p[1])) for p in pts_raw]
                tpts = _transform_pts(raw, mat, rot_mat)
                n_edges = len(tpts) if e.closed else len(tpts) - 1
                for i in range(n_edges):
                    add_seg(tpts[i], tpts[(i + 1) % len(tpts)], ly)
            elif t == "INSERT" and depth < 2:
                blk = doc.blocks.get(e.dxf.name)
                if blk is None:
                    continue
                sub_mat = e.matrix44() if mat is None else (mat @ e.matrix44())
                visit(blk, sub_mat, ly, depth + 1)

    visit(layout_obj, None, None, 0)
    if len(segs) > max_segs:
        return []
    return segs


def _connected_components(geoms: list, tol: float) -> list[list[int]]:
    from shapely import STRtree

    n = len(geoms)
    parent = list(range(n))

    def find(x: int) -> int:
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    def union(a: int, b: int) -> None:
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[rb] = ra

    tree = STRtree(geoms)
    for i, g in enumerate(geoms):
        for j in tree.query(g.buffer(tol)):
            j_int = int(j)
            if j_int > i:
                union(i, j_int)

    groups: dict[int, list[int]] = defaultdict(list)
    for i in range(n):
        groups[find(i)].append(i)
    return list(groups.values())


def extract_grid_tables(
    doc,
    layout_obj,
    layer_states: dict,
    texts: list[dict],
    rot_mat: Matrix44 | None = None,
    native_table_bboxes: list[list[float] | tuple[float, float, float, float]] | None = None,
    pdf_bytes: bytes | None = None,
) -> list[dict]:
    """Extract tables drawn as orthogonal LINE/LWPOLYLINE/INSERT grids + TEXT/MTEXT cells via C-GEOS polygonize."""
    import shapely
    from shapely import MultiLineString, Point, Polygon, STRtree, box

    native_boxes = [
        (float(b[0]), float(b[1]), float(b[2]), float(b[3]))
        for b in (native_table_bboxes or ())
        if len(b) >= 4
    ]

    segs = _collect_ortho_segments(doc, layout_obj, layer_states, rot_mat)
    if len(segs) < 6:
        return _extract_pdf_fallback_tables(pdf_bytes) if pdf_bytes else []

    ext_xs = [b[0] for s in segs for b in (s[0].bounds,)] + [b[2] for s in segs for b in (s[0].bounds,)]
    ext_ys = [b[1] for s in segs for b in (s[0].bounds,)] + [b[3] for s in segs for b in (s[0].bounds,)]
    for t_item in texts:
        ext_xs.append(float(t_item["x"]))
        ext_ys.append(float(t_item["y"]))
    for nb in native_boxes:
        ext_xs.extend((nb[0], nb[2]))
        ext_ys.extend((nb[1], nb[3]))
    sheet_w = max(1e-6, max(ext_xs) - min(ext_xs))
    sheet_h = max(1e-6, max(ext_ys) - min(ext_ys))
    sheet_area = sheet_w * sheet_h

    lengths = sorted(s[0].length for s in segs)
    p10_len = lengths[int(len(lengths) * 0.10)]
    snap_tol = max(1e-4, min(0.8, p10_len * 0.02))

    text_pts = [Point(t["x"], t["y"]) for t in texts]
    text_tree = STRtree(text_pts) if text_pts else None

    line_geoms = [s[0] for s in segs]
    seg_comps = _connected_components(line_geoms, snap_tol)

    raw_polys: list[Polygon] = []
    raw_layers: list[str] = []

    for comp_idxs in seg_comps:
        if len(comp_idxs) < 6:
            continue
        n_h = sum(1 for i in comp_idxs if segs[i][2])
        n_v = len(comp_idxs) - n_h
        if n_h < 3 or n_v < 3:
            continue

        comp_lines = [segs[i][0] for i in comp_idxs]
        mls = MultiLineString(comp_lines)
        if text_tree is not None:
            bx0, by0, bx1, by1 = mls.bounds
            if len(text_tree.query(box(bx0 - 2.0, by0 - 2.0, bx1 + 2.0, by1 + 2.0))) < 2:
                continue

        comp_layer = Counter(segs[i][1] for i in comp_idxs).most_common(1)[0][0]
        snapped = shapely.snap(mls, mls, snap_tol) if len(comp_lines) <= 800 else mls
        noded = shapely.node(snapped)
        for poly in shapely.polygonize([noded]).geoms:
            if poly.area <= 0.0:
                continue
            cx0, cy0, cx1, cy1 = poly.bounds
            cw, ch = cx1 - cx0, cy1 - cy0
            if min(cw, ch) <= snap_tol * 2.0:
                continue
            if (poly.area / max(1e-9, cw * ch)) < 0.92:
                continue
            raw_polys.append(poly)
            raw_layers.append(comp_layer)

    if len(raw_polys) < 4:
        return _extract_pdf_fallback_tables(pdf_bytes) if pdf_bytes else []

    sorted_areas = sorted(p.area for p in raw_polys)
    med_area = sorted_areas[len(sorted_areas) // 2]
    has_external_context = (
        len(seg_comps) > 1
        or bool(native_boxes)
        or any(
            (p.bounds[2] - p.bounds[0]) > sheet_w * 0.45 and (p.bounds[3] - p.bounds[1]) > sheet_h * 0.40
            for p in raw_polys
        )
        or (sorted_areas[-1] > sheet_area * 0.18 and sorted_areas[-1] > med_area * 6.0)
    )
    discarded_border_face = False
    cell_polys: list[Polygon] = []
    cell_layers: list[str] = []
    for poly, ly in zip(raw_polys, raw_layers):
        cx0, cy0, cx1, cy1 = poly.bounds
        cw, ch = cx1 - cx0, cy1 - cy0
        if cw > sheet_w * 0.45 and ch > sheet_h * 0.40:
            discarded_border_face = True
            continue
        if has_external_context and poly.area > sheet_area * 0.18:
            discarded_border_face = True
            continue
        cell_polys.append(poly)
        cell_layers.append(ly)

    if len(cell_polys) < 4:
        return _extract_pdf_fallback_tables(pdf_bytes) if pdf_bytes else []

    min_cell_dim = min(min(p.bounds[2] - p.bounds[0], p.bounds[3] - p.bounds[1]) for p in cell_polys)
    cell_buf = min(1.0, max(snap_tol * 2.0, min_cell_dim * 0.15))
    table_comps = _connected_components(cell_polys, cell_buf)

    tables: list[dict] = []
    for comp in table_comps:
        if len(comp) < 4:
            continue
        comp_cells = [cell_polys[i] for i in comp]
        comp_layer = Counter(cell_layers[i] for i in comp).most_common(1)[0][0]

        bounds_list = [p.bounds for p in comp_cells]
        tx0 = min(b[0] for b in bounds_list)
        ty0 = min(b[1] for b in bounds_list)
        tx1 = max(b[2] for b in bounds_list)
        ty1 = max(b[3] for b in bounds_list)
        tw, th = tx1 - tx0, ty1 - ty0
        if tw <= 1e-3 or th <= 1e-3 or (max(tw, th) / max(1e-6, min(tw, th))) > 15.0:
            continue
        if (has_external_context or discarded_border_face) and tw > sheet_w * 0.80 and th > sheet_h * 0.75:
            continue
        if any(_bbox_iou((tx0, ty0, tx1, ty1), nb) > 0.45 for nb in native_boxes):
            continue

        # Assign each text inside table to at most ONE cell (exact cover first, else nearest padded cell)
        cell_texts: dict[int, list[dict]] = defaultdict(list)
        if text_tree is not None:
            cand_t_idxs = text_tree.query(box(tx0 - 1.5, ty0 - 1.5, tx1 + 1.5, ty1 + 1.5))
            c_tree = STRtree(comp_cells)
            for ti in cand_t_idxs:
                t_item = texts[int(ti)]
                pt = text_pts[int(ti)]
                hit_cells = list(c_tree.query(pt.buffer(min(1.0, min_cell_dim * 0.15))))
                if not hit_cells:
                    continue
                chosen = None
                for ci in hit_cells:
                    if comp_cells[int(ci)].covers(pt):
                        chosen = int(ci)
                        break
                if chosen is None:
                    chosen = min((int(ci) for ci in hit_cells), key=lambda ci: comp_cells[ci].distance(pt))
                cell_texts[chosen].append(t_item)

        if sum(1 for items in cell_texts.values() if items) < 2:
            continue

        min_cw = min(b[2] - b[0] for b in bounds_list)
        min_ch = min(b[3] - b[1] for b in bounds_list)
        x_tol = max(snap_tol * 2.0, min_cw * 0.12)
        y_tol = max(snap_tol * 2.0, min_ch * 0.12)
        x_edges = sorted(_cluster_coords([b[0] for b in bounds_list] + [b[2] for b in bounds_list], x_tol))
        y_edges = sorted(_cluster_coords([b[1] for b in bounds_list] + [b[3] for b in bounds_list], y_tol), reverse=True)

        n_cols = len(x_edges) - 1
        n_rows = len(y_edges) - 1
        if n_rows < 2 or n_cols < 2:
            continue

        grid: list[list[str]] = [["" for _ in range(n_cols)] for _ in range(n_rows)]
        for local_idx, (bx0, by0, bx1, by1) in enumerate(bounds_list):
            c0 = _nearest_cluster_idx(bx0, x_edges)
            c1 = _nearest_cluster_idx(bx1, x_edges)
            r0 = _nearest_cluster_idx(by1, y_edges)
            r1 = _nearest_cluster_idx(by0, y_edges)
            if r0 >= n_rows:
                r0 = n_rows - 1
            if c0 >= n_cols:
                c0 = n_cols - 1
            if r1 <= r0:
                r1 = r0 + 1
            if c1 <= c0:
                c1 = c0 + 1
            items = cell_texts.get(local_idx, [])
            if items:
                items.sort(key=lambda t: (-t["y"], t["x"]))
                grid[r0][c0] = " ".join(it["text"] for it in items)

        rows_str = ["  |  ".join(row).rstrip(" |") for row in grid]
        tables.append({
            "source": "line_grid",
            "layer": comp_layer,
            "bbox": [round(tx0, 1), round(ty0, 1), round(tx1, 1), round(ty1, 1)],
            "row_count": n_rows,
            "col_count": n_cols,
            "cell_count": len(comp_cells),
            "rows": rows_str,
            "grid": grid,
        })

    if not tables and pdf_bytes:
        return _extract_pdf_fallback_tables(pdf_bytes)

    tables.sort(key=lambda tb: (-tb["bbox"][3], tb["bbox"][0]))
    return tables


def analyze_geometry_and_colors(
    doc,
    layout_obj,
    layer_states: dict,
    texts: list[dict],
    rot_mat: Matrix44 | None = None,
) -> dict[str, Any]:
    """Compute entity/color/layer summaries, smart bbox, and O(N log N) concentric ring counts."""
    entity_counts: Counter[str] = Counter()
    color_counts: Counter[int] = Counter()
    layer_summary: dict[str, dict[str, Any]] = defaultdict(
        lambda: {"count": 0, "colors": Counter(), "sample_texts": []}
    )
    circles: list[tuple[float, float, float]] = []
    vis_total = 0

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        vis_total += 1
        t, ly, aci = e.dxftype(), getattr(e.dxf, "layer", "0"), entity_aci(e, layer_states)
        entity_counts[t] += 1
        color_counts[aci] += 1
        layer_summary[ly]["count"] += 1
        layer_summary[ly]["colors"][aci] += 1
        if t == "CIRCLE":
            cx, cy = rot_pt(*ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y)), rot_mat)
            circles.append((cx, cy, float(e.dxf.radius)))

    for it in texts:
        ls = layer_summary[it["layer"]]
        if not ls["colors"]:
            ls["colors"][it["aci"]] += 1
        if len(ls["sample_texts"]) < 4 and len(it["text"]) >= 2 and it["text"] not in ls["sample_texts"]:
            ls["sample_texts"].append(it["text"][:24])

    bbox, hidden_count = compute_smart_bbox(doc, layout_obj, layer_states, rot_mat)
    concentric_groups, ring_block_counts = analyze_circles_and_rings(
        doc, layout_obj, layer_states, circles=circles, rot_mat=rot_mat
    )
    legend = []
    for ly, info in sorted(layer_summary.items(), key=lambda kv: -kv[1]["count"])[:15]:
        top_aci = info["colors"].most_common(1)[0][0] if info["colors"] else layer_states.get(ly, {}).get("aci", 7)
        legend.append({
            "layer": ly,
            "color": aci_label(top_aci),
            "aci": top_aci,
            "entities": info["count"],
            "sample_texts": info["sample_texts"],
        })

    layouts = [
        {
            "name": decode_cad_text(l.name),
            "raw_name": l.name,
            "entities": len(l),
            "annotations": sum(1 for e in l if e.dxftype() in ("TEXT", "MTEXT", "DIMENSION", "ACAD_TABLE")) if len(l) else 0,
        }
        for l in doc.layouts
    ]
    return {
        "active_layout": decode_cad_text(layout_obj.name),
        "visible_entities": vis_total,
        "hidden_entities_skipped": hidden_count,
        "bbox": bbox,
        "layouts": layouts,
        "entity_counts": dict(entity_counts),
        "color_distribution": [{"aci": a, "color": aci_label(a), "count": c} for a, c in color_counts.most_common(10)],
        "layer_legend": legend,
        "concentric_circle_groups": concentric_groups,
        "ring_block_counts": ring_block_counts,
    }
