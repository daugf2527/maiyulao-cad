"""A03. Exercise real stdin and stdout while the client keeps stdin open."""

import json
import os
import subprocess
import sys
import time
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[1]
DRAWINGS = ROOT / "tests" / "fixtures" / "public_dwgs"


def _server_env(params):
    """Server environment: inherited CADPEEK_* / MAIYULAO_* settings are dropped (MCP limits set in
    the shell that runs pytest must not reach the server), then one worker and the test's params."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}
    return {**env, "CADPEEK_MCP_WORKERS": "1", **params}


@pytest.fixture
def server(request, tmp_path):
    target = ROOT / "rust" / "cadpeek_rs" / "target"
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = next(
            (path for path in (target / "debug" / "maiyulao-cad",
                               target / "release" / "maiyulao-cad") if path.is_file()),
            None,
        )
    assert binary, "Build the CLI or set MAIYULAO_CAD_BIN"
    proc = subprocess.Popen(
        [binary, "mcp", "--workspace", str(tmp_path)],
        env=_server_env(getattr(request, "param", {})),
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)
        proc.stdin.close()
        proc.stdout.close()
        proc.stderr.close()


def _call(i, heavy=False):
    filename = "canteen.dwg" if heavy else "sample_AC1018.dwg"
    args = {"file": str(DRAWINGS / filename)}
    args.update({"fields": "bbox"} if heavy else {"limit": 1})
    return {"jsonrpc": "2.0", "id": i, "method": "tools/call",
            "params": {"name": "cad_inspect" if heavy else "cad_query", "arguments": args}}


def _cancel(i):
    return {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": i}}


def _encode(messages):
    return b"".join(json.dumps(m).encode() + b"\n" for m in messages)


def _ellipse_lengths(native):
    """Independent quadrature for the open, monotone A2837 side projection."""
    import numpy as np
    from ezdxf.math import ConstructionEllipse

    g = native["geometry"]
    start, end = g["parameters"]
    ellipse = ConstructionEllipse(g["center"], g["major"], g["normal"], g["ratio"],
                                  start, end)
    axes = np.array([ellipse.major_axis, ellipse.minor_axis])
    linear = np.array(native["placement"]).reshape(4, 4)[:3, :3]
    nodes, weights = np.polynomial.legendre.leggauss(64)
    half = (end - start) / 2
    t = start + (nodes + 1) * half
    derivative = np.column_stack((-np.sin(t), np.cos(t))) @ axes @ linear.T
    return tuple(half * weights @ np.linalg.norm(derivative[:, :dim], axis=1)
                 for dim in (2, 3))


def _spline_reference(native, panels=1):
    """Use original knots when available. Fit-only rows verify the placed net only."""
    import numpy as np
    from ezdxf.math import BSpline

    g = native["geometry"]["data"]
    if g["controls"]:
        curves = [BSpline(g["controls"], order=g["degree"] + 1,
                          knots=g["knots"], weights=g["weights"] or None)]
        matrix = np.eye(4) if native["placement"] is None else np.asarray(native["placement"]).reshape(4, 4)
    else:
        net, = g["placed_parts"]
        assert len(net) == 8 and all(p[3] == 1 for p in net)
        curves = [BSpline([p[:3] for p in net[i:i+4]], order=4, knots=[0]*4+[1]*4)
                  for i in (0, 4)]
        matrix = np.eye(4)
    nodes, weights = np.polynomial.legendre.leggauss(32)
    lengths = np.zeros(2)
    for curve in curves:
        knots = curve.knots()
        for start, end in zip(knots, knots[1:]):
            if start == end:
                continue
            half = (end - start) / (2 * panels)
            for i in range(panels):
                ts = start + half * (2*i + nodes + 1)
                d = np.array([pair[1] for pair in curve.derivatives(ts, n=1)]) @ matrix[:3, :3].T
                for dim in (2, 3):
                    lengths[dim-2] += half * (weights @ np.linalg.norm(d[:, :dim], axis=1))
    if g["closed"]:
        chord = np.subtract(g["controls"][0], g["controls"][-1]) @ matrix[:3, :3].T
        lengths += [np.linalg.norm(chord[:2]), np.linalg.norm(chord)]
    samples = np.array([p for c in curves for p in c.points(np.linspace(0, c.max_t, 17))])
    return lengths, samples @ matrix[:3, :3].T + matrix[:3, 3]


def _check_source_pixels(path, view, samples):
    import numpy as np
    from PIL import Image

    with Image.open(path) as png:
        assert png.size == (view["width"], view["height"])
        ink = np.asarray(png.convert("RGB"))[:, :, 1] < 240
    pixels = (samples[:, :2] - view["scene_anchor"]) * view["pixel_scale"] + view["pixel_anchor"]
    np.testing.assert_allclose(view["pixel_basis"], np.diag(view["pixel_scale"]))
    for x, y in np.rint(pixels).astype(int):
        assert 0 <= x < ink.shape[1] and 0 <= y < ink.shape[0]
        assert ink[max(0, y-2):y+3, max(0, x-2):x+3].any(), (x, y)


@pytest.fixture
def source_call(server):
    from itertools import count

    ids = count(1)

    def call(verb, source, drawing="canteen.dwg", error=False, layout="Model", **options):
        request_id = next(ids)
        args = dict(file=str(DRAWINGS / drawing), layout=layout, no_rotate=True, **options)
        if source is not None:
            args["source"] = source
        server.stdin.write(_encode([dict(jsonrpc="2.0", id=request_id, method="tools/call",
            params=dict(name="cad_" + verb, arguments=args))]))
        server.stdin.flush()
        reply = json.loads(server.stdout.readline())
        assert reply["id"] == request_id and "result" in reply, reply
        result = reply["result"]
        assert result["isError"] is error, result
        text = result["content"][0]["text"]
        return text if error else json.loads(text)
    return call


@pytest.mark.parametrize("suffix,crop", [("png", False), ("png", True), ("jpg", False)])
def test_render_mapping_matches_encoded_strokes(source_call, tmp_path, suffix, crop):
    import ezdxf
    import numpy as np
    from PIL import Image

    drawing = tmp_path / "mapping.dxf"
    target = tmp_path / f"mapping.{suffix}"
    doc = ezdxf.new()
    points = np.array([[1.125, 2.375], [44.375, 61.125], [99.125, 11.375]])
    for x, y in points:
        doc.modelspace().add_line((x - 1, y), (x + 1, y))
        doc.modelspace().add_line((x, y - 1), (x, y + 1))
    doc.saveas(drawing)
    view = source_call("render", None, drawing=drawing, out=str(target), max_px=801,
                       max_kb=1, **({"bbox": [-10., -5., 120., 80.]} if crop else {}))
    pixels = (points - view["scene_anchor"]) @ np.array(view["pixel_basis"]).T + view["pixel_anchor"]
    with Image.open(target) as image:
        assert image.size == (view["width"], view["height"])
        assert image.width == (601 if suffix == "jpg" else 801)
        ink = np.asarray(image.convert("L")) < 225
    for x, y in np.floor(pixels).astype(int):
        assert ink[y-1:y+2, x-1:x+2].any(), (x, y)


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
@pytest.mark.parametrize("reverse,dx,scale", [(False, 0, 1), (True, 100000, 2)])
def test_overlapping_line_frames_are_partition_faces(source_call, tmp_path, layout, reverse, dx, scale):
    import ezdxf
    from functools import partial

    doc = ezdxf.new("R2018", units=4)
    space = doc.layouts.get(layout)
    # Two 8 x 6 rectangles overlap by 4 x 4. The intersection is a bounded
    # cell, with two proper crossings and no pinched or nested contour.
    for x, y in [(0, 0), (4, 2)]:
        pts = [(dx + scale*(x+a), scale*(y+b)) for a, b in
               [(0, 0), (8, 0), (8, 6), (0, 6), (0, 0)]]
        if reverse:
            pts.reverse()
        for a, b in zip(pts, pts[1:]):
            space.add_line(a, b)
    drawing = tmp_path / "crossing.dxf"
    doc.saveas(drawing)
    call = partial(source_call, drawing=drawing, layout=layout)
    full = call("measure", None, loops=True, limit=0)
    assert full["total_net_area"] == pytest.approx(80 * scale**2)
    assert sorted(r["area"] for r in full["loops"]) == pytest.approx(
        [a * scale**2 for a in (16, 32, 32)])
    assert "touching_hole_candidate_count" not in full
    assert call("measure", None)["total_net_area"] == pytest.approx(80 * scale**2)
    assert call("audit", None)["total_net_area_cad"] == pytest.approx(80 * scale**2)


@pytest.mark.parametrize("layout,reverse", [("Model", False), ("Layout1", True)])
def test_crossing_and_pinched_hole_on_same_frame(source_call, tmp_path, layout, reverse):
    import ezdxf
    from functools import partial

    doc = ezdxf.new("R2018", units=4)
    space = doc.layouts.get(layout)
    # The overlap and the diamond both have dual depth two. Only the
    # diamond touches the exterior at a single point without crossing it.
    for points in [
        [(0, 0), (8, 0), (8, 6), (0, 6), (0, 0)],
        [(4, 2), (12, 2), (12, 8), (4, 8), (4, 2)],
        [(2, 0), (3, 1), (2, 2), (1, 1), (2, 0)],
    ]:
        if reverse:
            points.reverse()
        for a, b in zip(points, points[1:]):
            space.add_line(a, b)
    drawing = tmp_path / "same_frame.dxf"
    doc.saveas(drawing)
    call = partial(source_call, drawing=drawing, layout=layout)
    full = call("measure", None, loops=True, limit=0)
    assert full["total_gross_area"] == pytest.approx(80)
    assert full["total_net_area"] == pytest.approx(78)
    assert full["touching_hole_candidate_count"] == 1
    hole, = [r for r in full["loops"] if "touching_hole_candidate" in r]
    assert hole["area"] == pytest.approx(2)
    assert call("measure", None)["total_net_area"] == pytest.approx(78)
    assert call("audit", None)["total_net_area_cad"] == pytest.approx(78)


def test_crossing_frames_with_coincident_sources_and_a_pinched_hole(source_call, tmp_path):
    import ezdxf

    doc = ezdxf.new("R2018", units=4)
    m = doc.modelspace()
    # Reversed fragments contribute at both crossing nodes before the
    # continuous sources. Another component has a genuine point-contact hole.
    m.add_line((8, 2), (8, 0))
    m.add_line((4, 6), (0, 6))
    for points in [
        [(0, 0), (8, 0), (8, 6), (0, 6), (0, 0)],
        [(4, 2), (12, 2), (12, 8), (4, 8), (4, 2)],
        [(20, 0), (30, 0), (30, 10), (20, 10), (20, 0)],
        [(25, 0), (27, 2), (25, 4), (23, 2), (25, 0)],
    ]:
        for a, b in zip(points, points[1:]):
            m.add_line(a, b)
    drawing = tmp_path / "multi_source.dxf"
    doc.saveas(drawing)
    result = source_call("measure", None, drawing=drawing, loops=True, limit=0)
    assert result["total_gross_area"] == pytest.approx(180)
    assert result["total_net_area"] == pytest.approx(172)
    assert result["touching_hole_candidate_count"] == 1
    hole, = [r for r in result["loops"] if "touching_hole_candidate" in r]
    assert hole["area"] == pytest.approx(8)


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
def test_touching_hole_candidate_keeps_source_before_pagination(source_call, tmp_path, layout):
    import ezdxf
    from functools import partial

    doc = ezdxf.new("R2018", units=4)
    space = doc.layouts.get(layout)
    outer = [(0, 0), (50, 0), (100, 0), (100, 100), (0, 100), (0, 0)]
    inner = [(50, 0), (70, 20), (50, 40), (30, 20), (50, 0)]
    for a, b in zip(outer, outer[1:]):
        space.add_line(a, b)
    handles = {space.add_line(a, b).dxf.handle for a, b in zip(inner, inner[1:])}
    drawing = tmp_path / "touching.dxf"
    doc.saveas(drawing)
    call = partial(source_call, drawing=drawing, layout=layout)
    full = call("measure", None, loops=True, limit=0, no_vertices=True)
    page = call("measure", None, loops=True, limit=1, no_vertices=True)
    assert page["truncated"] and len(page["loops"]) == 1
    for result in (full, page, call("measure", None), call("audit", None)):
        assert result["touching_hole_candidate_count"] == 1
    assert full["total_net_area"] == pytest.approx(9200)
    ring, = [r for r in full["loops"] if "touching_hole_candidate" in r]
    assert ring["area"] == pytest.approx(800)
    evidence = ring["touching_hole_candidate"]
    assert evidence["dual_depth"] == 2 and not evidence["from_duplicate"]
    sample = evidence["sample"]
    assert sample["handle_hex"] in handles and sample["chord"] == 0
    assert sorted(sample["chord_interval"]) == [0, 1]
    entity = call("query", sample["source_ref"])["entity"]
    assert entity["handle_hex"] == sample["handle_hex"] and entity["space"] == layout
    filtered = call("measure", None, loops=True, min_area=900)
    assert filtered["total"] == 1 and "touching_hole_candidate_count" not in filtered


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
def test_cluster_sample_direct_source_roundtrip(source_call, tmp_path, layout):
    import math
    from functools import partial
    import ezdxf
    from PIL import Image

    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("SLOT")
    for x, start, end in [(-15., .5, 1.5), (15., 1.5, .5)]:
        block.add_ellipse((x, 0), major_axis=(10, 0), ratio=.5,
                          start_param=start * math.pi, end_param=end * math.pi)
    block.add_line((-15, 5), (15, 5))
    block.add_line((-15 + 1.5e-5, -5), (15, -5))
    space = doc.layouts.get(layout)
    inserts = [space.add_blockref("SLOT", (x, 20)) for x in (30, 90)]
    if layout != "Model":
        doc.modelspace().add_blockref("SLOT", (30, 20))
        space.add_viewport(center=(30, 20), size=(60, 30), view_center_point=(30, 20),
                           view_height=30, status=2)
    call = partial(source_call, layout=layout)
    path = tmp_path / "repeat.dxf"
    doc.saveas(path)
    result = call("measure", None, drawing=path, loops=True, no_vertices=True)
    assert result["total"] == result["clustered_loop_count"] == 2
    refs = set()
    for ring, insert in zip(sorted(result["loops"], key=lambda r: r["bbox"][0]), inserts, strict=True):
        sample = ring["endpoint_cluster"]["sample"]
        ref = sample["source_ref"]
        refs.add(ref)
        assert sample["insert_handle_path"] == [insert.dxf.handle]
        candidates = call("query", sample["handle_hex"], drawing=path)
        assert candidates["total"] == 2
        pages = [call("query", sample["handle_hex"], drawing=path, limit=1, offset=index,
                      snapshot_version=candidates["snapshot_version"]) for index in (0, 1)]
        assert [p["next_offset"] for p in pages] == [1, None]
        assert [p["entities"][0] for p in pages] == candidates["entities"]
        entity = call("query", ref, drawing=path)["entity"]
        assert entity["space"] == layout
        if layout != "Model":
            assert "StaleSource" in source_call("query", ref, drawing=path, error=True)
        assert all(entity[k] == v for k, v in sample.items() if k != "chord")
        measured = call("measure", ref, drawing=path)
        if layout != "Model":
            assert measured["units"]["units_source"] == "plot_settings"
            assert measured["scope"] == "whole_paper_entity_paper_units"
        assert measured["entity"] == entity and measured["length_xy"] > 0
        for px in (320, 960):
            out = tmp_path / f"highlight-{ring['id']}-{px}.png"
            rendered = call("render", ref, drawing=path, out=str(out), max_px=px)
            assert rendered["entity"] == entity
            if layout != "Model":
                assert rendered["render"]["scope"] == "isolated_paper_geometry"
            with Image.open(out) as png:
                assert png.convert("RGB").getchannel("G").getextrema()[0] < 240
        assert call("measure", ref, drawing=path) == measured
    assert len(refs) == 2
    doc.modelspace().add_line((0, 1), (0, 3))
    doc.saveas(path)
    for ref in refs:
        assert "StaleSource" in call("query", ref, drawing=path, error=True)


def _paper_reference(native):
    """Re-evaluate direct, flat paper geometry independently of the Rust pipeline."""
    import math
    import numpy as np
    from ezdxf.entities import Arc, LWPolyline, Line
    from ezdxf.math import arc_angle_span_deg

    assert native["placement"] is None
    g = native["geometry"]
    if g["kind"] == "line":
        a, b = g["ends"]
        parts = [Line.new(dxfattribs=dict(start=a, end=b))]
    elif g["kind"] == "circular":
        start, end = np.degrees(g["angles"])
        parts = [Arc.new(dxfattribs=dict(center=g["center"], radius=g["radius"],
                                         start_angle=start, end_angle=end, extrusion=g["normal"]))]
    else:
        assert g["kind"] == "planar"
        poly = LWPolyline.new(dxfattribs=dict(elevation=g["elevation"], extrusion=g["normal"]))
        poly.set_points(g["xy_bulge"], format="xyb")
        poly.closed = g["closed"]
        parts = poly.virtual_entities()

    lengths = np.zeros(2)
    samples = []
    for part in parts:
        d = part.dxf
        if part.dxftype() == "LINE":
            delta = np.subtract(d.end, d.start)
            lengths += [np.linalg.norm(delta[:2]), np.linalg.norm(delta)]
            samples.extend(np.linspace(tuple(d.start), tuple(d.end), 17))
        else:
            assert part.dxftype() == "ARC" and abs(d.extrusion.z) == 1 and not any(d.extrusion.xy)
            lengths += d.radius * math.radians(arc_angle_span_deg(d.start_angle, d.end_angle))
            samples.extend(part.vertices(part.angles(65)))
    assert samples
    return lengths, np.asarray(samples)


def test_native_paper_cluster_corpus(source_call, tmp_path):
    """Follow every affected paper ring back to its native source, once per reference."""
    from collections import defaultdict
    from functools import partial
    if os.environ.get("CAD_REVIEW_PAPER_FILE"):
        path = Path(os.environ["CAD_REVIEW_PAPER_FILE"]).resolve(strict=True)
        layout = os.environ["CAD_REVIEW_PAPER_LAYOUT"]
    else:
        import ezdxf
        doc = ezdxf.new("R2010", units=4)
        layout = "Layout1"
        paper = doc.layouts.get(layout)
        for x in (30, 90):
            paper.add_arc((x - 15, 20), 5, 90, 270)
            paper.add_arc((x + 15, 20), 5, 270, 90)
            paper.add_line((x - 15, 25), (x + 15, 25))
            paper.add_line((x - 15 + 1.5e-5, 15), (x + 15, 15))
        path = tmp_path / "paper-clusters.dxf"
        doc.saveas(path)
    assert layout.lower() not in ("auto", "all", "model")
    call = partial(source_call, drawing=path, layout=layout)
    result = call("measure", None, loops=True, limit=0, no_vertices=True)
    assert result["active_layout"] == layout
    assert not result["truncated"] and not result["loops_incomplete"] and not result["degraded"]
    assert result["units"]["units_source"] == "plot_settings"
    samples = defaultdict(list)
    for ring in result["loops"]:
        if "endpoint_cluster" in ring:
            sample = ring["endpoint_cluster"]["sample"]
            assert sample and sample["space"] == layout
            samples[sample["source_ref"]].append(sample)
    assert sum(map(len, samples.values())) == result["clustered_loop_count"] > 0
    for ref, rows in samples.items():
        query = call("query", ref)
        measured = call("measure", ref)
        assert query["units"] == measured["units"] == result["units"]
        assert query["snapshot_version"] == measured["snapshot_version"]
        assert measured["entity"] == query["entity"]
        assert measured["length_xy"] > 0
        lengths, points = _paper_reference(query["entity"]["native"])
        assert measured["length_xy"] == pytest.approx(lengths[0], rel=1e-9, abs=1e-8)
        assert measured["length_3d"] == pytest.approx(lengths[1], rel=1e-9, abs=1e-8)
        for sample in rows:
            assert all(query["entity"][k] == v for k, v in sample.items() if k != "chord")
        for px in (320, 960):
            path_out = tmp_path / f"paper-{px}.png"
            rendered = call("render", ref, out=str(path_out), max_px=px)
            assert rendered["snapshot_version"] == query["snapshot_version"]
            assert rendered["entity"] == query["entity"]
            view = rendered["render"]
            assert view["scope"] == "isolated_paper_geometry"
            _check_source_pixels(path_out, view, points)
            path_out.unlink()
        assert call("measure", ref) == measured


@pytest.mark.parametrize("inverted", [False, True])
def test_xclip_source_keeps_original_and_measures_only_visible_strokes(source_call, tmp_path, inverted):
    import math
    import ezdxf
    from ezdxf.xclip import XClip
    from PIL import Image

    doc = ezdxf.new("R2018")
    block = doc.blocks.new("PART")
    line = block.add_line((-5, 0), (5, 0))
    circle = block.add_circle((0, 0), 2)
    parent = doc.blocks.new("PARENT")
    insert = parent.add_blockref("PART", (0, 0))
    clip = XClip(insert)
    clip.set_block_clipping_path([(0, -3), (6, -3), (6, 3), (0, 3)])
    if inverted:
        clip.invert_clipping_path(ignore_acad_compatibility=True)
    wrapper = doc.modelspace().add_blockref("PARENT", (10, 20), dxfattribs={"rotation": 90})
    wrapper.grid((1, 2), (12, 15))
    XClip(wrapper).set_block_clipping_path([(-4, -4), (4, 4)])
    path = tmp_path / "nested.dxf"
    doc.saveas(path)

    for entity, length, visible in [(line, 10, 4), (circle, 4 * math.pi, 2 * math.pi)]:
        raw = source_call("query", entity.dxf.handle, drawing=path)
        assert raw["total"] == 2
        for row in raw["entities"]:
            assert row["xclip_count"] == 2
            ref = row["source_ref"]
            query = source_call("query", ref, drawing=path)
            assert [c["insert_depth"] for c in query["xclips"]] == [1, 2]
            assert [c["inverted"] for c in query["xclips"]] == [False, inverted]
            measured = source_call("measure", ref, drawing=path)
            assert measured["entity"] == query["entity"] == row
            assert measured["length_xy"] == pytest.approx(length)
            assert measured["length_3d"] == pytest.approx(length)
            clipped = measured["xclip"]
            assert clipped["length_xy"] == pytest.approx(visible, rel=2e-6)
            if entity is circle:
                assert clipped["enclosed_area_xy"] == pytest.approx(2 * math.pi, rel=2e-6)
            else:
                assert clipped["enclosed_area_xy"] is None
            for px in (320, 960):
                target = tmp_path / "highlight.png"
                image = source_call("render", ref, drawing=path, out=str(target), max_px=px)
                assert image["xclip"] == clipped
                with Image.open(target) as png:
                    ink = png.convert("RGB").getchannel("G")
                    w, h = ink.size
                    top = ink.crop((0, 0, w, h // 2 - 4))
                    bottom = ink.crop((0, h // 2 + 4, w, h))
                    assert (top.getextrema()[0] < 240) is not inverted
                    assert (bottom.getextrema()[0] < 240) is inverted
            assert source_call("measure", ref, drawing=path) == measured


def test_source_planar_field_evidence(source_call, server, tmp_path):
    import ezdxf

    doc = ezdxf.new("R2010", units=0)
    part = doc.blocks.new("WIDTHS")
    lw = part.add_lwpolyline([(0, 0, 0, 0), (3, 0, 2, 4), (3, 4, 0, 0)], format="xyse")
    lw.dxf.flags = 128
    constant = part.add_lwpolyline([(0, 0), (2, 0)], dxfattribs={"const_width": 1.25, "thickness": -2})
    legacy = part.add_polyline2d([(0, 0), (1, 2), (2, 3)],
        dxfattribs={"default_start_width": 1, "default_end_width": 3})
    legacy.vertices[0].dxf.start_width = 4
    legacy.vertices[0].dxf.end_width = 5
    inherited = part.add_polyline2d([(0, 0), (5, 7)],
        dxfattribs={"default_start_width": 2, "default_end_width": 6})
    label = part.add_text("SAMPLE")
    point = part.add_point((2, 3, 4), dxfattribs={"angle": 37.5})
    for x in (0, 25):
        doc.modelspace().add_blockref("WIDTHS", (x, 0, 0))
    path = tmp_path / "widths.dxf"
    doc.saveas(path)
    decoded = ezdxf.readfile(path)
    for item in (lw, constant, legacy, inherited, label, point):
        handle = item.dxf.handle
        result = source_call("query", handle, drawing=path)
        assert result["unit_evidence"]["status"] == "unitless_or_default"
        assert result["unit_evidence"]["explicit_presence"] == "insufficient_evidence"
        cli = subprocess.check_output([server.args[0], "query", path, "--source", handle,
                                       "--layout", "Model", "--no-rotate", "--json"])
        assert json.loads(cli) == result
        a, b = result["entities"]
        assert a["source_ref"] != b["source_ref"]
        assert a["field_evidence"] == b["field_evidence"]
        evidence = a["field_evidence"]
        assert evidence["explicit_presence"] == "insufficient_evidence"
        if item is label:
            assert a["native_status"] == "scene_only"
            assert a["representation"] == {"kind": "text_anchor"}
            assert evidence["thickness"] == "no_native_record"
            assert evidence["native_fields"] is None
            continue
        native = a["native"]["geometry"]
        assert native == b["native"]["geometry"]
        if item is point:
            assert native["location"] == [2, 3, 4]
            assert native["x_axis_angle"] == decoded.entitydb[handle].dxf.angle == 37.5
            assert evidence["native_fields"]["x_axis_angle"] == "decoded"
            continue
        attrs = native["attributes"]
        assert evidence["native_fields"]["attributes.vertex_overrides"] == (
            "decoded" if attrs["vertex_overrides"] else "decoded_empty")
        assert evidence["vertex_override_defaults"] == {"widths": [0, 0], "vertex_id": 0}
        raw = decoded.entitydb[handle]
        if item is constant:
            assert evidence["thickness"] == "decoded"
            assert native["thickness"] == raw.dxf.thickness == -2
            assert attrs["constant_width"] == raw.dxf.const_width == 1.25
            assert attrs["vertex_overrides"] == []
        else:
            assert evidence["thickness"] == "decoded_zero"
            assert native["thickness"] == 0
            if item is lw:
                assert attrs["plinegen"]
                assert attrs["vertex_overrides"] == [{"index": 1, "widths": [2, 4], "vertex_id": 0}]
            else:
                # The DXF reader resolves inherited widths before the scene sees them.
                defaults = [raw.dxf.default_start_width, raw.dxf.default_end_width]
                assert attrs["default_widths"] == ([0, 0] if item is legacy else defaults)
                assert attrs["vertex_overrides"] == [
                    {"index": i, "vertex_id": 0, "widths": [
                        v.dxf.get("start_width", defaults[0]), v.dxf.get("end_width", defaults[1])]}
                    for i, v in enumerate(raw.vertices)
                ]
        measured = source_call("measure", a["source_ref"], drawing=path)
        assert measured["entity"] == a
        if item is lw:
            assert measured["length_xy"] == measured["length_3d"] == 7



def test_query_polyline_width_summaries(source_call, server, tmp_path):
    import ezdxf

    doc = ezdxf.new("R2010", units=4)
    part = doc.blocks.new("WIDTH_PROBE")
    fixed = part.add_lwpolyline([(0, 0), (12, 0)], dxfattribs={"const_width": 60})
    vertex_fixed = part.add_lwpolyline([(0, 2, 18, 18), (12, 2, 90, 90)], format="xyse")
    taper = part.add_lwpolyline([(0, 4, 2, 4), (12, 4, 0, 0)], format="xyse")
    closed = part.add_lwpolyline([(0, 6, 18, 18), (12, 6, 22, 22)], format="xyse", close=True)
    fixed_old = part.add_polyline2d([(0, 8), (12, 8)],
        dxfattribs={"default_start_width": 70, "default_end_width": 70})
    taper_old = part.add_polyline2d([(0, 10), (12, 10)],
        dxfattribs={"default_start_width": 5, "default_end_width": 10})
    zero_old = part.add_polyline2d([(0, 12), (12, 12)],
        dxfattribs={"default_start_width": 45, "default_end_width": 45})
    zero_old.vertices[0].dxf.start_width = 0
    zero_old.vertices[0].dxf.end_width = 0
    conflicting = part.add_lwpolyline([(0, 14, 2, 4), (12, 14, 0, 0)], format="xyse",
                                     dxfattribs={"const_width": 60})
    line = part.add_line((0, 16), (12, 16))
    poly3d = part.add_polyline3d([(0, 18, 0), (12, 18, 3)])
    # Nonuniform placement must not change the stored source width.
    doc.modelspace().add_blockref("WIDTH_PROBE", (0, 0), dxfattribs={"xscale": 2, "yscale": 3})
    path = tmp_path / "width_summaries.dxf"
    doc.saveas(path)
    # ezdxf may omit a 0-valued optional tag, which would then inherit 45.
    # Ensure this fixture records explicit zero widths on the first VERTEX.
    lines = path.read_text(encoding="ascii").splitlines()
    tags = list(zip(lines[::2], lines[1::2]))
    start = next(i for i, (code, value) in enumerate(tags)
                 if code.strip() == "5" and value == zero_old.vertices[0].dxf.handle)
    end = next(i for i in range(start + 1, len(tags)) if tags[i][0].strip() == "0")
    present = {code.strip() for code, _ in tags[start:end]}
    tags[end:end] = [(code, "0.0") for code in ("40", "41") if code not in present]
    path.write_text("\n".join(value for tag in tags for value in tag) + "\n", encoding="ascii")

    for include_points in (False, True):
        cli = [server.args[0], "query", path, "--layout", "Model", "--no-rotate", "--layer", "0", "--json"]
        if include_points:
            cli.append("--include-points")
        result = json.loads(subprocess.check_output(cli, timeout=30))
        mcp = source_call("query", None, drawing=path, layers="0", include_points=include_points)
        assert result == mcp
        rows = {r["handle_hex"]: r for r in result["entities"]}
        for entity, width, varying in [
            (fixed, 60, False), (vertex_fixed, 18, False), (taper, None, True),
            (closed, None, True), (fixed_old, 70, False), (taper_old, None, True),
            (zero_old, 0, False),
        ]:
            row = rows[entity.dxf.handle]
            assert row["const_width"] == width
            assert row["has_varying_width"] is varying
            assert row["width_space"] == "source_entity"
            assert "width_unavailable_reason" not in row
            assert bool(row["points"]) == include_points
        row = rows[conflicting.dxf.handle]
        assert row["const_width"] is row["has_varying_width"] is None
        assert row["width_unavailable_reason"] == "conflicting_constant_and_vertex_widths"
        for entity in (line, poly3d):
            assert "const_width" not in rows[entity.dxf.handle]
            assert "has_varying_width" not in rows[entity.dxf.handle]

def test_polyline_native_projection_and_highlight(source_call, tmp_path):
    import math
    import ezdxf
    from ezdxf.xclip import XClip
    from PIL import Image

    doc = ezdxf.new("R2018")
    part = doc.blocks.new("POLYS")
    folded = part.add_lwpolyline([(-5, 0), (5, 0), (-5, 0), (5, 0)])
    spatial = part.add_polyline3d([(0, 0, 0), (0, 0, 4), (3, 0, 4)])
    # One negative semicircle and one straight closing segment.
    arc = part.add_lwpolyline([(-1, 0, -1), (1, 0, 0)], format="xyb", close=True)
    tilted = part.add_lwpolyline([(0, 0), (3, 4)], dxfattribs={"extrusion": (0, 1, 0)})
    ref = doc.modelspace().add_blockref("POLYS", (8, 9, 10),
                                       dxfattribs={"xscale": -2, "yscale": 2, "zscale": 2,
                                                   "rotation": 90})
    XClip(ref).set_block_clipping_path([(-2, -4), (2, 4)])
    path = tmp_path / "polys.dxf"
    doc.saveas(path)

    for entity, xy, length, visible in (
        (folded, 60, 60, 24), (spatial, 6, 14, 4),
        (arc, 2 * math.pi + 4, 2 * math.pi + 4, 2 * math.pi + 4), (tilted, 6, 10, 4),
    ):
        row, = source_call("query", entity.dxf.handle, drawing=path)["entities"]
        native = row["native"]["geometry"]
        assert native["closed"] is (entity is arc)
        if entity is arc:
            assert native["xy_bulge"][0][-1] == -1
        result = source_call("measure", row["source_ref"], drawing=path)
        assert result["length_xy"] == pytest.approx(xy)
        assert result["length_3d"] == pytest.approx(length)
        bounds = result["length_bounds"]
        assert bounds["scope"] == "placed_native_polyline_before_clipping"
        for axis, expected in (("xy", xy), ("3d", length)):
            lo, hi = bounds[axis]
            assert lo - 1e-12 <= expected <= hi + 1e-12
        detail = result["polyline"]
        assert detail["native_length_xy"] == pytest.approx(xy)
        assert detail["sampled_length_xy"] + detail["length_correction_xy"] == pytest.approx(xy)
        if entity is arc:
            assert detail["area_correction_xy"] > 0
            assert detail["sampled_area_xy"] + detail["area_correction_xy"] == pytest.approx(2 * math.pi)
        else:
            assert detail["area_correction_xy"] is None
        assert result["xclip"]["length_xy"] == pytest.approx(visible, rel=2e-6)
        if entity is arc:
            assert result["xclip"]["enclosed_area_xy"] == pytest.approx(2 * math.pi, rel=2e-6)
        for px in (320, 960):
            out = tmp_path / f"highlight-{px}.png"
            image = source_call("render", row["source_ref"], drawing=path, out=str(out), max_px=px)
            assert image["xclip"] == result["xclip"]
            with Image.open(out) as png:
                assert png.convert("RGB").getchannel("G").getextrema()[0] < 240
        assert source_call("measure", row["source_ref"], drawing=path) == result


def test_polyline_source_measure_ignores_zero_chord_bulges(source_call, server, tmp_path):
    import math
    import ezdxf

    doc = ezdxf.new("R2018")
    model = doc.modelspace()
    duplicate = [(0, 0, 1), (0, 0, 0), (3, 4, 0)]
    cases = [
        (model.add_lwpolyline(duplicate, format="xyb"), 5, 2, 0, 0, 1),
        (model.add_polyline2d(duplicate, format="xyb"), 5, 2, 0, 0, 1),
        (model.add_lwpolyline([(20, 0, -0.5), (20, 0, 1), (22, 0, 0)],
                              format="xyb"), math.pi, 2, 1, 0, -0.5),
        (model.add_lwpolyline([(40, 0, 0), (43, 4, 0), (40, 0, 1)],
                              format="xyb", close=True), 10, 3, 0, 2, 1),
        (model.add_lwpolyline([(50, 0, 1), (50, 0, 0)], format="xyb"),
         0, 1, 0, 0, 1),
    ]
    drawing = tmp_path / "zero-chord-bulges.dxf"
    doc.saveas(drawing)
    for entity, expected, segments, arcs, duplicate_index, stored_bulge in cases:
        row, = source_call("query", entity.dxf.handle, drawing=drawing)["entities"]
        vertices = row["native"]["geometry"]["xy_bulge"]
        assert vertices[duplicate_index][-1] == stored_bulge
        assert vertices[duplicate_index][:2] == vertices[(duplicate_index + 1) % len(vertices)][:2]

        selector = row["source_ref"]
        mcp = source_call("measure", selector, drawing=drawing)
        cli = json.loads(subprocess.check_output(
            [server.args[0], "measure", str(drawing), "--source", selector,
             "--layout", "Model", "--no-rotate", "--json"], env=_server_env({})
        ))
        for result in (mcp, cli):
            assert result["length_xy"] == pytest.approx(expected)
            assert result["length_3d"] == pytest.approx(expected)
            assert result["polyline"]["native_length_xy"] == pytest.approx(expected)
            assert result["polyline"]["segment_count"] == segments
            assert result["polyline"]["bulge_count"] == arcs
            for axis in ("xy", "3d"):
                lo, hi = result["length_bounds"][axis]
                assert lo - 1e-12 <= expected <= hi + 1e-12


def test_short_native_arc_after_scaling(source_call, tmp_path):
    import ezdxf
    import math
    import numpy as np

    doc = ezdxf.new("R2018")
    block = doc.blocks.new("MICRO_ARCS")
    arcs = [block.add_lwpolyline([(0, 0, sign), (2e-10, 0, 0)], format="xyb")
            for sign in (-1, 1)]
    for i, sy in enumerate((1, 2)):
        doc.modelspace().add_blockref("MICRO_ARCS", (i * 10, 0), dxfattribs={
            "xscale": -1e10, "yscale": sy * 1e10, "zscale": 1e10})
    path = tmp_path / "scaled.dxf"
    doc.saveas(path)
    nodes, weights = np.polynomial.legendre.leggauss(96)
    t = (nodes + 1) * math.pi / 2
    for arc in arcs:
        rows = source_call("query", arc.dxf.handle, drawing=path)["entities"]
        assert len(rows) == 2
        for row in rows:
            sy = abs(row["native"]["placement"][5]) / 1e10
            expected = math.pi / 2 * np.dot(weights, np.hypot(np.sin(t), sy * np.cos(t)))
            result = source_call("measure", row["source_ref"], drawing=path)
            for axis in ("xy", "3d"):
                lo, hi = result["length_bounds"][axis]
                assert lo <= expected <= hi
                assert result["length_" + axis] == pytest.approx(expected, rel=1e-12)
            assert result["polyline"]["scene_minus_native_xy"] == pytest.approx(0, abs=1e-12)


def test_curve_parameters_survive_measurement_and_highlight(source_call, tmp_path):
    import ezdxf
    import math
    from functools import partial

    doc = ezdxf.new("R2018", units=4)
    block = doc.blocks.new("PARAMETERS")
    line = block.add_line((1, 2, 3), (4, 5, 6))
    arc = block.add_arc((2, 4, 1), 3, 30, 150, dxfattribs={"extrusion": (0, 1, 0)})
    ellipse = block.add_ellipse((3, 2, 1), major_axis=(5, 1, 0), ratio=0.4,
                                start_param=0.1, end_param=3.2)
    poly = block.add_lwpolyline([(0, 0, -0.5), (3, 1, 0.25), (4, 3, 0)], format="xyb")
    controls = [(0, 0, 1), (2, 2, 9), (4, 0, 2)]
    spline = block.add_rational_spline(controls, weights=[1, 2, 1], degree=2,
                                       knots=[3, 3, 3, 5, 5, 5])
    fit = block.add_spline([(0, 0, 0), (1, 2, 3), (4, -1, 2), (8, 1, 5)])
    insert = doc.modelspace().add_blockref("PARAMETERS", (15, 10, 5), dxfattribs={
        "rotation": 37, "xscale": -2, "yscale": 3, "zscale": 4})
    path = tmp_path / "params.dxf"
    doc.saveas(path)
    call = partial(source_call, drawing=path, layout="Model")
    for entity in (line, arc, ellipse, poly, spline, fit):
        row, = call("query", entity.dxf.handle)["entities"]
        assert row["insert_handle_path"] == [insert.dxf.handle]
        native = row["native"]["geometry"]
        if entity is line:
            assert native["ends"] == [[1, 2, 3], [4, 5, 6]]
        elif entity is arc:
            assert native["normal"] == [0, 1, 0]
            assert native["angles"] == pytest.approx([math.pi/6, 5*math.pi/6])
        elif entity is ellipse:
            assert native["major"] == [5, 1, 0] and native["ratio"] == 0.4
            assert native["parameters"] == [0.1, 3.2]
        elif entity is poly:
            assert native["xy_bulge"] == [[0, 0, -0.5], [3, 1, 0.25], [4, 3, 0]]
        elif entity is spline:
            data = native["data"]
            assert data["degree"] == 2 and data["weights"] == [1, 2, 1]
            assert data["knots"] == [3, 3, 3, 5, 5, 5]
            assert data["controls"] == [list(p) for p in controls]
        else:
            data = native["data"]
            assert data["knots"] == [] and data["controls"] == []
            assert data["fit"] == [[0, 0, 0], [1, 2, 3], [4, -1, 2], [8, 1, 5]]
        ref = row["source_ref"]
        measured = call("measure", ref)
        assert measured["entity"] == row
        out = tmp_path / (entity.dxf.handle + ".png")
        assert call("render", ref, out=str(out), max_px=320)["entity"] == row
        assert out.read_bytes().startswith(b"\x89PNG")
        if entity is fit:
            assert measured["spline"]["fit_reconstruction"]["boundary"] == ["natural", "natural"]
        if entity is spline:
            assert "fit_reconstruction" not in measured["spline"]


def test_translated_native_curve_metrics(source_call, tmp_path):
    import ezdxf
    import math
    from functools import partial

    doc = ezdxf.new("R2018", units=4)
    block = doc.blocks.new("MICRO")
    line = block.add_line((0, 0, 0), (0.00003, 0.00004, 0.00012))
    fit = [(0, 0, 0), (1, 2, 3), (4, -1, 2), (8, 1, 5)]
    spline = block.add_spline(fit)
    for shift in (0, 2**40):
        doc.modelspace().add_blockref("MICRO", (shift, shift, shift), dxfattribs={
            "xscale": -2, "yscale": 3, "zscale": 4, "rotation": 30})
    path = tmp_path / "far.dxf"
    doc.saveas(path)
    call = partial(source_call, drawing=path, layout="Model")
    expected = [math.hypot(6e-5, 12e-5), math.hypot(6e-5, 12e-5, 48e-5)]
    total = 0.
    for entity in (line, spline):
        rows = call("query", entity.dxf.handle)["entities"]
        assert len(rows) == 2
        assert len({r["source_ref"] for r in rows}) == 2
        previous = None
        for row in rows:
            result = call("measure", row["source_ref"])
            assert result["entity"] == row
            if entity is spline:
                assert row["native"]["geometry"]["data"]["knots"] == []
                detail = result["spline"]
                assert detail["fit_reconstruction"]["max_station_residual_3d"] == 0
                assert detail["fit_reconstruction"]["curve_error_bound"] is None
                if row["bbox"][0] > 1e10:
                    assert detail["metric_frame"] == "before_translation"
                # Independent SciPy integration at the original chord breaks.
                expected = [29.091583174188045, 42.56774788442759]
            measured = [result["length_xy"], result["length_3d"]]
            assert measured == pytest.approx(expected, rel=1e-10, abs=1e-16)
            if previous is not None:
                assert measured == previous
            previous = measured
            total += measured[0]
    assert call("measure", None)["total_linear_length"] == pytest.approx(total, rel=1e-10)


def test_projected_solid_source_preserves_conic_and_wire_evidence(source_call, server):
    result = source_call("query", "A19EC", limit=0)
    assert result["returned"] == result["total"] > 1
    assert not result["truncated"]
    parts = result["entities"]
    assert len({e["source_ref"] for e in parts}) == len(parts)
    assert len({e["projection"]["conic"] is None for e in parts}) == 2
    for e in parts:
        assert e["native"] is None and e["native_status"] == "scene_only"
        assert e["representation"] == {"kind": "exploded", "complete": True}
        assert e["projection"]["point_count"] >= 2
        assert e["projection"]["scope"] == "scene_xy_before_clipping"
    conic = next(e for e in parts if e["projection"]["conic"] is not None)
    cli = subprocess.check_output([server.args[0], "query", DRAWINGS / "canteen.dwg",
                                   "--source", conic["source_ref"], "--layout", "Model",
                                   "--no-rotate", "--json"])
    assert json.loads(cli)["entity"] == conic
    assert "MissingSource" in source_call("measure", conic["source_ref"], error=True)


def test_affine_arc_lengths_and_geometric_bounds(source_call, tmp_path):
    import math
    import ezdxf
    import numpy as np

    doc = ezdxf.new("R2010", units=4)
    path = tmp_path / "scaled-arcs.dxf"
    cases = []
    for i, ratio in enumerate((1., .1, .01, .001, 1e-5, 1e-7)):
        block = doc.blocks.new(f"ARC{i}")
        arc = block.add_arc((0, 0), 1, 130, 250)
        doc.modelspace().add_blockref(block.name, (i * 3, 0), dxfattribs={"yscale": ratio})
        cases.append((arc.dxf.handle, ratio))
    doc.saveas(path)

    # Integrate from the turning point outwards on both sides using fixed,
    # logarithmically spaced panels independent of the runtime subdivision.
    nodes, weights = np.polynomial.legendre.leggauss(64)
    distance = np.r_[0., np.geomspace(1e-12, 1., 45)]
    endpoints = np.radians([50., 70.])[:, None] * distance
    half = np.diff(endpoints)[..., None] / 2
    t = endpoints[:, :-1, None] + half * (1 + nodes)
    for handle, ratio in cases:
        row, = source_call("query", handle, drawing=path)["entities"]
        result = source_call("measure", row["source_ref"], drawing=path)
        expected = math.fsum((half * weights * np.hypot(np.sin(t), ratio * np.cos(t))).flat)
        bounds = result["length_bounds"]
        assert bounds["includes_roundoff"] is False
        for dim in ("xy", "3d"):
            lo, hi = bounds[dim]
            assert lo <= expected <= hi
            assert result["length_" + dim] == pytest.approx(expected, rel=2e-13, abs=1e-15)


def test_spline_length_rechecks(source_call):
    """Cover each drawing/handle that failed one-pass Curvo quadrature."""
    drawings = {
        "canteen.dwg": (
            "9CA63 9CA64 9CA67 9CA68 9CA8D 9CA8E 9CA91 9CA92 9EC83 9EC84 "
            "9EC88 9EC89 9ECB0 9ECB1 9ECB5 9ECB6 9ECFC 9ECFD 9ED00 9ED01 "
            "9EDB9 9EDBA 9EDBD 9EDBE A490D A4930 A4AFC A4B1C 9FB15"
        ),
        "sample_AC1014.dwg": "433 434",
        "sample_AC1015.dwg": "433 434",
        "sample_AC1018.dwg": "433 434",
        "xref_office/new-office-layout-with-xref.dwg": "4F6 4F7",
    }
    for drawing, handles in drawings.items():
        for handle in handles.split():
            row = source_call("query", handle, drawing=drawing, limit=1)["entities"][0]
            measured = source_call("measure", row["source_ref"], drawing=drawing)
            assert measured["entity"] == row
            first, _ = _spline_reference(row["native"], panels=8)
            refined, _ = _spline_reference(row["native"], panels=32)
            assert first == pytest.approx(refined, abs=1e-10)
            assert measured["length_xy"] == pytest.approx(refined[0], abs=1e-10)
            assert measured["length_3d"] == pytest.approx(refined[1], abs=1e-10)
            assert measured["error_bound"] is None
            assert measured["spline"]["quadrature_delta"] >= 0
            bounds = measured["length_bounds"]
            assert bounds["method"] == "bezier_chords_and_control_polygons"
            assert bounds["includes_roundoff"] is False
            for dim, value in zip(("xy", "3d"), refined, strict=True):
                lo, hi = bounds[dim]
                eps = 1e-10 * max(1, value)
                assert lo - eps <= value <= hi + eps


def test_source_shared_layers_elevations_and_missing_reference(source_call, server, tmp_path):
    import math
    import ezdxf
    import numpy as np

    host = ezdxf.new("R2010", units=0)
    path = tmp_path / "host.dxf"
    expected = {}
    handles = set()
    for name, radius, levels in [("LEFT", 5, (0, 7)), ("RIGHT", 9, (11,))]:
        child = ezdxf.new("R2010", units=0)
        child.layers.add("SHARED")
        arc = child.modelspace().add_arc((0, 0), radius, 0, 90, dxfattribs={"layer": "SHARED"})
        handles.add(arc.dxf.handle)
        child.saveas(tmp_path / f"{name}.dxf")
        host.add_xref_def(filename=f"{name}.dxf", name=name)
        for level in levels:
            ref = host.modelspace().add_blockref(name, (10, 20, level))
            expected[ref.dxf.handle] = (radius, level)
    host.saveas(path)
    handle, = handles
    first = source_call("query", handle, drawing=path, limit=1)
    assert first["total"] == 3 and first["next_offset"] == 1, first
    version = first["snapshot_version"]
    rows = []
    for index in range(3):
        page = first if not index else source_call(
            "query", handle, drawing=path, limit=1, offset=index, snapshot_version=version)
        cli = subprocess.run([server.args[0], "query", str(path), "--layout", "Model", "--no-rotate",
                              "--source", handle, "--limit", "1", "--offset", str(index),
                              "--snapshot-version", version, "--json"],
                             capture_output=True, check=True, timeout=20)
        assert json.loads(cli.stdout) == page
        assert page["next_offset"] == (index + 1 if index < 2 else None)
        rows.extend(page["entities"])
    assert rows == source_call("query", handle, drawing=path)["entities"]
    assert len({row["source_ref"] for row in rows}) == 3
    assert len({row["source_document_id"] for row in rows}) == 2
    assert {tuple(row["insert_handle_path"]) for row in rows} == {(k,) for k in expected}
    for i, row in enumerate(rows):
        radius, z = expected[row["insert_handle_path"][0]]
        assert row["z_bounds"] == pytest.approx([z, z])
        assert row["native"]["geometry"]["radius"] == radius
        assert row["layer"].endswith("SHARED")
        ref = row["source_ref"]
        measure = source_call("measure", ref, drawing=path)
        assert measure["units"]["insunits_code"] == 0
        assert measure["units"]["to_meters"] is None and measure["units"]["to_mm"] is None
        assert measure["length_xy"] == pytest.approx(math.pi * radius / 2)
        assert measure["length_3d"] == pytest.approx(math.pi * radius / 2)
        out = tmp_path / f"selected-{i}.png"
        image = source_call("render", ref, drawing=path, out=str(out), max_px=320)
        assert source_call("query", ref, drawing=path)["entity"] == measure["entity"] == image["entity"] == row
        angles = np.linspace(0, math.pi / 2, 17)
        samples = np.column_stack((10 + radius * np.cos(angles), 20 + radius * np.sin(angles)))
        _check_source_pixels(out, image["render"], samples)
    (tmp_path / "RIGHT.dxf").unlink()
    stale = source_call("query", handle, drawing=path, offset=1, snapshot_version=version, error=True)
    assert json.loads(stale)["error_code"] == "INPUT_CHANGED"
    for row in rows:
        failure = source_call("measure", row["source_ref"], drawing=path, error=True)
        assert json.loads(failure)["error_code"] == "STALE_SOURCE"
    remaining = source_call("query", handle, drawing=path)
    assert remaining["total"] == 2 and remaining["missing_xref_blocks"]
    issue, = remaining["xref_issues"]
    assert issue["reason"] == "unresolved" and issue["source_document_id"] == 0
    assert issue["block_name"] == remaining["missing_xref_blocks"][0]
    assert str(tmp_path) not in json.dumps(issue)
    for row in remaining["entities"]:
        result = source_call("measure", row["source_ref"], drawing=path)
        assert result["missing_xref_blocks"] == remaining["missing_xref_blocks"]
        assert result["length_3d"] == pytest.approx(5 * math.pi / 2)
        image = source_call("render", row["source_ref"], drawing=path,
                            out=str(tmp_path / "remaining.png"), max_px=320)
        assert image["missing_xref_blocks"] == remaining["missing_xref_blocks"]
        assert image["xref_issues"] == result["xref_issues"] == [issue]
        assert image["entity"] == row


def test_same_named_nested_xrefs_keep_local_block_names(source_call, tmp_path):
    import ezdxf
    import numpy as np
    from functools import partial
    from PIL import Image

    host = ezdxf.new("R2010", units=4)
    expected = {}
    handles = set()
    for i, alias in enumerate(("PANEL", "OTHER")):
        directory = tmp_path / alias
        directory.mkdir()
        leaf = ezdxf.new("R2010", units=4)
        part = leaf.blocks.new("PANEL")
        width = 4 + 2 * i
        line = part.add_line((0, 0), (width, 0))
        handles.add(line.dxf.handle)
        part.add_line((0, 0), (0, 3))
        part.add_text("PANEL" + str(i), dxfattribs={"height": 0.4}).set_placement((0, 1))
        inner = leaf.modelspace().add_blockref("PANEL", (2, 3))
        leaf.saveas(directory / "leaf.dxf")
        mid = ezdxf.new("R2010", units=4)
        mid.add_xref_def(filename="leaf.dxf", name="PANEL")
        middle = mid.modelspace().add_blockref("PANEL", (8, 7))
        mid.saveas(directory / "assembly.dxf")
        host.add_xref_def(filename=f"{alias}/assembly.dxf", name=alias)
        top = host.modelspace().add_blockref(alias, (30*i, 10*i))
        key = (top.dxf.handle, middle.dxf.handle, inner.dxf.handle)
        expected[key] = (alias, width, 10 + 30*i, 10 + 10*i)
    path = tmp_path / "host.dxf"
    host.saveas(path)
    handle, = handles
    handle, = handles
    call = partial(source_call, drawing=path)
    page = call("query", None, limit=0, include_points=True)
    assert page["cycle_refs_count"] == 0 and not page["truncated"]
    assert page["total"] == 6
    found = call("query", handle)
    assert found["total"] == 2 and not found["missing_xref_blocks"]
    assert "xref_issues" not in found
    rows = found["entities"]
    assert len({e["source_document_id"] for e in rows}) == 2
    assert len({e["source_ref"] for e in rows}) == 2
    assert {tuple(e["insert_handle_path"]) for e in rows} == set(expected)
    instances = call("measure", None, instances=True, limit=0)
    by_path = {tuple(i["insert_handle_path"]): i for i in instances["instances"]}
    assert len(by_path) == instances["total"] == 6
    measured = call("measure", None)
    assert measured["total_linear_length"] == pytest.approx(16)
    assert measured["units"]["insunits_code"] == 4
    inspect = call("inspect", None, fields="bbox,texts")
    assert {e["text"] for e in inspect["texts"]} == {"PANEL0", "PANEL1"}
    bbox = inspect["bbox"]
    full = tmp_path / "full.png"
    image = call("render", None, out=str(full), max_px=640)
    assert image["bbox"] == [bbox[k] for k in ("xmin", "ymin", "xmax", "ymax")] == [10, 10, 46, 23]
    assert image["drawn_primitives"] == 6
    with Image.open(full) as png:
        pixels = np.asarray(png.convert("L"))
    for i, row in enumerate(rows):
        chain = tuple(row["insert_handle_path"])
        alias, width, x, y = expected[chain]
        assert row["block_path"] == [alias, "PANEL", "PANEL"]
        assert by_path[chain[:1]]["source_document_id"] == 0
        for depth in (1, 2):
            assert (by_path[chain[:depth]]["referenced_document_id"]
                    == by_path[chain[:depth+1]]["source_document_id"])
        assert by_path[chain]["source_document_id"] == row["source_document_id"]
        assert row["native"]["geometry"]["ends"] == [[0, 0, 0], [width, 0, 0]]
        assert row["bbox"] == [x, y, x+width, y]
        ref = row["source_ref"]
        m = call("measure", ref)
        assert m["length_xy"] == m["length_3d"] == width
        out = tmp_path / f"selected-{i}.png"
        detail = call("render", ref, out=str(out), max_px=320)
        assert row == call("query", ref)["entity"] == m["entity"] == detail["entity"]
        samples = np.array([[x, y], [x+width/2, y], [x+width, y]])
        _check_source_pixels(out, detail["render"], samples)
        xy = (samples - image["scene_anchor"]) @ np.array(image["pixel_basis"]).T + image["pixel_anchor"]
        for px, py in np.floor(xy).astype(int):
            patch = pixels[py-2:py+3, px-2:px+3]
            assert patch.min() < 225 and patch.max() > 40

    child = tmp_path / "OTHER" / "leaf.dxf"
    updated = ezdxf.readfile(child)
    updated.entitydb[handle].dxf.end = (9, 0, 0)
    updated.saveas(child)
    err = call("query", handle, snapshot_version=found["snapshot_version"], error=True)
    assert json.loads(err)["error_code"] == "INPUT_CHANGED"
    for row in rows:
        err = call("measure", row["source_ref"], error=True)
        assert json.loads(err)["error_code"] == "STALE_SOURCE"
    refreshed = call("query", handle)
    assert {r["block_path"][0]: r["native"]["geometry"]["ends"][1][0]
            for r in refreshed["entities"]} == {"PANEL": 4, "OTHER": 9}


@pytest.mark.parametrize("cross_file", [False, True])
def test_nested_xref_cycle_guards(source_call, tmp_path, cross_file):
    import ezdxf

    host = ezdxf.new("R2010", units=4)
    host.add_xref_def(filename="child.dxf", name="PANEL")
    host.modelspace().add_blockref("PANEL", (10, 0))
    path = tmp_path / "host.dxf"
    host.saveas(path)
    child = ezdxf.new("R2010", units=4)
    part = child.blocks.new("PANEL")
    part.add_line((0, 0), (3, 4))
    if cross_file:
        child.add_xref_def(filename="host.dxf", name="BACK")
        part.add_blockref("BACK", (0, 0))
    else:
        part.add_blockref("PANEL", (0, 0))
    child.modelspace().add_blockref("PANEL", (2, 0))
    child.saveas(tmp_path / "child.dxf")

    result = source_call("query", None, drawing=path, type="LINE", limit=0)
    assert result["total"] == 1, result
    assert result["entities"][0]["bbox"] == [12, 0, 15, 4]
    assert result["depth_truncated_count"] == 0
    if cross_file:
        assert result["cycle_refs_count"] == 0
        handle = result["entities"][0]["handle_hex"]
        evidence = source_call("query", handle, drawing=path)
        assert evidence["missing_xref_blocks"] == ["back"]
        issue, = evidence["xref_issues"]
        assert issue["reason"] == "cycle" and issue["block_name"] == "back"
        assert issue["source_document_id"] == evidence["entities"][0]["source_document_id"]
        assert issue["first_insert_handle_path"][:-1] == evidence["entities"][0]["insert_handle_path"]
        assert issue["count"] == 1
        assert source_call("measure", None, drawing=path)["degraded"]
    else:
        assert result["cycle_refs_count"] == 1 and result["truncated"]
    view = source_call("render", None, drawing=path, out=str(tmp_path / "guard.png"), max_px=320)
    assert view["drawn_primitives"] == 1


def test_nested_xref_failure_scope(source_call, tmp_path):
    import ezdxf

    host = ezdxf.new("R2010", units=4)
    host.add_xref_def(filename="unused.dxf", name="UNUSED")
    host.add_xref_def(filename="../unused.dxf", name="BACK")
    line = host.modelspace().add_line((0, 0), (1, 1))
    paths = []
    for i, name in enumerate(("LEFT", "RIGHT")):
        doc = ezdxf.new("R2010", units=4)
        doc.add_xref_def(filename=("host.dxf", "missing.dxf")[i], name="BACK")
        child = doc.modelspace().add_blockref("BACK", (0, 0))
        doc.saveas(tmp_path / f"{name}.dxf")
        host.add_xref_def(filename=f"{name}.dxf", name=name)
        for j in range(2):
            ref = host.modelspace().add_blockref(name, (10*i, j))
            if not j:
                paths.append([ref.dxf.handle, child.dxf.handle])
    path = tmp_path / "host.dxf"
    host.saveas(path)
    found = source_call("query", line.dxf.handle, drawing=path)
    assert found["missing_xref_blocks"] == ["back"]
    a, b = found["xref_issues"]
    assert [a["reason"], b["reason"]] == ["cycle", "unresolved"]
    assert a["source_document_id"] != b["source_document_id"]
    assert a["count"] == b["count"] == 2
    assert [a["first_insert_handle_path"], b["first_insert_handle_path"]] == paths
    assert str(tmp_path) not in json.dumps([a, b])
    measured = source_call("measure", None, drawing=path)
    assert measured["degraded"]
    assert measured["degraded_reasons"] == ["missing_xrefs(4)", "xref_cycle_truncated(2)"]
    audit = source_call("audit", None, drawing=path)
    assert "xref_blocked_by_sandbox" not in str(audit["degraded_reasons"])


@pytest.mark.parametrize("server,expected", [
    ({"CADPEEK_XREF_SANDBOX": "disabled", "CADPEEK_XREF_ROOT": ""}, {"ref": "disabled"}),
    ({"CADPEEK_XREF_SANDBOX": "strict", "CADPEEK_XREF_ROOT": ""}, {
        "escape": "sandbox_traversal", "broken": "load_failed", "overlay": "nested_overlay",
        "deep5": "depth_limit", "empty": "empty_decoded_path",
    }),
], indirect=["server"])
def test_nested_xref_reasons(source_call, tmp_path, expected):
    import ezdxf

    host = ezdxf.new("R2010", units=4)
    line = host.modelspace().add_line((0, 0), (1, 2))
    host.add_xref_def(filename="level1.dxf", name="REF")
    host.modelspace().add_blockref("REF", (0, 0))
    path = tmp_path / "host.dxf"
    host.saveas(path)
    (tmp_path / "bad.dwg").write_bytes(b"invalid")
    for i in range(1, 5):
        doc = ezdxf.new("R2010", units=4)
        if i == 1:
            for name, file in [("ESCAPE", "../outside.dxf"), ("BROKEN", "bad.dwg"),
                               ("OVERLAY", "overlay.dxf"), ("EMPTY", "")]:
                doc.add_xref_def(filename=file, name=name)
                if name == "OVERLAY":
                    doc.blocks[name].block.dxf.flags |= ezdxf.lldxf.const.BLK_XREF_OVERLAY
                doc.modelspace().add_blockref(name, (0, 0))
        doc.add_xref_def(filename=f"level{i+1}.dxf", name=f"DEEP{i+1}")
        doc.modelspace().add_blockref(f"DEEP{i+1}", (0, 0))
        doc.saveas(tmp_path / f"level{i}.dxf")
    result = source_call("query", line.dxf.handle, drawing=path)
    assert {i["block_name"]: i["reason"] for i in result["xref_issues"]} == expected
    assert all(i["count"] == 1 for i in result["xref_issues"])
    assert str(tmp_path) not in json.dumps(result["xref_issues"])
    for verb in ("measure", "audit"):
        report = source_call(verb, None, drawing=path)
        assert "xref_blocked_by_sandbox(1)" in report["degraded_reasons"]


def test_nested_xref_grid_placement(source_call, tmp_path):
    import ezdxf

    child = ezdxf.new("R2010", units=4)
    line = child.modelspace().add_line((1, 2), (4, 6))
    child.saveas(tmp_path / "part.dxf")
    host = ezdxf.new("R2010", units=4)
    host.add_xref_def(filename="part.dxf", name="GRID")
    grid = host.modelspace().add_blockref("GRID", (10, 20))
    grid.grid(size=(3, 4), spacing=(11, 13))
    path = tmp_path / "grid.dxf"
    host.saveas(path)
    result = source_call("query", line.dxf.handle, drawing=path, limit=0)
    assert result["total"] == 12
    assert {tuple(e["insert_handle_path"]): e["bbox"] for e in result["entities"]} == {
        (f"{grid.dxf.handle}[{r},{c}]",): [11+13*c, 22+11*r, 14+13*c, 26+11*r]
        for r in range(3) for c in range(4)
    }
    assert source_call("measure", None, drawing=path)["total_linear_length"] == pytest.approx(60)
    image = source_call("render", None, drawing=path, out=str(tmp_path / "grid.png"), max_px=480)
    assert image["drawn_primitives"] == 12


def test_view_cache_tracks_host_and_external_edits_in_one_process(source_call, tmp_path):
    import ezdxf

    child = tmp_path / "part.dxf"
    part = ezdxf.new("R2010", units=4)
    part.modelspace().add_line((-3, 0), (3, 0))
    part.modelspace().add_text("LEAF_ONE", dxfattribs={"height": 0.2}).set_placement((0, 1))
    part.saveas(child)
    path = tmp_path / "sheet.dxf"
    host = ezdxf.new("R2010", units=4)
    host.add_xref_def(filename=child.name, name="PART")
    host.modelspace().add_blockref("PART", (0, 0))
    host.modelspace().add_text("HOST_ONE", dxfattribs={"height": 0.2}).set_placement((0, 2))
    ps = host.layout("Layout1")
    ps.page_setup(size=(420, 297), units="mm")
    vp = ps.add_viewport(center=(50, 50), size=(4, 10), view_center_point=(0, 0), view_height=10)
    vp.dxf.id = vp.dxf.status = 2
    host.saveas(path)

    def edit(file, before, after):
        previous = file.stat()
        data = file.read_bytes()
        assert data.count(before) == 1 and len(before) == len(after)
        file.write_bytes(data.replace(before, after))
        os.utime(file, ns=(previous.st_atime_ns, previous.st_mtime_ns))

    def check(host_text, leaf_text, stale=None):
        versions = set()
        for layout, bounds in (("Model", [-3, 0, 3, 0]), ("Layout1", [48, 50, 52, 50]),
                               ("Model", [-3, 0, 3, 0])):
            args = dict(drawing=path, layout=layout, include_points=True, limit=0)
            if stale:
                error = source_call("query", None, snapshot_version=stale, error=True, **args)
                assert "InputChanged" in error
            page = source_call("query", None, **args)
            versions.add(page["snapshot_version"])
            rows = page["entities"]
            assert {e["text"] for e in rows if e.get("text")} == {host_text, leaf_text}
            line, = [e for e in rows if e["etype"] == "LINE"]
            assert line["bbox"] == pytest.approx(bounds)
        version, = versions
        assert version != stale
        return version

    first = check("HOST_ONE", "LEAF_ONE")
    edit(child, b"LEAF_ONE", b"LEAF_TWO")
    second = check("HOST_ONE", "LEAF_TWO", first)
    edit(path, b"HOST_ONE", b"HOST_TWO")
    check("HOST_TWO", "LEAF_TWO", second)


def test_viewport_fragments_rejoin_model_source(source_call, server, tmp_path):
    import ezdxf
    import numpy as np
    from functools import partial

    doc = ezdxf.new("R2010", units=6)
    block = doc.blocks.new("PART")
    line = block.add_lwpolyline([(-6, -2), (6, -2), (6, 2), (-6, 2)])
    instance = doc.modelspace().add_blockref("PART", (0, 0))
    ps = doc.layout("Layout1")
    ps.page_setup(size=(420, 297), units="mm")
    handles = {}
    for i, scale in enumerate((1, 2)):
        vp = ps.add_viewport(center=(50 + i * 100, 50), size=(8 * scale, 10 * scale),
                             view_center_point=(0, 0), view_height=10)
        vp.dxf.id = vp.dxf.status = i + 2
        handles[f"Layout1:VP{i + 2}"] = vp.dxf.handle
    path = tmp_path / "fragments.dxf"
    doc.saveas(path)
    call = partial(source_call, drawing=path, layout="Layout1")
    first = call("query", None, type="LWPOLYLINE", include_points=True, limit=1)
    assert first["total"] == 4, first
    rows = first["entities"].copy()
    for index in range(1, 4):
        page = call("query", None, type="LWPOLYLINE", include_points=True, limit=1,
                    offset=index, snapshot_version=first["snapshot_version"])
        rows.extend(page["entities"])
    assert len({r["source_ref"] for r in rows}) == 4
    assert rows == call("query", None, type="LWPOLYLINE", include_points=True)["entities"]
    native, = source_call("query", line.dxf.handle, drawing=path)["entities"]
    assert native["insert_handle_path"] == [instance.dxf.handle]
    found = set()
    for index, row in enumerate(rows):
        ref = row["source_ref"]
        space = row["space"]
        scale = 1 if space == "Layout1:VP2" else 2
        center = 50 if scale == 1 else 150
        y = row["bbox"][1]
        found.add((space, y))
        assert row["bbox"] == pytest.approx([center - 4*scale, y, center + 4*scale, y])
        query = call("query", ref)
        assert query["model_entity"] == native
        assert query["model_units"]["insunits_code"] == 6
        assert query["entity"]["source_ref"] == ref
        assert query["entity"]["viewport_handle"] == handles[space]
        assert query["entity"]["points"] == row["points"]
        measured = call("measure", ref)
        assert measured["units"]["units_source"] == "plot_settings"
        assert measured["scope"] == "viewport_path_paper_units"
        assert measured["length_xy"] == pytest.approx(8 * scale)
        assert measured["length_3d"] is None
        for px in (160, 320):
            out = tmp_path / f"part-{index}-{px}.png"
            rendered = call("render", ref, out=str(out), max_px=px)
            assert rendered["entity"] == measured["entity"] == query["entity"]
            assert rendered["render"]["scope"] == "isolated_viewport_path"
            _check_source_pixels(out, rendered["render"], np.array([[center-4*scale, y], [center, y],
                                                                     [center+4*scale, y]]))
        assert call("measure", ref) == measured
        cli = subprocess.run([server.args[0], "query", str(path), "--layout", "Layout1",
                              "--source", ref, "--no-rotate", "--json"],
                             capture_output=True, check=True, timeout=20)
        assert json.loads(cli.stdout) == query
        assert "StaleSource" in source_call("query", ref, drawing=path, error=True)
    assert found == {("Layout1:VP2", 48), ("Layout1:VP2", 52), ("Layout1:VP3", 46), ("Layout1:VP3", 54)}
    orig = source_call("measure", native["source_ref"], drawing=path)
    assert orig["length_3d"] == pytest.approx(28)
    doc.modelspace().add_line((1, 1), (2, 2))
    doc.saveas(path)
    assert "StaleSource" in call("measure", rows[0]["source_ref"], error=True)


def test_exact_source_reports_visible_attrib_display_text(source_call, server, tmp_path):
    import ezdxf

    doc = ezdxf.new("R2018")
    block = doc.blocks.new("DOOR")
    block.add_line((0, 0), (3, 0))
    block.add_attdef("NUMBER", insert=(0.2, 0.3), text="DEFAULT", height=0.3)
    block.add_attdef(
        "HIDDEN", insert=(0.2, 0.6), text="HIDDEN", height=0.3, dxfattribs={"flags": 1}
    )

    model = doc.modelspace()
    first = model.add_blockref("DOOR", (2, 1)).add_auto_attribs({"NUMBER": "D-01%%d"})
    second = model.add_blockref("DOOR", (8, 1)).add_auto_attribs({"NUMBER": "D-02%%p"})
    label = model.add_text("CONTROL%%d", dxfattribs={"insert": (4, 4), "height": 0.3})
    path = tmp_path / "door-attributes.dxf"
    doc.saveas(path)

    expected = {
        first.get_attrib("NUMBER").dxf.handle: ("ATTRIB", "D-01°"),
        second.get_attrib("NUMBER").dxf.handle: ("ATTRIB", "D-02±"),
        label.dxf.handle: ("TEXT", "CONTROL°"),
    }
    ordinary = source_call("query", None, drawing=path, type="ANY_TEXT")
    assert {
        row["handle_hex"]: (row["etype"], row["text"]) for row in ordinary["entities"]
    } == expected
    for handle, (etype, display) in expected.items():
        page = source_call("query", handle, drawing=path)
        row, = page["entities"]
        assert "display_text" not in page
        ref = row["source_ref"]
        exact = source_call("query", ref, drawing=path)
        assert exact["entity"] == row
        assert exact["entity"]["etype"] == etype
        cli = subprocess.check_output(
            [server.args[0], "query", str(path), "--layout", "Model", "--no-rotate",
             "--source", ref, "--json"],
            env=_server_env({}), timeout=20,
        )
        assert json.loads(cli) == exact
        assert exact["display_text"] == display
        if etype == "ATTRIB":
            assert "definition" not in exact


def test_rtext_definition_preserves_placement_inputs(source_call, server, tmp_path):
    path = tmp_path / "rtext.dxf"
    path.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1024\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n0\nRTEXT\n5\nABC\n100\nAcDbEntity\n8\n0\n"
        "10\n21\n20\n34\n30\n55\n210\n0\n220\n1\n230\n0\n50\n37.5\n40\n0.25\n"
        "7\nsample\n1\nlabel\n0\nENDSEC\n0\nEOF\n", encoding="ascii")
    page = source_call("query", "ABC", drawing=path)
    row, = page["entities"]
    assert "proxy_definition" not in page
    assert row["native_status"] == "scene_only"
    ref = row["source_ref"]
    detail = source_call("query", ref, drawing=path)
    raw = detail["proxy_definition"]
    assert raw["class_name"] == "RTEXT"
    assert raw["decoded_fields"] == {
        "position": [21, 34, 55], "normal": [0, 1, 0], "rotation": 37.5,
        "height": 0.25, "text": "label", "style_name": "sample",
    }
    cli = subprocess.run([server.args[0], "query", str(path), "--layout", "Model",
                          "--no-rotate", "--source", ref, "--json"],
                         check=True, capture_output=True, timeout=20)
    assert json.loads(cli.stdout)["proxy_definition"] == raw
    for verb, opts in [("measure", {}), ("measure", {"loops": True}), ("audit", {})]:
        data = source_call(verb, None, drawing=path, **opts)
        assert data["total_net_area_cad" if verb == "audit" else "total_net_area"] == 0


@pytest.mark.parametrize("with_classes", [False, True])
def test_proxy_definition_retains_ordered_groups(source_call, server, tmp_path, with_classes):
    path = tmp_path / "proxy.dxf"
    classes = ""
    if with_classes:
        classes = ("0\nSECTION\n2\nCLASSES\n"
                   "0\nCLASS\n1\nTEST_ONE\n2\nTestOne\n3\nTEST\n90\n0\n91\n1\n280\n0\n281\n1\n"
                   "0\nCLASS\n1\nTEST_TWO\n2\nTestTwo\n3\nTEST\n90\n0\n91\n1\n280\n0\n281\n1\n"
                   "0\nENDSEC\n")
    path.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1024\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n"
        f"{classes}0\nSECTION\n2\nENTITIES\n0\nACAD_PROXY_ENTITY\n5\nABC\n100\nAcDbEntity\n8\n0\n"
        "100\nAcDbProxyEntity\n90\n498\n91\n501\n160\n0\n161\n16\n310\nAABB\n"
        "330\n123\n340\n124\n70\n1\n100\nCustomCurve\n10\n2\n20\n4\n"
        "10\n12\n20\n4\n10\n12\n20\n9\n10\n2\n20\n4\n0\nENDSEC\n0\nEOF\n",
        encoding="ascii")
    page = source_call("query", "ABC", drawing=path)
    assert "proxy_definition" not in page
    row, = page["entities"]
    ref = row["source_ref"]
    detail = source_call("query", ref, drawing=path)
    assert detail["entity"] == row
    raw = detail["proxy_definition"]
    assert raw["kind"] == "proxy"
    assert raw["proxy_id"] == 498
    # DXF 501 indexes CLASSES. The reader renumbers it in its document table.
    if with_classes:
        assert raw["document_class_id"] >= 500
    else:
        assert raw["document_class_id"] == 0
    assert raw["payload"]["bit_count"] == 16
    assert raw["payload"]["byte_count"] == 2
    assert len(raw["payload"]["xxh3_128"]) == 32
    assert raw["object_ids"] == [{"handle_hex": "123", "kind": "SoftPointer"},
                                 {"handle_hex": "124", "kind": "HardPointer"}]
    assert [k for k, v in raw["dxf_groups"]] == [100, 10, 20, 10, 20, 10, 20, 10, 20]
    assert [float(v) for k, v in raw["dxf_groups"] if k == 10] == [2, 12, 12, 2]
    assert raw["private_field_semantics"] == "insufficient_evidence"
    cli = subprocess.run([server.args[0], "query", str(path), "--layout", "Model",
                          "--no-rotate", "--source", ref, "--json"],
                         check=True, capture_output=True, timeout=20)
    assert json.loads(cli.stdout)["proxy_definition"] == raw
    for verb, opts in [("measure", {}), ("measure", {"loops": True}), ("audit", {})]:
        data = source_call(verb, None, drawing=path, **opts)
        assert data["total_net_area_cad" if verb == "audit" else "total_net_area"] == 0


def test_hatch_same_handle_in_host_and_xrefs(source_call, tmp_path, server):
    import ezdxf
    host = ezdxf.new("R2010")
    handles = set()
    for name, radius in (("host", 3), ("B", 5), ("A", 7)):
        doc = host if name == "host" else ezdxf.new("R2010")
        h = doc.modelspace().add_hatch()
        h.paths.add_edge_path(flags=1).add_arc((0, 0), radius)
        handles.add(h.dxf.handle)
        if doc is not host:
            doc.saveas(tmp_path / f"{name}.dxf")
            host.add_xref_def(filename=f"{name}.dxf", name=name)
            host.modelspace().add_blockref(name, (radius * 10, 0))
    file = tmp_path / "host.dxf"
    host.saveas(file)
    handle, = handles
    rows = source_call("query", handle, drawing=file)["entities"]
    assert len(rows) == 3
    radii = {}
    for row in rows:
        ref = row["source_ref"]
        detail = source_call("query", ref, drawing=file)
        cli = subprocess.run([server.args[0], "query", str(file), "--layout", "Model",
                              "--no-rotate", "--source", ref, "--json"],
                             check=True, capture_output=True, timeout=20)
        # MCP may also offer a layer clarification for the all-layer-0 fixture.
        assert json.loads(cli.stdout) == {k: v for k, v in detail.items() if k != "elicitation"}
        radii[row["source_document_id"]] = detail["hatch_boundary"]["paths"][0]["edges"][0]["radius"]
    assert radii == {0: 3, 1: 7, 2: 5}


def test_hatch_source_rings_and_clipped_perimeter(source_call, tmp_path):
    import ezdxf
    doc = ezdxf.new("R2010", units=4)
    h = doc.modelspace().add_hatch()
    h.paths.add_polyline_path([(0, 0)] * 3, flags=0)
    for lo, hi, flag in [(0, 10, 1), (3, 7, 16)]:
        h.paths.add_polyline_path([(lo, lo), (hi, lo), (hi, hi), (lo, hi)], flags=flag)
    vp = doc.layout("Layout1").add_viewport(
        center=(20, 20), size=(16, 24), view_center_point=(5, 5), view_height=12)
    vp.dxf.id = vp.dxf.status = 2
    file = tmp_path / "hatch.dxf"
    doc.saveas(file)
    row, = source_call("query", h.dxf.handle, drawing=file)["entities"]
    assert row["projection"]["source_path_indices"] == [1, 2]
    data = source_call("query", row["source_ref"], drawing=file)
    assert [p["flags"] for p in data["hatch_boundary"]["paths"]] == [2, 3, 18]
    model = source_call("measure", row["source_ref"], drawing=file)
    assert model["area_xy"] == pytest.approx(84)
    assert model["length_xy"] == pytest.approx(56)
    from PIL import Image
    image = tmp_path / "rings.png"
    view = source_call("render", row["source_ref"], drawing=file, out=str(image), max_px=320)["render"]
    # The line between the two first vertices would pass through this point.
    x, y = [round(anchor + (1.5 - coord) * scale) for anchor, coord, scale in
            zip(view["pixel_anchor"], view["scene_anchor"], view["pixel_scale"])]
    with Image.open(image) as png:
        assert png.convert("RGB").getpixel((x, y)) == (255, 255, 255)
    paper, = source_call("query", None, drawing=file, layout="Layout1", type="HATCH")["entities"]
    ref = paper["source_ref"]
    detail = source_call("query", ref, drawing=file, layout="Layout1")
    assert detail["entity"]["rings_clipped"]
    assert detail["model_entity"]["source_ref"] == row["source_ref"]
    view = source_call("measure", ref, drawing=file, layout="Layout1")
    assert view["area_xy"] == pytest.approx((80 - 16) * 4)
    assert view["length_xy"] == pytest.approx((36 + 16) * 2)


def test_viewport_integrates_only_intact_curves(source_call, tmp_path):
    import math
    import ezdxf

    doc = ezdxf.new("R2013", units=4)
    space = doc.modelspace()
    space.add_open_spline([(0, 0), (2, 3), (4, 0)], degree=2).closed = True
    space.add_circle((2, -2), 1)
    vp = doc.layout("Layout1").add_viewport(
        center=(50, 50), size=(20, 20), view_center_point=(2, 0), view_height=10)
    vp.dxf.id = vp.dxf.status = 2
    drawing = tmp_path / "projected.dxf"
    doc.saveas(drawing)
    for kind, area, length in [
        ("SPLINE", 4, 4 + math.sqrt(52)/2 + 4/3*math.asinh(1.5)),
        ("CIRCLE", math.pi, 2*math.pi),
    ]:
        row, = source_call("query", None, drawing=drawing, layout="Layout1", type=kind)["entities"]
        measured = source_call("measure", row["source_ref"], drawing=drawing, layout="Layout1")
        assert measured["method_xy"] == "placed_curve"
        assert measured["length_xy"] == pytest.approx(2*length, rel=1e-10)
        assert measured["area_xy"] == pytest.approx(4*area, rel=1e-10)


def test_viewport_clipped_circle_outline_is_not_native_length(source_call, tmp_path):
    import math
    import ezdxf
    import numpy as np
    from functools import partial

    doc = ezdxf.new("R2010", units=4)
    circle = doc.modelspace().add_circle((0, 0), radius=5)
    paper = doc.layout("Layout1")
    vp = paper.add_viewport(center=(50, 50), size=(12, 24), view_center_point=(3, 0), view_height=12)
    vp.dxf.id = vp.dxf.status = 2
    path = tmp_path / "circle.dxf"
    doc.saveas(path)
    call = partial(source_call, drawing=path, layout="Layout1")
    row, = call("query", None, type="CIRCLE")["entities"]
    ref = row["source_ref"]
    assert row["points"] == []
    assert row["bbox"] == pytest.approx([44, 40, 54, 60], abs=0.01)
    source = call("query", ref)
    native = source["model_entity"]
    assert native["handle_hex"] == circle.dxf.handle
    assert native["native"]["geometry"]["radius"] == 5
    measured = call("measure", ref)
    assert measured["length_scope"] == "outer_outline_may_include_cut_edges"
    assert measured["length_xy"] == pytest.approx(10 * math.pi + 20, rel=0.002)
    assert measured["length_3d"] is None
    original = source_call("measure", native["source_ref"], drawing=path)
    assert original["length_3d"] == pytest.approx(10 * math.pi)
    target = tmp_path / "outline.png"
    rendered = call("render", ref, out=str(target), max_px=320)
    _check_source_pixels(target, rendered["render"], np.array([[44, 40], [54, 50], [44, 60], [44, 50]]))
    bad = ref[:-1] + ("0" if ref[-1] != "0" else "1")
    assert "StaleSource" in call("measure", bad, error=True)
    assert "StaleSource" in call("query", ref.split(".")[0] + ".vffffffffffffffff.0", error=True)


def disconnected_array(path):
    import ezdxf

    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("TWO_SPANS")
    spline = block.add_open_spline([(0, 0, 0), (3, 0, 4), (90, 0, 0), (90, 5, 12)],
                                   degree=1, knots=[0, 0, 1, 1, 2, 2])
    grid = doc.modelspace().add_blockref("TWO_SPANS", (10, 20))
    grid.grid(size=(2, 2), spacing=(30, 120))
    doc.saveas(path)
    return spline.dxf.handle, grid.dxf.handle


def test_source_array_disconnected_parts(source_call, server, tmp_path):
    import numpy as np

    path = tmp_path / "grid.dxf"
    handle, grid = disconnected_array(path)
    before = path.read_bytes()
    page = source_call("query", handle, drawing=path)
    cli = subprocess.check_output([server.args[0], "query", path, "--source", handle,
                                   "--no-rotate", "--layout", "Model", "--json"], timeout=20)
    assert page == json.loads(cli)
    rows = page["entities"]
    assert page["total"] == len(rows) == len({e["source_ref"] for e in rows}) == 8
    expected = {(f"{grid}[{i},{j}]", f"span{k}"): (10 + 120*j, 20 + 30*i, k)
                for i in range(2) for j in range(2) for k in range(2)}
    for i, row in enumerate(rows):
        assert row["source_document_id"] == 0 and row["handle_hex"] == handle
        parent, = row["insert_handle_path"]
        x, y, part = expected.pop((parent, row["sub_id"]))
        bbox = [x+90, y, x+90, y+5] if part else [x, y, x+3, y]
        assert row["bbox"] == pytest.approx(bbox)
        assert row["z_bounds"] == pytest.approx([0, (4, 12)[part]])
        ref = row["source_ref"]
        measurement = source_call("measure", ref, drawing=path)
        assert measurement["length_xy"] == pytest.approx((3, 5)[part])
        assert measurement["length_3d"] == pytest.approx((5, 13)[part])
        assert measurement["spline"]["part_index"] == part
        assert measurement["spline"]["domain"] == [part, part+1]
        out = tmp_path / f"part-{i}.png"
        image = source_call("render", ref, drawing=path, out=str(out), max_px=320)
        assert image["entity"] == measurement["entity"] == row
        _check_source_pixels(out, image["render"], np.linspace(bbox[:2], bbox[2:], 9))
        assert source_call("query", ref, drawing=path)["entity"] == row
    assert not expected
    assert "source_ref" in source_call("measure", handle, drawing=path, error=True)
    assert "StaleSource" in source_call("query", handle + ".unknown", drawing=path, error=True)
    assert source_call("query", "FFFFFFFFFFFFFFFE", drawing=path)["total"] == 0
    assert before == path.read_bytes()


def test_native_point_and_polyline_height_bounds(source_call, tmp_path):
    import ezdxf
    from ezdxf.math import Vec3

    doc = ezdxf.new("R2010")
    block = doc.blocks.new("HEIGHT")
    point = block.add_point((2, 5, -2))
    line = block.add_polyline3d([(0, 1, 2), (2, -5, -7), (4, 4, 8)])
    curves = [
        block.add_lwpolyline([(0, 0, bulge), (4, 0, 0)], format="xyb",
                             dxfattribs={"elevation": 3})
        for bulge in (1, -1)
    ]
    closing = block.add_lwpolyline([(0, 0, 0), (2, 0, 0), (4, 0, 1)],
                                   format="xyb", close=True)
    repeated = [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 0, 1)]
    flat = doc.modelspace().add_lwpolyline(repeated, format="xyb", close=True,
                                           dxfattribs={"elevation": 12})
    ambiguous = block.add_lwpolyline(repeated, format="xyb", close=True)
    ref = doc.modelspace().add_blockref("HEIGHT", (1, 2, 7),
        dxfattribs={"extrusion": (0, .6, .8), "yscale": -3, "xscale": 2})
    drawing = tmp_path / "z-range.dxf"
    doc.saveas(drawing)
    m = ref.matrix44()

    def check(entity, samples):
        row, = source_call("query", entity.dxf.handle, drawing=drawing)["entities"]
        z = [m.transform(Vec3(p)).z for p in samples]
        assert row["z_bounds"] == pytest.approx([min(z), max(z)], abs=1e-10)
        assert row["insert_handle_path"] == [ref.dxf.handle]

    check(point, [point.dxf.location])
    check(line, list(line.points()))
    for curve, mid in zip(curves, (-2, 2)):
        check(curve, [(0, 0, 3), (2, mid, 3), (4, 0, 3)])
    check(closing, [(0, 0, 0), (2, 2, 0), (4, 0, 0)])
    for item, expected in [(flat, [12, 12]), (ambiguous, None)]:
        row, = source_call("query", item.dxf.handle, drawing=drawing)["entities"]
        assert row["z_bounds"] == expected


def test_canteen_source_roundtrip(source_call, tmp_path):
    import math

    call = source_call

    first = call("query", "A2579", limit=1)
    assert first["total"] == 3 and first["next_offset"] == 1
    rest = call("query", "A2579", offset=1, snapshot_version=first["snapshot_version"])
    rows = first["entities"] + rest["entities"]
    assert sorted(e["insert_handle_path"] for e in rows) == [["A255A"], ["A29FE"], ["A2AA6"]]
    assert len({e["source_ref"] for e in rows}) == 3
    for e in rows:
        ref = e["source_ref"]
        result = call("measure", ref)
        assert result["entity"] == e
        assert result["units"]["insunits_code"] == 4
        g = e["native"]["geometry"]
        start, end = g["angles"]
        assert start < math.pi / 2 < end < math.pi
        placement = e["native"]["placement"]
        assert placement[8:11] == [0, 0, 1]
        base = g["center"][1] + placement[11]
        expected = [base + g["radius"] * min(math.sin(start), math.sin(end)),
                    base + g["radius"]]
        assert e["z_bounds"] == pytest.approx(expected, abs=1e-9, rel=0)
        assert result["length_3d"] == pytest.approx(g["radius"] * (end-start), abs=1e-9)
        assert result["length_xy"] == pytest.approx(g["radius"] * (math.cos(start)-math.cos(end)), abs=1e-9)

    ref = rows[0]["source_ref"]
    before = call("measure", ref)
    for px in (320, 960):
        target = tmp_path / f"{px}.png"
        image = call("render", ref, out=str(target), max_px=px)
        assert image["entity"] == before["entity"]
        assert image["render"]["height"] == px
        assert target.read_bytes().startswith(b"\x89PNG")
    assert before == call("measure", ref)
    assert call("query", ref)["entity"] == before["entity"]
    assert "StaleSource" in call("query", ref, drawing="lineweights.dwg", error=True)
    assert "source_ref" in call("measure", "A2579", error=True)
    page = call("query", "9FB15", limit=2)
    assert page["total"] == 202 and page["next_offset"] == 2
    a, b = page["entities"]
    assert a["source_ref"] != b["source_ref"]
    assert a["insert_handle_path"] != b["insert_handle_path"]
    assert call("query", a["source_ref"])["entity"] == a
    assert call("query", b["source_ref"])["entity"] == b
    left, right = (dict(e["native"]["geometry"]["data"]) for e in (a, b))
    assert left.pop("placed_parts") != right.pop("placed_parts")
    assert left == right
    assert left["reader"]["explicit_presence"] == "insufficient_evidence"
    assert left["reader"]["knot_tolerance"] == 1e-9
    assert left["reader"]["control_tolerance"] == 1e-10
    assert left["reader"]["fit_tolerance"] == 0
    for row in (a, b):
        lengths, samples = _spline_reference(row["native"])
        ref = row["source_ref"]
        before = call("measure", ref)
        assert before["entity"] == row
        assert before["spline"]["basis"] == "knots"
        assert before["spline"]["span_count"] == 2
        assert before["length_xy"] == pytest.approx(lengths[0], abs=1e-8)
        assert before["length_3d"] == pytest.approx(lengths[1], abs=1e-8)
        for px in (320, 960):
            target = tmp_path / f"{ref}-{px}.png"
            image = call("render", ref, out=str(target), max_px=px)
            assert image["entity"] == row
            _check_source_pixels(target, image["render"], samples)
        assert call("measure", ref) == before
    office = "xref_office/new-office-layout-with-xref.dwg"
    fit = call("query", "4F6", drawing=office, limit=1)["entities"][0]
    measured = call("measure", fit["source_ref"], drawing=office)
    assert measured["entity"] == fit
    assert measured["spline"]["basis"] == "fit_chord"
    assert fit["native"]["geometry"]["data"]["knots"] == []
    assert fit["field_evidence"]["native_fields"]["data.knots"] == "decoded_empty"
    assert fit["field_evidence"]["native_fields"]["data.reader.knot_tolerance"] == "decoded_zero"
    assert measured["length_xy"] == pytest.approx(measured["length_3d"], abs=1e-8)
    for handle, kind in [("A28E0", "LINE"), ("A2837", "ELLIPSE")]:
        copies = call("query", handle)["entities"]
        assert len(copies) == 3
        for e in copies:
            assert e["etype"] == kind
            m = call("measure", e["source_ref"])
            assert m["entity"] == e
            if kind == "LINE":
                assert m["length_3d"] == pytest.approx(16.0)
            else:
                xy, spatial = _ellipse_lengths(e["native"])
                assert spatial > xy > 0
                assert m["length_xy"] == pytest.approx(xy, abs=1e-10)
                assert m["length_3d"] == pytest.approx(spatial, abs=1e-10)
            target = tmp_path / (e["source_ref"] + ".png")
            image = call("render", e["source_ref"], out=str(target), max_px=320)
            assert image["entity"] == e
            assert image["render"]["bytes"] == target.stat().st_size


def test_queued_cancellation_and_eof_drain(server):
    requests = [_call(1, heavy=True), _call(2), _cancel(2), _cancel(1), _call(2)]
    data, err = server.communicate(_encode(requests), timeout=15)
    assert server.returncode == 0, err
    responses = [json.loads(line) for line in data.splitlines()]
    assert [r["id"] for r in responses] == [2]
    assert responses[0]["result"]["isError"] is False


@pytest.mark.parametrize("server", [
    {"CADPEEK_MCP_INPUT_MB": "1", "CADPEEK_MCP_OUTPUT_MB": "1"},
], indirect=True)
def test_input_and_output_overflow_leave_control_and_next_tool_usable(server):
    dense = _call(1)
    dense["params"]["arguments"]["sample"] = [0] * 50_000
    assert len(_encode([dense])) < 1 << 20
    large = _call(2, heavy=True)
    args = large["params"]["arguments"]
    del args["fields"]
    args.update(full=True, include_entities=True)
    data, err = server.communicate(
        _encode([dense, large, _call(3), {"jsonrpc": "2.0", "method": "ping", "id": 4}]),
        timeout=20,
    )
    assert server.returncode == 0, err
    frames = [json.loads(line) for line in data.splitlines()]
    assert sorted(frame["id"] for frame in frames) == [1, 2, 3, 4]
    results = {r["id"]: r for r in frames}
    assert results[1]["error"]["code"] == -32003
    assert results[1]["error"]["data"] == {"retryable": False, "executed": False}
    # The 1 MiB output capacity also caps a single result: a read-only result that does
    # not fit is a tool error, not a protocol error.
    result = results[2]["result"]
    assert result["isError"] is True
    assert "structuredContent" not in result
    error = json.loads(result["content"][0]["text"])
    for key in ("error_code", "limit_bytes", "result_bytes", "executed", "side_effects"):
        assert key in error
    assert error["error_code"] == "OUTPUT_TOO_LARGE"
    assert error["limit_bytes"] == 1 << 20
    assert error["result_bytes"] > 1 << 20
    assert error["executed"] is True
    assert error["side_effects"] is False
    assert results[3]["result"]["isError"] is False
    assert results[4]["result"] == {}


def _query_everything(server):
    """cad_query {file: canteen.dwg, limit: 0} and a ping, then EOF; returns the tools/call
    result and its raw response line."""
    query = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
             "params": {"name": "cad_query",
                        "arguments": {"file": str(DRAWINGS / "canteen.dwg"), "limit": 0}}}
    # timeout is a liveness bound, not a performance assertion
    data, err = server.communicate(
        _encode([query, {"jsonrpc": "2.0", "method": "ping", "id": 2}]),
        timeout=30,
    )
    assert server.returncode == 0, err
    lines = {json.loads(line)["id"]: line for line in data.splitlines()}
    assert sorted(lines) == [1, 2]
    assert json.loads(lines[2])["result"] == {}
    return json.loads(lines[1])["result"], lines[1]


def _assert_default_limit(result):
    # Default CADPEEK_MCP_RESULT_MB is 6 MiB; the full result is about 18 MB.
    assert result["isError"] is True
    error = json.loads(result["content"][0]["text"])
    for key in ("error_code", "limit_bytes"):
        assert key in error
    assert error["error_code"] == "OUTPUT_TOO_LARGE"
    assert error["limit_bytes"] == 6291456


@pytest.mark.parametrize("server,limited", [
    ({}, True),
    ({"CADPEEK_MCP_RESULT_MB": "64"}, False),
], indirect=["server"])
def test_result_limit_default_and_env_override(server, limited):
    result, line = _query_everything(server)
    if limited:
        _assert_default_limit(result)
    else:
        assert result["isError"] is False
        assert len(line) > 6291456


@pytest.mark.parametrize("inherited", [
    {"CADPEEK_MCP_RESULT_MB": "64"},
    {"CADPEEK_MCP_OUTPUT_MB": "1"},
])
def test_server_ignores_inherited_mcp_limits(request, monkeypatch, inherited):
    # MCP limits in the environment that runs pytest do not reach the server: the default applies.
    for key, value in inherited.items():
        monkeypatch.setenv(key, value)
    result, _ = _query_everything(request.getfixturevalue("server"))
    _assert_default_limit(result)


@pytest.mark.skipif(sys.platform != "linux", reason="Linux pipe sizing and select")
def test_saturation_ping_and_recovery(server):
    import select

    # Let one worker start a cold drawing while we enqueue 65 more jobs.
    server.stdin.write(_encode([_call(1, heavy=True)]))
    server.stdin.flush()
    time.sleep(0.05)
    start = time.monotonic()
    requests = [_call(i) for i in range(2, 67)]
    requests.append({"jsonrpc": "2.0", "id": -1, "method": "ping"})
    server.stdin.write(_encode(requests))
    server.stdin.flush()
    data = b""
    while data.count(b"\n") < 2:
        assert select.select([server.stdout], [], [], 2)[0], "control frames blocked"
        chunk = os.read(server.stdout.fileno(), 8192)
        assert chunk
        data += chunk
    assert time.monotonic() - start < 2
    print("saturation control latency", time.monotonic() - start)
    responses = [json.loads(line) for line in data.splitlines()[:2]]
    busy, pong = responses
    assert busy["id"] == 66 and busy["error"]["code"] == -32001
    assert busy["error"]["data"]["retryable"] is True
    assert pong == {"jsonrpc": "2.0", "id": -1, "result": {}}
    remainder, err = server.communicate(
        _encode([*(_cancel(i) for i in range(1, 66)), _call(66)]), timeout=15
    )
    assert server.returncode == 0, err
    assert len(remainder.splitlines()) == 1
    assert json.loads(remainder)["id"] == 66
    assert json.loads(remainder)["result"]["isError"] is False


@pytest.mark.skipif(os.name != "posix", reason="POSIX interruptible pipes")
def test_broken_output_interrupts_read(server):
    server.stdout.close()
    server.stdin.write(_encode([{"jsonrpc": "2.0", "method": "ping", "id": 1}]))
    server.stdin.flush()
    assert server.wait(timeout=5) != 0
    assert b"MCP stdout" in server.stderr.read()


@pytest.mark.skipif(sys.platform != "linux", reason="Requires Linux F_SETPIPE_SZ")
def test_stalled_output_interrupts_read(server):
    import fcntl

    fcntl.fcntl(server.stdout, fcntl.F_SETPIPE_SZ, 4096)
    start = time.monotonic()
    server.stdin.write(_encode([{"jsonrpc": "2.0", "method": "tools/list", "id": i} for i in range(1, 31)]))
    server.stdin.flush()
    assert server.wait(timeout=6) != 0
    print("stalled output shutdown", time.monotonic() - start)
    assert b"frame write timed out" in server.stderr.read()
