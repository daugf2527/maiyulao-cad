"""Issue #1233: a justified ATTRIB/ATTDEF whose alignment point is explicitly the origin.

DXF group 11 is the anchor of every justification other than left/baseline, and (0, 0) is a
value like any other (the TEXT counterpart is #1206). ``query``, ``inspect`` and ``render``
(including its viewport cull) must all place the label at the alignment point, so a
``--bbox`` around the origin shows the text even though the insertion point lies far away.
A left/baseline attribute has no alignment point and stays at its insertion point.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
Image = pytest.importorskip("PIL.Image")

REPO = Path(__file__).resolve().parents[1]
INSERTION = (-1000.0, 0.0)
VIEW = "--bbox=-100,-50,100,50"
# (halign, valign, anchored at the origin?)
CASES = [
    (1, 0, True),  # Center
    (2, 0, True),  # Right
    (4, 0, True),  # Middle
    (0, 3, True),  # Top left
    (0, 0, False),  # Left baseline: no alignment point
]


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


def _drawing(tmp_path: Path, kind: str, halign: int, valign: int) -> Path:
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    attribs = {"height": 10.0, "halign": halign, "valign": valign}
    if kind == "ATTRIB":
        doc.blocks.new("B")
        ent = msp.add_blockref("B", (0.0, 0.0)).add_attrib("TAG", "HHHHHH", insert=INSERTION, dxfattribs=attribs)
    else:
        ent = msp.add_attdef("TAG", insert=INSERTION, text="HHHHHH", dxfattribs=attribs)
    ent.dxf.align_point = (0.0, 0.0, 0.0)
    path = tmp_path / f"{kind}_{halign}_{valign}.dxf"
    doc.saveas(path)
    return path


def _label(path: Path, kind: str) -> dict:
    ents = json.loads(_run("query", path, "--include-points", "--no-rotate", "--json").stdout)["entities"]
    labels = [e for e in ents if e["etype"] == kind and e.get("text") == "HHHHHH"]
    assert len(labels) == 1, ents
    return labels[0]


def _ink_columns(path: Path, tmp_path: Path) -> list[int]:
    png = tmp_path / f"{path.stem}.png"
    _run("render", path, VIEW, "-o", png)
    im = Image.open(png).convert("L")
    w, h = im.size
    px = im.load()
    bg = px[0, 0]
    return [x for x in range(w) for y in range(h) if abs(px[x, y] - bg) > 60]


@pytest.mark.parametrize("kind", ["ATTRIB", "ATTDEF"])
@pytest.mark.parametrize(("halign", "valign", "at_origin"), CASES)
def test_query_and_render_agree_on_an_origin_alignment_point(tmp_path, kind, halign, valign, at_origin):
    path = _drawing(tmp_path, kind, halign, valign)
    label = _label(path, kind)
    want_x = 0.0 if at_origin else INSERTION[0]
    assert label["points"] == [[want_x, 0.0]], label
    x0, _, x1, _ = label["bbox"]
    assert x0 <= want_x <= x1 and x1 - x0 < 100.0, label

    ink = _ink_columns(path, tmp_path)
    if at_origin:
        # The six 10-unit glyphs are drawn inside the view around the origin, not culled.
        assert ink, f"{kind} {halign}/{valign}: label culled or drawn at the insertion point"
        assert max(ink) - min(ink) > 100, (min(ink), max(ink))
    else:
        assert not ink, f"{kind} left/baseline must stay at its insertion point, outside the view"


def test_inspect_reports_the_attrib_at_the_origin_anchor(tmp_path):
    path = _drawing(tmp_path, "ATTRIB", 1, 0)
    out = json.loads(_run("inspect", path, "--no-rotate", "--json").stdout)
    texts = [t for t in out["inspect"]["texts"] if t.get("text") == "HHHHHH"]
    assert len(texts) == 1, texts
    assert abs(texts[0]["x"]) < 1e-6, texts[0]
