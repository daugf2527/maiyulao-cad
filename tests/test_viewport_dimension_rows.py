"""A paper viewport keeps a DIMENSION it cuts as one row with its measurement (#1337)."""

import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if binary:
        return binary
    binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not binary.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return binary


@pytest.fixture(scope="module")
def drawing(tmp_path_factory):
    doc = ezdxf.new("R2010", setup=True)
    msp = doc.modelspace()
    msp.add_line((0, 0), (5000, 0))
    dim = msp.add_linear_dim(
        base=(2500, 600), p1=(0, 0), p2=(5000, 0), dimstyle="Standard",
        override={"dimtxt": 150, "dimasz": 120},
    )
    dim.render()
    # Every viewport is 1:50 (view height 2000 or 1000 model units over 40 or 20 mm).
    views = {
        # The right edge of the viewport cuts through the dimension.
        "CUT": dict(center=(60, 60), size=(80, 40), view_center_point=(1500, 300), view_height=2000),
        # The whole dimension is inside.
        "WHOLE": dict(center=(80, 60), size=(160, 40), view_center_point=(2500, 300), view_height=2000),
        # Only the middle of the dimension line crosses: no definition point, no text
        # and no block corner is inside, yet the line is drawn there.
        "SPAN": dict(center=(60, 60), size=(20, 20), view_center_point=(1200, 600), view_height=1000),
        # Nothing of the dimension is inside.
        "FAR": dict(center=(60, 60), size=(80, 40), view_center_point=(20000, 300), view_height=2000),
        # A detail view inside the U of the dimension (extension lines at x=0 and x=5000,
        # dimension line at y=600): inside the hull of its points, but no stroke is drawn.
        "INNER": dict(center=(60, 60), size=(20, 20), view_center_point=(2500, 300), view_height=200),
    }
    for name, view in views.items():
        doc.layouts.new(name).add_viewport(**view)
    path = tmp_path_factory.mktemp("vp_dim") / "viewport_dimension.dxf"
    doc.saveas(path)
    return path


def _dimensions(path, layout):
    out = subprocess.run(
        [_binary(), "query", path, "--layout", layout, "--type", "DIMENSION", "--include-points", "--json"],
        capture_output=True, text=True, timeout=60,
    )
    assert out.returncode == 0, out.stderr[-500:]
    return json.loads(out.stdout)["entities"]


def test_cut_dimension_stays_one_row_with_the_uncut_measurement(drawing):
    whole = _dimensions(drawing, "WHOLE")
    cut = _dimensions(drawing, "CUT")
    assert len(whole) == 1
    assert len(cut) == 1, [row["length"] for row in cut]
    assert cut[0]["length"] == pytest.approx(whole[0]["length"], rel=1e-9)
    assert cut[0]["handle"] == whole[0]["handle"]
    # The row keeps the whole point cloud of the dimension, not a cut zig-zag.
    assert len(cut[0]["points"]) == len(whole[0]["points"])


def test_dimension_line_crossing_the_viewport_is_kept_without_a_point_inside(drawing):
    whole = _dimensions(drawing, "WHOLE")
    span = _dimensions(drawing, "SPAN")
    assert len(span) == 1
    assert span[0]["length"] == pytest.approx(whole[0]["length"], rel=1e-9)


def test_dimension_outside_the_viewport_is_dropped(drawing):
    assert _dimensions(drawing, "FAR") == []


def test_viewport_inside_the_dimension_touching_no_stroke_drops_it(drawing):
    assert _dimensions(drawing, "INNER") == []
