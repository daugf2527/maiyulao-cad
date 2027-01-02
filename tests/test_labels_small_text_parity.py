"""#1366: the labels sidecar boxes exactly the text the PNG puts ink down for, however small."""

import json
import os
from pathlib import Path
import re
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
Image = pytest.importorskip("PIL.Image")
TextEntityAlignment = pytest.importorskip("ezdxf.enums").TextEntityAlignment

BBOX = "0,0,1000,500"
EM_PER_HEIGHT = 1.28
# Below this screen em height the raster greeks a run (render.rs RASTER_MIN_TEXT_PX_H).
GREEK_PX = 1.5
RUNS = [
    # (text, cap height, style); 1000 x 500 units at --max-px 1200 -> about 1.14 px/unit.
    ("TTF_BIG_5", 5.0, "Standard"),
    ("TTF_SMALL_08", 0.8, "Standard"),  # ~1.17 px em: greeked, was dropped (< 1.5)
    ("TTF_TINY_05", 0.5, "Standard"),  # ~0.73 px em: greeked
    ("SHX_BIG_5", 5.0, "SHXS"),
    ("SHX_SMALL_1", 1.0, "SHXS"),  # ~1.46 px em: greeked, was dropped by the SHX h*scale rule
    ("SHX_TINY_05", 0.5, "SHXS"),
]


def _binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(binary)


def _render(binary, dxf, out, labels=None):
    cmd = [binary, "render", dxf, "--no-rotate", "--bbox", BBOX, "--max-px", "1200", "--out", out, "--json"]
    if labels is not None:
        cmd += ["--labels-json", labels]
    return json.loads(subprocess.check_output(cmd, timeout=60))


def _svg_texts(path):
    return re.findall(r"<text[^>]*>([^<]*)</text>", Path(path).read_text(encoding="utf-8"))


def _new_doc():
    doc = ezdxf.new("R2010")
    doc.styles.add("SHXS", font="romans.shx")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 500), (0, 500)], close=True)
    return doc, msp


def _scale(png):
    (sx, _), (_, sy) = png["pixel_basis"]
    assert sx > 0 and abs(sx + sy) < 1e-9, png["pixel_basis"]
    return sx


def _to_px(png, x, y):
    s = _scale(png)
    return png["pixel_anchor"][0] + s * (x - png["scene_anchor"][0]), png["pixel_anchor"][1] - s * (y - png["scene_anchor"][1])


def _ink(png_path, box, margin):
    """Bounds of non-white pixels inside `box` grown by `margin`, or None."""
    img = Image.open(png_path).convert("L")
    w, h = img.size
    px = img.load()
    x0, y0, x1, y1 = (int(box[0] - margin), int(box[1] - margin), int(box[2] + margin) + 1, int(box[3] + margin) + 1)
    pts = [(x, y) for x in range(max(0, x0), min(w, x1)) for y in range(max(0, y0), min(h, y1)) if px[x, y] < 253]
    if not pts:
        return None
    return min(p[0] for p in pts), min(p[1] for p in pts), max(p[0] for p in pts) + 1, max(p[1] for p in pts) + 1


def _assert_box_hugs_ink(png_path, item):
    """A greeked label is the bar plus its width on each side: all nearby ink is inside it,
    and it is not wider than that ink by more than the pad (no 3 px glyph measurement)."""
    x0, y0, x1, y1 = item["pixel_bbox"]
    ink = _ink(png_path, item["pixel_bbox"], 6)
    assert ink is not None, f"{item['text']} labelled but the PNG has no ink for it"
    ix0, iy0, ix1, iy1 = ink
    assert x0 - 1 <= ix0 and ix1 <= x1 + 1 and y0 - 1 <= iy0 and iy1 <= y1 + 1, (item, ink)
    assert ix0 - x0 <= 2.5 and x1 - ix1 <= 2.5, (item, ink)


def test_small_text_drawn_by_png_and_svg_is_labelled(tmp_path):
    binary = _binary()
    doc, msp = _new_doc()
    for i, (text, height, style) in enumerate(RUNS):
        msp.add_text(text, dxfattribs={"insert": (50, 40 + 70 * i), "height": height, "style": style})
    dxf = tmp_path / "small.dxf"
    doc.saveas(dxf)

    labels_path = tmp_path / "small.json"
    png_path = tmp_path / "small.png"
    png = _render(binary, dxf, png_path, labels_path)
    payload = json.loads(labels_path.read_text(encoding="utf-8"))
    labels = {item["text"]: item for item in payload["labels"]}
    svg = _render(binary, dxf, tmp_path / "small.svg")

    expected = {text for text, _, _ in RUNS}
    assert set(labels) == expected
    assert payload["label_count"] == len(expected)
    # Every run the PNG draws (glyphs or a greeking bar) has its label, and vice versa.
    assert png["text_drawn"] + png["text_greeked"] == len(labels)
    assert png["text_greeked"] == 4
    assert set(_svg_texts(tmp_path / "small.svg")) == expected
    assert svg["text_elements"] == len(labels)
    scale = _scale(png)
    for text, height, _ in RUNS:
        item = labels[text]
        em = height * scale * EM_PER_HEIGHT
        x0, y0, x1, y1 = item["pixel_bbox"]
        assert 0 <= x0 < x1 <= png["width"] and 0 <= y0 < y1 <= png["height"]
        if em >= GREEK_PX:
            assert item["height_px"] >= 3.0
            continue
        # Greeked runs report their true em height and the bar's box.
        assert item["height_px"] == pytest.approx(em, abs=0.01), text
        assert y1 - y0 <= 2 * 1.5 + 0.02, (text, item["pixel_bbox"])
        _assert_box_hugs_ink(png_path, item)


def test_text_without_png_ink_gets_no_label(tmp_path):
    """Runs the raster's greeking bar skips (cap < 0.15 px, run < 1 px wide) stay unlabelled."""
    binary = _binary()
    doc, msp = _new_doc()
    msp.add_text("NOINK_TTF", dxfattribs={"insert": (50, 50), "height": 0.1})  # ~0.11 px cap
    msp.add_text("NOINK_SHX", dxfattribs={"insert": (50, 120), "height": 0.1, "style": "SHXS"})
    msp.add_text("1", dxfattribs={"insert": (50, 190), "height": 0.5})  # ~0.73 px em, < 1 px wide
    msp.add_text("EDGE_CAP_LONG_TAG", dxfattribs={"insert": (50, 260), "height": 0.15})  # ~0.17 px cap: inked
    msp.add_text("BIG_TXT", dxfattribs={"insert": (50, 400), "height": 5})
    dxf = tmp_path / "noink.dxf"
    doc.saveas(dxf)

    labels_path = tmp_path / "noink.json"
    png_path = tmp_path / "noink.png"
    png = _render(binary, dxf, png_path, labels_path)
    labels = {item["text"]: item for item in json.loads(labels_path.read_text(encoding="utf-8"))["labels"]}

    assert set(labels) == {"EDGE_CAP_LONG_TAG", "BIG_TXT"}
    assert png["text_drawn"] + png["text_greeked"] == len(labels)
    for text, y in (("NOINK_TTF", 50), ("NOINK_SHX", 120), ("1", 190)):
        ax, ay = _to_px(png, 50, y)
        assert _ink(png_path, (ax, ay, ax, ay), 4) is None, f"{text} has ink"
    _assert_box_hugs_ink(png_path, labels["EDGE_CAP_LONG_TAG"])


@pytest.mark.parametrize("style", ["Standard", "SHXS"])
def test_aligned_small_text_box_sits_on_the_bar(tmp_path, style):
    """Right- and center-aligned greeked runs are boxed where the bar is, not shifted by a 3 px measurement."""
    binary = _binary()
    doc, msp = _new_doc()
    for text, y, align in (
        ("RIGHT_SMALL_TAG", 300, TextEntityAlignment.RIGHT),
        ("CENTER_SMALL_TAG", 200, TextEntityAlignment.CENTER),
    ):
        msp.add_text(text, dxfattribs={"height": 0.8, "style": style}).set_placement((600, y), align=align)
    dxf = tmp_path / "aligned.dxf"
    doc.saveas(dxf)

    labels_path = tmp_path / "aligned.json"
    png_path = tmp_path / "aligned.png"
    png = _render(binary, dxf, png_path, labels_path)
    labels = {item["text"]: item for item in json.loads(labels_path.read_text(encoding="utf-8"))["labels"]}

    assert set(labels) == {"RIGHT_SMALL_TAG", "CENTER_SMALL_TAG"}
    assert png["text_greeked"] == 2 and png["text_drawn"] == 0
    for item in labels.values():
        _assert_box_hugs_ink(png_path, item)
    ax, _ = _to_px(png, 600, 300)
    assert labels["RIGHT_SMALL_TAG"]["pixel_bbox"][2] == pytest.approx(ax, abs=2.0)
    cx0, _, cx1, _ = labels["CENTER_SMALL_TAG"]["pixel_bbox"]
    assert (cx0 + cx1) / 2 == pytest.approx(ax, abs=1.0)


def test_small_linetype_text_stays_culled_everywhere(tmp_path):
    binary = _binary()
    doc, msp = _new_doc()
    # Linetype text at 0.8 * 1.14 * 1.28 = 1.17 px: below the 1.5 px linetype-text floor.
    doc.linetypes.add(
        "GASLT",
        pattern='A,10,-5,["GAS",STANDARD,S=0.8,U=0.0,X=-0.4,Y=-0.4],-8',
        description="gas",
        length=23,
    )
    msp.add_line((100, 250), (900, 250), dxfattribs={"linetype": "GASLT"})
    msp.add_text("KEEP_SMALL", dxfattribs={"insert": (50, 50), "height": 0.8})
    dxf = tmp_path / "lt.dxf"
    doc.saveas(dxf)

    labels_path = tmp_path / "lt.json"
    _render(binary, dxf, tmp_path / "lt.png", labels_path)
    labels = [item["text"] for item in json.loads(labels_path.read_text(encoding="utf-8"))["labels"]]
    _render(binary, dxf, tmp_path / "lt.svg")

    assert labels == ["KEEP_SMALL"]
    assert _svg_texts(tmp_path / "lt.svg") == ["KEEP_SMALL"]
