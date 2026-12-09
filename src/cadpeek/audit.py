# -*- coding: utf-8 -*-
"""
cadpeek.audit — Lightweight CAD engineering audit & topology engine:
dimension override/scale auditing, leader->entity semantic graph (STRtree + NetworkX),
and closed-loop stitching + area cross-checking.
"""

from __future__ import annotations

import math
import re
from statistics import median
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from ezdxf.math import Matrix44
    from shapely import LineString, Polygon, STRtree

from .geometry import (
    compute_block_local_bboxes,
    entity_bbox_2d,
    entity_visible,
    ocs_pt_2d,
    rot_pt,
    silent_virtual_entities,
)
from .text import decode_cad_text

_COMMON_SCALES: tuple[float, ...] = (
    0.001, 0.01, 0.1, 0.5, 1.0, 2.0, 5.0, 10.0,
    20.0, 25.0, 50.0, 100.0, 200.0, 500.0, 1000.0,
)
_UNIT_SCALES: tuple[float, ...] = (1.0, 1e-4, 1e-6)
_ANGULAR_DIMTYPES: frozenset[int] = frozenset({2, 5})
_TARGET_TYPES: frozenset[str] = frozenset(
    {"INSERT", "CIRCLE", "ARC", "LWPOLYLINE", "POLYLINE", "LINE", "HATCH"}
)
_NON_NUMERIC_DIM_RE = re.compile(
    r"^(?:NTS|N\.T\.S\.?|示意|见表\S*|详图\S*|均分|EQ\.?|TYP\.?|按图\S*|待定)$",
    re.IGNORECASE,
)
_AREA_CLAIM_RE = re.compile(
    r"([0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?)\s*(?:m\^?2|m²|㎡|平方米)",
    re.IGNORECASE,
)
_AREA_HEADER_RE = re.compile(r"(?:面积|断面|㎡|m²|m\^?2|平方米)", re.IGNORECASE)
_PURE_NUM_RE = re.compile(r"^\s*([0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?)\s*$")
_BORDER_LAYER_RE = re.compile(r"(?:border|frame|title|tk|tukuang|图框)", re.IGNORECASE)


def _parse_dim_numeric(shown: str) -> float | None:
    """Parse displayed CAD dimension text into a numeric magnitude, or None for pure annotations."""
    s = (shown or "").strip()
    if not s or _NON_NUMERIC_DIM_RE.match(s):
        return None
    if not any(ch.isdigit() for ch in s):
        return None

    if "=" in s:
        s = s.rsplit("=", 1)[-1].strip()
    if "±" in s:
        s = s.split("±", 1)[0].strip()
    elif "%%p" in s.lower():
        s = re.split(r"%%p", s, maxsplit=1, flags=re.IGNORECASE)[0].strip()

    s = s.strip("()[]{}（） ")
    s = re.sub(r"^(?:%%[cCdD]|S?[ØΦφ]|[RLHWBD])\s*", "", s, flags=re.IGNORECASE)
    s = s.replace(",", "")
    m = re.match(r"^[+-]?(\d+(?:\.\d+)?)\s*(?:mm|cm|m|°|%%[dD])?$", s, re.IGNORECASE)
    if not m:
        m = re.match(r"^[+-]?(\d+(?:\.\d+)?)", s)
        if not m:
            return None
        tail = s[m.end():].strip()
        if tail and not re.match(r"^(?:mm|cm|m|°|%%[dD])$", tail, re.IGNORECASE):
            return None
    val = float(m.group(1))
    return val if val > 0.0 else None


def _snap_to_common_scale(ratio: float, tol_ratio: float) -> float:
    best = min(_COMMON_SCALES, key=lambda s: abs(ratio - s) / s)
    if abs(ratio - best) / best <= tol_ratio:
        return best
    return round(ratio, 4)


def _cluster_ratios(ratios: list[float], tol_ratio: float) -> list[dict[str, Any]]:
    """Group dimension scale ratios into relative-tolerance clusters."""
    if not ratios:
        return []
    clusters: list[list[float]] = []
    for r in sorted(ratios):
        placed = False
        for grp in clusters:
            center = median(grp)
            if abs(r - center) / max(center, 1e-9) <= tol_ratio:
                grp.append(r)
                placed = True
                break
        if not placed:
            clusters.append([r])

    out: list[dict[str, Any]] = []
    for grp in clusters:
        med = median(grp)
        out.append({
            "scale": _snap_to_common_scale(med, tol_ratio),
            "count": len(grp),
            "raw_median": round(med, 4),
        })
    out.sort(key=lambda c: (-c["count"], abs(c["scale"] - 1.0)))
    return out


def _extract_dim_record(doc, e, ly: str, rot_mat: Matrix44 | None) -> dict[str, Any] | None:
    ov = decode_cad_text(getattr(e.dxf, "text", "").strip())
    dimtype = int(getattr(e, "dimtype", getattr(e.dxf, "dimtype", 0) & 7))
    try:
        meas = e.get_measurement()
        meas_val = float(meas) if isinstance(meas, (int, float)) else None
    except Exception:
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

    shown = shown or (
        ov if (ov and ov != "<>") else (str(round(meas_val, 3)) if meas_val is not None else "")
    )
    if not shown:
        return None

    tm = getattr(e.dxf, "text_midpoint", None)
    if tm is not None:
        rx, ry = rot_pt(float(tm.x), float(tm.y), rot_mat)
    else:
        rx, ry = 0.0, 0.0

    is_override = bool(ov and "<>" not in ov)
    shown_val = _parse_dim_numeric(shown)
    return {
        "handle": str(getattr(e.dxf, "handle", "") or ""),
        "x": round(rx, 2),
        "y": round(ry, 2),
        "layer": ly,
        "dimtype": dimtype,
        "shown": shown,
        "shown_val": shown_val,
        "override": ov,
        "is_manual_override": is_override,
        "measured_cad": round(meas_val, 4) if meas_val is not None else None,
    }


def _collect_visible_dims(doc, layout_obj, layer_states: dict, rot_mat: Matrix44 | None) -> list[dict[str, Any]]:
    records: list[dict[str, Any]] = []

    def visit(entities, depth: int) -> None:
        for e in entities:
            if not entity_visible(e, layer_states):
                continue
            t = e.dxftype()
            ly = getattr(e.dxf, "layer", "0")
            if t == "DIMENSION":
                rec = _extract_dim_record(doc, e, ly, rot_mat)
                if rec is not None:
                    records.append(rec)
            elif t == "INSERT" and depth < 2:
                blk = doc.blocks.get(e.dxf.name)
                if blk and any(be.dxftype() in ("DIMENSION", "INSERT") for be in blk):
                    visit(silent_virtual_entities(e), depth + 1)

    visit(layout_obj, 0)
    return records


def audit_dimensions(
    doc,
    layout_obj,
    layer_states: dict,
    rot_mat: Matrix44 | None = None,
    *,
    tol_ratio: float = 0.05,
) -> dict[str, Any]:
    """Audit visible DIMENSION entities for manual overrides, scale mismatches, and stale geometry text."""
    records = _collect_visible_dims(doc, layout_obj, layer_states, rot_mat)
    linear_valid = [
        r for r in records
        if r["dimtype"] not in _ANGULAR_DIMTYPES
        and r["measured_cad"] is not None
        and r["measured_cad"] > 1e-6
        and r["shown_val"] is not None
    ]
    for r in linear_valid:
        r["ratio"] = r["shown_val"] / r["measured_cad"]

    anchor_ratios = [r["ratio"] for r in linear_valid if not r["is_manual_override"]]
    if anchor_ratios:
        anchor_clusters = _cluster_ratios(anchor_ratios, tol_ratio)
        inferred_scale = anchor_clusters[0]["scale"]
    else:
        all_clusters = _cluster_ratios([r["ratio"] for r in linear_valid], tol_ratio)
        if all_clusters and all_clusters[0]["count"] >= 2:
            inferred_scale = all_clusters[0]["scale"]
        else:
            inferred_scale = 1.0

    all_clusters = _cluster_ratios([r["ratio"] for r in linear_valid], tol_ratio)
    scale_clusters: list[dict[str, Any]] = []
    valid_scales: list[float] = [inferred_scale]
    seen_primary = False
    for cl in all_clusters:
        is_primary = abs(cl["scale"] - inferred_scale) / max(inferred_scale, 1e-9) <= tol_ratio
        if is_primary:
            seen_primary = True
        if is_primary or cl["count"] >= 3:
            scale_clusters.append({
                "scale": cl["scale"],
                "count": cl["count"],
                "is_primary": is_primary,
            })
            if cl["scale"] not in valid_scales:
                valid_scales.append(cl["scale"])
    if not seen_primary and linear_valid:
        scale_clusters.insert(0, {"scale": inferred_scale, "count": 0, "is_primary": True})

    suspects: list[dict[str, Any]] = []
    manual_override_count = 0
    for r in records:
        if r["is_manual_override"]:
            manual_override_count += 1
        sv, mv = r["shown_val"], r["measured_cad"]
        if sv is None or mv is None or mv <= 1e-6:
            continue

        if r["dimtype"] in _ANGULAR_DIMTYPES:
            # Angular dims are 1:1 angle values (skip length scale factor check).
            if not r["is_manual_override"]:
                continue
            cand_expected = [mv]
            if mv <= 2.0 * math.pi + 1e-6:
                cand_expected.append(math.degrees(mv))
            expected_val = min(cand_expected, key=lambda v: abs(sv - v))
            best_scale = 1.0
        else:
            best_scale = min(
                valid_scales,
                key=lambda s: abs(sv - mv * s) / max(mv * s, 1e-9),
            )
            expected_val = mv * best_scale

        dev_pct = abs(sv - expected_val) / max(expected_val, 1e-9) * 100.0
        severity: str | None = None
        if r["is_manual_override"] and dev_pct > tol_ratio * 100.0:
            severity = "high"
        elif not r["is_manual_override"] and dev_pct > max(0.15, tol_ratio) * 100.0:
            severity = "medium"

        if severity is not None:
            suspects.append({
                "handle": r["handle"],
                "x": r["x"],
                "y": r["y"],
                "layer": r["layer"],
                "dimtype": r["dimtype"],
                "shown": r["shown"],
                "shown_val": sv,
                "override": r["override"],
                "is_manual_override": r["is_manual_override"],
                "measured_cad": mv,
                "expected_val": round(expected_val, 3),
                "scale_used": best_scale,
                "deviation_pct": round(dev_pct, 2),
                "severity": severity,
            })

    return {
        "inferred_scale": inferred_scale,
        "scale_clusters": scale_clusters,
        "checked_count": len(records),
        "manual_override_count": manual_override_count,
        "suspect_count": len(suspects),
        "suspects": suspects,
    }


def _entity_to_shapely(
    doc,
    e,
    rot_mat: Matrix44 | None,
    blk_cache: dict[str, tuple[float, float, float, float]],
):
    """Build a 2D Shapely geometry in rotated WCS for supported target entity types."""
    from ezdxf import path as ezpath
    from shapely import LineString, Point, Polygon, box

    t = e.dxftype()
    if t == "INSERT":
        eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=blk_cache)
        if eb is None:
            return None
        x0, y0, x1, y1 = eb
        if abs(x1 - x0) < 1e-6 and abs(y1 - y0) < 1e-6:
            return Point(x0, y0)
        return box(x0, y0, x1, y1)

    if t == "CIRCLE":
        cx, cy = rot_pt(*ocs_pt_2d(e, float(e.dxf.center.x), float(e.dxf.center.y)), rot_mat)
        r = abs(float(e.dxf.radius))
        return Point(cx, cy).buffer(max(r, 1e-6))

    if t == "LINE":
        p0 = rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat)
        p1 = rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat)
        return LineString([p0, p1])

    if t in ("ARC", "LWPOLYLINE", "POLYLINE"):
        try:
            pts = [rot_pt(float(p.x), float(p.y), rot_mat) for p in ezpath.make_path(e).flattening(0.5)]
        except Exception:
            pts = []
        if len(pts) < 2:
            return None
        if t != "ARC" and (getattr(e, "closed", False) or getattr(e, "is_closed", False)) and len(pts) >= 3:
            poly = Polygon(pts).buffer(0)
            if not poly.is_empty:
                return poly
        return LineString(pts)

    if t == "HATCH":
        eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc)
        if eb is None:
            return None
        return box(*eb)
    return None


def _extract_leader_paths(
    e,
    rot_mat: Matrix44 | None,
) -> list[tuple[tuple[float, float], tuple[float, float], str]]:
    """Return list of (tip_xy, tail_xy, embedded_text) for LEADER or MULTILEADER."""
    t = e.dxftype()
    if t == "LEADER":
        verts = [rot_pt(*ocs_pt_2d(e, float(v[0]), float(v[1])), rot_mat) for v in getattr(e, "vertices", ()) or ()]
        if len(verts) < 2:
            return []
        return [(verts[0], verts[-1], "")]

    if t == "MULTILEADER":
        ctx = getattr(e, "context", None)
        mc = getattr(ctx, "mtext", None) if ctx is not None else None
        mtext_str = ""
        if mc is not None and getattr(mc, "default_content", ""):
            mtext_str = re.sub(r"\s+", " ", decode_cad_text(mc.default_content)).strip()

        paths: list[tuple[tuple[float, float], tuple[float, float], str]] = []
        for leader in getattr(ctx, "leaders", ()) or ():
            for line in getattr(leader, "lines", ()) or ():
                verts = [rot_pt(float(v[0]), float(v[1]), rot_mat) for v in getattr(line, "vertices", ()) or ()]
                if len(verts) >= 2:
                    paths.append((verts[0], verts[-1], mtext_str))
        if paths:
            return paths

        # Fallback via virtual_entities when context.leaders is empty
        fallback_pts: list[tuple[float, float]] = []
        for ve in silent_virtual_entities(e):
            vt = ve.dxftype()
            if vt == "LINE":
                fallback_pts.append(rot_pt(float(ve.dxf.start.x), float(ve.dxf.start.y), rot_mat))
                fallback_pts.append(rot_pt(float(ve.dxf.end.x), float(ve.dxf.end.y), rot_mat))
            elif vt == "LWPOLYLINE":
                for p in ve.get_points():
                    fallback_pts.append(rot_pt(float(p[0]), float(p[1]), rot_mat))
        if len(fallback_pts) >= 2:
            return [(fallback_pts[0], fallback_pts[-1], mtext_str)]
    return []


def _resolve_leader_text(
    doc,
    e,
    embedded_text: str,
    tail_xy: tuple[float, float],
    text_items: list[dict[str, Any]],
    text_tree: STRtree | None,
    max_text_dist: float,
) -> str:
    if embedded_text:
        return embedded_text
    ann_handle = getattr(e.dxf, "annotation_handle", None) if e is not None else None
    if ann_handle and ann_handle in doc.entitydb:
        ann = doc.entitydb[ann_handle]
        at = ann.dxftype()
        if at == "MTEXT":
            txt = re.sub(r"\s+", " ", decode_cad_text(ann.plain_text())).strip()
            if txt:
                return txt
        elif at == "TEXT":
            txt = decode_cad_text(getattr(ann.dxf, "text", "")).strip()
            if txt:
                return txt

    if text_tree is None or not text_items:
        return ""
    from shapely import Point

    tail_pt = Point(tail_xy[0], tail_xy[1])
    cand_idxs = text_tree.query(tail_pt.buffer(max_text_dist))
    if len(cand_idxs) == 0:
        return ""
    best_idx = min(
        cand_idxs,
        key=lambda idx: math.hypot(text_items[idx]["x"] - tail_xy[0], text_items[idx]["y"] - tail_xy[1]),
    )
    return text_items[int(best_idx)]["text"]


def build_semantic_graph(
    doc,
    layout_obj,
    layer_states: dict,
    texts: list[dict[str, Any]],
    rot_mat: Matrix44 | None = None,
    *,
    search_radius: float | None = None,
) -> dict[str, Any]:
    """Bind LEADER/MULTILEADER callouts (live or exploded hints) to nearest CAD targets via STRtree."""
    import networkx as nx
    from shapely import Point, STRtree

    blk_cache = compute_block_local_bboxes(doc, layer_states=layer_states)
    targets: list[dict[str, Any]] = []
    minx, miny, maxx, maxy = math.inf, math.inf, -math.inf, -math.inf

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        t = e.dxftype()
        if t not in _TARGET_TYPES:
            continue
        handle = str(getattr(e.dxf, "handle", "") or "")
        if not handle:
            continue
        geom = _entity_to_shapely(doc, e, rot_mat, blk_cache)
        if geom is None or geom.is_empty:
            continue
        bx0, by0, bx1, by1 = geom.bounds
        minx, miny = min(minx, bx0), min(miny, by0)
        maxx, maxy = max(maxx, bx1), max(maxy, by1)
        targets.append({
            "handle": handle,
            "dxftype": t,
            "layer": getattr(e.dxf, "layer", "0"),
            "block_name": getattr(e.dxf, "name", "") if t == "INSERT" else "",
            "geom": geom,
        })

    span = max(maxx - minx, maxy - miny, 0.0) if targets else 0.0
    eff_radius = float(search_radius) if search_radius is not None else max(15.0, span * 0.02)

    target_tree = STRtree([tgt["geom"] for tgt in targets]) if targets else None
    text_pts = [Point(float(t["x"]), float(t["y"])) for t in texts]
    text_tree = STRtree(text_pts) if text_pts else None

    graph = nx.DiGraph()
    leader_bindings: list[dict[str, Any]] = []
    max_text_dist = max(eff_radius * 2.5, 60.0)

    def _bind_leader_path(
        l_handle: str,
        lt: str,
        l_layer: str,
        tip_xy: tuple[float, float],
        label_text: str,
        skip_handles: set[str],
    ) -> None:
        if target_tree is None:
            return
        tip_pt = Point(tip_xy[0], tip_xy[1])
        cand_idxs = target_tree.query(tip_pt.buffer(eff_radius))

        best_tgt: dict[str, Any] | None = None
        best_dist = math.inf
        best_key = (math.inf, math.inf)
        for idx in cand_idxs:
            tgt = targets[int(idx)]
            if tgt["handle"] in skip_handles:
                continue
            dist = float(tgt["geom"].distance(tip_pt))
            if dist <= eff_radius + 1e-6:
                key = (round(dist, 6), float(tgt["geom"].area))
                if key < best_key:
                    best_key = key
                    best_dist = dist
                    best_tgt = tgt

        if best_tgt is None:
            return

        graph.add_node(
            l_handle,
            kind="leader",
            dxftype=lt,
            layer=l_layer,
            text=label_text,
        )
        graph.add_node(
            best_tgt["handle"],
            kind="entity",
            dxftype=best_tgt["dxftype"],
            layer=best_tgt["layer"],
            block_name=best_tgt["block_name"],
        )
        graph.add_edge(
            l_handle,
            best_tgt["handle"],
            relation="points_to",
            distance=round(best_dist, 3),
            text=label_text,
        )

        # Attach nearby component text labels around target
        if text_tree is not None:
            for tidx in text_tree.query(best_tgt["geom"].buffer(eff_radius)):
                t_item = texts[int(tidx)]
                if t_item["text"] == label_text:
                    continue
                tnode = f"text:{int(tidx)}"
                graph.add_node(tnode, kind="label", text=t_item["text"], layer=t_item["layer"])
                graph.add_edge(tnode, best_tgt["handle"], relation="nearby_label")

        leader_bindings.append({
            "handle": l_handle,
            "type": lt,
            "text": label_text,
            "tip_xy": [round(tip_xy[0], 2), round(tip_xy[1], 2)],
            "target_handle": best_tgt["handle"],
            "target_type": best_tgt["dxftype"],
            "target_layer": best_tgt["layer"],
            "target_block": best_tgt["block_name"],
            "distance": round(best_dist, 3),
        })

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        lt = e.dxftype()
        if lt not in ("LEADER", "MULTILEADER"):
            continue
        l_handle = str(getattr(e.dxf, "handle", "") or "")
        if not l_handle:
            continue
        ann_handle = str(getattr(e.dxf, "annotation_handle", "") or "")
        l_layer = getattr(e.dxf, "layer", "0")

        for tip_xy, tail_xy, embedded in _extract_leader_paths(e, rot_mat):
            label_text = _resolve_leader_text(
                doc, e, embedded, tail_xy, texts, text_tree, max_text_dist
            )
            _bind_leader_path(l_handle, lt, l_layer, tip_xy, label_text, {l_handle, ann_handle})

    hints = getattr(doc, "_cadpeek_mleader_hints", {}).get(getattr(layout_obj, "name", ""), [])
    for idx, hint in enumerate(hints):
        if hint.get("invisible"):
            continue
        l_layer = str(hint.get("layer", "0") or "0")
        st = layer_states.get(l_layer)
        if st is not None and not st["visible"]:
            continue
        l_handle = str(hint.get("handle") or f"mleader_hint:{idx}")
        skip_handles = {l_handle, *(str(h) for h in hint.get("exploded_handles") or () if h)}
        raw_paths = hint.get("paths") or ([hint["vertices"]] if len(hint.get("vertices", ())) >= 2 else [])
        embedded = str(hint.get("decoded_text") or "").strip()
        for raw_path in raw_paths:
            if len(raw_path) < 2:
                continue
            pts = [rot_pt(float(p[0]), float(p[1]), rot_mat) for p in raw_path]
            tip_xy, tail_xy = pts[0], pts[-1]
            label_text = _resolve_leader_text(
                doc, None, embedded, tail_xy, texts, text_tree, max_text_dist
            )
            _bind_leader_path(l_handle, "MULTILEADER", l_layer, tip_xy, label_text, skip_handles)

    n_nodes = graph.number_of_nodes()
    return {
        "graph_stats": {
            "nodes": n_nodes,
            "edges": graph.number_of_edges(),
            "connected_components": nx.number_weakly_connected_components(graph) if n_nodes > 0 else 0,
        },
        "leader_bindings": leader_bindings,
    }


def _layer_matches(layer_name: str, layer_filter: str | None) -> bool:
    if layer_filter is None:
        return True
    return layer_name.lower() == layer_filter.lower()


def _poly_iou(a: Polygon, b: Polygon) -> float:
    if not a.intersects(b):
        return 0.0
    inter = a.intersection(b).area
    if inter <= 0.0:
        return 0.0
    return inter / max(a.area + b.area - inter, 1e-9)


def _stitch_open_entities(
    open_entities: list[Any],
    open_segments: list[LineString],
    rot_mat: Matrix44 | None,
    gap_tol: float,
) -> list[Polygon]:
    """Stitch open segments using STRtree-localized shapely.snap + polygonize and edgesmith/edgeminer."""
    from ezdxf import edgeminer, edgesmith
    from shapely import Polygon, STRtree, polygonize, snap, unary_union

    faces: list[Polygon] = []

    if open_segments:
        seg_tree = STRtree(open_segments)
        snapped: list[LineString] = []
        for idx, seg in enumerate(open_segments):
            nbr_idxs = [int(j) for j in seg_tree.query(seg.buffer(gap_tol)) if int(j) != idx]
            if nbr_idxs:
                nbr_union = unary_union([open_segments[j] for j in nbr_idxs])
                snapped.append(snap(seg, nbr_union, gap_tol))
            else:
                snapped.append(seg)
        gc = polygonize([unary_union(snapped)])
        for g in gc.geoms:
            if isinstance(g, Polygon) and g.is_valid and g.area > 1.0:
                faces.append(g)

    if rot_mat is None and 0 < len(open_entities) <= 300:
        try:
            edges = list(edgesmith.edges_from_entities_2d(open_entities, gap_tol=gap_tol))
            if edges:
                dep = edgeminer.Deposit(edges, gap_tol=gap_tol)
                for chain in edgeminer.find_all_loops(dep, timeout=1.5):
                    pts = [(float(p.x), float(p.y)) for p in edgesmith.path2d_from_chain(chain).flattening(0.5)]
                    if len(pts) < 3:
                        continue
                    poly = Polygon(pts).buffer(0)
                    if not isinstance(poly, Polygon) or poly.area <= 1.0:
                        continue
                    if not any(_poly_iou(poly, f) > 0.8 or (poly.contains(f) and len(faces) > 0) for f in faces):
                        faces.append(poly)
        except Exception:
            pass

    return faces


def _is_sheet_border(
    poly: Polygon,
    layer: str,
    total_extent_area: float,
    all_polys: list[Polygon],
) -> bool:
    if total_extent_area <= 0.0 or poly.area < 0.75 * total_extent_area:
        return False
    bx0, by0, bx1, by1 = poly.bounds
    bbox_area = max((bx1 - bx0) * (by1 - by0), 1e-9)
    is_rect_like = (poly.area / bbox_area) >= 0.92
    if not is_rect_like:
        return False
    if _BORDER_LAYER_RE.search(layer):
        return True
    # Reject when it encloses at least one smaller loop
    for other in all_polys:
        if other is poly:
            continue
        if other.area < 0.75 * poly.area and poly.buffer(1.0).contains(other.representative_point()):
            return True
    return False


def _extract_table_area_claims(tables: list[dict[str, Any]] | None) -> list[dict[str, Any]]:
    """Extract m² area claims from table rows, including column-header unit inheritance."""
    claims: list[dict[str, Any]] = []
    seen: set[tuple[int, float, str]] = set()
    for t_idx, tb in enumerate(tables or ()):
        grid = tb.get("grid")
        rows_raw = tb.get("rows") or []
        parsed_rows: list[list[str]] = []
        if isinstance(grid, list) and grid:
            parsed_rows = [[str(c or "").strip() for c in r] for r in grid if isinstance(r, list)]
        else:
            for r in rows_raw:
                if isinstance(r, str):
                    parsed_rows.append([c.strip() for c in re.split(r"\s*\|\s*", r)])
                elif isinstance(r, list):
                    parsed_rows.append([str(c or "").strip() for c in r])

        # 1) Inline "<num> m²" anywhere in a row
        for row_cells in parsed_rows:
            row_str = "  |  ".join(c for c in row_cells if c)
            for m in _AREA_CLAIM_RE.finditer(row_str):
                val = float(m.group(1).replace(",", ""))
                key = (t_idx, round(val, 4), row_str[:48])
                if val > 0.0 and key not in seen:
                    seen.add(key)
                    claims.append({"claimed_m2": val, "label": row_str, "row_str": row_str, "table_idx": t_idx})

        # 2) Column-header unit inheritance (e.g. row0="开挖断面 (㎡)", row1="47.336")
        area_cols: dict[int, str] = {}
        for r_idx, row_cells in enumerate(parsed_rows):
            for c_idx, cell in enumerate(row_cells):
                if _AREA_HEADER_RE.search(cell) and not _PURE_NUM_RE.match(cell):
                    if any(u in cell.lower() for u in ("m2", "m²", "㎡", "平方米", "m^2")) or "面积" in cell or "断面" in cell:
                        area_cols[c_idx] = cell
            if not area_cols:
                continue
            row_str = "  |  ".join(c for c in row_cells if c)
            for c_idx, hdr in list(area_cols.items()):
                if c_idx >= len(row_cells):
                    continue
                m = _PURE_NUM_RE.match(row_cells[c_idx])
                if m:
                    val = float(m.group(1).replace(",", ""))
                    lbl = f"{hdr}: {row_cells[c_idx]}"
                    key = (t_idx, round(val, 4), hdr[:24])
                    if val > 0.0 and key not in seen:
                        seen.add(key)
                        claims.append({"claimed_m2": val, "label": lbl, "row_str": row_str, "table_idx": t_idx})
    return claims


def _evaluate_area_claim(
    loop_id: int,
    source: str,
    label_text: str,
    claimed_m2: float,
    area_cad: float,
    tol_ratio: float = 0.05,
    extra_scales: tuple[float, ...] = (),
) -> dict[str, Any]:
    scales = tuple(dict.fromkeys([*_UNIT_SCALES, *(s for s in extra_scales if s > 0.0)]))
    best_scale = min(
        scales,
        key=lambda s: abs(area_cad * s - claimed_m2) / max(claimed_m2, 1e-9),
    )
    computed_m2 = area_cad * best_scale
    dev_pct = abs(computed_m2 - claimed_m2) / max(claimed_m2, 1e-9) * 100.0
    is_match = dev_pct <= tol_ratio * 100.0
    return {
        "loop_id": loop_id,
        "source": source,
        "label": label_text,
        "claimed_m2": round(claimed_m2, 3),
        "area_cad": round(area_cad, 3),
        "unit_scale": best_scale,
        "computed_m2": round(computed_m2, 3),
        "deviation_pct": round(dev_pct, 2),
        "match": is_match,
        "status": "match" if is_match else "mismatch",
    }


def extract_closed_loops_and_cross_check(
    doc,
    layout_obj,
    layer_states: dict,
    texts: list[dict[str, Any]],
    tables: list[dict[str, Any]],
    rot_mat: Matrix44 | None = None,
    *,
    gap_tol: float = 0.5,
    layer_filter: str | None = None,
    max_segments: int = 8000,
    inferred_scale: float | None = None,
) -> dict[str, Any]:
    """Extract closed loops (polylines + stitched open segments) and cross-check m² areas against labels/tables."""
    from ezdxf import path as ezpath
    from shapely import LineString, Point, Polygon, STRtree, box

    blk_cache = compute_block_local_bboxes(doc, layer_states=layer_states)
    tx0, ty0, tx1, ty1 = math.inf, math.inf, -math.inf, -math.inf

    closed_candidates: list[dict[str, Any]] = []
    open_entities: list[Any] = []
    open_segments: list[LineString] = []
    open_layers: list[str] = []
    open_handles: list[str] = []
    truncated = False

    for e in layout_obj:
        if not entity_visible(e, layer_states):
            continue
        eb = entity_bbox_2d(e, rot_mat=rot_mat, doc=doc, block_bbox_cache=blk_cache)
        if eb is not None:
            tx0, ty0 = min(tx0, eb[0]), min(ty0, eb[1])
            tx1, ty1 = max(tx1, eb[2]), max(ty1, eb[3])

        ly = getattr(e.dxf, "layer", "0")
        if not _layer_matches(ly, layer_filter):
            continue
        t = e.dxftype()
        handle = str(getattr(e.dxf, "handle", "") or "")

        if t in ("LWPOLYLINE", "POLYLINE") and (getattr(e, "closed", False) or getattr(e, "is_closed", False)):
            try:
                pts = [rot_pt(float(p.x), float(p.y), rot_mat) for p in ezpath.make_path(e).flattening(0.5)]
            except Exception:
                pts = []
            if len(pts) >= 3:
                poly = Polygon(pts).buffer(0)
                if isinstance(poly, Polygon) and poly.area > 1.0:
                    closed_candidates.append({
                        "poly": poly,
                        "source": "closed_polyline",
                        "layer": ly,
                        "handles": [handle] if handle else [],
                    })
            continue

        if t in ("LINE", "ARC", "LWPOLYLINE", "POLYLINE"):
            if len(open_segments) >= max_segments:
                truncated = True
                continue
            if t == "LINE":
                p0 = rot_pt(float(e.dxf.start.x), float(e.dxf.start.y), rot_mat)
                p1 = rot_pt(float(e.dxf.end.x), float(e.dxf.end.y), rot_mat)
                if math.hypot(p1[0] - p0[0], p1[1] - p0[1]) > 1e-6:
                    open_entities.append(e)
                    open_segments.append(LineString([p0, p1]))
                    open_layers.append(ly)
                    if handle:
                        open_handles.append(handle)
            else:
                try:
                    pts = [rot_pt(float(p.x), float(p.y), rot_mat) for p in ezpath.make_path(e).flattening(0.5)]
                except Exception:
                    pts = []
                if len(pts) >= 2:
                    open_entities.append(e)
                    open_segments.append(LineString(pts))
                    open_layers.append(ly)
                    if handle:
                        open_handles.append(handle)

    total_extent_area = (tx1 - tx0) * (ty1 - ty0) if tx1 > tx0 and ty1 > ty0 else 0.0

    stitched_polys = _stitch_open_entities(open_entities, open_segments, rot_mat, gap_tol)
    seg_tree = STRtree(open_segments) if open_segments else None
    candidates = list(closed_candidates)
    for sp in stitched_polys:
        if any(_poly_iou(sp, c["poly"]) > 0.85 for c in candidates):
            continue
        ly_guess = open_layers[0] if open_layers else (layer_filter or "0")
        h_list: list[str] = []
        if seg_tree is not None:
            near_idxs = seg_tree.query(sp.exterior.buffer(max(gap_tol, 0.5)))
            if len(near_idxs) > 0:
                ly_guess = open_layers[int(near_idxs[0])]
                h_list = [open_handles[int(i)] for i in near_idxs if int(i) < len(open_handles)][:12]
        candidates.append({
            "poly": sp,
            "source": "stitched_segments",
            "layer": ly_guess,
            "handles": h_list,
        })

    all_polys = [c["poly"] for c in candidates]
    kept = [
        c for c in candidates
        if c["poly"].area > 1.0 and not _is_sheet_border(c["poly"], c["layer"], total_extent_area, all_polys)
    ]

    text_pts = [Point(float(t["x"]), float(t["y"])) for t in texts]
    text_tree = STRtree(text_pts) if text_pts else None

    extra_scales: tuple[float, ...] = ()
    if inferred_scale is not None and inferred_scale > 0.0:
        s_mm = (float(inferred_scale) / 1000.0) ** 2
        s_cm = (float(inferred_scale) / 100.0) ** 2
        extra_scales = tuple(s for s in (s_mm, s_cm) if 1e-9 < s <= 1e4)

    table_boxes = [
        box(float(tb["bbox"][0]), float(tb["bbox"][1]), float(tb["bbox"][2]), float(tb["bbox"][3]))
        for tb in (tables or ())
        if isinstance(tb.get("bbox"), (list, tuple)) and len(tb["bbox"]) == 4
    ]
    table_claims = _extract_table_area_claims(tables)
    matched_table_claim_idxs: set[int] = set()

    loops: list[dict[str, Any]] = []
    area_cross_checks: list[dict[str, Any]] = []

    for idx, item in enumerate(kept):
        poly: Polygon = item["poly"]
        enclosed_labels: list[str] = []
        if text_tree is not None:
            for tidx in text_tree.query(poly):
                ti = int(tidx)
                if poly.covers(text_pts[ti]):
                    enclosed_labels.append(texts[ti]["text"])

        area_cad = round(float(poly.area), 3)
        perim_cad = round(float(poly.length), 3)
        cx, cy = poly.centroid.x, poly.centroid.y
        inside_table = any(tbx.buffer(1.0).contains(poly.representative_point()) for tbx in table_boxes)
        loops.append({
            "loop_id": idx,
            "source": item["source"],
            "layer": item["layer"],
            "handles": item["handles"],
            "area_cad": area_cad,
            "perimeter_cad": perim_cad,
            "centroid": [round(cx, 2), round(cy, 2)],
            "bbox": [round(v, 2) for v in poly.bounds],
            "enclosed_labels": enclosed_labels,
            "inside_table": inside_table,
        })

        seen_claims: set[tuple[str, float]] = set()
        for lbl in enclosed_labels:
            for m in _AREA_CLAIM_RE.finditer(lbl):
                claimed = float(m.group(1).replace(",", ""))
                if claimed > 0.0 and ("label", claimed) not in seen_claims:
                    seen_claims.add(("label", claimed))
                    area_cross_checks.append(
                        _evaluate_area_claim(idx, "label", lbl, claimed, area_cad, extra_scales=extra_scales)
                    )

        # Cross-check table claims referencing any enclosed label of this loop (never match a table's own cell box!)
        if not inside_table:
            for c_idx, claim in enumerate(table_claims):
                row_str = claim["row_str"]
                if not any(lbl in row_str for lbl in enclosed_labels if len(lbl) >= 2):
                    continue
                claimed = claim["claimed_m2"]
                if ("table", claimed) not in seen_claims:
                    seen_claims.add(("table", claimed))
                    matched_table_claim_idxs.add(c_idx)
                    area_cross_checks.append(
                        _evaluate_area_claim(idx, "table", claim["label"], claimed, area_cad, extra_scales=extra_scales)
                    )

    # For unmatched table area claims (e.g. column-header "开挖断面(㎡): 47.336" whose section loop lacks the header string),
    # cross-check against the best non-table geometric loop candidate.
    non_table_loops = [lp for lp in loops if not lp.get("inside_table") and lp["area_cad"] > 1.0]
    if non_table_loops and table_claims:
        for c_idx, claim in enumerate(table_claims):
            if c_idx in matched_table_claim_idxs:
                continue
            best_ev: dict[str, Any] | None = None
            for lp in non_table_loops:
                ev = _evaluate_area_claim(
                    lp["loop_id"], "table_header", claim["label"], claim["claimed_m2"], lp["area_cad"],
                    extra_scales=extra_scales,
                )
                if best_ev is None or ev["deviation_pct"] < best_ev["deviation_pct"]:
                    best_ev = ev
            if best_ev is not None:
                area_cross_checks.append(best_ev)

    mismatch_count = sum(1 for c in area_cross_checks if not c["match"])
    return {
        "loop_count": len(loops),
        "loops": loops,
        "area_cross_checks": area_cross_checks,
        "mismatch_count": mismatch_count,
        "truncated": truncated,
    }


def audit_cad(
    doc,
    layout_obj,
    layer_states: dict,
    texts: list[dict[str, Any]],
    dims: list[dict[str, Any]],
    tables: list[dict[str, Any]],
    rot_mat: Matrix44 | None = None,
    **opts: Any,
) -> dict[str, Any]:
    """Run all Phase 3 audit engines (dimensions, semantic graph, closed loops & area cross-check)."""
    import time
    from .telemetry import trace_stage

    _ = dims
    with trace_stage("audit.pipeline", layout=layout_obj.name) as tf:
        t0 = time.perf_counter()
        dim_res = audit_dimensions(
            doc,
            layout_obj,
            layer_states,
            rot_mat=rot_mat,
            tol_ratio=float(opts.get("tol_ratio", 0.05)),
        )
        tf["dim_ms"] = round((time.perf_counter() - t0) * 1000.0, 1)
        tf["dim_checked"] = dim_res.get("checked_count", 0)
        tf["dim_suspects"] = dim_res.get("suspect_count", 0)
        tf["inferred_scale"] = dim_res.get("inferred_scale")

        t1 = time.perf_counter()
        sem_res = build_semantic_graph(
            doc,
            layout_obj,
            layer_states,
            texts,
            rot_mat=rot_mat,
            search_radius=opts.get("search_radius"),
        )
        tf["graph_ms"] = round((time.perf_counter() - t1) * 1000.0, 1)
        tf["graph_nodes"] = (sem_res.get("graph_stats") or {}).get("nodes", 0)
        tf["graph_edges"] = (sem_res.get("graph_stats") or {}).get("edges", 0)
        tf["leader_bindings"] = len(sem_res.get("leader_bindings") or [])

        t2 = time.perf_counter()
        loop_res = extract_closed_loops_and_cross_check(
            doc,
            layout_obj,
            layer_states,
            texts,
            tables,
            rot_mat=rot_mat,
            gap_tol=float(opts.get("gap_tol", 0.5)),
            layer_filter=opts.get("layer_filter"),
            max_segments=int(opts.get("max_segments", 8000)),
            inferred_scale=dim_res.get("inferred_scale"),
        )
        tf["loops_ms"] = round((time.perf_counter() - t2) * 1000.0, 1)
        tf["loops"] = len(loop_res.get("loops") or [])
        tf["area_checks"] = len(loop_res.get("area_cross_checks") or [])
        tf["loops_truncated"] = bool(loop_res.get("truncated", False))

        return {
            "dimensions": dim_res,
            "semantic_graph": sem_res,
            "closed_loops": loop_res,
        }
