"""Cropping retains visible filled LWPOLYLINE width outside the centerline."""

import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
Image = pytest.importorskip("PIL.Image")


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = Path(__file__).resolve().parents[1] / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _crop_cli(binary, drawing, bbox, out):
    return json.loads(subprocess.check_output(
        [binary, "render", str(drawing), "--out", str(out), "--layout", "Model",
         "--no-rotate", "--max-px", "480", f"--bbox={','.join(map(str, bbox))}", "--json"],
        timeout=30,
    ))


@pytest.mark.parametrize("transport", [_crop_cli], ids=["cli"])
@pytest.mark.parametrize(
    ("vertices", "painted_bbox", "blank_bbox"),
    [
        ([(0, 0, 20, 12), (100, 0, 0, 0)], (10, 4, 90, 7), (10, 12, 90, 15)),
        ([(0, 0, 2, 2), (10, 0, 2, 2), (2.928932, 7.071068, 0, 0)],
         (11.2, -0.75, 11.5, -0.5), (13, -0.75, 14, -0.5)),
    ],
    ids=["tapered-edge", "acute-miter"],
)
def test_crop_keeps_vertex_width_fill(tmp_path, transport, vertices, painted_bbox, blank_bbox):
    native = _binary()
    doc = ezdxf.new("R2018")
    doc.layers.new("WIDE")
    doc.modelspace().add_lwpolyline(vertices, format="xyse",
                                  dxfattribs={"layer": "WIDE", "color": 1})
    drawing = tmp_path / "width.dxf"
    doc.saveas(drawing)

    # Both windows miss the centerline. Only the first hits the filled stroke.
    for stem, bbox, center in (
        ("disjoint", blank_bbox, (255, 255, 255)),
        ("painted", painted_bbox, (255, 0, 0)),
    ):
        out = tmp_path / f"{stem}.png"
        result = transport(native, drawing, bbox, out)
        assert result["bbox"] == pytest.approx(bbox)
        with Image.open(out) as image:
            assert image.convert("RGB").getpixel((image.width // 2, image.height // 2)) == center
