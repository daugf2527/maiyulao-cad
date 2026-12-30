"""MTEXT in an SHX style wraps, is drawn and is bounded with the SHX advances (#1317).

Line breaks used to come from the built-in metric while every run was stroked with the
wider SHX advances, so the ink left the MTEXT width and the query box did not show it.
"""

import json
import struct
import subprocess
from pathlib import Path

import ezdxf
import pytest
from PIL import Image
from common import cad_bin

TEXT = (
    "FOUNDATION VENTILATION EQUAL TO 300 SQ MM OF NET OPENING FOR EACH 45700 SQ MM "
    "OF UNDER FLOOR AREA. ALL FOUNDATION TO COMPLY TO CURRANT UNIFORM BUILDING STANDARDS."
)
BOX_W, HEIGHT = 100.0, 5.0
# Frame lines that fix the drawing extents, far from the text.
FRAME_X = (-20.0, 160.0)


def wide_shx() -> bytes:
    """'AutoCAD-86 shapes 1.1' text font: glyphs advance 1.2 of the height, the space 0.8.

    The style sets no width factor, so MTEXT runs are stroked at the MTEXT default width
    (0.78): a glyph then still advances about 0.94 of the height, well past the line metric.
    A font advancing only 0.9 of the height lands near the metric there and wraps the same.
    """
    info = b"WIDE\x00" + bytes([10, 2, 0, 0])
    shapes = [(0x20, b"\x00\x02\x80\x00")]
    shapes += [(code, b"\x00\x01\xb0\x02\x10\x00") for code in range(0x21, 0x7F)]
    buf = b"AutoCAD-86 shapes 1.1\r\n\x1a" + struct.pack("<HHH", 0, 255, len(shapes) + 1)
    buf += struct.pack("<HH", 0, len(info))
    for code, raw in shapes:
        buf += struct.pack("<HH", code, len(raw))
    return buf + info + b"".join(raw for _, raw in shapes)


def _cli(*args) -> dict:
    out = subprocess.run([cad_bin(), *map(str, args), "--json"], capture_output=True, text=True, timeout=120)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def _drawing(tmp_path: Path, font: str, *, with_shx: bool) -> Path:
    tmp_path.mkdir(parents=True, exist_ok=True)
    if with_shx:
        (tmp_path / "wide.shx").write_bytes(wide_shx())
    doc = ezdxf.new("R2010")
    doc.styles.get("Standard").dxf.font = font
    msp = doc.modelspace()
    msp.add_mtext(TEXT, dxfattribs={"char_height": HEIGHT, "width": BOX_W, "insert": (0, 100), "style": "Standard"})
    for x in FRAME_X:
        msp.add_line((x, 0), (x, 120))
    path = tmp_path / "note.dxf"
    doc.saveas(path)
    return path


def _query_box(path: Path) -> list:
    [entity] = _cli("query", path, "--type", "MTEXT")["entities"]
    return entity["bbox"]


def _ink_x_range(path: Path, tmp_path: Path) -> tuple:
    png = tmp_path / "note.png"
    report = _cli("render", path, "-o", png, "--max-px", "1600")
    (ax, _), (sx, _) = report["pixel_anchor"], report["pixel_basis"][0]
    world_x = lambda px: (px - ax) / sx + report["scene_anchor"][0]
    img = Image.open(png).convert("L")
    width, height = img.size
    pixels = img.load()
    background = pixels[0, 0]
    inked = [
        x
        for x in range(width)
        if FRAME_X[0] + 5 < world_x(x) < FRAME_X[1] - 5
        and any(abs(pixels[x, y] - background) > 40 for y in range(height))
    ]
    assert inked, "the text was not drawn"
    return world_x(min(inked)), world_x(max(inked)), 3.0 / sx


def test_shx_mtext_ink_stays_in_its_width_and_inside_its_query_box(tmp_path: Path):
    path = _drawing(tmp_path, "wide.shx", with_shx=True)
    box = _query_box(path)
    ink_left, ink_right, px_tol = _ink_x_range(path, tmp_path)
    # No word is wider than the box, so every stroked line fits in it (AutoCAD wraps the same way).
    assert ink_right <= BOX_W + px_tol, f"ink reaches x={ink_right:.2f}, MTEXT width is {BOX_W}"
    assert box[0] - px_tol <= ink_left and ink_right <= box[2] + px_tol, (box, ink_left, ink_right)
    # The box is the stroked text, not a narrower metric guess.
    assert box[2] <= BOX_W + 1e-6 and box[2] >= ink_right - px_tol, (box, ink_right)


def test_wider_shx_strokes_need_more_lines_than_the_metric(tmp_path: Path):
    shx_box = _query_box(_drawing(tmp_path / "shx", "wide.shx", with_shx=True))
    ttf_box = _query_box(_drawing(tmp_path / "ttf", "Arial.ttf", with_shx=False))
    # Same width, but each line holds fewer of the wider glyphs, so the text runs deeper.
    assert shx_box[1] < ttf_box[1] - HEIGHT, (shx_box, ttf_box)


@pytest.mark.parametrize("font", ["Arial.ttf", "missing_wide_1317.shx"])
def test_text_without_a_loaded_shx_font_keeps_the_metric_box(tmp_path: Path, font: str):
    """A TrueType style, or an SHX style whose file is absent, is bounded by the metric alone."""
    reference = _query_box(_drawing(tmp_path / "ref", "Arial.ttf", with_shx=False))
    box = _query_box(_drawing(tmp_path / "case", font, with_shx=False))
    assert box == pytest.approx(reference, abs=1e-9)
    assert box[2] <= BOX_W
