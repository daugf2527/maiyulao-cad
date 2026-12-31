"""#1366: the labels sidecar keeps every text run the renderers draw, however small."""

import json
import os
from pathlib import Path
import re
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")

# 1000 x 500 world units at --max-px 1200 -> 1.2 px per unit.
BBOX = "0,0,1000,500"
RUNS = [
    # (text, cap height, style); screen em height = h * 1.2 * 1.28
    ("TTF_BIG_5", 5.0, "Standard"),      # 7.68 px
    ("TTF_SMALL_08", 0.8, "Standard"),   # 1.23 px, was dropped (< 1.5)
    ("TTF_TINY_05", 0.5, "Standard"),    # 0.77 px, was dropped
    ("SHX_BIG_5", 5.0, "SHXS"),
    ("SHX_SMALL_1", 1.0, "SHXS"),        # 1.54 px, was dropped by the SHX-only h*scale < 1.5 rule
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


def test_small_text_drawn_by_png_and_svg_is_labelled(tmp_path):
    binary = _binary()
    doc, msp = _new_doc()
    for i, (text, height, style) in enumerate(RUNS):
        msp.add_text(text, dxfattribs={"insert": (50, 40 + 70 * i), "height": height, "style": style})
    dxf = tmp_path / "small.dxf"
    doc.saveas(dxf)

    labels_path = tmp_path / "small.json"
    png = _render(binary, dxf, tmp_path / "small.png", labels_path)
    payload = json.loads(labels_path.read_text(encoding="utf-8"))
    labels = {item["text"]: item for item in payload["labels"]}
    svg = _render(binary, dxf, tmp_path / "small.svg")

    expected = {text for text, _, _ in RUNS}
    assert set(labels) == expected
    assert payload["label_count"] == len(expected)
    # Every run the PNG draws (glyphs or a greeking bar) has its label, and vice versa.
    assert png["text_drawn"] + png["text_greeked"] == len(labels)
    assert png["text_greeked"] >= 3
    assert set(_svg_texts(tmp_path / "small.svg")) == expected
    assert svg["text_elements"] == len(labels)
    for text in ("TTF_SMALL_08", "TTF_TINY_05", "SHX_SMALL_1", "SHX_TINY_05"):
        item = labels[text]
        assert item["height_px"] >= 3.0
        x0, y0, x1, y1 = item["pixel_bbox"]
        assert 0 <= x0 < x1 <= png["width"] and 0 <= y0 < y1 <= png["height"]


def test_small_linetype_text_stays_culled_everywhere(tmp_path):
    binary = _binary()
    doc, msp = _new_doc()
    # Linetype text at 0.8 * 1.2 * 1.28 = 1.23 px: below the 1.5 px linetype-text floor.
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
