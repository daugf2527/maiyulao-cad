# -*- coding: utf-8 -*-
"""cadpeek.stats — Universal block/attribute aggregation, accurate curve/area metrics, and UTF-8-SIG CSV export."""

from __future__ import annotations

import csv
import json
import math
from collections import defaultdict
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from ezdxf.math import Matrix44

from .geometry import (
    compute_block_local_bboxes,
    entity_bbox_2d,
    entity_visible,
    ocs_pt_2d,
    rot_pt,
)
from .text import decode_cad_text


def _bboxes_overlap(
    a: tuple[float, float, float, float],
    b: tuple[float, float, float, float],
) -> bool:
    return not (a[2] < b[0] or a[0] > b[2] or a[3] < b[1] or a[1] > b[3])


def _polyline_length(pts: list[tuple[float, float]]) -> float:
    if len(pts) < 2:
        return 0.0
    total = 0.0
    for i in range(len(pts) - 1):
        total += math.hypot(pts[i + 1][0] - pts[i][0], pts[i + 1][1] - pts[i][1])
    return total


def _polygon_area_from_pts(pts: list[tuple[float, float]]) -> float:
    if len(pts) < 3:
        return 0.0
    from shapely import Polygon

    try:
        poly = Polygon(pts)
        if not poly.is_valid:
            poly = poly.buffer(0)
        return float(poly.area) if not poly.is_empty else 0.0
    except Exception:
        return 0.0


def _adaptive_flat_tol(pts_hint: list[tuple[float, float]]) -> float:
    if not pts_hint:
        return 0.1
    xs = [p[0] for p in pts_hint]
    ys = [p[1] for p in pts_hint]
    span = max(max(xs) - min(xs), max(ys) - min(ys))
    if span <= 0.0:
        return 0.05
    return max(0.01, min(0.5, span * 0.001))


def _entity_length_and_area(e) -> tuple[float, float]:
    """Compute accurate CAD linear length and closed area for a single entity."""
    import ezdxf.path
    from shapely import Polygon

    t = e.dxftype()
    if t == "LINE":
        dx = float(e.dxf.end.x) - float(e.dxf.start.x)
        dy = float(e.dxf.end.y) - float(e.dxf.start.y)
        return math.hypot(dx, dy), 0.0

    if t == "CIRCLE":
        r = abs(float(e.dxf.radius))
        return 2.0 * math.pi * r, math.pi * r * r

    if t == "ARC":
        r = abs(float(e.dxf.radius))
        sa = float(getattr(e.dxf, "start_angle", 0.0))
        ea = float(getattr(e.dxf, "end_angle", 360.0))
        sweep = (ea - sa) % 360.0
        if sweep == 0.0 and abs(ea - sa) > 1e-9:
            sweep = 360.0
        return r * math.radians(sweep), 0.0

    if t in ("LWPOLYLINE", "POLYLINE"):
        is_closed = bool(getattr(e, "closed", False) or getattr(e, "is_closed", False))
        try:
            p = ezdxf.path.make_path(e)
            hint = [(float(v.x), float(v.y)) for v in p.control_vertices()]
            tol = _adaptive_flat_tol(hint)
            pts = [(float(v.x), float(v.y)) for v in p.flattening(tol)]
        except Exception:
            if t == "LWPOLYLINE":
                pts = [ocs_pt_2d(e, float(pt[0]), float(pt[1])) for pt in e.get_points()]
            else:
                try:
                    pts = [(float(v.x), float(v.y)) for v in e.points_in_wcs()]
                except Exception:
                    pts = []
        if len(pts) < 2:
            return 0.0, 0.0
        if is_closed and math.hypot(pts[0][0] - pts[-1][0], pts[0][1] - pts[-1][1]) > 1e-6:
            pts.append(pts[0])
        length = _polyline_length(pts)
        area = _polygon_area_from_pts(pts) if (is_closed or math.hypot(pts[0][0] - pts[-1][0], pts[0][1] - pts[-1][1]) <= 1e-4) else 0.0
        return length, area

    if t in ("SPLINE", "ELLIPSE"):
        try:
            p = ezdxf.path.make_path(e)
            hint = [(float(v.x), float(v.y)) for v in p.control_vertices()]
            tol = _adaptive_flat_tol(hint)
            pts = [(float(v.x), float(v.y)) for v in p.flattening(tol)]
        except Exception:
            try:
                pts = [(float(v.x), float(v.y)) for v in e.flattening(0.5)]
            except Exception:
                pts = []
        if len(pts) < 2:
            return 0.0, 0.0
        length = _polyline_length(pts)
        if t == "SPLINE":
            is_closed = bool(getattr(e, "closed", False))
            area = _polygon_area_from_pts(pts) if is_closed else 0.0
        elif t == "ELLIPSE":
            sp = float(getattr(e.dxf, "start_param", 0.0))
            ep = float(getattr(e.dxf, "end_param", 2.0 * math.pi))
            is_closed = abs(abs(ep - sp) - 2.0 * math.pi) <= 1e-3
            if is_closed:
                ma = e.dxf.major_axis
                a = math.hypot(float(ma.x), float(ma.y))
                b = a * abs(float(getattr(e.dxf, "ratio", 1.0)))
                area = math.pi * a * b
            else:
                area = 0.0
        return length, area

    if t == "HATCH":
        try:
            hp = ezdxf.path.make_path(e)
            polys: list[Polygon] = []
            for sp in hp.sub_paths():
                hint = [(float(v.x), float(v.y)) for v in sp.control_vertices()]
                tol = _adaptive_flat_tol(hint)
                pts = [(float(v.x), float(v.y)) for v in sp.flattening(tol)]
                if len(pts) >= 3:
                    poly = Polygon(pts)
                    if not poly.is_valid:
                        poly = poly.buffer(0)
                    if not poly.is_empty and poly.area > 0.0:
                        polys.append(poly)
            if polys:
                merged = polys[0]
                for poly in polys[1:]:
                    merged = merged.symmetric_difference(poly)
                return 0.0, float(merged.area)
        except Exception:
            pass
        return 0.0, 0.0

    return 0.0, 0.0


def _extract_insert_metadata(e, rot_mat: Matrix44 | None) -> dict[str, Any]:
    bname = decode_cad_text(str(getattr(e.dxf, "name", "") or "")).strip()
    layer = getattr(e.dxf, "layer", "0")
    ins = getattr(e.dxf, "insert", None)
    if ins is not None:
        wx, wy = ocs_pt_2d(e, float(ins.x), float(ins.y))
        rx, ry = rot_pt(wx, wy, rot_mat)
    else:
        rx, ry = 0.0, 0.0

    attribs: dict[str, str] = {}
    for att in getattr(e, "attribs", ()) or ():
        tag = decode_cad_text(str(getattr(att.dxf, "tag", "") or "")).strip()
        val = decode_cad_text(str(getattr(att.dxf, "text", "") or "")).strip()
        if tag:
            attribs[tag] = val

    dyn_props: dict[str, Any] = {}
    is_dyn = bool(getattr(e, "is_dynamic_block", False))
    if hasattr(e, "has_xdata"):
        for appid in ("AcDbBlockRepBTag", "AcDbDynamicBlockTrueName"):
            if e.has_xdata(appid):
                is_dyn = True
                try:
                    tags = [(int(code), str(val)) for code, val in e.get_xdata(appid)]
                    dyn_props[appid] = tags
                except Exception:
                    pass
    if is_dyn and not dyn_props:
        dyn_props["is_dynamic"] = True

    return {
        "block": bname,
        "layer": layer,
        "x": round(rx, 2),
        "y": round(ry, 2),
        "attribs": attribs,
        "is_dynamic": is_dyn,
        "dynamic_properties": dyn_props,
    }


def compute_drawing_stats(
    doc,
    layout_obj,
    layer_states: dict,
    content: dict,
    geom: dict | None = None,
    rot_mat: Matrix44 | None = None,
    *,
    layer_filter: str | None = None,
    region_bbox: tuple[float, float, float, float] | None = None,
) -> dict[str, Any]:
    """Compute universal INSERT/ATTRIB block counts, accurate per-layer lengths/areas, and totals."""
    from .telemetry import trace_stage

    with trace_stage("stats.pipeline", layout=layout_obj.name, layer_filter=layer_filter) as tf:
        res = _compute_drawing_stats_impl(
            doc, layout_obj, layer_states, content, geom=geom, rot_mat=rot_mat,
            layer_filter=layer_filter, region_bbox=region_bbox,
        )
        tf["vis_entities"] = res["summary"]["total_visible_entities"]
        tf["unique_blocks"] = res["summary"]["total_unique_blocks"]
        tf["inserts"] = res["summary"]["total_inserts"]
        tf["layers"] = res["layers"]["total_layers"]
        return res


def _compute_drawing_stats_impl(
    doc,
    layout_obj,
    layer_states: dict,
    content: dict,
    geom: dict | None = None,
    rot_mat: Matrix44 | None = None,
    *,
    layer_filter: str | None = None,
    region_bbox: tuple[float, float, float, float] | None = None,
) -> dict[str, Any]:
    block_bbox_cache = compute_block_local_bboxes(doc, layer_states=layer_states) if region_bbox is not None else None
    norm_region: tuple[float, float, float, float] | None = None
    if region_bbox is not None:
        rx0, ry0, rx1, ry1 = (float(v) for v in region_bbox)
        norm_region = (min(rx0, rx1), min(ry0, ry1), max(rx0, rx1), max(ry0, ry1))

    block_acc: dict[str, dict[str, Any]] = {}
    layer_acc: dict[str, dict[str, Any]] = {}
    insert_items: list[dict[str, Any]] = []
    vis_entities = 0
    total_length = 0.0
    total_area = 0.0

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        ly = getattr(e.dxf, "layer", "0")
        if layer_filter is not None and ly != layer_filter:
            continue
        if norm_region is not None:
            eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=block_bbox_cache)
            if eb is None or not _bboxes_overlap(eb, norm_region):
                continue

        vis_entities += 1
        t = e.dxftype()
        l_entry = layer_acc.setdefault(
            ly,
            {
                "layer": ly,
                "entity_count": 0,
                "total_length": 0.0,
                "closed_area": 0.0,
                "types": defaultdict(lambda: {"count": 0, "length": 0.0, "area": 0.0}),
            },
        )
        l_entry["entity_count"] += 1
        t_entry = l_entry["types"][t]
        t_entry["count"] += 1

        if t == "INSERT":
            meta = _extract_insert_metadata(e, rot_mat)
            insert_items.append(meta)
            bname = meta["block"]
            b_entry = block_acc.setdefault(
                bname,
                {
                    "block": bname,
                    "count": 0,
                    "layers": set(),
                    "sample_attribs": [],
                    "dynamic_count": 0,
                },
            )
            b_entry["count"] += 1
            b_entry["layers"].add(ly)
            if meta["is_dynamic"]:
                b_entry["dynamic_count"] += 1
            if meta["attribs"] and len(b_entry["sample_attribs"]) < 10:
                if meta["attribs"] not in b_entry["sample_attribs"]:
                    b_entry["sample_attribs"].append(meta["attribs"])
        else:
            elen, earea = _entity_length_and_area(e)
            if elen > 0.0:
                l_entry["total_length"] += elen
                t_entry["length"] += elen
                total_length += elen
            if earea > 0.0:
                l_entry["closed_area"] += earea
                t_entry["area"] += earea
                total_area += earea

    by_block = []
    for b in sorted(block_acc.values(), key=lambda x: (-x["count"], x["block"])):
        by_block.append({
            "block": b["block"],
            "count": b["count"],
            "layers": sorted(b["layers"]),
            "sample_attribs": b["sample_attribs"],
            "dynamic_count": b["dynamic_count"],
        })

    by_layer = []
    for l_info in sorted(layer_acc.values(), key=lambda x: (-x["entity_count"], -x["total_length"], x["layer"])):
        types_clean = {
            dt: {
                "count": td["count"],
                "length": round(td["length"], 3),
                "area": round(td["area"], 3),
            }
            for dt, td in sorted(l_info["types"].items())
        }
        by_layer.append({
            "layer": l_info["layer"],
            "entity_count": l_info["entity_count"],
            "total_length": round(l_info["total_length"], 3),
            "closed_area": round(l_info["closed_area"], 3),
            "types": types_clean,
        })

    c_dict = content or {}
    g_dict = geom or {}
    ring_summary = g_dict.get("ring_block_counts")

    return {
        "blocks": {
            "total_inserts": len(insert_items),
            "unique_blocks": len(by_block),
            "by_block": by_block,
            "items": insert_items,
        },
        "layers": {
            "total_layers": len(by_layer),
            "by_layer": by_layer,
        },
        "by_layer": by_layer,
        "summary": {
            "total_visible_entities": vis_entities,
            "total_unique_blocks": len(by_block),
            "total_inserts": len(insert_items),
            "total_linear_length": round(total_length, 3),
            "total_closed_area": round(total_area, 3),
            "tables_count": len(c_dict.get("tables", [])),
            "ring_holes_summary": ring_summary,
            "layer_filter": layer_filter,
            "region_bbox": list(norm_region) if norm_region is not None else None,
        },
    }


def export_stats_csv(
    stats_dict: dict[str, Any],
    out_dir: str | Path,
    prefix: str = "stats",
) -> dict[str, str]:
    """Export block and layer statistics to UTF-8-SIG CSV files suitable for Excel."""
    dest_dir = Path(out_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)
    blocks_path = dest_dir / f"{prefix}_blocks.csv"
    layers_path = dest_dir / f"{prefix}_layers.csv"

    by_block = stats_dict.get("blocks", {}).get("by_block", [])
    with open(blocks_path, "w", encoding="utf-8-sig", newline="") as fb:
        writer = csv.DictWriter(
            fb,
            fieldnames=["block", "count", "layers", "dynamic_count", "sample_attribs"],
        )
        writer.writeheader()
        for row in by_block:
            writer.writerow({
                "block": row.get("block", ""),
                "count": row.get("count", 0),
                "layers": ";".join(row.get("layers", [])),
                "dynamic_count": row.get("dynamic_count", 0),
                "sample_attribs": json.dumps(row.get("sample_attribs", []), ensure_ascii=False),
            })

    by_layer = stats_dict.get("by_layer") or stats_dict.get("layers", {}).get("by_layer", [])
    with open(layers_path, "w", encoding="utf-8-sig", newline="") as fl:
        writer = csv.DictWriter(
            fl,
            fieldnames=["layer", "entity_count", "total_length", "closed_area", "types"],
        )
        writer.writeheader()
        for row in by_layer:
            writer.writerow({
                "layer": row.get("layer", ""),
                "entity_count": row.get("entity_count", 0),
                "total_length": row.get("total_length", 0.0),
                "closed_area": row.get("closed_area", 0.0),
                "types": json.dumps(row.get("types", {}), ensure_ascii=False),
            })

    return {
        "blocks_csv": str(blocks_path),
        "layers_csv": str(layers_path),
    }
