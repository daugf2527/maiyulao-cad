#!/usr/bin/env python3
"""Real-drawing metamorphic test: ODA DXF of public DWGs -> ezdxf rigid/similarity transforms -> compare semantics.

Mathematical invariants:
- Translation / rotation: preserve length, gross/net area, text multiset, dimension measured values.
- Uniform scale `k`: length * k, gross/net area * k^2, dimension measured values * k (DIMLFAC unchanged).

Usage:
    .venv/bin/python scripts/eval/metamorphic_real.py <maiyulao-cad-bin> tests/fixtures/public_dwgs/*.dwg
"""
from __future__ import annotations

import hashlib
import json
import math
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

import ezdxf
from ezdxf.math import Matrix44

REPO = Path(__file__).resolve().parents[2]


def sha16(p: str | Path) -> str:
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()[:16]


def _run_cli(binary: str, *args: object) -> dict:
    p = subprocess.run(
        [binary, *map(str, args), "--json"],
        capture_output=True,
        text=True,
        timeout=300,
    )
    try:
        return json.loads(p.stdout)
    except Exception:
        return {}


def _facts(binary: str, f: Path) -> dict:
    m = _run_cli(binary, "measure", f, "--layout", "Model")
    q = _run_cli(binary, "query", f, "--type", "ANY_TEXT", "--limit", "100000", "--layout", "Model")
    i = _run_cli(binary, "inspect", f, "--layout", "Model", "--no-rotate").get("inspect") or {}
    return {
        "len": m.get("total_linear_length") or 0.0,
        "gross": m.get("total_gross_area") or 0.0,
        "net": m.get("total_net_area") or 0.0,
        "texts": Counter(e.get("text") for e in q.get("entities", [])),
        "dims": Counter(round(d.get("measured_cad") or 0.0, 3) for d in i.get("dims", [])),
        "tb": (i.get("title_block") or {}).get("drawing_no"),
        "regime": i.get("drawing_regime"),
    }


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print("Usage: metamorphic_real.py <maiyulao-cad-bin> <dwg>...", file=sys.stderr)
        return 2
    binary = argv[0]
    dwgs = argv[1:]
    transforms = {
        "translate": (Matrix44.translate(12345.0, -6789.0, 0.0), 1.0),
        "rot30": (Matrix44.z_rotate(math.radians(30.0)), 1.0),
        "scale2": (Matrix44.scale(2.0, 2.0, 2.0), 2.0),
    }
    td = Path(tempfile.mkdtemp(prefix="cadpeek_metamorphic_"))
    try:
        for dwg in dwgs:
            src = REPO / ".oracle_eval" / "dxf" / f"{sha16(dwg)}.dxf"
            if not src.is_file():
                print(Path(dwg).name, "NO_DXF")
                continue
            base = _facts(binary, src)
            row = []
            for name, (mat, k) in transforms.items():
                doc = ezdxf.readfile(src)
                bad = 0
                for e in list(doc.modelspace()):
                    try:
                        e.transform(mat)
                    except Exception:
                        bad += 1
                f = td / f"{name}.dxf"
                doc.saveas(f)
                t = _facts(binary, f)
                rl = abs(t["len"] - base["len"] * k) / max(base["len"] * k, 1e-9)
                rg = abs(t["gross"] - base["gross"] * k * k) / max(base["gross"] * k * k, 1e-9)
                rn = abs(t["net"] - base["net"] * k * k) / max(base["net"] * k * k, 1e-9)
                if k == 1.0:
                    dims_ok: bool | float = Counter(
                        {v: c for v, c in base["dims"].items()}
                    ) == t["dims"]
                else:
                    dims_ok = sum(
                        min(c, t["dims"].get(round(v * k, 3), 0))
                        for v, c in base["dims"].items()
                    ) / max(sum(base["dims"].values()), 1)
                dims_str = (
                    f"{dims_ok:.2f}"
                    if not isinstance(dims_ok, bool)
                    else ("=" if dims_ok else "≠")
                )
                regime_str = (
                    "="
                    if t["regime"] == base["regime"]
                    else f"≠({base['regime']}->{t['regime']})"
                )
                row.append(
                    f"{name}: len{rl:.1e} gross{rg:.1e} net{rn:.1e} "
                    f"texts{'=' if t['texts'] == base['texts'] else '≠'} "
                    f"dims{dims_str} tb{'=' if t['tb'] == base['tb'] else '≠'} "
                    f"regime{regime_str} untransformable={bad}"
                )
            print(Path(dwg).name[:34].ljust(36), " || ".join(row))
    finally:
        shutil.rmtree(td, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
