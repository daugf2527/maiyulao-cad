"""Pixels at known CAD/WGS84 locations in an XYZ tile."""
import json
import math
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
Image = pytest.importorskip("PIL.Image")


def test_wipeout_knocks_out_earlier_ink_in_transparent_tiles(tmp_path):
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    (tmp_path / ".git").mkdir()  # Stop CAD context discovery at this fixture.
    doc = ezdxf.new("R2018")
    model = doc.modelspace()
    model.add_line((10, -15), (20, -15), dxfattribs={"color": 1, "lineweight": 100})
    model.add_wipeout([(13, -17), (17, -17), (17, -13), (13, -13)])
    model.add_line((15, -18), (15, -12), dxfattribs={"color": 3, "lineweight": 100})
    drawing = tmp_path / "wipeout.dxf"
    doc.saveas(drawing)
    tiles = tmp_path / "tiles"
    output = subprocess.check_output(
        [binary, "render", drawing, "--layout", "Model", "--no-rotate", "--tiles",
         "--epsg", "4326", "--min-zoom", "4", "--max-zoom", "4",
         "--format", "png", "-o", tiles, "--json"],
        timeout=30,
    )
    result = json.loads(output)
    assert result["ok"] and result["mode"] == "geo_xyz" and result["tile_count"] == 1
    with Image.open(tiles / "4/8/8.png") as tile:
        image = tile.convert("RGBA")

    def sample(lon, lat):
        u = round(((lon + 180) / 360 * 16 - 8) * 256)
        v = round(((1 - math.asinh(math.tan(math.radians(lat))) / math.pi) / 2 * 16 - 8) * 256)
        return [image.getpixel((u + dx, v + dy))
                for dx in (-1, 0, 1) for dy in (-1, 0, 1)]

    for lon in (11, 19):
        assert any(r > 150 and r > 2 * g and a > 150 for r, g, _, a in sample(lon, -15))
    for lon in (14, 16):
        assert all(a == 0 for _, _, _, a in sample(lon, -15))
    assert any(g > 150 and g > 2 * r and a > 150 for r, g, _, a in sample(15, -14))
    assert all(a == 0 for _, _, _, a in sample(12, -14))
