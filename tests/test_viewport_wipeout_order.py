"""A paper WIPEOUT hides model text only when drawn above its VIEWPORT (#1821)."""

import json
import os
import subprocess

import ezdxf
import pytest
from PIL import Image


@pytest.mark.parametrize(
    ("order", "visible"),
    [("below", True), ("above", False), ("raise_mask", False), ("raise_viewport", True)],
)
@pytest.mark.parametrize("indexed", [False, True])
def test_paper_wipeout_draw_order(tmp_path, order, visible, indexed):
    doc = ezdxf.new("R2018", units=4)
    for text, y in [("TARGET", 65), ("CONTROL", 25)]:
        doc.modelspace().add_text(text, dxfattribs={"insert": (25, y), "height": 6})
    sheet = doc.layout("Layout1")
    sheet.page_setup(size=(100, 100), margins=(0, 0, 0, 0), units="mm")

    if indexed:
        # Exercise the sorted crop index with off-sheet geometry before the mask.
        for i in range(130):
            sheet.add_line((200, i), (210, i))
        doc.layers.add("FRAME").off()

    def mask():
        return sheet.add_wipeout([(10, 55), (90, 55), (90, 85), (10, 85)])

    below = order in ("below", "raise_mask")
    if below:
        wipeout = mask()
    vp = sheet.add_viewport(center=(50, 50), size=(100, 100), view_center_point=(50, 50), view_height=100)
    vp.dxf.status = 2
    if indexed:
        vp.dxf.layer = "FRAME"
    if not below:
        wipeout = mask()
    if order.startswith("raise_"):
        # Swap draw keys without changing storage order.
        a, b = vp.dxf.handle, wipeout.dxf.handle
        sheet.set_redraw_order({a: b, b: a})
    doc.saveas(tmp_path / "sheet.dxf")

    def run(command, *args):
        output = subprocess.check_output(
            [os.environ["CAD_BIN"], command, "sheet.dxf", "--layout", "Layout1", "--no-rotate", "--json", *args],
            cwd=tmp_path, timeout=60,
        )
        data = json.loads(output)
        assert data["ok"]
        return data

    expected = ["CONTROL", "TARGET"] if visible else ["CONTROL"]
    query = run("query", "--type", "TEXT")
    assert sorted(e["text"] for e in query["entities"]) == expected
    run("render", "--bbox", "0,0,100,100", "--max-px", "500", "--out", "sheet.png", "--labels-json", "labels.json")
    labels = json.loads((tmp_path / "labels.json").read_text(encoding="utf-8"))["labels"]
    with Image.open(tmp_path / "sheet.png") as image:
        assert image.size == (500, 500)
        gray = image.convert("L")

        # Sample inside each text band, away from the mask and viewport edges.
        def has_ink(y):
            lo, hi = gray.crop((90, y - 55, 420, y + 25)).getextrema()
            return lo != hi

        assert has_ink(375)
        texts = sorted(label["text"] for label in labels)
        assert (texts, has_ink(175)) == (expected, visible)
