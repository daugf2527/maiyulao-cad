"""Issue #1833: ``measure --symbols`` must not depend on ENTITIES order.

Eight identical exploded chairs (a 450x450 seat plus a back line, four at 0 deg and four at
180 deg) used to split into two symbol groups when only the upright chairs listed their back
line before the seat. Two order dependencies stacked up: equal-length template segments kept
entity order, so the anchor segment changed, and a wrong located hypothesis (the back line
mapped onto the flipped seat edge, ~45 mm off) that passed the landmark pre-filter claimed the
dedup cell before the exact one and then failed ``min_score``. Every order must now give one
group of 8.
"""
from __future__ import annotations

import json
import os
import random
import subprocess
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return val
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not dbg.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(dbg)


def _line(handle: int, a, b, layer: str = "0") -> str:
    return (
        f"0\nLINE\n5\n{handle:X}\n8\n{layer}\n10\n{a[0]}\n20\n{a[1]}\n30\n0.0\n"
        f"11\n{b[0]}\n21\n{b[1]}\n31\n0.0\n"
    )


def _chair(cx: float, cy: float, rot180: bool):
    s = -1.0 if rot180 else 1.0

    def p(x: float, y: float):
        return (cx + s * x, cy + s * y)

    seat = [
        (p(-225, -225), p(225, -225)),
        (p(225, -225), p(225, 225)),
        (p(225, 225), p(-225, 225)),
        (p(-225, 225), p(-225, -225)),
    ]
    back = (p(-225, 180), p(225, 180))
    return seat, back


WALLS = [
    ((0, 0), (12000, 0)), ((12000, 0), (12000, 8000)), ((12000, 8000), (0, 8000)), ((0, 8000), (0, 0)),
    ((-200, -200), (12200, -200)), ((12200, -200), (12200, 8200)),
    ((12200, 8200), (-200, 8200)), ((-200, 8200), (-200, -200)),
]
SPOTS = [(x, 3000.0, False) for x in (4000, 5000, 6000, 7000)] + [
    (x, 5000.0, True) for x in (4000, 5000, 6000, 7000)
]


def _chair_lines(back_first_for_upright: bool):
    out = []
    for cx, cy, rot in SPOTS:
        seat, back = _chair(cx, cy, rot)
        out.extend([back, *seat] if back_first_for_upright and not rot else [*seat, back])
    return out


def _write(path: Path, chair_lines) -> Path:
    ents, handle = [], 0x100
    for a, b in WALLS:
        ents.append(_line(handle, a, b, "WALL"))
        handle += 1
    for a, b in chair_lines:
        ents.append(_line(handle, a, b))
        handle += 1
    header = "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n"
    path.write_text(header + "0\nSECTION\n2\nENTITIES\n" + "".join(ents) + "0\nENDSEC\n0\nEOF\n")
    return path


def _groups(path: Path) -> list[int]:
    cp = subprocess.run(
        [_cli_bin(), "measure", str(path), "--symbols", "--json"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert cp.returncode == 0, cp.stderr[:800]
    doc = json.loads(cp.stdout)
    return sorted(s["field_count"] for s in doc.get("symbols", []))


@pytest.mark.parametrize("back_first_for_upright", [False, True])
def test_chairs_form_one_group_whatever_the_backrest_order(tmp_path: Path, back_first_for_upright):
    path = _write(tmp_path / f"chairs_{back_first_for_upright}.dxf", _chair_lines(back_first_for_upright))
    assert _groups(path) == [8]


def test_chairs_form_one_group_under_shuffled_entity_order(tmp_path: Path):
    lines = _chair_lines(False)
    rng = random.Random(1833)
    for i in range(4):
        shuffled = lines[:]
        rng.shuffle(shuffled)
        path = _write(tmp_path / f"shuffled_{i}.dxf", shuffled)
        assert _groups(path) == [8], f"shuffle {i}"
