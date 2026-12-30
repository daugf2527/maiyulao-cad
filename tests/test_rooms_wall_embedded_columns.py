"""#1048: `measure --rooms` subtracts the interior part of wall-embedded / wall-straddling columns.

A structural column embedded in (or centred on) the wall protrudes into the room. Its bbox and
its interior point leave the room ring, which used to drop the whole column silently: the net
area came back equal to the gross area with `subtracted_islands=0` and `degraded=false`.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).exists():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    pytest.skip("maiyulao-cad binary not built")


def _shoelace(pts: list[list[float]]) -> float:
    s = 0.0
    for i, (x0, y0) in enumerate(pts):
        x1, y1 = pts[(i + 1) % len(pts)]
        s += x0 * y1 - x1 * y0
    return abs(s) * 0.5


def _room(tmp_path: Path, col: tuple[float, float] | None, unit_mm: float, insunits: int, off: float) -> dict:
    """10 m x 8 m room, 200 mm double-line wall, optional 600 mm column (lower-left in mm)."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = insunits
    msp = doc.modelspace()

    def p(x: float, y: float) -> tuple[float, float]:
        return (x * unit_mm + off, y * unit_mm + off)

    def rect(layer: str, x0: float, y0: float, x1: float, y1: float) -> None:
        msp.add_lwpolyline([p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)], close=True, dxfattribs={"layer": layer})

    rect("WALL", 0, 0, 10000, 8000)
    rect("WALL", -200, -200, 10200, 8200)
    if col is not None:
        rect("S-COLUMN", col[0], col[1], col[0] + 600, col[1] + 600)
    msp.add_text("办公区", dxfattribs={"insert": p(5000, 6000), "height": 250 * unit_mm})
    path = tmp_path / f"room_{insunits}_{off:g}_{col}.dxf"
    doc.saveas(path)
    proc = subprocess.run(
        [_cad_bin(), "measure", str(path), "--rooms", "--json"],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    out = json.loads(proc.stdout)
    assert out.get("ok"), proc.stdout[:800]
    assert len(out["rooms"]) == 1, proc.stdout[:800]
    return out


# (column, net m², subtracted islands, canonical holes). A column that touches or crosses the
# room ring notches the exterior of the canonical net polygon; only a free-standing interior
# column opens a hole.
CASES = [
    pytest.param(None, 80.0, 0, 0, id="no-column"),
    pytest.param((1000, 3000), 79.64, 1, 1, id="interior-control"),
    pytest.param((0, 3000), 79.64, 1, 0, id="flush"),
    pytest.param((-50, 3000), 79.67, 1, 0, id="embedded-50mm"),
    pytest.param((-300, 3000), 79.82, 1, 0, id="straddling-wall-face"),
    pytest.param((-300, -300), 79.91, 1, 0, id="corner"),
    pytest.param((-595, 3000), 80.0, 0, 0, id="5mm-drafting-overlap"),
    pytest.param((-800, 3000), 80.0, 0, 0, id="outside-building"),
]
SCALES = [
    pytest.param(1.0, 4, 0.0, id="mm"),
    pytest.param(0.001, 6, 0.0, id="m"),
    pytest.param(1.0, 4, 5.0e8, id="mm-far-origin"),
]


@pytest.mark.parametrize(("unit_mm", "insunits", "off"), SCALES)
@pytest.mark.parametrize(("col", "want_m2", "want_islands", "want_holes"), CASES)
def test_wall_embedded_column_subtracts_interior_part(
    tmp_path: Path,
    col: tuple[float, float] | None,
    want_m2: float,
    want_islands: int,
    want_holes: int,
    unit_mm: float,
    insunits: int,
    off: float,
) -> None:
    out = _room(tmp_path, col, unit_mm, insunits, off)
    room = out["rooms"][0]
    assert room["area_m2"] == pytest.approx(want_m2, abs=0.005), room
    assert room["subtracted_islands"] == want_islands, room
    assert not out.get("degraded", False), out.get("degraded_reasons")
    # The canonical net polygon conserves area: vertices - holes == area_cad.
    holes = room.get("holes", [])
    assert len(holes) == want_holes
    net = _shoelace(room["vertices"]) - sum(_shoelace(h) for h in holes)
    assert net == pytest.approx(room["area_cad"], rel=1e-6, abs=0.05)
    # The evidence keeps each subtracted column as its unmodified source ring.
    islands = room["area_evidence"]["islands"]
    assert len(islands) == want_islands == len(room["area_evidence"]["island_sources"])
    column = 600 * 600 * unit_mm * unit_mm
    for ring in islands:
        x0, y0 = ring[0]
        local = [[x - x0, y - y0] for x, y in ring]
        assert len(ring) == 4 and _shoelace(local) == pytest.approx(column, rel=1e-9), ring
