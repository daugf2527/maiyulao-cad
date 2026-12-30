"""Issue #1084: TEXT / ATTRIB under a mirroring OCS (normal -Z) must stay on its true side.

AutoCAD places the glyphs of an OCS (0, 0, -1) TEXT along WCS -X from its insertion point. Hark
shows such text readable (like ``MIRRTEXT = 0``): the baseline turns around and the horizontal
justification swaps, so ``query`` bounds and the rendered label must land exactly where the
mirror image of the same +Z text lands, while ``rotation_deg`` keeps the true advance.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf import bbox as ezbbox
from ezdxf.enums import TextEntityAlignment

REPO = Path(__file__).resolve().parents[1]

ALIGNS = {
    "left": TextEntityAlignment.LEFT,
    "right": TextEntityAlignment.RIGHT,
    "center": TextEntityAlignment.CENTER,
    "middle": TextEntityAlignment.MIDDLE,
    "top_left": TextEntityAlignment.TOP_LEFT,
    "fit": TextEntityAlignment.FIT,
}


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return val
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not dbg.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(dbg)


def _run(*args: object) -> dict:
    cp = subprocess.run([_cli_bin(), *map(str, args)], capture_output=True, text=True, timeout=60, check=False)
    assert cp.returncode == 0, f"CLI failed args={args}\nstdout={cp.stdout}\nstderr={cp.stderr}"
    return json.loads(cp.stdout)


def _query(path: Path) -> list[dict]:
    return _run("query", path, "--json")["entities"]


def _mirror(b: list[float]) -> list[float]:
    """Mirror an axis-aligned box about the WCS Y axis."""
    return [-b[2], b[1], -b[0], b[3]]


def _add_text(msp, nz: float, scale: float, rot: float, align: str, name: str):
    text = msp.add_text(
        name,
        dxfattribs={"height": 2.0 * scale, "rotation": rot, "extrusion": (0.0, 0.0, nz)},
    )
    p1 = (50.0 * scale, 5.0 * scale)
    p2 = (70.0 * scale, 5.0 * scale) if align == "fit" else None
    text.set_placement(p1, p2, align=ALIGNS[align])
    return text


def _pair_drawing(tmp_path: Path, scale: float, rot: float, align: str) -> tuple[Path, list]:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    ents = [_add_text(msp, nz, scale, rot, align, "MIRABC") for nz in (1.0, -1.0)]
    # A symmetric frame so rendered pixels mirror about the image centre.
    msp.add_line((-100.0 * scale, -30.0 * scale), (100.0 * scale, 30.0 * scale))
    path = tmp_path / f"pair_{align}_{rot:g}_{scale:g}.dxf"
    doc.saveas(path)
    return path, ents


@pytest.mark.parametrize("scale", [1e-4, 1.0, 1e5])
@pytest.mark.parametrize("rot", [0.0, 30.0, 270.0])
@pytest.mark.parametrize("align", sorted(ALIGNS))
def test_mirrored_text_query_bbox_is_mirror_of_plus_z(tmp_path, scale, rot, align):
    path, ents = _pair_drawing(tmp_path, scale, rot, align)
    by_handle = {e["handle_hex"].upper(): e for e in _query(path) if e["etype"] == "TEXT"}
    pos, neg = (by_handle[t.dxf.handle.upper()] for t in ents)
    tol = 1e-9 * max(scale, 1.0) * 100.0
    assert neg["bbox"] == pytest.approx(_mirror(pos["bbox"]), abs=tol), (pos, neg)
    # rotation_deg keeps the true WCS advance (+Z rot r mirrors to 180 - r).
    delta = (neg["rotation_deg"] - (180.0 - rot)) % 360.0
    assert min(delta, 360.0 - delta) < 1e-6, (pos["rotation_deg"], neg["rotation_deg"])
    # Independent reference: ezdxf puts the -Z box on the same side of the anchor as ours.
    ref = ezbbox.extents([ents[1]], fast=False)
    ours_cx = 0.5 * (neg["bbox"][0] + neg["bbox"][2])
    ref_cx = 0.5 * (ref.extmin.x + ref.extmax.x)
    anchor_x = ents[1].ocs().to_wcs(ents[1].get_placement()[1]).x
    assert (ours_cx - anchor_x) * (ref_cx - anchor_x) >= -1e-12 * scale, (neg["bbox"], ref)


def test_mirrored_left_text_lies_on_minus_x_side_like_autocad(tmp_path):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_text("ABCDEFG", dxfattribs={"insert": (50, 0, 0), "height": 2, "extrusion": (0, 0, -1)})
    path = tmp_path / "neg_z_left.dxf"
    doc.saveas(path)
    (ent,) = [e for e in _query(path) if e["etype"] == "TEXT"]
    x0, y0, x1, y1 = ent["bbox"]
    assert x1 == pytest.approx(-50.0, abs=1e-9)
    assert x0 < -50.0 - 1.0
    assert (y0, y1) == pytest.approx((0.0, 2.0), abs=1e-9)
    assert ent["rotation_deg"] == pytest.approx(180.0, abs=1e-9)


def test_mirrored_text_nested_inserts_keep_side(tmp_path):
    doc = ezdxf.new("R2010")
    inner = doc.blocks.new("INNER")
    inner.add_text("NEST", dxfattribs={"insert": (50, 0, 0), "height": 2, "extrusion": (0, 0, -1)})
    outer = doc.blocks.new("OUTER")
    outer.add_blockref("INNER", (0, 0))
    msp = doc.modelspace()
    msp.add_text("NEST", dxfattribs={"insert": (50, 0, 0), "height": 2, "extrusion": (0, 0, -1)})
    msp.add_blockref("OUTER", (1000, 0))
    path = tmp_path / "nested.dxf"
    doc.saveas(path)
    boxes = sorted((e["bbox"] for e in _query(path) if e.get("text") == "NEST"), key=lambda b: b[0])
    assert len(boxes) == 2
    top, nested = boxes
    assert top[2] == pytest.approx(-50.0, abs=1e-9)
    assert nested == pytest.approx([top[0] + 1000, top[1], top[2] + 1000, top[3]], abs=1e-9)


@pytest.mark.parametrize("halign", [0, 1, 2])
def test_mirrored_attrib_bbox_is_mirror_of_plus_z(tmp_path, halign):
    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("B")
    blk.add_attdef("TAG", (0, 0), dxfattribs={"height": 2})
    msp = doc.modelspace()
    handles = []
    for nz in (1.0, -1.0):
        ins = msp.add_blockref("B", (0, 0, 0), dxfattribs={"extrusion": (0, 0, nz)})
        att = ins.add_attrib(
            "TAG",
            "ATTVAL",
            (50, 10),
            dxfattribs={"height": 2, "extrusion": (0, 0, nz), "halign": halign, "align_point": (50, 10)},
        )
        handles.append(att.dxf.handle.upper())
    path = tmp_path / f"attrib_{halign}.dxf"
    doc.saveas(path)
    by_handle = {e["handle_hex"].upper(): e for e in _query(path) if e["etype"] == "ATTRIB"}
    pos, neg = (by_handle[h] for h in handles)
    assert neg["bbox"] == pytest.approx(_mirror(pos["bbox"]), abs=1e-9), (pos, neg)
    assert neg["rotation_deg"] == pytest.approx(180.0, abs=1e-9)


@pytest.mark.parametrize("align", ["left", "right", "center"])
@pytest.mark.parametrize("rot", [0.0, 30.0])
def test_mirrored_text_render_label_is_mirror_of_plus_z(tmp_path, align, rot):
    path, ents = _pair_drawing(tmp_path, 1.0, rot, align)
    labels = tmp_path / "labels.json"
    _run("render", path, "-o", tmp_path / "out.png", "--no-rotate", "--labels-json", labels, "--json")
    payload = json.loads(labels.read_text(encoding="utf-8"))
    width = payload["image_width"]
    by_handle = {item["handle"].upper(): item for item in payload["labels"]}
    pos, neg = (by_handle[t.dxf.handle.upper()]["pixel_bbox"] for t in ents)
    # Pixel boxes mirror about the image's vertical centre line (rounding: 1.5 px).
    assert neg[0] == pytest.approx(width - pos[2], abs=1.5), (pos, neg, width)
    assert neg[2] == pytest.approx(width - pos[0], abs=1.5), (pos, neg, width)
    assert (neg[1], neg[3]) == pytest.approx((pos[1], pos[3]), abs=1.5)
