"""--tiles vector outputs honour the same clip regions as the raster tiles (#1251).

GeoJSON features (``--format geojson``) and the ``tiles_index`` label index of raster
tiles must only carry what the drawing shows: model content seen through a paper-space
viewport is cut at the viewport window (VPCLIP), and block content outside an XCLIP
boundary is gone. Content inside the windows, and unclipped drawings, stay untouched.
Inverted regions and nested chains are covered by the Rust unit tests of
``tiles::clip_view``, since ezdxf cannot author an inverted XCLIP this reader honours.
"""
import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf import xclip  # noqa: E402

VP = (50.0, 50.0, 250.0, 250.0)  # paper window of the only viewport, mm
EPS = 1e-6


def _binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(binary)


def _tiles(tmp_path, drawing, layout, fmt, name):
    out_dir = tmp_path / name
    subprocess.check_output(
        [_binary(), "render", str(drawing), "--layout", layout, "--no-rotate", "--tiles",
         "--min-zoom", "0", "--max-zoom", "1", "--format", fmt, "-o", str(out_dir), "--json"],
        timeout=60,
    )
    return out_dir


def _coords(geometry):
    stack = [geometry["coordinates"]]
    while stack:
        item = stack.pop()
        if item and isinstance(item[0], (int, float)):
            yield item
        else:
            stack.extend(item)


def _texts(features):
    return {f["properties"].get("text") for f in features if f["properties"].get("etype") == "TEXT"}


def _indexed_labels(out_dir):
    manifest = json.loads((out_dir / "tilemap.json").read_text())
    labels = {label for tile in manifest.get("tiles_index", []) for label in tile["labels"]}
    return labels, manifest["indexed_labels"]


def _viewport_sheet(tmp_path):
    (tmp_path / ".git").mkdir(exist_ok=True)  # Stop CAD context discovery at this fixture.
    doc = ezdxf.new("R2018", setup=True)
    doc.header["$INSUNITS"] = 4
    doc.layers.add("M")
    doc.layers.add("PAPER")
    m = {"layer": "M"}
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (10000, 0), (10000, 10000), (0, 10000)], close=True, dxfattribs=m)
    msp.add_line((-50000, 5000), (50000, 5000), dxfattribs=m)  # crosses both viewport edges
    msp.add_line((30000, 0), (40000, 0), dxfattribs=m)  # entirely outside the viewport
    msp.add_circle((25000, 9000), 500, dxfattribs=m)  # outside the viewport
    msp.add_text("NEAR_TXT", height=300, dxfattribs={**m, "insert": (2000, 2000)})
    msp.add_text("FAR_TXT", height=300, dxfattribs={**m, "insert": (21000, 2500)})
    lay = doc.layouts.new("SheetA")
    lay.page_setup(size=(420, 297), margins=(0, 0, 0, 0), units="mm")
    # The sheet border puts FAR_TXT's paper position (310, 125) on a generated tile.
    lay.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True,
                       dxfattribs={"layer": "PAPER"})
    # 1:100 viewport: paper (50..250)^2 shows model (-5000..15000)^2.
    lay.add_viewport(center=(150, 150), size=(200, 200),
                     view_center_point=(5000, 5000), view_height=20000)
    drawing = tmp_path / "vpclip.dxf"
    doc.saveas(drawing)
    return drawing


def test_geojson_cuts_model_content_at_the_viewport_window(tmp_path):
    drawing = _viewport_sheet(tmp_path)
    out_dir = _tiles(tmp_path, drawing, "SheetA", "geojson", "gj")
    features = json.loads((out_dir / "features.geojson").read_text())["features"]
    model = [f for f in features if f["properties"]["layer"] == "M"]
    assert model, "the visible model content must still be exported"
    for feature in model:
        for x, y in _coords(feature["geometry"]):
            assert VP[0] - EPS <= x <= VP[2] + EPS and VP[1] - EPS <= y <= VP[3] + EPS, feature
    texts = _texts(features)
    assert "NEAR_TXT" in texts
    assert "FAR_TXT" not in texts
    # The long line survives as its visible piece, cut exactly at both window edges.
    crossing = [f for f in model if f["geometry"]["type"] == "LineString"
                and all(abs(y - 150.0) < 1e-3 for _, y in f["geometry"]["coordinates"])]
    assert len(crossing) == 1, features
    xs = sorted(x for x, _ in crossing[0]["geometry"]["coordinates"])
    assert xs[0] == pytest.approx(VP[0], abs=1e-3) and xs[-1] == pytest.approx(VP[2], abs=1e-3)
    # The frame inside the window is kept whole.
    frames = [f for f in model if f["properties"].get("etype") == "LWPOLYLINE"]
    assert any(sorted(map(tuple, f["geometry"]["coordinates"][0]))[:1] == [(100.0, 100.0)]
               for f in frames), frames


def test_tiles_index_skips_labels_outside_the_viewport_window(tmp_path):
    drawing = _viewport_sheet(tmp_path)
    labels, indexed = _indexed_labels(_tiles(tmp_path, drawing, "SheetA", "png", "png"))
    assert labels == {"NEAR_TXT"}
    assert indexed == 1


def _xclip_drawing(tmp_path):
    (tmp_path / ".git").mkdir(exist_ok=True)
    doc = ezdxf.new("R2018", setup=True)
    blk = doc.blocks.new("B")
    blk.add_line((0, 50), (100, 50))
    blk.add_text("IN_CLIP", height=2, dxfattribs={"insert": (20, 20)})
    blk.add_text("OUT_CLIP", height=2, dxfattribs={"insert": (80, 80)})
    blk.add_point((80, 20))
    msp = doc.modelspace()
    ref = msp.add_blockref("B", (0, 0))
    clip = xclip.XClip(ref)
    clip.set_block_clipping_path([(0, 0), (50, 0), (50, 100), (0, 100)])
    msp.add_text("FREE_TXT", height=2, dxfattribs={"insert": (90, 90)})  # not clipped
    drawing = tmp_path / "xclip.dxf"
    doc.saveas(drawing)
    return drawing


def test_geojson_and_tiles_index_honour_xclip(tmp_path):
    drawing = _xclip_drawing(tmp_path)
    features = json.loads(
        (_tiles(tmp_path, drawing, "Model", "geojson", "gj") / "features.geojson").read_text()
    )["features"]
    assert _texts(features) == {"IN_CLIP", "FREE_TXT"}
    assert not [f for f in features if f["properties"].get("etype") == "POINT"]
    lines = [f for f in features if f["geometry"]["type"] in ("LineString", "MultiLineString")]
    for feature in lines:
        for x, _ in _coords(feature["geometry"]):
            assert -EPS <= x <= 50.0 + EPS, feature
    assert lines, "the clipped line keeps its visible half"
    labels, indexed = _indexed_labels(_tiles(tmp_path, drawing, "Model", "png", "png"))
    assert labels == {"IN_CLIP", "FREE_TXT"}
    assert indexed == 2


def test_unclipped_model_space_is_exported_whole(tmp_path):
    (tmp_path / ".git").mkdir()
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    msp.add_line((-50000, 5000), (50000, 5000))
    msp.add_text("FAR_TXT", height=300, dxfattribs={"insert": (21000, 2500)})
    drawing = tmp_path / "plain.dxf"
    doc.saveas(drawing)
    features = json.loads(
        (_tiles(tmp_path, drawing, "Model", "geojson", "gj") / "features.geojson").read_text()
    )["features"]
    line = [f for f in features if f["geometry"]["type"] == "LineString"]
    assert line and line[0]["geometry"]["coordinates"] == [[-50000, 5000], [50000, 5000]]
    assert "FAR_TXT" in _texts(features)
