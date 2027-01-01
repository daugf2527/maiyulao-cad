"""Rendered label boxes must respect a native PaperSpace viewport boundary."""

import json
import os
from pathlib import Path
import re
import shutil
import struct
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


def _text_layers(binary, tmp_path, doc, stem, reports=None):
    """Render one layout to SVG and PDF and return the words each text layer carries.

    When `reports` is a dict, each backend's `render --json` report is stored in it by extension.
    """
    dxf = tmp_path / f"{stem}.dxf"
    doc.saveas(dxf)
    words = {}
    for ext in ("svg", "pdf"):
        out = tmp_path / f"{stem}.{ext}"
        proc = subprocess.run(
            [binary, "render", dxf, "--layout", "Layout1", "--no-rotate", "--bbox", "0,0,400,400",
             "--out", out, "--json"],
            check=True, capture_output=True, text=True, timeout=30,
        )
        if reports is not None:
            reports[ext] = json.loads(proc.stdout)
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
    # No .shx ships with the repo and CI has none in the standard dirs, so without a font on
    # disk `layout_shx_hybrid` finds no face and the PDF silently falls back to TTF. Put a
    # synthetic shapes font beside the drawing (the drawing folder is an SHX search dir). Its
    # name is unique so a txt.shx installed on a developer box cannot stand in for it.
    (tmp_path / "hark1426.shx").write_bytes(_synthetic_shapes_shx())
    doc = ezdxf.new("R2010")
    doc.styles.add("SHXTXT", font="hark1426.shx")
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

    reports = {}
    words = _text_layers(binary, tmp_path, doc, "shx", reports)
    # The font was resolved, so the PDF really took the SHX stroke + invisible overlay path.
    assert not any(
        r.startswith("missing_shx_fonts") for r in reports["pdf"].get("degraded_reasons", [])
    ), reports["pdf"]
    assert sorted(words["pdf"]) == ["EDGEHUG", "STRADDLES", "VISIBLE"]
    assert sorted(words["svg"]) == ["EDGEHUG", "STRADDLES", "VISIBLE"]


def test_pdfshx_probe_font_is_reported_missing_without_the_file(tmp_path):
    """Guard for the test above: the same style with no font on disk is flagged as missing,
    so its clean report really proves the synthetic SHX font was found and used."""
    binary = _cli_binary()
    doc = ezdxf.new("R2010")
    doc.styles.add("SHXTXT", font="hark1426.shx")
    doc.modelspace().add_text("VISIBLE", dxfattribs={"insert": (20, 130), "height": 5, "style": "SHXTXT"})
    dxf = tmp_path / "noshx.dxf"
    doc.saveas(dxf)
    proc = subprocess.run(
        [binary, "render", dxf, "--out", tmp_path / "noshx.pdf", "--json"],
        check=True, capture_output=True, text=True, timeout=30,
    )
    assert "missing_shx_fonts(1)" in json.loads(proc.stdout).get("degraded_reasons", [])


def _synthetic_shapes_shx():
    """A minimal `AutoCAD-86 shapes 1.1` text font (same layout as the cad-shx unit tests):
    every printable ASCII code draws an open box 6 units tall and advances 4 units."""
    glyph = bytes([0x00, 0x01, 0x64, 0x20, 0x6C, 0x02, 0x20, 0x00])
    shapes = [(code, glyph) for code in range(0x21, 0x7F)]
    info = b"Synthetic #1426" + bytes([0, 6, 2, 0, 0])
    buf = bytearray(b"AutoCAD-86 shapes 1.1\r\n\x1a")
    buf += struct.pack("<HHH", 0, 255, len(shapes) + 1)
    buf += struct.pack("<HH", 0, len(info))
    for code, raw in shapes:
        buf += struct.pack("<HH", code, len(raw))
    buf += info
    for _, raw in shapes:
        buf += raw
    return bytes(buf)
