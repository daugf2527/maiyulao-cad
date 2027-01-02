"""A 40 m × 30 m room and its area schedule must agree across number formats (#1812)."""

import json
import subprocess

import pytest
from common import cad_bin

ezdxf = pytest.importorskip("ezdxf")


@pytest.mark.parametrize("cell", ["1,200", "1,200 m²", "1,200m2", "1.200,00 m²"])
def test_room_schedule_grouped_area(tmp_path, cell):
    doc = ezdxf.new("R2010", units=4)
    for layer in ("WALL", "ROOM-TAG", "TABLE"):
        doc.layers.add(layer)
    model = doc.modelspace()
    for d in (0, 200):
        model.add_lwpolyline(
            [(-d, -d), (40000 + d, -d), (40000 + d, 30000 + d), (-d, 30000 + d)],
            close=True,
            dxfattribs={"layer": "WALL"},
        )
    name = "101 会议室"
    model.add_text(name, dxfattribs={"layer": "ROOM-TAG", "insert": (20000, 15000), "height": 200})
    for x in (50000, 53000, 56000):
        model.add_line((x, 0), (x, -1600), dxfattribs={"layer": "TABLE"})
    for y in (0, -800, -1600):
        model.add_line((50000, y), (56000, y), dxfattribs={"layer": "TABLE"})
    for row, cells in enumerate([("房间名称", "面积(m2)"), (name, cell)]):
        for col, text in enumerate(cells):
            pos = (50300 + 3000 * col, -500 - 800 * row)
            model.add_text(text, dxfattribs={"layer": "TABLE", "insert": pos, "height": 200})

    path = tmp_path / "schedule.dxf"
    doc.saveas(path)
    result = subprocess.run(
        [cad_bin(), "measure", str(path), "--rooms", "--json"],
        check=True, capture_output=True, text=True, timeout=60,
    )
    report = json.loads(result.stdout)
    assert report["ok"]
    (check,) = report["room_reconciliation"]["area_checks"]
    assert check["measured_area_m2"] == pytest.approx(1200)
    assert check["scheduled_area_m2"] == pytest.approx(1200)
    assert check["status"] == "ok"
