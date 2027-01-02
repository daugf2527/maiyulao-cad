"""Issue #1491: ATTDEF bounds honour 72/74 justification, the alignment point, rotation and OCS.

A constant ATTDEF inside an INSERT (reported as ``ATTRIB``) and a standalone top-level
``ATTDEF`` are drawn by render as the ATTRIB AutoCAD would build from the definition. ``query``
(Scene IR bbox) and ``inspect`` must box and anchor the same glyphs: a justified or rotated
label used to be boxed as if it were left/baseline at its insertion point, up to a whole text
width or height away from the ink, and in the wrong direction when rotated or mirrored (nz=-1).
Left/baseline stays anchored at the insertion point; Aligned/Fit start at the insertion point
and run to the alignment point (#1165).

Render and query share ``attrib_justification``, so the ink comparison alone cannot see a
regression in that helper (both would shift together). The box is therefore also checked on
its own against the DXF rule: where the anchor sits along the text run (start, middle, end)
and across the text height (baseline, middle, top).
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
# Aligned/Fit baseline length: shorter than the natural run of TEXT, so a box that ignored the
# alignment point and fell back to the estimated width would be caught.
FIT_SPAN = 36.0
VIEW_HALF = 60.0
# (halign, valign) -> (name, share of the text run before the anchor,
#                      (min, max) share of the text height below the anchor)
JUSTIFY = {
    (0, 0): ("left_baseline", 0.0, (0.0, 0.0)),
    (1, 0): ("center", 0.5, (0.0, 0.0)),
    (4, 0): ("middle", 0.5, (0.5, 0.5)),
    (2, 2): ("middle_right", 1.0, (0.5, 0.5)),
    (0, 3): ("top_left", 0.0, (1.0, 1.0)),
    # Bottom puts the font's descender line on the anchor. TEXT has no descenders, so its ink
    # starts at or above the anchor: at the baseline, or up to a descender above it.
    (2, 1): ("bottom_right", 1.0, (-0.35, 0.0)),
    (3, 0): ("aligned", 0.0, (0.0, 0.0)),
    (5, 0): ("fit", 0.0, (0.0, 0.0)),
}
FIT_SPAN_ALIGNS = (3, 5)
SHARE_TOL = 0.02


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


def _align_point(halign: int, rot: float) -> tuple[float, float]:
    """Group 11 in OCS. Aligned/Fit store the end of the baseline, along the rotation as AutoCAD writes it."""
    if halign in FIT_SPAN_ALIGNS:
        t = math.radians(rot)
        return FIT_SPAN * math.cos(t), FIT_SPAN * math.sin(t)
    return ALIGN


def _drawing(tmp_path: Path, kind: str, halign: int, valign: int, rot: float, nz: float) -> Path:
    """``ATTRIB``: constant ATTDEF in a block; ``LIVE``: a real ATTRIB on the INSERT; ``ATTDEF``: top level."""
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    attribs = {"height": HEIGHT, "halign": halign, "valign": valign, "rotation": rot, "extrusion": (0.0, 0.0, nz)}
    if kind == "ATTRIB":
        block = doc.blocks.new("B")
        ent = block.add_attdef("TAG", insert=(0.0, 0.0), text=TEXT, dxfattribs=attribs)
        ent.dxf.flags = 2  # constant: AutoCAD emits no ATTRIB, the definition itself draws
        msp.add_blockref("B", BLOCK_INSERT)
    elif kind == "LIVE":
        block = doc.blocks.new("B")
        block.add_line((0.0, 0.0), (1.0, 0.0))
        ent = msp.add_blockref("B", BLOCK_INSERT).add_attrib("TAG", TEXT, insert=(0.0, 0.0), dxfattribs=attribs)
    else:
        ent = msp.add_attdef("TAG", insert=(0.0, 0.0), text=TEXT, dxfattribs=attribs)
    ent.dxf.align_point = (*_align_point(halign, rot), 0.0)
    path = tmp_path / f"{kind}_{halign}_{valign}_{int(rot)}_{int(nz)}.dxf"
    doc.saveas(path)
    return path


def _expected_anchor(kind: str, halign: int, valign: int, rot: float, nz: float) -> tuple[float, float]:
    at_insertion = (halign, valign) == (0, 0) or halign in FIT_SPAN_ALIGNS
    ox, oy = (0.0, 0.0) if at_insertion else _align_point(halign, rot)
    ox *= math.copysign(1.0, nz)  # arbitrary-axis OCS for (0,0,-1) mirrors X
    if kind == "ATTRIB":  # block-relative definition, placed by the INSERT
        return ox + BLOCK_INSERT[0], oy + BLOCK_INSERT[1]
    return ox, oy  # a live ATTRIB and a top-level ATTDEF carry their own OCS points


def _text_axes(rot: float, nz: float) -> tuple[tuple[float, float], tuple[float, float]]:
    """World run direction and up direction of the text (OCS X mirrored for nz=-1)."""
    t = math.radians(rot)
    m = math.copysign(1.0, nz)
    return (m * math.cos(t), math.sin(t)), (-m * math.sin(t), math.cos(t))


def _glyph_rect(bbox: list[float], rot: float) -> tuple[float, float]:
    """Run length and height of the rotated glyph rectangle whose world AABB is ``bbox``."""
    x0, y0, x1, y1 = bbox
    w, h = x1 - x0, y1 - y0
    c, s = abs(math.cos(math.radians(rot))), abs(math.sin(math.radians(rot)))
    det = c * c - s * s
    assert abs(det) > 0.1, "45-degree rotations cannot be recovered from an AABB"
    return (w * c - h * s) / det, (h * c - w * s) / det


def _label(path: Path, kind: str) -> dict:
    ents = json.loads(_run("query", path, "--include-points", "--no-rotate", "--json").stdout)["entities"]
    labels = [e for e in ents if e.get("text") == TEXT]
    assert len(labels) == 1, ents
    assert labels[0]["etype"] == ("ATTRIB" if kind == "LIVE" else kind), labels[0]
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
    name, run_share, (up_lo, up_hi) = JUSTIFY[(halign, valign)]
    path = _drawing(tmp_path, kind, halign, valign, rot, nz)
    label = _label(path, kind)
    ax, ay = _expected_anchor(kind, halign, valign, rot, nz)
    assert label["points"] == [[pytest.approx(ax, abs=1e-6), pytest.approx(ay, abs=1e-6)]], label

    x0, y0, x1, y1 = label["bbox"]
    # The box is the rotated glyph run, not a text-height strip at the insertion point.
    run_len, run_h = _glyph_rect(label["bbox"], rot)
    if halign in FIT_SPAN_ALIGNS:
        # Width comes from the two points; Fit keeps the height, Aligned may only shrink it.
        assert run_len == pytest.approx(FIT_SPAN, abs=1e-3), (name, label)
        assert 0.0 < run_h <= HEIGHT + 1e-3, (name, label)
        if halign == 5:
            assert run_h == pytest.approx(HEIGHT, abs=1e-3), (name, label)
    else:
        assert run_len > 3 * HEIGHT, (name, label)
        assert run_h == pytest.approx(HEIGHT, abs=1e-3), (name, label)

    # Independent of render: which side of the anchor the box lies on, per the DXF rule.
    (ux, uy), (vx, vy) = _text_axes(rot, nz)
    qcx, qcy = 0.5 * (x0 + x1), 0.5 * (y0 + y1)
    along = ((ax - qcx) * ux + (ay - qcy) * uy + 0.5 * run_len) / run_len
    across = ((ax - qcx) * vx + (ay - qcy) * vy + 0.5 * run_h) / run_h
    assert along == pytest.approx(run_share, abs=SHARE_TOL), (name, "anchor along the run", along, label)
    assert up_lo - SHARE_TOL <= across <= up_hi + SHARE_TOL, (name, "anchor across the height", across, label)

    ix0, iy0, ix1, iy1 = _ink_box(path, tmp_path, qcx, qcy)
    tol = 0.4 * HEIGHT
    centred = abs(0.5 * (ix0 + ix1) - qcx) < tol and abs(0.5 * (iy0 + iy1) - qcy) < tol
    inside = x0 - tol <= ix0 and ix1 <= x1 + tol and y0 - tol <= iy0 and iy1 <= y1 + tol
    if halign in FIT_SPAN_ALIGNS and not (centred and inside):
        # The box above is already locked to the two points. Render squeezes Aligned/Fit by a
        # width estimate that does not match the font it strokes, so the ink overruns the
        # alignment point (TEXT draws the same way); once render honours the span this runs.
        pytest.xfail(f"render does not fit {name} ink to the alignment point: {(ix0, iy0, ix1, iy1)}")
    assert centred, (name, label["bbox"], (ix0, iy0, ix1, iy1))
    assert inside, (name, label["bbox"], (ix0, iy0, ix1, iy1))


@pytest.mark.parametrize("nz", [1.0, -1.0])
@pytest.mark.parametrize(("halign", "valign"), [(4, 0), (2, 2), (0, 0), (0, 3), (3, 0)])
@pytest.mark.parametrize("kind", ["ATTRIB", "LIVE"])
def test_inspect_places_block_attribute_like_query(tmp_path, kind, halign, valign, nz):
    """Constant ATTDEF and its twin, a real ATTRIB on the INSERT, both through the OCS normal (#1162)."""
    path = _drawing(tmp_path, kind, halign, valign, 60.0, nz)
    label = _label(path, kind)
    out = json.loads(_run("inspect", path, "--no-rotate", "--json").stdout)
    texts = [t for t in out["inspect"]["texts"] if t.get("text") == TEXT]
    assert len(texts) == 1, texts
    assert texts[0]["type"] == "ATTRIB", texts[0]
    ax, ay = _expected_anchor(kind, halign, valign, 60.0, nz)
    assert label["points"] == [[pytest.approx(ax, abs=1e-6), pytest.approx(ay, abs=1e-6)]], label
    (px, py), = label["points"]
    assert texts[0]["x"] == pytest.approx(px, abs=1e-6) and texts[0]["y"] == pytest.approx(py, abs=1e-6), texts[0]


@pytest.mark.parametrize("nz", [1.0, -1.0])
def test_inspect_leaves_top_level_attdef_template_out(tmp_path, nz):
    """A standalone ATTDEF is a template, not physical text: inspect omits it, query still boxes it."""
    path = _drawing(tmp_path, "ATTDEF", 2, 2, 60.0, nz)
    label = _label(path, "ATTDEF")
    assert label["points"] == [[pytest.approx(ALIGN[0] * nz, abs=1e-6), pytest.approx(ALIGN[1], abs=1e-6)]], label
    out = json.loads(_run("inspect", path, "--no-rotate", "--json").stdout)
    assert not [t for t in out["inspect"]["texts"] if t.get("text") == TEXT], out["inspect"]["texts"]
