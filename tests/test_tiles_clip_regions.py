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


def _viewport_sheet(tmp_path, add_model=None):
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
    if add_model:
        add_model(msp, m)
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


def test_geojson_keeps_the_drawn_vertices_of_a_long_line_cut_by_the_window(tmp_path):
    # A polyline some 2e7 paper mm long with two vertices inside the 200 mm window: only its
    # ends are cut, and the drawn vertices come out at the 4-decimal output precision.
    def add_model(msp, m):
        msp.add_lwpolyline([(-1e9, 5012.34), (3001.23, 5012.34), (7000.37, 6000.91), (1e9, 6000.91)],
                           dxfattribs=m)

    drawing = _viewport_sheet(tmp_path, add_model)
    out_dir = _tiles(tmp_path, drawing, "SheetA", "geojson", "gj")
    features = json.loads((out_dir / "features.geojson").read_text())["features"]
    paths = [f["geometry"]["coordinates"] for f in features
             if f["properties"]["layer"] == "M" and f["geometry"]["type"] == "LineString"
             and len(f["geometry"]["coordinates"]) > 2]
    assert len(paths) == 1, features
    want = [(50.0, 150.1234), (130.0123, 150.1234), (170.0037, 160.0091), (250.0, 160.0091)]
    assert len(paths[0]) == len(want), paths
    for got, exp in zip(paths[0], want):
        assert got == pytest.approx(exp, abs=1e-4), paths


def _segments(geometry):
    if geometry["type"] == "LineString":
        paths = [geometry["coordinates"]]
    else:
        assert geometry["type"] == "MultiLineString", geometry
        paths = geometry["coordinates"]
    return [(a, b) for path in paths for a, b in zip(path, path[1:])]


def _runs_along_window_right_edge(segments):
    """A piece along x = 250 is the window's own edge, which the outline never draws."""
    return any(abs(a[0] - VP[2]) < 1e-3 and abs(b[0] - VP[2]) < 1e-3
               and (abs(a[1] - b[1]) > 1e-3) for a, b in segments)


def test_geojson_cuts_closed_outlines_as_drawn_strokes(tmp_path):
    def add_outlines(msp, m):
        # Encloses the whole window (paper -100..400): nothing of it is drawn inside.
        msp.add_lwpolyline([(-20000, -20000), (30000, -20000), (30000, 30000), (-20000, 30000)],
                           close=True, dxfattribs=m)
        # Paper (200..300, 120..180): its left, top and bottom sides show up to x = 250.
        msp.add_lwpolyline([(10000, 2000), (20000, 2000), (20000, 8000), (10000, 8000)],
                           close=True, dxfattribs=m)
        # Paper centre (250, 150), radius 20: its left half shows.
        msp.add_circle((15000, 5000), 2000, dxfattribs=m)

    drawing = _viewport_sheet(tmp_path, add_outlines)
    out_dir = _tiles(tmp_path, drawing, "SheetA", "geojson", "gj")
    features = json.loads((out_dir / "features.geojson").read_text())["features"]
    model = [f for f in features if f["properties"]["layer"] == "M"]
    corners = {(VP[0], VP[1]), (VP[2], VP[1]), (VP[2], VP[3]), (VP[0], VP[3])}
    for feature in model:
        for x, y in _coords(feature["geometry"]):
            assert VP[0] - EPS <= x <= VP[2] + EPS and VP[1] - EPS <= y <= VP[3] + EPS, feature
            # Only the enclosing frame cut as a filled area would reach a window corner.
            assert all(abs(x - cx) > 1e-3 or abs(y - cy) > 1e-3 for cx, cy in corners), feature

    def outline(feature):
        xs = [x for x, _ in _coords(feature["geometry"])]
        ys = [y for _, y in _coords(feature["geometry"])]
        return min(xs) > VP[0] + 100 and min(ys) > 100 and max(ys) < 200

    rect = [f for f in model if f["properties"]["etype"] == "LWPOLYLINE" and outline(f)]
    assert len(rect) == 1, model
    assert rect[0]["properties"]["closed"] is True
    segs = _segments(rect[0]["geometry"])
    length = sum(((b[0] - a[0]) ** 2 + (b[1] - a[1]) ** 2) ** 0.5 for a, b in segs)
    assert length == pytest.approx(50 + 60 + 50, abs=1e-3), segs
    assert not _runs_along_window_right_edge(segs), segs
    assert min(x for a, b in segs for x in (a[0], b[0])) == pytest.approx(200.0, abs=1e-3)

    circles = [f for f in model if f["properties"]["etype"] == "CIRCLE"]
    assert len(circles) == 1, model  # the far circle outside the window stays gone
    assert circles[0]["properties"]["radius"] == pytest.approx(20.0)  # paper mm, as unclipped
    segs = _segments(circles[0]["geometry"])
    assert segs and not _runs_along_window_right_edge(segs), segs
    for x, y in (p for s in segs for p in s):
        assert ((x - 250) ** 2 + (y - 150) ** 2) ** 0.5 == pytest.approx(20.0, abs=1e-3)
        assert x <= VP[2] + EPS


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

