"""Deterministic DXF checks used to grade create / edit tasks of the agent A/B (eval-only, never shipped).

The truth for these tasks comes from construction (the prompt fixes every number), not from this
project's CLI, so a grader here never asks maiyulao-cad to judge its own output: it reads the
agent's output drawing with ezdxf and compares geometry against the numbers in the task.

A check is a dict with a ``type`` key; ``run_checks(path, checks)`` returns (ok, failures).
"""
from __future__ import annotations

import math
from pathlib import Path

import ezdxf


def _match_points(found: list[tuple[float, float]], expected: list[list[float]], tol: float) -> bool:
    """True when ``found`` and ``expected`` are the same multiset of points within ``tol``."""
    if len(found) != len(expected):
        return False
    left = list(found)
    for ex in expected:
        hit = next((i for i, p in enumerate(left) if math.dist(p, ex) <= tol), None)
        if hit is None:
            return False
        left.pop(hit)
    return True


def _match_numbers(found: list[float], expected: list[float], tol: float) -> bool:
    return len(found) == len(expected) and all(abs(a - b) <= tol for a, b in zip(sorted(found), sorted(expected)))


def _closed_polys(msp, layer: str) -> list[list[tuple[float, float]]]:
    polys = []
    for e in msp.query(f'LWPOLYLINE[layer=="{layer}"]'):
        pts = [(p[0], p[1]) for p in e.get_points("xy")]
        if e.closed or (len(pts) > 2 and math.dist(pts[0], pts[-1]) < 1e-9):
            polys.append(pts[:-1] if math.dist(pts[0], pts[-1]) < 1e-9 else pts)
    for e in msp.query(f'POLYLINE[layer=="{layer}"]'):
        if e.is_closed:
            polys.append([(v.dxf.location.x, v.dxf.location.y) for v in e.vertices])
    return polys


def _area(pts: list[tuple[float, float]]) -> float:
    return abs(sum(x1 * y2 - x2 * y1 for (x1, y1), (x2, y2) in zip(pts, pts[1:] + pts[:1]))) / 2.0


def _bbox(pts):
    xs, ys = [p[0] for p in pts], [p[1] for p in pts]
    return min(xs), min(ys), max(xs), max(ys)


def check_circles(msp, c: dict) -> str | None:
    circles = list(msp.query(f'CIRCLE[layer=="{c["layer"]}"]'))
    tol = c.get("tol", 0.01)
    if "count" in c and len(circles) != c["count"]:
        return f"circles[{c['layer']}]: count {len(circles)} != {c['count']}"
    if "radius" in c and any(abs(e.dxf.radius - c["radius"]) > tol for e in circles):
        return f"circles[{c['layer']}]: radius != {c['radius']}"
    if "centers" in c and not _match_points([(e.dxf.center.x, e.dxf.center.y) for e in circles], c["centers"], tol):
        return f"circles[{c['layer']}]: centers differ"
    return None


def check_closed_polylines(msp, c: dict) -> str | None:
    polys = _closed_polys(msp, c["layer"])
    tol = c.get("tol", 0.5)
    if "count" in c and len(polys) != c["count"]:
        return f"closed_polylines[{c['layer']}]: count {len(polys)} != {c['count']}"
    if "areas" in c and not _match_numbers([_area(p) for p in polys], c["areas"], c.get("area_tol", tol * 1000)):
        return f"closed_polylines[{c['layer']}]: areas {sorted(round(_area(p), 1) for p in polys)} != {sorted(c['areas'])}"
    if "size" in c:
        w, h = c["size"]
        for p in polys:
            x0, y0, x1, y1 = _bbox(p)
            if abs((x1 - x0) - w) > tol or abs((y1 - y0) - h) > tol:
                return f"closed_polylines[{c['layer']}]: bbox size {(x1 - x0, y1 - y0)} != {(w, h)}"
    if "centers" in c:
        centers = [((b[0] + b[2]) / 2, (b[1] + b[3]) / 2) for b in map(_bbox, polys)]
        if not _match_points(centers, c["centers"], tol):
            return f"closed_polylines[{c['layer']}]: bbox centers differ"
    if "bboxes" in c:
        found = [_bbox(p) for p in polys]
        for ex in c["bboxes"]:
            if not any(all(abs(a - b) <= tol for a, b in zip(f, ex)) for f in found):
                return f"closed_polylines[{c['layer']}]: missing bbox {ex}"
    return None


def check_lines(msp, c: dict) -> str | None:
    vertical = horizontal = 0
    for e in msp.query(f'LINE[layer=="{c["layer"]}"]'):
        dx, dy = e.dxf.end.x - e.dxf.start.x, e.dxf.end.y - e.dxf.start.y
        if abs(dx) <= 1e-6 * max(1.0, abs(dy)):
            vertical += 1
        elif abs(dy) <= 1e-6 * max(1.0, abs(dx)):
            horizontal += 1
    if "vertical" in c and vertical != c["vertical"]:
        return f"lines[{c['layer']}]: vertical {vertical} != {c['vertical']}"
    if "horizontal" in c and horizontal != c["horizontal"]:
        return f"lines[{c['layer']}]: horizontal {horizontal} != {c['horizontal']}"
    return None


def check_dimensions(msp, c: dict) -> str | None:
    dims = list(msp.query(f'DIMENSION[layer=="{c["layer"]}"]'))
    values = [float(d.get_measurement()) for d in dims]
    if not _match_numbers(values, c["measurements"], c.get("tol", 0.5)):
        return f"dimensions[{c['layer']}]: {sorted(round(v, 2) for v in values)} != {sorted(c['measurements'])}"
    return None


def check_inserts_by_attr(msp, c: dict) -> str | None:
    found = {}
    for e in msp.query("INSERT"):
        for a in e.attribs:
            if a.dxf.tag == c["tag"]:
                found[a.dxf.text] = (e.dxf.insert.x, e.dxf.insert.y)
    tol = c.get("tol", 0.5)
    for value, pos in c["positions"].items():
        if value not in found or math.dist(found[value], pos) > tol:
            return f"inserts_by_attr[{c['tag']}={value}]: at {found.get(value)} != {pos}"
    return None


CHECKS = {
    "circles": check_circles,
    "closed_polylines": check_closed_polylines,
    "lines": check_lines,
    "dimensions": check_dimensions,
    "inserts_by_attr": check_inserts_by_attr,
}


def run_checks(path: Path, checks: list[dict]) -> tuple[bool, list[str]]:
    try:
        msp = ezdxf.readfile(path).modelspace()
    except (OSError, ezdxf.DXFError) as exc:
        return False, [f"unreadable output: {exc}"]
    failures = [msg for c in checks if (msg := CHECKS[c["type"]](msp, c))]
    return not failures, failures
