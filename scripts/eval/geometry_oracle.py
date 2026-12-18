"""Reproducible DXF truth cases. Run with the installed PyO3 candidate, not a fallback."""
from __future__ import annotations

import argparse
import json
import math
import random
import shutil
import tempfile
from collections import Counter
from dataclasses import asdict, dataclass
from pathlib import Path

import ezdxf
import numpy as np
import pymupdf
import shapely
from PIL import Image

import cadpeek
from cadpeek import _rust_core

FAMILIES = (
    "spline_pair", "spline_tangent", "line_cut", "line_tangent", "arc_spline",
    "nested", "union", "disk_tangent", "disk_cut", "islands", "annular_fill", "bulge",
)
MODEL = {"layout": "Model", "auto_rotate": False}


@dataclass(frozen=True)
class Truth:
    net: float
    length: float
    loops: int
    hatch: float = 0.
    area_rtol: float = 1e-7


def build(seed, index, placed):
    """Each index has its own random stream; replay never depends on previous cases."""
    group, slot = divmod(index, len(FAMILIES))
    kind = FAMILIES[slot]
    rng = random.Random(f"{seed}:{index}")
    r = 10 ** rng.uniform(0.5, 2.5)
    gap = 10 ** rng.uniform(-4.5, -1.)
    doc = ezdxf.new("R2013", units=4)
    m = doc.blocks.new("SHAPE") if placed else doc.modelspace()
    reversal = slice(None, None, -1 if placed else 1)
    style = group % 3
    pi = math.pi
    # Integral of sqrt(1 + 4u^2) on [-1, 1], u=x/r.
    parabola = r * (math.sqrt(5) + math.asinh(2)/2)
    if kind in ("spline_pair", "spline_tangent", "line_cut", "line_tangent", "arc_spline"):
        if kind.endswith("tangent"):
            gap = 0.
        # y/r = 1-u^2 against 1+u^2-2g or 1-g. Roots at +/-sqrt(g).
        upper = [(-r, 0), (0, 2*r), (r, 0)]
        if kind.startswith("spline"):
            bottom = [(-r, 2*r*(1-gap)), (0, -2*r*gap), (r, 2*r*(1-gap))]
            for controls in [upper, bottom][reversal]:
                m.add_open_spline(controls[reversal], degree=2)
            truth = Truth(8*r*r*gap**1.5/3, 2*parabola, int(gap > 0))
        else:
            m.add_open_spline(upper[reversal], degree=2)
            if kind == "arc_spline":
                m.add_arc((0, 0), r, 180, 360)
                truth = Truth(r*r*(pi/2 + 4/3), parabola + pi*r, 1, area_rtol=1e-9)
            else:
                y = r*(1-gap)
                m.add_line((-r, y), (r, y))
                truth = Truth(4*r*r*gap**1.5/3, parabola + 2*r, int(gap > 0))
    elif kind == "nested":
        radii = sorted([r, *(r*rng.uniform(.1, .95) for _ in range(4))], reverse=True)
        for radius in radii[reversal]:
            m.add_circle((0, 0), radius)
        truth = Truth(pi*math.fsum((-1)**i*a*a for i, a in enumerate(radii)), 2*pi*sum(radii), 5)
    elif kind == "union":
        # No member contains any other. GEOS operates on unquantized inputs.
        rects = [shapely.box(x, y, x+2*r, y+r) for x, y in
                 [(0, 0), (r*rng.random(), r*.3), (-r*rng.random(), -r*.4)]]
        for rect in rects[reversal]:
            m.add_lwpolyline(list(rect.exterior.coords)[:-1][reversal], close=True)
        truth = Truth(shapely.union_all(rects).area, 18*r, 3)
    elif kind.startswith("disk"):
        t = 1. if kind == "disk_tangent" else 1-gap
        for x in [-r*t, r*t][reversal]:
            m.add_circle((x, 0), r)
        lens = 2*r*r*(math.acos(t) - t*math.sqrt(1-t*t))
        truth = Truth(2*pi*r*r - lens, 4*pi*r, 2, area_rtol=1e-6)
    elif kind == "islands":
        h = m.add_hatch()
        h.dxf.hatch_style = style
        for a, flag in [(r, 1), (.6*r, 16), (.2*r, 0)]:
            points = [(-a, -a), (a, -a), (a, a), (-a, a)]
            h.paths.add_polyline_path(points[reversal], is_closed=True, flags=flag)
        truth = Truth(0., 0., 0, 4*r*r*(.68, .64, 1.)[style])
    elif kind == "annular_fill":
        h = m.add_hatch()
        for a, flag in [(r, 1), (.5*r, 16)]:
            h.paths.add_edge_path(flags=flag).add_arc((0, 0), a, 0, 360, flag == 1)
        truth = Truth(0., 0., 0, .75*pi*r*r)
    else:
        b = (-1)**group * gap
        m.add_lwpolyline([(-r, 0, b), (r, 0, 0)], format="xyb", close=True)
        # Integrate in the chord frame. Rationalizing the difference of
        # square roots avoids cancellation for tiny sagitta.
        half = 2*math.atan(abs(b))
        radius = r/math.sin(half)
        x, weights = np.polynomial.legendre.leggauss(16)
        base = math.sqrt(radius**2 - r*r)
        height = r*r*(1-x*x)/(np.sqrt(radius**2-(r*x)**2) + base)
        area = float(r*np.dot(weights, height))
        truth = Truth(area, 2*r + 2*radius*half, 1)
    scale = 1.
    if placed:
        scale = 10 ** rng.uniform(-.7, .7)
        doc.modelspace().add_blockref("SHAPE", (11*r, -7*r), dxfattribs={
            "rotation": rng.uniform(0, 360), "xscale": (-1)**group*scale, "yscale": scale,
        })
    return doc, m, kind, truth, scale


def ink_fraction(path):
    if path.suffix == ".png":
        with Image.open(path) as image:
            rgb = np.asarray(image.convert("RGB"))
    else:
        with pymupdf.open(path) as drawing:
            pix = drawing[0].get_pixmap()
            rgb = np.frombuffer(pix.samples, dtype=np.uint8).reshape(pix.height, pix.width, 3)
    mask = np.max(np.abs(rgb.astype(int) - rgb[0, 0]), axis=2) > 30
    y, x = np.where(mask)
    if not x.size:
        return 0.
    return float(mask.sum() / ((np.ptp(x)+1)*(np.ptp(y)+1)))


def observe(seed, index, placed, render, directory):
    doc, m, kind, truth, scale = build(seed, index, placed)
    path = directory / ("placed.dxf" if placed else "direct.dxf")
    doc.saveas(path)
    q = cadpeek.query_entities(path, **MODEL)
    stats = cadpeek.stats_drawing(path, **MODEL)
    loops = cadpeek.extract_loops(path, include_vertices=False, **MODEL)
    audit = cadpeek.audit_drawing(path, **MODEL)
    values = {}
    errors = []

    def check(name, actual, expected, rtol=0., atol=0.):
        values[name] = actual
        if actual is None or not math.isclose(actual, expected, rel_tol=rtol, abs_tol=atol):
            errors.append(name)

    check("entities", q["total"], len(m))
    check("loops", loops["total"], truth.loops)
    check("audit_loops", audit["closed_loops_count"], truth.loops)
    check("length", stats["total_linear_length"], truth.length*scale, 1e-7)
    check("query_length", math.fsum(e["length"] for e in q["entities"]), truth.length*scale, 1e-7)
    for name, data in [("measure", stats), ("loops", loops), ("audit", audit)]:
        net = data["total_net_area_cad" if name == "audit" else "total_net_area"]
        check(name+"_area", net, truth.net*scale**2, truth.area_rtol)
        values[name+"_certainty"] = data["area_certainty"]
        if data["area_certainty"] != stats["area_certainty"] or data["loops_incomplete"]:
            errors.append(name+"_certainty")
    for name, data in [("measure", stats), ("loops", loops)]:
        check(name+"_hatch", data["hatch_area"], truth.hatch*scale**2, 1e-6)
    if truth.hatch:
        check("query_hatch", q["entities"][0]["area"], truth.hatch*scale**2, 1e-6)
    if kind == "islands" or render:
        if kind == "islands":
            h, = m
            h.dxf.hatch_style = (h.dxf.hatch_style+1) % 3
        else:
            # A known edit inside the definition must reach the INSERT diff.
            m[0].translate(17, -13, 0)
        other = path.with_suffix(".changed.dxf")
        doc.saveas(other)
        check("self_diff", len(cadpeek.diff_drawings(path, path, **MODEL)["changes"]), 0)
        diff = cadpeek.diff_drawings(path, other, **MODEL)
        check("style_diff" if kind == "islands" else "move_diff", bool(diff["changes"]), True)
    if render:
        frame = cadpeek.inspect_cad(path, **MODEL)["bbox"]
        bounds = [frame[k] for k in ("xmin", "ymin", "xmax", "ymax")]
        values["inspect_bbox"] = bounds
        for ext, export in [("png", cadpeek.crop_cad), ("pdf", cadpeek.export_pdf),
                            ("svg", cadpeek.export_svg)]:
            out = path.with_suffix("."+ext)
            result = export(path, out, **MODEL)
            box = (result["pages"][0] if ext == "pdf" else result)["bbox"]
            values[ext+"_bbox"] = box
            if not np.allclose(box, bounds, rtol=1e-9, atol=1e-9):
                errors.append(ext+"_bbox")
            ink = ink_fraction(out)
            if truth.hatch:
                # Independently rasterize the two vector formats. For rotated
                # squares use the actual world frame, not the unrotated side.
                frame_area = (bounds[2]-bounds[0]) * (bounds[3]-bounds[1])
                check(ext+"_ink", ink, truth.hatch*scale**2/frame_area, atol=.01)
            else:
                check(ext+"_visible", ink > 0, True)
    return {"kind": kind, "placed": placed, "scale": scale, "truth": asdict(truth),
            "values": values, "errors": errors}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seed", type=int, default=731)
    parser.add_argument("--count", type=int, default=1008, help="base geometries, each evaluated twice")
    parser.add_argument("--case", type=int, help="replay one zero-based index")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.count < 1 or (args.case is not None and args.case < 0):
        parser.error("invalid count or case index")
    args.out.mkdir(parents=True, exist_ok=True)
    cases = range(args.count) if args.case is None else [args.case]
    failures = Counter()
    failed = rendered = 0
    with (args.out/"cases.ndjson").open("x") as log:
        for i in cases:
            render = (i // len(FAMILIES)) % 16 == 0 or args.case is not None
            rendered += 2*render
            with tempfile.TemporaryDirectory() as tmp:
                pair = []
                for placed in (False, True):
                    try:
                        pair.append(observe(args.seed, i, placed, render, Path(tmp)))
                    except Exception as exc:  # noqa: BLE001 - preserve the failing DXF and continue
                        pair.append({"placed": placed, "errors": ["exception"], "detail": repr(exc)})
                errors = {e for row in pair for e in row["errors"]}
                record = {"seed": args.seed, "index": i, "kind": FAMILIES[i % len(FAMILIES)], "pair": pair}
                if errors:
                    # Eliminate INSERT, similarity and reversal if the same
                    # failure survives in the unplaced control.
                    record["reproducers"] = {
                        e: "direct.dxf" if e in pair[0]["errors"] else "placed.dxf"
                        for e in sorted(errors)
                    }
                print(json.dumps(record, allow_nan=False), file=log, flush=True)
                if errors:
                    failed += 1
                    failures.update(sorted(errors))
                if errors or args.case is not None:
                    shutil.copytree(tmp, args.out/f"{args.seed}-{i}")
    summary = {"build": _rust_core.build_id(), "seed": args.seed, "cases": len(cases),
               "drawings": 2*len(cases), "rendered": rendered, "failed": failed, "errors": dict(failures),
               "ezdxf": ezdxf.__version__, "shapely": shapely.__version__}
    print(json.dumps(summary))
    (args.out/"summary.json").write_text(json.dumps(summary, indent=2)+"\n")
    return int(failed > 0)


if __name__ == "__main__":
    raise SystemExit(main())
