# -*- coding: utf-8 -*-
"""cadpeek.diff — 3-tier geometric/semantic CAD revision diff and OCG revcloud redline rendering."""

from __future__ import annotations

import math
import re
from collections import Counter, defaultdict, deque
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from ezdxf.math import Matrix44

from .geometry import (
    _bbox_iou,
    _primitive_pts_wcs,
    compute_block_local_bboxes,
    entity_aci,
    entity_bbox_2d,
    entity_visible,
    ocs_pt_2d,
    rot_pt,
    silent_virtual_entities,
)
from .renderer import (
    pdf_bytes_to_jpg,
    record_layout_pymupdf,
    replay_region_to_pdf_bytes,
)
from .text import apply_font_styles, decode_cad_text, decode_mtext_preserve_layout

DIFF_LAYER_COLORS: dict[str, tuple[int, int, int]] = {
    "DIFF_UNCHANGED": (180, 185, 192),
    "DIFF_REMOVED": (215, 35, 35),
    "DIFF_ADDED": (15, 155, 65),
    "DIFF_MODIFIED": (220, 130, 10),
    "DIFF_REVCLOUD": (195, 25, 165),
}


def _q(val: float, ndigits: int = 2) -> float:
    r = round(float(val), ndigits)
    return 0.0 if r == 0.0 else r


def _qpt(x: float, y: float, ndigits: int = 2) -> tuple[float, float]:
    return (_q(x, ndigits), _q(y, ndigits))


def _rot_deg_from_mat(rot_mat: Matrix44 | None) -> float:
    if rot_mat is None:
        return 0.0
    try:
        v = rot_mat.transform_direction((1.0, 0.0, 0.0))
        return math.degrees(math.atan2(float(v.y), float(v.x))) % 360.0
    except Exception:
        return 0.0


def _clean_text_str(e) -> str:
    t = e.dxftype()
    if t == "MTEXT":
        try:
            raw = e.plain_text()
        except Exception:
            raw = getattr(e, "text", "") or ""
        return re.sub(r"\s+", " ", decode_cad_text(raw)).strip()
    return decode_cad_text(str(getattr(e.dxf, "text", "") or "")).strip()


def _entity_fingerprint(e, rot_mat: Matrix44 | None = None) -> tuple:
    """Return handle-independent canonical quantized geometric signature for an entity."""
    t = e.dxftype()
    rdeg = _rot_deg_from_mat(rot_mat)

    if t == "LINE":
        p1 = _qpt(*rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat))
        p2 = _qpt(*rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat))
        return (t, *sorted((p1, p2)))

    if t == "CIRCLE":
        wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
        cx, cy = rot_pt(wx, wy, rot_mat)
        return (t, _q(cx), _q(cy), _q(abs(float(e.dxf.radius))))

    if t == "ARC":
        wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
        cx, cy = rot_pt(wx, wy, rot_mat)
        sa = (float(getattr(e.dxf, "start_angle", 0.0)) + rdeg) % 360.0
        ea = (float(getattr(e.dxf, "end_angle", 360.0)) + rdeg) % 360.0
        return (t, _q(cx), _q(cy), _q(abs(float(e.dxf.radius))), _q(sa, 1), _q(ea, 1))

    if t == "LWPOLYLINE":
        pts: list[tuple[float, float, float]] = []
        for x, y, _, _, bulge in e.get_points("xyseb"):
            wx, wy = ocs_pt_2d(e, float(x), float(y))
            rx, ry = rot_pt(wx, wy, rot_mat)
            pts.append((_q(rx), _q(ry), _q(bulge, 3)))
        return (t, bool(e.closed), tuple(pts))

    if t == "POLYLINE":
        try:
            pts = [_qpt(*rot_pt(float(v.x), float(v.y), rot_mat)) for v in e.points_in_wcs()]
        except Exception:
            pts = []
        return (t, bool(getattr(e, "is_closed", False)), tuple(pts))

    if t in ("TEXT", "ATTRIB", "ATTDEF"):
        ins = e.dxf.insert
        wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
        rx, ry = rot_pt(wx, wy, rot_mat)
        return (t, _q(rx), _q(ry), _clean_text_str(e))

    if t == "MTEXT":
        ins = e.dxf.insert
        rx, ry = rot_pt(float(ins.x), float(ins.y), rot_mat)
        return (t, _q(rx), _q(ry), _clean_text_str(e))

    if t == "INSERT":
        bname = decode_cad_text(str(getattr(e.dxf, "name", "") or "")).strip()
        ins = e.dxf.insert
        wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
        rx, ry = rot_pt(wx, wy, rot_mat)
        ang = (float(getattr(e.dxf, "rotation", 0.0)) + rdeg) % 360.0
        xs = round(float(getattr(e.dxf, "xscale", 1.0)), 3)
        ys = round(float(getattr(e.dxf, "yscale", 1.0)), 3)
        atts = tuple(
            sorted(
                (
                    decode_cad_text(str(getattr(a.dxf, "tag", "") or "")).strip(),
                    decode_cad_text(str(getattr(a.dxf, "text", "") or "")).strip(),
                )
                for a in (getattr(e, "attribs", ()) or ())
            )
        )
        return (t, bname, _q(rx), _q(ry), _q(ang, 1), xs, ys, atts)

    if t == "POINT":
        p = e.dxf.location
        return (t, *_qpt(*rot_pt(float(p.x), float(p.y), rot_mat)))

    if t == "ELLIPSE":
        cx, cy = rot_pt(float(e.dxf.center.x), float(e.dxf.center.y), rot_mat)
        ma = e.dxf.major_axis
        mx, my = rot_pt(float(ma.x), float(ma.y), rot_mat)
        return (
            t,
            _q(cx),
            _q(cy),
            _q(mx),
            _q(my),
            round(float(getattr(e.dxf, "ratio", 1.0)), 4),
            round(float(getattr(e.dxf, "start_param", 0.0)), 3),
            round(float(getattr(e.dxf, "end_param", 2.0 * math.pi)), 3),
        )

    if t == "SPLINE":
        pts = [_qpt(*rot_pt(px, py, rot_mat)) for px, py in _primitive_pts_wcs(e)]
        return (t, bool(getattr(e, "closed", False)), tuple(pts))

    if t == "HATCH":
        pts = [_qpt(*rot_pt(px, py, rot_mat)) for px, py in _primitive_pts_wcs(e)]
        return (t, str(getattr(e.dxf, "pattern_name", "") or ""), tuple(pts))

    pts = [_qpt(*rot_pt(px, py, rot_mat)) for px, py in _primitive_pts_wcs(e)]
    return (t, tuple(pts))


def _entity_props(e, layer_states: dict, rot_mat: Matrix44 | None = None) -> dict[str, Any]:
    """Extract comparable geometric and semantic attributes for entity modification diffing."""
    t = e.dxftype()
    rdeg = _rot_deg_from_mat(rot_mat)
    props: dict[str, Any] = {
        "dxftype": t,
        "layer": getattr(e.dxf, "layer", "0"),
        "aci": entity_aci(e, layer_states),
        "linetype": str(getattr(e.dxf, "linetype", "BYLAYER") or "BYLAYER"),
    }

    if t == "LINE":
        props["start"] = list(rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat))
        props["end"] = list(rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat))
    elif t == "CIRCLE":
        wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
        props["center"] = list(rot_pt(wx, wy, rot_mat))
        props["radius"] = abs(float(e.dxf.radius))
    elif t == "ARC":
        wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
        props["center"] = list(rot_pt(wx, wy, rot_mat))
        props["radius"] = abs(float(e.dxf.radius))
        props["start_angle"] = (float(getattr(e.dxf, "start_angle", 0.0)) + rdeg) % 360.0
        props["end_angle"] = (float(getattr(e.dxf, "end_angle", 360.0)) + rdeg) % 360.0
    elif t == "LWPOLYLINE":
        props["closed"] = bool(e.closed)
        pts = []
        for x, y, _, _, bulge in e.get_points("xyseb"):
            wx, wy = ocs_pt_2d(e, float(x), float(y))
            rx, ry = rot_pt(wx, wy, rot_mat)
            pts.append((rx, ry, float(bulge)))
        props["points"] = pts
    elif t == "POLYLINE":
        props["closed"] = bool(getattr(e, "is_closed", False))
        try:
            props["points"] = [(*rot_pt(float(v.x), float(v.y), rot_mat), 0.0) for v in e.points_in_wcs()]
        except Exception:
            props["points"] = []
    elif t in ("TEXT", "ATTRIB", "ATTDEF"):
        ins = e.dxf.insert
        wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
        props["pos"] = list(rot_pt(wx, wy, rot_mat))
        props["text"] = _clean_text_str(e)
        props["height"] = float(getattr(e.dxf, "height", 0.0))
    elif t == "MTEXT":
        ins = e.dxf.insert
        props["pos"] = list(rot_pt(float(ins.x), float(ins.y), rot_mat))
        props["text"] = _clean_text_str(e)
        props["height"] = float(getattr(e.dxf, "char_height", 0.0))
    elif t == "INSERT":
        ins = e.dxf.insert
        wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
        props["block_name"] = decode_cad_text(str(getattr(e.dxf, "name", "") or "")).strip()
        props["pos"] = list(rot_pt(wx, wy, rot_mat))
        props["rotation"] = (float(getattr(e.dxf, "rotation", 0.0)) + rdeg) % 360.0
        props["xscale"] = float(getattr(e.dxf, "xscale", 1.0))
        props["yscale"] = float(getattr(e.dxf, "yscale", 1.0))
        props["attribs"] = {
            decode_cad_text(str(getattr(a.dxf, "tag", "") or "")).strip(): decode_cad_text(
                str(getattr(a.dxf, "text", "") or "")
            ).strip()
            for a in (getattr(e, "attribs", ()) or ())
            if getattr(a.dxf, "tag", "")
        }
    elif t == "POINT":
        p = e.dxf.location
        props["pos"] = list(rot_pt(float(p.x), float(p.y), rot_mat))
    elif t == "HATCH":
        props["pattern_name"] = str(getattr(e.dxf, "pattern_name", "") or "")
        props["points"] = [(*rot_pt(px, py, rot_mat), 0.0) for px, py in _primitive_pts_wcs(e)]
    else:
        props["points"] = [(*rot_pt(px, py, rot_mat), 0.0) for px, py in _primitive_pts_wcs(e)]

    return props


def _pt_dist(a: list[float] | tuple[float, ...], b: list[float] | tuple[float, ...]) -> float:
    return math.hypot(float(a[0]) - float(b[0]), float(a[1]) - float(b[1]))


def _angle_diff_deg(a: float, b: float) -> float:
    d = abs((a - b) % 360.0)
    return min(d, 360.0 - d)


def _diff_props(p_old: dict[str, Any], p_new: dict[str, Any], tol: float) -> dict[str, dict[str, Any]]:
    """Compute field-level differences between two property dicts of the same dxftype."""
    changes: dict[str, dict[str, Any]] = {}
    for key in ("layer", "aci", "linetype", "text", "block_name", "closed", "attribs", "pattern_name"):
        if key in p_old or key in p_new:
            v1, v2 = p_old.get(key), p_new.get(key)
            if v1 != v2:
                changes[key] = {"old": v1, "new": v2}

    # Special handling for LINE so reversed start/end isn't flagged as modified
    if p_old.get("dxftype") == "LINE" and "start" in p_old and "start" in p_new:
        s1, e1 = p_old["start"], p_old["end"]
        s2, e2 = p_new["start"], p_new["end"]
        direct_ok = _pt_dist(s1, s2) <= tol and _pt_dist(e1, e2) <= tol
        swapped_ok = _pt_dist(s1, e2) <= tol and _pt_dist(e1, s2) <= tol
        if not (direct_ok or swapped_ok):
            if _pt_dist(s1, s2) > tol:
                changes["start"] = {"old": [round(s1[0], 3), round(s1[1], 3)], "new": [round(s2[0], 3), round(s2[1], 3)]}
            if _pt_dist(e1, e2) > tol:
                changes["end"] = {"old": [round(e1[0], 3), round(e1[1], 3)], "new": [round(e2[0], 3), round(e2[1], 3)]}
    else:
        for key in ("pos", "center"):
            if key in p_old and key in p_new:
                if _pt_dist(p_old[key], p_new[key]) > tol:
                    changes[key] = {
                        "old": [round(p_old[key][0], 3), round(p_old[key][1], 3)],
                        "new": [round(p_new[key][0], 3), round(p_new[key][1], 3)],
                    }

    for key in ("radius", "height"):
        if key in p_old and key in p_new:
            if abs(float(p_old[key]) - float(p_new[key])) > tol:
                changes[key] = {"old": round(float(p_old[key]), 3), "new": round(float(p_new[key]), 3)}

    for key in ("start_angle", "end_angle", "rotation"):
        if key in p_old and key in p_new:
            if _angle_diff_deg(float(p_old[key]), float(p_new[key])) > 0.1:
                changes[key] = {"old": round(float(p_old[key]), 2), "new": round(float(p_new[key]), 2)}

    for key in ("xscale", "yscale"):
        if key in p_old and key in p_new:
            if abs(float(p_old[key]) - float(p_new[key])) > 1e-3:
                changes[key] = {"old": round(float(p_old[key]), 3), "new": round(float(p_new[key]), 3)}

    if "points" in p_old and "points" in p_new:
        pts1, pts2 = p_old["points"], p_new["points"]
        if len(pts1) != len(pts2):
            changes["points"] = {"old_count": len(pts1), "new_count": len(pts2)}
        else:
            for a, b in zip(pts1, pts2):
                if math.hypot(a[0] - b[0], a[1] - b[1]) > tol or abs(a[2] - b[2]) > 1e-3:
                    changes["points"] = {"old_count": len(pts1), "new_count": len(pts2), "shifted": True}
                    break

    return changes


def _entity_shapely_geom(e, bbox: tuple[float, float, float, float] | None, rot_mat: Matrix44 | None):
    from shapely import LineString, Point, box

    t = e.dxftype()
    if t in ("TEXT", "MTEXT", "ATTRIB", "ATTDEF", "INSERT", "POINT"):
        if t == "POINT":
            p = e.dxf.location
            return Point(rot_pt(float(p.x), float(p.y), rot_mat))
        if t == "MTEXT":
            ins = e.dxf.insert
            return Point(rot_pt(float(ins.x), float(ins.y), rot_mat))
        ins = getattr(e.dxf, "insert", None)
        if ins is not None:
            wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
            return Point(rot_pt(wx, wy, rot_mat))
    if t == "LINE":
        p1 = rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat)
        p2 = rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat)
        return LineString([p1, p2])
    if t in ("CIRCLE", "ARC"):
        wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
        return Point(rot_pt(wx, wy, rot_mat))
    if bbox is not None:
        x0, y0, x1, y1 = bbox
        if x1 - x0 < 1e-6 and y1 - y0 < 1e-6:
            return Point(x0, y0)
        return box(x0, y0, x1, y1)
    return None


def _collect_records(
    doc,
    layout_obj,
    layer_states: dict,
    rot_mat: Matrix44 | None,
    ignore_layers: set[str],
) -> list[dict[str, Any]]:
    blk_cache = compute_block_local_bboxes(doc, layer_states=layer_states)
    recs: list[dict[str, Any]] = []
    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        ly = getattr(e.dxf, "layer", "0")
        if ly in ignore_layers:
            continue
        t = e.dxftype()
        handle = str(getattr(e.dxf, "handle", "") or "")
        eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=blk_cache)
        geom = _entity_shapely_geom(e, eb, rot_mat)
        if eb is None and geom is not None:
            b = geom.bounds
            eb = (float(b[0]), float(b[1]), float(b[2]), float(b[3]))
        recs.append({
            "entity": e,
            "handle": handle,
            "dxftype": t,
            "layer": ly,
            "bbox": eb,
            "sgeom": geom,
            "fp": _entity_fingerprint(e, rot_mat=rot_mat),
            "props": _entity_props(e, layer_states, rot_mat=rot_mat),
        })
    return recs


def _diff_texts(
    texts_old: list[dict[str, Any]],
    texts_new: list[dict[str, Any]],
    modified_records: list[dict[str, Any]],
    ignore_layers: set[str],
    tol: float,
) -> dict[str, list[dict[str, Any]]]:
    mod_entries: list[dict[str, Any]] = []
    seen_mod_old: list[tuple[float, float, str]] = []
    seen_mod_new: list[tuple[float, float, str]] = []

    for m in modified_records:
        if m["dxftype"] in ("TEXT", "MTEXT", "ATTRIB") and "text" in m["changes"]:
            old_p = m["props_old"]
            new_p = m["props_new"]
            pos = new_p.get("pos") or old_p.get("pos") or [0.0, 0.0]
            ot = str(old_p.get("text", ""))
            nt = str(new_p.get("text", ""))
            mod_entries.append({
                "old_text": ot,
                "new_text": nt,
                "x": round(float(pos[0]), 2),
                "y": round(float(pos[1]), 2),
                "layer": new_p.get("layer", ""),
            })
            opos = old_p.get("pos") or pos
            seen_mod_old.append((float(opos[0]), float(opos[1]), ot))
            seen_mod_new.append((float(pos[0]), float(pos[1]), nt))

    def _is_seen(t_item: dict[str, Any], seen_list: list[tuple[float, float, str]]) -> bool:
        for sx, sy, st in seen_list:
            if t_item["text"] == st and math.hypot(t_item["x"] - sx, t_item["y"] - sy) <= max(tol, 1.0):
                return True
        return False

    f_old = [
        t for t in texts_old
        if t.get("layer", "0") not in ignore_layers and not _is_seen(t, seen_mod_old)
    ]
    f_new = [
        t for t in texts_new
        if t.get("layer", "0") not in ignore_layers and not _is_seen(t, seen_mod_new)
    ]

    from shapely import Point, STRtree, box

    used_new: set[int] = set()
    unmatched_old: list[int] = []
    match_tol = max(tol, 1.0)
    new_pts = [Point(float(t["x"]), float(t["y"])) for t in f_new]
    tree = STRtree(new_pts) if new_pts else None

    for oi, ot in enumerate(f_old):
        matched_ni = None
        if tree is not None:
            ox, oy = float(ot["x"]), float(ot["y"])
            for ni in tree.query(box(ox - match_tol, oy - match_tol, ox + match_tol, oy + match_tol)):
                ni_int = int(ni)
                if ni_int in used_new:
                    continue
                nt = f_new[ni_int]
                if nt["text"] == ot["text"] and math.hypot(ox - nt["x"], oy - nt["y"]) <= match_tol:
                    matched_ni = ni_int
                    break
        if matched_ni is not None:
            used_new.add(matched_ni)
        else:
            unmatched_old.append(oi)

    # Second pass: match co-located text edits if not already caught at entity level
    still_old: list[int] = []
    for oi in unmatched_old:
        ot = f_old[oi]
        best_ni = None
        best_d = match_tol + 1e-9
        if tree is not None:
            ox, oy = float(ot["x"]), float(ot["y"])
            for ni in tree.query(box(ox - match_tol, oy - match_tol, ox + match_tol, oy + match_tol)):
                ni_int = int(ni)
                if ni_int in used_new:
                    continue
                nt = f_new[ni_int]
                d = math.hypot(ox - nt["x"], oy - nt["y"])
                if d <= match_tol and d < best_d:
                    best_d = d
                    best_ni = ni_int
        if best_ni is not None:
            used_new.add(best_ni)
            nt = f_new[best_ni]
            mod_entries.append({
                "old_text": ot["text"],
                "new_text": nt["text"],
                "x": nt["x"],
                "y": nt["y"],
                "layer": nt.get("layer", ""),
            })
        else:
            still_old.append(oi)

    added = [
        {"text": f_new[i]["text"], "x": f_new[i]["x"], "y": f_new[i]["y"], "layer": f_new[i].get("layer", "")}
        for i in range(len(f_new))
        if i not in used_new
    ]
    removed = [
        {"text": f_old[i]["text"], "x": f_old[i]["x"], "y": f_old[i]["y"], "layer": f_old[i].get("layer", "")}
        for i in still_old
    ]
    return {"added": added, "removed": removed, "modified": mod_entries}


def _table_grid(tbl: dict[str, Any]) -> list[list[str]]:
    if "grid" in tbl and isinstance(tbl["grid"], list):
        return [[str(c) for c in row] for row in tbl["grid"]]
    return [[c.strip() for c in str(r).split("  |  ")] for r in tbl.get("rows", [])]


def _diff_tables(
    tables_old: list[dict[str, Any]],
    tables_new: list[dict[str, Any]],
) -> dict[str, Any]:
    candidates: list[tuple[float, int, int]] = []
    for oi, ta in enumerate(tables_old):
        ba = tuple(float(v) for v in ta.get("bbox", (0, 0, 0, 0)))
        if len(ba) < 4:
            continue
        for ni, tb in enumerate(tables_new):
            if ta.get("source") != tb.get("source"):
                continue
            bb = tuple(float(v) for v in tb.get("bbox", (0, 0, 0, 0)))
            if len(bb) < 4:
                continue
            iou = _bbox_iou(ba, bb)
            if iou > 0.3:
                candidates.append((iou, oi, ni))

    candidates.sort(key=lambda x: -x[0])
    used_old: set[int] = set()
    from shapely import Point, STRtree, box

    used_new: set[int] = set()
    modified_tables: list[dict[str, Any]] = []
    unchanged_count = 0

    for iou, oi, ni in candidates:
        if oi in used_old or ni in used_new:
            continue
        used_old.add(oi)
        used_new.add(ni)
        ta, tb = tables_old[oi], tables_new[ni]
        ga, gb = _table_grid(ta), _table_grid(tb)
        changed_cells: list[dict[str, Any]] = []
        max_r = min(len(ga), len(gb))
        for r in range(max_r):
            max_c = min(len(ga[r]), len(gb[r]))
            for c in range(max_c):
                if ga[r][c] != gb[r][c]:
                    changed_cells.append({"row": r, "col": c, "old": ga[r][c], "new": gb[r][c]})
            if len(gb[r]) > max_c:
                for c in range(max_c, len(gb[r])):
                    if gb[r][c]:
                        changed_cells.append({"row": r, "col": c, "old": "", "new": gb[r][c]})
            elif len(ga[r]) > max_c:
                for c in range(max_c, len(ga[r])):
                    if ga[r][c]:
                        changed_cells.append({"row": r, "col": c, "old": ga[r][c], "new": ""})

        rows_old = list(ta.get("rows", []))
        rows_new = list(tb.get("rows", []))
        added_rows = [{"row": idx, "line": rows_new[idx]} for idx in range(len(ga), len(gb))]
        removed_rows = [{"row": idx, "line": rows_old[idx]} for idx in range(len(gb), len(ga))]

        if changed_cells or added_rows or removed_rows:
            modified_tables.append({
                "source": tb.get("source"),
                "layer": tb.get("layer"),
                "bbox": tb.get("bbox"),
                "iou": round(iou, 3),
                "changed_cells": changed_cells,
                "added_rows": added_rows,
                "removed_rows": removed_rows,
            })
        else:
            unchanged_count += 1

    removed_tables = [tables_old[i] for i in range(len(tables_old)) if i not in used_old]
    added_tables = [tables_new[i] for i in range(len(tables_new)) if i not in used_new]
    return {
        "matched_unchanged": unchanged_count,
        "modified_tables": modified_tables,
        "added_tables": added_tables,
        "removed_tables": removed_tables,
    }


def _diff_blocks_and_rings(
    recs_old: list[dict[str, Any]],
    recs_new: list[dict[str, Any]],
    geom_old: dict | None,
    geom_new: dict | None,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    cnt_old = Counter(r["props"].get("block_name", "") for r in recs_old if r["dxftype"] == "INSERT")
    cnt_new = Counter(r["props"].get("block_name", "") for r in recs_new if r["dxftype"] == "INSERT")
    all_names = sorted(set(cnt_old) | set(cnt_new))
    counts: dict[str, dict[str, int]] = {}
    changed: list[dict[str, Any]] = []
    for name in all_names:
        o_val, n_val = int(cnt_old[name]), int(cnt_new[name])
        delta = n_val - o_val
        counts[name] = {"old": o_val, "new": n_val, "delta": delta}
        if delta != 0:
            changed.append({"block": name, "old": o_val, "new": n_val, "delta": delta})

    ring_deltas: list[dict[str, Any]] = []
    if geom_old is not None or geom_new is not None:
        r_old = list((geom_old or {}).get("ring_block_counts") or [])
        r_new = list((geom_new or {}).get("ring_block_counts") or [])
        used_rn: set[int] = set()
        for ro in r_old:
            c1 = ro.get("center", [0.0, 0.0])
            best_ni = None
            best_d = 5.0
            for ni, rn in enumerate(r_new):
                if ni in used_rn or rn.get("block") != ro.get("block"):
                    continue
                c2 = rn.get("center", [0.0, 0.0])
                d = math.hypot(c1[0] - c2[0], c1[1] - c2[1])
                if d <= best_d:
                    best_d = d
                    best_ni = ni
            if best_ni is not None:
                used_rn.add(best_ni)
                rn = r_new[best_ni]
                ot, nt = int(ro.get("total", 0)), int(rn.get("total", 0))
                if ot != nt or ro.get("rings") != rn.get("rings"):
                    ring_deltas.append({
                        "block": rn.get("block"),
                        "center": rn.get("center"),
                        "old_total": ot,
                        "new_total": nt,
                        "delta": nt - ot,
                        "old_rings": ro.get("rings", {}),
                        "new_rings": rn.get("rings", {}),
                    })
            else:
                ring_deltas.append({
                    "block": ro.get("block"),
                    "center": ro.get("center"),
                    "old_total": int(ro.get("total", 0)),
                    "new_total": 0,
                    "delta": -int(ro.get("total", 0)),
                })
        for ni, rn in enumerate(r_new):
            if ni not in used_rn:
                ring_deltas.append({
                    "block": rn.get("block"),
                    "center": rn.get("center"),
                    "old_total": 0,
                    "new_total": int(rn.get("total", 0)),
                    "delta": int(rn.get("total", 0)),
                })

    return {"counts": counts, "changed": changed}, ring_deltas


def _cluster_changes(
    change_items: list[dict[str, Any]],
    sheet_span: float,
) -> list[dict[str, Any]]:
    from shapely import STRtree, box

    items = [it for it in change_items if it.get("bbox") is not None]
    if not items:
        return []

    gap = max(10.0, min(80.0, sheet_span * 0.025)) if sheet_span > 0.0 else 10.0
    boxes = [box(*it["bbox"]) for it in items]
    n = len(boxes)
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

    tree = STRtree(boxes)
    for i, b in enumerate(boxes):
        for j in tree.query(b.buffer(gap)):
            j_int = int(j)
            if j_int > i:
                union(i, j_int)

    groups: dict[int, list[int]] = defaultdict(list)
    for i in range(n):
        groups[find(i)].append(i)

    clusters: list[dict[str, Any]] = []
    for idxs in groups.values():
        xs0 = [items[i]["bbox"][0] for i in idxs]
        ys0 = [items[i]["bbox"][1] for i in idxs]
        xs1 = [items[i]["bbox"][2] for i in idxs]
        ys1 = [items[i]["bbox"][3] for i in idxs]
        added_c = sum(1 for i in idxs if items[i]["kind"] == "added")
        removed_c = sum(1 for i in idxs if items[i]["kind"] == "removed")
        mod_c = sum(1 for i in idxs if items[i]["kind"] == "modified")
        layers = sorted({items[i]["layer"] for i in idxs})
        types = sorted({items[i]["dxftype"] for i in idxs})
        clusters.append({
            "bbox": [round(min(xs0), 2), round(min(ys0), 2), round(max(xs1), 2), round(max(ys1), 2)],
            "change_count": len(idxs),
            "added_count": added_c,
            "removed_count": removed_c,
            "modified_count": mod_c,
            "layers": layers,
            "types": types,
            "summary": f"+{added_c} -{removed_c} ~{mod_c} ({', '.join(layers[:4])})",
        })

    clusters.sort(key=lambda c: (-c["change_count"], -c["bbox"][3], c["bbox"][0]))
    return clusters


def diff_cad_docs(
    doc_old,
    ly_old,
    ls_old,
    doc_new,
    ly_new,
    ls_new,
    *,
    content_old=None,
    content_new=None,
    geom_old=None,
    geom_new=None,
    rot_old=None,
    rot_new=None,
    tol: float | None = None,
    ignore_layers: set[str] | None = None,
) -> dict[str, Any]:
    """Perform 3-tier geometric, spatial STRtree, and semantic revision diff between two CAD layouts."""
    from shapely import STRtree

    ignored = set(ignore_layers or ())
    recs_old = _collect_records(doc_old, ly_old, ls_old, rot_old, ignored)
    recs_new = _collect_records(doc_new, ly_new, ls_new, rot_new, ignored)

    all_bboxes = [r["bbox"] for r in recs_old + recs_new if r["bbox"] is not None]
    if all_bboxes:
        span_x = max(b[2] for b in all_bboxes) - min(b[0] for b in all_bboxes)
        span_y = max(b[3] for b in all_bboxes) - min(b[1] for b in all_bboxes)
        sheet_span = max(span_x, span_y)
    else:
        sheet_span = 0.0
    eff_tol = float(tol) if tol is not None else max(0.5, sheet_span * 1e-4)

    matched_old: set[int] = set()
    matched_new: set[int] = set()
    unchanged: list[dict[str, Any]] = []
    modified: list[dict[str, Any]] = []

    def _record_pair(oi: int, ni: int, tier: str) -> None:
        matched_old.add(oi)
        matched_new.add(ni)
        ro, rn = recs_old[oi], recs_new[ni]
        changes = _diff_props(ro["props"], rn["props"], eff_tol)
        if not changes:
            unchanged.append({
                "tier": tier,
                "dxftype": rn["dxftype"],
                "layer": rn["layer"],
                "handle_old": ro["handle"],
                "handle_new": rn["handle"],
                "bbox": list(rn["bbox"]) if rn["bbox"] is not None else None,
            })
        else:
            eb = rn["bbox"] or ro["bbox"]
            modified.append({
                "tier": tier,
                "kind": "modified",
                "dxftype": rn["dxftype"],
                "layer": rn["layer"],
                "handle_old": ro["handle"],
                "handle_new": rn["handle"],
                "bbox": list(eb) if eb is not None else None,
                "changes": changes,
                "props_old": ro["props"],
                "props_new": rn["props"],
            })

    # Tier 1: Handle + EntityType pairing
    new_by_ht: dict[tuple[str, str], int] = {}
    dup_ht: set[tuple[str, str]] = set()
    for ni, rn in enumerate(recs_new):
        h = rn["handle"]
        if not h:
            continue
        key = (h, rn["dxftype"])
        if key in new_by_ht:
            dup_ht.add(key)
        else:
            new_by_ht[key] = ni
    for k in dup_ht:
        new_by_ht.pop(k, None)

    for oi, ro in enumerate(recs_old):
        key = (ro["handle"], ro["dxftype"])
        ni = new_by_ht.get(key)
        if ni is not None and ni not in matched_new:
            _record_pair(oi, ni, "tier1_handle")

    # Tier 2A: Exact quantized fingerprint pairing
    fp_buckets: dict[tuple, deque[int]] = defaultdict(deque)
    for ni, rn in enumerate(recs_new):
        if ni not in matched_new:
            fp_buckets[rn["fp"]].append(ni)

    for oi, ro in enumerate(recs_old):
        if oi in matched_old:
            continue
        q = fp_buckets.get(ro["fp"])
        while q and q[0] in matched_new:
            q.popleft()
        if q:
            ni = q.popleft()
            _record_pair(oi, ni, "tier2_fingerprint")

    # Tier 2B: shapely.STRtree spatial fallback for same-dxftype entities within eff_tol
    rem_old_by_t: dict[str, list[int]] = defaultdict(list)
    rem_new_by_t: dict[str, list[int]] = defaultdict(list)
    for oi, ro in enumerate(recs_old):
        if oi not in matched_old and ro["sgeom"] is not None:
            rem_old_by_t[ro["dxftype"]].append(oi)
    for ni, rn in enumerate(recs_new):
        if ni not in matched_new and rn["sgeom"] is not None:
            rem_new_by_t[rn["dxftype"]].append(ni)

    for dt, o_idxs in rem_old_by_t.items():
        n_idxs = rem_new_by_t.get(dt)
        if not n_idxs:
            continue
        n_geoms = [recs_new[ni]["sgeom"] for ni in n_idxs]
        tree = STRtree(n_geoms)
        cand_pairs: list[tuple[float, int, int]] = []
        for oi in o_idxs:
            og = recs_old[oi]["sgeom"]
            for pos in tree.query(og.buffer(eff_tol)):
                ni = n_idxs[int(pos)]
                dist = float(og.distance(recs_new[ni]["sgeom"]))
                if dist <= eff_tol:
                    cand_pairs.append((dist, oi, ni))
        cand_pairs.sort(key=lambda x: x[0])
        for _, oi, ni in cand_pairs:
            if oi not in matched_old and ni not in matched_new:
                _record_pair(oi, ni, "tier2_strtree")

    removed = [
        {
            "kind": "removed",
            "dxftype": recs_old[oi]["dxftype"],
            "layer": recs_old[oi]["layer"],
            "handle": recs_old[oi]["handle"],
            "bbox": list(recs_old[oi]["bbox"]) if recs_old[oi]["bbox"] is not None else None,
            "props": recs_old[oi]["props"],
        }
        for oi in range(len(recs_old))
        if oi not in matched_old
    ]
    added = [
        {
            "kind": "added",
            "dxftype": recs_new[ni]["dxftype"],
            "layer": recs_new[ni]["layer"],
            "handle": recs_new[ni]["handle"],
            "bbox": list(recs_new[ni]["bbox"]) if recs_new[ni]["bbox"] is not None else None,
            "props": recs_new[ni]["props"],
        }
        for ni in range(len(recs_new))
        if ni not in matched_new
    ]

    # Tier 3: Semantic Diffs (texts, tables, blocks, rings)
    if content_old is None or content_new is None:
        from .core import extract_content

        if content_old is None:
            content_old = extract_content(doc_old, ly_old, ls_old, rot_mat=rot_old)
        if content_new is None:
            content_new = extract_content(doc_new, ly_new, ls_new, rot_mat=rot_new)

    text_diffs = _diff_texts(
        content_old.get("texts", []),
        content_new.get("texts", []),
        modified,
        ignored,
        eff_tol,
    )
    table_diffs = _diff_tables(
        content_old.get("tables", []),
        content_new.get("tables", []),
    )
    block_deltas, ring_hole_deltas = _diff_blocks_and_rings(recs_old, recs_new, geom_old, geom_new)

    change_clusters = _cluster_changes(added + removed + modified, sheet_span)

    return {
        "tolerance": round(eff_tol, 4),
        "counts": {
            "unchanged": len(unchanged),
            "modified": len(modified),
            "added": len(added),
            "removed": len(removed),
        },
        "unchanged": unchanged,
        "modified": modified,
        "added": added,
        "removed": removed,
        "text_diffs": text_diffs,
        "table_diffs": table_diffs,
        "block_deltas": block_deltas,
        "ring_hole_deltas": ring_hole_deltas,
        "change_clusters": change_clusters,
    }


def _emit_overlay_entity(
    e,
    overlay_msp,
    layer: str,
    rgb: tuple[int, int, int],
    rot_mat: Matrix44 | None = None,
    doc=None,
    depth: int = 0,
) -> bool:
    """Safely draw an entity onto overlay_msp under a dedicated diff layer and RGB color."""
    if depth > 4:
        return False
    t = e.dxftype()
    rdeg = _rot_deg_from_mat(rot_mat)
    attrs = {"layer": layer}

    def _set_rgb(ent) -> None:
        if ent is not None:
            try:
                ent.rgb = rgb
            except Exception:
                pass

    if t in ("INSERT", "DIMENSION", "ACAD_TABLE", "MULTILEADER"):
        emitted = False
        for ve in silent_virtual_entities(e):
            if _emit_overlay_entity(ve, overlay_msp, layer, rgb, rot_mat=rot_mat, doc=doc, depth=depth + 1):
                emitted = True
        if t == "INSERT":
            for att in getattr(e, "attribs", ()) or ():
                if _emit_overlay_entity(att, overlay_msp, layer, rgb, rot_mat=rot_mat, doc=doc, depth=depth + 1):
                    emitted = True
        if emitted:
            return True
        eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc)
        if eb is not None:
            x0, y0, x1, y1 = eb
            ent = overlay_msp.add_lwpolyline([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], close=True, dxfattribs=attrs)
            _set_rgb(ent)
            return True
        return False

    try:
        if t == "LINE":
            p1 = rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat)
            p2 = rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat)
            _set_rgb(overlay_msp.add_line(p1, p2, dxfattribs=attrs))
            return True

        if t == "CIRCLE":
            wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
            c = rot_pt(wx, wy, rot_mat)
            _set_rgb(overlay_msp.add_circle(c, abs(float(e.dxf.radius)), dxfattribs=attrs))
            return True

        if t == "ARC":
            wx, wy = ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y))
            c = rot_pt(wx, wy, rot_mat)
            sa = (float(getattr(e.dxf, "start_angle", 0.0)) + rdeg) % 360.0
            ea = (float(getattr(e.dxf, "end_angle", 360.0)) + rdeg) % 360.0
            _set_rgb(overlay_msp.add_arc(c, abs(float(e.dxf.radius)), sa, ea, dxfattribs=attrs))
            return True

        if t == "LWPOLYLINE":
            pts = []
            for x, y, sw, ew, b in e.get_points("xyseb"):
                wx, wy = ocs_pt_2d(e, float(x), float(y))
                rx, ry = rot_pt(wx, wy, rot_mat)
                pts.append((rx, ry, float(sw), float(ew), float(b)))
            if pts:
                _set_rgb(overlay_msp.add_lwpolyline(pts, format="xyseb", close=bool(e.closed), dxfattribs=attrs))
                return True
            return False

        if t == "POLYLINE":
            pts = [rot_pt(float(v.x), float(v.y), rot_mat) for v in e.points_in_wcs()]
            if pts:
                _set_rgb(overlay_msp.add_lwpolyline(pts, close=bool(getattr(e, "is_closed", False)), dxfattribs=attrs))
                return True
            return False

        if t in ("TEXT", "ATTRIB", "ATTDEF"):
            txt = decode_cad_text(str(getattr(e.dxf, "text", "") or ""))
            if not txt.strip():
                return False
            ins = e.dxf.insert
            wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
            rx, ry = rot_pt(wx, wy, rot_mat)
            t_attrs = {
                **attrs,
                "insert": (rx, ry),
                "height": max(0.1, float(getattr(e.dxf, "height", 2.5) or 2.5)),
                "rotation": (float(getattr(e.dxf, "rotation", 0.0)) + rdeg) % 360.0,
                "style": "Standard",
            }
            _set_rgb(overlay_msp.add_text(txt, dxfattribs=t_attrs))
            return True

        if t == "MTEXT":
            txt = decode_mtext_preserve_layout(getattr(e, "text", "") or "")
            if not txt.strip():
                return False
            ins = e.dxf.insert
            rx, ry = rot_pt(float(ins.x), float(ins.y), rot_mat)
            m_attrs = {
                **attrs,
                "insert": (rx, ry),
                "char_height": max(0.1, float(getattr(e.dxf, "char_height", 2.5) or 2.5)),
                "style": "Standard",
            }
            _set_rgb(overlay_msp.add_mtext(txt, dxfattribs=m_attrs))
            return True

        if t in ("SPLINE", "ELLIPSE"):
            import ezdxf.path

            p = ezdxf.path.make_path(e)
            pts = [rot_pt(float(v.x), float(v.y), rot_mat) for v in p.flattening(0.5)]
            if len(pts) >= 2:
                _set_rgb(overlay_msp.add_lwpolyline(pts, dxfattribs=attrs))
                return True
            return False

        if t == "HATCH":
            import ezdxf.path

            hp = ezdxf.path.make_path(e)
            drew = False
            for sp in hp.sub_paths():
                pts = [rot_pt(float(v.x), float(v.y), rot_mat) for v in sp.flattening(0.5)]
                if len(pts) >= 2:
                    _set_rgb(overlay_msp.add_lwpolyline(pts, close=True, dxfattribs=attrs))
                    drew = True
            return drew

        if t == "POINT":
            p = e.dxf.location
            _set_rgb(overlay_msp.add_point(rot_pt(float(p.x), float(p.y), rot_mat), dxfattribs=attrs))
            return True
    except Exception:
        pass

    eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc)
    if eb is not None:
        x0, y0, x1, y1 = eb
        _set_rgb(overlay_msp.add_lwpolyline([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], close=True, dxfattribs=attrs))
        return True
    return False


def render_redline_pdf_and_jpg(
    doc_old,
    ly_old,
    doc_new,
    ly_new,
    diff_result: dict[str, Any],
    out_pdf: str | Path | None = None,
    out_jpg: str | Path | None = None,
    *,
    out_dxf: str | Path | None = None,
    smart_bbox: dict[str, float] | tuple[float, float, float, float] | None = None,
    rot_old: Matrix44 | None = None,
    rot_new: Matrix44 | None = None,
    max_px: int = 1200,
    max_kb: int = 150,
) -> dict[str, Any]:
    """Render 5-layer OCG redline vector PDF/DXF (with DIFF_REVCLOUD) and bounded overview JPEG."""
    import ezdxf
    import ezdxf.revcloud

    overlay_doc = ezdxf.new("R2010")
    apply_font_styles(overlay_doc)
    overlay_msp = overlay_doc.modelspace()

    for lname, rgb in DIFF_LAYER_COLORS.items():
        ly = overlay_doc.layers.add(lname)
        ly.rgb = rgb

    old_by_handle = {str(getattr(e.dxf, "handle", "") or ""): e for e in ly_old if getattr(e.dxf, "handle", None)}
    new_by_handle = {str(getattr(e.dxf, "handle", "") or ""): e for e in ly_new if getattr(e.dxf, "handle", None)}

    for item in diff_result.get("unchanged", []):
        e = new_by_handle.get(item.get("handle_new", "")) or old_by_handle.get(item.get("handle_old", ""))
        rmat = rot_new if item.get("handle_new") in new_by_handle else rot_old
        rdoc = doc_new if item.get("handle_new") in new_by_handle else doc_old
        if e is not None:
            _emit_overlay_entity(e, overlay_msp, "DIFF_UNCHANGED", DIFF_LAYER_COLORS["DIFF_UNCHANGED"], rmat, rdoc)

    for item in diff_result.get("removed", []):
        e = old_by_handle.get(item.get("handle", ""))
        if e is not None:
            _emit_overlay_entity(e, overlay_msp, "DIFF_REMOVED", DIFF_LAYER_COLORS["DIFF_REMOVED"], rot_old, doc_old)

    for item in diff_result.get("added", []):
        e = new_by_handle.get(item.get("handle", ""))
        if e is not None:
            _emit_overlay_entity(e, overlay_msp, "DIFF_ADDED", DIFF_LAYER_COLORS["DIFF_ADDED"], rot_new, doc_new)

    for item in diff_result.get("modified", []):
        e_new = new_by_handle.get(item.get("handle_new", ""))
        e_old = old_by_handle.get(item.get("handle_old", ""))
        if e_old is not None:
            _emit_overlay_entity(e_old, overlay_msp, "DIFF_REMOVED", DIFF_LAYER_COLORS["DIFF_REMOVED"], rot_old, doc_old)
        if e_new is not None:
            _emit_overlay_entity(e_new, overlay_msp, "DIFF_MODIFIED", DIFF_LAYER_COLORS["DIFF_MODIFIED"], rot_new, doc_new)

    clusters = diff_result.get("change_clusters", [])
    revcloud_bboxes: list[tuple[float, float, float, float]] = []
    for cl in clusters:
        bb = cl.get("bbox")
        if not bb or len(bb) < 4:
            continue
        x0, y0, x1, y1 = (float(v) for v in bb)
        span = max(x1 - x0, y1 - y0, 1.0)
        pad = max(3.0, span * 0.08)
        cx0, cy0, cx1, cy1 = x0 - pad, y0 - pad, x1 + pad, y1 + pad
        revcloud_bboxes.append((cx0, cy0, cx1, cy1))
        perim = 2.0 * ((cx1 - cx0) + (cy1 - cy0))
        seg_len = max(1.5, perim / 24.0)
        verts = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)]
        rc = ezdxf.revcloud.add_entity(
            overlay_msp,
            verts,
            segment_length=seg_len,
            calligraphy=True,
            dxfattribs={"layer": "DIFF_REVCLOUD"},
        )
        rc.rgb = DIFF_LAYER_COLORS["DIFF_REVCLOUD"]

    target_bbox: tuple[float, float, float, float] | None = None
    if isinstance(smart_bbox, dict):
        pad_x = max(2.0, float(smart_bbox["width"]) * 0.03)
        pad_y = max(2.0, float(smart_bbox["height"]) * 0.03)
        target_bbox = (
            float(smart_bbox["xmin"]) - pad_x,
            float(smart_bbox["ymin"]) - pad_y,
            float(smart_bbox["xmax"]) + pad_x,
            float(smart_bbox["ymax"]) + pad_y,
        )
    elif isinstance(smart_bbox, (tuple, list)) and len(smart_bbox) >= 4:
        target_bbox = tuple(float(v) for v in smart_bbox[:4])

    if target_bbox is not None and revcloud_bboxes:
        target_bbox = (
            min(target_bbox[0], *(b[0] for b in revcloud_bboxes)),
            min(target_bbox[1], *(b[1] for b in revcloud_bboxes)),
            max(target_bbox[2], *(b[2] for b in revcloud_bboxes)),
            max(target_bbox[3], *(b[3] for b in revcloud_bboxes)),
        )

    dxf_out: str | None = None
    if out_dxf is not None:
        p_dxf = Path(out_dxf)
        p_dxf.parent.mkdir(parents=True, exist_ok=True)
        overlay_doc.saveas(str(p_dxf))
        dxf_out = str(p_dxf)

    pdf_out: str | None = None
    jpg_out: str | None = None
    if out_pdf is not None or out_jpg is not None:
        rec = record_layout_pymupdf(overlay_doc, overlay_msp, theme="color", full_hatch=False)
        pdf_bytes = replay_region_to_pdf_bytes(rec, target_bbox=target_bbox, output_layers=True, inplace=True)
        if out_pdf is not None:
            p_pdf = Path(out_pdf)
            p_pdf.parent.mkdir(parents=True, exist_ok=True)
            p_pdf.write_bytes(pdf_bytes)
            pdf_out = str(p_pdf)
        if out_jpg is not None:
            p_jpg = Path(out_jpg)
            jpg_out = str(pdf_bytes_to_jpg(pdf_bytes, p_jpg, max_px=max_px, max_kb=max_kb))

    return {
        "dxf": dxf_out,
        "pdf": pdf_out,
        "jpg": jpg_out,
        "layers": list(DIFF_LAYER_COLORS.keys()),
        "revcloud_count": len(revcloud_bboxes),
    }
