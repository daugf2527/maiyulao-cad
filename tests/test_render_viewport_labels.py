"""Rendered label boxes must respect a native PaperSpace viewport boundary."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _cli_binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return binary


def test_labels_follow_concave_viewport_clip(tmp_path):
    binary = _cli_binary()

    doc = ezdxf.new("R2010")
    model = doc.modelspace()
    paper = doc.layout("Layout1")
    paper.page_setup(size=(400, 400), margins=(0, 0, 0, 0), units="mm")
    border = paper.add_lwpolyline(
        [(100, 100), (300, 100), (300, 200), (200, 200), (200, 300), (100, 300)],
        close=True,
    )
    viewport = paper.add_viewport(
        center=(200, 200), size=(200, 200), view_center_point=(100, 100), view_height=200,
    )
    viewport.dxf.status = 2
    for name, pos in [
        ("VISIBLE", (20, 130)),
        ("CUT_OUT", (130, 130)),
        ("LOWER", (40, 70)),
        ("STRADDLES", (88, 150)),
    ]:
        model.add_text(name, dxfattribs={"insert": pos, "height": 5})

    def render(stem):
        dxf = tmp_path / f"{stem}.dxf"
        labels = tmp_path / f"{stem}.json"
        doc.saveas(dxf)
        meta = json.loads(subprocess.check_output(
            [binary, "render", dxf, "--layout", "Layout1", "--no-rotate", "--bbox", "0,0,400,400",
             "--out", tmp_path / f"{stem}.png", "--labels-json", labels, "--json"],
            timeout=30,
        ))
        payload = json.loads(labels.read_text(encoding="utf-8"))
        return meta, {item["text"]: item for item in payload["labels"]}

    rect, rect_labels = render("rectangle")
    viewport.dxf.clipping_boundary_handle = border.dxf.handle
    viewport.dxf.flags |= 0x10000
    clipped, clipped_labels = render("concave")

    assert rect["text_drawn"] == len(rect_labels) == 4
    assert clipped["text_drawn"] == 3
    assert set(clipped_labels) == {"VISIBLE", "LOWER", "STRADDLES"}
    for name in ("VISIBLE", "LOWER"):
        assert clipped_labels[name] == rect_labels[name]
    straddled = clipped_labels["STRADDLES"]
    original = rect_labels["STRADDLES"]
    assert straddled["handle"] == original["handle"]
    assert straddled["world_xy"] == original["world_xy"]
    boundary_x = (
        clipped["pixel_anchor"][0]
        + (200.0 - clipped["scene_anchor"][0]) * clipped["pixel_basis"][0][0]
    )
    assert original["pixel_bbox"][2] > boundary_x
    assert straddled["pixel_bbox"][2] == pytest.approx(boundary_x, abs=0.01)


def _text_layers(binary, tmp_path, doc, stem):
    """Render one layout to SVG and PDF and return the words each text layer carries."""
    dxf = tmp_path / f"{stem}.dxf"
    doc.saveas(dxf)
    words = {}
    for ext in ("svg", "pdf"):
        out = tmp_path / f"{stem}.{ext}"
        subprocess.run(
            [binary, "render", dxf, "--layout", "Layout1", "--no-rotate", "--bbox", "0,0,400,400",
             "--out", out],
            check=True, capture_output=True, timeout=30,
        )
        if ext == "svg":
            text = " ".join(re.findall(r"<text [^>]*>([^<]*)</text>", out.read_text(encoding="utf-8")))
        else:
            text = subprocess.run(
                ["pdftotext", "-raw", out, "-"], check=True, capture_output=True, text=True, timeout=30,
            ).stdout
        words[ext] = text.split()
    return words


def test_svg_pdf_text_layers_drop_text_outside_viewport_clip(tmp_path):
    """#1426: model text past a viewport edge keeps no hidden, searchable copy in SVG/PDF."""
    binary = _cli_binary()
    if shutil.which("pdftotext") is None:
        pytest.skip("pdftotext (poppler-utils) is required")
    doc = ezdxf.new("R2010")
    model = doc.modelspace()
    paper = doc.layout("Layout1")
    paper.page_setup(size=(400, 400), margins=(0, 0, 0, 0), units="mm")
    border = paper.add_lwpolyline(
        [(100, 100), (300, 100), (300, 200), (200, 200), (200, 300), (100, 300)],
        close=True,
    )
    viewport = paper.add_viewport(
        center=(200, 200), size=(200, 200), view_center_point=(100, 100), view_height=200,
    )
    viewport.dxf.status = 2
    # PASTRIGHT and PASTBELOW lie wholly outside the model window (0..200) yet well inside the
    # loose box normalization culls by, so they reach every backend carrying the viewport clip.
    for name, pos in [
        ("VISIBLE", (20, 130)),
        ("CUTOUT", (130, 130)),
        ("STRADDLES", (88, 150)),
        ("EDGEHUG", (196, 20)),
        ("PASTRIGHT", (230, 100)),
        ("PASTBELOW", (40, -40)),
    ]:
        model.add_text(name, dxfattribs={"insert": pos, "height": 5})

    rect = _text_layers(binary, tmp_path, doc, "rect")
    viewport.dxf.clipping_boundary_handle = border.dxf.handle
    viewport.dxf.flags |= 0x10000
    concave = _text_layers(binary, tmp_path, doc, "concave")

    for ext in ("svg", "pdf"):
        # Visible and partly visible text is kept exactly once; the clip trims what overhangs.
        assert sorted(rect[ext]) == ["CUTOUT", "EDGEHUG", "STRADDLES", "VISIBLE"], ext
        # A concave cutout hides text inside the window's bounding box as well.
        assert sorted(concave[ext]) == ["EDGEHUG", "STRADDLES", "VISIBLE"], ext


def test_public_sheet_text_layers_match_visible_labels(tmp_path):
    """#1426 on a real ISO A1 sheet: two 20:1 viewports onto one plan must not duplicate room names."""
    binary = _cli_binary()
    if shutil.which("pdftotext") is None:
        pytest.skip("pdftotext (poppler-utils) is required")
    dwg = Path(__file__).parent / "fixtures/public_dwgs/blocks_and_tables_-_metric.dwg"
    if not dwg.is_file():
        pytest.skip("public fixture missing")
    svg, pdf, png, labels = (tmp_path / n for n in ("o.svg", "o.pdf", "o.png", "o.json"))
    for out, extra in ((svg, []), (pdf, []), (png, ["--labels-json", labels])):
        subprocess.run([binary, "render", dwg, "--out", out, *extra], check=True, capture_output=True, timeout=60)
    svg_text = " ".join(re.findall(r"<text [^>]*>([^<]*)</text>", svg.read_text(encoding="utf-8")))
    pdf_text = subprocess.run(
        ["pdftotext", pdf, "-"], check=True, capture_output=True, text=True, timeout=30,
    ).stdout
    visible = [item["text"] for item in json.loads(labels.read_text(encoding="utf-8"))["labels"]]
    assert sum(t.count("KITCHEN") for t in visible) == 1
    for word in ("KITCHEN", "HRWD FLOOR"):
        expected = sum(t.count(word) for t in visible)
        assert expected > 0
        assert svg_text.count(word) == expected, word
        assert pdf_text.count(word) == expected, word


def test_pdfshx_overlay_drops_text_outside_viewport_clip(tmp_path):
    """#1426 on the PDFSHX=2 path: SHX strokes and their invisible search overlay are both
    skipped for text wholly outside its viewport clip, and kept exactly once when visible."""
    binary = _cli_binary()
    if shutil.which("pdftotext") is None:
        pytest.skip("pdftotext (poppler-utils) is required")
    doc = ezdxf.new("R2010")
    doc.styles.add("SHXTXT", font="txt.shx")
    model = doc.modelspace()
    paper = doc.layout("Layout1")
    paper.page_setup(size=(400, 400), margins=(0, 0, 0, 0), units="mm")
    viewport = paper.add_viewport(
        center=(200, 200), size=(200, 200), view_center_point=(100, 100), view_height=200,
    )
    viewport.dxf.status = 2
    for name, pos in [
        ("VISIBLE", (20, 130)),
        ("STRADDLES", (88, 150)),
        ("EDGEHUG", (196, 20)),
        ("PASTRIGHT", (230, 100)),
        ("PASTBELOW", (40, -40)),
    ]:
        model.add_text(name, dxfattribs={"insert": pos, "height": 5, "style": "SHXTXT"})

    words = _text_layers(binary, tmp_path, doc, "shx")
    assert sorted(words["pdf"]) == ["EDGEHUG", "STRADDLES", "VISIBLE"]
    assert sorted(words["svg"]) == ["EDGEHUG", "STRADDLES", "VISIBLE"]
