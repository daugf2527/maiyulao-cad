"""#1276: wall flesh left at trimmed double-line wall junctions is not a room.

A building drawn the standard way (an outer skin ring plus one inner-face ring per room, the
wall lines trimmed at every T/cross junction and outside corner) leaves, after the rooms and
the paired-wall strips are subtracted from the outer-skin face, one t x t square per junction.
Each square is far below `min_room_area_m2` (0.0576 m2 for a 240 mm wall against 0.45 m2), but
the old gate compared only their *sum* with the threshold, so a 2 x 3 plan got a seventh,
unnamed room of 0.576 m2 and an inflated total with `degraded=false`.  A face is a room only
when at least one of its connected parts reaches the minimum room area.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest
from ezdxf.enums import TextEntityAlignment

ROOT = Path(__file__).resolve().parent.parent
WALL = 240.0
BAY = 3600.0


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


def _measure(path: Path) -> dict:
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
    return out


def _grid_plan(
    tmp_path: Path,
    rows: int,
    cols: int,
    *,
    unit_mm: float = 1.0,
    insunits: int = 4,
    off: float = 0.0,
    bay: float = BAY,
) -> Path:
    """`rows` x `cols` bays of `bay` mm with trimmed 240 mm double-line walls, one name per room."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = insunits
    msp = doc.modelspace()

    def p(x: float, y: float) -> tuple[float, float]:
        return (x * unit_mm + off, y * unit_mm + off)

    def box(x0: float, y0: float, x1: float, y1: float) -> None:
        corners = [p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)]
        for a, b in zip(corners, corners[1:] + corners[:1]):
            msp.add_line(a, b, dxfattribs={"layer": "WALL"})

    t = WALL
    box(-t / 2, -t / 2, cols * bay + t / 2, rows * bay + t / 2)  # outer skin
    for r in range(rows):
        for c in range(cols):
            box(c * bay + t / 2, r * bay + t / 2, (c + 1) * bay - t / 2, (r + 1) * bay - t / 2)
            centre = p(c * bay + bay / 2, r * bay + bay / 2)
            attribs = {"insert": centre, "height": 300 * unit_mm, "layer": "TEXT"}
            msp.add_text(f"ROOM{r}{c}", dxfattribs=attribs)
    path = tmp_path / f"grid_{rows}x{cols}_{insunits}_{off:g}_{bay:g}.dxf"
    doc.saveas(path)
    return path


SCALES = [
    pytest.param(1.0, 4, 0.0, id="mm"),
    pytest.param(0.001, 6, 0.0, id="m"),
    pytest.param(1.0, 4, 1.0e7, id="mm-far-origin"),
]


@pytest.mark.parametrize(("unit_mm", "insunits", "off"), SCALES)
@pytest.mark.parametrize(("rows", "cols"), [(1, 2), (2, 2), (2, 3), (3, 4)])
def test_junction_squares_never_become_an_unnamed_room(
    tmp_path: Path, rows: int, cols: int, unit_mm: float, insunits: int, off: float
) -> None:
    out = _measure(_grid_plan(tmp_path, rows, cols, unit_mm=unit_mm, insunits=insunits, off=off))
    rooms = out["rooms"]
    assert [r for r in rooms if not r["labels"]] == [], rooms
    assert out["rooms_count"] == rows * cols == len(rooms)
    side_m = (BAY - WALL) / 1000.0
    for room in rooms:
        assert room["area_m2"] == pytest.approx(side_m**2, abs=0.005), room
    assert out["rooms_total_area_m2"] == pytest.approx(rows * cols * side_m**2, abs=0.01)
    assert not out.get("degraded", False), out.get("degraded_reasons")


def test_small_real_room_just_above_the_minimum_is_kept(tmp_path: Path) -> None:
    # Negative control: a single connected room of 0.49 m2 (> 0.45 m2) inside the same kind
    # of trimmed double-line wall must still be reported; only sub-threshold *parts* are dropped.
    bay = 700.0 + WALL
    out = _measure(_grid_plan(tmp_path, 1, 1, bay=bay))
    assert out["rooms_count"] == 1, out["rooms"]
    assert out["rooms"][0]["area_m2"] == pytest.approx(0.49, abs=0.005)


@pytest.mark.parametrize(("text", "named"), [("卫生间", True), ("1200", False)])
def test_named_face_dropped_as_fragments_is_reported(tmp_path: Path, text: str, named: bool) -> None:
    # A room name inside a 240 x 240 mm junction square: every part of that face is below the
    # minimum, so the face is dropped, and the lost name must show up in `degraded_reasons`.
    # A dimension-like text there cannot name a room and must not degrade the report.
    # The square is the T junction on the outer skin's bottom edge, one of the parts of the
    # dropped outer-skin face (an interior cross junction is not), and the text is
    # middle-centred on it: a room text binds by its extent's centre, which a left-aligned
    # insert would put on the neighbouring wall strip instead.
    path = _grid_plan(tmp_path, 2, 3)
    doc = ezdxf.readfile(path)
    label = doc.modelspace().add_text(text, dxfattribs={"height": 100, "layer": "TEXT"})
    label.set_placement((BAY, 0.0), align=TextEntityAlignment.MIDDLE_CENTER)
    doc.saveas(path)
    out = _measure(path)
    assert out["rooms_count"] == 6, out["rooms"]
    assert all(text not in r["labels"] for r in out["rooms"]), out["rooms"]
    reasons = out.get("degraded_reasons") or []
    hits = [r for r in reasons if r.startswith("virtual_rooms_named_faces_below_min_part_area(")]
    if named:
        assert out.get("degraded") is True, reasons
        assert len(hits) == 1 and "count=1," in hits[0], reasons
    else:
        assert hits == [], reasons
        assert not out.get("degraded", False), reasons


def test_room_below_the_minimum_is_still_dropped(tmp_path: Path) -> None:
    # A single connected 0.36 m2 cell stays below `min_room_area_m2` exactly as before.
    bay = 600.0 + WALL
    out = _measure(_grid_plan(tmp_path, 1, 1, bay=bay))
    assert out["rooms_count"] == 0, out["rooms"]
