"""#1249: `measure --rooms` subtracts a column/shaft island whatever its share of the room.

An island already admitted by `[min_island_area_m2, max_island_area_m2]` used to be skipped
silently once its whole area reached 35% of the room's gross area: the net area jumped back to
the gross area with `subtracted_islands=0` and `degraded=false`. Only the room's own outline (a
ring that covers the whole room up to the snap tolerance) is not an obstacle.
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


def _measure(
    tmp_path: Path,
    size: tuple[float, float],
    islands: list[tuple[str, tuple[float, float, float, float]]],
    unit_mm: float = 1.0,
    insunits: int = 4,
    off: float = 0.0,
) -> dict:
    """Room `size` mm with a 200 mm double-line wall and closed obstacle rings (mm)."""
    w, h = size
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = insunits
    msp = doc.modelspace()

    def p(x: float, y: float) -> tuple[float, float]:
        return (x * unit_mm + off, y * unit_mm + off)

    def rect(layer: str, x0: float, y0: float, x1: float, y1: float) -> None:
        msp.add_lwpolyline([p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)], close=True, dxfattribs={"layer": layer})

    rect("WALL", 0, 0, w, h)
    rect("WALL", -200, -200, w + 200, h + 200)
    for layer, box in islands:
        rect(layer, *box)
    msp.add_text("厨房", dxfattribs={"insert": p(w - 300, h - 100), "height": 80 * unit_mm})
    path = tmp_path / f"room_{insunits}_{off:g}_{len(islands)}_{abs(hash(tuple(islands)))}.dxf"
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
    assert not out.get("degraded", False), out.get("degraded_reasons")
    assert len(out["rooms"]) == 1, proc.stdout[:800]
    return out["rooms"][0]


SCALES = [
    pytest.param(1.0, 4, 0.0, id="mm"),
    pytest.param(0.001, 6, 0.0, id="m"),
    pytest.param(1.0, 4, 1.0e7, id="mm-far-origin"),
]


@pytest.mark.parametrize(("unit_mm", "insunits", "off"), SCALES)
def test_large_shaft_in_small_room_is_subtracted_monotonically(
    tmp_path: Path, unit_mm: float, insunits: int, off: float
) -> None:
    prev = float("inf")
    for shaft_w in (1000, 1150, 1170, 1200, 1400, 1600):
        room = _measure(
            tmp_path, (2500, 2000), [("S-COLUMN", (300, 300, 300 + shaft_w, 1800))], unit_mm, insunits, off
        )
        want = 5.0 - shaft_w * 1500 * 1e-6
        assert room["area_m2"] == pytest.approx(want, abs=0.005), (shaft_w, room)
        assert room["area_m2"] <= prev + 1e-9, f"net area grew at shaft width {shaft_w}"
        prev = room["area_m2"]
        assert room["subtracted_islands"] == 1, room


@pytest.mark.parametrize("side", [1400, 1440, 1460, 1490])
def test_large_wall_embedded_column_is_judged_by_its_in_room_part(tmp_path: Path, side: float) -> None:
    room = _measure(tmp_path, (3000, 2000), [("S-COLUMN", (100 - side, 500, 100, 500 + side))])
    assert room["area_m2"] == pytest.approx(6.0 - 100 * side * 1e-6, abs=0.005), room
    assert room["subtracted_islands"] == 1, room


@pytest.mark.parametrize(("unit_mm", "insunits", "off"), SCALES)
@pytest.mark.parametrize(
    "islands",
    [
        pytest.param([], id="closed-wall-rings-only"),
        pytest.param([("S-COLUMN", (0, 0, 1500, 1500))], id="column-copy-of-room-ring"),
    ],
)
def test_room_outline_rings_are_not_subtracted(
    tmp_path: Path, islands: list, unit_mm: float, insunits: int, off: float
) -> None:
    # Both closed wall rings of a 2.25 m2 room (2.25 and 3.61 m2) fit the island area range.
    room = _measure(tmp_path, (1500, 1500), islands, unit_mm, insunits, off)
    assert room["area_m2"] == pytest.approx(2.25, abs=0.005), room
    assert room["subtracted_islands"] == 0, room


@pytest.mark.parametrize(("unit_mm", "insunits", "off"), SCALES)
def test_column_covering_most_of_small_room_is_subtracted(
    tmp_path: Path, unit_mm: float, insunits: int, off: float
) -> None:
    room = _measure(tmp_path, (1500, 1500), [("S-COLUMN", (200, 200, 1300, 1300))], unit_mm, insunits, off)
    assert room["area_m2"] == pytest.approx(2.25 - 1.21, abs=0.005), room
    assert room["subtracted_islands"] == 1, room
