"""Independent curve integrals and source-to-instance conservation."""
import json
import math
import random
import subprocess
from collections import Counter

import common
import numpy as np
import pytest

ezdxf = pytest.importorskip("ezdxf")


def cli(verb, path, *args):
    if verb == "loops":
        return cli("measure", path, "--loops", *args)
    return json.loads(subprocess.check_output(
        [common.cad_bin(), verb, path, "--layout", "Model", "--no-rotate", "--json", *args],
        timeout=30,
    ))


def lens(space, kind, gap, reverse):
    # u=x/10. The half-height is 10*(gap-u^2). Degree elevation,
    # knot insertion and a Mobius reparameterization preserve its integral.
    for sign in ([-1, 1] if reverse else [1, -1]):
        def y(v, sign=sign):
            return 10*(1-gap+sign*(gap-v))

        controls = [(-10, y(1)), (0, y(-1)), (10, y(1))]
        weights = None
        knots = None
        degree = 2
        if kind in ("cubic", "skew", "mixed") and (kind != "mixed" or sign == 1):
            degree = 3
            controls = [(-10, y(1)), (-10/3, y(-1/3)), (10/3, y(-1/3)), (10, y(1))]
            if kind == "skew":
                # Add a true cubic term to the common centerline, not the gap.
                controls = [(x, h + v) for (x, h), v in zip(controls, [-1, 1, -1, 1])]
        elif kind in ("rational", "mixed"):
            w = 2 if sign == 1 else .75
            weights = [1, w, w*w]
        elif kind == "multi":
            controls = [(-10, y(1)), (-5, y(0)), (0, y(0)), (5, y(0)), (10, y(1))]
            knots = [0, 0, 0, .5, .5, 1, 1, 1]
        if reverse and sign == 1:
            controls.reverse()
            if weights:
                weights.reverse()
        if weights:
            space.add_rational_spline(controls, weights=weights, degree=degree)
        else:
            space.add_open_spline(controls, degree=degree, knots=knots)
    if kind == "triple":
        space.add_open_spline([(x, 10*(1-gap)) for x in (-10, 0, 10)], degree=2)


@pytest.mark.parametrize("kind", ["cubic", "skew", "rational", "mixed", "multi", "triple"])
@pytest.mark.parametrize("gap", [0., 1e-4, .03125])
@pytest.mark.parametrize("placed", [False, True])
def test_spline_lens_representation(tmp_path, kind, gap, placed):
    doc = ezdxf.new("R2013", units=4)
    space = doc.blocks.new("CURVES") if placed else doc.modelspace()
    lens(space, kind, gap, placed)
    if placed:
        doc.modelspace().add_blockref("CURVES", (112, -70), dxfattribs={
            "rotation": 37, "xscale": -2, "yscale": .75,
        })
    path = tmp_path / "lens.dxf"
    doc.saveas(path)
    expected = (1.5 if placed else 1.) * 800*gap**1.5/3
    count = (2 if kind == "triple" else 1) if gap else 0
    result = cli("measure", path, "--loops")
    assert result["total"] == count
    assert result["total_net_area"] == pytest.approx(expected, rel=1e-7, abs=1e-13)
    for row in result["loops"]:
        assert row["area"] == pytest.approx(expected/count, rel=1e-7)
        assert row["measurement"]["area_method"] == "integrated_edges"
        assert row["measurement"]["source_records"] >= 2
        assert result["area_certainty"] == "approximate"


@pytest.mark.parametrize("kind", ["skew", "multi", "rational", "triple"])
def test_lens_large_translation(tmp_path, kind):
    doc = ezdxf.new("R2013", units=4)
    lens(doc.blocks.new("CURVES"), kind, .0001, True)
    doc.modelspace().add_blockref("CURVES", (1e8, -5e7), dxfattribs={
        "rotation": 37, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "far.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    assert result["total"] == (2 if kind == "triple" else 1)
    # World-space rounding is of order 1e-8 for a gap of order 1e-3.
    assert result["total_net_area"] == pytest.approx(.0004, rel=1e-4)
    assert result["area_certainty"] == "approximate"


@pytest.mark.parametrize("kind", ["multi", "triple"])
def test_verified_spline_nodes_are_not_drafting_gaps(tmp_path, kind):
    doc = ezdxf.new("R2013", units=4)
    lens(doc.blocks.new("CURVES"), kind, 1e-10, True)
    doc.modelspace().add_blockref("CURVES", (112, -56), dxfattribs={
        "rotation": 37, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "thin.dxf"
    doc.saveas(path)
    for args in [(), ("--gap-tol", "0")]:
        result = cli("measure", path, "--loops", *args)
        assert result["total_net_area"] == pytest.approx(4e-13, rel=1e-4, abs=0.)
        assert result["total"] == (2 if kind == "triple" else 1)
        assert all(not row.get("endpoint_cluster") for row in result["loops"])


def test_unresolved_spline_pair_does_not_prove_zero(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    lens(doc.blocks.new("CURVES"), "skew", 1e-8, True)
    doc.modelspace().add_blockref("CURVES", (1e8, -5e7), dxfattribs={
        "rotation": 37, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "uncertain.dxf"
    doc.saveas(path)
    for action in ("measure", "loops", "audit"):
        result = cli(action, path)
        assert result["area_certainty"] != "exact"
        if action == "measure":
            assert result["by_layer"][0]["area_certainty"] != "exact"


def placements():
    rng = random.Random(712)
    kinds = ("multi", "skew", "triple", "mixed", "cubic", "rational")
    for i in range(360):
        gap = 10 ** rng.uniform(-6, -.35)
        sx = (-1)**(i//6) * 10 ** rng.uniform(-.65, .65)
        sy = 10 ** rng.uniform(-.65, .65)
        yield pytest.param(kinds[i % 6], gap, sx, sy, rng.uniform(-180, 180), i//12 % 2, id=str(i))


@pytest.mark.parametrize("kind,gap,sx,sy,angle,reverse", list(placements()))
def test_affine_lens(tmp_path, kind, gap, sx, sy, angle, reverse):
    doc = ezdxf.new("R2013", units=4)
    lens(doc.blocks.new("CURVES"), kind, gap, reverse)
    doc.modelspace().add_blockref("CURVES", (112, -70), dxfattribs={
        "rotation": angle, "xscale": sx, "yscale": sy,
    })
    path = tmp_path / "placed.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    expected = 800/3 * gap**1.5 * abs(sx*sy)
    assert result["total"] == (2 if kind == "triple" else 1)
    assert result["total_net_area"] == pytest.approx(expected, rel=1e-6, abs=0.)
    assert sum(r["area"] for r in result["loops"]) == pytest.approx(expected, rel=1e-6, abs=0.)


@pytest.mark.parametrize("gap", [.0001, .03])
@pytest.mark.parametrize("angle", [0, 37, 107])
def test_six_distinct_crossings(tmp_path, gap, angle):
    doc = ezdxf.new("R2013", units=4)
    m = doc.blocks.new("LENS")
    lens(m, "quad", gap, True)
    shift = .4*gap
    m.add_open_spline([(x, 10*(1-gap+shift)) for x in (-10, 0, 10)], degree=2)
    doc.modelspace().add_blockref("LENS", (125, -79), dxfattribs={
        "rotation": angle, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "six.dxf"
    doc.saveas(path)
    # The portion above and below the third curve is the sum of two
    # parabolic caps. Each side wing of the wider cap is a separate face.
    expected = 1.5 * 400/3 * ((gap+shift)**1.5 + (gap-shift)**1.5)
    result = cli("measure", path, "--loops")
    assert result["total"] == 4
    assert result["total_net_area"] == pytest.approx(expected, rel=1e-8)
    assert sum(r["area"] for r in result["loops"]) == pytest.approx(expected, rel=1e-8)


@pytest.mark.parametrize("w", [.45, 1.7])
@pytest.mark.parametrize("gap", [1e-5, .08])
def test_rational_conic_lens(tmp_path, w, gap):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    h = 10 * (1+w)/w
    y0 = 10 * (1-gap)
    m.add_rational_spline([(-10, 0), (0, h), (10, 0)], weights=[1, w, 1], degree=2)
    m.add_rational_spline([(-10, 2*y0), (0, 2*y0-h), (10, 2*y0)], weights=[1, w, 1], degree=2)
    path = tmp_path / "weighted.dxf"
    doc.saveas(path)
    # v=2t-1. Integrate the gap in x, not parameter space, between known roots.
    root = math.sqrt(gap*(1+w)/(2-gap*(1-w)))
    nodes, weights = np.polynomial.legendre.leggauss(48)
    v = root * nodes
    denom = 1+w+(1-w)*v*v
    y = 10*(1+w)*(1-v*v)/denom
    dx = 20*(1+w-(1-w)*v*v)/denom**2
    expected = 2*root*np.dot(weights, (y-y0)*dx)
    for action, key in [("measure", "total_net_area"), ("loops", "total_net_area"),
                        ("audit", "total_net_area_cad")]:
        assert cli(action, path)[key] == pytest.approx(expected, rel=1e-7, abs=0.)


@pytest.mark.parametrize("normal", [(0, 0, 1), (0, 0, -1), (.3, .4, math.sqrt(.75))])
def test_nested_array_source_to_world(tmp_path, normal):
    doc = ezdxf.new("R2013", units=6)
    block = doc.blocks.new("INNER", base_point=(2, 3, 1))
    block.add_line((10, 3, 2), (30, 7, 5))
    block.add_rational_spline([(0, 0, 0), (3, 10, 4), (20, -3, 0), (25, 7, 5)],
                              weights=[1, .4, 1.5, 1], degree=3)
    parent = doc.blocks.new("OUTER", base_point=(1, -2, 1))
    parent.add_blockref("INNER", (2, 7, 0), dxfattribs={
        "xscale": -2, "yscale": 1.3, "rotation": 45, "extrusion": normal,
    }).grid((2, 2), (10, 25))
    doc.modelspace().add_blockref("OUTER", (72, 3, -2), dxfattribs={
        "xscale": 1.1, "yscale": .8, "rotation": -12,
    })
    path = tmp_path / "source.dxf"
    doc.saveas(path)
    raw = ezdxf.readfile(path)
    outer, = raw.modelspace()
    inner, = raw.blocks["OUTER"]
    line, spline = raw.blocks["INNER"]
    cells = {
        (outer.dxf.handle, f"{inner.dxf.handle}[{i//2},{i%2}]"): cell.matrix44() @ outer.matrix44()
        for i, cell in enumerate(inner.multi_insert())
    }
    query = cli("query", path, "--include-points")
    assert query["units"]["insunits_code"] == 6
    assert Counter((e["handle_hex"], tuple(e["insert_handle_path"])) for e in query["entities"]) == \
        Counter((entity.dxf.handle, key) for entity in (line, spline) for key in cells)
    for e in query["entities"]:
        if e["etype"] == "LINE":
            m = cells[tuple(e["insert_handle_path"])]
            np.testing.assert_allclose(e["points"], [list(m.transform(p))[:2] for p in
                                                   (line.dxf.start, line.dxf.end)], atol=1e-11)
    sources = cli("query", path, "--source", spline.dxf.handle)
    assert sources["total"] == len(cells)
    tool = spline.construction_tool()
    samples = list(tool.points(np.linspace(0, 1, 4097)))
    for row in sources["entities"]:
        m = cells[tuple(row["insert_handle_path"])]
        data = row["native"]["geometry"]["data"]
        assert data["degree"] == spline.dxf.degree
        assert data["knots"] == list(spline.knots)
        assert data["weights"] == list(spline.weights)
        np.testing.assert_array_equal(data["controls"], spline.control_points)
        placed, = data["placed_parts"]
        np.testing.assert_allclose(np.array(placed)[:, :3], list(m.transform_vertices(spline.control_points)),
                                   atol=1e-11, rtol=1e-12)
        np.testing.assert_allclose(np.array(placed)[:, 3], np.array(spline.weights)/max(spline.weights))
        # Every actual curve point has to be inside, independently of sampling density.
        xy = np.array(list(m.transform_vertices(samples)))[:, :2]
        bounds = np.array(row["bbox"]).reshape(2, 2)
        assert (xy.min(axis=0) >= bounds[0]-1e-10).all()
        assert (xy.max(axis=0) <= bounds[1]+1e-10).all()


def _alternating_loop(space, waves, layer="S"):
    # Uniform cubic B-spline whose control Y alternates: when axis aligned,
    # every Y extremum sits on an inner knot, i.e. on a Bezier span end.
    controls = [(i, 8. if i % 2 else -8.) for i in range(waves)] + [(waves - 1., -20.), (0., -20.)]
    count, degree = len(controls), 3
    knots = [0.]*(degree + 1) + [i/(count - degree) for i in range(1, count - degree)] + [1.]*(degree + 1)
    spline = space.add_spline(dxfattribs={"layer": layer})
    spline.dxf.degree = degree
    spline.control_points = controls
    spline.knots = knots
    space.add_line(controls[-1], controls[0], dxfattribs={"layer": layer})
    return spline


def _dense_shoelace(spline):
    # Independent reference: 200k-point polygon of the analytic curve plus the closing LINE.
    xy = np.array(list(spline.construction_tool().points(np.linspace(0., 1., 200001))))[:, :2]
    x, y = xy[:, 0], xy[:, 1]
    return 0.5*abs(np.dot(x, np.roll(y, -1)) - np.dot(y, np.roll(x, -1)))


@pytest.mark.parametrize("waves", [5, 20])
@pytest.mark.parametrize("transform", [
    "identity", "quarter", "rot0.4", "rot1.35", "rot1.5", "mirror_x", "mirror_y",
    "translate", "far", "tiny", "huge", "nested",
])
def test_spline_loop_area_is_rigid_motion_invariant(tmp_path, waves, transform):
    """#999: an extremum on a knot must not leave a roundoff-length chord that
    noding drops, which degraded the face to the sampled (low) polygon area."""
    from ezdxf.math import Matrix44

    reference_doc = ezdxf.new("R2010")
    reference = _alternating_loop(reference_doc.modelspace(), waves)
    exact = _dense_shoelace(reference)
    curve = list(reference.construction_tool().approximate(200000))
    perimeter = sum(a.distance(b) for a, b in zip(curve, curve[1:])) + curve[-1].distance(curve[0])

    doc = ezdxf.new("R2010")
    scale = {"tiny": 1e-6, "huge": 1e6}.get(transform, 1.)
    matrix = {
        "identity": Matrix44(),
        "quarter": Matrix44.z_rotate(math.pi/2),
        "rot0.4": Matrix44.z_rotate(.4),
        "rot1.35": Matrix44.z_rotate(1.35),
        "rot1.5": Matrix44.z_rotate(1.5),
        "mirror_x": Matrix44.scale(-1, 1, 1),
        "mirror_y": Matrix44.scale(1, -1, 1),
        "translate": Matrix44.translate(.123, .456, 0),
        "far": Matrix44.translate(1e6, -2e6, 0),
        "tiny": Matrix44.scale(scale, scale, 1),
        "huge": Matrix44.scale(scale, scale, 1),
    }.get(transform)
    if transform == "nested":
        # Axis-aligned source inside two block levels, each a quarter turn.
        inner = doc.blocks.new("INNER")
        _alternating_loop(inner, waves, layer="0")
        outer = doc.blocks.new("OUTER")
        outer.add_blockref("INNER", (3, 4), dxfattribs={"rotation": 90})
        doc.modelspace().add_blockref("OUTER", (-50, 25), dxfattribs={"rotation": 270, "layer": "S"})
    else:
        space = doc.modelspace()
        _alternating_loop(space, waves)
        for entity in space:
            entity.transform(matrix)
    path = tmp_path / f"wave{waves}_{transform}.dxf"
    doc.saveas(path)
    result = cli("loops", path)
    assert result["total"] == 1
    row, = result["loops"]
    assert row["measurement"]["area_method"] == "integrated_edges"
    assert row["area"] == pytest.approx(exact*scale*scale, rel=1e-6)
    assert row["perimeter"] == pytest.approx(perimeter*scale, rel=1e-6)


STAIRS = [(2, 5, 0), (2, 5, 10), (12, 5, 10), (12, 5, 0)]


def _stroked_paths(svg):
    """Vertex lists of the stroked SVG paths (M/L/H/V absolute commands)."""
    import re
    paths = []
    for d in re.findall(r'<path d="([^"]*)" stroke=', svg):
        points, x, y = [], 0., 0.
        for cmd, args in re.findall(r"([MLHVZ])([^MLHVZ]*)", d):
            values = [float(v) for v in re.findall(r"-?\d+(?:\.\d+)?(?:e-?\d+)?", args)]
            if cmd == "H":
                values = [(v, y) for v in values]
            elif cmd == "V":
                values = [(x, v) for v in values]
            else:
                values = list(zip(values[::2], values[1::2]))
            for x, y in values:
                points.append((x, y))
        paths.append(points)
    return paths


def _render_viewport(tmp_path, name, direction, angle=0.):
    """Degree-1 3D spline (riser, run, riser) shown through one viewport."""
    doc = ezdxf.new("R2013")
    turn = ezdxf.math.Matrix44.z_rotate(angle)
    doc.modelspace().add_open_spline(
        [turn.transform(p) for p in STAIRS], degree=1, knots=[0, 0, 1/3, 2/3, 1, 1],
    )
    viewport = doc.layouts.get("Layout1").add_viewport(
        center=(100, 100), size=(100, 100), view_center_point=(0, 5), view_height=40,
    )
    viewport.dxf.view_direction_vector = turn.transform_direction(direction)
    path = tmp_path / f"{name}.dxf"
    doc.saveas(path)
    out = tmp_path / f"{name}.svg"
    subprocess.check_output(
        [common.cad_bin(), "render", path, "-o", out, "--layout", "Layout1", "--json"], timeout=30,
    )
    paths = _stroked_paths(out.read_text())
    assert len(paths) == 1, paths
    return paths[0]


@pytest.mark.parametrize("direction", [(0, -1, 0), (1, -1, 0)])
def test_side_view_keeps_spline_risers(tmp_path, direction):
    # Review of #1004: the XY roundoff merge dropped every sample of a riser
    # (constant XY, varying Z), so a side view drew one diagonal stroke.
    a, b, c, d = _render_viewport(tmp_path, "side", direction)
    assert a[0] == pytest.approx(b[0], abs=.01) and c[0] == pytest.approx(d[0], abs=.01)
    assert b[1] == pytest.approx(c[1], abs=.01)
    rise = abs(a[1] - b[1])
    assert rise > 100
    assert abs(d[1] - c[1]) == pytest.approx(rise, abs=.01)
    if direction == (0, -1, 0):
        assert abs(c[0] - b[0]) == pytest.approx(rise, abs=.01)


def test_edge_on_view_keeps_both_risers(tmp_path):
    # Seen along the run, the run collapses but both risers stay: up, then
    # back down the same screen line, not a single point.
    a, b, c = _render_viewport(tmp_path, "edge", (1, 0, 0))
    assert b[0] == pytest.approx(a[0], abs=.01) and c[0] == pytest.approx(a[0], abs=.01)
    assert abs(a[1] - b[1]) > 100
    assert c == pytest.approx(a, abs=.01)


@pytest.mark.parametrize("angle", [.4, math.pi/2, 2.5])
def test_side_view_risers_survive_rigid_rotation(tmp_path, angle):
    # Turning the spline and the view together is a rigid motion of the scene.
    reference = _render_viewport(tmp_path, "front", (0, -1, 0))
    turned = _render_viewport(tmp_path, f"turned{angle}", (0, -1, 0), angle)
    assert len(turned) == len(reference) == 4
    for p, q in zip(turned, reference):
        assert p == pytest.approx(q, abs=.05)


def test_plan_view_risers_add_no_stroke(tmp_path):
    # Counter-example: from above the risers project onto their feet, so the
    # spline is one stroke along the run with no degenerate extra vertices.
    path = _render_viewport(tmp_path, "plan", (0, 0, 1))
    assert len(path) == 2, path
    assert path[0][1] == pytest.approx(path[1][1], abs=.01)
