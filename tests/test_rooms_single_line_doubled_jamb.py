"""#1374: `measure --rooms` keeps a single-line doorway bridge when a jamb wall is drawn twice.

A wall stroke duplicated on top of itself (copy-paste without OVERKILL, a PDF double stroke) used
to make both copies count as a junction at the doorway end, so `single_line_door_bridges` saw no
free end there: the doorway bridge was lost and the neighbouring rooms merged or vanished with
`degraded=false`. A collinear stroke that only backs the wall end is the same wall, not a junction.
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
BENCH_04 = ROOT / "tests" / "fixtures" / "takeoff_bench" / "04_open_doorway_diagonal_room.dxf"


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).exists():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
        "rust/cadpeek_rs/target/ci/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    if os.environ.get("GITHUB_ACTIONS") == "true":
        # CI builds the CLI and sets MAIYULAO_CAD_BIN before pytest: a missing binary there is a
        # broken job, and skipping would let these #1374 cases go green without running.
        pytest.fail(f"maiyulao-cad binary not found in CI (MAIYULAO_CAD_BIN={env_bin!r})")
    pytest.skip("maiyulao-cad binary not built")


def _rooms(path: Path) -> dict:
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


def _summary(out: dict) -> list[tuple[str | None, float]]:
    return sorted((r.get("name"), round(r.get("area_m2") or 0.0, 1)) for r in out.get("rooms", []))


Seg = tuple[tuple[float, float], tuple[float, float]]


def _two_rooms(tmp_path: Path, extra: list[Seg], tag: str) -> Path:
    doc = ezdxf.new(units=4)  # mm
    msp = doc.modelspace()
    wall = {"layer": "A-WALL"}
    pts = [(0, 0), (10000, 0), (10000, 5000), (0, 5000)]
    for a, b in zip(pts, pts[1:] + pts[:1]):
        msp.add_line(a, b, dxfattribs=wall)
    # Single-line partition with a 900 mm open doorway [2000..2900].
    msp.add_line((5000, 0), (5000, 2000), dxfattribs=wall)
    msp.add_line((5000, 2900), (5000, 5000), dxfattribs=wall)
    for a, b in extra:
        msp.add_line(a, b, dxfattribs=wall)
    msp.add_text("A室", dxfattribs={"layer": "A-ANNO", "height": 300, "insert": (1000, 1000)})
    msp.add_text("B室", dxfattribs={"layer": "A-ANNO", "height": 300, "insert": (7000, 1000)})
    path = tmp_path / f"two_rooms_{tag}.dxf"
    doc.saveas(path)
    return path


@pytest.mark.parametrize(
    "extra",
    [
        pytest.param([], id="no-duplicate"),
        pytest.param([((5000, 1000), (5000, 2000))], id="lower-jamb-partial"),
        pytest.param([((5000, 2000), (5000, 1000))], id="lower-jamb-reversed"),
        pytest.param([((5000, 0), (5000, 2000))], id="lower-jamb-full"),
        pytest.param([((5000, 2900), (5000, 4000))], id="upper-jamb-partial"),
        pytest.param([((5000, 1000), (5000, 2000)), ((5000, 2900), (5000, 5000))], id="both-jambs"),
        pytest.param([((5000, 500), (5000, 1500))], id="control-mid-overlap"),
        pytest.param([((0, 0), (10000, 0))], id="control-outer-wall"),
        # A collinear stroke running past the jamb is a real continuation, not a backing copy.
        pytest.param([((5000, 1000), (5000, 2500))], id="control-runs-past-jamb"),
    ],
)
def test_doubled_jamb_keeps_doorway_bridge(tmp_path: Path, extra: list[Seg]) -> None:
    out = _rooms(_two_rooms(tmp_path, extra, str(abs(hash(tuple(extra))))))
    assert _summary(out) == [("A室", 25.0), ("B室", 25.0)], out.get("rooms")
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 1
    assert not out.get("degraded", False), out.get("degraded_reasons")


@pytest.mark.parametrize(
    "dup",
    [
        pytest.param(((0, 0), (2000, 0)), id="left-of-doorway"),
        pytest.param(((6000, 0), (2900, 0)), id="right-of-doorway-reversed"),
    ],
)
def test_bench_04_doubled_doorway_wall_keeps_room(tmp_path: Path, dup: Seg) -> None:
    assert BENCH_04.is_file(), f"takeoff bench fixture missing: {BENCH_04}"
    doc = ezdxf.readfile(BENCH_04)
    doc.modelspace().add_line(*dup, dxfattribs={"layer": "A-WALL"})
    path = tmp_path / "bench04_dup.dxf"
    doc.saveas(path)
    out = _rooms(path)
    assert _summary(out) == [("斜角办公室", 28.0)], out.get("rooms")
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 1
    assert not out.get("degraded", False), out.get("degraded_reasons")



# --- Rigid-motion coverage and floating marks (review of #1422; cases carried over from #1385) ---


Line = tuple[float, float, float, float]

TWO_ROOMS: list[Line] = [
    (0, 0, 10000, 0),
    (10000, 0, 10000, 5000),
    (10000, 5000, 0, 5000),
    (0, 5000, 0, 0),
    (5000, 0, 5000, 2000),
    (5000, 2900, 5000, 5000),
]
HALL: list[Line] = [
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


def _plan(
    path: Path,
    walls: list[Line],
    labels: list[tuple[str, float, float]],
    rot_deg: float,
    off: tuple[float, float],
) -> Path:
    c, s = math.cos(math.radians(rot_deg)), math.sin(math.radians(rot_deg))

    def t(x: float, y: float) -> tuple[float, float]:
        return (x * c - y * s + off[0], x * s + y * c + off[1])

    doc = ezdxf.new(units=4)  # mm
    msp = doc.modelspace()
    for x0, y0, x1, y1 in walls:
        msp.add_line(t(x0, y0), t(x1, y1), dxfattribs={"layer": "A-WALL"})
    for name, x, y in labels:
        msp.add_text(name, dxfattribs={"layer": "A-ANNO", "height": 250, "insert": t(x, y)})
    doc.saveas(path)
    return path


def _labelled(out: dict) -> list[tuple[tuple[str, ...], float]]:
    return sorted(
        (tuple(sorted(r.get("labels") or [])), round(r.get("area_m2") or 0.0, 1)) for r in out["rooms"]
    )


def _doors(out: dict) -> list[tuple[str, float]]:
    return sorted((d["source"], round(d["clear_width_mm"], 3)) for d in out["door_openings"])


ROOM_LABELS = [("A室", 2500, 2500), ("B室", 7500, 2500)]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize(
    "copies",
    [
        pytest.param([(5000, 2000, 5000, 1000)], id="partial-reversed"),
        pytest.param([(5000, 2000, 5000, 0)], id="full-reversed"),
        pytest.param([(5000, 1000, 5000, 2000), (5000, 2900, 5000, 4000)], id="both-jambs"),
        pytest.param([(5000, 1990, 5000, 2000), (5000, 0, 5000, 2000)], id="short-and-full"),
        pytest.param([(5000, 5000, 5000, 2900), (5000, 0, 5000, 2000), (5000, 2000, 5000, 0)], id="many"),
    ],
)
def test_repeated_jamb_strokes_keep_one_900mm_bridge_under_rigid_motion(
    tmp_path: Path, copies: list[Line], rot_deg: float, off: tuple[float, float]
) -> None:
    out = _rooms(_plan(tmp_path / "jamb.dxf", TWO_ROOMS + copies, ROOM_LABELS, rot_deg, off))
    assert _labelled(out) == [(("A室",), 25.0), (("B室",), 25.0)], out["rooms"]
    assert _doors(out) == [("virtual_bridge", 900.0)], out["door_openings"]
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 1, out["rooms_meta"]
    assert not out.get("degraded", False), out.get("degraded_reasons")


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
def test_stroke_closing_the_doorway_is_a_wall_not_a_backing_copy(
    tmp_path: Path, rot_deg: float, off: tuple[float, float]
) -> None:
    # Negative control: next to a repeated jamb stroke, a stroke continuing through the jamb and
    # closing the opening is a real wall, so there is no doorway left to bridge.
    walls = TWO_ROOMS + [(5000, 1000, 5000, 2000), (5000, 2000, 5000, 2900)]
    out = _rooms(_plan(tmp_path / "closed.dxf", walls, ROOM_LABELS, rot_deg, off))
    assert _labelled(out) == [(("A室",), 25.0), (("B室",), 25.0)], out["rooms"]
    assert out["door_openings"] == [], out["door_openings"]
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 0, out["rooms_meta"]


def _cross(half: float) -> list[Line]:
    return [(2000 - half, 2000, 2000 + half, 2000), (2000, 2000 - half, 2000, 2000 + half)]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize("copies", [2, 3])
def test_repeated_floating_cross_shorter_than_a_doorway_carves_no_room(
    tmp_path: Path, copies: int, rot_deg: float, off: tuple[float, float]
) -> None:
    # A 300 mm symbol cross drawn 2-3 times in place: both strokes dangle at both ends and are
    # shorter than the narrowest doorway, so their copies are no wall evidence and must not cast
    # corner bridges that cut a 2 m x 2 m phantom room out of the 80 m2 hall.
    walls = HALL + _cross(150.0) * copies
    out = _rooms(_plan(tmp_path / "cross.dxf", walls, [("大厅", 6000, 5000)], rot_deg, off))
    assert _labelled(out) == [(("大厅",), 80.0)], out["rooms"]
    assert out["door_openings"] == [], out["door_openings"]


@pytest.mark.parametrize(("rot_deg", "off"), TRANSFORMS)
@pytest.mark.parametrize("half", [300.0, 1000.0], ids=["stroke600", "stroke2000"])
def test_repeating_a_doorway_long_free_stroke_changes_nothing(
    tmp_path: Path, half: float, rot_deg: float, off: tuple[float, float]
) -> None:
    # Wall-layer strokes at least a doorway long are walls in their own right: two or three copies
    # in place give exactly what one copy gives (same rooms, same openings).
    def run(copies: int) -> tuple[list, list]:
        walls = HALL + _cross(half) * copies
        path = _plan(tmp_path / f"wall_{copies}.dxf", walls, [("大厅", 6000, 5000)], rot_deg, off)
        out = _rooms(path)
        return _labelled(out), _doors(out)

    single = run(1)
    assert sum(area for _, area in single[0]) == pytest.approx(80.0, abs=0.1), single
    for copies in (2, 3):
        assert run(copies) == single, copies
