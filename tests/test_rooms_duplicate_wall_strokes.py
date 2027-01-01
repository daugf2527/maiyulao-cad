"""#1374: repeated single-line wall strokes must not hide a doorway or invent one.

A single-line plan often carries the same wall twice (a COPY left in place, a partial stroke
over a full one, a reversed redraw).  At a door jamb the copy runs back along the same wall,
so it adds no new direction there; counting it as a junction used to drop the jamb's free
end, the doorway was never bridged and two 25 m2 rooms came back as one 50 m2 room.  The
reverse must also hold: a floating mark (a cross with no wall at either end) repeated in
place is still floating and must not cast corner bridges that carve a phantom room out of a
hall.  Each case runs through the CLI on a real DXF, rotated and far from the origin too.
"""

from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent
Seg = tuple[float, float, float, float]

# 10 m x 5 m, split by a wall at x = 5000 with a 900 mm doorway from y = 2000 to y = 2900.
TWO_ROOMS: list[Seg] = [
    (0, 0, 10000, 0),
    (10000, 0, 10000, 5000),
    (10000, 5000, 0, 5000),
    (0, 5000, 0, 0),
    (5000, 0, 5000, 2000),
    (5000, 2900, 5000, 5000),
]
HALL: list[Seg] = [
    (0, 0, 10000, 0),
    (10000, 0, 10000, 8000),
    (10000, 8000, 0, 8000),
    (0, 8000, 0, 0),
]

TRANSFORMS = [
    pytest.param(0.0, (0.0, 0.0), id="axis"),
    pytest.param(137.0, (1.0e7, -1.0e7), id="rot137-far"),
    pytest.param(33.3, (-2.5e6, 4.0e6), id="rot33-far"),
]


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


def _plan(
    path: Path,
    walls: list[Seg],
    labels: list[tuple[str, float, float]],
    *,
    rot_deg: float = 0.0,
    off: tuple[float, float] = (0.0, 0.0),
) -> Path:
    c, s = math.cos(math.radians(rot_deg)), math.sin(math.radians(rot_deg))

    def t(x: float, y: float) -> tuple[float, float]:
        return (x * c - y * s + off[0], x * s + y * c + off[1])

    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    for x0, y0, x1, y1 in walls:
        msp.add_line(t(x0, y0), t(x1, y1), dxfattribs={"layer": "A-WALL"})
    for name, x, y in labels:
        msp.add_text(name, dxfattribs={"insert": t(x, y), "height": 250, "layer": "TEXT"})
    doc.saveas(path)
    return path


def _rooms(out: dict) -> list[tuple[tuple[str, ...], float]]:
    return sorted((tuple(sorted(r["labels"])), r["area_m2"]) for r in out["rooms"])


JAMB_COPIES = [
    pytest.param([], id="control"),
    pytest.param([(5000, 1000, 5000, 2000)], id="partial"),
    pytest.param([(5000, 2000, 5000, 1000)], id="partial-reversed"),
    pytest.param([(5000, 0, 5000, 2000)], id="full"),
    pytest.param([(5000, 2000, 5000, 0)], id="full-reversed"),
    pytest.param([(5000, 1000, 5000, 2000), (5000, 2900, 5000, 4000)], id="both-jambs"),
    pytest.param([(5000, 1990, 5000, 2000), (5000, 0, 5000, 2000)], id="short-and-full"),
    pytest.param([(5000, 5000, 5000, 2900), (5000, 0, 5000, 2000), (5000, 2000, 5000, 0)], id="many"),
]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize("copies", JAMB_COPIES)
def test_repeated_jamb_strokes_keep_the_doorway_bridged(
    tmp_path: Path, copies: list[Seg], rot_deg: float, off: tuple[float, float]
) -> None:
    labels = [("A室", 2500, 2500), ("B室", 7500, 2500)]
    path = _plan(tmp_path / "jamb.dxf", TWO_ROOMS + copies, labels, rot_deg=rot_deg, off=off)
    out = _measure(path)
    assert _rooms(out) == [(("A室",), 25.0), (("B室",), 25.0)], out["rooms"]
    doors = out["door_openings"]
    assert len(doors) == 1, doors
    assert doors[0]["source"] == "virtual_bridge", doors
    assert doors[0]["clear_width_mm"] == pytest.approx(900.0, abs=0.01), doors
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 1, out["rooms_meta"]
    assert not out.get("degraded", False), out.get("degraded_reasons")


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
def test_a_stroke_closing_the_doorway_is_a_wall_not_a_repeat(
    tmp_path: Path, rot_deg: float, off: tuple[float, float]
) -> None:
    # Negative control: a stroke continuing through the jamb (here closing the opening) adds a
    # real wall, so there is no doorway to bridge even with a repeated jamb stroke beside it.
    walls = TWO_ROOMS + [(5000, 1000, 5000, 2000), (5000, 2000, 5000, 2900)]
    labels = [("A室", 2500, 2500), ("B室", 7500, 2500)]
    path = _plan(tmp_path / "closed.dxf", walls, labels, rot_deg=rot_deg, off=off)
    out = _measure(path)
    assert _rooms(out) == [(("A室",), 25.0), (("B室",), 25.0)], out["rooms"]
    assert out["door_openings"] == [], out["door_openings"]
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 0, out["rooms_meta"]


def _cross(half: float) -> list[Seg]:
    return [(2000 - half, 2000, 2000 + half, 2000), (2000, 2000 - half, 2000, 2000 + half)]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize("copies", [2, 3])
def test_a_repeated_floating_mark_shorter_than_a_doorway_carves_no_room(
    tmp_path: Path, copies: int, rot_deg: float, off: tuple[float, float]
) -> None:
    # Both 300 mm strokes of the cross end in open space and are shorter than the 500 mm
    # minimum doorway: their copies are no wall evidence, so they must not cast corner bridges
    # that cut a 2 m x 2 m phantom room out of the hall.  (A single copy is #1316 / #1361.)
    walls = HALL + _cross(150.0) * copies
    path = _plan(tmp_path / "cross.dxf", walls, [("大厅", 6000, 5000)], rot_deg=rot_deg, off=off)
    out = _measure(path)
    assert _rooms(out) == [(("大厅",), 80.0)], out["rooms"]
    assert out["door_openings"] == [], out["door_openings"]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize("half", [300.0, 1000.0], ids=["stroke600", "stroke2000"])
def test_repeating_a_free_standing_wall_stroke_changes_nothing(
    tmp_path: Path, half: float, rot_deg: float, off: tuple[float, float]
) -> None:
    # Wall-layer strokes at least a doorway long are walls in their own right.  Drawing them
    # two or three times in place must give exactly what one copy gives (same rooms, same
    # openings); before #1374 the copies blocked each other's ends and changed the topology.
    def run(copies: int) -> tuple[list, list]:
        walls = HALL + _cross(half) * copies
        name = tmp_path / f"wall_{copies}.dxf"
        path = _plan(name, walls, [("大厅", 6000, 5000)], rot_deg=rot_deg, off=off)
        out = _measure(path)
        doors = sorted((d["source"], round(d["clear_width_mm"], 3)) for d in out["door_openings"])
        return _rooms(out), doors

    single = run(1)
    assert sum(area for _, area in single[0]) == pytest.approx(80.0, abs=0.01), single
    for copies in (2, 3):
        assert run(copies) == single, copies


# 10 m x 5 m split at x = 5000 by a 400 mm pier between two 1500 mm doorways.  The pier is
# shorter than the 500 mm minimum doorway, so it takes the short-repeated-stroke branch.
PIER_ROOMS: list[Seg] = [
    (0, 0, 10000, 0),
    (10000, 0, 10000, 5000),
    (10000, 5000, 0, 5000),
    (0, 5000, 0, 0),
    (5000, 0, 5000, 1000),
    (5000, 4400, 5000, 5000),
]
PIER = [(5000, 2500, 5000, 2900), (5000, 2900, 5000, 2500), (5000, 2500, 5000, 2900)]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize("copies", [2, 3])
def test_a_repeated_short_pier_keeps_both_facing_doorways(
    tmp_path: Path, copies: int, rot_deg: float, off: tuple[float, float]
) -> None:
    # A pier shorter than a doorway drawn two or three times (one copy reversed) still faces a
    # wall end across each doorway.  Its copies may not cast corner rays, but they must keep
    # both facing bridges, so the plan gives exactly what one copy gives: two 25 m2 rooms.
    labels = [("A室", 2500, 2500), ("B室", 7500, 2500)]

    def run(n: int) -> dict:
        walls = PIER_ROOMS + PIER[:n]
        return _measure(_plan(tmp_path / f"pier_{n}.dxf", walls, labels, rot_deg=rot_deg, off=off))

    def doors(out: dict) -> list:
        return sorted((d["source"], round(d["clear_width_mm"], 3)) for d in out["door_openings"])

    single, repeated = run(1), run(copies)
    assert _rooms(single) == [(("A室",), 25.0), (("B室",), 25.0)], single["rooms"]
    assert doors(single) == [("virtual_bridge", 1500.0)] * 2, single["door_openings"]
    assert _rooms(repeated) == _rooms(single), repeated["rooms"]
    assert doors(repeated) == doors(single), repeated["door_openings"]
    assert repeated["rooms_meta"]["virtual_bridges_inserted"] == 2, repeated["rooms_meta"]


FIXTURE_04 = ROOT / "tests" / "fixtures" / "takeoff_bench" / "04_open_doorway_diagonal_room.dxf"


@pytest.mark.parametrize(
    "copies",
    [
        pytest.param([((0, 0), (2000, 0))], id="first-wall"),
        pytest.param([((2000, 0), (800, 0))], id="partial-reversed"),
        pytest.param([((0, 0), (2000, 0)), ((6000, 0), (2900, 0))], id="both-jambs"),
    ],
)
def test_public_04_fixture_keeps_its_office_with_repeated_jamb_walls(
    tmp_path: Path, copies: list[tuple[tuple[float, float], tuple[float, float]]]
) -> None:
    # The public takeoff fixture: one diagonal-cornered office behind a 900 mm open doorway
    # on its bottom wall.  Repeating a jamb wall used to drop the whole 28 m2 room.
    doc = ezdxf.readfile(FIXTURE_04)
    msp = doc.modelspace()
    for a, b in copies:
        msp.add_line(a, b, dxfattribs={"layer": "A-WALL"})
    path = tmp_path / "04_repeated.dxf"
    doc.saveas(path)
    out = _measure(path)
    assert [(r["name"], r["area_m2"]) for r in out["rooms"]] == [("斜角办公室", 28.0)], out["rooms"]
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 1, out["rooms_meta"]
    assert not out.get("degraded", False), out.get("degraded_reasons")
