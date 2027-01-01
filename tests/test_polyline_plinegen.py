"""Issue #1243: PLINEGEN (LWPOLYLINE / POLYLINE group 70 bit 128) drives the linetype phase.

Off (AutoCAD's default) each segment starts and ends its own pattern, so the polyline
draws exactly like the same segments as separate LINEs; on, one pattern runs along it.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent
PLINEGEN = 128
# Segment length 8 against a 6 dash / 4 gap pattern: the vertices fall inside the pattern,
# so a phase carried over a vertex differs from one restarted there.
PTS = [(0, 0), (8, 0), (8, 8), (16, 8)]


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).is_file():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/ci/maiyulao-cad",
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = REPO_ROOT / rel
        if cand.is_file():
            return str(cand)
    pytest.skip("maiyulao-cad binary not built")


def _dxf(tmp: Path, kind: str, linetype: str = "DASH64", plinegen: bool = False, closed: bool = False) -> Path:
    doc = ezdxf.new("R2018")
    doc.header["$LTSCALE"] = 1.0
    doc.linetypes.add("DASH64", pattern=[10.0, 6.0, -4.0], description="dash 6 gap 4")
    msp = doc.modelspace()
    attribs = {"linetype": linetype}
    if kind == "lines":
        ring = PTS + PTS[:1] if closed else PTS
        for a, b in zip(ring, ring[1:]):
            msp.add_line(a, b, dxfattribs=attribs)
    else:
        if kind == "lwpolyline":
            entity = msp.add_lwpolyline(PTS, close=closed, dxfattribs=attribs)
        else:
            entity = msp.add_polyline2d(PTS, close=closed, dxfattribs=attribs)
        if plinegen:
            entity.dxf.flags |= PLINEGEN
        assert bool(entity.dxf.flags & PLINEGEN) is plinegen
    path = tmp / f"{kind}_{linetype}_{int(plinegen)}_{int(closed)}.dxf"
    doc.saveas(path)
    return path


def _png(dxf: Path) -> bytes:
    from PIL import Image

    out = dxf.with_suffix(".png")
    proc = subprocess.run(
        [_cad_bin(), "render", str(dxf), "-o", str(out), "--json"],
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    with Image.open(out) as im:
        return im.convert("RGB").tobytes()


@pytest.mark.parametrize("kind", ["lwpolyline", "polyline2d"])
@pytest.mark.parametrize("closed", [False, True])
def test_plinegen_off_draws_like_separate_lines_and_on_differs(tmp_path: Path, kind: str, closed: bool):
    off = _png(_dxf(tmp_path, kind, plinegen=False, closed=closed))
    on = _png(_dxf(tmp_path, kind, plinegen=True, closed=closed))
    lines = _png(_dxf(tmp_path, "lines", closed=closed))
    assert off == lines
    assert on != off


@pytest.mark.parametrize("kind", ["lwpolyline", "polyline2d"])
def test_continuous_linetype_is_unaffected_by_plinegen(tmp_path: Path, kind: str):
    off = _png(_dxf(tmp_path, kind, linetype="CONTINUOUS", plinegen=False))
    on = _png(_dxf(tmp_path, kind, linetype="CONTINUOUS", plinegen=True))
    assert off == on
