#!/usr/bin/env python3
"""Independent T5 area oracle: ODA-converted DXF -> ezdxf (block-expanded, visibility & plot-aware) -> Shapely union.

Follows the T5 contract in `docs/agent_requirements.md`:
- Excludes invisible entities (`invisible=1`), OFF/FROZEN layers, and by default non-plotting layers
  (`Defpoints` and `Layer.plot == 0`).
- Excludes exploded `DIMENSION` and `ACAD_TABLE` annotation entities by default (annotations/schedules are not physical area boundaries).
- Reports both T5-aligned visible plottable linework faces (`grid=1e-6`) and raw linework alongside
  explicit closed-contour unions so definitional boundaries stay completely transparent.

Usage:
    uv run --no-project --with shapely --with ezdxf python scripts/eval/t5_oracle.py tests/fixtures/public_dwgs/*.dwg
    uv run --no-project --with shapely --with ezdxf python scripts/eval/t5_oracle.py --include-nonplot-layers file.dwg
"""
from __future__ import annotations

import argparse
import hashlib
import math
import sys
from pathlib import Path

import ezdxf
import shapely
from ezdxf import disassemble
from ezdxf import path as zpath
from shapely.geometry import LineString, Polygon
from shapely.ops import polygonize, unary_union

REPO = Path(__file__).resolve().parents[2]


def sha16(p: str | Path) -> str:
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()[:16]


def is_layer_plottable(layer_name: str, layers: dict) -> bool:
    key = layer_name.lower()
    if key == "defpoints":
        return False
    ly = layers.get(key)
    if ly is not None and ly.dxf.get("plot", 1) == 0:
        return False
    return True


def _is_visible(e, layers: dict, *, include_nonplot: bool = False) -> bool:
    ly_name = e.dxf.get("layer", "0")
    ly = layers.get(ly_name.lower())
    if ly is not None and (ly.is_off() or ly.is_frozen()):
        return False
    if e.dxf.get("invisible", 0):
        return False
    if not include_nonplot and not is_layer_plottable(ly_name, layers):
        return False
    return True


def closed_polys(
    doc,
    expand_blocks: bool,
    include_hatch: bool = False,
    *,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
) -> list[Polygon]:
    layers = {l.dxf.name.lower(): l for l in doc.layers}
    src = (
        doc.modelspace()
        if include_dimensions
        else [e for e in doc.modelspace() if e.dxftype() not in ("DIMENSION", "ACAD_TABLE")]
    )
    ents = disassemble.recursive_decompose(src) if expand_blocks else iter(src)
    polys: list[Polygon] = []
    for e in ents:
        try:
            if not _is_visible(e, layers, include_nonplot=include_nonplot):
                continue
            t = e.dxftype()
            pts = None
            if t == "CIRCLE":
                pts = list(e.flattening(0.0005 * e.dxf.radius))
            elif t == "ELLIPSE" and abs((e.dxf.end_param - e.dxf.start_param) - math.tau) < 1e-9:
                pts = list(e.flattening(0.0005 * e.dxf.major_axis.magnitude))
            elif t == "LWPOLYLINE" and e.closed:
                pts = (
                    list(e.flattening(0.01))
                    if any(e.get_points("b"))
                    else [(x, y) for x, y, *_ in e.get_points("xy")]
                )
            elif t == "POLYLINE" and e.is_closed and e.is_2d_polyline:
                pts = list(e.points())
            elif t == "HATCH" and include_hatch:
                continue
            if pts and len(pts) >= 3:
                pg = Polygon([(p[0], p[1]) for p in pts]).buffer(0)
                if pg.area > 0:
                    polys.append(pg)
        except Exception:
            continue
    return polys


def extract_linework_faces(
    doc,
    *,
    check_invisible: bool = True,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
    grid_size: float | None = 1e-6,
) -> tuple[list[Polygon], float]:
    """Planar arrangement of visible block-expanded linework (independent of cadpeek's loop builder)."""
    layers = {l.dxf.name.lower(): l for l in doc.layers}
    src = (
        doc.modelspace()
        if include_dimensions
        else [e for e in doc.modelspace() if e.dxftype() not in ("DIMENSION", "ACAD_TABLE")]
    )
    lines: list[LineString] = []
    for e in disassemble.recursive_decompose(src):
        try:
            ly_name = e.dxf.get("layer", "0")
            ly = layers.get(ly_name.lower())
            if ly is not None and (ly.is_off() or ly.is_frozen()):
                continue
            if check_invisible and e.dxf.get("invisible", 0):
                continue
            if not include_nonplot and not is_layer_plottable(ly_name, layers):
                continue
            t = e.dxftype()
            if t == "LINE":
                pts = [e.dxf.start, e.dxf.end]
            elif t in ("ARC", "CIRCLE", "ELLIPSE", "SPLINE", "LWPOLYLINE", "POLYLINE"):
                if t == "POLYLINE" and not e.is_2d_polyline:
                    continue
                if t in ("LWPOLYLINE", "POLYLINE"):
                    pts = list(zpath.make_path(e).flattening(0.01))
                else:
                    pts = list(e.flattening(0.01))
            else:
                continue
            xy = [(p[0], p[1]) for p in pts]
            if len(xy) >= 2:
                lines.append(LineString(xy))
        except Exception:
            continue
    if not lines:
        return [], 0.0
    noded = (
        shapely.unary_union(lines)
        if grid_size is None
        else shapely.unary_union(lines, grid_size=grid_size)
    )
    faces = [f for f in polygonize(noded) if f.area > 0]
    u = shapely.unary_union(faces) if faces else None
    return faces, (u.area if u else 0.0)


def linework_faces(
    doc,
    *,
    check_invisible: bool = True,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
    grid_size: float | None = 1e-6,
) -> tuple[int, float]:
    faces, area = extract_linework_faces(
        doc,
        check_invisible=check_invisible,
        include_nonplot=include_nonplot,
        include_dimensions=include_dimensions,
        grid_size=grid_size,
    )
    return len(faces), area


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="Independent T5 area oracle on ODA-converted DXFs")
    ap.add_argument("--include-nonplot-layers", action="store_true")
    ap.add_argument("--include-dimensions", action="store_true")
    ap.add_argument("dwgs", nargs="+")
    args = ap.parse_args(argv)

    for dwg in args.dwgs:
        dxf = REPO / ".oracle_eval" / "dxf" / f"{sha16(dwg)}.dxf"
        if not dxf.is_file():
            print(Path(dwg).name, "NO_ORACLE_DXF")
            continue
        doc = ezdxf.readfile(dxf)
        # 1e-6 snap grid avoids IEEE-754 sub-micron micro-gaps opening closed rooms
        # when invisible dynamic-block entities are filtered out.
        nf_t5, ua_t5 = linework_faces(
            doc,
            check_invisible=True,
            include_nonplot=args.include_nonplot_layers,
            include_dimensions=args.include_dimensions,
            grid_size=1e-6,
        )
        nf_raw, ua_raw = linework_faces(
            doc,
            check_invisible=False,
            include_nonplot=True,
            include_dimensions=True,
            grid_size=None,
        )
        print(
            Path(dwg).name.ljust(38),
            f"T5-plottable(1e-6): n={nf_t5} union(gross)={ua_t5:.3f} | raw: n={nf_raw} union={ua_raw:.3f}",
        )
        out = []
        for exp in (False, True):
            ps = closed_polys(
                doc,
                exp,
                False,
                include_nonplot=args.include_nonplot_layers,
                include_dimensions=args.include_dimensions,
            )
            u = unary_union(ps) if ps else None
            out.append(
                f"{'expanded' if exp else 'top-level'}: n={len(ps)} sum={sum(p.area for p in ps):.3f} union={u.area if u else 0:.3f}"
            )
        print(Path(dwg).name.ljust(38), " | ".join(out))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
