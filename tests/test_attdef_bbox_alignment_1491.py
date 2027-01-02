"""Issue #1491: ATTDEF bounds honour 72/74 justification, the alignment point, rotation and OCS.

A constant ATTDEF inside an INSERT (reported as ``ATTRIB``) and a standalone top-level
``ATTDEF`` are drawn by render as the ATTRIB AutoCAD would build from the definition. ``query``
(Scene IR bbox) and ``inspect`` must box and anchor the same glyphs: a justified or rotated
label used to be boxed as if it were left/baseline at its insertion point, up to a whole text
width or height away from the ink, and in the wrong direction when rotated or mirrored (nz=-1).
Left/baseline stays anchored at the insertion point.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
Image = pytest.importorskip("PIL.Image")

REPO = Path(__file__).resolve().parents[1]
TEXT = "HHHHHH"
HEIGHT = 10.0
BLOCK_INSERT = (100.0, 50.0)
ALIGN = (30.0, 20.0)
VIEW_HALF = 60.0
# (halign, valign) -> justification name
JUSTIFY = {(0, 0): "left_baseline", (1, 0): "center", (4, 0): "middle", (2, 2): "middle_right"}


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return val
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not dbg.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(dbg)


def _run(*args: object) -> subprocess.CompletedProcess:
    cp = subprocess.run([_cli_bin(), *map(str, args)], capture_output=True, text=True, timeout=60, check=False)
    assert cp.returncode == 0, f"CLI failed args={args}\nstdout={cp.stdout}\nstderr={cp.stderr}"
    return cp


def _drawing(tmp_path: Path, kind: str, halign: int, valign: int, rot: float, nz: float) -> Path:
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    attribs = {"height": HEIGHT, "halign": halign, "valign": valign, "rotation": rot, "extrusion": (0.0, 0.0, nz)}
    if kind == "ATTRIB":
        block = doc.blocks.new("B")
        ent = block.add_attdef("TAG", insert=(0.0, 0.0), text=TEXT, dxfattribs=attribs)
        ent.dxf.flags = 2  # constant: AutoCAD emits no ATTRIB, the definition itself draws
        msp.add_blockref("B", BLOCK_INSERT)
    else:
        ent = msp.add_attdef("TAG", insert=(0.0, 0.0), text=TEXT, dxfattribs=attribs)
    ent.dxf.align_point = (*ALIGN, 0.0)
    path = tmp_path / f"{kind}_{halign}_{valign}_{int(rot)}_{int(nz)}.dxf"
    doc.saveas(path)
    return path


def _expected_anchor(kind: str, halign: int, valign: int, nz: float) -> tuple[float, float]:
    ox, oy = (0.0, 0.0) if (halign, valign) == (0, 0) else ALIGN
    ox *= math.copysign(1.0, nz)  # arbitrary-axis OCS for (0,0,-1) mirrors X
    if kind == "ATTRIB":
        return ox + BLOCK_INSERT[0], oy + BLOCK_INSERT[1]
    return ox, oy


def _label(path: Path, kind: str) -> dict:
    ents = json.loads(_run("query", path, "--include-points", "--no-rotate", "--json").stdout)["entities"]
    labels = [e for e in ents if e.get("text") == TEXT]
    assert len(labels) == 1, ents
    assert labels[0]["etype"] == kind, labels[0]
    return labels[0]


def _ink_box(path: Path, tmp_path: Path, cx: float, cy: float) -> tuple[float, float, float, float]:
    png = tmp_path / f"{path.stem}.png"
    r = VIEW_HALF
    _run("render", path, f"--bbox={cx - r},{cy - r},{cx + r},{cy + r}", "-o", png)
    im = Image.open(png).convert("L")
    w, h = im.size
    assert w == h, (w, h)
    px = im.load()
    bg = px[0, 0]
    ink = [(x, y) for x in range(w) for y in range(h) if abs(px[x, y] - bg) > 60]
    assert ink, f"{path.stem}: nothing drawn around the queried box"
    s = w / (2 * r)
    xs = [x for x, _ in ink]
    ys = [y for _, y in ink]
    return (cx - r + min(xs) / s, cy + r - max(ys) / s, cx - r + max(xs) / s, cy + r - min(ys) / s)


@pytest.mark.parametrize("nz", [1.0, -1.0])
@pytest.mark.parametrize("rot", [0.0, 60.0])
@pytest.mark.parametrize(("halign", "valign"), list(JUSTIFY))
@pytest.mark.parametrize("kind", ["ATTRIB", "ATTDEF"])
def test_attdef_query_box_matches_rendered_glyphs(tmp_path, kind, halign, valign, rot, nz):
    path = _drawing(tmp_path, kind, halign, valign, rot, nz)
    label = _label(path, kind)
    ax, ay = _expected_anchor(kind, halign, valign, nz)
    assert label["points"] == [[pytest.approx(ax, abs=1e-6), pytest.approx(ay, abs=1e-6)]], label

    x0, y0, x1, y1 = label["bbox"]
    # The box is the rotated glyph run, not a text-height strip at the insertion point.
    width = math.hypot(x1 - x0, y1 - y0)
    assert width > 3 * HEIGHT, label
    qcx, qcy = 0.5 * (x0 + x1), 0.5 * (y0 + y1)

    ix0, iy0, ix1, iy1 = _ink_box(path, tmp_path, qcx, qcy)
    tol = 0.4 * HEIGHT
    assert abs(0.5 * (ix0 + ix1) - qcx) < tol and abs(0.5 * (iy0 + iy1) - qcy) < tol, (
        JUSTIFY[(halign, valign)], label["bbox"], (ix0, iy0, ix1, iy1))
    assert x0 - tol <= ix0 and ix1 <= x1 + tol and y0 - tol <= iy0 and iy1 <= y1 + tol, (
        label["bbox"], (ix0, iy0, ix1, iy1))


@pytest.mark.parametrize(("halign", "valign"), [(4, 0), (2, 2), (0, 0)])
def test_inspect_places_constant_attdef_like_query(tmp_path, halign, valign):
    path = _drawing(tmp_path, "ATTRIB", halign, valign, 60.0, 1.0)
    label = _label(path, "ATTRIB")
    out = json.loads(_run("inspect", path, "--no-rotate", "--json").stdout)
    texts = [t for t in out["inspect"]["texts"] if t.get("text") == TEXT]
    assert len(texts) == 1, texts
    (px, py), = label["points"]
    assert texts[0]["x"] == pytest.approx(px, abs=1e-6) and texts[0]["y"] == pytest.approx(py, abs=1e-6), texts[0]
