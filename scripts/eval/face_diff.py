#!/usr/bin/env python3
"""Face-by-face T5 area residual analyzer (v5 §5.3 & §7.2).

Computes symmetric set differences between the independent Shapely/ezdxf T5 oracle
(`scripts/eval/t5_oracle.py`) and `maiyulao-cad measure --loops --layout Model`,
reporting exact missing/extra residual areas, percentages, and top residual bboxes.

Usage:
    uv run --no-project --with shapely --with ezdxf python scripts/eval/face_diff.py \
        rust/cadpeek_rs/target/release/maiyulao-cad tests/fixtures/public_dwgs/sample_AC1015.dwg [--json]
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

import ezdxf
import shapely
from shapely.geometry import Polygon

sys.path.insert(0, str(Path(__file__).resolve().parent))
import t5_oracle  # noqa: E402

REPO = Path(__file__).resolve().parents[2]


def analyze_drawing(
    binary: str,
    dwg_path: Path,
    *,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
    top_k: int = 5,
) -> dict:
    dxf = REPO / ".oracle_eval" / "dxf" / f"{t5_oracle.sha16(dwg_path)}.dxf"
    if not dxf.is_file():
        return {"file": dwg_path.name, "error": "NO_ORACLE_DXF"}

    doc = ezdxf.readfile(dxf)
    oracle_faces, oracle_gross = t5_oracle.extract_linework_faces(
        doc,
        check_invisible=True,
        include_nonplot=include_nonplot,
        include_dimensions=include_dimensions,
        grid_size=1e-6,
    )
    oracle_union = shapely.unary_union(oracle_faces) if oracle_faces else Polygon()

    cmd = [
        binary,
        "measure",
        str(dwg_path),
        "--layout",
        "Model",
        "--loops",
        "--limit",
        "100000",
        "--json",
    ]
    if include_nonplot:
        cmd.append("--include-nonplot-layers")
    raw = json.loads(subprocess.check_output(cmd, text=True, timeout=300))

    tool_polys: list[Polygon] = []
    for lp in raw.get("loops") or []:
        vs = lp.get("vertices") or []
        if len(vs) >= 3:
            p = Polygon(vs).buffer(0)
            if p.area > 0:
                tool_polys.append(p)
    tool_union = shapely.unary_union(tool_polys) if tool_polys else Polygon()

    missing_geom = oracle_union.difference(tool_union)
    extra_geom = tool_union.difference(oracle_union)

    def _top_regions(geom, k: int) -> list[dict]:
        if geom.is_empty:
            return []
        parts = list(geom.geoms) if hasattr(geom, "geoms") else [geom]
        parts = sorted([g for g in parts if g.area > 1e-6], key=lambda g: -g.area)
        return [
            {"area": round(g.area, 3), "bbox": [round(c, 2) for c in g.bounds]}
            for g in parts[:k]
        ]

    rel_diff_pct = (
        abs((raw.get("total_gross_area") or 0.0) - oracle_gross) / oracle_gross * 100.0
        if oracle_gross > 0
        else 0.0
    )
    missing_pct = missing_geom.area / oracle_gross * 100.0 if oracle_gross > 0 else 0.0
    extra_pct = extra_geom.area / oracle_gross * 100.0 if oracle_gross > 0 else 0.0

    return {
        "file": dwg_path.name,
        "oracle_faces": len(oracle_faces),
        "oracle_gross": round(oracle_gross, 3),
        "tool_loops": raw.get("total", 0),
        "tool_gross": raw.get("total_gross_area"),
        "tool_net": raw.get("total_net_area"),
        "tool_loops_union": round(tool_union.area, 3),
        "gross_rel_diff_pct": round(rel_diff_pct, 4),
        "missing_area": round(missing_geom.area, 3),
        "missing_pct": round(missing_pct, 4),
        "extra_area": round(extra_geom.area, 3),
        "extra_pct": round(extra_pct, 4),
        "excluded_nonplot_layers": raw.get("excluded_nonplot_layers", []),
        "top_missing_regions": _top_regions(missing_geom, top_k),
        "top_extra_regions": _top_regions(extra_geom, top_k),
    }


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="Face-by-face oracle vs cadpeek area residual analysis")
    ap.add_argument("binary")
    ap.add_argument("dwgs", nargs="+")
    ap.add_argument("--include-nonplot-layers", action="store_true")
    ap.add_argument("--include-dimensions", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    results = [
        analyze_drawing(
            args.binary,
            Path(dwg),
            include_nonplot=args.include_nonplot_layers,
            include_dimensions=args.include_dimensions,
        )
        for dwg in args.dwgs
    ]
    if args.json:
        print(json.dumps(results, indent=2, ensure_ascii=False))
    else:
        for r in results:
            if "error" in r:
                print(f"{r['file']:38s} {r['error']}")
                continue
            print(
                f"{r['file']:38s} oracle={r['oracle_gross']:14.3f} tool={r['tool_gross']!s:>14s} "
                f"diff={r['gross_rel_diff_pct']:.4f}% missing={r['missing_area']:.3f} ({r['missing_pct']:.3f}%) "
                f"extra={r['extra_area']:.3f} ({r['extra_pct']:.3f}%)"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
