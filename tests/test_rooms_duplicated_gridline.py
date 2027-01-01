"""#1433: `measure --rooms` keeps filtering an overhanging gridline that is drawn more than once.

A single-line axis crossing both outer walls with free tails on both ends is a gridline, not a
partition. Copied in place (copy-paste without OVERKILL, reversed, or a slightly longer copy), each
copy used to count as a junction at the other's ends, so the gridline split an 80 m² hall into two
40 m² rooms with `degraded=false`. A partition that ends on the outer walls must still split it.
"""

from __future__ import annotations

import json
import os
import subprocess
from itertools import pairwise
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent

Seg = tuple[tuple[float, float], tuple[float, float]]
AXIS: Seg = ((5000, -1000), (5000, 9000))
PARTITION: Seg = ((5000, 0), (5000, 8000))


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
    pytest.skip("maiyulao-cad binary not built")


def _hall(tmp_path: Path, extra: list[Seg], labels: list[tuple[str, float]], tag: str) -> Path:
    # 0-layer single-line plan, as in the issue: no wall layer, the room label is the arch signal.
    doc = ezdxf.new("R2010", units=4)  # mm
    msp = doc.modelspace()
    pts = [(0, 0), (10000, 0), (10000, 8000), (0, 8000), (0, 0)]
    for a, b in pairwise(pts):
        msp.add_line(a, b)
    for a, b in extra:
        msp.add_line(a, b)
    for name, x in labels:
        msp.add_text(name, height=250).set_placement((x, 3000))
    path = tmp_path / f"hall_{tag}.dxf"
    doc.saveas(path)
    return path


def _rooms(path: Path) -> dict:
    proc = subprocess.run(
        [_cad_bin(), "measure", str(path), "--rooms", "--json"],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    return json.loads(proc.stdout)


def _summary(out: dict) -> list[tuple[str | None, float]]:
    return sorted(
        ((r.get("name"), round(r.get("area_m2") or 0.0, 1)) for r in out.get("rooms", [])),
        key=lambda r: (r[0] is None, r[0] or "", r[1]),
    )


@pytest.mark.parametrize(
    "extra",
    [
        pytest.param([AXIS], id="axis-once"),
        pytest.param([AXIS, AXIS], id="axis-twice"),
        pytest.param([AXIS, (AXIS[1], AXIS[0])], id="axis-reversed-copy"),
        pytest.param([AXIS, AXIS, AXIS], id="axis-thrice"),
        pytest.param([AXIS, ((5000, -1500), (5000, 9500))], id="axis-longer-copy"),
        pytest.param([AXIS, ((5001, -1000), (5001, 9000))], id="axis-copy-1mm-off"),
    ],
)
def test_duplicated_overhanging_gridline_keeps_one_hall(tmp_path: Path, extra: list[Seg]) -> None:
    out = _rooms(_hall(tmp_path, extra, [("大厅", 2100)], str(len(extra)) + str(abs(hash(tuple(extra))))))
    assert _summary(out) == [("大厅", 80.0)], out.get("rooms")
    assert out["rooms_meta"]["virtual_bridges_inserted"] == 0


@pytest.mark.parametrize(
    "extra",
    [
        pytest.param([PARTITION], id="partition-once"),
        pytest.param([PARTITION, PARTITION], id="partition-twice"),
        pytest.param([PARTITION, (PARTITION[1], PARTITION[0])], id="partition-reversed-copy"),
    ],
)
def test_partition_ending_on_outer_walls_still_splits(tmp_path: Path, extra: list[Seg]) -> None:
    labels = [("大厅", 2100), ("小厅", 7100)]
    out = _rooms(_hall(tmp_path, extra, labels, "p" + str(len(extra)) + str(abs(hash(tuple(extra))))))
    assert _summary(out) == [("大厅", 40.0), ("小厅", 40.0)], out.get("rooms")
