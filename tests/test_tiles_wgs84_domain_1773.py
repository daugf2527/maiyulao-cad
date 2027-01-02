"""#1773: `render --tiles` never publishes projected metres as WGS84 degrees.

A projection that fails (or an --epsg whose family contradicts AcDbGeoData) used to fall back to
the raw CAD/CRS values, writing `crs_mode: "WGS84"` features and bounds of 38,500,000° with exit 0
and `degraded: false`. It now fails closed with INVALID_ARGS, and stray geometry can neither strip
the zone prefix from a site (a line at the origin) nor impose one on it (a line far to the east).
"""
import json
import math
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(binary)


def _render(tmp_path, drawing, epsg, name):
    out_dir = tmp_path / name
    proc = subprocess.run(
        [_binary(), "render", str(drawing), "--layout", "Model", "--no-rotate", "--tiles",
         "--epsg", epsg, "--format", "geojson", "-o", str(out_dir), "--json"],
        capture_output=True, text=True, timeout=60, check=False,
    )
    return proc, json.loads(proc.stdout), out_dir


def _site(msp, x0, y0):
    msp.add_lwpolyline(
        [(x0, y0), (x0 + 100, y0), (x0 + 100, y0 + 100), (x0, y0 + 100)], close=True
    )


def _assert_invalid_args(proc, result, out_dir):
    assert proc.returncode == 2, (proc.returncode, proc.stdout, proc.stderr)
    assert result["ok"] is False, result
    assert result["error_code"] == "INVALID_ARGS", result
    assert not (out_dir / "features.geojson").exists()


@pytest.fixture
def workdir(tmp_path):
    (tmp_path / ".git").mkdir()  # Stop CAD context discovery at this fixture.
    return tmp_path


def test_zone_prefixed_site_survives_but_stray_origin_line_fails_closed(workdir):
    clean = ezdxf.new("R2010")
    _site(clean.modelspace(), 38_500_000, 2_500_000)
    clean.saveas(workdir / "site.dxf")
    proc, result, out_dir = _render(workdir, workdir / "site.dxf", "4526", "clean")
    assert proc.returncode == 0, proc.stderr
    assert result["degraded"] is False
    lon_min, lat_min, lon_max, lat_max = result["wgs84_bbox"]
    assert 113.99 < lon_min < lon_max < 114.01, result["wgs84_bbox"]
    assert 22.0 < lat_min < lat_max < 23.0, result["wgs84_bbox"]
    features = json.loads((out_dir / "features.geojson").read_text())
    assert features["crs_mode"] == "WGS84"
    lon, lat = features["features"][0]["geometry"]["coordinates"][0][0]
    assert abs(lon - 114.0) < 0.01 and 22.0 < lat < 23.0

    stray = ezdxf.new("R2010")
    _site(stray.modelspace(), 38_500_000, 2_500_000)
    stray.modelspace().add_line((0, 0), (10, 0))
    stray.saveas(workdir / "stray.dxf")
    proc, result, out_dir = _render(workdir, workdir / "stray.dxf", "4526", "stray")
    _assert_invalid_args(proc, result, out_dir)
    assert "EPSG:4526" in result["message"]


@pytest.mark.parametrize(
    ("site_x", "stray_x", "epsg"),
    [
        (500_000, 38_500_000, "4526"),  # plain-easting site, stray line at a prefixed easting
        (38_500_000, 40_000_000, "4547"),  # prefixed site, stray line two zones east
    ],
)
def test_far_stray_line_cannot_impose_zone_prefix(workdir, site_x, stray_x, epsg):
    doc = ezdxf.new("R2010")
    _site(doc.modelspace(), site_x, 2_500_000)
    doc.modelspace().add_line((stray_x, 2_500_000), (stray_x + 10, 2_500_000))
    doc.saveas(workdir / "far_stray.dxf")
    proc, result, out_dir = _render(workdir, workdir / "far_stray.dxf", epsg, "far_stray")
    _assert_invalid_args(proc, result, out_dir)
    assert f"EPSG:{epsg}" in result["message"]


def test_out_of_domain_metres_fail_closed(workdir):
    doc = ezdxf.new("R2010")
    _site(doc.modelspace(), 50_000_000, 50_000_000)
    doc.saveas(workdir / "utm_ood.dxf")
    proc, result, out_dir = _render(workdir, workdir / "utm_ood.dxf", "32650", "ood")
    _assert_invalid_args(proc, result, out_dir)


@pytest.mark.parametrize(
    "extent",
    [
        (-180, -90, 180, 90),  # whole world
        (170, 80, 180, 90),  # touches the antimeridian and the north pole
    ],
)
def test_world_extent_under_degree_epsg_still_renders(workdir, extent):
    # The tile padding pushes these past +/-180/90; only the drawing itself is validated, and the
    # published bounds are clamped to the WGS84 domain (#1773 review).
    x0, y0, x1, y1 = extent
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], close=True)
    doc.saveas(workdir / "world.dxf")
    proc, result, out_dir = _render(workdir, workdir / "world.dxf", "4326", "world")
    assert proc.returncode == 0, (proc.stdout, proc.stderr)
    lon_min, lat_min, lon_max, lat_max = result["wgs84_bbox"]
    assert -180 <= lon_min <= x0 and x1 <= lon_max <= 180, result["wgs84_bbox"]
    assert -90 <= lat_min <= y0 and y1 <= lat_max <= 90, result["wgs84_bbox"]
    assert lon_max == pytest.approx(180) and lat_max == pytest.approx(90)
    features = json.loads((out_dir / "features.geojson").read_text())
    ring = features["features"][0]["geometry"]["coordinates"][0]
    assert all(-180 <= lon <= 180 and -90 <= lat <= 90 for lon, lat in ring), ring

    png_dir = workdir / "world_png"
    proc = subprocess.run(
        [_binary(), "render", str(workdir / "world.dxf"), "--layout", "Model", "--no-rotate",
         "--tiles", "--epsg", "4326", "--max-zoom", "1", "--format", "png",
         "-o", str(png_dir), "--json"],
        capture_output=True, text=True, timeout=60, check=False,
    )
    assert proc.returncode == 0, (proc.stdout, proc.stderr)
    tiles = json.loads(proc.stdout)
    assert tiles["mode"] == "geo_xyz" and tiles["tile_count"] >= 1, tiles
    assert all(math.isfinite(v) for v in tiles["mercator_bbox"]), tiles["mercator_bbox"]


def test_geographic_epsg_cannot_reinterpret_projected_geodata(workdir):
    doc = ezdxf.new("R2010")
    _site(doc.modelspace(), 0, 0)
    gd = doc.modelspace().new_geodata()
    gd.dxf.design_point = (0, 0, 0)
    gd.dxf.reference_point = (500000, 2500000, 0)
    gd.coordinate_system_definition = (
        'PROJCS["CGCS2000 / 3-degree Gauss-Kruger CM 114E",AUTHORITY["EPSG","4547"]]'
    )
    doc.saveas(workdir / "geodata_4547.dxf")
    proc, result, out_dir = _render(workdir, workdir / "geodata_4547.dxf", "4326", "geo")
    _assert_invalid_args(proc, result, out_dir)
    assert "--epsg 4326" in result["message"]
