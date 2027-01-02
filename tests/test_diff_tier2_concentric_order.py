"""Tier 2 diff pairing must not depend on entity order (#1239).

Concentric shapes share one bounding-box center, so a pairing by center distance
alone ties and falls back to file order. Tolerance is judged before a pair is locked.
"""

import itertools
import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def _write(path: Path, shapes) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for shape in shapes:
        if shape[0] == "circle":
            msp.add_circle((0.0, 0.0), shape[1])
        else:
            w, h = shape[1] / 2, shape[2] / 2
            msp.add_lwpolyline([(-w, -h), (w, -h), (w, h), (-w, h)], close=True)
    doc.saveas(path)


def _diff(tmp_path: Path, a, b, tol):
    pa, pb = tmp_path / "a.dxf", tmp_path / "b.dxf"
    _write(pa, a)
    _write(pb, b)
    args = [cad_bin(), "diff", "--json", str(pa), str(pb)]
    if tol is not None:
        args += ["--tol", str(tol)]
    proc = subprocess.run(args, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr[-2000:]
    out = json.loads(proc.stdout)
    summary = out.get("summary", out)
    counts = tuple(summary[k] for k in ("unchanged", "modified", "added", "removed"))
    return counts, out


def _orders(shapes):
    return list(itertools.permutations(shapes))


CASES = [
    # (A, B, --tol, expected counts in every order of A and of B)
    ([("circle", 100.0), ("circle", 300.0)], [("circle", 100.5), ("circle", 300.5)], 1, (2, 0, 0, 0)),
    ([("circle", 100.0), ("circle", 300.0)], [("circle", 105.0), ("circle", 300.5)], 1, (1, 1, 0, 0)),
    ([("circle", 100.0), ("circle", 300.0)], [("circle", 105.0), ("circle", 305.0)], 1, (0, 2, 0, 0)),
    (
        [("rect", 10000.0, 8000.0), ("rect", 9600.0, 7600.0)],
        [("rect", 10001.2, 8001.2), ("rect", 9601.2, 7601.2)],
        1,
        (2, 0, 0, 0),
    ),
    (
        [("rect", 10000.0, 8000.0), ("rect", 9600.0, 7600.0)],
        [("rect", 10010.0, 8010.0), ("rect", 9601.2, 7601.2)],
        1,
        (1, 1, 0, 0),
    ),
]


@pytest.mark.parametrize("a,b,tol,expected", CASES)
def test_concentric_pairing_is_order_independent(tmp_path, a, b, tol, expected):
    for oa in _orders(a):
        for ob in _orders(b):
            counts, _ = _diff(tmp_path, oa, ob, tol)
            assert counts == expected, (oa, ob, counts)


def test_nearest_shape_wins_outside_tolerance(tmp_path):
    # r100.33 is nearer r100.4 than r100, so r100 is the circle left over.
    for oa in _orders([("circle", 100.0), ("circle", 100.4)]):
        counts, out = _diff(tmp_path, oa, [("circle", 100.33)], None)
        assert counts[0] + counts[1] == 1 and counts[2:] == (0, 1), (oa, counts)
        removed = [c for c in out["changes"] if c["status"] == "removed"]
        assert len(removed) == 1
        assert removed[0]["bbox"][2] == pytest.approx(100.0), (oa, removed[0])
