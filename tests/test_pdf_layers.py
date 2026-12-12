"""B14 rendering contract. Supply MAIYULAO_CAD_BIN to select a built CLI."""

import base64
import io
import json
import os
import shutil
import subprocess
import xml.etree.ElementTree as ET
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
pymupdf = pytest.importorskip("pymupdf")
Image = pytest.importorskip("PIL.Image")
ImageChops = pytest.importorskip("PIL.ImageChops")


def _cli():
    cli = os.getenv("MAIYULAO_CAD_BIN")
    if not cli:
        root = Path(__file__).resolve().parents[1]
        cli = root / "rust" / "cadpeek_rs" / "target" / "debug" / "maiyulao-cad"
        if not cli.is_file():
            pytest.skip("Build the debug CLI or set MAIYULAO_CAD_BIN")
    return cli


def _render(drawing, output, layered=None, *extra):
    env = os.environ.copy()
    env.pop("CADPEEK_PDF_OCG", None)
    if layered is not None:
        env["CADPEEK_PDF_OCG"] = "1" if layered else "0"
    proc = subprocess.run(
        [_cli(), "render", drawing, "--theme", "dark", "-o", output, "--json", *extra],
        env=env,
        capture_output=True,
        check=True,
        timeout=45,
    )
    result = json.loads(proc.stdout)
    assert result["ok"]
    assert ("pdf_layers_unavailable" in result.get("degraded_reasons", [])) == (layered is False)
    return result


def test_mtext_runs_keep_color_size_and_one_label_across_backends(tmp_path):
    drawing = Path(__file__).parent / "fixtures" / "synthetic_refactor" / "style.dxf"
    svg, png, pdf, labels = (tmp_path / f"result.{ext}" for ext in ("svg", "png", "pdf", "json"))
    _render(drawing, svg)
    _render(drawing, pdf)
    _render(drawing, png, None, "--labels-json", labels)
    nodes = ET.parse(svg).findall(".//{http://www.w3.org/2000/svg}text")
    assert [t.text for t in nodes] == ["RED", "GREEN"]
    red, green = nodes
    assert red.get("fill") != green.get("fill")
    assert float(green.get("font-size")) == pytest.approx(2 * float(red.get("font-size")))
    assert float(green.get("x")) > float(red.get("x")) + float(red.get("textLength"))
    assert green.get("y") == red.get("y")
    with pymupdf.open(pdf) as doc:
        assert doc.get_ocgs()
        spans = [s for b in doc[0].get_text("dict")["blocks"] for l in b["lines"] for s in l["spans"]]
        assert [s["text"].strip() for s in spans] == ["RED", "GREEN"]
        assert spans[1]["size"] == pytest.approx(2 * spans[0]["size"])
        assert spans[0]["origin"][1] == pytest.approx(spans[1]["origin"][1])
        assert spans[0]["color"] != spans[1]["color"]
    label, = json.loads(labels.read_bytes())["labels"]
    assert label["text"] == "RED GREEN" and label["world_xy"] == [5, 25]
    x0, y0, x1, y1 = label["pixel_bbox"]
    with Image.open(png) as image:
        assert image.format == "PNG"
        r, g, _ = image.convert("RGB").split()
        red_box = ImageChops.subtract(r, g).point(lambda x: 255 if x > 100 else 0).getbbox()
        green_box = ImageChops.subtract(g, r).point(lambda x: 255 if x > 100 else 0).getbbox()
        for x, y, xx, yy in (red_box, green_box):
            assert x >= x0 - 1 and xx <= x1 + 1 and y >= y0 - 1 and yy <= y1 + 1
        assert red_box[2] < green_box[0]
        assert green_box[3] - green_box[1] > 1.75 * (red_box[3] - red_box[1])


def test_mcp_png_preserves_filtered_label_sidecar_and_mime(tmp_path):
    drawing, out, labels = (tmp_path / f"cad.{ext}" for ext in ("dxf", "png", "json"))
    cad = ezdxf.new("R2007")
    for name, y in [("KEEP", 25), ("OMIT", 45)]:
        cad.layers.add(name)
        cad.modelspace().add_text(name, height=4, dxfattribs={"insert": (5, y), "layer": name})
    cad.modelspace().add_line((0, 0), (100, 60))
    cad.saveas(drawing)
    args = dict(file=str(drawing), out=str(out), labels_json=str(labels), layers=["KEEP"],
                return_base64=True, max_px=400)
    call = dict(jsonrpc="2.0", method="tools/call", id=1,
                params=dict(name="cad_render", arguments=args))
    proc = subprocess.run([_cli(), "mcp"], input=json.dumps(call) + "\n", text=True,
                          capture_output=True, timeout=20, check=True)
    response = json.loads(proc.stdout)["result"]
    assert not response["isError"], response
    image = response["content"][1]
    assert image["mimeType"] == "image/png"
    assert base64.b64decode(image["data"]) == out.read_bytes()
    assert [l["text"] for l in json.loads(labels.read_bytes())["labels"]] == ["KEEP"]


def _pixels(path, engine, hide=None):
    if engine == "mupdf":
        with pymupdf.open(path) as doc:
            if hide:
                doc.set_layer_ui_config(hide, action=2)
            pix = doc[0].get_pixmap()
            return Image.frombytes("RGB", (pix.width, pix.height), pix.samples)
    if hide:
        # pdftoppm renders the default configuration. Change only the PDF's
        # visibility settings, leaving the page content and resources intact.
        with pymupdf.open(path) as doc:
            groups = doc.get_ocgs()
            off = [k for k, group in groups.items() if group["name"] == hide]
            assert len(off) == 1
            doc.set_layer(-1, on=[k for k in groups if k not in off], off=off)
            path = path.with_name("off.pdf")
            doc.save(path)
    ppm = subprocess.run(
        ["pdftoppm", "-r", "72", "-singlefile", path],
        capture_output=True, check=True, timeout=30,
    )
    return Image.open(io.BytesIO(ppm.stdout)).convert("RGB")


@pytest.mark.parametrize("engine", ["mupdf", "poppler"])
def test_pdf_ocg_preserves_default_then_toggles_only_one_layer(tmp_path, engine):
    if engine == "poppler" and not shutil.which("pdftoppm"):
        pytest.skip("Poppler pdftoppm required for second reader")
    drawing = tmp_path / "legendobj.dxf"
    flat = tmp_path / "flat.pdf"
    layered = tmp_path / "layered.pdf"
    cad = ezdxf.new("R2007")
    cad.layers.add("LEFT", color=1)
    cad.layers.add("RIGHT", color=3).lock()
    model = cad.modelspace()
    for layer, x in [("LEFT", 0), ("RIGHT", 100), ("LEFT", 4)]:
        model.add_line((x, 0), (x, 50), dxfattribs={"layer": layer})
        for y in range(5, 49, 5):
            model.add_circle((x, y), 1, dxfattribs={"layer": layer})
    model.add_text("KEEP", height=4, dxfattribs={"insert": (72, 25), "layer": "RIGHT"})
    cad.saveas(drawing)
    _render(drawing, flat, False)
    _render(drawing, layered, True)

    with pymupdf.open(flat) as a, pymupdf.open(layered) as b:
        assert len(a) == len(b) == 1
        assert a.metadata["title"] == b.metadata["title"] == drawing.name
        assert a[0].get_text() == b[0].get_text()
        assert "KEEP" in b[0].get_text()
        assert not a.get_ocgs()
        assert {g["name"] for g in b.get_ocgs().values()} == {"LEFT", "RIGHT"}
        assert all(g["on"] for g in b.get_ocgs().values())
        assert [g["text"] for g in b.layer_ui_configs() if g["locked"]] == ["RIGHT"]
    assert layered.stat().st_size < 2 * flat.stat().st_size
    base = _pixels(flat, engine)
    visible = _pixels(layered, engine)
    assert ImageChops.difference(base, visible).getbbox() is None
    hidden = _pixels(layered, engine, "LEFT")
    changed = ImageChops.difference(visible, hidden).getbbox()
    assert changed and changed[2] < visible.width // 2
    print(engine, flat.stat().st_size, layered.stat().st_size, changed)

