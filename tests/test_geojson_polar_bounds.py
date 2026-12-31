"""Verify WGS84 GeoJSON metadata independently of the XYZ projection."""
import json
import math
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


@pytest.mark.parametrize("lat_start,lat_end", [(86.5, 87.0), (-87.0, -86.5), (35.0, 35.5)])
def test_geojson_bounds_use_feature_crs(tmp_path, lat_start, lat_end):
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    (tmp_path / ".git").mkdir()  # Stop CAD context discovery at this fixture.
    doc = ezdxf.new("R2010")
    doc.modelspace().add_line((14, lat_start), (15, lat_end))
    drawing = tmp_path / "line.dxf"
    doc.saveas(drawing)
    out_dir = tmp_path / "export"
    output = subprocess.check_output(
        [binary, "render", drawing, "--layout", "Model", "--no-rotate", "--tiles",
         "--epsg", "4326", "--format", "geojson", "-o", out_dir, "--json"],
        timeout=30,
    )
    result = json.loads(output)
    manifest = json.loads((out_dir / "tilemap.json").read_text())
    features = json.loads((out_dir / "features.geojson").read_text())
    assert features["crs_mode"] == "WGS84"
    assert features["features"][0]["geometry"] == {
        "type": "LineString",
        "coordinates": [[14, lat_start], [15, lat_end]],
    }
    for metadata in (result, manifest):
        assert metadata["bounds"] == pytest.approx(metadata["cad_bbox"])
        assert metadata["wgs84_bbox"] == pytest.approx(metadata["cad_bbox"])
        # Mercator metadata should still be a projection into the XYZ tile grid.
        def mercator_y(lat):
            max_lat = 85.0511287798066
            lat = max(-max_lat, min(lat, max_lat))
            return 6378137 * math.asinh(math.tan(math.radians(lat)))

        min_x, min_y, max_x, max_y = metadata["cad_bbox"]
        assert metadata["mercator_bbox"] == pytest.approx(
            [6378137 * math.radians(min_x), mercator_y(min_y),
             6378137 * math.radians(max_x), mercator_y(max_y)]
        )
