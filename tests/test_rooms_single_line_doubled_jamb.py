"""#1374: `measure --rooms` keeps a single-line doorway bridge when a jamb wall is drawn twice.

A wall stroke duplicated on top of itself (copy-paste without OVERKILL, a PDF double stroke) used
to make both copies count as a junction at the doorway end, so `single_line_door_bridges` saw no
free end there: the doorway bridge was lost and the neighbouring rooms merged or vanished with
`degraded=false`. A collinear stroke that only backs the wall end is the same wall, not a junction.
"""

from __future__ import annotations

import json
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
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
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
    doc = ezdxf.readfile(BENCH_04)
    doc.modelspace().add_line(*dup, dxfattribs={"layer": "A-WALL"})
    path = tmp_path / "bench04_dup.dxf"
    doc.saveas(path)
    out = _rooms(path)
    assert _summary(out) == [("斜角办公室", 28.0)], out.get("rooms")
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 1
    assert not out.get("degraded", False), out.get("degraded_reasons")

