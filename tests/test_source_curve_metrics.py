"""Source integrals must not depend on the number of path vertices."""
import math
from itertools import pairwise

import numpy as np
import pytest
from PIL import Image
from test_spline_conservation import cli

ezdxf = pytest.importorskip("ezdxf")


@pytest.mark.parametrize("kind", ["spline", "arc", "ellipse"])
@pytest.mark.parametrize("sx,sy,angle", [(1, 1, 0), (-2, 3, 37),
                                         (-.505635439070975, 2.716805956457982, 141.9851181713989)])
def test_intersecting_curves_with_closed_tails(tmp_path, kind, sx, sy, angle):
    doc = ezdxf.new("R2013", units=4)
    m = doc.blocks.new("CROSS")
    if kind == "arc":
        m.add_arc((0, 0), 2, 0, 180)
    elif kind == "ellipse":
        m.add_ellipse((0, 0), (0, 3), ratio=2/3, start_param=-math.pi/2, end_param=math.pi/2)
    else:
        m.add_open_spline([(-2, 0), (0, 4), (2, 0)], degree=2)
    m.add_open_spline([(-2, 1), (0, 0), (2, 1)], degree=2)
    for x in (-2, 2):
        m.add_line((x, 0), (x, 1))
    doc.modelspace().add_blockref("CROSS", (10, -10), dxfattribs={
        "rotation": angle, "xscale": sx, "yscale": sy})
    path = tmp_path / "cross.dxf"
    doc.saveas(path)
    # x=2u; lower y=(1+u^2)/2. Integrate the signed separation
    # up to the positive root and then out to the cap, independently.
    b = 3 if kind == "ellipse" else 2
    root = math.sqrt(.6) if kind == "spline" else math.sqrt(2*b*math.sqrt(b*b+2)-2*b*b-1)

    def integral(u):
        upper = (4*(u-u**3/3) if kind == "spline" else
                 b*(u*math.sqrt(1-u*u)+math.asin(u)))
        return upper-u-u**3/3

    center, side = 2*integral(root), integral(root)-integral(1)
    nodes, weights = np.polynomial.legendre.leggauss(64)

    def length(u):
        x = (nodes+1)*u/2
        lower = np.dot(weights, np.hypot(2*sx, sy*x))*u/2
        if kind == "spline":
            return lower + np.dot(weights, np.hypot(2*sx, 4*sy*x))*u/2
        end = math.asin(u)
        theta = (nodes+1)*end/2
        return lower + np.dot(weights, np.hypot(2*sx*np.cos(theta), b*sy*np.sin(theta)))*end/2

    factor = abs(sx*sy)
    result = cli("measure", path, "--loops")
    assert result["area_certainty"] == "approximate"
    assert sorted(r["area"] for r in result["loops"]) == pytest.approx(
        [factor*side, factor*side, factor*center], rel=1e-9)
    assert result["total_net_area"] == pytest.approx(factor*(center+2*side), rel=1e-9)
    edge = length(1)-length(root)+sy
    assert sorted(r["perimeter"] for r in result["loops"]) == pytest.approx(
        sorted([edge, edge, 2*length(root)]), rel=1e-9)
    assert all(r["measurement"]["area_method"] == "integrated_edges" for r in result["loops"])


@pytest.mark.parametrize("kind", ["quadratic", "cubic", "translated_cubic", "multi", "rational"])
@pytest.mark.parametrize("reverse", [False, True])
def test_divider_preserves_each_face(tmp_path, kind, reverse):
    doc = ezdxf.new("R2013", units=4)
    m = doc.blocks.new("CUT")
    points = [(0, 0), (2, 3), (4, 0)]
    cuts = [1.234, 2.718]
    if kind.endswith("cubic"):
        points = [(0, 0), (4/3, 2), (8/3, 2), (4, 0)]
    if kind == "multi":
        points = [(0, 0), (1, 1.5), (3, 1.5), (4, 0)]
    if kind == "rational":
        points = [(0, 2), (2, 2), (2, 0)]
        cuts = [.47, 1.334]
    if reverse:
        points.reverse()
        cuts.reverse()
    if kind == "rational":
        m.add_rational_spline(points, [1, math.sqrt(.5), 1], degree=2)
    else:
        m.add_open_spline(points, degree=3 if kind.endswith("cubic") else 2)
    m.add_line(points[-1], points[0])
    for x in cuts:
        m.add_line((x, -1), (x, 3))
    origin = (1e7, -1e7) if kind == "translated_cubic" else (70, -19)
    doc.modelspace().add_blockref("CUT", origin, dxfattribs={
        "xscale": -2 if reverse else 2, "yscale": 2, "rotation": 28})
    path = tmp_path / "divider.dxf"
    doc.saveas(path)

    # Antiderivatives in x, independent of Bezier parameters or tessellation.
    def section(x):
        if kind == "rational":
            y = math.sqrt(4-x*x)
            arc = 2*math.asin(x/2)
            return x*y/2 + arc - 2*x + x*x/2, arc + math.sqrt(2)*x, y+x-2
        u = .75*x - 1.5
        arc = 2/3*(u*math.hypot(1, u)+math.asinh(u))
        return .75*x*x - x**3/8, arc+x, 1.5*x-.375*x*x

    xs = [0, *sorted(cuts), 2 if kind == "rational" else 4]
    expected = []
    for a, b in pairwise(xs):
        s, p, h = section(a)
        t, q, k = section(b)
        expected.append((4*(t-s), 2*(q-p+h+k)))
    result = cli("measure", path, "--loops")
    assert result["area_certainty"] == "approximate"
    tol = 2e-8 if kind == "translated_cubic" else 1e-9
    assert result["total_net_area"] == pytest.approx(sum(s for s, _ in expected), rel=tol)
    for loop, truth in zip(sorted(result["loops"], key=lambda r: r["area"]), sorted(expected), strict=True):
        assert loop["measurement"]["area_method"] == "integrated_edges"
        assert (loop["area"], loop["perimeter"]) == pytest.approx(truth, rel=tol)


@pytest.mark.parametrize("kind", ["quadratic", "cubic", "weighted", "spans"])
@pytest.mark.parametrize("reverse,closed,x", [(False, False, 0), (True, False, 1e8), (False, True, 0)])
def test_full_source_integrals(tmp_path, kind, reverse, closed, x):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("CAP")
    # x = 4t, y = 6t(1-t). Degree elevation and knot insertion preserve both.
    points = [(0, 0), (2, 3), (4, 0)]
    area = 4
    length = math.sqrt(52)/2 + 4/3*math.asinh(1.5) + 4
    if kind == "weighted":
        points = [(2, 0), (2, 2), (0, 2)]
        area, length = math.pi-2, math.pi+math.sqrt(8)
    if kind == "cubic":
        points = [(0, 0), (4/3, 2), (8/3, 2), (4, 0)]
    if kind == "spans":
        points = [(0, 0), (1, 1.5), (3, 1.5), (4, 0)]
    if reverse:
        points.reverse()
    if kind == "weighted":
        sp = block.add_rational_spline(points, [1, math.sqrt(.5), 1], degree=2)
    else:
        sp = block.add_open_spline(points, degree=3 if kind == "cubic" else 2)
    if closed:
        sp.closed = True
    else:
        block.add_line(points[-1], points[0])
    doc.modelspace().add_blockref("CAP", (x, -x), dxfattribs={
        "rotation": 37 if reverse else 0, "xscale": -2, "yscale": 2})
    path = tmp_path / "cap.dxf"
    doc.saveas(path)
    stats = cli("measure", path)
    loops = cli("measure", path, "--loops")
    row, = loops["loops"]
    tol = 2e-8 if x else 1e-10
    for result in (stats, loops):
        assert not result["degraded"]
        assert result["area_certainty"] == "approximate"
        assert result["total_net_area"] == pytest.approx(4*area, rel=tol)
    assert row["perimeter"] == pytest.approx(2*length, rel=tol)
    assert row["perimeter"] == pytest.approx(stats["total_linear_length"], rel=tol)
    assert row["measurement"]["area_method"] == ("placed_entity" if closed else "integrated_edges")
    assert abs(row["measurement"]["area_correction"]) > 1e-6
    if closed:
        item, = cli("query", path, "--type", "SPLINE")["entities"]
        assert item["area"] == pytest.approx(4*area, rel=tol)
        source, = cli("query", path, "--source", sp.dxf.handle)["entities"]
        assert cli("measure", path, "--source", source["source_ref"])["area_xy"] == pytest.approx(4*area)


def test_local_block_change_between_diff_stations(tmp_path):
    paths = []
    for name, sign, reverse in (("up", 1, False), ("down", -1, False), ("back", 1, True)):
        doc = ezdxf.new("R2013", units=4)
        block = doc.blocks.new("B")
        points = [(0, 0), (1, 0), (2, 0), (3, sign), (4, 0), (5, 0), (6, 0), (1000, 0)]
        block.add_open_spline(points[::-1] if reverse else points, degree=2)
        block.add_line((0, -5), (1000, 5))
        doc.modelspace().add_blockref("B", (0, 0))
        paths.append(tmp_path / f"{name}.dxf")
        doc.saveas(paths[-1])
    up, down, back = paths
    assert cli("diff", up, down)["changes"]
    assert not cli("diff", up, back)["changes"]


@pytest.mark.parametrize("sx,sy", [(3.48, .6), (-.6, 3.48)])
def test_eccentric_quarter_requires_more_than_one_panel(tmp_path, sx, sy):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("ARC")
    block.add_rational_spline([(2, 0), (2, 2), (0, 2)], [1, math.sqrt(.5), 1], degree=2)
    block.add_line((0, 2), (2, 0))
    doc.modelspace().add_blockref("ARC", (1e8, -5e7), dxfattribs={
        "rotation": 10, "xscale": sx, "yscale": sy})
    path = tmp_path / "eccentric.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    loop, = result["loops"]
    assert loop["measurement"]["area_method"] == "integrated_edges"
    assert result["area_certainty"] == "approximate"
    assert result["total_net_area"] == pytest.approx(abs(sx*sy)*(math.pi-2), rel=1e-9)
    # Integrate in ellipse angle, independently of the rational knot parameter.
    angles = np.linspace(0, math.tau, 4096, endpoint=False)
    speed = np.hypot(2*sx*np.sin(angles), 2*sy*np.cos(angles))
    quarter = math.pi/2 * speed.mean()
    assert loop["perimeter"] == pytest.approx(quarter+2*math.hypot(sx, sy), rel=2e-9)


def test_mixed_arc_and_spline_are_both_integrated(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    model = doc.modelspace()
    model.add_arc((0, 0), 2, 180, 360)
    model.add_open_spline([(-2, 0), (0, 4), (2, 0)], degree=2)
    path = tmp_path / "mixed.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    loop, = result["loops"]
    assert result["area_certainty"] == "approximate"
    assert result["total_net_area"] == pytest.approx(2*math.pi + 16/3, rel=1e-10)
    assert loop["perimeter"] == pytest.approx(2*math.pi + 2*math.sqrt(5) + math.asinh(2), rel=1e-10)


def test_closed_spline_across_edit_render_and_measure(tmp_path):
    import cadpeek

    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("CAP")
    spline = block.add_open_spline([(0, 0), (2, 3), (4, 0)], degree=2)
    spline.closed = True
    doc.modelspace().add_blockref("CAP", (0, 0))
    path = tmp_path / "before.dxf"
    doc.saveas(path)
    page = cadpeek.block_instances(path, layout="Model")
    insert, = page["instances"]
    operation = {"op": "move_insert", "block": "CAP", "handle_hex": insert["handle_hex"],
                 "delta": [20, 10]}
    moved = tmp_path / "after.dxf"
    edit = {"snapshot_version": page["snapshot_version"], "operations": [operation]}
    assert cadpeek.edit_drawing(path, edit, moved)["readback_verified"]
    assert cli("diff", path, moved)["changes"]
    for drawing, x, y in ((path, 0, 0), (moved, 20, 10)):
        item, = cli("query", drawing, "--source", spline.dxf.handle)["entities"]
        assert item["insert_handle_path"] == [insert["handle_hex"]]
        assert item["native"]["geometry"]["data"]["controls"] == [[0, 0, 0], [2, 3, 0], [4, 0, 0]]
        for px in (256, 768):
            png = tmp_path / f"{drawing.stem}-{px}.png"
            metadata = cli("render", drawing, "-o", png, "--max-px", str(px))
            assert metadata["bbox"] == pytest.approx([x, y, x+4, y+1.5])
            # The closing chord must cross the lower centre of the image.
            with Image.open(png) as image:
                w, h = image.size
                gray = image.convert("L")
                assert gray.crop((w//3, 4*h//5, 2*w//3, h)).getextrema()[0] < 220
        assert cli("measure", drawing)["total_net_area"] == 4
        assert cli("audit", drawing)["total_net_area_cad"] == 4


@pytest.mark.parametrize("fit", [True, False])
def test_native_spline_transform_and_readback(tmp_path, fit):
    import cadpeek

    doc = ezdxf.new("R2013", units=4)
    points = [(0, 0), (2, 3), (4, 0)]
    if fit:
        sp = doc.modelspace().add_spline(points)
        sp.dxf.start_tangent, sp.dxf.end_tangent = (1, 1, 0), (1, -1, 0)
    else:
        sp = doc.modelspace().add_open_spline(points, degree=2)
        sp.closed = True
    source, target = tmp_path / "source.dxf", tmp_path / "target.dxf"
    doc.saveas(source)
    handle = sp.dxf.handle
    op = {"op": "rotate", "angle_deg": 90} if fit else {"op": "scale", "factor": 2}
    op.update(handle_hex=handle, etype="SPLINE", center=[0, 0])
    version = cli("query", source)["snapshot_version"]
    result = cadpeek.edit_drawing(source, {"operations": [op], "snapshot_version": version}, target)
    assert result["readback_verified"]
    assert cli("diff", source, target)["changes"]
    before = cli("measure", source)
    after = cli("measure", target)
    assert after["total_linear_length"] == pytest.approx((1 if fit else 2)*before["total_linear_length"], rel=1e-10)
    saved = ezdxf.readfile(target).modelspace()[0]
    if fit:
        assert tuple(saved.dxf.start_tangent) == pytest.approx((-1, 1, 0))
        assert tuple(saved.dxf.end_tangent) == pytest.approx((1, 1, 0))
    else:
        assert after["total_net_area"] == 16
        assert [tuple(p) for p in saved.control_points] == [(0, 0, 0), (4, 6, 0), (8, 0, 0)]
