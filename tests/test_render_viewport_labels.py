"""Rendered label boxes must respect a native PaperSpace viewport boundary."""

import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def test_labels_follow_concave_viewport_clip(tmp_path):
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")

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
